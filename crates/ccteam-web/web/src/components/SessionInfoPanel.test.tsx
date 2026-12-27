// @vitest-environment jsdom
// The session info panel mounted for real (jsdom + mocked fetch): what each
// section says, what it leaves out, and how it keeps itself current.

import { act } from "react";
import { createRoot } from "react-dom/client";
import { MemoryRouter } from "react-router-dom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { HiredSession, NativeTask, SessionInfo } from "../lib/sessionInfoApi";
import { SessionInfoPanel } from "./SessionInfoPanel";

const NOW = "2026-12-27T03:00:00Z";

function info(over: Partial<SessionInfo> = {}): SessionInfo {
  return {
    sid: "s12",
    now: NOW,
    session: {
      sid: "s12",
      project: "demo",
      role: "",
      vendor: "claude",
      title: "Redo the panel",
      permission_mode: "skip",
      host: "local",
      status: "idle",
      residency: "resident",
      waiting_approval: false,
      model: "claude-opus-5-6",
      effort: "xhigh",
      delegation_depth: 0,
      turn_count: 7,
      cost_usd: 1.5,
      tokens_total: 12_345,
      created_at: "2026-12-26T03:00:00Z",
      last_active: "2026-12-27T02:57:00Z",
    },
    turn: null,
    context: null,
    goal: null,
    stop_hook_blocks: null,
    workspace: { dir: "/repo/demo", git: null },
    account: null,
    tasks: { running: [], finished: [] },
    environment: null,
    queue: { parked: 0, scheduled: [] },
    team: { parent: null, children: [], children_omitted: 0, descendants: 0, working: 0 },
    ...over,
  };
}

const task = (over: Partial<NativeTask> = {}): NativeTask => ({
  id: "a1",
  type: "subagent",
  agent_type: "Explore",
  description: "map the code",
  background: true,
  owned_by_subagent: false,
  started_at: "2026-12-27T02:58:48Z",
  ...over,
});

const child = (over: Partial<HiredSession> = {}): HiredSession => ({
  sid: "s20",
  title: "Review the parser",
  vendor: "codex",
  role: "",
  status: "working",
  residency: "resident",
  elapsed_seconds: 60,
  awaited: true,
  last_active: NOW,
  ...over,
});

const realFetch = globalThis.fetch;

describe("SessionInfoPanel", () => {
  let container: HTMLDivElement;
  let root: ReturnType<typeof createRoot>;
  let body: SessionInfo | null;
  let infoCalls: number;
  let contextCalls: number;

  beforeEach(() => {
    vi.useFakeTimers({ shouldAdvanceTime: false });
    container = document.createElement("div");
    document.body.appendChild(container);
    localStorage.clear();
    infoCalls = 0;
    contextCalls = 0;
    // A fresh Response per call; `body: null` = the server is failing.
    globalThis.fetch = vi.fn((url: RequestInfo | URL) => {
      const json = (status: number, value: unknown) =>
        Promise.resolve(new Response(JSON.stringify(value), { status, headers: { "content-type": "application/json" } }));
      if (String(url).endsWith("/context")) {
        contextCalls += 1;
        return json(200, { sid: "s12", live: false, breakdown: null });
      }
      infoCalls += 1;
      return body ? json(200, body) : json(500, { error: "boom" });
    }) as typeof fetch;
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    globalThis.fetch = realFetch;
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  const tick = (ms: number) => act(async () => vi.advanceTimersByTimeAsync(ms));
  async function show(value: SessionInfo | null, refreshKey = "0") {
    body = value;
    const ui = (
      <MemoryRouter>
        <SessionInfoPanel sid="s12" lang="en" refreshKey={refreshKey} />
      </MemoryRouter>
    );
    await act(async () => {
      root ??= createRoot(container);
      root.render(ui);
    });
    await tick(0);
  }
  beforeEach(() => {
    root = createRoot(container);
  });
  const $ = (id: string) => container.querySelector(`[data-testid="${id}"]`);
  const $$ = (id: string) => Array.from(container.querySelectorAll(`[data-testid="${id}"]`));
  const text = (id: string) => $(id)?.textContent ?? "";

  it("an idle session says so and leaves out what it has nothing to say about", async () => {
    await show(info());
    expect(text("si-state")).toBe("Idle");
    expect(text("si-now")).toContain("3 min ago");
    expect(text("si-model")).toBe("claude-opus-5-6");
    expect(text("si-spend")).toContain("$1.50");
    expect(text("si-spend")).toContain("7 turns");
    expect(text("si-tasks")).toContain("No subagents, workflows or commands are running.");
    for (const absent of ["si-elapsed", "si-narration", "si-goal", "si-git", "si-window", "si-quota-5h", "si-team", "si-scheduled"]) {
      expect($(absent), absent).toBeNull();
    }
  });

  it("a working session keeps counting between reads, on the server's clock", async () => {
    vi.setSystemTime(new Date("2031-01-01T00:00:00Z")); // a badly wrong browser clock
    await show(info({
      session: { ...info().session, status: "working" },
      turn: { elapsed_seconds: 60, silent_seconds: 0, narration: "Reading the gateway" },
      tasks: { running: [task({ activity: "Running ls", tokens: 1200, tool_uses: 3 })], finished: [] },
    }));
    expect(text("si-elapsed")).toBe("1m00s");
    expect(text("si-narration")).toBe("Reading the gateway");
    expect(text("si-task")).toContain("1m12s");
    await tick(1_000);
    expect(text("si-elapsed")).toBe("1m01s");
    expect(text("si-task")).toContain("1m13s");
    expect(text("si-task")).toContain("Running ls");
    expect(text("si-task")).toContain("3 tool uses · 1.2k tokens");
  });

  it("says how many messages wait for the turn to end", async () => {
    await show(info({ turn: { elapsed_seconds: 5, silent_seconds: 0 }, queue: { parked: 2, scheduled: [] } }));
    expect(text("si-parked")).toBe("2 messages queued until this turn ends");
    await show(info(), "1");
    expect($("si-parked")).toBeNull();
  });

  it("a finished turn with work left in the background is neither idle nor working", async () => {
    const session = { ...info().session, status: "working" };
    await show(info({ session, tasks: { running: [task({ type: "workflow" })], finished: [] } }));
    expect(text("si-state")).toBe("Background work running");
    await show(info({ session }), "1");
    expect(text("si-state")).toBe("Working");
  });

  it("waiting for approval outranks working", async () => {
    await show(info({ session: { ...info().session, status: "working", waiting_approval: true }, turn: { elapsed_seconds: 5, silent_seconds: 0 } }));
    expect(text("si-state")).toBe("Waiting for approval");
  });

  it("a workflow shows each phase, and the agents of the phase at work", async () => {
    await show(info({
      tasks: {
        running: [task({ id: "w1", type: "workflow", agent_type: "", name: "review-changes", workflow: {
          omitted: 3,
          phases: [{ index: 1, title: "Review" }, { index: 2, title: "Verify" }, { index: 3, title: "Report" }],
          agents: [
            { index: 1, label: "review:bugs", phase: 1, state: "done", duration_ms: 81_000 },
            { index: 2, label: "verify:bugs", phase: 2, state: "progress", started_at: "2026-12-27T02:59:00Z", model: "claude-haiku-5-5", last_tool: "Read", last_tool_summary: "a.rs" },
            { index: 3, label: "verify:perf", phase: 2, state: "start" },
          ],
        } })],
        finished: [],
      },
    }));
    expect(text("si-task")).toContain("review-changes");
    expect($$("si-phase").map((phase) => phase.querySelector(".si-phase-line")!.textContent)).toEqual(["Review1/1", "Verify0/2", "Reportnot started"]);
    expect($$("si-agent").map((agent) => agent.getAttribute("data-state"))).toEqual(["running", "queued"]);
    expect($$("si-agent")[0]!.textContent).toContain("haiku-5-5");
    expect($$("si-agent")[0]!.textContent).toContain("Read a.rs");
    expect(text("si-workflow")).toContain("3 more not listed");
    await act(async () => ($$("si-phase")[0]!.querySelector("button") as HTMLButtonElement).click());
    expect($$("si-agent")[0]!.textContent).toContain("review:bugs");
    expect($$("si-agent")[0]!.textContent).toContain("1m21s");
  });

  it("a finished task says how it ended and opens to its report", async () => {
    await show(info({
      tasks: { running: [], finished: [{ ...task(), outcome: "failed", ended_at: NOW, duration_ms: 8_000, summary: "exit code 1" }] },
    }));
    expect(text("si-finished-task")).toContain("failed");
    expect(text("si-finished-task")).not.toContain("exit code 1");
    await act(async () => ($("si-finished-task")!.querySelector("button") as HTMLButtonElement).click());
    expect(text("si-finished-task")).toContain("exit code 1");
  });

  it("no task report is explained, never shown as nothing running", async () => {
    await show(info({ tasks: null, session: { ...info().session, vendor: "codex" } }));
    expect(text("si-tasks")).toContain("codex does not report subagents or workflows.");
    await show(info({ tasks: null, session: { ...info().session, residency: "released" } }), "1");
    expect(text("si-tasks")).toContain("no process right now");
    expect(text("si-state")).toBe("Released; resumes on next message");
  });

  it("child sessions link to themselves; released ones are folded but counted", async () => {
    await show(info({
      team: {
        parent: { sid: "s3", title: "Lead", vendor: "claude" },
        children: [child({ narration: "…checking bounds" }), child({ sid: "s21", title: "Old", status: "idle", residency: "released", awaited: false, elapsed_seconds: null })],
        children_omitted: 0,
        descendants: 4,
        working: 1,
        cost_usd: 9.25,
        tokens_total: 1_000_000,
      },
    }));
    expect($("si-parent")!.getAttribute("href")).toBe("/chat/s/s3");
    expect($$("si-child")).toHaveLength(1);
    expect($("si-child")!.querySelector("a")!.getAttribute("href")).toBe("/chat/s/s20");
    expect(text("si-child")).toContain("…checking bounds");
    expect(text("si-child")).toContain("result due");
    expect(text("si-team")).toContain("child sessions working: 1");
    expect(text("si-tree-total")).toBe("5 sessions including this one (2 at deeper levels) · $9.25 · 1M tokens");
    await act(async () => ($("si-quiet-toggle") as HTMLButtonElement).click());
    expect($$("si-child")).toHaveLength(2);
  });

  it("shows git, quota and the environment, and flags what needs attention", async () => {
    await show(info({
      context: { used_tokens: 850_000, window_tokens: 1_000_000, pct: 85 },
      account: { five_hour_pct: 17, five_hour_resets_at: "2026-12-27T05:13:00Z", weekly_pct: null },
      workspace: { dir: "/repo/demo", git: { branch: null, ahead: 2, behind: 0, changed: 3, untracked: 1, conflicts: 0 } },
      environment: { cli_version: "2.1.358", permission_mode: "bypassPermissions", output_style: "default", mcp_servers: [{ name: "ccteam", status: "connected" }, { name: "gh", status: "needs-auth" }], tools: 28, agents: 6, skills: 35, plugins: 10 },
      stop_hook_blocks: 4,
    }));
    expect(text("si-git")).toBe("detached HEAD↑24 files changed");
    expect($("si-window")!.className).toContain("warn");
    expect($("si-quota-5h")!.className).not.toContain("warn");
    expect(text("si-quota-5h")).toContain("resets in 2h13m");
    expect($("si-quota-week"), "a window nobody reported is not a zero").toBeNull();
    expect(text("si-stop-hook")).toContain("4 times");
    expect(text("si-environment")).toContain("claude 2.1.358");
    expect($$("si-mcp").map((server) => server.textContent)).toEqual(["ccteamconnected", "ghneeds-auth"]);
    expect(text("si-environment")).not.toContain("Output style");
    expect(text("si-environment")).toContain("Approvals skipped");
  });

  it("follows running work every 2 s, idles slowly, and stops while hidden", async () => {
    await show(info({ turn: { elapsed_seconds: 1, silent_seconds: 0 } }));
    expect(infoCalls).toBe(1);
    await tick(2_000);
    expect(infoCalls).toBe(2);
    body = info();
    await tick(2_000);
    expect(infoCalls).toBe(3);
    await tick(2_000);
    expect(infoCalls, "idle now").toBe(3);
    await tick(13_000);
    expect(infoCalls).toBe(4);
    expect(contextCalls, "the composition is not part of the poll").toBe(1);

    const hidden = vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
    await tick(60_000);
    expect(infoCalls).toBe(4);
    hidden.mockReturnValue("visible");
    await act(async () => document.dispatchEvent(new Event("visibilitychange")));
    await tick(0);
    expect(infoCalls, "back on screen reads at once").toBe(5);
    await tick(15_000);
    expect(infoCalls, "and the poll goes on").toBe(6);
  });

  it("a turn edge re-reads both halves; a failure keeps what is on screen", async () => {
    await show(info());
    await show(info(), "1");
    expect([infoCalls, contextCalls]).toEqual([2, 2]);
    await show(null, "2");
    expect(text("si-error")).toContain("boom");
    expect(text("si-state")).toBe("Idle");
    body = info();
    await tick(15_000);
    expect($("si-error"), "the poll recovers by itself").toBeNull();
  });

  it("Refresh reads both halves again and is busy while it does", async () => {
    await show(info());
    const refresh = $("ctx-refresh") as HTMLButtonElement;
    let release = () => {};
    const answer = globalThis.fetch;
    globalThis.fetch = vi.fn(async (...args: Parameters<typeof fetch>) => {
      await new Promise<void>((resolve) => {
        const before = release;
        release = () => {
          before();
          resolve();
        };
      });
      return answer(...args);
    }) as typeof fetch;
    await act(async () => refresh.click());
    expect(refresh.disabled).toBe(true);
    expect(refresh.getAttribute("aria-label")).toBe("Refreshing…");
    expect(text("si-model"), "what was read stays on screen").toBe("claude-opus-5-6");
    await act(async () => release());
    await tick(0);
    expect(refresh.disabled).toBe(false);
    expect([infoCalls, contextCalls]).toEqual([2, 2]);
  });

  it("is a pane, not a dialog: Escape passes through to the workspace frame", async () => {
    await show(info());
    const escape = new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true });
    await act(async () => $("context-panel")!.dispatchEvent(escape));
    expect(escape.defaultPrevented).toBe(false);
    expect($("ctx-close")).toBeNull();
  });

  it("the context meter leads to the composition, unfolding it", async () => {
    const scrolled = vi.fn();
    Element.prototype.scrollIntoView = scrolled;
    await show(info({ context: { used_tokens: 253_770, window_tokens: 1_000_000, pct: 25.4 } }));
    await act(async () => ($("ctx-fold") as HTMLButtonElement).click());
    expect($("ctx-none")).toBeNull();
    await act(async () => ($("si-window") as HTMLButtonElement).click());
    await tick(0);
    expect($("ctx-none")).not.toBeNull();
    expect(scrolled.mock.instances[0]).toBe($("ctx-section"));
    delete (Element.prototype as Partial<Element>).scrollIntoView;
  });

  it("the context composition folds, stays folded, and is not read while folded", async () => {
    await show(info());
    expect($("ctx-none")).not.toBeNull();
    await act(async () => ($("ctx-fold") as HTMLButtonElement).click());
    expect($("ctx-none")).toBeNull();
    await act(async () => root.unmount());
    root = createRoot(container);
    contextCalls = 0;
    await show(info());
    expect($("ctx-none")).toBeNull();
    expect(contextCalls).toBe(0);
  });
});
