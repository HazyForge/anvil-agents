//! Universal worker & builder-harness adapter layer for Anvil Agents.
//!
//! Keeps coding harnesses (`pi`, `codex`, `claude`, `opencode`) cognitively light (zero custom
//! Anvil bookkeeping tools forced inside the coding agent) by observing their native event
//! streams / session files and exposing uniform `prompt` / `follow_up` / `steer` / `abort`
//! controls addressed by `(WorkerId, HarnessKind)`.

pub mod claude_local;
pub mod claude_sessions;
pub mod codex_local;
pub mod codex_sessions;
pub mod error;
pub mod pi_local;
pub mod pi_sessions;
pub mod ports;
pub mod registry;
pub mod runtime;
pub mod types;
pub mod workspace;

pub use claude_local::{
    ClaudeLocalAdapter, DEFAULT_CLAUDE_MODEL, normalize_claude_model, normalize_claude_tool_name,
    parse_claude_stream_events, parse_claude_stream_last_result, summarize_claude_raw_event,
};
pub use claude_sessions::{
    default_claude_projects_root, discover_claude_external_sessions,
    encode_claude_project_dir_name, summarize_claude_session_file,
};
pub use codex_local::{
    CodexLocalAdapter, DEFAULT_CODEX_MODEL, normalize_codex_model,
    parse_codex_exec_last_agent_message, parse_codex_notification, summarize_codex_raw_event,
};
pub use codex_sessions::{
    default_codex_sessions_root, discover_codex_external_sessions, summarize_codex_session_file,
};
pub use error::{Result, WorkerError};
pub use pi_local::{PiLocalAdapter, parse_pi_rpc_event, split_provider_model, summarize_pi_raw_event};
pub use pi_sessions::{
    default_pi_sessions_root, discover_pi_external_sessions, encode_pi_session_dir_name,
    summarize_pi_session_file,
};
pub use ports::WorkerHarnessAdapter;
pub use registry::WorkerRegistry;
pub use runtime::{HarnessCapabilities, ManagedRuntimeState};
pub use types::{
    CanonicalThreadEvent, DispatchMode, ExternalSessionSummary, RawHarnessEmit,
    RemovedWorktreeResult, ThreadSnapshot, WorkspaceCheckResult, WorkspaceEvidence, WorktreeInfo,
};
pub use workspace::{
    create_local_git_worktree, init_local_git_workspace, inspect_local_workspace_diff,
    inspect_local_worktrees, parse_git_status_changed_files, remove_local_git_worktree,
    resolve_cli_binary, sanitize_worktree_slug, summarize_touched_areas, validate_git_branch_name,
    verify_local_workspace,
};
