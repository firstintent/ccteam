//! V0.6.0 F107 — HarnessAdapter trait contract tests.
//!
//! 1. Trait signature compile-time guarantee (each production adapter
//!    satisfies the full trait).
//! 2. Adapter names / vendor routing are stable.
//! 3. `AgentVendor` serde round-trip + lowercase wire format.

use ccteam_harness::{
    execution::{ClaudeStreamJsonAdapter, CodexAppServerAdapter},
    AgentVendor, HarnessAdapter,
};

#[test]
fn trait_signature_compile_time_guarantee() {
    // If this compiles, every adapter satisfies the full trait contract:
    // 5 async lifecycle + name + vendor (v0.6) PLUS the v0.8.5 no-default
    // `handle_directive` + `thread_status`. A new vendor that forgets
    // either fails to compile here — the anti-silent-downgrade lock.
    fn assert_trait_impl<T: HarnessAdapter>() {}
    assert_trait_impl::<ClaudeStreamJsonAdapter>();
    assert_trait_impl::<CodexAppServerAdapter>();
}

#[test]
fn adapter_names_and_vendors_are_stable() {
    let claude = ClaudeStreamJsonAdapter::new();
    assert_eq!(claude.name(), "claude-stream-json");
    assert_eq!(claude.vendor(), AgentVendor::Claude);
    let codex = CodexAppServerAdapter::new();
    assert_eq!(codex.name(), "codex-app-server");
    assert_eq!(codex.vendor(), AgentVendor::Codex);
}

#[test]
fn agent_vendor_serde_round_trip() {
    for v in [AgentVendor::Claude, AgentVendor::Codex] {
        let s = serde_json::to_string(&v).unwrap();
        let back: AgentVendor = serde_json::from_str(&s).unwrap();
        assert_eq!(v, back);
    }
}

#[test]
fn agent_vendor_serde_lowercase_wire_format() {
    // Wire format must be `"claude"` / `"codex"` so progress.jsonl
    // executor field (V0.4.5 F80) stays compatible.
    let s = serde_json::to_string(&AgentVendor::Claude).unwrap();
    assert_eq!(s, "\"claude\"");
    let s = serde_json::to_string(&AgentVendor::Codex).unwrap();
    assert_eq!(s, "\"codex\"");
}
