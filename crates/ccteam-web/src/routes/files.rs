//! #219: project-contained, read-only files and sandboxed HTML previews.
//! A preview link is a capability signed for the identity that minted it,
//! never a web bearer: even cookieless requests from an opaque sandbox pass the
//! ordinary project ACL as that identity. #263: anyone holding a link can open
//! it for [`PREVIEW_PUBLIC_TTL`]; a signed-in ccteam visitor can open it at any
//! time.
//!
//! #265: two forms of link lead to the same grant. The signed ticket carries
//! everything in its URL and backs the previews the console opens by itself;
//! the short `/s/<id>/` link is what people pass around, and is created only
//! when someone shares a document (see [`FileShares`]).

use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::Read,
    path::{Component, Path as FsPath, PathBuf},
    sync::Mutex,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::get,
    Extension, Json, Router,
};
use axum_extra::extract::CookieJar;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use hmac::Mac as _;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{auth::Identity, state::AppState};

/// Hard ceiling for any single flat directory's direct children so an
/// unbounded flat folder can never exhaust memory.
const MAX_PATHS: usize = 20_000;
/// Budget for the initial root tree (`GET /files`). Keeps initial load and
/// per-turn refreshes fast while preloading normal source trees in full;
/// unexpanded directories are returned in `unloaded_dirs` for on-demand load.
const MAX_INITIAL_PATHS: usize = 6_000;
/// Budget for an on-demand subdirectory fetch (`GET /files?dir=...`).
const MAX_SUBDIR_PATHS: usize = 4_000;
/// Per-branch cap for gitignored top-level directories during the root walk:
/// medium ignored trees (e.g. local docs) preload completely, while giant
/// ignored trees (e.g. reference checkouts) defer their deeper subtrees until
/// expanded.
const MAX_IGNORED_BRANCH_PATHS: usize = 1_500;
const MAX_TEXT: u64 = 2 * 1024 * 1024;
const MAX_ASSET: u64 = 16 * 1024 * 1024;
/// #263 — how long after minting anyone holding a preview link can open it.
/// A signed-in ccteam visitor is not bound by it (see [`preview_access`]).
const PREVIEW_PUBLIC_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// #265 — where short share links live: `/s/<id>/`.
const SHARE_PREFIX: &str = "/s/";
/// 12 symbols of 5 random bits each: 60 bits, far beyond guessing over HTTP.
const SHARE_ID_LEN: usize = 12;
/// Crockford base32, lowercase only: ids are file names, and must stay distinct
/// on a case-insensitive filesystem.
const SHARE_ID_ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";
/// Sharing the same document again this soon hands out the same link, so
/// "copy" followed by "open", or a repeated click, leaves one record.
const SHARE_REUSE: Duration = Duration::from_secs(10 * 60);
/// Bytes of the HMAC kept in a share pass.
const SHARE_PASS_TAG: usize = 12;
const PREVIEW_CSP: &str = "sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline' 'unsafe-eval' http: https: data: blob:; style-src 'unsafe-inline' http: https: data:; img-src http: https: data: blob:; font-src http: https: data:; media-src http: https: data: blob:; connect-src 'none'; frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'";

const MARKDOWN_CSP: &str = "sandbox; default-src 'none'; script-src 'none'; style-src 'unsafe-inline'; img-src http: https:; connect-src 'none'; frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum PreviewKind {
    Html,
    Markdown,
}

fn preview_kind(path: &FsPath) -> Option<PreviewKind> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "html" | "htm" => Some(PreviewKind::Html),
        "md" | "markdown" => Some(PreviewKind::Markdown),
        _ => None,
    }
}

/// What a preview link grants. Signed together with the project slug, so a
/// link is only ever valid under the project it was minted for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PreviewClaims {
    /// The minting identity (`admin` or a tenant id). Every use is checked by
    /// the project ACL as this identity, so a link dies with its minter's
    /// access to the project — or with the tenant itself.
    #[serde(rename = "u")]
    id: String,
    #[serde(rename = "a", default)]
    admin: bool,
    /// Project-relative directory of the document (`""` = project root). The
    /// link reaches web assets below it and nothing else in the project.
    #[serde(rename = "d")]
    dir: String,
    #[serde(rename = "k")]
    kind: PreviewKind,
    /// Unix seconds at minting; the public window starts here.
    #[serde(rename = "t")]
    issued: u64,
}

impl PreviewClaims {
    /// `None` when `document` is not a kind that can be previewed.
    fn for_document(id: String, admin: bool, document: &str, issued: u64) -> Option<Self> {
        let document = FsPath::new(document);
        Some(Self {
            id,
            admin,
            dir: document.parent()?.to_str()?.to_string(),
            kind: preview_kind(document)?,
            issued,
        })
    }
}

type HmacSha256 = hmac::Hmac<sha2::Sha256>;

/// Signs preview links with a key kept in `secrets/file-preview-key`. Nothing
/// is stored per link, so links survive a daemon restart and never pile up —
/// which is what lets a signed-in visitor keep opening one indefinitely.
/// Deleting the key file and restarting the daemon voids every link at once.
pub(crate) struct PreviewSigner {
    key_path: PathBuf,
    key: Mutex<Option<[u8; 32]>>,
}

impl PreviewSigner {
    pub(crate) fn new(key_path: PathBuf) -> Self {
        Self {
            key_path,
            key: Mutex::new(None),
        }
    }

    fn key(&self) -> std::io::Result<[u8; 32]> {
        let mut cached = self.key.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(key) = *cached {
            return Ok(key);
        }
        let key = load_or_create_key(&self.key_path)?;
        *cached = Some(key);
        Ok(key)
    }

    fn mac(key: &[u8; 32], slug: &str, payload: &str) -> HmacSha256 {
        let mut mac = HmacSha256::new_from_slice(key).expect("HMAC takes a key of any length");
        mac.update(slug.as_bytes());
        mac.update(b"\0");
        mac.update(payload.as_bytes());
        mac
    }

    /// `<base64url claims>.<base64url HMAC-SHA256>` — one URL path segment.
    fn sign(&self, slug: &str, claims: &PreviewClaims) -> std::io::Result<String> {
        let key = self.key()?;
        let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims)?);
        let tag = Self::mac(&key, slug, &payload).finalize().into_bytes();
        Ok(format!("{payload}.{}", URL_SAFE_NO_PAD.encode(tag)))
    }

    /// The claims of a link this daemon signed for `slug`; `None` otherwise.
    /// Says nothing about the link's age — [`preview_access`] decides that.
    fn verify(&self, slug: &str, ticket: &str) -> Option<PreviewClaims> {
        let (payload, tag) = ticket.split_once('.')?;
        let tag = URL_SAFE_NO_PAD.decode(tag).ok()?;
        let key = self.key().ok()?;
        // Constant-time comparison.
        Self::mac(&key, slug, payload).verify_slice(&tag).ok()?;
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()
    }

    /// No project has an empty slug, so a pass and a ticket never share a MAC.
    fn share_mac(key: &[u8; 32], id: &str, issued: u32) -> HmacSha256 {
        Self::mac(key, "", &format!("share:{id}:{issued}"))
    }

    /// What turns `/s/<id>/` into `/s/<id>.<pass>/`: the same share with a
    /// public window starting at `issued`. Signed instead of stored, so visits
    /// leave nothing behind and deleting the share voids its passes too.
    fn share_pass(&self, id: &str, issued: u64) -> std::io::Result<String> {
        let issued = u32::try_from(issued).map_err(std::io::Error::other)?;
        let tag = Self::share_mac(&self.key()?, id, issued)
            .finalize()
            .into_bytes();
        let mut pass = issued.to_be_bytes().to_vec();
        pass.extend_from_slice(&tag[..SHARE_PASS_TAG]);
        Ok(URL_SAFE_NO_PAD.encode(pass))
    }

    /// When a pass this daemon signed for `id` was issued; `None` otherwise.
    fn share_pass_issued(&self, id: &str, pass: &str) -> Option<u64> {
        let pass = URL_SAFE_NO_PAD.decode(pass).ok()?;
        if pass.len() != 4 + SHARE_PASS_TAG {
            return None;
        }
        let (issued, tag) = pass.split_at(4);
        let issued = u32::from_be_bytes(issued.try_into().ok()?);
        Self::share_mac(&self.key().ok()?, id, issued)
            .verify_truncated_left(tag)
            .ok()?;
        Some(issued.into())
    }
}

/// One shared document, stored as `secrets/file-shares/<id>.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct FileShare {
    project: String,
    /// Project-relative path of the document.
    path: String,
    /// The sharing identity (`admin` or a tenant id); see [`PreviewClaims::id`].
    by: String,
    #[serde(default)]
    admin: bool,
    /// Unix seconds; the public window starts here.
    created: u64,
}

/// #265 — short share links. The id says nothing about the document, so the
/// link stays 16 characters whatever the project, path or script; the price is
/// one small file per share. Records are read on every use and never cached:
/// deleting one voids that link at once, and no other.
pub(crate) struct FileShares {
    dir: PathBuf,
    /// Shares younger than [`SHARE_REUSE`].
    recent: Mutex<Vec<(String, FileShare)>>,
}

impl FileShares {
    pub(crate) fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            recent: Mutex::new(Vec::new()),
        }
    }

    fn record(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    fn load(&self, id: &str) -> Option<FileShare> {
        // Also what keeps a crafted id from naming a file outside `dir`.
        if id.len() != SHARE_ID_LEN || !id.bytes().all(|b| SHARE_ID_ALPHABET.contains(&b)) {
            return None;
        }
        serde_json::from_slice(&std::fs::read(self.record(id)).ok()?).ok()
    }

    /// The id for `share` and when its public window started: a link the same
    /// identity was handed moments ago for the same document, or a new one.
    fn create(&self, share: FileShare) -> std::io::Result<(String, u64)> {
        use std::io::{ErrorKind, Write};
        let mut recent = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        recent.retain(|(_, old)| share.created.saturating_sub(old.created) < SHARE_REUSE.as_secs());
        if let Some((id, old)) = recent.iter().find(|(id, old)| {
            let again = FileShare {
                created: old.created,
                ..share.clone()
            };
            // Read back, so a record deleted meanwhile is not handed out again.
            *old == again && self.load(id).as_ref() == Some(old)
        }) {
            return Ok((id.clone(), old.created));
        }
        std::fs::create_dir_all(&self.dir)?;
        let body = serde_json::to_vec_pretty(&share)?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        loop {
            let mut random = [0u8; SHARE_ID_LEN];
            rand::thread_rng().fill_bytes(&mut random);
            let id: String = random
                .iter()
                .map(|b| SHARE_ID_ALPHABET[usize::from(b % 32)] as char)
                .collect();
            let path = self.record(&id);
            match options.open(&path) {
                Ok(mut file) => {
                    if let Err(e) = file.write_all(&body) {
                        let _ = std::fs::remove_file(&path);
                        return Err(e);
                    }
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
            let created = share.created;
            recent.push((id.clone(), share));
            return Ok((id, created));
        }
    }
}

/// Read the 32-byte signing key (64 hex digits), creating it 0600 on first use.
/// A damaged key file is an error, never silently replaced: replacing it would
/// void every link already handed out.
fn load_or_create_key(path: &FsPath) -> std::io::Result<[u8; 32]> {
    use std::io::{Error, ErrorKind, Write};
    fn parse(path: &FsPath, text: &str) -> std::io::Result<[u8; 32]> {
        let text = text.trim();
        let mut key = [0u8; 32];
        if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::new(
                ErrorKind::InvalidData,
                format!("{} must hold 64 hex digits", path.display()),
            ));
        }
        for (i, byte) in key.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16)
                .map_err(|e| Error::new(ErrorKind::InvalidData, e))?;
        }
        Ok(key)
    }
    match std::fs::read_to_string(path) {
        Ok(text) => return parse(path, &text),
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
        Err(_) => {}
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut key = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut key);
    let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(path) {
        Ok(mut file) => {
            file.write_all(hex.as_bytes())?;
            file.sync_all()?;
            Ok(key)
        }
        // Another process created it first: use that key.
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            parse(path, &std::fs::read_to_string(path)?)
        }
        Err(e) => Err(e),
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The identity a link was minted for, if it still exists.
fn minting_identity(app: &AppState, claims: &PreviewClaims) -> Option<Identity> {
    if claims.admin {
        return Some(Identity::admin());
    }
    ccteam_core::tenants::TenantRegistry::load(&app.paths.users_dir())
        .by_id(&claims.id)
        .map(|tenant| Identity::tenant(tenant.id.clone()))
}

/// What a link in good standing opens. [`crate::auth::auth_layer`] puts it on
/// the request; the project ACL and the handlers read it from there, so a link
/// is resolved once and a `/s/` URL, which names no project, is still gated.
#[derive(Clone)]
pub(crate) struct FileGrant {
    /// The minting identity, whose access the project ACL checks.
    pub(crate) identity: Identity,
    pub(crate) project: String,
    claims: PreviewClaims,
    /// The document of a share link (a ticket's URL names its own).
    document: String,
}

/// A link as its URL presents it, before anything about it is checked.
enum PresentedLink<'a> {
    /// `/api/v1/projects/{slug}/files/preview/{ticket}/{resource}`
    Ticket { slug: &'a str, ticket: &'a str },
    /// `/s/{id}/{resource}`, or `/s/{id}.{pass}/{resource}` once renewed.
    Share { id: &'a str, pass: Option<&'a str> },
}

impl<'a> PresentedLink<'a> {
    /// The link and the resource under it; `None` = not a preview URL.
    fn parse(path: &'a str) -> Option<(Self, &'a str)> {
        if let Some(rest) = path.strip_prefix(SHARE_PREFIX) {
            let (token, resource) = rest.split_once('/').unwrap_or((rest, ""));
            let (id, pass) = token
                .split_once('.')
                .map_or((token, None), |(id, pass)| (id, Some(pass)));
            return Some((Self::Share { id, pass }, resource));
        }
        let rest = path.strip_prefix("/api/v1/projects/")?;
        let (slug, rest) = rest.split_once('/')?;
        let (ticket, resource) = rest.strip_prefix("files/preview/")?.split_once('/')?;
        Some((Self::Ticket { slug, ticket }, resource))
    }

    /// The grant behind a genuine link whose minter still exists. Says nothing
    /// about its age.
    fn grant(&self, app: &AppState) -> Option<FileGrant> {
        let (project, claims, document) = match self {
            Self::Ticket { slug, ticket } => {
                let claims = app.file_previews.verify(slug, ticket)?;
                (slug.to_string(), claims, String::new())
            }
            Self::Share { id, pass } => {
                let share = app.file_shares.load(id)?;
                let issued = match pass {
                    Some(pass) => app.file_previews.share_pass_issued(id, pass)?,
                    None => share.created,
                };
                let claims =
                    PreviewClaims::for_document(share.by, share.admin, &share.path, issued)?;
                (share.project, claims, share.path)
            }
        };
        Some(FileGrant {
            identity: minting_identity(app, &claims)?,
            project,
            claims,
            document,
        })
    }

    /// The same link with its public window starting `now`.
    fn renewed(&self, app: &AppState, grant: &FileGrant, now: u64) -> std::io::Result<String> {
        match self {
            Self::Ticket { slug, .. } => {
                let ticket = app.file_previews.sign(
                    slug,
                    &PreviewClaims {
                        issued: now,
                        ..grant.claims.clone()
                    },
                )?;
                Ok(format!("/api/v1/projects/{slug}/files/preview/{ticket}/"))
            }
            Self::Share { id, .. } => {
                let pass = app.file_previews.share_pass(id, now)?;
                Ok(format!("{SHARE_PREFIX}{id}.{pass}/"))
            }
        }
    }
}

/// Preview resources authenticate with their link alone, and only on GET/HEAD.
/// `None` = not a preview resource, so the ordinary login rules apply.
/// `Some(Ok(grant))` = serve it as the link's minting identity (the project
/// ACL still runs). `Some(Err(response))` = answer with this instead.
///
/// A login cookie never replaces the link's identity (not even after a login
/// switch); it only decides whether a link past its public window may still be
/// opened. That visitor is redirected to the same resource under a freshly
/// signed link rather than served directly: the page's own scripts, styles and
/// images load from an opaque sandbox origin, and those requests never carry
/// the `SameSite=Strict` login cookie, so they need a link inside its window.
pub(crate) fn preview_access(
    app: &AppState,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    jar: &CookieJar,
) -> Option<Result<FileGrant, Response>> {
    let (link, resource) = PresentedLink::parse(uri.path())?;
    let grant = (*method == Method::GET || *method == Method::HEAD)
        .then(|| link.grant(app))
        .flatten();
    let Some(grant) = grant else {
        return Some(Err((
            StatusCode::UNAUTHORIZED,
            "Preview link is not valid; reopen it from Files",
        )
            .into_response()));
    };
    let now = unix_now();
    if public_seconds_left(grant.claims.issued, now) > 0 {
        return Some(Ok(grant));
    }
    let signed_in = matches!(
        crate::auth::resolve_strict_web_identity(&app.auth, &app.paths.root, headers, jar),
        Ok(Some(_))
    );
    if !signed_in {
        return Some(Err(public_window_closed()));
    }
    Some(match link.renewed(app, &grant, now) {
        Ok(base) => Err(redirect_to_link(format!("{base}{resource}"), uri.query())),
        // Unreachable in practice (a ticket's key was just read to verify it);
        // serving directly still honours the signed-in visitor.
        Err(e) => {
            tracing::warn!(error = %e, "could not renew a file preview link");
            Ok(grant)
        }
    })
}

/// Seconds a link minted at `issued` stays open to anyone.
fn public_seconds_left(issued: u64, now: u64) -> u64 {
    issued
        .saturating_add(PREVIEW_PUBLIC_TTL.as_secs())
        .saturating_sub(now)
}

fn redirect_to_link(mut location: String, query: Option<&str>) -> Response {
    if let Some(query) = query {
        location.push('?');
        location.push_str(query);
    }
    let mut response = (
        StatusCode::TEMPORARY_REDIRECT,
        [(header::LOCATION, location)],
    )
        .into_response();
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

/// What an anonymous visitor sees once a link's public window has closed. A
/// plain page on this origin, not a sandboxed one: its "open again" link is a
/// same-site navigation, so a signed-in visitor who arrived from another site
/// (whose first request carried no `SameSite=Strict` cookie) gets in with one
/// click.
fn public_window_closed() -> Response {
    const PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Link expired · 链接已过期</title><style>:root{color-scheme:light dark}body{margin:0;font:15px/1.7 system-ui,-apple-system,"Segoe UI",sans-serif;display:grid;place-items:center;min-height:100vh}main{max-width:34rem;padding:2rem}h1{font-size:1.2rem;margin:0 0 .8rem}p{margin:.5rem 0;opacity:.85}a{margin-right:1.2rem}</style></head><body><main><h1>此分享链接的公开访问已过期</h1><p>未登录访问只在链接生成后 24 小时内有效；登录 ccteam 后可随时打开。</p><h1>This link's public access has expired</h1><p>Anyone can open a shared link for 24 hours after it is created; signed-in ccteam users can open it at any time.</p><p><a href="">已登录？重新打开 · Signed in? Open again</a><a href="/app/">登录 ccteam · Sign in</a></p></main></body></html>"#;
    let mut response = (
        StatusCode::UNAUTHORIZED,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        PAGE,
    )
        .into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'",
        ),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

#[derive(Debug, Serialize, ToSchema)]
pub struct FileTree {
    pub root: String,
    pub paths: Vec<String>,
    pub truncated: bool,
    /// Project-relative directories (trailing `/`) present in `paths` whose
    /// children were deferred to keep the response bounded. Callers expand one
    /// on demand via `GET /files?dir=<path>`.
    pub unloaded_dirs: Vec<String>,
    pub git_status: HashMap<String, String>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct FilesQuery {
    #[serde(default)]
    dir: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct FileQuery {
    path: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct FileContent {
    pub path: String,
    pub size: u64,
    pub content: Option<String>,
    pub binary: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct PreviewRequest {
    pub path: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PreviewLink {
    pub url: String,
    /// Seconds anyone holding the link can open it. Signed-in ccteam users can
    /// open it at any time.
    pub expires_in: u64,
}

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(serde_json::json!({"error": message.into()}))).into_response()
}

fn private_component(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    matches!(
        name.as_str(),
        ".git"
            | ".ccteam"
            | ".ssh"
            | ".aws"
            | ".gnupg"
            | "node_modules"
            | "target"
            | ".next"
            | ".venv"
            | "__pycache__"
    ) || name == ".env"
        || (name.starts_with(".env.")
            && !name.ends_with(".example")
            && !name.ends_with(".sample")
            && !name.ends_with(".template"))
        || name.ends_with(".pem")
        || name.ends_with(".key")
        || matches!(name.as_str(), "id_rsa" | "id_ed25519" | "credentials.json")
}

fn safe_relative(path: &FsPath) -> bool {
    !path.as_os_str().is_empty()
        && path.components().all(|c| match c {
            Component::Normal(name) => name
                .to_str()
                .is_some_and(|s| !private_component(s) && !s.contains('\\')),
            _ => false,
        })
}

fn project_root(app: &AppState, slug: &str) -> Result<PathBuf, (StatusCode, &'static str)> {
    if !app.paths.project_state(slug).exists() {
        return Err((StatusCode::NOT_FOUND, "Project not found"));
    }
    let config = ccteam_core::config::load(&app.paths.root).map_err(|_| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "Project catalog is unreadable",
        )
    })?;
    if config
        .projects
        .iter()
        .any(|p| p.slug == slug && p.host != "local")
    {
        return Err((
            StatusCode::NOT_IMPLEMENTED,
            "File browsing is not yet supported for remote projects",
        ));
    }
    app.paths
        .project_dir(slug)
        .canonicalize()
        .map_err(|_| (StatusCode::NOT_FOUND, "Project directory not found"))
}

fn resolve(root: &FsPath, relative: &str) -> Result<PathBuf, StatusCode> {
    if !safe_relative(FsPath::new(relative)) {
        return Err(StatusCode::FORBIDDEN);
    }
    let path = root
        .join(relative)
        .canonicalize()
        .map_err(|_| StatusCode::NOT_FOUND)?;
    let inside = path.strip_prefix(root).map_err(|_| StatusCode::FORBIDDEN)?;
    if !safe_relative(inside) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(path)
}

fn read_bounded(path: &FsPath, max: u64) -> Result<Vec<u8>, StatusCode> {
    // Check before opening: opening a FIFO can block before File::metadata.
    if !std::fs::metadata(path).is_ok_and(|meta| meta.is_file()) {
        return Err(StatusCode::NOT_FOUND);
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|_| StatusCode::NOT_FOUND)?;
    let meta = file.metadata().map_err(|_| StatusCode::NOT_FOUND)?;
    if !meta.is_file() {
        return Err(StatusCode::NOT_FOUND);
    }
    if meta.len() > max {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let mut bytes = Vec::new();
    file.take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if bytes.len() as u64 > max {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    Ok(bytes)
}

#[derive(Clone, Copy)]
struct WalkBudget {
    max_paths: usize,
    ignored_branch_cap: usize,
    max_flat_entries: usize,
}

impl WalkBudget {
    const ROOT: Self = Self {
        max_paths: MAX_INITIAL_PATHS,
        ignored_branch_cap: MAX_IGNORED_BRANCH_PATHS,
        max_flat_entries: MAX_PATHS,
    };

    const SUBDIR: Self = Self {
        max_paths: MAX_SUBDIR_PATHS,
        ignored_branch_cap: MAX_SUBDIR_PATHS,
        max_flat_entries: MAX_PATHS,
    };
}

struct WalkResult {
    paths: Vec<String>,
    unloaded_dirs: Vec<String>,
    truncated: bool,
}

struct DirEntryItem {
    rel: String,
    path: PathBuf,
    is_dir: bool,
}

struct WalkBranch {
    queue: VecDeque<PathBuf>,
    emitted: usize,
    cap: usize,
}

fn dir_rel_with_slash(root: &FsPath, dir: &FsPath) -> Option<String> {
    let relative = dir.strip_prefix(root).ok()?.to_str()?;
    let mut name = relative.replace('\\', "/");
    if !name.ends_with('/') {
        name.push('/');
    }
    Some(name)
}

/// Read one directory's safe, non-symlink children sorted by path name.
/// Skipped/private entries are excluded here so they never consume walk budget.
fn read_safe_entries(root: &FsPath, dir: &FsPath) -> std::io::Result<Vec<DirEntryItem>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return Ok(Vec::new()),
    };
    let mut items = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue,
        };
        let kind = match entry.file_type() {
            Ok(k) => k,
            Err(_) => continue,
        };
        // Never traverse symlinks: cycles and out-of-project targets must
        // not make listing unbounded or reveal private path names.
        if kind.is_symlink() || (!kind.is_dir() && !kind.is_file()) {
            continue;
        }
        let path = entry.path();
        let Ok(relative) = path.strip_prefix(root) else {
            continue;
        };
        if !safe_relative(relative) {
            continue;
        }
        let Some(relative) = relative.to_str() else {
            continue;
        };
        items.push(DirEntryItem {
            rel: relative.replace('\\', "/"),
            path,
            is_dir: kind.is_dir(),
        });
    }
    items.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok(items)
}

fn push_unloaded_queue(root: &FsPath, queue: &mut VecDeque<PathBuf>, unloaded: &mut Vec<String>) {
    while let Some(dir) = queue.pop_front() {
        if let Some(rel) = dir_rel_with_slash(root, &dir) {
            unloaded.push(rel);
        }
    }
}

fn drain_branches(
    root: &FsPath,
    branches: &mut VecDeque<WalkBranch>,
    paths: &mut Vec<String>,
    unloaded: &mut Vec<String>,
    max_paths: usize,
) -> std::io::Result<bool> {
    let mut truncated = false;
    while let Some(mut branch) = branches.pop_front() {
        let Some(dir) = branch.queue.pop_front() else {
            continue;
        };
        if paths.len() >= max_paths {
            if let Some(rel) = dir_rel_with_slash(root, &dir) {
                unloaded.push(rel);
            }
            push_unloaded_queue(root, &mut branch.queue, unloaded);
            while let Some(mut other) = branches.pop_front() {
                push_unloaded_queue(root, &mut other.queue, unloaded);
            }
            return Ok(true);
        }
        let entries = read_safe_entries(root, &dir)?;
        let exceeds_global = paths.len() + entries.len() > max_paths;
        let exceeds_branch = branch.emitted + entries.len() > branch.cap;
        if exceeds_global || exceeds_branch {
            // Defer this branch's remaining queued directories instead of
            // stopping sibling branches — a single huge directory must never
            // starve unrelated directories in the same project.
            if let Some(rel) = dir_rel_with_slash(root, &dir) {
                unloaded.push(rel);
            }
            push_unloaded_queue(root, &mut branch.queue, unloaded);
            truncated = true;
            continue;
        }
        for item in entries {
            if item.is_dir {
                paths.push(format!("{}/", item.rel));
                branch.queue.push_back(item.path);
            } else {
                paths.push(item.rel);
            }
            branch.emitted += 1;
        }
        if !branch.queue.is_empty() {
            branches.push_back(branch);
        }
    }
    Ok(truncated)
}

/// Fair, bounded breadth-first walk starting at `start_dir` (either `root` or a
/// canonical subdirectory inside `root`).
///
/// Every direct child directory becomes an independent round-robin BFS branch so
/// one huge subtree cannot starve sibling directories. When walking from `root`,
/// gitignored top-level directories drain in a second tier with a per-branch cap
/// so tracked source always loads first and medium ignored directories (such as
/// local docs) still preload while giant ignored trees defer to on-demand load.
///
/// Invariant: every directory in `unloaded_dirs` ends with `/`, is already in
/// `paths`, and has zero descendants in `paths` yet — so expanding it via
/// `GET /files?dir=...` cleanly merges without half-loaded directories.
fn walk_bounded(
    root: &FsPath,
    start_dir: &FsPath,
    ignored_top: &HashSet<String>,
    budget: WalkBudget,
) -> std::io::Result<WalkResult> {
    let is_root = start_dir == root;
    let mut direct = read_safe_entries(root, start_dir)?;
    let mut paths = Vec::new();
    let mut unloaded = Vec::new();
    let mut truncated = false;

    if direct.len() > budget.max_flat_entries {
        direct.truncate(budget.max_flat_entries);
        truncated = true;
    }

    let mut primary = VecDeque::new();
    let mut secondary = VecDeque::new();

    for item in direct {
        if item.is_dir {
            paths.push(format!("{}/", item.rel));
            let cap = if is_root && ignored_top.contains(&item.rel) {
                budget.ignored_branch_cap
            } else {
                budget.max_paths
            };
            let branch = WalkBranch {
                queue: VecDeque::from([item.path]),
                emitted: 0,
                cap,
            };
            if is_root && ignored_top.contains(&item.rel) {
                secondary.push_back(branch);
            } else {
                primary.push_back(branch);
            }
        } else {
            paths.push(item.rel);
        }
    }

    if truncated || paths.len() >= budget.max_paths {
        for mut branch in primary.into_iter().chain(secondary) {
            push_unloaded_queue(root, &mut branch.queue, &mut unloaded);
        }
    } else {
        if drain_branches(
            root,
            &mut primary,
            &mut paths,
            &mut unloaded,
            budget.max_paths,
        )? {
            truncated = true;
        }
        if drain_branches(
            root,
            &mut secondary,
            &mut paths,
            &mut unloaded,
            budget.max_paths,
        )? {
            truncated = true;
        }
    }

    paths.sort();
    unloaded.sort();
    unloaded.dedup();
    truncated = truncated || !unloaded.is_empty();
    Ok(WalkResult {
        paths,
        unloaded_dirs: unloaded,
        truncated,
    })
}

/// Ask git which direct child directories of `root` are ignored, feeding only
/// those names over stdin (typically ~20 names, ~2ms). Fails open to an empty
/// set for non-git repos or timeouts so browsing never stalls.
async fn git_ignored_top_dirs(root: &FsPath, dir_names: &[String]) -> HashSet<String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    if dir_names.is_empty() {
        return HashSet::new();
    }
    let mut input = Vec::new();
    for name in dir_names {
        input.extend_from_slice(name.as_bytes());
        input.extend_from_slice(b"/\0");
    }
    let mut command = tokio::process::Command::new("git");
    command
        .args(["--no-optional-locks", "-c", "core.fsmonitor=false", "-C"])
        .arg(root)
        .args(["check-ignore", "--stdin", "-z"])
        .kill_on_drop(true)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let run = async move {
        let mut child = command.spawn().ok()?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(&input).await;
            drop(stdin);
        }
        let stdout = child.stdout.take()?;
        let mut output = Vec::new();
        stdout
            .take(256 * 1024)
            .read_to_end(&mut output)
            .await
            .ok()?;
        let status = child.wait().await.ok()?;
        // git check-ignore exits 0 when at least one path is ignored, 1 when none are.
        if !matches!(status.code(), Some(0 | 1)) {
            return None;
        }
        Some(output)
    };
    let Ok(Some(output)) = tokio::time::timeout(Duration::from_millis(500), run).await else {
        return HashSet::new();
    };
    output
        .split(|b| *b == 0)
        .filter_map(|raw| std::str::from_utf8(raw).ok())
        .map(|s| s.trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// A read-only git query in `root`: no lock taken, no fsmonitor hook run,
/// bounded in output and time. `None` = not a repository, too big, too slow or
/// failed — the caller shows nothing rather than a partial answer.
pub(crate) async fn read_git(root: &FsPath, args: &[&str]) -> Option<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    const MAX_BYTES: u64 = 2 * 1024 * 1024;
    let mut command = tokio::process::Command::new("git");
    command
        .args(["--no-optional-locks", "-c", "core.fsmonitor=false", "-C"])
        .arg(root)
        .args(args)
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let read = async move {
        let mut child = command.spawn().ok()?;
        let stdout = child.stdout.take()?;
        let mut output = Vec::new();
        stdout
            .take(MAX_BYTES + 1)
            .read_to_end(&mut output)
            .await
            .ok()?;
        if output.len() as u64 > MAX_BYTES {
            return None;
        }
        child.wait().await.ok()?.success().then_some(output)
    };
    tokio::time::timeout(Duration::from_secs(3), read)
        .await
        .ok()?
}

async fn git_status(root: &FsPath) -> HashMap<String, String> {
    let args = ["status", "--porcelain=v1", "-z", "--untracked-files=normal"];
    let Some(output) = read_git(root, &args).await else {
        return HashMap::new();
    };
    let mut result = HashMap::new();
    let mut entries = output.split(|b| *b == 0);
    while let Some(entry) = entries.next() {
        let Ok(entry) = std::str::from_utf8(entry) else {
            continue;
        };
        if entry.len() < 4 {
            continue;
        }
        let code = &entry[..2];
        let path = &entry[3..];
        if code.contains('R') || code.contains('C') {
            entries.next();
        }
        if !safe_relative(FsPath::new(path)) {
            continue;
        }
        let status = if code == "??" {
            "untracked"
        } else if code.contains('U') {
            "modified"
        } else if code.contains('R') {
            "renamed"
        } else if code.contains('D') {
            "deleted"
        } else if code.contains('A') {
            "added"
        } else {
            "modified"
        };
        result.insert(path.to_string(), status.to_string());
    }
    result
}

fn normalize_dir_query(raw: Option<&str>) -> Result<Option<String>, StatusCode> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    if raw.is_empty() {
        return Ok(None);
    }
    if raw.starts_with('/') {
        return Err(StatusCode::FORBIDDEN);
    }
    let trimmed = raw.trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(Some(trimmed.to_string()))
}

#[utoipa::path(get, path = "/api/v1/projects/{slug}/files", tag = "projects",
    params(
        ("slug" = String, Path),
        ("dir" = Option<String>, Query, description = "Optional project-relative subdirectory to list on demand"),
    ),
    responses(
        (status = 200, body = FileTree, description = "Bounded project file tree"),
        (status = 403, description = "Directory is outside the browsable project"),
        (status = 404, description = "Project or directory not found"),
        (status = 501, description = "Remote project"),
    ))]
pub(crate) async fn handle_files(
    State(app): State<AppState>,
    Path(slug): Path<String>,
    Query(query): Query<FilesQuery>,
) -> Response {
    let root = match project_root(&app, &slug) {
        Ok(p) => p,
        Err((s, message)) => return error(s, message),
    };
    let requested_dir = match normalize_dir_query(query.dir.as_deref()) {
        Ok(dir) => dir,
        Err(status) => return error(status, "Directory is outside the browsable project"),
    };
    if let Some(dir) = requested_dir {
        let resolved = match resolve(&root, &dir) {
            Ok(p) => p,
            Err(status) => {
                return error(
                    status,
                    "Directory is unavailable or outside the browsable project",
                );
            }
        };
        if !std::fs::metadata(&resolved).is_ok_and(|meta| meta.is_dir()) {
            return error(StatusCode::NOT_FOUND, "Directory not found");
        }
        let walk_root = root.clone();
        let result = tokio::task::spawn_blocking(move || {
            walk_bounded(&walk_root, &resolved, &HashSet::new(), WalkBudget::SUBDIR)
        })
        .await;
        return match result {
            Ok(Ok(walked)) => Json(FileTree {
                root: root.to_string_lossy().into_owned(),
                paths: walked.paths,
                truncated: walked.truncated,
                unloaded_dirs: walked.unloaded_dirs,
                git_status: HashMap::new(),
            })
            .into_response(),
            _ => error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not list project files",
            ),
        };
    }

    let root_for_walk = root.clone();
    let walk_task = async move {
        let top_root = root_for_walk.clone();
        let top_dirs = tokio::task::spawn_blocking(move || {
            read_safe_entries(&top_root, &top_root)
                .map(|items| {
                    items
                        .into_iter()
                        .filter(|item| item.is_dir)
                        .map(|item| item.rel)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
        .await
        .unwrap_or_default();
        let ignored = git_ignored_top_dirs(&root_for_walk, &top_dirs).await;
        let walk_root = root_for_walk.clone();
        tokio::task::spawn_blocking(move || {
            walk_bounded(&walk_root, &walk_root, &ignored, WalkBudget::ROOT)
        })
        .await
    };
    let (walk_res, status) = tokio::join!(walk_task, git_status(&root));
    match walk_res {
        Ok(Ok(walked)) => Json(FileTree {
            root: root.to_string_lossy().into_owned(),
            paths: walked.paths,
            truncated: walked.truncated,
            unloaded_dirs: walked.unloaded_dirs,
            git_status: status,
        })
        .into_response(),
        _ => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not list project files",
        ),
    }
}

#[utoipa::path(get, path = "/api/v1/projects/{slug}/file", tag = "projects",
    params(("slug" = String, Path), ("path" = String, Query)), responses((status = 200, body = FileContent, description = "UTF-8 source or binary metadata"), (status = 413, description = "File exceeds 2 MiB")))]
pub(crate) async fn handle_file(
    State(app): State<AppState>,
    Path(slug): Path<String>,
    Query(query): Query<FileQuery>,
) -> Response {
    let root = match project_root(&app, &slug) {
        Ok(p) => p,
        Err((s, message)) => return error(s, message),
    };
    let path = match resolve(&root, &query.path) {
        Ok(p) => p,
        Err(s) => return error(s, "File is unavailable or outside the browsable project"),
    };
    let result = tokio::task::spawn_blocking(move || read_bounded(&path, MAX_TEXT)).await;
    match result {
        Ok(Ok(bytes)) => {
            let size = bytes.len() as u64;
            let content = if bytes.contains(&0) {
                None
            } else {
                String::from_utf8(bytes).ok()
            };
            Json(FileContent {
                path: query.path,
                size,
                binary: content.is_none(),
                content,
            })
            .into_response()
        }
        Ok(Err(s)) => error(s, "File is unavailable or exceeds the 2 MiB source limit"),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "Could not read file"),
    }
}

/// The document a link is asked for, as its project-relative path with every
/// symlink resolved.
fn linkable_document(
    app: &AppState,
    slug: &str,
    requested: &str,
) -> Result<String, (StatusCode, &'static str)> {
    let root = project_root(app, slug)?;
    resolve(&root, requested)
        .ok()
        .filter(|path| path.is_file() && preview_kind(path).is_some())
        .and_then(|path| Some(path.strip_prefix(&root).ok()?.to_str()?.to_string()))
        .ok_or((StatusCode::NOT_FOUND, "Preview document not found"))
}

#[utoipa::path(post, path = "/api/v1/projects/{slug}/files/share", tag = "projects",
    params(("slug" = String, Path)), request_body = PreviewRequest,
    responses((status = 200, body = PreviewLink, description = "Short read-only link to pass on (`/s/<id>/`): open to anyone for 24 hours, to signed-in ccteam users at any time")))]
pub(crate) async fn handle_share(
    State(app): State<AppState>,
    Path(slug): Path<String>,
    Extension(identity): Extension<Identity>,
    Json(body): Json<PreviewRequest>,
) -> Response {
    let document = match linkable_document(&app, &slug, &body.path) {
        Ok(document) => document,
        Err((s, message)) => return error(s, message),
    };
    let now = unix_now();
    let share = FileShare {
        project: slug,
        path: document,
        by: identity.id,
        admin: identity.is_admin,
        created: now,
    };
    match app.file_shares.create(share) {
        Ok((id, created)) => Json(PreviewLink {
            url: format!("{SHARE_PREFIX}{id}/"),
            expires_in: public_seconds_left(created, now),
        })
        .into_response(),
        Err(e) => {
            tracing::warn!(error = %e, "could not store a file share link");
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not create the share link",
            )
        }
    }
}

#[utoipa::path(post, path = "/api/v1/projects/{slug}/files/preview", tag = "projects",
    params(("slug" = String, Path)), request_body = PreviewRequest,
    responses((status = 200, body = PreviewLink, description = "Read-only preview link: open to anyone for 24 hours, to signed-in ccteam users at any time")))]
pub(crate) async fn handle_mint_preview(
    State(app): State<AppState>,
    Path(slug): Path<String>,
    Extension(identity): Extension<Identity>,
    Json(body): Json<PreviewRequest>,
) -> Response {
    let document = match linkable_document(&app, &slug, &body.path) {
        Ok(document) => document,
        Err((s, message)) => return error(s, message),
    };
    let claims = PreviewClaims::for_document(identity.id, identity.is_admin, &document, unix_now())
        .expect("a linkable document has a preview kind");
    let ticket = match app.file_previews.sign(&slug, &claims) {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!(error = %e, "could not sign a file preview link");
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not create the preview link",
            );
        }
    };
    // URL path encoding is required for spaces, #, ?, Unicode, and filenames
    // that might otherwise escape the capability's project resource route.
    let encoded = body
        .path
        .split('/')
        .map(|part| {
            part.bytes()
                .map(|b| {
                    if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                        (b as char).to_string()
                    } else {
                        format!("%{b:02X}")
                    }
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("/");
    Json(PreviewLink {
        url: format!("/api/v1/projects/{slug}/files/preview/{ticket}/{encoded}"),
        expires_in: PREVIEW_PUBLIC_TTL.as_secs(),
    })
    .into_response()
}

#[utoipa::path(get, path = "/api/v1/projects/{slug}/files/preview/{ticket}/{*path}", tag = "projects",
    params(("slug" = String, Path), ("ticket" = String, Path), ("path" = String, Path)),
    responses((status = 200, description = "Sandboxed preview or relative asset")))]
pub(crate) async fn handle_preview(
    State(app): State<AppState>,
    Extension(grant): Extension<FileGrant>,
    Path((_slug, _ticket, relative)): Path<(String, String, String)>,
) -> Response {
    serve_granted(&app, &grant, &relative).await
}

/// `/s/…` — outside the versioned API on purpose: the short URL is the feature.
/// Merged into the stateful router, so the auth layer (which resolves the link)
/// and the project ACL wrap it like every other route.
pub(crate) fn share_router() -> Router<AppState> {
    Router::new()
        .route("/s/{token}", get(handle_share_without_slash))
        .route("/s/{token}/", get(handle_shared_document))
        .route("/s/{token}/{*path}", get(handle_shared_resource))
}

/// Links lose their final slash when retyped or tidied by a chat app. Without
/// it the page's relative assets would resolve beside the link, not under it.
async fn handle_share_without_slash(uri: Uri) -> Response {
    redirect_to_link(format!("{}/", uri.path()), uri.query())
}

async fn handle_shared_document(
    State(app): State<AppState>,
    Extension(grant): Extension<FileGrant>,
) -> Response {
    serve_granted(&app, &grant, &grant.document).await
}

/// A path under a share link is relative to the document's directory, which is
/// how the document itself refers to its assets.
async fn handle_shared_resource(
    State(app): State<AppState>,
    Extension(grant): Extension<FileGrant>,
    Path((_token, relative)): Path<(String, String)>,
) -> Response {
    let relative = match grant.claims.dir.as_str() {
        "" => relative,
        dir => format!("{dir}/{relative}"),
    };
    serve_granted(&app, &grant, &relative).await
}

/// Serve one project file under a link. `auth_layer` already let the link in
/// (genuine, minter, age) and the project ACL let its minter in; here the grant
/// only scopes what the link reaches.
async fn serve_granted(app: &AppState, grant: &FileGrant, relative: &str) -> Response {
    let root = match project_root(app, &grant.project) {
        Ok(p) => p,
        Err((s, message)) => return error(s, message),
    };
    let path = match resolve(&root, relative) {
        Ok(p) => p,
        Err(s) => return error(s, "Preview resource unavailable"),
    };
    let (directory, grant_kind) = (root.join(&grant.claims.dir), grant.claims.kind);
    // A page (and any third-party script it includes) can read its link.
    // It grants only web assets below that page's directory, never arbitrary
    // Rust, configuration or other project source. Markdown grants additionally
    // allow rendered Markdown links; HTML grants retain their web-assets scope.
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let markdown = preview_kind(&path) == Some(PreviewKind::Markdown);
    if !path.starts_with(directory)
        || (markdown && grant_kind != PreviewKind::Markdown)
        || !(markdown
            || matches!(
                extension.as_str(),
                "html"
                    | "htm"
                    | "css"
                    | "js"
                    | "mjs"
                    | "json"
                    | "png"
                    | "jpg"
                    | "jpeg"
                    | "gif"
                    | "webp"
                    | "svg"
                    | "ico"
                    | "woff"
                    | "woff2"
                    | "ttf"
                    | "otf"
                    | "wasm"
                    | "mp4"
                    | "webm"
                    | "mp3"
                    | "ogg"
            ))
    {
        return error(
            StatusCode::FORBIDDEN,
            "Resource is outside this document preview's asset scope",
        );
    }
    let mime = if markdown {
        "text/html".to_string()
    } else {
        mime_guess::from_path(&path)
            .first_or_octet_stream()
            .to_string()
    };
    let result = tokio::task::spawn_blocking(move || {
        let bytes = read_bounded(&path, if markdown { MAX_TEXT } else { MAX_ASSET })?;
        if !markdown {
            return Ok(bytes);
        }
        let source = std::str::from_utf8(&bytes).map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
        Ok(render_markdown_document(
            source,
            &path.file_name().unwrap_or_default().to_string_lossy(),
        )
        .into_bytes())
    })
    .await;
    let mut response = match result {
        Ok(Ok(bytes)) => (
            [(header::CONTENT_TYPE, format!("{mime}; charset=utf-8"))],
            bytes,
        )
            .into_response(),
        Ok(Err(s)) => error(
            s,
            if markdown {
                "Markdown preview unavailable: expected UTF-8 text up to 2 MiB"
            } else {
                "Preview resource unavailable or exceeds 16 MiB"
            },
        ),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "Could not read preview"),
    };
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(if markdown { MARKDOWN_CSP } else { PREVIEW_CSP }),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    // Opaque sandbox module scripts use CORS without cookies. The random
    // resource path is their ONLY credential; no global API CORS is opened.
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    response
}

fn markdown_url_is_safe(url: &str) -> bool {
    let normalized: String = url
        .chars()
        .filter(|c| !c.is_whitespace() && !c.is_control())
        .collect();
    if normalized.contains('\\') {
        return false;
    }
    let first_segment = normalized.split(['/', '#', '?']).next().unwrap_or_default();
    match first_segment.split_once(':') {
        Some((scheme, _)) => matches!(
            scheme.to_ascii_lowercase().as_str(),
            "http" | "https" | "mailto" | "tel"
        ),
        None => true,
    }
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// Filter Markdown parser events before rendering: raw HTML stays visible as
/// text, links retain a small protocol set, and no scripts are enabled. The
/// response-level sandbox also holds when the document is opened separately.
fn render_markdown_document(source: &str, title: &str) -> String {
    use pulldown_cmark::{html, Event, Options, Parser, Tag, TagEnd};
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_GFM;
    let mut events: Vec<_> = Parser::new_ext(source, options)
        .map(|event| match event {
            Event::Html(html) | Event::InlineHtml(html) => Event::Text(html),
            Event::Start(mut tag) => {
                if let Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } = &mut tag {
                    if !markdown_url_is_safe(dest_url) {
                        *dest_url = "#".into();
                    }
                }
                Event::Start(tag)
            }
            other => other,
        })
        .collect();
    let mut heading_counts = HashMap::<String, usize>::new();
    let mut used_heading_ids = HashSet::new();
    for index in 0..events.len() {
        if !matches!(events[index], Event::Start(Tag::Heading { .. })) {
            continue;
        }
        let text: String = events[index + 1..]
            .iter()
            .take_while(|e| !matches!(e, Event::End(TagEnd::Heading(_))))
            .filter_map(|e| match e {
                Event::Text(s) | Event::Code(s) => Some(s.as_ref()),
                _ => None,
            })
            .collect();
        let slug: String = text
            .chars()
            .flat_map(char::to_lowercase)
            .filter_map(|c| {
                if c.is_alphanumeric() || matches!(c, '-' | '_') {
                    Some(c)
                } else if c.is_whitespace() {
                    Some('-')
                } else {
                    None
                }
            })
            .collect();
        let base = if slug.trim_matches('-').is_empty() {
            "section"
        } else {
            slug.trim_matches('-')
        };
        let count = heading_counts.entry(base.to_string()).or_default();
        let mut id = if *count == 0 {
            base.to_string()
        } else {
            format!("{base}-{count}")
        };
        while !used_heading_ids.insert(id.clone()) {
            *count += 1;
            id = format!("{base}-{count}");
        }
        *count += 1;
        if let Event::Start(Tag::Heading { id: heading_id, .. }) = &mut events[index] {
            *heading_id = Some(id.into());
        }
    }
    let mut body = String::new();
    html::push_html(&mut body, events.into_iter());
    format!("<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><meta name=\"color-scheme\" content=\"light dark\"><title>{}</title><style>{MARKDOWN_STYLE}</style></head><body><main>{body}</main></body></html>", escape_html(title))
}

const MARKDOWN_STYLE: &str = r#"
:root{color-scheme:light dark;--bg:#fff;--fg:#24292f;--muted:#57606a;--border:#d0d7de;--soft:#f6f8fa;--link:#0969da}
@media(prefers-color-scheme:dark){:root{--bg:#111318;--fg:#e6edf3;--muted:#9da7b3;--border:#30363d;--soft:#1c2129;--link:#79b8ff}}
*{box-sizing:border-box}html{scroll-behavior:smooth}body{margin:0;background:var(--bg);color:var(--fg);font:15px/1.75 system-ui,-apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif;overflow-wrap:anywhere}
main{max-width:960px;margin:auto;padding:clamp(20px,4vw,48px)}h1,h2,h3,h4,h5,h6{line-height:1.3;margin:1.5em 0 .65em;scroll-margin-top:20px}h1{font-size:2em}h2{font-size:1.5em;border-bottom:1px solid var(--border);padding-bottom:.3em}main>:first-child{margin-top:0}
p,ul,ol,pre,blockquote,table{margin:0 0 1em}li>p{margin:.3em 0}a{color:var(--link);text-underline-offset:3px}a:hover{text-decoration-thickness:2px}img{max-width:100%;height:auto}blockquote{margin-left:0;border-left:3px solid var(--border);padding:0 1em;color:var(--muted)}
code{font: .88em/1.65 ui-monospace,SFMono-Regular,Consolas,monospace;background:var(--soft);padding:.15em .35em;border-radius:4px}pre{overflow:auto;padding:16px;border:1px solid var(--border);border-radius:8px;background:var(--soft)}pre code{padding:0;background:none;white-space:pre}
table{display:block;max-width:100%;overflow:auto;border-collapse:collapse}th,td{padding:7px 12px;border:1px solid var(--border)}th{background:var(--soft);text-align:left}input[type=checkbox]{margin-right:.5em;accent-color:var(--link)}hr{border:0;border-top:1px solid var(--border);margin:1.5em 0}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_escapes_html_titles_and_unsafe_urls_and_assigns_unique_anchors() {
        let html = render_markdown_document("# Same\n\n# Same\n\n# Same-1\n\n[x](jav&#x61;script:alert%281%29)\n\n<svg onload=alert(1)>\n", "<&>.md");
        assert!(html.contains("<title>&lt;&amp;&gt;.md</title>"));
        for id in ["same", "same-1", "same-1-1"] {
            assert_eq!(html.matches(&format!("id=\"{id}\"")).count(), 1);
        }
        assert!(!html.contains("<svg") && !html.contains("href=\"javascript:"));
        for url in [
            "javascript:alert(1)",
            "java\nscript:alert(1)",
            "data:text/html,evil",
            "file:///etc/passwd",
        ] {
            assert!(!markdown_url_is_safe(url));
        }
        for url in [
            "next.md",
            "assets/a.svg",
            "#details",
            "https://example.com/docs",
        ] {
            assert!(markdown_url_is_safe(url));
        }
    }

    #[test]
    fn paths_reject_private_and_traversal_including_symlink_targets() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("good.rs"), "source").unwrap();
        std::fs::write(dir.path().join(".env"), "secret").unwrap();
        assert!(resolve(dir.path(), "good.rs").is_ok());
        for path in [
            "../good.rs",
            "/etc/passwd",
            ".env",
            "foo/../good.rs",
            "foo\\bar",
        ] {
            assert!(resolve(dir.path(), path).is_err(), "{path}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path().join(".env"), dir.path().join("alias.txt"))
                .unwrap();
            assert_eq!(
                resolve(dir.path(), "alias.txt").unwrap_err(),
                StatusCode::FORBIDDEN
            );
        }
    }

    fn claims(issued: u64) -> PreviewClaims {
        PreviewClaims {
            id: "admin".into(),
            admin: true,
            dir: "web".into(),
            kind: PreviewKind::Html,
            issued,
        }
    }

    #[test]
    fn preview_links_are_signed_per_project_and_outlive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("secrets/file-preview-key");
        let signer = PreviewSigner::new(key_path.clone());
        let ticket = signer.sign("one", &claims(7)).unwrap();
        assert!(!ticket.contains('/'), "a link must stay one path segment");
        assert_eq!(signer.verify("one", &ticket), Some(claims(7)));
        assert_eq!(signer.verify("two", &ticket), None, "bound to its project");
        let (payload, tag) = ticket.split_once('.').unwrap();
        let forged = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims(u64::MAX)).unwrap());
        assert_eq!(signer.verify("one", &format!("{forged}.{tag}")), None);
        assert_eq!(signer.verify("one", &format!("{payload}.{payload}")), None);
        assert_eq!(signer.verify("one", payload), None);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&key_path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // A restarted daemon reads the same key, so old links still verify.
        let restarted = PreviewSigner::new(key_path.clone());
        assert_eq!(restarted.verify("one", &ticket), Some(claims(7)));
        // A different key (another home, or a deleted key file) does not.
        let other = PreviewSigner::new(dir.path().join("other/file-preview-key"));
        assert_eq!(other.verify("one", &ticket), None);
        // A damaged key fails closed instead of being replaced.
        std::fs::write(&key_path, "not a key").unwrap();
        assert!(PreviewSigner::new(key_path.clone())
            .sign("one", &claims(7))
            .is_err());
        assert_eq!(std::fs::read_to_string(&key_path).unwrap(), "not a key");
    }

    fn share(path: &str, created: u64) -> FileShare {
        FileShare {
            project: "demo".into(),
            path: path.into(),
            by: "admin".into(),
            admin: true,
            created,
        }
    }

    #[test]
    fn share_records_are_private_reused_briefly_and_void_once_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let shares = FileShares::new(dir.path().join("secrets/file-shares"));
        let now = 1_000_000;
        let (id, created) = shares.create(share("web/index.html", now)).unwrap();
        assert_eq!((id.len(), created), (SHARE_ID_LEN, now));
        assert!(id.bytes().all(|b| SHARE_ID_ALPHABET.contains(&b)));
        assert_eq!(shares.load(&id), Some(share("web/index.html", now)));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(shares.record(&id))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        // Moments later the same document keeps its link and its window; any
        // other document or sharer, or a later share, gets a link of its own.
        let again = shares.create(share("web/index.html", now + 599)).unwrap();
        assert_eq!(again, (id.clone(), now));
        let mut bob = share("web/index.html", now + 599);
        (bob.by, bob.admin) = ("u1".into(), false);
        assert_ne!(shares.create(bob).unwrap().0, id);
        assert_ne!(shares.create(share("a.md", now + 599)).unwrap().0, id);
        let (later, created) = shares.create(share("web/index.html", now + 600)).unwrap();
        assert_ne!(later, id);
        assert_eq!(created, now + 600);
        // The earlier link is still there, and a new process reads it.
        let restarted = FileShares::new(dir.path().join("secrets/file-shares"));
        assert!(restarted.load(&id).is_some());

        // Deleting the record voids the link and never brings it back.
        std::fs::remove_file(shares.record(&later)).unwrap();
        assert_eq!(shares.load(&later), None);
        assert_ne!(
            shares.create(share("web/index.html", now + 601)).unwrap().0,
            later
        );
        // An id is never a path, even to a file that reads as a record.
        for (file, crafted) in [
            ("outside.json", "../outside"),
            ("outside00.json", "../outside00"),
        ] {
            let path = dir.path().join("secrets").join(file);
            std::fs::copy(shares.record(&id), path).unwrap();
            assert_eq!(shares.load(crafted), None, "{crafted}");
        }
    }

    #[test]
    fn share_passes_are_signed_per_share() {
        let dir = tempfile::tempdir().unwrap();
        let signer = PreviewSigner::new(dir.path().join("file-preview-key"));
        let pass = signer.share_pass("k3v9x2m7q4tz", 1_766_534_400).unwrap();
        assert_eq!(pass.len(), 22);
        assert_eq!(
            signer.share_pass_issued("k3v9x2m7q4tz", &pass),
            Some(1_766_534_400)
        );
        assert_eq!(signer.share_pass_issued("k3v9x2m7q4t0", &pass), None);
        let mut later = URL_SAFE_NO_PAD.decode(&pass).unwrap();
        later[3] ^= 1;
        for forged in [
            URL_SAFE_NO_PAD.encode(&later),
            URL_SAFE_NO_PAD.encode(&later[..4]),
            String::new(),
            "not base64!".into(),
        ] {
            assert_eq!(signer.share_pass_issued("k3v9x2m7q4tz", &forged), None);
        }
    }

    /// #263 — past the public window a link opens only for a signed-in ccteam
    /// visitor, who is sent on to a fresh link so the page's assets load too.
    #[tokio::test]
    async fn aged_preview_links_open_only_for_signed_in_visitors() {
        use ccteam_core::{tenants::TenantRegistry, CcteamPaths, ProjectState};
        const TOKEN: &str = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
        let tmp = tempfile::tempdir().unwrap();
        let paths = CcteamPaths {
            root: tmp.path().join("home"),
            projects_root: tmp.path().join("projects"),
        };
        ProjectState::initial("demo".into())
            .save(&paths.project_state("demo"))
            .unwrap();
        let project = paths.project_dir("demo");
        std::fs::create_dir_all(project.join("web/assets")).unwrap();
        std::fs::write(
            project.join("web/index.html"),
            "<link rel=stylesheet href=assets/style.css>",
        )
        .unwrap();
        std::fs::write(project.join("web/assets/style.css"), "h1{}").unwrap();
        let mut registry = TenantRegistry::default();
        let bob = registry.add("bob");
        registry.save(&paths.users_dir()).unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = crate::router_with_state(AppState::with_auth(
            paths.clone(),
            crate::AuthState::enabled(TOKEN.into()),
        ));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let signer = PreviewSigner::new(paths.file_preview_key_path());
        let link = |claims: &PreviewClaims, resource: &str| {
            let ticket = signer.sign("demo", claims).unwrap();
            format!("http://{addr}/api/v1/projects/demo/files/preview/{ticket}/{resource}")
        };
        // Inside the public window (24 hours, once 1) anyone can open it.
        let recent = link(&claims(unix_now() - 23 * 3600), "web/index.html");
        assert_eq!(
            client.get(&recent).send().await.unwrap().status(),
            StatusCode::OK
        );
        let aged = unix_now() - 24 * 3600 - 1;
        let url = link(&claims(aged), "web/index.html?v=1");

        // Anonymous: the public window is closed.
        let response = client.get(&url).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(response.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/html"));
        assert!(response.text().await.unwrap().contains("24"));
        // A cookie that is not a ccteam login changes nothing.
        let forged = client
            .get(&url)
            .header(header::COOKIE, "ccteam_token=00")
            .send()
            .await
            .unwrap();
        assert_eq!(forged.status(), StatusCode::UNAUTHORIZED);

        // Signed in (admin cookie, tenant cookie, or Bearer): sent on to a
        // fresh link for the same resource, which then opens for anyone.
        for (name, value) in [
            (header::COOKIE, format!("ccteam_token={TOKEN}")),
            (header::COOKIE, format!("ccteam_token={}", bob.web_token)),
            (header::AUTHORIZATION, format!("Bearer ccteam:{TOKEN}")),
        ] {
            let response = client.get(&url).header(name, value).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
            let location = response.headers()[header::LOCATION].to_str().unwrap();
            let ticket = location
                .strip_prefix("/api/v1/projects/demo/files/preview/")
                .and_then(|rest| rest.strip_suffix("/web/index.html?v=1"))
                .unwrap();
            let renewed = signer.verify("demo", ticket).unwrap();
            assert!(renewed.issued + 60 > unix_now());
            assert_eq!(
                renewed,
                PreviewClaims {
                    issued: renewed.issued,
                    ..claims(aged)
                }
            );
            let page = client
                .get(format!("http://{addr}{location}"))
                .send()
                .await
                .unwrap();
            assert_eq!(page.status(), StatusCode::OK);
            let asset = location.replace("index.html?v=1", "assets/style.css");
            let asset = client
                .get(format!("http://{addr}{asset}"))
                .send()
                .await
                .unwrap();
            assert_eq!(asset.status(), StatusCode::OK);
        }

        // An aged asset request carries no cookie (opaque sandbox): refused.
        let asset = client
            .get(link(&claims(aged), "web/assets/style.css"))
            .send()
            .await
            .unwrap();
        assert_eq!(asset.status(), StatusCode::UNAUTHORIZED);

        // A link whose minting tenant was removed is void, login or not.
        let tenant_link = link(
            &PreviewClaims {
                id: bob.id.clone(),
                admin: false,
                ..claims(unix_now())
            },
            "web/index.html",
        );
        let mut registry = TenantRegistry::load(&paths.users_dir());
        assert!(registry.remove(&bob.id));
        registry.save(&paths.users_dir()).unwrap();
        let response = client
            .get(&tenant_link)
            .header(header::COOKIE, format!("ccteam_token={TOKEN}"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn walk_bounded_prioritizes_tracked_and_never_starves_siblings_behind_huge_dir() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        // Tracked source tree
        std::fs::create_dir_all(root.join("crates/app/src")).unwrap();
        std::fs::write(root.join("crates/app/src/main.rs"), "fn main() {}").unwrap();
        // Medium gitignored docs directory (must load completely)
        std::fs::create_dir_all(root.join("docs-local/notes")).unwrap();
        std::fs::write(root.join("docs-local/README.md"), "# draft").unwrap();
        std::fs::write(root.join("docs-local/notes/spec.md"), "spec").unwrap();
        // Huge gitignored directory that would starve DFS
        for sub in ["alpha", "beta", "gamma"] {
            std::fs::create_dir_all(root.join("references").join(sub)).unwrap();
            for i in 0..8 {
                std::fs::write(
                    root.join("references").join(sub).join(format!("f{i}.rs")),
                    "x",
                )
                .unwrap();
            }
        }
        // Private skipped directory must NOT consume walk budget
        std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        for i in 0..30 {
            std::fs::write(root.join("node_modules/pkg").join(format!("m{i}.js")), "x").unwrap();
        }

        let ignored = HashSet::from(["docs-local".to_string(), "references".to_string()]);
        let budget = WalkBudget {
            max_paths: 20,
            ignored_branch_cap: 5,
            max_flat_entries: 50,
        };
        let walked = walk_bounded(&root, &root, &ignored, budget).unwrap();

        // Tracked files and medium ignored docs-local are both fully loaded.
        assert!(walked.paths.contains(&"crates/app/src/main.rs".to_string()));
        assert!(walked.paths.contains(&"docs-local/README.md".to_string()));
        assert!(walked
            .paths
            .contains(&"docs-local/notes/spec.md".to_string()));
        // Giant ignored branch stopped early and reported its unexpanded dirs.
        assert!(walked.truncated);
        assert!(!walked.unloaded_dirs.is_empty());
        assert!(walked
            .unloaded_dirs
            .iter()
            .all(|d| d.starts_with("references/") && d.ends_with('/')));
        // Invariant: every unloaded dir is already in `paths` and has zero
        // emitted descendants so lazy loading never produces half-loaded dirs.
        for u in &walked.unloaded_dirs {
            assert!(walked.paths.contains(u), "missing {u} in paths");
            assert!(
                !walked.paths.iter().any(|p| p != u && p.starts_with(u)),
                "unloaded dir {u} already had descendants in paths"
            );
        }
        // Expanding one unloaded directory on demand reveals its children.
        let target = walked.unloaded_dirs[0].trim_end_matches('/');
        let sub = walk_bounded(&root, &root.join(target), &HashSet::new(), budget).unwrap();
        assert!(sub.paths.contains(&format!("{target}/f0.rs")));
        assert!(!sub.truncated);
        assert!(sub.unloaded_dirs.is_empty());
    }

    #[test]
    fn walk_bounded_defers_oversized_flat_subdir_without_starving_siblings() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("huge_assets")).unwrap();
        for i in 0..15 {
            std::fs::write(root.join("huge_assets").join(format!("img{i}.svg")), "x").unwrap();
        }
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/lib.rs"), "pub fn ok() {}").unwrap();

        let budget = WalkBudget {
            max_paths: 10,
            ignored_branch_cap: 10,
            max_flat_entries: 50,
        };
        let walked = walk_bounded(&root, &root, &HashSet::new(), budget).unwrap();
        assert!(walked.paths.contains(&"src/lib.rs".to_string()));
        assert!(walked.paths.contains(&"huge_assets/".to_string()));
        assert_eq!(walked.unloaded_dirs, vec!["huge_assets/".to_string()]);
        assert!(walked.truncated);

        // Requesting the oversized flat directory directly returns all its direct
        // files up to `max_flat_entries`.
        let sub = walk_bounded(&root, &root.join("huge_assets"), &HashSet::new(), budget).unwrap();
        assert_eq!(sub.paths.len(), 15);
        assert!(!sub.truncated);
        assert!(sub.unloaded_dirs.is_empty());
    }

    #[test]
    fn normalize_dir_query_rejects_leading_slash_and_strips_trailing() {
        assert_eq!(normalize_dir_query(None).unwrap(), None);
        assert_eq!(normalize_dir_query(Some("")).unwrap(), None);
        assert_eq!(
            normalize_dir_query(Some("docs-local/")).unwrap(),
            Some("docs-local".to_string())
        );
        assert_eq!(
            normalize_dir_query(Some("a/b///")).unwrap(),
            Some("a/b".to_string())
        );
        assert_eq!(
            normalize_dir_query(Some("/")).unwrap_err(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            normalize_dir_query(Some("/etc/passwd")).unwrap_err(),
            StatusCode::FORBIDDEN
        );
    }
}
