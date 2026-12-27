//! The session's native tasks — subagents, workflows and shells — mirrored
//! from claude's own `system:task_*` lifecycle. ccteam never folds or counts
//! tool calls to derive any of this: a task runs because claude said it
//! started, and what it is doing is what claude last said about it.

use std::collections::{HashSet, VecDeque};
use std::sync::Mutex as StdMutex;
use std::time::Instant;

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::protocol::SystemMsg;
use crate::{
    FinishedTask, McpServerState, RunningTask, SessionEnvironment, TaskDetail, TaskOutcome,
    WorkflowAgent, WorkflowPhase, WorkflowProgress,
};

/// How many finished tasks a session remembers.
const FINISHED_KEPT: usize = 20;
/// Agents listed per workflow run; the rest is a count. A run may start a
/// thousand, and every reader of the panel would carry them all.
const WORKFLOW_AGENTS_KEPT: usize = 200;
const LINE_CHARS: usize = 200;
const SUMMARY_CHARS: usize = 600;

/// The session's running-task mirror: claude's `system:task_*` list plus the
/// ids claude currently reports as BACKGROUND
/// (`system:background_tasks_changed`, a FULL snapshot re-sent on every
/// change).
///
/// Both live behind ONE lock so the two events agree whichever order they
/// arrive in. claude sends the snapshot just BEFORE the matching `task_started`
/// (probed 2026-08-07), but nothing in the protocol promises that, and a
/// backgrounded task read as blocking is exactly the bug this replaces: an
/// async `Agent` launch vanished from `/status` the moment its launching turn
/// ended, while it kept working for hours.
#[derive(Default)]
pub(super) struct TaskTracker {
    /// Running tasks, in `task_started` order.
    pub(super) tasks: Vec<RunningTask>,
    /// The latest finished tasks, newest first.
    pub(super) finished: VecDeque<FinishedTask>,
    /// Ids from the latest `background_tasks_changed` snapshot.
    pub(super) background_ids: HashSet<String>,
}

impl TaskTracker {
    /// Adopt a fresh background snapshot and re-stamp every tracked task.
    ///
    /// Re-stamping BOTH ways is deliberate: a task claude drops from the
    /// snapshot becomes turn-scoped again, so the turn-end net can still
    /// reclaim it if its terminal event is ever missed — the snapshot narrows
    /// the eviction net, it must never disable it.
    fn set_background(&mut self, ids: HashSet<String>) {
        self.background_ids = ids;
        for t in &mut self.tasks {
            t.backgrounded = self.background_ids.contains(&t.task_id);
        }
    }

    /// The turn ended, so a task that BLOCKS its turn cannot still be running:
    /// drop it in case its terminal event was missed. What the vendor runs in
    /// the background stays until its own terminal event.
    pub(super) fn end_turn(&mut self) {
        let over: Vec<String> = self
            .tasks
            .iter()
            .filter(|t| !t.outlives_turn())
            .map(|t| t.task_id.clone())
            .collect();
        for id in over {
            self.finish(&id, TaskOutcome::Unknown);
        }
    }

    fn finish(&mut self, task_id: &str, outcome: TaskOutcome) {
        let Some(at) = self.tasks.iter().position(|t| t.task_id == task_id) else {
            return;
        };
        let task = self.tasks.remove(at);
        // A subagent's own shell commands are steps of that subagent; keeping
        // them would push the work the user knows by name out of the list.
        if task.task_type == "local_bash" && task.detail.owned_by_subagent {
            return;
        }
        let duration_ms = task.started.elapsed().as_millis() as u64;
        self.finished.push_front(FinishedTask {
            task,
            outcome,
            ended_at: Utc::now(),
            duration_ms,
            summary: None,
        });
        self.finished.truncate(FINISHED_KEPT);
    }

    /// The task's detail, running or already finished: claude closes a task
    /// with `task_updated` and sends its report one line later.
    fn detail_mut(&mut self, task_id: &str) -> Option<&mut TaskDetail> {
        if let Some(at) = self.tasks.iter().position(|t| t.task_id == task_id) {
            return Some(&mut self.tasks[at].detail);
        }
        self.finished
            .iter_mut()
            .find(|f| f.task.task_id == task_id)
            .map(|f| &mut f.task.detail)
    }
}

/// How a task `status` says the task ended, or `None` while it still runs
/// (`running`, `in_progress`, …).
///
/// claude speaks TWO status vocabularies here: `task_notification` closes
/// with `completed`/`failed`/`stopped` (TaskStop and cancel paths emit
/// `stopped`), while `task_updated` patches carry the internal task state
/// whose terminal values are `completed`/`failed`/`killed`. Both kill-words
/// must be in this set: a background workflow has no turn-end eviction (it
/// outlives turns by design), so dropping its one terminal event shows it
/// "running" forever in `/status`.
fn task_outcome(status: &str) -> Option<TaskOutcome> {
    match status {
        "completed" => Some(TaskOutcome::Completed),
        "failed" | "error" | "timed_out" => Some(TaskOutcome::Failed),
        "stopped" | "killed" | "cancelled" | "canceled" | "aborted" => Some(TaskOutcome::Stopped),
        _ => None,
    }
}

/// Reflect one claude `system:task_*` line into the session's task list — the
/// AUTHORITATIVE subagent/workflow source for `/status` and the web panel:
/// - `task_started` → add a [`RunningTask`] (idempotent on `task_id`),
/// - `task_progress` → what it is doing now, and what it has used,
/// - `task_updated` whose `patch.status` is terminal → finished,
/// - `task_notification` whose `status` is terminal → finished (redundant
///   safety), with the task's own report and final usage.
///
/// A plain `Agent` subagent and a workflow task both flow through these events
/// (distinguished by `task_type`). Non-task system subtypes (`init`,
/// `commands_changed`) are ignored.
///
/// `background_tasks_changed` rides the same path but only records WHICH ids
/// the vendor currently runs in the background, so it never seeds the list —
/// `task_started` stays the single membership source.
pub(super) fn reflect_task_event(running_tasks: &StdMutex<TaskTracker>, sys: &SystemMsg) {
    if !(sys.subtype.starts_with("task_") || sys.subtype == "background_tasks_changed") {
        return;
    }
    let Ok(mut tracker) = running_tasks.lock() else {
        return;
    };
    if sys.subtype == "background_tasks_changed" {
        let ids = sys
            .tasks
            .iter()
            .filter(|t| !t.task_id.is_empty())
            .map(|t| t.task_id.clone())
            .collect();
        tracker.set_background(ids);
        return;
    }
    if sys.task_id.is_empty() {
        return;
    }
    match sys.subtype.as_str() {
        "task_started" => {
            // Idempotent: a duplicate `task_started` must not double-insert.
            if tracker.tasks.iter().any(|t| t.task_id == sys.task_id) {
                return;
            }
            let backgrounded = tracker.background_ids.contains(&sys.task_id);
            tracker.tasks.push(RunningTask {
                task_id: sys.task_id.clone(),
                kind: sys.subagent_type.clone(),
                description: sys.description.clone(),
                task_type: sys.task_type.clone(),
                started: Instant::now(),
                backgrounded,
                detail: TaskDetail {
                    started_at: Some(Utc::now()),
                    parent_task_id: text(&sys.parent_task_id, LINE_CHARS),
                    owned_by_subagent: is_true(&sys.owned_by_subagent),
                    name: text(&sys.workflow_name, LINE_CHARS),
                    ..TaskDetail::default()
                },
            });
        }
        "task_progress" => {
            if let Some(detail) = tracker.detail_mut(&sys.task_id) {
                if let Some(activity) = text(&sys.description, LINE_CHARS) {
                    detail.activity = Some(activity);
                }
                if let Some(tool) = text(&sys.last_tool_name, LINE_CHARS) {
                    detail.last_tool = Some(tool);
                }
                apply_usage(detail, sys);
            }
        }
        "task_updated" => {
            let outcome = sys
                .patch
                .as_ref()
                .and_then(|p| p.get("status"))
                .and_then(Value::as_str)
                .and_then(task_outcome);
            if let Some(outcome) = outcome {
                tracker.finish(&sys.task_id, outcome);
            }
        }
        "task_notification" => {
            if let Some(outcome) = task_outcome(&sys.status) {
                tracker.finish(&sys.task_id, outcome);
            }
            if let Some(detail) = tracker.detail_mut(&sys.task_id) {
                apply_usage(detail, sys);
            }
            if let Some(done) = tracker
                .finished
                .iter_mut()
                .find(|f| f.task.task_id == sys.task_id)
            {
                if let Some(ms) = number(sys.usage.as_ref(), "duration_ms") {
                    done.duration_ms = ms;
                }
                if let Some(summary) = text(&sys.summary, SUMMARY_CHARS) {
                    done.summary = Some(summary);
                }
            }
        }
        _ => {}
    }
}

fn apply_usage(detail: &mut TaskDetail, sys: &SystemMsg) {
    let usage = sys.usage.as_ref();
    if let Some(tokens) = number(usage, "total_tokens") {
        detail.tokens = Some(tokens);
    }
    if let Some(uses) = number(usage, "tool_uses") {
        detail.tool_uses = Some(uses);
    }
    if let Some(entries) = sys.workflow_progress.as_ref().and_then(Value::as_array) {
        let omitted = sys
            .workflow_progress_omitted
            .as_ref()
            .and_then(Value::as_u64);
        detail.workflow = Some(workflow_progress(entries, omitted.unwrap_or(0)));
    }
    let calls = sys
        .workflow_agent_tool_calls
        .as_ref()
        .and_then(Value::as_array);
    if let (Some(calls), Some(workflow)) = (calls, detail.workflow.as_mut()) {
        for call in calls {
            let index = number(Some(call), "index");
            if let Some(agent) = workflow.agents.iter_mut().find(|a| Some(a.index) == index) {
                agent.tool_uses = number(Some(call), "toolCalls").or(agent.tool_uses);
            }
        }
    }
}

/// A `workflow_progress` list is the run's whole state, so it replaces what we
/// had.
fn workflow_progress(entries: &[Value], omitted: u64) -> WorkflowProgress {
    let of_type = |kind: &'static str| {
        entries
            .iter()
            .filter(move |e| e.get("type").and_then(Value::as_str) == Some(kind))
    };
    let phases = of_type("workflow_phase")
        .filter_map(|e| {
            Some(WorkflowPhase {
                index: number(Some(e), "index")?,
                title: field(e, "title").unwrap_or_default(),
            })
        })
        .collect();
    let mut agents: Vec<WorkflowAgent> = of_type("workflow_agent")
        .filter_map(|e| {
            Some(WorkflowAgent {
                index: number(Some(e), "index")?,
                label: field(e, "label").unwrap_or_default(),
                phase: number(Some(e), "phaseIndex"),
                state: field(e, "state").unwrap_or_default(),
                model: field(e, "model"),
                started_at: number(Some(e), "startedAt")
                    .and_then(|ms| DateTime::from_timestamp_millis(ms as i64)),
                duration_ms: number(Some(e), "durationMs"),
                tokens: number(Some(e), "tokens"),
                tool_uses: number(Some(e), "toolCalls"),
                last_tool: field(e, "lastToolName"),
                last_tool_summary: field(e, "lastToolSummary"),
                result: field(e, "resultPreview"),
            })
        })
        .collect();
    let cut = agents.len().saturating_sub(WORKFLOW_AGENTS_KEPT);
    if cut > 0 {
        // The oldest finished ones go first: what still runs is what the
        // reader came to see.
        let mut to_drop = cut;
        agents.retain(|a| {
            let drop = to_drop > 0 && a.duration_ms.is_some();
            to_drop -= usize::from(drop);
            !drop
        });
        agents.truncate(WORKFLOW_AGENTS_KEPT);
    }
    WorkflowProgress {
        phases,
        agents,
        omitted: omitted + cut as u64,
    }
}

/// `system:init` as the session's environment; `None` for any other line.
pub(super) fn environment_of(sys: &SystemMsg) -> Option<SessionEnvironment> {
    if !sys.is_init() {
        return None;
    }
    let count = |list: &Option<Value>| list.as_ref().and_then(Value::as_array).map_or(0, Vec::len);
    Some(SessionEnvironment {
        cli_version: text(&sys.claude_code_version, LINE_CHARS),
        // A path is an address: whole or not at all.
        cwd: Some(sys.cwd.clone()).filter(|cwd| !cwd.is_empty()),
        permission_mode: text(&sys.permission_mode, LINE_CHARS),
        output_style: text(&sys.output_style, LINE_CHARS),
        fast_mode: text(&sys.fast_mode_state, LINE_CHARS),
        mcp_servers: sys
            .mcp_servers
            .iter()
            .map(|server| McpServerState {
                name: server.name.clone(),
                status: server.status.clone(),
            })
            .collect(),
        tools: sys.tools.len(),
        agents: count(&sys.agents),
        skills: count(&sys.skills),
        plugins: count(&sys.plugins),
    })
}

fn is_true(value: &Option<Value>) -> bool {
    value.as_ref().and_then(Value::as_bool).unwrap_or(false)
}

fn number(object: Option<&Value>, key: &str) -> Option<u64> {
    object?.get(key)?.as_u64()
}

fn field(object: &Value, key: &str) -> Option<String> {
    text(object.get(key)?.as_str()?, LINE_CHARS)
}

/// `raw` trimmed and cut to `max` characters; `None` when nothing is left.
fn text(raw: &str, max: usize) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    Some(match raw.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &raw[..at]),
        None => raw.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(tracker: &StdMutex<TaskTracker>, lines: &[&str]) {
        for line in lines {
            let sys: SystemMsg = serde_json::from_str(line).unwrap();
            reflect_task_event(tracker, &sys);
        }
    }

    /// Frames recorded from claude 2.1.358: a foreground subagent, the shell
    /// it runs, and the report that arrives AFTER the closing patch.
    #[test]
    fn a_subagent_shows_its_work_then_its_report() {
        let tracker = StdMutex::new(TaskTracker::default());
        feed(
            &tracker,
            &[
                r#"{"type":"system","subtype":"task_started","task_id":"a5","tool_use_id":"tu","description":"fg probe","subagent_type":"general-purpose","is_backgrounded":false,"spawn_depth":1,"task_type":"local_agent"}"#,
                r#"{"type":"system","subtype":"task_progress","task_id":"a5","description":"Running Echo two","usage":{"total_tokens":17558,"tool_uses":2,"duration_ms":1020},"last_tool_name":"Bash"}"#,
                r#"{"type":"system","subtype":"task_started","task_id":"b4","owned_by_subagent":true,"description":"Sleep 4 seconds","parent_task_id":"a5","task_type":"local_bash"}"#,
            ],
        );
        {
            let t = tracker.lock().unwrap();
            let agent = &t.tasks[0];
            assert_eq!(
                agent.description, "fg probe",
                "the label is not the activity"
            );
            assert_eq!(agent.detail.activity.as_deref(), Some("Running Echo two"));
            assert_eq!(agent.detail.last_tool.as_deref(), Some("Bash"));
            assert_eq!(agent.detail.tokens, Some(17558));
            assert_eq!(agent.detail.tool_uses, Some(2));
            assert_eq!(t.tasks[1].detail.parent_task_id.as_deref(), Some("a5"));
            assert!(t.tasks[1].detail.owned_by_subagent);
        }
        feed(
            &tracker,
            &[
                r#"{"type":"system","subtype":"task_notification","task_id":"b4","owned_by_subagent":true,"status":"completed","summary":"Sleep 4 seconds"}"#,
                r#"{"type":"system","subtype":"task_updated","task_id":"a5","patch":{"status":"completed","end_time":1}}"#,
                r#"{"type":"system","subtype":"task_notification","task_id":"a5","status":"completed","summary":"Both commands ran.","usage":{"total_tokens":19296,"tool_uses":2,"duration_ms":6759}}"#,
            ],
        );
        let t = tracker.lock().unwrap();
        assert!(t.tasks.is_empty());
        assert_eq!(t.finished.len(), 1, "a subagent's own shell is not listed");
        let done = &t.finished[0];
        assert_eq!(done.outcome, TaskOutcome::Completed);
        assert_eq!(done.summary.as_deref(), Some("Both commands ran."));
        assert_eq!(done.duration_ms, 6759);
        assert_eq!(done.task.detail.tokens, Some(19296));
    }

    #[test]
    fn a_workflow_shows_its_phases_and_agents() {
        let tracker = StdMutex::new(TaskTracker::default());
        feed(
            &tracker,
            &[
                r#"{"type":"system","subtype":"task_started","task_id":"w1","description":"probe","task_type":"local_workflow","workflow_name":"probe-flow"}"#,
                r#"{"type":"system","subtype":"task_progress","task_id":"w1","description":"One: one:2","usage":{"total_tokens":14394,"tool_uses":1},"last_tool_name":"one:2","workflow_progress":[{"type":"workflow_phase","index":1,"title":"One"},{"type":"workflow_phase","index":2,"title":"Two"},{"type":"workflow_agent","index":1,"label":"one:1","phaseIndex":1,"model":"claude-haiku-5-5","state":"done","startedAt":1798333219171,"tokens":14394,"toolCalls":1,"durationMs":4602,"resultPreview":"1"},{"type":"workflow_agent","index":2,"label":"one:2","phaseIndex":1,"model":"haiku","state":"start","queuedAt":1798333219166}]}"#,
                r#"{"type":"system","subtype":"task_progress","task_id":"w1","description":"One: one:2","workflow_agent_tool_calls":[{"index":2,"toolCalls":3}]}"#,
            ],
        );
        let t = tracker.lock().unwrap();
        let detail = &t.tasks[0].detail;
        assert_eq!(detail.name.as_deref(), Some("probe-flow"));
        let flow = detail.workflow.as_ref().unwrap();
        assert_eq!(flow.phases.len(), 2);
        assert_eq!(flow.agents[0].result.as_deref(), Some("1"));
        assert_eq!(flow.agents[0].duration_ms, Some(4602));
        assert_eq!(flow.agents[1].started_at, None, "queued, not started");
        assert_eq!(flow.agents[1].tool_uses, Some(3), "the light update lands");
        assert_eq!(flow.omitted, 0);
    }

    #[test]
    fn a_huge_workflow_keeps_what_still_runs_and_counts_the_rest() {
        let mut entries: Vec<Value> = (1..=230)
            .map(|i| {
                serde_json::json!({"type":"workflow_agent","index":i,"label":"x","state":"done","durationMs":1})
            })
            .collect();
        entries.push(serde_json::json!({"type":"workflow_agent","index":231,"label":"live","state":"progress"}));
        let flow = workflow_progress(&entries, 5);
        assert_eq!(flow.agents.len(), WORKFLOW_AGENTS_KEPT);
        assert_eq!(flow.agents.last().unwrap().label, "live");
        assert_eq!(flow.omitted, 31 + 5);
    }

    /// A blocking task whose terminal event never came is over with its turn —
    /// and is listed as "we were not told", not as a success.
    #[test]
    fn a_task_cut_short_by_its_turn_is_not_called_a_success() {
        let tracker = StdMutex::new(TaskTracker::default());
        feed(
            &tracker,
            &[
                r#"{"type":"system","subtype":"task_started","task_id":"a1","task_type":"local_agent"}"#,
                r#"{"type":"system","subtype":"task_started","task_id":"w1","task_type":"local_workflow"}"#,
            ],
        );
        let mut t = tracker.lock().unwrap();
        t.end_turn();
        assert_eq!(t.tasks.len(), 1, "the workflow outlives the turn");
        assert_eq!(t.finished[0].outcome, TaskOutcome::Unknown);
    }

    #[test]
    fn the_finished_list_is_bounded_and_newest_first() {
        let tracker = StdMutex::new(TaskTracker::default());
        for i in 0..(FINISHED_KEPT + 5) {
            let start = format!(
                r#"{{"subtype":"task_started","task_id":"t{i}","task_type":"local_agent"}}"#
            );
            let end =
                format!(r#"{{"subtype":"task_notification","task_id":"t{i}","status":"failed"}}"#);
            feed(&tracker, &[&start, &end]);
        }
        let t = tracker.lock().unwrap();
        assert_eq!(t.finished.len(), FINISHED_KEPT);
        assert_eq!(
            t.finished[0].task.task_id,
            format!("t{}", FINISHED_KEPT + 4)
        );
        assert_eq!(t.finished[0].outcome, TaskOutcome::Failed);
    }

    /// New fields in a shape we did not expect cost the detail, never the line.
    #[test]
    fn an_unexpected_shape_never_fails_the_line() {
        let line = r#"{"subtype":"task_progress","task_id":"t1","summary":{"a":1},"usage":"n/a","workflow_progress":7,"last_tool_name":null,"owned_by_subagent":"yes","cwd":3}"#;
        let sys: SystemMsg = serde_json::from_str(line).unwrap();
        assert_eq!(sys.summary, "");
        reflect_task_event(&StdMutex::new(TaskTracker::default()), &sys);
    }

    #[test]
    fn init_reports_the_session_environment() {
        let line = r#"{"subtype":"init","cwd":"/w/tree","tools":["Bash","Edit"],"mcp_servers":[{"name":"ccteam","status":"failed"}],"permissionMode":"bypassPermissions","claude_code_version":"2.1.358","output_style":"default","fast_mode_state":"off","agents":["a"],"skills":["s","t"],"plugins":[]}"#;
        let env = environment_of(&serde_json::from_str(line).unwrap()).unwrap();
        assert_eq!(env.cli_version.as_deref(), Some("2.1.358"));
        assert_eq!(env.cwd.as_deref(), Some("/w/tree"));
        assert_eq!(env.permission_mode.as_deref(), Some("bypassPermissions"));
        assert_eq!(env.mcp_servers[0].status, "failed");
        assert_eq!(
            (env.tools, env.agents, env.skills, env.plugins),
            (2, 1, 2, 0)
        );
        let other: SystemMsg = serde_json::from_str(r#"{"subtype":"status"}"#).unwrap();
        assert!(environment_of(&other).is_none());
    }
}
