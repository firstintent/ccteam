// The per-session INFO pane of the right workspace — SessionView portals it
// into the workspace's `context` slot (`RightWorkspace.tsx`). It answers, top
// to bottom, what a person opens it for:
//   · now        — what the session is doing, for how long, in its own words;
//   · status line — what a configured terminal statusline shows: model, dir and
//                  git, window, quota, spend;
//   · running    — the harness's own subagents, workflows and commands;
//   · team       — the sessions this one hired, and who hired it;
//   · environment — what the harness's `/status` shows;
//   · context    — what the window is made of (`ContextSection.tsx`): the long
//                  one, so it comes last and the window meter above leads to it.
//
// Live by polling `GET /sessions/{sid}/info` (server memory only) while the
// pane is on screen: every 2 s while something runs, slowly otherwise, never
// while the browser tab is hidden. Turn edges (`refreshKey`) re-read at once.
// A section with nothing to say is left out; a fact nobody reported is a dash
// or a sentence, never a zero.

import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { Link } from "react-router-dom";
import {
  Bot,
  CalendarClock,
  Check,
  ChevronDown,
  ChevronRight,
  CircleSlash,
  Copy,
  CornerLeftUp,
  FolderOpen,
  GitBranch,
  Hourglass,
  RefreshCw,
  SquareTerminal,
  Target,
  TriangleAlert,
  Workflow,
  X,
} from "lucide-react";

import { copyText } from "../lib/clipboard";
import { formatPct, formatTokensCompact, formatTokensExact, relativeTime, truncateMiddle } from "../lib/contextBreakdown";
import { makeT, type Lang } from "../lib/i18n";
import { resetHint } from "../lib/quotaBars";
import {
  agentState,
  formatCost,
  phaseViews,
  pollDelay,
  shortDuration,
  shortModel,
  taskTree,
  type PhaseView,
  type TaskNode,
} from "../lib/sessionInfo";
import {
  getSessionInfo,
  type FinishedNativeTask,
  type HiredSession,
  type NativeTask,
  type SessionInfo,
  type TaskOutcome,
  type WorkflowAgent,
} from "../lib/sessionInfoApi";
import { accountName } from "../lib/sessionsApi";
import { statusDotClass, vendorSpec } from "../lib/vendors";
import { ContextSection, type ContextSectionHandle } from "./ContextSection";
import { VendorChip } from "./VendorChip";
import "./sessionInfo.css";

type T = (key: string) => string;

const sessionPath = (sid: string) => `/chat/s/${encodeURIComponent(sid)}`;

export interface SessionInfoPanelProps {
  sid: string;
  lang: Lang;
  /** Identity of the session's newest state change (a turn started or ended,
   *  an approval opened): every change re-reads the panel. */
  refreshKey?: string | number | null;
}

// ---- live data ----------------------------------------------------------------

interface InfoState {
  info: SessionInfo | null;
  /** `Date.now()` when `info` arrived — elapsed times keep running from it. */
  receivedAt: number;
  error: string | null;
  loading: boolean;
}

function useSessionInfo(sid: string, refreshKey: SessionInfoPanelProps["refreshKey"]) {
  const [state, setState] = useState<InfoState>({ info: null, receivedAt: 0, error: null, loading: true });
  const requestRef = useRef(0);

  const load = useCallback(() => {
    const request = ++requestRef.current;
    getSessionInfo(sid)
      .then((info) => {
        if (request !== requestRef.current) return;
        setState({ info, receivedAt: Date.now(), error: null, loading: false });
      })
      .catch((e: unknown) => {
        if (request !== requestRef.current) return;
        // What was read before stays on screen, next to the failure.
        const error = e instanceof Error ? e.message : String(e);
        setState((current) => ({ ...current, receivedAt: current.info ? current.receivedAt : Date.now(), error, loading: false }));
      });
  }, [sid]);

  useEffect(() => {
    load();
  }, [load, refreshKey]);
  useEffect(
    () => () => {
      requestRef.current += 1;
    },
    [],
  );

  // One read at a time: the next is scheduled off the last one's outcome.
  useEffect(() => {
    if (state.loading) return;
    const timer = window.setTimeout(() => {
      if (document.visibilityState !== "hidden") load();
    }, pollDelay(state.info));
    return () => window.clearTimeout(timer);
  }, [state, load]);
  useEffect(() => {
    const onVisible = () => {
      if (document.visibilityState !== "hidden") load();
    };
    document.addEventListener("visibilitychange", onVisible);
    return () => document.removeEventListener("visibilitychange", onVisible);
  }, [load]);

  const refresh = useCallback(() => {
    setState((current) => ({ ...current, loading: true }));
    load();
  }, [load]);
  return { ...state, refresh };
}

/** `Date.now()`, re-read every second while `running` (else twice a minute). */
function useClock(running: boolean): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), running ? 1_000 : 30_000);
    return () => window.clearInterval(timer);
  }, [running]);
  return now;
}

/** What every row needs to say how long ago / for how long. */
interface Clock {
  /** Now, on the SERVER's clock: a browser clock that is off by minutes must
   *  not show a subagent that ran for −3 minutes. */
  server: number;
  /** Since the last read arrived. */
  sinceRead: number;
}

const since = (iso: string | null | undefined, clock: Clock): string | null => {
  const at = iso ? Date.parse(iso) : NaN;
  return Number.isNaN(at) ? null : shortDuration(clock.server - at);
};

// ---- the panel ------------------------------------------------------------------

export function SessionInfoPanel({ sid, lang, refreshKey }: SessionInfoPanelProps) {
  const t = makeT(lang);
  const { info, receivedAt, error, loading, refresh } = useSessionInfo(sid, refreshKey);
  const [epoch, setEpoch] = useState(0);
  const composition = useRef<ContextSectionHandle | null>(null);
  const running = !!info && (info.turn !== null || (info.tasks?.running.length ?? 0) > 0 || info.team.working > 0);
  const now = useClock(running);
  const clock = useMemo<Clock>(() => {
    const sinceRead = Math.max(0, now - receivedAt);
    return { sinceRead, server: (info ? Date.parse(info.now) : now) + sinceRead };
  }, [now, receivedAt, info]);

  return (
    <aside className="ctx-panel si" role="complementary" aria-label={t("ctxPanelTitle")} data-testid="context-panel">
      <div className="ctx-head">
        <span className="ctx-title si-title" title={info?.session.title ?? undefined}>
          {info?.session.title || t("ctxPanelTitle")}
        </span>
        <span className="si-sid">{sid}</span>
        <button
          type="button"
          className="icon-btn sm"
          aria-label={loading ? t("ctxRefreshing") : t("ctxRefresh")}
          title={t("ctxRefresh")}
          aria-busy={loading}
          disabled={loading}
          data-testid="ctx-refresh"
          onClick={() => {
            refresh();
            setEpoch((n) => n + 1);
          }}
        >
          <RefreshCw className={loading ? "ctx-spin" : undefined} />
        </button>
      </div>
      <div className="ctx-body">
        {error ? (
          <div className="ctx-error" role="alert" data-testid="si-error">
            <span>
              {t("siLoadFailed")}: {error}
            </span>
            <button type="button" className="btn ghost mini" onClick={refresh} disabled={loading}>
              {t("retry")}
            </button>
          </div>
        ) : null}
        {info ? (
          <>
            <Now info={info} clock={clock} lang={lang} t={t} />
            <StatusLine info={info} clock={clock} lang={lang} t={t} onOpenContext={() => composition.current?.open()} />
            <NativeTasks info={info} clock={clock} lang={lang} t={t} />
            <Team info={info} clock={clock} lang={lang} t={t} />
            <Scheduled info={info} lang={lang} t={t} />
          </>
        ) : loading ? (
          <div className="ctx-loading" data-testid="ctx-loading">
            {t("ctxLoading")}
          </div>
        ) : null}
        {info ? <Environment info={info} clock={clock} lang={lang} t={t} /> : null}
        <ContextSection ref={composition} sid={sid} lang={lang} refreshKey={`${refreshKey ?? ""}:${epoch}`} />
      </div>
    </aside>
  );
}

function Section({ title, note, testId, children }: { title: string; note?: ReactNode; testId: string; children: ReactNode }) {
  return (
    <section className="ctx-sec" data-testid={testId}>
      <h4>
        {title}
        {note ? <span className="ctx-h-num">{note}</span> : null}
      </h4>
      {children}
    </section>
  );
}

/** A `▸ label` row that opens what is below it. */
function Disclosure({ label, open, onToggle, testId, className = "" }: { label: ReactNode; open: boolean; onToggle: () => void; testId?: string; className?: string }) {
  return (
    <button type="button" className={`si-more ${className}`} aria-expanded={open} onClick={onToggle} data-testid={testId}>
      {open ? <ChevronDown aria-hidden /> : <ChevronRight aria-hidden />}
      {label}
    </button>
  );
}

// ---- now ------------------------------------------------------------------------

interface SectionProps {
  info: SessionInfo;
  clock: Clock;
  lang: Lang;
  t: T;
}

function Now({ info, clock, lang, t }: SectionProps) {
  const { session, turn, goal } = info;
  const waiting = session.waiting_approval;
  const activity: Record<string, string> = {
    working: t("ctxWorking"),
    idle: t("ctxIdle"),
    stale: t("ctxStale"),
    stuck: t("ctxStuck"),
    detached: t("ctxDetached"),
  };
  const residency: Record<string, string> = {
    released: t("ctxReleased"),
    stopped: t("ctxStopped"),
    external: t("ctxExternal"),
  };
  // The turn is over but what it left running will wake the session again:
  // it is neither idle nor answering.
  const background = !turn && session.status === "working" && (info.tasks?.running.length ?? 0) > 0;
  const word = waiting
    ? t("ctxWaitingApproval")
    : (residency[session.residency] ?? (background ? t("siBackgroundWork") : (activity[session.status] ?? session.status)));
  const dot = waiting ? "dot busy" : statusDotClass(session.status, { off: session.residency in residency });
  const lastActive = relativeTime(session.last_active, clock.server, lang);
  const silent = turn ? turn.silent_seconds * 1000 + clock.sinceRead : 0;
  const refusals = info.stop_hook_blocks ?? 0;
  return (
    <section className="si-now" data-testid="si-now">
      <div className="si-now-line">
        <span className={dot} aria-hidden />
        <b data-testid="si-state">{word}</b>
        {turn ? (
          <span className="si-num" data-testid="si-elapsed">
            {shortDuration(turn.elapsed_seconds * 1000 + clock.sinceRead)}
          </span>
        ) : null}
        <span className="si-aside">
          {turn
            ? silent >= 30_000
              ? `${t("siSilentFor")} ${shortDuration(silent)}`
              : null
            : lastActive
              ? `${t("ctxLastActive")} ${lastActive}`
              : null}
        </span>
      </div>
      {turn?.narration ? (
        <p className="si-said" data-testid="si-narration">
          {turn.narration}
        </p>
      ) : null}
      {goal && goal.condition.trim() ? (
        <div className="si-goal" data-testid="si-goal">
          {goal.met ? <Check aria-hidden /> : <Target aria-hidden />}
          <span title={goal.condition}>
            {goal.met ? t("siGoalMet") : t("siGoal")}: {goal.condition}
            {goal.state ? ` · ${goal.state}` : ""}
          </span>
        </div>
      ) : null}
      {info.queue.parked > 0 ? (
        <div className="si-goal" data-testid="si-parked">
          <Hourglass aria-hidden />
          <span>{t("siParked").replace("{n}", String(info.queue.parked))}</span>
        </div>
      ) : null}
      {refusals > 0 ? (
        <div className="si-goal warn" data-testid="si-stop-hook">
          <TriangleAlert aria-hidden />
          <span>{t("siStopHook").replace("{n}", String(refusals))}</span>
        </div>
      ) : null}
    </section>
  );
}

// ---- the status line --------------------------------------------------------------

interface MeterProps {
  label: string;
  pct: number;
  value: string;
  hint?: string | null;
  warnAt: number;
  title?: string;
  testId: string;
  /** The meter leads to what is behind the number. */
  onOpen?: () => void;
}

function Meter({ label, pct, value, hint, warnAt, title, testId, onOpen }: MeterProps) {
  const warn = pct >= warnAt;
  const className = `si-meter${warn ? " warn" : ""}`;
  const content = (
    <>
      <span className="si-meter-label">{label}</span>
      <span className="si-track" aria-hidden>
        <span style={{ width: `${Math.max(0, Math.min(100, pct))}%` }} />
      </span>
      <span className="si-num">
        {warn ? <TriangleAlert aria-hidden /> : null}
        {value}
      </span>
      {hint ? <span className="si-hint">{hint}</span> : null}
    </>
  );
  return onOpen ? (
    <button type="button" className={className} title={title} data-testid={testId} onClick={onOpen}>
      {content}
    </button>
  ) : (
    <div className={className} title={title} data-testid={testId}>
      {content}
    </div>
  );
}

function StatusLine({ info, clock, lang, t, onOpenContext }: SectionProps & { onOpenContext: () => void }) {
  const { session, workspace, context, account } = info;
  const { git } = workspace;
  const dirty = git ? git.changed + git.untracked + git.conflicts : 0;
  const now = new Date(clock.server);
  const quota = (label: string, pct: number | null | undefined, resetsAt: string | null | undefined, testId: string) =>
    pct == null ? null : (
      <Meter label={label} pct={pct} value={`${pct}%`} hint={resetHint(resetsAt, now, lang)} warnAt={80} testId={testId} />
    );
  return (
    <section className="si-line" data-testid="si-statusline">
      <div className="si-row">
        <VendorChip vendor={session.vendor} />
        <b className="si-model" data-testid="si-model">
          {session.model || t("siModelUnknown")}
        </b>
        {session.effort ? <span className="ctx-tag">{session.effort}</span> : null}
        {session.role ? <span className="ctx-tag">{session.role}</span> : null}
      </div>
      <div className="si-row muted">
        <FolderOpen aria-hidden />
        <span className="si-path" title={workspace.dir} data-testid="si-dir">
          {session.host !== "local" ? `${session.host}:` : ""}
          {truncateMiddle(workspace.dir, 52)}
        </span>
      </div>
      {git ? (
        <div className="si-row muted" data-testid="si-git">
          <GitBranch aria-hidden />
          <span className="si-path">{git.branch ?? t("siDetachedHead")}</span>
          {git.ahead ? <span title={t("siAhead")}>↑{git.ahead}</span> : null}
          {git.behind ? <span title={t("siBehind")}>↓{git.behind}</span> : null}
          <span title={`${t("siChanged")} ${git.changed} · ${t("siUntracked")} ${git.untracked}`}>
            {dirty > 0 ? t("siDirty").replace("{n}", String(dirty)) : t("siClean")}
          </span>
          {git.conflicts > 0 ? <span className="si-warn">{t("siConflicts").replace("{n}", String(git.conflicts))}</span> : null}
        </div>
      ) : null}
      <div className="si-meters">
        {context?.pct != null ? (
          <Meter
            label={t("siWindow")}
            pct={context.pct}
            value={formatPct(context.pct)}
            hint={`${formatTokensCompact(context.used_tokens)} / ${formatTokensCompact(context.window_tokens)}`}
            title={`${formatTokensExact(context.used_tokens)} / ${formatTokensExact(context.window_tokens)} ${t("ctxTokens")} · ${t("siWindowOpen")}`}
            warnAt={80}
            testId="si-window"
            onOpen={onOpenContext}
          />
        ) : null}
        {account ? (
          <>
            {quota(t("siFiveHour"), account.five_hour_pct, account.five_hour_resets_at, "si-quota-5h")}
            {quota(t("siWeek"), account.weekly_pct, account.weekly_resets_at, "si-quota-week")}
            {quota(t("siCredits"), account.credits_pct, null, "si-quota-credits")}
          </>
        ) : null}
      </div>
      <div className="si-row si-spend muted" data-testid="si-spend">
        <span>{session.cost_usd != null ? formatCost(session.cost_usd) : t("ctxUnpriced")}</span>
        {session.tokens_total != null ? (
          <span title={formatTokensExact(session.tokens_total)}>
            {formatTokensCompact(session.tokens_total)} {t("ctxTokens")}
          </span>
        ) : null}
        <span>{t("siTurns").replace("{n}", String(session.turn_count))}</span>
      </div>
    </section>
  );
}

// ---- native subagents / workflows / commands -----------------------------------------

const TASK_ICON = { subagent: Bot, workflow: Workflow, command: SquareTerminal } as const;
const FINISHED_SHOWN = 5;

function NativeTasks({ info, clock, lang, t }: SectionProps) {
  const [showFinished, setShowFinished] = useState(true);
  const [allFinished, setAllFinished] = useState(false);
  const { tasks, session } = info;
  if (!tasks) {
    // Say why, but only where someone would look for them.
    const why =
      session.residency === "resident" ? t("siTasksUnsupported").replace("{harness}", vendorSpec(session.vendor).label) : t("siTasksReleased");
    return (
      <Section title={t("siRunning")} testId="si-tasks">
        <p className="ctx-note">{why}</p>
      </Section>
    );
  }
  const tree = taskTree(tasks.running);
  const finished = allFinished ? tasks.finished : tasks.finished.slice(0, FINISHED_SHOWN);
  return (
    <Section title={t("siRunning")} note={tasks.running.length > 0 ? tasks.running.length : null} testId="si-tasks">
      {tree.length > 0 ? (
        <ul className="si-list">
          {tree.map((node) => (
            <TaskRow key={node.task.id} node={node} clock={clock} lang={lang} t={t} />
          ))}
        </ul>
      ) : (
        <p className="ctx-note">{t("siTasksNone")}</p>
      )}
      {finished.length > 0 ? (
        <>
          <Disclosure
            label={`${t("siFinished")} ${tasks.finished.length}`}
            open={showFinished}
            onToggle={() => setShowFinished((open) => !open)}
            testId="si-finished-toggle"
          />
          {showFinished ? (
            <ul className="si-list" data-testid="si-finished">
              {finished.map((task) => (
                <FinishedRow key={task.id} task={task} clock={clock} lang={lang} t={t} />
              ))}
              {tasks.finished.length > finished.length ? (
                <li>
                  <button type="button" className="si-more" onClick={() => setAllFinished(true)}>
                    {t("siShowAll")}
                  </button>
                </li>
              ) : null}
            </ul>
          ) : null}
        </>
      ) : null}
    </Section>
  );
}

/** A workflow by its name, anything else by what it was asked to do. */
const taskTitle = (task: NativeTask, t: T): string =>
  (task.type === "workflow" ? task.name : null) || task.description || task.agent_type || t(`siType_${task.type}`);

/** `Explore` is worth a tag; the default agent type is not. */
const taskTag = (task: NativeTask, t: T): string =>
  task.type === "subagent" && task.agent_type && task.agent_type !== "general-purpose" ? task.agent_type : t(`siType_${task.type}`);

function Usage({ task, t }: { task: NativeTask; t: T }) {
  const parts = [
    task.tool_uses ? t("siToolUses").replace("{n}", String(task.tool_uses)) : null,
    task.tokens ? `${formatTokensCompact(task.tokens)} ${t("ctxTokens")}` : null,
  ].filter(Boolean);
  return parts.length > 0 ? <span className="si-usage">{parts.join(" · ")}</span> : null;
}

function TaskRow({ node, clock, lang, t }: { node: TaskNode; clock: Clock; lang: Lang; t: T }) {
  const { task, children } = node;
  const Icon = TASK_ICON[task.type];
  const title = taskTitle(task, t);
  return (
    <li className="si-task" data-testid="si-task" data-type={task.type}>
      <div className="si-task-line">
        <Icon aria-hidden />
        <span className="si-name" title={task.description || title}>
          {title}
        </span>
        <span className="ctx-tag">{taskTag(task, t)}</span>
        {task.background && task.type !== "workflow" ? <span className="ctx-tag">{t("siBackground")}</span> : null}
        <span className="si-num">{since(task.started_at, clock)}</span>
      </div>
      {(task.activity && task.type !== "workflow") || task.tokens || task.tool_uses ? (
        <div className="si-sub">
          {task.type !== "workflow" && task.activity ? (
            <span className="si-activity" title={task.activity}>
              {task.activity}
            </span>
          ) : null}
          <Usage task={task} t={t} />
        </div>
      ) : null}
      {task.workflow ? <WorkflowRun task={task} clock={clock} t={t} /> : null}
      {children.length > 0 ? (
        <ul className="si-list nested">
          {children.map((child) => (
            <TaskRow key={child.task.id} node={child} clock={clock} lang={lang} t={t} />
          ))}
        </ul>
      ) : null}
    </li>
  );
}

function WorkflowRun({ task, clock, t }: { task: NativeTask; clock: Clock; t: T }) {
  const workflow = task.workflow!;
  return (
    <div className="si-flow" data-testid="si-workflow">
      {phaseViews(workflow).map((phase) => (
        <Phase key={phase.index} phase={phase} clock={clock} t={t} />
      ))}
      {workflow.omitted > 0 ? <p className="ctx-note">{t("siOmitted").replace("{n}", String(workflow.omitted))}</p> : null}
    </div>
  );
}

/** One phase: how far it is, and its agents while any of them still works. */
function Phase({ phase, clock, t }: { phase: PhaseView; clock: Clock; t: T }) {
  const total = phase.agents.length;
  const active = total > 0 && phase.over < total;
  const [picked, setPicked] = useState<boolean | null>(null);
  const open = picked ?? active;
  return (
    <div className="si-phase" data-testid="si-phase" data-active={active || undefined}>
      <button type="button" className="si-phase-line" aria-expanded={open} disabled={total === 0} onClick={() => setPicked(!open)}>
        {open ? <ChevronDown aria-hidden /> : <ChevronRight aria-hidden />}
        <span className="si-name">{phase.title || t("siNoPhase")}</span>
        <span className="si-track" aria-hidden>
          <span style={{ width: total > 0 ? `${(phase.over / total) * 100}%` : 0 }} />
        </span>
        <span className="si-num">{total > 0 ? `${phase.over}/${total}` : t("siNotStarted")}</span>
      </button>
      {open && total > 0 ? (
        <ul className="si-agents">
          {phase.agents.map((agent) => (
            <AgentRow key={agent.index} agent={agent} clock={clock} t={t} />
          ))}
        </ul>
      ) : null}
    </div>
  );
}

function AgentRow({ agent, clock, t }: { agent: WorkflowAgent; clock: Clock; t: T }) {
  const state = agentState(agent);
  const time = agent.duration_ms != null ? shortDuration(agent.duration_ms) : since(agent.started_at, clock);
  const doing = state === "running" ? [agent.last_tool, agent.last_tool_summary].filter(Boolean).join(" ") : (agent.result ?? "");
  return (
    <li className={`si-agent ${state}`} data-testid="si-agent" data-state={state}>
      <div className="si-task-line">
        {state === "done" ? (
          <Check aria-label={t("siOutcome_completed")} />
        ) : state === "failed" ? (
          <X aria-label={t("siOutcome_failed")} />
        ) : (
          <span className={state === "running" ? "dot busy" : "dot off"} role="img" aria-label={t(state === "running" ? "ctxWorking" : "siQueued")} />
        )}
        <span className="si-name" title={agent.label}>
          {agent.label}
        </span>
        {agent.model ? <span className="si-usage">{shortModel(agent.model)}</span> : null}
        {agent.tokens ? <span className="si-usage">{formatTokensCompact(agent.tokens)}</span> : null}
        <span className="si-num">{time ?? t("siQueued")}</span>
      </div>
      {doing ? (
        <div className="si-sub">
          <span className="si-activity" title={doing}>
            {doing}
          </span>
        </div>
      ) : null}
    </li>
  );
}

const OUTCOME_ICON: Record<TaskOutcome, typeof Check> = {
  completed: Check,
  failed: X,
  stopped: CircleSlash,
  unknown: CircleSlash,
};

function FinishedRow({ task, clock, lang, t }: { task: FinishedNativeTask; clock: Clock; lang: Lang; t: T }) {
  const [open, setOpen] = useState(false);
  const Icon = OUTCOME_ICON[task.outcome];
  const detail = task.summary || task.workflow;
  return (
    <li className={`si-task done ${task.outcome}`} data-testid="si-finished-task" data-outcome={task.outcome}>
      <button type="button" className="si-task-line" aria-expanded={detail ? open : undefined} disabled={!detail} onClick={() => setOpen((o) => !o)}>
        <Icon aria-label={t(`siOutcome_${task.outcome}`)} />
        <span className="si-name" title={task.description}>
          {taskTitle(task, t)}
        </span>
        <span className="ctx-tag">{taskTag(task, t)}</span>
        {task.outcome !== "completed" ? <span className="ctx-tag">{t(`siOutcome_${task.outcome}`)}</span> : null}
        <span className="si-num" title={relativeTime(task.ended_at, clock.server, lang) ?? undefined}>
          {shortDuration(task.duration_ms)}
        </span>
      </button>
      {open ? (
        <div className="si-report">
          <Usage task={task} t={t} />
          {task.summary ? <p>{task.summary}</p> : null}
          {task.workflow ? <WorkflowRun task={task} clock={clock} t={t} /> : null}
        </div>
      ) : null}
    </li>
  );
}

// ---- the sessions around this one ---------------------------------------------------

function Team({ info, clock, lang, t }: SectionProps) {
  const [showQuiet, setShowQuiet] = useState(false);
  const { team } = info;
  if (!team.parent && team.descendants === 0) return null;
  const held = (child: HiredSession) => child.residency === "resident" || child.residency === "detached";
  const live = team.children.filter((child) => held(child) || child.awaited);
  const quiet = team.children.filter((child) => !live.includes(child));
  const deeper = team.descendants - team.children.length - team.children_omitted;
  return (
    <Section
      title={t("siTeam")}
      note={team.working > 0 ? t("siTeamWorking").replace("{n}", String(team.working)) : null}
      testId="si-team"
    >
      {team.parent ? (
        <Link className="si-parent" to={sessionPath(team.parent.sid)} data-testid="si-parent">
          <CornerLeftUp aria-hidden />
          <span>{t("parentSession")}</span>
          <VendorChip vendor={team.parent.vendor} />
          <span className="si-name">{team.parent.title || team.parent.sid}</span>
          <span className="si-sid">{team.parent.sid}</span>
        </Link>
      ) : null}
      {live.length > 0 ? (
        <ul className="si-list">
          {live.map((child) => (
            <ChildRow key={child.sid} child={child} clock={clock} lang={lang} t={t} />
          ))}
        </ul>
      ) : null}
      {quiet.length > 0 ? (
        <>
          <Disclosure
            label={`${t("siReleasedChildren")} ${quiet.length + team.children_omitted}`}
            open={showQuiet}
            onToggle={() => setShowQuiet((open) => !open)}
            testId="si-quiet-toggle"
          />
          {showQuiet ? (
            <ul className="si-list">
              {quiet.map((child) => (
                <ChildRow key={child.sid} child={child} clock={clock} lang={lang} t={t} />
              ))}
              {team.children_omitted > 0 ? <li className="ctx-note">{t("siOmitted").replace("{n}", String(team.children_omitted))}</li> : null}
            </ul>
          ) : null}
        </>
      ) : null}
      {team.descendants > 0 ? (
        <p className="si-total" data-testid="si-tree-total">
          {t("siTreeTotal").replace("{n}", String(team.descendants + 1))}
          {deeper > 0 ? ` (${t("siDeeper").replace("{n}", String(deeper))})` : ""}
          {team.cost_usd != null ? ` · ${formatCost(team.cost_usd)}` : ""}
          {team.tokens_total != null ? ` · ${formatTokensCompact(team.tokens_total)} ${t("ctxTokens")}` : ""}
        </p>
      ) : null}
    </Section>
  );
}

function ChildRow({ child, clock, lang, t }: { child: HiredSession; clock: Clock; lang: Lang; t: T }) {
  const held = child.residency === "resident" || child.residency === "detached";
  const words: Record<string, string> = { working: t("ctxWorking"), stuck: t("ctxStuck"), stale: t("ctxStale"), detached: t("ctxDetached") };
  const state = held ? (words[child.status] ?? t("ctxIdle")) : child.residency === "stopped" ? t("ctxStopped") : t("siReleased");
  const time =
    child.elapsed_seconds != null
      ? shortDuration(child.elapsed_seconds * 1000 + clock.sinceRead)
      : relativeTime(child.last_active, clock.server, lang);
  return (
    <li className="si-task" data-testid="si-child" data-status={child.status}>
      <Link className="si-task-line" to={sessionPath(child.sid)}>
        <span className={statusDotClass(child.status, { off: !held })} role="img" aria-label={state} title={state} />
        <VendorChip vendor={child.vendor} />
        <span className="si-name" title={child.title ?? undefined}>
          {child.title || child.role || child.sid}
        </span>
        {child.awaited ? (
          <span className="ctx-tag" title={t("siAwaitedTip")}>
            {t("siAwaited")}
          </span>
        ) : null}
        <span className="si-num">{time}</span>
      </Link>
      <div className="si-sub">
        <span className="si-activity" title={child.narration ?? undefined}>
          {child.narration || [child.sid, shortModel(child.model)].filter(Boolean).join(" · ")}
        </span>
        {child.cost_usd != null ? <span className="si-usage">{formatCost(child.cost_usd)}</span> : null}
      </div>
    </li>
  );
}

function Scheduled({ info, lang, t }: Omit<SectionProps, "clock">) {
  const items = info.queue.scheduled;
  if (items.length === 0) return null;
  const locale = lang === "en" ? "en-US" : "zh-CN";
  return (
    <Section title={t("siScheduled")} note={items.length} testId="si-scheduled">
      <ul className="si-list">
        {items.map((item) => (
          <li className="si-task" key={item.id}>
            <div className="si-task-line">
              <CalendarClock aria-hidden />
              <span className="si-name" title={item.text}>
                {item.text}
              </span>
              {item.status === "failed" ? <span className="ctx-tag warn">{t("siOutcome_failed")}</span> : null}
              <span className="si-num">
                {new Date(item.send_at).toLocaleString(locale, { month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" })}
              </span>
            </div>
          </li>
        ))}
      </ul>
    </Section>
  );
}

// ---- the environment ------------------------------------------------------------------

/** ccteam's own word before the first turn, the harness's after it. */
const PERMISSION_WORD: Record<string, string> = {
  skip: "siPermissionSkip",
  bypassPermissions: "siPermissionSkip",
  hitl: "siPermissionAsk",
  default: "siPermissionAsk",
};

function Environment({ info, clock, lang, t }: SectionProps) {
  const { session, environment: env } = info;
  const vendor = vendorSpec(session.vendor).label;
  const locale = lang === "en" ? "en-US" : "zh-CN";
  const created = new Date(session.created_at);
  const rows: [string, ReactNode][] = [];
  const add = (label: string, value: ReactNode) => {
    if (value !== null && value !== undefined && value !== "") rows.push([label, value]);
  };
  add("Harness", env?.cli_version ? `${vendor} ${env.cli_version}` : vendor);
  const permission = env?.permission_mode ?? session.permission_mode;
  add(t("siPermission"), PERMISSION_WORD[permission] ? t(PERMISSION_WORD[permission]) : permission);
  add(t("siAccount"), session.claude_account ? accountName(session.claude_account) : null);
  if (env?.output_style && env.output_style !== "default") add(t("siOutputStyle"), env.output_style);
  if (env?.fast_mode && env.fast_mode !== "off") add(t("siFastMode"), env.fast_mode);
  if (env) {
    add(
      "MCP",
      env.mcp_servers.length > 0 ? (
        <ul className="si-mcp">
          {env.mcp_servers.map((server) => {
            const ok = server.status === "connected";
            return (
              <li key={server.name} data-testid="si-mcp" data-ok={ok}>
                {ok ? <Check aria-hidden /> : <TriangleAlert aria-hidden />}
                {server.name}
                <span className={ok ? "si-usage" : "si-warn"}>{ok ? t("siConnected") : server.status}</span>
              </li>
            );
          })}
        </ul>
      ) : (
        t("siNone")
      ),
    );
    add(
      t("siLoaded"),
      t("siLoadedCounts")
        .replace("{tools}", String(env.tools))
        .replace("{skills}", String(env.skills))
        .replace("{agents}", String(env.agents))
        .replace("{plugins}", String(env.plugins)),
    );
  }
  add(t("project"), session.project);
  add(t("host"), session.host);
  if (session.delegation_depth > 0) add(t("depth"), session.delegation_depth);
  if (!Number.isNaN(created.getTime())) {
    add(
      t("siCreated"),
      <time dateTime={session.created_at} title={created.toLocaleString(locale)}>
        {relativeTime(session.created_at, clock.server, lang)}
      </time>,
    );
  }
  add("Resume ID", session.resume_id ? <CopyValue value={session.resume_id} t={t} /> : null);
  return (
    <Section title={t("siEnvironment")} testId="si-environment">
      <dl className="ctx-facts">
        {rows.map(([label, value]) => (
          <div key={label} className="si-fact">
            <dt>{label}</dt>
            <dd>{value}</dd>
          </div>
        ))}
      </dl>
    </Section>
  );
}

function CopyValue({ value, t }: { value: string; t: T }) {
  const [result, setResult] = useState<"copied" | "failed" | null>(null);
  useEffect(() => {
    if (!result) return;
    const timer = window.setTimeout(() => setResult(null), 1_500);
    return () => window.clearTimeout(timer);
  }, [result]);
  return (
    <button
      type="button"
      className="si-copy"
      title={`${t("copy")} ${value}`}
      data-testid="si-resume"
      onClick={() => void copyText(value).then((ok) => setResult(ok ? "copied" : "failed"))}
    >
      <code>{value}</code>
      {result === "copied" ? <Check aria-hidden /> : <Copy aria-hidden />}
      <span role="status">{result === "copied" ? t("replyCopied") : result === "failed" ? t("siCopyFailed") : ""}</span>
    </button>
  );
}
