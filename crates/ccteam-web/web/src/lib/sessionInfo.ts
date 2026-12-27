// Pure helpers behind the session panel (`SessionInfoPanel.tsx`).

import type {
  NativeTask,
  SessionInfo,
  WorkflowAgent,
  WorkflowProgress,
} from "./sessionInfoApi";

/** While something runs the panel follows it; otherwise it only keeps up with
 *  what happens elsewhere (a child woken from a phone, a quota window). */
export const BUSY_POLL_MS = 2_000;
export const IDLE_POLL_MS = 15_000;

export function pollDelay(info: SessionInfo | null): number {
  if (!info) return IDLE_POLL_MS;
  const busy = info.turn !== null || (info.tasks?.running.length ?? 0) > 0 || info.team.working > 0;
  return busy ? BUSY_POLL_MS : IDLE_POLL_MS;
}

/** `8s` / `3m12s` / `2h05m` / `3d04h` — short enough for a row's end. */
export function shortDuration(ms: number): string {
  const total = Number.isFinite(ms) ? Math.max(0, Math.floor(ms / 1000)) : 0;
  const two = (n: number) => String(n).padStart(2, "0");
  if (total < 60) return `${total}s`;
  if (total < 3_600) return `${Math.floor(total / 60)}m${two(total % 60)}s`;
  if (total < 86_400) return `${Math.floor(total / 3_600)}h${two(Math.floor((total % 3_600) / 60))}m`;
  return `${Math.floor(total / 86_400)}d${two(Math.floor((total % 86_400) / 3_600))}h`;
}

export interface TaskNode {
  task: NativeTask;
  children: TaskNode[];
}

/** Running tasks as the tree they form. A task whose parent is not listed (it
 *  ended, or the harness did not name it) stands on its own. */
export function taskTree(tasks: NativeTask[]): TaskNode[] {
  const nodes = new Map<string, TaskNode>(tasks.map((task) => [task.id, { task, children: [] }]));
  const roots: TaskNode[] = [];
  for (const node of nodes.values()) {
    const parent = node.task.parent_task_id ? nodes.get(node.task.parent_task_id) : undefined;
    if (parent && parent !== node) parent.children.push(node);
    else roots.push(node);
  }
  return roots;
}

export type AgentState = "queued" | "running" | "done" | "failed";

export function agentState(agent: WorkflowAgent): AgentState {
  if (agent.state === "done") return "done";
  if (/fail|error|cancel|kill|stop|skip/.test(agent.state)) return "failed";
  return agent.started_at ? "running" : "queued";
}

export interface PhaseView {
  index: number;
  title: string;
  agents: WorkflowAgent[];
  /** Agents that are over, however they ended. */
  over: number;
}

/** A workflow's agents under their phases, in phase order; agents that name no
 *  known phase come last under an untitled one. */
export function phaseViews(workflow: WorkflowProgress): PhaseView[] {
  const phases: PhaseView[] = workflow.phases.map((phase) => ({ ...phase, agents: [], over: 0 }));
  const loose: PhaseView = { index: 0, title: "", agents: [], over: 0 };
  for (const agent of workflow.agents) {
    const phase = phases.find((p) => p.index === agent.phase) ?? loose;
    phase.agents.push(agent);
    if (["done", "failed"].includes(agentState(agent))) phase.over += 1;
  }
  return loose.agents.length > 0 ? [...phases, loose] : phases;
}

/** `claude-opus-5-6` → `opus-5-6`: the vendor is already on the row. */
export function shortModel(model: string | null | undefined): string {
  return (model ?? "").replace(/^claude-/, "");
}

export function formatCost(usd: number): string {
  return usd >= 100 ? `$${usd.toFixed(0)}` : `$${usd.toFixed(2)}`;
}
