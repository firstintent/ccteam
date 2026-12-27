//! V0.3 M5.3 — token-based auth middleware for the ccteam web layer.
//!
//! ## Decision: whole-app gate (no read/write split)
//!
//! When [`AuthState::enabled`] is true, **every** route on the
//! stateful router (`/`, `/project/<slug>`, `/sse/...`,
//! `/api/<slug>/...`) requires either:
//!
//! - `Authorization: Bearer ccteam:<token>` on the request — the user's login
//!   token, which may do everything that user may, or
//! - the `ccteam_token` cookie set by the URL shim (the same login), or
//! - `Authorization: Bearer ccteam-enroll:<id>:<secret>` — an access token
//!   ([`ccteam_core::enroll`]) the user handed to a program: the same one
//!   `POST /mcp` takes, limited to [`token_reach`] and to its project scope.
//!
//! `/health` is exempt so ops monitoring keeps working without baking
//! the token into a probe. (Body is `{status, version}` — no project
//! state leak.)
//!
//! ## Browser flow
//!
//! On first visit the user pastes
//! `http://<host>:<port>/?token=ccteam:<hex>`. The middleware:
//!
//! 1. extracts `token` from the query string,
//! 2. validates it (constant-time) against the loaded token,
//! 3. sets a HttpOnly `ccteam_token` cookie (persistent — `Max-Age` =
//!    [`COOKIE_MAX_AGE_DAYS`] so it survives a browser restart yet forces a
//!    re-login after at most that long) + 302-redirects to the same path
//!    minus the `token` query parameter,
//! 4. subsequent GETs / SSE include the cookie automatically.
//!
//! ## CSRF defense (SameSite=Strict cookie)
//!
//! CSRF is defeated by the `SameSite=Strict` attribute on the
//! `ccteam_token` cookie (set in [`auth_layer`]). Under `Strict` the
//! browser refuses to attach the cookie to **any** cross-site request —
//! including mutating POST/PUT/DELETE form-submits *and* top-level
//! navigations — so a malicious page on attacker.example cannot ride
//! the victim's cookie. The other auth path is the `Authorization:
//! Bearer ccteam:<hex>` header, which a cross-origin page cannot forge
//! (it is not in the CORS "simple header" allowlist, and a custom
//! header triggers a preflight we never permit). Either way the
//! attacker can produce neither a valid cookie nor a valid header
//! against `/api/<slug>/...`, so no authenticated mutating request is
//! possible.
//!
//! Note: the middleware does **not** require the `Authorization` header
//! on mutating methods. A same-origin request authenticated by the
//! cookie alone is accepted for every method — `SameSite=Strict` (not
//! per-method header enforcement) is what carries the CSRF guarantee.
//! This keeps the cookie carry-over flow (step 3 below) working for the
//! same-origin SPA without forcing it to echo the bearer token.
//!
//! Second wall: [`origin_guard`] wraps every listener and refuses a browser
//! WebSocket upgrade / non-safe request whose `Origin` is not the addressed
//! host, and — while auth is off — any `Host` that is not a loopback name
//! (DNS rebinding). It holds even where the cookie does not exist at all.
//!
//! Same-origin clients: the SPA stores the token and injects it via
//! `Authorization: Bearer` on every fetch (see
//! `web/src/lib/fetchInterceptor.ts`); the cookie is the fallback for
//! plain navigations / SSE that cannot set a header.
//!
//! Architecture refs: `docs/versions/v0-3/prd.md` §6.2.4 / §6.2.5 / §9.

use std::net::SocketAddr;
use std::path::Path;

use axum::{
    extract::{Request, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri},
    middleware::Next,
    response::{IntoResponse, Redirect, Response},
    Json,
};
use axum_extra::extract::{
    cookie::{Cookie, SameSite},
    CookieJar,
};
use serde_json::json;
use subtle::ConstantTimeEq;

use ccteam_core::enroll::{self, EnrollCredential, ENROLL_BEARER_PREFIX};
use ccteam_core::session_secret;
use ccteam_core::tenants::TenantRegistry;

use crate::routes::files::FileGrant;
use crate::state::AppState;

/// Wire-format token prefix. Tokens are written + checked as
/// `ccteam:<hex>` so a leaked token is grep-able by purpose.
pub const TOKEN_PREFIX: &str = "ccteam:";

/// Cookie name set by the URL shim. HttpOnly + SameSite=Strict.
pub const COOKIE_NAME: &str = "ccteam_token";

/// How long a freshly-minted session cookie lives, in days.
/// Set as `Max-Age` so the cookie is **persistent** (written to disk →
/// survives a browser restart) yet self-expiring.
///
/// Steady-state: a valid cookie short-circuits before Bearer re-mint, so the
/// clock does **not** slide on every request — at rest the user is forced to
/// re-login after this many days. Caveat (accepted, 2026-07-29 review): if the
/// cookie dies first while the SPA localStorage Bearer is still valid, the
/// next Bearer REST call re-mints a **new** full Max-Age window, so the
/// effective continuous login can stretch toward ~2× this window until both
/// paths finally expire. That is a heal of the dual-auth desync, not a
/// sliding session. Do not "fix" by re-minting on the valid-cookie path —
/// that would turn this into a true sliding window.
pub const COOKIE_MAX_AGE_DAYS: i64 = 7;

/// Query-string parameter parsed by the URL shim.
pub const QUERY_PARAM: &str = "token";

/// Auth state attached to [`AppState`].
///
/// v0.8.24 — the admin token lives behind a shared `Arc<RwLock<…>>` so the
/// self-serve reset (`POST /api/v1/me/reset-token`) can rotate it LIVE:
/// every `AppState` clone (one per request) shares the same cell, so the
/// new token is accepted immediately, without a daemon restart.
#[derive(Debug, Clone)]
pub struct AuthState {
    /// If false, the middleware passes every request through (the
    /// loopback default + explicit `--no-auth`).
    pub enabled: bool,
    /// Hex-encoded token (no `ccteam:` prefix). `None` when disabled.
    token: std::sync::Arc<std::sync::RwLock<Option<String>>>,
}

impl AuthState {
    /// Auth-off (loopback default / `--no-auth` opt-out).
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            token: std::sync::Arc::new(std::sync::RwLock::new(None)),
        }
    }

    /// Auth-on with the supplied hex token.
    pub fn enabled(token: String) -> Self {
        Self {
            enabled: true,
            token: std::sync::Arc::new(std::sync::RwLock::new(Some(token))),
        }
    }

    /// The current bare-hex admin token; `None` when disabled.
    pub fn current_token(&self) -> Option<String> {
        self.token.read().ok().and_then(|t| t.clone())
    }

    /// v0.8.24 — rotate the in-memory admin token (the caller has already
    /// persisted the new value to `~/.ccteam/secrets/web-token`). Takes
    /// effect for the NEXT request on every AppState clone (shared cell).
    pub fn rotate(&self, new_hex: String) {
        if let Ok(mut guard) = self.token.write() {
            *guard = Some(new_hex);
        }
    }

    /// Wire-format token (`ccteam:<hex>`) for templates / docs. Returns
    /// `None` when auth is disabled.
    pub fn wire_token(&self) -> Option<String> {
        self.current_token().map(|t| format!("{TOKEN_PREFIX}{t}"))
    }
}

/// v0.8.18 档1 — the resolved identity of an authenticated request, injected
/// into the request extensions by [`auth_layer`] so handlers can scope to the
/// caller. The bootstrap (owner) web token from `ccteam config` resolves to
/// `admin`; per-user tokens from the tenant registry resolve to that tenant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// `"admin"` for the bootstrap token (the owner), else the tenant id.
    pub id: String,
    /// Whether this is the admin/owner (manages users; sees everything).
    pub is_admin: bool,
    /// What the credential in hand may do with that identity.
    access: Access,
}

/// How a request proved who it is — the second half of what it may do (#268).
///
/// WHO (the owner every resource is judged by) and WITH WHAT are separate
/// facts: a program holding an access token acts as its user, on that user's
/// projects, but it never becomes the user.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Access {
    /// The user's own login token, or an auth-less local server: everything
    /// the user may do, configuration included.
    Login,
    /// An access token handed to a program ([`ccteam_core::enroll`]): the
    /// routes [`token_reach`] lists, on every project of its user, or on the
    /// one it is pinned to.
    Token { project: Option<String> },
    /// A satellite's join / agent token ([`machine_route_allowed`]).
    Host,
}

impl Identity {
    /// The owner / bootstrap-token identity (full access, manages users).
    pub fn admin() -> Self {
        Self {
            id: "admin".to_string(),
            is_admin: true,
            access: Access::Login,
        }
    }

    /// A per-user tenant identity.
    pub fn tenant(id: String) -> Self {
        Self {
            id,
            is_admin: false,
            access: Access::Login,
        }
    }

    /// The web identity a persisted owner tag names.
    ///
    /// Not a second policy: the stored tag is exactly what
    /// [`Identity::owner_tag`] produces, so mapping it back yields the identity
    /// the REST ACL would have used for that user. Anything else (an IM-owned
    /// tag, an empty one) is not a web identity and gets a tenant that owns
    /// nothing, which fails closed everywhere.
    pub fn of_owner(owner: &str) -> Self {
        match owner.strip_prefix(ccteam_core::identity::WEB_OWNER_PREFIX) {
            Some(id) if id == ccteam_core::identity::ADMIN_WEB_ID => Self::admin(),
            Some(id) => Self::tenant(id.to_string()),
            None => Self::tenant(owner.to_string()),
        }
    }

    /// The identity a verified access token speaks for, narrowed to its scope.
    pub fn of_token(credential: &EnrollCredential) -> Self {
        Self {
            access: Access::Token {
                project: credential.scope.project().map(str::to_string),
            },
            ..Self::of_owner(&credential.owner)
        }
    }

    /// A satellite's own identity — a machine, never a web user.
    fn host(id: String) -> Self {
        Self {
            id,
            is_admin: false,
            access: Access::Host,
        }
    }

    /// The one project this credential is confined to, if it is confined.
    pub(crate) fn pinned_project(&self) -> Option<&str> {
        match &self.access {
            Access::Token { project } => project.as_deref(),
            Access::Login | Access::Host => None,
        }
    }

    /// This identity's owner tag for resources it creates on the web
    /// (a project's `ProjectState.owner` / a session owner, `"channel:chat_id"`).
    /// The `user:` namespace is the SYNTHETIC identity channel (NOT a delivery
    /// channel — see the gateway's `canonical_owner`): the admin uses the shared
    /// `user:web-api` pool; a per-user tenant owns `user:<id>`.
    pub fn owner_tag(&self) -> String {
        ccteam_core::identity::owner_tag(&self.id, self.is_admin)
    }

    /// v0.8.20 — the bare chat_id of this identity's WEB FRONTEND (the delivery
    /// channel `"web"`): `"web-api"` for the admin, else the tenant id. Threaded
    /// into the gateway's web session creation as the `reply_to` seed; the gateway
    /// then derives the OWNER as `user:<id>` via `canonical_owner` (web↔IM
    /// convergence — the tenant's own IM bot then sees it too).
    pub fn web_chat_id(&self) -> String {
        ccteam_core::identity::web_chat_id(&self.id, self.is_admin)
    }

    /// Whether this identity may see a resource owned by `owner` that belongs
    /// to no project (an access token's own record). Own resources are always
    /// visible (the admin's `user:web-api` pool, or a tenant's `user:<id>`). The
    /// admin/operator additionally sees every NON-tenant resource — unowned
    /// (legacy CLI projects, `None`) and IM-owned (`telegram:*`) — but NOT a
    /// per-user tenant's resources (`user:<id>`), which stay private to that
    /// tenant (档1 owner ruling: admin does not peek into tenants' projects). A
    /// tenant sees ONLY its own.
    ///
    /// A credential pinned to one project sees nothing by ownership alone, so a
    /// project judged through this instead of [`Identity::can_see_project`]
    /// fails closed.
    pub fn can_see_owner(&self, owner: Option<&str>) -> bool {
        self.pinned_project().is_none()
            && ccteam_core::identity::can_see_owner(&self.id, self.is_admin, owner)
    }

    /// Whether this identity may see project `slug`, whose recorded owner is
    /// `owner`: the ownership policy, and the credential's own scope.
    pub fn can_see_project(&self, slug: &str, owner: Option<&str>) -> bool {
        self.pinned_project().is_none_or(|pinned| pinned == slug)
            && ccteam_core::identity::can_see_owner(&self.id, self.is_admin, owner)
    }

    /// Whether this caller gets the operator's fleet view: rows and frames that
    /// name no project, and registrations whose owner can no longer be read. The
    /// admin does, unless it speaks through a credential pinned to one project.
    pub fn sees_whole_fleet(&self) -> bool {
        self.is_admin && self.pinned_project().is_none()
    }
}

/// `Some(403)` unless the caller is the admin/owner — the shared gate for every
/// admin-only route (user management and global IM credentials).
pub fn deny_non_admin(identity: &Identity) -> Option<Response> {
    if identity.is_admin {
        None
    } else {
        Some(
            (
                StatusCode::FORBIDDEN,
                Json(json!({"error": "admin only: this surface is owner-gated"})),
            )
                .into_response(),
        )
    }
}

/// v0.8.18 档1 — the caller's OWN presented wire token (`ccteam:<hex>`), stashed
/// by [`auth_layer`] so `GET /api/v1/auth/token` returns the CALLER's token, not
/// the admin's (a tenant must never receive the bootstrap token = escalation).
/// Absent on the no-auth/loopback path → the endpoint reports auth-not-required.
#[derive(Debug, Clone)]
pub struct PresentedToken(pub String);

/// v0.8.18 档1 — the project-ownership gate for **every** `/api/v1/projects/
/// {slug}/...` route (the single choke point: no project-scoped route can leak,
/// and new ones are covered automatically — vs. gating each handler). Runs
/// AFTER [`auth_layer`] (so [`Identity`] is in the request extensions). If the
/// caller can't see the addressed project, 404 before the handler runs. The
/// bare `/api/v1/projects` collection (list/create) has no slug → not gated
/// here (the list is filtered per-identity in `build_projects`).
pub async fn project_acl_layer(State(app): State<AppState>, req: Request, next: Next) -> Response {
    // A file share link (`/s/<id>/`) names no project in its URL; the grant
    // `auth_layer` resolved it to does.
    let granted = req.extensions().get::<FileGrant>();
    if let Some(slug) = granted
        .map(|grant| grant.project.as_str())
        .or_else(|| project_slug_from_path(req.uri().path()))
    {
        let identity = req
            .extensions()
            .get::<Identity>()
            .cloned()
            .unwrap_or_else(Identity::admin);
        if !crate::routes::api_v1::can_see_project(&app, &identity, slug) {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"error": format!("project not found: {slug}")})),
            )
                .into_response();
        }
    }
    next.run(req).await
}

/// Extract the addressed project `{slug}` from ANY project-scoped path, so the
/// one middleware covers every route family that names a project:
///
/// - `/api/v1/projects/{slug}[/...]` — the REST resource tree,
/// - `/api/{slug}/...` — the per-project action routes (`btw`, `pause`,
///   `resume`, `inject_decision`),
/// - `/ws/{slug}/...` — project-scoped sockets.
///
/// Every family resolves here so a new route under any of these prefixes is
/// gated without being registered anywhere else.
/// `None` for the bare collection path (`/api/v1/projects`) and for the
/// non-project routes that share those prefixes (`/api/v1/...`, `/api/docs`,
/// `/ws/chat`).
fn project_slug_from_path(path: &str) -> Option<&str> {
    if let Some(rest) = path.strip_prefix("/api/v1/projects/") {
        // Collection action: creates a new catalog entry and stamps the caller
        // as owner, so it has the same ACL posture as POST /projects (there is
        // no existing project slug to authorize yet).
        if rest == "import" {
            return None;
        }
        return non_empty(first_segment(rest));
    }
    if let Some(rest) = path.strip_prefix("/api/") {
        let head = first_segment(rest);
        // `/api/v1/...` is the versioned tree (handled above); `/api/docs...`
        // is the Scalar UI. Neither names a project.
        if head == "v1" || head == "docs" {
            return None;
        }
        return non_empty(head);
    }
    if let Some(rest) = path.strip_prefix("/ws/") {
        let head = first_segment(rest);
        // `/ws/chat` is the browser chat socket — identity-scoped, not project-
        // scoped (it binds to the caller's own identity, see `chat_ws`).
        if head == "chat" {
            return None;
        }
        return non_empty(head);
    }
    None
}

fn first_segment(rest: &str) -> &str {
    rest.split('/').next().unwrap_or(rest)
}

fn non_empty(slug: &str) -> Option<&str> {
    (!slug.is_empty()).then_some(slug)
}

/// Strip the `ccteam:` wire prefix from a presented token → the bare hex (the
/// value compared / stored in the cookie). `None` when the prefix is absent.
fn bare_hex(presented: &str) -> Option<&str> {
    presented.strip_prefix(TOKEN_PREFIX)
}

/// Resolve a bare-hex token to an [`Identity`]: the admin token (the bootstrap
/// web token) → admin; else a per-user tenant token from the registry → that
/// tenant; else `None`. Constant-time compares throughout.
pub fn resolve_identity(bare: &str, admin_hex: &str, tenants_path: &Path) -> Option<Identity> {
    if session_secret::ct_eq(bare, admin_hex) {
        return Some(Identity::admin());
    }
    TenantRegistry::load(tenants_path)
        .by_token(bare)
        .map(|t| Identity::tenant(t.id.clone()))
}

/// Resolve a web request's cookie/Bearer credentials without the SPA login
/// query shim and without public-shell bypasses. Used by the DSH companion
/// port, whose entire surface is a reverse proxy into a local DSH process and
/// must therefore fail closed on anonymous requests.
pub fn resolve_strict_web_identity(
    auth: &AuthState,
    ccteam_root: &Path,
    headers: &HeaderMap,
    jar: &CookieJar,
) -> Result<Option<Identity>, &'static str> {
    if !auth.enabled {
        return Ok(Some(Identity::admin()));
    }
    let Some(expected) = auth.current_token() else {
        return Err("auth misconfigured");
    };
    let tenants = ccteam_root.join("secrets").join("users");
    if let Some(cookie_val) = cookie_token(jar) {
        if let Some(id) = resolve_identity(cookie_val, &expected, &tenants) {
            return Ok(Some(id));
        }
    }
    if let Some(h) = headers.get(header::AUTHORIZATION) {
        if let Some(presented) = parse_bearer(h) {
            if let Some(bare) = bare_hex(presented) {
                if let Some(id) = resolve_identity(bare, &expected, &tenants) {
                    return Ok(Some(id));
                }
            }
        }
    }
    Ok(None)
}

/// Identity of a request carrying a valid satellite join token.
pub const HOST_JOIN_IDENTITY: &str = "host-join";
/// Identity prefix of a request carrying a satellite agent token
/// (`host:<host id>`).
pub const HOST_AGENT_IDENTITY_PREFIX: &str = "host:";

/// Resolve a join-token or satellite agent-token to a machine identity:
/// [`HOST_JOIN_IDENTITY`] or `host:<id>`. These are machine credentials, not
/// web users — [`auth_layer`] lets them reach only their own routes (see
/// [`machine_route_allowed`]).
pub fn resolve_host_token(bare: &str, ccteam_root: &Path) -> Option<Identity> {
    use ccteam_core::host_registry::{
        join_tokens_path_in, registry_path_in, HostRegistry, JoinTokenStore,
    };
    let tok_path = join_tokens_path_in(ccteam_root);
    if let Ok(store) = JoinTokenStore::load(&tok_path) {
        if store.contains_valid(bare) {
            return Some(Identity::host(HOST_JOIN_IDENTITY.to_string()));
        }
    }
    let reg_path = registry_path_in(ccteam_root);
    if let Ok(reg) = HostRegistry::load(&reg_path) {
        if let Some(h) = reg.by_agent_token(bare) {
            return Some(Identity::host(format!(
                "{HOST_AGENT_IDENTITY_PREFIX}{}",
                h.id
            )));
        }
    }
    None
}

/// The whole surface a machine credential authenticates: a join token only
/// `POST /api/v1/hosts/join`; a satellite agent token only its reverse
/// control channel `GET /api/v1/hosts/channel` and exec dial-back
/// `GET /api/v1/hosts/exec/{nonce}`. Anything else — projects, sessions,
/// terminals — is a web user's surface, so a machine credential there is
/// refused rather than treated as a (non-admin) user that could create a
/// project at any path and open a shell in it.
fn machine_route_allowed(identity: &Identity, method: &Method, path: &str) -> bool {
    if identity.id == HOST_JOIN_IDENTITY {
        return method == Method::POST && path == "/api/v1/hosts/join";
    }
    if identity.id.starts_with(HOST_AGENT_IDENTITY_PREFIX) {
        return method == Method::GET
            && (path == "/api/v1/hosts/channel"
                || path
                    .strip_prefix("/api/v1/hosts/exec/")
                    .is_some_and(|nonce| !nonce.is_empty() && !nonce.contains('/')));
    }
    false
}

/// What an access token may call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenReach {
    /// Any access token. What it returns is still narrowed to the projects the
    /// token can see — by [`project_acl_layer`], the session gate, or the
    /// handler's own filter.
    Any,
    /// Only a token for all of its user's projects: the route creates or
    /// removes projects, or describes the whole machine.
    AllProjects,
    /// Only the user, signed in.
    LoginOnly,
}

/// The surface an access token authenticates (#268), decided by path so that a
/// new route is covered without being registered anywhere else:
///
/// - everything under one project or one session is a program's business and is
///   gated by who may see that project;
/// - everything else is **refused unless listed here**. Configuration — users,
///   tokens, chat apps, hosts, what other projects may do — is what a login is
///   for, and a token handed to a program must not be able to widen itself.
///
/// Terminals are login-only wherever they appear: a PTY belongs to a person who
/// opened it in the console, and tokens of one user share that user's identity,
/// which is all a terminal's ownership is checked by.
///
/// `every_documented_route_has_a_decided_token_reach` walks the whole OpenAPI
/// document against this, so a new route cannot land in a tier unnoticed.
fn token_reach(method: &Method, path: &str) -> TokenReach {
    use TokenReach::{AllProjects, Any, LoginOnly};
    let read = method == Method::GET || method == Method::HEAD;
    if let Some(rest) = path.strip_prefix("/api/v1/projects/") {
        let (slug, tail) = rest.split_once('/').unwrap_or((rest, ""));
        return match first_segment(tail) {
            // `import` is a collection action, not a project.
            "" if slug == "import" => AllProjects,
            "" if read => Any,
            "" => AllProjects,
            "enroll" | "cross-project" | "terminals" => LoginOnly,
            _ => Any,
        };
    }
    if path.starts_with("/api/v1/sessions/") {
        return Any;
    }
    match path {
        "/api/v1/projects" if read => Any,
        "/api/v1/projects" => AllProjects,
        "/api/v1/me"
        | "/api/v1/capabilities"
        | "/api/v1/models"
        | "/api/v1/skills"
        | "/api/v1/marketplace"
        | "/api/v1/agents/graph"
        | "/api/v1/agents/events"
        | "/api/v1/openapi.json"
            if read =>
        {
            Any
        }
        "/api/v1/status"
        | "/api/v1/usage"
        | "/api/v1/hosts"
        | "/api/v1/vendors/quota"
        | "/api/v1/vendors/claude/accounts"
            if read =>
        {
            AllProjects
        }
        _ if read && path.starts_with("/api/v1/marketplace/") => Any,
        _ if read
            && path.strip_prefix("/api/v1/hosts/").is_some_and(|host| {
                !matches!(host, "join-token" | "channel") && !host.contains('/')
            }) =>
        {
            AllProjects
        }
        // The per-project action routes: `/api/{slug}/pause` and friends.
        _ if path.starts_with("/api/") && project_slug_from_path(path).is_some() => Any,
        _ => LoginOnly,
    }
}

/// Resolve a presented access token to its identity, or the refusal to answer
/// with. A bearer that names this family is judged as it and nothing else:
/// never retried as a login, never covered by a cookie riding along, and never
/// waved through because the server runs without auth — otherwise a program
/// would hold more than its token says.
fn access_token_identity(
    app: &AppState,
    bearer: &str,
    method: &Method,
    path: &str,
) -> Result<Identity, Box<Response>> {
    let refuse = |status: StatusCode, code: &str, message: &str| {
        Box::new((status, Json(json!({"error": code, "message": message}))).into_response())
    };
    let Some(credential) = enroll::verify_in(&app.paths.root, bearer) else {
        return Err(refuse(
            StatusCode::UNAUTHORIZED,
            "ACCESS_TOKEN_INVALID",
            "this access token is unknown or revoked; generate one in Settings → Access",
        ));
    };
    if credential.is_machine() {
        return Err(refuse(
            StatusCode::FORBIDDEN,
            "MACHINE_CREDENTIAL_SCOPE",
            "this is the machine's own MCP credential and only authenticates /mcp; \
             generate an access token in Settings → Access",
        ));
    }
    let identity = Identity::of_token(&credential);
    match token_reach(method, path) {
        TokenReach::LoginOnly => Err(refuse(
            StatusCode::FORBIDDEN,
            "LOGIN_REQUIRED",
            "an access token cannot do this; sign in to the web console with your login token",
        )),
        TokenReach::AllProjects if identity.pinned_project().is_some() => Err(refuse(
            StatusCode::FORBIDDEN,
            "TOKEN_PROJECT_SCOPE",
            "this access token is limited to one project; this needs one for all projects",
        )),
        TokenReach::AllProjects | TokenReach::Any => Ok(identity),
    }
}

/// Decide whether a `SocketAddr` is loopback (auth defaults off) or
/// non-loopback (auth defaults on).
pub fn is_loopback(addr: &SocketAddr) -> bool {
    addr.ip().is_loopback()
}

/// Constant-time check that `presented` (full `ccteam:<hex>` string)
/// matches the configured token. The `subtle::ConstantTimeEq` impl on
/// byte slices already short-circuits on differing lengths in a way
/// that doesn't leak content; the upstream contract is that *content*
/// timing must not vary, which is what we need to defeat the
/// LAN-attacker threat model in PRD §9.1.
pub fn validate_bearer(presented: &str, expected_hex: &str) -> bool {
    let prefix = TOKEN_PREFIX.as_bytes();
    let bytes = presented.as_bytes();
    if bytes.len() != prefix.len() + expected_hex.len() {
        return false;
    }
    if !bytes.starts_with(prefix) {
        return false;
    }
    let hex = &bytes[prefix.len()..];
    hex.ct_eq(expected_hex.as_bytes()).into()
}

/// Extract the bearer token from `Authorization: Bearer ccteam:<hex>`,
/// returning the full `ccteam:<hex>` slice (post-`Bearer ` chomp).
fn parse_bearer(value: &HeaderValue) -> Option<&str> {
    let s = value.to_str().ok()?;
    let rest = s.strip_prefix("Bearer ")?;
    Some(rest.trim())
}

/// Pull the token from the cookie jar, if present. Returns the bare
/// hex value (no prefix) since the cookie payload omits the prefix —
/// keeps the cookie body short + machine-checkable.
pub fn cookie_token(jar: &CookieJar) -> Option<&str> {
    jar.get(COOKIE_NAME).map(|c| c.value())
}

/// Strip the `token` parameter from a request URI's query string.
/// Used when the URL shim 302-redirects to a clean URL after setting
/// the cookie.
fn uri_without_token(uri: &Uri) -> String {
    let path = uri.path();
    let Some(query) = uri.query() else {
        return path.to_string();
    };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|p| !p.is_empty())
        .filter(|p| {
            let key = p.split_once('=').map(|(k, _)| k).unwrap_or(p);
            key != QUERY_PARAM
        })
        .collect();
    if kept.is_empty() {
        path.to_string()
    } else {
        format!("{}?{}", path, kept.join("&"))
    }
}

/// Pull `?token=<value>` out of a query string.
///
/// Values are **percent-decoded**. The SPA login form navigates to
/// `/?token=${encodeURIComponent("ccteam:<hex>")}`, which yields
/// `token=ccteam%3A…` on the wire. Without decoding, [`bare_hex`] fails
/// (it looks for a literal `ccteam:` prefix), the URL shim never sets the
/// cookie, and the request falls through to the public-shell 301
/// `/` → `/app/` — leaving the user on the login page. Unencoded
/// `ccteam:<hex>` (CLI-printed links, hand-pasted) still works.
fn query_token(query: &str) -> Option<String> {
    for part in query.split('&') {
        if let Some(rest) = part.strip_prefix("token=") {
            return percent_decode_token(rest);
        }
    }
    None
}

/// Percent-decode a `token` query value into a UTF-8 string.
///
/// Accepts both the SPA form (`ccteam%3A` + hex) and the unencoded CLI
/// form (`ccteam:` + hex). Invalid percent sequences / non-UTF-8 → `None`
/// (fail closed; a garbage token must not authenticate).
fn percent_decode_token(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                // Incomplete or non-hex escape → fail closed (do not treat
                // a dangling `%` as a literal — callers must present a
                // well-formed wire token).
                if i + 2 >= bytes.len() {
                    return None;
                }
                let hi = from_hex_nibble(bytes[i + 1])?;
                let lo = from_hex_nibble(bytes[i + 2])?;
                out.push((hi << 4) | lo);
                i += 3;
            }
            // application/x-www-form-urlencoded spaces (not used by our
            // SPA, but harmless if a proxy rewrites the query that way).
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

fn from_hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Extract the bare hex from a presented `?token=` value.
/// Accepts wire form `ccteam:<hex>` OR bare hex (the login UI asks for hex
/// only; CLI personal links use the wire form).
fn presented_token_hex(presented: &str) -> Option<&str> {
    if let Some(bare) = bare_hex(presented) {
        return Some(bare);
    }
    if !presented.is_empty() && presented.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(presented);
    }
    None
}

/// Where the URL shim should send the browser after setting the cookie.
/// `/` is rewritten to `/app/` so login lands on the SPA in one hop
/// (avoids `/` → 301 `/app/` losing cookies on some proxies).
fn login_redirect_path(uri: &Uri) -> String {
    let clean = uri_without_token(uri);
    if clean == "/" {
        "/app/".to_string()
    } else {
        clean
    }
}

/// Build the persistent HttpOnly session cookie for a validated bare-hex
/// token. Shared by the `?token=` URL shim and the Bearer re-mint path so
/// both keep identical attributes (SameSite=Strict, 7-day Max-Age, Path=/).
fn mint_session_cookie(bare: &str) -> Cookie<'static> {
    Cookie::build((COOKIE_NAME, bare.to_string()))
        .http_only(true)
        .same_site(SameSite::Strict)
        .path("/")
        // Persistent (survives a browser restart) + self-expiring after
        // COOKIE_MAX_AGE_DAYS — the "stay logged in ≤ 7d" contract.
        .max_age(cookie::time::Duration::days(COOKIE_MAX_AGE_DAYS))
        .build()
}

/// Attach a freshly-minted session cookie to an already-built response.
/// Used when a request authenticated via `Authorization: Bearer` (no valid
/// cookie) so cookie-only clients — browser `EventSource` and WebSocket
/// upgrades, which cannot set an Authorization header — heal on the next
/// request after any successful Bearer REST call.
///
/// ## Pitfalls for future handlers
///
/// - **`POST /me/reset-token`**: the middleware re-mints using the *request's*
///   (now-dead) Bearer hex. The handler returns the NEW token in JSON only —
///   the Set-Cookie on that response may still hold the old hex until the SPA
///   saves the new Bearer and the next REST call re-mints. No privilege
///   issue (old hex no longer resolves), just a dirty intermediate cookie.
///   Prefer the handler minting the new cookie itself if that UX matters.
/// - **Future `/logout` that clears the cookie**: if the SPA still injects a
///   valid Bearer, this function will re-attach a cookie after the handler's
///   clear (later Set-Cookie wins). Clear the token client-side first, or
///   skip re-mint when the response already deletes the session cookie.
fn with_session_cookie(bare: &str, response: Response) -> Response {
    let jar = CookieJar::new().add(mint_session_cookie(bare));
    (jar, response).into_response()
}

/// The middleware itself, plumbed via `from_fn_with_state`.
///
/// Order of checks (v0.8.20 — cookie BEFORE header, the ownership-leak fix):
///
/// 0. `Bearer ccteam-enroll:…` → an access token: judged by its own scope and
///    route table ([`token_reach`]), whatever else the request carries.
/// 1. If `auth.enabled = false` → pass through (loopback = owner = admin).
/// 2. Query string `?token=` present + valid → set HttpOnly cookie + 302
///    redirect to URI minus the `token` parameter (an explicit login link
///    always wins — it (re)establishes the cookie).
/// 3. Cookie value valid → pass through (the CURRENT login; checked before the
///    Authorization header so a stale `Bearer` the SPA fetch shim still injects
///    can't shadow a freshly-set tenant cookie).
/// 4. Bearer header valid → pass through + **re-mint the session cookie** when
///    the request reached this branch (cookie missing/invalid). Cookieless
///    clients (curl, iOS-PWA localStorage Bearer) keep working; after one
///    successful REST call the cookie is restored for EventSource / WS.
///    A satellite join/agent token (a machine credential) passes only on its
///    own routes, never gets the cookie, and is refused anywhere else with
///    403 `MACHINE_CREDENTIAL_SCOPE`.
/// 5. Else → 401 plain-text "auth required".
pub async fn auth_layer(
    State(app): State<AppState>,
    jar: CookieJar,
    mut req: Request,
    next: Next,
) -> Response {
    let auth = app.auth.clone();
    // A file-preview link authenticates by itself, as the identity that minted
    // it; a login only extends how long the link stays open (#263).
    if let Some(access) =
        crate::routes::files::preview_access(&app, req.method(), req.uri(), req.headers(), &jar)
    {
        return match access {
            Ok(grant) => {
                req.extensions_mut().insert(grant.identity.clone());
                req.extensions_mut().insert(grant);
                next.run(req).await
            }
            Err(response) => response,
        };
    }
    // An access token is judged as one before anything else can answer for the
    // request, and never becomes a browser session: no cookie is minted.
    if let Some(bearer) = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(parse_bearer)
        .filter(|bearer| bearer.starts_with(ENROLL_BEARER_PREFIX))
    {
        match access_token_identity(&app, bearer, req.method(), req.uri().path()) {
            Ok(identity) => {
                req.extensions_mut().insert(identity);
                return next.run(req).await;
            }
            Err(response) => return *response,
        }
    }
    if !auth.enabled {
        // Loopback / --no-auth: the local operator IS the owner → admin identity.
        req.extensions_mut().insert(Identity::admin());
        return next.run(req).await;
    }
    let Some(expected) = auth.current_token() else {
        // Defensive: enabled=true but no token loaded → fail closed.
        return (StatusCode::INTERNAL_SERVER_ERROR, "auth misconfigured").into_response();
    };
    let expected = expected.as_str();
    // v0.8.18 档1 — the bootstrap token → admin; per-user tokens → their tenant.
    let tenants = app.paths.users_dir();

    // 1. URL shim — an explicit `?token=ccteam:<hex>` (or bare hex) login link
    //    ALWAYS wins: it (re)establishes the session cookie so a fresh login
    //    replaces a stale one. The cookie stores the BARE hex presented (admin
    //    OR per-user), so the carry-over below resolves to the SAME identity.
    //    `query_token` percent-decodes so SPA `encodeURIComponent` (`ccteam%3A…`)
    //    and CLI unencoded links both resolve. Bare hex is accepted too (the
    //    login form asks for hex only; a hand-pasted `?token=<hex>` must work).
    if let Some(q) = req.uri().query() {
        if let Some(presented) = query_token(q) {
            if let Some(bare) = presented_token_hex(&presented) {
                if resolve_identity(bare, expected, &tenants).is_some() {
                    // Prefer landing on the SPA shell after login: bare `/`
                    // would 301 → `/app/` as a second hop, which some
                    // browser/proxy stacks drop Set-Cookie across.
                    let clean = login_redirect_path(req.uri());
                    let jar = jar.add(mint_session_cookie(bare));
                    return (jar, Redirect::to(&clean)).into_response();
                }
            }
        }
    }

    // 2. Session cookie — the CURRENT login. Checked BEFORE the Authorization
    //    header so a freshly-set tenant cookie is NOT shadowed by a stale admin
    //    `Bearer` the SPA fetch shim still injects from a prior login. This is
    //    the v0.8.20 ownership-leak fix: header-first let a cached admin token
    //    outrank the fresh tenant cookie → a tenant's new project landed under
    //    the admin pool (`user:web-api`) instead of `user:<tenant>`.
    if let Some(cookie_val) = cookie_token(&jar) {
        if let Some(id) = resolve_identity(cookie_val, expected, &tenants) {
            let wire = format!("{TOKEN_PREFIX}{cookie_val}");
            req.extensions_mut().insert(id);
            req.extensions_mut().insert(PresentedToken(wire));
            return next.run(req).await;
        }
    }

    // 3. Authorization header — fallback for cookieless clients: API callers
    //    (curl) and iOS-PWA where the standalone switch drops the cookie and the
    //    token survives only in localStorage (injected as Bearer by the SPA).
    //    Reaching here means the cookie was missing or invalid → mint it from
    //    the Bearer so EventSource / WebSocket (header-less) heal after any
    //    successful REST call. Host join/agent tokens are NOT web session
    //    principals and must not receive the SPA cookie.
    if let Some(h) = req.headers().get(header::AUTHORIZATION) {
        if let Some(presented) = parse_bearer(h) {
            if let Some(bare) = bare_hex(presented) {
                if let Some(id) = resolve_identity(bare, expected, &tenants) {
                    // Own the token before the &mut borrow (it borrows req.headers).
                    let bare = bare.to_string();
                    let presented = presented.to_string();
                    req.extensions_mut().insert(id);
                    req.extensions_mut().insert(PresentedToken(presented));
                    let response = next.run(req).await;
                    return with_session_cookie(&bare, response);
                }
                // A satellite join / agent token authenticates its own
                // machine routes and nothing else (see
                // `machine_route_allowed`).
                if let Some(id) = resolve_host_token(bare, &app.paths.root) {
                    if !machine_route_allowed(&id, req.method(), req.uri().path()) {
                        tracing::warn!(
                            identity = %id.id,
                            method = %req.method(),
                            path = %req.uri().path(),
                            "refused a machine credential outside its routes"
                        );
                        return (
                            StatusCode::FORBIDDEN,
                            Json(json!({
                                "error": "MACHINE_CREDENTIAL_SCOPE",
                                "message": "a satellite credential only authenticates its own host routes",
                            })),
                        )
                            .into_response();
                    }
                    let presented = presented.to_string();
                    req.extensions_mut().insert(id);
                    req.extensions_mut().insert(PresentedToken(presented));
                    return next.run(req).await;
                }
            }
        }
    }

    // 5. Unauthenticated request for the SPA shell (index.html + hashed bundle +
    //    the `/` → `/app/` redirect): SERVE it instead of 401. The bundle carries
    //    no secrets, and the browser MUST load it so the client-side token flow
    //    (TokenEntryPage) can prompt for a token — otherwise the browser renders
    //    a raw plain-text "auth required" and the login UI never appears. Every
    //    `/api/*` route stays gated (not a shell path → falls through to 401
    //    below), and the `?token=` URL shim (step 1) still runs first, so a login
    //    link continues to establish the session cookie. GET-only: the shell is
    //    never mutated.
    if req.method() == Method::GET && is_public_shell_path(req.uri().path()) {
        return next.run(req).await;
    }

    (StatusCode::UNAUTHORIZED, "auth required").into_response()
}

/// Browser-origin guard (#252), layered OUTSIDE every router this server
/// mounts (the stateful tree, `/health`, `/mcp`, the `/dsh/` proxy and the DSH
/// companion listener), so a route added later is covered without opting in.
///
/// Two browser attacks it closes, neither of which auth alone can stop:
///
/// - **Cross-site WebSocket / form posts.** Browsers apply no same-origin
///   policy to a WebSocket handshake, and a plain form POST needs no CORS
///   preflight. A loopback server runs with auth OFF (every request is the
///   admin), so any page the user visited could open `/ws/chat` and drive
///   agents. With auth ON the `SameSite=Strict` cookie already refuses to ride
///   along; this is the second wall. Rule: a request that carries `Origin`
///   and is a WebSocket upgrade or a non-safe method must come from the
///   origin it addresses — `Origin`'s host:port equals `Host` (or the
///   reverse proxy's `X-Forwarded-Host`; for a host named without a port,
///   the Origin's port may equal its scheme default, `X-Forwarded-Port`, or
///   `X-Forwarded-Proto`'s default — alternatives, not overrides).
///   `Origin: null` never matches.
/// - **DNS rebinding.** A name the attacker controls resolves to 127.0.0.1,
///   so the browser treats the loopback server as the attacker's own origin
///   and sends no `Origin` on reads. The only tell is `Host`, which carries
///   the attacker's name. So while auth is OFF, `Host` must be `localhost`
///   or an IP literal (any port): rebinding needs a DNS name the attacker
///   owns, and an IP literal keeps an explicit `--no-auth` LAN bind reachable
///   by address. A request without a `Host` is refused too.
///
/// Requests without `Origin` — satellites dialing in, the CLI, MCP clients,
/// curl — are not browser requests and pass the first rule untouched.
pub async fn origin_guard(State(app): State<AppState>, req: Request, next: Next) -> Response {
    if let Err(reason) =
        check_browser_request(app.auth.enabled, req.method(), req.headers(), req.uri())
    {
        tracing::warn!(
            method = %req.method(),
            path = %req.uri().path(),
            host = ?req.headers().get(header::HOST),
            origin = ?req.headers().get(header::ORIGIN),
            reason,
            "refused a browser request from a foreign origin or host"
        );
        return (StatusCode::FORBIDDEN, reason).into_response();
    }
    next.run(req).await
}

/// The pure decision behind [`origin_guard`]; `Err` carries the 403 body.
pub(crate) fn check_browser_request(
    auth_enabled: bool,
    method: &Method,
    headers: &HeaderMap,
    uri: &Uri,
) -> Result<(), &'static str> {
    // HTTP/1.1 carries the target in `Host`; HTTP/2 in `:authority`, which
    // hyper surfaces as the URI authority.
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .or_else(|| uri.authority().map(|a| a.as_str()));
    if !auth_enabled && !host.is_some_and(is_rebinding_safe_host) {
        return Err(
            "forbidden: without auth this server answers only localhost or IP-address hosts",
        );
    }
    let Some(origin) = headers.get(header::ORIGIN) else {
        return Ok(());
    };
    let safe = matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
    if safe && !is_websocket_upgrade(headers) {
        return Ok(());
    }
    let Some((origin_host, origin_port)) = origin.to_str().ok().and_then(parse_origin) else {
        return Err("forbidden: cross-origin request");
    };
    // A chain of proxies appends; the first entry is the client-facing one.
    let first = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .map(str::trim)
    };
    let forwarded = first("x-forwarded-host");
    // A host named WITHOUT a port. A proxy that rewrites `Host` to the bare
    // public name (nginx `proxy_set_header Host $host`) may report the public
    // port as `X-Forwarded-Port`, or the scheme as `X-Forwarded-Proto`. Those
    // describe SOME hop of the chain — behind a TLS edge, nginx reports its
    // own `http` / 80 while the browser's origin is https / 443 — so each is
    // an alternative the Origin's port may equal, alongside the Origin
    // scheme's own default; none of them overrides the others. An explicit
    // port in `Host` / `X-Forwarded-Host` must match exactly.
    let forwarded_port = first("x-forwarded-port").and_then(|p| p.parse::<u16>().ok());
    let proto_port = match first("x-forwarded-proto")
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("https") => Some(443),
        Some("http") => Some(80),
        _ => None,
    };
    let (want, origin_default) = origin_port;
    let portless_ok =
        want == origin_default || forwarded_port == Some(want) || proto_port == Some(want);
    let matches = |candidate: &str| {
        parse_authority(candidate).is_some_and(|(h, p)| {
            h.eq_ignore_ascii_case(&origin_host)
                && match p {
                    Some(port) => port == want,
                    None => portless_ok,
                }
        })
    };
    if host.is_some_and(matches) || forwarded.is_some_and(matches) {
        Ok(())
    } else {
        Err("forbidden: cross-origin request")
    }
}

fn is_websocket_upgrade(headers: &HeaderMap) -> bool {
    headers
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
}

/// `host[:port]` → (host, explicit port). IPv6 hosts keep their brackets.
/// Userinfo (`user@host`) is never a valid `Host` / `Origin` authority.
fn parse_authority(raw: &str) -> Option<(String, Option<u16>)> {
    let raw = raw.trim();
    if raw.is_empty() || raw.contains('@') {
        return None;
    }
    let authority: axum::http::uri::Authority = raw.parse().ok()?;
    Some((authority.host().to_string(), authority.port_u16()))
}

/// A serialized origin (`scheme://host[:port]`) → (host, (effective port,
/// scheme default port)). The scheme default stands in for a `Host` /
/// `X-Forwarded-Host` that omits its port. `null` and anything with a path,
/// query or non-web scheme are not origins.
fn parse_origin(raw: &str) -> Option<(String, (u16, u16))> {
    let (scheme, rest) = raw.split_once("://")?;
    let default_port = match scheme.to_ascii_lowercase().as_str() {
        "http" => 80,
        "https" => 443,
        _ => return None,
    };
    if rest.contains(['/', '?', '#']) {
        return None;
    }
    let (host, port) = parse_authority(rest)?;
    Some((host, (port.unwrap_or(default_port), default_port)))
}

/// `localhost` or an IP literal (`[v6]` keeps its brackets in an authority).
/// A DNS-rebinding attack can only present a name the attacker controls, so
/// these are the hosts it can never produce.
fn is_rebinding_safe_host(raw: &str) -> bool {
    parse_authority(raw).is_some_and(|(host, _)| {
        let bare = host
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(&host);
        host.eq_ignore_ascii_case("localhost") || bare.parse::<std::net::IpAddr>().is_ok()
    })
}

/// Paths that make up the public SPA shell — the SPA `index.html` (any
/// `/app` route, resolved client-side by react-router), the vite hashed bundle
/// (`/assets/spa/...`), and the bare-domain `/` → `/app/` redirect. These are
/// served to unauthenticated visitors (see [`auth_layer`] step 5) so the
/// in-browser token flow can run; they hold no project state or secrets. Every
/// other path — notably all of `/api/...` — stays behind the token gate.
fn is_public_shell_path(path: &str) -> bool {
    path == "/"
        || path == "/app"
        || path.starts_with("/app/")
        || path.starts_with("/assets/spa/")
        // The PWA manifest + icons: the BROWSER fetches these, anonymously
        // (a manifest request carries no cookie and no Bearer), so gating them
        // means a phone can never install the app. They carry no secrets —
        // the same content the public shell already serves under `/app/`.
        || crate::routes::assets::is_root_pwa_file(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_bearer_accepts_correct_token() {
        assert!(validate_bearer("ccteam:deadbeef", "deadbeef"));
    }

    #[test]
    fn validate_bearer_rejects_wrong_hex() {
        assert!(!validate_bearer("ccteam:deadbeef", "deadbeee"));
    }

    #[test]
    fn validate_bearer_rejects_missing_prefix() {
        assert!(!validate_bearer("Bearer deadbeef", "deadbeef"));
        assert!(!validate_bearer("deadbeef", "deadbeef"));
    }

    #[test]
    fn validate_bearer_rejects_length_mismatch() {
        assert!(!validate_bearer("ccteam:dead", "deadbeef"));
        assert!(!validate_bearer("ccteam:deadbeefdeadbeef", "deadbeef"));
    }

    #[test]
    fn auth_state_wire_token_round_trip() {
        let s = AuthState::enabled("abc123".into());
        assert_eq!(s.wire_token().unwrap(), "ccteam:abc123");
        let off = AuthState::disabled();
        assert!(off.wire_token().is_none());
    }

    #[test]
    fn uri_without_token_strips_only_token_param() {
        let u: Uri = "/foo?token=ccteam:abc&other=1".parse().unwrap();
        assert_eq!(uri_without_token(&u), "/foo?other=1");
        let u2: Uri = "/foo?token=ccteam:abc".parse().unwrap();
        assert_eq!(uri_without_token(&u2), "/foo");
        let u3: Uri = "/foo".parse().unwrap();
        assert_eq!(uri_without_token(&u3), "/foo");
        let u4: Uri = "/foo?other=1&token=abc&another=2".parse().unwrap();
        assert_eq!(uri_without_token(&u4), "/foo?other=1&another=2");
    }

    #[test]
    fn query_token_extracts_value() {
        assert_eq!(
            query_token("token=ccteam:abc").as_deref(),
            Some("ccteam:abc")
        );
        assert_eq!(
            query_token("other=x&token=ccteam:abc").as_deref(),
            Some("ccteam:abc")
        );
        assert_eq!(query_token("other=x"), None);
    }

    #[test]
    fn query_token_percent_decodes_spa_encode_uri_component() {
        // TokenEntryPage: `/?token=${encodeURIComponent("ccteam:<hex>")}`
        // → wire query `token=ccteam%3A…`. Must become wire-format again.
        assert_eq!(
            query_token("token=ccteam%3Adeadbeef").as_deref(),
            Some("ccteam:deadbeef")
        );
        assert_eq!(
            query_token("token=ccteam%3adeadbeef").as_deref(),
            Some("ccteam:deadbeef"),
            "hex digits in percent-escapes are case-insensitive"
        );
        assert_eq!(
            query_token("other=1&token=ccteam%3Aabc&x=y").as_deref(),
            Some("ccteam:abc")
        );
    }

    #[test]
    fn percent_decode_token_rejects_garbage() {
        assert!(percent_decode_token("ccteam%ZZ").is_none());
        assert!(percent_decode_token("ccteam%").is_none());
        assert!(percent_decode_token("ccteam%3").is_none());
    }

    #[test]
    fn presented_token_hex_accepts_wire_and_bare() {
        assert_eq!(presented_token_hex("ccteam:deadbeef"), Some("deadbeef"));
        assert_eq!(presented_token_hex("deadbeef"), Some("deadbeef"));
        assert_eq!(presented_token_hex("Bearer deadbeef"), None);
        assert_eq!(presented_token_hex(""), None);
        assert_eq!(presented_token_hex("not-hex!"), None);
    }

    #[test]
    fn login_redirect_path_lands_on_spa_from_root() {
        let root: Uri = "/?token=ccteam:abc".parse().unwrap();
        assert_eq!(login_redirect_path(&root), "/app/");
        let nested: Uri = "/project/demo?token=ccteam:abc".parse().unwrap();
        assert_eq!(login_redirect_path(&nested), "/project/demo");
        let app: Uri = "/app/?token=ccteam:abc".parse().unwrap();
        assert_eq!(login_redirect_path(&app), "/app/");
    }

    #[test]
    fn parse_bearer_strips_prefix() {
        let h = HeaderValue::from_static("Bearer ccteam:abc");
        assert_eq!(parse_bearer(&h), Some("ccteam:abc"));
        let h2 = HeaderValue::from_static("Basic ccteam:abc");
        assert_eq!(parse_bearer(&h2), None);
    }

    #[test]
    fn is_loopback_recognizes_127_and_v6() {
        let v4: SocketAddr = "127.0.0.1:7331".parse().unwrap();
        assert!(is_loopback(&v4));
        let v6: SocketAddr = "[::1]:7331".parse().unwrap();
        assert!(is_loopback(&v6));
        let lan: SocketAddr = "192.168.1.5:7331".parse().unwrap();
        assert!(!is_loopback(&lan));
        let any: SocketAddr = "0.0.0.0:7331".parse().unwrap();
        assert!(!is_loopback(&any));
    }

    #[test]
    fn is_public_shell_path_covers_spa_shell_but_never_the_api() {
        // SPA shell + redirect root are public.
        assert!(is_public_shell_path("/"));
        assert!(is_public_shell_path("/app"));
        assert!(is_public_shell_path("/app/"));
        assert!(is_public_shell_path("/app/chat/s/s1"));
        assert!(is_public_shell_path("/assets/spa/index-abc123.js"));
        // PWA install files are fetched anonymously by the browser.
        assert!(is_public_shell_path("/manifest.json"));
        assert!(is_public_shell_path("/icon-192.png"));
        assert!(is_public_shell_path("/sw.js"));
        // The API and every other gated surface are NOT.
        assert!(!is_public_shell_path("/api/v1/auth/token"));
        assert!(!is_public_shell_path("/api/v1/projects/demo/sessions"));
        assert!(!is_public_shell_path("/health"));
        // No prefix-confusion: a path that merely starts with "/app" but is not
        // under the shell must not slip through.
        assert!(!is_public_shell_path("/apple"));
    }

    /// #268 — the one list a new route has to be added to. A route outside a
    /// project or session defaults to login-only, one under a project defaults
    /// to reachable; either way this test fails until somebody has decided.
    #[test]
    fn every_documented_route_has_a_decided_token_reach() {
        use std::collections::BTreeSet;
        let login_only: BTreeSet<&str> = [
            "DELETE /api/v1/enroll/{id}",
            "DELETE /api/v1/hosts/{host}",
            "DELETE /api/v1/projects/{slug}/terminals/{tid}",
            "DELETE /api/v1/users/{id}",
            "GET /api/v1/auth/token",
            "GET /api/v1/config/im",
            "GET /api/v1/config/im/slack/app-manifest",
            "GET /api/v1/config/im/slack/user-id-candidates",
            "GET /api/v1/config/im/telegram/chat-id",
            "GET /api/v1/dsh/status",
            "GET /api/v1/enroll",
            "GET /api/v1/hosts/join-token",
            "GET /api/v1/hosts/{host}/vendors/{vendor}/install/{job_id}",
            "GET /api/v1/me/im",
            "GET /api/v1/me/im/lark/open-id-candidates",
            "GET /api/v1/me/im/slack/user-id-candidates",
            "GET /api/v1/me/im/telegram/chat-id-candidates",
            "GET /api/v1/projects/{slug}/cross-project",
            "GET /api/v1/projects/{slug}/terminals",
            "GET /api/v1/terminals",
            "GET /api/v1/users",
            "GET /api/v1/users/{id}/link",
            "PATCH /api/v1/projects/{slug}/terminals/{tid}",
            "POST /api/v1/config/im/telegram/chat-id/start",
            "POST /api/v1/dsh/start",
            "POST /api/v1/dsh/stop",
            "POST /api/v1/enroll",
            "POST /api/v1/hosts/join",
            "POST /api/v1/hosts/join-token",
            "POST /api/v1/hosts/{host}/register-mcp",
            "POST /api/v1/hosts/{host}/vendors/{vendor}/install",
            "POST /api/v1/me/reset-token",
            "POST /api/v1/projects/{slug}/enroll",
            "POST /api/v1/projects/{slug}/terminals",
            "POST /api/v1/users",
            "PUT /api/v1/config/im/lark",
            "PUT /api/v1/config/im/slack",
            "PUT /api/v1/config/im/slack/allowed-users",
            "PUT /api/v1/config/im/telegram",
            "PUT /api/v1/config/im/{platform}/require-mention",
            "PUT /api/v1/me/im",
            "PUT /api/v1/me/im/lark/allowed-users",
            "PUT /api/v1/me/im/slack/allowed-users",
            "PUT /api/v1/me/im/telegram/allowed-chats",
            "PUT /api/v1/me/im/{platform}/require-mention",
            "PUT /api/v1/projects/{slug}/cross-project",
            "PUT /api/v1/users/{id}/im",
        ]
        .into();
        let all_projects: BTreeSet<&str> = [
            "DELETE /api/v1/projects/{slug}",
            "GET /api/v1/hosts",
            "GET /api/v1/hosts/{host}",
            "GET /api/v1/status",
            "GET /api/v1/usage",
            "GET /api/v1/vendors/claude/accounts",
            "GET /api/v1/vendors/quota",
            "POST /api/v1/projects",
            "POST /api/v1/projects/import",
        ]
        .into();
        // Any token: named one by one outside a project, by subtree inside one.
        let any: BTreeSet<&str> = [
            "GET /api/v1/agents/events",
            "GET /api/v1/agents/graph",
            "GET /api/v1/capabilities",
            "GET /api/v1/marketplace",
            "GET /api/v1/marketplace/{id}/body",
            "GET /api/v1/me",
            "GET /api/v1/models",
            "GET /api/v1/projects",
            "GET /api/v1/projects/{slug}",
            "GET /api/v1/skills",
        ]
        .into();
        let any_under_a_project = [
            "artifact_queue",
            "artifact_status",
            "cost_history",
            "evolution",
            "external-sessions",
            "file",
            "files",
            "flow-runs",
            "jobs",
            "marketplace",
            "mcp-servers",
            "roles",
            "routing",
            "sessions",
            "skills",
            "uploads",
        ];

        let spec = crate::routes::openapi::openapi_spec();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for (path, item) in &spec.paths.paths {
            for (method, present) in [
                (Method::GET, item.get.is_some()),
                (Method::POST, item.post.is_some()),
                (Method::PUT, item.put.is_some()),
                (Method::PATCH, item.patch.is_some()),
                (Method::DELETE, item.delete.is_some()),
            ] {
                if !present {
                    continue;
                }
                let op = format!("{method} {path}");
                // `{param}` segments become ordinary values, as on the wire.
                let concrete = path.replace(['{', '}', '*'], "");
                let subtree = path
                    .strip_prefix("/api/v1/projects/{slug}/")
                    .map(first_segment);
                let expected = if login_only.contains(op.as_str()) {
                    TokenReach::LoginOnly
                } else if all_projects.contains(op.as_str()) {
                    TokenReach::AllProjects
                } else if any.contains(op.as_str())
                    || path.starts_with("/api/v1/sessions/")
                    || subtree.is_some_and(|s| any_under_a_project.contains(&s))
                {
                    TokenReach::Any
                } else {
                    panic!("{op}: decide what an access token may do with it, then list it here");
                };
                assert_eq!(token_reach(&method, &concrete), expected, "{op}");
                seen.insert(op);
            }
        }
        for listed in login_only.iter().chain(&all_projects).chain(&any) {
            assert!(seen.contains(*listed), "{listed} is listed but gone");
        }
    }

    /// Everything the OpenAPI document does not carry: sockets, the legacy
    /// action routes, the internal ledger intake, the console's own pages.
    #[test]
    fn undocumented_routes_have_a_decided_token_reach() {
        for path in [
            "/ws/chat",
            "/ws/demo/terminals/t1",
            "/internal/hook/flow-run/started",
            "/api/docs",
            "/",
            "/app/",
            "/project/demo",
            "/api/v1/hosts/channel",
            "/api/v1/hosts/exec/nonce",
            "/api/v1/not-yet-invented",
        ] {
            for method in [Method::GET, Method::POST] {
                assert_eq!(
                    token_reach(&method, path),
                    TokenReach::LoginOnly,
                    "{method} {path}"
                );
            }
        }
        for path in ["/api/demo/pause", "/api/demo/s1/btw"] {
            assert_eq!(token_reach(&Method::POST, path), TokenReach::Any, "{path}");
        }
    }

    #[test]
    fn a_pinned_token_sees_one_project_and_nothing_by_ownership_alone() {
        use ccteam_core::enroll::EnrollScope;
        let token = |scope, owner: &str| {
            Identity::of_token(&EnrollCredential {
                id: "ab".into(),
                secret: "s".into(),
                scope,
                owner: owner.into(),
                label: Some("ci".into()),
                created_at: chrono::Utc::now(),
            })
        };
        let pin = |slug: &str| EnrollScope::Project { slug: slug.into() };

        let pinned = token(pin("alpha"), "user:web-api");
        assert!(pinned.can_see_project("alpha", Some("user:web-api")));
        assert!(!pinned.can_see_project("beta", Some("user:web-api")));
        assert!(!pinned.can_see_owner(Some("user:web-api")), "fails closed");
        assert!(!pinned.sees_whole_fleet());
        // The pin narrows ownership, it never replaces it.
        assert!(!token(pin("alpha"), "user:u1").can_see_project("alpha", Some("user:u2")));

        let all = token(EnrollScope::User, "user:web-api");
        assert!(all.can_see_project("beta", Some("user:web-api")));
        assert!(all.sees_whole_fleet());
        // What it creates belongs to its user, exactly like a login's.
        assert_eq!(pinned.owner_tag(), Identity::admin().owner_tag());
    }

    /// Cross-user fix (2026-07-28) — the ACL choke point must recognise EVERY project-addressed
    /// route family. The regression it guards: `/api/{slug}/…` (actions +
    /// pane snapshots) and `/ws/{slug}/…` (PTY) named a project but were not
    /// matched here, so they ran with no ownership check at all — a tenant
    /// could snapshot or attach a terminal to another user's project.
    #[test]
    fn project_slug_from_path_covers_every_project_addressed_family() {
        // REST resource tree.
        assert_eq!(
            project_slug_from_path("/api/v1/projects/demo"),
            Some("demo")
        );
        assert_eq!(
            project_slug_from_path("/api/v1/projects/demo/sessions"),
            Some("demo")
        );
        // Legacy per-project actions + pane snapshots.
        assert_eq!(project_slug_from_path("/api/demo/pause"), Some("demo"));
        assert_eq!(
            project_slug_from_path("/api/demo/s7/inject_decision"),
            Some("demo")
        );
        assert_eq!(
            project_slug_from_path("/api/demo/pane-snapshot.ansi"),
            Some("demo")
        );
        assert_eq!(
            project_slug_from_path("/api/demo/s7/pane-snapshot.ansi"),
            Some("demo")
        );
        // Project-scoped sockets.
        assert_eq!(project_slug_from_path("/ws/demo/pty"), Some("demo"));
        assert_eq!(project_slug_from_path("/ws/demo/s7/pty"), Some("demo"));

        // NOT project-addressed: the collection, the import action, the
        // versioned tree, the docs UI, the identity-scoped chat socket, and
        // anything outside these prefixes.
        assert_eq!(project_slug_from_path("/api/v1/projects"), None);
        assert_eq!(project_slug_from_path("/api/v1/projects/"), None);
        assert_eq!(project_slug_from_path("/api/v1/projects/import"), None);
        assert_eq!(project_slug_from_path("/api/v1/status"), None);
        assert_eq!(project_slug_from_path("/api/v1/sessions/s1/turn"), None);
        assert_eq!(project_slug_from_path("/api/docs"), None);
        assert_eq!(
            project_slug_from_path("/api/docs/scalar-standalone.js"),
            None
        );
        assert_eq!(project_slug_from_path("/ws/chat"), None);
        assert_eq!(project_slug_from_path("/app/chat/s/s1"), None);
        assert_eq!(project_slug_from_path("/health"), None);
    }

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.append(*k, HeaderValue::from_static(v));
        }
        h
    }

    fn check(auth: bool, method: Method, pairs: &[(&'static str, &'static str)]) -> bool {
        let uri: Uri = "/api/v1/x".parse().unwrap();
        check_browser_request(auth, &method, &headers(pairs), &uri).is_ok()
    }

    #[test]
    fn origin_guard_host_rule_applies_only_without_auth() {
        assert!(check(false, Method::GET, &[("host", "127.0.0.1:7331")]));
        assert!(check(false, Method::GET, &[("host", "localhost")]));
        assert!(check(false, Method::GET, &[("host", "[::1]:7331")]));
        assert!(!check(false, Method::GET, &[("host", "evil.example:7331")]));
        assert!(!check(
            false,
            Method::GET,
            &[("host", "127.0.0.1.evil.example")]
        ));
        assert!(!check(false, Method::GET, &[("host", "user@127.0.0.1")]));
        assert!(!check(false, Method::GET, &[]), "no Host at all");
        // An explicit `--no-auth` LAN bind stays reachable by address: an IP
        // literal is never what a rebinding attacker can put in `Host`.
        assert!(check(false, Method::GET, &[("host", "192.168.1.20:7331")]));
        assert!(check(false, Method::GET, &[("host", "[fd00::5]:7331")]));
        assert!(!check(false, Method::GET, &[("host", "ccteam.lan:7331")]));
        // Auth on: any Host (LAN IP, DNS name) is the operator's choice.
        assert!(check(true, Method::GET, &[("host", "ccteam.lan:7331")]));
        // HTTP/2 carries the target in :authority (the URI), not `Host`.
        let uri: Uri = "http://localhost:7331/api/v1/x".parse().unwrap();
        assert!(check_browser_request(false, &Method::GET, &HeaderMap::new(), &uri).is_ok());
    }

    #[test]
    fn origin_guard_origin_rule_covers_upgrades_and_non_safe_methods() {
        let foreign = [
            ("host", "127.0.0.1:7331"),
            ("origin", "http://evil.example"),
        ];
        assert!(
            check(true, Method::GET, &foreign),
            "plain GET is not checked"
        );
        assert!(check(true, Method::OPTIONS, &foreign));
        for m in [Method::POST, Method::PUT, Method::PATCH, Method::DELETE] {
            assert!(!check(true, m.clone(), &foreign), "{m} with foreign Origin");
        }
        let upgrade = [
            ("host", "127.0.0.1:7331"),
            ("origin", "http://evil.example"),
            ("upgrade", "WebSocket"),
        ];
        assert!(!check(true, Method::GET, &upgrade), "WS upgrade is checked");
        // Same origin, including scheme-default ports on either side.
        assert!(check(
            true,
            Method::POST,
            &[
                ("host", "127.0.0.1:7331"),
                ("origin", "http://127.0.0.1:7331")
            ]
        ));
        assert!(check(
            true,
            Method::POST,
            &[
                ("host", "ccteam.example.com"),
                ("origin", "https://ccteam.example.com")
            ]
        ));
        assert!(check(
            true,
            Method::POST,
            &[
                ("host", "Ccteam.Example.com:443"),
                ("origin", "https://ccteam.example.com")
            ]
        ));
        assert!(!check(
            true,
            Method::POST,
            &[
                ("host", "ccteam.example.com"),
                ("origin", "https://ccteam.example.com:8443")
            ]
        ));
        assert!(check(
            true,
            Method::POST,
            &[("host", "[::1]:7331"), ("origin", "http://[::1]:7331")]
        ));
        // Reverse proxy: the first X-Forwarded-Host entry is the public host.
        assert!(check(
            true,
            Method::POST,
            &[
                ("host", "127.0.0.1:7331"),
                ("origin", "https://ccteam.example.com"),
                ("x-forwarded-host", "ccteam.example.com, inner.proxy"),
            ]
        ));
        // Not origins: opaque, path-bearing, non-web scheme, garbage.
        for bad in [
            "null",
            "http://127.0.0.1:7331/x",
            "file://127.0.0.1:7331",
            "127.0.0.1:7331",
            "",
        ] {
            let h = [("host", "127.0.0.1:7331"), ("origin", bad)];
            assert!(!check(true, Method::POST, &h), "Origin {bad:?}");
        }
        // No Origin at all = not a browser request.
        assert!(check(true, Method::POST, &[("host", "127.0.0.1:7331")]));
    }

    #[test]
    fn origin_guard_honours_the_proxy_reported_port_and_scheme() {
        let post = |pairs: &[(&'static str, &'static str)]| check(true, Method::POST, pairs);
        // nginx `proxy_set_header Host $host` drops a non-default public port.
        let origin = ("origin", "https://ccteam.example.com:8443");
        assert!(!post(&[("host", "ccteam.example.com"), origin]));
        assert!(post(&[
            ("host", "ccteam.example.com"),
            ("x-forwarded-port", "8443"),
            origin
        ]));
        assert!(post(&[
            ("host", "127.0.0.1:7331"),
            ("x-forwarded-host", "ccteam.example.com"),
            ("x-forwarded-port", "8443, 7331"),
            origin
        ]));
        assert!(
            !post(&[
                ("host", "ccteam.example.com"),
                ("x-forwarded-port", "9443"),
                origin
            ]),
            "a different public port is a different origin"
        );
        assert!(
            !post(&[
                ("host", "evil.example"),
                ("x-forwarded-port", "8443"),
                origin
            ]),
            "the host must still match"
        );
        assert!(
            !post(&[
                ("host", "ccteam.example.com:9443"),
                ("x-forwarded-port", "8443"),
                origin
            ]),
            "an explicit port in Host wins over X-Forwarded-Port"
        );
        // TLS edge (Cloudflare / a cloud LB) → nginx on :80 → daemon: nginx
        // reports ITS hop (`X-Forwarded-Proto: http`, port 80), while the
        // browser's origin is the public https one. The reported values are
        // alternatives to the Origin's own default port, never overrides.
        let tls_origin = ("origin", "https://ccteam.example.com");
        assert!(post(&[
            ("host", "ccteam.example.com"),
            ("x-forwarded-proto", "http"),
            tls_origin
        ]));
        assert!(post(&[
            ("host", "ccteam.example.com"),
            ("x-forwarded-proto", "http"),
            ("x-forwarded-port", "80"),
            tls_origin
        ]));
        // The proxy-reported scheme alone also vouches for its default port.
        assert!(post(&[
            ("host", "ccteam.example.com"),
            ("x-forwarded-proto", "https"),
            ("origin", "https://ccteam.example.com:443")
        ]));
        assert!(
            !post(&[
                ("host", "ccteam.example.com"),
                ("x-forwarded-proto", "http"),
                ("origin", "https://ccteam.example.com:8443")
            ]),
            "a non-default port nobody reported is still refused"
        );
        // Junk in X-Forwarded-Port is ignored, not trusted.
        assert!(!post(&[
            ("host", "ccteam.example.com"),
            ("x-forwarded-port", "eighty"),
            origin
        ]));
    }

    #[test]
    fn bare_hex_strips_only_the_wire_prefix() {
        assert_eq!(bare_hex("ccteam:deadbeef"), Some("deadbeef"));
        assert_eq!(bare_hex("deadbeef"), None);
        assert_eq!(bare_hex("Bearer ccteam:x"), None);
    }

    #[test]
    fn can_see_owner_admin_sees_non_tenant_tenant_sees_own() {
        // 档1 owner ruling: the admin/operator does NOT see a per-user tenant's
        // projects (`user:<id>`), but DOES see its own pool, unowned, + IM-owned.
        let admin = Identity::admin();
        assert_eq!(admin.owner_tag(), "user:web-api");
        assert!(admin.can_see_owner(Some("user:web-api")), "own admin pool");
        assert!(admin.can_see_owner(None), "unowned legacy/CLI project");
        assert!(admin.can_see_owner(Some("telegram:123")), "IM-owned");
        assert!(
            !admin.can_see_owner(Some("user:u1")),
            "a tenant's project is PRIVATE from admin"
        );

        let t = Identity::tenant("u1".to_string());
        assert_eq!(t.owner_tag(), "user:u1");
        assert!(t.can_see_owner(Some("user:u1")), "owns it");
        assert!(!t.can_see_owner(Some("user:u2")), "another tenant's");
        assert!(!t.can_see_owner(None), "legacy/admin-pool project");
        assert!(!t.can_see_owner(Some("telegram:1")), "IM-owned");
        assert!(
            !t.can_see_owner(Some("user:web-api")),
            "the admin pool is not the tenant's"
        );
    }

    #[test]
    fn is_tenant_owned_only_for_per_user_tags() {
        assert!(ccteam_core::identity::is_tenant_owned(Some("user:u1")));
        assert!(ccteam_core::identity::is_tenant_owned(Some("user:abc123")));
        assert!(
            !ccteam_core::identity::is_tenant_owned(Some("user:web-api")),
            "shared admin pool"
        );
        assert!(
            !ccteam_core::identity::is_tenant_owned(Some("telegram:1")),
            "IM-owned"
        );
        assert!(!ccteam_core::identity::is_tenant_owned(None), "unowned");
    }

    #[test]
    fn resolve_identity_admin_tenant_and_unknown() {
        use ccteam_core::tenants::TenantRegistry;
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("users");
        let mut reg = TenantRegistry::default();
        let alice = reg.add("alice");
        reg.save(&path).unwrap();

        // The bootstrap (admin) hex → the admin/owner identity.
        let admin = resolve_identity("adminhex", "adminhex", &path).unwrap();
        assert!(admin.is_admin);
        assert_eq!(admin.id, "admin");
        // A per-user token → that tenant (not admin).
        let t = resolve_identity(&alice.web_token, "adminhex", &path).unwrap();
        assert!(!t.is_admin);
        assert_eq!(t.id, alice.id);
        // Neither → None.
        assert!(resolve_identity("nope", "adminhex", &path).is_none());
    }
}
