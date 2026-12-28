//! Universal worker & builder-harness adapter layer for Anvil Agents.
//!
//! Keeps coding harnesses (`pi`, `codex`, `claude`, `agy`, `opencode`) cognitively light (zero custom
//! Anvil bookkeeping tools forced inside the coding agent) by observing their native event
//! streams / session files and exposing uniform `prompt` / `follow_up` / `steer` / `abort`
//! controls addressed by `(WorkerId, HarnessKind)`.

pub mod agy_local;
pub mod agy_sessions;
pub mod browseros;
pub mod claude_local;
pub mod claude_sessions;
pub mod codex_local;
pub mod codex_sessions;
pub mod error;
pub mod fs_inspect;
pub mod master_local;
pub mod pi_local;
pub mod pi_sessions;
pub mod ports;
pub mod registry;
pub mod runtime;
pub mod skills;
pub mod types;
pub mod workspace;
pub mod workspace_sync;

pub use agy_local::{
    AgyLocalAdapter, AgyStreamParserState, DEFAULT_AGY_MODEL, extract_agy_result_usage,
    normalize_agy_model, normalize_agy_model_and_effort, normalize_agy_tool_name,
    parse_agy_stream_events, summarize_agy_raw_event,
};
pub use agy_sessions::{
    default_agy_summaries_db, discover_agy_external_sessions, parse_agy_timestamp,
    workspace_uris_match,
};
pub use browseros::{
    BROWSEROS_RESEARCH_ALLOWED_TOOLS, BROWSEROS_RESEARCH_DISALLOWED_TOOLS,
    LocalBrowserOsEndpoint, detect_local_browseros_neo,
};
pub use claude_local::{
    ClaudeLocalAdapter, ClaudeStreamOutcome, DEFAULT_CLAUDE_MODEL, extract_claude_result_usage,
    normalize_claude_model, normalize_claude_model_and_effort, normalize_claude_tool_name,
    parse_claude_ask_user_question, parse_claude_stream_events, parse_claude_stream_last_result,
    parse_claude_stream_outcome, summarize_claude_raw_event,
};
pub use claude_sessions::{
    default_claude_projects_root, discover_claude_external_sessions,
    encode_claude_project_dir_name, summarize_claude_session_file,
};
pub use codex_local::{
    CodexLocalAdapter, DEFAULT_CODEX_MODEL, extract_codex_token_usage,
    is_codex_compaction_notification, normalize_codex_model, normalize_codex_model_and_effort,
    parse_codex_exec_last_agent_message, parse_codex_notification,
    parse_codex_user_input_request, summarize_codex_raw_event,
};
pub use codex_sessions::{
    default_codex_sessions_root, discover_codex_external_sessions, summarize_codex_session_file,
};
pub use error::{Result, WorkerError};
pub use fs_inspect::{
    MAX_DIFF_PREVIEW_BYTES, MAX_FULL_DIFF_BYTES, MAX_SCAN_ENTRIES, WorkspaceFingerprint,
    canonicalize_lossy, expand_tilde, inspect_local_fs_diff, inspect_local_fs_tree, is_ignored_dir,
    list_local_git_worktrees, read_git_status_map, read_local_file_visual_diff,
    resolve_jailed_path, resolve_jailed_path_or_root, resolve_local_project_worktree_path,
    run_git_string, scan_local_workspace_tree, truncate_utf8,
};
pub use master_local::{
    DriverBridgeEnvelope, DriverBridgeRequest, DriverBridgeResponse, MASTER_ACTIVE_PLAYBOOKS_PREFIX,
    MASTER_ACTIVE_PLAYBOOKS_SUFFIX, MASTER_ONLY_CONTRACT_END, MASTER_ONLY_CONTRACT_START,
    MasterHarnessAdapter, PendingSubordinateQuestion, extract_active_playbooks_from_contract,
    send_driver_bridge_request, split_master_and_subordinate_contract, stage_anvil_drive_shim,
};
pub use pi_local::{
    DEFAULT_PI_MODEL, PiLocalAdapter, extract_pi_message_usage, normalize_pi_model,
    parse_pi_extension_ui_request, parse_pi_rpc_event, split_provider_model,
    summarize_pi_raw_event,
};
pub use pi_sessions::{
    default_pi_sessions_root, discover_pi_external_sessions, encode_pi_session_dir_name,
    summarize_pi_session_file,
};
pub use ports::WorkerHarnessAdapter;
pub use registry::{
    AdmittedWorkloadCategory, AdmittedWorkloadGuard, DeferredFollowUpRecoveryRecord,
    ProjectShutdownReport, REMOTE_SCRATCH_PREFIX, WorkerDrainGuard, WorkerHostEntry,
    WorkerRegistry, WorkerTerminationOutcome, WorkloadAdmissionHandle, WorkloadAdmissionKind,
    persist_deferred_follow_up_recovery, read_deferred_follow_up_recovery,
};
pub use runtime::{HarnessCapabilities, ManagedRuntimeState, parse_provider_backoff_stderr_line};
pub use skills::{
    AvailableSkillInfo, BuilderLaunchScope, MAX_SKILL_VIEW_CHARS, ResolvedSkill, SkillContent,
    SkillLookupError, StagedEphemeralHome, apply_launch_scope_extra_env,
    describe_harness_isolation, discover_available_skills, read_available_skill_content,
    read_project_root_instructions, render_composed_skills_markdown, resolve_skill_sources,
    stage_codex_ephemeral_isolated_home, stage_codex_ephemeral_isolated_home_with_options,
    stage_codex_ephemeral_run_home, stage_codex_isolated_home, stage_pi_ephemeral_run_agent_dir,
    stage_pi_isolated_agent_dir, stage_pi_isolated_agent_dir_with_mcp, validate_skill_name,
};
pub use types::{
    BuilderQuestionAnswer, BuilderQuestionItem, BuilderQuestionOption, BuilderUserInputResolution,
    CanonicalThreadEvent, DispatchMode, EphemeralHarnessRunOutput, EphemeralHarnessRunSpec,
    ExternalSessionSummary, RawHarnessEmit, RemovedWorktreeResult, ThreadSnapshot,
    WorkspaceCheckResult, WorkspaceEvidence, WorktreeInfo,
};
pub use workspace::{
    UNBORN_BASELINE_MARKER, WorkspaceCheckpointSnapshot, capture_local_workspace_checkpoint,
    compute_workspace_fingerprint, compute_workspace_fingerprint_detailed, create_local_git_worktree,
    init_local_git_workspace, inspect_committed_changes_since, inspect_local_workspace_diff,
    inspect_local_workspace_diff_with_baseline, inspect_local_worktrees,
    parse_git_status_changed_files, remove_local_git_worktree, resolve_cli_binary,
    sanitize_worktree_slug, summarize_touched_areas, validate_git_branch_name,
    verify_local_checkpoint_ref, verify_local_workspace,
};
pub use workspace_sync::{
    AppliedPathArchive, AppliedRepoBundle, ApplyRepoBundleOptions, DEFAULT_MAX_PATH_ARCHIVE_BYTES,
    ExportedPathArchive, ExportedRepoBundle, LocalRepoSyncState, PathSyncReport,
    WorkspaceReplicationOptions, WorkspaceReplicationPort, WorkspaceReplicationReport,
    apply_local_path_archive, apply_local_repo_bundle, apply_local_repo_bundle_with_options,
    decode_bundle_base64, export_local_path_archive, export_local_repo_bundle,
    inspect_local_repo_state, sanitize_sync_ref_segment,
};
