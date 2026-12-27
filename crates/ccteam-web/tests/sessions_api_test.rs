//! v0.8.6 W5b ResSessions — session resource API integration tests.
//!
//! These exercise the **no-gateway** (standalone internal-web) path:
//! `AppState::new` leaves `gateway = None`, so every session endpoint must
//! return 503 (the locked W5b contract) — except the SSE endpoint, which
//! keeps the stream open and emits a one-shot `gateway_unavailable` frame
//! so a browser `EventSource` doesn't retry-loop on a 503.
//!
//! The gateway-attached happy path (create/list/turn/stop driving a real
//! `Gateway`) needs a live daemon + harness fakes and is covered by the
//! gateway spine's own unit tests in `ccteam-im`; here we lock the network
//! contract + that the router builds without a route-matcher conflict
//! (`/api/v1/sessions/active` from api_v1 vs `/api/v1/sessions/{sid}` here).

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use ccteam_core::CcteamPaths;
use ccteam_harness::{
    AgentSpecBrief, AgentVendor, Directive, DirectiveOutcome, ExecutionMode, HarnessAdapter,
    HarnessError, SpawnCtx, ThreadEvent, ThreadHandle, ThreadStatus, TurnId, TurnInput,
};
use ccteam_web::{router_with_state, AppState};
use futures::stream::{self, BoxStream};
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::AsyncBufReadExt;
use tokio::net::TcpListener;

fn fake_paths(root: &std::path::Path) -> CcteamPaths {
    CcteamPaths {
        root: root.join(".ccteam"),
        projects_root: root.join("projects"),
    }
}

struct FakeAdapter {
    vendor: AgentVendor,
}

#[async_trait::async_trait]
impl HarnessAdapter for FakeAdapter {
    fn name(&self) -> &'static str {
        "web-test"
    }

    fn vendor(&self) -> AgentVendor {
        self.vendor
    }

    async fn start_thread(
        &self,
        _spec: &AgentSpecBrief,
        ctx: &SpawnCtx,
    ) -> Result<ThreadHandle, HarnessError> {
        Ok(ThreadHandle {
            vendor: self.vendor,
            mode: ExecutionMode::Chat,
            identity: format!("{}-{}", ctx.slug, ctx.sid),
            started_at: chrono::Utc::now(),
            raw_extras: serde_json::Value::Null,
        })
    }

    async fn submit_turn(
        &self,
        _h: &ThreadHandle,
        _input: TurnInput,
    ) -> Result<TurnId, HarnessError> {
        Ok(TurnId::new("turn-web-test"))
    }

    async fn submit_turn_routed(
        &self,
        h: &ThreadHandle,
        input: TurnInput,
        _routing: ccteam_harness::TurnRouting,
    ) -> Result<ccteam_harness::TurnSubmission, HarnessError> {
        self.submit_turn(h, input)
            .await
            .map(ccteam_harness::TurnSubmission::started)
    }

    async fn rebuild_tool_surface(
        &self,
        _h: &ThreadHandle,
    ) -> Result<ccteam_harness::ToolSurfaceRebuild, HarnessError> {
        // Test double: no tool face to rebuild.
        Ok(ccteam_harness::ToolSurfaceRebuild::RespawnRequired {
            reason: "test double".to_string(),
        })
    }

    fn event_attachment(&self) -> ccteam_harness::EventAttachment {
        // Scripted test stream: one-shot. Re-attaching would replay
        // the script, which is exactly what `Rebuildable` forbids.
        ccteam_harness::EventAttachment::OneShot
    }

    fn events(&self, _h: &ThreadHandle) -> BoxStream<'static, ThreadEvent> {
        Box::pin(stream::empty())
    }

    async fn resume_thread(&self, _persistent_id: &str) -> Result<ThreadHandle, HarnessError> {
        Err(HarnessError::NotImplemented {
            reason: "web-test".into(),
        })
    }

    async fn close_thread(&self, _h: &ThreadHandle) -> Result<(), HarnessError> {
        Ok(())
    }

    async fn handle_directive(
        &self,
        _h: &ThreadHandle,
        d: Directive,
    ) -> Result<DirectiveOutcome, HarnessError> {
        Ok(DirectiveOutcome::Done { receipt: d.name })
    }

    async fn thread_status(&self, _h: &ThreadHandle) -> Result<ThreadStatus, HarnessError> {
        Ok(ThreadStatus::default())
    }

    /// Only the claude double has a breakdown channel — the codex one models a
    /// harness that cannot itemize its window.
    async fn context_breakdown(
        &self,
        _h: &ThreadHandle,
    ) -> Option<ccteam_harness::ContextBreakdown> {
        (self.vendor == AgentVendor::Claude).then(|| breakdown(42))
    }

    async fn native_tasks(&self, _h: &ThreadHandle) -> Option<ccteam_harness::NativeTasks> {
        (self.vendor == AgentVendor::Claude).then(|| {
            let task = |id: &str, task_type: &str| ccteam_harness::RunningTask {
                task_id: id.into(),
                kind: "Explore".into(),
                description: "map the code".into(),
                task_type: task_type.into(),
                started: std::time::Instant::now(),
                backgrounded: true,
                detail: ccteam_harness::TaskDetail {
                    activity: Some("Running ls".into()),
                    tokens: Some(1200),
                    ..Default::default()
                },
            };
            ccteam_harness::NativeTasks {
                running: vec![task("a1", "local_agent"), task("w1", "local_workflow")],
                finished: vec![ccteam_harness::FinishedTask {
                    task: task("b1", "local_bash"),
                    outcome: ccteam_harness::TaskOutcome::Failed,
                    ended_at: chrono::Utc::now(),
                    duration_ms: 1500,
                    summary: Some("exit code 1".into()),
                }],
            }
        })
    }

    async fn environment(&self, _h: &ThreadHandle) -> Option<ccteam_harness::SessionEnvironment> {
        (self.vendor == AgentVendor::Claude).then(|| ccteam_harness::SessionEnvironment {
            cli_version: Some("2.1.358".into()),
            mcp_servers: vec![ccteam_harness::McpServerState {
                name: "ccteam".into(),
                status: "failed".into(),
            }],
            ..Default::default()
        })
    }

    async fn account_usage(&self, _h: &ThreadHandle) -> Option<ccteam_harness::AccountUsage> {
        Some(ccteam_harness::AccountUsage {
            five_hour_pct: Some(17),
            ..Default::default()
        })
    }
}

fn breakdown(used: u64) -> ccteam_harness::ContextBreakdown {
    ccteam_harness::ContextBreakdown {
        vendor: "claude".into(),
        captured_at: chrono::Utc::now(),
        used_tokens: used,
        window_tokens: 100,
        categories: vec![ccteam_harness::ContextCategory {
            id: "messages".into(),
            name: "Messages".into(),
            tokens: used,
            kind: ccteam_harness::ContextCategoryKind::Used,
            items: Vec::new(),
        }],
        ..Default::default()
    }
}

fn seed_role_with_model(project_dir: &std::path::Path, role: &str, model: Option<&str>) {
    let agents = project_dir.join(".claude").join("agents");
    std::fs::create_dir_all(&agents).unwrap();
    let model = model.map(|m| format!("model: {m}\n")).unwrap_or_default();
    std::fs::write(
        agents.join(format!("{role}.md")),
        format!("---\nname: {role}\n{model}---\n{role} body\n"),
    )
    .unwrap();
}

async fn spawn_server(state: AppState) -> SocketAddr {
    std::env::set_var("NO_PROXY", "127.0.0.1,localhost,::1");
    std::env::set_var("no_proxy", "127.0.0.1,localhost,::1");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    // router_with_state builds the FULL stateful_router; if the new
    // session routes conflicted with api_v1's `/api/v1/sessions/active`
    // in the matchit router, this would panic here.
    let app = router_with_state(state);
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    tokio::task::yield_now().await;
    addr
}

#[tokio::test]
async fn list_sessions_no_gateway_is_503() {
    let tmp = TempDir::new().unwrap();
    let addr = spawn_server(AppState::new(fake_paths(tmp.path()))).await;
    let resp = reqwest::get(format!("http://{addr}/api/v1/projects/demo/sessions"))
        .await
        .unwrap();
    assert_eq!(resp.status(), 503);
    let body: Value = resp.json().await.unwrap();
    assert!(body.get("error").is_some());
}

#[tokio::test]
async fn create_session_no_gateway_is_503() {
    let tmp = TempDir::new().unwrap();
    let addr = spawn_server(AppState::new(fake_paths(tmp.path()))).await;
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("http://{addr}/api/v1/projects/demo/sessions"))
        .json(&serde_json::json!({"role": "reviewer"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 503);
}

#[tokio::test]
async fn create_session_rejects_removed_host_parameter() {
    let tmp = TempDir::new().unwrap();
    let addr = spawn_server(AppState::new(fake_paths(tmp.path()))).await;
    let resp = reqwest::Client::new()
        .post(format!("http://{addr}/api/v1/projects/demo/sessions"))
        .json(&serde_json::json!({"role": "", "host": "sat-a"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(
        body["error"],
        ccteam_im::remote_host::HOST_SPAWN_PARAM_REMOVED
    );
}

#[tokio::test]
async fn session_history_no_gateway_is_503() {
    let tmp = TempDir::new().unwrap();
    let addr = spawn_server(AppState::new(fake_paths(tmp.path()))).await;
    let resp = reqwest::get(format!("http://{addr}/api/v1/sessions/s1"))
        .await
        .unwrap();
    assert_eq!(resp.status(), 503);
}

#[tokio::test]
async fn session_turn_no_gateway_is_503() {
    let tmp = TempDir::new().unwrap();
    let addr = spawn_server(AppState::new(fake_paths(tmp.path()))).await;
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("http://{addr}/api/v1/sessions/s1/turn"))
        .json(&serde_json::json!({"text": "hello"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 503);
}

#[tokio::test]
async fn agent_stop_no_gateway_is_503() {
    let tmp = TempDir::new().unwrap();
    let addr = spawn_server(AppState::new(fake_paths(tmp.path()))).await;
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("http://{addr}/api/v1/sessions/s1/stop"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 503);
}

/// The interrupt route (non-destructive twin of stop) is wired + gated the same
/// way: with no live gateway it 503s (standalone web), proving the endpoint
/// exists and reaches the spine's `interrupt_session` path.
#[tokio::test]
async fn session_interrupt_no_gateway_is_503() {
    let tmp = TempDir::new().unwrap();
    let addr = spawn_server(AppState::new(fake_paths(tmp.path()))).await;
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("http://{addr}/api/v1/sessions/s1/interrupt"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 503);
}

/// v0.8.22 P1 — `PATCH /sessions/{sid}` (rename) follows the same no-gateway
/// contract as every other by-sid session route.
#[tokio::test]
async fn session_patch_no_gateway_is_503() {
    let tmp = TempDir::new().unwrap();
    let addr = spawn_server(AppState::new(fake_paths(tmp.path()))).await;
    let client = reqwest::Client::new();
    let resp = client
        .patch(format!("http://{addr}/api/v1/sessions/s1"))
        .json(&serde_json::json!({"title": "new title"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 503);
}

/// The SSE endpoint must NOT 503 — it keeps the stream open and emits a
/// one-shot `gateway_unavailable` frame so a browser EventSource shows the
/// state without hammering reconnects. It is still a 200 text/event-stream.
#[tokio::test]
async fn session_events_no_gateway_streams_unavailable_notice() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    std::fs::create_dir_all(paths.progress_dir()).unwrap();
    let addr = spawn_server(AppState::new(paths)).await;

    let url = format!("http://{addr}/api/v1/sessions/s1/events");
    let resp = reqwest::get(&url).await.expect("sse get");
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or(""),
        "text/event-stream",
    );

    let stream = resp.bytes_stream();
    use futures_util::StreamExt;
    let mapped = stream.map(|r| r.map_err(std::io::Error::other));
    let reader = tokio_util::io::StreamReader::new(mapped);
    let mut lines = tokio::io::BufReader::new(reader).lines();

    // Read until we see the `gateway_unavailable` event name (skip the
    // 15s keep-alive comment lines, which never arrive this fast anyway).
    let saw_notice = tokio::time::timeout(Duration::from_secs(5), async {
        let mut event_name: Option<String> = None;
        loop {
            let next = lines.next_line().await.ok().flatten()?;
            if let Some(rest) = next.strip_prefix("event:") {
                event_name = Some(rest.trim().to_string());
            }
            if next.is_empty() {
                if let Some(name) = event_name.take() {
                    return Some(name);
                }
            }
        }
    })
    .await
    .ok()
    .flatten();

    assert_eq!(saw_notice.as_deref(), Some("gateway_unavailable"));
}

// ── v0.8.22 P1 (review §3.1-3) — SSE Last-Event-ID replay + approval reseed ──

/// Seed a pending HITL approval directly against a gateway's shared pending
/// registry — the SAME `register` + `tag_sid` steps
/// `ccteam_im::hitl::ask_permission` takes, without needing a live stream-json
/// turn actually blocked on one.
async fn seed_pending_approval(
    gateway: &Arc<tokio::sync::Mutex<ccteam_im::gateway::Gateway>>,
    sid: &str,
    token: &str,
) {
    let pending = gateway.lock().await.pending_handle();
    let mut guard = pending.lock().await;
    let (tx, _rx) = tokio::sync::oneshot::channel();
    guard.register(
        token.to_string(),
        ccteam_harness::ChoicePrompt {
            token: token.to_string(),
            title: format!("🔴 session {sid} wants to run: Bash rm -rf /tmp/x"),
            options: vec![
                ccteam_harness::ChoiceOption {
                    id: "allow".into(),
                    label: "✅ Approve".into(),
                },
                ccteam_harness::ChoiceOption {
                    id: "deny".into(),
                    label: "⛔ Deny".into(),
                },
            ],
            multi: false,
        },
        ccteam_im::pending::InteractionOrigin::External { reply: tx },
        std::time::Instant::now() + Duration::from_secs(60),
    );
    guard.tag_sid(token, sid.to_string());
}

/// Read `data:` lines off an SSE response body until `pred` matches one, or
/// the timeout lapses (`None`). Mirrors the existing `event:`-line scanner
/// above, but for the JSON `data:` payload.
async fn read_sse_data_until(
    resp: reqwest::Response,
    pred: impl Fn(&str) -> bool,
) -> Option<String> {
    use futures_util::StreamExt;
    let stream = resp.bytes_stream();
    let mapped = stream.map(|r| r.map_err(std::io::Error::other));
    let reader = tokio_util::io::StreamReader::new(mapped);
    let mut lines = tokio::io::BufReader::new(reader).lines();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let next = lines.next_line().await.ok().flatten()?;
            if let Some(rest) = next.strip_prefix("data:") {
                let data = rest.trim().to_string();
                if pred(&data) {
                    return Some(data);
                }
            }
        }
    })
    .await
    .ok()
    .flatten()
}

/// Like [`read_sse_data_until`], but returns the matching frame's SSE `id:`
/// (parsed as the ring seq) instead of its `data:` payload — frames are
/// blank-line delimited, so this tracks both fields per-frame regardless of
/// which order axum renders them in.
async fn read_sse_seq_until(resp: reqwest::Response, pred: impl Fn(&str) -> bool) -> Option<u64> {
    use futures_util::StreamExt;
    let stream = resp.bytes_stream();
    let mapped = stream.map(|r| r.map_err(std::io::Error::other));
    let reader = tokio_util::io::StreamReader::new(mapped);
    let mut lines = tokio::io::BufReader::new(reader).lines();
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut frame_id: Option<u64> = None;
        let mut frame_data: Option<String> = None;
        loop {
            let next = lines.next_line().await.ok().flatten()?;
            if let Some(rest) = next.strip_prefix("id:") {
                frame_id = rest.trim().parse().ok();
            } else if let Some(rest) = next.strip_prefix("data:") {
                frame_data = Some(rest.trim().to_string());
            } else if next.is_empty() {
                if let Some(data) = frame_data.take() {
                    if pred(&data) {
                        return frame_id;
                    }
                }
                frame_id = None;
            }
        }
    })
    .await
    .ok()
    .flatten()
}

/// review §3.1-3's explicit ask: "a fresh page load must also see a pending
/// approval, not just reconnects". A BRAND-NEW SSE connection (no
/// `Last-Event-ID` at all) while an approval is outstanding for that sid must
/// still render the approve/deny prompt.
///
/// The session is CREATED first (the same fixture pattern as every other
/// gateway-attached test here): `gate_sid` resolves sid → project before
/// serving the stream and fails closed on a sid it can't place (074e284f), so
/// the sid must exist as a real session — as on a live daemon, where a HITL
/// prompt only ever fires on a spawned session.
#[tokio::test]
async fn session_events_fresh_connect_reseeds_a_pending_approval() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let project_dir = paths.projects_root.join("demo");
    std::fs::create_dir_all(&project_dir).unwrap();
    let factory = Arc::new(|vendor, _protocol| {
        Arc::new(FakeAdapter { vendor }) as Arc<dyn HarnessAdapter + Send + Sync>
    });
    let gateway = ccteam_im::gateway::Gateway::new_with_factory(factory, "demo", project_dir);
    let gateway = Arc::new(tokio::sync::Mutex::new(gateway));

    let addr = spawn_server(
        AppState::new(paths).with_gateway(Arc::clone(&gateway), gateway.lock().await.principals()),
    )
    .await;
    let created = reqwest::Client::new()
        .post(format!("http://{addr}/api/v1/projects/demo/sessions"))
        .json(&serde_json::json!({"role": "", "vendor": "claude"}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    let sid = created.json::<Value>().await.unwrap()["sid"]
        .as_str()
        .unwrap()
        .to_string();
    seed_pending_approval(&gateway, &sid, "ptok").await;

    let resp = reqwest::get(format!("http://{addr}/api/v1/sessions/{sid}/events"))
        .await
        .expect("sse get");
    assert_eq!(resp.status(), 200);

    let payload = read_sse_data_until(resp, |d| d.contains("\"token\""))
        .await
        .expect("expected a reseeded approval frame on a fresh connect");
    let json: Value = serde_json::from_str(&payload).unwrap();
    assert_eq!(json["token"], "ptok");
    assert!(json["content"].as_str().unwrap().contains("rm -rf"));
}

/// The next `event: turn_state` frame on an open SSE line stream (#247),
/// skipping every other frame: its payload, and its SSE `id:` if it carried
/// one (it must not — see the caller). `None` after 5s of nothing.
async fn next_turn_state<R: tokio::io::AsyncBufRead + Unpin>(
    lines: &mut tokio::io::Lines<R>,
) -> Option<(Value, Option<String>)> {
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut event = String::new();
        let mut id: Option<String> = None;
        let mut data: Option<String> = None;
        loop {
            let line = lines.next_line().await.ok().flatten()?;
            if line.is_empty() {
                // Frames are blank-line delimited; fields can come in any order.
                if event == "turn_state" {
                    if let Some(data) = data.take() {
                        return serde_json::from_str::<Value>(&data).ok().map(|v| (v, id));
                    }
                }
                event.clear();
                id = None;
                data = None;
            } else if let Some(name) = line.strip_prefix("event:") {
                event = name.trim().to_string();
            } else if let Some(value) = line.strip_prefix("id:") {
                id = Some(value.trim().to_string());
            } else if let Some(value) = line.strip_prefix("data:") {
                data = Some(value.trim().to_string());
            }
        }
    })
    .await
    .ok()
    .flatten()
}

/// #247 — the session stream says whether a turn is in flight, read from the
/// daemon's own in-flight-turn state rather than from who sent it: a page that
/// did not start the turn (IM, CLI, another device) still learns of it. The
/// stream opens with the current state (`busy:false` on a fresh session), and
/// a turn submitted while it is open arrives as `busy:true` on the SAME
/// stream. (`FakeAdapter` emits no turn boundary, so the turn stays open.)
#[tokio::test]
async fn session_events_carry_the_daemon_turn_state() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let project_dir = paths.projects_root.join("demo");
    std::fs::create_dir_all(&project_dir).unwrap();
    let factory = Arc::new(|vendor, _protocol| {
        Arc::new(FakeAdapter { vendor }) as Arc<dyn HarnessAdapter + Send + Sync>
    });
    let gateway = ccteam_im::gateway::Gateway::new_with_factory(factory, "demo", project_dir);
    let gateway = Arc::new(tokio::sync::Mutex::new(gateway));
    let addr = spawn_server(
        AppState::new(paths).with_gateway(Arc::clone(&gateway), gateway.lock().await.principals()),
    )
    .await;
    let client = reqwest::Client::new();
    let created = client
        .post(format!("http://{addr}/api/v1/projects/demo/sessions"))
        .json(&serde_json::json!({"role": "", "vendor": "claude"}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    let sid = created.json::<Value>().await.unwrap()["sid"]
        .as_str()
        .unwrap()
        .to_string();

    let resp = reqwest::get(format!("http://{addr}/api/v1/sessions/{sid}/events"))
        .await
        .expect("sse get");
    assert_eq!(resp.status(), 200);

    use futures_util::StreamExt;
    let mapped = resp
        .bytes_stream()
        .map(|r| r.map_err(std::io::Error::other));
    let reader = tokio_util::io::StreamReader::new(mapped);
    let mut lines = tokio::io::BufReader::new(reader).lines();
    let (first, first_id) = next_turn_state(&mut lines)
        .await
        .expect("a turn_state frame on connect");
    // A derived state, not a ring event: an `id:` would move the client's
    // Last-Event-ID replay watermark.
    assert_eq!(first_id, None, "turn_state must not carry an SSE id");
    assert_eq!(first["sid"], sid.as_str());
    assert_eq!(first["busy"], false, "{first}");

    let turned = client
        .post(format!("http://{addr}/api/v1/sessions/{sid}/turn"))
        .json(&serde_json::json!({"text": "hello"}))
        .send()
        .await
        .unwrap();
    assert_eq!(turned.status(), 202);

    let (busy, busy_id) = next_turn_state(&mut lines)
        .await
        .expect("the in-flight turn reaches the open stream");
    assert_eq!(busy_id, None, "turn_state must not carry an SSE id");
    assert_eq!(busy["busy"], true, "{busy}");
    assert!(busy["elapsed_seconds"].as_u64().is_some(), "{busy}");
    // The ring seq it was read after — what orders it against replayed frames.
    assert!(busy["after_seq"].as_u64().is_some(), "{busy}");
}

/// End-to-end proof that the `?last_event_id=` query wiring (axum's `Query`
/// extractor → [`parse_last_event_id`](ccteam_web) → the catchup batch) works
/// over a real HTTP round-trip, and that it composes correctly with the
/// pending-approval reseed's token dedup: connection #1 observes approval
/// "first" and records its SSE seq; "first" then resolves and approval
/// "second" fires for the same sid while connection #1 is gone; connection
/// #2 reconnects naming that seq as `last_event_id` and must see ONLY
/// "second" — a stale/already-delivered approval is not re-sent just
/// because a later one shares its sid. (The ring's plain-event backlog
/// replay itself — no approval involved — is covered directly by
/// `build_catchup_entries_replays_the_ring_gap` in the lib's own unit tests,
/// which can seed the ring without a live turn.)
#[tokio::test]
async fn session_events_reconnect_with_last_event_id_replays_the_gap() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let project_dir = paths.projects_root.join("demo");
    std::fs::create_dir_all(&project_dir).unwrap();
    let factory = Arc::new(|vendor, _protocol| {
        Arc::new(FakeAdapter { vendor }) as Arc<dyn HarnessAdapter + Send + Sync>
    });
    let gateway = ccteam_im::gateway::Gateway::new_with_factory(factory, "demo", project_dir);
    let gateway = Arc::new(tokio::sync::Mutex::new(gateway));
    let addr = spawn_server(
        AppState::new(paths).with_gateway(Arc::clone(&gateway), gateway.lock().await.principals()),
    )
    .await;

    // The sid under test is a REAL spawned session (see the fresh-connect
    // test above: `gate_sid` fails closed on a sid it can't resolve to a
    // project).
    let created = reqwest::Client::new()
        .post(format!("http://{addr}/api/v1/projects/demo/sessions"))
        .json(&serde_json::json!({"role": "", "vendor": "claude"}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    let sid = created.json::<Value>().await.unwrap()["sid"]
        .as_str()
        .unwrap()
        .to_string();

    // Connection #1 observes the first HITL prompt for the sid and records
    // its seq (the SSE frame's `id:` line) as the watermark it'll reconnect
    // with.
    seed_pending_approval(&gateway, &sid, "first").await;
    let resp1 = reqwest::get(format!("http://{addr}/api/v1/sessions/{sid}/events"))
        .await
        .unwrap();
    let seq1 = read_sse_seq_until(resp1, |d| d.contains("first"))
        .await
        .expect("connection #1 sees the first approval");

    // "first" gets resolved (simulating the user's click) — no longer
    // outstanding — THEN a second approval fires for the same sid while
    // connection #1 is gone. This is the "missed while disconnected" event
    // `pending_for_sid` must now report (single-flight: only one prompt
    // outstanding per sid at a time, matching the real HITL flow).
    let pending = gateway.lock().await.pending_handle();
    pending.lock().await.take_by_token("first");
    seed_pending_approval(&gateway, &sid, "second").await;

    // Connection #2 reconnects naming seq1 as its watermark: it must see the
    // second approval (the gap), not a re-delivery of the first.
    let resp2 = reqwest::get(format!(
        "http://{addr}/api/v1/sessions/{sid}/events?last_event_id={seq1}"
    ))
    .await
    .unwrap();
    let payload = read_sse_data_until(resp2, |d| d.contains("second"))
        .await
        .expect("expected the missed second approval to be replayed");
    assert!(
        !payload.contains("\"token\":\"first\""),
        "must not re-deliver what connection #1 already had: {payload}"
    );
}

// ── v0.8.21 history + resume + external-import (gateway-attached, real HTTP) ──

/// U4 — a session row carries `context_pct` once the session has reported its
/// context, and OMITS it before then (a fabricated `0` reads as "all the room
/// in the world", which is the opposite of the truth for a session that just
/// filled its window). Same reader the MCP roster uses, so the phone and the
/// browser can never disagree about one session.
#[tokio::test]
async fn session_rows_carry_context_pct_once_observed() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let project_dir = paths.projects_root.join("demo");
    std::fs::create_dir_all(&project_dir).unwrap();
    let factory = Arc::new(|vendor, _protocol| {
        Arc::new(FakeAdapter { vendor }) as Arc<dyn HarnessAdapter + Send + Sync>
    });
    let gateway =
        ccteam_im::gateway::Gateway::new_with_factory(factory, "demo", project_dir.clone());
    let addr = spawn_server(AppState::new(paths).with_gateway_owned(gateway)).await;
    let client = reqwest::Client::new();
    let base = format!("http://{addr}/api/v1");

    let sid = client
        .post(format!("{base}/projects/demo/sessions"))
        .json(&serde_json::json!({"role": "", "vendor": "claude"}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["sid"]
        .as_str()
        .unwrap()
        .to_string();

    let rows = |base: String, client: reqwest::Client| async move {
        client
            .get(format!("{base}/projects/demo/sessions"))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };

    // Before any turn: the key is absent, never zero.
    let before = rows(base.clone(), client.clone()).await;
    assert_eq!(before.as_array().unwrap().len(), 1, "{before}");
    assert!(
        before[0].get("context_pct").is_none(),
        "unobserved context must be omitted: {before}"
    );

    // The session reports 63% of its window used.
    ccteam_harness::execution::turns_mirror::append_turn(
        &project_dir,
        &sid,
        &ccteam_harness::execution::turns_mirror::TurnRecord {
            exec_turn_id: None,
            turn_id: format!("{sid}-1"),
            ts: chrono::Utc::now(),
            vendor: "claude".into(),
            role: String::new(),
            user: String::new(),
            assistant: "ok".into(),
            usage: serde_json::Value::Null,
            status: Some(ccteam_harness::TurnStatus {
                model: None,
                context: Some(ccteam_harness::ContextUsage::known(
                    63,
                    100,
                    ccteam_harness::ContextSource::Reported,
                )),
                turn: 1,
                cost_usd: None,
                tokens_total: None,
            }),
            tool_calls: Vec::new(),
            attachments: Vec::new(),
            outcome: None,
            error_kind: None,
            error: None,
            conclusion: None,
            continues_exec_turn: None,
        },
    )
    .unwrap();

    let after = rows(base, client).await;
    assert_eq!(after[0]["sid"], sid.as_str());
    assert_eq!(after[0]["context_pct"], 63, "{after}");
}

/// Issue #21 — the context sidebar's source: a resident session is asked
/// live; once it is gone the turn-end snapshot answers (`live: false`); a
/// harness with no breakdown and no snapshot answers `null`, not an error.
#[tokio::test]
async fn session_context_is_live_then_falls_back_to_the_snapshot() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let project_dir = paths.projects_root.join("demo");
    std::fs::create_dir_all(&project_dir).unwrap();
    let factory = Arc::new(|vendor, _protocol| {
        Arc::new(FakeAdapter { vendor }) as Arc<dyn HarnessAdapter + Send + Sync>
    });
    let gateway =
        ccteam_im::gateway::Gateway::new_with_factory(factory, "demo", project_dir.clone());
    let addr = spawn_server(AppState::new(paths).with_gateway_owned(gateway)).await;
    let client = reqwest::Client::new();
    let base = format!("http://{addr}/api/v1");
    let create = |vendor: &'static str| {
        let (client, base) = (client.clone(), base.clone());
        async move {
            client
                .post(format!("{base}/projects/demo/sessions"))
                .json(&serde_json::json!({"role": "", "vendor": vendor}))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()["sid"]
                .as_str()
                .unwrap()
                .to_string()
        }
    };
    let context = |sid: String| {
        let (client, base) = (client.clone(), base.clone());
        async move {
            let r = client
                .get(format!("{base}/sessions/{sid}/context"))
                .send()
                .await
                .unwrap();
            (
                r.status().as_u16(),
                r.json::<Value>().await.unwrap_or(Value::Null),
            )
        }
    };

    let sid = create("claude").await;
    let (code, live) = context(sid.clone()).await;
    assert_eq!(code, 200, "{live}");
    assert_eq!(live["sid"], sid.as_str());
    assert_eq!(live["live"], true);
    assert_eq!(live["breakdown"]["used_tokens"], 42);
    assert_eq!(live["breakdown"]["categories"][0]["kind"], "used");

    let stopped = client
        .post(format!("{base}/sessions/{sid}/stop"))
        .send()
        .await
        .unwrap();
    assert_eq!(stopped.status(), 200);
    let (code, gone) = context(sid.clone()).await;
    assert_eq!(code, 200, "a stopped session is still readable: {gone}");
    assert_eq!(gone["live"], false);
    assert!(gone["breakdown"].is_null(), "no snapshot yet: {gone}");

    ccteam_harness::execution::session_status::write_context_file(
        &project_dir,
        &sid,
        &breakdown(7),
    );
    let (_, snap) = context(sid.clone()).await;
    assert_eq!(snap["live"], false);
    assert_eq!(snap["breakdown"]["used_tokens"], 7);

    let codex = create("codex").await;
    let (code, none) = context(codex).await;
    assert_eq!(code, 200);
    assert_eq!(none["live"], false);
    assert!(none["breakdown"].is_null(), "{none}");

    let (code, _) = context("s999".into()).await;
    assert_eq!(code, 404);
}

/// The session panel's source: one poll answers what the session does now, its
/// harness's native tasks and environment, and the sessions it hired — and a
/// session with no process still answers with what is on record.
#[tokio::test]
async fn session_info_covers_live_work_the_hired_tree_and_released_sessions() {
    use ccteam_harness::execution::session_meta::{read_session_meta, write_session_meta};
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let project_dir = paths.projects_root.join("demo");
    std::fs::create_dir_all(&project_dir).unwrap();
    let factory = Arc::new(|vendor, _protocol| {
        Arc::new(FakeAdapter { vendor }) as Arc<dyn HarnessAdapter + Send + Sync>
    });
    let gateway =
        ccteam_im::gateway::Gateway::new_with_factory(factory, "demo", project_dir.clone());
    let addr = spawn_server(AppState::new(paths).with_gateway_owned(gateway)).await;
    let client = reqwest::Client::new();
    let base = format!("http://{addr}/api/v1");
    let create = |vendor: &'static str| {
        let request = client
            .post(format!("{base}/projects/demo/sessions"))
            .json(&serde_json::json!({"role": "", "vendor": vendor}));
        async move {
            let created: Value = request.send().await.unwrap().json().await.unwrap();
            created["sid"].as_str().unwrap().to_string()
        }
    };
    let info = |sid: &str| {
        let request = client.get(format!("{base}/sessions/{sid}/info"));
        async move {
            let r = request.send().await.unwrap();
            (
                r.status().as_u16(),
                r.json::<Value>().await.unwrap_or(Value::Null),
            )
        }
    };

    let sid = create("claude").await;
    // Hired by `sid` and long since released, on another machine; it hired one
    // of its own. Neither was ever loaded into the gateway's live map.
    let mut child = read_session_meta(&project_dir, &sid).unwrap();
    child.sid = "s987".into();
    child.title = Some("review the parser".into());
    child.host = "satellite-1".into();
    child.parent_sid = Some(sid.clone());
    child.delegation_depth = 1;
    child.cost_usd = Some(2.5);
    child.tokens_total = Some(12345);
    write_session_meta(&project_dir, &child).unwrap();
    let mut grandchild = child.clone();
    grandchild.sid = "s988".into();
    grandchild.parent_sid = Some("s987".into());
    grandchild.cost_usd = Some(0.5);
    write_session_meta(&project_dir, &grandchild).unwrap();

    // One message is parked behind a running turn.
    let chat_dir = project_dir.join(".ccteam/chat").join(&sid);
    std::fs::create_dir_all(&chat_dir).unwrap();
    std::fs::write(
        chat_dir.join(ccteam_harness::execution::claude_stream_json::DEFERRED_INPUT_FILE),
        r#"{"schema":3,"in_flight":null,"parked":[{"turn_id":"sj-b","text":"later"}]}"#,
    )
    .unwrap();

    let (code, live) = info(&sid).await;
    assert_eq!(code, 200, "{live}");
    assert_eq!(live["session"]["sid"], sid.as_str());
    assert_eq!(live["session"]["residency"], "resident");
    assert_eq!(live["queue"]["parked"], 1);
    assert_eq!(live["turn"], Value::Null, "nothing is in flight: {live}");
    assert_eq!(live["account"]["five_hour_pct"], 17);
    assert_eq!(live["environment"]["mcp_servers"][0]["status"], "failed");
    assert!(live["workspace"]["dir"].as_str().unwrap().ends_with("demo"));
    assert!(live["workspace"]["git"].is_null(), "not a repository");
    let running = live["tasks"]["running"].as_array().unwrap();
    assert_eq!(running[0]["type"], "subagent");
    assert_eq!(running[0]["activity"], "Running ls");
    assert_eq!(running[0]["tokens"], 1200);
    assert_eq!(running[1]["type"], "workflow");
    let finished = &live["tasks"]["finished"][0];
    assert_eq!(finished["type"], "command");
    assert_eq!(finished["outcome"], "failed");
    assert_eq!(finished["summary"], "exit code 1");
    let team = &live["team"];
    assert_eq!(team["children"].as_array().unwrap().len(), 1, "{team}");
    assert_eq!(team["children"][0]["sid"], "s987");
    assert_eq!(team["children"][0]["title"], "review the parser");
    assert_eq!(team["children"][0]["residency"], "released");
    assert_eq!(team["descendants"], 2, "the grandchild counts: {team}");
    assert_eq!(team["working"], 0);
    assert_eq!(team["cost_usd"], 3.0, "the tree's spend: {team}");

    // The same child from its own side: no process, so no native tasks — and
    // that is null, never an empty list that would read as "nothing runs".
    let (code, released) = info("s987").await;
    assert_eq!(code, 200, "{released}");
    assert_eq!(released["session"]["host"], "satellite-1");
    assert_eq!(released["session"]["residency"], "released");
    assert_eq!(released["session"]["delegation_depth"], 1);
    assert_eq!(released["session"]["tokens_total"], 12345);
    assert_eq!(released["team"]["parent"]["sid"], sid.as_str());
    assert!(released["tasks"].is_null(), "{released}");
    assert!(released["environment"].is_null());
    assert!(released["workspace"]["git"].is_null());
    ccteam_harness::execution::session_status::write_status_file(
        &project_dir,
        "s987",
        &ccteam_harness::ThreadStatus {
            model: Some("current-observed-model".into()),
            ..Default::default()
        },
    );
    let (_, refreshed) = info("s987").await;
    assert_eq!(
        refreshed["session"]["model"], "current-observed-model",
        "a model change survives release"
    );

    // A harness that reports no native tasks says so.
    let codex = create("codex").await;
    let (code, none) = info(&codex).await;
    assert_eq!(code, 200);
    assert!(none["tasks"].is_null(), "{none}");

    let stopped = client
        .post(format!("{base}/sessions/{sid}/stop"))
        .send()
        .await
        .unwrap();
    assert_eq!(stopped.status(), 200);
    let (code, gone) = info(&sid).await;
    assert_eq!(code, 200, "a stopped session is still readable: {gone}");
    assert_eq!(gone["session"]["residency"], "stopped");
    assert!(gone["tasks"].is_null());

    let (code, _) = info("s999").await;
    assert_eq!(code, 404);
}

/// End-to-end user flow over a real router + real gateway: create a session
/// (meta.json lands on disk), stop it (meta.json SURVIVES the stop), the live
/// list drops it while the history list now shows it, then resume puts it back
/// into the live list (and out of history). This is the "resume any past
/// session" acceptance path exercised exactly as the SPA drives it.
#[tokio::test]
async fn history_and_resume_roundtrip_over_http() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let project_dir = paths.projects_root.join("demo");
    std::fs::create_dir_all(&project_dir).unwrap();
    seed_role_with_model(&project_dir, "cto", None);

    let factory = Arc::new(|vendor, _protocol| {
        Arc::new(FakeAdapter { vendor }) as Arc<dyn HarnessAdapter + Send + Sync>
    });
    let gateway =
        ccteam_im::gateway::Gateway::new_with_factory(factory, "demo", project_dir.clone());
    let addr = spawn_server(AppState::new(paths).with_gateway_owned(gateway)).await;
    let client = reqwest::Client::new();
    let base = format!("http://{addr}/api/v1");

    // 1. Create → 201 {sid:"s1"}.
    let created = client
        .post(format!("{base}/projects/demo/sessions"))
        .json(&serde_json::json!({"role": "cto", "vendor": "claude"}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    let sid = created.json::<Value>().await.unwrap()["sid"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(sid, "s1");

    // 2. meta.json was written at spawn.
    let meta_path = project_dir
        .join(".ccteam")
        .join("chat")
        .join(&sid)
        .join("meta.json");
    assert!(
        meta_path.exists(),
        "create must write meta.json at {meta_path:?}"
    );

    // 3. Stop → 200; meta.json must NOT be deleted (resume depends on it).
    let stopped = client
        .post(format!("{base}/sessions/{sid}/stop"))
        .send()
        .await
        .unwrap();
    assert_eq!(stopped.status(), 200);
    assert!(meta_path.exists(), "stop must NOT delete meta.json");

    // 4. Live list no longer shows it.
    let live: Value = client
        .get(format!("{base}/projects/demo/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        live.as_array().unwrap().len(),
        0,
        "stopped session is not live"
    );

    // 5. History list shows exactly the one stopped session.
    let hist: Value = client
        .get(format!("{base}/projects/demo/sessions/history"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rows = hist.as_array().unwrap();
    assert_eq!(
        rows.len(),
        1,
        "history shows the one stopped session: {hist}"
    );
    assert_eq!(rows[0]["sid"], "s1");
    assert_eq!(rows[0]["role"], "cto");
    assert_eq!(rows[0]["origin"], "ccteam");

    // 6. Resume → 200 {sid:"s1"}.
    let resumed = client
        .post(format!("{base}/projects/demo/sessions/{sid}/resume"))
        .send()
        .await
        .unwrap();
    assert_eq!(resumed.status(), 200, "resume a stopped session");
    assert_eq!(resumed.json::<Value>().await.unwrap()["sid"], "s1");

    // 7. Back in the live list…
    let live2: Value = client
        .get(format!("{base}/projects/demo/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        live2.as_array().unwrap().len(),
        1,
        "resumed session is live again"
    );
    assert_eq!(live2.as_array().unwrap()[0]["sid"], "s1");

    // 8. …and dropped from history (history excludes live sessions).
    let hist2: Value = client
        .get(format!("{base}/projects/demo/sessions/history"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        hist2.as_array().unwrap().len(),
        0,
        "a live session is not in history"
    );
}

/// End-to-end adopt flow: a native Claude session whose recorded `cwd` matches
/// the project is discovered as adoptable; importing a uuid that does NOT match
/// is rejected (the cross-project ACL — Fix 2); importing the real uuid mints a
/// ccteam session with an `adopted` meta.json, after which it drops out of
/// external discovery. Mutates `$HOME` (discovery reads `~/.claude/projects/`);
/// the other tests in this binary never read `$HOME`, so there is no clash.
#[tokio::test]
async fn import_external_claude_session_over_http() {
    let home = TempDir::new().unwrap();
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let project_dir = paths.projects_root.join("demo");
    std::fs::create_dir_all(&project_dir).unwrap();
    let cwd = project_dir.to_string_lossy().to_string();

    // A fake native Claude transcript whose cwd == this project.
    let claude_dir = home.path().join(".claude").join("projects").join("enc");
    std::fs::create_dir_all(&claude_dir).unwrap();
    let uuid = "abcdef01-2345-6789-abcd-ef0123456789";
    std::fs::write(
        claude_dir.join(format!("{uuid}.jsonl")),
        format!(
            "{{\"type\":\"user\",\"cwd\":\"{cwd}\"}}\n{{\"type\":\"custom-title\",\"customTitle\":\"adopt me\"}}"
        ),
    )
    .unwrap();
    std::env::set_var("HOME", home.path());
    // CCTEAM_HOME wins over HOME in the root resolvers; a shell that
    // exports it would redirect every "isolated" write back into the
    // REAL ~/.ccteam. Pin both.
    std::env::set_var("CCTEAM_HOME", home.path().join(".ccteam"));

    let factory = Arc::new(|vendor, _protocol| {
        Arc::new(FakeAdapter { vendor }) as Arc<dyn HarnessAdapter + Send + Sync>
    });
    let gateway =
        ccteam_im::gateway::Gateway::new_with_factory(factory, "demo", project_dir.clone());
    let addr = spawn_server(AppState::new(paths).with_gateway_owned(gateway)).await;
    let client = reqwest::Client::new();
    let base = format!("http://{addr}/api/v1");

    // Discovery lists the matching-cwd session as adoptable.
    let ext: Value = client
        .get(format!("{base}/projects/demo/external-sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        ext.as_array()
            .unwrap()
            .iter()
            .any(|r| r["vendor_uuid"] == uuid && r["adoptable"] == true),
        "external discovery lists the matching-cwd session: {ext}"
    );

    // A uuid with no matching transcript is NOT adoptable for this project → 400.
    let bad = client
        .post(format!("{base}/projects/demo/sessions/import"))
        .json(&serde_json::json!({
            "vendor": "claude",
            "vendor_uuid": "00000000-0000-0000-0000-000000000000"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400, "a uuid with no matching cwd is rejected");

    // The real uuid adopts → 201 {sid}.
    let ok = client
        .post(format!("{base}/projects/demo/sessions/import"))
        .json(&serde_json::json!({"vendor": "claude", "vendor_uuid": uuid}))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 201, "adopt the matching session");
    let new_sid = ok.json::<Value>().await.unwrap()["sid"]
        .as_str()
        .unwrap()
        .to_string();

    // meta.json written with the foreign uuid + adopted origin.
    let meta_path = project_dir
        .join(".ccteam")
        .join("chat")
        .join(&new_sid)
        .join("meta.json");
    assert!(meta_path.exists(), "import writes meta.json");
    let meta: Value = serde_json::from_str(&std::fs::read_to_string(&meta_path).unwrap()).unwrap();
    assert_eq!(
        meta["vendor_uuid"], uuid,
        "adopted meta keeps the foreign uuid"
    );
    assert_eq!(meta["origin"], "adopted");
    // v0.8.22 P1 — the vendor's own `custom-title` (extracted by discovery for
    // the import dialog) is now PERSISTED into meta.json instead of being
    // discarded once the dialog closes.
    assert_eq!(
        meta["title"], "adopt me",
        "the vendor custom-title survives into meta.json: {meta}"
    );
    assert_eq!(meta["title_source"], "vendor");

    // Now adopted → it drops out of external discovery (known uuid excluded).
    let ext2: Value = client
        .get(format!("{base}/projects/demo/external-sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        !ext2
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["vendor_uuid"] == uuid),
        "an adopted session is no longer offered for import"
    );
}

// ── v0.8.22 P1 — session-title system: PATCH /api/v1/sessions/{sid} ─────────

/// Happy path + input validation for the rename route: 200 `{sid, title}`
/// with the rule-based-cleaned title persisted to meta.json (and reflected in
/// the live session list), a blank title 400s, and an unknown sid 404s.
#[tokio::test]
async fn rename_session_over_http_happy_path_and_validation() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let project_dir = paths.projects_root.join("demo");
    std::fs::create_dir_all(&project_dir).unwrap();
    seed_role_with_model(&project_dir, "cto", None);

    let factory = Arc::new(|vendor, _protocol| {
        Arc::new(FakeAdapter { vendor }) as Arc<dyn HarnessAdapter + Send + Sync>
    });
    let gateway =
        ccteam_im::gateway::Gateway::new_with_factory(factory, "demo", project_dir.clone());
    let addr = spawn_server(AppState::new(paths).with_gateway_owned(gateway)).await;
    let client = reqwest::Client::new();
    let base = format!("http://{addr}/api/v1");

    let created = client
        .post(format!("{base}/projects/demo/sessions"))
        .json(&serde_json::json!({"role": "cto", "vendor": "claude"}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    let sid = created.json::<Value>().await.unwrap()["sid"]
        .as_str()
        .unwrap()
        .to_string();

    // Blank title → 400, meta.json untouched.
    let blank = client
        .patch(format!("{base}/sessions/{sid}"))
        .json(&serde_json::json!({"title": "   "}))
        .send()
        .await
        .unwrap();
    assert_eq!(blank.status(), 400);

    // Happy path: whitespace-padded, multi-space title is rule-truncated
    // (collapsed + trimmed) server-side, never stored verbatim with padding.
    let renamed = client
        .patch(format!("{base}/sessions/{sid}"))
        .json(&serde_json::json!({"title": "  Fix   the login   bug  "}))
        .send()
        .await
        .unwrap();
    assert_eq!(renamed.status(), 200);
    let body: Value = renamed.json().await.unwrap();
    assert_eq!(body["sid"], sid);
    assert_eq!(body["title"], "Fix the login bug");

    // meta.json on disk carries the User-sourced title.
    let meta_path = project_dir
        .join(".ccteam")
        .join("chat")
        .join(&sid)
        .join("meta.json");
    let meta: Value = serde_json::from_str(&std::fs::read_to_string(&meta_path).unwrap()).unwrap();
    assert_eq!(meta["title"], "Fix the login bug");
    assert_eq!(meta["title_source"], "user");

    // The live session list reflects the new title too.
    let live: Value = client
        .get(format!("{base}/projects/demo/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(live.as_array().unwrap()[0]["title"], "Fix the login bug");

    // Every rename reports what the VENDOR's own title surface did with it,
    // so the UI never implies a sync that didn't happen. This fake vendor has
    // no title API (like the ACP vendors) → `unsupported`.
    assert_eq!(body["vendor"], "claude");
    assert_eq!(body["vendor_sync"]["state"], "unsupported");
    assert!(body["previous"].is_null(), "first rename replaced nothing");

    // Renaming again reports what it replaced (the web toast shows it).
    let again: Value = client
        .patch(format!("{base}/sessions/{sid}"))
        .json(&serde_json::json!({"title": "Fix the logout bug"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(again["previous"], "Fix the login bug");
    assert_eq!(again["title"], "Fix the logout bug");

    // A STOPPED session renames exactly like a live one — meta.json outlives
    // the live map, and the rail offers rename on history rows.
    let stopped = client
        .post(format!("{base}/sessions/{sid}/stop"))
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(stopped.status(), 200);
    let after_stop = client
        .patch(format!("{base}/sessions/{sid}"))
        .json(&serde_json::json!({"title": "archived work"}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        after_stop.status(),
        200,
        "a stopped session must still be renameable"
    );
    assert_eq!(
        after_stop.json::<Value>().await.unwrap()["title"],
        "archived work"
    );
    let meta: Value = serde_json::from_str(&std::fs::read_to_string(&meta_path).unwrap()).unwrap();
    assert_eq!(meta["title"], "archived work");
    assert_eq!(meta["title_source"], "user");

    // Unknown sid → 404.
    let unknown = client
        .patch(format!("{base}/sessions/s999"))
        .json(&serde_json::json!({"title": "whatever"}))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), 404);
}

#[tokio::test]
async fn session_history_defaults_to_newest_100_and_pages_backwards() {
    ccteam_core::disable_tool_surface_bootstrap_for_tests();
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let project_dir = paths.projects_root.join("demo");
    std::fs::create_dir_all(&project_dir).unwrap();

    let factory = Arc::new(|vendor, _protocol| {
        Arc::new(FakeAdapter { vendor }) as Arc<dyn HarnessAdapter + Send + Sync>
    });
    let gateway =
        ccteam_im::gateway::Gateway::new_with_factory(factory, "demo", project_dir.clone());
    let addr = spawn_server(AppState::new(paths).with_gateway_owned(gateway)).await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://{addr}/api/v1");

    let created = client
        .post(format!("{base}/projects/demo/sessions"))
        .json(&serde_json::json!({"role": "", "vendor": "claude"}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    let sid = created.json::<Value>().await.unwrap()["sid"]
        .as_str()
        .unwrap()
        .to_string();

    for index in 0..105 {
        ccteam_harness::execution::turns_mirror::append_turn(
            &project_dir,
            &sid,
            &ccteam_harness::execution::turns_mirror::TurnRecord {
                exec_turn_id: None,
                turn_id: format!("t{index:03}"),
                ts: chrono::Utc::now(),
                vendor: "claude".into(),
                role: String::new(),
                user: format!("user {index}"),
                assistant: format!("assistant {index}"),
                usage: Value::Null,
                status: None,
                tool_calls: vec![],
                attachments: vec![],
                outcome: None,
                error_kind: None,
                error: None,
                conclusion: None,
                continues_exec_turn: None,
            },
        )
        .unwrap();
    }

    let newest: Value = client
        .get(format!("{base}/sessions/{sid}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let events = newest["events"].as_array().unwrap();
    assert_eq!(events.len(), 100);
    assert_eq!(events.first().unwrap()["turn_id"], "t005");
    assert_eq!(events.last().unwrap()["turn_id"], "t104");
    assert_eq!(newest["has_more"], true);
    let cursor = newest["next_before"].as_str().unwrap();

    let older: Value = client
        .get(format!("{base}/sessions/{sid}?before={cursor}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let events = older["events"].as_array().unwrap();
    assert_eq!(events.len(), 5);
    assert_eq!(events.first().unwrap()["turn_id"], "t000");
    assert_eq!(events.last().unwrap()["turn_id"], "t004");
    assert_eq!(older["has_more"], false);
    assert!(older["next_before"].is_null());

    let invalid = client
        .get(format!("{base}/sessions/{sid}?before=not-a-cursor"))
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status(), 400);
}

/// ACL: a tenant may rename its OWN project's session, but a different
/// tenant (no ownership of that project) gets 404 — the same project-owned
/// gate every other `/sessions/{sid}/*` route uses (`gate_sid` →
/// `can_see_project`), proven end to end with real per-tenant tokens.
#[tokio::test]
async fn rename_session_denies_cross_tenant_project() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let project_dir = paths.projects_root.join("demo");
    std::fs::create_dir_all(&project_dir).unwrap();
    seed_role_with_model(&project_dir, "cto", None);

    // Two tenants; the project is owned by tenant A only.
    let mut reg = ccteam_core::tenants::TenantRegistry::default();
    let tenant_a = reg.add("alice");
    let tenant_b = reg.add("bob");
    reg.save(&paths.users_dir()).unwrap();
    let token_a = tenant_a.web_token.clone();
    let token_b = tenant_b.web_token.clone();

    let state_path = paths.project_state("demo");
    std::fs::create_dir_all(state_path.parent().unwrap()).unwrap();
    let mut st = ccteam_core::ProjectState::initial_for_team("demo".into(), "dev".into());
    st.owner = Some(format!("user:{}", tenant_a.id));
    st.save(&state_path).unwrap();

    let factory = Arc::new(|vendor, _protocol| {
        Arc::new(FakeAdapter { vendor }) as Arc<dyn HarnessAdapter + Send + Sync>
    });
    let gateway =
        ccteam_im::gateway::Gateway::new_with_factory(factory, "demo", project_dir.clone());
    const ADMIN_HEX: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcd";
    let state = AppState::with_auth(paths, ccteam_web::AuthState::enabled(ADMIN_HEX.into()))
        .with_gateway_owned(gateway);
    let addr = spawn_server(state).await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://{addr}/api/v1");

    // Tenant A creates a session in its own project.
    let created = client
        .post(format!("{base}/projects/demo/sessions"))
        .header("Authorization", format!("Bearer ccteam:{token_a}"))
        .json(&serde_json::json!({"role": "cto", "vendor": "claude"}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201, "tenant A creates in its own project");
    let sid = created.json::<Value>().await.unwrap()["sid"]
        .as_str()
        .unwrap()
        .to_string();

    // Tenant B (no ownership) is denied — 404, not a leak of the sid's
    // existence.
    let denied = client
        .patch(format!("{base}/sessions/{sid}"))
        .header("Authorization", format!("Bearer ccteam:{token_b}"))
        .json(&serde_json::json!({"title": "hijacked"}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 404, "cross-tenant rename must be denied");

    // Tenant A (the owner) can rename it.
    let ok = client
        .patch(format!("{base}/sessions/{sid}"))
        .header("Authorization", format!("Bearer ccteam:{token_a}"))
        .json(&serde_json::json!({"title": "my own session"}))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 200, "the owning tenant can rename its session");

    // Cross-user fix (2026-07-28) — the ADMIN is gated by the same rule. `can_see_owner` keeps the
    // operator out of a tenant's PROJECT (`/projects/demo/*` 404s below), but
    // `gate_sid` used to short-circuit on `is_admin`, leaving every by-sid door
    // (read history/status/events, POST turn, stop, rename) open on exactly the
    // resources the project door refuses. One door, one policy.
    for (method, path) in [
        ("GET", format!("{base}/sessions/{sid}")),
        ("GET", format!("{base}/sessions/{sid}/status")),
        ("GET", format!("{base}/sessions/{sid}/context")),
        ("GET", format!("{base}/sessions/{sid}/info")),
        ("GET", format!("{base}/projects/demo/sessions")),
    ] {
        let r = client
            .request(method.parse().unwrap(), &path)
            .header("Authorization", format!("Bearer ccteam:{ADMIN_HEX}"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 404, "admin must not reach {path}");
    }
    let admin_rename = client
        .patch(format!("{base}/sessions/{sid}"))
        .header("Authorization", format!("Bearer ccteam:{ADMIN_HEX}"))
        .json(&serde_json::json!({"title": "operator override"}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        admin_rename.status(),
        404,
        "admin must not drive a tenant's session"
    );
}

// ── composer attachments (uploads + skills + turn weaving) ─────────────────────

/// Seed `<project_dir>/.ccteam/state.json` so the uploads/skills endpoints'
/// unknown-project gate passes (existence check only).
fn seed_project_state(project_dir: &std::path::Path, slug: &str) {
    let dir = project_dir.join(".ccteam");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("state.json"), format!("{{\"slug\":\"{slug}\"}}")).unwrap();
}

/// End-to-end user flow: upload a file → send a turn naming it → the turn
/// text the session receives (and the turns.jsonl user mirror shows) carries
/// the SAME `[attachment image_path="…"]` line grammar the IM path emits —
/// the vendor-generic contract every ccteam session is taught to `Read`.
#[tokio::test]
async fn upload_then_turn_weaves_attachment_lines_into_turn_text() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let project_dir = paths.projects_root.join("demo");
    std::fs::create_dir_all(&project_dir).unwrap();
    seed_project_state(&project_dir, "demo");

    let factory = Arc::new(|vendor, _protocol| {
        Arc::new(FakeAdapter { vendor }) as Arc<dyn HarnessAdapter + Send + Sync>
    });
    let gateway =
        ccteam_im::gateway::Gateway::new_with_factory(factory, "demo", project_dir.clone());
    let addr = spawn_server(AppState::new(paths).with_gateway_owned(gateway)).await;
    let client = reqwest::Client::new();
    let base = format!("http://{addr}/api/v1");

    // 1. Upload → 201 {path, kind:"image", name, size}; file stored under the
    //    project's ccteam-owned uploads dir.
    let uploaded = client
        .post(format!("{base}/projects/demo/uploads?name=shot.png"))
        .header("content-type", "image/png")
        .body(&b"png-bytes"[..])
        .send()
        .await
        .unwrap();
    assert_eq!(uploaded.status(), 201);
    let stored: Value = uploaded.json().await.unwrap();
    assert_eq!(stored["kind"], "image");
    assert_eq!(stored["name"], "shot.png");
    assert_eq!(stored["size"], 9);
    let stored_path = stored["path"].as_str().unwrap().to_string();
    assert!(
        stored_path.contains("/.ccteam/uploads/"),
        "stored under the project uploads dir: {stored_path}"
    );
    assert_eq!(std::fs::read(&stored_path).unwrap(), b"png-bytes");

    // 2. Create a session, then send a turn naming the upload.
    let created = client
        .post(format!("{base}/projects/demo/sessions"))
        .json(&serde_json::json!({"role": "", "vendor": "claude"}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    let sid = created.json::<Value>().await.unwrap()["sid"]
        .as_str()
        .unwrap()
        .to_string();
    let turned = client
        .post(format!("{base}/sessions/{sid}/turn"))
        .json(&serde_json::json!({
            "text": "look at this screenshot",
            "attachments": [{"kind": "image", "path": stored_path, "name": "shot.png"}],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(turned.status(), 202);

    // 3. The user mirror (what history renders + what the vendor received)
    //    carries the text plus the IM-grammar attachment line.
    let turns =
        ccteam_harness::execution::turns_mirror::read_all_turns(&project_dir, &sid).unwrap();
    let user_text = turns
        .iter()
        .map(|t| t.user.clone())
        .find(|u| !u.is_empty())
        .expect("user turn mirrored");
    assert!(
        user_text.contains("look at this screenshot"),
        "turn keeps the user text: {user_text}"
    );
    assert!(
        user_text.contains("[attachment image_path=\""),
        "turn gains the IM-grammar attachment line: {user_text}"
    );
}

/// Skills: GET lists the project's installed `.claude/skills/<id>/SKILL.md`;
/// attaching one to a (text-less) turn appends a self-describing
/// read-and-follow line — the vendor-generic skill mechanism.
#[tokio::test]
async fn skill_list_and_attach_names_skill_file_in_turn() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let project_dir = paths.projects_root.join("demo");
    std::fs::create_dir_all(&project_dir).unwrap();
    seed_project_state(&project_dir, "demo");
    let skill_dir = project_dir
        .join(".claude")
        .join("skills")
        .join("deep-research");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: deep-research\ndescription: fan-out research harness\n---\nbody\n",
    )
    .unwrap();

    let factory = Arc::new(|vendor, _protocol| {
        Arc::new(FakeAdapter { vendor }) as Arc<dyn HarnessAdapter + Send + Sync>
    });
    let gateway =
        ccteam_im::gateway::Gateway::new_with_factory(factory, "demo", project_dir.clone());
    let addr = spawn_server(AppState::new(paths).with_gateway_owned(gateway)).await;
    let client = reqwest::Client::new();
    let base = format!("http://{addr}/api/v1");

    // 1. The picker face lists the installed skill with its description.
    let skills: Value = client
        .get(format!("{base}/projects/demo/skills"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(skills[0]["skill"], "deep-research");
    assert_eq!(skills[0]["description"], "fan-out research harness");

    // 2. Attach the skill to a turn with EMPTY text (attachments make a bare
    //    send meaningful) → 202 + the self-describing skill line.
    let created = client
        .post(format!("{base}/projects/demo/sessions"))
        .json(&serde_json::json!({"role": "", "vendor": "claude"}))
        .send()
        .await
        .unwrap();
    let sid = created.json::<Value>().await.unwrap()["sid"]
        .as_str()
        .unwrap()
        .to_string();
    let turned = client
        .post(format!("{base}/sessions/{sid}/turn"))
        .json(&serde_json::json!({
            "text": "",
            "attachments": [{"kind": "skill", "name": "deep-research"}],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(turned.status(), 202);
    let turns =
        ccteam_harness::execution::turns_mirror::read_all_turns(&project_dir, &sid).unwrap();
    let user_text = turns
        .iter()
        .map(|t| t.user.clone())
        .find(|u| !u.is_empty())
        .expect("user turn mirrored");
    // Claude session → the vendor-native rendering names the Skill tool.
    assert!(
        user_text.contains("invoke /deep-research"),
        "claude turn names the native Skill tool invocation: {user_text}"
    );
    assert!(
        user_text.contains("SKILL.md"),
        "the line names the SKILL.md path: {user_text}"
    );

    // 3. Same neutral wire, codex session → the `$name` plaintext mention
    //    (codex's TOOL_MENTION_SIGIL) rides the turn instead.
    let created = client
        .post(format!("{base}/projects/demo/sessions"))
        .json(&serde_json::json!({"role": "", "vendor": "codex"}))
        .send()
        .await
        .unwrap();
    let codex_sid = created.json::<Value>().await.unwrap()["sid"]
        .as_str()
        .unwrap()
        .to_string();
    let turned = client
        .post(format!("{base}/sessions/{codex_sid}/turn"))
        .json(&serde_json::json!({
            "text": "",
            "attachments": [{"kind": "skill", "name": "deep-research"}],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(turned.status(), 202);
    let turns =
        ccteam_harness::execution::turns_mirror::read_all_turns(&project_dir, &codex_sid).unwrap();
    let user_text = turns
        .iter()
        .map(|t| t.user.clone())
        .find(|u| !u.is_empty())
        .expect("codex user turn mirrored");
    assert!(
        user_text.contains("$deep-research"),
        "codex turn carries the native $name mention: {user_text}"
    );
}

/// The user-level library is injected through `AppState.paths`, lists nested
/// ids, and attaches by absolute path without creating a project skill copy.
#[tokio::test]
async fn global_skill_list_and_nested_attach_use_library_path_only() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let project_dir = paths.projects_root.join("demo");
    std::fs::create_dir_all(&project_dir).unwrap();
    seed_project_state(&project_dir, "demo");
    let id = "baoyu-skills/baoyu-comic";
    let skill_md = ccteam_core::write_library_skill(
        &paths.skills_dir(),
        id,
        "---\nname: baoyu-comic\ndescription: make a comic\n---\nbody\n",
        false,
    )
    .unwrap();

    let factory = Arc::new(|vendor, _protocol| {
        Arc::new(FakeAdapter { vendor }) as Arc<dyn HarnessAdapter + Send + Sync>
    });
    let gateway =
        ccteam_im::gateway::Gateway::new_with_factory(factory, "demo", project_dir.clone());
    let addr = spawn_server(AppState::new(paths).with_gateway_owned(gateway)).await;
    let client = reqwest::Client::new();
    let base = format!("http://{addr}/api/v1");

    let listed: Value = client
        .get(format!("{base}/skills"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let skills = listed["skills"].as_array().unwrap();
    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0]["id"], id);
    assert_eq!(skills[0]["description"], "make a comic");
    assert_eq!(skills[0]["path"], skill_md.to_string_lossy().as_ref());

    let created = client
        .post(format!("{base}/projects/demo/sessions"))
        .json(&serde_json::json!({"role": "", "vendor": "claude"}))
        .send()
        .await
        .unwrap();
    let sid = created.json::<Value>().await.unwrap()["sid"]
        .as_str()
        .unwrap()
        .to_string();
    let turned = client
        .post(format!("{base}/sessions/{sid}/turn"))
        .json(&serde_json::json!({
            "text": "draw this",
            "attachments": [{"kind": "skill", "name": id, "scope": "global"}],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(turned.status(), 202);

    let turns =
        ccteam_harness::execution::turns_mirror::read_all_turns(&project_dir, &sid).unwrap();
    let user_text = turns
        .iter()
        .map(|turn| turn.user.as_str())
        .find(|text| !text.is_empty())
        .expect("global-skill user turn mirrored");
    assert!(user_text.contains(id), "nested id is named: {user_text}");
    assert!(
        user_text.contains(skill_md.to_string_lossy().as_ref()),
        "library path is named: {user_text}"
    );
    assert!(
        !project_dir.join(".claude/skills").exists(),
        "global attach must not create a project skill copy"
    );
}

/// Global ids use the nested-library validator, never path joining as a
/// substitute for validation; a valid but absent id is also a readable 400.
#[tokio::test]
async fn global_skill_attach_rejects_invalid_missing_and_unknown_scope() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let project_dir = paths.projects_root.join("demo");
    std::fs::create_dir_all(&project_dir).unwrap();
    seed_project_state(&project_dir, "demo");

    let factory = Arc::new(|vendor, _protocol| {
        Arc::new(FakeAdapter { vendor }) as Arc<dyn HarnessAdapter + Send + Sync>
    });
    let gateway =
        ccteam_im::gateway::Gateway::new_with_factory(factory, "demo", project_dir.clone());
    let addr = spawn_server(AppState::new(paths).with_gateway_owned(gateway)).await;
    let client = reqwest::Client::new();
    let base = format!("http://{addr}/api/v1");
    let created = client
        .post(format!("{base}/projects/demo/sessions"))
        .json(&serde_json::json!({"role": "", "vendor": "claude"}))
        .send()
        .await
        .unwrap();
    let sid = created.json::<Value>().await.unwrap()["sid"]
        .as_str()
        .unwrap()
        .to_string();

    for id in ["../x", "a//b", "UPPER", "/absolute"] {
        let response = client
            .post(format!("{base}/sessions/{sid}/turn"))
            .json(&serde_json::json!({
                "text": "use it",
                "attachments": [{"kind": "skill", "name": id, "scope": "global"}],
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 400, "invalid global id: {id}");
        let body: Value = response.json().await.unwrap();
        assert!(
            body["error"]
                .as_str()
                .unwrap_or_default()
                .contains("invalid skill id"),
            "readable invalid-id error for {id}: {body}"
        );
    }

    let missing = client
        .post(format!("{base}/sessions/{sid}/turn"))
        .json(&serde_json::json!({
            "text": "use it",
            "attachments": [{"kind": "skill", "name": "missing/tool", "scope": "global"}],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), 400);
    let body: Value = missing.json().await.unwrap();
    assert_eq!(body["error"], "skill not in library: missing/tool");

    let unknown_scope = client
        .post(format!("{base}/sessions/{sid}/turn"))
        .json(&serde_json::json!({
            "text": "use it",
            "attachments": [{"kind": "skill", "name": "tool", "scope": "workspace"}],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown_scope.status(), 400);
    let body: Value = unknown_scope.json().await.unwrap();
    assert_eq!(body["error"], "invalid attachment scope: workspace");
}

/// The global library is shared: a tenant can list and attach from it in a
/// session belonging to their own project.
#[tokio::test]
async fn tenant_can_list_and_attach_global_skills_in_own_session() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let project_dir = paths.projects_root.join("demo");
    std::fs::create_dir_all(&project_dir).unwrap();
    ccteam_core::write_library_skill(
        &paths.skills_dir(),
        "private/tool",
        "---\ndescription: owner only\n---\nbody\n",
        false,
    )
    .unwrap();

    let mut registry = ccteam_core::tenants::TenantRegistry::default();
    let tenant = registry.add("alice");
    let tenant_token = tenant.web_token.clone();
    registry.save(&paths.users_dir()).unwrap();
    let state_path = paths.project_state("demo");
    std::fs::create_dir_all(state_path.parent().unwrap()).unwrap();
    let mut project_state =
        ccteam_core::ProjectState::initial_for_team("demo".into(), "dev".into());
    project_state.owner = Some(format!("user:{}", tenant.id));
    project_state.save(&state_path).unwrap();

    let factory = Arc::new(|vendor, _protocol| {
        Arc::new(FakeAdapter { vendor }) as Arc<dyn HarnessAdapter + Send + Sync>
    });
    let gateway =
        ccteam_im::gateway::Gateway::new_with_factory(factory, "demo", project_dir.clone());
    const ADMIN_HEX: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcd";
    let state = AppState::with_auth(paths, ccteam_web::AuthState::enabled(ADMIN_HEX.into()))
        .with_gateway_owned(gateway);
    let addr = spawn_server(state).await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://{addr}/api/v1");
    let auth = format!("Bearer ccteam:{tenant_token}");

    let listed = client
        .get(format!("{base}/skills"))
        .header("Authorization", &auth)
        .send()
        .await
        .unwrap();
    assert_eq!(listed.status(), 200);

    let created = client
        .post(format!("{base}/projects/demo/sessions"))
        .header("Authorization", &auth)
        .json(&serde_json::json!({"role": "", "vendor": "claude"}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    let sid = created.json::<Value>().await.unwrap()["sid"]
        .as_str()
        .unwrap()
        .to_string();
    let attached = client
        .post(format!("{base}/sessions/{sid}/turn"))
        .header("Authorization", &auth)
        .json(&serde_json::json!({
            "text": "use it",
            "attachments": [{"kind": "skill", "name": "private/tool", "scope": "global"}],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(attached.status(), 202);
}

/// A daemon-local library path is meaningless to a satellite session. The
/// catalog host binding is authoritative and returns the F7 maintenance hint.
#[tokio::test]
async fn global_skill_attach_rejects_remote_host_project() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let project_dir = paths.projects_root.join("demo");
    std::fs::create_dir_all(&project_dir).unwrap();
    seed_project_state(&project_dir, "demo");
    ccteam_core::write_library_skill(
        &paths.skills_dir(),
        "shared/tool",
        "---\ndescription: shared\n---\nbody\n",
        false,
    )
    .unwrap();

    let factory = Arc::new(|vendor, _protocol| {
        Arc::new(FakeAdapter { vendor }) as Arc<dyn HarnessAdapter + Send + Sync>
    });
    let gateway =
        ccteam_im::gateway::Gateway::new_with_factory(factory, "demo", project_dir.clone());
    let addr = spawn_server(AppState::new(paths.clone()).with_gateway_owned(gateway)).await;
    let client = reqwest::Client::new();
    let base = format!("http://{addr}/api/v1");
    let created = client
        .post(format!("{base}/projects/demo/sessions"))
        .json(&serde_json::json!({"role": "", "vendor": "claude"}))
        .send()
        .await
        .unwrap();
    let sid = created.json::<Value>().await.unwrap()["sid"]
        .as_str()
        .unwrap()
        .to_string();

    ccteam_core::config::upsert_project(
        &paths.root,
        ccteam_core::ProjectEntry {
            slug: "demo".into(),
            path: project_dir,
            host: "sat-east".into(),
            remote_slug: Some("demo".into()),
            remote_path: Some("/srv/demo".into()),
            team: "dev".into(),
            installed_at: chrono::Utc::now(),
        },
    )
    .unwrap();

    let response = client
        .post(format!("{base}/sessions/{sid}/turn"))
        .json(&serde_json::json!({
            "text": "use it",
            "attachments": [{"kind": "skill", "name": "shared/tool", "scope": "global"}],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 400);
    let body: Value = response.json().await.unwrap();
    let error = body["error"].as_str().unwrap_or_default();
    assert!(error.contains("sat-east"), "host is named: {error}");
    assert!(
        error.contains("~/.ccteam/skills") && error.contains("execution host"),
        "remote maintenance hint is actionable: {error}"
    );
}

/// The turn attachment face accepts no arbitrary paths: only files under the
/// session project's `.ccteam/uploads/` (stored by the upload endpoint) and
/// installed skill ids pass; everything else is a readable 400.
#[tokio::test]
async fn turn_attachments_reject_foreign_paths_and_unknown_skills() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let project_dir = paths.projects_root.join("demo");
    std::fs::create_dir_all(&project_dir).unwrap();
    seed_project_state(&project_dir, "demo");
    // A real file OUTSIDE the uploads dir — must be rejected even though it exists.
    let outside = tmp.path().join("secret.txt");
    std::fs::write(&outside, "nope").unwrap();

    let factory = Arc::new(|vendor, _protocol| {
        Arc::new(FakeAdapter { vendor }) as Arc<dyn HarnessAdapter + Send + Sync>
    });
    let gateway =
        ccteam_im::gateway::Gateway::new_with_factory(factory, "demo", project_dir.clone());
    let addr = spawn_server(AppState::new(paths).with_gateway_owned(gateway)).await;
    let client = reqwest::Client::new();
    let base = format!("http://{addr}/api/v1");
    let created = client
        .post(format!("{base}/projects/demo/sessions"))
        .json(&serde_json::json!({"role": "", "vendor": "claude"}))
        .send()
        .await
        .unwrap();
    let sid = created.json::<Value>().await.unwrap()["sid"]
        .as_str()
        .unwrap()
        .to_string();

    for (attachment, needle) in [
        (
            serde_json::json!({"kind": "file", "path": outside.to_string_lossy()}),
            "uploads dir",
        ),
        (
            serde_json::json!({"kind": "skill", "name": "not-installed"}),
            "not installed",
        ),
        (
            serde_json::json!({"kind": "weird", "path": "/x"}),
            "unknown attachment kind",
        ),
    ] {
        let resp = client
            .post(format!("{base}/sessions/{sid}/turn"))
            .json(&serde_json::json!({"text": "hi", "attachments": [attachment]}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 400, "rejected: {attachment}");
        let body: Value = resp.json().await.unwrap();
        let err = body["error"].as_str().unwrap_or_default().to_string();
        assert!(err.contains(needle), "readable error `{err}` ~ `{needle}`");
    }

    // Bare send with NO attachments still requires text (unchanged contract).
    let resp = client
        .post(format!("{base}/sessions/{sid}/turn"))
        .json(&serde_json::json!({"text": ""}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
}

/// The upload face itself: unknown project → 404; empty body → 400; a
/// hostile name is sanitized (no traversal out of the uploads dir).
#[tokio::test]
async fn upload_endpoint_guards_project_body_and_name() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let project_dir = paths.projects_root.join("demo");
    std::fs::create_dir_all(&project_dir).unwrap();
    seed_project_state(&project_dir, "demo");
    let addr = spawn_server(AppState::new(paths)).await;
    let client = reqwest::Client::new();
    let base = format!("http://{addr}/api/v1");

    // Unknown project → 404 (uploads never touch disk for it).
    let resp = client
        .post(format!("{base}/projects/ghost/uploads?name=a.txt"))
        .body("x")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 404);

    // Empty body → 400.
    let resp = client
        .post(format!("{base}/projects/demo/uploads?name=a.txt"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);

    // Traversal-shaped name is sanitized to its basename — stored INSIDE the
    // uploads dir, never at the traversal target.
    let resp = client
        .post(format!(
            "{base}/projects/demo/uploads?name=..%2F..%2Fevil.sh"
        ))
        .body("payload")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201);
    let stored: Value = resp.json().await.unwrap();
    let path = stored["path"].as_str().unwrap();
    assert!(path.contains("/.ccteam/uploads/"), "inside uploads: {path}");
    assert!(path.ends_with("evil.sh"), "basename kept: {path}");
    assert!(!project_dir.parent().unwrap().join("evil.sh").exists());
}

/// The step inspector's read: a recorded step comes back whole by the
/// `step_id` its activity frame carried; one not (yet) recorded is a 404.
#[tokio::test]
async fn a_recorded_step_is_served_whole_by_its_step_id() {
    ccteam_core::disable_tool_surface_bootstrap_for_tests();
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let project_dir = paths.projects_root.join("demo");
    std::fs::create_dir_all(&project_dir).unwrap();

    let factory = Arc::new(|vendor, _protocol| {
        Arc::new(FakeAdapter { vendor }) as Arc<dyn HarnessAdapter + Send + Sync>
    });
    let gateway =
        ccteam_im::gateway::Gateway::new_with_factory(factory, "demo", project_dir.clone());
    let addr = spawn_server(AppState::new(paths).with_gateway_owned(gateway)).await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://{addr}/api/v1");

    let created = client
        .post(format!("{base}/projects/demo/sessions"))
        .json(&serde_json::json!({"role": "", "vendor": "claude"}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    let sid = created.json::<Value>().await.unwrap()["sid"]
        .as_str()
        .unwrap()
        .to_string();

    let output = "line\n".repeat(10_000);
    ccteam_harness::execution::turns_mirror::append_step(
        &project_dir,
        &sid,
        ccteam_harness::execution::turns_mirror::StepRecord {
            step_id: "1a2b-3-sj-t1-2".into(),
            ts: chrono::Utc::now(),
            kind: "tool_call".into(),
            name: "Bash".into(),
            input: Some("{\"command\": \"seq 10000\"}".into()),
            output: Some(output.clone()),
            truncated: false,
        },
    )
    .unwrap();

    let step = client
        .get(format!("{base}/sessions/{sid}/steps/1a2b-3-sj-t1-2"))
        .send()
        .await
        .unwrap();
    assert_eq!(step.status(), 200);
    let step: Value = step.json().await.unwrap();
    assert_eq!(step["name"], "Bash");
    assert_eq!(step["output"].as_str().unwrap(), output, "served whole");
    assert_eq!(step["truncated"], false);

    let running = client
        .get(format!("{base}/sessions/{sid}/steps/1a2b-3-sj-t1-9"))
        .send()
        .await
        .unwrap();
    assert_eq!(running.status(), 404);
}
