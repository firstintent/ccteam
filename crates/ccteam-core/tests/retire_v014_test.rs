//! #250 — the daemon-start cleanup of ccteam v0.14's leftovers, run against
//! an isolated home: `HOME` and `CCTEAM_HOME` both point into a tempdir, and
//! the process table is a fake, so nothing on the real host is read, written
//! or signalled.

use std::path::{Path, PathBuf};

use ccteam_core::config::{self, CcteamConfig, ProjectEntry};
use ccteam_core::retire_v014::{retire_v014_leftovers_with, ProcessArgv, V014Retirement};
use ccteam_core::CcteamPaths;
use serde_json::{json, Value};

/// The dispatcher v0.14 installed as `$CCTEAM_HOME/hooks/hook.sh` (head).
const V014_DISPATCHER: &str = "#!/bin/sh\n# ccteam hook dispatcher — V0.6.1 F139.\n\
KIND=\"$1\"\nexec ccteam internal hook \"$KIND\"\n";

fn hook(command: &str) -> Value {
    json!({"type": "command", "command": command})
}

/// A v0.14-shaped `settings.local.json`: the chat hooks, the HITL and ask
/// hooks, the project-bootstrap hooks — plus one hook and one key that are
/// the user's.
fn v014_settings(hook_sh: &Path) -> Value {
    let h = hook_sh.display();
    json!({
        "permissions": {"allow": ["Bash(ls:*)"]},
        "hooks": {
            "SessionStart": [{"matcher": "*", "hooks": [
                hook(&format!("{h} chat-progress session-start")),
                hook(&format!("{h} load-context")),
            ]}],
            "UserPromptSubmit": [{"matcher": "*", "hooks": [hook(&format!("{h} chat-progress user-prompt"))]}],
            "PreToolUse": [
                {"matcher": "*", "hooks": [hook(&format!("{h} chat-progress pre-tool-use"))]},
                {"matcher": "AskUserQuestion", "hooks": [hook(&format!("{h} intercept-ask"))]},
                {"matcher": "Bash", "hooks": [hook("/home/u/bin/audit.sh pre-bash")]},
            ],
            "PermissionRequest": [{"hooks": [hook(&format!("{h} permission-request"))]}],
            "Stop": [{"matcher": "*", "hooks": [hook(&format!("{h} progress-append Stop"))]}],
        }
    })
}

fn write_json(path: &Path, value: &Value) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_json::to_string_pretty(value).unwrap()).unwrap();
}

fn entry(slug: &str, path: PathBuf, host: &str) -> ProjectEntry {
    ProjectEntry {
        slug: slug.into(),
        path,
        host: host.into(),
        remote_slug: None,
        remote_path: None,
        team: String::new(),
        installed_at: chrono::Utc::now(),
    }
}

#[test]
fn daemon_start_retires_v014_hooks_dispatcher_and_embedded_daemon() {
    let sbx = tempfile::tempdir().unwrap();
    let home = sbx.path().join("home");
    let ccteam_home = home.join(".ccteam");
    std::fs::create_dir_all(&ccteam_home).unwrap();
    std::env::set_var("HOME", &home);
    std::env::set_var("CCTEAM_HOME", &ccteam_home);
    std::env::set_var("CCTEAM_PROJECTS_ROOT", sbx.path().join("projects"));
    let paths = CcteamPaths::from_env().unwrap();
    assert_eq!(
        paths.root, ccteam_home,
        "the test must run on the sandbox home"
    );
    assert!(paths.root.starts_with(sbx.path()));

    // ---- fixture: four catalog projects + the dispatcher + run files ----
    let hook_sh = paths.hooks_dir().join("hook.sh");
    std::fs::create_dir_all(paths.hooks_dir()).unwrap();
    std::fs::write(&hook_sh, V014_DISPATCHER).unwrap();

    let projects = sbx.path().join("projects");
    let alpha = projects.join("alpha"); // ccteam hooks + user hook + user key
    let beta = projects.join("beta"); // only ccteam hooks
    let remote = projects.join("remote"); // a satellite project: never touched
    let bare = projects.join("bare"); // no .claude at all
    write_json(
        &alpha.join(".claude/settings.local.json"),
        &v014_settings(&hook_sh),
    );
    // `.claude/settings.json` is the user's, even when it looks like ours.
    let alpha_settings = alpha.join(".claude/settings.json");
    let user_settings = json!({"hooks": {"Stop": [{"hooks": [hook(&format!("{} chat-progress stop", hook_sh.display()))]}]}});
    write_json(&alpha_settings, &user_settings);
    let alpha_settings_before = std::fs::read(&alpha_settings).unwrap();
    write_json(
        &beta.join(".claude/settings.local.json"),
        &json!({"hooks": {"Stop": [{"matcher": "*", "hooks": [hook(&format!("{} chat-progress stop", hook_sh.display()))]}]}}),
    );
    write_json(
        &remote.join(".claude/settings.local.json"),
        &v014_settings(&hook_sh),
    );
    let remote_before = std::fs::read(remote.join(".claude/settings.local.json")).unwrap();
    std::fs::create_dir_all(&bare).unwrap();
    config::save(
        &paths.root,
        &CcteamConfig {
            projects: vec![
                entry("alpha", alpha.clone(), "local"),
                entry("beta", beta.clone(), "local"),
                entry("remote", remote.clone(), "sat1"),
                entry("bare", bare.clone(), "local"),
            ],
            ..CcteamConfig::default()
        },
    )
    .unwrap();

    let run = paths.root.join("run");
    std::fs::create_dir_all(&run).unwrap();
    // v0.14's config file is `ccteam-<name>mux.conf`; the real name is not
    // spelled out here (the repo carries no literal of the removed backend).
    for leftover in ["mux.sock", "mux.sock.startup-lock", "ccteam-demomux.conf"] {
        std::fs::write(run.join(leftover), "").unwrap();
    }
    for live in ["daemon-endpoint.json", "ccteam-other.conf"] {
        std::fs::write(run.join(live), "{}").unwrap();
    }

    // ---- fake process table: only pid 101 is this home's embedded daemon ----
    let socket = run.join("mux.sock").display().to_string();
    let table = vec![
        ProcessArgv {
            pid: 101,
            argv: vec![
                "/opt/bin/ccteam".into(),
                "--__internal-daemon".into(),
                socket.clone(),
            ],
        },
        ProcessArgv {
            pid: 102,
            argv: vec![
                "/opt/bin/ccteam".into(),
                "--__internal-daemon".into(),
                sbx.path()
                    .join("home/.ccteam2/run/mux.sock")
                    .display()
                    .to_string(),
            ],
        },
        ProcessArgv {
            pid: 103,
            argv: vec![
                "/opt/bin/ccteam".into(),
                "internal".into(),
                "daemon-run".into(),
            ],
        },
    ];
    let mut asked = Vec::new();
    let report = retire_v014_leftovers_with(&paths, &|| table.clone(), &mut |pids: &[u32]| {
        asked.extend_from_slice(pids);
        pids.to_vec()
    });

    // ---- what was cleaned ----
    assert_eq!(
        asked,
        vec![101],
        "only this home's embedded daemon is stopped"
    );
    assert_eq!(
        report,
        V014Retirement {
            scrubbed_projects: vec![("alpha".into(), 7), ("beta".into(), 1)],
            removed_dispatcher: true,
            stopped_daemons: vec![101],
            removed_run_files: vec![
                run.join("ccteam-demomux.conf"),
                run.join("mux.sock"),
                run.join("mux.sock.startup-lock"),
            ],
        }
    );
    assert!(!hook_sh.exists());
    assert!(
        paths.hooks_dir().is_dir(),
        "the user's policy-hooks dir stays"
    );
    assert!(run.join("daemon-endpoint.json").exists());
    assert!(run.join("ccteam-other.conf").exists());

    // alpha: the user's hook and key survive, every ccteam hook is gone.
    let alpha_local: Value =
        serde_json::from_slice(&std::fs::read(alpha.join(".claude/settings.local.json")).unwrap())
            .unwrap();
    assert_eq!(
        alpha_local,
        json!({
            "permissions": {"allow": ["Bash(ls:*)"]},
            "hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [hook("/home/u/bin/audit.sh pre-bash")]}]}
        })
    );
    assert_eq!(
        std::fs::read(&alpha_settings).unwrap(),
        alpha_settings_before
    );
    // beta held only ccteam hooks: the file existed for ccteam alone.
    assert!(!beta.join(".claude/settings.local.json").exists());
    // remote: untouched.
    assert_eq!(
        std::fs::read(remote.join(".claude/settings.local.json")).unwrap(),
        remote_before
    );
    assert!(!bare.join(".claude").exists(), "nothing is created");

    // ---- idempotent: a second start finds nothing left ----
    let mut asked_again = Vec::new();
    let again = retire_v014_leftovers_with(&paths, &|| Vec::new(), &mut |pids: &[u32]| {
        asked_again.extend_from_slice(pids);
        pids.to_vec()
    });
    assert_eq!(again, V014Retirement::default());
    assert!(asked_again.is_empty());
}

#[test]
fn a_hook_sh_that_is_not_the_ccteam_dispatcher_is_kept() {
    // No env: the paths are built directly on a tempdir.
    let sbx = tempfile::tempdir().unwrap();
    let paths = CcteamPaths {
        root: sbx.path().join(".ccteam"),
        projects_root: sbx.path().join("projects"),
    };
    std::fs::create_dir_all(paths.hooks_dir()).unwrap();
    let script = paths.hooks_dir().join("hook.sh");
    std::fs::write(&script, "#!/bin/sh\n# my own hook\nexit 0\n").unwrap();

    let report = retire_v014_leftovers_with(&paths, &Vec::new, &mut |_: &[u32]| {
        panic!("no process matches, nothing may be stopped")
    });

    assert!(!report.removed_dispatcher);
    assert_eq!(
        std::fs::read_to_string(&script).unwrap(),
        "#!/bin/sh\n# my own hook\nexit 0\n"
    );
}
