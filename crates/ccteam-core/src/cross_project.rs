//! What sessions of one project may do with the sessions of ANOTHER project of
//! the same owner (docs-local issue #264).
//!
//! Two questions, answered in this order and nowhere else:
//!
//! 1. **Is it the same owner?** Decided by the one ownership policy
//!    ([`identity::can_see_owner`]) on the two persisted
//!    [`ProjectState::owner`] tags. Different owners stay mutually invisible
//!    whatever either project's settings say.
//! 2. **What did the owner allow on the TARGET project?** Reading is on until
//!    switched off; sending is off until the source project is named.
//!
//! The settings live in the target project's `state.json`, next to `owner`.
//! Every lookup fails closed: a project that is not registered, or whose state
//! cannot be read, is nobody's peer.

use std::collections::BTreeSet;

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};

use crate::config::{self, ProjectEntry};
use crate::identity;
use crate::paths::CcteamPaths;
use crate::state::ProjectState;

/// A project's own settings for the owner's other projects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrossProjectAccess {
    /// Sessions of the owner's other projects may read this project's sessions.
    #[serde(default = "default_read")]
    pub read: bool,
    /// Projects whose sessions may send to this project's sessions. Being named
    /// includes reading: a sender has to be able to read its answer.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub send_from: BTreeSet<String>,
}

fn default_read() -> bool {
    true
}

impl Default for CrossProjectAccess {
    fn default() -> Self {
        Self {
            read: default_read(),
            send_from: BTreeSet::new(),
        }
    }
}

impl CrossProjectAccess {
    /// Lets `state.json` omit the untouched default.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// What one project's sessions may do with another project's sessions, once
/// both are known to have the same owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerAccess {
    pub read: bool,
    pub send: bool,
}

/// What `caller`'s sessions may do with `target`'s sessions. `None` = not a
/// peer at all (another owner, unregistered, unreadable, or the same project)
/// — which callers must not tell apart from "does not exist".
pub fn peer_access(paths: &CcteamPaths, caller: &str, target: &str) -> Option<PeerAccess> {
    let projects = registry(paths);
    let caller_state = state_of(&projects, caller)?;
    access_between(caller, &caller_state, target, &state_of(&projects, target)?)
}

/// The owner's other registered projects, by slug.
pub fn sibling_projects(paths: &CcteamPaths, slug: &str) -> Vec<String> {
    peers_of(paths, slug, |_| true)
}

/// The projects whose sessions `caller`'s sessions may read, by slug.
pub fn readable_projects(paths: &CcteamPaths, caller: &str) -> Vec<String> {
    peers_of(paths, caller, |access| access.read)
}

/// A `send_from` entry that is not one of the owner's other projects: another
/// owner's, unregistered, or the project itself — deliberately one answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not one of your other projects: {0}")]
pub struct NotASibling(pub String);

/// Replace `slug`'s settings. Refused with [`NotASibling`], saving nothing,
/// when `send_from` names anything but the owner's other projects.
pub fn set_cross_project_access(
    paths: &CcteamPaths,
    slug: &str,
    access: CrossProjectAccess,
) -> Result<()> {
    let siblings: BTreeSet<String> = sibling_projects(paths, slug).into_iter().collect();
    if let Some(unknown) = access.send_from.difference(&siblings).next() {
        return Err(NotASibling(unknown.clone()).into());
    }
    update_state(paths, slug, |state| state.cross_project = access)
}

/// Drop `slug` from every other project's list. Called when a project is
/// deregistered: slugs are reused, and a new project must not inherit what was
/// allowed to an old one.
pub fn forget_project(paths: &CcteamPaths, slug: &str) -> Result<()> {
    let projects = registry(paths);
    for other in &projects {
        let named = state_of(&projects, &other.slug)
            .is_some_and(|state| state.cross_project.send_from.contains(slug));
        if named {
            update_state(paths, &other.slug, |state| {
                state.cross_project.send_from.remove(slug);
            })?;
        }
    }
    Ok(())
}

fn access_between(
    caller: &str,
    caller_state: &ProjectState,
    target: &str,
    target_state: &ProjectState,
) -> Option<PeerAccess> {
    if caller == target || !same_owner(caller_state, target_state) {
        return None;
    }
    let access = &target_state.cross_project;
    let send = access.send_from.contains(caller);
    Some(PeerAccess {
        read: access.read || send,
        send,
    })
}

fn peers_of(paths: &CcteamPaths, slug: &str, keep: impl Fn(PeerAccess) -> bool) -> Vec<String> {
    let projects = registry(paths);
    let Some(own) = state_of(&projects, slug) else {
        return Vec::new();
    };
    let mut peers: Vec<String> = projects
        .iter()
        .filter(|entry| {
            state_of(&projects, &entry.slug)
                .and_then(|state| access_between(slug, &own, &entry.slug, &state))
                .is_some_and(&keep)
        })
        .map(|entry| entry.slug.clone())
        .collect();
    peers.sort();
    peers
}

/// Whether two projects belong to one owner, through the shared policy: a
/// tenant's project is a peer of that tenant's projects only; every other
/// project is in the operator's pool.
fn same_owner(a: &ProjectState, b: &ProjectState) -> bool {
    let tenant = a
        .owner
        .as_deref()
        .filter(|owner| identity::is_tenant_owned(Some(owner)))
        .and_then(|owner| owner.strip_prefix(identity::WEB_OWNER_PREFIX));
    let (user_id, is_admin) = match tenant {
        Some(id) => (id, false),
        None => (identity::ADMIN_WEB_ID, true),
    };
    identity::can_see_owner(user_id, is_admin, b.owner.as_deref())
}

/// The registered projects. An unreadable registry registers nobody.
fn registry(paths: &CcteamPaths) -> Vec<ProjectEntry> {
    config::load(&paths.root)
        .map(|cfg| cfg.projects)
        .unwrap_or_default()
}

/// The state of a REGISTERED project; `None` otherwise. A deregistered project
/// keeps its files on disk, so the state file alone proves nothing.
fn state_of(projects: &[ProjectEntry], slug: &str) -> Option<ProjectState> {
    let entry = projects.iter().find(|entry| entry.slug == slug)?;
    ProjectState::load(&CcteamPaths::project_state_in(&entry.path)).ok()
}

fn update_state(
    paths: &CcteamPaths,
    slug: &str,
    change: impl FnOnce(&mut ProjectState),
) -> Result<()> {
    let entry = config::lookup_project(&paths.root, slug)?
        .ok_or_else(|| anyhow!("project not registered: {slug}"))?;
    let path = CcteamPaths::project_state_in(&entry.path);
    let mut state =
        ProjectState::load(&path).with_context(|| format!("load {}", path.display()))?;
    change(&mut state);
    state.save(&path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths_in(tmp: &std::path::Path) -> CcteamPaths {
        CcteamPaths {
            root: tmp.join("home"),
            projects_root: tmp.join("projects"),
        }
    }

    fn seed(paths: &CcteamPaths, slug: &str, owner: Option<&str>) {
        let dir = paths.projects_root.join(slug);
        let mut state = ProjectState::initial(slug.to_string());
        state.owner = owner.map(str::to_string);
        state.save(&CcteamPaths::project_state_in(&dir)).unwrap();
        config::upsert_project(
            &paths.root,
            ProjectEntry {
                slug: slug.to_string(),
                path: dir,
                host: crate::LOCAL_HOST.to_string(),
                remote_slug: None,
                remote_path: None,
                team: "dev".to_string(),
                installed_at: chrono::Utc::now(),
            },
        )
        .unwrap();
    }

    fn access(read: bool, send_from: &[&str]) -> CrossProjectAccess {
        CrossProjectAccess {
            read,
            send_from: send_from.iter().map(|slug| slug.to_string()).collect(),
        }
    }

    const READ_ONLY: Option<PeerAccess> = Some(PeerAccess {
        read: true,
        send: false,
    });

    #[test]
    fn one_owners_projects_read_by_default_and_send_only_when_named() {
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = paths_in(tmp.path());
        // Every tag the operator's own projects carry, web and IM alike.
        seed(&paths, "web", Some("user:web-api"));
        seed(&paths, "im", Some("telegram:42"));
        seed(&paths, "legacy", None);
        for (caller, target) in [("web", "im"), ("im", "web"), ("legacy", "im")] {
            assert_eq!(peer_access(&paths, caller, target), READ_ONLY);
        }

        set_cross_project_access(&paths, "im", access(true, &["web"])).unwrap();
        assert_eq!(
            peer_access(&paths, "web", "im"),
            Some(PeerAccess {
                read: true,
                send: true
            })
        );
        // One direction, one pair.
        assert_eq!(peer_access(&paths, "im", "web"), READ_ONLY);
        assert_eq!(peer_access(&paths, "legacy", "im"), READ_ONLY);
    }

    #[test]
    fn closing_reads_keeps_a_named_sender_able_to_read_its_answer() {
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = paths_in(tmp.path());
        for slug in ["a", "b", "c"] {
            seed(&paths, slug, Some("user:u1"));
        }
        set_cross_project_access(&paths, "c", access(false, &["a"])).unwrap();
        assert_eq!(
            peer_access(&paths, "a", "c"),
            Some(PeerAccess {
                read: true,
                send: true
            })
        );
        assert_eq!(
            peer_access(&paths, "b", "c"),
            Some(PeerAccess {
                read: false,
                send: false
            })
        );
        assert_eq!(readable_projects(&paths, "a"), ["b", "c"]);
        assert_eq!(readable_projects(&paths, "b"), ["a"]);
    }

    #[test]
    fn another_owner_is_never_a_peer_even_when_named() {
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = paths_in(tmp.path());
        seed(&paths, "admin", Some("user:web-api"));
        seed(&paths, "legacy", None);
        seed(&paths, "alice", Some("user:ualice"));
        seed(&paths, "bob", Some("user:ubob"));
        // A list written by hand (or left over from an ownership change) does
        // not reach across owners.
        update_state(&paths, "alice", |state| {
            state.cross_project = access(true, &["admin", "bob", "legacy"]);
        })
        .unwrap();
        for outsider in ["admin", "bob", "legacy"] {
            assert_eq!(peer_access(&paths, outsider, "alice"), None, "{outsider}");
            assert_eq!(peer_access(&paths, "alice", outsider), None, "{outsider}");
        }
        assert!(sibling_projects(&paths, "alice").is_empty());
        assert_eq!(sibling_projects(&paths, "admin"), ["legacy"]);
    }

    #[test]
    fn an_unregistered_or_unreadable_project_is_nobodys_peer() {
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = paths_in(tmp.path());
        seed(&paths, "a", None);
        seed(&paths, "gone", None);
        seed(&paths, "broken", None);
        assert_eq!(peer_access(&paths, "a", "gone"), READ_ONLY);
        // Its files stay on disk; only the registry entry goes.
        config::remove_project(&paths.root, "gone").unwrap();
        let broken = CcteamPaths::project_state_in(&paths.project_dir("broken"));
        std::fs::write(&broken, "{").unwrap();
        for other in ["gone", "broken", "never", "a"] {
            assert_eq!(peer_access(&paths, "a", other), None, "{other}");
            assert_eq!(peer_access(&paths, other, "a"), None, "{other}");
        }
    }

    #[test]
    fn only_the_owners_other_projects_can_be_named() {
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = paths_in(tmp.path());
        seed(&paths, "a", Some("user:u1"));
        seed(&paths, "b", Some("user:u1"));
        seed(&paths, "foreign", Some("user:u2"));
        for bad in ["foreign", "never", "a"] {
            let err = set_cross_project_access(&paths, "a", access(true, &["b", bad])).unwrap_err();
            assert_eq!(
                err.to_string(),
                format!("not one of your other projects: {bad}")
            );
        }
        assert_eq!(peer_access(&paths, "b", "a"), READ_ONLY, "nothing was kept");
    }

    #[test]
    fn a_reused_slug_does_not_inherit_what_the_old_project_was_allowed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = paths_in(tmp.path());
        seed(&paths, "a", None);
        seed(&paths, "old", None);
        seed(&paths, "kept", None);
        set_cross_project_access(&paths, "a", access(false, &["old", "kept"])).unwrap();
        config::remove_project(&paths.root, "old").unwrap();
        forget_project(&paths, "old").unwrap();
        let state = state_of(&registry(&paths), "a").unwrap();
        assert_eq!(state.cross_project, access(false, &["kept"]));
    }

    #[test]
    fn state_json_carries_the_settings_only_when_they_differ_from_the_default() {
        let mut state = ProjectState::initial("a".into());
        let json = serde_json::to_value(&state).unwrap();
        assert!(json.get("cross_project").is_none(), "{json}");
        let loaded: ProjectState = serde_json::from_value(json).unwrap();
        assert!(loaded.cross_project.is_default());
        state.cross_project = access(false, &["b"]);
        let json = serde_json::to_value(&state).unwrap();
        assert_eq!(
            json["cross_project"],
            serde_json::json!({"read": false, "send_from": ["b"]})
        );
        let loaded: ProjectState = serde_json::from_value(json).unwrap();
        assert_eq!(loaded.cross_project, access(false, &["b"]));
    }
}
