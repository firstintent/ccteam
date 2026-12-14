//! Locating Claude Code's per-project transcript directory,
//! `~/.claude/projects/<encoded-cwd>/`.
//!
//! Anthropic's `claude` CLI writes one JSONL transcript per session under
//! that directory; ccteam reads it (never writes conversation content) for
//! recovery and to push session titles through the vendor's documented
//! `custom-title` entry.

use std::path::{Path, PathBuf};

/// Encode a cwd path the way Anthropic does for
/// `~/.claude/projects/<encoded>/`: replace every `/` with `-`. Leading
/// `/` becomes a leading `-` (matches the on-disk layout — see
/// `~/.claude/projects/-home-rob-workplace-agents-ccteam/`).
pub fn encode_project_cwd(cwd: &Path) -> String {
    let s = cwd.to_string_lossy();
    s.chars()
        .map(|ch| if matches!(ch, '/' | '.') { '-' } else { ch })
        .collect()
}

/// Resolve `~/.claude/projects/<encoded-cwd>/`.
///
/// Claude encodes the cwd into the dir name by string-substitution (no
/// symlink resolution). When a project lives under a symlinked path
/// (e.g. `~/nasworkspace` → `/vol4/.../nasworkspace`), Claude writes its
/// transcript under the **canonical** path's encoding (its hook payload's
/// `cwd` is the resolved path), while the gateway may tail using the
/// registered/launch (symlinked) path. The two encodings differ, so a
/// reader would look in the wrong dir and never see the reply. Resolve to
/// whichever encoded dir actually exists (raw first to preserve the
/// non-symlink fast path; then the canonicalized form).
pub fn anthropic_project_dir(cwd: &Path) -> Option<PathBuf> {
    let home = dirs::home_dir()?;
    let base = home.join(".claude").join("projects");
    Some(resolve_project_dir_in(&base, cwd))
}

/// Resolve a managed sid's bound Claude profile for reads that outlive its
/// process (recovery, titles). A confirmed profile is read as recorded. A
/// binding no launch has confirmed yet (a new session, or one that just
/// switched accounts) reads cswap's shared history: switching is only allowed
/// once the transcript is there (#236).
pub fn anthropic_bound_project_dir(
    cwd: &Path,
    account: Option<&super::claude_accounts::ClaudeAccountBinding>,
) -> Option<PathBuf> {
    match account.and_then(|account| account.config_dir.as_ref()) {
        Some(config_dir) => Some(anthropic_project_dir_in(&config_dir.join("projects"), cwd)),
        None => anthropic_project_dir(cwd),
    }
}

/// [`anthropic_project_dir`] against an explicitly supplied Claude projects
/// root — the injection seam so tests never touch the real
/// `~/.claude/projects/`.
pub fn anthropic_project_dir_in(claude_projects_root: &Path, cwd: &Path) -> PathBuf {
    resolve_project_dir_in(claude_projects_root, cwd)
}

fn resolve_project_dir_in(base: &Path, cwd: &Path) -> PathBuf {
    let raw = base.join(encode_project_cwd(cwd));
    if raw.exists() {
        return raw;
    }
    if let Ok(canon) = std::fs::canonicalize(cwd) {
        if canon != cwd {
            let canon_dir = base.join(encode_project_cwd(&canon));
            if canon_dir.exists() {
                return canon_dir;
            }
        }
    }
    // Neither exists yet (fresh session, no transcript written) — fall back
    // to the raw encoding; it'll be created/matched once Claude writes.
    raw
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn encode_project_cwd_uses_dashes() {
        let p = Path::new("/home/rob/workplace/agents/ccteam");
        assert_eq!(encode_project_cwd(p), "-home-rob-workplace-agents-ccteam");
        let p = Path::new("/tmp/.tmpBxJUlA");
        assert_eq!(encode_project_cwd(p), "-tmp--tmpBxJUlA");
    }

    #[test]
    fn resolve_project_dir_follows_symlinked_cwd_to_canonical_encoding() {
        // Repro: a project under a symlinked path (e.g. ~/nasworkspace ->
        // /vol4/.../nasworkspace). Claude writes its transcript dir under
        // the CANONICAL encoding; the gateway resolves using the symlink path.
        let tmp = TempDir::new().unwrap();
        let base = tmp.path().join("projects");
        std::fs::create_dir_all(&base).unwrap();

        let real = tmp.path().join("real-proj");
        std::fs::create_dir_all(&real).unwrap();
        let link = tmp.path().join("link-proj");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        // Claude wrote the transcript dir under the canonical (real) encoding.
        let canon = std::fs::canonicalize(&real).unwrap();
        let canon_dir = base.join(encode_project_cwd(&canon));
        std::fs::create_dir_all(&canon_dir).unwrap();

        // Asked with the symlink path → resolves to the canonical dir.
        assert_eq!(resolve_project_dir_in(&base, &link), canon_dir);

        // A non-symlink project whose raw encoding exists stays on raw.
        let plain = tmp.path().join("plain-proj");
        std::fs::create_dir_all(&plain).unwrap();
        let raw_dir = base.join(encode_project_cwd(&plain));
        std::fs::create_dir_all(&raw_dir).unwrap();
        assert_eq!(resolve_project_dir_in(&base, &plain), raw_dir);
    }
}
