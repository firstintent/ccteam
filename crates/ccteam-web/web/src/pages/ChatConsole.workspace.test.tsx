// @vitest-environment jsdom
// #251 — the unified right workspace mounted for real inside the ChatConsole
// shell (jsdom, mocked fetch): it lives ABOVE the per-sid SessionView, so a
// session switch keeps the Files pane (same instance) while Context remounts
// per sid; maximize / restore; per identity × project tab memory; Escape and
// × hand focus back to the header buttons; a phone-narrow container turns it
// into a full-screen overlay that never auto-opens over the chat.
//
// FileWorkspace is stubbed (its tree / CodeMirror need a real browser — the
// Playwright suite drives the real one); the stub's per-instance id is the
// "file tabs" state that must survive a session switch.

import { act, useEffect } from "react";
import { createRoot } from "react-dom/client";
import { MemoryRouter, Route, Routes, useNavigate } from "react-router-dom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { FileWorkspaceProps } from "../components/FileWorkspace";
import { workspaceRecordKey, WORKSPACE_LAYOUT_KEY } from "../lib/workspaceState";
import ChatConsole from "./ChatConsole";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const filesProbe = vi.hoisted(() => ({ instances: 0 }));

vi.mock("../components/FileWorkspace", async () => {
  const { createElement, useState } = await vi.importActual<typeof import("react")>("react");
  function StubFileWorkspace({ project, refreshKey, target, visible }: FileWorkspaceProps) {
    const [instance] = useState(() => `files-${++filesProbe.instances}`);
    return createElement("aside", {
      "data-testid": "file-workspace",
      "data-project": project,
      "data-instance": instance,
      "data-refresh": refreshKey ?? "",
      "data-target": target?.path ?? "",
      "data-visible": String(visible),
    });
  }
  return { default: StubFileWorkspace };
});

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
}

const PROJECTS = ["alpha", "beta"].map((slug) => ({
  slug,
  path: `/repo/${slug}`,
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

let me = { id: "admin", handle: "owner", is_admin: true };
let meGate: Promise<void> | null = null;
let contextFetches: string[] = [];
let HISTORY: Record<string, unknown[]> = {};

function routeFetch(input: RequestInfo | URL): Promise<Response> {
  const url = new URL(String(input), "http://localhost");
  const path = url.pathname;
  if (path === "/api/v1/me") return (meGate ?? Promise.resolve()).then(() => json(me));
  if (path === "/api/v1/projects") return Promise.resolve(json(PROJECTS));
  const sessions = path.match(/^\/api\/v1\/projects\/([^/]+)\/sessions$/);
  if (sessions) return Promise.resolve(json(SESSIONS[decodeURIComponent(sessions[1]!)] ?? []));
  if (/^\/api\/v1\/projects\/[^/]+\/sessions\/history$/.test(path)) return Promise.resolve(json([]));
  const context = path.match(/^\/api\/v1\/sessions\/([^/]+)\/context$/);
  if (context) {
    contextFetches.push(decodeURIComponent(context[1]!));
    return Promise.resolve(json({ sid: context[1], live: false, breakdown: null }));
  }
  const history = path.match(/^\/api\/v1\/sessions\/([^/]+)$/);
  if (history) return Promise.resolve(json({ sid: history[1], events: HISTORY[history[1]!] ?? [] }));
  // Everything else (SSE, status, schedules, capabilities…) hangs: the shell
  // renders its loading state, which is all these tests need.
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

describe("unified right workspace in the shell (#251)", () => {
  let container: HTMLDivElement;
  let root: ReturnType<typeof createRoot> | null = null;
  const realFetch = globalThis.fetch;
  let width = 1440;

  beforeEach(() => {
    container = document.createElement("div");
    document.body.appendChild(container);
    localStorage.clear();
    me = { id: "admin", handle: "owner", is_admin: true };
    meGate = null;
    HISTORY = {};
    contextFetches = [];
    width = 1440;
    globalThis.fetch = vi.fn(routeFetch) as typeof fetch;
    // jsdom has no layout: the split's measured width is what the test says.
    vi.spyOn(HTMLElement.prototype, "clientWidth", "get").mockImplementation(function (this: HTMLElement) {
      return this.id === "session-workspace" ? width : 0;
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
    for (let i = 0; i < 6; i++) {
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
            <Route path="/" element={<ChatConsole />} />
            <Route path="/chat/s/:sid" element={<ChatConsole />} />
            <Route path="/settings" element={<ChatConsole />} />
          </Routes>
        </MemoryRouter>,
      );
    });
    await settle();
  }

  async function go(path: string) {
    await act(async () => navigate(path));
    await settle();
  }

  const $ = <T extends Element = HTMLElement>(selector: string) => container.querySelector<T>(selector);
  const testId = (id: string) => $(`[data-testid="${id}"]`);
  const host = () => testId("workspace-host")!;
  const shown = () => !host().className.includes("workspace-closed");
  async function click(id: string) {
    const element = testId(id);
    expect(element, `missing ${id}`).not.toBeNull();
    await act(async () => element!.click());
    await settle();
  }
  async function press(target: Element, key: string) {
    await act(async () => {
      target.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }));
    });
    await settle();
  }

  it("keeps the Files pane across a session switch; Context remounts per sid", async () => {
    await mount("/chat/s/s1");
    expect(testId("conversation-view")).not.toBeNull();
    expect(shown()).toBe(false);

    await click("files-toggle");
    expect(shown()).toBe(true);
    const files = testId("file-workspace")!;
    expect(files.dataset.project).toBe("alpha");
    expect(files.dataset.visible).toBe("true");
    expect(testId("files-toggle")!.getAttribute("aria-pressed")).toBe("true");
    // A user open moves keyboard focus into the pane it shows.
    expect(document.activeElement).toBe($("#ws-pane-files"));

    await go("/chat/s/s2");
    // A fresh SessionView (key={sid}) — but the SAME Files instance.
    expect(testId("conv-title")!.textContent).toBe("title s2");
    expect(testId("file-workspace")).toBe(files);
    expect(files.dataset.instance).toBe("files-1");
    expect(shown()).toBe(true);
    expect(testId("files-toggle")!.getAttribute("aria-pressed")).toBe("true");

    // Context is per sid: SessionView portals its own panel into the slot.
    await click("ctx-toggle");
    expect($('#ws-pane-context [data-testid="context-panel"]')).not.toBeNull();
    expect(contextFetches).toEqual(["s2"]);
    const s2Panel = testId("context-panel");
    await go("/chat/s/s1");
    expect($('#ws-pane-context [data-testid="context-panel"]')).not.toBe(s2Panel);
    expect(contextFetches).toEqual(["s2", "s1"]);

    // Off session pages the workspace hides but stays mounted.
    await go("/");
    expect(testId("home-view")).not.toBeNull();
    expect(shown()).toBe(false);
    expect(testId("file-workspace")).toBe(files);
    expect(testId("context-panel")).toBeNull();
    await go("/chat/s/s2");
    expect(shown()).toBe(true);
    await click("ws-tab-files");
    expect(testId("file-workspace")).toBe(files);
    expect(files.dataset.visible).toBe("true");
  });

  it("maximizes over the main view and restores the untouched split; Escape collapses", async () => {
    localStorage.setItem(WORKSPACE_LAYOUT_KEY, JSON.stringify({ "session-chat": 62, "session-right-workspace": 38 }));
    const setItem = vi.spyOn(Storage.prototype, "setItem");
    await mount("/chat/s/s1");
    await click("files-toggle");
    const maximize = testId("ws-maximize")!;
    expect(maximize.getAttribute("aria-label")).toBe("最大化工作区");

    await click("ws-maximize");
    expect(host().className).toContain("workspace-maximized");
    expect(maximize.getAttribute("aria-pressed")).toBe("true");
    expect(maximize.getAttribute("aria-label")).toBe("恢复并排布局");
    // The main view is hidden, not unmounted.
    expect(testId("conversation-view")).not.toBeNull();

    await click("ws-maximize");
    expect(host().className).not.toContain("workspace-maximized");
    expect(shown()).toBe(true);
    // Neither mode switch rewrote the remembered split.
    expect(setItem.mock.calls.filter(([key]) => key === WORKSPACE_LAYOUT_KEY)).toEqual([]);
    expect(JSON.parse(localStorage.getItem(WORKSPACE_LAYOUT_KEY)!)).toEqual({
      "session-chat": 62,
      "session-right-workspace": 38,
    });

    // Escape from inside a maximized pane: hidden, un-maximized, and focus
    // is handed back to the button that opens it again.
    await click("ws-maximize");
    await press(testId("file-workspace")!, "Escape");
    expect(shown()).toBe(false);
    expect(host().className).not.toContain("workspace-maximized");
    expect(document.activeElement).toBe(testId("files-toggle"));
    await click("files-toggle");
    expect(shown()).toBe(true);
    expect(host().className).not.toContain("workspace-maximized");
  });

  it("Escape and the tab × hand focus back to the header button", async () => {
    await mount("/chat/s/s1");
    await click("ctx-toggle");
    expect(document.activeElement).toBe($("#ws-pane-context"));
    await press(testId("context-panel")!, "Escape");
    expect(shown()).toBe(false);
    expect(document.activeElement).toBe(testId("ctx-toggle"));

    // The header button shows the remembered tab again; pressing it while
    // that tab is on screen hides the workspace (the tab stays).
    await click("ctx-toggle");
    expect(shown()).toBe(true);
    await click("ctx-toggle");
    expect(shown()).toBe(false);
    expect(testId("ws-tab-context")).not.toBeNull();

    // × closes the tab itself.
    await click("ctx-toggle");
    await click("ctx-close");
    expect(testId("ws-tab-context")).toBeNull();
    expect(shown()).toBe(false);
    expect(document.activeElement).toBe(testId("ctx-toggle"));

    // Closing one of two tabs shows the other; focus still returns home.
    await click("files-toggle");
    await click("ctx-toggle");
    await act(async () => $<HTMLButtonElement>('[aria-label="关闭文件面板"]')!.click());
    await settle();
    expect(testId("ws-tab-files")).toBeNull();
    expect(shown()).toBe(true);
    expect(testId("context-panel")).not.toBeNull();
    expect(document.activeElement).toBe(testId("files-toggle"));
  });

  it("remembers open tabs per identity × project and restores them on a project switch", async () => {
    await mount("/chat/s/s1");
    await click("ctx-toggle");
    expect(JSON.parse(localStorage.getItem(workspaceRecordKey("admin", "alpha"))!)).toEqual({
      tabs: [{ id: "context", kind: "context" }],
      active: "context",
      collapsed: false,
    });

    // Another project has its own (empty) memory.
    await go("/chat/s/s3");
    expect(shown()).toBe(false);
    expect(testId("ws-tab-context")).toBeNull();
    expect(testId("ctx-toggle")!.getAttribute("aria-pressed")).toBe("false");
    await click("files-toggle");
    expect(testId("file-workspace")!.dataset.project).toBe("beta");
    expect(JSON.parse(localStorage.getItem(workspaceRecordKey("admin", "beta"))!).active).toBe("files");

    // Back in alpha: its Context tab is back on screen; beta's Files pane
    // never shows alpha.
    await go("/chat/s/s2");
    expect(shown()).toBe(true);
    expect(testId("ws-tab-files")).toBeNull();
    expect($('#ws-pane-context [data-testid="context-panel"]')).not.toBeNull();
    expect(testId("file-workspace")).toBeNull();
  });

  it("restores a remembered workspace on load without stealing focus; other identities' memory is ignored", async () => {
    localStorage.setItem(
      workspaceRecordKey("admin", "alpha"),
      JSON.stringify({ tabs: [{ id: "files", kind: "files" }, { id: "context", kind: "context" }], active: "context" }),
    );
    localStorage.setItem(
      workspaceRecordKey("tenant-b", "beta"),
      JSON.stringify({ tabs: [{ id: "files", kind: "files" }], active: "files" }),
    );
    await mount("/chat/s/s1");
    expect(shown()).toBe(true);
    expect(testId("ctx-toggle")!.getAttribute("aria-pressed")).toBe("true");
    expect($('#ws-pane-context [data-testid="context-panel"]')).not.toBeNull();
    expect(testId("ws-tab-files")).not.toBeNull();
    expect(container.contains(document.activeElement)).toBe(false);

    await go("/chat/s/s3");
    expect(shown()).toBe(false);
    expect(testId("ws-tab-files")).toBeNull();
  });

  it("phone-narrow: a full-screen overlay that never auto-opens; back returns to the chat", async () => {
    width = 390;
    localStorage.setItem(
      workspaceRecordKey("admin", "alpha"),
      JSON.stringify({ tabs: [{ id: "files", kind: "files" }], active: "files" }),
    );
    await mount("/chat/s/s1");
    expect(host().className).toContain("workspace-narrow");
    // The remembered tab is back, but the overlay does not cover the chat.
    expect(testId("ws-tab-files")).not.toBeNull();
    expect(shown()).toBe(false);
    expect(testId("files-toggle")!.getAttribute("aria-pressed")).toBe("false");
    // …and that restore wrote nothing over what a wide screen remembered.
    expect(JSON.parse(localStorage.getItem(workspaceRecordKey("admin", "alpha"))!).collapsed).toBeUndefined();

    await click("files-toggle");
    expect(shown()).toBe(true);
    expect(testId("ws-maximize")).toBeNull();
    const back = testId("ws-collapse")!;
    expect(back.getAttribute("aria-label")).toBe("返回聊天");
    await click("ws-collapse");
    expect(shown()).toBe(false);
    expect(document.activeElement).toBe(testId("files-toggle"));
  });
  it("a chat file link opens in its own project's Files pane only, and only once", async () => {
    HISTORY = { s1: [{ turn_id: "t1", ts: "2026-12-14T10:00:00Z", user: "where?", assistant: "see [lib](src/lib.rs)" }] };
    await mount("/chat/s/s1");
    const link = [...container.querySelectorAll<HTMLAnchorElement>("a")].find((a) => a.textContent === "lib");
    expect(link, "file link rendered").toBeDefined();
    await act(async () => link!.click());
    await settle();
    expect(testId("file-workspace")!.dataset.project).toBe("alpha");
    expect(testId("file-workspace")!.dataset.target).toBe("src/lib.rs");

    // Another project's Files pane never opens alpha's link …
    await go("/chat/s/s3");
    await click("files-toggle");
    expect(testId("file-workspace")!.dataset.project).toBe("beta");
    expect(testId("file-workspace")!.dataset.target).toBe("");

    // … and alpha's pane, mounted again, does not replay a spent link.
    await go("/chat/s/s1");
    expect(testId("file-workspace")!.dataset.project).toBe("alpha");
    expect(testId("file-workspace")!.dataset.target).toBe("");
  });

  it("phone: a newly picked session, or coming back from Home, shows the chat — not the overlay", async () => {
    width = 390;
    await mount("/chat/s/s1");
    await click("files-toggle");
    expect(shown()).toBe(true);
    await go("/chat/s/s2");
    expect(shown()).toBe(false);
    expect(testId("ws-tab-files")).not.toBeNull();

    await click("files-toggle");
    expect(shown()).toBe(true);
    await go("/");
    await go("/chat/s/s2");
    expect(shown()).toBe(false);
  });

  it("desktop: a maximized workspace steps aside for a newly picked session", async () => {
    await mount("/chat/s/s1");
    await click("files-toggle");
    await click("ws-maximize");
    expect(host().className).toContain("workspace-maximized");
    await go("/chat/s/s2");
    expect(host().className).not.toContain("workspace-maximized");
    expect(shown()).toBe(true);
  });

  it("a session whose project is not listed yet keeps the Files pane (hidden until it is known)", async () => {
    await mount("/chat/s/s1");
    await click("files-toggle");
    const files = testId("file-workspace")!;
    // Just created from Home: the rail has not listed it, its project is unknown.
    await go("/chat/s/s9");
    expect(testId("file-workspace")).toBe(files);
    expect(shown()).toBe(false);
    await go("/chat/s/s2");
    expect(testId("file-workspace")).toBe(files);
    expect(shown()).toBe(true);
  });

  it("an Escape the workspace consumed does not also reach window handlers (the StepInspector's close)", async () => {
    await mount("/chat/s/s1");
    await click("files-toggle");
    const windowEscape = vi.fn();
    window.addEventListener("keydown", windowEscape);
    try {
      await press(testId("file-workspace")!, "Escape");
    } finally {
      window.removeEventListener("keydown", windowEscape);
    }
    expect(shown()).toBe(false);
    expect(windowEscape).not.toHaveBeenCalled();
  });

  it("a click made before the identity loads survives the remembered workspace arriving", async () => {
    const key = workspaceRecordKey("admin", "alpha");
    localStorage.setItem(key, JSON.stringify({ tabs: [{ id: "context", kind: "context" }], active: "context" }));
    let release: () => void = () => {};
    meGate = new Promise<void>((resolve) => {
      release = resolve;
    });
    await mount("/chat/s/s1");
    await click("files-toggle");
    expect(testId("files-toggle")!.getAttribute("aria-pressed")).toBe("true");

    await act(async () => release());
    await settle();
    // The user's pick stays on screen; the remembered Context tab joins it,
    // and the merged workspace is what is remembered now.
    expect(testId("files-toggle")!.getAttribute("aria-pressed")).toBe("true");
    expect(testId("ws-tab-context")).not.toBeNull();
    const saved = JSON.parse(localStorage.getItem(key)!);
    expect(saved.active).toBe("files");
    expect(saved.tabs.map((tab: { id: string }) => tab.id)).toEqual(["files", "context"]);
  });
});
