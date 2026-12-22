//! Issue #264 — what sessions of the owner's other projects may do with this
//! project's sessions (`GET` / `PUT /api/v1/projects/{slug}/cross-project`).
//!
//! The policy and its storage live in [`ccteam_core::cross_project`]; this is
//! the owner's face of it, and the only one — agents get no tool for it.
//! Changes apply to the next tool call; nothing is cached.
//!
//! Auth: `/api/v1/projects/{slug}/…` rides the single project-ownership choke
//! point (`auth::project_acl_layer`), so whoever gets here owns the project.

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use ccteam_core::cross_project::{self, CrossProjectAccess, NotASibling};
use ccteam_core::ProjectState;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::state::AppState;

/// `GET` / `PUT /api/v1/projects/{slug}/cross-project` response.
#[derive(Debug, Serialize, ToSchema)]
pub struct CrossProjectDoc {
    /// Sessions of the owner's other projects may read this project's sessions
    /// (default true).
    pub read: bool,
    /// Projects whose sessions may send to this project's sessions (default
    /// none). Being listed includes reading.
    pub send_from: Vec<String>,
    /// The owner's other projects — what `send_from` may name.
    pub projects: Vec<String>,
}

/// `PUT /api/v1/projects/{slug}/cross-project` request body (full replacement).
#[derive(Debug, Deserialize, ToSchema)]
pub struct CrossProjectPutBody {
    pub read: bool,
    pub send_from: Vec<String>,
}

fn error(status: StatusCode, message: String) -> Response {
    (status, Json(serde_json::json!({ "error": message }))).into_response()
}

/// The current settings, or the response that says why there are none.
fn current(app: &AppState, slug: &str) -> Response {
    let path = app.paths.project_state(slug);
    if !path.exists() {
        return error(StatusCode::NOT_FOUND, format!("project not found: {slug}"));
    }
    match ProjectState::load(&path) {
        Ok(state) => {
            let projects = cross_project::sibling_projects(&app.paths, slug);
            let access = state.cross_project;
            Json(CrossProjectDoc {
                read: access.read,
                // A listed project that is no longer one of the owner's has no
                // access, so it is not reported as having any.
                send_from: access
                    .send_from
                    .into_iter()
                    .filter(|source| projects.contains(source))
                    .collect(),
                projects,
            })
            .into_response()
        }
        Err(err) => {
            tracing::error!(slug, %err, "cross-project settings read failed");
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("read project settings: {err}"),
            )
        }
    }
}

/// `GET /api/v1/projects/{slug}/cross-project` — what the owner's other
/// projects may do here.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/cross-project",
    tag = "projects",
    params(("slug" = String, Path, description = "Project slug")),
    responses(
        (status = 200, description = "Current settings", body = CrossProjectDoc),
        (status = 404, description = "Unknown project"),
        (status = 500, description = "Settings read failed"),
    ),
)]
pub(crate) async fn handle_get_cross_project(
    State(app): State<AppState>,
    Path(slug): Path<String>,
) -> Response {
    current(&app, &slug)
}

/// `PUT /api/v1/projects/{slug}/cross-project` — replace them. Effective on
/// the next tool call.
#[utoipa::path(
    put,
    path = "/api/v1/projects/{slug}/cross-project",
    tag = "projects",
    params(("slug" = String, Path, description = "Project slug")),
    request_body = CrossProjectPutBody,
    responses(
        (status = 200, description = "Saved settings", body = CrossProjectDoc),
        (status = 400, description = "`send_from` names something that is not one of your other projects"),
        (status = 404, description = "Unknown project"),
        (status = 500, description = "Settings write failed"),
    ),
)]
pub(crate) async fn handle_put_cross_project(
    State(app): State<AppState>,
    Path(slug): Path<String>,
    Json(body): Json<CrossProjectPutBody>,
) -> Response {
    if !app.paths.project_state(&slug).exists() {
        return error(StatusCode::NOT_FOUND, format!("project not found: {slug}"));
    }
    let access = CrossProjectAccess {
        read: body.read,
        send_from: body.send_from.into_iter().collect(),
    };
    match cross_project::set_cross_project_access(&app.paths, &slug, access) {
        Ok(()) => current(&app, &slug),
        Err(err) if err.is::<NotASibling>() => error(StatusCode::BAD_REQUEST, err.to_string()),
        Err(err) => {
            tracing::error!(slug, %err, "cross-project settings write failed");
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("write project settings: {err}"),
            )
        }
    }
}
