//! Headless canonical runtime for `anvil-agentd`.
//!
//! Owns the full Anvil Agents execution engine (`MessageIngress`, `BurstPipeline`,
//! `ProjectRegistry`, `OutboundChatBus`, `WorkerRegistry`, durable `(term, seq)` event log,
//! device pairing/auth, notification hooks, pluggable `MeshNetworkAdapter`, and symmetric
//! peer `LeadershipController`) with zero HTTP/UI/simulation coupling.

pub mod agent_router;
pub mod artifact_producer;
pub mod artifacts;
pub mod attached_tools;
pub mod autonomy;
pub mod browser;
pub mod capabilities;
pub mod chat_aside;
pub mod diagnostics;
pub mod efficiency_architect;
pub mod error;
pub mod event_log;
pub mod goal_director;
pub mod harness_auth;
pub mod human_trier;
pub mod identity;
pub mod inbox_ingress;
pub mod inbox_steward;
pub mod leadership;
pub mod mesh;
pub mod notifications;
pub mod ops_code;
pub mod profiles;
pub mod prompt_overrides;
pub mod push;
pub mod quota_strategist;
pub mod readiness;
pub mod runtime;
pub(crate) mod sql_backend;
pub mod system_ops;
pub mod telemetry;
pub mod voice;
pub mod worktree_hygiene;

pub use agent_router::{
    MAX_INTER_AGENT_HOPS, build_agent_directory, create_custom_entity, list_inter_agent_messages,
    record_inter_agent_message, resolve_entity_alias, route_inter_agent_message,
};
pub use artifact_producer::{
    dispatch_artifact_feedback, render_artifact_user_feedback_markdown,
    render_backing_debrief_markdown, render_client_delivery_markdown, run_artifact_producer_once,
    validate_producer_command,
};
pub use artifacts::{
    NewArtifactInput, ProjectArtifactStore, probe_media_duration_ms, stitch_screenshots_to_mp4,
};
pub use attached_tools::{
    DEFAULT_MANAGE_PRODUCT_SPEC_USAGE_CONTEXT, DEFAULT_SELF_UPDATE_USAGE_CONTEXT,
    DEFAULT_VOICE_CALL_USAGE_CONTEXT, EntityAttachedToolManager, HANDLER_MANAGE_PRODUCT_SPEC,
    HANDLER_SELF_UPDATE_FROM_SOURCE, HANDLER_VOICE_CALL, PRODUCT_SPEC_AMENDMENT_QUESTION_ID,
    PRODUCT_SPEC_APPROVE_OPTION_LABEL, PRODUCT_SPEC_EDIT_APPROVE_OPTION_LABEL,
    PRODUCT_SPEC_REJECT_OPTION_LABEL, PendingProductSpecAmendment, PendingSelfUpdateReceipt,
    ResolvedProductSpecChangeOutcome, RuntimeProjectAttachedToolsPort,
    SelfUpdateInterruptedCheckpoint, SelfUpdateOutcomeRecord, builtin_attachable_tools_catalog,
    default_attached_tools_for_entity, derive_product_spec_topic_key,
    extract_do_not_interrupt_reason, find_builtin_attachable_tool, git_sha_matches,
    list_open_product_spec_change_cards, manage_product_spec_parameters_schema,
    maybe_apply_approved_spec_amendment, resolve_product_spec_change,
    self_update_parameters_schema, stage_product_spec_changes, validate_attached_tool_name,
    verify_pending_self_update_on_boot, voice_call_parameters_schema,
};
pub use autonomy::{AutonomyEngine, SlidingWindowBudget};
pub use browser::{
    BrowserOsSessionHook, BrowserRuntimeManager, ParsedInstallSummary,
    build_browser_stack_install_script, connect_local_browseros_neo, parse_install_summary_json,
    sanitize_profile_slug, validate_loopback_oauth_callback,
};
pub use harness_auth::{
    HarnessLoginCommandSpec, HarnessLoginManager, build_harness_login_command,
    extract_callback_port_from_url_or_text, extract_device_code_from_text,
    extract_oauth_url_from_text,
};
pub use capabilities::{
    LocalBrowserOsEndpoint, apply_capability_updates, detect_local_browser_binary,
    detect_local_browseros_neo, detect_local_cua_driver_binary, detect_local_xvfb_binary,
    detect_physical_host_fingerprint, normalize_capability_tag, probe_local_platform,
    probe_local_toolchains,
};
pub use chat_aside::{
    HarnessChatAsideAgent, clear_chat_aside_thread, list_chat_aside_threads, send_chat_aside_turn,
};
pub use diagnostics::{
    DEFAULT_LIMBO_LEASE_GRACE_SECS, DEFAULT_LIMBO_WATCHDOG_INTERVAL_SECS,
    DEFAULT_PM_HOURLY_SETTLEMENT_INTERVAL_SECS, LimboReconciliationReport, LiveBuilderSummary,
    ProjectLiveDiagnostics, collect_cluster_limbo_audit, collect_live_busy_builders,
    collect_project_live_diagnostics, query_runtime_database_view, reconcile_limbo_projects_once,
    run_hourly_pm_settlement_sweep,
};
pub use efficiency_architect::{
    EfficiencyArchitectOutput, EfficiencyArchitectRequest, HarnessEfficiencyArchitectAgent,
    maybe_notify_efficiency_architect_on_error,
};
pub use error::{Result, RuntimeError};
pub use event_log::{DaemonStore, infer_provider_from_harness_or_model};
pub use goal_director::HarnessGoalDirectorAgent;
pub use quota_strategist::HarnessQuotaStrategistAgent;
pub use human_trier::{
    HarnessHumanTrierAgent, is_allowed_user_doc_path, render_feedback_packet_markdown,
    validate_trier_user_command,
};
pub use identity::{load_or_create_node_identity, resolve_workspace_worker_id};
pub use inbox_ingress::{
    QuestionAdmissionResult, admit_question_prompt, compute_inbox_state_fingerprint,
    compute_question_fingerprint, derive_question_topic_key, format_project_question_memory,
    format_prompt_answer_summary, normalize_topic_key, normalize_topic_slug,
};
pub use inbox_steward::{
    InboxStewardCoordinator, InboxStewardPassOutput, InboxStewardTrigger, apply_inbox_curations,
    is_protected_critical_entry, run_inbox_steward_pass, spawn_inbox_steward_loop,
};
pub use leadership::{LeadershipController, TakeoverReconciliationGuard};
pub use mesh::{
    AutoMeshAdapter, MeshNetworkAdapter, NetBirdMeshAdapter, StaticMeshAdapter,
    TailscaleMeshAdapter, build_mesh_adapter, parse_netbird_status_json,
    parse_tailscale_status_json,
};
pub use notifications::dispatch_notification_hooks;
pub use ops_code::{
    MAX_OPS_AUDIT_CODE_BYTES, OpsAuthDenied, OpsCodeAuthorizer, OpsCodePolicy, OpsCodeRunner,
    capture_ops_code_for_audit, enforce_sandbox_path, is_sensitive_env_key, preview_code_snippet,
    probe_available_interpreters, resolve_interpreter,
};
pub use profiles::{
    ProfileCatalogStore, StoredRuntimeSnapshot, build_empty_snapshot,
    build_seeded_fixtures_snapshot, summarize_snapshot,
};
pub use prompt_overrides::{PromptOverrideManager, default_privileges_for_builtin_entity};
pub use push::{
    InboxPushCoordinator, build_inbox_apns_payload, effective_entry_fingerprint,
    parse_apns_p8_pem, sign_apns_jwt, spawn_inbox_push_loop,
};
pub use readiness::{
    LockedCrate, VerifiedCacheSyncSummary, WorkspaceReadinessReport, check_cargo_index_yanked,
    inspect_workspace_readiness, parse_cargo_lock_packages, prepare_verified_cargo_crate_cache,
    remediation_for_missing_tool, sha256_hex,
};
pub use runtime::{
    AnvilRuntime, AnvilRuntimeConfig, AnvilRuntimeOverrides, PersistedPeerEndpoint,
    request_requires_leader, required_scope_for_request,
};
pub use system_ops::{
    HarnessSystemOpsAgent, MeshDiscoveryProbe, PeerConnectResult, PeerOpsPort, PeerProbeReport,
    RuntimeClusterContextProvider,
};
pub use voice::{
    execute_attached_voice_call_tool, verify_elevenlabs_webhook_signature,
    voice_session_tool_schemas,
};
pub use worktree_hygiene::{
    DEFAULT_WORKTREE_HYGIENE_COOLDOWN_SECS, DEFAULT_WORKTREE_HYGIENE_INTERVAL_SECS,
    ProjectWorktreeHygieneReport, StaleWorktreeCandidate, WorktreeHygieneCooldownTracker,
    format_worktree_hygiene_signal_markdown, project_has_worktree_hygiene_law,
    sweep_project_worktrees, triage_fingerprint,
};
