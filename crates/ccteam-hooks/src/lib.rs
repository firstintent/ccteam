//! ccteam-hooks: handlers behind the daemon's `POST
//! /internal/hook/{kind}[/{action}]` door — the one route an outside
//! process uses to hand this daemon a fact for its ledger.
//!
//! The only kind today is `flow-run`: `ccteam flow run` submits its
//! RUN-LEVEL envelope (`started` / `finished` / `brake`) here (see
//! [`flow_run`]).

use anyhow::{anyhow, Result};
use ccteam_core::CcteamPaths;
use serde_json::Value;

pub mod flow_run;

pub use flow_run::flow_run;

/// Dispatch one `/internal/hook/{kind}[/{action}]` submission.
///
/// `kind` names the handler; `action` is its required positional argument
/// when the kind takes one. `stdin` is the JSON request body.
///
/// Returns `Some(Value)` when the handler produces a decision body and
/// `None` for side-effect-only handlers (the HTTP layer answers `204`).
/// Errors propagate to the caller, which maps them to a 5xx with the
/// message in the body.
pub fn dispatch(
    paths: &CcteamPaths,
    kind: &str,
    action: Option<&str>,
    stdin: &Value,
) -> Result<Option<Value>> {
    match kind {
        // 2026-09-01 — `ccteam flow run` submits its RUN-LEVEL envelope
        // (`started` / `finished` / `brake`) here. See `flow_run` for why
        // this is a kind of its own rather than a generic progress append.
        "flow-run" => {
            let action =
                action.ok_or_else(|| anyhow!("hook `flow-run` requires an action argument"))?;
            flow_run(paths, action, stdin)?;
            Ok(None)
        }
        other => Err(anyhow!("unknown hook kind: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ccteam_core::CcteamPaths;
    use serde_json::json;
    use tempfile::TempDir;

    fn fake_paths(tmp: &TempDir) -> CcteamPaths {
        CcteamPaths {
            root: tmp.path().join(".ccteam"),
            projects_root: tmp.path().join("projects"),
        }
    }

    #[test]
    fn dispatch_unknown_kind_errors() {
        let tmp = TempDir::new().unwrap();
        let paths = fake_paths(&tmp);
        let err = dispatch(&paths, "bogus", None, &json!({})).unwrap_err();
        assert!(
            format!("{err:#}").contains("unknown hook kind"),
            "expected unknown-kind error, got: {err}",
        );
    }

    #[test]
    fn dispatch_flow_run_requires_action() {
        let tmp = TempDir::new().unwrap();
        let paths = fake_paths(&tmp);
        let err = dispatch(&paths, "flow-run", None, &json!({"project": "demo"})).unwrap_err();
        assert!(
            format!("{err:#}").contains("action"),
            "expected missing-action error, got: {err}",
        );
    }
}
