//! Retire what ccteam v0.14 left behind on this machine (#250).
//!
//! v0.14 drove Claude sessions through a terminal multiplexer and a
//! Claude Code hook chain. Both are gone, but an upgraded machine still
//! carries their footprint, and two parts of it actively hurt:
//!
//! - **Project hooks.** v0.14 wrote blocking hooks (`UserPromptSubmit`,
//!   `PreToolUse`, `Stop`, `PermissionRequest`, …) into each project's
//!   `.claude/settings.local.json`, all pointing at
//!   `$CCTEAM_HOME/hooks/hook.sh`. That dispatcher now reaches a daemon
//!   route that only serves `flow-run` and falls back to a CLI subcommand
//!   that no longer exists — exit 2, which Claude Code treats as a block.
//!   Managed sessions run hookless, but a `claude` the user starts by hand
//!   in such a project gets every prompt erased and every tool call denied.
//! - **The embedded multiplexer daemon.** v0.14 re-executed its own binary
//!   as `ccteam --__internal-daemon $HOME/.ccteam/run/mux.sock` with
//!   self-exit disabled; nothing stops it any more, so it lingers forever.
//!   Its socket came from `$HOME` alone, whatever `CCTEAM_HOME` said (see
//!   [`v014_daemon_run_dir`]), so a daemon on a non-default home retires it
//!   too.
//!
//! [`retire_v014_leftovers`] removes that footprint once per daemon start.
//! It is a cleanup of ccteam's OWN files and processes, not a compatibility
//! path: nothing here keeps old behaviour working. Every step is idempotent
//! and best-effort (a failure is logged and never blocks the daemon), and
//! it stays inside the vendor-footprint red line: only ccteam's own hook
//! entries in `.claude/settings.local.json` are removed (see
//! [`remove_ccteam_hooks`]); `.claude/settings.json` is never opened.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::host_registry::LOCAL_HOST;
use crate::paths::CcteamPaths;
use crate::tool_surface::{remove_ccteam_hooks, CcteamHookScrubAction};

/// The hidden flag v0.14 re-executed its own binary with to host the
/// multiplexer daemon.
const EMBEDDED_DAEMON_FLAG: &str = "--__internal-daemon";

/// Socket the embedded daemon listened on, under [`v014_daemon_run_dir`].
const EMBEDDED_DAEMON_SOCKET: &str = "mux.sock";

/// The first two lines of the dispatcher v0.14 installed as
/// `$CCTEAM_HOME/hooks/hook.sh`. Only a file that starts with them is
/// ccteam's; anything else in `hooks/` is the user's and stays.
const DISPATCHER_SIGNATURE: &str = "#!/bin/sh\n# ccteam hook dispatcher";

/// How long a stopped daemon gets to exit after SIGTERM, then after SIGKILL.
const TERM_WAIT: Duration = Duration::from_secs(2);
const KILL_WAIT: Duration = Duration::from_secs(1);

/// One process seen in the process table: pid and its argv.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessArgv {
    pub pid: u32,
    pub argv: Vec<String>,
}

/// What [`retire_v014_leftovers`] cleaned up.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct V014Retirement {
    /// `(slug, hook entries removed)` per catalog project whose
    /// `.claude/settings.local.json` carried ccteam hooks.
    pub scrubbed_projects: Vec<(String, usize)>,
    /// `$CCTEAM_HOME/hooks/hook.sh` was ccteam's dispatcher and is gone.
    pub removed_dispatcher: bool,
    /// Pids of v0.14 embedded multiplexer daemons that were stopped.
    pub stopped_daemons: Vec<u32>,
    /// Run files of the embedded daemon that were deleted.
    pub removed_run_files: Vec<PathBuf>,
}

/// Remove ccteam v0.14's leftovers for the home at `paths` — see the module
/// docs for why each one matters. Called once at daemon start; logs one line
/// per thing it cleaned and never fails.
pub fn retire_v014_leftovers(paths: &CcteamPaths) -> V014Retirement {
    retire_v014_leftovers_with(
        paths,
        v014_daemon_run_dir().as_deref(),
        &list_own_processes,
        &mut stop_processes,
    )
}

/// Where v0.14 kept its embedded daemon's socket, startup lock and config:
/// `$HOME/.ccteam/run/`. v0.14 (`default_ccteam_harness_socket_path`) built
/// it from `$HOME` alone and never consulted `CCTEAM_HOME`. `None` when
/// `HOME` is unset — v0.14 then fell back to a temp dir, which a daemon,
/// always started with a `HOME`, never used.
pub fn v014_daemon_run_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| PathBuf::from(home).join(".ccteam").join("run"))
}

/// [`retire_v014_leftovers`] with the v0.14 daemon run dir, the process
/// table and the stop step injected, so tests never scan or signal the real
/// host. `stop` receives the pids to end and returns the ones that are gone
/// afterwards. `daemon_run_dir = None` skips the daemon step.
pub fn retire_v014_leftovers_with(
    paths: &CcteamPaths,
    daemon_run_dir: Option<&Path>,
    list_processes: &dyn Fn() -> Vec<ProcessArgv>,
    stop: &mut dyn FnMut(&[u32]) -> Vec<u32>,
) -> V014Retirement {
    let mut report = V014Retirement {
        scrubbed_projects: scrub_project_hooks(paths),
        removed_dispatcher: remove_dispatcher(paths),
        ..V014Retirement::default()
    };
    let Some(run_dir) = daemon_run_dir else {
        return report;
    };

    let sockets = embedded_daemon_sockets(run_dir);
    let targets: Vec<u32> = list_processes()
        .into_iter()
        .filter(|process| is_embedded_daemon_of(&process.argv, &sockets))
        .map(|process| process.pid)
        .collect();
    if !targets.is_empty() {
        report.stopped_daemons = stop(&targets);
        for pid in &targets {
            if report.stopped_daemons.contains(pid) {
                tracing::info!(pid, "retired the v0.14 embedded multiplexer daemon");
            } else {
                tracing::warn!(pid, "the v0.14 embedded multiplexer daemon did not exit");
            }
        }
    }
    report.removed_run_files = remove_embedded_daemon_files(run_dir);
    report
}

/// Strip ccteam's hook entries from every LOCAL catalog project's
/// `.claude/settings.local.json`. Remote projects are skipped: their catalog
/// path is the daemon-side data home, not the working tree.
fn scrub_project_hooks(paths: &CcteamPaths) -> Vec<(String, usize)> {
    let catalog = match crate::config::load(&paths.root) {
        Ok(cfg) => cfg.projects,
        Err(error) => {
            tracing::warn!(%error, "could not read the project catalog; skipping the v0.14 hook cleanup");
            return Vec::new();
        }
    };
    let mut scrubbed = Vec::new();
    for entry in catalog.iter().filter(|entry| entry.host == LOCAL_HOST) {
        let settings = entry.path.join(".claude").join("settings.local.json");
        match remove_ccteam_hooks(&settings, false) {
            Ok(report) => match report.action {
                CcteamHookScrubAction::Removed { entries }
                | CcteamHookScrubAction::RemovedNowEmpty { entries } => {
                    tracing::info!(
                        project = %entry.slug,
                        path = %settings.display(),
                        entries,
                        "removed v0.14 ccteam hooks from .claude/settings.local.json",
                    );
                    scrubbed.push((entry.slug.clone(), entries));
                }
                // A file Claude Code cannot read or parse either is the
                // user's to fix; it is left exactly as it is.
                _ => {}
            },
            Err(error) => tracing::warn!(
                project = %entry.slug,
                path = %settings.display(),
                %error,
                "could not remove v0.14 ccteam hooks",
            ),
        }
    }
    scrubbed
}

/// Delete `$CCTEAM_HOME/hooks/hook.sh` when it is ccteam's dispatcher, so a
/// leftover hook in a project outside the catalog fails as "file not found"
/// (non-blocking) instead of exit 2. The `hooks/` dir itself stays: it is
/// the home of the user's own policy hooks.
fn remove_dispatcher(paths: &CcteamPaths) -> bool {
    let script = paths.hooks_dir().join("hook.sh");
    let Ok(body) = std::fs::read_to_string(&script) else {
        return false;
    };
    if !body.starts_with(DISPATCHER_SIGNATURE) {
        return false;
    }
    match std::fs::remove_file(&script) {
        Ok(()) => {
            tracing::info!(path = %script.display(), "removed the v0.14 hook dispatcher");
            true
        }
        Err(error) => {
            tracing::warn!(path = %script.display(), %error, "could not remove the v0.14 hook dispatcher");
            false
        }
    }
}

/// The socket paths that name v0.14's embedded daemon: `run_dir` as given,
/// plus its canonical form when that differs (a symlinked `HOME`). The run
/// dir itself may already be gone, so its `HOME` is canonicalized instead.
fn embedded_daemon_sockets(run_dir: &Path) -> Vec<PathBuf> {
    let mut sockets = vec![run_dir.join(EMBEDDED_DAEMON_SOCKET)];
    let canonical = run_dir.canonicalize().ok().or_else(|| {
        let home = run_dir.parent()?.parent()?;
        Some(home.canonicalize().ok()?.join(".ccteam").join("run"))
    });
    if let Some(socket) = canonical.map(|dir| dir.join(EMBEDDED_DAEMON_SOCKET)) {
        if !sockets.contains(&socket) {
            sockets.push(socket);
        }
    }
    sockets
}

/// Whether `argv` is exactly `<any dir>/ccteam --__internal-daemon <socket>`
/// for one of `sockets`. Anything else — another binary, extra arguments,
/// another user's or another `HOME`'s socket — is not ours to stop.
pub fn is_embedded_daemon_of(argv: &[String], sockets: &[PathBuf]) -> bool {
    let [program, flag, socket] = argv else {
        return false;
    };
    Path::new(program).file_name() == Some(OsStr::new("ccteam"))
        && flag == EMBEDDED_DAEMON_FLAG
        && sockets.iter().any(|ours| Path::new(socket) == ours)
}

/// Delete the embedded daemon's socket, its startup lock and the config file
/// it wrote next to them (`ccteam-<name>mux.conf`), all in `run_dir`.
fn remove_embedded_daemon_files(run_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(run_dir) else {
        return Vec::new();
    };
    let mut removed = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let ours = name == EMBEDDED_DAEMON_SOCKET
            || name == format!("{EMBEDDED_DAEMON_SOCKET}.startup-lock")
            || (name.starts_with("ccteam-") && name.ends_with("mux.conf"));
        if !ours {
            continue;
        }
        let path = entry.path();
        match std::fs::remove_file(&path) {
            Ok(()) => {
                tracing::info!(path = %path.display(), "removed a v0.14 embedded-daemon run file");
                removed.push(path);
            }
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "could not remove a v0.14 embedded-daemon run file");
            }
        }
    }
    removed.sort();
    removed
}

/// SIGTERM each pid, SIGKILL whatever is still alive after [`TERM_WAIT`],
/// and return the pids that are gone.
fn stop_processes(pids: &[u32]) -> Vec<u32> {
    #[cfg(unix)]
    {
        let wait_gone = |deadline: Duration| {
            let start = Instant::now();
            while start.elapsed() < deadline
                && pids.iter().any(|pid| crate::daemon::process_exists(*pid))
            {
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        for pid in pids {
            let _ = crate::daemon::send_signal(*pid, libc::SIGTERM);
        }
        wait_gone(TERM_WAIT);
        for pid in pids {
            if crate::daemon::process_exists(*pid) {
                let _ = crate::daemon::send_signal(*pid, libc::SIGKILL);
            }
        }
        wait_gone(KILL_WAIT);
        pids.iter()
            .copied()
            .filter(|pid| !crate::daemon::process_exists(*pid))
            .collect()
    }
    #[cfg(not(unix))]
    {
        let _ = pids;
        Vec::new()
    }
}

/// Every process owned by this effective uid, with its argv
/// (`/proc/<pid>/cmdline`).
#[cfg(target_os = "linux")]
pub fn list_own_processes() -> Vec<ProcessArgv> {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid has no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        if entry.metadata().map(|m| m.uid()).ok() != Some(uid) {
            continue;
        }
        let Ok(raw) = std::fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        let argv = raw
            .split(|byte| *byte == 0)
            .filter(|arg| !arg.is_empty())
            .map(|arg| String::from_utf8_lossy(arg).into_owned())
            .collect();
        out.push(ProcessArgv { pid, argv });
    }
    out
}

/// Every process owned by this effective uid, with its argv
/// (`ps -axo pid=,uid=,args=`; argv is whitespace-split, so a path with a
/// space simply never matches).
#[cfg(target_os = "macos")]
pub fn list_own_processes() -> Vec<ProcessArgv> {
    // SAFETY: geteuid has no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    let Ok(output) = std::process::Command::new("ps")
        .args(["-axo", "pid=,uid=,args="])
        .output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse::<u32>().ok()?;
            let owner = fields.next()?.parse::<u32>().ok()?;
            (owner == uid).then(|| ProcessArgv {
                pid,
                argv: fields.map(str::to_string).collect(),
            })
        })
        .collect()
}

/// No process table to read on this platform; nothing is ever stopped.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn list_own_processes() -> Vec<ProcessArgv> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    fn home_sockets() -> Vec<PathBuf> {
        vec![PathBuf::from("/home/u/.ccteam/run/mux.sock")]
    }

    #[test]
    fn matches_the_embedded_daemon_of_this_home_from_any_install_path() {
        for program in [
            "/home/u/.local/bin/ccteam",
            "/usr/local/bin/ccteam",
            "ccteam",
        ] {
            assert!(is_embedded_daemon_of(
                &argv(&[
                    program,
                    "--__internal-daemon",
                    "/home/u/.ccteam/run/mux.sock"
                ]),
                &home_sockets(),
            ));
        }
        // Path equality is by component, so a doubled slash is the same socket.
        assert!(is_embedded_daemon_of(
            &argv(&[
                "ccteam",
                "--__internal-daemon",
                "/home/u/.ccteam//run/mux.sock"
            ]),
            &home_sockets(),
        ));
    }

    #[test]
    fn never_matches_another_home_another_binary_or_another_shape() {
        let sockets = home_sockets();
        for other in [
            // Another run dir (a non-default home, another user).
            &[
                "/bin/ccteam",
                "--__internal-daemon",
                "/home/u/.ccteam2/run/mux.sock",
            ][..],
            &[
                "/bin/ccteam",
                "--__internal-daemon",
                "/home/v/.ccteam/run/mux.sock",
            ],
            // A different binary with the same flag.
            &[
                "/bin/ccteam-dev",
                "--__internal-daemon",
                "/home/u/.ccteam/run/mux.sock",
            ],
            &[
                "/bin/other",
                "--__internal-daemon",
                "/home/u/.ccteam/run/mux.sock",
            ],
            // The running daemon and other ccteam commands.
            &["/bin/ccteam", "internal", "daemon-run"],
            &["/bin/ccteam", "--__internal-daemon"],
            &[
                "/bin/ccteam",
                "--__internal-daemon",
                "/home/u/.ccteam/run/mux.sock",
                "x",
            ],
            &[
                "/bin/ccteam",
                "--other-flag",
                "/home/u/.ccteam/run/mux.sock",
            ],
            &[],
        ] {
            assert!(!is_embedded_daemon_of(&argv(other), &sockets), "{other:?}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_process_table_lists_this_process_with_its_argv() {
        // Read-only: lists, never signals.
        let me = std::process::id();
        let listed = list_own_processes();
        let this = listed.iter().find(|p| p.pid == me).expect("own pid listed");
        let exe = std::env::args().next().unwrap();
        assert_eq!(this.argv.first(), Some(&exe));
    }
}
