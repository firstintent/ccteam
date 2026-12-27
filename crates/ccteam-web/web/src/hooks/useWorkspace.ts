// The unified right workspace's live state, owned by ChatConsole — above the
// per-sid `SessionView` (which remounts on every session switch) and outside
// the view switch, so the workspace and what it hosts survive session, view
// and project changes. Model + rules live in `lib/workspaceState.ts`.
//
// Content is held by whoever owns its lifetime:
//   · Files    — per project, mounted by the workspace frame itself; SessionView
//                only publishes the turn-boundary refresh signal and chat file
//                links through the small `files` store below.
//   · Context  — per sid: SessionView renders its SessionInfoPanel into the
//                workspace's context slot through a portal (`contextSlot`).
//   · Terminal — per identity: one `TerminalStore` (instances, sockets, tab
//                state) per signed-in identity lives here. Terminal tabs of
//                the project on screen follow the store's live terminals.
//
// SessionView reaches all of it through `useWorkspace()`; without a provider
// (a standalone render) it gets null and its header buttons do nothing.

import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useMemo,
  useReducer,
  useRef,
  useState,
  useSyncExternalStore,
  type RefObject,
} from "react";

import type { FileTarget } from "../lib/filesApi";
import type { Lang } from "../lib/i18n";
import { terminalApi, terminalErrorText, terminalSocketUrl } from "../lib/terminalApi";
import {
  dirName,
  isTerminalHotkey,
  terminalHotkeyAction,
  terminalKeyOfTab,
  terminalTabId,
  terminalTitles,
} from "../lib/terminalModel";
import { openTerminalSocket } from "../lib/terminalSocket";
import { TerminalStore, type TerminalStoreDeps, type TerminalStoreSnapshot } from "../lib/terminalStore";
import { toastBus } from "../lib/toastBus";
import {
  CONTEXT_TAB,
  EMPTY_WORKSPACE,
  FILES_TAB,
  WORKSPACE_NARROW_PX,
  readWorkspaceRecord,
  workspaceOpen,
  workspaceReducer,
  workspaceRecordKey,
  writeWorkspaceRecord,
  type WorkspaceState,
  type WorkspaceTab,
  type WorkspaceTabKind,
} from "../lib/workspaceState";

// ---- Files inputs published by the session on screen -----------------------

/** A chat file link followed in a session of `project` (object identity =
 *  one navigation). It belongs to that project's Files pane only, and is
 *  dropped once the workspace moves to another project — a pane mounted
 *  later never replays it. */
export interface WorkspaceFileLink {
  project: string;
  target: FileTarget;
}

export interface WorkspaceFilesInput {
  /** Identity of the newest turn-ending frame of the session on screen: a
   *  change re-reads the tree and the open file. */
  refreshKey: string | null;
  /** The last chat file link followed, not yet superseded by a project
   *  switch. */
  link: WorkspaceFileLink | null;
}

export interface WorkspaceFilesStore {
  get(): WorkspaceFilesInput;
  subscribe(listener: () => void): () => void;
  set(patch: Partial<WorkspaceFilesInput>): void;
}

/** An external store, so a turn boundary re-renders the Files pane only —
 *  not the whole shell (sidebar, view) a state lift into ChatConsole would. */
export function createWorkspaceFilesStore(): WorkspaceFilesStore {
  let snapshot: WorkspaceFilesInput = { refreshKey: null, link: null };
  const listeners = new Set<() => void>();
  return {
    get: () => snapshot,
    subscribe(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    set(patch) {
      const next = { ...snapshot, ...patch };
      if (next.refreshKey === snapshot.refreshKey && next.link === snapshot.link) return;
      snapshot = next;
      for (const listener of listeners) listener();
    },
  };
}

// ---- the API SessionView consumes ---------------------------------------------

export type FixedTabKind = "files" | "context";

export interface WorkspaceApi {
  state: WorkspaceState;
  /** On screen right now: a session page of the project the tabs belong to,
   *  with an active tab the user has not hidden. */
  shown: boolean;
  /** Where SessionView portals its per-sid SessionInfoPanel (null until mounted). */
  contextSlot: HTMLElement | null;
  /** Header buttons: show the tab (focus moves in), or hide the workspace
   *  when that tab is already on screen. */
  toggle(kind: FixedTabKind): void;
  /** A chat file link: open Files at the target. */
  openFile(target: FileTarget): void;
  /** The session's newest turn boundary (Files refreshes on change). */
  publishRefresh(key: string): void;
  /** Project terminals are offered for the project on screen. */
  terminalsAvailable: boolean;
  /** The terminal header button: bring up this project's last-used terminal
   *  (or a new one), or hide the workspace when a terminal is on screen. */
  toggleTerminal(): void;
}

export const WorkspaceContext = createContext<WorkspaceApi | null>(null);

export function useWorkspace(): WorkspaceApi | null {
  return useContext(WorkspaceContext);
}

/** The attribute SessionView's header buttons carry
 *  (`data-workspace-toggle="files"`), so closing a pane can hand keyboard
 *  focus back to the button that opens it. */
const WORKSPACE_TOGGLE_ATTR = "data-workspace-toggle";

const FIXED_TABS: Record<FixedTabKind, WorkspaceTab> = { files: FILES_TAB, context: CONTEXT_TAB };

function storage(): Storage | null {
  return typeof localStorage === "undefined" ? null : localStorage;
}

const terminalTab = (key: string): WorkspaceTab => ({ id: terminalTabId(key), kind: "terminal" });

const NO_PATHS: Record<string, string> = {};

function terminalStoreDeps(): TerminalStoreDeps {
  return {
    api: terminalApi,
    socketUrl: terminalSocketUrl,
    openSocket: (url, handlers) => openTerminalSocket(url, handlers),
    loadView: () => import("../components/terminal/terminalView").then((module) => module.createTerminalView),
    setTimer: (fn, ms) => setTimeout(fn, ms),
    clearTimer: (handle) => clearTimeout(handle as ReturnType<typeof setTimeout>),
    now: () => Date.now(),
  };
}

/** Where focus goes when the workspace hides: a header toggle, or (Ctrl+`
 *  from inside a terminal) the chat composer. */
type FocusReturn = WorkspaceTabKind | "composer";

// ---- the controller ChatConsole owns ----------------------------------------------

export interface WorkspaceController {
  api: WorkspaceApi;
  state: WorkspaceState;
  shown: boolean;
  /** The split is phone-narrow: the workspace is a full-screen overlay. */
  narrow: boolean;
  files: WorkspaceFilesStore;
  /** The identity's terminals (instances, sockets, tab state). */
  terminals: TerminalStore;
  terminalSnapshot: TerminalStoreSnapshot;
  /** Tab title per terminal key. */
  terminalTitles: Map<string, string>;
  /** Terminals offered in the project on screen (capability on, local). */
  terminalsAvailable: boolean;
  /** The `[main view | workspace]` split element (measured for `narrow`). */
  hostRef: RefObject<HTMLDivElement | null>;
  setContextSlot(element: HTMLElement | null): void;
  activate(id: string): void;
  /** Close a tab; keyboard focus returns to the button that reopens it. A
   *  terminal tab's shell ends right away. */
  close(tab: WorkspaceTab): void;
  /** Hide the workspace (Escape / the collapse button); focus returns to the
   *  active tab's header button. */
  collapse(): void;
  maximize(on: boolean): void;
  /** `+`: a new shell in the project on screen. */
  newTerminal(): void;
  /** A fresh shell in an exited terminal's tab slot. */
  restartTerminal(key: string): void;
  renameTerminal(key: string, title: string): void;
}

export function useWorkspaceController({
  onSessionPage,
  sid = null,
  project,
  identity,
  projectPaths = NO_PATHS,
  projectHost = "local",
  lang = "zh",
}: {
  /** A session page is on screen (the workspace only shows there). */
  onSessionPage: boolean;
  /** The session on screen (a new one steps a phone overlay aside). */
  sid?: string | null;
  /** That session's project (`null` while unknown — e.g. a session created
   *  from Home before the rail has listed it: the workspace keeps what it
   *  shows and hides until the project is known). */
  project: string | null;
  /** `/api/v1/me` id — half of the per-project memory key. */
  identity: string | null;
  /** Project root per slug (a terminal's default title is its dir name). */
  projectPaths?: Record<string, string>;
  /** The project's host; terminals exist on the local host only. */
  projectHost?: string;
  lang?: Lang;
}): WorkspaceController {
  const [state, dispatch] = useReducer(workspaceReducer, EMPTY_WORKSPACE);
  const [files] = useState(createWorkspaceFilesStore);
  const [contextSlot, setContextSlot] = useState<HTMLElement | null>(null);
  const [narrow, setNarrow] = useState(false);
  const narrowRef = useRef(false);
  const hostRef = useRef<HTMLDivElement | null>(null);

  // Docked vs overlay follows the split's own width (a tablet with the
  // sidebar open folds like a phone). Measured before the first paint; a
  // zero width means "not laid out" (hidden / jsdom), never "narrow".
  useLayoutEffect(() => {
    const host = hostRef.current;
    if (!host) return;
    const apply = (width: number) => {
      if (width <= 0) return;
      narrowRef.current = width <= WORKSPACE_NARROW_PX;
      setNarrow(narrowRef.current);
    };
    apply(host.clientWidth);
    const Observer = host.ownerDocument.defaultView?.ResizeObserver;
    if (!Observer) return;
    const observer = new Observer(() => apply(host.clientWidth));
    observer.observe(host);
    return () => observer.disconnect();
  }, []);

  // Per identity × project memory: entering another project's session swaps
  // in that project's tabs; switching sessions inside a project, or leaving
  // for Home / Settings, keeps everything (the frame stays mounted, hidden).
  const restoredFor = useRef<{ identity: string | null; project: string | null } | null>(null);
  useEffect(() => {
    if (!onSessionPage) return;
    const previous = restoredFor.current;
    // A transient unknown project keeps the last one (and its Files pane).
    if (project === null && previous !== null) return;
    if (previous && previous.identity === identity && previous.project === project) return;
    restoredFor.current = { identity, project };
    const key = identity && project ? workspaceRecordKey(identity, project) : null;
    dispatch({
      type: "restore",
      project,
      record: key ? readWorkspaceRecord(storage(), key) : null,
      narrow: narrowRef.current,
      // The identity or the project just arrived for the page already on
      // screen: what the user did meanwhile stays, the memory joins it.
      keep:
        previous !== null &&
        (previous.project === null || (previous.identity === null && previous.project === project)),
    });
  }, [onSessionPage, project, identity]);

  // Every session coming on screen is visible: the phone overlay and a
  // desktop maximize step aside for it.
  useEffect(() => {
    if (onSessionPage) dispatch({ type: "sessionShown", narrow: narrowRef.current });
  }, [onSessionPage, sid]);

  useEffect(() => {
    if (!state.dirty || !identity || !state.project) return;
    writeWorkspaceRecord(storage(), workspaceRecordKey(identity, state.project), state);
  }, [state, identity]);

  // ---- terminals: one store per signed-in identity ---------------------------
  // A new identity gets a fresh store (derived during render, the React way
  // to reset state on a prop change); the effect attaches and lets go.
  const [owned, setOwned] = useState(() => ({ identity, store: new TerminalStore(terminalStoreDeps()) }));
  if (owned.identity !== identity) setOwned({ identity, store: new TerminalStore(terminalStoreDeps()) });
  const terminals = owned.store;
  useEffect(() => {
    if (!identity) return;
    void terminals.start();
    // Back online / shown again / focused: reconnect lost sockets now and
    // re-read the list (the store also re-reads it on a timer).
    const wake = () => {
      terminals.retryNow();
      void terminals.refresh();
    };
    const onVisibility = () => {
      if (document.visibilityState === "visible") wake();
    };
    window.addEventListener("online", wake);
    window.addEventListener("focus", wake);
    document.addEventListener("visibilitychange", onVisibility);
    return () => {
      window.removeEventListener("online", wake);
      window.removeEventListener("focus", wake);
      document.removeEventListener("visibilitychange", onVisibility);
      terminals.stop();
    };
  }, [identity, terminals]);
  const terminalSnapshot = useSyncExternalStore(terminals.subscribe, terminals.getSnapshot, terminals.getSnapshot);
  const terminalsAvailable = terminalSnapshot.enabled && !!project && projectHost === "local";

  // Terminal tabs of the project on screen = its live terminals (a restarted
  // one keeps its slot). Before the first list arrives the remembered tabs
  // stay as they are.
  useEffect(() => {
    if (!terminalSnapshot.loaded) return;
    const mine = terminalSnapshot.enabled
      ? terminalSnapshot.entries.filter((entry) => entry.project === state.project)
      : [];
    const replaced: Record<string, string> = {};
    for (const entry of mine) {
      if (entry.replaces) replaced[terminalTabId(entry.replaces)] = terminalTabId(entry.key);
    }
    dispatch({ type: "syncTerminals", ids: mine.map((entry) => terminalTabId(entry.key)), replaced });
    for (const entry of mine) if (entry.replaces) terminals.settleReplacement(entry.key);
  }, [terminalSnapshot, state.project, terminals]);

  const projectDir = useCallback(
    (slug: string) => dirName(projectPaths[slug]) ?? slug,
    [projectPaths],
  );
  const titles = useMemo(
    () => terminalTitles(terminalSnapshot.entries, projectDir),
    [terminalSnapshot.entries, projectDir],
  );

  // Focus hand-back runs after the commit that hides the pane, so a button
  // that was inside a maximized-away main view is focusable again.
  const returnFocus = useRef<FocusReturn | null>(null);
  useEffect(() => {
    const target = returnFocus.current;
    if (!target) return;
    returnFocus.current = null;
    if (target === "composer") {
      hostRef.current?.querySelector<HTMLElement>(".main-view [data-chat-composer]")?.focus();
      return;
    }
    const toggle = document.querySelector<HTMLElement>(`[${WORKSPACE_TOGGLE_ATTR}="${target}"]`);
    toggle?.focus();
    if (toggle && document.activeElement === toggle) return;
    // The button is out of reach (the workspace is still maximized over the
    // main view): keep focus in the workspace, on the tab now showing.
    hostRef.current?.querySelector<HTMLElement>('.ws-tab.active [role="tab"]')?.focus();
  });

  const shown = onSessionPage && state.project === project && workspaceOpen(state);
  const activeKind = state.tabs.find((tab) => tab.id === state.active)?.kind ?? null;
  const visibleTerminal = shown && state.active ? terminalKeyOfTab(state.active) : null;

  // Only the terminal on screen paints; the others keep parsing, paused.
  useEffect(() => {
    terminals.setVisible(visibleTerminal);
  }, [terminals, visibleTerminal]);

  const say = useCallback((error: unknown) => toastBus.handler?.error(terminalErrorText(lang, error)), [lang]);

  const showTerminal = useCallback(
    (key: string) => {
      dispatch({ type: "open", tab: terminalTab(key) });
      terminals.focus(key);
    },
    [terminals],
  );

  // The new shell belongs to `slug` whatever is on screen when the POST
  // answers: its tab opens (and the workspace moves focus into it) only if
  // the workspace still holds that project's tabs; otherwise it waits there
  // for that project to come back. A shell closed before it answered
  // (`null`) opens nothing.
  const createTerminal = useCallback(
    (slug: string) => {
      terminals.create(slug).then((key) => {
        if (key) dispatch({ type: "open", tab: terminalTab(key), project: slug });
      }, say);
    },
    [terminals, say],
  );

  /** The project's last-used terminal on screen, or a new one. */
  const openTerminal = useCallback(() => {
    if (!project || !terminalsAvailable) return;
    const existing = terminals.pick(project);
    if (existing) showTerminal(existing.key);
    else createTerminal(project);
  }, [project, terminalsAvailable, terminals, showTerminal, createTerminal]);

  const toggleTerminal = useCallback(() => {
    if (shown && activeKind === "terminal") {
      returnFocus.current = "terminal";
      dispatch({ type: "collapse" });
      return;
    }
    openTerminal();
  }, [shown, activeKind, openTerminal]);

  // Ctrl+` on every platform. Listened for in the capture phase on the
  // window, so it wins over the terminal itself (which keeps every other
  // key for the shell) and over any page shortcut.
  const hotkey = useRef<() => boolean>(() => false);
  useEffect(() => {
    hotkey.current = () => {
      if (!onSessionPage || !terminalsAvailable) return false;
      const focused = terminals.focusedKey() !== null;
      const action = terminalHotkeyAction({ visible: visibleTerminal !== null, focused });
      if (action === "collapse") {
        returnFocus.current = "composer";
        dispatch({ type: "collapse" });
      } else if (action === "focus" && visibleTerminal) terminals.focus(visibleTerminal);
      else openTerminal();
      return true;
    };
  });
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (!isTerminalHotkey(event) || event.repeat) return;
      if (!hotkey.current()) return;
      event.preventDefault();
      event.stopPropagation();
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, []);

  const toggle = useCallback((kind: FixedTabKind) => dispatch({ type: "toggle", tab: FIXED_TABS[kind] }), []);
  const openFile = useCallback(
    (target: FileTarget) => {
      if (!project) return;
      files.set({ link: { project, target } });
      dispatch({ type: "open", tab: FILES_TAB });
    },
    [files, project],
  );
  const publishRefresh = useCallback((key: string) => files.set({ refreshKey: key }), [files]);
  const activate = useCallback((id: string) => dispatch({ type: "activate", id }), []);
  const close = useCallback(
    (tab: WorkspaceTab) => {
      returnFocus.current = tab.kind;
      dispatch({ type: "close", id: tab.id });
      const key = tab.kind === "terminal" ? terminalKeyOfTab(tab.id) : null;
      if (key) terminals.close(key).catch(say);
    },
    [terminals, say],
  );
  const collapse = useCallback(() => {
    returnFocus.current = activeKind;
    dispatch({ type: "collapse" });
  }, [activeKind]);
  const maximize = useCallback((on: boolean) => dispatch({ type: "maximize", on }), []);
  const newTerminal = useCallback(() => {
    if (state.project && terminalsAvailable) createTerminal(state.project);
  }, [state.project, terminalsAvailable, createTerminal]);
  const restartTerminal = useCallback(
    (key: string) => {
      // The new shell stays in its own project; the store moves the screen
      // and the focus to it only if the old one is still on screen when it
      // answers. A failure is shown on the tab itself (`restartError`).
      terminals.restart(key).catch(() => {});
    },
    [terminals],
  );
  const renameTerminal = useCallback(
    (key: string, title: string) => {
      terminals.rename(key, title).catch(say);
    },
    [terminals, say],
  );

  const api = useMemo<WorkspaceApi>(
    () => ({ state, shown, contextSlot, toggle, openFile, publishRefresh, terminalsAvailable, toggleTerminal }),
    [state, shown, contextSlot, toggle, openFile, publishRefresh, terminalsAvailable, toggleTerminal],
  );

  return {
    api,
    state,
    shown,
    narrow,
    files,
    terminals,
    terminalSnapshot,
    terminalTitles: titles,
    terminalsAvailable,
    hostRef,
    setContextSlot,
    activate,
    close,
    collapse,
    maximize,
    newTerminal,
    restartTerminal,
    renameTerminal,
  };
}
