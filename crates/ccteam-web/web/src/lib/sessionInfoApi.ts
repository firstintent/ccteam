// `GET /api/v1/sessions/{sid}/info` — everything a person looks up about one
// session, in one poll: what it is doing, what a statusline and the harness's
// `/status` show, its native subagents / workflows / commands, and the
// sessions it hired. The server reads memory only, so polling it is cheap.
//
// `null` always means "not known" and never "none": `tasks: null` is a session
// with no process, or a harness that reports no native tasks.

import { httpError } from "./httpError";
import { sessionUrl, type CswapAccount } from "./sessionsApi";

export type NativeTaskType = "subagent" | "workflow" | "command";
export type TaskOutcome = "completed" | "failed" | "stopped" | "unknown";

export interface WorkflowAgent {
  index: number;
  label: string;
  phase?: number;
  /** The harness's own word: `start` | `progress` | `done` | … */
  state: string;
  model?: string;
  /** Absent while it is only queued. */
  started_at?: string;
  duration_ms?: number;
  tokens?: number;
  tool_uses?: number;
  last_tool?: string;
  last_tool_summary?: string;
  result?: string;
}

export interface WorkflowProgress {
  phases: { index: number; title: string }[];
  agents: WorkflowAgent[];
  /** Agents that exist but are not listed. */
  omitted: number;
}

export interface NativeTask {
  id: string;
  type: NativeTaskType;
  /** A subagent's type (`Explore`…); empty otherwise. */
  agent_type: string;
  description: string;
  background: boolean;
  started_at?: string;
  parent_task_id?: string;
  owned_by_subagent: boolean;
  /** A workflow's name. */
  name?: string;
  activity?: string;
  last_tool?: string;
  tokens?: number;
  tool_uses?: number;
  workflow?: WorkflowProgress;
}

export interface FinishedNativeTask extends NativeTask {
  outcome: TaskOutcome;
  ended_at: string;
  duration_ms: number;
  summary?: string | null;
}

export interface HiredSession {
  sid: string;
  title?: string | null;
  vendor: string;
  model?: string | null;
  role: string;
  status: string;
  residency: string;
  elapsed_seconds?: number | null;
  /** The end of what its running turn has said so far. */
  narration?: string | null;
  /** This session is still owed the result of a task it gave the child. */
  awaited: boolean;
  cost_usd?: number | null;
  tokens_total?: number | null;
  last_active: string;
}

export interface SessionInfo {
  sid: string;
  /** The server clock; every timestamp here is relative to it. */
  now: string;
  session: {
    sid: string;
    project: string;
    role: string;
    vendor: string;
    title?: string | null;
    permission_mode: string;
    host: string;
    status: string;
    residency: string;
    waiting_approval: boolean;
    model?: string | null;
    effort?: string | null;
    claude_account?: CswapAccount | null;
    resume_id?: string | null;
    delegation_depth: number;
    turn_count: number;
    cost_usd?: number | null;
    tokens_total?: number | null;
    created_at: string;
    last_active: string;
  };
  turn: { elapsed_seconds: number; silent_seconds: number; narration?: string | null } | null;
  context: { used_tokens?: number | null; window_tokens: number; pct?: number | null } | null;
  goal: { condition: string; met: boolean; state?: string | null } | null;
  stop_hook_blocks?: number | null;
  workspace: {
    dir: string;
    git: {
      branch: string | null;
      ahead: number | null;
      behind: number | null;
      changed: number;
      untracked: number;
      conflicts: number;
    } | null;
  };
  account: {
    subscription?: string | null;
    five_hour_pct?: number | null;
    five_hour_resets_at?: string | null;
    weekly_pct?: number | null;
    weekly_resets_at?: string | null;
    credits_pct?: number | null;
  } | null;
  tasks: { running: NativeTask[]; finished: FinishedNativeTask[] } | null;
  environment: {
    cli_version?: string;
    cwd?: string;
    permission_mode?: string;
    output_style?: string;
    fast_mode?: string;
    mcp_servers: { name: string; status: string }[];
    tools: number;
    agents: number;
    skills: number;
    plugins: number;
  } | null;
  queue: {
    /** Messages waiting for the running turn to end. */
    parked: number;
    scheduled: { id: string; text: string; send_at: string; status: string }[];
  };
  team: {
    parent: { sid: string; title?: string | null; vendor: string } | null;
    children: HiredSession[];
    children_omitted: number;
    descendants: number;
    working: number;
    /** This session plus everything below it. */
    cost_usd?: number | null;
    tokens_total?: number | null;
  };
}

export function sessionInfoUrl(sid: string): string {
  return `${sessionUrl(sid)}/info`;
}

export async function getSessionInfo(sid: string): Promise<SessionInfo> {
  let res: Response;
  try {
    res = await fetch(sessionInfoUrl(sid), {
      headers: { Accept: "application/json" },
      credentials: "same-origin",
    });
  } catch (e) {
    throw new Error(`network: ${e instanceof Error ? e.message : "connection failed"}`);
  }
  if (res.status === 401) throw new Error("UNAUTHENTICATED");
  if (res.status === 404) throw new Error("NOT_FOUND");
  if (!res.ok) throw await httpError(res);
  return (await res.json()) as SessionInfo;
}
