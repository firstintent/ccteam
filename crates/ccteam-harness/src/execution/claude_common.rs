//! Shared adapter primitives — the small, drift-prone bits of the Claude
//! spawn ([`super::claude_stream_json::ClaudeStreamJsonAdapter`]) plus the
//! chat identity env and ChoicePrompt token the ACP adapters reuse.
//!
//! Scope is deliberately narrow: binary resolution, the argv segments
//! (`--agent`, `--model`, permission core), the chat identity env, and the
//! ChoicePrompt token. Transport-specific flags (`--no-chrome`,
//! `--input-format`, the `--permission-prompt-tool stdio` HITL extra, the
//! `CCTEAM_HOOKLESS` marker) stay in the adapter that owns them.
//!
//! ## Zero-injection red line (CLAUDE.md §三)
//!
//! Role persona is bound **only** via vendor-native `--agent <role>` (the agent
//! self-reads `.claude/agents/<role>.md`); an empty role omits `--agent`
//! entirely (roleless = bare claude reads the project's own `CLAUDE.md`). None
//! of these helpers ever emit `--append-system-prompt` or any system-prompt
//! field.

use crate::PermissionMode;

/// Resolve the `claude` binary path, honoring the `CCTEAM_CLAUDE_BIN` override
/// (tests point it at a fake NDJSON-emitting script). Single source so every
/// spawn path agrees on the program path.
pub fn claude_bin() -> String {
    std::env::var(crate::CLAUDE_BIN_ENV).unwrap_or_else(|_| "claude".to_string())
}

/// Push the `--agent <role>` persona pair onto `argv` **iff** `role` is
/// non-empty. An empty role (roleless) omits `--agent` so bare claude reads the
/// project's own `CLAUDE.md` — the legitimate zero-injection shape.
pub fn push_agent_arg(argv: &mut Vec<String>, role: &str) {
    if !role.is_empty() {
        argv.push("--agent".to_string());
        argv.push(role.to_string());
    }
}

/// Strip a trailing `[1m]` (case-insensitive) — ccteam's 1M-context **display**
/// tag — from a model id. claude's `--model` rejects the tagged form (`…[1m]`)
/// and silently defaults to sonnet; the bare base id (short alias or full id)
/// is accepted. The 1M window is re-requested separately (stream-json:
/// `set_model` post-init).
pub fn strip_context_tag(model: &str) -> &str {
    let m = model.trim();
    if m.len() >= 4 && m[m.len() - 4..].eq_ignore_ascii_case("[1m]") {
        m[..m.len() - 4].trim_end()
    } else {
        m
    }
}

/// Push the `--model <id>` pair onto `argv` when a non-blank model is set
/// (blank / whitespace-only omits it → vendor default). The `[1m]` display tag
/// is stripped first: `claude --model X[1m]` is rejected (→ silent default to
/// sonnet), so the base id goes on argv and the 1M window is re-requested via
/// `set_model` post-init.
pub fn push_model_arg(argv: &mut Vec<String>, model_id: Option<&str>) {
    if let Some(model) = model_id.map(str::trim).filter(|m| !m.is_empty()) {
        argv.push("--model".to_string());
        argv.push(strip_context_tag(model).to_string());
    }
}

/// The core of the permission-posture argv segment:
///
/// - `Skip` → `["--dangerously-skip-permissions"]` (every tool runs, no prompt).
/// - `Hitl` → `["--permission-mode", "default"]` (drops the skip flag so the
///   native ask-path stays alive; MANDATORY because a user-global auto mode
///   would otherwise mask prompts).
///
/// Transport-specific extras are added by the caller AROUND this core, never
/// folded in here: the stream-json path prepends `--permission-prompt-tool
/// stdio` for `Hitl` (its `can_use_tool` reverse-RPC channel).
pub fn permission_args(mode: PermissionMode) -> Vec<String> {
    match mode {
        PermissionMode::Skip => vec!["--dangerously-skip-permissions".to_string()],
        PermissionMode::Hitl => vec!["--permission-mode".to_string(), "default".to_string()],
    }
}

/// Environment key for the chat session's role persona (read by the
/// `session_*` MCP forwarder).
pub const CHAT_ROLE_ENV: &str = "CCTEAM_CHAT_ROLE";
/// Environment key for the chat session's project slug.
pub const CHAT_SLUG_ENV: &str = "CCTEAM_CHAT_SLUG";
/// Environment key for the per-session secret authenticating `session_*` calls
/// to the daemon's `sid -> {role, secret}` map.
pub const CHAT_SECRET_ENV: &str = "CCTEAM_CHAT_SECRET";
/// Environment key carrying ccteam's `s<N>` session id (NOT the Anthropic
/// session UUID) to the forwarder.
pub const CHAT_SID_ENV: &str = "CCTEAM_CHAT_SID";

/// The always-present base of a chat session's spawn env: `CCTEAM_CHAT_ROLE` +
/// `CCTEAM_CHAT_SLUG`. Callers append protocol-specific vars (e.g. the
/// stream-json `CCTEAM_HOOKLESS` marker) BEFORE calling [`push_secret_sid`].
pub fn chat_env_role_slug(role: &str, slug: &str) -> Vec<(String, String)> {
    vec![
        (CHAT_ROLE_ENV.to_string(), role.to_string()),
        (CHAT_SLUG_ENV.to_string(), slug.to_string()),
    ]
}

/// Append `CCTEAM_CHAT_SECRET` / `CCTEAM_CHAT_SID` to `env`, each ONLY when
/// non-empty (an empty secret / sid — tests — omits the var entirely,
/// preserving a minimal env exactly).
pub fn push_secret_sid(env: &mut Vec<(String, String)>, secret: &str, sid: &str) {
    if !secret.is_empty() {
        env.push((CHAT_SECRET_ENV.to_string(), secret.to_string()));
    }
    if !sid.is_empty() {
        env.push((CHAT_SID_ENV.to_string(), sid.to_string()));
    }
}

/// A per-prompt unique [`crate::ChoicePrompt`] token (≤16B ASCII, no `:`): the
/// low 40 bits of the current wall-clock nanos, hex, behind a caller-supplied
/// `prefix`. The gateway resolves picker callbacks token-globally, so a
/// name-based token would collide when two sessions raise the same command's
/// picker at once. Prefixes distinguish the source (e.g. `cm` = stream-json
/// model/choice picker).
pub fn unique_prompt_token(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{prefix}{:x}", (nanos as u64) & 0xff_ffff_ffff)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_agent_arg_omits_for_roleless() {
        let mut argv = vec!["claude".to_string()];
        push_agent_arg(&mut argv, "");
        assert_eq!(argv, vec!["claude".to_string()]);
        push_agent_arg(&mut argv, "dev");
        assert_eq!(
            argv,
            vec![
                "claude".to_string(),
                "--agent".to_string(),
                "dev".to_string()
            ]
        );
    }

    #[test]
    fn strip_context_tag_removes_1m_suffix() {
        assert_eq!(strip_context_tag("claude-opus-4-8[1m]"), "claude-opus-4-8");
        assert_eq!(strip_context_tag("opus[1m]"), "opus");
        assert_eq!(
            strip_context_tag("claude-sonnet-4-6[1M]"),
            "claude-sonnet-4-6"
        );
        assert_eq!(strip_context_tag("claude-opus-4-8"), "claude-opus-4-8");
        assert_eq!(strip_context_tag("sonnet"), "sonnet");
    }

    #[test]
    fn push_model_arg_strips_tag_and_skips_blank() {
        let mut a = Vec::new();
        push_model_arg(&mut a, Some("opus[1m]"));
        assert_eq!(a, vec!["--model".to_string(), "opus".to_string()]);
        // Blank / None → no pair.
        let mut c = Vec::new();
        push_model_arg(&mut c, Some("  "));
        push_model_arg(&mut c, None);
        assert!(c.is_empty());
    }

    #[test]
    fn permission_args_core() {
        assert_eq!(
            permission_args(PermissionMode::Skip),
            vec!["--dangerously-skip-permissions".to_string()]
        );
        assert_eq!(
            permission_args(PermissionMode::Hitl),
            vec!["--permission-mode".to_string(), "default".to_string()]
        );
        assert!(!permission_args(PermissionMode::Hitl)
            .contains(&"--dangerously-skip-permissions".to_string()));
    }

    #[test]
    fn env_base_and_optional_secret_sid() {
        let mut env = chat_env_role_slug("dev", "demo");
        assert_eq!(
            env,
            vec![
                ("CCTEAM_CHAT_ROLE".to_string(), "dev".to_string()),
                ("CCTEAM_CHAT_SLUG".to_string(), "demo".to_string()),
            ]
        );
        // Empty secret + sid → nothing appended.
        push_secret_sid(&mut env, "", "");
        assert_eq!(env.len(), 2);
        // Non-empty → appended in order.
        push_secret_sid(&mut env, "sek", "s3");
        let map: std::collections::HashMap<_, _> = env.iter().cloned().collect();
        assert_eq!(
            map.get("CCTEAM_CHAT_SECRET").map(String::as_str),
            Some("sek")
        );
        assert_eq!(map.get("CCTEAM_CHAT_SID").map(String::as_str), Some("s3"));
    }

    #[test]
    fn unique_prompt_token_carries_prefix_and_is_hex() {
        let t = unique_prompt_token("cm");
        assert!(t.starts_with("cm"), "token {t} missing prefix");
        assert!(!t.contains(':'), "token {t} must have no colon");
        assert!(t.len() <= 16, "token {t} exceeds 16 bytes");
        assert!(t[2..].chars().all(|c| c.is_ascii_hexdigit()));
    }
}
