//! #219: project-contained, read-only files and sandboxed HTML previews.
//! Preview capabilities carry the minting identity, never a web bearer. Even
//! cookieless requests from an opaque sandbox pass the ordinary project ACL.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::Read,
    path::{Component, Path as FsPath, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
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
const PREVIEW_TTL: Duration = Duration::from_secs(3600);
const PREVIEW_CSP: &str = "sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline' 'unsafe-eval' http: https: data: blob:; style-src 'unsafe-inline' http: https: data:; img-src http: https: data: blob:; font-src http: https: data:; media-src http: https: data: blob:; connect-src 'none'; frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'";

const MARKDOWN_CSP: &str = "sandbox; default-src 'none'; script-src 'none'; style-src 'unsafe-inline'; img-src http: https:; connect-src 'none'; frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'";

#[derive(Clone, Copy, PartialEq, Eq)]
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

struct PreviewGrant {
    slug: String,
    directory: PathBuf,
    kind: PreviewKind,
    identity: Identity,
    expires: Instant,
}

#[derive(Default)]
pub(crate) struct PreviewRegistry(Mutex<HashMap<String, PreviewGrant>>);

impl PreviewRegistry {
    fn mint(
        &self,
        slug: String,
        identity: Identity,
        directory: PathBuf,
        kind: PreviewKind,
    ) -> Result<String, StatusCode> {
        let mut grants = self.0.lock().unwrap_or_else(|e| e.into_inner());
        grants.retain(|_, grant| grant.expires > Instant::now());
        if grants.len() >= 1024 {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        let mut random = [0u8; 24];
        rand::thread_rng().fill_bytes(&mut random);
        let token: String = random.iter().map(|b| format!("{b:02x}")).collect();
        grants.insert(
            token.clone(),
            PreviewGrant {
                slug,
                directory,
                kind,
                identity,
                expires: Instant::now() + PREVIEW_TTL,
            },
        );
        Ok(token)
    }

    fn principal(&self, slug: &str, token: &str) -> Option<Identity> {
        let grants = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let grant = grants.get(token)?;
        (grant.slug == slug && grant.expires > Instant::now()).then(|| grant.identity.clone())
    }

    fn scope(&self, slug: &str, token: &str) -> Option<(PathBuf, PreviewKind)> {
        let grants = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let grant = grants.get(token)?;
        (grant.slug == slug && grant.expires > Instant::now())
            .then(|| (grant.directory.clone(), grant.kind))
    }
}

/// Only preview-resource GET/HEADs can authenticate with this capability.
/// Normal cookies must not override it (including after a login switch).
pub(crate) fn preview_identity(
    app: &AppState,
    method: &Method,
    path: &str,
) -> Option<Option<Identity>> {
    let rest = path.strip_prefix("/api/v1/projects/")?;
    let (slug, rest) = rest.split_once('/')?;
    let rest = rest.strip_prefix("files/preview/")?;
    let (ticket, _) = rest.split_once('/')?;
    Some(if method == Method::GET || method == Method::HEAD {
        app.file_previews.principal(slug, ticket)
    } else {
        None
    })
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

async fn git_status(root: &FsPath) -> HashMap<String, String> {
    use tokio::io::AsyncReadExt;
    let mut command = tokio::process::Command::new("git");
    command
        .args(["--no-optional-locks", "-c", "core.fsmonitor=false", "-C"])
        .arg(root)
        .args(["status", "--porcelain=v1", "-z", "--untracked-files=normal"])
        .kill_on_drop(true)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let read_status = async move {
        let mut child = command.spawn().ok()?;
        let stdout = child.stdout.take()?;
        let mut output = Vec::new();
        stdout
            .take(2 * 1024 * 1024 + 1)
            .read_to_end(&mut output)
            .await
            .ok()?;
        if output.len() > 2 * 1024 * 1024 {
            return None;
        }
        child.wait().await.ok()?.success().then_some(output)
    };
    let Ok(Some(output)) = tokio::time::timeout(Duration::from_secs(3), read_status).await else {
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

#[utoipa::path(post, path = "/api/v1/projects/{slug}/files/preview", tag = "projects",
    params(("slug" = String, Path)), request_body = PreviewRequest,
    responses((status = 200, body = PreviewLink, description = "One-hour read-only preview capability")))]
pub(crate) async fn handle_mint_preview(
    State(app): State<AppState>,
    Path(slug): Path<String>,
    Extension(identity): Extension<Identity>,
    Json(body): Json<PreviewRequest>,
) -> Response {
    let root = match project_root(&app, &slug) {
        Ok(p) => p,
        Err((s, message)) => return error(s, message),
    };
    let path = match resolve(&root, &body.path) {
        Ok(path) if path.is_file() && preview_kind(&path).is_some() => path,
        _ => return error(StatusCode::NOT_FOUND, "Preview document not found"),
    };
    let kind = preview_kind(&path).expect("preview kind checked above");
    let directory = path.parent().unwrap_or(&root).to_path_buf();
    let ticket = match app
        .file_previews
        .mint(slug.clone(), identity, directory, kind)
    {
        Ok(t) => t,
        Err(s) => return error(s, "Too many open previews"),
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
        expires_in: PREVIEW_TTL.as_secs(),
    })
    .into_response()
}

#[utoipa::path(get, path = "/api/v1/projects/{slug}/files/preview/{ticket}/{*path}", tag = "projects",
    params(("slug" = String, Path), ("ticket" = String, Path), ("path" = String, Path)),
    responses((status = 200, description = "Sandboxed preview or relative asset")))]
pub(crate) async fn handle_preview(
    State(app): State<AppState>,
    Path((slug, ticket, relative)): Path<(String, String, String)>,
) -> Response {
    let root = match project_root(&app, &slug) {
        Ok(p) => p,
        Err((s, message)) => return error(s, message),
    };
    let path = match resolve(&root, &relative) {
        Ok(p) => p,
        Err(s) => return error(s, "Preview resource unavailable"),
    };
    let Some((directory, grant_kind)) = app.file_previews.scope(&slug, &ticket) else {
        return error(StatusCode::UNAUTHORIZED, "Preview expired");
    };
    // A page (and any third-party script it includes) can read its ticket.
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

    #[test]
    fn expired_and_cross_project_preview_capabilities_fail_closed() {
        let registry = PreviewRegistry::default();
        let token = registry
            .mint(
                "one".into(),
                Identity::admin(),
                PathBuf::from("/project/web"),
                PreviewKind::Html,
            )
            .unwrap();
        assert!(registry.principal("one", &token).is_some());
        assert!(registry.principal("two", &token).is_none());
        registry.0.lock().unwrap().get_mut(&token).unwrap().expires = Instant::now();
        assert!(registry.principal("one", &token).is_none());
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
