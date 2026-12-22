//! Issue #264 — `GET` / `PUT /api/v1/projects/{slug}/cross-project`.
//!
//! Tempdir-injected `CcteamPaths`, token auth on, admin and tenant identities.

use std::net::SocketAddr;

use ccteam_core::cross_project::{peer_access, PeerAccess};
use ccteam_core::tenants::TenantRegistry;
use ccteam_core::{CcteamPaths, ProjectState};
use ccteam_web::{router_with_state, AppState, AuthState};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;

const ADMIN_HEX: &str = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";

struct Fixture {
    _tmp: TempDir,
    paths: CcteamPaths,
    addr: SocketAddr,
    admin: String,
    alice: String,
}

/// `a`, `b` (web console) and `im` are the operator's; `al1`, `al2` are Alice's.
async fn fixture() -> Fixture {
    std::env::set_var("NO_PROXY", "127.0.0.1,localhost,::1");
    std::env::set_var("no_proxy", "127.0.0.1,localhost,::1");
    let tmp = TempDir::new().unwrap();
    let paths = CcteamPaths {
        root: tmp.path().join(".ccteam"),
        projects_root: tmp.path().join("projects"),
    };
    std::fs::create_dir_all(&paths.root).unwrap();
    let mut registry = TenantRegistry::default();
    let alice = registry.add("alice");
    registry.save(&paths.users_dir()).unwrap();
    let alice_owner = format!("user:{}", alice.id);
    for (slug, owner) in [
        ("a", "user:web-api"),
        ("b", "user:web-api"),
        ("im", "telegram:42"),
        ("al1", alice_owner.as_str()),
        ("al2", alice_owner.as_str()),
    ] {
        let dir = paths.projects_root.join(slug);
        let mut state = ProjectState::initial(slug.into());
        state.owner = Some(owner.into());
        state.save(&CcteamPaths::project_state_in(&dir)).unwrap();
        ccteam_core::config::upsert_project(
            &paths.root,
            ccteam_core::ProjectEntry {
                slug: slug.into(),
                path: dir,
                host: ccteam_core::LOCAL_HOST.into(),
                remote_slug: None,
                remote_path: None,
                team: "dev".into(),
                installed_at: chrono::Utc::now(),
            },
        )
        .unwrap();
    }
    let state = AppState::with_auth(paths.clone(), AuthState::enabled(ADMIN_HEX.into()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router_with_state(state))
            .await
            .unwrap();
    });
    Fixture {
        _tmp: tmp,
        paths,
        addr,
        admin: format!("Bearer ccteam:{ADMIN_HEX}"),
        alice: format!("Bearer ccteam:{}", alice.web_token),
    }
}

impl Fixture {
    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        auth: Option<&str>,
        body: Option<Value>,
    ) -> (u16, Value) {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let mut request = client.request(
            method,
            format!("http://{}/api/v1/projects/{path}", self.addr),
        );
        if let Some(auth) = auth {
            request = request.header("Authorization", auth);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        let status = response.status().as_u16();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    async fn get(&self, slug: &str, auth: &str) -> (u16, Value) {
        let path = format!("{slug}/cross-project");
        self.send(reqwest::Method::GET, &path, Some(auth), None)
            .await
    }

    async fn put(&self, slug: &str, auth: &str, body: Value) -> (u16, Value) {
        let path = format!("{slug}/cross-project");
        self.send(reqwest::Method::PUT, &path, Some(auth), Some(body))
            .await
    }
}

#[tokio::test]
async fn each_owner_manages_access_between_their_own_projects() {
    let fx = fixture().await;
    assert_eq!(
        fx.get("a", &fx.admin).await,
        (
            200,
            json!({"read": true, "send_from": [], "projects": ["b", "im"]})
        ),
        "the default, before anybody saved anything"
    );
    assert_eq!(
        fx.put("a", &fx.admin, json!({"read": false, "send_from": ["im"]}))
            .await,
        (
            200,
            json!({"read": false, "send_from": ["im"], "projects": ["b", "im"]})
        )
    );
    // What the session tools consult is what was saved.
    assert_eq!(
        peer_access(&fx.paths, "im", "a"),
        Some(PeerAccess {
            read: true,
            send: true
        })
    );
    assert_eq!(
        peer_access(&fx.paths, "b", "a"),
        Some(PeerAccess {
            read: false,
            send: false
        })
    );

    // A tenant has the same page for their own projects, and only those.
    let (status, doc) = fx
        .put(
            "al1",
            &fx.alice,
            json!({"read": true, "send_from": ["al2"]}),
        )
        .await;
    assert_eq!((status, &doc["projects"]), (200, &json!(["al2"])));
}

#[tokio::test]
async fn nobody_reaches_or_names_another_owners_project() {
    let fx = fixture().await;
    let body = json!({"read": true, "send_from": []});
    for (slug, auth) in [("a", &fx.alice), ("al1", &fx.admin), ("never", &fx.admin)] {
        assert_eq!(fx.get(slug, auth).await.0, 404, "{slug}");
        assert_eq!(fx.put(slug, auth, body.clone()).await.0, 404, "{slug}");
    }
    let anonymous = fx
        .send(reqwest::Method::PUT, "a/cross-project", None, Some(body))
        .await;
    assert_eq!(anonymous.0, 401);

    // A foreign project, a missing one and the project itself: one answer.
    for name in ["al1", "never", "a"] {
        let (status, doc) = fx
            .put(
                "a",
                &fx.admin,
                json!({"read": true, "send_from": ["b", name]}),
            )
            .await;
        assert_eq!(status, 400, "{name}");
        assert_eq!(
            doc["error"],
            json!(format!("not one of your other projects: {name}"))
        );
    }
    assert_eq!(fx.get("a", &fx.admin).await.1["send_from"], json!([]));
}

#[tokio::test]
async fn deleting_a_project_withdraws_what_others_allowed_it() {
    let fx = fixture().await;
    fx.put(
        "a",
        &fx.admin,
        json!({"read": true, "send_from": ["b", "im"]}),
    )
    .await;
    let deleted = fx
        .send(reqwest::Method::DELETE, "b", Some(&fx.admin), None)
        .await;
    assert_eq!(deleted.0, 200);
    let state = ProjectState::load(&fx.paths.project_state("a")).unwrap();
    assert_eq!(
        state
            .cross_project
            .send_from
            .into_iter()
            .collect::<Vec<_>>(),
        ["im"]
    );
}
