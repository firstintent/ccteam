//! #268 — one access token for programs, for both REST and MCP; the login
//! token stays the only credential that can sign in or change configuration.
//!
//! Which route sits in which tier is pinned by the unit tests next to
//! `auth::token_reach`. Here the real router proves what holds around it: the
//! same bearer opens both doors, a pinned one is confined through every door
//! that does not name a project, and a token never turns into a login.
//!
//! Isolation: every state seam is injected through `CcteamPaths` under a
//! tempdir; nothing derives from `HOME` / `CCTEAM_HOME`.

use std::net::SocketAddr;
use std::sync::Arc;

use ccteam_core::enroll::{self, EnrollScope};
use ccteam_core::tenants::TenantRegistry;
use ccteam_core::{CcteamPaths, ProjectState};
use ccteam_harness::{
    AgentSpecBrief, AgentVendor, Directive, DirectiveOutcome, ExecutionMode, HarnessAdapter,
    HarnessError, SpawnCtx, ThreadEvent, ThreadHandle, ThreadStatus, TurnId, TurnInput,
};
use ccteam_im::gateway::Gateway;
use ccteam_web::{router_with_state, AppState, AuthState};
use futures::stream::{self, BoxStream};
use reqwest::{Method, StatusCode};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;

const ADMIN_HEX: &str = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
const ADMIN: &str = "user:web-api";

/// A harness double: sessions land without a vendor binary.
struct FakeVendor {
    vendor: AgentVendor,
}

#[async_trait::async_trait]
impl HarnessAdapter for FakeVendor {
    async fn account_usage(&self, _h: &ThreadHandle) -> Option<ccteam_harness::AccountUsage> {
        Some(ccteam_harness::AccountUsage {
            weekly_pct: Some(41),
            ..Default::default()
        })
    }

    fn name(&self) -> &'static str {
        "access-token-test"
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
            raw_extras: Value::Null,
        })
    }
    async fn submit_turn(
        &self,
        _h: &ThreadHandle,
        _input: TurnInput,
    ) -> Result<TurnId, HarnessError> {
        Ok(TurnId::new("turn"))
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
        Ok(ccteam_harness::ToolSurfaceRebuild::RespawnRequired {
            reason: "test double".into(),
        })
    }
    fn event_attachment(&self) -> ccteam_harness::EventAttachment {
        ccteam_harness::EventAttachment::OneShot
    }
    fn events(&self, _h: &ThreadHandle) -> BoxStream<'static, ThreadEvent> {
        Box::pin(stream::empty())
    }
    async fn resume_thread(&self, _persistent_id: &str) -> Result<ThreadHandle, HarnessError> {
        Err(HarnessError::NotImplemented {
            reason: "test double".into(),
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
}

/// A daemon with the admin's `alpha` and `beta` and alice's `hers`.
struct World {
    _tmp: TempDir,
    paths: CcteamPaths,
    addr: SocketAddr,
    alice: String,
}

impl World {
    async fn start(auth: AuthState) -> Self {
        let tmp = TempDir::new().unwrap();
        let paths = CcteamPaths {
            root: tmp.path().join(".ccteam"),
            projects_root: tmp.path().join("projects"),
        };
        let mut users = TenantRegistry::default();
        let alice = format!("user:{}", users.add("alice").id);
        users.save(&paths.users_dir()).unwrap();

        let factory = Arc::new(|vendor, _protocol| {
            Arc::new(FakeVendor { vendor }) as Arc<dyn HarnessAdapter + Send + Sync>
        });
        let projects = [("alpha", ADMIN), ("beta", ADMIN), ("hers", alice.as_str())];
        let mut config = ccteam_core::config::CcteamConfig::default();
        for (slug, _) in projects {
            let dir = paths.projects_root.join(slug);
            std::fs::create_dir_all(&dir).unwrap();
            config.projects.push(ccteam_core::config::ProjectEntry {
                slug: slug.into(),
                path: dir,
                host: "local".into(),
                remote_slug: None,
                remote_path: None,
                team: "dev".into(),
                installed_at: chrono::Utc::now(),
            });
        }
        ccteam_core::config::save(&paths.root, &config).unwrap();
        let mut gateway =
            Gateway::new_with_factory(factory, "alpha", paths.projects_root.join("alpha"));
        for (slug, owner) in projects {
            let state_path = paths.project_state(slug);
            std::fs::create_dir_all(state_path.parent().unwrap()).unwrap();
            let mut state = ProjectState::initial_for_team(slug.into(), "dev".into());
            state.owner = Some(owner.to_string());
            state.save(&state_path).unwrap();
            gateway.register_project(slug, paths.projects_root.join(slug));
        }

        let state = AppState::with_auth(paths.clone(), auth).with_gateway_owned(gateway);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, router_with_state(state))
                .await
                .unwrap();
        });
        Self {
            _tmp: tmp,
            paths,
            addr,
            alice,
        }
    }

    async fn signed_in() -> Self {
        Self::start(AuthState::enabled(ADMIN_HEX.into())).await
    }

    /// A token its user issued to a program.
    fn token(&self, owner: &str, project: Option<&str>) -> String {
        let scope = match project {
            Some(slug) => EnrollScope::Project { slug: slug.into() },
            None => EnrollScope::User,
        };
        enroll::mint_in(&self.paths.root, scope, owner, Some("ci".into()))
            .unwrap()
            .bearer()
    }

    fn request(&self, method: Method, path: &str, bearer: &str) -> reqwest::RequestBuilder {
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
            .request(method, format!("http://{}{path}", self.addr))
            .header("Authorization", format!("Bearer {bearer}"))
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        bearer: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        let mut request = self.request(method.clone(), path, bearer);
        if method != Method::GET {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        assert!(
            bearer.starts_with("ccteam:") || response.headers().get("set-cookie").is_none(),
            "an access token must never become a browser session: {method} {path}"
        );
        let status = response.status();
        (status, response.json().await.unwrap_or_default())
    }

    async fn get(&self, path: &str, bearer: &str) -> (StatusCode, Value) {
        self.call(Method::GET, path, bearer, Value::Null).await
    }

    async fn create_session(&self, project: &str, bearer: &str) -> String {
        let (status, body) = self
            .call(
                Method::POST,
                &format!("/api/v1/projects/{project}/sessions"),
                bearer,
                json!({"role": "", "vendor": "claude"}),
            )
            .await;
        assert_eq!(status, 201, "create in {project}: {body}");
        body["sid"].as_str().unwrap().to_string()
    }

    async fn initialize_mcp(&self, bearer: &str) -> StatusCode {
        self.request(Method::POST, "/mcp", bearer)
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}))
            .send()
            .await
            .unwrap()
            .status()
    }
}

/// The distinct projects a list of rows comes from.
fn slugs(rows: &Value) -> Vec<&str> {
    let mut slugs: Vec<&str> = rows
        .as_array()
        .unwrap_or_else(|| panic!("a list of rows: {rows}"))
        .iter()
        .map(|row| row["slug"].as_str().unwrap())
        .collect();
    slugs.sort_unstable();
    slugs.dedup();
    slugs
}

#[tokio::test]
async fn one_token_opens_rest_and_mcp_on_all_of_its_users_projects() {
    let world = World::signed_in().await;
    let token = world.token(ADMIN, None);

    assert_eq!(world.initialize_mcp(&token).await, 200);
    let (status, projects) = world.get("/api/v1/projects", &token).await;
    assert_eq!(status, 200);
    assert_eq!(
        slugs(&projects),
        ["alpha", "beta"],
        "never another user's project"
    );
    for project in ["alpha", "beta"] {
        let sid = world.create_session(project, &token).await;
        let (status, _) = world
            .call(
                Method::POST,
                &format!("/api/v1/sessions/{sid}/turn"),
                &token,
                json!({"text": "hello"}),
            )
            .await;
        assert_eq!(status, 202, "drive a session in {project}");
    }
    let (status, _) = world.get("/api/v1/projects/hers", &token).await;
    assert_eq!(status, 404);

    // The other user's token is the mirror image.
    let hers = world.token(&world.alice, None);
    let (_, projects) = world.get("/api/v1/projects", &hers).await;
    assert_eq!(slugs(&projects), ["hers"]);
    let (status, _) = world.get("/api/v1/projects/alpha", &hers).await;
    assert_eq!(status, 404);
}

/// The scope has to hold through every door, and most of them do not name a
/// project: a session id, a list, a fleet snapshot.
#[tokio::test]
async fn a_project_token_is_confined_to_its_project_through_every_door() {
    let world = World::signed_in().await;
    let all = world.token(ADMIN, None);
    let pinned = world.token(ADMIN, Some("alpha"));
    let outside = world.create_session("beta", &all).await;
    let inside = world.create_session("alpha", &pinned).await;
    assert_eq!(world.initialize_mcp(&pinned).await, 200);

    let (_, projects) = world.get("/api/v1/projects", &pinned).await;
    assert_eq!(slugs(&projects), ["alpha"]);
    let (_, graph) = world.get("/api/v1/agents/graph", &pinned).await;
    assert_eq!(slugs(&graph["nodes"]), ["alpha"], "{graph}");
    let (_, graph) = world.get("/api/v1/agents/graph", &all).await;
    assert_eq!(slugs(&graph["nodes"]), ["alpha", "beta"], "the control");

    // Its session's info answers without the account's quota: that is the
    // machine's, and a pinned token does not read `/api/v1/usage` either.
    let info = format!("/api/v1/sessions/{inside}/info");
    let (status, body) = world.get(&info, &pinned).await;
    assert_eq!(status, 200, "{body}");
    assert!(body["account"].is_null(), "{body}");
    let (_, body) = world.get(&info, &all).await;
    assert_eq!(body["account"]["weekly_pct"], 41, "the control: {body}");

    // Its own session answers; the same user's other one is "no such thing".
    for (method, tail, body) in [
        (Method::GET, "", Value::Null),
        (Method::GET, "/status", Value::Null),
        (Method::GET, "/info", Value::Null),
        (Method::GET, "/scheduled", Value::Null),
        (Method::POST, "/turn", json!({"text": "hi"})),
        (
            Method::POST,
            "/scheduled",
            json!({"text": "hi", "send_at": "+2h"}),
        ),
        (Method::PATCH, "", json!({"title": "renamed"})),
        (Method::POST, "/stop", json!({})),
    ] {
        let path = |sid: &str| format!("/api/v1/sessions/{sid}{tail}");
        let (status, answer) = world
            .call(method.clone(), &path(&inside), &pinned, body.clone())
            .await;
        assert!(status.is_success(), "{method} {tail}: {status} {answer}");
        let (status, _) = world
            .call(method.clone(), &path(&outside), &pinned, body)
            .await;
        assert_eq!(status, 404, "{method} {tail} must not reach beta");
    }
    let events = world
        .request(
            Method::GET,
            &format!("/api/v1/sessions/{outside}/events"),
            &pinned,
        )
        .send()
        .await
        .unwrap();
    assert_eq!(events.status(), 404);

    for path in [
        "/api/v1/projects/beta",
        "/api/v1/projects/beta/sessions",
        "/api/v1/projects/beta/files",
        "/api/v1/projects/hers",
        "/api/v1/projects/no-such-project",
    ] {
        assert_eq!(world.get(path, &pinned).await.0, 404, "{path}");
    }
    let (status, _) = world
        .call(Method::POST, "/api/beta/pause", &pinned, json!({}))
        .await;
    assert_eq!(status, 404, "the action routes too");

    // What is about the user's whole account or machine says so.
    for (method, path) in [
        (Method::POST, "/api/v1/projects"),
        (Method::DELETE, "/api/v1/projects/alpha"),
        (Method::GET, "/api/v1/status"),
        (Method::GET, "/api/v1/hosts"),
    ] {
        let (status, body) = world.call(method, path, &pinned, json!({})).await;
        assert_eq!(status, 403, "{path}");
        assert_eq!(body["error"], "TOKEN_PROJECT_SCOPE", "{path}");
    }
    let (status, _) = world.get("/api/v1/projects/alpha", &pinned).await;
    assert_eq!(status, 200, "the refused delete deleted nothing");
}

/// The widest token there is — the admin's, for all projects — is still not
/// the admin.
#[tokio::test]
async fn an_access_token_cannot_change_configuration_or_sign_in() {
    let world = World::signed_in().await;
    let token = world.token(ADMIN, None);
    let login = format!("ccteam:{ADMIN_HEX}");
    let id = token.split(':').nth(1).unwrap().to_string();

    for (method, path) in [
        (Method::GET, "/api/v1/enroll".to_string()),
        (Method::POST, "/api/v1/enroll".to_string()),
        (Method::DELETE, format!("/api/v1/enroll/{id}")),
        (Method::POST, "/api/v1/projects/alpha/enroll".to_string()),
        (Method::POST, "/api/v1/me/reset-token".to_string()),
        (Method::GET, "/api/v1/auth/token".to_string()),
        (Method::GET, "/api/v1/me/im".to_string()),
        (Method::GET, "/api/v1/config/im".to_string()),
        (Method::GET, "/api/v1/users".to_string()),
        (Method::POST, "/api/v1/users".to_string()),
        (Method::GET, "/api/v1/hosts/join-token".to_string()),
        (Method::PUT, "/api/v1/projects/alpha/cross-project".into()),
        (Method::POST, "/api/v1/projects/alpha/terminals".into()),
        (Method::GET, "/ws/alpha/terminals/t1".to_string()),
        (Method::GET, "/ws/chat".to_string()),
        (Method::POST, "/internal/hook/flow-run/started".to_string()),
    ] {
        let (status, body) = world
            .call(method.clone(), &path, &token, json!({"label": "x"}))
            .await;
        assert_eq!(status, 403, "{method} {path}: {body}");
        assert_eq!(body["error"], "LOGIN_REQUIRED", "{method} {path}");
    }
    // Refused, not half-done: the token still exists and the login still works.
    let (status, listed) = world.get("/api/v1/enroll", &login).await;
    assert_eq!(status, 200);
    assert_eq!(listed["credentials"].as_array().unwrap().len(), 1);

    // Neither the login link nor the session cookie takes one.
    let anonymous = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let link = anonymous
        .get(format!("http://{}/api/v1/me?token={token}", world.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(link.status(), 401);
    assert!(link.headers().get("set-cookie").is_none());
    let secret = token.rsplit(':').next().unwrap();
    for value in [token.as_str(), secret] {
        let cookie = anonymous
            .get(format!("http://{}/api/v1/me", world.addr))
            .header("Cookie", format!("ccteam_token={value}"))
            .send()
            .await
            .unwrap();
        assert_eq!(cookie.status(), 401);
    }
}

/// A bearer that names this family is judged as it, whatever else could have
/// answered for the request.
#[tokio::test]
async fn a_bad_or_narrow_token_never_falls_back_to_a_wider_identity() {
    let world = World::signed_in().await;
    let pinned = world.token(ADMIN, Some("alpha"));
    let revoked = world.token(ADMIN, None);
    let id = revoked.split(':').nth(1).unwrap();
    assert!(enroll::revoke_in(&world.paths.root, id).unwrap());

    // The admin's own cookie rides along on both.
    let with_cookie = |bearer: &str, path: &str| {
        world
            .request(Method::GET, path, bearer)
            .header("Cookie", format!("ccteam_token={ADMIN_HEX}"))
            .send()
    };
    let response = with_cookie(&revoked, "/api/v1/projects").await.unwrap();
    assert_eq!(response.status(), 401);
    assert_eq!(
        response.json::<Value>().await.unwrap()["error"],
        "ACCESS_TOKEN_INVALID"
    );
    let response = with_cookie(&pinned, "/api/v1/projects/beta").await.unwrap();
    assert_eq!(response.status(), 404);

    // A server without auth waves everybody through as its operator — but not
    // a program that says it holds less.
    let open = World::start(AuthState::disabled()).await;
    let pinned = open.token(ADMIN, Some("alpha"));
    let (_, projects) = open.get("/api/v1/projects", &pinned).await;
    assert_eq!(slugs(&projects), ["alpha"]);
    assert_eq!(
        open.get("/api/v1/projects/ghost", &pinned).await.0,
        404,
        "open mode's permissive lookup is the operator's, not the token's"
    );
    assert_eq!(open.get("/api/v1/projects", &revoked).await.0, 401);
}

/// The unlabelled credential in every vendor's global config is readable by
/// every agent process; it buys the MCP handshake and nothing over REST.
#[tokio::test]
async fn the_machine_credential_stays_an_mcp_credential() {
    let world = World::signed_in().await;
    let machine = enroll::ensure_user_credential_in(&world.paths.root, ADMIN)
        .unwrap()
        .bearer();
    assert_eq!(world.initialize_mcp(&machine).await, 200);
    let (status, body) = world.get("/api/v1/projects", &machine).await;
    assert_eq!(status, 403);
    assert_eq!(body["error"], "MACHINE_CREDENTIAL_SCOPE");
}
