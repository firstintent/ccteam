// #251 — the terminal store against fakes (API, sockets, views, timers):
// attach-all with inactive views paused, single controller and takeover,
// offset-based reconnect, truncation notice, end reasons, exit + restart in
// place, rename, close, refused input, OSC 52 handling, lazy view loading.

import { describe, expect, it } from "vitest";

import { TerminalApiError, type TerminalApi, type TerminalInfo } from "./terminalApi";
import { terminalKey, type TerminalViewCallbacks, type TerminalViewHandle, type TerminalViewOptions } from "./terminalModel";
import {
  openTerminalSocket,
  type ClientFrame,
  type ServerFrame,
  type TerminalSocket,
  type TerminalSocketHandlers,
  type WebSocketLike,
} from "./terminalSocket";
import { RECONNECT_BACKOFF_MS, RELIST_EVERY_MS, TerminalStore, isTerminalReport, type TerminalStoreDeps } from "./terminalStore";

const info = (tid: string, project = "alpha", extra: Partial<TerminalInfo> = {}): TerminalInfo => ({
  tid,
  project,
  title: null,
  status: "running",
  exit_code: null,
  signal: null,
  created_at: `2026-12-14T00:00:0${tid.slice(1)}Z`,
  connected_clients: 0,
  cols: 80,
  rows: 24,
  ...extra,
});
const keyOf = (t: TerminalInfo) => terminalKey(t);

class FakeSocket implements TerminalSocket {
  inputs: (string | Uint8Array)[] = [];
  controls: ClientFrame[] = [];
  closed = false;
  refuse = false;
  constructor(
    readonly url: string,
    readonly handlers: TerminalSocketHandlers,
  ) {}
  sendInput(data: string | Uint8Array) {
    if (this.refuse) throw new RangeError("full");
    this.inputs.push(data);
  }
  sendControl(frame: ClientFrame) {
    this.controls.push(frame);
  }
  close() {
    this.closed = true;
    this.handlers.onClose({ unsentInput: false });
  }
  get bufferedAmount() {
    return 0;
  }
  frame(frame: ServerFrame) {
    this.handlers.onFrame(frame);
  }
  output(text: string) {
    this.handlers.onOutput(new TextEncoder().encode(text));
  }
  attach(opts: { you?: boolean; held?: boolean; offset?: number; cols?: number; rows?: number } = {}) {
    this.frame({ type: "hello", offset: opts.offset ?? 0 });
    this.frame({ type: "size", cols: opts.cols ?? 80, rows: opts.rows ?? 24 });
    this.frame({ type: "control", you: opts.you ?? true, held: opts.held ?? true });
  }
  lost(unsentInput = false) {
    this.handlers.onClose({ unsentInput });
  }
}

class FakeView implements TerminalViewHandle {
  element = { isConnected: true } as unknown as HTMLElement;
  ready = Promise.resolve();
  writes: string[] = [];
  resets = 0;
  size: [number, number];
  follow = true;
  paused: boolean;
  focused = 0;
  fits = 0;
  destroyed = false;
  readonly callbacks: TerminalViewCallbacks;
  constructor(options: TerminalViewOptions) {
    this.size = [options.cols, options.rows];
    this.paused = options.paused;
    this.callbacks = options.callbacks;
  }
  /** What the terminal answers while parsing a write (a query reply). */
  reply: string | null = null;
  write(data: Uint8Array | string) {
    this.writes.push(typeof data === "string" ? data : new TextDecoder().decode(data));
    if (this.reply) this.callbacks.onData(this.reply);
  }
  reset() {
    this.resets++;
  }
  resize(cols: number, rows: number) {
    if (this.size[0] === cols && this.size[1] === rows) return;
    this.size = [cols, rows];
    this.callbacks.onResize(cols, rows);
  }
  setFollow(follow: boolean) {
    this.follow = follow;
  }
  /** What the pane measures. */
  pane: [number, number] = [120, 40];
  /** Like WTerm: the grid follows the pane, and a resize is reported only
   *  when the size changes. */
  fit() {
    this.fits++;
    if (this.follow) this.resize(...this.pane);
  }
  setPaused(paused: boolean) {
    this.paused = paused;
  }
  focus() {
    this.focused++;
  }
  hasFocus() {
    return false;
  }
  search() {}
  findNext() {}
  findPrevious() {}
  clearSearch() {}
  scrollToPrompt() {
    return false;
  }
  destroy() {
    this.destroyed = true;
  }
}

function setup(listed: TerminalInfo[] = [], enabled = true) {
  const calls: string[] = [];
  let listGate: Promise<void> | null = null;
  let createGate: Promise<void> | null = null;
  let removeGate: Promise<void> | null = null;
  let created = 10;
  let createFails: Error | null = null;
  let renameFails: Error | null = null;
  let capabilityReads = 0;
  let removeFails: Error | null = null;
  const api: TerminalApi = {
    capability: async () => {
      capabilityReads++;
      return { enabled, reason: enabled ? null : "disabled" };
    },
    list: async () => {
      calls.push("list");
      const snapshot = listed;
      if (listGate) await listGate;
      return snapshot;
    },
    create: async (slug, body) => {
      calls.push(`create ${slug} ${JSON.stringify(body)}`);
      if (createFails) throw createFails;
      const made = info(`t${++created}`, slug, { title: body.title ?? null, cols: body.cols ?? 80, rows: body.rows ?? 24 });
      listed = [...listed, made];
      // The shell exists (and is listed) before the response arrives.
      if (createGate) await createGate;
      return made;
    },
    rename: async (slug, tid, title) => {
      calls.push(`rename ${slug} ${tid} ${title}`);
      if (renameFails) throw renameFails;
      listed = listed.map((t) => (t.tid === tid ? { ...t, title: title ?? null } : t));
      return info(tid, slug, { title: title ?? null });
    },
    remove: async (slug, tid) => {
      calls.push(`remove ${slug} ${tid}`);
      if (removeFails) throw removeFails;
      // Still listed until the server has ended it.
      if (removeGate) await removeGate;
      listed = listed.filter((t) => t.tid !== tid);
    },
  };
  const sockets: FakeSocket[] = [];
  const views: FakeView[] = [];
  const timers: { fn: () => void; ms: number }[] = [];
  let loads = 0;
  let now = 1000;
  const store = new TerminalStore({
    api,
    socketUrl: (project, tid, since) => `ws://x/ws/${project}/terminals/${tid}${since === undefined ? "" : `?since=${since}`}`,
    openSocket: (url, handlers) => {
      const socket = new FakeSocket(url, handlers);
      sockets.push(socket);
      return socket;
    },
    loadView: async () => {
      loads++;
      return (options) => {
        const view = new FakeView(options);
        views.push(view);
        return view;
      };
    },
    setTimer: (fn, ms) => {
      const timer = { fn, ms };
      timers.push(timer);
      return timer;
    },
    clearTimer: (handle) => {
      const index = timers.indexOf(handle as { fn: () => void; ms: number });
      if (index >= 0) timers.splice(index, 1);
    },
    now: () => ++now,
  });
  const settle = async () => {
    for (let i = 0; i < 10; i++) await Promise.resolve();
  };
  const fire = async (ms?: number) => {
    const index = ms === undefined ? 0 : timers.findIndex((timer) => timer.ms === ms);
    const [timer] = index >= 0 ? timers.splice(index, 1) : [];
    timer?.fn();
    await settle();
    return timer;
  };
  /** Fire the next reconnect / retry timer (not the periodic re-list). */
  const fireRetry = async () => {
    const index = timers.findIndex((timer) => timer.ms !== RELIST_EVERY_MS);
    const [timer] = index >= 0 ? timers.splice(index, 1) : [];
    timer?.fn();
    await settle();
    return timer;
  };
  const retries = () => timers.filter((timer) => timer.ms !== RELIST_EVERY_MS);
  return {
    store,
    calls,
    sockets,
    views,
    timers,
    fire,
    fireRetry,
    retries,
    settle,
    loads: () => loads,
    capabilityReads: () => capabilityReads,
    setEnabled: (on: boolean) => {
      enabled = on;
    },
    setListed: (next: TerminalInfo[]) => {
      listed = next;
    },
    holdList: () => {
      let release: () => void = () => {};
      listGate = new Promise<void>((resolve) => {
        release = () => {
          listGate = null;
          resolve();
        };
      });
      return () => release();
    },
    holdCreate: () => {
      let release: () => void = () => {};
      createGate = new Promise<void>((resolve) => {
        release = () => {
          createGate = null;
          resolve();
        };
      });
      return () => release();
    },
    holdRemove: () => {
      let release: () => void = () => {};
      removeGate = new Promise<void>((resolve) => {
        release = () => {
          removeGate = null;
          resolve();
        };
      });
      return () => release();
    },
    failCreate: (error: Error | null) => {
      createFails = error;
    },
    failRename: (error: Error | null) => {
      renameFails = error;
    },
    failRemove: (error: Error | null) => {
      removeFails = error;
    },
  };
}

describe("terminal store", () => {
  it("capability off: nothing listed, nothing loaded, tabs may reconcile", async () => {
    const h = setup([info("t1")], false);
    await h.store.start();
    expect(h.store.getSnapshot()).toMatchObject({ enabled: false, loaded: true, entries: [] });
    expect(h.calls).toEqual([]);
    expect(h.loads()).toBe(0);
  });

  it("capability off at start: the periodic check still runs (capability only) and notices terminals turned on", async () => {
    const t = info("t1");
    const h = setup([t], false);
    await h.store.start();
    const polls = () => h.timers.filter((timer) => timer.ms === RELIST_EVERY_MS);
    expect(polls()).toHaveLength(1);
    await h.fire(RELIST_EVERY_MS);
    expect(h.capabilityReads()).toBe(2);
    expect(h.calls).toEqual([]); // nothing listed while off
    expect(polls()).toHaveLength(1);
    h.setEnabled(true);
    await h.fire(RELIST_EVERY_MS);
    await h.settle();
    expect(h.store.getSnapshot()).toMatchObject({ enabled: true, loaded: true });
    expect(h.store.getSnapshot().entries.map((e) => e.key)).toEqual([keyOf(t)]);
    expect(h.sockets).toHaveLength(1);
    expect(polls()).toHaveLength(1);
  });

  it("no live terminals: the WTerm module is not loaded until one is opened", async () => {
    const h = setup([]);
    await h.store.start();
    expect(h.store.getSnapshot()).toMatchObject({ enabled: true, loaded: true, entries: [] });
    expect(h.loads()).toBe(0);
    await h.store.create("alpha");
    await h.settle();
    expect(h.loads()).toBe(1);
    expect(h.sockets).toHaveLength(1);
  });

  it("attaches to every live terminal of the identity; only the visible one paints", async () => {
    const a = info("t1", "alpha");
    const b = info("t2", "beta");
    const h = setup([a, b]);
    await h.store.start();
    await h.settle();
    expect(h.store.getSnapshot().entries.map((e) => e.key)).toEqual([keyOf(a), keyOf(b)]);
    expect(h.sockets.map((s) => s.url)).toEqual(["ws://x/ws/alpha/terminals/t1", "ws://x/ws/beta/terminals/t2"]);
    expect(h.views.map((v) => v.paused)).toEqual([true, true]);
    h.store.setVisible(keyOf(b));
    expect(h.views.map((v) => v.paused)).toEqual([true, false]);
    h.store.setVisible(keyOf(a));
    expect(h.views.map((v) => v.paused)).toEqual([false, true]);
    h.store.setVisible(null);
    expect(h.views.map((v) => v.paused)).toEqual([true, true]);
  });

  it("the controlling page sizes the shell to its pane; a read-only page shows the server size", async () => {
    const t = info("t1");
    const h = setup([t]);
    await h.store.start();
    await h.settle();
    const [socket] = h.sockets;
    const [view] = h.views;
    h.store.setVisible(keyOf(t));
    socket!.attach({ you: false, held: true, cols: 90, rows: 30 });
    expect(view!.size).toEqual([90, 30]);
    expect(view!.follow).toBe(false);
    expect(socket!.controls).toEqual([]);
    // Read-only: typing is refused visibly (the server would drop it).
    view!.callbacks.onData("ls\r");
    expect(socket!.inputs).toEqual([]);
    expect(h.store.entry(keyOf(t))!.inputRejectedAt).not.toBeNull();

    // Take over: the server grants control; this page sends its pane's size.
    h.store.takeover(keyOf(t));
    expect(socket!.controls).toEqual([{ type: "takeover" }]);
    socket!.frame({ type: "control", you: true, held: true });
    expect(view!.follow).toBe(true);
    expect(socket!.controls.at(-1)).toEqual({ type: "resize", cols: 120, rows: 40 });
    socket!.frame({ type: "size", cols: 120, rows: 40 });
    view!.callbacks.onData("ls\r");
    expect(socket!.inputs).toEqual(["ls\r"]);

    // Another page took it: back to the server's size, nothing echoed back.
    const sent = socket!.controls.length;
    socket!.frame({ type: "control", you: false, held: true });
    socket!.frame({ type: "size", cols: 70, rows: 20 });
    expect(view!.size).toEqual([70, 20]);
    expect(socket!.controls).toHaveLength(sent);
  });

  it("on a slow link a full send queue refuses input and a takeover, never a size: the newest goes out once it drains", async () => {
    const t = info("t1");
    const h = setup([t]);
    // The real socket wrapper over a link whose own buffer can back up.
    class SlowLink implements WebSocketLike {
      binaryType = "blob";
      readyState = 0;
      bufferedAmount = 0;
      sent: string[] = [];
      onopen: ((event: unknown) => void) | null = null;
      onmessage: ((event: { data: unknown }) => void) | null = null;
      onclose: ((event: unknown) => void) | null = null;
      onerror: ((event: unknown) => void) | null = null;
      send(data: string | Uint8Array) {
        this.sent.push(typeof data === "string" ? data : new TextDecoder().decode(data));
      }
      close() {
        this.readyState = 3;
      }
    }
    let link!: SlowLink;
    const drains: (() => void)[] = [];
    (h.store as unknown as { deps: TerminalStoreDeps }).deps.openSocket = (url, handlers) =>
      openTerminalSocket(url, handlers, {
        factory: () => (link = new SlowLink()),
        limits: { maxBufferedMessages: 2 },
        setTimer: (fn) => drains.push(fn),
        clearTimer: () => {},
      });
    await h.store.start();
    await h.settle();
    h.store.setVisible(keyOf(t));
    const view = h.views[0]!;
    const serve = (frame: object) => link.onmessage?.({ data: JSON.stringify(frame) });
    link.readyState = 1;
    link.onopen?.({});
    serve({ type: "hello", offset: 0 });
    serve({ type: "size", cols: 80, rows: 24 });
    serve({ type: "control", you: true, held: true });
    expect(link.sent).toEqual(['{"type":"resize","cols":120,"rows":40}']);
    serve({ type: "size", cols: 120, rows: 40 });

    link.bufferedAmount = 100_000; // the link backs up
    view.callbacks.onData("a");
    view.callbacks.onData("b");
    view.callbacks.onData("c"); // over the cap: refused, and said so
    expect(h.store.entry(keyOf(t))!.inputRejectedAt).not.toBeNull();
    h.store.clearInputRejected(keyOf(t));
    h.store.takeover(keyOf(t)); // a control frame counts too
    expect(h.store.entry(keyOf(t))!.inputRejectedAt).not.toBeNull();
    // The pane shrinks twice meanwhile; the view now holds the new size.
    view.pane = [100, 30];
    view.fit();
    view.pane = [90, 20];
    view.fit();

    link.bufferedAmount = 0; // it drains
    while (drains.length > 0) drains.shift()!();
    expect(link.sent.slice(1)).toEqual(["a", "b", '{"type":"resize","cols":90,"rows":20}']);
    // Fitting the unchanged pane reports nothing, and nothing is owed.
    view.fit();
    expect(link.sent).toHaveLength(4);
  });

  it("nobody in control: typing is sent (the server hands control to the first typist)", async () => {
    const t = info("t1");
    const h = setup([t]);
    await h.store.start();
    await h.settle();
    h.sockets[0]!.attach({ you: false, held: false });
    h.views[0]!.callbacks.onData("x");
    expect(h.sockets[0]!.inputs).toEqual(["x"]);
  });

  it("reconnects after a lost socket with ?since=<bytes consumed>, backing off", async () => {
    const t = info("t1");
    const h = setup([t]);
    await h.store.start();
    await h.settle();
    const first = h.sockets[0]!;
    first.attach({ offset: 100 });
    first.frame({ type: "reset", truncated: false, offset: 40 });
    first.output("0123456789");
    expect(h.views[0]!.writes).toEqual(["0123456789"]);
    first.lost();
    expect(h.store.entry(keyOf(t))!.link).toBe("retrying");
    const timer = await h.fire(RECONNECT_BACKOFF_MS[0]);
    expect(timer!.ms).toBe(RECONNECT_BACKOFF_MS[0]);
    expect(h.sockets[1]!.url).toBe("ws://x/ws/alpha/terminals/t1?since=50");
    h.sockets[1]!.attach({ offset: 60 });
    expect(h.store.entry(keyOf(t))!.link).toBe("open");
    // Only the gap follows; the screen is not reset.
    h.sockets[1]!.output("ab");
    expect(h.views[0]!.resets).toBe(1);
    h.sockets[1]!.lost();
    await h.fireRetry();
    expect(h.sockets[2]!.url).toBe("ws://x/ws/alpha/terminals/t1?since=52");
  });

  it("output that fell out of the ring: the screen resets and says so", async () => {
    const t = info("t1");
    const h = setup([t]);
    await h.store.start();
    await h.settle();
    h.sockets[0]!.attach();
    h.sockets[0]!.frame({ type: "reset", truncated: true, offset: 4096 });
    expect(h.views[0]!.resets).toBe(1);
    expect(h.store.entry(keyOf(t))!.truncated).toBe(true);
    h.store.dismissTruncated(keyOf(t));
    expect(h.store.entry(keyOf(t))!.truncated).toBe(false);
  });

  it("a refused reconnect asks the server's list: gone means ended, listed means try again", async () => {
    const t = info("t1");
    const h = setup([t]);
    await h.store.start();
    await h.settle();
    h.sockets[0]!.attach();
    h.sockets[0]!.lost(); // a live connection dropped: reconnect directly
    await h.fireRetry();
    expect(h.calls.filter((c) => c === "list")).toHaveLength(1);
    h.sockets[1]!.lost(); // handshake failed (no hello)
    await h.fireRetry();
    expect(h.calls.filter((c) => c === "list")).toHaveLength(2);
    expect(h.sockets).toHaveLength(3);
    h.sockets[2]!.lost();
    h.setListed([]);
    await h.fireRetry();
    expect(h.store.entry(keyOf(t))).toMatchObject({ link: "ended", ended: "gone" });
    expect(h.retries()).toEqual([]);
  });

  it("the server's closed{reason} ends the terminal without reconnecting", async () => {
    const t = info("t1");
    const h = setup([t]);
    await h.store.start();
    await h.settle();
    h.sockets[0]!.attach();
    h.sockets[0]!.frame({ type: "closed", reason: "daemon_shutdown" });
    h.sockets[0]!.lost();
    expect(h.store.entry(keyOf(t))).toMatchObject({ link: "ended", ended: "daemon_shutdown", you: false });
    expect(h.retries()).toEqual([]);
    // Closing its tab sends no DELETE: it is already gone.
    await h.store.close(keyOf(t));
    expect(h.calls).not.toContain("remove alpha t1");
  });

  it("exit keeps the output; restart opens a new shell in the same slot with the same title", async () => {
    const t = info("t1", "alpha", { title: "build" });
    const h = setup([t]);
    await h.store.start();
    await h.settle();
    h.store.setVisible(keyOf(t));
    h.sockets[0]!.attach({ cols: 100, rows: 30 });
    h.sockets[0]!.frame({ type: "exit", code: 3, signal: null });
    expect(h.store.entry(keyOf(t))).toMatchObject({ status: "exited", exitCode: 3 });
    const order = h.store.entry(keyOf(t))!.order;
    const next = await h.store.restart(keyOf(t));
    await h.settle();
    expect(h.calls).toContain('create alpha {"title":"build","cols":100,"rows":30}');
    expect(h.calls).toContain("remove alpha t1");
    expect(h.views[0]!.destroyed).toBe(true);
    const entries = h.store.getSnapshot().entries;
    expect(entries.map((e) => e.key)).toEqual([next]);
    expect(entries[0]).toMatchObject({ order, replaces: keyOf(t), userTitle: "build", status: "running" });
    // The new one is on screen and asked for focus.
    expect(h.views[1]!.paused).toBe(false);
    expect(h.views[1]!.focused).toBe(1);
  });

  it("rename saves the user title; close ends the shell and forgets it", async () => {
    const t = info("t1");
    const h = setup([t]);
    await h.store.start();
    await h.settle();
    await h.store.rename(keyOf(t), "logs");
    expect(h.calls).toContain("rename alpha t1 logs");
    expect(h.store.entry(keyOf(t))!.userTitle).toBe("logs");
    await h.store.close(keyOf(t));
    expect(h.calls).toContain("remove alpha t1");
    expect(h.sockets[0]!.closed).toBe(true);
    expect(h.views[0]!.destroyed).toBe(true);
    expect(h.store.getSnapshot().entries).toEqual([]);
  });

  it("input the send queue refuses is reported, never retried; the mobile Ctrl applies once", async () => {
    const t = info("t1");
    const h = setup([t]);
    await h.store.start();
    await h.settle();
    h.sockets[0]!.attach();
    h.sockets[0]!.refuse = true;
    h.views[0]!.callbacks.onData("huge paste");
    expect(h.store.entry(keyOf(t))!.inputRejectedAt).not.toBeNull();
    expect(h.sockets[0]!.inputs).toEqual([]);
    h.store.clearInputRejected(keyOf(t));
    h.sockets[0]!.refuse = false;
    h.store.toggleCtrl(keyOf(t));
    h.views[0]!.callbacks.onData("c");
    h.views[0]!.callbacks.onData("c");
    expect(h.sockets[0]!.inputs).toEqual(["\x03", "c"]);
    expect(h.store.entry(keyOf(t))!.inputRejectedAt).toBeNull();
  });

  it("OSC 52: a request replayed from before this page attached is ignored; a live one waits for the user", async () => {
    const t = info("t1");
    const h = setup([t]);
    await h.store.start();
    await h.settle();
    const view = h.views[0]!;
    h.sockets[0]!.attach({ offset: 10 });
    h.sockets[0]!.frame({ type: "reset", truncated: false, offset: 0 });
    h.sockets[0]!.output("0123456789"); // the replay
    view.callbacks.onClipboardWrite("old secret");
    expect(h.store.entry(keyOf(t))!.clipboard).toBeNull();
    h.sockets[0]!.output("x"); // live
    view.callbacks.onClipboardWrite("copy me");
    view.callbacks.onClipboardWrite("newer");
    expect(h.store.entry(keyOf(t))!.clipboard).toBe("copy me");
    h.store.resolveClipboard(keyOf(t));
    expect(h.store.entry(keyOf(t))!.clipboard).toBeNull();
  });

  it("OSC 7 / 133 only label the tab", async () => {
    const t = info("t1");
    const h = setup([t]);
    await h.store.start();
    await h.settle();
    const view = h.views[0]!;
    view.callbacks.onWorkingDirectory("file://host/repo/ccteam/src");
    view.callbacks.onShellIntegration({ phase: "running", exitCode: null });
    expect(h.store.entry(keyOf(t))).toMatchObject({ cwdName: "src", cwdPath: "/repo/ccteam/src", phase: "running" });
    view.callbacks.onShellIntegration({ phase: "unknown", exitCode: null });
    expect(h.store.entry(keyOf(t))!.phase).toBeNull();
  });

  it("limit / disabled errors surface to the caller; disabled lets go of everything", async () => {
    const h = setup([info("t1")]);
    await h.store.start();
    await h.settle();
    const store = h.store as unknown as { deps: { api: TerminalApi } };
    store.deps.api.create = async () => {
      throw new TerminalApiError(409, "TERMINAL_LIMIT", "limit", { scope: "project", limit: 8 });
    };
    await expect(h.store.create("alpha")).rejects.toMatchObject({ code: "TERMINAL_LIMIT", scope: "project", limit: 8 });
    expect(h.store.getSnapshot().entries).toHaveLength(1);
    store.deps.api.create = async () => {
      throw new TerminalApiError(404, "TERMINAL_DISABLED", "off");
    };
    await expect(h.store.create("alpha")).rejects.toBeInstanceOf(TerminalApiError);
    expect(h.store.getSnapshot()).toMatchObject({ enabled: false, entries: [] });
    expect(h.sockets[0]!.closed).toBe(true);
  });

  it("stop lets go of every terminal; start attaches again", async () => {
    const t = info("t1");
    const h = setup([t]);
    await h.store.start();
    await h.settle();
    h.store.stop();
    expect(h.sockets[0]!.closed).toBe(true);
    expect(h.store.getSnapshot()).toMatchObject({ loaded: false, entries: [] });
    await h.store.start();
    await h.settle();
    expect(h.sockets).toHaveLength(2);
    expect(h.store.getSnapshot().entries.map((e) => e.key)).toEqual([keyOf(t)]);
  });
  it("query replies: never for replayed output, only from the controlling page, and they never claim control", async () => {
    const t = info("t1");
    const h = setup([t]);
    await h.store.start();
    await h.settle();
    const socket = h.sockets[0]!;
    const view = h.views[0]!;
    // A lone page controls; the replay ends at offset 10.
    socket.attach({ you: true, held: true, offset: 10 });
    socket.frame({ type: "reset", truncated: false, offset: 0 });
    view.reply = "\x1b[?1;2c";
    socket.output("0123456789"); // replayed: an old DA query is NOT answered again
    expect(socket.inputs).toEqual([]);
    socket.output("\x1b[c"); // live: vim / codex wait for this
    expect(socket.inputs).toEqual(["\x1b[?1;2c"]);

    // Not in control (nobody holds it): a live reply would claim control — dropped,
    // and silently (not the user's input).
    socket.frame({ type: "control", you: false, held: false });
    socket.output("\x1b[6n");
    expect(socket.inputs).toHaveLength(1);
    expect(h.store.entry(keyOf(t))!.inputRejectedAt).toBeNull();
    view.reply = null;
    // Mouse and focus reports from a page not in control: dropped quietly too.
    view.callbacks.onData("\x1b[<0;5;5M");
    view.callbacks.onBinary(new Uint8Array([0x1b, 0x5b, 0x4d, 32, 40, 40]));
    view.callbacks.onData("\x1b[O");
    expect(socket.inputs).toHaveLength(1);
    expect(h.store.entry(keyOf(t))!.inputRejectedAt).toBeNull();
    // Typing still claims an unheld terminal.
    view.callbacks.onData("l");
    expect(socket.inputs.at(-1)).toBe("l");
    // Read-only (another page holds it): replies dropped without the notice.
    socket.frame({ type: "control", you: false, held: true });
    view.reply = "\x1b[3;13R";
    socket.output("\x1b[6n");
    expect(socket.inputs.at(-1)).toBe("l");
    expect(h.store.entry(keyOf(t))!.inputRejectedAt).toBeNull();
  });

  it("recognises mouse and focus reports", () => {
    expect(isTerminalReport("\x1b[<0;12;4M")).toBe(true);
    expect(isTerminalReport("\x1b[<64;1;1M\x1b[<64;1;1M")).toBe(true);
    expect(isTerminalReport("\x1b[M #!")).toBe(true);
    expect(isTerminalReport("\x1b[32;5;5M")).toBe(true);
    expect(isTerminalReport("\x1b[I")).toBe(true);
    expect(isTerminalReport(new Uint8Array([1]))).toBe(true);
    expect(isTerminalReport("\x1b[A")).toBe(false);
    expect(isTerminalReport("ls\r")).toBe(false);
  });

  it("re-lists periodically: attaches to terminals opened elsewhere, drops ones gone from the server", async () => {
    const a = info("t1");
    const h = setup([a]);
    await h.store.start();
    await h.settle();
    h.store.setVisible(keyOf(a));
    const b = info("t2", "beta");
    h.setListed([b]);
    const poll = await h.fire(RELIST_EVERY_MS);
    expect(poll).toBeDefined();
    expect(h.store.getSnapshot().entries.map((e) => e.key)).toEqual([keyOf(b)]);
    expect(h.sockets[0]!.closed).toBe(true);
    expect(h.sockets[1]!.url).toBe("ws://x/ws/beta/terminals/t2");
    // Attached in the background: painting paused, nothing focused.
    expect(h.views[1]!.paused).toBe(true);
    expect(h.views[1]!.focused).toBe(0);
    // … and the timer is armed again.
    expect(h.timers.some((timer) => timer.ms === RELIST_EVERY_MS)).toBe(true);
  });

  it("a list that started before a local create, or a tab showing why it ended, keeps the entry", async () => {
    const a = info("t1");
    const h = setup([a]);
    await h.store.start();
    await h.settle();
    h.sockets[0]!.attach();
    h.sockets[0]!.frame({ type: "closed", reason: "grace_expired" });
    const release = h.holdList();
    const refreshing = h.store.refresh(); // lists [t1] — before the create below
    await h.settle();
    h.setListed([]);
    const made = await h.store.create("alpha");
    release();
    await refreshing;
    await h.settle();
    const keys = h.store.getSnapshot().entries.map((e) => e.key);
    expect(keys).toContain(made);
    expect(keys).toContain(keyOf(a)); // ended: its reason stays on screen
  });

  it("close and rename address the tid directly, attached or not; a 404 means gone and drops the tab", async () => {
    const t = info("t1");
    const h = setup([t]);
    await h.store.start();
    await h.settle();
    h.sockets[0]!.attach();
    h.sockets[0]!.lost(); // reconnecting: this page is not attached right now
    // Terminal ids are never reused, so nothing is re-checked first.
    await h.store.rename(keyOf(t), "x");
    expect(h.calls).toEqual(["list", "rename alpha t1 x"]);
    expect(h.store.entry(keyOf(t))!.userTitle).toBe("x");
    // Gone on the server meanwhile: the PATCH's 404 drops the tab, no error.
    h.failRename(new TerminalApiError(404, "TERMINAL_NOT_FOUND", "no such terminal"));
    await h.store.rename(keyOf(t), "y");
    expect(h.store.entry(keyOf(t))).toBeNull();
    expect(h.retries()).toEqual([]);
    expect(h.views[0]!.destroyed).toBe(true);

    const u = info("t2");
    const g = setup([u]);
    await g.store.start();
    await g.settle();
    g.sockets[0]!.attach();
    g.sockets[0]!.lost();
    g.failRemove(new TerminalApiError(404, "TERMINAL_NOT_FOUND", "no such terminal"));
    await g.store.close(keyOf(u)); // already gone: what closing wanted
    expect(g.calls).toEqual(["list", "remove alpha t2"]);
    expect(g.store.getSnapshot().entries).toEqual([]);
  });

  it("restart ends the exited shell before opening the new one; a refusal stays on the tab", async () => {
    const t = info("t1");
    const h = setup([t]);
    await h.store.start();
    await h.settle();
    h.sockets[0]!.attach();
    h.sockets[0]!.frame({ type: "exit", code: 0, signal: null });
    h.failCreate(new TerminalApiError(409, "TERMINAL_LIMIT", "limit", { scope: "owner", limit: 16 }));
    await expect(h.store.restart(keyOf(t))).rejects.toBeInstanceOf(TerminalApiError);
    const order = h.calls.filter((c) => c.startsWith("remove") || c.startsWith("create"));
    expect(order[0]).toBe("remove alpha t1");
    expect(order[1]).toMatch(/^create alpha/);
    expect(h.store.entry(keyOf(t))!.restartError).toBeInstanceOf(TerminalApiError);
    h.failCreate(null);
    const next = await h.store.restart(keyOf(t));
    expect(h.store.getSnapshot().entries.map((e) => e.key)).toEqual([next]);
    expect(h.store.entry(next)!.restartError).toBeNull();
  });

  it("a create answered after a re-list already listed its shell: one entry, one socket", async () => {
    const h = setup([]);
    await h.store.start();
    await h.settle();
    const release = h.holdCreate();
    const creating = h.store.create("alpha");
    await h.settle();
    // The periodic re-list (or a focus) lands first and already lists it.
    await h.store.refresh();
    await h.settle();
    expect(h.sockets).toHaveLength(1);
    release();
    const key = await creating;
    await h.settle();
    expect(h.store.getSnapshot().entries.map((e) => e.key)).toEqual([key]);
    expect(h.sockets).toHaveLength(1);
    expect(h.views).toHaveLength(1);
    // Letting go leaves no socket behind (none keeps the server's grace off).
    h.store.stop();
    expect(h.sockets.filter((s) => !s.closed)).toEqual([]);
  });

  for (const how of ["exited", "ended"] as const) {
    it(`a restart (${how}) answered after a re-list already listed the new shell: one entry, in the old slot`, async () => {
      const a = info("t1");
      const b = info("t2");
      const h = setup([a, b]);
      await h.store.start();
      await h.settle();
      h.store.setVisible(keyOf(a));
      h.sockets[0]!.attach();
      if (how === "exited") h.sockets[0]!.frame({ type: "exit", code: 0, signal: null });
      else h.sockets[0]!.frame({ type: "closed", reason: "grace_expired" });
      const order = h.store.entry(keyOf(a))!.order;
      const release = h.holdCreate();
      const restarting = h.store.restart(keyOf(a));
      await h.settle();
      await h.store.refresh();
      await h.settle();
      release();
      const next = await restarting;
      await h.settle();
      expect(h.store.getSnapshot().entries.map((e) => e.key)).toEqual([next, keyOf(b)]);
      expect(h.store.entry(next)).toMatchObject({ order, replaces: keyOf(a) });
      const mine = h.sockets.filter((s) => s.url.endsWith(`/terminals/${next}`));
      expect(mine).toHaveLength(1);
      expect(h.views.filter((v) => !v.destroyed)).toHaveLength(2);
      // The new shell is the one on screen.
      expect(h.store.isVisible(next)).toBe(true);
      h.store.stop();
      expect(h.sockets.filter((s) => !s.closed)).toEqual([]);
    });
  }

  it("a re-list brings a rename (or an exit) made elsewhere to the tab, leaving view and socket alone", async () => {
    const t = info("t1", "alpha", { title: "one" });
    const h = setup([t]);
    await h.store.start();
    await h.settle();
    h.sockets[0]!.attach();
    h.store.setVisible(keyOf(t));
    h.setListed([{ ...t, title: "two" }]);
    await h.store.refresh();
    await h.settle();
    expect(h.store.entry(keyOf(t))!.userTitle).toBe("two");
    h.setListed([{ ...t, title: null }]);
    await h.store.refresh();
    expect(h.store.entry(keyOf(t))!.userTitle).toBeNull();
    // Exited while this page was not attached: the tab says so; a list older
    // than that never brings it back.
    h.sockets[0]!.lost();
    h.setListed([{ ...t, status: "exited", exit_code: 2 }]);
    await h.store.refresh();
    expect(h.store.entry(keyOf(t))).toMatchObject({ status: "exited", exitCode: 2 });
    h.setListed([t]);
    await h.store.refresh();
    expect(h.store.entry(keyOf(t))!.status).toBe("exited");
    expect(h.sockets).toHaveLength(1);
    expect(h.views).toHaveLength(1);
    expect(h.views[0]!.destroyed).toBe(false);
    expect(h.store.isVisible(keyOf(t))).toBe(true);
  });

  it("a re-list read before a local rename landed does not revert it", async () => {
    const t = info("t1", "alpha", { title: "one" });
    const h = setup([t]);
    await h.store.start();
    await h.settle();
    const release = h.holdList();
    const refreshing = h.store.refresh(); // reads "one"…
    await h.settle();
    await h.store.rename(keyOf(t), "two");
    release(); // …and is answered after the PATCH
    await refreshing;
    expect(h.store.entry(keyOf(t))!.userTitle).toBe("two");
    // The next list carries the saved title anyway.
    await h.store.refresh();
    expect(h.store.entry(keyOf(t))!.userTitle).toBe("two");
  });

  it("a re-list read before a local close (or during its DELETE) never brings the closed tab back", async () => {
    const t = info("t1");
    const u = info("t2");
    const h = setup([t, u]);
    await h.store.start();
    await h.settle();
    // Read before the close, answered after its DELETE.
    const release = h.holdList();
    const refreshing = h.store.refresh();
    await h.settle();
    await h.store.close(keyOf(t));
    release();
    await refreshing;
    await h.settle();
    expect(h.store.getSnapshot().entries.map((e) => e.key)).toEqual([keyOf(u)]);
    // Read and answered while the DELETE is still in flight.
    const answer = h.holdRemove();
    const closing = h.store.close(keyOf(u));
    await h.settle();
    await h.store.refresh();
    await h.settle();
    expect(h.store.getSnapshot().entries).toEqual([]);
    answer();
    await closing;
    await h.store.refresh();
    expect(h.store.getSnapshot().entries).toEqual([]);
    expect(h.sockets).toHaveLength(2);
    expect(h.sockets.every((s) => s.closed)).toBe(true);
  });

  it("a re-list read before a restart ended the old shell does not bring the old tab back", async () => {
    const t = info("t1");
    const h = setup([t]);
    await h.store.start();
    await h.settle();
    h.sockets[0]!.attach();
    h.sockets[0]!.frame({ type: "exit", code: 0, signal: null });
    const release = h.holdList();
    const refreshing = h.store.refresh(); // reads [t1]
    await h.settle();
    const next = await h.store.restart(keyOf(t));
    release();
    await refreshing;
    await h.settle();
    expect(h.store.getSnapshot().entries.map((e) => e.key)).toEqual([next]);
    expect(h.sockets.filter((s) => s.url.endsWith("/terminals/t1"))).toHaveLength(1);
  });

  it("an older list answered after a newer one dropped a terminal does not bring it back", async () => {
    const t = info("t1");
    const h = setup([t]);
    await h.store.start();
    await h.settle();
    const older = h.holdList();
    const first = h.store.refresh(); // reads [t1]
    await h.settle();
    h.setListed([]);
    const newer = h.holdList();
    const second = h.store.refresh(); // reads []
    await h.settle();
    newer();
    await second;
    expect(h.store.getSnapshot().entries).toEqual([]);
    older();
    await first;
    await h.settle();
    expect(h.store.getSnapshot().entries).toEqual([]);
    expect(h.sockets).toHaveLength(1);
  });

  it("a create answered after its shell was listed and then closed here opens nothing", async () => {
    const h = setup([]);
    await h.store.start();
    await h.settle();
    const release = h.holdCreate();
    const creating = h.store.create("alpha");
    await h.settle();
    await h.store.refresh(); // lists the new shell: tab + socket
    await h.settle();
    const [key] = h.store.getSnapshot().entries.map((e) => e.key);
    await h.store.close(key!);
    release();
    expect(await creating).toBeNull();
    await h.settle();
    expect(h.store.getSnapshot().entries).toEqual([]);
    expect(h.sockets).toHaveLength(1);
    expect(h.sockets[0]!.closed).toBe(true);
  });

  it("a create answered after its shell was closed here and a later re-list ran still opens nothing", async () => {
    const h = setup([]);
    await h.store.start();
    await h.settle();
    const release = h.holdCreate();
    const creating = h.store.create("alpha");
    await h.settle();
    await h.store.refresh(); // lists the new shell: tab + socket
    await h.settle();
    const [key] = h.store.getSnapshot().entries.map((e) => e.key);
    await h.store.close(key!);
    h.setListed([]);
    await h.store.refresh(); // requested after the close settled
    await h.settle();
    release();
    expect(await creating).toBeNull();
    await h.settle();
    expect(h.store.getSnapshot().entries).toEqual([]);
    expect(h.sockets).toHaveLength(1);
  });

  it("a create answered after a re-list dropped its shell (closed on another page) opens nothing", async () => {
    const h = setup([]);
    await h.store.start();
    await h.settle();
    const release = h.holdCreate();
    const creating = h.store.create("alpha");
    await h.settle();
    await h.store.refresh();
    await h.settle();
    h.setListed([]);
    await h.store.refresh();
    await h.settle();
    release();
    expect(await creating).toBeNull();
    await h.settle();
    expect(h.store.getSnapshot().entries).toEqual([]);
    expect(h.sockets).toHaveLength(1);
  });

  it("input accepted into a socket that then closed without sending it is reported", async () => {
    const t = info("t1");
    const h = setup([t]);
    await h.store.start();
    await h.settle();
    h.sockets[0]!.lost(true);
    expect(h.store.entry(keyOf(t))!.inputRejectedAt).not.toBeNull();
  });
});
