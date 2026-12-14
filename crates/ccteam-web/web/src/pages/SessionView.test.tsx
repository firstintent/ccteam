// v0.8.24 Track A — SessionView is the Conversation view, rendered KEYED BY
// SID by the shell (`<SessionView key={sid} sid={sid} />`). The keying is THE
// structural fix for "fresh session briefly shows the previous session's
// messages": a new sid mounts a FRESH instance, so all per-sid state (rows /
// SSE buffer / draft / chat|terminal view) starts empty.
//
// SSR (renderToString) proves the mount-empty invariant + the per-sid
// localStorage seed. EventSource + getHistory don't run under SSR (no
// effects) — the INITIAL render must already be empty.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.hoisted(() => {
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const g = globalThis as any;
  if (typeof g.window === "undefined") {
    g.window = { innerWidth: 1024, addEventListener() {}, removeEventListener() {} };
  }
  if (typeof g.localStorage === "undefined") {
    g.localStorage = { getItem: () => null, setItem() {}, removeItem() {} };
  }
});

import { renderToString } from "react-dom/server";
import { MemoryRouter } from "react-router-dom";

import SessionView, { BusyHeartbeat, RowTime } from "./SessionView";
import { rowsKeyFor } from "./chatTranscript";
import { WorkspaceContext, type WorkspaceApi } from "../hooks/useWorkspace";
import { CONTEXT_TAB, EMPTY_WORKSPACE, FILES_TAB } from "../lib/workspaceState";
import type { SessionView as SessionSummary } from "../lib/sessionsApi";
import type { SessionEvent } from "../hooks/useSessionEvents";

const SESSION: SessionSummary = {
  sid: "s9",
  project: "demo",
  role: "cto",
  vendor: "claude",
  permission_mode: "skip",
  current: true,
  // Two axes: the rail's `status` carries the ACTIVITY word, `residency`
  // says whether ccteam is holding a process — the dot reads the latter.
  status: "idle",
  residency: "resident",
};

function render(
  session: SessionSummary | null = SESSION,
  onRename?: (sid: string, title: string) => void,
) {
  // CostPill (conv-head) navigates → needs a Router context under SSR.
  return renderToString(
    <MemoryRouter>
      <SessionView sid="s9" session={session} onRename={onRename} />
    </MemoryRouter>,
  );
}

describe("conversation header rename affordance", () => {
  beforeEach(() => {
    globalThis.fetch = vi.fn().mockReturnValue(new Promise(() => {}));
    vi.spyOn(globalThis.localStorage, "getItem").mockReturnValue(null);
  });
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("offers the rename control (and the keyboard hint) when the shell wires it", () => {
    const html = render({ ...SESSION, title: "Fix the login bug" }, () => {});
    expect(html).toContain('data-testid="conv-rename"');
    expect(html).toContain("Fix the login bug");
    // The title itself advertises the double-click + key hints.
    expect(html).toContain("回车保存,Esc 取消");
  });

  it("renders a plain title with no control when renaming is not wired", () => {
    const html = render({ ...SESSION, title: "Fix the login bug" });
    expect(html).toContain('data-testid="conv-title"');
    expect(html).not.toContain('data-testid="conv-rename"');
  });
});

describe("SessionView mount-empty invariant (key={sid} remount)", () => {
  beforeEach(() => {
    globalThis.fetch = vi.fn().mockReturnValue(new Promise(() => {}));
    vi.spyOn(globalThis.localStorage, "getItem").mockReturnValue(null);
  });
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("renders an empty transcript (no message rows) for a fresh sid", () => {
    const html = render();
    // The prototype conv chrome is present…
    expect(html).toContain('data-testid="conversation-view"');
    expect(html).toContain("Enter 发送"); // conv composer placeholder
    expect(html).not.toContain('class="chip sid"');
    expect(html).toContain('data-testid="session-model"');
    // …but there are NO transcript bubbles: rows seeded empty and the
    // SSE/history seeds can't run under SSR.
    expect(html).not.toContain('class="msg user');
    expect(html).not.toContain('class="msg agent');
    expect(html).not.toContain('class="msg approval');
  });

  it("loads THIS sid's persisted rows on mount (the per-sid seed, not a flat key)", () => {
    const getItem = vi.spyOn(globalThis.localStorage, "getItem").mockImplementation((k) =>
      k === rowsKeyFor("s9")
        ? JSON.stringify([{ id: "x", kind: "assistant", content: "seeded-from-s9" }])
        : null,
    );
    const html = render();
    expect(getItem).toHaveBeenCalledWith(rowsKeyFor("s9"));
    expect(html).toContain("seeded-from-s9");
  });

  it("renders attachment refs through the fixed project URL without data/blob URLs", () => {
    vi.spyOn(globalThis.localStorage, "getItem").mockImplementation((k) =>
      k === rowsKeyFor("s9")
        ? JSON.stringify([
            {
              id: "file-row",
              kind: "assistant",
              content: "",
              attachments: [
                {
                  id: "1780000000000-chart.png",
                  name: "chart.png",
                  kind: "image",
                  size: 4,
                },
              ],
            },
          ])
        : null,
    );
    const html = render();
    expect(html).toContain(
      "/api/v1/projects/demo/uploads/1780000000000-chart.png",
    );
    expect(html).not.toContain('src="data:');
    expect(html).not.toContain('src="blob:');
  });

  it("never offers the retired chat/terminal switch for any protocol", () => {
    const streamJson = render({ ...SESSION, protocol: "stream-json" });
    expect(streamJson).not.toContain('data-testid="terminal-tab"');
    const terminal = render({ ...SESSION, protocol: "terminal" });
    expect(terminal).not.toContain('data-testid="terminal-tab"');
    expect(terminal).not.toContain('class="tabs"');
    expect(terminal).not.toContain('class="cost-pill"');
    // codex never gets a terminal tab.
    const codex = render({ ...SESSION, vendor: "codex", protocol: "stream-json" });
    expect(codex).not.toContain('data-testid="terminal-tab"');
  });

  it("composer effort pill reads `default` until the session reports a token", () => {
    // The conversation composer is LOCKED: its pill echoes what the session
    // reports (`GET /sessions/{sid}/status` → the `effortLabel` prop, printed
    // verbatim in zh and en). Nothing reported yet ⇒ `default`, never a
    // made-up rung — and never a ccteam-invented ladder word.
    expect(render()).toContain('<span class="eff">default</span>');
  });

  it("renders Pi's vendor identity, current /role state, and strict-HITL notice", () => {
    const html = render({
      ...SESSION,
      vendor: "pi",
      role: "reviewer",
      permission_mode: "hitl",
      protocol: "stream-json",
    });
    expect(html).toContain('data-testid="session-model"');
    expect(html).toContain('title="pi"');
    expect(html).toContain('data-testid="session-role"');
    expect(html).toContain("reviewer");
    expect(html).toContain('data-testid="pi-hitl-tradeoff"');
  });

  it("keeps host and identity details out of the header, and omits an empty role", () => {
    const strip = (h: string) => h.replace(/<!-- -->/g, "");
    const local = render({ ...SESSION, host: "local" });
    expect(strip(local)).not.toContain("@ local");
    const remote = render({ ...SESSION, host: "dev04" });
    expect(strip(remote)).not.toContain("@ dev04");
    const roleless = render({ ...SESSION, role: "" });
    expect(roleless).not.toContain('data-testid="session-role"');
    expect(roleless.split('class="conv-head"')[1]?.split('class="conv-body')[0]).not.toContain("无 role");
  });
});

// The right workspace's header buttons. The workspace itself (tabs, per-project
// memory, the Context portal, Escape / focus) lives in the shell and is
// covered by ChatConsole.workspace.test.tsx (jsdom); SSR here proves the
// header reads the workspace it is given and stays inert without one.
describe("right workspace header buttons", () => {
  const strip = (h: string) => h.replace(/<!-- -->/g, "");
  beforeEach(() => {
    globalThis.fetch = vi.fn().mockReturnValue(new Promise(() => {}));
    vi.spyOn(globalThis.localStorage, "getItem").mockReturnValue(null);
  });
  afterEach(() => {
    vi.restoreAllMocks();
  });

  function renderIn(workspace: WorkspaceApi | null) {
    return renderToString(
      <MemoryRouter>
        <WorkspaceContext.Provider value={workspace}>
          <SessionView sid="s9" session={SESSION} />
        </WorkspaceContext.Provider>
      </MemoryRouter>,
    );
  }
  const api = (over: Partial<WorkspaceApi>): WorkspaceApi => ({
    state: EMPTY_WORKSPACE,
    shown: false,
    contextSlot: null,
    toggle: () => {},
    openFile: () => {},
    publishRefresh: () => {},
    ...over,
  });

  it("always offers both buttons; nothing is pressed while the workspace is closed", () => {
    const html = render();
    expect(html).toMatch(/<button[^>]*data-testid="ctx-toggle"[^>]*aria-pressed="false"/);
    expect(html).toMatch(/<button[^>]*data-testid="files-toggle"[^>]*aria-pressed="false"/);
    expect(html).toContain('aria-label="查看上下文构成"');
    // The panes live in the shell's workspace, never inside this view.
    expect(html).not.toContain('data-testid="context-panel"');
    expect(html).not.toContain('data-testid="file-workspace"');
    expect(html).toContain('class="conv-body"');
    expect(html).toContain('class="conv-main"');
    // The buttons carry the hook the workspace hands focus back to.
    expect(html).toContain('data-workspace-toggle="files"');
    expect(html).toContain('data-workspace-toggle="context"');
    expect(html).not.toContain('data-testid="ctx-chip"');
  });

  it("renders a passive model and puts context percent on the single context toggle", () => {
    vi.spyOn(globalThis.localStorage, "getItem").mockImplementation((k) =>
      k === rowsKeyFor("s9")
        ? JSON.stringify([
            {
              id: "a1",
              kind: "assistant",
              content: "ok",
              status: {
                model: "claude-sonnet-5-5",
                turn: 1,
                context: { used_tokens: 250_000, window_tokens: 1_000_000, pct: 25 },
              },
            },
          ])
        : null,
    );
    const html = strip(render());
    expect(html).toMatch(/<span[^>]*data-testid="session-model"[^>]*>claude-sonnet-5-5<\/span>/);
    expect(html).not.toContain('data-testid="ctx-chip"');
    expect(html).toMatch(/data-testid="ctx-toggle"[^>]*>[\s\S]*?<span>上下文<\/span><span class="panel-context-pct">25%<\/span>/);
  });

  it("presses the button of the tab on screen — only while the workspace shows it", () => {
    const state = { ...EMPTY_WORKSPACE, project: "demo", tabs: [FILES_TAB, CONTEXT_TAB], active: "context" };
    const shown = renderIn(api({ state, shown: true }));
    expect(shown).toMatch(/<button[^>]*data-testid="ctx-toggle"[^>]*aria-pressed="true"/);
    expect(shown).toContain('aria-label="关闭上下文面板"');
    expect(shown).toMatch(/<button[^>]*data-testid="files-toggle"[^>]*aria-pressed="false"/);
    // Collapsed (or another page's project): the tabs stay, nothing is pressed.
    const hidden = renderIn(api({ state, shown: false }));
    expect(hidden).toMatch(/<button[^>]*data-testid="ctx-toggle"[^>]*aria-pressed="false"/);
    const files = renderIn(api({ state: { ...state, active: "files" }, shown: true }));
    expect(files).toMatch(/<button[^>]*data-testid="files-toggle"[^>]*aria-pressed="true"/);
  });
});

type HookStateSetter = (value: unknown | ((previous: unknown) => unknown)) => void;

function createHookHarness() {
  const slots: unknown[] = [];
  const dependencies: Array<readonly unknown[] | undefined> = [];
  let cursor = 0;
  let pendingEffects: Array<() => void | (() => void)> = [];

  const changed = (index: number, next: readonly unknown[] | undefined) => {
    const previous = dependencies[index];
    dependencies[index] = next;
    if (!next || !previous || next.length !== previous.length) return true;
    return next.some((value, offset) => !Object.is(value, previous[offset]));
  };

  const useState = (initial: unknown) => {
    const index = cursor++;
    if (!(index in slots)) slots[index] = typeof initial === "function" ? initial() : initial;
    const setState: HookStateSetter = (value) => {
      slots[index] = typeof value === "function" ? value(slots[index]) : value;
    };
    return [slots[index], setState];
  };
  const useRef = (initial: unknown) => {
    const index = cursor++;
    if (!(index in slots)) slots[index] = { current: initial };
    return slots[index];
  };
  const useEffect = (effect: () => void | (() => void), deps?: readonly unknown[]) => {
    const index = cursor++;
    if (changed(index, deps)) pendingEffects.push(effect);
  };
  const useMemo = (factory: () => unknown, deps?: readonly unknown[]) => {
    const index = cursor++;
    if (changed(index, deps)) slots[index] = factory();
    return slots[index];
  };
  const useCallback = (callback: unknown, deps?: readonly unknown[]) => {
    const index = cursor++;
    if (changed(index, deps)) slots[index] = callback;
    return slots[index];
  };

  return {
    hooks: {
      useState,
      useRef,
      useEffect,
      useLayoutEffect: useEffect,
      useMemo,
      useCallback,
      // No provider in these harness renders: the view runs without the
      // shell's right workspace (header buttons inert, no Context portal).
      useContext: () => null,
    },
    render<T>(component: () => T): T {
      cursor = 0;
      pendingEffects = [];
      const tree = component();
      const effects = pendingEffects;
      pendingEffects = [];
      for (const effect of effects) effect();
      return tree;
    },
    /** A committed render whose passive effects have NOT run yet — the
     *  window in which a user event can fire against the new tree. */
    renderDeferred<T>(component: () => T): { tree: T; flush: () => void } {
      cursor = 0;
      pendingEffects = [];
      const tree = component();
      const effects = pendingEffects;
      pendingEffects = [];
      return {
        tree,
        flush: () => {
          for (const effect of effects) effect();
        },
      };
    },
  };
}

function collectElementText(value: unknown): string[] {
  if (typeof value === "string" || typeof value === "number") return [String(value)];
  if (Array.isArray(value)) return value.flatMap(collectElementText);
  if (!value || typeof value !== "object") return [];
  const props = (value as { props?: Record<string, unknown> }).props;
  if (!props) return [];
  // Only Markdown renders its content prop. A clipboard action also receives
  // that source, but must not count as another visible copy of the response.
  const type = (value as { type?: { name?: string } }).type;
  const ownContent = type?.name === "Markdown" && typeof props.content === "string" ? [props.content] : [];
  return [...ownContent, ...collectElementText(props.children)];
}

function findByTestId(value: unknown, testId: string): { props: Record<string, unknown> } | null {
  if (Array.isArray(value)) {
    for (const child of value) {
      const found = findByTestId(child, testId);
      if (found) return found;
    }
    return null;
  }
  if (!value || typeof value !== "object") return null;
  const props = (value as { props?: Record<string, unknown> }).props;
  if (!props) return null;
  if (props["data-testid"] === testId) return { props };
  return findByTestId(props.children, testId);
}

describe("SessionView reconnect history reseed", () => {
  it("refetches authoritative history and restores an answer never delivered by SSE", async () => {
    const harness = createHookHarness();
    let stream = {
      events: [{ id: "seen", kind: "answer" as const, content: "already-seen" }],
      connected: true,
      connectionEpoch: 1,
      lastError: null,
      gatewayUnavailable: false,
    };
    const history = vi
      .fn()
      .mockResolvedValueOnce({
        sid: "s9",
        events: [
          { turn_id: "t1", ts: "now", role: "cto", user: "prompt", assistant: "already-seen" },
        ],
      })
      .mockResolvedValueOnce({
        sid: "s9",
        events: [
          { turn_id: "t1", ts: "now", role: "cto", user: "prompt", assistant: "already-seen" },
          {
            turn_id: "t2",
            ts: "later",
            role: "cto",
            user: "internal wakeup",
            assistant: "never-delivered-via-sse",
          },
        ],
      });

    vi.resetModules();
    vi.doMock("react", async () => ({
      ...(await vi.importActual<typeof import("react")>("react")),
      ...harness.hooks,
    }));
    // Spread the real module: SessionView imports foldSessionLiveness too.
    vi.doMock("../hooks/useSessionEvents", async () => ({
      ...(await vi.importActual<typeof import("../hooks/useSessionEvents")>(
        "../hooks/useSessionEvents",
      )),
      useSessionEvents: () => stream,
    }));
    vi.doMock("../lib/sessionsApi", async () => ({
      ...(await vi.importActual<typeof import("../lib/sessionsApi")>("../lib/sessionsApi")),
      getHistory: history,
      getSessionStatus: vi.fn().mockResolvedValue({
        sid: "s9",
        model: null,
        context: null,
        status_line: null,
      }),
    }));

    try {
      const ReconnectSessionView = (await import("./SessionView")).default;
      const renderReconnectView = () =>
        harness.render(() => ReconnectSessionView({ sid: "s9", session: SESSION }));

      renderReconnectView();
      await Promise.resolve();
      let tree = renderReconnectView();
      expect(history).toHaveBeenCalledTimes(1);
      expect(collectElementText(tree)).toContain("already-seen");

      stream = { ...stream, connectionEpoch: 2 };
      renderReconnectView();
      await Promise.resolve();
      tree = renderReconnectView();

      expect(history).toHaveBeenCalledTimes(2);
      expect(collectElementText(tree)).toContain("never-delivered-via-sse");

      stream = {
        ...stream,
        events: [...stream.events, { id: "live", kind: "answer", content: "live-after-reseed" }],
      };
      renderReconnectView();
      tree = renderReconnectView();
      expect(collectElementText(tree).filter((text) => text === "already-seen")).toHaveLength(1);
      expect(collectElementText(tree).filter((text) => text === "live-after-reseed")).toHaveLength(1);
    } finally {
      vi.doUnmock("react");
      vi.doUnmock("../hooks/useSessionEvents");
      vi.doUnmock("../lib/sessionsApi");
      vi.resetModules();
    }
  });
});

describe("SessionView paged history", () => {
  it("renders load-earlier, prepends the cursor page in order, then hides the affordance", async () => {
    const harness = createHookHarness();
    const history = vi
      .fn()
      .mockResolvedValueOnce({
        sid: "s9",
        events: [
          { turn_id: "t2", ts: "later", role: "cto", user: "new-user", assistant: "new-answer" },
        ],
        next_before: "cursor-1",
        has_more: true,
      })
      .mockResolvedValueOnce({
        sid: "s9",
        events: [
          { turn_id: "t1", ts: "earlier", role: "cto", user: "old-user", assistant: "old-answer" },
        ],
        next_before: null,
        has_more: false,
      });

    vi.resetModules();
    vi.doMock("react", async () => ({
      ...(await vi.importActual<typeof import("react")>("react")),
      ...harness.hooks,
    }));
    // Spread the real module: SessionView imports foldSessionLiveness too.
    vi.doMock("../hooks/useSessionEvents", async () => ({
      ...(await vi.importActual<typeof import("../hooks/useSessionEvents")>(
        "../hooks/useSessionEvents",
      )),
      useSessionEvents: () => ({
        events: [],
        connected: true,
        connectionEpoch: 1,
        lastError: null,
        gatewayUnavailable: false,
      }),
    }));
    vi.doMock("../lib/sessionsApi", async () => ({
      ...(await vi.importActual<typeof import("../lib/sessionsApi")>("../lib/sessionsApi")),
      getHistory: history,
      getSessionStatus: vi.fn().mockResolvedValue({
        sid: "s9",
        model: null,
        context: null,
        status_line: null,
      }),
    }));

    try {
      const PagedSessionView = (await import("./SessionView")).default;
      const renderPagedView = () =>
        harness.render(() => PagedSessionView({ sid: "s9", session: SESSION }));

      renderPagedView();
      await Promise.resolve();
      let tree = renderPagedView();
      const loadEarlier = findByTestId(tree, "load-earlier");
      expect(loadEarlier).not.toBeNull();
      expect(history).toHaveBeenNthCalledWith(1, "s9");

      (loadEarlier?.props.onClick as () => void)();
      await Promise.resolve();
      await Promise.resolve();
      tree = renderPagedView();

      expect(history).toHaveBeenNthCalledWith(2, "s9", { before: "cursor-1" });
      expect(findByTestId(tree, "load-earlier")).toBeNull();
      const text = collectElementText(tree);
      expect(text.indexOf("old-user")).toBeLessThan(text.indexOf("old-answer"));
      expect(text.indexOf("old-answer")).toBeLessThan(text.indexOf("new-user"));
      expect(text.indexOf("new-user")).toBeLessThan(text.indexOf("new-answer"));
    } finally {
      vi.doUnmock("react");
      vi.doUnmock("../hooks/useSessionEvents");
      vi.doUnmock("../lib/sessionsApi");
      vi.resetModules();
    }
  });

  it("discards a stale load-earlier page after reconnect reseed and accepts the fresh cursor", async () => {
    const harness = createHookHarness();
    let stream = {
      events: [],
      connected: true,
      connectionEpoch: 1,
      lastError: null,
      gatewayUnavailable: false,
    };
    let resolveStale: (value: unknown) => void = () => {};
    let resolveReseed: (value: unknown) => void = () => {};
    const stalePage = new Promise((resolve) => {
      resolveStale = resolve;
    });
    const reseedPage = new Promise((resolve) => {
      resolveReseed = resolve;
    });
    const history = vi
      .fn()
      .mockResolvedValueOnce({
        sid: "s9",
        events: [
          { turn_id: "t3", ts: "new", role: "cto", user: "seed-user", assistant: "seed-answer" },
        ],
        next_before: "cursor-old",
        has_more: true,
      })
      .mockReturnValueOnce(stalePage)
      .mockReturnValueOnce(reseedPage)
      .mockResolvedValueOnce({
        sid: "s9",
        events: [
          {
            turn_id: "t1",
            ts: "old",
            role: "cto",
            user: "fresh-old-user",
            assistant: "fresh-old-answer",
          },
        ],
        next_before: null,
        has_more: false,
      });

    vi.resetModules();
    vi.doMock("react", async () => ({
      ...(await vi.importActual<typeof import("react")>("react")),
      ...harness.hooks,
    }));
    // Spread the real module: SessionView imports foldSessionLiveness too.
    vi.doMock("../hooks/useSessionEvents", async () => ({
      ...(await vi.importActual<typeof import("../hooks/useSessionEvents")>(
        "../hooks/useSessionEvents",
      )),
      useSessionEvents: () => stream,
    }));
    vi.doMock("../lib/sessionsApi", async () => ({
      ...(await vi.importActual<typeof import("../lib/sessionsApi")>("../lib/sessionsApi")),
      getHistory: history,
      getSessionStatus: vi.fn().mockResolvedValue({
        sid: "s9",
        model: null,
        context: null,
        status_line: null,
      }),
    }));

    try {
      const PagedSessionView = (await import("./SessionView")).default;
      const renderPagedView = () =>
        harness.render(() => PagedSessionView({ sid: "s9", session: SESSION }));

      renderPagedView();
      await Promise.resolve();
      let tree = renderPagedView();
      (findByTestId(tree, "load-earlier")?.props.onClick as () => void)();
      expect(history).toHaveBeenNthCalledWith(2, "s9", { before: "cursor-old" });

      stream = { ...stream, connectionEpoch: 2 };
      renderPagedView();
      resolveReseed({
        sid: "s9",
        events: [
          {
            turn_id: "t4",
            ts: "newest",
            role: "cto",
            user: "reseed-user",
            assistant: "reseed-answer",
          },
        ],
        next_before: "cursor-new",
        has_more: true,
      });
      await Promise.resolve();
      await Promise.resolve();
      tree = renderPagedView();
      expect(collectElementText(tree)).toContain("reseed-user");

      resolveStale({
        sid: "s9",
        events: [
          {
            turn_id: "stale",
            ts: "stale",
            role: "cto",
            user: "stale-user",
            assistant: "stale-answer",
          },
        ],
        next_before: "stale-cursor",
        has_more: true,
      });
      await Promise.resolve();
      await Promise.resolve();
      tree = renderPagedView();
      expect(collectElementText(tree)).not.toContain("stale-user");
      expect(collectElementText(tree)).toContain("reseed-user");

      (findByTestId(tree, "load-earlier")?.props.onClick as () => void)();
      await Promise.resolve();
      await Promise.resolve();
      tree = renderPagedView();
      expect(history).toHaveBeenNthCalledWith(4, "s9", { before: "cursor-new" });
      const text = collectElementText(tree);
      expect(text.indexOf("fresh-old-user")).toBeLessThan(text.indexOf("reseed-user"));
      expect(findByTestId(tree, "load-earlier")).toBeNull();
    } finally {
      vi.doUnmock("react");
      vi.doUnmock("../hooks/useSessionEvents");
      vi.doUnmock("../lib/sessionsApi");
      vi.resetModules();
    }
  });
});

describe("SessionView header status dot (WEB-STATUS-1)", () => {
  interface StreamState {
    events: SessionEvent[];
    connected: boolean;
    connectionEpoch: number;
    lastError: string | null;
    gatewayUnavailable: boolean;
  }

  const healthyStream = (): StreamState => ({
    events: [],
    connected: true,
    connectionEpoch: 1,
    lastError: null,
    gatewayUnavailable: false,
  });

  /** Mount SessionView against a mutable per-sid stream box; `render()`
   *  re-renders the SAME mounted instance (no reload/remount). */
  async function mountDotView(box: { stream: StreamState }, session: SessionSummary | null) {
    const harness = createHookHarness();
    vi.resetModules();
    vi.doMock("react", async () => ({
      ...(await vi.importActual<typeof import("react")>("react")),
      ...harness.hooks,
    }));
    vi.doMock("../hooks/useSessionEvents", async () => ({
      // The real foldSessionLiveness — only the stream itself is stubbed.
      ...(await vi.importActual<typeof import("../hooks/useSessionEvents")>(
        "../hooks/useSessionEvents",
      )),
      useSessionEvents: () => box.stream,
    }));
    vi.doMock("../lib/sessionsApi", async () => ({
      ...(await vi.importActual<typeof import("../lib/sessionsApi")>("../lib/sessionsApi")),
      getHistory: vi.fn().mockResolvedValue({ sid: "s9", events: [] }),
      getSessionStatus: vi.fn().mockResolvedValue({
        sid: "s9",
        model: null,
        context: null,
        status_line: null,
      }),
    }));
    const View = (await import("./SessionView")).default;
    return () => harness.render(() => View({ sid: "s9", session }));
  }

  function unmockDotView() {
    vi.doUnmock("react");
    vi.doUnmock("../hooks/useSessionEvents");
    vi.doUnmock("../lib/sessionsApi");
    vi.resetModules();
  }

  const dotClass = (tree: unknown) => findByTestId(tree, "conv-dot")?.props.className;

  it("reads SESSION state (REST base + lifecycle frames), never the SSE connection", async () => {
    const box = { stream: healthyStream() };
    try {
      const render = await mountDotView(box, SESSION); // SESSION is resident
      let tree = render();
      // Resident session + healthy stream → green. NOTE the base is
      // `residency`, not the activity word: an idle-but-resident session is
      // green, which is exactly what `status === "live"` could never say once
      // the list endpoint started reporting real activity.
      expect(dotClass(tree)).toBe("dot on");

      // A capacity-eviction lifecycle frame greys the dot IMMEDIATELY — same
      // mounted instance, no reload, no rail REST reconcile.
      box.stream = {
        ...box.stream,
        events: [
          {
            kind: "session_lifecycle",
            content: "session evicted: s9",
            state: "evicted",
            reason: "capacity",
          },
        ],
      };
      tree = render();
      expect(dotClass(tree)).toBe("dot off");

      // An opinion-less lifecycle frame (rename) must not resurrect the dot.
      box.stream = {
        ...box.stream,
        events: [...box.stream.events, { kind: "session_lifecycle", content: "", state: "renamed" }],
      };
      tree = render();
      expect(dotClass(tree)).toBe("dot off");
    } finally {
      unmockDotView();
    }
  });

  it("seeds grey from a non-resident session's REST row, with no frame at all", async () => {
    const box = { stream: healthyStream() };
    try {
      const render = await mountDotView(box, { ...SESSION, residency: "released" });
      expect(dotClass(render())).toBe("dot off");
    } finally {
      unmockDotView();
    }
  });

  it("keeps a broken stream as its OWN red dot — the session fact is untouched", async () => {
    const box = {
      stream: { ...healthyStream(), connected: false, lastError: "SSE max retries reached" },
    };
    try {
      const render = await mountDotView(box, SESSION);
      const tree = render();
      expect(dotClass(tree)).toBe("dot on"); // session is still resident
      const connDot = findByTestId(tree, "conn-dot");
      expect(connDot?.props.className).toBe("dot err");
      expect(connDot?.props.title).toBe("连接已断开");
    } finally {
      unmockDotView();
    }
  });
});

describe("RowTime date visibility", () => {
  it("shows time only for today, date within the year, full date for older", () => {
    const now = new Date();
    const today = new Date(now.getFullYear(), now.getMonth(), now.getDate(), 9, 5);
    const yesterday = new Date(now.getFullYear(), now.getMonth(), now.getDate() - 1, 9, 5);
    const lastYear = new Date(now.getFullYear() - 1, 5, 15, 9, 5);

    const textOf = (html: string) => html.match(/>([^<]*)<\/time>/)?.[1] ?? "";

    const todayHtml = renderToString(<RowTime ts={today.toISOString()} lang="en" />);
    expect(textOf(todayHtml)).toBe("09:05");

    const yesterdayHtml = renderToString(<RowTime ts={yesterday.toISOString()} lang="en" />);
    expect(textOf(yesterdayHtml)).toMatch(/\d{2}\/\d{2}.{0,3}09:05/);
    expect(textOf(yesterdayHtml)).not.toContain(String(now.getFullYear()));

    const lastYearHtml = renderToString(<RowTime ts={lastYear.toISOString()} lang="en" />);
    expect(textOf(lastYearHtml)).toContain(String(now.getFullYear() - 1));
    expect(textOf(lastYearHtml)).toContain("09:05");

    // zh locale carries the date too.
    const zhHtml = renderToString(<RowTime ts={yesterday.toISOString()} lang="zh" />);
    expect(textOf(zhHtml)).toMatch(/\d{2}\/\d{2}/);
  });

  it("renders nothing for absent or unparseable ts", () => {
    expect(renderToString(<RowTime lang="en" />)).toBe("");
    expect(renderToString(<RowTime ts="not-a-date" lang="en" />)).toBe("");
  });
});

describe("SessionView history seed vs live stream (GitHub #186)", () => {
  interface StreamState {
    events: SessionEvent[];
    connected: boolean;
    connectionEpoch: number;
    lastError: string | null;
    gatewayUnavailable: boolean;
  }
  const healthy = (): StreamState => ({
    events: [],
    connected: true,
    connectionEpoch: 1,
    lastError: null,
    gatewayUnavailable: false,
  });
  const historyPage = (assistant: string) => ({
    sid: "s9",
    events: [{ turn_id: "t1", ts: "now", role: "cto", user: "prompt", assistant }],
  });

  /** Mount SessionView against a mutable stream box + history mock; the
   *  returned `render()` re-renders the SAME mounted instance. */
  async function mountSeedView(
    box: { stream: StreamState },
    history: ReturnType<typeof vi.fn>,
  ) {
    const harness = createHookHarness();
    vi.resetModules();
    vi.doMock("react", async () => ({
      ...(await vi.importActual<typeof import("react")>("react")),
      ...harness.hooks,
    }));
    vi.doMock("../hooks/useSessionEvents", async () => ({
      ...(await vi.importActual<typeof import("../hooks/useSessionEvents")>(
        "../hooks/useSessionEvents",
      )),
      useSessionEvents: () => box.stream,
    }));
    vi.doMock("../lib/sessionsApi", async () => ({
      ...(await vi.importActual<typeof import("../lib/sessionsApi")>("../lib/sessionsApi")),
      getHistory: history,
      getSessionStatus: vi.fn().mockResolvedValue({
        sid: "s9",
        model: null,
        context: null,
        status_line: null,
      }),
    }));
    const View = (await import("./SessionView")).default;
    return () => harness.render(() => View({ sid: "s9", session: SESSION }));
  }

  function unmockSeedView() {
    vi.doUnmock("react");
    vi.doUnmock("../hooks/useSessionEvents");
    vi.doUnmock("../lib/sessionsApi");
    vi.resetModules();
  }

  const settle = async () => {
    await Promise.resolve();
    await Promise.resolve();
  };

  it("keeps a reply that arrived over SSE while the mount fetch was in flight", async () => {
    const box = { stream: healthy() };
    let resolveHistory: (value: unknown) => void = () => {};
    const history = vi.fn().mockReturnValueOnce(
      new Promise((resolve) => {
        resolveHistory = resolve;
      }),
    );
    try {
      const render = await mountSeedView(box, history);
      render(); // mount: the fetch leaves with an empty buffer
      expect(history).toHaveBeenCalledTimes(1);
      // The turn completes while the fetch is in flight: the live frame is
      // folded first…
      box.stream = {
        ...box.stream,
        events: [{ id: "e1", kind: "answer", content: "late-answer", ts: "2026-08-19T10:20:00Z" }],
      };
      render();
      expect(collectElementText(render())).toContain("late-answer");
      // …then the page lands, read by the server BEFORE the reply was mirrored.
      resolveHistory(historyPage(""));
      await settle();
      const text = collectElementText(render());
      expect(text).toContain("prompt");
      expect(text.filter((value) => value === "late-answer")).toHaveLength(1);
    } finally {
      unmockSeedView();
    }
  });

  it("does not double a reply the page already mirrors", async () => {
    const box = { stream: healthy() };
    let resolveHistory: (value: unknown) => void = () => {};
    const history = vi.fn().mockReturnValueOnce(
      new Promise((resolve) => {
        resolveHistory = resolve;
      }),
    );
    try {
      const render = await mountSeedView(box, history);
      render();
      box.stream = {
        ...box.stream,
        events: [{ id: "e1", kind: "answer", content: "late-answer" }],
      };
      render();
      resolveHistory(historyPage("late-answer"));
      await settle();
      const text = collectElementText(render());
      expect(text.filter((value) => value === "late-answer")).toHaveLength(1);
    } finally {
      unmockSeedView();
    }
  });

  it("shows a visible banner when the history fetch fails, and retries on click", async () => {
    const box = { stream: healthy() };
    const history = vi
      .fn()
      .mockRejectedValueOnce(new Error("boom 503"))
      .mockResolvedValueOnce(historyPage("from-history"));
    try {
      const render = await mountSeedView(box, history);
      render();
      await settle();
      let tree = render();
      const banner = findByTestId(tree, "history-error");
      expect(banner).not.toBeNull();
      expect(collectElementText(tree).join(" ")).toContain("boom 503");
      (findByTestId(tree, "history-retry")?.props.onClick as () => void)();
      await settle();
      tree = render();
      expect(history).toHaveBeenCalledTimes(2);
      expect(findByTestId(tree, "history-error")).toBeNull();
      expect(collectElementText(tree)).toContain("from-history");
    } finally {
      unmockSeedView();
    }
  });

  it("carries an outstanding approval prompt across a reconnect reseed", async () => {
    const box = {
      stream: {
        ...healthy(),
        events: [
          {
            id: "ap1",
            kind: "answer" as const,
            content: "run rm -rf?",
            options: [{ label: "Allow", id: "allow" }],
            token: "tok",
          },
        ],
      },
    };
    const history = vi.fn().mockResolvedValue(historyPage("earlier"));
    try {
      const render = await mountSeedView(box, history);
      render();
      await settle();
      let text = collectElementText(render());
      expect(text).toContain("run rm -rf?");
      expect(text).toContain("earlier");
      // A real disconnect → reseed: the prompt is not in history, but it is
      // still outstanding — it must not vanish.
      box.stream = { ...box.stream, connectionEpoch: 2 };
      render();
      await settle();
      text = collectElementText(render());
      expect(history).toHaveBeenCalledTimes(2);
      expect(text.filter((value) => value === "run rm -rf?")).toHaveLength(1);
      expect(text).toContain("earlier");
    } finally {
      unmockSeedView();
    }
  });
});

describe("SessionView working state across interim answers (#209)", () => {
  interface StreamState {
    events: SessionEvent[];
    connected: boolean;
    connectionEpoch: number;
    lastError: string | null;
    gatewayUnavailable: boolean;
  }
  const STATUS = { model: "m", context: null, turn: 3, cost_usd: null, tokens_total: null };

  async function mountTurnView(
    box: { stream: StreamState },
    history = vi.fn().mockResolvedValue({ sid: "s9", events: [] }),
    status = vi.fn().mockResolvedValue({
      sid: "s9",
      model: null,
      context: null,
      status_line: null,
    }),
    session: SessionSummary | null = SESSION,
  ) {
    const harness = createHookHarness();
    vi.resetModules();
    vi.doMock("react", async () => ({
      ...(await vi.importActual<typeof import("react")>("react")),
      ...harness.hooks,
    }));
    vi.doMock("../hooks/useSessionEvents", async () => ({
      ...(await vi.importActual<typeof import("../hooks/useSessionEvents")>(
        "../hooks/useSessionEvents",
      )),
      useSessionEvents: () => box.stream,
    }));
    vi.doMock("../lib/sessionsApi", async () => ({
      ...(await vi.importActual<typeof import("../lib/sessionsApi")>("../lib/sessionsApi")),
      getHistory: history,
      getSessionStatus: status,
      submitTurn: vi.fn().mockResolvedValue(undefined),
      listScheduled: vi.fn().mockResolvedValue([]),
      getDaemonTimezone: vi.fn().mockResolvedValue("UTC"),
    }));
    const View = (await import("./SessionView")).default;
    const view = () => View({ sid: "s9", session });
    return Object.assign(() => harness.render(view), {
      deferred: () => harness.renderDeferred(view),
    });
  }

  function unmockTurnView() {
    vi.doUnmock("react");
    vi.doUnmock("../hooks/useSessionEvents");
    vi.doUnmock("../lib/sessionsApi");
    vi.resetModules();
  }

  /** The composer element (the harness renders SessionView only, so its
   *  children stay elements whose props we can read). */
  function composerOf(value: unknown): Record<string, unknown> | null {
    if (Array.isArray(value)) {
      for (const child of value) {
        const found = composerOf(child);
        if (found) return found;
      }
      return null;
    }
    if (!value || typeof value !== "object") return null;
    const props = (value as { props?: Record<string, unknown> }).props;
    if (!props) return null;
    if (typeof props.onSend === "function" && "busy" in props) return props;
    return composerOf(props.children);
  }

  const settle = async () => {
    await Promise.resolve();
    await Promise.resolve();
  };

  /** Fold the new frames (effects), then read the settled tree. */
  function push<T>(box: { stream: StreamState }, render: () => T, ...events: SessionEvent[]): T {
    box.stream = { ...box.stream, events: [...box.stream.events, ...events] };
    render();
    return render();
  }

  const healthy = (): StreamState => ({
    events: [{ id: "old", kind: "answer", content: "previous turn", status: { ...STATUS, turn: 2 } }],
    connected: true,
    connectionEpoch: 1,
    lastError: null,
    gatewayUnavailable: false,
  });

  it("an interim answer shows live while Stop + the cursor stay up until the boundary", async () => {
    const box = { stream: healthy() };
    try {
      const render = await mountTurnView(box);
      render();
      await settle();
      let tree = render();
      expect(composerOf(tree)?.busy).toBe(false);

      (composerOf(tree)?.onSend as (content: string) => void)("run the suite");
      tree = render();
      expect(composerOf(tree)?.busy).toBe(true);

      // Mid-turn: a tool runs, its card seals (`done`), the session speaks.
      tree = push(
        box,
        render,
        {
          id: "act-1",
          kind: "activity",
          content: "",
          activity: { kind: "tool_call", name: "Bash", summary: "", status: "started", item_id: "b1" },
        },
        { id: "gateway-progress-s9-1", kind: "progress", content: "↳ 1 tools · 0 files", done: true },
        { id: "a1", kind: "answer", content: "checking…", interim: true },
      );
      expect(collectElementText(tree)).toContain("checking…");
      expect(collectElementText(tree)).toContain("↳ 1 tools · 0 files");
      expect(composerOf(tree)?.busy).toBe(true);
      expect(findByTestId(tree, "streaming-cursor")).not.toBeNull();

      // The turn boundary: the final reply carries the turn's status.
      tree = push(box, render, { id: "a2", kind: "answer", content: "all green", status: STATUS });
      expect(collectElementText(tree)).toContain("all green");
      expect(composerOf(tree)?.busy).toBe(false);
      expect(findByTestId(tree, "streaming-cursor")).toBeNull();
    } finally {
      unmockTurnView();
    }
  });

  it("a status-only boundary with no sealed card ends the turn and footers its last bubble", async () => {
    const box = { stream: healthy() };
    try {
      const render = await mountTurnView(box);
      render();
      await settle();
      let tree = render();
      (composerOf(tree)?.onSend as (content: string) => void)("status?");
      tree = push(box, render, { id: "a1", kind: "answer", content: "checking…", interim: true });
      expect(composerOf(tree)?.busy).toBe(true);

      tree = push(box, render, { id: "st", kind: "answer", content: "", status: STATUS });
      expect(composerOf(tree)?.busy).toBe(false);
      expect(findByTestId(tree, "streaming-cursor")).toBeNull();
      const text = collectElementText(tree);
      expect(text.filter((value) => value === "checking…")).toHaveLength(1);
      // The closing frame drew no bubble of its own (two agent footers: the
      // previous turn's and this one's); its status footers "checking…".
      expect(text).toContain("claude · s9 · m · turn 3");
      expect(text.filter((value) => /^claude · s9/.test(value))).toHaveLength(2);
    } finally {
      unmockTurnView();
    }
  });

  it("a reply with no status and no interim marker ends the working state (contract v2)", async () => {
    // A terminal-protocol reply, a slash-command reply, a recovered answer:
    // none will ever be followed by a status-bearing answer.
    const box = { stream: healthy() };
    try {
      const render = await mountTurnView(box);
      render();
      await settle();
      let tree = render();
      (composerOf(tree)?.onSend as (content: string) => void)("/model opus");
      expect(composerOf(render())?.busy).toBe(true);
      tree = push(box, render, { id: "r1", kind: "answer", content: "model set to opus" });
      expect(collectElementText(tree)).toContain("model set to opus");
      expect(composerOf(tree)?.busy).toBe(false);
    } finally {
      unmockTurnView();
    }
  });

  it("a composer model pick goes out as /model and its receipt re-reads the label", async () => {
    // The previous turn's status still says `m`; the switch's receipt carries
    // no status, so only a fresh status read can name the new model.
    const box = { stream: healthy() };
    const status = vi.fn().mockResolvedValue({
      sid: "s9",
      model: "m",
      effort: "high",
      context: null,
      status_line: null,
    });
    try {
      const render = await mountTurnView(box, undefined, status);
      render();
      await settle();
      let tree = render();
      expect(composerOf(tree)?.modelLabel).toBe("m");
      expect(composerOf(tree)?.locked).toBe(true);

      (composerOf(tree)?.onModelSwitch as (directive: string) => void)("/model k2 max");
      const api = await import("../lib/sessionsApi");
      expect(api.submitTurn).toHaveBeenCalledWith("s9", "/model k2 max", []);
      expect(composerOf(render())?.busy).toBe(true);

      status.mockResolvedValue({
        sid: "s9",
        model: "k2",
        effort: "max",
        context: null,
        status_line: null,
      });
      tree = push(box, render, {
        id: "gateway-directive-s9-1-0",
        kind: "answer",
        content: "已切换 model → k2（live）",
      });
      expect(composerOf(tree)?.busy).toBe(false);
      await settle();
      tree = render();
      expect(composerOf(tree)?.modelLabel).toBe("k2");
      expect(composerOf(tree)?.effortLabel).toBe("max");

      // A later turn's own status speaks for itself again until re-read.
      tree = push(box, render, {
        id: "a9",
        kind: "answer",
        content: "done",
        status: { ...STATUS, model: "k2-final", turn: 4 },
      });
      expect(composerOf(tree)?.modelLabel).toBe("k2-final");
    } finally {
      unmockTurnView();
    }
  });

  it("no live switch before the session loads, on the frozen terminal protocol, or for DSH", async () => {
    for (const session of [
      null,
      { ...SESSION, protocol: "terminal" },
      { ...SESSION, vendor: "dsh", protocol: "acp" },
    ]) {
      const box = { stream: healthy() };
      try {
        const render = await mountTurnView(box, undefined, undefined, session as SessionSummary | null);
        render();
        await settle();
        const tree = render();
        expect(composerOf(tree)?.locked).toBe(true);
        expect(composerOf(tree)?.onModelSwitch).toBeUndefined();
      } finally {
        unmockTurnView();
      }
    }
  });

  it("an approval prompt keeps the working state: the turn waits, it did not end", async () => {
    const box = { stream: healthy() };
    try {
      const render = await mountTurnView(box);
      render();
      await settle();
      const tree = render();
      (composerOf(tree)?.onSend as (content: string) => void)("deploy");
      const prompted = push(box, render, {
        id: "permission-p1",
        kind: "answer",
        content: "wants to run: rm -rf dist",
        options: [{ label: "Approve", id: "allow" }],
        token: "p1",
      });
      expect(composerOf(prompted)?.busy).toBe(true);
    } finally {
      unmockTurnView();
    }
  });

  it("a send right after a boundary rendered (effects not yet run) still marks the new turn", async () => {
    const box = { stream: healthy() };
    try {
      const render = await mountTurnView(box);
      render();
      await settle();
      let tree = render();
      (composerOf(tree)?.onSend as (content: string) => void)("first");
      tree = push(box, render, { id: "a1", kind: "answer", content: "working", interim: true });
      expect(composerOf(tree)?.busy).toBe(true);

      // The first turn's boundary is committed; before its passive effects
      // run, the user sends the next message from that very tree.
      box.stream = {
        ...box.stream,
        events: [...box.stream.events, { id: "b1", kind: "answer", content: "done", status: STATUS }],
      };
      const committed = render.deferred();
      expect(composerOf(committed.tree)?.busy).toBe(false);
      (composerOf(committed.tree)?.onSend as (content: string) => void)("second");
      committed.flush();
      // The second turn is running: the first turn's boundary is behind it.
      expect(composerOf(render())?.busy).toBe(true);
    } finally {
      unmockTurnView();
    }
  });

  it("load-earlier footers the earlier page's last reply when the newer page starts with its closing row", async () => {
    const box = { stream: { ...healthy(), events: [] } };
    const closing = { ...STATUS, turn: 9 };
    const history = vi
      .fn()
      .mockResolvedValueOnce({
        sid: "s9",
        events: [
          { turn_id: "t4", ts: "d", role: "", user: "", assistant: "", status: closing },
          { turn_id: "t5", ts: "e", role: "", user: "next question", assistant: "" },
        ],
        next_before: "cursor-1",
        has_more: true,
      })
      .mockResolvedValueOnce({
        sid: "s9",
        events: [
          { turn_id: "t2", ts: "b", role: "", user: "go", assistant: "" },
          { turn_id: "t3", ts: "c", role: "", user: "", assistant: "long answer" },
        ],
        next_before: null,
        has_more: false,
      });
    try {
      const render = await mountTurnView(box, history);
      render();
      await settle();
      const tree = render();
      (findByTestId(tree, "load-earlier")?.props.onClick as () => void)();
      await settle();
      const text = collectElementText(render());
      expect(text.indexOf("long answer")).toBeLessThan(text.indexOf("next question"));
      expect(text.some((value) => value.endsWith("claude · s9 · m · turn 9"))).toBe(true);
    } finally {
      unmockTurnView();
    }
  });
});

describe("BusyHeartbeat (GitHub #186 B)", () => {
  it("renders elapsed time and the last event clock while a turn runs", () => {
    const since = Date.now() - 754_000; // 12:34 ago
    const html = renderToString(
      <BusyHeartbeat since={since} lastEventTs="2026-08-19T10:20:31Z" lang="zh" />,
    );
    expect(html).toContain('data-testid="busy-heartbeat"');
    expect(html).toContain("已运行 12:34");
    expect(html).toContain("最近事件");
  });

  it("renders nothing when there is nothing to report", () => {
    expect(renderToString(<BusyHeartbeat since={null} lang="en" />)).toBe("");
  });
});
