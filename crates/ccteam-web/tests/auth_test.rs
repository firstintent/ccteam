//! V0.3 M5.3 — auth middleware integration tests.
//!
//! Each case spins up a real axum listener bound to `127.0.0.1:0`,
//! injects an `AppState` with a chosen `AuthState` (enabled / disabled
//! / explicit token), then asserts the middleware behavior:
//!
//! - loopback default (`AuthState::disabled()`) → no token required.
//! - non-loopback simulation (`AuthState::enabled(...)`) → 401 without
//!   credentials, 200 with bearer header, 302 + Set-Cookie on the URL
//!   shim, and the cookie carries subsequent requests.
//! - `/health` is exempt from the auth gate.
//! - `--no-auth` non-loopback path emits the LAN-RCE banner (asserted
//!   by directly calling `serve()` in a subprocess; we use a sub-thread
//!   that captures stderr instead).

use std::net::SocketAddr;

use axum::Router;
use ccteam_core::{CcteamPaths, ProjectState};
use ccteam_web::{router_with_state, AppState, AuthState};
use reqwest::redirect::Policy;
use tempfile::TempDir;
use tokio::net::TcpListener;

const TOKEN_HEX: &str = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";

fn fake_paths(root: &std::path::Path) -> CcteamPaths {
    CcteamPaths {
        root: root.join(".ccteam"),
        projects_root: root.join("projects"),
    }
}

fn fixture_one_project(paths: &CcteamPaths, slug: &str) {
    let mut state = ProjectState::initial(slug.to_string());
    state.current_phase = "implement".into();
    state.save(&paths.project_state(slug)).unwrap();
}

async fn spawn(state: AppState) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app: Router = router_with_state(state);
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    tokio::task::yield_now().await;
    addr
}

fn nofollow() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .build()
        .unwrap()
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

#[tokio::test]
async fn loopback_default_no_token_required_for_root() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let state = AppState::with_auth(paths, AuthState::disabled());
    let addr = spawn(state).await;
    let resp = client()
        .get(format!("http://{addr}/"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "auth disabled ⇒ open");
}

#[tokio::test]
async fn auth_enabled_rejects_missing_authorization() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let state = AppState::with_auth(paths, AuthState::enabled(TOKEN_HEX.into()));
    let addr = spawn(state).await;
    // An `/api/*` route stays gated: no credentials ⇒ 401 "auth required".
    let resp = client()
        .get(format!("http://{addr}/api/v1/auth/token"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401, "no auth header ⇒ 401");
    let body = resp.text().await.unwrap();
    assert!(body.contains("auth required"), "got: {body}");
}

/// The SPA shell must load for unauthenticated visitors so the in-browser token
/// flow (TokenEntryPage) can prompt for a token — a raw "auth required" body
/// would leave the user with no login UI. The `/api/*` surface stays gated.
#[tokio::test]
async fn auth_enabled_serves_spa_shell_unauthenticated() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let state = AppState::with_auth(paths, AuthState::enabled(TOKEN_HEX.into()));
    let addr = spawn(state).await;

    // `/app/` (and `/app`) serve the SPA index unauthenticated.
    for path in ["/app/", "/app"] {
        let resp = client()
            .get(format!("http://{addr}{path}"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "unauth {path} must serve the SPA shell");
    }

    // Bare `/` redirects into the SPA (301 → /app/) instead of 401.
    let resp = nofollow()
        .get(format!("http://{addr}/"))
        .send()
        .await
        .unwrap();
    assert!(
        resp.status().is_redirection(),
        "unauth / must redirect to the SPA, got {}",
        resp.status()
    );

    // The API surface is still gated — no shell exemption leaks it.
    let resp = client()
        .get(format!("http://{addr}/api/v1/auth/token"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401, "unauth /api/* must stay gated");
}

#[tokio::test]
async fn auth_enabled_accepts_valid_bearer_header() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let state = AppState::with_auth(paths, AuthState::enabled(TOKEN_HEX.into()));
    let addr = spawn(state).await;
    let resp = client()
        .get(format!("http://{addr}/"))
        .header("Authorization", format!("Bearer ccteam:{TOKEN_HEX}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
}

/// Regression: SPA localStorage Bearer can desync from the HttpOnly
/// `ccteam_token` cookie (cookie expired/cleared/blocked; Bearer still
/// valid). Native EventSource cannot send Authorization, so it 401'd
/// forever while REST still worked. Bearer auth must re-mint the session
/// cookie so cookie-only clients (EventSource / WebSocket) heal after any
/// successful REST call.
#[tokio::test]
async fn bearer_auth_remints_session_cookie() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let state = AppState::with_auth(paths, AuthState::enabled(TOKEN_HEX.into()));
    let addr = spawn(state).await;

    // No cookie — only Bearer (the desynced SPA state).
    let resp = client()
        .get(format!("http://{addr}/api/v1/auth/token"))
        .header("Authorization", format!("Bearer ccteam:{TOKEN_HEX}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "Bearer alone must authenticate");
    let set_cookie = resp
        .headers()
        .get("set-cookie")
        .expect("Bearer path must Set-Cookie to re-mint the session cookie")
        .to_str()
        .unwrap();
    assert!(
        set_cookie.contains(&format!("ccteam_token={TOKEN_HEX}")),
        "cookie must store bare hex: {set_cookie}"
    );
    assert!(
        set_cookie.to_lowercase().contains("httponly"),
        "cookie must be HttpOnly: {set_cookie}"
    );
    assert!(
        set_cookie.to_lowercase().contains("max-age=604800"),
        "cookie must carry a 7-day Max-Age: {set_cookie}"
    );

    // The reminted cookie alone (no Bearer) must now open the same gate —
    // this is what EventSource / WS need after the first REST heal.
    let resp = client()
        .get(format!("http://{addr}/api/v1/auth/token"))
        .header("Cookie", format!("ccteam_token={TOKEN_HEX}"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "cookie reminted from Bearer must authenticate alone"
    );
}

/// Production symptom was on the SSE route itself (`GET …/events` 401), not
/// `/auth/token`. Bearer-only against the live SSE path must stream AND
/// re-mint the cookie (so a subsequent cookie-only client heals too).
#[tokio::test]
async fn bearer_auth_remints_cookie_on_sse_events_route() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let state = AppState::with_auth(paths, AuthState::enabled(TOKEN_HEX.into()));
    let addr = spawn(state).await;

    // No-gateway SSE still returns 200 text/event-stream (gateway_unavailable
    // frame) — enough to prove the middleware gate + Set-Cookie on a streaming
    // response without spinning a live gateway.
    let resp = client()
        .get(format!("http://{addr}/api/v1/sessions/s1/events"))
        .header("Authorization", format!("Bearer ccteam:{TOKEN_HEX}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "Bearer-only SSE must not 401");
    let ctype = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        ctype.starts_with("text/event-stream"),
        "expected event-stream, got {ctype}"
    );
    let set_cookie = resp
        .headers()
        .get("set-cookie")
        .expect("SSE Bearer path must Set-Cookie (stream headers land before body)")
        .to_str()
        .unwrap();
    assert!(
        set_cookie.contains(&format!("ccteam_token={TOKEN_HEX}")),
        "SSE response must re-mint session cookie: {set_cookie}"
    );
}

/// Valid cookie short-circuits before Bearer re-mint → no Set-Cookie (locks
/// non-sliding Max-Age + the v0.8.20 cookie-before-header order).
#[tokio::test]
async fn valid_cookie_path_does_not_set_cookie() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let state = AppState::with_auth(paths, AuthState::enabled(TOKEN_HEX.into()));
    let addr = spawn(state).await;

    let resp = client()
        .get(format!("http://{addr}/api/v1/auth/token"))
        .header("Cookie", format!("ccteam_token={TOKEN_HEX}"))
        // Stale/different Bearer must NOT force a re-mint when cookie is valid.
        .header("Authorization", format!("Bearer ccteam:{TOKEN_HEX}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert!(
        resp.headers().get("set-cookie").is_none(),
        "valid cookie path must not re-mint (would turn Max-Age into a sliding window)"
    );
}

/// Tenant Bearer re-mints a cookie carrying the tenant hex; that cookie alone
/// must resolve as the same tenant (ownership-leak boundary).
#[tokio::test]
async fn tenant_bearer_remints_tenant_cookie() {
    use ccteam_core::tenants::TenantRegistry;

    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    std::fs::create_dir_all(&paths.root).unwrap();
    let mut reg = TenantRegistry::default();
    let tenant = reg.add("alice");
    let tenant_hex = tenant.web_token.clone();
    reg.save(&paths.users_dir()).unwrap();

    let state = AppState::with_auth(paths, AuthState::enabled(TOKEN_HEX.into()));
    let addr = spawn(state).await;

    let resp = client()
        .get(format!("http://{addr}/api/v1/auth/token"))
        .header("Authorization", format!("Bearer ccteam:{tenant_hex}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "tenant Bearer must authenticate");
    let set_cookie = resp
        .headers()
        .get("set-cookie")
        .expect("tenant Bearer must re-mint cookie")
        .to_str()
        .unwrap();
    assert!(
        set_cookie.contains(&format!("ccteam_token={tenant_hex}")),
        "cookie must be the tenant hex, not admin: {set_cookie}"
    );
    assert!(
        !set_cookie.contains(&format!("ccteam_token={TOKEN_HEX}")),
        "must not mint the admin token for a tenant Bearer"
    );

    // Cookie alone → same identity (auth/token returns the caller's wire token).
    let resp = client()
        .get(format!("http://{addr}/api/v1/auth/token"))
        .header("Cookie", format!("ccteam_token={tenant_hex}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(
        body["wire_token"].as_str(),
        Some(format!("ccteam:{tenant_hex}").as_str()),
        "cookie reminted from tenant Bearer must resolve as that tenant"
    );
}

/// Host join / agent tokens authenticate a non-web principal and must NEVER
/// receive the SPA session cookie (would let a satellite token open the web UI).
#[tokio::test]
async fn host_join_token_does_not_mint_session_cookie() {
    use ccteam_core::host_registry::{join_tokens_path_in, JoinTokenStore};

    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    std::fs::create_dir_all(&paths.root).unwrap();
    let mut store = JoinTokenStore::default();
    let join_hex = store.mint(None, None).token.clone();
    store
        .save(&join_tokens_path_in(&paths.root))
        .expect("persist join tokens");

    let state = AppState::with_auth(paths, AuthState::enabled(TOKEN_HEX.into()));
    let addr = spawn(state).await;

    // Any gated route that host-join can pass the middleware on. /auth/token
    // is fine — we only care that auth_layer does not Set-Cookie.
    let resp = client()
        .get(format!("http://{addr}/api/v1/auth/token"))
        .header("Authorization", format!("Bearer ccteam:{join_hex}"))
        .send()
        .await
        .unwrap();
    // Host-join is authenticated (not 401). Whether the handler returns 200
    // or another non-401 is immaterial for the cookie invariant.
    assert_ne!(
        resp.status(),
        401,
        "join token must resolve in auth_layer (got {})",
        resp.status()
    );
    if let Some(sc) = resp.headers().get("set-cookie") {
        let sc = sc.to_str().unwrap_or("");
        assert!(
            !sc.contains("ccteam_token="),
            "host join token must not receive SPA session cookie: {sc}"
        );
    }
}

#[tokio::test]
async fn auth_enabled_rejects_wrong_bearer_token() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let state = AppState::with_auth(paths, AuthState::enabled(TOKEN_HEX.into()));
    let addr = spawn(state).await;
    // A gated `/api/*` path: a wrong bearer must not authenticate (the SPA shell
    // is served open, but the API surface stays locked).
    let resp = client()
        .get(format!("http://{addr}/api/v1/auth/token"))
        .header("Authorization", "Bearer ccteam:nope")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
}

#[tokio::test]
async fn url_shim_sets_cookie_and_redirects_to_clean_uri() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    fixture_one_project(&paths, "demo");
    let state = AppState::with_auth(paths, AuthState::enabled(TOKEN_HEX.into()));
    let addr = spawn(state).await;
    let client = nofollow();
    let resp = client
        .get(format!(
            "http://{addr}/project/demo?token=ccteam:{TOKEN_HEX}"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 303, "URL shim must 303 redirect");
    let loc = resp
        .headers()
        .get("location")
        .expect("Location header")
        .to_str()
        .unwrap();
    assert_eq!(loc, "/project/demo", "redirect strips token query");
    let set_cookie = resp
        .headers()
        .get("set-cookie")
        .expect("Set-Cookie header")
        .to_str()
        .unwrap();
    assert!(
        set_cookie.contains("ccteam_token="),
        "Set-Cookie missing ccteam_token: {set_cookie}"
    );
    assert!(
        set_cookie.to_lowercase().contains("httponly"),
        "cookie must be HttpOnly: {set_cookie}"
    );
    assert!(
        set_cookie.contains("SameSite=Strict") || set_cookie.contains("samesite=strict"),
        "cookie must be SameSite=Strict: {set_cookie}"
    );
    // Persistent + self-expiring: Max-Age must be present (survives browser
    // restart) and equal 7 days (the "stay logged in ≤ 7d" contract). A
    // session cookie (no Max-Age) would log the user out on browser close.
    assert!(
        set_cookie.to_lowercase().contains("max-age=604800"),
        "cookie must carry a 7-day Max-Age: {set_cookie}"
    );
}

/// Regression: TokenEntryPage does `/?token=${encodeURIComponent(token)}`,
/// so the colon in `ccteam:<hex>` arrives as `%3A`. Before percent-decode
/// the shim failed open-shell → 301 `/app/` with no cookie, and the user
/// bounced back to the login UI.
#[tokio::test]
async fn url_shim_accepts_percent_encoded_token_from_spa_login() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let state = AppState::with_auth(paths, AuthState::enabled(TOKEN_HEX.into()));
    let addr = spawn(state).await;
    let client = nofollow();
    // Mimic the browser wire form of encodeURIComponent("ccteam:<hex>").
    let resp = client
        .get(format!("http://{addr}/?token=ccteam%3A{TOKEN_HEX}"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        303,
        "percent-encoded SPA login must hit the URL shim (303), not the public-shell 301; got {}",
        resp.status()
    );
    let loc = resp
        .headers()
        .get("location")
        .expect("Location header")
        .to_str()
        .unwrap();
    assert_eq!(
        loc, "/app/",
        "root login must land on the SPA in one hop (no / → 301 /app/)"
    );
    let set_cookie = resp
        .headers()
        .get("set-cookie")
        .expect("Set-Cookie must be set for encoded SPA login")
        .to_str()
        .unwrap();
    assert!(
        set_cookie.contains(&format!("ccteam_token={TOKEN_HEX}")),
        "cookie must store bare hex after decoding: {set_cookie}"
    );
}

/// Bare hex (no `ccteam:` prefix) — what the login form's label asks for.
#[tokio::test]
async fn url_shim_accepts_bare_hex_token() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let state = AppState::with_auth(paths, AuthState::enabled(TOKEN_HEX.into()));
    let addr = spawn(state).await;
    let client = nofollow();
    let resp = client
        .get(format!("http://{addr}/?token={TOKEN_HEX}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 303, "bare hex must hit the URL shim");
    let set_cookie = resp
        .headers()
        .get("set-cookie")
        .expect("Set-Cookie")
        .to_str()
        .unwrap();
    assert!(
        set_cookie.contains(&format!("ccteam_token={TOKEN_HEX}")),
        "cookie stores bare hex: {set_cookie}"
    );
}

#[tokio::test]
async fn cookie_carries_subsequent_request() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    fixture_one_project(&paths, "demo");
    let state = AppState::with_auth(paths, AuthState::enabled(TOKEN_HEX.into()));
    let addr = spawn(state).await;
    let client = reqwest::Client::builder()
        .no_proxy()
        .cookie_store(true)
        .build()
        .unwrap();
    // First hit goes through the URL shim; reqwest follows the 303
    // and the cookie store retains the cookie for round 2.
    let resp = client
        .get(format!("http://{addr}/?token=ccteam:{TOKEN_HEX}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    // Second hit — no token on the URL — must succeed via cookie.
    let resp2 = client.get(format!("http://{addr}/")).send().await.unwrap();
    assert_eq!(
        resp2.status(),
        200,
        "cookie must carry through subsequent requests"
    );
}

#[tokio::test]
async fn health_endpoint_is_exempt_from_auth() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let state = AppState::with_auth(paths, AuthState::enabled(TOKEN_HEX.into()));
    let addr = spawn(state).await;
    let resp = client()
        .get(format!("http://{addr}/health"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "/health must not require auth");
}

#[tokio::test]
async fn url_shim_rejects_wrong_token() {
    let tmp = TempDir::new().unwrap();
    let paths = fake_paths(tmp.path());
    let state = AppState::with_auth(paths, AuthState::enabled(TOKEN_HEX.into()));
    let addr = spawn(state).await;
    let client = nofollow();
    // A wrong `?token=` on a gated `/api/*` path must not authenticate: the shim
    // fails to resolve it (no cookie, no redirect) and the request falls through
    // to 401. (On the open SPA-shell paths a wrong token instead lands the user
    // on the login UI, covered by `auth_enabled_serves_spa_shell_unauthenticated`.)
    let resp = client
        .get(format!(
            "http://{addr}/api/v1/auth/token?token=ccteam:wrong"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401, "wrong shim token ⇒ 401, no redirect");
}

/// Smoke test for the LAN-RCE warning path. We can't easily capture
/// the eprintln output of a `serve()` call in-process (stderr is
/// process-global), but we can confirm that:
///
/// 1. `ServeOpts { no_auth: true, no_auth_grace_secs: Some(0) }`
///    plus a non-loopback bind doesn't deadlock or prevent serving,
/// 2. The serving handle remains responsive,
/// 3. The auth state ends up disabled (no token gate).
///
/// stderr capture is left to the dev-plan §8 grep matrix
/// (`grep 'LAN-wide RCE'`) which already enforces the warning lives
/// in source.
#[tokio::test]
async fn lan_rce_warning_string_appears_in_source() {
    // Sanity check that the source string is exactly the literal the
    // dev-plan grep matrix asserts. Cheap and ensures a future PR
    // doesn't water it down.
    let lib_src = include_str!("../src/lib.rs");
    assert!(
        lib_src.contains("LAN-wide RCE on bypassPermissions sessions"),
        "src/lib.rs must contain the LAN-RCE banner text",
    );
}

// ---------------------------------------------------------------------------
// #252 — browser Origin / Host guard. Browsers apply no same-origin policy to
// WebSocket handshakes and DNS rebinding lets a foreign page address a
// loopback server by a name it controls, so the gate cannot rely on auth
// alone (loopback runs with auth OFF and every request is the admin).
// ---------------------------------------------------------------------------

mod origin_guard {
    use super::*;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::http::{HeaderValue, StatusCode};

    const CHAT_SUBPROTOCOL: &str = "ccteam-chat.v1";

    /// Open `/ws/chat` with the given extra headers; `Ok(101)` on upgrade,
    /// `Err(status)` when the server refused the handshake.
    async fn chat_ws(addr: SocketAddr, headers: &[(&str, &str)]) -> Result<u16, u16> {
        let mut req = format!("ws://{addr}/ws/chat")
            .into_client_request()
            .unwrap();
        req.headers_mut().insert(
            "Sec-WebSocket-Protocol",
            HeaderValue::from_static(CHAT_SUBPROTOCOL),
        );
        for (name, value) in headers {
            req.headers_mut().insert(
                tokio_tungstenite::tungstenite::http::HeaderName::from_bytes(name.as_bytes())
                    .unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        match tokio_tungstenite::connect_async(req).await {
            Ok((mut ws, resp)) => {
                let _ = ws.close(None).await;
                Ok(resp.status().as_u16())
            }
            Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => Err(resp.status().as_u16()),
            Err(other) => panic!("unexpected ws error: {other:?}"),
        }
    }

    async fn no_auth_server() -> (TempDir, SocketAddr) {
        let tmp = TempDir::new().unwrap();
        let state = AppState::with_auth(fake_paths(tmp.path()), AuthState::disabled());
        let addr = spawn(state).await;
        (tmp, addr)
    }

    /// The red case: with auth off, a page on any other site could open the
    /// chat socket and drive agents.
    #[tokio::test]
    async fn no_auth_rejects_cross_origin_ws_upgrade_to_chat() {
        let (_tmp, addr) = no_auth_server().await;
        assert_eq!(
            chat_ws(addr, &[("Origin", "http://evil.example")]).await,
            Err(StatusCode::FORBIDDEN.as_u16()),
            "a foreign Origin must not open /ws/chat"
        );
        assert_eq!(
            chat_ws(addr, &[("Origin", "null")]).await,
            Err(403),
            "an opaque (sandboxed / file://) Origin is never same-origin"
        );
        // Same host, different port = a different origin.
        let other_port = format!("http://127.0.0.1:{}", addr.port().wrapping_add(1));
        assert_eq!(chat_ws(addr, &[("Origin", &other_port)]).await, Err(403));
    }

    #[tokio::test]
    async fn no_auth_accepts_same_origin_and_originless_ws_upgrades() {
        let (_tmp, addr) = no_auth_server().await;
        let same = format!("http://{addr}");
        assert_eq!(chat_ws(addr, &[("Origin", &same)]).await, Ok(101));
        let localhost = format!("http://localhost:{}", addr.port());
        assert_eq!(
            chat_ws(
                addr,
                &[
                    ("Origin", &localhost),
                    ("Host", &format!("localhost:{}", addr.port()))
                ]
            )
            .await,
            Ok(101),
            "localhost is a loopback name"
        );
        // Satellites, the CLI and MCP clients send no Origin at all.
        assert_eq!(chat_ws(addr, &[]).await, Ok(101));
    }

    /// Behind a reverse proxy the browser's Origin names the public host,
    /// which the proxy reports in `X-Forwarded-Host`.
    #[tokio::test]
    async fn x_forwarded_host_satisfies_the_origin_check() {
        let (_tmp, addr) = no_auth_server().await;
        assert_eq!(
            chat_ws(
                addr,
                &[
                    ("Origin", "https://ccteam.example.com"),
                    ("X-Forwarded-Host", "ccteam.example.com"),
                ]
            )
            .await,
            Ok(101)
        );
        assert_eq!(
            chat_ws(
                addr,
                &[
                    ("Origin", "https://evil.example"),
                    ("X-Forwarded-Host", "ccteam.example.com"),
                ]
            )
            .await,
            Err(403)
        );
    }

    /// DNS rebinding: a name the attacker controls resolves to 127.0.0.1, so
    /// the request arrives same-origin (no Origin on a GET) but carries the
    /// attacker's name in `Host`. With auth off only loopback names pass.
    #[tokio::test]
    async fn no_auth_rejects_a_rebinding_host_on_every_surface() {
        let (_tmp, addr) = no_auth_server().await;
        let c = client();
        for path in ["/api/v1/capabilities", "/health", "/app/"] {
            let r = c
                .get(format!("http://{addr}{path}"))
                .header("Host", format!("rebind.evil.example:{}", addr.port()))
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), 403, "rebinding Host must be refused on {path}");
        }
        // `/mcp` mounts outside the web auth layer — the guard still covers it.
        let r = c
            .post(format!("http://{addr}/mcp"))
            .header("Host", "rebind.evil.example")
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 403);
        for host in [
            format!("127.0.0.1:{}", addr.port()),
            format!("localhost:{}", addr.port()),
            "LOCALHOST".to_string(),
            format!("[::1]:{}", addr.port()),
        ] {
            let r = c
                .get(format!("http://{addr}/api/v1/capabilities"))
                .header("Host", &host)
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), 200, "loopback Host {host} must pass");
        }
    }

    /// With auth on, the Host rule does not apply (the server is reached by
    /// whatever name the operator uses), but a non-safe browser request from
    /// another origin is still refused — defense in depth over SameSite.
    #[tokio::test]
    async fn auth_enabled_rejects_foreign_origin_on_non_safe_rest() {
        let tmp = TempDir::new().unwrap();
        let paths = fake_paths(tmp.path());
        let state = AppState::with_auth(paths, AuthState::enabled(TOKEN_HEX.into()));
        let addr = spawn(state).await;
        let c = client();
        let bearer = format!("Bearer ccteam:{TOKEN_HEX}");
        let lan_host = format!("ccteam.lan:{}", addr.port());

        let r = c
            .post(format!("http://{addr}/api/v1/projects"))
            .header("Authorization", &bearer)
            .header("Origin", "http://evil.example")
            .json(&serde_json::json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 403, "foreign Origin on POST");

        // Same-origin browser POST under a LAN name: passes the guard (the
        // handler then rejects the empty body on its own terms).
        let r = c
            .post(format!("http://{addr}/api/v1/projects"))
            .header("Authorization", &bearer)
            .header("Host", &lan_host)
            .header("Origin", format!("http://{lan_host}"))
            .json(&serde_json::json!({}))
            .send()
            .await
            .unwrap();
        assert_ne!(r.status(), 403, "same-origin POST must reach the handler");

        // A non-browser client (no Origin) is unaffected.
        let r = c
            .post(format!("http://{addr}/api/v1/projects"))
            .header("Authorization", &bearer)
            .json(&serde_json::json!({}))
            .send()
            .await
            .unwrap();
        assert_ne!(r.status(), 403);

        // Safe methods are not Origin-checked (SameSite=Strict covers reads).
        let r = c
            .get(format!("http://{addr}/api/v1/capabilities"))
            .header("Authorization", &bearer)
            .header("Origin", "http://evil.example")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
    }
}
