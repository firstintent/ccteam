//! Axum routers for the ccteam web layer.
//!
//! M5.0 shipped `/health`. M5.1 added `dashboard` / `project` /
//! `assets`. The pane
//! snapshot route adds raw ANSI bytes for browser-side xterm.js rendering
//! — M5.2's PNG `/screenshot/<slug>.png` route was **removed 2026-07-26**
//! (tmux-era screenshot surface culled with the MCP tool)
//! — and a `sse`/`harness_sse` progress-file SSE pair **removed in v0.9.0
//! W4** (superseded by the gateway-broadcast-backed `agents`/`sessions_api`
//! SSE endpoints). **M5.3** mounts `actions` (`POST
//! /api/<slug>/{btw,inject_decision,pause,resume}`) and the
//! `auth_layer` middleware that gates the entire stateful router when
//! token auth is enabled.

use axum::Router;

use crate::state::AppState;

// v0.9.0 W4 (F4) — team visualization: `GET /api/v1/agents/graph` +
// `GET /api/v1/agents/events` (global SSE). Merged into the `/api/v1`
// OpenApiRouter (see `openapi::build_api_v1`).
pub mod actions;
pub mod agents;
pub mod api_v1;
pub mod assets;
// v0.8.6 W5b ResDisk — resource API: capabilities probe.
pub mod capabilities;
// v0.8.18 柱1 — host-keyed agent report (`GET /api/v1/hosts` + `/{host}` +
// the only writable endpoint `POST .../register-mcp`). The host-first
// successor to the flat `capabilities` probe; shares `hosts::probe_bin`.
pub mod chat_ws;
pub mod dashboard;
pub mod dsh;
// Enrollment credentials for hand-started / EXTERNAL agents: the console's
// one-click "copy an MCP config another machine can paste" surface
// (`GET`/`POST /api/v1/enroll` + `DELETE /api/v1/enroll/{id}`). Merged into the
// `/api/v1` OpenApiRouter (see `openapi::build_api_v1`), so it rides the same
// auth gate as every other resource route.
pub mod enroll;
pub mod evolution;
// 2026-09-01 — `GET /api/v1/projects/{slug}/flow-runs`: the run-level envelope
// of `ccteam flow run`, folded back out of the project ledger.
pub mod files;
pub mod flow_runs;
pub mod health;
pub mod hosts;
// v0.8.8 F4 — web IM credential configuration (Telegram + Lark; masked
// read that never echoes secrets; validate-before-persist; restart-required).
pub mod im_config;
// V0.6.1 F139 — `POST /internal/hook/:kind[/:action]` daemon-side hook
// dispatcher (replaces per-hook `ccteam internal hook ...` cold spawn).
pub mod internal_hook;
// v0.8.9 Phase 2 — ccteam-hub plugin marketplace REST surface (global +
// per-project catalog, body preview, install). The network face of
// `ccteam_im::hub`; merged into the `/api/v1` OpenApiRouter (auto auth-gated).
pub mod marketplace;
// Spawn-tuning discovery (`GET /api/v1/models`): per-vendor observed model
// ids + reasoning-effort ladders, so a caller of `POST .../sessions` can see
// what `model` / `effort` a vendor takes. Advisory, never a spawn gate.
pub mod claude_accounts;
pub mod models;
// v0.8.7 W5 (Item E) — OpenAPI auto-docs. Aggregates every `/api/v1`
// handler into one `OpenApiRouter` (single source with the route table)
// + serves the spec (`/api/v1/openapi.json`) and Scalar UI (`/api/docs`).
pub mod openapi;
pub mod pane_snapshot;
pub mod project;
// v0.8.6 W5b ResDisk — resource API: project lifecycle (POST/DELETE) +
// project-scoped roles (GET/PUT). `project` (singular) is the legacy
// redirect handler; `projects` / `roles` are the new resource routers.
pub mod projects;
pub mod pty_ws;
pub mod roles;
// v0.9.11 TEAM-2 — per-project division-of-labor charter (`routing.md`):
// GET (project → global fallback → none) + PUT (project file only).
pub mod routing;
// Web composer attachments: project-scoped uploads + skill picker (the turn
// side lives in `sessions_api::handle_session_turn`'s `attachments[]`).
pub mod session;
// v0.9.9 W3 — user-level global skill library (`GET /api/v1/skills`).
// Project-local skill listing remains in `uploads`.
pub mod skills;
pub mod uploads;
// `GET /api/v1/usage` — per-harness ACCOUNT quota windows, from the daemon's
// own recorded observations (no network, no credentials — the script-side twin
// of the MCP `status{detail:"usage"}` body, rendered by `ccteam_im::usage_view`).
pub mod usage;
// VENDOR-INSTALL-1 — admin one-click vendor install/update jobs on the local
// host (`POST/GET /api/v1/hosts/{host}/vendors/{vendor}/install[/{job_id}]`).
// Recipe argv lives in `AgentProbeSpec::install_recipe`, executed shell-free.
pub mod vendor_install;
// VENDOR-QUOTA-1 — vendor subscription-quota snapshot for Ops & Hosts
// (`GET /api/v1/vendors/quota`, admin). Normalized model + pure parsers in
// `ccteam_core::vendor_quota`; this is the thin HTTP/credential/cache layer.
pub mod vendor_quota;
// v0.8.6 W5b ResSessions — session resource API over the gateway spine.
pub mod sessions_api;
// v0.8.9 Phase 4 — daemon-wide status aggregate (`GET /api/v1/status`) for the
// unified-shell cost pill + Status view. Merged into the `/api/v1`
// OpenApiRouter (auto auth-gated).
pub mod status;
// v0.8.8 B5 — 共享「sid → per-session pane 名」解析(pty_ws + pane_snapshot
// 共用,避免 vendor 分支两份漂移)。
pub mod session_pane;
// #251 — project terminals: REST (in the `/api/v1` OpenApiRouter) + the
// `ccteam-term.v1` socket at `/ws/{slug}/terminals/{tid}`.
pub mod terminals;
// v0.8.18 档1 — per-user web tenant management (web-first user CRUD; admin-gated).
pub mod users;
// v0.9 T4 — streamable HTTP MCP (`POST /mcp`). Self-gated (session principal OR
// enrollment credential — no web-token family, no admin tier); mounted OUTSIDE
// auth_layer in `lib::router_with_state`.
pub mod mcp;
pub mod mcp_servers;

/// Compose every M5.x sub-router available at the current ship state.
/// `health` is state-less (M5.0 contract) so it merges in without an
/// `AppState`; the M5.1 / M5.2 / M5.3 routers are stateful and need
/// the same `AppState` so the call site builds them via
/// `.with_state(...)` in `lib::router`.
pub fn stateful_router() -> Router<AppState> {
    Router::new()
        .merge(dashboard::router())
        .merge(project::router())
        .merge(session::router())
        .merge(assets::router())
        .merge(pane_snapshot::router())
        .merge(actions::router())
        .merge(internal_hook::router())
        // v0.8.7 W5 (Item E) — the ENTIRE `/api/v1` resource surface
        // (capabilities · projects GET/POST/DELETE · roles GET/PUT ·
        // sessions GET/POST + {sid}/{turn,events,stop} · workflow panels ·
        // teams + SSE) is now aggregated by `openapi::api_v1_router()` into
        // one `OpenApiRouter` so the spec is generated from the same route
        // registrations (single source, anti-drift). It also mounts the
        // spec at `/api/v1/openapi.json` and the Scalar UI at `/api/docs`,
        // both inside this auth-gated stateful router.
        .merge(openapi::api_v1_router())
        .merge(chat_ws::router())
        .merge(pty_ws::router())
        .merge(terminals::router())
    // NOTE: `mcp::router()` (`POST /mcp`) is deliberately NOT merged here — it
    // mounts OUTSIDE auth_layer in `lib::router_with_state` because it
    // authenticates itself (`ccteam-sid:<sid>:<secret>` or
    // `ccteam-enroll:<id>:<secret>`, neither of which auth_layer understands).
}

/// Stateless routers (currently just `/health`). M5.3 keeps `/health`
/// outside the auth gate so ops monitoring works without baking in
/// the secret token.
pub fn stateless_router(identity: std::sync::Arc<health::HealthIdentity>) -> Router {
    Router::new().merge(health::router(identity))
}
