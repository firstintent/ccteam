import { describe, expect, it } from "vitest";

import { BUSY_POLL_MS, IDLE_POLL_MS, agentState, phaseViews, pollDelay, shortDuration, shortModel, taskTree } from "./sessionInfo";
import type { NativeTask, SessionInfo, WorkflowAgent } from "./sessionInfoApi";

const task = (id: string, parent?: string): NativeTask => ({
  id,
  type: "subagent",
  agent_type: "",
  description: id,
  background: false,
  owned_by_subagent: !!parent,
  ...(parent ? { parent_task_id: parent } : {}),
});
const agent = (index: number, state: string, over: Partial<WorkflowAgent> = {}): WorkflowAgent => ({ index, label: `a${index}`, state, ...over });

describe("sessionInfo", () => {
  it("polls fast while anything runs — a turn, a native task or a child session", () => {
    const idle = { turn: null, tasks: { running: [], finished: [] }, team: { working: 0 } } as unknown as SessionInfo;
    expect(pollDelay(null)).toBe(IDLE_POLL_MS);
    expect(pollDelay(idle)).toBe(IDLE_POLL_MS);
    expect(pollDelay({ ...idle, tasks: null })).toBe(IDLE_POLL_MS);
    expect(pollDelay({ ...idle, turn: { elapsed_seconds: 1, silent_seconds: 0 } })).toBe(BUSY_POLL_MS);
    expect(pollDelay({ ...idle, tasks: { running: [task("a")], finished: [] } })).toBe(BUSY_POLL_MS);
    expect(pollDelay({ ...idle, team: { ...idle.team, working: 1 } })).toBe(BUSY_POLL_MS);
  });

  it("writes durations a row has room for", () => {
    expect([-5, 8_000, 192_000, 7_500_000, 273_600_000, NaN].map(shortDuration)).toEqual(["0s", "8s", "3m12s", "2h05m", "3d04h", "0s"]);
  });

  it("nests tasks under the task that started them; an unlisted parent leaves a root", () => {
    const tree = taskTree([task("a"), task("b", "a"), task("c", "b"), task("d", "gone"), task("e", "e")]);
    expect(tree.map((node) => node.task.id)).toEqual(["a", "d", "e"]);
    expect(tree[0]!.children[0]!.task.id).toBe("b");
    expect(tree[0]!.children[0]!.children[0]!.task.id).toBe("c");
  });

  it("reads an agent as queued until it started, and any bad end as failed", () => {
    expect(agentState(agent(1, "start"))).toBe("queued");
    expect(agentState(agent(1, "start", { started_at: "2026-12-27T00:00:00Z" }))).toBe("running");
    expect(agentState(agent(1, "progress", { started_at: "2026-12-27T00:00:00Z" }))).toBe("running");
    expect(agentState(agent(1, "done"))).toBe("done");
    expect(agentState(agent(1, "error"))).toBe("failed");
  });

  it("groups agents by phase, keeps empty phases, and puts strays last", () => {
    const views = phaseViews({
      omitted: 0,
      phases: [{ index: 1, title: "One" }, { index: 2, title: "Two" }],
      agents: [agent(1, "done", { phase: 1 }), agent(2, "error", { phase: 1 }), agent(3, "start"), agent(4, "progress", { phase: 9 })],
    });
    expect(views.map((view) => [view.title, view.over, view.agents.length])).toEqual([["One", 2, 2], ["Two", 0, 0], ["", 0, 2]]);
  });

  it("drops the vendor from a model id already shown beside its harness", () => {
    expect(shortModel("claude-opus-5-6")).toBe("opus-5-6");
    expect(shortModel("gpt-6-codex")).toBe("gpt-6-codex");
    expect(shortModel(null)).toBe("");
  });
});
