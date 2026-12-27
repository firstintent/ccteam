//! ccteam-harness — the vendor adapter layer.
//!
//! Every agent harness runs as a long-lived stdio child (stream-json / ACP /
//! app-server / rpc) behind the [`HarnessAdapter`] trait; the gateway drives
//! sessions through it and consumes the normalized [`CanonicalEvent`] stream.

pub mod adapter;
pub mod execution;
pub mod model_catalog;
pub mod usage_catalog;
pub mod vendor_compat;

pub use adapter::{
    bounded_tail, ccteam_root_from_env, codex_item_output, format_tokens, parse_cc_state_json,
    pluck, pluck_f64, pluck_pct, pluck_str, tool_result_text, AccountUsage, AgentSpecBrief,
    AgentVendor, ApprovalIR, ApprovalKind, ApprovalRisk, ApprovalScope, CanonicalEvent,
    ChoiceOption, ChoicePrompt, ChoiceSelection, ContextAttachmentUsage, ContextBreakdown,
    ContextCategory, ContextCategoryKind, ContextItem, ContextMessages, ContextRequestUsage,
    ContextSource, ContextToolUsage, ContextUsage, DetachOutcome, DetachedActivity, Directive,
    DirectiveOutcome, EventAttachment, ExecutionMode, FinishedTask, GoalStatus, HarnessAdapter,
    HarnessError, HarnessSnapshot, HostExecutionScope, McpServerState, ModelWindow,
    NarrationAccumulator, NativeTasks, PartialNarration, PermissionMode, RecoveredTurn,
    RunningTask, SessionEnvironment, SessionProtocol, SessionTitleTarget, SpawnCtx, SubagentState,
    TaskDetail, TaskOutcome, ThreadErrorEvent, ThreadEvent, ThreadHandle, ThreadItem,
    ThreadItemDetails, ThreadStatus, TitleSync, ToolSurfaceRebuild, TurnContinuation,
    TurnDisposition, TurnId, TurnInput, TurnOpening, TurnRouting, TurnSubmission,
    UnifiedTokenUsage, UnobservedTurnCtx, WorkflowAgent, WorkflowPhase, WorkflowProgress,
    AGY_BIN_ENV, CCTEAM_HOME_ENV, CLAUDE_BIN_ENV, CLAUDE_JOBS_DIR_ENV, CODEX_BIN_ENV,
    DEFAULT_CLAUDE_SID, GROK_BIN_ENV, IN_FLIGHT_NARRATION_MAX_CHARS, KIMI_BIN_ENV,
    OPENCODE_BIN_ENV,
};
pub use execution::agy_acp::{AgyAcpAdapter, AGY_ACP_ADAPTER_NAME};
pub use execution::claude_stream_json::{persisted_session_model, ClaudeStreamJsonAdapter};
pub use execution::delegation::{
    delete_delegation_requests, mint_request_id, persist_delegation_requests,
    read_delegation_requests, scan_delegation_requests, DelegationRequest, DelegationRequests,
    DelegationStoreGuard, DelegationWriteGuard, DeliveringBoundary, NotifyMode, RequestProgress,
    RequestState,
};
pub use execution::dsh_acp::{
    build_web_spawn_spec, dsh_config_source, find_cached_dsh_bin, identity_socket_path,
    resolve_dsh_default_bin, socket_path_for_identity, tenant_home_segment, DshAcpAdapter,
    DshConfigSource, DshWebSpawnOptions, DSH_ACP_ADAPTER_NAME, DSH_BIN_ENV, DSH_NATIVE_WEB_PROFILE,
    DSH_SOCKET_ENV, DSH_WEB_PROFILE,
};
pub use execution::dsh_runtime::{
    is_ccteam_managed_dsh_orphan, sweep_legacy_dsh_orphans, DshEndpoint, DshEnrollmentResolver,
    DshRestTokenResolver, DshRuntimeConfig, DshRuntimeIdentity, DshRuntimeManager, DshRuntimeState,
    DshRuntimeStatus,
};
pub use execution::fs_atomic::atomic_write_durable;
pub use execution::grok_acp::{GrokAcpAdapter, GROK_ACP_ADAPTER_NAME};
pub use execution::host_channel::{
    ExecBridge, HostChannelHub, HostChannelRegistration, HubCtrlMsg, ProjectInitResult,
    EXEC_DIALBACK_TIMEOUT, HOST_CHANNEL_SUBPROTOCOL, IDLE_TIMEOUT, KEEPALIVE_PERIOD,
    PROJECT_INIT_TIMEOUT, REPORT_PERIOD,
};
pub use execution::kimi_acp::{KimiAcpAdapter, KIMI_ACP_ADAPTER_NAME};
pub use execution::opencode_acp::{OpencodeAcpAdapter, OPENCODE_ACP_ADAPTER_NAME};
pub use execution::pi_rpc::{
    bridge_source as pi_bridge_source, PiApprovalDecision, PiDialogKind, PiDialogRequest,
    PiDialogResponse, PiInteractionResolver, PiRoleDocument, PiRoleReader, PiRpcAdapter,
    KNOWN_MCP_TOOL_NAMES as PI_KNOWN_MCP_TOOL_NAMES, PI_BIN_ENV, PI_RPC_ADAPTER_NAME,
};
pub use execution::remote_exec::{
    connect as remote_exec_connect, ExecExit, ExecFile, ExecSpec, ExecStarted, RemoteExecTarget,
    CONNECT_TIMEOUT, EXEC_SUBPROTOCOL, EXEC_WIRE_VERSION,
};
pub use execution::satellite_exec::{run_exec_session, SatelliteExecCtx};
pub use execution::session_meta::{
    apply_title, discover_external_claude_sessions, list_session_metas,
    list_session_metas_reporting, read_session_meta, touch_last_active, truncate_title,
    write_session_meta, ExternalClaudeSession, SessionMeta, SessionOrigin, TitleSource,
};
pub use execution::turn_status::{
    render_status_line, render_status_metrics, truncate_status_title, StatusIdentity, TurnStatus,
};
pub use vendor_compat::warn_unknown_vendor_token;
