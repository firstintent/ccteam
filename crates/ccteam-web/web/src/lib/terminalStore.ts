// Project terminals (#251) — the one place a page holds its terminals: every
// live terminal of the signed-in identity, its WTerm view and its socket.
//
// The workspace controller owns one store per identity. On start it reads
// the capability and, when terminals are on, lists the identity's terminals
// and attaches to ALL of them — not only the tabs on screen — so collapsing
// the workspace or switching tabs, sessions or projects never disconnects a
// shell (no connection = the server's 300 s grace starts). Views not on
// screen keep parsing with painting paused.
//
// Per terminal the store tracks the byte offset it has consumed, so a lost
// socket reconnects with `?since=<offset>` and gets just the gap (or a
// `reset` when the gap fell out of the server's ring). The page that controls
// a terminal sizes it to its pane; any other page shows the server's size
// and offers a takeover. Output is never interpreted beyond what WTerm
// reports for display (OSC 7 / 133 / 52) — nothing here drives app state.
//
// While a page is open it re-reads the list every `RELIST_EVERY_MS`, well
// inside that grace, so a terminal opened on another page (then closed
// there) still has this page attached and keeps running.
//
// React reads `getSnapshot()` through `useSyncExternalStore`; a snapshot
// changes on state the UI shows, never per output frame.

import {
  cwdFromOsc7,
  ctrlChord,
  endedOnServer,
  pickTerminal,
  terminalKey,
  type CreateTerminalView,
  type TerminalEndReason,
  type TerminalEntry,
  type TerminalSearchState,
  type TerminalViewHandle,
} from "./terminalModel";
import { TerminalApiError, type TerminalApi, type TerminalInfo } from "./terminalApi";
import type { ServerFrame, TerminalSocket, TerminalSocketHandlers } from "./terminalSocket";

const ESC = "\x1b";
/** Mouse (X10 / UTF-8 / SGR / urxvt) and focus (1004) reports: bytes the
 *  terminal produces on pointer and focus events, not typed input. */
const REPORT = new RegExp(`^(?:${ESC}\\[<\\d+;\\d+;\\d+[Mm]|${ESC}\\[M[\\s\\S]{3}|${ESC}\\[\\d+;\\d+;\\d+M|${ESC}\\[[IO])+$`);

export function isTerminalReport(data: string | Uint8Array): boolean {
  // Raw bytes only come from X10 mouse reports.
  return typeof data !== "string" || REPORT.test(data);
}

/** The user's title a server view carries (`null` = derive one). */
function userTitleOf(info: TerminalInfo): string | null {
  return info.title && info.title.trim() ? info.title : null;
}

/** A 404 for one terminal: it no longer exists. (`TERMINAL_DISABLED` is a
 *  404 too, but about every terminal.) */
function goneOnServer(e: unknown): boolean {
  return e instanceof TerminalApiError && e.status === 404 && e.code !== "TERMINAL_DISABLED";
}

export interface TerminalStoreSnapshot {
  /** The daemon offers terminals to this identity (capability). */
  enabled: boolean;
  /** The first list is in (or the capability is off): tabs can reconcile. */
  loaded: boolean;
  /** Every terminal of the identity, in creation order. */
  entries: readonly TerminalEntry[];
}

export interface TerminalStoreDeps {
  api: TerminalApi;
  socketUrl(project: string, tid: string, since?: number): string;
  openSocket(url: string, handlers: TerminalSocketHandlers): TerminalSocket;
  /** The WTerm module, loaded on first need. */
  loadView(): Promise<CreateTerminalView>;
  setTimer(fn: () => void, ms: number): unknown;
  clearTimer(handle: unknown): void;
  now(): number;
}

/** How often an open page re-reads the terminal list (ms) — far inside the
 *  server's 300 s grace for a terminal no page is attached to. */
export const RELIST_EVERY_MS = 20_000;

/** Reconnect backoff after a lost connection (ms); the last step repeats. */
export const RECONNECT_BACKOFF_MS = [500, 1000, 2000, 4000, 8000, 15000] as const;

/** Grid size for a terminal created before any pane was measured. */
const DEFAULT_SIZE = { cols: 80, rows: 24 } as const;

interface Runtime {
  view: TerminalViewHandle | null;
  socket: TerminalSocket | null;
  /** Bytes consumed so far in the server's stream numbering. */
  offset: number;
  /** Where the current attach's replay ends (`hello.offset`): output up to
   *  here was produced before this page attached. */
  replayEnd: number;
  /** A socket of this terminal has completed `hello` at least once. */
  attached: boolean;
  /** Consecutive failed connection attempts. */
  attempt: number;
  /** The last attempt never reached `hello` (handshake refused?). */
  lastAttemptFailed: boolean;
  timer: unknown;
  disposed: boolean;
  /** Applying a server size: the view's resize callback is not an echo. */
  applyingServerSize: boolean;
  /** Bytes are being written into the view: anything it emits meanwhile is
   *  the terminal answering a query in them — replay of old output, or
   *  live output — never someone typing. */
  writing: "replay" | "live" | null;
  /** Order this page learned of the terminal (a list started before it
   *  could not have contained it). `seq` is a clock of such local changes. */
  seq: number;
  focusWhenReady: boolean;
  lastUsed: number;
  /** Title PATCHes of this page still in flight. */
  renaming: number;
  /** When this page last saved a title (the `seq` clock): a list requested
   *  before that may still carry the old one. */
  titleSeq: number;
  /** A restart of this terminal is in flight: a re-list that no longer
   *  lists it (the restart ended it first) keeps it for the restart to
   *  replace in place. */
  restarting: boolean;
  /** Replaced (never mutated) on change: a `useSyncExternalStore` snapshot. */
  pane: TerminalPaneState;
}

/** Per-terminal state the pane shows that is not worth a store snapshot. */
export interface TerminalPaneState {
  search: TerminalSearchState | null;
  /** Bumped by the find shortcut (⌘F / Ctrl+Shift+F) inside the terminal: the pane opens its find bar. */
  findRequests: number;
}

const EMPTY_PANE: TerminalPaneState = { search: null, findRequests: 0 };

type Listener = () => void;

export class TerminalStore {
  private snapshot: TerminalStoreSnapshot = { enabled: false, loaded: false, entries: [] };
  private readonly listeners = new Set<Listener>();
  private readonly runtimes = new Map<string, Runtime>();
  private readonly paneListeners = new Map<string, Set<Listener>>();
  /** Last `resize` queued per terminal (`<cols>x<rows>`), to skip repeats. */
  private readonly lastSent = new Map<string, string>();
  /** Terminals this page let go of as over (closed here, restarted, gone):
   *  `null` while the DELETE ending one is in flight, else the `seq` when
   *  that settled. A list requested before then may still carry it and
   *  must not bring its tab back; one requested after it is the server's
   *  word again and retires the entry. */
  private readonly over = new Map<string, number | null>();
  private visibleKey: string | null = null;
  private lastFit: { cols: number; rows: number } | null = null;
  private orderSeq = 0;
  private seq = 0;
  private pollTimer: unknown = null;
  private viewFactory: Promise<CreateTerminalView> | null = null;
  /** Bumped by `stop()`: work started before it is dropped. */
  private generation = 0;
  private starting: Promise<void> | null = null;
  private retryTimer: unknown = null;

  private readonly deps: TerminalStoreDeps;

  constructor(deps: TerminalStoreDeps) {
    this.deps = deps;
  }

  // ---- React glue -----------------------------------------------------------

  readonly subscribe = (listener: Listener): (() => void) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };

  readonly getSnapshot = (): TerminalStoreSnapshot => this.snapshot;

  /** Per-terminal pane state that changes more often than the tab bar cares
   *  about (search progress, find requests). */
  subscribePane(key: string, listener: Listener): () => void {
    const set = this.paneListeners.get(key) ?? new Set<Listener>();
    set.add(listener);
    this.paneListeners.set(key, set);
    return () => set.delete(listener);
  }

  paneState(key: string): TerminalPaneState {
    return this.runtimes.get(key)?.pane ?? EMPTY_PANE;
  }

  entry(key: string): TerminalEntry | null {
    return this.snapshot.entries.find((entry) => entry.key === key) ?? null;
  }

  /** The WTerm view (search, prompt navigation, mobile keys use it directly). */
  view(key: string): TerminalViewHandle | null {
    return this.runtimes.get(key)?.view ?? null;
  }

  lastUsed(key: string): number {
    return this.runtimes.get(key)?.lastUsed ?? 0;
  }

  /** The project's terminal to bring up: last used, usable first. */
  pick(project: string): TerminalEntry | null {
    return pickTerminal(this.snapshot.entries, project, (key) => this.lastUsed(key));
  }

  /** The terminal holding keyboard focus, if any. */
  focusedKey(): string | null {
    for (const [key, rt] of this.runtimes) if (rt.view?.hasFocus()) return key;
    return null;
  }

  // ---- lifecycle -------------------------------------------------------------

  /** Read the capability and attach to every live terminal. Idempotent
   *  until `stop()`. */
  start(): Promise<void> {
    this.starting ??= this.load(this.generation);
    return this.starting;
  }

  /** Let go of every terminal on this page (identity change / unmount). The
   *  shells keep running on the server through their grace period; a later
   *  `start()` attaches again. */
  stop(): void {
    this.generation += 1;
    this.starting = null;
    if (this.retryTimer !== null) this.deps.clearTimer(this.retryTimer);
    this.retryTimer = null;
    if (this.pollTimer !== null) this.deps.clearTimer(this.pollTimer);
    this.pollTimer = null;
    for (const key of [...this.runtimes.keys()]) this.release(key);
    this.set({ enabled: false, loaded: false, entries: [] });
  }

  /** Re-read the list now (also every `RELIST_EVERY_MS`, and when the page
   *  is shown again, back online or focused): attach to terminals opened
   *  elsewhere, let go of ones that no longer exist. With terminals off it
   *  re-reads the capability instead. */
  async refresh(): Promise<void> {
    const generation = this.generation;
    if (!this.starting) return;
    if (!this.snapshot.enabled) {
      await this.refreshCapability();
      return;
    }
    const before = this.seq;
    let listed: TerminalInfo[];
    try {
      listed = await this.deps.api.list();
    } catch (e) {
      if (generation === this.generation) this.noteDisabled(e);
      return;
    }
    if (generation === this.generation) this.reconcile(listed, before);
  }

  private schedulePoll(generation: number): void {
    if (this.pollTimer !== null) this.deps.clearTimer(this.pollTimer);
    this.pollTimer = this.deps.setTimer(() => {
      this.pollTimer = null;
      if (generation !== this.generation) return;
      void this.refresh().finally(() => {
        if (generation === this.generation && this.pollTimer === null) this.schedulePoll(generation);
      });
    }, RELIST_EVERY_MS);
  }

  /** Bring the entries in line with the server's list. `before` = the last
   *  `seq` known when the list was requested: newer entries (just created
   *  here) cannot be in it and are kept, and terminals this page let go of
   *  since (`over`) are not brought back. A terminal gone from the list is
   *  dropped unless its tab is already showing why it ended (or a restart
   *  is replacing it). */
  private reconcile(listed: TerminalInfo[], before: number): void {
    for (const [key, settled] of this.over) if (settled !== null && settled <= before) this.over.delete(key);
    const live = new Set(listed.map(terminalKey));
    const gone = this.snapshot.entries.filter((entry) => {
      const rt = this.runtimes.get(entry.key);
      return !entry.ended && !live.has(entry.key) && (rt?.seq ?? 0) <= before && !rt?.restarting;
    });
    for (const entry of gone) {
      this.release(entry.key);
      this.over.set(entry.key, ++this.seq);
    }
    if (gone.length > 0 || !this.snapshot.enabled || !this.snapshot.loaded) {
      const dropped = new Set(gone.map((entry) => entry.key));
      this.set({ enabled: true, loaded: true, entries: this.snapshot.entries.filter((entry) => !dropped.has(entry.key)) });
    }
    for (const info of listed) {
      this.register(info);
      this.adoptListed(info, before);
    }
  }

  /** What the server owns and the tab shows — the user title (renamed on
   *  another page) and an exit — onto a known entry; its view, socket,
   *  input and focus are left alone. A title this page is saving, or saved
   *  after the list was requested, wins over the list's. An exit is final:
   *  a list from before it never brings a terminal back to running. */
  private adoptListed(info: TerminalInfo, before: number): void {
    const key = terminalKey(info);
    const entry = this.entry(key);
    const rt = this.runtimes.get(key);
    if (!entry || !rt) return;
    const partial: Partial<TerminalEntry> = {};
    const title = userTitleOf(info);
    if (rt.renaming === 0 && rt.titleSeq <= before && entry.userTitle !== title) partial.userTitle = title;
    if (info.status === "exited" && entry.status !== "exited") {
      Object.assign(partial, { status: "exited", exitCode: info.exit_code, signal: info.signal });
    }
    if (Object.keys(partial).length > 0) this.patch(key, partial);
  }

  /** Re-read the capability (page shown again). Turning terminals off ends
   *  them all on the server; the page lets go of them here too. */
  async refreshCapability(): Promise<void> {
    const generation = this.generation;
    if (!this.starting) return;
    let enabled: boolean;
    try {
      enabled = (await this.deps.api.capability()).enabled;
    } catch {
      return;
    }
    if (generation !== this.generation || enabled === this.snapshot.enabled) return;
    if (!enabled) {
      this.disable();
      return;
    }
    this.starting = this.load(generation);
    await this.starting;
  }

  private async load(generation: number): Promise<void> {
    let enabled: boolean;
    let listed: TerminalInfo[] = [];
    const before = this.seq;
    try {
      enabled = (await this.deps.api.capability()).enabled;
      if (generation !== this.generation) return;
      if (enabled) listed = await this.deps.api.list();
    } catch (e) {
      if (generation !== this.generation) return;
      if (e instanceof TerminalApiError && e.code === "TERMINAL_DISABLED") {
        this.disable();
        this.schedulePoll(generation);
        return;
      }
      // Daemon unreachable: keep whatever tabs are remembered and ask again.
      this.retryTimer = this.deps.setTimer(() => {
        this.retryTimer = null;
        if (generation !== this.generation) return;
        this.starting = this.load(generation);
      }, RECONNECT_BACKOFF_MS[RECONNECT_BACKOFF_MS.length - 1]!);
      return;
    }
    if (generation !== this.generation) return;
    if (enabled) this.reconcile(listed, before);
    else this.disable();
    // On or off, the periodic check runs: while terminals are off it only
    // re-reads the capability, so turning them on shows up without a
    // reload, a focus change or the page being shown again.
    this.schedulePoll(generation);
  }

  private disable(): void {
    for (const key of [...this.runtimes.keys()]) this.release(key);
    this.set({ enabled: false, loaded: true, entries: [] });
  }

  // ---- user actions ----------------------------------------------------------

  /** A new shell in `project`; resolves with its key once it exists, or
   *  `null` when this page let go of it before the POST answered (a re-list
   *  showed it and it was closed — here or on another page). */
  async create(project: string, title?: string): Promise<string | null> {
    const size = this.lastFit ?? DEFAULT_SIZE;
    const generation = this.generation;
    let info: TerminalInfo;
    try {
      info = await this.deps.api.create(project, { ...(title ? { title } : {}), cols: size.cols, rows: size.rows });
    } catch (e) {
      this.noteDisabled(e);
      throw e;
    }
    if (generation !== this.generation) throw new Error("terminals were released");
    const key = this.register(info);
    if (!this.entry(key)) return null;
    this.touch(key);
    return key;
  }

  /** End the shell now and forget the tab. */
  async close(key: string): Promise<void> {
    const entry = this.entry(key);
    if (!entry) return;
    this.forget(key);
    if (endedOnServer(entry.ended)) return;
    this.over.set(key, null);
    try {
      await this.removeOnServer(entry);
    } catch (e) {
      // Still running: the next list shows it again (the error is reported).
      this.over.delete(key);
      throw e;
    }
    this.over.set(key, ++this.seq);
  }

  private async removeOnServer(entry: TerminalEntry): Promise<void> {
    try {
      await this.deps.api.remove(entry.project, entry.tid);
    } catch (e) {
      // Already gone (grace expired meanwhile) is what ending it wanted.
      if (e instanceof TerminalApiError && e.status === 404) return;
      throw e;
    }
  }

  /** A fresh shell in the same tab slot, with the same title. The old one
   *  ends first: an exited terminal still counts toward the caps, so at a
   *  full project creating first would always be refused. A failure stays
   *  on the tab (`restartError`). The new shell takes the screen and the
   *  keyboard only if the old one is still the terminal on screen when it
   *  answers — not after the user moved to another tab or project. */
  async restart(key: string): Promise<string> {
    const old = this.entry(key);
    if (!old) throw new Error("unknown terminal");
    const generation = this.generation;
    this.patch(key, { restartError: null });
    const restarting = this.runtimes.get(key);
    if (restarting) restarting.restarting = true;
    let info: TerminalInfo;
    try {
      if (!endedOnServer(old.ended)) await this.removeOnServer(old);
      info = await this.deps.api.create(old.project, {
        ...(old.userTitle ? { title: old.userTitle } : {}),
        cols: old.cols,
        rows: old.rows,
      });
    } catch (e) {
      this.noteDisabled(e);
      if (generation === this.generation) this.patch(key, { restartError: e });
      throw e;
    } finally {
      if (restarting) restarting.restarting = false;
    }
    if (generation !== this.generation || !this.entry(key)) throw new Error("terminals were released");
    const wasVisible = this.visibleKey === key;
    this.release(key);
    this.over.set(key, ++this.seq);
    const next = this.register(info, old);
    this.touch(next);
    if (wasVisible) {
      this.setVisible(next);
      this.focus(next);
    }
    return next;
  }

  /** Save a user title (`null` / blank clears it). */
  async rename(key: string, title: string | null): Promise<void> {
    const entry = this.entry(key);
    const rt = this.runtimes.get(key);
    if (!entry || !rt || entry.ended) return;
    let info: TerminalInfo;
    rt.renaming += 1;
    try {
      info = await this.deps.api.rename(entry.project, entry.tid, title);
    } catch (e) {
      // The terminal no longer exists (grace expired, ended elsewhere, the
      // daemon restarted): its tab goes, nothing to report.
      if (goneOnServer(e)) {
        if (this.entry(key)) this.forget(key);
        return;
      }
      this.noteDisabled(e);
      throw e;
    } finally {
      rt.renaming -= 1;
      rt.titleSeq = ++this.seq;
    }
    this.patch(key, { userTitle: userTitleOf(info) });
  }

  takeover(key: string): void {
    try {
      this.runtimes.get(key)?.socket?.sendControl({ type: "takeover" });
    } catch {
      // Send queue full (a very slow link): say so, as for typed input.
      this.patch(key, { inputRejectedAt: this.deps.now() });
    }
    this.touch(key);
  }

  /** Keyboard focus into the terminal (now, or once its view is ready and
   *  mounted in its pane). */
  focus(key: string): void {
    const rt = this.runtimes.get(key);
    if (!rt) return;
    this.touch(key);
    if (rt.view && this.entry(key)?.viewReady && rt.view.element.isConnected) rt.view.focus();
    else rt.focusWhenReady = true;
  }

  /** The pane mounted the view's element: a focus asked for earlier lands. */
  mounted(key: string): void {
    const rt = this.runtimes.get(key);
    if (!rt?.view || !rt.focusWhenReady || !rt.view.element.isConnected) return;
    rt.focusWhenReady = false;
    rt.view.focus();
  }

  /** The terminal on screen (`null` = none): it paints, the rest pause. */
  setVisible(key: string | null): void {
    const previous = this.visibleKey;
    this.visibleKey = key;
    if (previous && previous !== key) this.runtimes.get(previous)?.view?.setPaused(true);
    if (!key) return;
    const rt = this.runtimes.get(key);
    if (!rt?.view) return;
    rt.view.setPaused(false);
    this.touch(key);
    if (this.entry(key)?.you) rt.view.fit();
  }

  isVisible(key: string): boolean {
    return this.visibleKey === key;
  }

  /** What the view emits. While bytes are being written it is the
   *  terminal answering a query in them (device attributes, cursor
   *  position, colours, sizes): replayed output must not be answered again
   *  into the live shell, and only the controlling page answers at all.
   *  Mouse and focus reports likewise go out only from the controller —
   *  they never claim control or raise the refused-input notice. Anything
   *  else is the user typing. */
  private fromView(key: string, data: string | Uint8Array): void {
    const entry = this.entry(key);
    const rt = this.runtimes.get(key);
    if (!entry || !rt) return;
    const reply = rt.writing !== null;
    if (reply || isTerminalReport(data)) {
      if (!entry.you || rt.writing === "replay" || entry.ended || entry.status === "exited") return;
      try {
        rt.socket?.sendInput(data);
      } catch {
        // A reply that does not fit is dropped: it is not the user's input.
      }
      return;
    }
    this.input(key, data);
  }

  /** Text typed (or a mobile-toolbar key) for the shell. */
  input(key: string, data: string | Uint8Array): void {
    const entry = this.entry(key);
    const rt = this.runtimes.get(key);
    if (!entry || !rt) return;
    if (entry.ended || entry.status === "exited") return;
    // Another page holds control: the server would drop it. Say so (the
    // takeover banner is the way in) rather than swallow it.
    if (!entry.you && entry.held) {
      this.patch(key, { inputRejectedAt: this.deps.now() });
      return;
    }
    let payload = data;
    if (typeof payload === "string" && entry.ctrlLatched) {
      payload = ctrlChord(payload);
      this.patch(key, { ctrlLatched: false });
    }
    rt.lastUsed = this.deps.now();
    if (!rt.socket) {
      this.patch(key, { inputRejectedAt: this.deps.now() });
      return;
    }
    try {
      rt.socket.sendInput(payload);
    } catch {
      // Full send queue (RangeError) or a socket between reconnects: say so,
      // never drop silently, never retry on the user's behalf.
      this.patch(key, { inputRejectedAt: this.deps.now() });
    }
  }

  toggleCtrl(key: string): void {
    const entry = this.entry(key);
    if (entry) this.patch(key, { ctrlLatched: !entry.ctrlLatched });
  }

  dismissTruncated(key: string): void {
    this.patch(key, { truncated: false });
  }

  /** The user accepted (and copied) or dismissed an OSC 52 request. */
  resolveClipboard(key: string): void {
    this.patch(key, { clipboard: null });
  }

  clearInputRejected(key: string): void {
    this.patch(key, { inputRejectedAt: null });
  }

  /** The workspace saw the restart and moved the tab: drop the link. */
  settleReplacement(key: string): void {
    if (this.entry(key)?.replaces) this.patch(key, { replaces: null });
  }

  /** Reconnect every lost terminal now (back online / page shown). */
  retryNow(): void {
    for (const [key, rt] of this.runtimes) {
      if (rt.timer !== null && this.entry(key)?.link === "retrying") {
        this.deps.clearTimer(rt.timer);
        rt.timer = null;
        void this.reconnect(key);
      }
    }
  }

  // ---- internals -------------------------------------------------------------

  /** The one way a terminal joins this page — create, restart and re-list
   *  all come through here, idempotent by key: one terminal is one runtime,
   *  one view and one socket however many paths learn of it (a POST answered
   *  after a re-list already listed its shell reuses what the re-list set
   *  up). A terminal this page let go of (`over`) is not registered again,
   *  whoever reports it late. `replacing`: a restart's new shell takes that
   *  entry's slot and title order. Returns the terminal's key. */
  private register(info: TerminalInfo, replacing?: TerminalEntry): string {
    const key = terminalKey(info);
    if (!replacing && this.over.has(key)) return key;
    const known = this.entry(key);
    if (known && !replacing) return key;
    let entry = known ?? this.newEntry(info);
    let entries = this.snapshot.entries;
    if (replacing) {
      entry = { ...entry, order: replacing.order, replaces: replacing.key };
      entries = entries.filter((e) => e.key !== key);
      entries = entries.some((e) => e.key === replacing.key)
        ? entries.map((e) => (e.key === replacing.key ? entry : e))
        : [...entries, entry];
    } else {
      entries = [...entries, entry];
    }
    this.set({ ...this.snapshot, entries });
    if (!known) void this.attach(key);
    return key;
  }

  /** A new runtime (no view or socket yet) and the entry for it. */
  private newEntry(info: TerminalInfo): TerminalEntry {
    const key = terminalKey(info);
    this.runtimes.set(key, {
      view: null,
      socket: null,
      offset: 0,
      replayEnd: 0,
      attached: false,
      attempt: 0,
      lastAttemptFailed: false,
      timer: null,
      disposed: false,
      applyingServerSize: false,
      writing: null,
      seq: ++this.seq,
      focusWhenReady: false,
      lastUsed: 0,
      renaming: 0,
      titleSeq: 0,
      restarting: false,
      pane: EMPTY_PANE,
    });
    return {
      key,
      tid: info.tid,
      project: info.project,
      order: ++this.orderSeq,
      userTitle: userTitleOf(info),
      cwdName: null,
      cwdPath: null,
      status: info.status,
      exitCode: info.exit_code,
      signal: info.signal,
      link: "connecting",
      ended: null,
      you: false,
      held: false,
      cols: info.cols,
      rows: info.rows,
      truncated: false,
      phase: null,
      lastExitCode: null,
      clipboard: null,
      inputRejectedAt: null,
      ctrlLatched: false,
      viewReady: false,
      error: null,
      restartError: null,
      replaces: null,
    };
  }

  private touch(key: string): void {
    const rt = this.runtimes.get(key);
    if (rt) rt.lastUsed = this.deps.now();
  }

  private noteDisabled(e: unknown): void {
    if (e instanceof TerminalApiError && e.code === "TERMINAL_DISABLED") this.disable();
  }

  private loadView(): Promise<CreateTerminalView> {
    if (!this.viewFactory) {
      this.viewFactory = this.deps.loadView();
      // A failed chunk load may succeed on the next terminal.
      this.viewFactory.catch(() => {
        this.viewFactory = null;
      });
    }
    return this.viewFactory;
  }

  private async attach(key: string): Promise<void> {
    const rt = this.runtimes.get(key);
    if (!rt || rt.disposed) return;
    let create: CreateTerminalView;
    try {
      create = await this.loadView();
    } catch (e) {
      if (!rt.disposed) this.patch(key, { error: e instanceof Error ? e.message : String(e) });
      return;
    }
    const entry = this.entry(key);
    if (rt.disposed || !entry) return;
    const view = create({
      cols: entry.cols,
      rows: entry.rows,
      paused: this.visibleKey !== key,
      callbacks: {
        onData: (data) => this.fromView(key, data),
        onBinary: (data) => this.fromView(key, data),
        onResize: (cols, rows) => this.viewResized(key, cols, rows),
        onWorkingDirectory: (uri) => {
          const cwd = cwdFromOsc7(uri);
          const current = this.entry(key);
          if (current && (current.cwdName !== (cwd?.name ?? null) || current.cwdPath !== (cwd?.path ?? null))) {
            this.patch(key, { cwdName: cwd?.name ?? null, cwdPath: cwd?.path ?? null });
          }
        },
        onShellIntegration: (state) => {
          // `unknown` = a terminal reset, not a shell that reports OSC 133.
          const phase = state.phase === "unknown" ? null : state.phase;
          const current = this.entry(key);
          if (current && (current.phase !== phase || current.lastExitCode !== state.exitCode)) {
            this.patch(key, { phase, lastExitCode: state.exitCode });
          }
        },
        onClipboardWrite: (text) => {
          // A request replayed from before this page attached is history,
          // not something a program is asking now. (One emitted while this
          // page was disconnected arrives in the reconnect's gap replay and
          // is dropped too — acceptable: it is never written automatically
          // anyway, and the program can ask again.)
          if (rt.offset <= rt.replayEnd) return;
          // Keep the first pending request stable under the user's eyes.
          if (text && this.entry(key)?.clipboard === null) this.patch(key, { clipboard: text });
        },
        onSearchChange: (state) => {
          rt.pane = { ...rt.pane, search: state };
          this.emitPane(key);
        },
        onFindRequest: () => {
          rt.pane = { ...rt.pane, findRequests: rt.pane.findRequests + 1 };
          this.emitPane(key);
        },
      },
    });
    rt.view = view;
    try {
      await view.ready;
    } catch (e) {
      if (!rt.disposed) this.patch(key, { error: e instanceof Error ? e.message : String(e) });
      return;
    }
    if (rt.disposed) return;
    this.patch(key, { viewReady: true });
    this.mounted(key);
    this.connect(key, undefined);
  }

  private connect(key: string, since: number | undefined): void {
    const rt = this.runtimes.get(key);
    const entry = this.entry(key);
    if (!rt || rt.disposed || !entry || entry.ended) return;
    let reachedHello = false;
    const socket: TerminalSocket = this.deps.openSocket(this.deps.socketUrl(entry.project, entry.tid, since), {
      onOpen: () => {},
      onFrame: (frame) => {
        if (rt.socket !== socket) return;
        if (frame.type === "hello") reachedHello = true;
        this.onFrame(key, frame);
      },
      onOutput: (bytes) => {
        if (rt.socket !== socket) return;
        rt.offset += bytes.length;
        // The replay ends exactly at `hello.offset`; frames never straddle it.
        rt.writing = rt.offset <= rt.replayEnd ? "replay" : "live";
        try {
          rt.view?.write(bytes);
        } finally {
          rt.writing = null;
        }
      },
      onClose: ({ unsentInput }) => {
        if (rt.socket !== socket) return;
        rt.socket = null;
        if (unsentInput) this.patch(key, { inputRejectedAt: this.deps.now() });
        this.socketLost(key, reachedHello);
      },
    });
    rt.socket = socket;
    if (since === undefined) rt.offset = 0;
  }

  private onFrame(key: string, frame: ServerFrame): void {
    const rt = this.runtimes.get(key);
    const entry = this.entry(key);
    if (!rt || !entry) return;
    switch (frame.type) {
      case "hello":
        rt.replayEnd = frame.offset;
        rt.attached = true;
        rt.attempt = 0;
        rt.lastAttemptFailed = false;
        if (entry.link !== "open") this.patch(key, { link: "open" });
        return;
      case "size": {
        if (entry.cols !== frame.cols || entry.rows !== frame.rows) this.patch(key, { cols: frame.cols, rows: frame.rows });
        // The controlling page's grid follows its pane; everyone else shows
        // exactly the size the shell was given.
        if (!entry.you) this.applyServerSize(key, frame.cols, frame.rows);
        return;
      }
      case "control": {
        const gained = frame.you && !entry.you;
        if (entry.you !== frame.you || entry.held !== frame.held) this.patch(key, { you: frame.you, held: frame.held });
        rt.view?.setFollow(frame.you);
        if (!frame.you) this.applyServerSize(key, entry.cols, entry.rows);
        // In control and on screen: the shell gets this page's size (the
        // fit reports a changed grid through `viewResized`).
        else if (gained && this.visibleKey === key) rt.view?.fit();
        return;
      }
      case "reset":
        rt.view?.reset();
        rt.offset = frame.offset;
        if (entry.truncated !== frame.truncated) this.patch(key, { truncated: frame.truncated });
        return;
      case "exit":
        this.patch(key, { status: "exited", exitCode: frame.code, signal: frame.signal });
        return;
      case "closed":
        this.end(key, frame.reason);
        return;
    }
  }

  private applyServerSize(key: string, cols: number, rows: number): void {
    const rt = this.runtimes.get(key);
    if (!rt?.view) return;
    rt.applyingServerSize = true;
    try {
      rt.view.resize(cols, rows);
    } finally {
      rt.applyingServerSize = false;
    }
  }

  /** The view's grid changed (its pane resized while following). */
  private viewResized(key: string, cols: number, rows: number): void {
    const rt = this.runtimes.get(key);
    if (!rt || rt.applyingServerSize) return;
    if (this.visibleKey === key) this.lastFit = { cols, rows };
    this.sendSize(key, cols, rows);
  }

  private sendSize(key: string, cols: number, rows: number): void {
    const rt = this.runtimes.get(key);
    const entry = this.entry(key);
    if (!rt?.socket || !entry || !entry.you || this.visibleKey !== key) return;
    const id = `${cols}x${rows}`;
    if (this.lastSent.get(key) === id && entry.cols === cols && entry.rows === rows) return;
    // Never refused: a size waits in the socket's one slot for a full queue
    // to drain (the view reports it only once, when it changes).
    rt.socket.sendControl({ type: "resize", cols, rows });
    this.lastSent.set(key, id);
  }

  private end(key: string, reason: TerminalEndReason): void {
    const rt = this.runtimes.get(key);
    if (rt?.timer != null) {
      this.deps.clearTimer(rt.timer);
      rt.timer = null;
    }
    this.patch(key, { link: "ended", ended: reason, you: false, held: false });
  }

  private socketLost(key: string, reachedHello: boolean): void {
    const rt = this.runtimes.get(key);
    const entry = this.entry(key);
    if (!rt || rt.disposed || !entry || entry.ended) return;
    rt.lastAttemptFailed = !reachedHello;
    const delay = RECONNECT_BACKOFF_MS[Math.min(rt.attempt, RECONNECT_BACKOFF_MS.length - 1)]!;
    rt.attempt += 1;
    if (entry.link !== "retrying" || entry.you) this.patch(key, { link: "retrying", you: false });
    rt.timer = this.deps.setTimer(() => {
      rt.timer = null;
      void this.reconnect(key);
    }, delay);
  }

  private async reconnect(key: string): Promise<void> {
    const rt = this.runtimes.get(key);
    const entry = this.entry(key);
    if (!rt || rt.disposed || !entry || entry.ended) return;
    if (rt.lastAttemptFailed) {
      // A refused handshake says nothing about why; the list does. A
      // terminal no longer listed (grace expired, daemon restarted) is over.
      let listed: TerminalInfo[];
      try {
        listed = await this.deps.api.list();
      } catch (e) {
        if (e instanceof TerminalApiError && e.code === "TERMINAL_DISABLED") {
          this.disable();
          return;
        }
        // Daemon unreachable: keep backing off.
        this.socketLost(key, false);
        return;
      }
      if (rt.disposed) return;
      if (!listed.some((info) => terminalKey(info) === key)) {
        this.end(key, "gone");
        return;
      }
    }
    this.connect(key, rt.attached ? rt.offset : undefined);
  }

  /** Let go of a terminal that is over and drop its tab. */
  private forget(key: string): void {
    this.release(key);
    this.over.set(key, ++this.seq);
    this.set({ ...this.snapshot, entries: this.snapshot.entries.filter((entry) => entry.key !== key) });
  }

  /** Tear down the view and socket; the entry itself is the caller's. */
  private release(key: string): void {
    const rt = this.runtimes.get(key);
    if (!rt) return;
    rt.disposed = true;
    if (rt.timer !== null) this.deps.clearTimer(rt.timer);
    rt.timer = null;
    const socket = rt.socket;
    rt.socket = null;
    socket?.close();
    rt.view?.destroy();
    rt.view = null;
    this.runtimes.delete(key);
    this.lastSent.delete(key);
    this.paneListeners.delete(key);
    if (this.visibleKey === key) this.visibleKey = null;
  }

  private patch(key: string, partial: Partial<TerminalEntry>): void {
    let changed = false;
    const entries = this.snapshot.entries.map((entry) => {
      if (entry.key !== key) return entry;
      changed = true;
      return { ...entry, ...partial };
    });
    if (changed) this.set({ ...this.snapshot, entries });
  }

  private set(next: TerminalStoreSnapshot): void {
    this.snapshot = next;
    for (const listener of [...this.listeners]) listener();
  }

  private emitPane(key: string): void {
    for (const listener of [...(this.paneListeners.get(key) ?? [])]) listener();
  }
}
