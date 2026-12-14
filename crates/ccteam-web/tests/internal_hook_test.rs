//! `POST /internal/hook/{kind}[/{action}]` integration tests — the door
//! `ccteam flow run` submits its ledger envelope through (the `flow-run`
//! kind itself is covered end to end in `flow_runs_test.rs`):
//!
//! 1. unknown kind → 500 + `{ok:false,error:...}`.
//! 2. bearer auth gates the route: a non-loopback auth-on AppState
//!    returns 401 without the header and reaches the dispatcher with it.

use std::net::SocketAddr;

use ccteam_core::CcteamPaths;
use ccteam_web::{router_with_state, AppState};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;

fn fake_paths(root: &std::path::Path) -> CcteamPaths {
    CcteamPaths {
        root: root.join(".ccteam"),
        projects_root: root.join("projects"),
    }
}

async fn spawn(state: AppState) -> SocketAddr {
    std::env::set_var("NO_PROXY", "127.0.0.1,localhost,::1");
    std::env::set_var("no_proxy", "127.0.0.1,localhost,::1");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = router_with_state(state);
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    tokio::task::yield_now().await;
    addr
}

#[tokio::test]
async fn post_unknown_kind_returns_500_with_error_body() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let state = AppState::new(paths);
    let addr = spawn(state).await;

    let resp = reqwest::Client::new()
        .post(format!("http://{addr}/internal/hook/bogus"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 500);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["ok"], false);
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("unknown hook kind"),
        "expected unknown-kind error, got: {body}"
    );
}

#[tokio::test]
async fn auth_on_rejects_without_bearer_then_accepts_with_it() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let token = "deadbeefdeadbeefdeadbeefdeadbeef";
    let state = AppState::with_auth(paths, ccteam_web::auth::AuthState::enabled(token.into()));
    let addr = spawn(state).await;

    // Missing header ⇒ 401 (auth_layer gates the whole stateful
    // router; `/internal/hook/*` is wrapped along with everything else).
    let resp = reqwest::Client::new()
        .post(format!("http://{addr}/internal/hook/bogus"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);

    // With the matching bearer ⇒ the request reaches the dispatcher, which
    // refuses the unknown kind itself.
    let resp = reqwest::Client::new()
        .post(format!("http://{addr}/internal/hook/bogus"))
        .header("authorization", format!("Bearer ccteam:{token}"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 500);
}
