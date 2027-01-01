//! Shared CLI runtime infrastructure for Anvil Agents (`anvil-categorizer`, `anvil-workers`,
//! `anvil-project-manager`, and `anvil-runtime`).
//!
//! Centralizes four historically duplicated mechanisms:
//! 1. [`binary`] — Single canonical CLI binary resolver (env override → user-local bins including
//!    `~/.nvm/versions/node/*/bin` newest-first → `PATH` → system dirs).
//! 2. [`secrets`] — Single canonical `.env` / secrets file loader (`~/.config/anvil-agents/secrets.env`).
//! 3. [`codex_oauth`] — Single canonical `~/.codex/auth.json` (+ `~/.pi/agent/auth.json` fallback)
//!    token & credential reader.
//! 4. [`exhaustion`] — Single persisted provider quota/429 exhaustion latch shared across BOTH
//!    control-plane providers and local builder harnesses.
//! 5. [`process_group`] — Unix `process_group(0)` + `killpg(SIGKILL)` guard preventing orphan child trees.

pub mod binary;
pub mod codex_oauth;
pub mod exhaustion;
pub mod process_group;
pub mod secrets;

pub use binary::{resolve_cli_binary, resolve_cli_binary_or_name};
pub use codex_oauth::{
    LocalCodexCredentials, has_codex_local_credentials, load_codex_bearer_token,
    load_codex_credentials_from_path, resolve_codex_auth_path,
};
pub use exhaustion::{
    ExhaustionSeverity, ProviderExhaustionRecord, classify_provider_auth_error,
    classify_quota_exhaustion_error, clear_provider_auth_error_only,
    clear_provider_auth_error_only_at, clear_provider_quota_exhausted,
    clear_provider_quota_exhausted_at, credential_stamp_for_harness_model,
    credential_stamp_for_path, credential_stamp_for_pool, credential_watch_path_for_pool,
    default_provider_exhaustion_path, get_provider_quota_exhausted,
    get_provider_quota_exhausted_at, list_exhausted_provider_pools,
    list_exhausted_provider_pools_at, record_builder_quota_signal,
    record_builder_quota_signal_with_spawn_stamp, record_provider_quota_exhausted,
    record_provider_quota_exhausted_at, record_provider_quota_exhausted_with_spawn_stamp,
    record_provider_quota_exhausted_with_spawn_stamp_at,
};
pub use process_group::{
    ProcessGroupKillGuard, configure_process_group, is_process_group_alive,
    kill_and_confirm_process_group, kill_process_group,
};
pub use secrets::{
    default_secrets_env_path, parse_env_file_value, read_secret_or_env,
    read_secret_or_env_with_path,
};
