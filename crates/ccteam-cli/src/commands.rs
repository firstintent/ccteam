//! Command handlers for `ccteam {init, new, ls, show, progress, doctor,
//! config, role, skill, ...}`. Pure where possible (`run_ls` /
//! `run_show` return the formatted string instead of printing) so unit
//! tests don't need a real terminal or running daemon.

use std::process::Command;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use ccteam_core::{cost_summary, current_ccteam_bin, CcteamPaths, ProjectState};

// V0.3 M5.1 — `ProjectSummary` / `collect_projects` /
// `collect_recent_events` live in `ccteam_core::queries` so the web crate
// can reuse them without depending on `ccteam-cli`. Re-exported here so
// existing call sites (`run_ls`, `run_progress`, `mcp_serve.rs`) keep
// their `use ccteam_cli::commands::{collect_projects, ...}` lines.
pub use ccteam_core::{collect_projects, collect_recent_events, ProjectSummary};

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum OutputFormat {
    Text,
    Json,
}

/// Options passed from the `ccteam init` argument parser.
#[derive(Debug, Clone, Default)]
pub struct InitOptions {
    /// Install in this directory. `None` defaults to the current
    /// working directory. (`slug` does not affect the location — it only
    /// names the registered project.)
    pub install_in: Option<std::path::PathBuf>,
    /// Slug override — sets the *registered project name* only, never
    /// the install location. When absent we derive it from the install
    /// target's dir basename.
    pub slug: Option<String>,
    /// Team for new installs (default `dev`). On refresh the existing
    /// `state.json::team` is preserved unless `force`. No longer a CLI
    /// flag — set internally by `project new` / tests; the CLI always
    /// takes the `dev` default.
    pub team: Option<String>,
    /// Re-stamp the team on a refresh (a re-run otherwise keeps the recorded
    /// one) and step past the install-target guards: the ccteam source repo,
    /// `$HOME` / the filesystem root, and a slug already registered at another
    /// path. Never touches `.claude/agents/*.md` — ccteam seeds no roles
    /// (roleless default).
    pub force: bool,
    /// Set the project owner identity (`ProjectState.owner`,
    /// `"channel:chat_id"` — e.g. `user:<tenant>` / `telegram:<chat_id>`). A
    /// bare value (no `:`) is scoped to the per-user identity namespace
    /// (`alice` → `user:alice`). Present ⇒ override an existing owner on
    /// re-init (without `--force`); absent ⇒ preserve. `None` = unspecified.
    pub owner: Option<String>,
}

/// Unified project install: the install-target and slug guards, then
/// [`ccteam_core::create_project`] — the same creation path web `POST
/// /projects`, IM `/newproject` and the satellite binding use, so they all leave
/// the same files. That is `.ccteam/state.json`, a placeholder `AGENTS.md` for a
/// project with neither `CLAUDE.md` nor `AGENTS.md`, and `.ccteam/` in
/// `.gitignore`, plus the `~/.ccteam/config.yaml::projects[]` entry. It seeds NO
/// roles (roleless default — the default session is a bare vendor reading the
/// project's `AGENTS.md`/`CLAUDE.md`).
///
/// Three scenarios, one command:
///
/// 1. **Fresh cwd / fresh dir**: creates the project.
/// 2. **Existing repo cwd** (no `.ccteam/` yet): same as (1) — never
///    touches existing user files.
/// 3. **Already-ccteam project cwd**: refreshes `state.json` (the recorded
///    team and owner survive unless given); `.claude/agents/*.md` is always
///    left alone.
///
/// MCP registration lives in `ccteam config` (not here). The global
/// `~/.ccteam/` skeleton + hook dispatcher are ensured idempotently on
/// every invocation.
pub fn run_init(paths: &CcteamPaths, opts: InitOptions) -> Result<String> {
    use std::process::Command;

    // -- 1. Global ~/.ccteam/ skeleton (idempotent) -------------------
    // v0.8.6 D1.1: create exactly the canonical home-layout manifest
    // (`hooks/progress/run/state`) — the same set `ccteam doctor`'s
    // home-drift check tolerates. The orchestrator-era subdirs
    // (`phases/templates/inbox/control`) are no longer written: nothing
    // reads them post-W2, and creating them made a fresh `ccteam init`
    // immediately report self-inflicted drift.
    //
    // `ensure_ccteam_home` (ccteam-core) folds that canonical-dir loop
    // and the V0.6.1 F139 `hook.sh` dispatcher materialization into one
    // idempotent call shared by every create/start path (init here, the
    // web/IM `create_project`, the daemon at `ccteam start`).
    // Project creation ensures this home too; keep it here so the install
    // checks and receipt can use the global paths before creating a project.
    ccteam_core::ensure_ccteam_home(paths).context("ensure ~/.ccteam/ home (dirs + hook.sh)")?;

    // -- 2. Resolve project install target ---------------------------
    let target = resolve_install_target(&opts)?;
    let slug_was_explicit = opts.slug.is_some();
    let derived_slug = opts.slug.clone().unwrap_or_else(|| {
        target
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("project")
            .to_string()
    });
    // V0.4.3 F76: validate slug grammar before anything writes to disk.
    // Catches whitespace / unicode / leading-dash / uppercase cases.
    // When the slug was derived from the install-dir basename (no
    // `--slug`), point the user at `--slug` instead of failing opaquely
    // — a dir like `AgentServe` (caps) can't be a slug verbatim.
    let mut target_slug = ccteam_core::validate_slug_format(&derived_slug).with_context(|| {
        if slug_was_explicit {
            format!("ccteam init: invalid slug {derived_slug:?}")
        } else {
            format!(
                "ccteam init: install-dir name {derived_slug:?} is not a valid slug \
                 (lowercase ASCII / digits / dashes only). Pass an explicit name, e.g. \
                 `ccteam init --slug <lowercase-name>`."
            )
        }
    })?;
    let target_team = opts.team.clone().unwrap_or_else(|| "dev".to_string());

    // -- 3a. Refuse install in the ccteam repo itself ----------------
    // V0.6.8 F203 — `--force` escape: legitimate self-hosting /
    // dogfooding / nested-research-project cases need to install a
    // ccteam project inside the ccteam source tree. The default still
    // refuses to avoid circular-hook surprises for casual users.
    if is_ccteam_repo(&target) && !opts.force {
        return Err(anyhow::anyhow!(
            "refusing to install ccteam in the ccteam repo itself: {}\n\n\
             this directory contains the ccteam source — installing here would create \
             a circular hook setup. Pick a different directory (or `cd` into your own project \
             and re-run), or pass `--force` if you really want a ccteam project inside the \
             ccteam source repo (e.g. for self-hosting / dogfooding).",
            target.display(),
        ));
    }
    // -- 3b. Refuse sensitive paths (HOME / filesystem root) ---------
    refuse_sensitive_install_target(&target, opts.force)?;
    // -- 3c. One directory is one project (#239) ---------------------
    // Re-running init in a registered directory refreshes THAT project; an
    // explicit `--slug` naming another project is refused rather than
    // registering a second one over the same `.ccteam/`.
    if let Some(existing) = ccteam_core::local_project_at(&paths.root, &target)? {
        if existing.slug != target_slug {
            if slug_was_explicit {
                return Err(anyhow::anyhow!(
                    "{dir} is already project `{existing}`; one directory is one project. \
                     Re-run without `--slug` to refresh it, or remove it first \
                     (`ccteam project rm {existing}`).",
                    dir = target.display(),
                    existing = existing.slug,
                ));
            }
            target_slug = existing.slug;
        }
    }
    // -- 3d. Fail-loud slug collision against config.yaml -----------
    if let Some(existing) = ccteam_core::lookup_project_in_config(&paths.root, &target_slug)? {
        let same_target = std::fs::canonicalize(&existing.path)
            .ok()
            .zip(std::fs::canonicalize(&target).ok())
            .is_some_and(|(a, b)| a == b);
        if !same_target && !opts.force {
            return Err(anyhow::anyhow!(
                "slug `{slug}` is already registered in {config} pointing at {existing}, \
                 but this install would point it at {requested}. Refusing to silently retarget.\n\n\
                 Resolve by either:\n  \
                 - pick a different slug:  `ccteam init --slug <other-name>` (or `--in <other-path>`),\n  \
                 - intentionally retarget: re-run with `--force` (the registry entry will be \
                 rewritten to {requested}).",
                slug = target_slug,
                config = ccteam_core::ccteam_config_path(&paths.root).display(),
                existing = existing.path.display(),
                requested = target.display(),
            ));
        }
    }

    // -- 4. Create / refresh the project (scaffold + owner + config.yaml) ---
    let project_report = install_project_at(paths, &target, &target_slug, &target_team, &opts)?;

    // -- 5. Health check + optional wizard --------------------------
    let bin = current_ccteam_bin().ok();
    let claude = Command::new("claude").arg("--version").output();

    let mut out = String::new();
    out.push_str(&format!(
        "ccteam init — {}\n\n",
        project_report.action_summary()
    ));
    out.push_str(&format!("  target dir       {}\n", target.display()));
    out.push_str(&format!("  slug             {}\n", project_report.slug));
    out.push_str(&format!("  team             {}\n", project_report.team));
    if let Some(owner) = &project_report.owner {
        out.push_str(&format!("  owner            {owner}\n"));
    }
    out.push_str(&format!(
        "  state.json       {} ({})\n",
        target.join(".ccteam").join("state.json").display(),
        project_report.state_action,
    ));
    if project_report.agents_md_scaffolded {
        out.push_str(&format!(
            "  AGENTS.md        {} (placeholder scaffolded)\n",
            target.join("AGENTS.md").display(),
        ));
    }
    if let Some(note) = &project_report.hooks_note {
        out.push_str(&format!(
            "  claude settings  {} ({note})\n",
            target.join(".claude").join("settings.local.json").display(),
        ));
    }
    out.push_str(&format!(
        "  config.yaml      {} (upserted)\n",
        ccteam_core::ccteam_config_path(&paths.root).display(),
    ));

    out.push_str("\nhealth check:\n");
    match &claude {
        Ok(o) if o.status.success() => out.push_str(&format!(
            "  claude   : {}\n",
            String::from_utf8_lossy(&o.stdout).trim()
        )),
        _ => out
            .push_str("  claude   : NOT FOUND on PATH (install: https://claude.com/claude-code)\n"),
    }
    match &bin {
        Some(p) => out.push_str(&format!("  ccteam   : {}\n", p.display())),
        None => out.push_str("  ccteam   : current_exe() failed (binary path unresolved)\n"),
    }

    out.push_str("\nnext:\n");
    out.push_str("  1. install: keep `ccteam` on PATH; `ccteam config` registers the MCP server for Claude + Codex\n");
    out.push_str("  2. init: this project is now initialized\n");
    out.push_str("  3. config: run `ccteam config` to register MCP and set IM credentials\n");
    out.push_str("  4. start: run `ccteam start` to boot the gateway + web console\n");
    out.push_str(
        "  5. cd: send `/cd <project>`; the first message starts a roleless session (reads the project CLAUDE.md/AGENTS.md)\n",
    );
    out.push_str("  role tip: sessions are roleless by default (read project CLAUDE.md/AGENTS.md); install or author work-roles in .claude/agents/<role>.md\n");
    out.push_str("  guide: docs/quickstart.md\n");
    Ok(out)
}

/// Resolve where to install. Priority:
///   1. `--in <path>`  (absolute or relative; created if absent)
///   2. current working directory
///
/// `--slug` only sets the *registered project name*; it never changes
/// the install location (it used to relocate to `<projects_root>/<slug>/`
/// — a drift from the documented "override the derived slug" intent that
/// silently sent users standing in an existing repo to an empty skeleton
/// elsewhere). To create a fresh project under
/// `<projects_root>/<team>-<slug>/`, use `ccteam project new <slug>`.
fn resolve_install_target(opts: &InitOptions) -> Result<std::path::PathBuf> {
    if let Some(p) = &opts.install_in {
        let abs = if p.is_absolute() {
            p.clone()
        } else {
            std::env::current_dir()
                .context("read cwd to resolve --in")?
                .join(p)
        };
        std::fs::create_dir_all(&abs)
            .with_context(|| format!("create --in target {}", abs.display()))?;
        return Ok(abs);
    }
    std::env::current_dir().context("read cwd as install target")
}

/// Outcome of auto-registering the current working directory during `ccteam start`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartProjectOutcome {
    /// Newly registered the directory in `~/.ccteam/config.yaml`.
    Registered {
        slug: String,
        path: std::path::PathBuf,
    },
    /// The directory is already (or lies inside) a registered local project.
    Existing {
        slug: String,
        path: std::path::PathBuf,
    },
    /// The directory is not an auto-registerable project (e.g. `$HOME`, `/`,
    /// temp root, system directory, `$CCTEAM_HOME`, or the ccteam source tree).
    Skipped,
}

/// Auto-register `dir` as a ccteam project when invoked from `ccteam start`.
///
/// Safe & idempotent:
/// - Skips sensitive/non-project locations (`$HOME`, `/`, temp root, system
///   paths, `$CCTEAM_HOME`, and any path inside the ccteam source repository).
/// - If `dir` equals or lies inside an already-registered local project,
///   returns that project without creating a duplicate or nested registration.
/// - Otherwise derives a collision-free slug via `slugify(basename)` and
///   registers through the single [`ccteam_core::create_project`] path.
pub fn ensure_cwd_project_for_start(
    paths: &CcteamPaths,
    dir: &std::path::Path,
) -> Result<StartProjectOutcome> {
    let home = dirs::home_dir();
    ensure_cwd_project_for_start_in(paths, dir, home.as_deref())
}

fn ensure_cwd_project_for_start_in(
    paths: &CcteamPaths,
    dir: &std::path::Path,
    home_dir: Option<&std::path::Path>,
) -> Result<StartProjectOutcome> {
    if !dir.is_dir() {
        return Ok(StartProjectOutcome::Skipped);
    }
    let canonical = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if should_skip_auto_project(paths, &canonical, home_dir) {
        return Ok(StartProjectOutcome::Skipped);
    }

    // Reuse an existing local project when `dir` is that project or a
    // subdirectory inside it (picking the deepest matching root).
    let cfg = ccteam_core::config::load(&paths.root)?;
    let existing = cfg
        .projects
        .into_iter()
        .filter(|entry| entry.host == ccteam_core::LOCAL_HOST)
        .filter_map(|entry| {
            let entry_canon =
                std::fs::canonicalize(&entry.path).unwrap_or_else(|_| entry.path.clone());
            canonical
                .starts_with(&entry_canon)
                .then(|| (entry_canon.components().count(), entry_canon, entry))
        })
        .max_by_key(|(depth, _, _)| *depth);

    if let Some((_, entry_canon, entry)) = existing {
        // Heal missing `.ccteam/state.json` if we are standing at the registered
        // project's own root; leave subdirectories read-only.
        if entry_canon == canonical && !canonical.join(".ccteam").join("state.json").exists() {
            ccteam_core::ensure_ccteam_home(paths)?;
            ccteam_core::create_project(
                paths,
                &ccteam_core::NewProject {
                    slug: &entry.slug,
                    dir: &canonical,
                    team: None,
                    owner: None,
                },
            )?;
        }
        return Ok(StartProjectOutcome::Existing {
            slug: entry.slug,
            path: entry.path,
        });
    }

    ccteam_core::ensure_ccteam_home(paths).context("ensure ~/.ccteam/ home")?;
    let base_name = canonical
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("project");
    let base_slug = ccteam_core::slugify(base_name);
    let slug = ccteam_core::pick_unused_project_slug(&paths.root, &base_slug)?;
    ccteam_core::create_project(
        paths,
        &ccteam_core::NewProject {
            slug: &slug,
            dir: &canonical,
            team: None,
            owner: None,
        },
    )?;
    Ok(StartProjectOutcome::Registered {
        slug,
        path: canonical,
    })
}

fn should_skip_auto_project(
    paths: &CcteamPaths,
    canonical: &std::path::Path,
    home_dir: Option<&std::path::Path>,
) -> bool {
    // Filesystem root (`/`).
    if canonical.parent().is_none() {
        return true;
    }
    // `$HOME` itself or its parent (`/home`, `/Users`).
    if let Some(home) = home_dir.and_then(|h| std::fs::canonicalize(h).ok()) {
        if canonical == home || home.parent().is_some_and(|p| canonical == p) {
            return true;
        }
    }
    // System temp root itself (`/tmp`, `/private/tmp`, `/var/tmp`).
    // Subdirectories inside `/tmp` (e.g. `/tmp/my-app`) are allowed.
    for temp_root in [
        std::env::temp_dir(),
        std::path::PathBuf::from("/tmp"),
        std::path::PathBuf::from("/var/tmp"),
    ] {
        let temp_canon = std::fs::canonicalize(&temp_root).unwrap_or(temp_root);
        if canonical == temp_canon {
            return true;
        }
    }
    // Inside `$CCTEAM_HOME` (state/runtime dir, never a user project).
    let ccteam_home = std::fs::canonicalize(&paths.root).unwrap_or_else(|_| paths.root.clone());
    if canonical.starts_with(&ccteam_home) {
        return true;
    }
    // Inside the ccteam source repository (root or any nested crate/dir).
    if canonical.ancestors().any(is_ccteam_repo) {
        return true;
    }
    // OS / system directories.
    const SYSTEM_PREFIXES: &[&str] = &[
        "/usr",
        "/etc",
        "/bin",
        "/sbin",
        "/lib",
        "/lib64",
        "/boot",
        "/dev",
        "/proc",
        "/sys",
        "/run",
        "/System",
        "/Library",
        "/Applications",
    ];
    if SYSTEM_PREFIXES
        .iter()
        .any(|prefix| canonical.starts_with(std::path::Path::new(prefix)))
    {
        return true;
    }
    // Hidden VCS/state/dependency internals.
    canonical.components().any(|c| {
        matches!(
            c.as_os_str().to_str(),
            Some(".git" | ".ccteam" | "node_modules")
        )
    })
}

/// Heuristic to detect the ccteam source repo so we don't accidentally
/// install ccteam inside ccteam (creates circular hook loops per
/// CLAUDE.md §六).
fn is_ccteam_repo(dir: &std::path::Path) -> bool {
    dir.join("Cargo.toml").is_file() && dir.join("crates").join("ccteam-cli").is_dir()
}

/// Refuse to install at the filesystem root or at `$HOME` — installing
/// there would spam the user's home with a `.ccteam/` + `.claude/`
/// skeleton and register every dotfile-bearing directory as one project.
/// `--force` overrides.
fn refuse_sensitive_install_target(target: &std::path::Path, force: bool) -> Result<()> {
    let canonical = std::fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
    let is_root = canonical.parent().is_none();
    let is_home = dirs::home_dir()
        .and_then(|h| std::fs::canonicalize(&h).ok())
        .is_some_and(|h| h == canonical);
    if (is_root || is_home) && !force {
        return Err(anyhow::anyhow!(
            "refusing to install at {} — this looks like $HOME or the filesystem root.\n\
             Make a subdirectory (`mkdir myapp && cd myapp && ccteam init`) or pass `--force` \
             if you really mean to install here.",
            target.display(),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct ProjectInstallReport {
    slug: String,
    team: String,
    /// The final `ProjectState.owner` after install (newly set by
    /// `--owner`, an override on re-init, or the preserved existing value).
    /// `None` when the project has no owner. Surfaced in the receipt.
    owner: Option<String>,
    fresh: bool,
    state_action: &'static str,
    /// A placeholder `AGENTS.md` was written for an empty project.
    agents_md_scaffolded: bool,
    /// What happened to old ccteam hook entries in
    /// `.claude/settings.local.json` (docs-local issue #212); `None` when
    /// there was nothing to report.
    hooks_note: Option<String>,
}

impl ProjectInstallReport {
    fn action_summary(&self) -> &'static str {
        if self.fresh {
            "fresh install"
        } else {
            "refresh"
        }
    }
}

/// Lay down (or refresh) a ccteam project at `target` — a thin wrapper over
/// [`ccteam_core::create_project`], the single creation path (issue #222).
fn install_project_at(
    paths: &CcteamPaths,
    target: &std::path::Path,
    slug: &str,
    team: &str,
    opts: &InitOptions,
) -> Result<ProjectInstallReport> {
    // v0.8.20 F1: `--owner` stamps `ProjectState.owner` at init. Normalize the
    // raw value (bare → `user:`; `:`-bearing → verbatim) once. Light,
    // non-blocking validation: an unknown `user:<tenant>` warns on stderr but is
    // still written (the tenant may be created later). Override-on-reinit needs
    // no `--force`.
    let requested_owner = opts.owner.as_deref().and_then(normalize_owner);
    if let Some(owner) = &requested_owner {
        if let Some(tenant_id) = owner.strip_prefix("user:") {
            if tenant_id != "web-api"
                && ccteam_core::tenants::TenantRegistry::load(&paths.users_dir())
                    .by_id(tenant_id)
                    .is_none()
            {
                eprintln!(
                    "warning: --owner {owner} references no known tenant in {}; writing it anyway",
                    paths.users_dir().display(),
                );
            }
        }
    }

    // A refresh keeps the recorded team unless `--force` or an explicit team.
    let team = (opts.force || opts.team.is_some()).then_some(team);
    let created = ccteam_core::create_project(
        paths,
        &ccteam_core::NewProject {
            slug,
            dir: target,
            team,
            owner: requested_owner.as_deref(),
        },
    )?;

    // docs-local issue #212 — re-running `ccteam init` is how an existing
    // project sheds the Claude Code hooks earlier ccteam versions wrote;
    // `create_project` ran the scrub, this only reports it. A user file that is
    // not valid JSON is left alone and noted, never fatal.
    let hooks_note = created.settings_scrub.as_ref().and_then(scrub_note);

    Ok(ProjectInstallReport {
        slug: slug.to_string(),
        team: created.team,
        owner: created.owner,
        fresh: created.fresh,
        state_action: if created.fresh {
            "created"
        } else {
            "refreshed"
        },
        agents_md_scaffolded: created.agents_md_scaffolded,
        hooks_note,
    })
}

/// One receipt note for an init-time [`ccteam_core::remove_ccteam_hooks`] run.
fn scrub_note(report: &ccteam_core::CcteamHookScrubReport) -> Option<String> {
    use ccteam_core::CcteamHookScrubAction as A;
    match &report.action {
        A::Removed { entries } | A::RemovedNowEmpty { entries } => Some(format!(
            "stripped {entries} retired ccteam entr{}",
            if *entries == 1 { "y" } else { "ies" }
        )),
        A::Unreadable { error } => Some(format!("left untouched: cannot read it — {error}")),
        A::Unparseable { error } => Some(format!("left untouched: not valid JSON — {error}")),
        A::NotFound | A::NoChangeNeeded | A::WouldRemove { .. } => None,
    }
}

/// Normalize a raw `--owner` value (`ccteam init --owner`) into the
/// `ProjectState.owner` convention. A value already containing `:` is taken
/// verbatim (`user:u123`, `telegram:456`); a bare value is scoped to the
/// per-user identity namespace (`alice` → `user:alice`). Whitespace-only ⇒ `None`.
fn normalize_owner(raw: &str) -> Option<String> {
    let v = raw.trim();
    if v.is_empty() {
        None
    } else if v.contains(':') {
        Some(v.to_string())
    } else {
        Some(format!("user:{v}"))
    }
}

/// `ccteam ls`. Returns either a human table or the interfaces.md §10.3
/// JSON shape (a single string, not printed — caller decides).
pub fn run_ls(paths: &CcteamPaths, format: OutputFormat) -> Result<String> {
    let projects = collect_projects(paths)?;
    let daemon_up = ccteam_core::daemon::daemon_reachable(paths);
    Ok(match format {
        OutputFormat::Text => render_ls_text(paths, &projects, daemon_up),
        OutputFormat::Json => render_ls_json(paths, &projects, daemon_up)?,
    })
}

/// `ccteam show <slug>`. Renders the full project view per
/// interfaces.md §10.3 (json) or a human-readable summary (text).
///
/// Cost figures come from `cost_summary` (progress.jsonl plus live
/// claude state.json) instead of the retired `state.cost_used_usd`
/// accumulator. The old `cost used: $X.XX` line is replaced with
/// `cost (24h)` plus `cost (active)` so the user sees both windowed
/// spend and what's burning right now.
pub fn run_show(paths: &CcteamPaths, slug: &str, format: OutputFormat) -> Result<String> {
    let state_path = paths.project_state(slug);
    if !state_path.exists() {
        bail!("project not found: {slug}");
    }
    let state = ProjectState::load(&state_path)?;
    let recent = collect_recent_events(paths, slug, 50)?;
    let artifacts = collect_artifacts(paths, slug);
    let progress_path = paths.progress_jsonl(slug);
    let cost = cost_summary(slug, &progress_path, paths)?;
    let sessions = ccteam_core::active_sessions(slug, paths).unwrap_or_default();

    Ok(match format {
        OutputFormat::Text => render_show_text(&state, &cost, &recent, &artifacts, &sessions),
        OutputFormat::Json => render_show_json(&state, &cost, &recent, &artifacts, &sessions)?,
    })
}

/// Run a future to completion on a throwaway current-thread runtime, for the
/// synchronous CLI entry points that need one async call.
fn block_on_async<F: std::future::Future>(fut: F) -> Result<F::Output> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("build tokio runtime")?;
    Ok(rt.block_on(fut))
}

/// Best-effort: tell a running daemon to reload IM channels from the
/// freshly-saved `credentials.json` over its mcp.sock (`ccteam/reload`). This
/// makes `ccteam config` take effect WITHOUT a daemon restart or any agent-
/// session restart. Entirely best-effort: a down daemon (no socket) or a send
/// error is swallowed — the "ccteam start will pick these up" message still
/// applies, so the config command MUST NOT fail when this can't be delivered.
fn notify_daemon_im_reload() {
    let Ok(paths) = ccteam_core::CcteamPaths::from_env() else {
        return;
    };
    let socket = ccteam_core::daemon_socket_path(&paths);
    let req = serde_json::json!({"jsonrpc":"2.0","id":1,"method":"ccteam/reload"});
    let _ = block_on_async(crate::mcp_serve::forward_to_socket(&socket, &req));
}

/// `ccteam session ls` — read-only snapshot of gateway chat-mode bot sessions.
///
/// The row source is the daemon's **persisted** session records (sid ·
/// project · role · vendor · permission_mode) via
/// [`ccteam_im::gateway::tracked_chat_sessions`]. A tracked record means the
/// daemon owns the session, so it shows **live** whenever the daemon is up.
/// Never spawns or kills.
pub fn run_sessions() -> Result<()> {
    let paths = CcteamPaths::from_env()?;
    let daemon_up = ccteam_core::daemon::daemon_reachable(&paths);

    // A missing / unreadable registry is non-fatal: no tracked rows.
    let tracked = ccteam_im::gateway::tracked_chat_sessions(&paths.root).unwrap_or_default();

    print!("{}", render_sessions_table(&tracked, daemon_up));
    Ok(())
}

/// `s<N>` → `N` for a recency-tiebreak sort; a malformed sid (no number)
/// sorts last (`u64::MAX`).
/// Mirrors `ccteam-im`'s private `gateway::session_index` (not exported —
/// this CLI-side copy is tiny and each call site is deterministic).
fn numeric_sid(sid: &str) -> u64 {
    sid.strip_prefix('s')
        .and_then(|n| n.parse::<u64>().ok())
        .unwrap_or(u64::MAX)
}

/// `Some(rfc3339)` → `"<age> ago"`; `None`/unparseable → `"-"` (never
/// fabricates an age for a row with no `meta.json` backing).
fn format_last_active(raw: &str) -> String {
    match parse_rfc3339_age_secs(raw) {
        Some(secs) => format!("{} ago", humanize_secs_local(secs)),
        None => "-".to_string(),
    }
}

/// Pure renderer for `ccteam session ls` (testable without a daemon / terminal).
///
/// `tracked` = persisted gateway session records (each shows **live** when the
/// daemon is up, else `registered (daemon down)`). Columns: SLUG · SID · ROLE
/// · TITLE · VENDOR · LAST ACTIVE · STATUS.
///
/// Rows sort by `last_active` desc (numeric sid desc tiebreak for
/// equal/missing `last_active`), so the CLI view reads recency-first like the
/// IM `/sessions` and REST session list.
fn render_sessions_table(
    tracked: &[ccteam_im::gateway::TrackedSessionRow],
    daemon_up: bool,
) -> String {
    struct Row {
        slug: String,
        sid: String,
        role: String,
        // v0.8.22 P1 — user-facing session title (session-title system);
        // `"-"` when the session has none yet (fallback: the ROLE column
        // alongside it already carries the role/sid identity as today).
        title: String,
        vendor: String,
        status: String,
        last_active: String,
    }

    let tracked_status = if daemon_up {
        "live"
    } else {
        "registered (daemon down)"
    };

    let mut rows: Vec<Row> = tracked
        .iter()
        .map(|r| Row {
            slug: r.project.clone(),
            sid: r.sid.clone(),
            role: r.role.clone(),
            title: r
                .title
                .as_deref()
                .filter(|t| !t.is_empty())
                .unwrap_or("-")
                .to_string(),
            vendor: r.vendor.clone(),
            status: tracked_status.to_string(),
            last_active: r.last_active.clone(),
        })
        .collect();

    rows.sort_by(|a, b| {
        b.last_active
            .cmp(&a.last_active)
            .then_with(|| numeric_sid(&b.sid).cmp(&numeric_sid(&a.sid)))
    });

    if rows.is_empty() {
        let mut out = String::new();
        out.push_str("no chat sessions.\n");
        out.push_str(
            "  Gateway chat sessions appear here once a bot is spawned \
             (e.g. via Telegram `/new`).\n",
        );
        return out;
    }

    // Column widths mirror the existing `w_sid` algorithm (header-floor max).
    let w_slug = rows.iter().map(|r| r.slug.len()).max().unwrap_or(0).max(4);
    let w_sid = rows.iter().map(|r| r.sid.len()).max().unwrap_or(0).max(3);
    let w_role = rows.iter().map(|r| r.role.len()).max().unwrap_or(0).max(4);
    let w_title = rows.iter().map(|r| r.title.len()).max().unwrap_or(0).max(5);
    let w_vendor = rows
        .iter()
        .map(|r| r.vendor.len())
        .max()
        .unwrap_or(0)
        .max(6);
    let last_active_display: Vec<String> = rows
        .iter()
        .map(|r| format_last_active(&r.last_active))
        .collect();
    let w_last_active = last_active_display
        .iter()
        .map(|s| s.len())
        .max()
        .unwrap_or(0)
        .max(11); // "LAST ACTIVE".len()

    let mut out = String::new();
    let header = format!(
        "{:<w_slug$}  {:<w_sid$}  {:<w_role$}  {:<w_title$}  {:<w_vendor$}  {:<w_last_active$}  STATUS",
        "SLUG", "SID", "ROLE", "TITLE", "VENDOR", "LAST ACTIVE"
    );
    out.push_str(header.trim_end());
    out.push('\n');
    for (r, last_active) in rows.iter().zip(last_active_display.iter()) {
        let line = format!(
            "{:<w_slug$}  {:<w_sid$}  {:<w_role$}  {:<w_title$}  {:<w_vendor$}  {:<w_last_active$}  {}",
            r.slug, r.sid, r.role, r.title, r.vendor, last_active, r.status,
        );
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

/// `ccteam progress <slug>`. With `tail = false`, returns the entire
/// progress.jsonl as text. With `tail = true`, reads + writes to
/// stdout in a polling loop until Ctrl-C.
pub fn run_progress(paths: &CcteamPaths, slug: &str, tail: bool) -> Result<()> {
    use std::io::Write;
    let path = paths.progress_jsonl(slug);
    if !path.exists() {
        bail!("no progress.jsonl yet for {slug}: {}", path.display());
    }
    let mut stdout = std::io::stdout().lock();
    let initial =
        std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    stdout.write_all(initial.as_bytes())?;
    if !tail {
        return Ok(());
    }
    let mut seen = initial.len() as u64;
    loop {
        std::thread::sleep(std::time::Duration::from_millis(500));
        let meta = match std::fs::metadata(&path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if meta.len() <= seen {
            continue;
        }
        use std::io::{Read, Seek, SeekFrom};
        let mut f = std::fs::File::open(&path)?;
        f.seek(SeekFrom::Start(seen))?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf)?;
        stdout.write_all(&buf)?;
        stdout.flush()?;
        seen = meta.len();
    }
}

/// `ccteam doctor` flags. The bare invocation runs the full readiness
/// checkup (`doctor::run_readiness_checkup`); `--verify-mcp` is the one
/// CI-oriented invariant (the MCP tool-surface / STUB self-check). The
/// hidden fossil migration/repair flags from older ccteam versions were
/// removed — pre-v1.0 = no back-compat shims. (Setup actions — MCP
/// register, IM token, prefs — live in `ccteam config`.)
#[derive(Debug, Clone, Default)]
pub struct DoctorOptions {
    /// Assert the MCP tool surface is fully wired. `main::run_doctor`
    /// short-circuits to `run_verify_mcp`, which counts active + STUB
    /// tools (`mcp_tool_groups::STUB_TOOLS`) and exits 1 when any STUB is
    /// found.
    pub verify_mcp: bool,
    /// Pair with `verify_mcp = true` to emit a single pretty-printed
    /// JSON object on stdout instead of the human-friendly text report.
    /// Ignored when `verify_mcp == false`.
    pub verify_mcp_json: bool,
    /// Repair corrupt progress journals after preserving byte-exact backups.
    pub repair_progress: bool,
}

fn render_install_mcp_report() -> Result<String> {
    // ccteam is a pure CLI (not a vendor plugin), so `ccteam config` is the
    // MCP installer for ALL vendors with a native MCP config (vendor symmetry
    // — any vendor's main session can orchestrate): Claude (`~/.claude.json`),
    // Codex (`~/.codex/config.toml`), Grok (`~/.grok/config.toml`), OpenCode
    // (`~/.config/opencode/opencode.json`), Kimi (`~/.kimi-code/mcp.json`),
    // Antigravity (`~/.gemini/config/mcp_config.json`).
    let registered = [
        ("Claude", crate::mcp_serve::install_mcp()?),
        ("Codex", crate::mcp_serve::install_codex_mcp()?),
        ("Grok", crate::mcp_serve::install_grok_mcp()?),
        ("OpenCode", crate::mcp_serve::install_opencode_mcp()?),
        ("Kimi", crate::mcp_serve::install_kimi_mcp()?),
        ("Antigravity", crate::mcp_serve::install_agy_mcp()?),
    ];
    Ok(render_install_mcp_body(&registered))
}

/// Pure renderer for the `config mcp` report body, split out from the
/// vendor-config writes so it stays unit-testable without touching the real
/// configs. One `(label, config path)` row per registered vendor, in order —
/// a slice, so the next vendor is a row at the call site and not another
/// positional parameter. The `tools surface` line interpolates the live tool
/// count from the same `tool_definitions()` source `run_verify_mcp`
/// introspects — never hard-code it, or the number drifts (it was stuck at
/// "9" while the surface grew to 27).
fn render_install_mcp_body(registered: &[(&str, std::path::PathBuf)]) -> String {
    let labels: Vec<&str> = registered.iter().map(|(label, _)| *label).collect();
    let mut out = format!(
        "ccteam config: register MCP server ({})\n\n",
        labels.join(" + ")
    );
    let width = labels.iter().map(|l| l.len()).max().unwrap_or(0);
    for (label, path) in registered {
        out.push_str(&format!(
            "  registered ccteam MCP server for {label:<width$} in {}\n",
            path.display()
        ));
    }
    for spec in ccteam_core::host_registry::AGENT_PROBE_SPECS
        .iter()
        .filter(|spec| !spec.tool_surface.uses_native_mcp_config())
    {
        if let Some(notice) = spec.tool_surface_notice() {
            out.push_str(&format!("  {} config unchanged: {notice}\n", spec.vendor));
        }
    }
    let total_tools = run_verify_mcp().total_tools;
    out.push_str(&format!("  tools surface : {total_tools}\n"));
    out.push('\n');
    out.push_str(
        "open a new claude / codex session to pick up the change; existing claude sessions need /reload-mcp.\n",
    );
    out
}

/// Outcome of `ccteam doctor --verify-mcp`. Counts the MCP tool surface
/// registered by `mcp_serve::tool_definitions()` and cross-checks against
/// the `STUB_TOOLS` allow-list declared in `mcp_tool_groups`.
/// `unexpected_stubs` is the set difference between live STUBs and the
/// allow-list (today the allow-list is empty so any STUB is unexpected);
/// `ok()` returns false when that set is non-empty.
#[derive(Debug, Clone)]
pub struct VerifyMcpReport {
    /// Total number of MCP tools registered by `tool_definitions()`.
    pub total_tools: usize,
    /// Number of tools classified as STUB (name appears in
    /// `mcp_tool_groups::STUB_TOOLS`).
    pub stub_count: usize,
    /// Number of tools with a real dispatch (= total - stub_count).
    pub active_count: usize,
    /// Sorted, full tool names (e.g. `agent_read`) for the
    /// human-readable + JSON reports.
    pub tool_list: Vec<String>,
    /// Per-group counts (`workflow` → 15, `chat` → 8, ...). Sorted by
    /// group name for deterministic output.
    pub per_group: std::collections::BTreeMap<String, GroupStats>,
    /// STUB tool names that are NOT in the `STUB_TOOLS` allow-list.
    /// Empty in a clean build; non-empty → exit code 1.
    pub unexpected_stubs: Vec<String>,
}

/// Per-group active/stub split used by `VerifyMcpReport`.
#[derive(Debug, Clone)]
pub struct GroupStats {
    pub active: usize,
    pub stub: usize,
}

impl VerifyMcpReport {
    /// True when every registered tool has a real dispatch — i.e. the
    /// allow-list and the live STUB set agree. CI uses this to decide
    /// the exit code (`true` → 0, `false` → 1).
    pub fn ok(&self) -> bool {
        self.unexpected_stubs.is_empty()
    }

    /// Human-readable report (default). Mirrors the layout in
    /// `docs/versions/v0-6-6/prd.md` §F171 Sub-3.
    pub fn render_text(&self) -> String {
        let mut out = String::new();
        out.push_str("MCP tool surface verification (V0.6.6 F171)\n");
        out.push_str("===\n");
        out.push_str(&format!("total tools:    {}\n", self.total_tools));
        out.push_str(&format!("active:         {}\n", self.active_count));
        out.push_str(&format!("stubs:          {}\n", self.stub_count));
        out.push_str("\nper-group breakdown:\n");
        for (group, stats) in &self.per_group {
            out.push_str(&format!(
                "  {:<12} {} active / {} stub\n",
                format!("{group}:"),
                stats.active,
                stats.stub
            ));
        }
        if !self.unexpected_stubs.is_empty() {
            out.push_str("\nunexpected STUBs (not in mcp_tool_groups::STUB_TOOLS):\n");
            for name in &self.unexpected_stubs {
                out.push_str(&format!("  - {name}\n"));
            }
        }
        out.push('\n');
        if self.ok() {
            out.push_str(&format!(
                "verdict: PASS — all {} tools live, no production STUBs.\n",
                self.total_tools
            ));
        } else {
            out.push_str(&format!(
                "verdict: FAIL — {} unexpected STUB(s) registered.\n",
                self.unexpected_stubs.len()
            ));
        }
        out
    }

    /// Single pretty-printed JSON object (trailing newline) for
    /// machine-readable callers (CI, `jq`-driven scripts). Hand-built
    /// via `serde_json::json!` so the report type does not need a
    /// `serde::Serialize` derive (ccteam-cli does not depend on the
    /// `serde` crate directly).
    pub fn render_json(&self) -> String {
        let per_group: Map<String, Value> = self
            .per_group
            .iter()
            .map(|(g, s)| (g.clone(), json!({ "active": s.active, "stub": s.stub })))
            .collect();
        let body = json!({
            "ok": self.ok(),
            "total_tools": self.total_tools,
            "active_count": self.active_count,
            "stub_count": self.stub_count,
            "tool_list": self.tool_list,
            "per_group": Value::Object(per_group),
            "unexpected_stubs": self.unexpected_stubs,
        });
        let mut s = serde_json::to_string_pretty(&body).unwrap_or_else(|_| "{}".into());
        s.push('\n');
        s
    }
}

/// Compute the report by introspecting
/// `ccteam_im::mcp::tool_definitions()` (single source of truth for the
/// registered MCP tool surface) and cross-checking against
/// `ccteam_im::mcp::STUB_TOOLS`.
pub fn run_verify_mcp() -> VerifyMcpReport {
    // SoT after v0.9 T3: `ccteam_im::mcp::tool_definitions` (via thin cli wrap).
    let tools = crate::mcp_serve::tool_definitions();
    let mut names: Vec<String> = tools
        .iter()
        .filter_map(|t| t.get("name").and_then(|v| v.as_str()).map(String::from))
        .collect();
    names.sort();

    let stub_set: std::collections::HashSet<&str> =
        crate::mcp_tool_groups::STUB_TOOLS.iter().copied().collect();

    let stub_count = names
        .iter()
        .filter(|n| stub_set.contains(n.as_str()))
        .count();
    let active_count = names.len().saturating_sub(stub_count);

    // Per-group split. Tools whose `group_for_tool` returns `None` are
    // bucketed under "other" so a typo in a new tool name still shows
    // up in the report rather than silently disappearing.
    let mut per_group: std::collections::BTreeMap<String, GroupStats> =
        std::collections::BTreeMap::new();
    for name in &names {
        let group = match crate::mcp_tool_groups::group_for_tool(name) {
            Some(g) => g.as_str().to_string(),
            None => "other".to_string(),
        };
        let entry = per_group
            .entry(group)
            .or_insert(GroupStats { active: 0, stub: 0 });
        if stub_set.contains(name.as_str()) {
            entry.stub += 1;
        } else {
            entry.active += 1;
        }
    }

    // Unexpected STUBs = live STUBs not in the allow-list. Today the
    // allow-list is empty so this equals the full live STUB set; the
    // indirection lets a future PR park a known-stub under the
    // allow-list without forcing CI red.
    let unexpected_stubs: Vec<String> = names
        .iter()
        .filter(|n| stub_set.contains(n.as_str()))
        .cloned()
        .collect();

    VerifyMcpReport {
        total_tools: names.len(),
        stub_count,
        active_count,
        tool_list: names,
        per_group,
        unexpected_stubs,
    }
}

/// Collect every `.md` artifact under `<project>/.ccteam/` so non-dev
/// teams (e.g. product-research with `verdict.md` / `rationale.md` /
/// `next-steps.md` / `brief.md` / `market-survey.md`) get listed in
/// `ccteam show <slug> --format json` without ccteam-cli holding a
/// per-team artifact whitelist (F8 fix, 2026-05-07).
///
/// Key = file stem with `-` → `_` (e.g. `plan-eng.md` → `plan_eng`)
/// so existing JSON consumers (the meta-agent dispatch tree, the
/// ccteam-control skill) keep working without a schema migration.
/// Sub-directories under `.ccteam/` (e.g. `outbox/`, `inbox/`) are
/// not enumerated — those have dedicated views.
///
/// `auto-loop.state.md` is the orchestrator's runtime state file
/// (formerly `fix-loop.state.md`); excluded from artifact reporting.
fn collect_artifacts(paths: &CcteamPaths, slug: &str) -> Map<String, Value> {
    let mut m = Map::new();
    let ccteam_dir = paths.project_ccteam_dir(slug);
    let Ok(entries) = std::fs::read_dir(&ccteam_dir) else {
        return m;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !name.ends_with(".md") {
            continue;
        }
        // Skip orchestrator-internal runtime state files.
        if name == "auto-loop.state.md" || name == "fix-loop.state.md" {
            continue;
        }
        let stem = name.trim_end_matches(".md");
        let key = stem.replace('-', "_");
        m.insert(key, Value::String(format!(".ccteam/{name}")));
    }
    m
}

fn render_ls_text(paths: &CcteamPaths, projects: &[ProjectSummary], daemon_up: bool) -> String {
    let mut out = String::new();
    // F27 — daemon health one-liner, always emitted (even on the
    // empty-projects path) so users can disambiguate "no projects" from
    // "daemon never came up".
    out.push_str(&format!(
        "daemon: {}\n",
        if daemon_up { "up" } else { "down" }
    ));
    if projects.is_empty() {
        out.push_str(
            "(no projects under ~/projects/. start one with `ccteam project new <slug>`, e.g. `ccteam project new demo`.)\n",
        );
        return out;
    }
    out.push_str("SLUG                                     COST(24H)   AGE\n");
    for p in projects {
        // V0.4.6 F91 — cost column sources cost_24h_usd from
        // progress.jsonl (best-effort; failure → $0.00 — fresh
        // projects with no progress events show $0.00, same shape
        // as pre-F91 `state.cost_used_usd == 0.0`).
        let cost_24h = cost_summary(&p.state.slug, &paths.progress_jsonl(&p.state.slug), paths)
            .map(|c| c.cost_24h_usd)
            .unwrap_or(0.0);
        out.push_str(&format!(
            "{:<40} ${:<10.2} {}s\n",
            truncate(&p.state.slug, 40),
            cost_24h,
            p.age_seconds,
        ));
    }
    out
}

/// `current_phase` is empty between project creation and the first dispatch;
/// surface that as `pending` in the detailed `show` view.
fn display_phase(phase: &str) -> &str {
    if phase.is_empty() {
        "pending"
    } else {
        phase
    }
}

fn render_ls_json(
    paths: &CcteamPaths,
    projects: &[ProjectSummary],
    daemon_up: bool,
) -> Result<String> {
    let active_count = 0usize;
    let arr: Vec<Value> = projects
        .iter()
        .map(|p| {
            // V0.4.6 F91 — JSON shape preserves the `cost_used_usd`
            // key for callers (MCP / scripts) but populates it from
            // `cost_24h_usd` so the number tracks reality. The legacy
            // serde field still reads as the frozen pre-F91 value if
            // anything in the JSON pipeline needs to differentiate.
            let cost_summary =
                cost_summary(&p.state.slug, &paths.progress_jsonl(&p.state.slug), paths)
                    .unwrap_or_default();
            let last_event =
                ccteam_core::progress::last_event(&paths.progress_jsonl(&p.state.slug))
                    .ok()
                    .flatten();
            let stall = stall_level(last_event.as_ref(), p.stall_silent_seconds);
            json!({
                "slug": p.state.slug,
                "cost_used_usd": cost_summary.cost_24h_usd,
                "cost_24h_usd": cost_summary.cost_24h_usd,
                "cost_active_usd": cost_summary.cost_active_usd,
                "cost_total_usd": cost_summary.cost_total_usd,
                "context_tokens_used": p.state.context_tokens_used,
                "user_attached": p.state.user_attached,
                "age_seconds": p.age_seconds,
                "last_event_ts": p
                    .state
                    .last_progress_event_at
                    .map(|t| t.to_rfc3339()),
                "stall_level": stall,
            })
        })
        .collect();
    let v = json!({
        "projects": arr,
        // `running` is a real bool driven by MCP socket reachability so
        // meta-agent / MCP consumers can gate writes on daemon liveness
        // without trusting a stale side file.
        "orchestrator": {
            "running": daemon_up,
            "active_count": active_count,
            "max_concurrent": 1,
        }
    });
    Ok(serde_json::to_string_pretty(&v)?)
}

fn parse_rfc3339_age_secs(ts: &str) -> Option<u64> {
    let dt = chrono::DateTime::parse_from_rfc3339(ts).ok()?;
    let now = chrono::Utc::now();
    let secs = now
        .signed_duration_since(dt.with_timezone(&chrono::Utc))
        .num_seconds();
    if secs < 0 {
        Some(0)
    } else {
        Some(secs as u64)
    }
}

fn humanize_secs_local(s: u64) -> String {
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m", s / 60)
    } else if s < 86400 {
        format!("{}h", s / 3600)
    } else {
        format!("{}d", s / 86400)
    }
}

fn render_show_text(
    state: &ProjectState,
    cost: &ccteam_core::CostSummary,
    recent: &[Value],
    artifacts: &Map<String, Value>,
    sessions: &[ccteam_core::ActiveSessionInfo],
) -> String {
    let mut out = String::new();
    out.push_str(&format!("# {}\n\n", state.slug));
    out.push_str(&format!(
        "current phase  : {}\n",
        display_phase(&state.current_phase)
    ));
    // V0.4.6 F91 — cost(24h) sums every `agent_done.cost_usd` in the
    // last 24h; cost(active) live-reads each open session's
    // `~/.claude/jobs/<id>/state.json::cost_usd_total`. The pre-F91
    // `cost used: $X.XX` line (sourced from the now-frozen
    // `state.cost_used_usd`) is removed.
    out.push_str(&format!(
        "cost (24h)     : ${:.2}  ({} sessions)\n",
        cost.cost_24h_usd, cost.session_count_24h,
    ));
    out.push_str(&format!(
        "cost (active)  : ${:.2}  ({} running)\n",
        cost.cost_active_usd, cost.session_count_active,
    ));
    out.push_str(&format!("cost (total)   : ${:.2}\n", cost.cost_total_usd));
    out.push_str(&format!(
        "context tokens : {} ({} resets)\n",
        state.context_tokens_used, state.context_reset_count
    ));
    out.push_str(&format!(
        "fix cycle      : {}\n",
        state.auto_loop_cycle_count
    ));
    out.push_str("\nphase history:\n");
    if state.phase_history.is_empty() {
        out.push_str("  (empty)\n");
    } else {
        for h in &state.phase_history {
            out.push_str(&format!("  - {} ({})\n", h.phase, h.status));
        }
    }
    out.push_str("\nartifacts:\n");
    if artifacts.is_empty() {
        out.push_str("  (none yet)\n");
    } else {
        for (k, v) in artifacts {
            out.push_str(&format!("  {:<18} {}\n", k, v.as_str().unwrap_or("<?>")));
        }
    }

    out.push_str(&format!("\nactive sessions ({}):\n", sessions.len()));
    if sessions.is_empty() {
        out.push_str("  (none running)\n");
    } else {
        for s in sessions {
            let model = s.model.as_deref().unwrap_or("—");
            let ctx = s
                .context_remaining_pct
                .map(|p| format!("ctx {:>3.0}%", p))
                .unwrap_or_else(|| "ctx   —".into());
            let age = parse_rfc3339_age_secs(&s.started_at)
                .map(humanize_secs_local)
                .unwrap_or_else(|| "?".into());
            let short_job = s
                .job_id
                .as_deref()
                .map(|j| j.chars().take(8).collect::<String>())
                .unwrap_or_else(|| "—".into());
            out.push_str(&format!(
                "  {:<10}  {:<8}  {:<22}  {}  ${:>6.2}  {} ago\n",
                s.role, short_job, model, ctx, s.cost_usd, age
            ));
        }
        out.push_str("\n  tip: `claude attach <id>` to take over a session live\n");
    }

    out.push_str(&format!("\nrecent events ({}):\n", recent.len()));
    for e in recent {
        let ts = e.get("ts").and_then(|s| s.as_str()).unwrap_or("???");
        let event = e.get("event").and_then(|s| s.as_str()).unwrap_or("?");
        out.push_str(&format!("  {ts}  {event}\n"));
    }
    out
}

fn render_show_json(
    state: &ProjectState,
    cost: &ccteam_core::CostSummary,
    recent: &[Value],
    artifacts: &Map<String, Value>,
    sessions: &[ccteam_core::ActiveSessionInfo],
) -> Result<String> {
    let v = json!({
        "state": serde_json::to_value(state)?,
        "phase_history": serde_json::to_value(&state.phase_history)?,
        "cost": serde_json::to_value(cost)?,
        "recent_events": recent,
        "artifacts": Value::Object(artifacts.clone()),
        "active_sessions": serde_json::to_value(sessions)?,
        "stall": {
            "level": "ok",
            "silent_seconds": 0,
        },
        "recommendations": Value::Array(Vec::new()),
    });
    Ok(serde_json::to_string_pretty(&v)?)
}

pub(crate) fn stall_level(last_event: Option<&Value>, silent_s: u64) -> &'static str {
    ccteam_core::stall::classify_progress_stall(last_event, silent_s).level
}

/// Collapse the `stall_level` tiers into the short verdict word the
/// `ccteam status` project rows print, so the operator reads "STUCK"
/// instead of decoding raw silence seconds. `escalate`/`suspicious`
/// both surface as `STUCK` (silent long enough to warrant a takeover),
/// `warn` stays `warn`, everything else is `OK`.
#[cfg(test)]
pub(crate) fn stall_verdict(last_event: Option<&Value>, silent_s: u64) -> &'static str {
    ccteam_core::stall::classify_progress_stall(last_event, silent_s).verdict
}

/// One terse attention line for a stuck/stale session: the fact plus the
/// direct web-chat path (no repeated boilerplate — the `attention:` section
/// header carries the "go look" meaning). Idle sessions never earn one
/// (resume-by-sid: idle is the normal resting state).
pub(crate) fn stall_takeover_hint_for_session(
    slug: &str,
    sid: &str,
    activity: &str,
    silent: &str,
) -> String {
    format!("{slug} {sid} {activity} {silent} → /chat/s/{sid}")
}

fn truncate(s: &str, n: usize) -> &str {
    if s.len() <= n {
        s
    } else {
        let mut end = n;
        while !s.is_char_boundary(end) && end > 0 {
            end -= 1;
        }
        &s[..end]
    }
}

/// Knobs forwarded by the `ccteam web` clap struct → axum scaffold.
/// Mirrors `ccteam_web::ServeOpts` 1:1 except `bind` is still a string
/// here (parsed in `run_web`).
#[derive(Debug, Clone)]
pub struct WebOptions {
    pub bind: String,
    pub dsh_bind: Option<String>,
    pub no_auth: bool,
    pub token_file: Option<std::path::PathBuf>,
}

/// `ccteam web --bind <addr>` entry. Translates clap-side string +
/// flags into `ccteam_web::ServeOpts`, then drives a current-thread
/// tokio runtime to `serve(opts)` — the same one-runtime-per-command shape
/// every other long-running `internal` subcommand uses.
pub fn run_web(opts: WebOptions) -> Result<()> {
    use std::net::SocketAddr;

    let bind: SocketAddr = opts
        .bind
        .parse()
        .with_context(|| format!("parse --bind `{}` as SocketAddr", opts.bind))?;
    let dsh_web_bind = match opts.dsh_bind.as_deref() {
        Some(value) if value.eq_ignore_ascii_case("off") => None,
        Some(value) => Some(
            value
                .parse()
                .with_context(|| format!("parse --dsh-web-bind `{value}` as SocketAddr"))?,
        ),
        None => Some(crate::daemon_cli::default_dsh_web_bind(bind)?),
    };
    let serve_opts = ccteam_web::ServeOpts {
        bind,
        no_auth: opts.no_auth,
        token_file: opts.token_file,
        dsh_web_bind,
        // Production CLI path keeps the 5 s Ctrl-C window so an
        // operator who passes `--no-auth` on a non-loopback bind has
        // a chance to abort before the LAN-RCE surface goes live.
        no_auth_grace_secs: Some(5),
        build: crate::build_commit(),
        // Standalone `ccteam internal web` shares the home but is not the
        // daemon; publishing would point `daemon status` at this process.
        publish_endpoint: false,
        bound: None,
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("build tokio runtime for ccteam web")?;
    runtime.block_on(ccteam_web::serve(serve_opts))
}

/// Per-slug unroster trigger file. `ccteam remove` writes here; the
/// daemon's `poll_unroster_triggers` task picks it up within 250ms
/// and calls `unroster_project(CancelReason::Removed)`.
///
/// Convention mirrors `shutdown_trigger_path()` in main.rs: per-user
/// namespace under `/tmp` keeps multi-operator hosts safe.
pub(crate) fn unroster_trigger_path(slug: &str) -> std::path::PathBuf {
    let user = std::env::var("USER").unwrap_or_else(|_| "ccteam".into());
    std::path::PathBuf::from("/tmp").join(format!("ccteam-{user}.unroster.{slug}"))
}

/// Options for `ccteam remove <slug>`.
#[derive(Debug, Clone, Default)]
pub struct RemoveOptions {
    /// Also remove `<project>/.ccteam/` and scrub old ccteam hook entries.
    /// User roles, project instructions, business code and `.env` stay intact.
    pub purge: bool,
    /// Print every step that *would* run, but don't touch filesystem
    /// / config / daemon.
    pub dry_run: bool,
    /// Skip the CLAUDE.md §三 "永不主动 kill 长 session" refusal gate.
    pub force: bool,
}

/// Structured result of `run_remove`. Returned so MCP callers (a
/// future `tool_remove` wire) can branch on the success shape; the CLI
/// just `Display`s the text rendering.
#[derive(Debug, Clone, Default)]
pub struct RemoveReport {
    pub slug: String,
    pub purge: bool,
    pub dry_run: bool,
    pub forced: bool,
    /// One-line entries describing each step that ran (or would run
    /// under `--dry-run`). Surface order matches execution order so
    /// users see the same shape with and without `--dry-run`.
    pub steps: Vec<String>,
    /// Set when the refusal gate fired (and `--force` was not passed).
    /// `--dry-run` still reports the refusal so users can rehearse.
    pub refusal: Option<ccteam_core::ActiveSessionRefusal>,
}

impl std::fmt::Display for RemoveReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mode = if self.dry_run { "[dry-run] " } else { "" };
        writeln!(
            f,
            "ccteam remove {}{}{}{}",
            mode,
            self.slug,
            if self.purge { " --purge" } else { "" },
            if self.forced { " --force" } else { "" }
        )?;
        for step in &self.steps {
            writeln!(f, "  - {step}")?;
        }
        if let Some(refusal) = &self.refusal {
            writeln!(f, "refusal: {}", refusal.message(&self.slug))?;
        }
        Ok(())
    }
}

// -------------------------------------------------------------------------
// V0.6.0 Wave 3 F112 §C — `ccteam prefs` admin surface.
//
// Reads / writes `~/.ccteam/preferences.toml`. Today only the
// fallback section has user-visible keys; V0.7+ can add more by
// extending the parse_key match arm + emitting a friendly diagnostic
// for unknown keys.
// -------------------------------------------------------------------------

/// Format the active preferences for `ccteam prefs show`. Includes
/// the resolved file path so the user knows what was loaded.
pub fn run_prefs_show(paths: &CcteamPaths) -> Result<String> {
    let prefs = ccteam_core::preferences::load_or_default(&paths.root);
    let path = ccteam_core::preferences::preferences_path(&paths.root);
    let exists_marker = if path.exists() {
        "loaded"
    } else {
        "defaults (file not present)"
    };
    let body = toml::to_string_pretty(&prefs).context("serialize preferences for display")?;
    Ok(format!(
        "# ccteam preferences ({exists_marker})\n# path: {}\n\n{body}",
        path.display()
    ))
}

/// Look up a dotted preference key. Returns the textual value or an
/// error if the key is unknown.
pub fn run_prefs_get(paths: &CcteamPaths, key: &str) -> Result<String> {
    let prefs = ccteam_core::preferences::load_or_default(&paths.root);
    match key {
        "fallback.on_claude_quota" => Ok(match prefs.fallback.on_claude_quota {
            ccteam_core::preferences::OnClaudeQuota::Off => "off".to_string(),
            ccteam_core::preferences::OnClaudeQuota::Codex => "codex".to_string(),
        }),
        "fallback.codex.enabled_for_roles" => Ok(prefs.fallback.codex.enabled_for_roles.join(",")),
        other => Err(anyhow::anyhow!(
            "unknown preference key: {other}\n\
             supported keys:\n  - fallback.on_claude_quota  (off|codex)\n  \
             - fallback.codex.enabled_for_roles  (comma list; empty = all roles)"
        )),
    }
}

/// Persist one preference change to `~/.ccteam/preferences.toml`.
/// Returns a one-line confirmation suitable for stdout.
pub fn run_prefs_set(paths: &CcteamPaths, key: &str, value: &str) -> Result<String> {
    let mut prefs = ccteam_core::preferences::load_or_default(&paths.root);
    match key {
        "fallback.on_claude_quota" => {
            prefs.fallback.on_claude_quota = match value.trim().to_lowercase().as_str() {
                "off" => ccteam_core::preferences::OnClaudeQuota::Off,
                "codex" => ccteam_core::preferences::OnClaudeQuota::Codex,
                other => {
                    return Err(anyhow::anyhow!(
                        "fallback.on_claude_quota: unsupported value {other:?} \
                         (expected `off` or `codex`)"
                    ));
                }
            };
        }
        "fallback.codex.enabled_for_roles" => {
            prefs.fallback.codex.enabled_for_roles = if value.trim().is_empty() {
                Vec::new()
            } else {
                value
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            };
        }
        other => {
            return Err(anyhow::anyhow!(
                "unknown preference key: {other}\n\
                 supported keys:\n  - fallback.on_claude_quota  (off|codex)\n  \
                 - fallback.codex.enabled_for_roles  (comma list; empty = all roles)"
            ));
        }
    }
    ccteam_core::preferences::save(&paths.root, &prefs)?;
    Ok(format!("set {key} = {value}"))
}

// -------------------------------------------------------------------------
// v0.8.6 Item 4 — `ccteam config` setup hub.
//
// `config` is the single setup entrypoint a fresh host runs after
// `ccteam init`. It absorbs three formerly-scattered setup actions:
//   (a) register/refresh the ccteam MCP server (was `doctor --install-mcp`),
//   (b) set the IM (Telegram) bot token (was the `ccteam-im-setup` skill;
//       backed by `ccteam_im::onboarding::telegram_setup`),
//   (c) read/write preferences (the `prefs` get/set/show backend).
//
// Bare `ccteam config` opens a thin numbered-choice interactive menu;
// each menu item dispatches to the SAME action fn the non-interactive
// path calls, so the logic stays testable without a TTY. The
// non-interactive form (`config <key> <value>` / `config get <key>` /
// `config show`) is the headless/CI surface and wraps the prefs backend.
// `preferences.toml` remains the store for the key/value knobs.
// -------------------------------------------------------------------------

/// Number of seconds the IM-token flow long-polls Telegram's
/// `getUpdates` for the first incoming message (to capture the owner's
/// `chat_id`). Kept short so a non-interactive misfire fails fast.
const CONFIG_IM_POLL_SECONDS: u64 = 60;

/// `config` action (a) — register / refresh `mcpServers.ccteam` in
/// `~/.claude.json`. Thin wrapper over the same writer the retired
/// `doctor --install-mcp` flag used (`render_install_mcp_report`), so the
/// rendered report (incl. the live tool count) is identical.
pub fn run_config_install_mcp() -> Result<String> {
    render_install_mcp_report()
}

/// `config` action (b) — validate a Telegram bot token, long-poll for the
/// owner's first message to capture the `chat_id`, and persist the
/// resulting credentials to `~/.ccteam/secrets/im-credentials.json` (mode 0600).
/// Wraps [`ccteam_im::onboarding::telegram_setup`]; the async call is
/// driven on a one-shot current-thread tokio runtime so the sync CLI /
/// menu path stays runtime-agnostic.
///
/// Returns the stdout body to print on success (bot handle + creds path
/// + a "DM the bot now" hint the caller may have already surfaced).
pub fn run_config_set_im_token(token: &str) -> Result<String> {
    let token = token.trim();
    if token.is_empty() {
        bail!("config: empty Telegram bot token (paste the token from @BotFather)");
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("build tokio runtime for IM token onboarding")?;
    let result = runtime
        .block_on(ccteam_im::onboarding::telegram_setup(
            token,
            CONFIG_IM_POLL_SECONDS,
        ))
        .context("Telegram onboarding (token validation + chat_id capture)")?;

    // Read the display fields out before moving `creds` into the doc.
    let bot_username = result.bot_username;
    let owner = result
        .creds
        .allowed_chat_ids
        .first()
        .cloned()
        .unwrap_or_default();

    // Persist: merge into any existing credentials doc so a prior Slack /
    // Discord / Lark entry survives a Telegram (re)config.
    let creds_path = ccteam_im::credentials::default_path();
    let mut creds = ccteam_im::credentials::load(Some(&creds_path))
        .context("load existing IM credentials before merge")?;
    let mut telegram = result.creds;
    // Re-running setup must not reset the group-reply switch.
    telegram.require_mention = creds.telegram.as_ref().is_some_and(|t| t.require_mention);
    creds.telegram = Some(telegram);
    ccteam_im::credentials::save(&creds_path, &creds).context("persist IM credentials")?;

    // Best-effort in-place reload of a running daemon's IM listeners (no
    // restart needed). Down daemon → silently skipped.
    notify_daemon_im_reload();

    Ok(format!(
        "ccteam config: Telegram token saved\n\n  \
         bot           {}\n  \
         owner chat_id {}\n  \
         credentials   {}\n\n\
         `ccteam start` will bring the IM gateway up with these credentials.\n",
        bot_username,
        owner,
        creds_path.display(),
    ))
}

/// `config` action — validate Lark/Feishu app credentials (by fetching a
/// `tenant_access_token`) and persist them to
/// `~/.ccteam/secrets/im-credentials.json` (mode 0600). Mirrors
/// [`run_config_set_im_token`] but for the WS-long-connection Lark
/// provider: there is no `chat_id` to poll — the provider keys its
/// allowlist on operator-supplied `open_id`s.
///
/// `allowed_user_ids` is **fail-closed**: an empty list means the bot
/// answers no one (the opposite of Telegram's empty=open). `use_feishu`
/// selects the region (`true` = Feishu/CN, `false` = Lark international).
pub fn run_config_set_lark_creds(
    app_id: &str,
    app_secret: &str,
    allowed_user_ids: Vec<String>,
    use_feishu: bool,
) -> Result<String> {
    let api_base = if use_feishu {
        ccteam_im::onboarding::FEISHU_API_BASE
    } else {
        ccteam_im::onboarding::LARK_API_BASE
    };
    run_config_set_lark_creds_with_base(
        app_id,
        app_secret,
        allowed_user_ids,
        use_feishu,
        api_base,
        None,
    )
}

/// Test seam for [`run_config_set_lark_creds`]: lets callers override the
/// Lark API base (point a deterministic mock server at it) and the
/// credentials-file path (sandbox `~/.ccteam/secrets/im-credentials.json` into a
/// tempdir). Production callers go through [`run_config_set_lark_creds`],
/// which passes the real region base + the default creds path. Mirrors the
/// `_with_base` convention in `ccteam_im::onboarding`.
pub fn run_config_set_lark_creds_with_base(
    app_id: &str,
    app_secret: &str,
    allowed_user_ids: Vec<String>,
    use_feishu: bool,
    api_base: &str,
    creds_path_override: Option<&std::path::Path>,
) -> Result<String> {
    let app_id = app_id.trim();
    let app_secret = app_secret.trim();
    if app_id.is_empty() || app_secret.is_empty() {
        bail!("config: Lark app_id and app_secret are both required");
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("build tokio runtime for Lark credential onboarding")?;
    let result = runtime
        .block_on(ccteam_im::onboarding::lark_setup_with_base(
            app_id,
            app_secret,
            allowed_user_ids,
            use_feishu,
            api_base,
        ))
        .context("Lark onboarding (app credential validation via tenant_access_token)")?;

    // Persist: merge into any existing credentials doc so a prior
    // Telegram / Slack / Discord entry survives a Lark (re)config.
    let creds_path = match creds_path_override {
        Some(p) => p.to_path_buf(),
        None => ccteam_im::credentials::default_path(),
    };
    let mut creds = ccteam_im::credentials::load(Some(&creds_path))
        .context("load existing IM credentials before merge")?;
    let allow_count = result.creds.allowed_user_ids.len();
    let region = if result.creds.use_feishu {
        "Feishu (CN, open.feishu.cn)"
    } else {
        "Lark (intl, open.larksuite.com)"
    };
    let mut lark = result.creds;
    // Re-running setup must not reset the group-reply switch.
    lark.require_mention = creds.lark.as_ref().is_some_and(|l| l.require_mention);
    creds.lark = Some(lark);
    ccteam_im::credentials::save(&creds_path, &creds).context("persist IM credentials")?;

    // Best-effort in-place reload of a running daemon's IM listeners (no
    // restart needed). Down daemon → silently skipped. Skipped on the test
    // seam (`creds_path_override` set) so unit tests never poke a live daemon
    // socket from `from_env()`.
    if creds_path_override.is_none() {
        notify_daemon_im_reload();
    }

    let allow_note = if allow_count == 0 {
        "  allowlist     EMPTY — fail-closed: the bot answers NO ONE.\n  \
         add open_ids (ou_…) to allowed_user_ids to let users in.\n"
            .to_string()
    } else {
        format!("  allowlist     {allow_count} open_id(s) allowed\n")
    };

    Ok(format!(
        "ccteam config: Lark/Feishu credentials saved\n\n  \
         app_id        {}\n  \
         region        {}\n\
         {}  \
         credentials   {}\n\n\
         `ccteam start` will bring the IM gateway up with these credentials.\n",
        app_id,
        region,
        allow_note,
        creds_path.display(),
    ))
}

/// `config` action — validate Slack app credentials (bot token via
/// `auth.test`, app-level token via `apps.connections.open`) and persist them
/// to `~/.ccteam/secrets/im-credentials.json` (mode 0600). Mirrors
/// [`run_config_set_lark_creds`]: Socket Mode needs no public endpoint and
/// there is nothing to long-poll — the allowlist is operator-supplied Slack
/// user ids (`U…`), **fail-closed** (empty = the bot answers no one).
pub fn run_config_set_slack_creds(
    bot_token: &str,
    app_token: &str,
    allowed_user_ids: Vec<String>,
) -> Result<String> {
    run_config_set_slack_creds_with_base(
        bot_token,
        app_token,
        allowed_user_ids,
        ccteam_im::onboarding::SLACK_API_BASE,
        None,
    )
}

/// Test seam for [`run_config_set_slack_creds`]: overrides the Slack API
/// base (a deterministic local mock) and the credentials-file path (a
/// tempdir). Same `_with_base` convention as the Lark seam.
pub fn run_config_set_slack_creds_with_base(
    bot_token: &str,
    app_token: &str,
    allowed_user_ids: Vec<String>,
    api_base: &str,
    creds_path_override: Option<&std::path::Path>,
) -> Result<String> {
    let bot_token = bot_token.trim();
    let app_token = app_token.trim();
    if bot_token.is_empty() || app_token.is_empty() {
        bail!("config: Slack bot token (xoxb-…) and app-level token (xapp-…) are both required");
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("build tokio runtime for Slack credential onboarding")?;
    let result = runtime
        .block_on(ccteam_im::onboarding::slack_setup_with_base(
            bot_token,
            app_token,
            allowed_user_ids,
            api_base,
        ))
        .context("Slack onboarding (auth.test + apps.connections.open)")?;

    // Persist: merge so a prior Telegram / Lark / Discord entry survives.
    let creds_path = match creds_path_override {
        Some(p) => p.to_path_buf(),
        None => ccteam_im::credentials::default_path(),
    };
    let mut creds = ccteam_im::credentials::load(Some(&creds_path))
        .context("load existing IM credentials before merge")?;
    let allow_count = result.creds.allowed_user_ids.len();
    let mut slack = result.creds;
    // Re-running setup must not reset the group-reply switch.
    slack.require_mention = creds.slack.as_ref().is_some_and(|s| s.require_mention);
    creds.slack = Some(slack);
    ccteam_im::credentials::save(&creds_path, &creds).context("persist IM credentials")?;

    // Best-effort live reload; skipped on the test seam (see the Lark twin).
    if creds_path_override.is_none() {
        notify_daemon_im_reload();
    }

    let allow_note = if allow_count == 0 {
        "  allowlist     EMPTY — fail-closed: the bot answers NO ONE.\n  \
         add Slack user ids (U…) to allowed_user_ids to let users in.\n"
            .to_string()
    } else {
        format!("  allowlist     {allow_count} user id(s) allowed\n")
    };

    Ok(format!(
        "ccteam config: Slack credentials saved\n\n  \
         workspace     {}\n  \
         bot           @{} ({})\n\
         {}  \
         credentials   {}\n\n\
         {}\n\
         `ccteam start` will bring the IM gateway up with these credentials.\n",
        result.team,
        result.bot_user,
        result.bot_user_id,
        allow_note,
        creds_path.display(),
        ccteam_im::onboarding::slack_app_checklist(),
    ))
}

/// Bare `ccteam config` — thin numbered-choice interactive menu. Reads a
/// single digit from stdin and dispatches to the same action fn the
/// non-interactive path uses (so all real work stays in testable fns).
/// On a non-TTY stdin we refuse rather than hang, pointing the operator at
/// the non-interactive forms.
pub fn run_config_menu(paths: &CcteamPaths) -> Result<String> {
    use std::io::{IsTerminal, Write};

    if !std::io::stdin().is_terminal() {
        bail!(
            "ccteam config: interactive menu needs a TTY.\n\
             headless forms:\n  \
             ccteam config show                 # print preferences\n  \
             ccteam config get <key>            # read one preference\n  \
             ccteam config <key> <value>        # set one preference\n  \
             ccteam doctor --verify-mcp         # check the MCP wiring\n\
             (MCP register + IM token onboarding need an interactive run.)"
        );
    }

    println!("ccteam config — setup\n");
    println!("  1) register / refresh the ccteam MCP server (~/.claude.json)");
    println!("  2) set the IM (Telegram) bot token");
    println!("  3) set Lark/Feishu app credentials");
    println!("  4) set Slack app credentials (one thread per session)");
    println!("  5) show preferences");
    println!("  q) quit");
    print!("\nchoose [1-5/q]: ");
    std::io::stdout().flush().ok();

    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .context("read config menu choice from stdin")?;

    match line.trim() {
        "1" => run_config_install_mcp(),
        "2" => {
            print!("paste the Telegram bot token (from @BotFather): ");
            std::io::stdout().flush().ok();
            let mut token = String::new();
            std::io::stdin()
                .read_line(&mut token)
                .context("read Telegram token from stdin")?;
            println!(
                "validating token + waiting up to {CONFIG_IM_POLL_SECONDS}s for you to DM the bot…"
            );
            run_config_set_im_token(&token)
        }
        "3" => run_config_lark_menu(),
        "4" => run_config_slack_menu(),
        "5" => run_prefs_show(paths),
        "q" | "Q" | "" => Ok("ccteam config: nothing changed.\n".to_string()),
        other => bail!("ccteam config: unrecognized choice {other:?} (expected 1-5 or q)"),
    }
}

/// One trimmed line from stdin after printing `label` (the menu prompts).
fn prompt_line(label: &str) -> Result<String> {
    use std::io::Write;
    print!("{label}");
    std::io::stdout().flush().ok();
    let mut buf = String::new();
    std::io::stdin()
        .read_line(&mut buf)
        .with_context(|| format!("read {label:?} from stdin"))?;
    Ok(buf.trim().to_string())
}

/// Split a pasted id list on commas / whitespace.
fn split_id_list(raw: &str) -> Vec<String> {
    raw.split([',', ' ', '\t'])
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Interactive prompt for the menu's Slack item: collect the bot token, the
/// app-level token and the user-id allowlist, then hand off to
/// [`run_config_set_slack_creds`] (validate + persist).
fn run_config_slack_menu() -> Result<String> {
    println!(
        "\nSlack app credentials (api.slack.com/apps → your app). The bot token is under\n\
         OAuth & Permissions; the app-level token (scope connections:write) under Basic Information."
    );
    let bot_token = prompt_line("bot token (xoxb-…): ")?;
    let app_token = prompt_line("app-level token (xapp-…): ")?;
    println!(
        "\nallowed_user_ids = the Slack member ids (U…) allowed to drive the bot\n  \
         (profile → ⋯ → Copy member ID). FAIL-CLOSED: leaving this EMPTY means the\n  \
         bot answers NO ONE. Use `*` to allow everyone in the workspace."
    );
    let allowed_user_ids = split_id_list(&prompt_line(
        "allowed user ids (comma/space separated, or blank): ",
    )?);
    println!("validating tokens (auth.test + apps.connections.open)…");
    run_config_set_slack_creds(&bot_token, &app_token, allowed_user_ids)
}

/// Interactive prompt for the menu's Lark/Feishu item: collect
/// `app_id` / `app_secret`, the region (Feishu/CN default vs Lark intl),
/// and the optional `open_id` allowlist, then hand off to
/// [`run_config_set_lark_creds`] (which validates + persists). Kept
/// separate from [`run_config_menu`] so the stdin reads stay linear and
/// the persistence logic remains unit-testable without a TTY.
fn run_config_lark_menu() -> Result<String> {
    println!(
        "\nLark/Feishu app credentials (from the developer console → app → Credentials & Basic Info)."
    );
    let app_id = prompt_line("app_id (cli_…): ")?;
    let app_secret = prompt_line("app_secret: ")?;

    // Region: default Feishu/CN (Enter accepts the default).
    let region = prompt_line("region — [F]eishu CN (default) / [L]ark intl: ")?;
    let use_feishu = !matches!(region.to_ascii_lowercase().as_str(), "l" | "lark" | "intl");

    // Provider allowlist is FAIL-CLOSED — make that loud.
    println!(
        "\nallowed_user_ids = the open_ids (ou_…) allowed to drive the bot.\n  \
         FAIL-CLOSED: leaving this EMPTY means the bot answers NO ONE\n  \
         (the opposite of Telegram, where empty = open). Use `*` to allow everyone."
    );
    let allowed_user_ids = split_id_list(&prompt_line(
        "allowed open_ids (comma/space separated, or blank): ",
    )?);

    println!("validating app credentials (fetching a tenant_access_token)…");
    run_config_set_lark_creds(&app_id, &app_secret, allowed_user_ids, use_feishu)
}

/// Resolve a `--project <slug>` (or, when `None`, the current working
/// directory canonicalized) to an existing project dir. Used by role
/// commands and project-local skill face commands. A `slug` that isn't a
/// registered project (or a cwd that doesn't exist) is a loud error.
fn resolve_project_dir(paths: &CcteamPaths, slug: Option<&str>) -> Result<std::path::PathBuf> {
    let dir = match slug {
        Some(s) => {
            let d = paths.project_dir(s);
            if !d.exists() {
                bail!("no project named `{s}` (looked under {})", d.display());
            }
            d
        }
        None => std::env::current_dir().context("read cwd as the default --project target")?,
    };
    std::fs::canonicalize(&dir)
        .with_context(|| format!("canonicalize project dir `{}`", dir.display()))
}

/// `ccteam role search <q>`. Substring search over the
/// curated ccteam-hub marketplace `index.json` (loaded via the
/// `~/.ccteam/hub-cache/` cache; first run fetches it). Matches the
/// (case-insensitive) query against each plugin's id / name / description /
/// tags. An empty query lists everything; official ccteam plugins
/// (`source == "ccteam"`) are featured first, then sorted by id. Text output prints
/// `id` + type + description so the user can copy an `id` into
/// `ccteam role add`. The async load is driven on a throwaway current-thread
/// runtime ([`block_on_async`]) since `main()` is sync.
pub fn run_role_search(paths: &CcteamPaths, query: &str, format: OutputFormat) -> Result<String> {
    let hits = search_hub_catalog(paths, query, None)?;
    render_hub_search(&hits, query, format, "plugin", "ccteam role add <id>")
}

fn search_hub_catalog(
    paths: &CcteamPaths,
    query: &str,
    type_filter: Option<&str>,
) -> Result<Vec<ccteam_im::hub::HubPlugin>> {
    let index = block_on_async(ccteam_im::hub::load_catalog(
        &ccteam_im::hub::hub_base(),
        paths,
        false,
    ))??;
    let q = query.trim().to_lowercase();
    let mut hits: Vec<ccteam_im::hub::HubPlugin> = index
        .plugins
        .into_iter()
        .filter(|p| {
            type_filter.is_none_or(|expected| p.type_ == expected)
                && (q.is_empty()
                    || p.id.to_lowercase().contains(&q)
                    || p.name.to_lowercase().contains(&q)
                    || p.description.to_lowercase().contains(&q)
                    || p.tags.iter().any(|t| t.to_lowercase().contains(&q)))
        })
        .collect();
    // Feature official ccteam plugins (`source == "ccteam"`) first, then by id —
    // mirrors the web marketplace browse order (see `HubIndex::sort_ccteam_first`).
    hits.sort_by(|a, b| {
        (a.source != "ccteam")
            .cmp(&(b.source != "ccteam"))
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(hits)
}

fn render_hub_search(
    hits: &[ccteam_im::hub::HubPlugin],
    query: &str,
    format: OutputFormat,
    noun: &str,
    install_hint: &str,
) -> Result<String> {
    Ok(match format {
        OutputFormat::Json => serde_json::to_string_pretty(&hits)?,
        OutputFormat::Text => {
            if hits.is_empty() {
                format!("no {noun}s match `{query}` in the ccteam-hub marketplace.\n")
            } else {
                let mut out = format!(
                    "{} {noun}(s) in the ccteam-hub marketplace{}:\n\n",
                    hits.len(),
                    if query.trim().is_empty() {
                        String::new()
                    } else {
                        format!(" matching `{query}`")
                    }
                );
                for p in hits {
                    out.push_str(&format!("  {}  [{}]\n", p.id, p.type_));
                    if !p.description.is_empty() {
                        // One-line, truncated description for the list view.
                        let desc: String = p.description.chars().take(96).collect();
                        out.push_str(&format!("      {desc}\n"));
                    }
                }
                out.push_str(&format!("\nInstall one: {install_hint}\n"));
                out
            }
        }
    })
}

/// `ccteam role add` installs agent/vendor-plugin entries into a project and
/// refuses skill entries with a pointer to `ccteam skill add`.
pub fn run_role_add(
    paths: &CcteamPaths,
    id: &str,
    as_role: Option<&str>,
    project: Option<&str>,
    force: bool,
) -> Result<String> {
    let base = ccteam_im::hub::hub_base();
    let index = block_on_async(ccteam_im::hub::load_catalog(&base, paths, false))??;
    let plugin = index.find(id).ok_or_else(|| {
        anyhow::anyhow!(
            "no plugin `{id}` in the ccteam-hub marketplace — try `ccteam role search <q>`"
        )
    })?;
    if plugin.type_ == "skill" {
        bail!("hub entry `{id}` is a skill; use: ccteam skill add {id}");
    }
    let project_dir = resolve_project_dir(paths, project)?;
    let library_root = paths.skills_dir();
    let result = block_on_async(ccteam_im::hub::install_plugin(
        &project_dir,
        &library_root,
        plugin,
        as_role,
        force,
    ))?
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    // The installed file stem (the `/role` name) is the sanitized override or
    // the plugin id — the same derivation `install_plugin` used. Recovered here
    // for the hint (the path is `.../skills/<stem>/SKILL.md` for a skill, so a
    // raw `file_stem()` would be `SKILL`).
    let stem = ccteam_core::sanitize_role_stem(as_role.unwrap_or(&result.id))
        .unwrap_or_else(|_| result.id.clone());
    let mut out = format!(
        "Installed {} `{}` from the ccteam-hub marketplace{}.\n  {}\n",
        result.type_,
        result.id,
        if result.overwrote {
            " (overwrote existing)"
        } else {
            ""
        },
        result.path.display(),
    );
    out.push_str(&format!(
        "\nSwitch to it in a chat with `/role {stem}` (or spawn a session with that role).\n",
    ));
    // The body is third-party content fetched verbatim. Persona text steers an
    // agent that runs with `--dangerously-skip-permissions`, so prompt the
    // operator to read it before use rather than trusting it blind.
    out.push_str(&format!(
        "\nNote: this plugin is third-party content fetched verbatim — review {} before use.\n",
        result.path.display()
    ));
    Ok(out)
}

/// `ccteam role list [--project <slug>]`. Wraps
/// [`ccteam_core::list_roles`] to show the roles already installed in the
/// project's `.claude/agents/`. An uninitialized project (no `agents/` dir)
/// is a normal "no roles yet" result, not an error.
pub fn run_role_list(
    paths: &CcteamPaths,
    project: Option<&str>,
    format: OutputFormat,
) -> Result<String> {
    let project_dir = resolve_project_dir(paths, project)?;
    let roles = ccteam_core::list_roles(&project_dir)?;
    Ok(match format {
        OutputFormat::Json => serde_json::to_string_pretty(&roles)?,
        OutputFormat::Text => {
            if roles.is_empty() {
                format!(
                    "no roles installed in {} (.claude/agents/ is empty or absent).\n\
                     Browse the catalog: ccteam role search <q>\n",
                    project_dir.display()
                )
            } else {
                let mut out = format!("{} role(s) in {}:\n\n", roles.len(), project_dir.display());
                for r in &roles {
                    out.push_str(&format!("  {}", r.role));
                    if !r.description.is_empty() {
                        let desc: String = r.description.chars().take(80).collect();
                        out.push_str(&format!("  — {desc}"));
                    }
                    out.push('\n');
                }
                out
            }
        }
    })
}

/// Search only `type=skill` entries in the curated hub catalog.
pub fn run_skill_search(paths: &CcteamPaths, query: &str, format: OutputFormat) -> Result<String> {
    let hits = search_hub_catalog(paths, query, Some("skill"))?;
    render_hub_search(
        &hits,
        query,
        format,
        "skill",
        "ccteam skill add <id> [--as <stem>]",
    )
}

/// Install one hub skill into the user-level global library.
pub fn run_skill_add(
    paths: &CcteamPaths,
    id: &str,
    as_stem: Option<&str>,
    force: bool,
) -> Result<String> {
    let index = block_on_async(ccteam_im::hub::load_catalog(
        &ccteam_im::hub::hub_base(),
        paths,
        false,
    ))??;
    let plugin = index.find(id).ok_or_else(|| {
        anyhow::anyhow!(
            "no skill `{id}` in the ccteam-hub marketplace — try `ccteam skill search <q>`"
        )
    })?;
    if plugin.type_ != "skill" {
        bail!(
            "hub entry `{id}` is type `{}`; use: ccteam role add {id}",
            plugin.type_
        );
    }
    let project_dir = std::env::current_dir().context("read cwd for hub install context")?;
    let library_root = paths.skills_dir();
    let result = block_on_async(ccteam_im::hub::install_plugin(
        &project_dir,
        &library_root,
        plugin,
        as_stem,
        force,
    ))?
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(format!(
        "Installed skill `{}` into the user library{}:\n  {}\n",
        result.id,
        if result.overwrote {
            " (overwrote existing)"
        } else {
            ""
        },
        result.path.display()
    ))
}

/// List the user-level library recursively.
pub fn run_skill_list(paths: &CcteamPaths, json: bool) -> Result<String> {
    let skills = ccteam_core::list_library_skills(&paths.skills_dir());
    if json {
        return Ok(serde_json::to_string_pretty(&skills)?);
    }
    if skills.is_empty() {
        return Ok(format!(
            "no skills in the user library ({}).\nBrowse the catalog: ccteam skill search <q>\n",
            paths.skills_dir().display()
        ));
    }
    let mut out = format!(
        "{} skill(s) in {}:\n\n",
        skills.len(),
        paths.skills_dir().display()
    );
    for skill in skills {
        out.push_str(&format!("  {}", skill.id));
        if !skill.description.is_empty() {
            let description: String = skill.description.chars().take(96).collect();
            out.push_str(&format!("  — {description}"));
        }
        out.push('\n');
    }
    Ok(out)
}

/// Remove one library skill, or an arbitrary skill subtree with explicit
/// `force`. A source root containing only nested skills is deliberately not
/// mistaken for one skill.
pub fn run_skill_remove(paths: &CcteamPaths, id: &str, force: bool) -> Result<String> {
    ccteam_core::validate_skill_library_id(id)?;
    let target = paths.skills_dir().join(id);
    if !target.exists() {
        bail!(
            "skill library entry `{id}` does not exist at {}",
            target.display()
        );
    }
    if !target.is_dir() {
        bail!(
            "skill library entry `{id}` is not a directory: {}",
            target.display()
        );
    }
    if !target.join("SKILL.md").is_file() && !force {
        bail!(
            "`{id}` is a skill tree, not a single skill (no root SKILL.md); use `ccteam skill source rm {id}` for a registered source, or retry with --force"
        );
    }
    std::fs::remove_dir_all(&target)
        .with_context(|| format!("remove skill library subtree {}", target.display()))?;
    Ok(format!("Removed `{id}` from the user skill library.\n"))
}

/// Refresh one hub-pinned skill, or every installed hub skill whose catalog
/// sha differs from the library copy.
pub fn run_skill_update(paths: &CcteamPaths, id: Option<&str>, all: bool) -> Result<String> {
    if id.is_some() == all {
        bail!("choose exactly one of <hub-id> or --all");
    }
    let index = block_on_async(ccteam_im::hub::load_catalog(
        &ccteam_im::hub::hub_base(),
        paths,
        false,
    ))??;
    let library_root = paths.skills_dir();
    let project_dir = std::env::current_dir().context("read cwd for hub status context")?;

    let candidates: Vec<&ccteam_im::hub::HubPlugin> = if let Some(id) = id {
        let plugin = index
            .find(id)
            .ok_or_else(|| anyhow::anyhow!("no skill `{id}` in the ccteam-hub marketplace"))?;
        if plugin.type_ != "skill" {
            bail!(
                "hub entry `{id}` is type `{}`; use: ccteam role add {id}",
                plugin.type_
            );
        }
        vec![plugin]
    } else {
        index
            .plugins
            .iter()
            .filter(|plugin| plugin.type_ == "skill")
            .collect()
    };

    let mut updated = Vec::new();
    let mut current = Vec::new();
    for plugin in candidates {
        match ccteam_im::hub::installed_status(&project_dir, &library_root, plugin) {
            ccteam_im::hub::InstalledStatus::UpdateAvailable => {
                block_on_async(ccteam_im::hub::install_plugin(
                    &project_dir,
                    &library_root,
                    plugin,
                    None,
                    true,
                ))?
                .map_err(|e| anyhow::anyhow!("{e}"))?;
                updated.push(plugin.id.clone());
            }
            ccteam_im::hub::InstalledStatus::Installed => current.push(plugin.id.clone()),
            ccteam_im::hub::InstalledStatus::NotInstalled => {}
        }
    }

    if let Some(id) = id {
        if updated.iter().any(|updated| updated == id) {
            return Ok(format!("Updated hub skill `{id}` in the user library.\n"));
        }
        if current.iter().any(|current| current == id) {
            return Ok(format!("Hub skill `{id}` is already current.\n"));
        }
        return Ok(format!(
            "Hub skill `{id}` is not installed; use `ccteam skill add {id}`.\n"
        ));
    }

    Ok(format!(
        "Hub skill update complete: {} updated, {} already current.\n",
        updated.len(),
        current.len()
    ))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum SkillSourceKind {
    Git,
    Path,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SkillSourceRecord {
    kind: SkillSourceKind,
    origin: String,
    #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
    r#ref: Option<String>,
}

type SkillSources = std::collections::BTreeMap<String, SkillSourceRecord>;

fn skill_sources_path(paths: &CcteamPaths) -> std::path::PathBuf {
    paths.skills_dir().join(".sources.json")
}

fn load_skill_sources(paths: &CcteamPaths) -> Result<SkillSources> {
    let path = skill_sources_path(paths);
    if !path.exists() {
        return Ok(SkillSources::new());
    }
    let body = std::fs::read_to_string(&path)
        .with_context(|| format!("read skill sources {}", path.display()))?;
    serde_json::from_str(&body).with_context(|| format!("parse skill sources {}", path.display()))
}

fn save_skill_sources(paths: &CcteamPaths, sources: &SkillSources) -> Result<()> {
    let path = skill_sources_path(paths);
    std::fs::create_dir_all(paths.skills_dir())
        .with_context(|| format!("create skill library {}", paths.skills_dir().display()))?;
    let tmp = path.with_extension("json.tmp");
    let mut body = serde_json::to_string_pretty(sources)?;
    body.push('\n');
    std::fs::write(&tmp, body).with_context(|| format!("write {}", tmp.display()))?;
    std::fs::rename(&tmp, &path)
        .with_context(|| format!("rename {} -> {}", tmp.display(), path.display()))
}

fn source_default_stem(origin: &str) -> Result<String> {
    let path = std::path::Path::new(origin);
    let raw = if path.exists() {
        path.file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| anyhow::anyhow!("source path has no UTF-8 directory name: {origin}"))?
            .to_string()
    } else {
        origin
            .trim_end_matches(['/', '\\'])
            .rsplit(['/', ':'])
            .next()
            .unwrap_or("")
            .trim_end_matches(".git")
            .to_string()
    };
    ccteam_core::sanitize_skill_library_id(&raw)
}

fn run_checked_command(mut command: Command, description: &str) -> Result<()> {
    let output = command
        .output()
        .with_context(|| format!("run {description}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    bail!(
        "{description} failed{}",
        if stderr.is_empty() {
            String::new()
        } else {
            format!(": {stderr}")
        }
    )
}

fn clone_git_source(origin: &str, target: &std::path::Path, reference: Option<&str>) -> Result<()> {
    let mut clone = Command::new("git");
    clone.arg("clone").arg("--").arg(origin).arg(target);
    run_checked_command(clone, "git clone skill source")?;
    if let Some(reference) = reference {
        let mut checkout = Command::new("git");
        checkout
            .arg("-C")
            .arg(target)
            .args(["checkout", "--force", reference]);
        run_checked_command(checkout, "git checkout skill source ref")?;
    }
    Ok(())
}

fn copy_source_tree(source: &std::path::Path, target: &std::path::Path) -> Result<()> {
    std::fs::create_dir(target)
        .with_context(|| format!("create source target {}", target.display()))?;
    for entry in std::fs::read_dir(source)
        .with_context(|| format!("read source directory {}", source.display()))?
    {
        let entry = entry.with_context(|| format!("read entry under {}", source.display()))?;
        let file_type = entry
            .file_type()
            .with_context(|| format!("read file type for {}", entry.path().display()))?;
        let destination = target.join(entry.file_name());
        if file_type.is_dir() {
            copy_source_tree(&entry.path(), &destination)?;
        } else if file_type.is_file() {
            std::fs::copy(entry.path(), &destination).with_context(|| {
                format!(
                    "copy source file {} -> {}",
                    entry.path().display(),
                    destination.display()
                )
            })?;
        } else {
            bail!(
                "source tree contains unsupported symlink or special file: {}",
                entry.path().display()
            );
        }
    }
    Ok(())
}

/// Register a git repository or one-time local-directory copy under the skill
/// library and persist its update metadata.
pub fn run_skill_source_add(
    paths: &CcteamPaths,
    origin: &str,
    name: Option<&str>,
    reference: Option<&str>,
) -> Result<String> {
    let origin_path = std::path::Path::new(origin);
    let local = origin_path.exists();
    if local && !origin_path.is_dir() {
        bail!(
            "skill source must be a directory: {}",
            origin_path.display()
        );
    }
    let is_git = !local || origin_path.join(".git").exists();
    if !is_git && reference.is_some() {
        bail!("--ref is only valid for git skill sources");
    }
    let raw_stem = name
        .map(str::to_string)
        .unwrap_or(source_default_stem(origin)?);
    let stem = ccteam_core::sanitize_skill_library_id(&raw_stem)?;
    let target = paths.skills_dir().join(&stem);
    if target.exists() {
        bail!(
            "skill source target `{stem}` already exists at {}; remove it first",
            target.display()
        );
    }
    let mut sources = load_skill_sources(paths)?;
    if sources.contains_key(&stem) {
        bail!("skill source `{stem}` is already registered");
    }
    let target_parent = target.parent().ok_or_else(|| {
        anyhow::anyhow!("skill source target has no parent: {}", target.display())
    })?;
    std::fs::create_dir_all(target_parent)
        .with_context(|| format!("create skill source parent {}", target_parent.display()))?;

    let canonical_origin = if local {
        std::fs::canonicalize(origin_path)
            .with_context(|| format!("canonicalize skill source {}", origin_path.display()))?
            .display()
            .to_string()
    } else {
        origin.to_string()
    };
    let install = if is_git {
        clone_git_source(&canonical_origin, &target, reference)
    } else {
        copy_source_tree(origin_path, &target)
    };
    if let Err(err) = install {
        let _ = std::fs::remove_dir_all(&target);
        return Err(err);
    }

    sources.insert(
        stem.clone(),
        SkillSourceRecord {
            kind: if is_git {
                SkillSourceKind::Git
            } else {
                SkillSourceKind::Path
            },
            origin: canonical_origin,
            r#ref: reference.map(str::to_string),
        },
    );
    if let Err(err) = save_skill_sources(paths, &sources) {
        let _ = std::fs::remove_dir_all(&target);
        return Err(err);
    }
    let count = ccteam_core::list_library_skills(&target).len();
    Ok(format!(
        "Added {} skill source `{stem}` at {} ({count} skill(s) discovered).\n",
        if is_git { "git" } else { "path" },
        target.display()
    ))
}

fn update_git_source(target: &std::path::Path, reference: Option<&str>) -> Result<()> {
    if let Some(reference) = reference {
        let mut fetch = Command::new("git");
        fetch
            .arg("-C")
            .arg(target)
            .args(["fetch", "origin", reference]);
        run_checked_command(fetch, "git fetch skill source ref")?;
        let mut checkout = Command::new("git");
        checkout
            .arg("-C")
            .arg(target)
            .args(["checkout", "--force", "FETCH_HEAD"]);
        run_checked_command(checkout, "git checkout fetched skill source ref")
    } else {
        let mut pull = Command::new("git");
        pull.arg("-C").arg(target).args(["pull", "--ff-only"]);
        run_checked_command(pull, "git pull skill source")
    }
}

/// Update one or all registered skill sources.
pub fn run_skill_source_update(
    paths: &CcteamPaths,
    stem: Option<&str>,
    all: bool,
) -> Result<String> {
    if stem.is_some() == all {
        bail!("choose exactly one of <stem> or --all");
    }
    let sources = load_skill_sources(paths)?;
    let selected: Vec<(&String, &SkillSourceRecord)> = if let Some(stem) = stem {
        ccteam_core::validate_skill_library_id(stem)?;
        let record = sources
            .get_key_value(stem)
            .ok_or_else(|| anyhow::anyhow!("skill source `{stem}` is not registered"))?;
        vec![record]
    } else {
        sources.iter().collect()
    };
    let mut out = String::new();
    for (stem, record) in selected {
        let target = paths.skills_dir().join(stem);
        if !target.is_dir() {
            bail!("skill source `{stem}` is missing at {}", target.display());
        }
        match record.kind {
            SkillSourceKind::Git => {
                update_git_source(&target, record.r#ref.as_deref())?;
                out.push_str(&format!("Updated git skill source `{stem}`.\n"));
            }
            SkillSourceKind::Path => out.push_str(&format!(
                "Path skill source `{stem}` is self-managed; update is a no-op (origin {}).\n",
                record.origin
            )),
        }
    }
    if out.is_empty() {
        out.push_str("No skill sources are registered.\n");
    }
    Ok(out)
}

/// List registered skill sources.
pub fn run_skill_source_list(paths: &CcteamPaths, json: bool) -> Result<String> {
    let sources = load_skill_sources(paths)?;
    if json {
        return Ok(serde_json::to_string_pretty(&sources)?);
    }
    if sources.is_empty() {
        return Ok("no skill sources registered.\n".to_string());
    }
    let mut out = format!("{} skill source(s):\n\n", sources.len());
    for (stem, source) in sources {
        out.push_str(&format!(
            "  {stem}  [{}]  {}{}\n",
            match source.kind {
                SkillSourceKind::Git => "git",
                SkillSourceKind::Path => "path",
            },
            source.origin,
            source
                .r#ref
                .as_deref()
                .map(|reference| format!(" @ {reference}"))
                .unwrap_or_default()
        ));
    }
    Ok(out)
}

/// Remove a registered source tree and its metadata. Projects are never
/// inspected or modified.
pub fn run_skill_source_remove(paths: &CcteamPaths, stem: &str) -> Result<String> {
    ccteam_core::validate_skill_library_id(stem)?;
    let mut sources = load_skill_sources(paths)?;
    if sources.remove(stem).is_none() {
        bail!("skill source `{stem}` is not registered");
    }
    let target = paths.skills_dir().join(stem);
    if target.exists() {
        std::fs::remove_dir_all(&target)
            .with_context(|| format!("remove skill source tree {}", target.display()))?;
    }
    save_skill_sources(paths, &sources)?;
    Ok(format!(
        "Removed skill source `{stem}` and its library tree.\n"
    ))
}

const PROJECT_SKILLS_LINK_TARGET: &str = "../.agents/skills";

fn ensure_project_skill_entity(project_dir: &std::path::Path) -> Result<std::path::PathBuf> {
    let entity = project_dir.join(".agents/skills");
    match std::fs::symlink_metadata(&entity) {
        Ok(metadata) if metadata.file_type().is_dir() => Ok(entity),
        Ok(_) => bail!(
            "project skill entity must be a real directory, not a symlink/file: {}",
            entity.display()
        ),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(&entity)
                .with_context(|| format!("create project skill entity {}", entity.display()))?;
            Ok(entity)
        }
        Err(err) => Err(err).with_context(|| format!("inspect {}", entity.display())),
    }
}

fn project_skills_link_is_correct(link: &std::path::Path, entity: &std::path::Path) -> bool {
    let Ok(target) = std::fs::read_link(link) else {
        return false;
    };
    let resolved = if target.is_absolute() {
        target
    } else {
        link.parent()
            .unwrap_or_else(|| std::path::Path::new("."))
            .join(target)
    };
    matches!(
        (std::fs::canonicalize(resolved), std::fs::canonicalize(entity)),
        (Ok(actual), Ok(expected)) if actual == expected
    )
}

#[cfg(unix)]
fn create_project_skills_link(link: &std::path::Path) -> Result<()> {
    std::os::unix::fs::symlink(PROJECT_SKILLS_LINK_TARGET, link)
        .with_context(|| format!("create project skill link {}", link.display()))
}

#[cfg(not(unix))]
fn create_project_skills_link(_link: &std::path::Path) -> Result<()> {
    bail!("project skill symlink management requires Unix/WSL")
}

/// Ensure the neutral project skill entity and Claude discovery symlink.
pub fn run_skill_ensure_project(paths: &CcteamPaths, project: Option<&str>) -> Result<String> {
    let project_dir = resolve_project_dir(paths, project)?;
    let entity = ensure_project_skill_entity(&project_dir)?;
    let link = project_dir.join(".claude/skills");
    std::fs::create_dir_all(project_dir.join(".claude"))
        .with_context(|| format!("create {}/.claude", project_dir.display()))?;
    match std::fs::symlink_metadata(&link) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            create_project_skills_link(&link)?;
        }
        Ok(metadata) if metadata.file_type().is_symlink() => {
            if !project_skills_link_is_correct(&link, &entity) {
                bail!(
                    "{} is a symlink to the wrong target; expected {}",
                    link.display(),
                    PROJECT_SKILLS_LINK_TARGET
                );
            }
        }
        Ok(metadata) if metadata.file_type().is_dir() => {
            let empty = std::fs::read_dir(&link)
                .with_context(|| format!("read legacy skill dir {}", link.display()))?
                .next()
                .is_none();
            if !empty {
                bail!(
                    "legacy project skill directory {} is non-empty; use `ccteam skill migrate-project{}`",
                    link.display(),
                    project
                        .map(|slug| format!(" --project {slug}"))
                        .unwrap_or_default()
                );
            }
            std::fs::remove_dir(&link)
                .with_context(|| format!("remove empty legacy skill dir {}", link.display()))?;
            create_project_skills_link(&link)?;
        }
        Ok(_) => bail!(
            "{} exists but is neither a directory nor the expected symlink",
            link.display()
        ),
        Err(err) => return Err(err).with_context(|| format!("inspect {}", link.display())),
    }
    Ok(format!(
        "Project skill face ready:\n  entity: {}\n  claude: {} -> {}\n",
        entity.display(),
        link.display(),
        PROJECT_SKILLS_LINK_TARGET
    ))
}

/// Move legacy project-local skill directories to the neutral entity, then
/// replace the legacy directory with the Claude discovery symlink.
pub fn run_skill_migrate_project(paths: &CcteamPaths, project: Option<&str>) -> Result<String> {
    let project_dir = resolve_project_dir(paths, project)?;
    let entity = ensure_project_skill_entity(&project_dir)?;
    let legacy = project_dir.join(".claude/skills");
    std::fs::create_dir_all(project_dir.join(".claude"))
        .with_context(|| format!("create {}/.claude", project_dir.display()))?;

    let metadata = match std::fs::symlink_metadata(&legacy) {
        Ok(metadata) => Some(metadata),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(err).with_context(|| format!("inspect {}", legacy.display())),
    };
    if let Some(metadata) = metadata.as_ref() {
        if metadata.file_type().is_symlink() {
            if project_skills_link_is_correct(&legacy, &entity) {
                return Ok(format!(
                    "Project skills already use the neutral entity at {}.\n",
                    entity.display()
                ));
            }
            bail!(
                "{} is a symlink to the wrong target; refusing migration",
                legacy.display()
            );
        }
        if !metadata.file_type().is_dir() {
            bail!(
                "legacy project skill face is not a directory: {}",
                legacy.display()
            );
        }

        let mut moves = Vec::new();
        for entry in std::fs::read_dir(&legacy)
            .with_context(|| format!("read legacy skill dir {}", legacy.display()))?
        {
            let entry = entry.with_context(|| format!("read entry under {}", legacy.display()))?;
            let file_type = entry
                .file_type()
                .with_context(|| format!("read file type for {}", entry.path().display()))?;
            if !file_type.is_dir() {
                bail!(
                    "legacy skill face contains a non-directory entry {}; move it manually before migration",
                    entry.path().display()
                );
            }
            let destination = entity.join(entry.file_name());
            if destination.exists() {
                bail!(
                    "project skill migration collision at {}; resolve it before retrying",
                    destination.display()
                );
            }
            moves.push((entry.path(), destination));
        }
        for (source, destination) in &moves {
            std::fs::rename(source, destination).with_context(|| {
                format!(
                    "move project skill {} -> {}",
                    source.display(),
                    destination.display()
                )
            })?;
        }
        std::fs::remove_dir(&legacy)
            .with_context(|| format!("remove legacy skill dir {}", legacy.display()))?;
    }
    create_project_skills_link(&legacy)?;
    Ok(format!(
        "Migrated project skills to {} and linked {} -> {}.\n",
        entity.display(),
        legacy.display(),
        PROJECT_SKILLS_LINK_TARGET
    ))
}

/// `ccteam remove <slug>` implementation.
///
/// Steps (in order):
/// 1. Refusal gate. Calls [`ccteam_core::refuses_active_session`]; if
///    it returns `Some(refusal)` and `opts.force` is false, the command
///    halts before any mutation. `--dry-run` still walks the rest of
///    the plan (reporting all steps as "would run") so the user gets a
///    full preview. Then stop-then-delete: tear down the project's
///    live chat-mode role sessions (`ccteam-chat-<slug>-*`) before
///    deregistering — `--dry-run` lists what it would stop.
/// 2. Resolve project_dir via `~/.ccteam/config.yaml::projects[]` so
///    arbitrary-path installs are honoured.
/// 3. Drop the slug from config.yaml::projects[] (atomic via
///    `config::save`'s tmp+rename). `--dry-run` prints the plan only.
/// 4. Unroster the running daemon's in-memory state. **F81 stub: this
///    skips the daemon-side cancel** — the F82 worktree will replace
///    `Orchestrator::unroster_project` with cancellation-token wiring;
///    until then, the daemon picks up the config change on its next
///    `spawn_new_rostered_projects` tick (eventual consistency).
/// 5. Remove orchestration state: `~/.ccteam/progress/<slug>.jsonl`
///    (or flex `~/.ccteam/progress/<slug>/` dir), then any
///    `~/.ccteam/inbox/<slug>/` and `~/.ccteam/control/<slug>/`
///    sub-trees that exist.
/// 6. `--purge`: delete exactly ccteam's project footprint —
///    `rm -rf <project>/.ccteam/` and ccteam's hook section inside
///    `<project>/.claude/settings.local.json` (surgically; file deleted
///    only if it collapses to empty). See [`purge_project_managed_paths`]
///    for the full KEEP/DELETE contract. Never touches `<project>/.env`,
///    ANY `.claude/agents/*.md` (all user files — ccteam seeds no
///    role), `CLAUDE.md` / `AGENTS.md`, or the user's `settings.json`
///    (CLAUDE.md §三 red line).
///
/// This is the reusable remove engine: the flat `ccteam remove` and the
/// grouped `ccteam project rm` both route here (the structured
/// [`RemoveReport`] doubles as the dry-run plan).
pub fn run_remove(paths: &CcteamPaths, slug: &str, opts: RemoveOptions) -> Result<RemoveReport> {
    let mut report = RemoveReport {
        slug: slug.to_string(),
        purge: opts.purge,
        dry_run: opts.dry_run,
        forced: opts.force,
        ..Default::default()
    };

    // 1. Refusal gate (CLAUDE.md §三).
    let refusal = ccteam_core::refuses_active_session(paths, slug)?;
    if let Some(r) = refusal {
        if !opts.force {
            // Halt before any mutation — user must let the work finish
            // or pass `--force`.
            report.refusal = Some(r.clone());
            bail!(
                "ccteam remove `{slug}`: {}. Re-run with `--force` to override.",
                r.message(slug)
            );
        } else {
            report
                .steps
                .push(format!("forced through guard: {}", r.message(slug)));
        }
    }

    // 2. Resolve project_dir via the config registry (so V0.4.2
    // arbitrary-path installs are deleted correctly even when the
    // slug doesn't sit under `paths.projects_root`).
    let registered = ccteam_core::lookup_project_in_config(&paths.root, slug)?;
    let project_dir = match &registered {
        Some(entry) => entry.path.clone(),
        // Fall back to `paths.project_dir(slug)` so `--purge` still
        // works on orphan slugs (state.json present but config entry
        // missing — the V0.4.5 ghost-entry case the PRD references).
        None => paths.project_dir(slug),
    };

    // 3. Config registry drop.
    if registered.is_some() {
        if opts.dry_run {
            report.steps.push(format!(
                "would drop config.yaml::projects entry for `{slug}` (path: {})",
                project_dir.display()
            ));
        } else {
            let removed = ccteam_core::remove_project_from_config(&paths.root, slug)?;
            if removed {
                report
                    .steps
                    .push(format!("removed config.yaml::projects entry for `{slug}`"));
            }
        }
    } else {
        report.steps.push(format!(
            "config.yaml::projects has no entry for `{slug}` (orphan / pre-V0.4.2 install)"
        ));
    }

    // 4. Daemon unroster. Write a per-slug trigger file; if the daemon
    // is alive it polls for these every 250ms (same pattern as the F86
    // shutdown trigger) and calls unroster_project(CancelReason::Removed).
    let trigger_path = unroster_trigger_path(slug);
    let daemon_up = ccteam_core::daemon::daemon_reachable(paths);
    if opts.dry_run {
        report.steps.push(if daemon_up {
            "would write unroster trigger + await daemon acknowledgment (≤5s)".to_string()
        } else {
            "would skip daemon unroster (daemon not running)".to_string()
        });
    } else if !daemon_up {
        report
            .steps
            .push("daemon unroster: skipped (daemon not running)".to_string());
    } else {
        match std::fs::write(&trigger_path, slug) {
            Err(err) => report.steps.push(format!(
                "daemon unroster: trigger write failed ({err}); \
                 daemon will pick up config drop on next rescan"
            )),
            Ok(()) => {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                let mut acknowledged = false;
                while std::time::Instant::now() < deadline {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    if !trigger_path.exists() {
                        acknowledged = true;
                        break;
                    }
                }
                if acknowledged {
                    report
                        .steps
                        .push("daemon unroster: acknowledged by daemon".to_string());
                } else {
                    let _ = std::fs::remove_file(&trigger_path);
                    report.steps.push(
                        "daemon unroster: sent (daemon did not acknowledge in 5s; \
                         will pick up on next rescan)"
                            .to_string(),
                    );
                }
            }
        }
    }

    // 5. Orchestration state cleanup under `~/.ccteam/`.
    let progress_path = paths.progress_jsonl(slug);
    let progress_dir = paths.progress_dir().join(slug); // flex shard dir
    let global_inbox_slug_dir = paths.inbox_dir().join(slug);
    let global_control_slug_dir = paths.control_dir().join(slug);

    for (label, path, is_dir) in [
        ("progress.jsonl", progress_path.clone(), false),
        ("progress shard dir", progress_dir.clone(), true),
        ("inbox/<slug>/ dir", global_inbox_slug_dir.clone(), true),
        ("control/<slug>/ dir", global_control_slug_dir.clone(), true),
    ] {
        let exists = if is_dir {
            path.is_dir()
        } else {
            path.is_file()
        };
        if !exists {
            continue;
        }
        if opts.dry_run {
            report
                .steps
                .push(format!("would remove {label} {}", path.display()));
        } else if is_dir {
            std::fs::remove_dir_all(&path).with_context(|| format!("rm -rf {}", path.display()))?;
            report
                .steps
                .push(format!("removed {label} {}", path.display()));
        } else {
            std::fs::remove_file(&path).with_context(|| format!("rm {}", path.display()))?;
            report
                .steps
                .push(format!("removed {label} {}", path.display()));
        }
    }

    // 6. Optional `--purge`: project-local ccteam-managed paths.
    if opts.purge {
        purge_project_managed_paths(&project_dir, opts.dry_run, &mut report)?;
        // V0.6.5 F151 — also clean `~/.ccteam/state/im/registry/<slug>/`. The
        // F146 registry is the daemon's bot lifecycle SoT, so without
        // this cleanup `list_bots()` still surfaces stale BotRegistration
        // entries after the workflow.yaml is gone → daemon can spawn an
        // orphan session.
        purge_imd_registry_for_slug(&paths.root, slug, opts.dry_run, &mut report)?;
    }

    Ok(report)
}

/// Purge `~/.ccteam/state/im/registry/<slug>/`.
///
/// **Strategy:** for each registered role under the slug, call
/// [`ccteam_im::unregister_bot_in`] first — this is the in-process
/// equivalent of the `chat_unregister_bot` MCP tool. It deletes the
/// `<role>.json` registry file *and* the `<role>.heartbeat` sidecar,
/// which is exactly what the daemon's registry watcher observes to
/// close the session gracefully. After all roles are unregistered
/// (or if the registry dir is empty / malformed), `rm -rf` the
/// `<slug>/` dir to clean any leftover files (e.g. stale heartbeats
/// from a previous unregister/re-register cycle that left a sidecar
/// orphan).
///
/// Works whether the daemon is running or not — `unregister_bot_in`
/// is pure file IO, no daemon RPC.
fn purge_imd_registry_for_slug(
    ccteam_root: &std::path::Path,
    slug: &str,
    dry_run: bool,
    report: &mut RemoveReport,
) -> Result<()> {
    let slug_dir = ccteam_im::registry_root_in(ccteam_root).join(slug);
    if !slug_dir.exists() {
        // Nothing to clean — non-chat slug or already pristine. Stay
        // silent (don't add a "nothing to do" step row that clutters
        // dry-run output).
        return Ok(());
    }

    // Enumerate roles via list_bots_in (so we route through the F146
    // MCP-equivalent surface). Falls back to empty list on parse errors;
    // the final rm -rf still catches whatever remains.
    let bots = ccteam_im::list_bots_in(ccteam_root, Some(slug)).unwrap_or_default();
    let role_count = bots.len();

    if dry_run {
        // Count JSON files even if list_bots_in skipped malformed rows.
        let json_count = std::fs::read_dir(&slug_dir)
            .map(|it| {
                it.filter_map(|e| e.ok())
                    .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("json"))
                    .count()
            })
            .unwrap_or(0);
        let noun = if json_count == 1 {
            "JSON file"
        } else {
            "JSON files"
        };
        report.steps.push(format!(
            "would purge state/im/registry/{slug}/ ({json_count} {noun})"
        ));
        return Ok(());
    }

    // Step 6a — per-role unregister (MCP-equivalent in-process call).
    // Idempotent miss is fine; just records the path that *was* there.
    for reg in bots {
        match ccteam_im::unregister_bot_in(ccteam_root, &reg.workflow_slug, &reg.role) {
            Ok((removed, path)) => {
                if removed {
                    report.steps.push(format!(
                        "unregistered bot `{}` (deleted {})",
                        reg.role,
                        path.display()
                    ));
                }
            }
            Err(err) => {
                // Don't bail — the rm -rf below is the fallback.
                report.steps.push(format!(
                    "unregister bot `{}` failed ({err}); will fall back to rm -rf",
                    reg.role
                ));
            }
        }
    }

    // Step 6b — final sweep. Catches: heartbeat sidecars whose
    // registration JSON was already gone, malformed registration
    // files list_bots_in skipped, or the empty slug dir itself.
    if slug_dir.exists() {
        std::fs::remove_dir_all(&slug_dir)
            .with_context(|| format!("rm -rf {}", slug_dir.display()))?;
        report.steps.push(format!(
            "purged state/im/registry/{slug}/ ({role_count} role{} cleared)",
            if role_count == 1 { "" } else { "s" }
        ));
    }

    Ok(())
}

/// Helper for `run_remove --purge` — deletes exactly ccteam's own
/// footprint inside `<project>/` (or, under `--dry-run`, just records
/// the planned step). A project's on-disk ccteam footprint is `.ccteam/`
/// (state.json and the rest of ccteam's per-project state) plus any ccteam hook entries an earlier
/// version left inside
/// `.claude/settings.local.json`. (ccteam seeds NO role, so there is
/// no ccteam-owned persona to purge.)
///
/// **DELETE** (ccteam-managed only):
/// - `<project>/.ccteam/` — state.json and everything else ccteam keeps per project.
/// - ccteam's own hook entries inside `<project>/.claude/settings.local.json`
///   (surgically, via [`ccteam_core::remove_ccteam_hooks`]). If stripping
///   them leaves the file an empty object, the now-vestigial file is deleted.
///
/// **KEEP (never touched):**
/// - ALL of `<project>/.claude/agents/*.md` — every role file is a user
///   file (including a legacy ccteam-seeded `cto.md`).
/// - `<project>/CLAUDE.md` / `AGENTS.md` (project knowledge = vendor-native).
/// - `<project>/.env` (user-controlled secrets — CLAUDE.md §三 red line).
/// - The user's `<project>/.claude/settings.json` (ccteam manages only
///   the `settings.local.json` layer, never the committed one).
/// - All business code. If the user wants the whole tree gone they can
///   `rm -rf <project>` themselves; the `--purge` contract is strictly
///   ccteam-footprint-only.
fn purge_project_managed_paths(
    project_dir: &std::path::Path,
    dry_run: bool,
    report: &mut RemoveReport,
) -> Result<()> {
    // 1. `.ccteam/` dir — state.json and everything else ccteam keeps per project.
    let ccteam_dir = project_dir.join(".ccteam");
    if ccteam_dir.is_dir() {
        if dry_run {
            report
                .steps
                .push(format!("would purge .ccteam/ ({})", ccteam_dir.display()));
        } else {
            std::fs::remove_dir_all(&ccteam_dir)
                .with_context(|| format!("rm -rf {}", ccteam_dir.display()))?;
            report
                .steps
                .push(format!("purged .ccteam/ ({})", ccteam_dir.display()));
        }
    }

    // 2. v0.9.0 W2 (F6.1) — ccteam no longer seeds any role, and a project's
    // `.claude/agents/*.md` (including a legacy `cto.md`) are USER files:
    // `remove` never deletes them.

    // 3. ccteam's hook section inside `.claude/settings.local.json`,
    // removed surgically so any operator-authored keys/hooks survive.
    // If the strip empties the file, delete the vestigial object.
    let settings_local = project_dir.join(".claude").join("settings.local.json");
    let scrub = ccteam_core::remove_ccteam_hooks(&settings_local, dry_run)?;
    use ccteam_core::CcteamHookScrubAction as A;
    match scrub.action {
        A::NotFound | A::NoChangeNeeded => {}
        // Purge is explicit cleanup: refuse rather than silently skip a file
        // it could not inspect.
        A::Unreadable { error } => {
            anyhow::bail!(
                "cannot purge ccteam entries from {}: cannot read it ({error})",
                settings_local.display()
            );
        }
        A::Unparseable { error } => {
            anyhow::bail!(
                "cannot purge ccteam entries from {}: not valid JSON ({error}); fix or delete it",
                settings_local.display()
            );
        }
        A::WouldRemove { entries } => {
            report.steps.push(format!(
                "would strip {entries} ccteam hook entr{} from .claude/settings.local.json ({})",
                if entries == 1 { "y" } else { "ies" },
                settings_local.display()
            ));
        }
        A::Removed { entries } => {
            report.steps.push(format!(
                "stripped {entries} ccteam hook entr{} from .claude/settings.local.json ({})",
                if entries == 1 { "y" } else { "ies" },
                settings_local.display()
            ));
        }
        A::RemovedNowEmpty { entries } => {
            // The file existed only to carry ccteam's hooks — the scrub
            // deleted it.
            report.steps.push(format!(
                "stripped {entries} ccteam hook entr{} and removed now-empty \
                 .claude/settings.local.json ({})",
                if entries == 1 { "y" } else { "ies" },
                settings_local.display()
            ));
        }
    }

    // Paranoia: confirm `.env` survived (if a future refactor widens the
    // purge tree this surfaces in tests immediately).
    let env_file = project_dir.join(".env");
    if env_file.exists() {
        report
            .steps
            .push(format!("preserved {}", env_file.display()));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use super::*;
    use ccteam_core::{disable_tool_surface_bootstrap_for_tests, progress};
    use tempfile::TempDir;

    /// Disable tool-surface ~/.claude/ mutation for the whole test
    /// binary. These tests exercise CLI command rendering, not the
    /// agent symlink chain — that's tested separately in
    /// crates/ccteam-core/tests/tool_surface_e2e_test.rs with
    /// CLAUDE_CONFIG_HOME isolation.
    static DISABLE_TOOL_SURFACE: OnceLock<()> = OnceLock::new();
    fn ensure_isolation() {
        DISABLE_TOOL_SURFACE.get_or_init(disable_tool_surface_bootstrap_for_tests);
    }

    /// Every test builds its paths here, so this is the one place that keeps a
    /// project creation (`pre_trust_project`) off the developer's real
    /// `~/.claude.json` — tests that forgot `ensure_isolation()` used to leak
    /// their tempdirs into it.
    fn fresh_paths(tmp: &TempDir) -> CcteamPaths {
        ensure_isolation();
        CcteamPaths {
            root: tmp.path().join("home"),
            projects_root: tmp.path().join("projects"),
        }
    }

    #[cfg(unix)]
    fn fake_daemon(paths: &CcteamPaths) -> std::os::unix::net::UnixListener {
        let socket = ccteam_core::daemon::daemon_socket_path(paths);
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        std::os::unix::net::UnixListener::bind(socket).unwrap()
    }

    /// Deterministic slug wrapper: bootstrap directly via the core
    /// helper (the LLM/auto-slug path was removed with the rest of
    /// `run_new`).
    fn run_new_t4(paths: &CcteamPaths, request: &str, team: &str) -> Result<String> {
        let slug = ccteam_core::pick_unused_slug(paths, request, team)?;
        ccteam_core::bootstrap_project(paths, &slug, request, team)?;
        Ok(slug)
    }

    /// A tracked row from a fixture gateway state renders one row per
    /// session with its VENDOR + SID, and a **codex** session shows
    /// `live` (tracked ⇒ live regardless of vendor, no false
    /// "registered, not running").
    #[test]
    fn render_sessions_table_codex_tracked_is_live_with_vendor() {
        let tracked = vec![
            ccteam_im::gateway::TrackedSessionRow {
                sid: "s1".into(),
                project: "alpha".into(),
                role: "reviewer".into(),
                vendor: "claude".into(),
                permission_mode: "skip".into(),
                last_active: "2024-01-01T00:00:00Z".into(),
                title: None,
            },
            ccteam_im::gateway::TrackedSessionRow {
                sid: "s2".into(),
                project: "alpha".into(),
                role: "builder".into(),
                vendor: "codex".into(),
                permission_mode: "hitl".into(),
                last_active: "2024-01-02T00:00:00Z".into(),
                title: None,
            },
        ];
        let out = render_sessions_table(&tracked, true);

        // Header carries the new VENDOR + LAST ACTIVE columns alongside
        // SLUG/SID/ROLE.
        assert!(out.contains("SLUG"));
        assert!(out.contains("SID"));
        assert!(out.contains("ROLE"));
        assert!(out.contains("VENDOR"));
        assert!(out.contains("LAST ACTIVE"));

        // Both rows present with their sid + vendor.
        let claude_line = out.lines().find(|l| l.contains("s1")).expect("claude row");
        assert!(claude_line.contains("reviewer"), "{claude_line}");
        assert!(claude_line.contains("claude"), "{claude_line}");
        assert!(claude_line.contains("live"), "{claude_line}");

        let codex_line = out.lines().find(|l| l.contains("s2")).expect("codex row");
        assert!(codex_line.contains("builder"), "{codex_line}");
        assert!(codex_line.contains("codex"), "{codex_line}");
        // BUG-5: codex tracked session is live, never "registered, not running".
        assert!(codex_line.contains("live"), "{codex_line}");
        assert!(
            !out.contains("registered, not running"),
            "BUG-5 regression: false not-running note returned: {out}"
        );

        // v0.8.22 P0-3 — rows order by last_active desc: s2 (2024-01-02) is
        // more recent than s1 (2024-01-01), so it must render first.
        let s1_pos = out.find("s1").expect("s1 present");
        let s2_pos = out.find("s2").expect("s2 present");
        assert!(
            s2_pos < s1_pos,
            "more recently active s2 must sort before s1: {out}"
        );
    }

    /// `ccteam session ls` surfaces the session-title system: a titled
    /// session shows its title in a TITLE column; an untitled one falls
    /// back to `-` (role/sid stay exactly as today alongside it).
    #[test]
    fn render_sessions_table_shows_title_with_fallback() {
        let tracked = vec![
            ccteam_im::gateway::TrackedSessionRow {
                sid: "s1".into(),
                project: "alpha".into(),
                role: "reviewer".into(),
                vendor: "claude".into(),
                permission_mode: "skip".into(),
                last_active: "2024-01-02T00:00:00Z".into(),
                title: Some("Fix the login bug".into()),
            },
            ccteam_im::gateway::TrackedSessionRow {
                sid: "s2".into(),
                project: "alpha".into(),
                role: "builder".into(),
                vendor: "codex".into(),
                permission_mode: "skip".into(),
                last_active: "2024-01-01T00:00:00Z".into(),
                title: None,
            },
        ];
        let out = render_sessions_table(&tracked, true);

        assert!(
            out.contains("TITLE"),
            "header must carry a TITLE column: {out}"
        );
        let titled_line = out.lines().find(|l| l.contains("s1")).expect("titled row");
        assert!(titled_line.contains("Fix the login bug"), "{titled_line}");
        let untitled_line = out
            .lines()
            .find(|l| l.contains("s2"))
            .expect("untitled row");
        assert!(
            untitled_line.contains(" - "),
            "an untitled session's TITLE cell falls back to `-`: {untitled_line}"
        );
    }

    /// Daemon down degrades tracked rows to `registered (daemon down)`.
    #[test]
    fn render_sessions_table_daemon_down() {
        let tracked = vec![ccteam_im::gateway::TrackedSessionRow {
            sid: "s1".into(),
            project: "alpha".into(),
            role: "cto".into(),
            vendor: "claude".into(),
            permission_mode: "skip".into(),
            last_active: "2024-01-01T00:00:00Z".into(),
            title: None,
        }];
        let out = render_sessions_table(&tracked, false);

        let tracked_line = out.lines().find(|l| l.contains("s1")).expect("tracked");
        assert!(
            tracked_line.contains("registered (daemon down)"),
            "{tracked_line}"
        );
        // Exactly one data row (s1).
        assert_eq!(out.matches("s1").count(), 1, "{out}");
    }

    #[test]
    fn stall_verdict_classifies_silence_tiers() {
        // D4: pure age can warn, but only a file-backed watchdog timeout
        // (`chat_turn_timeout` / stuck:true in progress.jsonl) may say STUCK.
        assert_eq!(stall_verdict(None, 0), "OK");
        assert_eq!(stall_verdict(None, 5 * 60), "warn");
        assert_eq!(stall_verdict(None, 15 * 60), "warn");
        assert_eq!(stall_verdict(None, 30 * 60), "warn");
        let timeout = serde_json::json!({
            "event": ccteam_core::progress::CHAT_TURN_TIMEOUT,
            "stuck": true,
        });
        assert_eq!(stall_verdict(Some(&timeout), 0), "STUCK");
        let shint = stall_takeover_hint_for_session("dev-checkout", "s42", "stuck", "31m");
        assert_eq!(
            shint, "dev-checkout s42 stuck 31m → /chat/s/s42",
            "terse attention line: fact + direct web-chat path, no boilerplate",
        );
    }

    #[test]
    fn legacy_state_json_without_team_field_loads_as_dev() {
        // F13 backwards-compat: state.json files written by pre-M3.1
        // ccteam don't have a `team` field; serde default kicks in.
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("state.json");
        // Hand-rolled JSON missing the `team` key:
        let body = r#"{
            "slug": "legacy",
            "created_at": "2026-05-01T00:00:00Z",
            "claude_session_id": null,
            "claude_pid": null,
            "phase_state": "idle",
            "current_phase": "",
            "parallelism": "solo",
            "phase_history": [],
            "auto_loop_cycle_count": 0,
            "cost_used_usd": 0.0,
            "soft_warn_threshold_usd": 20.0,
            "hard_kill_threshold_usd": 200.0,
            "context_tokens_used": 0,
            "context_reset_threshold_tokens": 600000,
            "context_reset_count": 0,
            "last_progress_event_at": null,
            "last_event_type": null,
            "last_user_interaction_at": "2026-05-01T00:00:00Z",
            "user_attached": false,
            "user_pause_pending": false
        }"#;
        std::fs::write(&path, body).unwrap();
        let s = ProjectState::load(&path).unwrap();
        assert_eq!(s.team, "dev");
    }

    #[test]
    fn run_ls_text_says_no_projects_when_empty() {
        let tmp = TempDir::new().unwrap();
        let paths = fresh_paths(&tmp);
        let body = run_ls(&paths, OutputFormat::Text).unwrap();
        assert!(body.contains("no projects"));
    }

    #[test]
    fn run_ls_json_emits_orchestrator_block_with_active_count() {
        ensure_isolation();
        let tmp = TempDir::new().unwrap();
        let paths = fresh_paths(&tmp);
        run_new_t4(&paths, "demo one", "dev").unwrap();
        run_new_t4(&paths, "demo two", "dev").unwrap();

        let body = run_ls(&paths, OutputFormat::Json).unwrap();
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["projects"].as_array().unwrap().len(), 2);
        assert_eq!(v["orchestrator"]["active_count"], 0);
        assert_eq!(v["orchestrator"]["max_concurrent"], 1);
    }

    #[test]
    fn f27_run_ls_text_reports_daemon_down_when_socket_unreachable() {
        // F27 — `ls` text output annotates daemon health on its first
        // line so users can disambiguate "no projects" from "daemon
        // never came up".
        let tmp = TempDir::new().unwrap();
        let paths = fresh_paths(&tmp);
        let body = run_ls(&paths, OutputFormat::Text).unwrap();
        let first_line = body.lines().next().unwrap_or("");
        assert!(
            first_line == "daemon: down",
            "expected first line `daemon: down`; got: {first_line}",
        );
    }

    #[test]
    fn f27_run_ls_json_orchestrator_running_is_bool() {
        // F27 — `orchestrator.running` was hardcoded `null` pre-V0.2.1;
        // now it's a real bool gated on socket reachability so MCP /
        // meta-agent consumers can treat it as a status field.
        let tmp = TempDir::new().unwrap();
        let paths = fresh_paths(&tmp);
        let body = run_ls(&paths, OutputFormat::Json).unwrap();
        let v: Value = serde_json::from_str(&body).unwrap();
        let running = &v["orchestrator"]["running"];
        assert!(
            running.is_boolean(),
            "expected orchestrator.running:bool; got: {running:?}",
        );
        // No MCP socket listener → must be false.
        assert_eq!(running.as_bool(), Some(false));
    }

    #[test]
    fn f27_run_ls_text_reports_daemon_up_on_reachable_socket() {
        let tmp = TempDir::new().unwrap();
        let paths = fresh_paths(&tmp);
        let _daemon = fake_daemon(&paths);
        let body = run_ls(&paths, OutputFormat::Text).unwrap();
        assert!(
            body.starts_with("daemon: up"),
            "expected `daemon: up` head line on reachable socket; got:\n{body}",
        );
    }

    #[test]
    fn run_show_json_includes_state_and_artifacts() {
        ensure_isolation();
        let tmp = TempDir::new().unwrap();
        let paths = fresh_paths(&tmp);
        let slug = run_new_t4(&paths, "demo", "dev").unwrap();
        let body = run_show(&paths, &slug, OutputFormat::Json).unwrap();
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["state"]["slug"], slug);
        // v0.8.6: `.ccteam/` keeps only state.json at creation, so
        // there is no `spec` artifact to surface.
        assert!(
            v["artifacts"].as_object().unwrap().is_empty(),
            "v0.8.6: no .ccteam/*.md artifacts; got: {}",
            v["artifacts"],
        );
    }

    #[test]
    fn run_show_errors_for_missing_slug() {
        let tmp = TempDir::new().unwrap();
        let paths = fresh_paths(&tmp);
        let err = run_show(&paths, "ghost", OutputFormat::Text).unwrap_err();
        assert!(format!("{err:#}").contains("ghost"));
    }

    /// Build `InitOptions` that targets a slug inside the tempdir so
    /// tests don't accidentally try to install ccteam in the ccteam repo
    /// cwd (which is fail-loud).
    fn init_opts_targeting_tmp(tmp: &TempDir, slug: &str) -> InitOptions {
        InitOptions {
            install_in: Some(tmp.path().join(slug)),
            ..InitOptions::default()
        }
    }

    /// Bare values are scoped to the per-user identity namespace;
    /// `:`-bearing values pass through verbatim; whitespace-only
    /// collapses to `None`.
    #[test]
    fn normalize_owner_scopes_bare_and_keeps_qualified() {
        assert_eq!(normalize_owner("alice").as_deref(), Some("user:alice"));
        assert_eq!(normalize_owner("user:u1").as_deref(), Some("user:u1"));
        assert_eq!(
            normalize_owner("telegram:123").as_deref(),
            Some("telegram:123")
        );
        assert_eq!(
            normalize_owner("  spaced  ").as_deref(),
            Some("user:spaced")
        );
        assert_eq!(normalize_owner("   "), None);
        assert_eq!(normalize_owner(""), None);
    }

    /// `--owner` stamps `ProjectState.owner`, normalizes bare →
    /// `user:`, and overrides an existing owner on re-init WITHOUT
    /// `--force`; a re-init without `--owner` preserves the existing
    /// owner.
    #[test]
    fn run_init_owner_sets_normalizes_and_overrides() {
        let tmp = TempDir::new().unwrap();
        let paths = fresh_paths(&tmp);
        let dir = tmp.path().join("owned-demo");
        let state_path = dir.join(".ccteam").join("state.json");

        // 1. `--owner user:u1` → verbatim (already qualified).
        run_init(
            &paths,
            InitOptions {
                install_in: Some(dir.clone()),
                owner: Some("user:u1".into()),
                ..InitOptions::default()
            },
        )
        .unwrap();
        let st = ccteam_core::ProjectState::load(&state_path).unwrap();
        assert_eq!(st.owner.as_deref(), Some("user:u1"));

        // 2. re-init WITHOUT `--owner` preserves the existing owner (no force).
        run_init(
            &paths,
            InitOptions {
                install_in: Some(dir.clone()),
                ..InitOptions::default()
            },
        )
        .unwrap();
        let st = ccteam_core::ProjectState::load(&state_path).unwrap();
        assert_eq!(
            st.owner.as_deref(),
            Some("user:u1"),
            "re-init without --owner must preserve the existing owner"
        );

        // 3. re-init WITH a new bare `--owner` overrides (no `--force`) and is
        //    scoped to the per-user identity namespace.
        run_init(
            &paths,
            InitOptions {
                install_in: Some(dir.clone()),
                owner: Some("u2".into()),
                ..InitOptions::default()
            },
        )
        .unwrap();
        let st = ccteam_core::ProjectState::load(&state_path).unwrap();
        assert_eq!(
            st.owner.as_deref(),
            Some("user:u2"),
            "bare --owner is scoped to user: and overrides without --force"
        );
    }

    /// A plain `ccteam init` (no `--owner`) leaves `owner == None`.
    #[test]
    fn run_init_without_owner_leaves_owner_none() {
        let tmp = TempDir::new().unwrap();
        let paths = fresh_paths(&tmp);
        run_init(&paths, init_opts_targeting_tmp(&tmp, "ownerless-demo")).unwrap();
        let state_path = tmp
            .path()
            .join("ownerless-demo")
            .join(".ccteam")
            .join("state.json");
        let st = ccteam_core::ProjectState::load(&state_path).unwrap();
        assert!(st.owner.is_none(), "no --owner ⇒ owner stays None");
    }

    #[test]
    fn run_init_creates_global_skeleton_and_unpacks_helpers() {
        let tmp = TempDir::new().unwrap();
        let paths = fresh_paths(&tmp);
        let report = run_init(&paths, init_opts_targeting_tmp(&tmp, "scaffold-demo")).unwrap();
        // v0.8.6 D1.1: init creates exactly the canonical home-layout
        // manifest. `hooks/` is materialized by the dispatcher install
        // step rather than the skeleton loop, but it must still exist.
        for sub in ccteam_core::canonical_home_dirs() {
            assert!(
                paths.root.join(sub).is_dir(),
                "init must create canonical home dir {}",
                paths.root.join(sub).display()
            );
        }
        // The orchestrator-era subdirs are no longer created by init —
        // nothing reads them post-W2 and they used to trip the doctor
        // home-drift check on a brand-new install.
        for dead in ["phases", "inbox", "control"] {
            assert!(
                !paths.root.join(dead).exists(),
                "init must NOT create orchestrator-era dir {}",
                paths.root.join(dead).display()
            );
        }
        assert!(report.contains("ccteam init"));
        assert!(report.contains("next"));
    }

    /// Regression: a brand-new `ccteam init` must not create any
    /// top-level `~/.ccteam` directory outside the canonical manifest
    /// (`canonical_home_dirs()`). Init once stamped
    /// `phases/templates/inbox/control` — a fresh install reported four
    /// self-inflicted drift dirs on the very next `ccteam doctor`.
    #[test]
    fn run_init_leaves_no_home_layout_drift() {
        let tmp = TempDir::new().unwrap();
        let paths = fresh_paths(&tmp);
        run_init(&paths, init_opts_targeting_tmp(&tmp, "drift-demo")).unwrap();
        // Re-derive the same drift set `ccteam doctor` reports: any
        // top-level dir under `~/.ccteam` not in the canonical manifest.
        let drift: Vec<String> = std::fs::read_dir(&paths.root)
            .unwrap()
            .flatten()
            .filter(|e| e.path().is_dir())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|name| !ccteam_core::canonical_home_dirs().contains(&name.as_str()))
            .collect();
        assert!(
            drift.is_empty(),
            "a fresh `ccteam init` must produce zero home drift; got: {drift:?}",
        );
    }

    #[test]
    fn run_init_is_idempotent_and_never_overwrites_project_files() {
        // The only knowledge file init writes is the empty-project `AGENTS.md`
        // placeholder; once the user has edited it, no re-run (not even
        // `--force`) may touch it.
        let tmp = TempDir::new().unwrap();
        let paths = fresh_paths(&tmp);
        run_init(&paths, init_opts_targeting_tmp(&tmp, "idem-demo")).unwrap();
        let path = tmp.path().join("idem-demo").join("AGENTS.md");
        std::fs::write(&path, "USER EDIT").unwrap();
        let workflow = tmp.path().join("idem-demo/.ccteam/workflow.yaml");
        std::fs::write(&workflow, "budgets_v060: {}\n").unwrap();
        run_init(&paths, init_opts_targeting_tmp(&tmp, "idem-demo")).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "USER EDIT");
        run_init(
            &paths,
            InitOptions {
                force: true,
                install_in: Some(tmp.path().join("idem-demo")),
                ..InitOptions::default()
            },
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "USER EDIT");
        assert_eq!(
            std::fs::read_to_string(&workflow).unwrap(),
            "budgets_v060: {}\n"
        );
    }

    /// Fresh install scaffolds the project skeleton AND registers in
    /// config.yaml.
    #[test]
    fn run_init_fresh_install_scaffolds_and_registers() {
        let tmp = TempDir::new().unwrap();
        let paths = fresh_paths(&tmp);
        let target = tmp.path().join("f72-fresh");
        run_init(
            &paths,
            InitOptions {
                install_in: Some(target.clone()),
                slug: Some("f72-fresh".into()),
                team: Some("dev".into()),
                ..InitOptions::default()
            },
        )
        .unwrap();
        assert!(target.join(".ccteam").join("state.json").is_file());
        // Issue #222 — init writes exactly what every other create entry writes
        // (they share `ccteam_core::create_project`): no workflow.yaml, no
        // CLAUDE.md, just the state, the AGENTS.md placeholder and the ignore.
        let mut files = Vec::new();
        let mut stack = vec![target.clone()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    files.push(
                        path.strip_prefix(&target)
                            .unwrap()
                            .to_string_lossy()
                            .into_owned(),
                    );
                }
            }
        }
        files.sort();
        assert_eq!(files, [".ccteam/state.json", ".gitignore", "AGENTS.md"]);
        // v0.9.0 (engine neutralization): fresh init seeds NO role — the default
        // session is roleless (bare vendor reads the project CLAUDE.md/AGENTS.md).
        assert!(
            !target
                .join(".claude")
                .join("agents")
                .join("cto.md")
                .exists(),
            "v0.9.0: init seeds no cto.md (roleless default)"
        );
        // v0.8.6: init no longer writes the `.ccteam/agents` neutral copy
        // nor the `.ccteam/skills` placeholder layout — `.ccteam/` holds
        // only state.json.
        assert!(
            !target.join(".ccteam").join("agents").exists(),
            "v0.8.6: .ccteam/agents neutral copy must NOT be written",
        );
        assert!(
            !target.join(".ccteam").join("skills").exists(),
            "v0.8.6: .ccteam/skills placeholder must NOT be written",
        );

        let cfg = ccteam_core::load_ccteam_config(&paths.root).unwrap();
        assert_eq!(cfg.projects.len(), 1);
        assert_eq!(cfg.projects[0].slug, "f72-fresh");
        assert_eq!(cfg.projects[0].team, "dev");
    }

    #[test]
    fn run_init_next_block_names_shortest_path_and_role_modes() {
        let tmp = TempDir::new().unwrap();
        let paths = fresh_paths(&tmp);
        let out = run_init(
            &paths,
            InitOptions {
                install_in: Some(tmp.path().join("onboard-demo")),
                slug: Some("onboard-demo".into()),
                team: Some("dev".into()),
                ..InitOptions::default()
            },
        )
        .unwrap();
        for needle in [
            "1. install:",
            "2. init:",
            "3. config:",
            "4. start:",
            "5. cd:",
            "sessions are roleless by default",
            "install or author work-roles in .claude/agents/<role>.md",
            "docs/quickstart.md",
        ] {
            assert!(
                out.contains(needle),
                "init next block missing {needle:?}:\n{out}"
            );
        }
    }

    /// `ccteam init` without `--mode` defaults to artifact-driven; no
    /// `__lead.md` is scaffolded.
    #[test]
    fn run_init_default_mode_does_not_scaffold_lead() {
        ensure_isolation();
        let tmp = TempDir::new().unwrap();
        let paths = fresh_paths(&tmp);
        let target = tmp.path().join("artifact-default");
        run_init(
            &paths,
            InitOptions {
                install_in: Some(target.clone()),
                ..InitOptions::default()
            },
        )
        .unwrap();
        let lead = target.join(".claude").join("agents").join("__lead.md");
        assert!(
            !lead.exists(),
            "__lead.md must NOT be scaffolded in default mode"
        );
        assert!(
            !target.join(".ccteam").join("workflow.yaml").exists(),
            "init must NOT scaffold a workflow.yaml (issue #222)",
        );
        // docs-local issue #212 — init writes no Claude settings at all.
        assert!(
            !target.join(".claude").join("settings.local.json").exists(),
            "init must NOT create .claude/settings.local.json",
        );
    }

    /// Re-running on an existing ccteam project preserves the user's files
    /// (AGENTS.md, agents/*.md) and the recorded team and owner.
    #[test]
    fn run_init_refresh_preserves_user_files_team_and_owner() {
        let tmp = TempDir::new().unwrap();
        let paths = fresh_paths(&tmp);
        let target = tmp.path().join("f72-refresh");
        run_init(
            &paths,
            InitOptions {
                install_in: Some(target.clone()),
                team: Some("ops".into()),
                owner: Some("user:u1".into()),
                ..InitOptions::default()
            },
        )
        .unwrap();
        std::fs::write(target.join("AGENTS.md"), "USER GUIDE\n").unwrap();
        // v0.9.0: init no longer creates `.claude/agents/`; the user authors it.
        std::fs::create_dir_all(target.join(".claude").join("agents")).unwrap();
        std::fs::write(
            target.join(".claude").join("agents").join("cto.md"),
            "USER AGENT\n",
        )
        .unwrap();

        // Re-run: refresh should preserve user files.
        run_init(
            &paths,
            InitOptions {
                install_in: Some(target.clone()),
                ..InitOptions::default()
            },
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(target.join("AGENTS.md")).unwrap(),
            "USER GUIDE\n"
        );
        assert_eq!(
            std::fs::read_to_string(target.join(".claude").join("agents").join("cto.md")).unwrap(),
            "USER AGENT\n"
        );
        let state =
            ccteam_core::ProjectState::load(&target.join(".ccteam").join("state.json")).unwrap();
        assert_eq!(state.team, "ops", "a plain re-run keeps the recorded team");
        assert_eq!(state.owner.as_deref(), Some("user:u1"));
    }

    /// docs-local issue #212 — re-running `ccteam init` on a project an
    /// earlier version initialized strips the Claude Code hooks it wrote into
    /// `.claude/settings.local.json`, keeping every other key; a file left
    /// holding nothing is removed.
    #[test]
    fn run_init_refresh_strips_old_ccteam_hooks() {
        ensure_isolation();
        let tmp = TempDir::new().unwrap();
        let paths = fresh_paths(&tmp);
        let target = tmp.path().join("old-hooks");
        let opts = || InitOptions {
            install_in: Some(target.clone()),
            ..InitOptions::default()
        };
        run_init(&paths, opts()).unwrap();
        let local = target.join(".claude").join("settings.local.json");
        std::fs::create_dir_all(local.parent().unwrap()).unwrap();
        let hook_sh = paths.hooks_dir().join("hook.sh");
        let hook_sh = hook_sh.display();
        std::fs::write(
            &local,
            format!(
                r#"{{"env":{{"CCTEAM_HOME":"/x"}},"hooks":{{"Stop":[{{"hooks":[{{"type":"command","command":"{hook_sh} progress-append Stop","async":true}}]}}]}}}}"#
            ),
        )
        .unwrap();

        run_init(&paths, opts()).unwrap();
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&local).unwrap()).unwrap();
        assert_eq!(v, serde_json::json!({"env": {"CCTEAM_HOME": "/x"}}));

        // Only ccteam hooks left → the file goes away.
        std::fs::write(
            &local,
            format!(
                r#"{{"hooks":{{"Stop":[{{"hooks":[{{"type":"command","command":"{hook_sh} progress-append Stop"}}]}}]}}}}"#
            ),
        )
        .unwrap();
        run_init(&paths, opts()).unwrap();
        assert!(!local.exists(), "hooks-only settings.local.json removed");
    }

    /// docs-local issue #212 — an empty or invalid settings.local.json never
    /// fails `ccteam init` (fresh or re-run); the file is left as it was and
    /// the project is fully initialized.
    #[test]
    fn run_init_tolerates_unparseable_settings_local() {
        ensure_isolation();
        for (name, body) in [("empty", ""), ("comma", "{\"model\": \"opus\",}")] {
            let tmp = TempDir::new().unwrap();
            let paths = fresh_paths(&tmp);
            let target = tmp.path().join(name);
            let local = target.join(".claude").join("settings.local.json");
            std::fs::create_dir_all(local.parent().unwrap()).unwrap();
            std::fs::write(&local, body).unwrap();
            let opts = || InitOptions {
                install_in: Some(target.clone()),
                ..InitOptions::default()
            };
            run_init(&paths, opts()).unwrap_or_else(|e| panic!("{name}: fresh init: {e:#}"));
            assert!(target.join(".ccteam").join("state.json").exists());
            run_init(&paths, opts()).unwrap_or_else(|e| panic!("{name}: re-init: {e:#}"));
            assert_eq!(std::fs::read_to_string(&local).unwrap(), body, "{name}");
        }
    }

    /// The init receipt names a read failure as such, not as invalid JSON.
    #[test]
    fn scrub_note_distinguishes_unreadable_from_unparseable() {
        use ccteam_core::{CcteamHookScrubAction as A, CcteamHookScrubReport};
        let note = |action| {
            scrub_note(&CcteamHookScrubReport {
                target: "x".into(),
                action,
            })
            .unwrap()
        };
        let read = note(A::Unreadable {
            error: "Is a directory (os error 21)".into(),
        });
        assert!(
            read.contains("cannot read") && !read.contains("JSON"),
            "{read}"
        );
        let parse = note(A::Unparseable {
            error: "EOF while parsing".into(),
        });
        assert!(parse.contains("not valid JSON"), "{parse}");
    }

    /// `--force` re-stamps the team on a refresh; it never overwrites a project file.
    #[test]
    fn run_init_force_restamps_team_and_keeps_project_files() {
        let tmp = TempDir::new().unwrap();
        let paths = fresh_paths(&tmp);
        let target = tmp.path().join("f72-force");
        run_init(
            &paths,
            InitOptions {
                install_in: Some(target.clone()),
                team: Some("ops".into()),
                ..InitOptions::default()
            },
        )
        .unwrap();
        std::fs::write(target.join("AGENTS.md"), "USER GUIDE\n").unwrap();
        run_init(
            &paths,
            InitOptions {
                install_in: Some(target.clone()),
                force: true,
                ..InitOptions::default()
            },
        )
        .unwrap();
        let state =
            ccteam_core::ProjectState::load(&target.join(".ccteam").join("state.json")).unwrap();
        assert_eq!(state.team, "dev", "--force re-stamps the default team");
        assert_eq!(
            std::fs::read_to_string(target.join("AGENTS.md")).unwrap(),
            "USER GUIDE\n"
        );
    }

    /// Invalid slug grammar fails loud at the CLI boundary, before any
    /// directory is created.
    #[test]
    fn run_init_rejects_invalid_slug_grammar() {
        let tmp = TempDir::new().unwrap();
        let paths = fresh_paths(&tmp);
        let err = run_init(
            &paths,
            InitOptions {
                install_in: Some(tmp.path().join("ok-dir")),
                slug: Some("做一个 todo cli".into()),
                ..InitOptions::default()
            },
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("[a-z0-9-]+"),
            "expected slug-grammar fail-loud; got: {msg}",
        );
        assert!(
            !tmp.path().join("ok-dir").join(".ccteam").exists(),
            "no .ccteam/ should have been created when slug is invalid",
        );
    }

    /// `ccteam init` rejects a slug collision when the existing
    /// registry entry points at a different physical path. Same slug +
    /// same path is OK (refresh).
    #[test]
    fn run_init_rejects_slug_collision_at_different_path() {
        let tmp = TempDir::new().unwrap();
        let paths = fresh_paths(&tmp);
        let first = tmp.path().join("first");
        run_init(
            &paths,
            InitOptions {
                install_in: Some(first.clone()),
                slug: Some("conflicty".into()),
                ..InitOptions::default()
            },
        )
        .unwrap();

        let second = tmp.path().join("second");
        let err = run_init(
            &paths,
            InitOptions {
                install_in: Some(second),
                slug: Some("conflicty".into()),
                ..InitOptions::default()
            },
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("already registered"),
            "expected slug-collision error; got: {msg}",
        );
    }

    /// #239 — one directory is one project: re-running init in a registered
    /// directory refreshes THAT project (even when its basename would derive
    /// another slug), and an explicit `--slug` naming a second project is
    /// refused.
    #[test]
    fn run_init_in_a_registered_directory_keeps_its_project() {
        let tmp = TempDir::new().unwrap();
        let paths = fresh_paths(&tmp);
        let target = tmp.path().join("sdk");
        run_init(
            &paths,
            InitOptions {
                install_in: Some(target.clone()),
                slug: Some("sdk-main".into()),
                ..InitOptions::default()
            },
        )
        .unwrap();

        run_init(
            &paths,
            InitOptions {
                install_in: Some(target.clone()),
                ..InitOptions::default()
            },
        )
        .unwrap();
        let err = run_init(
            &paths,
            InitOptions {
                install_in: Some(target.clone()),
                slug: Some("sdk2".into()),
                ..InitOptions::default()
            },
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("already project `sdk-main`"), "{msg}");

        let slugs: Vec<String> = ccteam_core::load_ccteam_config(&paths.root)
            .unwrap()
            .projects
            .into_iter()
            .map(|p| p.slug)
            .collect();
        assert_eq!(slugs, ["sdk-main"]);
        let state =
            ccteam_core::ProjectState::load(&CcteamPaths::project_state_in(&target)).unwrap();
        assert_eq!(state.slug, "sdk-main");
    }

    /// Re-running on the SAME path with the same slug is a legitimate
    /// refresh, not a collision.
    #[test]
    fn run_init_same_slug_same_path_is_refresh_not_collision() {
        let tmp = TempDir::new().unwrap();
        let paths = fresh_paths(&tmp);
        let target = tmp.path().join("refreshable");
        run_init(
            &paths,
            InitOptions {
                install_in: Some(target.clone()),
                slug: Some("refreshable".into()),
                ..InitOptions::default()
            },
        )
        .unwrap();
        // Second invocation: should succeed (refresh).
        run_init(
            &paths,
            InitOptions {
                install_in: Some(target),
                slug: Some("refreshable".into()),
                ..InitOptions::default()
            },
        )
        .unwrap();
    }

    /// Installing in the ccteam source repo itself is fail-loud
    /// (CLAUDE.md §六 — avoids circular hook setup).
    #[test]
    fn run_init_refuses_to_install_in_ccteam_repo() {
        let tmp = TempDir::new().unwrap();
        let paths = fresh_paths(&tmp);
        // Plant the two markers `is_ccteam_repo` checks for.
        let fake_repo = tmp.path().join("ccteam-mirror");
        std::fs::create_dir_all(fake_repo.join("crates").join("ccteam-cli")).unwrap();
        std::fs::write(fake_repo.join("Cargo.toml"), "[workspace]\n").unwrap();

        let err = run_init(
            &paths,
            InitOptions {
                install_in: Some(fake_repo),
                ..InitOptions::default()
            },
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("ccteam repo itself"),
            "expected fail-loud message; got: {msg}",
        );
        assert!(
            msg.contains("--force"),
            "fail-loud message must point to the --force escape; got: {msg}",
        );
    }

    /// `--force` overrides the ccteam-repo refusal so self-hosting /
    /// dogfooding installs inside the ccteam source tree can proceed
    /// when the user explicitly opts in.
    #[test]
    fn run_init_force_overrides_ccteam_repo_refusal() {
        let tmp = TempDir::new().unwrap();
        let paths = fresh_paths(&tmp);
        // Plant the two markers `is_ccteam_repo` checks for.
        let fake_repo = tmp.path().join("ccteam-mirror");
        std::fs::create_dir_all(fake_repo.join("crates").join("ccteam-cli")).unwrap();
        std::fs::write(fake_repo.join("Cargo.toml"), "[workspace]\n").unwrap();

        let out = run_init(
            &paths,
            InitOptions {
                install_in: Some(fake_repo.clone()),
                slug: Some("self-host".into()),
                force: true,
                ..InitOptions::default()
            },
        )
        .expect("--force must override ccteam-repo refusal");
        assert!(
            out.contains("ccteam init"),
            "expected init summary header; got: {out}",
        );

        // Project install must have actually written the ccteam files.
        let state_path = fake_repo.join(".ccteam").join("state.json");
        assert!(
            state_path.exists(),
            "state.json must exist after --force init; checked {}",
            state_path.display()
        );
    }

    #[test]
    fn run_progress_emits_existing_events_without_tail() {
        ensure_isolation();
        let tmp = TempDir::new().unwrap();
        let paths = fresh_paths(&tmp);
        let slug = run_new_t4(&paths, "demo", "dev").unwrap();
        progress::append_event(
            &paths.progress_jsonl(&slug),
            &json!({"event": "session_start", "ts": "2026-05-05T00:00:00Z"}),
        )
        .unwrap();
        // run_progress writes to stdout which is awkward to capture in
        // unit tests; verify the underlying file content as a proxy.
        let path = paths.progress_jsonl(&slug);
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("session_start"));
    }

    // V0.6.6 F171 — render-path coverage for the FAIL branch (binary
    // E2E test in `tests/doctor_verify_mcp_test.rs` only exercises the
    // PASS branch since shipping a STUB tool just to fail-test the
    // binary would defeat the gate). These unit tests pin the
    // human-readable + JSON shape for a synthetic STUB scenario so the
    // FAIL message format stays stable across refactors.

    #[test]
    fn verify_mcp_run_on_live_surface_passes_with_zero_stubs() {
        let report = run_verify_mcp();
        assert!(report.ok(), "live MCP surface must be 0-STUB");
        assert_eq!(report.stub_count, 0);
        assert!(report.unexpected_stubs.is_empty());
        // total_tools must match the mcp_serve spec — keeps F171 in
        // sync with `tool_definitions_count_matches_spec` (live truth).
        assert_eq!(report.total_tools, report.active_count);
        assert_eq!(
            report.total_tools, 6,
            "ships 6 tools (status + beacon + chat_send_file + agent/agent_read/agent_stop)"
        );
    }

    #[test]
    fn config_mcp_report_renders_live_tool_count() {
        // The `config mcp` report must print the live tool count from
        // `tool_definitions()`, never a hard-coded number that drifts
        // (it was stuck at "9" while the surface grew to 27). Mirrors
        // `tool_definitions_count_matches_spec` so the rendered string
        // can never silently diverge from the registered surface. Uses
        // the pure body renderer with a synthetic path so it never
        // touches the real ~/.claude.json.
        let total = run_verify_mcp().total_tools;
        let report = render_install_mcp_body(&[
            ("Claude", "/tmp/fake-claude.json".into()),
            ("Codex", "/tmp/fake-codex/config.toml".into()),
            ("Grok", "/tmp/fake-grok/config.toml".into()),
            ("OpenCode", "/tmp/fake-opencode/opencode.json".into()),
            ("Kimi", "/tmp/fake-kimi/mcp.json".into()),
            (
                "Antigravity",
                "/tmp/fake-gemini/config/mcp_config.json".into(),
            ),
        ]);
        assert!(
            report.starts_with(
                "ccteam config: register MCP server \
                 (Claude + Codex + Grok + OpenCode + Kimi + Antigravity)\n"
            ),
            "header names every registered vendor: {report}",
        );
        assert!(
            report.contains(
                "  registered ccteam MCP server for Claude      in /tmp/fake-claude.json\n"
            ),
            "rows stay column-aligned on the longest label: {report}",
        );
        assert!(
            report.contains(&format!("tools surface : {total}")),
            "report must interpolate live tool count {total}: {report}",
        );
        // The stale "(interfaces §12.2)" tag must be gone.
        assert!(
            !report.contains("interfaces §12.2"),
            "stale section tag must be dropped: {report}",
        );
        // Every registered vendor target must be named in the report body
        // (vendor symmetry: any vendor's main session can orchestrate).
        for target in [
            "/tmp/fake-claude.json",
            "/tmp/fake-codex/config.toml",
            "/tmp/fake-grok/config.toml",
            "/tmp/fake-opencode/opencode.json",
            "/tmp/fake-kimi/mcp.json",
            "/tmp/fake-gemini/config/mcp_config.json",
        ] {
            assert!(
                report.contains(target),
                "report must name the {target} target path: {report}",
            );
        }
        let pi_notice = ccteam_core::host_registry::AgentProbeSpec::by_vendor("pi")
            .and_then(ccteam_core::host_registry::AgentProbeSpec::tool_surface_notice)
            .unwrap();
        assert!(
            report.contains(&pi_notice),
            "Pi must be described honestly without inventing a config target: {report}"
        );
    }

    #[test]
    fn verify_mcp_report_render_text_fail_path_emits_verdict_fail() {
        let mut per_group = std::collections::BTreeMap::new();
        per_group.insert(
            "workflow".to_string(),
            GroupStats {
                active: 14,
                stub: 1,
            },
        );
        let synth = VerifyMcpReport {
            total_tools: 27,
            stub_count: 1,
            active_count: 26,
            tool_list: vec!["ccteam__workflow_synth_stub".to_string()],
            per_group,
            unexpected_stubs: vec!["ccteam__workflow_synth_stub".to_string()],
        };
        assert!(!synth.ok());
        let text = synth.render_text();
        assert!(text.contains("verdict: FAIL"), "text: {text}");
        assert!(
            text.contains("unexpected STUBs"),
            "text must list unexpected STUBs section: {text}",
        );
        assert!(
            text.contains("ccteam__workflow_synth_stub"),
            "stub tool name must appear in report: {text}",
        );
        assert!(text.contains("14 active / 1 stub"), "got: {text}");
    }

    #[test]
    fn verify_mcp_report_render_json_fail_path_sets_ok_false() {
        let mut per_group = std::collections::BTreeMap::new();
        per_group.insert("advise".to_string(), GroupStats { active: 1, stub: 1 });
        let synth = VerifyMcpReport {
            total_tools: 28,
            stub_count: 1,
            active_count: 27,
            tool_list: vec!["ccteam__advise_synth_stub".to_string()],
            per_group,
            unexpected_stubs: vec!["ccteam__advise_synth_stub".to_string()],
        };
        let j = synth.render_json();
        let v: Value = serde_json::from_str(&j).expect("render_json emits valid JSON");
        assert_eq!(v["ok"], Value::Bool(false));
        assert_eq!(v["stub_count"], Value::Number(1.into()));
        assert_eq!(v["total_tools"], Value::Number(28.into()));
        let unexpected = v["unexpected_stubs"].as_array().unwrap();
        assert_eq!(unexpected.len(), 1);
        assert_eq!(
            unexpected[0],
            Value::String("ccteam__advise_synth_stub".into())
        );
    }

    // --- Lark/Feishu config (run_config_set_lark_creds) ---------------
    //
    // Deterministic: a one-shot std TCP listener stands in for the Feishu
    // `tenant_access_token/internal` endpoint, so the credential validate
    // makes a real HTTP round-trip without touching the network. No env
    // mutation and the creds path is a tempdir, so this is safe in a lib
    // `#[cfg(test)]` module (CLAUDE.md §六).

    /// Spawn a single-shot HTTP/1.1 responder on `127.0.0.1:0` that replies
    /// to the first connection with `body` (status 200, JSON) and exits.
    /// Returns `http://127.0.0.1:<port>` (a Lark `api_base`).
    fn spawn_oneshot_http(body: &'static str) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                // Drain the complete reqwest POST before replying. Returning
                // while the client is still writing can make hyper observe a
                // closed socket and decode an empty response body.
                let mut req = Vec::new();
                let mut buf = [0u8; 1024];
                let mut header_end = None;
                let mut content_length = 0usize;
                loop {
                    match stream.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            req.extend_from_slice(&buf[..n]);
                            if header_end.is_none() {
                                if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                                    let end = pos + 4;
                                    header_end = Some(end);
                                    let headers = String::from_utf8_lossy(&req[..end]);
                                    content_length = headers
                                        .lines()
                                        .find_map(|line| {
                                            let (name, value) = line.split_once(':')?;
                                            name.eq_ignore_ascii_case("content-length")
                                                .then(|| value.trim().parse::<usize>().ok())
                                                .flatten()
                                        })
                                        .unwrap_or(0);
                                }
                            }
                            if let Some(end) = header_end {
                                if req.len().saturating_sub(end) >= content_length {
                                    break;
                                }
                            }
                        }
                        Err(_) => break,
                    }
                }
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        format!("http://{addr}")
    }

    #[test]
    fn lark_creds_persist_and_preserve_existing_telegram() {
        let tmp = TempDir::new().unwrap();
        let creds_path = tmp.path().join("im/credentials.json");

        // Seed an existing Telegram entry that must survive the Lark write.
        let seed = ccteam_im::credentials::Credentials {
            telegram: Some(ccteam_im::credentials::TelegramCreds {
                bot_token: "tg-seed-token".into(),
                allowed_chat_ids: vec!["111".into()],
                require_mention: false,
            }),
            ..Default::default()
        };
        ccteam_im::credentials::save(&creds_path, &seed).unwrap();

        // Mock the tenant_access_token success shape (code=0 + a token).
        let base = spawn_oneshot_http(
            r#"{"code":0,"msg":"ok","tenant_access_token":"t-tok","expire":7200}"#,
        );

        let out = run_config_set_lark_creds_with_base(
            "cli_app_42",
            "secret_42",
            vec!["ou_alice".into(), "ou_bob".into()],
            true, // Feishu / CN
            &base,
            Some(&creds_path),
        )
        .expect("lark creds validate + persist must succeed against the mock");
        assert!(
            out.contains("Lark/Feishu credentials saved") && out.contains("2 open_id(s) allowed"),
            "summary must confirm the save + allowlist count; got: {out}"
        );

        // Reload and assert the lark block landed with the right fields …
        let reloaded = ccteam_im::credentials::load(Some(&creds_path)).unwrap();
        let lark = reloaded.lark.expect("lark creds must be persisted");
        assert_eq!(lark.app_id, "cli_app_42");
        assert_eq!(lark.app_secret, "secret_42");
        assert_eq!(lark.allowed_user_ids, vec!["ou_alice", "ou_bob"]);
        assert!(lark.use_feishu, "use_feishu must round-trip true");

        // … and that the pre-existing Telegram entry was preserved (the
        // merge must not clobber sibling platforms).
        let tg = reloaded.telegram.expect("telegram must survive the merge");
        assert_eq!(tg.bot_token, "tg-seed-token");
        assert_eq!(tg.allowed_chat_ids, vec!["111"]);
    }

    #[test]
    fn lark_creds_empty_allowlist_warns_fail_closed() {
        let tmp = TempDir::new().unwrap();
        let creds_path = tmp.path().join("im/credentials.json");
        let base = spawn_oneshot_http(r#"{"code":0,"msg":"ok","tenant_access_token":"t-tok"}"#);

        // Empty allowlist + Lark international region.
        let out = run_config_set_lark_creds_with_base(
            "cli_x",
            "secret_x",
            vec![],
            false,
            &base,
            Some(&creds_path),
        )
        .expect("empty allowlist still persists (it is a valid, if locked-down, config)");
        assert!(
            out.contains("fail-closed") && out.contains("NO ONE"),
            "empty allowlist must surface the fail-closed warning; got: {out}"
        );
        assert!(
            out.contains("Lark (intl"),
            "region note must reflect use_feishu=false; got: {out}"
        );
        let reloaded = ccteam_im::credentials::load(Some(&creds_path)).unwrap();
        let lark = reloaded.lark.unwrap();
        assert!(lark.allowed_user_ids.is_empty());
        assert!(!lark.use_feishu);
    }

    #[test]
    fn lark_creds_bad_app_creds_error_no_persist() {
        let tmp = TempDir::new().unwrap();
        let creds_path = tmp.path().join("im/credentials.json");
        // Feishu signals bad credentials as a 200 with a non-zero `code`.
        let base = spawn_oneshot_http(r#"{"code":10003,"msg":"invalid app_secret"}"#);

        let err = run_config_set_lark_creds_with_base(
            "cli_bad",
            "wrong_secret",
            vec!["ou_a".into()],
            true,
            &base,
            Some(&creds_path),
        )
        .expect_err("a non-zero Feishu code must surface as an error, not a saved token");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("invalid app_secret") || msg.contains("10003"),
            "error must carry the upstream Feishu reason; got: {msg}"
        );
        // Nothing should have been written on the validate failure.
        assert!(
            !creds_path.exists(),
            "credentials file must not be created when validation fails"
        );
    }

    #[test]
    fn lark_creds_empty_app_id_rejected_before_network() {
        // Guard: both app_id + app_secret are required; we never even
        // reach the validate call (a deliberately-unreachable base URL).
        let tmp = TempDir::new().unwrap();
        let creds_path = tmp.path().join("im/credentials.json");
        let err = run_config_set_lark_creds_with_base(
            "   ",
            "secret",
            vec![],
            true,
            "http://127.0.0.1:1", // would refuse-connect if reached
            Some(&creds_path),
        )
        .expect_err("blank app_id must be rejected up front");
        assert!(
            err.to_string()
                .contains("app_id and app_secret are both required"),
            "must name the missing-field guard; got: {err}"
        );
    }

    // --- Slack config (run_config_set_slack_creds) ----------------------
    //
    // Setup makes two calls (`auth.test`, `apps.connections.open`), so the
    // mock is a std TCP responder routed by request path that serves every
    // connection until the test ends. No env mutation; the creds path is a
    // tempdir — safe in this lib module like the Lark tests above.

    /// Serve `routes` (path → JSON body) on `127.0.0.1:0`; unknown paths get
    /// `{"ok":false,"error":"unknown_method"}`. Returns the `api_base`.
    fn spawn_slack_http(routes: &[(&'static str, &'static str)]) -> String {
        use std::io::{Read, Write};
        let routes: Vec<(&'static str, &'static str)> = routes.to_vec();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                let mut req = Vec::new();
                let mut buf = [0u8; 1024];
                let mut header_end = None;
                let mut content_length = 0usize;
                loop {
                    match stream.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            req.extend_from_slice(&buf[..n]);
                            if header_end.is_none() {
                                if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                                    header_end = Some(pos + 4);
                                    content_length = String::from_utf8_lossy(&req[..pos])
                                        .lines()
                                        .find_map(|line| {
                                            let (name, value) = line.split_once(':')?;
                                            name.eq_ignore_ascii_case("content-length")
                                                .then(|| value.trim().parse::<usize>().ok())
                                                .flatten()
                                        })
                                        .unwrap_or(0);
                                }
                            }
                            if let Some(end) = header_end {
                                if req.len().saturating_sub(end) >= content_length {
                                    break;
                                }
                            }
                        }
                        Err(_) => break,
                    }
                }
                let head = String::from_utf8_lossy(&req).into_owned();
                let path = head
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                let body = routes
                    .iter()
                    .find(|(p, _)| *p == path)
                    .map(|(_, b)| *b)
                    .unwrap_or(r#"{"ok":false,"error":"unknown_method"}"#);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        format!("http://{addr}")
    }

    const SLACK_AUTH_OK: &str =
        r#"{"ok":true,"team":"Acme","user":"ccteam","user_id":"UBOT","bot_id":"BBOT"}"#;
    const SLACK_SOCKET_OK: &str = r#"{"ok":true,"url":"wss://wss-primary.slack.com/link/?t=1"}"#;

    #[test]
    fn slack_creds_persist_list_the_app_checklist_and_preserve_lark() {
        let tmp = TempDir::new().unwrap();
        let creds_path = tmp.path().join("im/credentials.json");
        let seed = ccteam_im::credentials::Credentials {
            lark: Some(ccteam_im::credentials::LarkCreds {
                app_id: "cli_seed".into(),
                app_secret: "seed_secret".into(),
                allowed_user_ids: vec!["ou_seed".into()],
                use_feishu: true,
                require_mention: false,
            }),
            ..Default::default()
        };
        ccteam_im::credentials::save(&creds_path, &seed).unwrap();
        let base = spawn_slack_http(&[
            ("/auth.test", SLACK_AUTH_OK),
            ("/apps.connections.open", SLACK_SOCKET_OK),
        ]);

        let out = run_config_set_slack_creds_with_base(
            " xoxb-1-bot ",
            "xapp-1-app",
            vec!["U0ALICE".into(), "U0BOB".into()],
            &base,
            Some(&creds_path),
        )
        .expect("slack creds validate + persist must succeed against the mock");
        assert!(
            out.contains("Slack credentials saved")
                && out.contains("2 user id(s) allowed")
                && out.contains("@ccteam (UBOT)")
                && out.contains("Acme"),
            "summary must confirm the save; got: {out}"
        );
        for item in [
            "Socket Mode",
            "/ccteam",
            "Interactivity",
            "app_mentions:read chat:write channels:history groups:history",
            "im:history mpim:history reactions:write files:read files:write commands",
            "message.channels message.groups message.im message.mpim",
            "invite the bot",
        ] {
            assert!(
                out.contains(item),
                "checklist must mention {item:?}; got: {out}"
            );
        }

        let reloaded = ccteam_im::credentials::load(Some(&creds_path)).unwrap();
        let slack = reloaded.slack.expect("slack creds must be persisted");
        assert_eq!(slack.bot_token, "xoxb-1-bot", "tokens are trimmed");
        assert_eq!(slack.app_token, "xapp-1-app");
        assert_eq!(slack.allowed_user_ids, vec!["U0ALICE", "U0BOB"]);
        let lark = reloaded.lark.expect("lark must survive the merge");
        assert_eq!(lark.app_id, "cli_seed");
    }

    /// Re-running `config set slack` (a rotated token) must not reset the
    /// group-reply switch the owner turned on in the web console.
    #[test]
    fn re_running_slack_setup_keeps_the_require_mention_switch() {
        let tmp = TempDir::new().unwrap();
        let creds_path = tmp.path().join("im/credentials.json");
        let seed = ccteam_im::credentials::Credentials {
            slack: Some(ccteam_im::credentials::SlackCreds {
                bot_token: "xoxb-old".into(),
                app_token: "xapp-old".into(),
                allowed_user_ids: vec!["U0ALICE".into()],
                require_mention: true,
            }),
            ..Default::default()
        };
        ccteam_im::credentials::save(&creds_path, &seed).unwrap();
        let base = spawn_slack_http(&[
            ("/auth.test", SLACK_AUTH_OK),
            ("/apps.connections.open", SLACK_SOCKET_OK),
        ]);
        run_config_set_slack_creds_with_base(
            "xoxb-new",
            "xapp-new",
            vec!["U0ALICE".into()],
            &base,
            Some(&creds_path),
        )
        .expect("re-run succeeds");
        let slack = ccteam_im::credentials::load(Some(&creds_path))
            .unwrap()
            .slack
            .unwrap();
        assert_eq!(slack.bot_token, "xoxb-new");
        assert!(slack.require_mention, "the switch survives a token change");
    }

    #[test]
    fn slack_creds_empty_allowlist_warns_fail_closed() {
        let tmp = TempDir::new().unwrap();
        let creds_path = tmp.path().join("im/credentials.json");
        let base = spawn_slack_http(&[
            ("/auth.test", SLACK_AUTH_OK),
            ("/apps.connections.open", SLACK_SOCKET_OK),
        ]);
        let out = run_config_set_slack_creds_with_base(
            "xoxb-1",
            "xapp-1",
            vec![],
            &base,
            Some(&creds_path),
        )
        .expect("an empty allowlist is a valid, locked-down config");
        assert!(
            out.contains("fail-closed") && out.contains("NO ONE"),
            "empty allowlist must surface the fail-closed warning; got: {out}"
        );
        let reloaded = ccteam_im::credentials::load(Some(&creds_path)).unwrap();
        assert!(reloaded.slack.unwrap().allowed_user_ids.is_empty());
    }

    #[test]
    fn slack_creds_rejected_app_token_errors_without_persisting() {
        let tmp = TempDir::new().unwrap();
        let creds_path = tmp.path().join("im/credentials.json");
        let base = spawn_slack_http(&[
            ("/auth.test", SLACK_AUTH_OK),
            (
                "/apps.connections.open",
                r#"{"ok":false,"error":"invalid_auth"}"#,
            ),
        ]);
        let err = run_config_set_slack_creds_with_base(
            "xoxb-1",
            "xapp-bad",
            vec!["U1".into()],
            &base,
            Some(&creds_path),
        )
        .expect_err("a rejected app-level token must not be saved");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("apps.connections.open") && msg.contains("invalid_auth"),
            "error must carry the upstream Slack reason; got: {msg}"
        );
        assert!(
            !creds_path.exists(),
            "credentials file must not be created when validation fails"
        );
    }

    #[test]
    fn slack_creds_blank_token_rejected_before_network() {
        let tmp = TempDir::new().unwrap();
        let creds_path = tmp.path().join("im/credentials.json");
        let err = run_config_set_slack_creds_with_base(
            "xoxb-1",
            "  ",
            vec![],
            "http://127.0.0.1:1", // would refuse-connect if reached
            Some(&creds_path),
        )
        .expect_err("a blank app-level token must be rejected up front");
        assert!(
            err.to_string().contains("are both required"),
            "must name the missing-field guard; got: {err}"
        );
    }

    #[test]
    fn start_auto_registers_project_is_idempotent_across_subdirs_and_skips_sensitive_dirs() {
        ccteam_core::disable_tool_surface_bootstrap_for_tests();
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let ccteam_home = home.join(".ccteam");
        let projects_root = home.join("projects");
        std::fs::create_dir_all(&ccteam_home).unwrap();
        std::fs::create_dir_all(&projects_root).unwrap();
        let paths = CcteamPaths {
            root: ccteam_home.clone(),
            projects_root,
        };

        // 1. Sensitive paths are skipped cleanly (never error, never write `.ccteam`).
        assert_eq!(
            ensure_cwd_project_for_start_in(&paths, &home, Some(&home)).unwrap(),
            StartProjectOutcome::Skipped
        );
        assert!(!home.join(".ccteam").join("state.json").exists());
        assert_eq!(
            ensure_cwd_project_for_start_in(&paths, &ccteam_home, Some(&home)).unwrap(),
            StartProjectOutcome::Skipped
        );
        assert_eq!(
            ensure_cwd_project_for_start_in(&paths, std::path::Path::new("/"), Some(&home))
                .unwrap(),
            StartProjectOutcome::Skipped
        );

        // Inside a ccteam source tree (root or nested crate) is skipped.
        let fake_ccteam = home.join("ccteam-src");
        let nested_crate = fake_ccteam.join("crates").join("ccteam-cli");
        std::fs::create_dir_all(&nested_crate).unwrap();
        std::fs::write(fake_ccteam.join("Cargo.toml"), "[workspace]").unwrap();
        assert_eq!(
            ensure_cwd_project_for_start_in(&paths, &fake_ccteam, Some(&home)).unwrap(),
            StartProjectOutcome::Skipped
        );
        assert_eq!(
            ensure_cwd_project_for_start_in(&paths, &nested_crate, Some(&home)).unwrap(),
            StartProjectOutcome::Skipped
        );

        // 2. Fresh project dir with uppercase name slugifies and preserves existing CLAUDE.md.
        let app = home.join("work").join("MyApp");
        let app_src = app.join("src");
        std::fs::create_dir_all(&app_src).unwrap();
        std::fs::write(app.join("CLAUDE.md"), "# keep me").unwrap();
        let first = ensure_cwd_project_for_start_in(&paths, &app, Some(&home)).unwrap();
        let app_canon = std::fs::canonicalize(&app).unwrap();
        assert_eq!(
            first,
            StartProjectOutcome::Registered {
                slug: "myapp".into(),
                path: app_canon.clone(),
            }
        );
        assert!(app.join(".ccteam").join("state.json").exists());
        assert_eq!(
            std::fs::read_to_string(app.join("CLAUDE.md")).unwrap(),
            "# keep me"
        );

        // 3. Re-running at root or inside a subdirectory reuses the registered project.
        assert_eq!(
            ensure_cwd_project_for_start_in(&paths, &app, Some(&home)).unwrap(),
            StartProjectOutcome::Existing {
                slug: "myapp".into(),
                path: app_canon.clone(),
            }
        );
        assert_eq!(
            ensure_cwd_project_for_start_in(&paths, &app_src, Some(&home)).unwrap(),
            StartProjectOutcome::Existing {
                slug: "myapp".into(),
                path: app_canon,
            }
        );
        assert!(!app_src.join(".ccteam").exists());

        // 4. Another directory with the same basename auto-suffixes instead of colliding.
        let second = home.join("other").join("MyApp");
        std::fs::create_dir_all(&second).unwrap();
        let second_out = ensure_cwd_project_for_start_in(&paths, &second, Some(&home)).unwrap();
        match second_out {
            StartProjectOutcome::Registered { slug, .. } => {
                assert_ne!(slug, "myapp");
                assert!(slug.starts_with("myapp"));
            }
            other => panic!("expected Registered with suffixed slug, got {other:?}"),
        }
    }
}
