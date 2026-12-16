//! Project terminals (#251), end to end: a real server with auth ON, real
//! PTYs running an injected `/bin/sh` (never the host `$SHELL` or rc files),
//! and real `ccteam-term.v1` WebSocket clients.
//!
//! `HOME` and `CCTEAM_HOME` are pinned to a tempdir for the whole binary; every
//! test owns its own state root. Every wait is bounded.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use ccteam_core::config::{CcteamConfig, ProjectEntry, TerminalConfig};
use ccteam_core::tenants::TenantRegistry;
use ccteam_core::{CcteamPaths, ProjectState};
use ccteam_web::terminal::{ShellSpec, TerminalOptions};
use ccteam_web::{router_with_state, AppState, AuthState};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

const ADMIN: &str = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
const WAIT: Duration = Duration::from_secs(10);
const LEAK_PROBE: &str = "CCTEAM_TERMINAL_LEAK_PROBE";

/// One pinned home for the whole test binary (env is process-global).
static PINNED: LazyLock<TempDir> = LazyLock::new(|| {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(home.join(".ccteam")).unwrap();
    std::env::set_var("HOME", &home);
    std::env::set_var("CCTEAM_HOME", home.join(".ccteam"));
    std::env::set_var(LEAK_PROBE, "must-not-reach-the-shell");
    tmp
});

fn pinned_home() -> PathBuf {
    PINNED.path().join("home")
}

fn options() -> TerminalOptions {
    TerminalOptions {
        shell: ShellSpec::Program {
            program: "/bin/sh".into(),
            args: Vec::new(),
        },
        ring_bytes: 2 * 1024 * 1024,
        grace: Duration::from_secs(300),
        kill_grace: Duration::from_millis(200),
        create_wait: Duration::from_secs(5),
        sweep_interval: Duration::from_millis(200),
        keepalive: Duration::from_secs(30),
        peer_timeout: Duration::from_secs(75),
    }
}

struct Fixture {
    _tmp: TempDir,
    paths: CcteamPaths,
    catalog: Vec<ProjectEntry>,
    addr: SocketAddr,
    state: AppState,
    alice: String,
    alice_owner: String,
    bob: String,
}

impl Fixture {
    async fn new(opts: TerminalOptions, enabled: bool) -> Self {
        Self::with_auth(opts, enabled, true).await
    }

    async fn with_auth(opts: TerminalOptions, enabled: bool, auth: bool) -> Self {
        LazyLock::force(&PINNED);
        let tmp = TempDir::new().unwrap();
        let paths = CcteamPaths {
            root: tmp.path().join(".ccteam"),
            projects_root: tmp.path().join("projects"),
        };
        std::fs::create_dir_all(&paths.root).unwrap();
        let mut reg = TenantRegistry::default();
        let alice = reg.add("alice");
        let bob = reg.add("bob");
        reg.save(&paths.users_dir()).unwrap();
        let alice_owner = format!("user:{}", alice.id);
        let bob_owner = format!("user:{}", bob.id);

        let mut catalog = Vec::new();
        for (slug, owner, host) in [
            ("demo", "user:web-api", "local"),
            ("demo2", "user:web-api", "local"),
            ("alice-proj", alice_owner.as_str(), "local"),
            ("alice-proj2", alice_owner.as_str(), "local"),
            ("bob-proj", bob_owner.as_str(), "local"),
            ("remote-proj", "user:web-api", "sat1"),
        ] {
            catalog.push(project(&paths.projects_root, slug, owner, host));
        }
        let fixture = Self {
            paths: paths.clone(),
            catalog,
            addr: "127.0.0.1:0".parse().unwrap(),
            state: AppState::with_auth(
                paths,
                if auth {
                    AuthState::enabled(ADMIN.into())
                } else {
                    AuthState::disabled()
                },
            )
            .with_terminal_options(opts),
            _tmp: tmp,
            alice: alice.web_token,
            alice_owner,
            bob: bob.web_token,
        };
        fixture.write_config(enabled);
        let addr = serve(fixture.state.clone()).await;
        Self { addr, ..fixture }
    }

    /// The daemon restarting: every terminal of this server ends, and a new
    /// manager serves the same home on a new port.
    async fn restart(self) -> Self {
        self.state.terminals.shutdown().await;
        let state = AppState::with_auth(self.paths.clone(), AuthState::enabled(ADMIN.into()))
            .with_terminal_options(self.state.terminals.options().clone());
        let addr = serve(state.clone()).await;
        Self {
            addr,
            state,
            ..self
        }
    }

    fn write_config(&self, enabled: bool) {
        ccteam_core::config::save(
            &self.paths.root,
            &CcteamConfig {
                projects: self.catalog.clone(),
                terminal: TerminalConfig { enabled },
                ..Default::default()
            },
        )
        .unwrap();
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    async fn call(
        &self,
        method: &str,
        path: &str,
        token: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        let c = reqwest::Client::builder().no_proxy().build().unwrap();
        let mut req = c
            .request(method.parse().unwrap(), self.url(path))
            .header("Authorization", format!("Bearer ccteam:{token}"));
        if let Some(body) = body {
            req = req.json(&body);
        }
        let resp = req.send().await.unwrap();
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap();
        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    async fn create(&self, slug: &str, token: &str) -> String {
        let (status, body) = self
            .call(
                "POST",
                &format!("/api/v1/projects/{slug}/terminals"),
                token,
                None,
            )
            .await;
        assert_eq!(status, 201, "create in {slug}: {body}");
        body["tid"].as_str().unwrap().to_string()
    }

    async fn list(&self, token: &str) -> Vec<Value> {
        let (status, body) = self.call("GET", "/api/v1/terminals", token, None).await;
        assert_eq!(status, 200, "{body}");
        body["terminals"].as_array().unwrap().clone()
    }

    async fn open(&self, slug: &str, tid: &str, token: &str, since: Option<u64>) -> Term {
        Term::open(self.addr, slug, tid, token, since, &[])
            .await
            .unwrap_or_else(|status| panic!("ws {slug}/{tid} refused: {status}"))
    }
}

async fn serve(state: AppState) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = router_with_state(state);
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    addr
}

fn project(root: &Path, slug: &str, owner: &str, host: &str) -> ProjectEntry {
    let dir = root.join(slug);
    std::fs::create_dir_all(dir.join(".ccteam")).unwrap();
    let mut st = ProjectState::initial_for_team(slug.into(), "dev".into());
    st.owner = Some(owner.into());
    st.save(&CcteamPaths::project_state_in(&dir)).unwrap();
    ProjectEntry {
        slug: slug.into(),
        path: dir,
        host: host.into(),
        remote_slug: (host != "local").then(|| slug.to_string()),
        remote_path: None,
        team: "dev".into(),
        installed_at: chrono::Utc::now(),
    }
}

type Ws = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

/// A `ccteam-term.v1` client that keeps the rendered byte stream and its
/// stream position the way a page would: `reset{offset}` restarts both.
struct Term {
    ws: Ws,
    out: Vec<u8>,
    pos: u64,
    frames: Vec<Value>,
    seen: usize,
    closed: bool,
    /// Bumped on every `reset` (which clears `out`).
    resets: usize,
}

impl Term {
    async fn open(
        addr: SocketAddr,
        slug: &str,
        tid: &str,
        token: &str,
        since: Option<u64>,
        extra: &[(&str, &str)],
    ) -> Result<Term, u16> {
        let query = since.map(|s| format!("?since={s}")).unwrap_or_default();
        let mut req = format!("ws://{addr}/ws/{slug}/terminals/{tid}{query}")
            .into_client_request()
            .unwrap();
        let headers = req.headers_mut();
        headers.insert(
            "Authorization",
            HeaderValue::from_str(&format!("Bearer ccteam:{token}")).unwrap(),
        );
        headers.insert(
            "Sec-WebSocket-Protocol",
            HeaderValue::from_static("ccteam-term.v1"),
        );
        for (k, v) in extra {
            headers.insert(
                tokio_tungstenite::tungstenite::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                HeaderValue::from_str(v).unwrap(),
            );
        }
        match tokio_tungstenite::connect_async(req).await {
            Ok((ws, resp)) => {
                assert_eq!(
                    resp.headers()
                        .get("sec-websocket-protocol")
                        .and_then(|h| h.to_str().ok()),
                    Some("ccteam-term.v1")
                );
                Ok(Term {
                    ws,
                    out: Vec::new(),
                    pos: since.unwrap_or(0),
                    frames: Vec::new(),
                    seen: 0,
                    closed: false,
                    resets: 0,
                })
            }
            Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => Err(resp.status().as_u16()),
            Err(other) => panic!("ws error: {other:?}"),
        }
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.out).into_owned()
    }

    /// Read one message (bounded by the caller's deadline).
    async fn step(&mut self) {
        match self.ws.next().await {
            Some(Ok(Message::Binary(b))) => {
                self.pos += b.len() as u64;
                self.out.extend_from_slice(&b);
            }
            Some(Ok(Message::Text(t))) => {
                let v: Value = serde_json::from_str(t.as_str()).unwrap();
                if v["type"] == "reset" {
                    self.out.clear();
                    self.resets += 1;
                    self.pos = v["offset"].as_u64().unwrap();
                }
                self.frames.push(v);
            }
            Some(Ok(Message::Close(_))) | None | Some(Err(_)) => self.closed = true,
            Some(Ok(_)) => {}
        }
    }

    async fn until(&mut self, what: &str, mut done: impl FnMut(&Term) -> bool) {
        let deadline = tokio::time::Instant::now() + WAIT;
        while !done(self) {
            assert!(!self.closed, "socket closed while waiting for {what}");
            if tokio::time::timeout_at(deadline, self.step())
                .await
                .is_err()
            {
                let tail =
                    String::from_utf8_lossy(&self.out[self.out.len().saturating_sub(2000)..]);
                panic!(
                    "timed out waiting for {what}; frames={:?} output tail={tail:?}",
                    self.frames,
                );
            }
        }
    }

    /// Wait until `needle` appears in the output. Scans only new bytes, so a
    /// flood of output stays cheap to follow.
    async fn output(&mut self, needle: &str) {
        let needle = needle.as_bytes().to_vec();
        let mut scanned = (0usize, 0usize); // (resets seen, bytes already scanned)
        let what = format!("output {:?}", String::from_utf8_lossy(&needle));
        self.until(&what, |t| {
            let from = if scanned.0 == t.resets {
                scanned.1.saturating_sub(needle.len())
            } else {
                0
            };
            scanned = (t.resets, t.out.len());
            t.out[from.min(t.out.len())..]
                .windows(needle.len())
                .any(|w| w == needle.as_slice())
        })
        .await;
    }

    /// The next not-yet-consumed control frame of `kind`.
    async fn frame(&mut self, kind: &str) -> Value {
        let mut found = None;
        self.until(&format!("a {kind} frame"), |t| {
            found = t.frames[t.seen..]
                .iter()
                .position(|f| f["type"] == kind)
                .map(|i| t.seen + i);
            found.is_some()
        })
        .await;
        let i = found.unwrap();
        self.seen = i + 1;
        self.frames[i].clone()
    }

    async fn closed(&mut self) {
        self.until("the socket to close", |t| t.closed).await;
    }

    async fn send_raw(&mut self, bytes: &[u8]) {
        self.ws.send(Message::Binary(bytes.to_vec())).await.unwrap();
    }

    async fn type_line(&mut self, line: &str) {
        self.ws
            .send(Message::Binary(format!("{line}\n").into_bytes()))
            .await
            .unwrap();
    }

    async fn control(&mut self, frame: Value) {
        self.ws
            .send(Message::Text(frame.to_string()))
            .await
            .unwrap();
    }

    /// Ask the shell for its pid (`$$`) and return it.
    async fn shell_pid(&mut self) -> i32 {
        self.type_line("echo sh=$$=").await;
        self.pid_after("sh=").await
    }

    async fn pid_after(&mut self, tag: &str) -> i32 {
        let tag = tag.to_string();
        let mut pid = None;
        self.until(&format!("a {tag} pid"), |t| {
            pid = t.text().match_indices(&tag).find_map(|(i, _)| {
                let rest = &t.text()[i + tag.len()..];
                let end = rest.find('=')?;
                rest[..end].parse::<i32>().ok()
            });
            pid.is_some()
        })
        .await;
        pid.unwrap()
    }

    async fn close(mut self) {
        let _ = self.ws.close(None).await;
    }
}

/// Alive = exists and is not a zombie (Linux `/proc`).
fn alive(pid: i32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat
            .rsplit_once(") ")
            .is_some_and(|(_, rest)| !rest.starts_with('Z')),
        Err(_) => false,
    }
}

async fn wait_dead(pid: i32, what: &str) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while alive(pid) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "{what} (pid {pid}) still alive"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn wait_gone(f: &Fixture, tid: &str, token: &str) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while f.list(token).await.iter().any(|t| t["tid"] == tid) {
        assert!(tokio::time::Instant::now() < deadline, "{tid} still listed");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn create_echo_round_trip_and_rest_views() {
    let f = Fixture::new(options(), true).await;
    let (status, created) = f
        .call(
            "POST",
            "/api/v1/projects/demo/terminals",
            ADMIN,
            Some(json!({"cols": 90, "rows": 20})),
        )
        .await;
    assert_eq!(status, 201, "{created}");
    assert_eq!(created["project"], "demo");
    assert_eq!(created["status"], "running");
    assert_eq!(created["title"], Value::Null);
    assert_eq!(created["connected_clients"], 0);
    assert_eq!(
        (created["cols"].as_u64(), created["rows"].as_u64()),
        (Some(90), Some(20))
    );
    let tid = created["tid"].as_str().unwrap().to_string();
    assert!(tid.starts_with('t'), "{tid}");

    let mut t = f.open("demo", &tid, ADMIN, None).await;
    let hello = t.frame("hello").await;
    assert_eq!(
        hello,
        json!({"type": "hello", "offset": hello["offset"].as_u64().expect("offset")}),
        "the tid alone names the terminal; hello carries just the offset"
    );
    assert!(created["created_at"]
        .as_str()
        .is_some_and(|s| s.parse::<chrono::DateTime<chrono::Utc>>().is_ok()));
    assert_eq!(
        t.frame("size").await,
        json!({"type":"size","cols":90,"rows":20})
    );
    assert_eq!(
        t.frame("control").await,
        json!({"type":"control","you":true,"held":true}),
        "a lone page controls the terminal"
    );
    assert_eq!(
        t.frame("reset").await,
        json!({"type":"reset","truncated":false,"offset":0}),
        "a fresh page replays the ring from its start"
    );
    t.type_line("echo mark-$((6*7))").await;
    t.output("mark-42").await;
    // The shell runs in the project root.
    t.type_line("pwd").await;
    let root = f.paths.projects_root.join("demo").canonicalize().unwrap();
    t.output(root.to_str().unwrap()).await;

    let all = f.list(ADMIN).await;
    assert_eq!(all.len(), 1);
    assert_eq!(all[0]["tid"], tid.as_str());
    assert_eq!(all[0]["connected_clients"], 1);
    let (status, mine) = f
        .call("GET", "/api/v1/projects/demo/terminals", ADMIN, None)
        .await;
    assert_eq!(status, 200);
    assert_eq!(mine["terminals"].as_array().unwrap().len(), 1);
    let (status, mine) = f
        .call("GET", "/api/v1/projects/demo2/terminals", ADMIN, None)
        .await;
    assert_eq!(
        (status, mine["terminals"].as_array().unwrap().len()),
        (200, 0)
    );

    // Rename: stored and reported; null clears it; junk is refused.
    let path = format!("/api/v1/projects/demo/terminals/{tid}");
    let (status, renamed) = f
        .call("PATCH", &path, ADMIN, Some(json!({"title": "  build  "})))
        .await;
    assert_eq!((status, renamed["title"].clone()), (200, json!("build")));
    assert_eq!(f.list(ADMIN).await[0]["title"], "build");
    let (status, _) = f
        .call("PATCH", &path, ADMIN, Some(json!({"title": "a\u{7}b"})))
        .await;
    assert_eq!(status, 400);
    let (status, _) = f
        .call(
            "PATCH",
            &path,
            ADMIN,
            Some(json!({"title": "x".repeat(129)})),
        )
        .await;
    assert_eq!(status, 400);
    let (status, cleared) = f
        .call("PATCH", &path, ADMIN, Some(json!({"title": null})))
        .await;
    assert_eq!((status, cleared["title"].clone()), (200, Value::Null));
    t.close().await;
    f.state.terminals.shutdown().await;
}

#[tokio::test]
async fn socket_requires_the_subprotocol_and_a_same_origin_browser() {
    let f = Fixture::new(options(), true).await;
    let tid = f.create("demo", ADMIN).await;
    // No subprotocol offered → 400.
    let mut req = format!("ws://{}/ws/demo/terminals/{tid}", f.addr)
        .into_client_request()
        .unwrap();
    req.headers_mut().insert(
        "Authorization",
        HeaderValue::from_str(&format!("Bearer ccteam:{ADMIN}")).unwrap(),
    );
    match tokio_tungstenite::connect_async(req).await {
        Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => {
            assert_eq!(resp.status(), 400)
        }
        other => panic!("expected 400, got {other:?}"),
    }
    // A foreign page cannot open it (#252 guard, in front of every route).
    let foreign = Term::open(
        f.addr,
        "demo",
        &tid,
        ADMIN,
        None,
        &[("Origin", "http://evil.example")],
    )
    .await;
    assert_eq!(foreign.err(), Some(403));
    let same = format!("http://{}", f.addr);
    let t = Term::open(f.addr, "demo", &tid, ADMIN, None, &[("Origin", &same)])
        .await
        .expect("same-origin page connects");
    t.close().await;
    f.state.terminals.shutdown().await;
}

#[tokio::test]
async fn resize_reaches_the_pty() {
    let f = Fixture::new(options(), true).await;
    let tid = f.create("demo", ADMIN).await;
    let mut t = f.open("demo", &tid, ADMIN, None).await;
    assert_eq!(
        t.frame("size").await,
        json!({"type":"size","cols":80,"rows":24}),
        "the attach-time size"
    );
    assert_eq!(t.frame("control").await["you"], true);
    t.control(json!({"type":"resize","cols":100,"rows":30}))
        .await;
    assert_eq!(
        t.frame("size").await,
        json!({"type":"size","cols":100,"rows":30})
    );
    t.type_line("stty size; echo sz-$((1+1))").await;
    t.output("30 100").await;
    t.output("sz-2").await;
    let view = &f.list(ADMIN).await[0];
    assert_eq!(
        (view["cols"].as_u64(), view["rows"].as_u64()),
        (Some(100), Some(30))
    );
    t.close().await;
    f.state.terminals.shutdown().await;
}

#[tokio::test]
async fn shell_exit_is_reported_and_the_terminal_kept() {
    let f = Fixture::new(options(), true).await;
    let tid = f.create("demo", ADMIN).await;
    let mut t = f.open("demo", &tid, ADMIN, None).await;
    t.type_line("echo bye-$((3+4)); exit 7").await;
    t.output("bye-7").await;
    assert_eq!(
        t.frame("exit").await,
        json!({"type":"exit","code":7,"signal":null})
    );
    let view = &f.list(ADMIN).await[0];
    assert_eq!(view["status"], "exited");
    assert_eq!(view["exit_code"], 7);
    t.close().await;
    // A page that comes back still finds the output and the exit status.
    let mut again = f.open("demo", &tid, ADMIN, None).await;
    again.output("bye-7").await;
    assert_eq!(again.frame("exit").await["code"], 7);
    again.close().await;
    f.state.terminals.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn delete_ends_the_whole_session_at_once() {
    let f = Fixture::new(options(), true).await;
    let tid = f.create("demo", ADMIN).await;
    let mut t = f.open("demo", &tid, ADMIN, None).await;
    let shell = t.shell_pid().await;
    // A background job (its own process group under job control) and a
    // foreground child of the shell.
    t.type_line("sleep 300 & echo bg=$!=").await;
    let bg = t.pid_after("bg=").await;
    t.type_line("sh -c 'echo fg=$$=; exec sleep 301'").await;
    let fg = t.pid_after("fg=").await;
    assert!(alive(shell) && alive(bg) && alive(fg));

    let path = format!("/api/v1/projects/demo/terminals/{tid}");
    let (status, body) = f.call("DELETE", &path, ADMIN, None).await;
    assert_eq!((status, body), (200, json!({"removed": true})));
    assert_eq!(
        t.frame("closed").await,
        json!({"type":"closed","reason":"user_closed"})
    );
    t.closed().await;
    wait_dead(fg, "foreground child").await;
    wait_dead(bg, "background job").await;
    wait_dead(shell, "shell").await;
    assert!(f.list(ADMIN).await.is_empty());
    let (status, _) = f.call("DELETE", &path, ADMIN, None).await;
    assert_eq!(status, 404, "gone means gone");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn grace_expiry_ends_the_terminal_and_a_reattach_cancels_it() {
    let f = Fixture::new(
        TerminalOptions {
            grace: Duration::from_millis(1500),
            ..options()
        },
        true,
    )
    .await;
    let tid = f.create("demo", ADMIN).await;
    let mut t = f.open("demo", &tid, ADMIN, None).await;
    let shell = t.shell_pid().await;
    t.close().await;

    // Back before the grace runs out → the clock stops.
    tokio::time::sleep(Duration::from_millis(700)).await;
    let mut back = f.open("demo", &tid, ADMIN, None).await;
    back.frame("hello").await;
    tokio::time::sleep(Duration::from_millis(1800)).await;
    assert!(alive(shell), "an attached terminal never expires");
    assert_eq!(f.list(ADMIN).await[0]["status"], "running");

    // Gone for good → it ends after the grace.
    back.close().await;
    wait_gone(&f, &tid, ADMIN).await;
    wait_dead(shell, "shell after grace").await;

    // A terminal nobody ever attaches to expires too.
    let orphan = f.create("demo", ADMIN).await;
    wait_gone(&f, &orphan, ADMIN).await;
}

#[tokio::test]
async fn reconnect_with_since_replays_only_the_gap() {
    let f = Fixture::new(options(), true).await;
    let tid = f.create("demo", ADMIN).await;
    let mut a = f.open("demo", &tid, ADMIN, None).await;
    a.type_line("echo one-$((0+1))").await;
    a.output("one-1").await;
    a.type_line("echo sync-$((0+2))").await;
    a.output("sync-2").await;
    let since = a.pos;
    a.close().await;

    // Output produced while page A is away (typed from another page).
    let mut b = f.open("demo", &tid, ADMIN, None).await;
    b.type_line("echo two-$((1+1))").await;
    b.output("two-2").await;

    let mut a = f.open("demo", &tid, ADMIN, Some(since)).await;
    let hello = a.frame("hello").await;
    let end = hello["offset"].as_u64().unwrap();
    a.until("the replay", |t| t.pos >= end).await;
    assert!(
        !a.frames.iter().any(|f| f["type"] == "reset"),
        "an in-ring `since` needs no reset: {:?}",
        a.frames
    );
    let replay = a.text();
    assert!(replay.contains("two-2"), "{replay:?}");
    assert!(
        !replay.contains("one-1"),
        "only the gap is replayed: {replay:?}"
    );
    a.close().await;
    b.close().await;
    f.state.terminals.shutdown().await;
}

#[tokio::test]
async fn ring_overflow_resets_with_truncated() {
    let f = Fixture::new(
        TerminalOptions {
            ring_bytes: 4096,
            ..options()
        },
        true,
    )
    .await;
    let tid = f.create("demo", ADMIN).await;
    let mut t = f.open("demo", &tid, ADMIN, None).await;
    t.type_line(
        "i=0; while [ $i -lt 300 ]; do echo line-$i-xxxxxxxxxxxxxxxxxxxxxxxx; i=$((i+1)); done; echo done-$((2+3))",
    )
    .await;
    t.output("done-5").await;
    t.close().await;

    for since in [None, Some(0)] {
        let mut again = f.open("demo", &tid, ADMIN, since).await;
        let hello = again.frame("hello").await;
        let reset = again.frame("reset").await;
        assert_eq!(reset["truncated"], true, "{reset}");
        let start = reset["offset"].as_u64().unwrap();
        let end = hello["offset"].as_u64().unwrap();
        assert!(start > 0 && end - start <= 4096, "{start}..{end}");
        again.until("the replay", |t| t.pos >= end).await;
        assert!(again.text().contains("done-5"));
        assert!(
            !again.text().contains("line-0-"),
            "dropped output stays dropped"
        );
        again.close().await;
    }
    f.state.terminals.shutdown().await;
}

#[tokio::test]
async fn single_controller_and_takeover() {
    let f = Fixture::new(options(), true).await;
    let tid = f.create("demo", ADMIN).await;
    let mut a = f.open("demo", &tid, ADMIN, None).await;
    assert_eq!(a.frame("control").await["you"], true);
    let mut b = f.open("demo", &tid, ADMIN, None).await;
    assert_eq!(
        b.frame("control").await,
        json!({"type":"control","you":false,"held":true}),
        "a second page is read-only"
    );

    // Read-only input and resize are dropped.
    b.type_line("echo ro-$((1+1))").await;
    b.control(json!({"type":"resize","cols":50,"rows":10}))
        .await;
    a.type_line("echo a-$((3+3))").await;
    a.output("a-6").await;
    a.type_line("echo a2-$((3+4))").await;
    a.output("a2-7").await;
    assert!(!a.text().contains("ro-2"), "{:?}", a.text());
    let view = &f.list(ADMIN).await[0];
    assert_eq!(
        (view["cols"].as_u64(), view["connected_clients"].as_u64()),
        (Some(80), Some(2))
    );

    // Takeover flips control on both pages.
    b.control(json!({"type":"takeover"})).await;
    assert_eq!(b.frame("control").await["you"], true);
    assert_eq!(
        a.frame("control").await,
        json!({"type":"control","you":false,"held":true})
    );
    a.type_line("echo lost-$((2+2))").await;
    b.type_line("echo b-$((4+4))").await;
    b.output("b-8").await;
    a.output("b-8").await;
    b.type_line("echo b2-$((4+5))").await;
    b.output("b2-9").await;
    assert!(!b.text().contains("lost-4"), "{:?}", b.text());

    // The controller leaves → nobody holds control; the next page to type
    // takes it.
    b.close().await;
    assert_eq!(
        a.frame("control").await,
        json!({"type":"control","you":false,"held":false})
    );
    a.type_line("echo back-$((5+5))").await;
    assert_eq!(a.frame("control").await["you"], true);
    a.output("back-10").await;
    a.close().await;
    f.state.terminals.shutdown().await;
}

/// A page that cannot keep up with a flood of output (here: one that stops
/// reading altogether) must still be able to interrupt the program
/// producing it: Ctrl-C may not queue behind the output.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn ctrl_c_gets_through_while_output_is_backed_up() {
    let f = Fixture::new(
        TerminalOptions {
            ring_bytes: 64 * 1024,
            ..options()
        },
        true,
    )
    .await;
    let tid = f.create("demo", ADMIN).await;
    let mut t = f.open("demo", &tid, ADMIN, None).await;
    t.type_line("sh -c 'echo yes=$$=; read go; exec yes flood-line'")
        .await;
    let flood = t.pid_after("yes=").await;
    t.type_line("go").await;
    // Stop reading: the server's sends back up into the socket buffers.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(alive(flood), "the flood is running");
    t.send_raw(b"\x03").await;
    wait_dead(flood, "the flooding program after Ctrl-C").await;
    // Catch up: the shell is back.
    t.type_line("echo after-$((20+22))").await;
    t.output("after-42").await;
    t.close().await;
    f.state.terminals.shutdown().await;
}

#[tokio::test]
async fn caps_return_409_with_the_callers_terminals() {
    let f = Fixture::new(options(), true).await;
    for _ in 0..8 {
        f.create("demo", ADMIN).await;
    }
    // An exited terminal still counts.
    let first = f.list(ADMIN).await[0]["tid"].as_str().unwrap().to_string();
    let mut t = f.open("demo", &first, ADMIN, None).await;
    t.type_line("exit 0").await;
    t.frame("exit").await;
    t.close().await;
    let (status, body) = f
        .call("POST", "/api/v1/projects/demo/terminals", ADMIN, None)
        .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(
        (body["error"].clone(), body["scope"].clone()),
        (json!("TERMINAL_LIMIT"), json!("project"))
    );
    assert_eq!(body["limit"], 8);
    assert_eq!(body["terminals"].as_array().unwrap().len(), 8);

    for _ in 0..8 {
        f.create("demo2", ADMIN).await;
    }
    let (status, body) = f
        .call("POST", "/api/v1/projects/demo2/terminals", ADMIN, None)
        .await;
    assert_eq!((status, body["scope"].clone()), (409, json!("project")));
    // 16 for the admin; alice fills the daemon to 32.
    for slug in ["alice-proj", "alice-proj2"] {
        for _ in 0..8 {
            f.create(slug, &f.alice).await;
        }
    }
    let (status, body) = f
        .call("POST", "/api/v1/projects/bob-proj/terminals", &f.bob, None)
        .await;
    assert_eq!((status, body["scope"].clone()), (409, json!("global")));
    assert_eq!(
        body["terminals"],
        json!([]),
        "the 409 lists only the caller's own terminals"
    );
    f.state.terminals.shutdown().await;
}

#[tokio::test]
async fn caps_count_per_owner_across_projects() {
    // The owner cap is checked before the global one: with three projects an
    // identity hits 16 without any project reaching 8.
    let mut f = Fixture::new(options(), true).await;
    f.catalog.push(project(
        &f.paths.projects_root,
        "alice-proj3",
        &f.alice_owner.clone(),
        "local",
    ));
    f.write_config(true);
    for (slug, n) in [("alice-proj", 6), ("alice-proj2", 6), ("alice-proj3", 4)] {
        for _ in 0..n {
            f.create(slug, &f.alice).await;
        }
    }
    let (status, body) = f
        .call(
            "POST",
            "/api/v1/projects/alice-proj3/terminals",
            &f.alice,
            None,
        )
        .await;
    assert_eq!(
        (status, body["scope"].clone(), body["limit"].clone()),
        (409, json!("owner"), json!(16))
    );
    assert_eq!(body["terminals"].as_array().unwrap().len(), 16);
    f.state.terminals.shutdown().await;
}

#[tokio::test]
async fn identities_never_see_each_others_terminals() {
    let f = Fixture::new(options(), true).await;
    let admin_tid = f.create("demo", ADMIN).await;
    // A tenant in its own project: full use.
    let alice_tid = f.create("alice-proj", &f.alice).await;
    let mut t = f.open("alice-proj", &alice_tid, &f.alice, None).await;
    t.type_line("echo alice-$((2*2))").await;
    t.output("alice-4").await;
    t.close().await;

    let alice_list = f.list(&f.alice).await;
    assert_eq!(alice_list.len(), 1);
    assert_eq!(alice_list[0]["tid"], alice_tid.as_str());
    let admin_list = f.list(ADMIN).await;
    assert_eq!(admin_list.len(), 1, "admin does not see tenant terminals");
    assert_eq!(admin_list[0]["tid"], admin_tid.as_str());
    assert!(f.list(&f.bob).await.is_empty());

    // Every terminal endpoint answers 404 across identities.
    for (slug, tid, token) in [
        ("demo", &admin_tid, &f.alice),
        ("alice-proj", &alice_tid, &ADMIN.to_string()),
        ("alice-proj", &alice_tid, &f.bob),
    ] {
        let path = format!("/api/v1/projects/{slug}/terminals/{tid}");
        for method in ["DELETE", "PATCH"] {
            let (status, _) = f
                .call(method, &path, token, Some(json!({"title":"x"})))
                .await;
            assert_eq!(status, 404, "{method} {path}");
        }
        let (status, _) = f
            .call(
                "GET",
                &format!("/api/v1/projects/{slug}/terminals"),
                token,
                None,
            )
            .await;
        assert_eq!(status, 404);
        let refused = Term::open(f.addr, slug, tid, token, None, &[]).await;
        assert_eq!(refused.err(), Some(404), "ws {slug}/{tid}");
    }
    // A wrong-project address for your own terminal is 404 as well.
    let refused = Term::open(f.addr, "demo2", &admin_tid, ADMIN, None, &[]).await;
    assert_eq!(refused.err(), Some(404));
    assert_eq!(f.list(ADMIN).await.len(), 1, "nothing was deleted");
    f.state.terminals.shutdown().await;
}

#[tokio::test]
async fn remote_projects_are_501() {
    let f = Fixture::new(options(), true).await;
    for (method, path) in [
        ("POST", "/api/v1/projects/remote-proj/terminals"),
        ("GET", "/api/v1/projects/remote-proj/terminals"),
        ("DELETE", "/api/v1/projects/remote-proj/terminals/t1"),
    ] {
        let (status, body) = f.call(method, path, ADMIN, None).await;
        assert_eq!(status, 501, "{method} {path}: {body}");
        assert_eq!(body["error"], "TERMINAL_REMOTE_UNSUPPORTED");
    }
    let (status, _) = f
        .call("POST", "/api/v1/projects/nope/terminals", ADMIN, None)
        .await;
    assert_eq!(status, 404, "unknown project");
}

#[tokio::test]
async fn disabled_by_config_is_404_and_hot() {
    let f = Fixture::new(options(), false).await;
    let (status, body) = f
        .call("POST", "/api/v1/projects/demo/terminals", ADMIN, None)
        .await;
    assert_eq!(
        (status, body),
        (
            404,
            json!({"error":"TERMINAL_DISABLED","reason":"disabled"})
        )
    );
    let (status, _) = f.call("GET", "/api/v1/terminals", ADMIN, None).await;
    assert_eq!(status, 404);
    let (_, caps) = f.call("GET", "/api/v1/capabilities", ADMIN, None).await;
    assert_eq!(
        caps["terminal"],
        json!({"enabled": false, "reason": "disabled"})
    );

    // Turned on without a restart.
    f.write_config(true);
    let (_, caps) = f.call("GET", "/api/v1/capabilities", ADMIN, None).await;
    assert_eq!(caps["terminal"], json!({"enabled": true, "reason": null}));
    let tid = f.create("demo", ADMIN).await;
    let mut t = f.open("demo", &tid, ADMIN, None).await;
    t.frame("hello").await;

    // Turned off → open terminals end (`closed{disabled}`) and the API is 404.
    f.write_config(false);
    assert_eq!(
        t.frame("closed").await,
        json!({"type":"closed","reason":"disabled"})
    );
    let (status, _) = f.call("GET", "/api/v1/terminals", ADMIN, None).await;
    assert_eq!(status, 404);
    f.write_config(true);
    assert!(f.list(ADMIN).await.is_empty(), "disabling ended them");
}

#[tokio::test]
async fn an_auth_less_server_offers_no_terminals() {
    let f = Fixture::with_auth(options(), true, false).await;
    let c = reqwest::Client::builder().no_proxy().build().unwrap();
    let resp = c
        .post(f.url("/api/v1/projects/demo/terminals"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 404);
    assert_eq!(
        resp.json::<Value>().await.unwrap(),
        json!({"error":"TERMINAL_DISABLED","reason":"auth_required"})
    );
    let caps: Value = c
        .get(f.url("/api/v1/capabilities"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        caps["terminal"],
        json!({"enabled": false, "reason": "auth_required"})
    );
}

#[tokio::test]
async fn the_shell_environment_is_an_allowlist() {
    let f = Fixture::new(options(), true).await;
    let tid = f.create("demo", ADMIN).await;
    let mut t = f.open("demo", &tid, ADMIN, None).await;
    t.type_line("env | sort; echo env-$((9*9))").await;
    t.output("env-81").await;
    let out = t.text();
    assert!(!out.contains("CCTEAM_"), "no CCTEAM_* may leak: {out}");
    assert!(!out.contains("must-not-reach-the-shell"), "{out}");
    assert!(out.contains("TERM=xterm-256color"), "{out}");
    assert!(out.contains("COLORTERM=truecolor"), "{out}");
    assert!(out.contains("SHELL=/bin/sh"), "{out}");
    assert!(
        out.contains(&format!("HOME={}", pinned_home().display())),
        "{out}"
    );
    t.close().await;
    f.state.terminals.shutdown().await;
}

/// The shell starts with default dispositions and an empty mask even when the
/// daemon itself ignores signals: its foreground children see none ignored.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn signal_dispositions_start_at_default() {
    let f = Fixture::new(options(), true).await;
    // SAFETY: process-wide dispositions of this test binary; restored below.
    // Terminals created meanwhile by other tests are reset the same way.
    let previous = unsafe {
        [
            libc::signal(libc::SIGINT, libc::SIG_IGN),
            libc::signal(libc::SIGQUIT, libc::SIG_IGN),
        ]
    };
    let tid = f.create("demo", ADMIN).await;
    unsafe {
        libc::signal(libc::SIGINT, previous[0]);
        libc::signal(libc::SIGQUIT, previous[1]);
    }
    let mut t = f.open("demo", &tid, ADMIN, None).await;
    t.type_line("grep -E '^Sig(Ign|Blk)' /proc/self/status; echo sig-$((1+1))")
        .await;
    t.output("sig-2").await;
    let out = t.text();
    let field = |name: &str| {
        let line = out
            .lines()
            .find(|l| l.starts_with(name))
            .unwrap_or_else(|| panic!("{name} in {out:?}"));
        u64::from_str_radix(line[name.len()..].trim(), 16).unwrap()
    };
    let ignored = field("SigIgn:");
    for signo in [
        libc::SIGHUP,
        libc::SIGINT,
        libc::SIGQUIT,
        libc::SIGPIPE,
        libc::SIGALRM,
        libc::SIGTERM,
        libc::SIGCHLD,
    ] {
        assert_eq!(
            ignored & (1 << (signo - 1)),
            0,
            "signal {signo} must not be ignored (SigIgn {ignored:#x})"
        );
    }
    assert_eq!(field("SigBlk:"), 0, "empty signal mask");
    t.close().await;
    f.state.terminals.shutdown().await;
}

/// Deregistering a project over REST ends its terminals at once — through
/// the handler's hook, not the periodic sweep (switched off here).
#[tokio::test]
async fn rest_project_removal_ends_its_terminals_at_once() {
    let f = Fixture::new(
        TerminalOptions {
            sweep_interval: Duration::from_secs(3600),
            ..options()
        },
        true,
    )
    .await;
    let tid = f.create("demo", ADMIN).await;
    let mut t = f.open("demo", &tid, ADMIN, None).await;
    t.frame("hello").await;
    let (status, _) = f.call("DELETE", "/api/v1/projects/demo", ADMIN, None).await;
    assert_eq!(status, 200);
    assert_eq!(
        t.frame("closed").await,
        json!({"type":"closed","reason":"project_removed"})
    );
    assert!(f.list(ADMIN).await.is_empty());
}

/// Removals that never pass through this process are caught by the sweep:
/// a catalog entry edited out (a CLI `project rm`), and a project that was
/// never in the catalog whose `.ccteam/state.json` is gone.
#[tokio::test]
async fn out_of_band_project_removal_ends_its_terminals() {
    let mut f = Fixture::new(options(), true).await;
    let tid = f.create("demo2", ADMIN).await;
    let mut t = f.open("demo2", &tid, ADMIN, None).await;
    t.frame("hello").await;
    f.catalog.retain(|p| p.slug != "demo2");
    f.write_config(true);
    assert_eq!(
        t.frame("closed").await,
        json!({"type":"closed","reason":"project_removed"})
    );

    // Outside the catalog (resolved under `projects_root`).
    let loose = project(&f.paths.projects_root, "loose", "user:web-api", "local");
    let tid = f.create("loose", ADMIN).await;
    let mut t = f.open("loose", &tid, ADMIN, None).await;
    t.frame("hello").await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(
        !t.frames.iter().any(|f| f["type"] == "closed"),
        "an uncatalogued project is not 'removed' just for being uncatalogued"
    );
    std::fs::remove_file(CcteamPaths::project_state_in(&loose.path)).unwrap();
    assert_eq!(
        t.frame("closed").await,
        json!({"type":"closed","reason":"project_removed"})
    );
    assert!(f.list(ADMIN).await.is_empty());
}

/// A project's files being briefly unreadable is not the project going away:
/// `ProjectState::save` renames `state.json` aside, a flaky mount answers
/// EIO / EACCES, `git clean -fdX` drops the gitignored `.ccteam/`. A catalog
/// project ends its terminals only through the catalog; an uncatalogued one
/// only on a definite `NotFound`, twice in a row.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn transient_project_file_trouble_does_not_end_terminals() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new(options(), true).await;
    // Catalog project: state.json gone for several sweeps (200 ms each).
    let state = CcteamPaths::project_state_in(&f.paths.projects_root.join("demo"));
    let tid = f.create("demo", ADMIN).await;
    let mut t = f.open("demo", &tid, ADMIN, None).await;
    t.frame("hello").await;
    std::fs::rename(&state, state.with_extension("json.bak")).unwrap();
    tokio::time::sleep(Duration::from_millis(1000)).await;
    std::fs::rename(state.with_extension("json.bak"), &state).unwrap();

    // Uncatalogued project: unreadable (EACCES, not NotFound) for a while.
    let loose = project(&f.paths.projects_root, "loose", "user:web-api", "local");
    let tid2 = f.create("loose", ADMIN).await;
    let mut t2 = f.open("loose", &tid2, ADMIN, None).await;
    t2.frame("hello").await;
    /// Restores the directory's mode even if the test fails (a 000 dir
    /// would make the tempdir undeletable).
    struct Unreadable(PathBuf);
    impl Drop for Unreadable {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }
    let dot = loose.path.join(".ccteam");
    std::fs::set_permissions(&dot, std::fs::Permissions::from_mode(0o000)).unwrap();
    let unreadable = Unreadable(dot);
    tokio::time::sleep(Duration::from_millis(1000)).await;
    drop(unreadable);

    for (term, label) in [
        (&mut t, "catalog project"),
        (&mut t2, "uncatalogued project"),
    ] {
        term.type_line("echo alive-$((2+3))").await;
        term.output("alive-5").await;
        assert!(
            !term.frames.iter().any(|f| f["type"] == "closed"),
            "{label}: {:?}",
            term.frames
        );
    }
    assert_eq!(f.list(ADMIN).await.len(), 2);

    // A real removal of the uncatalogued project still ends it.
    std::fs::remove_file(CcteamPaths::project_state_in(&loose.path)).unwrap();
    assert_eq!(
        t2.frame("closed").await,
        json!({"type":"closed","reason":"project_removed"})
    );
    t.close().await;
    f.state.terminals.shutdown().await;
}

/// A typo in `config.yaml` must not end anyone's shell: the manager keeps
/// the last config that parsed; only an explicit `enabled: false` closes.
#[tokio::test]
async fn an_unparseable_config_keeps_the_last_good_one() {
    let f = Fixture::new(options(), true).await;
    let tid = f.create("demo", ADMIN).await;
    let mut t = f.open("demo", &tid, ADMIN, None).await;
    t.frame("hello").await;
    std::fs::write(
        ccteam_core::config::config_path(&f.paths.root),
        "terminal: [this is: not yaml\n",
    )
    .unwrap();
    // Several sweeps (every 200 ms) and API calls go by.
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let (_, caps) = f.call("GET", "/api/v1/capabilities", ADMIN, None).await;
    assert_eq!(caps["terminal"]["enabled"], true, "{caps}");
    assert_eq!(f.list(ADMIN).await.len(), 1);
    t.type_line("echo still-$((1+1))").await;
    t.output("still-2").await;
    assert!(
        !t.frames.iter().any(|f| f["type"] == "closed"),
        "{:?}",
        t.frames
    );

    f.write_config(false);
    assert_eq!(
        t.frame("closed").await,
        json!({"type":"closed","reason":"disabled"})
    );
}

/// A page that stops draining its socket (a laptop asleep mid-build) is
/// dropped within the peer timeout even while sends are backed up: it gives
/// up its place and control, and the terminal can enter its grace period.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_peer_that_stops_draining_is_dropped() {
    let f = Fixture::new(
        TerminalOptions {
            ring_bytes: 64 * 1024,
            keepalive: Duration::from_millis(200),
            peer_timeout: Duration::from_secs(1),
            ..options()
        },
        true,
    )
    .await;
    let tid = f.create("demo", ADMIN).await;
    let mut t = f.open("demo", &tid, ADMIN, None).await;
    t.type_line("sh -c 'echo yes=$$=; read go; exec yes flood-line'")
        .await;
    let flood = t.pid_after("yes=").await;
    t.type_line("go").await;
    // From here on `t` never reads again (and so never answers a ping).
    let deadline = tokio::time::Instant::now() + WAIT;
    while f.list(ADMIN).await[0]["connected_clients"] != 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the stalled socket is still attached"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // Its control went with it: a new page is in control at once.
    let mut b = f.open("demo", &tid, ADMIN, None).await;
    assert_eq!(
        b.frame("control").await,
        json!({"type":"control","you":true,"held":true})
    );
    b.send_raw(b"\x03").await;
    wait_dead(flood, "the flood after Ctrl-C").await;
    drop(t);
    b.close().await;
    f.state.terminals.shutdown().await;
}

/// Ending a terminal ends its reader thread even when a process that left
/// the session (`setsid`) keeps the PTY open, so EOF never comes.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn ending_a_terminal_stops_its_reader_even_if_the_pty_stays_open() {
    let f = Fixture::new(options(), true).await;
    let tid = f.create("demo", ADMIN).await;
    let mut t = f.open("demo", &tid, ADMIN, None).await;
    let shell = t.shell_pid().await;
    t.type_line("setsid sh -c 'echo esc=$$=; exec sleep 302' &")
        .await;
    let escapee = t.pid_after("esc=").await;
    let reader = format!("pty-o-{shell}");
    assert!(thread_named(&reader), "the reader thread is running");

    let (status, _) = f
        .call(
            "DELETE",
            &format!("/api/v1/projects/demo/terminals/{tid}"),
            ADMIN,
            None,
        )
        .await;
    assert_eq!(status, 200);
    wait_dead(shell, "shell").await;
    assert!(alive(escapee), "the escapee is outside the session");
    let deadline = tokio::time::Instant::now() + WAIT;
    while thread_named(&reader) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "{reader} is still blocked on a PTY that never closes"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // SAFETY: ends the test's own escapee process.
    unsafe { libc::kill(escapee, libc::SIGKILL) };
}

/// Whether a thread of this process carries `name` (`/proc/self/task`).
#[cfg(target_os = "linux")]
fn thread_named(name: &str) -> bool {
    std::fs::read_dir("/proc/self/task")
        .unwrap()
        .flatten()
        .any(|task| {
            std::fs::read_to_string(task.path().join("comm"))
                .is_ok_and(|comm| comm.trim_end() == name)
        })
}

#[tokio::test]
async fn token_rotation_closes_sockets_but_keeps_the_terminal() {
    let f = Fixture::new(options(), true).await;
    let tid = f.create("alice-proj", &f.alice).await;
    let mut t = f.open("alice-proj", &tid, &f.alice, None).await;
    t.type_line("echo before-$((1+2))").await;
    t.output("before-3").await;
    let (status, body) = f
        .call("POST", "/api/v1/me/reset-token", &f.alice, None)
        .await;
    assert_eq!(status, 200, "{body}");
    let fresh = body["wire_token"]
        .as_str()
        .unwrap()
        .strip_prefix("ccteam:")
        .unwrap()
        .to_string();
    assert_eq!(
        t.frame("closed").await,
        json!({"type":"closed","reason":"auth_revoked"})
    );
    t.closed().await;
    let refused = Term::open(f.addr, "alice-proj", &tid, &f.alice, None, &[]).await;
    assert_eq!(refused.err(), Some(401), "the old token is dead");
    // Same identity, new credential: the terminal is still there.
    let mut again = f.open("alice-proj", &tid, &fresh, None).await;
    again.output("before-3").await;
    again.close().await;
    f.state.terminals.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn daemon_shutdown_ends_every_terminal() {
    let f = Fixture::new(options(), true).await;
    let tid = f.create("demo", ADMIN).await;
    let mut t = f.open("demo", &tid, ADMIN, None).await;
    let shell = t.shell_pid().await;
    f.state.terminals.shutdown().await;
    assert_eq!(
        t.frame("closed").await,
        json!({"type":"closed","reason":"daemon_shutdown"})
    );
    wait_dead(shell, "shell after shutdown").await;
    // A daemon on its way down opens nothing new.
    let (status, body) = f
        .call("POST", "/api/v1/projects/demo/terminals", ADMIN, None)
        .await;
    assert_eq!(
        (status, body["error"].as_str()),
        (503, Some("TERMINAL_SHUTTING_DOWN")),
        "{body}"
    );
}

/// R1 — a machine credential (a satellite join token, a satellite agent
/// token) authenticates only its own machine route. Anywhere else — projects,
/// terminals, the terminal socket — it is refused at the auth boundary with
/// `403 MACHINE_CREDENTIAL_SCOPE` instead of passing as a non-admin web user
/// that could create a project at any path and open a shell in it.
#[tokio::test]
async fn machine_credentials_reach_only_their_own_routes() {
    use ccteam_core::host_registry::{join_tokens_path_in, JoinTokenStore};
    // The unfixed server ran project creation for a machine token: keep it
    // away from any real tool-surface config even then.
    ccteam_core::tool_surface::disable_tool_surface_bootstrap_for_tests();
    let f = Fixture::new(options(), true).await;
    let mut store = JoinTokenStore::default();
    let join = store.mint(None, Some(5)).token.clone();
    store.save(&join_tokens_path_in(&f.paths.root)).unwrap();
    let join_body = |host: &str| {
        json!({"token": join, "host_id": host, "hostname": host, "os": "linux",
               "arch": "x86_64", "ccteam_version": "0", "agents": []})
    };

    // The join token on its own route: the satellite joins.
    let (status, joined) = f
        .call("POST", "/api/v1/hosts/join", &join, Some(join_body("lab")))
        .await;
    assert_eq!(status, 201, "{joined}");
    let agent = joined["agent_token"].as_str().unwrap().to_string();

    // The agent token on its own routes: the control channel upgrades, and
    // the exec dial-back reaches its handler (an unknown nonce is the
    // handler's 404, not a scope refusal).
    let channel = |token: &str, path: &str, proto: &'static str| {
        let mut req = format!("ws://{}{path}", f.addr)
            .into_client_request()
            .unwrap();
        req.headers_mut().insert(
            "Authorization",
            HeaderValue::from_str(&format!("Bearer ccteam:{token}")).unwrap(),
        );
        req.headers_mut()
            .insert("Sec-WebSocket-Protocol", HeaderValue::from_static(proto));
        tokio_tungstenite::connect_async(req)
    };
    let ws_status = |r: Result<_, tokio_tungstenite::tungstenite::Error>| match r {
        Ok(_) => 101,
        Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => resp.status().as_u16(),
        Err(other) => panic!("ws error: {other:?}"),
    };
    let (ws, _) = channel(&agent, "/api/v1/hosts/channel", "ccteam-host.v1")
        .await
        .expect("the agent token opens its control channel");
    drop(ws);
    assert_eq!(
        ws_status(channel(&agent, "/api/v1/hosts/exec/deadbeef", "ccteam-exec.v1").await),
        404
    );

    // An admin terminal to aim the socket and DELETE at.
    let tid = f.create("demo", ADMIN).await;
    let evil = f.paths.projects_root.join("evil");
    let scoped = |status: u16, body: &Value| {
        status == 403 && body["error"].as_str() == Some("MACHINE_CREDENTIAL_SCOPE")
    };
    for (kind, token) in [("join", &join), ("agent", &agent)] {
        let requests: Vec<(&str, String, Option<Value>)> = vec![
            ("GET", "/api/v1/projects".into(), None),
            (
                "POST",
                "/api/v1/projects".into(),
                Some(json!({"path": evil, "slug": "evil"})),
            ),
            ("GET", "/api/v1/terminals".into(), None),
            ("GET", "/api/v1/projects/demo/terminals".into(), None),
            ("POST", "/api/v1/projects/demo/terminals".into(), None),
            (
                "DELETE",
                format!("/api/v1/projects/demo/terminals/{tid}"),
                None,
            ),
            ("GET", "/api/v1/auth/token".into(), None),
        ];
        for (method, path, body) in requests {
            let (status, body) = f.call(method, &path, token, body).await;
            assert!(
                scoped(status, &body),
                "{kind} token on {method} {path}: {status} {body}"
            );
        }
        let refused = Term::open(f.addr, "demo", &tid, token, None, &[]).await;
        assert_eq!(
            refused.err(),
            Some(403),
            "{kind} token on the terminal socket"
        );
    }
    // Each machine credential only reaches ITS route, not the other's.
    let (status, body) = f
        .call(
            "POST",
            "/api/v1/hosts/join",
            &agent,
            Some(join_body("lab2")),
        )
        .await;
    assert!(
        scoped(status, &body),
        "agent token joining: {status} {body}"
    );
    assert_eq!(
        ws_status(channel(&join, "/api/v1/hosts/channel", "ccteam-host.v1").await),
        403,
        "a join token is not a satellite"
    );
    assert!(!evil.exists(), "no project was created");
    assert_eq!(f.list(ADMIN).await.len(), 1, "the admin's shell still runs");

    // Web users behave as before.
    for token in [ADMIN, f.alice.as_str()] {
        let (status, body) = f.call("GET", "/api/v1/projects", token, None).await;
        assert_eq!(status, 200, "{body}");
    }
    let mine = f.create("alice-proj", &f.alice).await;
    let mut t = f.open("alice-proj", &mine, &f.alice, None).await;
    t.frame("hello").await;
    t.close().await;
    f.state.terminals.shutdown().await;
}

/// R4 — terminal ids are never reused, not even across a daemon restart: a
/// stale page that still holds a tid from the previous run reaches nothing,
/// so its DELETE / PATCH / socket can never land on a new shell.
#[tokio::test]
async fn terminal_ids_are_not_reused_after_a_restart() {
    let shape = |tid: &str| {
        tid.len() == 17
            && tid.starts_with('t')
            && tid[1..]
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    };
    let f = Fixture::new(options(), true).await;
    let before = [f.create("demo", ADMIN).await, f.create("demo", ADMIN).await];
    let f = f.restart().await;
    let after = [f.create("demo", ADMIN).await, f.create("demo", ADMIN).await];
    for tid in before.iter().chain(&after) {
        assert!(shape(tid), "`t` + 16 lowercase hex digits: {tid}");
    }
    for old in &before {
        assert!(
            !after.contains(old),
            "{old} was minted again after the restart"
        );
    }
    assert_ne!(after[0], after[1]);
    let listed: Vec<Value> = f
        .list(ADMIN)
        .await
        .iter()
        .map(|t| t["tid"].clone())
        .collect();
    assert_eq!(
        listed,
        vec![json!(after[0]), json!(after[1])],
        "oldest first"
    );

    // A page from before the restart: every way it addresses its tid is a 404.
    let stale = format!("/api/v1/projects/demo/terminals/{}", before[0]);
    let (status, body) = f.call("DELETE", &stale, ADMIN, None).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (404, Some("TERMINAL_NOT_FOUND")),
        "{body}"
    );
    let (status, _) = f
        .call("PATCH", &stale, ADMIN, Some(json!({"title": "x"})))
        .await;
    assert_eq!(status, 404);
    let refused = Term::open(f.addr, "demo", &before[0], ADMIN, None, &[]).await;
    assert_eq!(refused.err(), Some(404));
    // Garbage ids are refused the same way.
    for junk in ["t1", "t0", "tzzzzzzzzzzzzzzzz", "T0123456789abcdef", "x"] {
        let (status, _) = f
            .call(
                "DELETE",
                &format!("/api/v1/projects/demo/terminals/{junk}"),
                ADMIN,
                None,
            )
            .await;
        assert_eq!(status, 404, "{junk}");
    }
    assert_eq!(f.list(ADMIN).await.len(), 2, "the new shells are untouched");
    f.state.terminals.shutdown().await;
}
