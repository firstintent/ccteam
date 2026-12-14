//! `POST /internal/hook/{kind}[/{action}]` — the one door an outside
//! process uses to hand this daemon a fact for its ledger. Today that is
//! `ccteam flow run`'s RUN-LEVEL envelope (`flow-run/{started,finished,
//! brake}`); the handler calls [`ccteam_hooks::dispatch`] and answers `204`
//! for a side-effect-only kind or the decision JSON for a kind that returns
//! one.
//!
//! Auth: this router sits under the same `auth_layer` middleware as the
//! rest of the stateful router (bearer `ccteam:<hex>` when auth is on).

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use serde_json::{json, Value};

use crate::state::AppState;

/// Build the `POST /internal/hook/{kind}[/{action}]` router.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/internal/hook/{kind}", post(handle_no_action))
        .route("/internal/hook/{kind}/{action}", post(handle_with_action))
}

async fn handle_no_action(
    State(app): State<AppState>,
    Path(kind): Path<String>,
    identity: Option<axum::Extension<crate::auth::Identity>>,
    body: Option<Json<Value>>,
) -> Response {
    let identity = identity.map(|axum::Extension(id)| id);
    dispatch(&app, &kind, None, identity.as_ref(), body.map(|Json(v)| v)).await
}

async fn handle_with_action(
    State(app): State<AppState>,
    Path((kind, action)): Path<(String, String)>,
    identity: Option<axum::Extension<crate::auth::Identity>>,
    body: Option<Json<Value>>,
) -> Response {
    let identity = identity.map(|axum::Extension(id)| id);
    dispatch(
        &app,
        &kind,
        Some(&action),
        identity.as_ref(),
        body.map(|Json(v)| v),
    )
    .await
}

/// Shared invocation path. `None` body is normalized to `Value::Null` so a
/// handler sees an empty submission rather than a parse failure.
async fn dispatch(
    app: &AppState,
    kind: &str,
    action: Option<&str>,
    identity: Option<&crate::auth::Identity>,
    body: Option<Value>,
) -> Response {
    let t0 = std::time::Instant::now();
    let stdin = body.unwrap_or(Value::Null);
    // `flow-run` names its target project IN THE BODY, so the URL-shaped ACL
    // choke point (`auth::project_acl_layer`) cannot see it — gate it here
    // with the same ownership policy and the same non-disclosing 404. Missing
    // `Identity` extension mirrors `project_acl_layer`: a loopback / open-mode
    // daemon runs without auth and that posture IS the single-user admin
    // (checker s523 R1: without this, any authenticated tenant could append
    // envelope rows to another tenant's journal).
    if kind == "flow-run" {
        if let Some(slug) = stdin.get("project").and_then(|v| v.as_str()) {
            // Shape BEFORE ownership: `can_see_project` resolves the slug
            // into a filesystem path (`project_state(slug)`), so a
            // traversal-shaped "slug" must be refused before it can probe
            // paths outside the project namespace (s523 R2). Same check the
            // hooks-lib writer runs — one validator, two gates, same order.
            if ccteam_hooks::flow_run::ensure_ledger_slug(slug).is_err() {
                return (
                    StatusCode::NOT_FOUND,
                    Json(json!({"error": format!("project not found: {slug}")})),
                )
                    .into_response();
            }
            let caller = identity
                .cloned()
                .unwrap_or_else(crate::auth::Identity::admin);
            if !crate::routes::api_v1::can_see_project(app, &caller, slug) {
                return (
                    StatusCode::NOT_FOUND,
                    Json(json!({"error": format!("project not found: {slug}")})),
                )
                    .into_response();
            }
        }
        // A body without `project` falls through: the hooks-library validator
        // rejects it with its own "missing `project`" error.
    }
    // `ccteam_hooks::dispatch` does blocking file I/O (a ledger append) —
    // run it on the blocking pool so it never stalls the daemon runtime.
    let paths = app.paths.clone();
    let kind_owned = kind.to_string();
    let action_owned = action.map(str::to_string);
    let result = match tokio::task::spawn_blocking(move || {
        ccteam_hooks::dispatch(&paths, &kind_owned, action_owned.as_deref(), &stdin)
    })
    .await
    {
        Ok(r) => r,
        Err(join_err) => {
            tracing::warn!(
                event = "latency",
                stage = "hook.recv.err",
                kind = %kind,
                action = action.unwrap_or(""),
                elapsed_ms = t0.elapsed().as_millis() as u64,
                error = %join_err,
                "latency hook.recv (dispatch task panicked)"
            );
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(
                    json!({"ok": false, "error": format!("hook dispatch task panicked: {join_err}")}),
                ),
            )
                .into_response();
        }
    };
    match result {
        Ok(Some(decision)) => {
            tracing::info!(
                event = "latency",
                stage = "hook.recv",
                kind = %kind,
                action = action.unwrap_or(""),
                elapsed_ms = t0.elapsed().as_millis() as u64,
                decision = true,
                "latency hook.recv"
            );
            Json(decision).into_response()
        }
        Ok(None) => {
            tracing::info!(
                event = "latency",
                stage = "hook.recv",
                kind = %kind,
                action = action.unwrap_or(""),
                elapsed_ms = t0.elapsed().as_millis() as u64,
                decision = false,
                "latency hook.recv"
            );
            // 204 No Content — a side-effect-only kind has nothing to say.
            StatusCode::NO_CONTENT.into_response()
        }
        Err(err) => {
            tracing::warn!(
                event = "latency",
                stage = "hook.recv.err",
                kind = %kind,
                action = action.unwrap_or(""),
                elapsed_ms = t0.elapsed().as_millis() as u64,
                error = %err,
                "latency hook.recv (failed)"
            );
            // 5xx with the message in the body: the submitter logs it.
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"ok": false, "error": format!("{err:#}")})),
            )
                .into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    // Unit-level tests live in the `internal_hook_test.rs` integration
    // file (full `axum::serve` + reqwest round-trip) so the dependency
    // surface mirrors the rest of the routes/ tests in this crate
    // (`actions_test.rs`, `dashboard_test.rs`, ...).
    #[test]
    fn router_compiles() {
        // smoke — keeps the inline test module non-empty so
        // `cargo test --lib -p ccteam-web` exercises the route build.
        let _: axum::Router<crate::state::AppState> = super::router();
    }
}
