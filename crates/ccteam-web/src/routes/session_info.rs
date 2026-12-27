//! `GET /api/v1/sessions/{sid}/info` — everything a person looks up about one
//! session, in one answer: what it is doing now, what a configured statusline
//! and the harness's `/status` show, the native subagents / workflows / shells
//! it runs, and the sessions it hired.
//!
//! **Made to be polled** by an open panel: every read is process memory or an
//! incrementally folded file, and nothing asks a model or a vendor's network.
//! The two facts that cost more — the git state and the whole hired tree, which
//! reads every session record of the project — are kept for [`SLOW_TTL`].
//!
//! What the context window is made of stays on `/context`: that one asks the
//! harness, and only changes at turn boundaries.

use std::collections::{HashMap, HashSet};
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::{
    extract::{Path, State},
    response::{IntoResponse, Response},
    Extension, Json,
};
use ccteam_harness::{
    execution::session_status::read_status_file, FinishedTask, NativeTasks, RunningTask,
    SessionMeta, ThreadStatus,
};
use ccteam_im::gateway::{residency_of_meta, SessionView};
use serde::Serialize;
use serde_json::{json, Value};

use super::sessions_api::{gate_sid, no_gateway, unknown_session, ProjectActivity};
use crate::auth::Identity;
use crate::state::AppState;

/// How long the git state and the hired tree are reused between polls.
const SLOW_TTL: Duration = Duration::from_secs(15);
/// A session that cannot answer its status in time is shown without it.
const STATUS_DEADLINE: Duration = Duration::from_millis(750);
/// Direct children listed; the rest is a count.
const CHILDREN_SHOWN: usize = 50;
const NARRATION_CHARS: usize = 280;
const CHILD_NARRATION_CHARS: usize = 140;

/// `(sid, working directory)` → when it was read, and what.
type Kept = HashMap<(String, PathBuf), (Instant, Arc<Slow>)>;

/// The facts kept between polls, per session and working directory.
#[derive(Default)]
pub(crate) struct SlowFacts {
    kept: Mutex<Kept>,
}

struct Slow {
    git: Option<GitState>,
    /// Every session record of the project that has a parent.
    hired: Vec<SessionMeta>,
}

impl SlowFacts {
    async fn read(&self, sid: &str, project_dir: &FsPath, work_dir: Option<&FsPath>) -> Arc<Slow> {
        let key = (
            sid.to_string(),
            work_dir.unwrap_or(project_dir).to_path_buf(),
        );
        if let Some((at, facts)) = self.lock().get(&key) {
            if at.elapsed() < SLOW_TTL {
                return Arc::clone(facts);
            }
        }
        let dir = project_dir.to_path_buf();
        let hired = tokio::task::spawn_blocking(move || {
            ccteam_harness::list_session_metas(&dir)
                .into_iter()
                .filter(|meta| meta.parent_sid.is_some())
                .collect()
        });
        let git = async {
            match work_dir {
                Some(dir) => git_state(dir).await,
                None => None,
            }
        };
        let (hired, git) = tokio::join!(hired, git);
        let facts = Arc::new(Slow {
            git,
            hired: hired.unwrap_or_default(),
        });
        let mut kept = self.lock();
        kept.retain(|_, (at, _)| at.elapsed() < SLOW_TTL);
        kept.insert(key, (Instant::now(), Arc::clone(&facts)));
        facts
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Kept> {
        self.kept
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
struct GitState {
    /// `None` = detached HEAD.
    branch: Option<String>,
    /// Commits ahead of / behind the upstream; `None` without one.
    ahead: Option<u64>,
    behind: Option<u64>,
    changed: usize,
    untracked: usize,
    conflicts: usize,
}

async fn git_state(dir: &FsPath) -> Option<GitState> {
    let args = [
        "status",
        "--porcelain=v2",
        "--branch",
        "--untracked-files=normal",
    ];
    let output = super::files::read_git(dir, &args).await?;
    Some(parse_git_status(&String::from_utf8_lossy(&output)))
}

fn parse_git_status(output: &str) -> GitState {
    let mut state = GitState::default();
    for line in output.lines() {
        if let Some(head) = line.strip_prefix("# branch.head ") {
            state.branch = (head != "(detached)").then(|| head.to_string());
        } else if let Some(counts) = line.strip_prefix("# branch.ab ") {
            let mut counts = counts.split(' ');
            let mut next = |sign| counts.next()?.strip_prefix(sign)?.parse().ok();
            state.ahead = next('+');
            state.behind = next('-');
        } else {
            match line.as_bytes().first() {
                Some(b'1' | b'2') => state.changed += 1,
                Some(b'u') => state.conflicts += 1,
                Some(b'?') => state.untracked += 1,
                _ => {}
            }
        }
    }
    state
}

/// One session of the hired tree, whether or not it holds a process.
struct Member {
    parent: Option<String>,
    title: Option<String>,
    vendor: String,
    model: Option<String>,
    role: String,
    residency: String,
    cost_usd: Option<f64>,
    tokens_total: Option<u64>,
    last_active: String,
}

impl Member {
    fn of_record(meta: &SessionMeta) -> Self {
        Self {
            parent: meta.parent_sid.clone(),
            title: meta.title.clone(),
            vendor: ccteam_im::delegation::vendor_key(meta.vendor).to_string(),
            model: meta.model.clone().or_else(|| meta.observed_model.clone()),
            role: meta.role.clone(),
            residency: residency_of_meta(meta).to_string(),
            cost_usd: meta.cost_usd,
            tokens_total: meta.tokens_total,
            last_active: meta.last_active.clone(),
        }
    }

    fn of_view(view: &SessionView) -> Self {
        Self {
            parent: view.parent_sid.clone(),
            title: view.title.clone(),
            vendor: view.vendor.clone(),
            model: view.model.clone(),
            role: view.role.clone(),
            residency: view.residency.clone(),
            cost_usd: view.cost_usd,
            tokens_total: view.tokens_total,
            last_active: view.last_active.clone(),
        }
    }
}

/// Every session below `sid`, any depth.
fn descendants(sid: &str, members: &HashMap<String, Member>) -> HashSet<String> {
    let mut by_parent: HashMap<&str, Vec<&String>> = HashMap::new();
    for (child, member) in members {
        if let Some(parent) = member.parent.as_deref() {
            by_parent.entry(parent).or_default().push(child);
        }
    }
    let mut found = HashSet::new();
    let mut frontier = vec![sid];
    while let Some(parent) = frontier.pop() {
        for &child in by_parent.get(parent).into_iter().flatten() {
            if child != sid && found.insert(child.clone()) {
                frontier.push(child);
            }
        }
    }
    found
}

/// The end of what a turn has said so far, on one line.
fn narration_line(text: &str, already_cut: bool, max: usize) -> Option<String> {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.is_empty() {
        return None;
    }
    let (tail, dropped) = ccteam_harness::bounded_tail(&flat, max);
    Some(if dropped > 0 || already_cut {
        format!("…{tail}")
    } else {
        tail
    })
}

fn task_json(task: &RunningTask) -> Value {
    let mut out = serde_json::to_value(&task.detail).unwrap_or_else(|_| json!({}));
    out["id"] = json!(task.task_id);
    // The vendor's vocabulary, folded to the three things a person tells apart.
    out["type"] = json!(match task.task_type.as_str() {
        "local_workflow" => "workflow",
        "local_bash" => "command",
        _ => "subagent",
    });
    out["agent_type"] = json!(task.kind);
    out["description"] = json!(task.description);
    out["background"] = json!(task.backgrounded);
    out
}

fn finished_json(done: &FinishedTask) -> Value {
    let mut out = task_json(&done.task);
    out["outcome"] = json!(done.outcome);
    out["ended_at"] = json!(done.ended_at);
    out["duration_ms"] = json!(done.duration_ms);
    out["summary"] = json!(done.summary);
    out
}

fn tasks_json(tasks: &NativeTasks) -> Value {
    json!({
        "running": tasks.running.iter().map(task_json).collect::<Vec<_>>(),
        "finished": tasks.finished.iter().map(finished_json).collect::<Vec<_>>(),
    })
}

/// `GET /api/v1/sessions/{sid}/info`
#[utoipa::path(
    get,
    path = "/api/v1/sessions/{sid}/info",
    tag = "sessions",
    params(("sid" = String, Path, description = "Gateway session id (`s{n}`)")),
    responses(
        (status = 200, description = "Live session facts, cheap enough to poll: `{sid, now, session, turn, context, goal, stop_hook_blocks, workspace, account, tasks, environment, queue, team}`. `session` = durable facts + `status`/`residency` (released and stopped sessions answer too). `turn` = the turn in flight `{elapsed_seconds, silent_seconds, narration}` or null. `workspace` = `{dir, git:{branch, ahead, behind, changed, untracked, conflicts}|null}`. `account` = the harness account's rate-limit windows. `tasks` = the harness's own subagents / workflows / shells `{running, finished}`, null when the session holds no process or its harness reports none; a workflow task carries `workflow:{phases, agents, omitted}`. `queue` = `{parked, scheduled}`: messages waiting for the running turn to end, and one-shot timed ones. `environment` = what the harness's own `/status` shows (CLI version, cwd, permission mode, MCP servers). `team` = `{parent, children, children_omitted, descendants, working, cost_usd, tokens_total}`, totals including this session. `now` is the server clock every timestamp is relative to.", body = serde_json::Value),
        (status = 404, description = "Unknown session"),
        (status = 503, description = "No live gateway (standalone web)"),
    ),
)]
pub(crate) async fn handle_session_info(
    State(app): State<AppState>,
    Extension(identity): Extension<Identity>,
    Path(sid): Path<String>,
) -> Response {
    if let Some(deny) = gate_sid(&app, &identity, &sid).await {
        return deny;
    }
    let Some(gw) = app.gateway.as_ref() else {
        return no_gateway();
    };
    // One lock hold for every in-memory fact, so the answer describes one
    // moment; everything that waits runs after it is dropped.
    let (meta, dir, residency, handle, views, turns, awaited, narrators, parent, queued, pending) = {
        let mut guard = ccteam_im::latency::gateway_lock(gw, "web.sessions.info").await;
        let (Some(meta), Some(resolved)) = (
            guard.session_meta_snapshot(&sid),
            guard.session_resolve_any(&sid),
        ) else {
            return unknown_session(&sid);
        };
        let views: Vec<SessionView> = guard
            .session_views()
            .into_iter()
            .filter(|view| view.project == meta.slug)
            .collect();
        let turns = guard.live_turns();
        let narrators: Vec<_> = views
            .iter()
            .filter(|view| view.parent_sid.as_deref() == Some(sid.as_str()))
            .filter(|view| turns.contains_key(&view.sid))
            .filter_map(|view| Some((view.sid.clone(), guard.session_status_handle(&view.sid)?)))
            .collect();
        let parent = meta
            .parent_sid
            .as_deref()
            .and_then(|parent| guard.session_meta_snapshot(parent));
        (
            meta,
            resolved.project_dir,
            guard.session_residency(&sid),
            guard.session_status_handle(&sid),
            views,
            turns,
            guard.armed_delegation_watch_sids(),
            narrators,
            parent,
            guard.scheduled_items_for_sid(&sid).unwrap_or_default(),
            guard.pending_handle(),
        )
    };
    let waiting_approval = pending.lock().await.pending_for_sid(&sid).is_some();

    let (status, environment, tasks, account, narration) = match handle {
        Some((adapter, thread)) => {
            let status = tokio::time::timeout(
                STATUS_DEADLINE,
                ccteam_im::gateway::resolved_thread_status(
                    Arc::clone(&adapter),
                    thread.clone(),
                    &sid,
                ),
            );
            let (status, environment, tasks, account) = tokio::join!(
                status,
                adapter.environment(&thread),
                adapter.native_tasks(&thread),
                adapter.account_usage(&thread),
            );
            (
                status.unwrap_or_default(),
                environment,
                tasks,
                account,
                adapter.in_flight_narration(&thread),
            )
        }
        None => {
            let (dir, sid) = (dir.clone(), sid.clone());
            let status = tokio::task::spawn_blocking(move || read_status_file(&dir, &sid))
                .await
                .ok()
                .flatten();
            (
                status.unwrap_or_else(ThreadStatus::default),
                None,
                None,
                None,
                None,
            )
        }
    };

    // The project directory of another machine is not a path here.
    let local = meta.host.is_empty() || meta.host == "local";
    let work_dir = environment
        .as_ref()
        .and_then(|env| env.cwd.as_ref())
        .map_or_else(|| dir.clone(), PathBuf::from);
    let parked = {
        let (dir, sid) = (dir.clone(), sid.clone());
        tokio::task::spawn_blocking(move || {
            ccteam_harness::execution::claude_stream_json::retained_input(&dir, &sid)
                .parked
                .len()
        })
    };
    let (slow, parked) = tokio::join!(
        app.session_info
            .read(&sid, &dir, local.then_some(work_dir.as_path())),
        parked,
    );

    let activity = ProjectActivity::new(&app.progress_projection, &meta.slug);
    let activity_of = |sid: &str, residency: &str| {
        if residency == "detached" {
            return residency.to_string();
        }
        activity
            .resolve(sid, turns.get(sid).copied())
            .status
            .activity
            .to_string()
    };

    // A record on disk first, then the live row over it: a child hired since
    // the last slow read is already there, and its state is this moment's.
    let mut members: HashMap<String, Member> = slow
        .hired
        .iter()
        .map(|meta| (meta.sid.clone(), Member::of_record(meta)))
        .collect();
    for view in &views {
        members.insert(view.sid.clone(), Member::of_view(view));
    }
    let family = descendants(&sid, &members);
    let said: HashMap<&str, String> = narrators
        .iter()
        .filter_map(|(child, (adapter, thread))| {
            let said = adapter.in_flight_narration(thread)?;
            let line = narration_line(&said.text, said.truncated(), CHILD_NARRATION_CHARS)?;
            Some((child.as_str(), line))
        })
        .collect();
    let mut working = 0;
    let mut children = Vec::new();
    for child in &family {
        let member = &members[child];
        let status = activity_of(child, &member.residency);
        let busy = matches!(status.as_str(), "working" | "stuck");
        working += usize::from(busy);
        if member.parent.as_deref() != Some(sid.as_str()) {
            continue;
        }
        let rank = match (busy, member.residency.as_str()) {
            (true, _) => 0,
            (false, "resident" | "detached") => 1,
            _ => 2,
        };
        children.push((
            rank,
            std::cmp::Reverse(member.last_active.clone()),
            json!({
                "sid": child, "title": member.title, "vendor": member.vendor,
                "model": member.model, "role": member.role,
                "status": status, "residency": member.residency,
                "elapsed_seconds": turns.get(child).map(|turn| turn.elapsed_seconds),
                "narration": said.get(child.as_str()),
                "awaited": awaited.contains(child),
                "cost_usd": member.cost_usd, "tokens_total": member.tokens_total,
                "last_active": member.last_active,
            }),
        ));
    }
    children.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    let omitted = children.len().saturating_sub(CHILDREN_SHOWN);
    let children: Vec<Value> = children
        .into_iter()
        .take(CHILDREN_SHOWN)
        .map(|(_, _, child)| child)
        .collect();
    let in_family = || family.iter().map(|child| &members[child]);
    let total_cost = in_family()
        .filter_map(|member| member.cost_usd)
        .chain(meta.cost_usd)
        .reduce(|a, b| a + b);
    let total_tokens = in_family()
        .filter_map(|member| member.tokens_total)
        .chain(meta.tokens_total)
        .reduce(u64::saturating_add);

    let parent = parent
        .filter(|parent| super::api_v1::can_see_project(&app, &identity, &parent.slug))
        .map(|parent| {
            json!({
                "sid": parent.sid, "title": parent.title,
                "vendor": ccteam_im::delegation::vendor_key(parent.vendor),
            })
        });
    let residency = residency.unwrap_or("released");
    let turn = turns.get(&sid).map(|turn| {
        json!({
            "elapsed_seconds": turn.elapsed_seconds,
            "silent_seconds": turn.silent_seconds,
            "narration": narration
                .as_ref()
                .and_then(|said| narration_line(&said.text, said.truncated(), NARRATION_CHARS)),
        })
    });
    let context = status.context.map(|context| {
        json!({
            "used_tokens": context.used_tokens,
            "window_tokens": context.window_tokens,
            "pct": context.pct(),
        })
    });
    Json(json!({
        "sid": sid,
        "now": chrono::Utc::now(),
        "session": {
            "sid": meta.sid, "project": meta.slug, "role": meta.role, "vendor": meta.vendor,
            "title": meta.title, "protocol": meta.protocol,
            "permission_mode": meta.permission_mode,
            "host": if local { "local" } else { meta.host.as_str() },
            "status": activity_of(&sid, residency), "residency": residency,
            "waiting_approval": waiting_approval,
            "model": status.model.or(meta.observed_model).or(meta.model),
            "effort": status.effort.or(meta.effort),
            "claude_account": meta.claude_account.as_ref().map(|account| account.display()),
            "resume_id": Some(meta.vendor_uuid).filter(|id| !id.is_empty()),
            "delegation_depth": meta.delegation_depth,
            "turn_count": meta.turn_count, "cost_usd": meta.cost_usd,
            "tokens_total": meta.tokens_total,
            "created_at": meta.created_at, "last_active": meta.last_active,
        },
        "turn": turn,
        "context": context,
        "goal": status.goal,
        "stop_hook_blocks": status.stop_hook_blocks,
        "workspace": { "dir": work_dir, "git": slow.git },
        // The account is the machine's, not a project's: a token pinned to one
        // project does not read it here either (same rule as `/api/v1/usage`).
        "account": account.filter(|_| identity.pinned_project().is_none()),
        "tasks": tasks.as_ref().map(tasks_json),
        "environment": environment,
        "queue": { "parked": parked.unwrap_or(0), "scheduled": queued },
        "team": {
            "parent": parent,
            "children": children,
            "children_omitted": omitted,
            "descendants": family.len(),
            "working": working,
            "cost_usd": total_cost,
            "tokens_total": total_tokens,
        },
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(parent: Option<&str>) -> Member {
        Member {
            parent: parent.map(str::to_string),
            title: None,
            vendor: "claude".into(),
            model: None,
            role: String::new(),
            residency: "resident".into(),
            cost_usd: None,
            tokens_total: None,
            last_active: String::new(),
        }
    }

    #[test]
    fn git_status_reads_branch_distance_and_counts() {
        let state = parse_git_status(
            "# branch.oid abc\n# branch.head dev\n# branch.upstream origin/dev\n# branch.ab +2 -1\n\
             1 .M N... 100644 100644 100644 a b src/a.rs\n\
             2 R. N... 100644 100644 100644 a b R100 new\told\n\
             u UU N... 1 2 3 4 a b c both.rs\n? notes.txt\n? \"with\\nnewline\"\n",
        );
        assert_eq!(
            state,
            GitState {
                branch: Some("dev".into()),
                ahead: Some(2),
                behind: Some(1),
                changed: 2,
                untracked: 2,
                conflicts: 1,
            }
        );
        let detached = parse_git_status("# branch.oid abc\n# branch.head (detached)\n");
        assert_eq!(detached, GitState::default());
    }

    #[test]
    fn descendants_reach_every_depth_and_survive_a_cycle() {
        let members: HashMap<String, Member> = [
            ("s1", Some("s3")),
            ("s2", Some("s1")),
            ("s3", Some("s2")),
            ("s4", Some("s2")),
            ("s9", None),
        ]
        .into_iter()
        .map(|(sid, parent)| (sid.to_string(), member(parent)))
        .collect();
        let mut found: Vec<String> = descendants("s1", &members).into_iter().collect();
        found.sort();
        assert_eq!(found, ["s2", "s3", "s4"]);
        assert!(descendants("s9", &members).is_empty());
    }

    #[test]
    fn narration_is_the_end_on_one_line() {
        assert_eq!(narration_line(" \n ", false, 10), None);
        assert_eq!(narration_line("a\n b", false, 10).unwrap(), "a b");
        assert_eq!(narration_line("0123456789", false, 4).unwrap(), "…6789");
        assert_eq!(narration_line("tail", true, 10).unwrap(), "…tail");
    }
}
