//! Project terminals (#251): a daemon-held PTY shell per terminal, opened by
//! a signed-in web user in one of their local projects.
//!
//! What this is NOT, by design (AGENTS.md red lines): no agent harness,
//! routing, state inference or orchestration ever touches a terminal. Output
//! is relayed as opaque bytes — never parsed, never written to `turns.jsonl`
//! / `progress.jsonl`. The audit trail is daemon `tracing` only (create /
//! attach / detach / takeover / exit / kill with owner, slug, tid, pid) and
//! never carries input or output bytes.
//!
//! ## Shape
//!
//! - One shell per terminal, started as a login shell in the project root
//!   with an allowlisted environment (no `CCTEAM_*`, no tokens: the login
//!   shell loads the user's own environment). The child setup — default
//!   signal dispositions, empty signal mask, `setsid`, `TIOCSCTTY`, inherited
//!   fds closed — is portable-pty 0.9's unix spawn, the same sequence Codex's
//!   PTY layer runs (`configure_child_terminal`).
//! - One reader thread per terminal (stopped when the terminal ends, see
//!   `PtyReader`) appends to a ring indexed by cumulative byte offset.
//!   Connections PULL from the ring (woken by a `watch` of the end offset),
//!   so a slow socket never buffers without bound: it falls behind, and if
//!   the ring has dropped what it had not sent yet it is told
//!   `reset{truncated}` and resumes from the ring start.
//! - Exactly one attached connection controls input and size; the others are
//!   read-only until they `takeover` (or, with no controller, simply type).
//! - Lifecycle: alive while at least one connection is attached; the last
//!   detach starts a grace timer, any attach cancels it, expiry ends the
//!   terminal. `DELETE` ends it at once. A shell that exits keeps its ring
//!   and exit status until either of those. A socket whose peer goes silent
//!   or stops draining is dropped after the peer timeout, so a vanished page
//!   cannot hold a terminal (or its control) out of the grace period.
//! - `terminal.enabled: false` ends every terminal; a `config.yaml` that
//!   fails to parse does not (the last config that parsed stays in force).
//!   A terminal also ends with its project (see `Terminal::project_removed`).
//! - Ending a terminal signals the whole SESSION the shell leads (SIGHUP,
//!   then SIGKILL after a short grace): job-control shells put every job in
//!   its own process group, so the shell's group alone would miss them. The
//!   exited shell is left unreaped (`waitid(WNOWAIT)`) until that sweep is
//!   done, which keeps its pid — the session id — from being recycled into a
//!   stranger's session while we still signal by it.
//!
//! IDs are `t` + 16 lowercase hex digits from a CSPRNG. Terminals are never
//! persisted — a daemon restart ends every one — and their ids are never
//! reused, not even across that restart: a page still holding an id from
//! before it addresses nothing, so its DELETE / PATCH / socket can never
//! reach a new shell.

use std::collections::{HashMap, VecDeque};
use std::ffi::{CStr, CString, OsStr, OsString};
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::Context;
use ccteam_core::config::CcteamConfig;
use ccteam_core::HotConfig;
use chrono::{DateTime, Utc};
use portable_pty::{CommandBuilder, MasterPty, PtySize};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};
use utoipa::ToSchema;

/// One audit line (daemon log only). Every terminal event carries who, where,
/// which and the shell pid — never input or output bytes.
macro_rules! audit {
    ($term:expr, $event:literal, $msg:literal $(, $($field:tt)+)?) => {
        tracing::info!(
            target: "ccteam::terminal",
            event = $event,
            owner = %$term.owner,
            slug = %$term.project,
            tid = %$term.tid,
            pid = $term.pid,
            $($($field)+ ,)?
            $msg
        )
    };
}

/// WebSocket subprotocol of the terminal socket.
pub const SUBPROTOCOL: &str = "ccteam-term.v1";
/// Replay ring per terminal.
pub const DEFAULT_RING_BYTES: usize = 2 * 1024 * 1024;
/// How long a terminal outlives its last attached connection.
pub const DEFAULT_GRACE: Duration = Duration::from_secs(300);
/// Terminals one identity may hold in one project.
pub const MAX_PER_PROJECT: usize = 8;
/// Terminals one identity may hold across projects.
pub const MAX_PER_OWNER: usize = 16;
/// Terminals the daemon holds in total.
pub const MAX_GLOBAL: usize = 32;

/// SIGHUP → SIGKILL grace when ending a terminal.
const DEFAULT_KILL_GRACE: Duration = Duration::from_millis(500);
/// How long daemon shutdown waits for a create in flight before it ends the
/// terminals without it. A shell spawns in milliseconds; a create still
/// spawning after this is stuck, and must not hold the daemon's exit (the
/// late create still refuses and ends its own shell).
const DEFAULT_CREATE_WAIT: Duration = Duration::from_secs(5);
/// What shutdown allows, on top of the kill grace, for the last SIGKILLs to
/// land and their shells to be reaped.
const REAP_SLACK: Duration = Duration::from_secs(1);
/// Period of the background check for `terminal.enabled` turning off and for
/// projects leaving the catalog (it only runs while terminals exist).
const DEFAULT_SWEEP_INTERVAL: Duration = Duration::from_secs(2);
/// Ping cadence and peer timeout of a terminal socket. A half-open TCP
/// connection, or a peer that stopped draining (a laptop asleep mid-build),
/// would otherwise hold its place — and control — for the kernel's
/// retransmission timeout (~15 min) and keep the terminal out of its grace.
const DEFAULT_KEEPALIVE: Duration = Duration::from_secs(30);
const DEFAULT_PEER_TIMEOUT: Duration = Duration::from_secs(75);
/// After the shell exits, how long to let the reader drain the last bytes
/// before `exit` is announced (output-then-exit ordering for the client).
const EXIT_DRAIN: Duration = Duration::from_millis(250);
const DEFAULT_COLS: u16 = 80;
const DEFAULT_ROWS: u16 = 24;
const MAX_DIMENSION: u16 = 1000;
const READ_CHUNK: usize = 16 * 1024;
/// Queued input chunks before a controller's socket is back-pressured.
const INPUT_QUEUE: usize = 64;

/// Which program a terminal runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellSpec {
    /// Production: the daemon's `$SHELL` → the passwd login shell →
    /// `/bin/bash` → `/bin/sh` (first executable wins), resolved at spawn
    /// time and started as a LOGIN shell (`argv[0]` = `-<name>`), so it
    /// loads the user's own profile.
    UserLogin,
    /// A fixed program started as given. Tests inject `/bin/sh` so they never
    /// depend on the host's `$SHELL` or rc files.
    Program { program: PathBuf, args: Vec<String> },
}

impl ShellSpec {
    /// `(program, args, login)` to spawn.
    fn resolve(&self) -> (PathBuf, Vec<String>, bool) {
        match self {
            ShellSpec::UserLogin => (user_login_shell(), Vec::new(), true),
            ShellSpec::Program { program, args } => (program.clone(), args.clone(), false),
        }
    }
}

/// Construction-time knobs. [`Default`] is the production posture; tests
/// shorten the timers and the ring and inject the shell.
#[derive(Debug, Clone)]
pub struct TerminalOptions {
    pub shell: ShellSpec,
    pub ring_bytes: usize,
    pub grace: Duration,
    pub kill_grace: Duration,
    /// How long shutdown waits for a create in flight (see
    /// [`TerminalManager::shutdown`]).
    pub create_wait: Duration,
    pub sweep_interval: Duration,
    /// Server ping cadence on a terminal socket.
    pub keepalive: Duration,
    /// A socket whose peer has been silent this long, or that cannot hand a
    /// frame to the peer within this long, is dropped.
    pub peer_timeout: Duration,
}

impl Default for TerminalOptions {
    fn default() -> Self {
        Self {
            shell: ShellSpec::UserLogin,
            ring_bytes: DEFAULT_RING_BYTES,
            grace: DEFAULT_GRACE,
            kill_grace: DEFAULT_KILL_GRACE,
            create_wait: DEFAULT_CREATE_WAIT,
            sweep_interval: DEFAULT_SWEEP_INTERVAL,
            keepalive: DEFAULT_KEEPALIVE,
            peer_timeout: DEFAULT_PEER_TIMEOUT,
        }
    }
}

/// Why terminals are unavailable (`GET /api/v1/capabilities` → `terminal`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UnavailableReason {
    /// `terminal.enabled` is off (or `config.yaml` is unreadable).
    Disabled,
    /// The server runs without auth (loopback / `--no-auth`): every request
    /// is the admin, so there is no identity to own a shell.
    AuthRequired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TerminalStatus {
    Running,
    Exited,
}

/// Why a socket was closed by the server (`closed{reason}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CloseReason {
    /// `DELETE …/terminals/{tid}`.
    UserClosed,
    /// No connection for the grace period.
    GraceExpired,
    /// `terminal.enabled` turned off.
    Disabled,
    /// The identity's token was rotated or the tenant deleted. Only the
    /// SOCKETS close; the terminal lives on through its grace period.
    AuthRevoked,
    /// The daemon is stopping.
    DaemonShutdown,
    /// The project was removed from the catalog (or became remote).
    ProjectRemoved,
}

/// How the shell ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExitInfo {
    /// Exit status when the shell exited normally.
    pub code: Option<i32>,
    /// Signal name (`SIGHUP`, …) when a signal ended it.
    pub signal: Option<String>,
}

/// One terminal as the REST surface reports it.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct TerminalView {
    /// `t` + 16 lowercase hex digits; never reused, not even across daemon
    /// restarts.
    pub tid: String,
    /// Project slug the terminal runs in.
    pub project: String,
    /// The user's title; `null` = never renamed (the client derives one).
    pub title: Option<String>,
    pub status: TerminalStatus,
    /// Set once `status` is `exited` and the shell exited normally.
    pub exit_code: Option<i32>,
    /// Set once `status` is `exited` and a signal ended the shell.
    pub signal: Option<String>,
    pub created_at: DateTime<Utc>,
    /// Sockets attached right now.
    pub connected_clients: usize,
    /// Current PTY size (set by the controlling connection).
    pub cols: u16,
    pub rows: u16,
}

/// Server → client JSON control frame (text). Output is binary frames.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerFrame {
    /// First frame: the stream's end offset at attach (the replay that
    /// follows ends exactly at it).
    Hello { offset: u64 },
    /// The PTY size; sent on attach and whenever the controller resizes.
    Size { cols: u16, rows: u16 },
    /// Whether THIS connection controls input/size (`you`) and whether any
    /// connection does (`held`). Sent on attach and on every change.
    Control { you: bool, held: bool },
    /// Discard what you rendered: the bytes that follow start at `offset`.
    /// `truncated` = output before `offset` was dropped from the ring.
    Reset { truncated: bool, offset: u64 },
    /// The shell ended. The terminal (and its output) stays until DELETE or
    /// grace expiry.
    Exit {
        code: Option<i32>,
        signal: Option<String>,
    },
    /// The server closed this socket; the socket closes right after.
    Closed { reason: CloseReason },
}

/// Client → server JSON control frame (text). Input is binary frames.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientFrame {
    Resize { cols: u16, rows: u16 },
    Takeover,
}

/// `POST …/terminals` tuning (all optional).
#[derive(Debug, Clone, Default)]
pub struct CreateSpec {
    pub title: Option<String>,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
}

/// Why [`TerminalManager::create`] failed.
#[derive(Debug)]
pub enum TerminalError {
    Limit {
        scope: &'static str,
        limit: usize,
    },
    Spawn(anyhow::Error),
    /// The daemon is shutting down: no terminal opens any more.
    ShuttingDown,
}

/// Output position a connection resumes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resume {
    /// A page that has never shown this terminal: replay the whole ring and
    /// nudge full-screen programs to redraw.
    Fresh,
    /// The same page reconnecting after rendering everything before `since`.
    Since(u64),
}

/// What a new connection gets: its id, its event and output feeds, and the
/// opening frames + replay bytes to send before going live.
pub struct Attachment {
    pub conn: u64,
    pub events: mpsc::UnboundedReceiver<ServerFrame>,
    pub output: watch::Receiver<u64>,
    /// `hello`, `size`, `control`, then `reset` when the replay restarts.
    pub opening: Vec<ServerFrame>,
    pub replay: Vec<u8>,
    /// `exit`, when the shell had already ended (sent after the replay).
    pub exit: Option<ServerFrame>,
    /// Stream offset right after `replay`.
    pub offset: u64,
}

/// Ring of the most recent output, addressed by cumulative byte offset.
struct Ring {
    buf: VecDeque<u8>,
    cap: usize,
    /// Offset of `buf[0]`; > 0 once anything was dropped.
    start: u64,
}

impl Ring {
    fn new(cap: usize) -> Self {
        Self {
            buf: VecDeque::new(),
            cap: cap.max(1),
            start: 0,
        }
    }

    fn end(&self) -> u64 {
        self.start + self.buf.len() as u64
    }

    fn push(&mut self, data: &[u8]) {
        if data.len() >= self.cap {
            let keep = &data[data.len() - self.cap..];
            self.start = self.end() + (data.len() - self.cap) as u64;
            self.buf.clear();
            self.buf.extend(keep);
            return;
        }
        let overflow = (self.buf.len() + data.len()).saturating_sub(self.cap);
        if overflow > 0 {
            self.buf.drain(..overflow);
            self.start += overflow as u64;
        }
        self.buf.extend(data);
    }

    /// Up to `max` bytes from `pos`, clamped into the ring. Returns where the
    /// bytes actually start (> `pos` when `pos` fell off the ring).
    fn read(&self, pos: u64, max: usize) -> (u64, Vec<u8>) {
        let from = pos.clamp(self.start, self.end());
        let skip = (from - self.start) as usize;
        let len = (self.buf.len() - skip).min(max);
        let (a, b) = self.buf.as_slices();
        let mut out = Vec::with_capacity(len);
        if skip < a.len() {
            let take = (a.len() - skip).min(len);
            out.extend_from_slice(&a[skip..skip + take]);
            out.extend_from_slice(&b[..len - take]);
        } else {
            let at = skip - a.len();
            out.extend_from_slice(&b[at..at + len]);
        }
        (from, out)
    }
}

struct State {
    ring: Ring,
    title: Option<String>,
    exit: Option<ExitInfo>,
    cols: u16,
    rows: u16,
    conns: HashMap<u64, mpsc::UnboundedSender<ServerFrame>>,
    controller: Option<u64>,
    next_conn: u64,
    /// Bumped on every attach/detach; a grace timer only fires if the value
    /// it captured is still current (= nobody came back meanwhile).
    grace_gen: u64,
    closed: Option<CloseReason>,
}

impl State {
    fn control_frame(&self, conn: u64) -> ServerFrame {
        ServerFrame::Control {
            you: self.controller == Some(conn),
            held: self.controller.is_some(),
        }
    }

    fn broadcast_control(&self) {
        for (id, tx) in &self.conns {
            let _ = tx.send(self.control_frame(*id));
        }
    }

    fn broadcast(&self, frame: &ServerFrame) {
        for tx in self.conns.values() {
            let _ = tx.send(frame.clone());
        }
    }
}

/// One live terminal.
pub struct Terminal {
    pub tid: String,
    pub project: String,
    /// `Identity::owner_tag()` of the creator; the only identity that may see
    /// or touch it.
    pub owner: String,
    pub created_at: DateTime<Utc>,
    /// Creation order within this daemon process (lists are oldest first).
    seq: u64,
    /// The shell's pid — also its process group and session id.
    pub pid: u32,
    /// The project root the shell started in (canonical).
    root: PathBuf,
    /// Whether the project was in the catalog at creation: only then does a
    /// later absence from the catalog mean the project was removed.
    registered: bool,
    /// Consecutive sweeps that found an uncatalogued project's `state.json`
    /// absent (see `project_removed`).
    missing_sweeps: AtomicU8,
    state: Mutex<State>,
    output: watch::Sender<u64>,
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    input: Mutex<Option<mpsc::Sender<Vec<u8>>>>,
    /// Lets the waiter thread reap the shell once the session is swept.
    reap: Mutex<Option<std::sync::mpsc::Sender<()>>>,
    /// Write end of the reader thread's wake pipe; dropping it stops the
    /// reader even if a process that left the session still holds the PTY.
    wake: Mutex<Option<OwnedFd>>,
}

impl Terminal {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn view(&self) -> TerminalView {
        let st = self.lock();
        TerminalView {
            tid: self.tid.clone(),
            project: self.project.clone(),
            title: st.title.clone(),
            status: if st.exit.is_some() {
                TerminalStatus::Exited
            } else {
                TerminalStatus::Running
            },
            exit_code: st.exit.as_ref().and_then(|e| e.code),
            signal: st.exit.as_ref().and_then(|e| e.signal.clone()),
            created_at: self.created_at,
            connected_clients: st.conns.len(),
            cols: st.cols,
            rows: st.rows,
        }
    }

    pub fn set_title(&self, title: Option<String>) {
        self.lock().title = title;
    }

    fn push_output(&self, bytes: &[u8]) {
        let end = {
            let mut st = self.lock();
            st.ring.push(bytes);
            st.ring.end()
        };
        self.output.send_replace(end);
    }

    /// The stream offset just past the newest output.
    pub fn output_end(&self) -> u64 {
        self.lock().ring.end()
    }

    /// Up to `max` bytes of output from `pos`; see [`Ring::read`].
    pub fn read_output(&self, pos: u64, max: usize) -> (u64, Vec<u8>) {
        self.lock().ring.read(pos, max)
    }

    fn mark_exited(&self, exit: ExitInfo) {
        let mut st = self.lock();
        if st.exit.is_some() {
            return;
        }
        audit!(self, "exit", "terminal shell exited", code = ?exit.code, signal = ?exit.signal);
        st.broadcast(&ServerFrame::Exit {
            code: exit.code,
            signal: exit.signal.clone(),
        });
        st.exit = Some(exit);
    }

    /// Input from `conn`: forwarded when it controls the terminal, or when
    /// nobody does (the first page to type takes control). `None` = dropped.
    pub fn input_sender(&self, conn: u64) -> Option<mpsc::Sender<Vec<u8>>> {
        let mut st = self.lock();
        if st.closed.is_some() || st.exit.is_some() || !st.conns.contains_key(&conn) {
            return None;
        }
        match st.controller {
            Some(c) if c == conn => {}
            Some(_) => return None,
            None => {
                st.controller = Some(conn);
                st.broadcast_control();
                self.audit_control("claim", conn);
            }
        }
        drop(st);
        self.input.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Explicit takeover: `conn` becomes the controller.
    pub fn takeover(&self, conn: u64) {
        let mut st = self.lock();
        if st.closed.is_some() || !st.conns.contains_key(&conn) || st.controller == Some(conn) {
            return;
        }
        st.controller = Some(conn);
        st.broadcast_control();
        self.audit_control("takeover", conn);
    }

    fn audit_control(&self, how: &'static str, conn: u64) {
        audit!(self, "takeover", "terminal control changed", how, conn);
    }

    /// Resize from `conn`; ignored unless it is the controller. Returns
    /// whether it applied.
    pub fn resize(&self, conn: u64, cols: u16, rows: u16) -> bool {
        if cols == 0 || rows == 0 {
            return false;
        }
        let (cols, rows) = (cols.min(MAX_DIMENSION), rows.min(MAX_DIMENSION));
        let mut st = self.lock();
        if st.closed.is_some() || st.controller != Some(conn) {
            return false;
        }
        if (st.cols, st.rows) != (cols, rows) {
            if let Some(master) = self
                .master
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
            {
                if let Err(err) = master.resize(pty_size(cols, rows)) {
                    tracing::debug!(tid = %self.tid, %err, "terminal resize failed");
                    return false;
                }
            }
            st.cols = cols;
            st.rows = rows;
        }
        st.broadcast(&ServerFrame::Size { cols, rows });
        true
    }

    /// Ask the foreground program to redraw (a fresh page just attached).
    fn nudge_redraw(&self) {
        let fg = self
            .master
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|m| m.process_group_leader());
        if let Some(pgid) = fg {
            // SAFETY: plain signal delivery to a process group we own (the
            // terminal's foreground job); errors (ESRCH) are irrelevant.
            unsafe { libc::killpg(pgid, libc::SIGWINCH) };
        }
    }

    /// Mark the terminal ended and close every socket with `reason`. The
    /// returned [`Kill`] signals the session ([`Kill::hangup`], then
    /// [`Kill::finish`]). `still` is re-checked under the same lock an attach
    /// takes, so a condition such as "nobody is attached" cannot go stale in
    /// between. `None` = already ended, or `still` no longer holds.
    fn end_if(&self, reason: CloseReason, still: impl FnOnce(&State) -> bool) -> Option<Kill> {
        {
            let mut st = self.lock();
            if st.closed.is_some() || !still(&st) {
                return None;
            }
            st.closed = Some(reason);
            st.broadcast(&ServerFrame::Closed { reason });
            st.conns.clear();
            st.controller = None;
            st.grace_gen += 1;
        }
        self.input.lock().unwrap_or_else(|e| e.into_inner()).take();
        let master = self.master.lock().unwrap_or_else(|e| e.into_inner()).take();
        let fg = master.as_ref().and_then(|m| m.process_group_leader());
        let sid = self.pid as libc::pid_t;
        audit!(self, "kill", "terminal ended", reason = ?reason);
        Some(Kill {
            sid,
            fg,
            master,
            reap: self.reap.lock().unwrap_or_else(|e| e.into_inner()).take(),
            wake: self.wake.lock().unwrap_or_else(|e| e.into_inner()).take(),
        })
    }

    /// Whether this terminal's project is gone. Called from the periodic
    /// sweep, off the async runtime (it may touch the filesystem).
    ///
    /// - A catalog project is removed when its entry disappears or turns
    ///   remote — and only then: its files may be briefly unreadable (an
    ///   NFS hiccup, `ProjectState::save` renaming `state.json` aside, a
    ///   `git clean -fdX` of the gitignored `.ccteam/`) without the project
    ///   going anywhere.
    /// - A project that was never in the catalog has only its
    ///   `.ccteam/state.json` to say it exists, so it is removed once that
    ///   file is definitely absent (`NotFound`, not any error) on
    ///   [`REMOVED_AFTER_MISSES`] consecutive sweeps.
    fn project_removed(&self, catalog: &CcteamConfig) -> bool {
        match catalog.projects.iter().find(|p| p.slug == self.project) {
            Some(entry) => entry.host != ccteam_core::LOCAL_HOST,
            None if self.registered => true,
            None => {
                let probe =
                    std::fs::metadata(ccteam_core::CcteamPaths::project_state_in(&self.root))
                        .map(drop);
                let streak =
                    next_missing_streak(self.missing_sweeps.load(Ordering::SeqCst), &probe);
                self.missing_sweeps.store(streak, Ordering::SeqCst);
                streak >= REMOVED_AFTER_MISSES
            }
        }
    }
}

/// Consecutive sweeps that must find an uncatalogued project's `state.json`
/// definitely absent before its terminals end.
const REMOVED_AFTER_MISSES: u8 = 2;

/// The next "definitely absent" streak given this sweep's probe: only
/// `NotFound` counts; the file being there, or any other error (EIO,
/// ESTALE, EACCES — the answer is unknown), starts over.
fn next_missing_streak(streak: u8, probe: &std::io::Result<()>) -> u8 {
    match probe {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => streak.saturating_add(1),
        _ => 0,
    }
}

/// The second half of ending a terminal: SIGKILL whatever survived the
/// SIGHUP, close the master, then let the waiter reap the shell.
struct Kill {
    sid: libc::pid_t,
    fg: Option<libc::pid_t>,
    master: Option<Box<dyn MasterPty + Send>>,
    reap: Option<std::sync::mpsc::Sender<()>>,
    wake: Option<OwnedFd>,
}

impl Kill {
    /// SIGHUP the session: shells and well-behaved programs exit cleanly.
    fn hangup(&self) {
        signal_session(self.sid, self.fg, libc::SIGHUP);
    }

    /// SIGKILL whatever survived the hangup, close the PTY, let the waiter
    /// reap the shell.
    fn finish(self) {
        signal_session(self.sid, self.fg, libc::SIGKILL);
        drop(self.master);
        // Stop the reader: a process that left the session (`setsid`) may
        // keep the PTY open forever, so EOF cannot be what ends the thread.
        drop(self.wake);
        if let Some(reap) = self.reap {
            let _ = reap.send(());
        }
    }
}

/// Owns every terminal of this daemon.
pub struct TerminalManager {
    opts: TerminalOptions,
    /// `config.yaml`: `terminal.enabled` and the project catalog.
    config: HotConfig<CcteamConfig>,
    /// Creation counter behind [`Terminal::seq`].
    next_seq: AtomicU64,
    /// The last `config.yaml` that parsed. A read/parse error (a typo while
    /// hand-editing an unrelated key) must not end every user's shell: the
    /// manager keeps acting on this until the file parses again, and only an
    /// explicit `terminal.enabled: false` turns terminals off.
    last_good: Mutex<Option<Arc<CcteamConfig>>>,
    /// Whether the last read failed (warn once per broken spell, not per
    /// sweep).
    config_broken: AtomicBool,
    terminals: Mutex<HashMap<String, Arc<Terminal>>>,
    /// Serializes creation so the caps hold exactly under concurrency. A
    /// create holds it from its checks through spawning to registering, which
    /// is what lets [`Self::shutdown`] wait one out.
    create_lock: tokio::sync::Mutex<()>,
    /// Set when [`Self::shutdown`] starts; from then on every create refuses.
    closing: AtomicBool,
    /// Shells this manager started that are not reaped yet — terminals and
    /// shells that never became one alike (see [`ShellCount`]).
    shells: Arc<watch::Sender<usize>>,
    sweeper_running: AtomicBool,
    /// Test seam: runs on the spawn worker right after a shell started, with
    /// its pid, so a test can hold a create between spawning and registering.
    #[cfg(test)]
    after_spawn: Mutex<Option<SpawnHook>>,
}

/// See `TerminalManager::after_spawn`.
#[cfg(test)]
type SpawnHook = Arc<dyn Fn(u32) + Send + Sync>;

impl TerminalManager {
    /// `ccteam_root` locates `config.yaml`.
    pub fn new(ccteam_root: &Path, opts: TerminalOptions) -> Self {
        let root = ccteam_root.to_path_buf();
        Self {
            opts,
            config: HotConfig::new(ccteam_core::config::config_path(&root), move || {
                ccteam_core::config::load(&root)
            }),
            next_seq: AtomicU64::new(0),
            last_good: Mutex::new(None),
            config_broken: AtomicBool::new(false),
            terminals: Mutex::new(HashMap::new()),
            create_lock: tokio::sync::Mutex::new(()),
            closing: AtomicBool::new(false),
            shells: Arc::new(watch::channel(0).0),
            sweeper_running: AtomicBool::new(false),
            #[cfg(test)]
            after_spawn: Mutex::new(None),
        }
    }

    fn map(&self) -> MutexGuard<'_, HashMap<String, Arc<Terminal>>> {
        self.terminals.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn all(&self) -> Vec<Arc<Terminal>> {
        self.map().values().cloned().collect()
    }

    /// The knobs this manager runs with.
    pub fn options(&self) -> &TerminalOptions {
        &self.opts
    }

    /// The current `config.yaml`, or the last one that parsed when it cannot
    /// be read now (see `last_good`). `None` only if it never parsed — then
    /// terminals stay off (fail closed; none can exist yet).
    pub fn catalog(&self) -> Option<Arc<CcteamConfig>> {
        let mut last = self.last_good.lock().unwrap_or_else(|e| e.into_inner());
        match self.config.get() {
            Ok(cfg) => {
                if self.config_broken.swap(false, Ordering::SeqCst) {
                    tracing::info!("config.yaml parses again; project terminals follow it");
                }
                *last = Some(Arc::clone(&cfg));
                Some(cfg)
            }
            Err(err) => {
                if !self.config_broken.swap(true, Ordering::SeqCst) {
                    tracing::warn!(
                        err = %format!("{err:#}"),
                        keeping_last_good = last.is_some(),
                        "config.yaml unreadable; project terminals keep the last config that parsed"
                    );
                }
                last.clone()
            }
        }
    }

    /// Whether terminals may be used right now. Pure: no side effects.
    pub fn availability(&self, auth_enabled: bool) -> Result<(), UnavailableReason> {
        if !auth_enabled {
            return Err(UnavailableReason::AuthRequired);
        }
        match self.catalog() {
            Some(cfg) if cfg.terminal.enabled => Ok(()),
            _ => Err(UnavailableReason::Disabled),
        }
    }

    /// [`Self::availability`] for a terminal endpoint: when the feature is
    /// off, also end whatever is still open (the access-time half of "turning
    /// it off ends every terminal"; the sweeper is the other half).
    pub fn ensure_available(&self, auth_enabled: bool) -> Result<(), UnavailableReason> {
        self.availability(auth_enabled).inspect_err(|_| {
            self.close_all(CloseReason::Disabled);
        })
    }

    /// `owner`'s terminal `tid` in `project`; `None` for anyone else's (never
    /// reveal that another identity's terminal exists).
    pub fn get(&self, owner: &str, project: &str, tid: &str) -> Option<Arc<Terminal>> {
        self.map()
            .get(tid)
            .filter(|t| t.owner == owner && t.project == project)
            .cloned()
    }

    /// `owner`'s terminals (optionally in one project), oldest first.
    pub fn list(&self, owner: &str, project: Option<&str>) -> Vec<TerminalView> {
        let mut mine: Vec<Arc<Terminal>> = self
            .all()
            .into_iter()
            .filter(|t| t.owner == owner && project.is_none_or(|p| t.project == p))
            .collect();
        mine.sort_by_key(|t| t.seq);
        mine.iter().map(|t| t.view()).collect()
    }

    fn check_caps(&self, owner: &str, project: &str) -> Result<(), TerminalError> {
        let map = self.map();
        let mine = map.values().filter(|t| t.owner == owner);
        let in_project = mine.clone().filter(|t| t.project == project).count();
        let limit = |scope, limit| Err(TerminalError::Limit { scope, limit });
        if in_project >= MAX_PER_PROJECT {
            return limit("project", MAX_PER_PROJECT);
        }
        if mine.count() >= MAX_PER_OWNER {
            return limit("owner", MAX_PER_OWNER);
        }
        if map.len() >= MAX_GLOBAL {
            return limit("global", MAX_GLOBAL);
        }
        Ok(())
    }

    /// Open a terminal for `owner` in `project`, rooted at `cwd` (already
    /// resolved + canonicalized by the caller). `registered` = the project
    /// is a catalog entry.
    pub async fn create(
        self: &Arc<Self>,
        owner: &str,
        project: &str,
        cwd: PathBuf,
        registered: bool,
        spec: CreateSpec,
    ) -> Result<TerminalView, TerminalError> {
        let _serial = self.create_lock.lock().await;
        if self.closing.load(Ordering::SeqCst) {
            return Err(TerminalError::ShuttingDown);
        }
        self.check_caps(owner, project)?;
        let cols = spec.cols.unwrap_or(DEFAULT_COLS).clamp(1, MAX_DIMENSION);
        let rows = spec.rows.unwrap_or(DEFAULT_ROWS).clamp(1, MAX_DIMENSION);
        let shell = self.opts.shell.clone();
        let cwd_for_record = cwd.clone();
        let kill_grace = self.opts.kill_grace;
        // Counted before it exists, so a shutdown that starts while this
        // spawns (even after this create's future is gone) waits for it.
        let count = ShellCount::new(&self.shells);
        #[cfg(test)]
        let after_spawn = self.after_spawn.lock().unwrap().clone();
        let spawned = tokio::task::spawn_blocking(move || {
            // Guarded from the moment it exists: should this create be
            // abandoned from here on — its future dropped mid-spawn because
            // the client went away, or refused below — the shell is ended.
            let shell = spawn_shell(&shell, &cwd, cols, rows)?;
            let spawned = Unregistered::new(shell, count, kill_grace);
            #[cfg(test)]
            if let Some(hook) = after_spawn {
                hook(spawned.pid());
            }
            Ok(spawned)
        })
        .await
        .map_err(|err| TerminalError::Spawn(anyhow::anyhow!("spawn worker: {err}")))?
        .map_err(TerminalError::Spawn)?;
        // Registered under the map lock shutdown drains under, after
        // checking `closing` there: a shutdown that started while this shell
        // spawned — waiting on create_lock for this create, or done waiting
        // (`create_wait`) — either drains this terminal or makes this create
        // refuse. Returning drops `spawned`, which ends the shell.
        let terminal = {
            let mut map = self.map();
            if self.closing.load(Ordering::SeqCst) {
                return Err(TerminalError::ShuttingDown);
            }
            let tid = loop {
                let tid = mint_tid();
                if !map.contains_key(&tid) {
                    break tid;
                }
            };
            let placement = Placement {
                tid,
                seq: self.next_seq.fetch_add(1, Ordering::SeqCst),
                project: project.to_string(),
                owner: owner.to_string(),
                root: cwd_for_record,
                registered,
            };
            let terminal = start_terminal(
                placement,
                spec.title,
                (cols, rows),
                self.opts.ring_bytes,
                spawned.register(),
            );
            map.insert(terminal.tid.clone(), Arc::clone(&terminal));
            terminal
        };
        audit!(terminal, "create", "terminal created");
        // Nobody is attached yet: the grace clock runs from birth, so a
        // terminal whose page never connects does not live forever.
        let gen = terminal.lock().grace_gen;
        self.schedule_grace(&terminal, gen);
        self.ensure_sweeper();
        Ok(terminal.view())
    }

    /// Attach a connection; `Err` carries why the terminal already ended.
    pub fn attach(
        &self,
        terminal: &Arc<Terminal>,
        resume: Resume,
    ) -> Result<Attachment, CloseReason> {
        let (events_tx, events) = mpsc::unbounded_channel();
        let mut st = terminal.lock();
        if let Some(reason) = st.closed {
            return Err(reason);
        }
        st.next_conn += 1;
        let conn = st.next_conn;
        // A lone page is in control from the start (so its first resize
        // lands); with others attached, control is claimed by typing or
        // taken explicitly.
        if st.conns.is_empty() && st.controller.is_none() {
            st.controller = Some(conn);
        }
        st.conns.insert(conn, events_tx);
        st.grace_gen += 1;
        let end = st.ring.end();
        let mut opening = vec![
            ServerFrame::Hello { offset: end },
            ServerFrame::Size {
                cols: st.cols,
                rows: st.rows,
            },
            ServerFrame::Control {
                you: st.controller == Some(conn),
                held: st.controller.is_some(),
            },
        ];
        // Replay: just the gap for a reconnecting page whose position is
        // still in the ring; otherwise start over from the ring's start.
        let from = match resume {
            Resume::Since(since) if since >= st.ring.start && since <= end => since,
            _ => {
                opening.push(ServerFrame::Reset {
                    truncated: st.ring.start > 0,
                    offset: st.ring.start,
                });
                st.ring.start
            }
        };
        let (_, replay) = st.ring.read(from, usize::MAX);
        let exit = st.exit.as_ref().map(|e| ServerFrame::Exit {
            code: e.code,
            signal: e.signal.clone(),
        });
        let output = terminal.output.subscribe();
        let clients = st.conns.len();
        drop(st);
        audit!(
            terminal,
            "attach",
            "terminal attached",
            conn,
            clients,
            fresh = matches!(resume, Resume::Fresh)
        );
        if resume == Resume::Fresh {
            terminal.nudge_redraw();
        }
        Ok(Attachment {
            conn,
            events,
            output,
            opening,
            replay,
            exit,
            offset: end,
        })
    }

    /// A connection went away. The last one out starts the grace clock.
    pub fn detach(self: &Arc<Self>, terminal: &Arc<Terminal>, conn: u64) {
        let mut st = terminal.lock();
        if st.conns.remove(&conn).is_none() {
            return;
        }
        if st.controller == Some(conn) {
            st.controller = None;
            st.broadcast_control();
        }
        let clients = st.conns.len();
        let gen = (clients == 0).then(|| {
            st.grace_gen += 1;
            st.grace_gen
        });
        drop(st);
        audit!(terminal, "detach", "terminal detached", conn, clients);
        if let Some(gen) = gen {
            self.schedule_grace(terminal, gen);
        }
    }

    fn schedule_grace(self: &Arc<Self>, terminal: &Arc<Terminal>, gen: u64) {
        let manager = Arc::downgrade(self);
        let weak = Arc::downgrade(terminal);
        let grace = self.opts.grace;
        tokio::spawn(async move {
            tokio::time::sleep(grace).await;
            let (Some(manager), Some(terminal)) = (manager.upgrade(), weak.upgrade()) else {
                return;
            };
            // Re-checked under the terminal lock inside `close_if`: a page that
            // attaches right now must not be handed `grace_expired`.
            manager.close_if(&terminal, CloseReason::GraceExpired, |st| {
                st.conns.is_empty() && st.grace_gen == gen
            });
        });
    }

    /// End `terminal` now (`reason` goes to every attached socket).
    pub fn close(&self, terminal: &Arc<Terminal>, reason: CloseReason) {
        self.close_if(terminal, reason, |_| true);
    }

    /// End `terminal` if `still` holds under its lock (see [`Terminal::end_if`]).
    fn close_if(
        &self,
        terminal: &Arc<Terminal>,
        reason: CloseReason,
        still: impl FnOnce(&State) -> bool,
    ) {
        // Decided and unlisted under the map lock (the only nesting order:
        // map, then terminal): a page that sees `closed` never finds the
        // terminal still listed, and a lookup never finds an ended one.
        let kill = {
            let mut map = self.map();
            let Some(kill) = terminal.end_if(reason, still) else {
                return;
            };
            if map
                .get(&terminal.tid)
                .is_some_and(|t| Arc::ptr_eq(t, terminal))
            {
                map.remove(&terminal.tid);
            }
            kill
        };
        kill.hangup();
        let grace = self.opts.kill_grace;
        std::thread::spawn(move || {
            std::thread::sleep(grace);
            kill.finish();
        });
    }

    fn close_where(&self, reason: CloseReason, pred: impl Fn(&Terminal) -> bool) {
        for terminal in self.all().into_iter().filter(|t| pred(t)) {
            self.close(&terminal, reason);
        }
    }

    /// End every terminal (`terminal.enabled` turned off).
    pub fn close_all(&self, reason: CloseReason) {
        self.close_where(reason, |_| true);
    }

    /// End every terminal of `project` now — the REST deregistration calls
    /// this so removal is immediate. Removals that never pass through this
    /// process (a hand-edited catalog, a purged directory) are caught by the
    /// periodic sweep under the rule in `Terminal::project_removed`.
    pub fn close_project(&self, project: &str) {
        self.close_where(CloseReason::ProjectRemoved, |t| t.project == project);
    }

    /// Close every socket of `owner` (token rotated / tenant deleted). The
    /// terminals themselves run on into their grace period: a page that
    /// re-authenticates as the same identity can reattach.
    pub fn revoke_owner(self: &Arc<Self>, owner: &str) {
        for terminal in self.all().into_iter().filter(|t| t.owner == owner) {
            let gen = {
                let mut st = terminal.lock();
                if st.conns.is_empty() {
                    continue;
                }
                st.broadcast(&ServerFrame::Closed {
                    reason: CloseReason::AuthRevoked,
                });
                st.conns.clear();
                st.controller = None;
                st.grace_gen += 1;
                st.grace_gen
            };
            audit!(
                terminal,
                "detach",
                "terminal sockets closed",
                reason = "auth_revoked"
            );
            self.schedule_grace(&terminal, gen);
        }
    }

    /// Daemon shutdown: refuse new terminals, wait out a create in flight,
    /// end every terminal, and return once every shell this manager started
    /// is killed and reaped — the daemon exits right after, and a shell that
    /// ignores SIGHUP must not outlive it.
    pub async fn shutdown(&self) {
        // `closing` first: every create that has not registered yet refuses
        // from here on (its last check is under the map lock the drain takes).
        // Waiting out the create in flight lets it finish refusing first; one
        // stuck spawning (`create_wait`) is left to refuse on its own.
        self.closing.store(true, Ordering::SeqCst);
        let _serial = tokio::time::timeout(self.opts.create_wait, self.create_lock.lock())
            .await
            .inspect_err(|_| {
                tracing::warn!(
                    target: "ccteam::terminal",
                    wait = ?self.opts.create_wait,
                    "a terminal create is still spawning; shutting terminals down without it"
                );
            });
        let terminals: Vec<Arc<Terminal>> = self.map().drain().map(|(_, t)| t).collect();
        let kills: Vec<Kill> = terminals
            .iter()
            .filter_map(|t| t.end_if(CloseReason::DaemonShutdown, |_| true))
            .collect();
        if !kills.is_empty() {
            for kill in &kills {
                kill.hangup();
            }
            tokio::time::sleep(self.opts.kill_grace).await;
            for kill in kills {
                kill.finish();
            }
        }
        // Every shell is now on its way out — these terminals' just got
        // SIGKILL, one that never became a terminal gets it from its own
        // guard within a kill grace — so this wait is bounded by that grace.
        let mut shells = self.shells.subscribe();
        let reaped = tokio::time::timeout(
            self.opts.kill_grace + REAP_SLACK,
            shells.wait_for(|left| *left == 0),
        )
        .await
        .is_ok_and(|done| done.is_ok());
        if !reaped {
            tracing::warn!(
                target: "ccteam::terminal",
                left = *shells.borrow(),
                "terminal shells not reaped by the end of shutdown"
            );
        }
    }

    /// The periodic half of hot config: `terminal.enabled` turned off, or a
    /// terminal's project was removed outside this process (a hand-edited
    /// catalog never reaches it otherwise). Blocking: runs on the blocking pool.
    fn sweep(&self) {
        let Some(cfg) = self.catalog().filter(|c| c.terminal.enabled) else {
            self.close_all(CloseReason::Disabled);
            return;
        };
        self.close_where(CloseReason::ProjectRemoved, |t| t.project_removed(&cfg));
    }

    fn ensure_sweeper(self: &Arc<Self>) {
        if self.sweeper_running.swap(true, Ordering::SeqCst) {
            return;
        }
        let manager = Arc::downgrade(self);
        let every = self.opts.sweep_interval;
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(every).await;
                let Some(m) = manager.upgrade() else { return };
                // The sweep stats files (config, project state): on the
                // blocking pool, so a hung mount cannot stall a runtime
                // worker. Awaited, so at most one sweep is ever in flight.
                let sweeping = Arc::clone(&m);
                if let Err(err) = tokio::task::spawn_blocking(move || sweeping.sweep()).await {
                    tracing::error!(%err, "terminal sweep failed");
                }
                if m.map().is_empty() {
                    m.sweeper_running.store(false, Ordering::SeqCst);
                    // A create may have slipped in between; whoever wins the
                    // swap keeps sweeping.
                    if m.map().is_empty() || m.sweeper_running.swap(true, Ordering::SeqCst) {
                        return;
                    }
                }
            }
        });
    }
}

/// A fresh terminal id: `t` + 16 lowercase hex digits from the thread-local
/// CSPRNG. Random rather than counted: terminals are not persisted, so a
/// counter would restart with the daemon and hand a stale page's id to a new
/// shell.
fn mint_tid() -> String {
    use rand::Rng;
    format!("t{:016x}", rand::thread_rng().gen::<u64>())
}

fn pty_size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    }
}

struct Spawned {
    master: Box<dyn MasterPty + Send>,
    reader: PtyReader,
    /// Write end of the reader's wake pipe.
    wake: OwnedFd,
    writer: Box<dyn Write + Send>,
    pid: u32,
}

/// A spawned shell that is not (yet) a registered terminal. Dropped as such
/// — its create was refused after the spawn, or the create's future was
/// dropped mid-spawn because the HTTP client went away — it ends the shell's
/// whole session the way ending a terminal does (SIGHUP, then SIGKILL after
/// the kill grace) and reaps it. Closing the PTY alone would leave a shell
/// that ignores SIGHUP, and every job it started, running with nobody left to
/// end them.
struct Unregistered {
    shell: Option<(Spawned, ShellCount)>,
    kill_grace: Duration,
}

impl Unregistered {
    fn new(spawned: Spawned, count: ShellCount, kill_grace: Duration) -> Self {
        Self {
            shell: Some((spawned, count)),
            kill_grace,
        }
    }

    #[cfg(test)]
    fn pid(&self) -> u32 {
        self.shell.as_ref().map_or(0, |(s, _)| s.pid)
    }

    /// Hand the shell (and its count) over to become a terminal.
    fn register(mut self) -> (Spawned, ShellCount) {
        self.shell
            .take()
            .expect("an unregistered shell is registered once")
    }
}

impl Drop for Unregistered {
    fn drop(&mut self) {
        let Some((
            Spawned {
                master,
                reader,
                wake,
                writer,
                pid,
            },
            count,
        )) = self.shell.take()
        else {
            return;
        };
        let sid = pid as libc::pid_t;
        let fg = master.process_group_leader();
        tracing::info!(
            target: "ccteam::terminal",
            event = "kill",
            pid,
            "ending a shell that never became a terminal"
        );
        signal_session(sid, fg, libc::SIGHUP);
        let grace = self.kill_grace;
        spawn_named(format!("pty-k-{pid}"), move || {
            std::thread::sleep(grace);
            signal_session(sid, fg, libc::SIGKILL);
            drop((master, writer, reader, wake));
            // No waiter thread was ever started for this shell: reap it here,
            // only now that its session has been swept (see module doc).
            // SAFETY: reaps our own child; the status is not needed.
            unsafe { libc::waitpid(sid, std::ptr::null_mut(), 0) };
            drop(count);
        });
    }
}

/// One shell in [`TerminalManager::shells`]: taken just before a shell is
/// spawned, given back once it is reaped (or when it never started).
struct ShellCount(Arc<watch::Sender<usize>>);

impl ShellCount {
    fn new(shells: &Arc<watch::Sender<usize>>) -> Self {
        shells.send_modify(|n| *n += 1);
        Self(Arc::clone(shells))
    }
}

impl Drop for ShellCount {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n -= 1);
    }
}

fn spawn_shell(shell: &ShellSpec, cwd: &Path, cols: u16, rows: u16) -> anyhow::Result<Spawned> {
    let pair = portable_pty::native_pty_system()
        .openpty(pty_size(cols, rows))
        .context("open a pty")?;
    // Everything taken from the master comes before the child exists, so a
    // failure here leaves nothing running.
    let (reader, wake) = PtyReader::new(&*pair.master).context("pty reader")?;
    let writer = pair.master.take_writer().context("take pty writer")?;
    let (program, args, login) = shell.resolve();
    let mut cmd = if login {
        // portable-pty's "default program" is `$SHELL` from the builder env,
        // exec'd with `argv[0]` = `-<name>`: the login-shell convention every
        // shell understands (unlike a `-l` flag).
        CommandBuilder::new_default_prog()
    } else {
        let mut cmd = CommandBuilder::new(&program);
        cmd.args(&args);
        cmd
    };
    cmd.env_clear();
    for (key, value) in shell_env(&program) {
        cmd.env(key, value);
    }
    cmd.cwd(cwd);
    let mut child = pair
        .slave
        .spawn_command(cmd)
        .with_context(|| format!("spawn {}", program.display()))?;
    // Our copy of the slave must close, or the reader never sees the hangup
    // when the session ends.
    drop(pair.slave);
    let Some(pid) = child.process_id() else {
        let _ = child.kill();
        let _ = child.wait();
        anyhow::bail!("spawned shell has no pid");
    };
    // The child handle is not needed: the waiter thread waits on the pid
    // itself (it must not reap early, see module doc).
    drop(child);
    Ok(Spawned {
        master: pair.master,
        reader,
        wake,
        writer,
        pid,
    })
}

/// The PTY master's output, read on the terminal's reader thread.
///
/// Ending a terminal must end this thread, but EOF cannot be relied on: a
/// process that left the session (`setsid cmd &`) may hold the PTY open
/// indefinitely. So the reader also watches a wake pipe whose write end the
/// terminal drops when it ends. On Linux both are `poll`ed. macOS `poll`
/// does not support tty devices, so there the read stays blocking and the
/// thread lives until the last holder of the PTY closes it (bounded by the
/// terminal caps).
struct PtyReader {
    pty: OwnedFd,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    wake: OwnedFd,
}

impl PtyReader {
    /// A reader on a private (close-on-exec) duplicate of the master fd,
    /// plus the write end of its wake pipe.
    fn new(master: &dyn MasterPty) -> std::io::Result<(Self, OwnedFd)> {
        let fd = master
            .as_raw_fd()
            .ok_or_else(|| std::io::Error::other("pty master has no fd"))?;
        // SAFETY: duplicates a live fd; the copy is owned by the OwnedFd.
        let dup = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
        if dup < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: `dup` is a fresh fd nobody else owns.
        let pty = unsafe { OwnedFd::from_raw_fd(dup) };
        let (wake, wake_tx) = wake_pipe()?;
        Ok((Self { pty, wake }, wake_tx))
    }

    /// The next chunk of output; `None` at EOF / hangup, or once woken.
    fn read(&self, buf: &mut [u8]) -> Option<usize> {
        loop {
            if !self.wait_readable() {
                return None;
            }
            // SAFETY: `buf` is valid for `buf.len()` bytes.
            let n = unsafe { libc::read(self.pty.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            match n {
                0 => return None,
                n if n > 0 => return usize::try_from(n).ok(),
                _ => match std::io::Error::last_os_error().kind() {
                    std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock => continue,
                    // EIO: every slave fd closed — the session is gone.
                    _ => return None,
                },
            }
        }
    }

    /// Block until the PTY has something to read (`true`) or the wake pipe
    /// fired (`false`).
    #[cfg(target_os = "linux")]
    fn wait_readable(&self) -> bool {
        loop {
            let mut fds = [
                libc::pollfd {
                    fd: self.pty.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: self.wake.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            // SAFETY: `fds` is a valid array of two pollfd for the call.
            let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
            if rc < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return false;
            }
            if fds[1].revents != 0 {
                return false;
            }
            if fds[0].revents != 0 {
                // POLLIN, or POLLHUP/POLLERR: the read reports which.
                return true;
            }
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn wait_readable(&self) -> bool {
        true
    }
}

/// A close-on-exec pipe: `(read end, write end)`.
fn wake_pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: `fds` has room for the two descriptors.
    #[cfg(target_os = "linux")]
    let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) };
    // SAFETY: as above; close-on-exec is set right after.
    #[cfg(not(target_os = "linux"))]
    let rc = unsafe { libc::pipe(fds.as_mut_ptr()) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: both are fresh descriptors nobody else owns.
    let (rx, tx) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    #[cfg(not(target_os = "linux"))]
    for fd in [&rx, &tx] {
        // SAFETY: sets a flag on a descriptor we own.
        unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    Ok((rx, tx))
}

/// Which terminal a spawned shell becomes, and whose it is.
struct Placement {
    tid: String,
    seq: u64,
    project: String,
    owner: String,
    root: PathBuf,
    registered: bool,
}

fn start_terminal(
    placement: Placement,
    title: Option<String>,
    (cols, rows): (u16, u16),
    ring_bytes: usize,
    (spawned, count): (Spawned, ShellCount),
) -> Arc<Terminal> {
    let Placement {
        tid,
        seq,
        project,
        owner,
        root,
        registered,
    } = placement;
    let Spawned {
        master,
        reader,
        wake,
        mut writer,
        pid,
    } = spawned;
    let (input_tx, mut input_rx) = mpsc::channel::<Vec<u8>>(INPUT_QUEUE);
    let (reap_tx, reap_rx) = std::sync::mpsc::channel::<()>();
    let (drained_tx, drained_rx) = std::sync::mpsc::channel::<()>();
    let terminal = Arc::new(Terminal {
        tid: tid.clone(),
        project,
        owner,
        created_at: Utc::now(),
        seq,
        pid,
        root,
        registered,
        missing_sweeps: AtomicU8::new(0),
        state: Mutex::new(State {
            ring: Ring::new(ring_bytes),
            title,
            exit: None,
            cols,
            rows,
            conns: HashMap::new(),
            controller: None,
            next_conn: 0,
            grace_gen: 0,
            closed: None,
        }),
        output: watch::channel(0).0,
        master: Mutex::new(Some(master)),
        input: Mutex::new(Some(input_tx)),
        reap: Mutex::new(Some(reap_tx)),
        wake: Mutex::new(Some(wake)),
    });

    let weak = Arc::downgrade(&terminal);
    // Thread names carry the shell pid (unique among live processes and
    // within the 15-byte OS limit).
    spawn_named(format!("pty-o-{pid}"), move || {
        let mut buf = vec![0u8; READ_CHUNK];
        while let Some(n) = reader.read(&mut buf) {
            match weak.upgrade() {
                Some(t) => t.push_output(&buf[..n]),
                None => break,
            }
        }
        let _ = drained_tx.send(());
    });

    spawn_named(format!("pty-i-{pid}"), move || {
        while let Some(bytes) = input_rx.blocking_recv() {
            if writer
                .write_all(&bytes)
                .and_then(|()| writer.flush())
                .is_err()
            {
                break;
            }
        }
    });

    let weak = Arc::downgrade(&terminal);
    spawn_named(format!("pty-w-{pid}"), move || {
        let exit = wait_exit_unreaped(pid);
        let _ = drained_rx.recv_timeout(EXIT_DRAIN);
        if let Some(t) = weak.upgrade() {
            t.mark_exited(exit);
        }
        // Keep the zombie (and with it the session id) until the terminal is
        // ended and its session swept; a dropped sender means the same.
        let _ = reap_rx.recv();
        // SAFETY: reaps our own exited child; the status is not needed.
        unsafe { libc::waitpid(pid as libc::pid_t, std::ptr::null_mut(), 0) };
        drop(count);
    });
    terminal
}

fn spawn_named(name: String, f: impl FnOnce() + Send + 'static) {
    if let Err(err) = std::thread::Builder::new().name(name).spawn(f) {
        tracing::error!(%err, "could not start a terminal worker thread");
    }
}

/// Block until `pid` exits WITHOUT reaping it (`WNOWAIT`).
fn wait_exit_unreaped(pid: u32) -> ExitInfo {
    loop {
        // SAFETY: zeroed siginfo_t is a valid out-parameter for waitid.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: waits on our own child; `info` outlives the call.
        let rc = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        if rc == 0 {
            // SAFETY: waitid filled `info` for a CLD_* event.
            let status = unsafe { info.si_status() };
            return match info.si_code {
                libc::CLD_EXITED => ExitInfo {
                    code: Some(status),
                    signal: None,
                },
                _ => ExitInfo {
                    code: None,
                    signal: Some(signal_name(status)),
                },
            };
        }
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return ExitInfo {
                code: None,
                signal: None,
            };
        }
    }
}

fn signal_name(signo: i32) -> String {
    let name = match signo {
        libc::SIGHUP => "SIGHUP",
        libc::SIGINT => "SIGINT",
        libc::SIGQUIT => "SIGQUIT",
        libc::SIGILL => "SIGILL",
        libc::SIGTRAP => "SIGTRAP",
        libc::SIGABRT => "SIGABRT",
        libc::SIGBUS => "SIGBUS",
        libc::SIGFPE => "SIGFPE",
        libc::SIGKILL => "SIGKILL",
        libc::SIGUSR1 => "SIGUSR1",
        libc::SIGSEGV => "SIGSEGV",
        libc::SIGUSR2 => "SIGUSR2",
        libc::SIGPIPE => "SIGPIPE",
        libc::SIGALRM => "SIGALRM",
        libc::SIGTERM => "SIGTERM",
        _ => return format!("SIG{signo}"),
    };
    name.to_string()
}

/// Signal every process of the session `sid` leads, plus the shell's own
/// group and the terminal's foreground group (which is all a platform
/// without a process listing gets).
fn signal_session(sid: libc::pid_t, fg: Option<libc::pid_t>, signal: libc::c_int) {
    for pid in all_pids() {
        // SAFETY: getsid/kill are plain syscalls on a pid number. The session
        // id cannot have been recycled: the shell that leads it is kept
        // unreaped until after the final sweep.
        unsafe {
            if libc::getsid(pid) == sid {
                libc::kill(pid, signal);
            }
        }
    }
    // SAFETY: as above, for whole process groups.
    unsafe {
        libc::killpg(sid, signal);
        if let Some(fg) = fg.filter(|fg| *fg > 1) {
            libc::killpg(fg, signal);
        }
    }
}

/// Every pid on the system (Linux: `/proc`).
#[cfg(target_os = "linux")]
fn all_pids() -> Vec<libc::pid_t> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| e.file_name().to_str().and_then(|n| n.parse().ok()))
        .collect()
}

/// Every pid on the system (macOS: libproc's `proc_listallpids`).
#[cfg(target_os = "macos")]
fn all_pids() -> Vec<libc::pid_t> {
    // SAFETY: a null buffer only asks for the current count.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    let Ok(count) = usize::try_from(count) else {
        return Vec::new();
    };
    // Headroom for processes started between the two calls.
    let mut pids: Vec<libc::pid_t> = vec![0; count + 64];
    let Ok(bytes) = libc::c_int::try_from(pids.len() * std::mem::size_of::<libc::pid_t>()) else {
        return Vec::new();
    };
    // SAFETY: `pids` is writable for `bytes` bytes.
    let filled = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    let Ok(filled) = usize::try_from(filled) else {
        return Vec::new();
    };
    pids.truncate(filled);
    pids
}

/// No process listing: only the shell's group and the foreground group are
/// signalled, so a background job in its own group can outlive its terminal.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn all_pids() -> Vec<libc::pid_t> {
    Vec::new()
}

/// The environment a terminal shell starts with: an allowlist from the
/// daemon's own environment (never `CCTEAM_*`, bot or API secrets — the login
/// shell loads the user's environment itself), plus terminal identification.
fn shell_env(shell: &Path) -> Vec<(OsString, OsString)> {
    let mut env: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(k, _)| env_allowed(k))
        .filter(|(k, _)| k != "SHELL")
        .collect();
    let has = |env: &[(OsString, OsString)], key: &str| env.iter().any(|(k, _)| k == key);
    if !(has(&env, "HOME") && has(&env, "USER") && has(&env, "LOGNAME")) {
        if let Some(pw) = passwd_entry() {
            for (key, value) in [
                ("HOME", pw.home),
                ("USER", pw.name.clone()),
                ("LOGNAME", pw.name),
            ] {
                if !has(&env, key) {
                    if let Some(value) = value {
                        env.push((key.into(), value));
                    }
                }
            }
        }
    }
    if !has(&env, "PATH") {
        env.push(("PATH".into(), "/usr/local/bin:/usr/bin:/bin".into()));
    }
    env.push(("SHELL".into(), shell.as_os_str().to_owned()));
    env.push(("TERM".into(), "xterm-256color".into()));
    env.push(("COLORTERM".into(), "truecolor".into()));
    env
}

fn env_allowed(key: &OsStr) -> bool {
    let key = key.as_bytes();
    matches!(
        key,
        b"HOME" | b"USER" | b"LOGNAME" | b"SHELL" | b"PATH" | b"LANG" | b"TZ" | b"TMPDIR"
    ) || key.starts_with(b"LC_")
}

/// `$SHELL` → passwd login shell → `/bin/bash` → `/bin/sh`.
fn user_login_shell() -> PathBuf {
    let candidates = [
        std::env::var_os("SHELL").map(PathBuf::from),
        passwd_entry().and_then(|pw| pw.shell).map(PathBuf::from),
        Some(PathBuf::from("/bin/bash")),
    ];
    candidates
        .into_iter()
        .flatten()
        .find(|p| p.is_absolute() && is_executable(p))
        .unwrap_or_else(|| PathBuf::from("/bin/sh"))
}

fn is_executable(path: &Path) -> bool {
    let Ok(c) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c` is a valid NUL-terminated path.
    path.is_file() && unsafe { libc::access(c.as_ptr(), libc::X_OK) } == 0
}

struct Passwd {
    name: Option<OsString>,
    home: Option<OsString>,
    shell: Option<OsString>,
}

/// The daemon user's passwd entry (`getpwuid_r`, thread-safe).
fn passwd_entry() -> Option<Passwd> {
    let mut buf = vec![0 as libc::c_char; 16 * 1024];
    // SAFETY: zeroed passwd is a valid out-parameter.
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: every pointer is valid for the call; `buf` backs the strings
    // `pwd` points into and outlives their use below.
    let rc = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            &mut pwd,
            buf.as_mut_ptr(),
            buf.len(),
            &mut result,
        )
    };
    if rc != 0 || result.is_null() {
        return None;
    }
    let field = |ptr: *const libc::c_char| {
        // SAFETY: getpwuid_r succeeded, so non-null fields are NUL-terminated
        // strings inside `buf`.
        (!ptr.is_null()).then(|| OsStr::from_bytes(unsafe { CStr::from_ptr(ptr) }.to_bytes()))
    };
    let entry = Passwd {
        name: field(pwd.pw_name).map(OsStr::to_owned),
        home: field(pwd.pw_dir).map(OsStr::to_owned),
        shell: field(pwd.pw_shell)
            .filter(|s| !s.is_empty())
            .map(OsStr::to_owned),
    };
    drop(buf);
    Some(entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_tracks_offsets_and_drops_oldest() {
        let mut ring = Ring::new(8);
        ring.push(b"abcd");
        assert_eq!((ring.start, ring.end()), (0, 4));
        ring.push(b"efghij");
        assert_eq!((ring.start, ring.end()), (2, 10));
        assert_eq!(ring.read(0, usize::MAX), (2, b"cdefghij".to_vec()));
        assert_eq!(ring.read(5, 3), (5, b"fgh".to_vec()));
        assert_eq!(ring.read(10, usize::MAX), (10, Vec::new()));
        assert_eq!(ring.read(99, usize::MAX), (10, Vec::new()));
        // A single write bigger than the ring keeps only its tail.
        ring.push(b"0123456789AB");
        assert_eq!((ring.start, ring.end()), (14, 22));
        assert_eq!(ring.read(0, usize::MAX).1, b"456789AB".to_vec());
    }

    #[test]
    fn ring_reads_across_the_wrap() {
        let mut ring = Ring::new(6);
        ring.push(b"abcdef");
        ring.push(b"gh"); // VecDeque wraps internally
        assert_eq!(ring.read(2, usize::MAX), (2, b"cdefgh".to_vec()));
        assert_eq!(ring.read(4, 3), (4, b"efg".to_vec()));
    }

    #[test]
    fn env_allowlist_is_exact() {
        for ok in [
            "HOME", "USER", "LOGNAME", "SHELL", "PATH", "LANG", "TZ", "TMPDIR",
        ] {
            assert!(env_allowed(OsStr::new(ok)), "{ok}");
        }
        assert!(env_allowed(OsStr::new("LC_ALL")));
        assert!(env_allowed(OsStr::new("LC_CTYPE")));
        for no in [
            "CCTEAM_HOME",
            "CCTEAM_WEB_TOKEN",
            "ANTHROPIC_API_KEY",
            "TELEGRAM_BOT_TOKEN",
            "SSH_AUTH_SOCK",
            "TERM",
            "LD_PRELOAD",
            "HOMEX",
        ] {
            assert!(!env_allowed(OsStr::new(no)), "{no}");
        }
    }

    #[test]
    fn frames_have_the_documented_wire_shape() {
        let json = |f: &ServerFrame| serde_json::to_value(f).unwrap();
        assert_eq!(
            json(&ServerFrame::Hello { offset: 7 }),
            serde_json::json!({"type":"hello","offset":7})
        );
        assert_eq!(
            json(&ServerFrame::Control {
                you: true,
                held: true
            }),
            serde_json::json!({"type":"control","you":true,"held":true})
        );
        assert_eq!(
            json(&ServerFrame::Reset {
                truncated: true,
                offset: 3
            }),
            serde_json::json!({"type":"reset","truncated":true,"offset":3})
        );
        assert_eq!(
            json(&ServerFrame::Exit {
                code: Some(0),
                signal: None
            }),
            serde_json::json!({"type":"exit","code":0,"signal":null})
        );
        assert_eq!(
            json(&ServerFrame::Closed {
                reason: CloseReason::GraceExpired
            }),
            serde_json::json!({"type":"closed","reason":"grace_expired"})
        );
        let parsed: ClientFrame =
            serde_json::from_str(r#"{"type":"resize","cols":100,"rows":30}"#).unwrap();
        assert_eq!(
            parsed,
            ClientFrame::Resize {
                cols: 100,
                rows: 30
            }
        );
        let parsed: ClientFrame = serde_json::from_str(r#"{"type":"takeover"}"#).unwrap();
        assert_eq!(parsed, ClientFrame::Takeover);
    }

    #[test]
    fn only_a_definite_absence_counts_toward_removal() {
        use std::io::{Error, ErrorKind};
        let missing = || Err(Error::from(ErrorKind::NotFound));
        // Two consecutive NotFound sweeps → removed.
        let streak = next_missing_streak(0, &missing());
        assert_eq!(streak, 1);
        assert!(streak < REMOVED_AFTER_MISSES, "one miss is a rename window");
        assert_eq!(
            next_missing_streak(streak, &missing()),
            REMOVED_AFTER_MISSES
        );
        // Present again, or any error that is not NotFound, starts over.
        assert_eq!(next_missing_streak(1, &Ok(())), 0);
        for kind in [
            ErrorKind::PermissionDenied,
            ErrorKind::TimedOut,
            ErrorKind::Other,
        ] {
            assert_eq!(
                next_missing_streak(1, &Err(Error::from(kind))),
                0,
                "{kind:?}"
            );
        }
        // ESTALE / EIO from a flaky mount arrive as raw OS errors.
        assert_eq!(
            next_missing_streak(1, &Err(Error::from_raw_os_error(libc::EIO))),
            0
        );
    }

    #[test]
    fn signal_names_are_conventional() {
        assert_eq!(signal_name(libc::SIGHUP), "SIGHUP");
        assert_eq!(signal_name(libc::SIGKILL), "SIGKILL");
        assert_eq!(signal_name(200), "SIG200");
    }

    /// Shells that ignore SIGHUP: dropping the PTY cannot end them, only the
    /// session kill can. The sweeper never runs during a test.
    fn hup_proof_options() -> TerminalOptions {
        TerminalOptions {
            shell: ShellSpec::Program {
                program: "/bin/sh".into(),
                args: vec!["-c".into(), "trap '' HUP; exec sleep 60".into()],
            },
            kill_grace: Duration::from_millis(100),
            sweep_interval: Duration::from_secs(3600),
            ..TerminalOptions::default()
        }
    }

    fn hup_proof_manager(root: &Path) -> Arc<TerminalManager> {
        Arc::new(TerminalManager::new(root, hup_proof_options()))
    }

    /// Whether `pid` is still a process (a zombie counts: not yet reaped).
    fn exists(pid: u32) -> bool {
        // SAFETY: signal 0 only probes whether the pid exists.
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }

    /// Hold every create right after its shell spawned: yields the pid, and
    /// the create goes on once the returned sender fires.
    fn hold_after_spawn(
        manager: &TerminalManager,
    ) -> (mpsc::UnboundedReceiver<u32>, std::sync::mpsc::Sender<()>) {
        let (spawned_tx, spawned_rx) = mpsc::unbounded_channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let release_rx = Mutex::new(release_rx);
        *manager.after_spawn.lock().unwrap() = Some(Arc::new(move |pid| {
            let _ = spawned_tx.send(pid);
            let _ = release_rx.lock().unwrap().recv();
        }));
        (spawned_rx, release_tx)
    }

    /// Gone = no such process any more (killed AND reaped).
    async fn wait_gone(pid: u32) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while exists(pid) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "shell {pid} still exists"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// R7 — shutdown starting while a create is between spawning its shell
    /// and registering it: shutdown waits that create out, the create is
    /// refused, its shell is ended, and later creates are refused too.
    #[tokio::test]
    async fn shutdown_during_a_create_leaves_no_shell_behind() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let manager = hup_proof_manager(&root);
        let (mut spawned, release) = hold_after_spawn(&manager);

        let creating = tokio::spawn({
            let (manager, root) = (Arc::clone(&manager), root.clone());
            async move {
                manager
                    .create("user:a", "p", root, false, CreateSpec::default())
                    .await
            }
        });
        let pid = spawned.recv().await.expect("the shell spawned");

        // Shutdown begins while that shell is not registered yet. One poll
        // runs it up to the point where it waits for the create.
        let mut shutdown = Box::pin(manager.shutdown());
        let first = std::future::Future::poll(
            shutdown.as_mut(),
            &mut std::task::Context::from_waker(std::task::Waker::noop()),
        );
        release.send(()).unwrap();
        let created = creating.await.unwrap();
        if first.is_pending() {
            shutdown.await;
        }

        assert!(
            matches!(created, Err(TerminalError::ShuttingDown)),
            "a create racing shutdown is refused: {created:?}"
        );
        assert!(
            manager.list("user:a", None).is_empty(),
            "nothing registered"
        );
        wait_gone(pid).await;

        // After shutdown, nothing is created at all.
        *manager.after_spawn.lock().unwrap() =
            Some(Arc::new(|pid| panic!("shell {pid} spawned after shutdown")));
        let late = manager
            .create("user:a", "p", root, false, CreateSpec::default())
            .await;
        assert!(
            matches!(late, Err(TerminalError::ShuttingDown)),
            "a create after shutdown is refused: {late:?}"
        );
        assert!(manager.list("user:a", None).is_empty());
    }

    /// R7 — a create whose future is dropped while its shell spawns (the
    /// HTTP client went away) ends that shell's session; dropping its PTY
    /// alone would leave a HUP-proof shell running, unreaped, forever.
    #[tokio::test]
    async fn a_create_abandoned_mid_spawn_ends_its_shell() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let manager = hup_proof_manager(&root);
        let (mut spawned, release) = hold_after_spawn(&manager);

        let creating = tokio::spawn({
            let manager = Arc::clone(&manager);
            async move {
                manager
                    .create("user:a", "p", root, false, CreateSpec::default())
                    .await
            }
        });
        let pid = spawned.recv().await.expect("the shell spawned");
        creating.abort();
        assert!(creating.await.unwrap_err().is_cancelled());
        release.send(()).unwrap();

        wait_gone(pid).await;
        assert!(manager.list("user:a", None).is_empty());
    }

    /// R7 — shutdown returns only once every shell this manager started is
    /// killed AND reaped: a terminal's, and one whose create was abandoned
    /// (its future dropped mid-spawn) while shutdown ran. Whatever is left
    /// when shutdown returns would outlive the daemon.
    #[tokio::test]
    async fn shutdown_returns_only_after_every_shell_is_reaped() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let manager = hup_proof_manager(&root);
        let view = manager
            .create("user:a", "p", root.clone(), false, CreateSpec::default())
            .await
            .unwrap();
        let registered = manager.get("user:a", "p", &view.tid).unwrap().pid;
        let (mut spawned, release) = hold_after_spawn(&manager);
        let creating = tokio::spawn({
            let manager = Arc::clone(&manager);
            async move {
                manager
                    .create("user:a", "p", root, false, CreateSpec::default())
                    .await
            }
        });
        let abandoned = spawned.recv().await.expect("the shell spawned");
        creating.abort();
        assert!(creating.await.unwrap_err().is_cancelled());

        // Shutdown is under way when the abandoned shell's spawn finishes.
        let mut shutdown = Box::pin(manager.shutdown());
        let first = std::future::Future::poll(
            shutdown.as_mut(),
            &mut std::task::Context::from_waker(std::task::Waker::noop()),
        );
        release.send(()).unwrap();
        if first.is_pending() {
            shutdown.await;
        }

        for pid in [registered, abandoned] {
            assert!(!exists(pid), "shell {pid} outlived shutdown");
        }
    }

    /// R7 — a create stuck spawning cannot hold daemon shutdown hostage:
    /// shutdown stops waiting for it after `create_wait` and ends what it
    /// has; the create, once it finishes, refuses and ends its own shell.
    #[tokio::test]
    async fn shutdown_stops_waiting_for_a_stuck_create() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let manager = Arc::new(TerminalManager::new(
            &root,
            TerminalOptions {
                create_wait: Duration::from_millis(50),
                ..hup_proof_options()
            },
        ));
        let (mut spawned, release) = hold_after_spawn(&manager);
        let creating = tokio::spawn({
            let manager = Arc::clone(&manager);
            async move {
                manager
                    .create("user:a", "p", root, false, CreateSpec::default())
                    .await
            }
        });
        let pid = spawned.recv().await.expect("the shell spawned");

        // The create holds create_lock, stuck in its spawn.
        tokio::time::timeout(Duration::from_secs(5), manager.shutdown())
            .await
            .expect("shutdown finishes while a create is stuck");

        release.send(()).unwrap();
        let created = creating.await.unwrap();
        assert!(
            matches!(created, Err(TerminalError::ShuttingDown)),
            "the late create refuses: {created:?}"
        );
        assert!(manager.list("user:a", None).is_empty());
        wait_gone(pid).await;
    }
}
