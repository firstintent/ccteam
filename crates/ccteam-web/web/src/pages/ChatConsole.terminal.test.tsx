// @vitest-environment jsdom
// #251 — project terminals in the shell (jsdom, mocked REST + WebSocket, a
// stub WTerm view): the capability decides whether any terminal entry
// exists; every live terminal of the identity is attached on load (not only
// the tabs on screen); the header button and `+` open shells; Ctrl+` cycles
// open → focus → collapse-to-the-composer; a terminal ending elsewhere drops
// its tab. Real PTYs / WTerm are covered by the Playwright terminal suite.

import { act, useEffect } from "react";
import { createRoot } from "react-dom/client";
import { MemoryRouter, Route, Routes, useNavigate } from "react-router-dom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import ChatConsole from "./ChatConsole";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

vi.mock("../components/FileWorkspace", async () => {
  const { createElement } = await vi.importActual<typeof import("react")>("react");
  return { default: () => createElement("aside", { "data-testid": "file-workspace" }) };
});

// The WTerm view: a focusable input in a host element, nothing else.
vi.mock("../components/terminal/terminalView", () => ({
  createTerminalView: () => {
    const element = document.createElement("div");
    element.dataset.terminalView = "";
    const input = document.createElement("textarea");
    element.appendChild(input);
    element.addEventListener("keydown", (event) => event.stopPropagation());
    return {
      element,
      ready: Promise.resolve(),
      write() {},
      reset() {},
      resize() {},
      setFollow() {},
      fit() {},
      setPaused() {},
      focus: () => input.focus(),
      hasFocus: () => element.contains(document.activeElement),
      search() {},
      findNext() {},
      findPrevious() {},
      clearSearch() {},
      scrollToPrompt: () => false,
      destroy: () => element.remove(),
    };
  },
}));

class FakeWebSocket {
  static all: FakeWebSocket[] = [];
  binaryType = "blob";
  readyState = 0;
  bufferedAmount = 0;
  onopen: ((event: unknown) => void) | null = null;
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onclose: ((event: unknown) => void) | null = null;
  onerror: ((event: unknown) => void) | null = null;
  constructor(
    readonly url: string,
    readonly protocols: string[],
  ) {
    FakeWebSocket.all.push(this);
  }
  send() {}
  close() {
    this.readyState = 3;
  }
  frame(data: unknown) {
    this.onmessage?.({ data: JSON.stringify(data) });
  }
}

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
}

const PROJECTS = ["alpha", "beta"].map((slug) => ({
  slug,
  path: `/repo/${slug}-dir`,
  host: "local",
  host_online: true,
  team: "",
  kind: "workflow",
  last_event_label: "idle",
  badge_class: "badge-ok",
  badge_label: "Running",
  cost_label: "$0",
}));

const session = (sid: string, project: string) => ({
  sid,
  project,
  role: "",
  vendor: "claude",
  permission_mode: "skip",
  protocol: "stream-json",
  host: "local",
  current: false,
  status: "idle",
  residency: "resident",
  title: `title ${sid}`,
});

const SESSIONS: Record<string, unknown[]> = {
  alpha: [session("s1", "alpha"), session("s2", "alpha")],
  beta: [session("s3", "beta")],
};

const terminal = (tid: string, project: string) => ({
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
});

let enabled = true;
let live: ReturnType<typeof terminal>[] = [];
let created = 0;
let createGate: Promise<void> | null = null;
const requests: string[] = [];

function routeFetch(input: RequestInfo | URL, init?: RequestInit): Promise<Response> {
  const url = new URL(String(input), "http://localhost");
  const path = url.pathname;
  const method = init?.method ?? "GET";
  if (path.includes("/terminals")) requests.push(`${method} ${path}`);
  if (path === "/api/v1/me") return Promise.resolve(json({ id: "admin", handle: "owner", is_admin: true }));
  if (path === "/api/v1/projects") return Promise.resolve(json(PROJECTS));
  if (path === "/api/v1/capabilities") {
    return Promise.resolve(json({ terminal: { enabled, reason: enabled ? null : "disabled" } }));
  }
  if (path === "/api/v1/terminals") return Promise.resolve(json({ terminals: live }));
  const create = path.match(/^\/api\/v1\/projects\/([^/]+)\/terminals$/);
  if (create && method === "POST") {
    const made = terminal(`t${7 + ++created}`, decodeURIComponent(create[1]!));
    live = [...live, made];
    return (createGate ?? Promise.resolve()).then(() => json(made, 201));
  }
  const one = path.match(/^\/api\/v1\/projects\/[^/]+\/terminals\/([^/]+)$/);
  if (one && method === "DELETE") {
    live = live.filter((t) => t.tid !== decodeURIComponent(one[1]!));
    return Promise.resolve(json({}));
  }
  const sessions = path.match(/^\/api\/v1\/projects\/([^/]+)\/sessions$/);
  if (sessions) return Promise.resolve(json(SESSIONS[decodeURIComponent(sessions[1]!)] ?? []));
  if (/^\/api\/v1\/projects\/[^/]+\/sessions\/history$/.test(path)) return Promise.resolve(json([]));
  const history = path.match(/^\/api\/v1\/sessions\/([^/]+)$/);
  if (history) return Promise.resolve(json({ sid: history[1], events: [] }));
  return new Promise<Response>(() => {});
}

let navigate: (to: string) => void = () => {};
function NavProbe() {
  const nav = useNavigate();
  useEffect(() => {
    navigate = nav;
  }, [nav]);
  return null;
}

describe("project terminals in the shell (#251)", () => {
  let container: HTMLDivElement;
  let root: ReturnType<typeof createRoot> | null = null;
  const realFetch = globalThis.fetch;

  beforeEach(() => {
    container = document.createElement("div");
    document.body.appendChild(container);
    localStorage.clear();
    enabled = true;
    live = [];
    created = 0;
    createGate = null;
    requests.length = 0;
    FakeWebSocket.all = [];
    globalThis.fetch = vi.fn(routeFetch) as typeof fetch;
    vi.stubGlobal("WebSocket", FakeWebSocket);
    vi.spyOn(HTMLElement.prototype, "clientWidth", "get").mockImplementation(function (this: HTMLElement) {
      return this.id === "session-workspace" ? 1440 : 0;
    });
    vi.stubGlobal(
      "ResizeObserver",
      class {
        observe() {}
        unobserve() {}
        disconnect() {}
      },
    );
  });

  afterEach(async () => {
    if (root) await act(async () => root?.unmount());
    root = null;
    container.remove();
    globalThis.fetch = realFetch;
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  async function settle() {
    for (let i = 0; i < 8; i++) {
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 0));
      });
    }
  }

  async function mount(path: string) {
    await act(async () => {
      root = createRoot(container);
      root.render(
        <MemoryRouter initialEntries={[path]}>
          <NavProbe />
          <Routes>
            <Route path="/chat/s/:sid" element={<ChatConsole />} />
          </Routes>
        </MemoryRouter>,
      );
    });
    await settle();
  }

  const testId = (id: string) => container.querySelector<HTMLElement>(`[data-testid="${id}"]`);
  const shown = () => !testId("workspace-host")!.className.includes("workspace-closed");
  const terminalTabs = () =>
    [...container.querySelectorAll<HTMLElement>('[data-testid^="ws-tab-terminal-"]')].map((tab) => tab.textContent);
  const terminalFocused = () => !!document.activeElement?.closest("[data-terminal-view]");
  const composer = () => container.querySelector<HTMLTextAreaElement>("[data-chat-composer]")!;
  async function click(id: string) {
    const element = testId(id);
    expect(element, `missing ${id}`).not.toBeNull();
    await act(async () => element!.click());
    await settle();
  }
  async function hotkey(target: Element = document.activeElement ?? document.body) {
    await act(async () => {
      target.dispatchEvent(
        new KeyboardEvent("keydown", { key: "`", code: "Backquote", ctrlKey: true, bubbles: true, cancelable: true }),
      );
    });
    await settle();
  }

  it("terminals off: no header button, no +, Ctrl+` does nothing", async () => {
    enabled = false;
    await mount("/chat/s/s1");
    expect(testId("files-toggle")).not.toBeNull();
    expect(testId("terminal-toggle")).toBeNull();
    await click("files-toggle");
    expect(testId("ws-new-terminal")).toBeNull();
    await hotkey(composer());
    expect(container.querySelector(".ws-pane-terminal")).toBeNull();
    expect(requests.filter((r) => !r.startsWith("GET"))).toEqual([]);
  });

  it("attaches to every live terminal on load, before any is opened", async () => {
    live = [terminal("t1", "alpha"), terminal("t2", "beta")];
    await mount("/chat/s/s1");
    expect(FakeWebSocket.all.map((ws) => [ws.url.replace(/^ws:\/\/[^/]+/, ""), ws.protocols])).toEqual([
      ["/ws/alpha/terminals/t1", ["ccteam-term.v1"]],
      ["/ws/beta/terminals/t2", ["ccteam-term.v1"]],
    ]);
    // Its tab is there (titled after the project dir), the workspace stays closed.
    expect(terminalTabs()).toEqual(["alpha-dir"]);
    expect(shown()).toBe(false);
    // Another project: its own terminal tab; the first one is still attached.
    await act(async () => navigate("/chat/s/s3"));
    await settle();
    expect(terminalTabs()).toEqual(["beta-dir"]);
    expect(FakeWebSocket.all.every((ws) => ws.readyState !== 3)).toBe(true);
  });

  it("the header button opens a new shell, then brings the same one back; + adds another", async () => {
    await mount("/chat/s/s1");
    await click("terminal-toggle");
    expect(requests).toContain("POST /api/v1/projects/alpha/terminals");
    expect(shown()).toBe(true);
    expect(terminalTabs()).toEqual(["alpha-dir"]);
    expect(terminalFocused()).toBe(true);
    expect(testId("terminal-toggle")!.getAttribute("aria-pressed")).toBe("true");

    // Pressed while on screen: hides the workspace (the shell keeps running).
    await click("terminal-toggle");
    expect(shown()).toBe(false);
    expect(document.activeElement).toBe(testId("terminal-toggle"));
    await click("terminal-toggle");
    expect(requests.filter((r) => r.startsWith("POST"))).toHaveLength(1);
    expect(shown()).toBe(true);

    await click("ws-new-terminal");
    expect(terminalTabs()).toEqual(["alpha-dir", "alpha-dir 2"]);
  });

  it("a shell created in one project and answered after a switch to another stays in its own project", async () => {
    await mount("/chat/s/s1");
    let answer: () => void = () => {};
    createGate = new Promise<void>((resolve) => {
      answer = resolve;
    });
    await click("terminal-toggle"); // alpha has none yet: POST
    expect(requests).toContain("POST /api/v1/projects/alpha/terminals");
    await act(async () => navigate("/chat/s/s3"));
    await settle();
    composer().focus();
    await act(async () => answer());
    await settle();
    // beta's workspace neither opens it nor loses focus to it.
    expect(terminalTabs()).toEqual([]);
    expect(shown()).toBe(false);
    expect(document.activeElement).toBe(composer());
    expect(localStorage.getItem("ccteam.workspace.tabs:admin:beta") ?? "").not.toContain("terminal:");
    // It is alpha's, attached, and its tab is there when alpha is back.
    expect(FakeWebSocket.all.map((ws) => ws.url.replace(/^ws:\/\/[^/]+/, ""))).toEqual(["/ws/alpha/terminals/t8"]);
    await act(async () => navigate("/chat/s/s1"));
    await settle();
    expect(terminalTabs()).toEqual(["alpha-dir"]);
  });

  it("a shell restarted in one project takes focus there, but not after a switch to another (nor on return)", async () => {
    live = [terminal("t1", "alpha")];
    await mount("/chat/s/s1");
    await click("terminal-toggle");
    const exit = async (ws: FakeWebSocket) => {
      await act(async () => {
        ws.frame({ type: "hello", offset: 0 });
        ws.frame({ type: "exit", code: 0, signal: null });
      });
      await settle();
    };
    // In place: the new shell takes the tab and the focus.
    await exit(FakeWebSocket.all[0]!);
    await click("terminal-restart");
    expect(terminalTabs()).toEqual(["alpha-dir"]);
    expect(testId("terminal-pane-t8")).not.toBeNull();
    expect(terminalFocused()).toBe(true);

    // Answered after a switch to beta: beta keeps its focus, and alpha's
    // tab is the new shell when alpha is back — without taking focus.
    await exit(FakeWebSocket.all.at(-1)!);
    let answer: () => void = () => {};
    createGate = new Promise<void>((resolve) => {
      answer = resolve;
    });
    await click("terminal-restart");
    await act(async () => navigate("/chat/s/s3"));
    await settle();
    composer().focus();
    await act(async () => answer());
    await settle();
    expect(document.activeElement).toBe(composer());
    expect(terminalTabs()).toEqual([]);
    await act(async () => navigate("/chat/s/s1"));
    await settle();
    expect(testId("terminal-pane-t9")).not.toBeNull();
    expect(terminalTabs()).toEqual(["alpha-dir"]);
    expect(terminalFocused()).toBe(false);
  });

  it("Ctrl+`: not visible → open and focus; focused → collapse to the composer; visible → focus", async () => {
    live = [terminal("t1", "alpha")];
    await mount("/chat/s/s1");
    composer().focus();
    await hotkey();
    expect(shown()).toBe(true);
    expect(terminalFocused()).toBe(true);
    expect(requests.filter((r) => r.startsWith("POST"))).toEqual([]);

    // From inside the terminal: the shell does not get the key; the chat does.
    await hotkey();
    expect(shown()).toBe(false);
    expect(document.activeElement).toBe(composer());

    await hotkey();
    expect(shown()).toBe(true);
    expect(terminalFocused()).toBe(true);
    composer().focus();
    await hotkey();
    expect(shown()).toBe(true);
    expect(terminalFocused()).toBe(true);

    // Escape belongs to the shell: the workspace stays.
    await act(async () => {
      document.activeElement!.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
    });
    await settle();
    expect(shown()).toBe(true);
  });

  it("a terminal ended elsewhere shows why; × on it sends no DELETE", async () => {
    live = [terminal("t1", "alpha")];
    await mount("/chat/s/s1");
    await click("terminal-toggle");
    const [ws] = FakeWebSocket.all;
    await act(async () => {
      ws!.frame({ type: "hello", offset: 0 });
      ws!.frame({ type: "closed", reason: "daemon_shutdown" });
    });
    await settle();
    expect(testId("terminal-ended")!.textContent).toContain("daemon 已重启,终端已结束");
    expect(testId("terminal-ended")!.querySelector("button")).not.toBeNull();
    await click("ws-close-terminal-t1");
    expect(terminalTabs()).toEqual([]);
    expect(requests.filter((r) => r.startsWith("DELETE"))).toEqual([]);
  });
  it("a terminal whose project was removed offers no restart", async () => {
    live = [terminal("t1", "alpha")];
    await mount("/chat/s/s1");
    await click("terminal-toggle");
    await act(async () => {
      FakeWebSocket.all[0]!.frame({ type: "hello", offset: 0 });
      FakeWebSocket.all[0]!.frame({ type: "closed", reason: "project_removed" });
    });
    await settle();
    expect(testId("terminal-ended")!.dataset.reason).toBe("project_removed");
    expect(testId("terminal-ended")!.querySelector("button")).toBeNull();
  });
});
