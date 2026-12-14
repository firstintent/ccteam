//! V0.4.2 F73 — global ccteam configuration file `~/.ccteam/config.yaml`.
//!
//! Single source of truth for user-level preferences AND the project
//! registry. Replaces (and consolidates) the V0.4.1 layout where
//! `projects_root` came only from env vars and project discovery
//! relied on walking the filesystem.
//!
//! ## Shape
//!
//! ```yaml
//! projects_root: ~/projects        # optional; default ~/projects
//! projects:                         # canonical SoT for daemon roster
//!   - slug: myapp
//!     path: /home/rob/code/my-fastapi-app
//!     team: dev
//!     installed_at: 2026-05-15T14:00:00Z
//! ```
//!
//! ## Read priority (CcteamPaths::from_env)
//!
//! 1. `CCTEAM_PROJECTS_ROOT` env (ad-hoc / test override)
//! 2. `~/.ccteam/config.yaml::projects_root`
//! 3. `~/projects` (hardcoded default)
//!
//! ## Atomic save
//!
//! `save()` writes to `config.yaml.tmp`, renames into place, and copies
//! the prior contents to `config.yaml.bak` first — same shape as
//! `ProjectState::save` so a crash mid-write doesn't corrupt the SoT.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// File name relative to `paths.root` (`~/.ccteam/`).
pub const CONFIG_FILENAME: &str = "config.yaml";
/// Environment override for [`DaemonConfig::workers`].
pub const DAEMON_WORKERS_ENV: &str = "CCTEAM_DAEMON_WORKERS";

/// Top-level config schema. Future fields plug in as their own
/// optional sections without breaking existing files — `serde(default)`
/// on every collection guarantees an older config.yaml still parses.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CcteamConfig {
    /// Canonical base for `ccteam init --in <slug>`. When absent,
    /// `CcteamPaths::from_env` falls back to `$HOME/projects`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projects_root: Option<PathBuf>,

    /// Optional project slug used by an admin MCP `agent` spawn after the
    /// explicit/cwd/sole-project tiers. The slug is validated against the
    /// live catalog at use time; an absent or stale value is ignored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_project: Option<String>,

    /// Every project under ccteam management — daemon roster reads
    /// this list instead of walking the filesystem. Empty on a fresh
    /// install; `ccteam init` appends one entry per successful install.
    #[serde(default)]
    pub projects: Vec<ProjectEntry>,

    /// V0.4.2 F74: watchdog tunables, folded in from the legacy
    /// `~/.ccteam/watchdog.yaml`. When absent, watchdog uses defaults
    /// (or, on V0.4.1 systems pre-migration, falls back to reading
    /// `watchdog.yaml` directly).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watchdog: Option<crate::watchdog::WatchdogConfig>,

    /// Daemon runtime sizing. Absent → documented defaults.
    #[serde(default, skip_serializing_if = "DaemonConfig::is_default")]
    pub daemon: DaemonConfig,

    /// V0.4.6 F85: how many days a terminated `~/.claude/jobs/<id>/`
    /// directory may live before the daemon's startup GC sweep (or
    /// `ccteam doctor --gc-claude-jobs --apply`) reclaims it. Default
    /// 7 days. Setting `0` disables GC entirely (every entry is
    /// preserved), which is useful for forensic captures or shared
    /// hosts where ccteam shouldn't touch sibling tools' state.
    #[serde(default = "default_claude_jobs_retention_days")]
    pub claude_jobs_retention_days: u32,

    /// Session residency policy — how long a vendor process stays attached to
    /// an idle session, and how many may be resident at once. Absent → the
    /// documented defaults (see [`SessionsConfig`]).
    #[serde(default, skip_serializing_if = "SessionsConfig::is_default")]
    pub sessions: SessionsConfig,

    /// v0.9.0 W2 (F5) — delegation guardrails. Absent → all documented
    /// defaults (zero-config runs safely). Global engine policy the gateway
    /// enforces on every agent-initiated (Ambient) spawn/dispatch.
    #[serde(default, skip_serializing_if = "DelegationConfig::is_default")]
    pub delegation: DelegationConfig,

    /// Project terminals in the web console. Absent → off.
    #[serde(default, skip_serializing_if = "TerminalConfig::is_default")]
    pub terminal: TerminalConfig,
}

/// `terminal:` — the web console's project terminals (a daemon-held login
/// shell per terminal, opened by a signed-in user in a local project). Off by
/// default: a shell is the broadest capability the console can hand out, so
/// the operator opts in. The web layer reads this through `HotConfig`, so an
/// edit applies without a restart and turning it off ends every open terminal.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TerminalConfig {
    #[serde(default)]
    pub enabled: bool,
}

impl TerminalConfig {
    /// True when this section matches the built-in default, allowing config
    /// serialization to omit it for byte-stability on untouched installs.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Daemon runtime sizing. Every field defaults so existing config files remain
/// valid and zero-config installs get a bounded multi-thread runtime.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DaemonConfig {
    /// Tokio async worker threads used by `ccteam start`.
    #[serde(default = "default_daemon_workers")]
    pub workers: usize,
}

pub fn default_daemon_workers() -> usize {
    4
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            workers: default_daemon_workers(),
        }
    }
}

impl DaemonConfig {
    /// Resolve the worker count, with the environment taking precedence over
    /// `config.yaml`. Zero is rejected before it reaches Tokio's builder.
    pub fn effective_workers(&self) -> Result<usize> {
        let configured = match std::env::var(DAEMON_WORKERS_ENV) {
            Ok(raw) => raw.parse::<usize>().with_context(|| {
                format!("parse {DAEMON_WORKERS_ENV}={raw:?} as a positive integer")
            })?,
            Err(std::env::VarError::NotPresent) => self.workers,
            Err(std::env::VarError::NotUnicode(_)) => {
                return Err(anyhow!("{DAEMON_WORKERS_ENV} is not valid UTF-8"));
            }
        };
        if configured == 0 {
            return Err(anyhow!(
                "daemon.workers must be at least 1 (set in config.yaml or {DAEMON_WORKERS_ENV})"
            ));
        }
        Ok(configured)
    }

    /// True when this section matches the built-in default, allowing config
    /// serialization to omit it for byte-stability on untouched installs.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Session RESIDENCY policy — how long ccteam keeps a vendor process attached
/// to a session, and how many it may hold at once. Every field defaults so
/// older config files remain valid and zero-config installs get the documented
/// posture.
///
/// The two knobs answer different questions and neither replaces the other:
///
/// - [`Self::idle_release_secs`] is the PRIMARY policy: a session nobody has
///   spoken to for that long has its vendor process released (the session
///   itself is untouched — it resumes by sid on the next message). The default
///   is 250 minutes, balancing continuity across work breaks with resident
///   process memory. A 10–30 session fleet at ~300 MB per resident claude is
///   the case this exists for.
/// - [`Self::max_live`] is the SECONDARY ceiling: a hard cap for the burst
///   case (many sessions active inside one TTL window), enforced by evicting
///   the least-recently-active eligible session at admission time.
///
/// [`Self::account_yield_secs`] is not a residency policy but an account one:
/// it bounds how long a quiet session keeps a cswap account to itself.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionsConfig {
    /// Maximum number of concurrently RESIDENT sessions daemon-wide.
    #[serde(default = "default_sessions_max_live")]
    pub max_live: u32,
    /// Seconds a resident session may sit idle (no in-flight turn, no pending
    /// approval, no turn-outliving background task) before ccteam releases its
    /// vendor process. `0` disables idle release entirely (every session stays
    /// resident until the capacity cap evicts it).
    #[serde(default = "default_sessions_idle_release_secs")]
    pub idle_release_secs: u64,
    /// Seconds a resident Claude session pinned to a cswap account may sit
    /// quiet in that account's session profile before ccteam gives the
    /// account back: the process is released and the session returns to the
    /// default login, where its next message resumes it. `0` = never.
    ///
    /// cswap keeps one live credential copy per account, so a process left in
    /// an account's profile keeps `cswap auto` off that account and, once the
    /// process has refreshed its token, makes `cswap switch` onto it refuse
    /// (docs-local issue #245). Nothing tells ccteam that a switch was
    /// wanted, so the account is handed back on a clock instead. The default
    /// is one hour, Claude's prompt-cache lifetime: past it the session has
    /// no cache left to lose by moving to another account.
    #[serde(default = "default_sessions_account_yield_secs")]
    pub account_yield_secs: u64,
    /// Per-harness override of [`Self::idle_release_secs`], keyed by the vendor
    /// wire name (`claude` | `codex` | `grok` | `opencode` | `kimi` | `pi` | `agy` |
    /// `dsh`). Absent key ⇒ the global value; `0` ⇒ never release that harness.
    /// Exists because prompt-cache TTL is a VENDOR fact, not a ccteam one.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub idle_release_by_vendor: BTreeMap<String, u64>,
}

pub fn default_sessions_max_live() -> u32 {
    50
}

/// Owner-selected 250-minute idle window (docs-local/issues/#226).
pub fn default_sessions_idle_release_secs() -> u64 {
    250 * 60
}

/// Claude's prompt-cache lifetime (docs-local/issues/#245).
pub fn default_sessions_account_yield_secs() -> u64 {
    60 * 60
}

impl Default for SessionsConfig {
    fn default() -> Self {
        Self {
            max_live: default_sessions_max_live(),
            idle_release_secs: default_sessions_idle_release_secs(),
            account_yield_secs: default_sessions_account_yield_secs(),
            idle_release_by_vendor: BTreeMap::new(),
        }
    }
}

impl SessionsConfig {
    /// True when this section matches the built-in default, allowing config
    /// serialization to omit it for byte-stability on untouched installs.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// The idle-release TTL that applies to `vendor` (its own override, else
    /// the global value). `None` means "never release" (`0`).
    pub fn idle_release_for(&self, vendor: &str) -> Option<std::time::Duration> {
        let secs = self
            .idle_release_by_vendor
            .get(vendor)
            .copied()
            .unwrap_or(self.idle_release_secs);
        (secs > 0).then(|| std::time::Duration::from_secs(secs))
    }

    /// How long a quiet session keeps a pinned cswap account. `None` means
    /// "never give it back" (`0`).
    pub fn account_yield(&self) -> Option<std::time::Duration> {
        (self.account_yield_secs > 0)
            .then(|| std::time::Duration::from_secs(self.account_yield_secs))
    }
}

/// v0.9.0 W2 (F5) — delegation guardrail knobs. Every field defaults, so an
/// absent `delegation:` section (or absent individual keys) yields the
/// documented anti-runaway posture without any config.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DelegationConfig {
    /// Max delegation depth. A delegated child's depth is `parent.depth + 1`
    /// (a human-created session is depth 0); a spawn that would exceed this is
    /// rejected.
    #[serde(default = "default_delegation_max_depth")]
    pub max_depth: u32,
    /// Max active (non-stopped) DIRECT children a single parent may hold.
    #[serde(default = "default_delegation_max_children")]
    pub max_children: u32,
    /// Max active delegated sessions (any `parent_sid`) in one project — the
    /// runaway-minting ceiling.
    #[serde(default = "default_delegation_max_delegated")]
    pub max_delegated: u32,
}

pub fn default_delegation_max_depth() -> u32 {
    2
}
pub fn default_delegation_max_children() -> u32 {
    10
}
pub fn default_delegation_max_delegated() -> u32 {
    50
}

impl Default for DelegationConfig {
    fn default() -> Self {
        Self {
            max_depth: default_delegation_max_depth(),
            max_children: default_delegation_max_children(),
            max_delegated: default_delegation_max_delegated(),
        }
    }
}

impl DelegationConfig {
    /// True when this equals the built-in default posture — lets the config
    /// writer omit the section so an untouched `config.yaml` stays byte-stable.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Default value for `claude_jobs_retention_days` when the field is
/// absent from `config.yaml`. Kept as a free function so serde's
/// `#[serde(default = "...")]` can reference it.
pub fn default_claude_jobs_retention_days() -> u32 {
    7
}

impl Default for CcteamConfig {
    fn default() -> Self {
        Self {
            projects_root: None,
            default_project: None,
            projects: Vec::new(),
            watchdog: None,
            daemon: DaemonConfig::default(),
            claude_jobs_retention_days: default_claude_jobs_retention_days(),
            sessions: SessionsConfig::default(),
            delegation: DelegationConfig::default(),
            terminal: TerminalConfig::default(),
        }
    }
}

/// One project registry entry. `path` is absolute; `team` mirrors
/// `state.json::team` so the registry can answer `ccteam ls` without
/// loading every state.json.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProjectEntry {
    pub slug: String,
    pub path: PathBuf,
    /// Execution host bound to this project. Sessions inherit this value;
    /// callers can no longer choose a host per spawn.
    #[serde(default = "default_project_host")]
    pub host: String,
    /// Satellite-local project slug used on the exec wire. `None` for local
    /// projects (and old config entries, which deserialize as local).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_slug: Option<String>,
    /// Satellite-local working-tree path, retained for display only. Daemon
    /// bookkeeping always uses [`Self::path`], the local data home.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_path: Option<PathBuf>,
    pub team: String,
    pub installed_at: DateTime<Utc>,
}

pub fn default_project_host() -> String {
    "local".to_string()
}

/// Absolute path to the config file under the given `~/.ccteam/`
/// root. Pure path arithmetic; never touches disk.
pub fn config_path(ccteam_root: &Path) -> PathBuf {
    ccteam_root.join(CONFIG_FILENAME)
}

/// Load `<root>/config.yaml`. Missing file → `Default::default()`
/// (zero projects, no `projects_root` override). An empty file (e.g.
/// the user `touch`ed it) is also treated as defaults.
///
/// Parse errors propagate — a corrupt config.yaml is a fail-loud
/// condition (we don't silently fall back to defaults because that
/// would erase the user's registry on a YAML typo).
pub fn load(ccteam_root: &Path) -> Result<CcteamConfig> {
    let path = config_path(ccteam_root);
    if !path.exists() {
        return Ok(CcteamConfig::default());
    }
    let bytes = std::fs::read(&path).with_context(|| format!("read {}", path.display()))?;
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(CcteamConfig::default());
    }
    serde_yaml::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))
}

/// Persist `cfg` atomically. Steps:
///
/// 1. Ensure `<root>/` exists.
/// 2. If `config.yaml` already exists, copy it to `config.yaml.bak`.
/// 3. Write serialized YAML to `config.yaml.tmp`.
/// 4. `rename` tmp → final.
///
/// This mirrors `ProjectState::save` so a crash between steps leaves
/// either the prior `.bak` or the next-version `.tmp` recoverable.
pub fn save(ccteam_root: &Path, cfg: &CcteamConfig) -> Result<()> {
    std::fs::create_dir_all(ccteam_root)
        .with_context(|| format!("create {}", ccteam_root.display()))?;
    let path = config_path(ccteam_root);
    let yaml = serde_yaml::to_string(cfg).context("serialize ccteam config")?;

    if path.exists() {
        let bak = path.with_extension("yaml.bak");
        std::fs::copy(&path, &bak)
            .with_context(|| format!("backup {} → {}", path.display(), bak.display()))?;
    }
    let tmp = path.with_extension("yaml.tmp");
    std::fs::write(&tmp, yaml.as_bytes()).with_context(|| format!("write {}", tmp.display()))?;
    std::fs::rename(&tmp, &path)
        .with_context(|| format!("rename {} → {}", tmp.display(), path.display()))?;
    Ok(())
}

/// Append `entry` to `config.yaml::projects`. Fails loud on slug
/// collision — the caller (e.g. `ccteam init`) should detect the
/// collision earlier so the user gets a clearer error, but this is
/// the last line of defense.
pub fn append_project(ccteam_root: &Path, entry: ProjectEntry) -> Result<()> {
    let mut cfg = load(ccteam_root)?;
    if cfg.projects.iter().any(|p| p.slug == entry.slug) {
        return Err(anyhow!(
            "slug `{}` already registered in {}",
            entry.slug,
            config_path(ccteam_root).display()
        ));
    }
    cfg.projects.push(entry);
    save(ccteam_root, &cfg)
}

/// Update or insert `entry`. Used by `ccteam init` re-runs against an
/// already-registered slug — refresh `path` / `team` / `installed_at`
/// without erroring on collision.
pub fn upsert_project(ccteam_root: &Path, entry: ProjectEntry) -> Result<()> {
    let mut cfg = load(ccteam_root)?;
    if let Some(existing) = cfg.projects.iter_mut().find(|p| p.slug == entry.slug) {
        *existing = entry;
    } else {
        cfg.projects.push(entry);
    }
    save(ccteam_root, &cfg)
}

/// Remove `slug` from the registry. Returns `true` iff the slug was
/// present.
pub fn remove_project(ccteam_root: &Path, slug: &str) -> Result<bool> {
    let mut cfg = load(ccteam_root)?;
    let before = cfg.projects.len();
    cfg.projects.retain(|p| p.slug != slug);
    if cfg.projects.len() == before {
        return Ok(false);
    }
    save(ccteam_root, &cfg)?;
    Ok(true)
}

/// Find a registered project by slug.
pub fn lookup_project(ccteam_root: &Path, slug: &str) -> Result<Option<ProjectEntry>> {
    let cfg = load(ccteam_root)?;
    Ok(cfg.projects.into_iter().find(|p| p.slug == slug))
}

/// Pick a daemon-catalog slug by appending readable numeric suffixes on
/// registry collision (`demo`, `demo2`, `demo3`, ...). The caller validates
/// the base grammar before calling; this helper owns only catalog uniqueness.
pub fn pick_unused_project_slug(ccteam_root: &Path, base: &str) -> Result<String> {
    let cfg = load(ccteam_root)?;
    let used: std::collections::HashSet<&str> = cfg
        .projects
        .iter()
        .map(|entry| entry.slug.as_str())
        .collect();
    if !used.contains(base) {
        return Ok(base.to_string());
    }
    for n in 2u32.. {
        let candidate = format!("{base}{n}");
        if !used.contains(candidate.as_str()) {
            return Ok(candidate);
        }
    }
    unreachable!("integer accumulation always finds a free project slug")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn now() -> DateTime<Utc> {
        Utc::now()
    }

    fn sample_entry(slug: &str, path: &Path) -> ProjectEntry {
        ProjectEntry {
            slug: slug.into(),
            path: path.to_path_buf(),
            host: default_project_host(),
            remote_slug: None,
            remote_path: None,
            team: "dev".into(),
            installed_at: now(),
        }
    }

    #[test]
    fn load_returns_default_on_missing_file() {
        let tmp = TempDir::new().unwrap();
        let cfg = load(tmp.path()).unwrap();
        assert!(cfg.projects_root.is_none());
        assert!(cfg.projects.is_empty());
    }

    #[test]
    fn load_returns_default_on_empty_file() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(config_path(tmp.path()), "").unwrap();
        let cfg = load(tmp.path()).unwrap();
        assert!(cfg.projects.is_empty());
    }

    #[test]
    fn legacy_project_entry_defaults_to_local_binding() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(
            config_path(tmp.path()),
            "projects:\n  - slug: demo\n    path: /srv/demo\n    team: dev\n    installed_at: 2026-01-01T00:00:00Z\n",
        )
        .unwrap();
        let entry = load(tmp.path()).unwrap().projects.remove(0);
        assert_eq!(entry.host, "local");
        assert!(entry.remote_slug.is_none());
        assert!(entry.remote_path.is_none());
    }

    #[test]
    fn save_then_load_roundtrips() {
        let tmp = TempDir::new().unwrap();
        let entry = sample_entry("foo", &PathBuf::from("/home/rob/code/foo"));
        let cfg = CcteamConfig {
            projects_root: Some(PathBuf::from("/work/repos")),
            default_project: Some("foo".to_string()),
            projects: vec![entry.clone()],
            watchdog: None,
            daemon: DaemonConfig::default(),
            claude_jobs_retention_days: default_claude_jobs_retention_days(),
            sessions: SessionsConfig::default(),
            delegation: DelegationConfig::default(),
            terminal: TerminalConfig { enabled: true },
        };
        save(tmp.path(), &cfg).unwrap();
        let loaded = load(tmp.path()).unwrap();
        assert_eq!(loaded, cfg);
    }

    #[test]
    fn save_writes_bak_on_overwrite() {
        let tmp = TempDir::new().unwrap();
        save(tmp.path(), &CcteamConfig::default()).unwrap();
        let entry = sample_entry("bar", &PathBuf::from("/x/bar"));
        save(
            tmp.path(),
            &CcteamConfig {
                projects: vec![entry],
                ..Default::default()
            },
        )
        .unwrap();
        let bak = config_path(tmp.path()).with_extension("yaml.bak");
        assert!(
            bak.is_file(),
            "save must keep a .bak after the first overwrite"
        );
    }

    #[test]
    fn append_project_rejects_collision() {
        let tmp = TempDir::new().unwrap();
        let entry = sample_entry("dup", &PathBuf::from("/x/dup"));
        append_project(tmp.path(), entry.clone()).unwrap();
        let err = append_project(tmp.path(), entry).unwrap_err();
        assert!(format!("{err:#}").contains("already registered"));
    }

    #[test]
    fn upsert_project_overwrites_existing_entry() {
        let tmp = TempDir::new().unwrap();
        let first = sample_entry("foo", &PathBuf::from("/old/path"));
        upsert_project(tmp.path(), first).unwrap();
        let updated = sample_entry("foo", &PathBuf::from("/new/path"));
        upsert_project(tmp.path(), updated.clone()).unwrap();
        let loaded = load(tmp.path()).unwrap();
        assert_eq!(loaded.projects.len(), 1);
        assert_eq!(loaded.projects[0], updated);
    }

    #[test]
    fn remove_project_returns_true_on_hit_false_on_miss() {
        let tmp = TempDir::new().unwrap();
        append_project(tmp.path(), sample_entry("a", &PathBuf::from("/x/a"))).unwrap();
        assert!(remove_project(tmp.path(), "a").unwrap());
        assert!(!remove_project(tmp.path(), "a").unwrap());
    }

    #[test]
    fn lookup_project_finds_or_returns_none() {
        let tmp = TempDir::new().unwrap();
        let e = sample_entry("hit", &PathBuf::from("/x/hit"));
        append_project(tmp.path(), e.clone()).unwrap();
        assert_eq!(lookup_project(tmp.path(), "hit").unwrap(), Some(e));
        assert_eq!(lookup_project(tmp.path(), "miss").unwrap(), None);
    }

    #[test]
    fn pick_unused_project_slug_uses_numeric_suffixes() {
        let tmp = TempDir::new().unwrap();
        append_project(tmp.path(), sample_entry("demo", Path::new("/x/demo"))).unwrap();
        append_project(tmp.path(), sample_entry("demo2", Path::new("/x/demo2"))).unwrap();
        assert_eq!(
            pick_unused_project_slug(tmp.path(), "demo").unwrap(),
            "demo3"
        );
        assert_eq!(
            pick_unused_project_slug(tmp.path(), "free").unwrap(),
            "free"
        );
    }

    #[test]
    fn load_fails_loud_on_garbled_yaml() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(config_path(tmp.path()), "projects: [not a list\n").unwrap();
        let err = load(tmp.path()).unwrap_err();
        assert!(format!("{err:#}").contains("config.yaml"));
    }

    #[test]
    fn daemon_session_and_delegation_defaults_are_documented_values() {
        let cfg = CcteamConfig::default();
        assert_eq!(cfg.daemon.workers, 4);
        assert_eq!(cfg.sessions.max_live, 50);
        assert_eq!(cfg.sessions.idle_release_secs, 15_000);
        assert_eq!(cfg.sessions.account_yield_secs, 3_600);
        assert!(cfg.sessions.idle_release_by_vendor.is_empty());
        assert_eq!(cfg.delegation.max_depth, 2);
        assert_eq!(cfg.delegation.max_children, 10);
        assert_eq!(cfg.delegation.max_delegated, 50);
    }

    #[test]
    fn daemon_workers_yaml_override_parses() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(config_path(tmp.path()), "daemon:\n  workers: 9\n").unwrap();
        let cfg = load(tmp.path()).unwrap();
        assert_eq!(cfg.daemon.workers, 9);
    }

    #[test]
    fn daemon_workers_one_is_a_valid_rollback_setting() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(config_path(tmp.path()), "daemon:\n  workers: 1\n").unwrap();
        let cfg = load(tmp.path()).unwrap();
        assert_eq!(cfg.daemon.workers, 1);
    }

    #[test]
    fn session_and_delegation_yaml_overrides_roundtrip() {
        let tmp = TempDir::new().unwrap();
        let cfg = CcteamConfig {
            sessions: SessionsConfig {
                max_live: 7,
                ..Default::default()
            },
            delegation: DelegationConfig {
                max_depth: 3,
                max_children: 12,
                max_delegated: 60,
            },
            ..Default::default()
        };
        save(tmp.path(), &cfg).unwrap();
        assert_eq!(load(tmp.path()).unwrap(), cfg);

        let yaml = std::fs::read_to_string(config_path(tmp.path())).unwrap();
        assert!(yaml.contains("sessions:\n  max_live: 7"));
        assert!(yaml.contains("delegation:\n  max_depth: 3"));
    }

    #[test]
    fn terminal_section_defaults_off_and_parses() {
        let tmp = TempDir::new().unwrap();
        assert!(!load(tmp.path()).unwrap().terminal.enabled, "absent → off");
        std::fs::write(config_path(tmp.path()), "terminal:\n  enabled: true\n").unwrap();
        assert!(load(tmp.path()).unwrap().terminal.enabled);
        // The default section is omitted on save (untouched installs stay
        // byte-stable).
        save(tmp.path(), &CcteamConfig::default()).unwrap();
        let yaml = std::fs::read_to_string(config_path(tmp.path())).unwrap();
        assert!(!yaml.contains("terminal"), "{yaml}");
    }

    #[test]
    fn idle_release_yaml_overrides_roundtrip() {
        let tmp = TempDir::new().unwrap();
        let cfg = CcteamConfig {
            sessions: SessionsConfig {
                max_live: 12,
                idle_release_secs: 900,
                account_yield_secs: 600,
                idle_release_by_vendor: BTreeMap::from([
                    ("codex".to_string(), 0),
                    ("dsh".to_string(), 60),
                ]),
            },
            ..Default::default()
        };
        save(tmp.path(), &cfg).unwrap();
        assert_eq!(load(tmp.path()).unwrap(), cfg);

        let yaml = std::fs::read_to_string(config_path(tmp.path())).unwrap();
        assert!(yaml.contains("idle_release_secs: 900"), "{yaml}");
        assert!(yaml.contains("account_yield_secs: 600"), "{yaml}");
        assert!(yaml.contains("idle_release_by_vendor:"), "{yaml}");
    }

    #[test]
    fn account_yield_is_a_window_or_never() {
        assert_eq!(
            SessionsConfig::default().account_yield(),
            Some(std::time::Duration::from_secs(3_600))
        );
        let never = SessionsConfig {
            account_yield_secs: 0,
            ..Default::default()
        };
        assert_eq!(never.account_yield(), None);
    }

    #[test]
    fn idle_release_for_applies_the_vendor_override_then_the_global_value() {
        let cfg = SessionsConfig {
            idle_release_secs: 300,
            idle_release_by_vendor: BTreeMap::from([
                ("codex".to_string(), 0),
                ("dsh".to_string(), 60),
            ]),
            ..Default::default()
        };
        assert_eq!(
            cfg.idle_release_for("claude"),
            Some(std::time::Duration::from_secs(300))
        );
        assert_eq!(
            cfg.idle_release_for("dsh"),
            Some(std::time::Duration::from_secs(60))
        );
        // `0` on a vendor means "never release", even with a global TTL set.
        assert_eq!(cfg.idle_release_for("codex"), None);
        // `0` globally disables idle release for every unlisted vendor.
        let off = SessionsConfig {
            idle_release_secs: 0,
            ..Default::default()
        };
        assert_eq!(off.idle_release_for("claude"), None);
    }

    #[test]
    fn sessions_section_stays_omitted_when_untouched() {
        let tmp = TempDir::new().unwrap();
        save(tmp.path(), &CcteamConfig::default()).unwrap();
        let yaml = std::fs::read_to_string(config_path(tmp.path())).unwrap();
        assert!(!yaml.contains("sessions:"), "{yaml}");
    }
}
