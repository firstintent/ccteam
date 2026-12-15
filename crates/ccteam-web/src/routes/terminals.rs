//! Project terminal REST + WebSocket surface (#251). The model, lifecycle and
//! wire frames live in [`crate::terminal`]; this module is the HTTP edge.
//!
//! Access, in order, on every endpoint:
//!
//! 1. Availability — auth must be ON (an auth-less server has no identity to
//!    own a shell) and `terminal.enabled` set; otherwise 404
//!    `{"error":"TERMINAL_DISABLED","reason":"auth_required"|"disabled"}`.
//! 2. Project — the project-addressed paths sit behind
//!    `auth::project_acl_layer` like every `/projects/{slug}/…` route; a
//!    remote project (catalog `host` ≠ local) is 501: its files are on
//!    another machine and a local shell must never stand in for it.
//! 3. Ownership — a terminal is visible ONLY to the identity that opened it
//!    (`Identity::owner_tag`); anyone else gets the same 404 as for a tid
//!    that never existed. Admin and tenants are peers here.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::{
    body::Bytes,
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Path, Query, State,
    },
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Extension, Json, Router,
};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;

use crate::auth::Identity;
use crate::state::AppState;
use crate::terminal::{
    ClientFrame, CreateSpec, Resume, ServerFrame, Terminal, TerminalError, TerminalOptions,
    TerminalView, UnavailableReason, SUBPROTOCOL,
};

/// Largest binary frame the server sends (replay is chunked to this).
const FRAME_BYTES: usize = 64 * 1024;
/// Output sent per turn of a socket's output loop before it looks at its
/// events again: under a flood (`yes`, a runaway build) a socket on a slow
/// link never catches up, and `closed` / `exit` must still get through.
const TURN_BYTES: usize = 4 * FRAME_BYTES;
/// Largest message a client may send (one paste).
const MAX_CLIENT_MESSAGE: usize = 1024 * 1024;
const MAX_TITLE_CHARS: usize = 128;

/// The terminal socket (not in OpenAPI: a WebSocket). Path is under the
/// project-addressed `/ws/{slug}/…` family, so the project ACL covers it.
pub fn router() -> Router<AppState> {
    Router::new().route("/ws/{slug}/terminals/{tid}", get(handle_terminal_ws))
}

/// `GET /api/v1/terminals` / `GET …/projects/{slug}/terminals` body.
#[derive(Debug, Serialize, ToSchema)]
pub struct TerminalList {
    pub terminals: Vec<TerminalView>,
}

/// `POST /api/v1/projects/{slug}/terminals` body (every field optional; an
/// empty body is fine).
#[derive(Debug, Default, Deserialize, ToSchema)]
pub struct CreateTerminalBody {
    /// Initial user title (`null` = let the client derive one).
    #[serde(default)]
    pub title: Option<String>,
    /// Initial PTY size (default 80×24); the controlling socket resizes later.
    #[serde(default)]
    pub cols: Option<u16>,
    #[serde(default)]
    pub rows: Option<u16>,
}

/// `PATCH /api/v1/projects/{slug}/terminals/{tid}` body.
#[derive(Debug, Deserialize, ToSchema)]
pub struct RenameTerminalBody {
    /// The user's title; `null` or blank clears it (back to the derived one).
    pub title: Option<String>,
}

/// A refused terminal request. Kept small (`Result<_, Refusal>` flows through
/// the gate helpers) and rendered into a response at the handler edge.
#[derive(Debug)]
enum Refusal {
    /// 404 `{"error":"TERMINAL_DISABLED","reason":…}`.
    Unavailable(UnavailableReason),
    /// `{"error": code, "message": message}` with `status`.
    Error(StatusCode, &'static str, String),
}

impl Refusal {
    fn not_found() -> Self {
        Refusal::Error(
            StatusCode::NOT_FOUND,
            "TERMINAL_NOT_FOUND",
            "no such terminal".into(),
        )
    }

    fn remote() -> Self {
        Refusal::Error(
            StatusCode::NOT_IMPLEMENTED,
            "TERMINAL_REMOTE_UNSUPPORTED",
            "terminals are not available for remote projects".into(),
        )
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        match self {
            Refusal::Unavailable(reason) => (
                StatusCode::NOT_FOUND,
                Json(json!({"error": "TERMINAL_DISABLED", "reason": reason})),
            )
                .into_response(),
            Refusal::Error(status, code, message) => {
                (status, Json(json!({"error": code, "message": message}))).into_response()
            }
        }
    }
}

fn terminal_error(app: &AppState, owner: &str, err: TerminalError) -> Response {
    match err {
        TerminalError::Limit { scope, limit } => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "TERMINAL_LIMIT",
                "message": format!("at most {limit} terminals ({scope} limit); close one first"),
                "scope": scope,
                "limit": limit,
                "terminals": app.terminals.list(owner, None),
            })),
        )
            .into_response(),
        TerminalError::Spawn(err) => {
            tracing::error!(%owner, err = %format!("{err:#}"), "terminal spawn failed");
            Refusal::Error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "TERMINAL_SPAWN_FAILED",
                format!("{err:#}"),
            )
            .into_response()
        }
        TerminalError::ShuttingDown => Refusal::Error(
            StatusCode::SERVICE_UNAVAILABLE,
            "TERMINAL_SHUTTING_DOWN",
            "the daemon is shutting down".into(),
        )
        .into_response(),
    }
}

/// Gate 1 (see module doc).
fn available(app: &AppState) -> Result<(), Refusal> {
    app.terminals
        .ensure_available(app.auth.enabled)
        .map_err(Refusal::Unavailable)
}

/// Gate 2: the project's local root (canonical directory) and whether it is
/// a catalog entry. 404 for an unknown project, 501 for a remote one. The
/// probes touch the project's filesystem, so they run on the blocking pool
/// (a hung mount must not stall a runtime worker).
async fn resolve_project(app: &AppState, slug: &str) -> Result<(PathBuf, bool), Refusal> {
    let (app, slug) = (app.clone(), slug.to_string());
    tokio::task::spawn_blocking(move || project_root(&app, &slug))
        .await
        .unwrap_or_else(|err| {
            Err(Refusal::Error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "PROJECT_PROBE_FAILED",
                err.to_string(),
            ))
        })
}

fn project_root(app: &AppState, slug: &str) -> Result<(PathBuf, bool), Refusal> {
    let catalog = app.terminals.catalog().unwrap_or_default();
    let entry = catalog.projects.iter().find(|p| p.slug == slug);
    if entry.is_some_and(|e| e.host != ccteam_core::LOCAL_HOST) {
        return Err(Refusal::remote());
    }
    let dir = entry
        .map(|e| e.path.clone())
        .unwrap_or_else(|| app.paths.projects_root.join(slug));
    let missing = || {
        Refusal::Error(
            StatusCode::NOT_FOUND,
            "PROJECT_NOT_FOUND",
            "project not found".into(),
        )
    };
    if !ccteam_core::CcteamPaths::project_state_in(&dir).is_file() {
        return Err(missing());
    }
    match dir.canonicalize() {
        Ok(root) if root.is_dir() => Ok((root, entry.is_some())),
        _ => Err(missing()),
    }
}

/// List the caller's terminals across every project.
#[utoipa::path(
    get,
    path = "/api/v1/terminals",
    tag = "terminals",
    responses(
        (status = 200, description = "The caller's own terminals (never another identity's)", body = TerminalList),
        (status = 404, description = "Terminals unavailable: `{error:\"TERMINAL_DISABLED\", reason:\"disabled\"|\"auth_required\"}`"),
    ),
)]
pub(crate) async fn handle_list_terminals(
    State(app): State<AppState>,
    Extension(identity): Extension<Identity>,
) -> Response {
    if let Err(refusal) = available(&app) {
        return refusal.into_response();
    }
    Json(TerminalList {
        terminals: app.terminals.list(&identity.owner_tag(), None),
    })
    .into_response()
}

/// List the caller's terminals in one project.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/terminals",
    tag = "terminals",
    params(("slug" = String, Path, description = "Project slug")),
    responses(
        (status = 200, description = "The caller's own terminals in this project", body = TerminalList),
        (status = 404, description = "Unknown project, or terminals unavailable (`TERMINAL_DISABLED`)"),
        (status = 501, description = "Remote project (`TERMINAL_REMOTE_UNSUPPORTED`)"),
    ),
)]
pub(crate) async fn handle_list_project_terminals(
    State(app): State<AppState>,
    Extension(identity): Extension<Identity>,
    Path(slug): Path<String>,
) -> Response {
    if let Err(refusal) = available(&app) {
        return refusal.into_response();
    }
    if let Err(refusal) = resolve_project(&app, &slug).await {
        return refusal.into_response();
    }
    Json(TerminalList {
        terminals: app.terminals.list(&identity.owner_tag(), Some(&slug)),
    })
    .into_response()
}

/// Open a terminal: a login shell in the project root.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/terminals",
    tag = "terminals",
    params(("slug" = String, Path, description = "Project slug")),
    request_body(content = CreateTerminalBody, description = "Optional; an empty body opens an 80×24 terminal"),
    responses(
        (status = 201, description = "Opened", body = TerminalView),
        (status = 400, description = "Malformed body / title"),
        (status = 404, description = "Unknown project, or terminals unavailable (`TERMINAL_DISABLED`)"),
        (status = 409, description = "Over a limit (8 per project, 16 per identity, 32 per daemon; exited terminals count): `{error:\"TERMINAL_LIMIT\", scope, limit, terminals}` lists the caller's terminals"),
        (status = 501, description = "Remote project (`TERMINAL_REMOTE_UNSUPPORTED`)"),
        (status = 503, description = "The daemon is shutting down (`TERMINAL_SHUTTING_DOWN`)"),
    ),
)]
pub(crate) async fn handle_create_terminal(
    State(app): State<AppState>,
    Extension(identity): Extension<Identity>,
    Path(slug): Path<String>,
    body: Bytes,
) -> Response {
    if let Err(refusal) = available(&app) {
        return refusal.into_response();
    }
    let body: CreateTerminalBody = if body.iter().all(u8::is_ascii_whitespace) {
        CreateTerminalBody::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(body) => body,
            Err(err) => {
                return Refusal::Error(StatusCode::BAD_REQUEST, "INVALID_BODY", err.to_string())
                    .into_response()
            }
        }
    };
    let title = match clean_title(body.title) {
        Ok(title) => title,
        Err(refusal) => return refusal.into_response(),
    };
    let (root, registered) = match resolve_project(&app, &slug).await {
        Ok(found) => found,
        Err(refusal) => return refusal.into_response(),
    };
    let owner = identity.owner_tag();
    let spec = CreateSpec {
        title,
        cols: body.cols,
        rows: body.rows,
    };
    match app
        .terminals
        .create(&owner, &slug, root, registered, spec)
        .await
    {
        Ok(view) => (StatusCode::CREATED, Json(view)).into_response(),
        Err(err) => terminal_error(&app, &owner, err),
    }
}

/// Rename a terminal. The user's title is stored and always wins over a
/// derived one; `null` clears it.
#[utoipa::path(
    patch,
    path = "/api/v1/projects/{slug}/terminals/{tid}",
    tag = "terminals",
    params(
        ("slug" = String, Path, description = "Project slug"),
        ("tid" = String, Path, description = "Terminal id (`t` + 16 hex digits)"),
    ),
    request_body = RenameTerminalBody,
    responses(
        (status = 200, description = "Renamed", body = TerminalView),
        (status = 400, description = "Title too long or contains control characters"),
        (status = 404, description = "No such terminal for this identity, or terminals unavailable"),
        (status = 501, description = "Remote project"),
    ),
)]
pub(crate) async fn handle_rename_terminal(
    State(app): State<AppState>,
    Extension(identity): Extension<Identity>,
    Path((slug, tid)): Path<(String, String)>,
    Json(body): Json<RenameTerminalBody>,
) -> Response {
    let terminal = match lookup(&app, &identity, &slug, &tid) {
        Ok(t) => t,
        Err(refusal) => return refusal.into_response(),
    };
    match clean_title(body.title) {
        Ok(title) => {
            terminal.set_title(title);
            Json(terminal.view()).into_response()
        }
        Err(refusal) => refusal.into_response(),
    }
}

/// End a terminal now: its whole session gets SIGHUP, then SIGKILL; there is
/// no grace period.
#[utoipa::path(
    delete,
    path = "/api/v1/projects/{slug}/terminals/{tid}",
    tag = "terminals",
    params(
        ("slug" = String, Path, description = "Project slug"),
        ("tid" = String, Path, description = "Terminal id (`t` + 16 hex digits)"),
    ),
    responses(
        (status = 200, description = "Ended: `{removed: true}`; attached sockets got `closed{reason:\"user_closed\"}`", body = serde_json::Value),
        (status = 404, description = "No such terminal for this identity, or terminals unavailable"),
        (status = 501, description = "Remote project"),
    ),
)]
pub(crate) async fn handle_delete_terminal(
    State(app): State<AppState>,
    Extension(identity): Extension<Identity>,
    Path((slug, tid)): Path<(String, String)>,
) -> Response {
    let terminal = match lookup(&app, &identity, &slug, &tid) {
        Ok(t) => t,
        Err(refusal) => return refusal.into_response(),
    };
    app.terminals
        .close(&terminal, crate::terminal::CloseReason::UserClosed);
    Json(json!({"removed": true})).into_response()
}

/// All three gates for an existing terminal.
fn lookup(
    app: &AppState,
    identity: &Identity,
    slug: &str,
    tid: &str,
) -> Result<Arc<Terminal>, Refusal> {
    available(app)?;
    remote_gate(app, slug)?;
    app.terminals
        .get(&identity.owner_tag(), slug, tid)
        .ok_or_else(Refusal::not_found)
}

/// The 501 half of gate 2, for endpoints that address an existing terminal
/// (its project root was resolved when it was opened).
fn remote_gate(app: &AppState, slug: &str) -> Result<(), Refusal> {
    let remote = app.terminals.catalog().is_some_and(|c| {
        c.projects
            .iter()
            .any(|p| p.slug == slug && p.host != ccteam_core::LOCAL_HOST)
    });
    if remote {
        Err(Refusal::remote())
    } else {
        Ok(())
    }
}

fn clean_title(title: Option<String>) -> Result<Option<String>, Refusal> {
    let Some(title) = title
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
    else {
        return Ok(None);
    };
    if title.chars().count() > MAX_TITLE_CHARS || title.chars().any(char::is_control) {
        return Err(Refusal::Error(
            StatusCode::BAD_REQUEST,
            "INVALID_TITLE",
            format!("a title is at most {MAX_TITLE_CHARS} characters, without control characters"),
        ));
    }
    Ok(Some(title))
}

#[derive(Debug, Deserialize)]
struct TerminalSocketQuery {
    /// Stream offset the page has rendered up to (reconnect). Absent = a
    /// fresh page: full replay + a redraw nudge to the foreground program.
    since: Option<u64>,
}

/// `GET /ws/{slug}/terminals/{tid}?since=<offset>`, subprotocol
/// `ccteam-term.v1`. Binary frames carry raw bytes both ways; text frames
/// carry the JSON control frames of [`ServerFrame`] / [`ClientFrame`].
async fn handle_terminal_ws(
    ws: WebSocketUpgrade,
    State(app): State<AppState>,
    identity: Option<Extension<Identity>>,
    Path((slug, tid)): Path<(String, String)>,
    Query(query): Query<TerminalSocketQuery>,
    headers: HeaderMap,
) -> Response {
    let Some(Extension(identity)) = identity else {
        return Refusal::Unavailable(UnavailableReason::AuthRequired).into_response();
    };
    let terminal = match lookup(&app, &identity, &slug, &tid) {
        Ok(t) => t,
        Err(refusal) => return refusal.into_response(),
    };
    if !offers_subprotocol(&headers) {
        return Refusal::Error(
            StatusCode::BAD_REQUEST,
            "SUBPROTOCOL_REQUIRED",
            format!("request the `{SUBPROTOCOL}` WebSocket subprotocol"),
        )
        .into_response();
    }
    let resume = query.since.map_or(Resume::Fresh, Resume::Since);
    ws.protocols([SUBPROTOCOL])
        .max_message_size(MAX_CLIENT_MESSAGE)
        .on_upgrade(move |socket| run_socket(socket, app, terminal, resume))
}

fn offers_subprotocol(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|p| p.trim() == SUBPROTOCOL)
}

/// The socket's send half. Every send is bounded by the peer timeout: a
/// peer that stops draining would otherwise block a send until the kernel
/// gives up on the connection, keeping its place (and control) and the
/// terminal out of its grace period.
struct Outbox {
    sink: SplitSink<WebSocket, Message>,
    timeout: Duration,
}

impl Outbox {
    async fn send(&mut self, message: Message) -> Result<(), axum::Error> {
        match tokio::time::timeout(self.timeout, self.sink.send(message)).await {
            Ok(sent) => sent,
            Err(_) => Err(axum::Error::new(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "the peer stopped draining the socket",
            ))),
        }
    }

    async fn frame(&mut self, frame: &ServerFrame) -> Result<(), axum::Error> {
        let text = serde_json::to_string(frame).unwrap_or_default();
        self.send(Message::Text(text.into())).await
    }

    async fn close(&mut self) {
        let _ = tokio::time::timeout(self.timeout, self.sink.close()).await;
    }
}

async fn run_socket(socket: WebSocket, app: AppState, terminal: Arc<Terminal>, resume: Resume) {
    let manager = Arc::clone(&app.terminals);
    let opts = manager.options().clone();
    let (sink, stream) = socket.split();
    let mut out = Outbox {
        sink,
        timeout: opts.peer_timeout,
    };
    match manager.attach(&terminal, resume) {
        Ok(attachment) => {
            let conn = attachment.conn;
            if let Err(err) = serve(&mut out, stream, &terminal, attachment, &opts).await {
                tracing::debug!(tid = %terminal.tid, conn, %err, "terminal socket ended");
            }
            manager.detach(&terminal, conn);
        }
        Err(reason) => {
            let _ = out.frame(&ServerFrame::Closed { reason }).await;
            out.close().await;
        }
    }
}

async fn serve(
    out: &mut Outbox,
    stream: SplitStream<WebSocket>,
    terminal: &Terminal,
    attachment: crate::terminal::Attachment,
    opts: &TerminalOptions,
) -> Result<(), axum::Error> {
    let crate::terminal::Attachment {
        conn,
        events,
        output,
        opening,
        replay,
        exit,
        offset,
    } = attachment;
    for frame in &opening {
        out.frame(frame).await?;
    }
    for chunk in replay.chunks(FRAME_BYTES) {
        out.send(Message::Binary(Bytes::copy_from_slice(chunk)))
            .await?;
    }
    if let Some(frame) = &exit {
        out.frame(frame).await?;
    }
    // The two directions run concurrently: a page that cannot keep up with
    // the output (a flood on a slow link) blocks only the output side, and
    // its Ctrl-C still reaches the terminal. Whichever side ends first ends
    // the socket.
    let heard = PeerClock::new();
    tokio::select! {
        () = read_input(stream, terminal, conn, &heard) => Ok(()),
        result = write_output(out, terminal, events, output, offset, &heard, opts) => result,
    }
}

/// When the peer was last heard from (any frame), for the silence limit.
struct PeerClock {
    base: Instant,
    last_ms: std::sync::atomic::AtomicU64,
}

impl PeerClock {
    fn new() -> Self {
        Self {
            base: Instant::now(),
            last_ms: std::sync::atomic::AtomicU64::new(0),
        }
    }

    fn heard(&self) {
        let now = u64::try_from(self.base.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.last_ms
            .store(now, std::sync::atomic::Ordering::Relaxed);
    }

    fn silence(&self) -> Duration {
        let last = Duration::from_millis(self.last_ms.load(std::sync::atomic::Ordering::Relaxed));
        self.base.elapsed().saturating_sub(last)
    }
}

/// The socket's input side: raw input (controller only) and control frames.
async fn read_input(
    mut stream: SplitStream<WebSocket>,
    terminal: &Terminal,
    conn: u64,
    heard: &PeerClock,
) {
    while let Some(Ok(message)) = stream.next().await {
        heard.heard();
        match message {
            Message::Binary(bytes) => match terminal.input_sender(conn) {
                // Awaiting a full queue back-pressures this socket's input
                // instead of buffering without bound.
                Some(input) => {
                    let _ = input.send(bytes.to_vec()).await;
                }
                None => tracing::debug!(
                    tid = %terminal.tid, conn,
                    "dropped input from a connection that does not control the terminal"
                ),
            },
            Message::Text(text) => match serde_json::from_str::<ClientFrame>(text.as_str()) {
                Ok(ClientFrame::Resize { cols, rows }) => {
                    if !terminal.resize(conn, cols, rows) {
                        tracing::debug!(
                            tid = %terminal.tid, conn,
                            "ignored resize from a connection that does not control the terminal"
                        );
                    }
                }
                Ok(ClientFrame::Takeover) => terminal.takeover(conn),
                Err(_) => {
                    tracing::debug!(tid = %terminal.tid, conn, "ignored an unknown control frame")
                }
            },
            Message::Close(_) => return,
            Message::Ping(_) | Message::Pong(_) => {}
        }
    }
}

/// The socket's output side: terminal output, control events, keepalive.
async fn write_output(
    out: &mut Outbox,
    terminal: &Terminal,
    mut events: tokio::sync::mpsc::UnboundedReceiver<ServerFrame>,
    mut output: tokio::sync::watch::Receiver<u64>,
    mut pos: u64,
    heard: &PeerClock,
    opts: &TerminalOptions,
) -> Result<(), axum::Error> {
    // Output is waiting beyond what the last turn sent.
    let mut behind = false;
    let mut ping =
        tokio::time::interval_at(tokio::time::Instant::now() + opts.keepalive, opts.keepalive);
    loop {
        tokio::select! {
            changed = output.changed(), if !behind => {
                if changed.is_err() {
                    return Ok(());
                }
                behind = pump(out, terminal, &mut pos, TURN_BYTES).await?;
            }
            () = std::future::ready(()), if behind => {
                behind = pump(out, terminal, &mut pos, TURN_BYTES).await?;
            }
            event = events.recv() => {
                let Some(frame) = event else { return Ok(()) };
                // Output produced before the event reaches the page first
                // (bounded: up to the end as of now, not a moving target).
                let end = terminal.output_end();
                while pos < end && pump(out, terminal, &mut pos, TURN_BYTES).await? {}
                out.frame(&frame).await?;
                if matches!(frame, ServerFrame::Closed { .. }) {
                    out.close().await;
                    return Ok(());
                }
            }
            _ = ping.tick() => {
                if heard.silence() > opts.peer_timeout {
                    return Ok(());
                }
                out.send(Message::Ping(Bytes::new())).await?;
            }
        }
    }
}

/// Send output from `pos`, at most about `budget` bytes. A socket that fell
/// behind the ring is told `reset{truncated}` and continues from the ring
/// start. Returns whether the budget ran out (more may be waiting).
async fn pump(
    out: &mut Outbox,
    terminal: &Terminal,
    pos: &mut u64,
    budget: usize,
) -> Result<bool, axum::Error> {
    let mut sent = 0;
    while sent < budget {
        let (from, bytes) = terminal.read_output(*pos, FRAME_BYTES);
        if from > *pos {
            out.frame(&ServerFrame::Reset {
                truncated: true,
                offset: from,
            })
            .await?;
        }
        *pos = from + bytes.len() as u64;
        if bytes.is_empty() {
            return Ok(false);
        }
        sent += bytes.len();
        out.send(Message::Binary(bytes.into())).await?;
    }
    Ok(true)
}
