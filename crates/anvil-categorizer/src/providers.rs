//! Multi-provider [`harness::prelude::Model`] adapters for Anvil Agents control-plane LLM buildings.
//!
//! Enables EVERY control-plane building (`categorizer`, `outbound_composer`, `lane_q`,
//! `lane_unsure`, `system_ops`, `goal_director`, `quota_strategist`, `human_trier`,
//! `inbox_steward`, `project_manager`, `project_manager:<id>`) to run on ANY healthy provider:
//!
//! - `codex/<model>[:effort]` / `openai/<model>[:effort]` / bare `gpt-*` -> [`CachingOpenAiResponsesModel`]
//!   (supports sticky `prompt_cache_key`, explicit reasoning effort, and captures real
//!   `usage.input_tokens_details.cached_tokens`)
//! - `pi/<provider>/<model>[:thinking]` / `google-ai-ultra/<model>[:thinking]` -> [`PiCliModel`]
//!   (official `pi --no-tools --mode json -p`, ~520-token overhead, Google AI Ultra External pool)
//! - `agy/<model>` -> [`AgyCliModel`]
//!   (official `agy --output-format json --disable-slash-commands`, powering both Antigravity
//!   Gemini weekly and Antigravity 3P Claude Opus/Sonnet 5.5 weekly pools)
//! - `claude-cli/<model>` -> [`ClaudeCliModel`]
//!   (official `claude -p --output-format json --tools "" --strict-mcp-config --system-prompt`)
//! - `gemini/<model>` -> [`GeminiHttpModel`] (`GEMINI_API_KEY` / `GOOGLE_API_KEY`)
//! - `anthropic/<model>` -> [`AnthropicHttpModel`] (`ANTHROPIC_API_KEY`, ephemeral prompt caching)
//! - `local/<model>` / `ollama/<model>` -> local Ollama OpenAI-compatible Chat Completions

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anvil_cli_runtime::{
    ProcessGroupKillGuard, configure_process_group, is_process_group_alive,
    kill_and_confirm_process_group, read_secret_or_env,
};
pub use anvil_cli_runtime::{
    ExhaustionSeverity, ProviderExhaustionRecord, classify_provider_auth_error,
    classify_quota_exhaustion_error, clear_provider_quota_exhausted,
    clear_provider_quota_exhausted_at, credential_watch_path_for_pool,
    get_provider_quota_exhausted, get_provider_quota_exhausted_at, list_exhausted_provider_pools,
    list_exhausted_provider_pools_at, record_provider_quota_exhausted,
    record_provider_quota_exhausted_at, resolve_cli_binary,
};
pub use anvil_protocol::{
    qualify_response_model, quota_pool_for_harness_and_model as pool_for_harness_and_model,
    quota_pool_for_model_spec as pool_for_model_spec,
    split_model_and_effort_spec as split_model_reasoning_effort,
};
use async_trait::async_trait;
use base64::Engine;
use harness::openai::{META_IMAGE_DATA_URL, META_JSON_SCHEMA, META_RESPONSE_MODEL};
use harness::prelude::{
    HarnessError, Hook, HookAction, Message, Model, ModelRequest, ModelResponse, Result as HarnessResult,
    Role, RunContext, StopReason, ToolCall, ToolSpec, Usage,
};
use reqwest::{Client, StatusCode, redirect};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::Mutex;

/// `Message.metadata` key storing exact `cached_input_tokens` reported by the provider.
pub const META_CACHED_INPUT_TOKENS: &str = "cached_input_tokens";

/// `ModelRequest.metadata` key specifying a sticky prompt cache key (e.g. `anvil:building:quota_strategist`).
pub const META_PROMPT_CACHE_KEY: &str = "prompt_cache_key";

/// Default OpenAI developer Responses endpoint (API key auth).
const DEFAULT_OPENAI_RESPONSES_URL: &str = "https://api.openai.com/v1/responses";
/// Default ChatGPT / Codex OAuth Responses endpoint.
const DEFAULT_CODEX_OAUTH_RESPONSES_URL: &str = "https://chatgpt.com/backend-api/codex/responses";
/// Default Google Gemini Developer API base URL.
const DEFAULT_GEMINI_API_BASE: &str = "https://generativelanguage.googleapis.com/v1beta";
/// Default Anthropic Messages API URL.
const DEFAULT_ANTHROPIC_MESSAGES_URL: &str = "https://api.anthropic.com/v1/messages";

const DEFAULT_HTTP_TIMEOUT: Duration = Duration::from_secs(150);
const DEFAULT_CLI_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_HTTP_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

// ============================================================================
// 0. Harness Failover Normalization (backed by `anvil_cli_runtime::exhaustion`)
// ============================================================================

/// Normalize a provider error message for `harness_core::fallback::FallbackModel` so BOTH
/// quota/429 errors AND OAuth/login/auth errors reliably trigger same-turn failover.
pub fn normalize_provider_failover_error(
    severity: ExhaustionSeverity,
    context: &str,
    detail: &str,
) -> HarnessError {
    match severity {
        ExhaustionSeverity::AuthError => {
            HarnessError::Model(format!("HTTP 401 unauthorized ({context}): {detail}"))
        }
        ExhaustionSeverity::HardQuota
        | ExhaustionSeverity::BurstLimit
        | ExhaustionSeverity::TransientRateLimit => {
            HarnessError::Model(format!("HTTP 429 quota exceeded ({context}): {detail}"))
        }
    }
}

/// Normalize a provider error so `harness_core::fallback::FallbackModel` ALWAYS triggers failover
/// on HTTP 429 / quota / allowance errors AND OAuth/login/auth errors, and latch the affected pool
/// immediately for fleet evacuation.
pub fn format_and_record_provider_error(
    pool: &str,
    context: &str,
    detail: &str,
) -> HarnessError {
    if let Some(sev) = classify_quota_exhaustion_error(detail) {
        record_provider_quota_exhausted(pool, detail, sev);
        return normalize_provider_failover_error(sev, context, detail);
    }
    HarnessError::Model(format!("{context}: {detail}"))
}

fn check_provider_not_exhausted(
    pool: &str,
    respect_latch: bool,
    context: &str,
) -> HarnessResult<()> {
    if !respect_latch {
        return Ok(());
    }
    if let Some(rec) = get_provider_quota_exhausted(pool) {
        let left_secs = rec.remaining_cooldown_secs_at(anvil_cli_runtime::exhaustion::now_epoch_secs());
        if rec.severity == ExhaustionSeverity::AuthError {
            return Err(HarnessError::Model(format!(
                "HTTP 401 unauthorized (cached {pool} auth cooldown, {left_secs}s left; {context}): {}",
                rec.reason
            )));
        }
        return Err(HarnessError::Model(format!(
            "HTTP 429 quota exceeded (cached {pool} cooldown, {left_secs}s left; {context}): {}",
            rec.reason
        )));
    }
    Ok(())
}

/// Read `cached_input_tokens` attached to an assistant [`Message`], returning `0` if absent.
pub fn response_cached_input_tokens(message: &Message) -> u64 {
    message
        .metadata
        .get(META_CACHED_INPUT_TOKENS)
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

/// Lifecycle [`Hook`] that:
/// 1. Injects a deterministic sticky `prompt_cache_key` into every [`ModelRequest`] so OpenAI
///    Responses & compatible backends hit their server-side prompt prefix cache across turns/runs.
/// 2. Accumulates real `cached_input_tokens` across every turn of a multi-turn [`harness::Harness`] run.
#[derive(Clone)]
pub struct CachedTokensHook {
    prompt_cache_key: String,
    cached_input_tokens: Arc<AtomicU64>,
}

impl CachedTokensHook {
    pub fn new(prompt_cache_key: impl Into<String>) -> Self {
        Self {
            prompt_cache_key: prompt_cache_key.into(),
            cached_input_tokens: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn total_cached_input_tokens(&self) -> u64 {
        self.cached_input_tokens.load(Ordering::SeqCst)
    }

    pub fn counter(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.cached_input_tokens)
    }
}

#[async_trait]
impl Hook for CachedTokensHook {
    fn name(&self) -> &str {
        "anvil_cached_tokens_hook"
    }

    async fn before_model(
        &self,
        request: &mut ModelRequest,
        _ctx: &RunContext,
    ) -> HarnessResult<HookAction> {
        if !self.prompt_cache_key.trim().is_empty()
            && !request.metadata.contains_key(META_PROMPT_CACHE_KEY)
        {
            request.metadata.insert(
                META_PROMPT_CACHE_KEY.to_string(),
                Value::String(self.prompt_cache_key.clone()),
            );
        }
        Ok(HookAction::Continue)
    }

    async fn after_model(
        &self,
        response: &mut ModelResponse,
        _ctx: &RunContext,
    ) -> HarnessResult<HookAction> {
        let cached = response_cached_input_tokens(&response.message);
        if cached > 0 {
            self.cached_input_tokens.fetch_add(cached, Ordering::SeqCst);
        }
        Ok(HookAction::Continue)
    }
}

fn read_secret_setting(key: &str) -> Option<String> {
    read_secret_or_env(key)
}

/// Observable readiness summary for one control-plane provider backend on this node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvailableProviderInfo {
    pub provider_prefix: String,
    pub quota_pool: String,
    pub configured: bool,
    pub source: String,
    pub example_models: Vec<String>,
}

/// Probe all control-plane LLM & System One provider backends configured on this host (no network
/// calls; pure credential/binary presence check, never exposing secret values).
pub fn detect_available_building_providers() -> Vec<AvailableProviderInfo> {
    let home = std::env::var("HOME").ok().map(PathBuf::from);
    let codex_auth = read_secret_setting("CODEX_AUTH_FILE")
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".codex/auth.json")));
    let has_codex = codex_auth.as_deref().is_some_and(Path::is_file);
    let has_openai_key = read_secret_setting("OPENAI_API_KEY").is_some();
    let pi_bin = resolve_cli_binary("ANVIL_PI_BIN", "pi");
    let has_pi_auth = home
        .as_ref()
        .map(|h| h.join(".pi/agent/auth.json").is_file())
        .unwrap_or(false);
    let agy_bin = resolve_cli_binary("ANVIL_AGY_BIN", "agy");
    let claude_bin = resolve_cli_binary("ANVIL_CLAUDE_BIN", "claude");
    let has_claude_auth = home
        .as_ref()
        .map(|h| h.join(".claude/.credentials.json").is_file())
        .unwrap_or(false);
    let has_gemini_key = read_secret_setting("GEMINI_API_KEY")
        .or_else(|| read_secret_setting("GOOGLE_API_KEY"))
        .is_some();
    let has_anthropic_key = read_secret_setting("ANTHROPIC_API_KEY").is_some();
    let has_typesafe_key = read_secret_setting("TYPESAFE_API_KEY").is_some();
    let has_local = read_secret_setting("ANVIL_LOCAL_LLM_MODEL").is_some()
        || read_secret_setting("ANVIL_LOCAL_LLM_URL").is_some();

    vec![
        AvailableProviderInfo {
            provider_prefix: "pi/".to_string(),
            quota_pool: "google-ai-ultra-external".to_string(),
            configured: pi_bin.is_some() && has_pi_auth,
            source: pi_bin
                .map(|p| format!("{} + ~/.pi/agent/auth.json", p.display()))
                .unwrap_or_else(|| "pi CLI not found".to_string()),
            example_models: vec![
                "pi/google-ai-ultra/gemini-4-neon:xhigh".into(),
                "pi/google-ai-ultra/gemini-4-neon".into(),
                "pi/google-ai-ultra/gemini-4-hydrogen".into(),
                "pi/google-ai-ultra/gemini-3.5-flash-lite".into(),
            ],
        },
        AvailableProviderInfo {
            provider_prefix: "agy/".to_string(),
            quota_pool: "google-ai-ultra / antigravity-3p".to_string(),
            configured: agy_bin.is_some(),
            source: agy_bin
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "agy CLI not found".to_string()),
            example_models: vec![
                "agy/claude-opus-5-5-high".into(),
                "agy/claude-sonnet-5-5-high".into(),
                "agy/claude-sonnet-5-5-low".into(),
                "agy/gemini-4-neon-xhigh".into(),
                "agy/gemini-4-neon-high".into(),
                "agy/gemini-4-hydrogen-medium".into(),
            ],
        },
        AvailableProviderInfo {
            provider_prefix: "codex/".to_string(),
            quota_pool: "openai-codex".to_string(),
            configured: has_codex,
            source: codex_auth
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "~/.codex/auth.json missing".to_string()),
            example_models: vec![
                "codex/gpt-6.3-astra:xhigh".into(),
                "codex/gpt-6.3-astra".into(),
                "codex/gpt-6-luna".into(),
            ],
        },
        AvailableProviderInfo {
            provider_prefix: "openai/".to_string(),
            quota_pool: "openai-api".to_string(),
            configured: has_openai_key,
            source: if has_openai_key {
                "OPENAI_API_KEY".into()
            } else {
                "OPENAI_API_KEY not set".into()
            },
            example_models: vec!["openai/gpt-5.4".into(), "openai/gpt-5.4-mini".into()],
        },
        AvailableProviderInfo {
            provider_prefix: "claude-cli/".to_string(),
            quota_pool: "anthropic-claude".to_string(),
            configured: claude_bin.is_some() && has_claude_auth,
            source: claude_bin
                .map(|p| format!("{} + ~/.claude/.credentials.json", p.display()))
                .unwrap_or_else(|| "claude CLI not found".to_string()),
            example_models: vec!["claude-cli/opus".into(), "claude-cli/sonnet".into()],
        },
        AvailableProviderInfo {
            provider_prefix: "openai-decisions/".to_string(),
            quota_pool: "openai-api".to_string(),
            configured: has_openai_key,
            source: if has_openai_key {
                "OPENAI_API_KEY (/v1/decisions)".into()
            } else {
                "Set OPENAI_API_KEY in ~/.config/anvil-agents/secrets.env".into()
            },
            example_models: vec!["openai-decisions/gpt-6-luna".into()],
        },
        AvailableProviderInfo {
            provider_prefix: "decisions/".to_string(),
            quota_pool: "google-gemini-api".to_string(),
            configured: has_gemini_key,
            source: if has_gemini_key {
                "GEMINI_API_KEY (/v1beta/decisions)".into()
            } else {
                "Set GEMINI_API_KEY in ~/.config/anvil-agents/secrets.env".into()
            },
            example_models: vec![
                "decisions/gemini-decision-2".into(),
                "decisions/gemini-decision-1".into(),
            ],
        },
        AvailableProviderInfo {
            provider_prefix: "jev/".to_string(),
            quota_pool: "typesafe-jev".to_string(),
            configured: has_typesafe_key,
            source: if has_typesafe_key {
                "TYPESAFE_API_KEY (/v1/systemone)".into()
            } else {
                "Set TYPESAFE_API_KEY in ~/.config/anvil-agents/secrets.env".into()
            },
            example_models: vec!["jev/jev-latest".into()],
        },
        AvailableProviderInfo {
            provider_prefix: "gemini/".to_string(),
            quota_pool: "google-gemini-api".to_string(),
            configured: has_gemini_key,
            source: if has_gemini_key {
                "GEMINI_API_KEY".into()
            } else {
                "GEMINI_API_KEY not set".into()
            },
            example_models: vec![
                "gemini/gemini-2.5-pro".into(),
                "gemini/gemini-2.5-flash".into(),
            ],
        },
        AvailableProviderInfo {
            provider_prefix: "anthropic/".to_string(),
            quota_pool: "anthropic-api".to_string(),
            configured: has_anthropic_key,
            source: if has_anthropic_key {
                "ANTHROPIC_API_KEY".into()
            } else {
                "ANTHROPIC_API_KEY not set".into()
            },
            example_models: vec![
                "anthropic/claude-opus-4-6".into(),
                "anthropic/claude-sonnet-4-6".into(),
            ],
        },
        AvailableProviderInfo {
            provider_prefix: "local/".to_string(),
            quota_pool: "local-llm".to_string(),
            configured: has_local,
            source: if has_local {
                "ANVIL_LOCAL_LLM_URL / Ollama".into()
            } else {
                "Auto-discover http://127.0.0.1:11434".into()
            },
            example_models: vec!["local/qwen2.5-coder:7b".into()],
        },
    ]
}

// ============================================================================
// 1. Caching OpenAI / Codex Responses API Model (with sticky prompt_cache_key
//    + real cached_input_tokens capture + reasoning effort suffix!)
// ============================================================================

const DEFAULT_OPENAI_OAUTH_TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
const DEFAULT_OPENAI_OAUTH_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";

#[derive(Clone)]
struct LocalCodexTokens {
    access_token: String,
    refresh_token: Option<String>,
    account_id: Option<String>,
    id_token: Option<String>,
    nested_tokens_object: bool,
}

impl LocalCodexTokens {
    fn parse(raw: &Value) -> HarnessResult<Self> {
        let (obj, nested) = if let Some(t) = raw.get("tokens").and_then(Value::as_object) {
            (t, true)
        } else if let Some(m) = raw.as_object() {
            (m, false)
        } else {
            return Err(HarnessError::Config(
                "Codex OAuth auth file must be a JSON object".into(),
            ));
        };
        let pick = |k: &str| {
            obj.get(k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let access_token = pick("access_token").ok_or_else(|| {
            HarnessError::Config("Codex OAuth auth file missing access_token".into())
        })?;
        Ok(Self {
            access_token,
            refresh_token: pick("refresh_token"),
            account_id: pick("account_id"),
            id_token: pick("id_token"),
            nested_tokens_object: nested,
        })
    }

    fn is_expiring_soon(&self, skew_secs: u64) -> bool {
        let Some(payload_b64) = self.access_token.split('.').nth(1) else {
            return false;
        };
        let Ok(decoded) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload_b64)
        else {
            return false;
        };
        let Ok(val) = serde_json::from_slice::<Value>(&decoded) else {
            return false;
        };
        let Some(exp) = val.get("exp").and_then(Value::as_u64) else {
            return false;
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        now.saturating_add(skew_secs) >= exp
    }
}

#[derive(Clone)]
struct LocalCodexOAuth {
    path: PathBuf,
    cached: Arc<Mutex<LocalCodexTokens>>,
}

impl LocalCodexOAuth {
    fn from_file(path: impl Into<PathBuf>) -> HarnessResult<Self> {
        let path = path.into();
        let raw_text = std::fs::read_to_string(&path).map_err(|e| {
            HarnessError::Config(format!("failed reading Codex OAuth '{}': {e}", path.display()))
        })?;
        let raw_val: Value = serde_json::from_str(&raw_text).map_err(|e| {
            HarnessError::Config(format!("invalid JSON in '{}': {e}", path.display()))
        })?;
        let tokens = LocalCodexTokens::parse(&raw_val)?;
        Ok(Self {
            path,
            cached: Arc::new(Mutex::new(tokens)),
        })
    }

    async fn resolve_token(
        &self,
        client: &Client,
        force_refresh: bool,
    ) -> HarnessResult<(String, Option<String>)> {
        let mut guard = self.cached.lock().await;
        // Re-read from disk in case `codex` CLI refreshed tokens out-of-band.
        if let Ok(raw_text) = std::fs::read_to_string(&self.path)
            && let Ok(val) = serde_json::from_str::<Value>(&raw_text)
            && let Ok(disk_tok) = LocalCodexTokens::parse(&val)
            && disk_tok.access_token != guard.access_token
        {
            *guard = disk_tok;
        }
        if !force_refresh && !guard.is_expiring_soon(90) {
            return Ok((guard.access_token.clone(), guard.account_id.clone()));
        }
        let Some(refresh_token) = guard.refresh_token.clone() else {
            return Ok((guard.access_token.clone(), guard.account_id.clone()));
        };
        let resp = client
            .post(DEFAULT_OPENAI_OAUTH_TOKEN_URL)
            .json(&json!({
                "client_id": DEFAULT_OPENAI_OAUTH_CLIENT_ID,
                "grant_type": "refresh_token",
                "refresh_token": refresh_token,
                "scope": "openid profile email"
            }))
            .send()
            .await
            .map_err(|e| HarnessError::Model(format!("Codex OAuth refresh failed: {e}")))?;
        if !resp.status().is_success() {
            return Ok((guard.access_token.clone(), guard.account_id.clone()));
        }
        let refreshed: Value = resp
            .json()
            .await
            .map_err(|e| HarnessError::Model(format!("Codex OAuth refresh JSON invalid: {e}")))?;
        if let Some(new_access) = refreshed
            .get("access_token")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            guard.access_token = new_access.to_string();
            if let Some(nr) = refreshed
                .get("refresh_token")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                guard.refresh_token = Some(nr.to_string());
            }
            if let Some(nid) = refreshed
                .get("id_token")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                guard.id_token = Some(nid.to_string());
            }
            let _ = self.persist_tokens(&guard);
        }
        Ok((guard.access_token.clone(), guard.account_id.clone()))
    }

    fn persist_tokens(&self, tokens: &LocalCodexTokens) -> std::io::Result<()> {
        let mut root: Value = std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| json!({}));
        let target = if tokens.nested_tokens_object {
            if !root.get("tokens").is_some_and(Value::is_object) {
                root["tokens"] = json!({});
            }
            root.get_mut("tokens").and_then(Value::as_object_mut)
        } else {
            root.as_object_mut()
        };
        if let Some(obj) = target {
            obj.insert("access_token".into(), Value::String(tokens.access_token.clone()));
            if let Some(ref rt) = tokens.refresh_token {
                obj.insert("refresh_token".into(), Value::String(rt.clone()));
            }
            if let Some(ref aid) = tokens.account_id {
                obj.insert("account_id".into(), Value::String(aid.clone()));
            }
            if let Some(ref idt) = tokens.id_token {
                obj.insert("id_token".into(), Value::String(idt.clone()));
            }
        }
        let bytes = serde_json::to_vec_pretty(&root)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        anvil_protocol::atomic_write_secret_file(&self.path, &bytes)
    }
}

#[derive(Clone)]
enum CachingOpenAiAuth {
    ApiKey(String),
    OAuthFile(LocalCodexOAuth),
}

/// OpenAI / Codex Responses API [`Model`] adapter with:
/// - Sticky `prompt_cache_key` support (cuts repeated control-plane input token costs 70-90%)
/// - Reasoning effort suffix support (`gpt-6.3-astra:xhigh` -> `reasoning.effort = "xhigh"`)
/// - Accurate capture of `usage.input_tokens_details.cached_tokens` into `META_CACHED_INPUT_TOKENS`
#[derive(Clone)]
pub struct CachingOpenAiResponsesModel {
    client: Client,
    endpoint: String,
    auth: CachingOpenAiAuth,
    pool: &'static str,
    display_model: String,
    wire_model: String,
    reasoning_effort: Option<String>,
    default_cache_key: Option<String>,
    stream: bool,
    respect_exhaustion_latch: bool,
}

impl CachingOpenAiResponsesModel {
    pub fn from_oauth_file(
        auth_path: impl Into<PathBuf>,
        model: impl Into<String>,
        endpoint: Option<String>,
        default_cache_key: Option<String>,
    ) -> HarnessResult<Self> {
        let display_model = model.into().trim().to_string();
        let (wire_model, reasoning_effort) = split_model_reasoning_effort(&display_model);
        let oauth = LocalCodexOAuth::from_file(auth_path)?;
        let client = build_http_client()?;
        Ok(Self {
            client,
            endpoint: endpoint.unwrap_or_else(|| DEFAULT_CODEX_OAUTH_RESPONSES_URL.to_string()),
            auth: CachingOpenAiAuth::OAuthFile(oauth),
            pool: "openai-codex",
            display_model,
            wire_model,
            reasoning_effort,
            default_cache_key,
            stream: true,
            respect_exhaustion_latch: true,
        })
    }

    pub fn from_api_key(
        api_key: impl Into<String>,
        model: impl Into<String>,
        endpoint: Option<String>,
        default_cache_key: Option<String>,
    ) -> HarnessResult<Self> {
        let display_model = model.into().trim().to_string();
        let (wire_model, reasoning_effort) = split_model_reasoning_effort(&display_model);
        let client = build_http_client()?;
        Ok(Self {
            client,
            endpoint: endpoint.unwrap_or_else(|| DEFAULT_OPENAI_RESPONSES_URL.to_string()),
            auth: CachingOpenAiAuth::ApiKey(api_key.into()),
            pool: "openai-api",
            display_model,
            wire_model,
            reasoning_effort,
            default_cache_key,
            stream: false,
            respect_exhaustion_latch: true,
        })
    }

    /// Bypass cached exhaustion cooldown (used only by explicit live diagnostic probes).
    pub fn with_bypass_exhaustion_latch(mut self) -> Self {
        self.respect_exhaustion_latch = false;
        self
    }

    fn build_request_body(&self, request: &ModelRequest) -> (Value, String) {
        let mut input_items: Vec<Value> = Vec::new();
        for msg in &request.messages {
            match msg.role {
                Role::System => {
                    input_items.push(json!({"role": "developer", "content": msg.content}));
                }
                Role::User => {
                    let mut parts = vec![json!({"type": "input_text", "text": msg.content})];
                    if let Some(image_url) = msg
                        .metadata
                        .get(META_IMAGE_DATA_URL)
                        .and_then(Value::as_str)
                    {
                        parts.push(json!({"type": "input_image", "image_url": image_url}));
                    }
                    input_items.push(json!({"role": "user", "content": parts}));
                }
                Role::Assistant => {
                    if !msg.content.is_empty() {
                        input_items.push(json!({"role": "assistant", "content": msg.content}));
                    }
                    for call in &msg.tool_calls {
                        input_items.push(json!({
                            "type": "function_call",
                            "call_id": call.id,
                            "name": call.name,
                            "arguments": serde_json::to_string(&call.arguments).unwrap_or_else(|_| "{}".into()),
                        }));
                    }
                }
                Role::Tool => {
                    if let Some(call_id) = &msg.tool_call_id {
                        let output_val = if let Some(image_url) = msg
                            .metadata
                            .get(META_IMAGE_DATA_URL)
                            .and_then(Value::as_str)
                        {
                            let mut parts = Vec::new();
                            if !msg.content.is_empty() {
                                parts.push(json!({"type": "input_text", "text": msg.content}));
                            }
                            parts.push(json!({"type": "input_image", "image_url": image_url}));
                            Value::Array(parts)
                        } else {
                            Value::String(msg.content.clone())
                        };
                        input_items.push(json!({
                            "type": "function_call_output",
                            "call_id": call_id,
                            "output": output_val,
                        }));
                    }
                }
            }
        }

        let cache_key = request
            .metadata
            .get(META_PROMPT_CACHE_KEY)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| self.default_cache_key.clone())
            .unwrap_or_else(|| format!("anvil:ctrl:{}", self.wire_model));

        let mut body = json!({
            "model": self.wire_model,
            "store": false,
            "input": input_items,
        });
        if let Some(obj) = body.as_object_mut() {
            if self.stream {
                obj.insert("stream".into(), Value::Bool(true));
            }
            if let Some(sys) = &request.system_prompt {
                obj.insert("instructions".into(), Value::String(sys.clone()));
            } else if matches!(self.auth, CachingOpenAiAuth::OAuthFile(_)) {
                obj.insert("instructions".into(), Value::String(String::new()));
            }
            if let Some(effort) = &self.reasoning_effort {
                obj.insert("reasoning".into(), json!({ "effort": effort }));
            }
            obj.insert("prompt_cache_key".into(), Value::String(cache_key.clone()));

            if !request.tools.is_empty() {
                let tools: Vec<Value> = request
                    .tools
                    .iter()
                    .map(|t| {
                        json!({
                            "type": "function",
                            "name": t.name,
                            "description": t.description,
                            "parameters": t.parameters,
                        })
                    })
                    .collect();
                obj.insert("tools".into(), Value::Array(tools));
            }
            if let Some(schema_cfg) = request.metadata.get(META_JSON_SCHEMA)
                && let (Some(name), Some(schema)) = (
                    schema_cfg.get("name").and_then(Value::as_str),
                    schema_cfg.get("schema"),
                )
            {
                obj.insert(
                    "text".into(),
                    json!({
                        "format": {
                            "type": "json_schema",
                            "name": name,
                            "strict": true,
                            "schema": schema
                        }
                    }),
                );
            }
        }
        (body, cache_key)
    }

    async fn send_once(
        &self,
        body: &Value,
        session_affinity: &str,
        force_refresh: bool,
    ) -> HarnessResult<(StatusCode, String, Vec<u8>)> {
        let (bearer, account_id) = match &self.auth {
            CachingOpenAiAuth::ApiKey(key) => (key.clone(), None),
            CachingOpenAiAuth::OAuthFile(oauth) => {
                oauth.resolve_token(&self.client, force_refresh).await?
            }
        };

        let mut req = self.client.post(&self.endpoint).bearer_auth(&bearer).json(body);
        if let Some(aid) = account_id {
            req = req.header("ChatGPT-Account-ID", aid);
        }
        if !session_affinity.trim().is_empty() && matches!(self.auth, CachingOpenAiAuth::OAuthFile(_))
        {
            req = req
                .header("session-id", session_affinity)
                .header("x-client-request-id", session_affinity);
        }
        if self.stream {
            req = req.header("Accept", "text/event-stream");
        }
        let resp = req
            .send()
            .await
            .map_err(|e| HarnessError::Model(format!("OpenAI request failed: {e}")))?;
        let status = resp.status();
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| HarnessError::Model(format!("failed reading OpenAI response: {e}")))?;
        if bytes.len() > MAX_HTTP_RESPONSE_BYTES {
            return Err(HarnessError::Model(
                "OpenAI response exceeded size limit".into(),
            ));
        }
        Ok((status, content_type, bytes.to_vec()))
    }
}

#[async_trait]
impl Model for CachingOpenAiResponsesModel {
    fn name(&self) -> &str {
        &self.display_model
    }

    async fn complete(
        &self,
        request: ModelRequest,
        ctx: &RunContext,
    ) -> HarnessResult<ModelResponse> {
        check_provider_not_exhausted(
            self.pool,
            self.respect_exhaustion_latch,
            &format!("OpenAI ({})", self.display_model),
        )?;
        let (body, cache_key) = self.build_request_body(&request);
        let session_affinity = if !cache_key.trim().is_empty() {
            cache_key.as_str()
        } else {
            ctx.session_id()
        };
        let (mut status, mut content_type, mut bytes) =
            self.send_once(&body, session_affinity, false).await?;

        if status == StatusCode::UNAUTHORIZED && matches!(self.auth, CachingOpenAiAuth::OAuthFile(_))
        {
            let (rs, rct, rb) = self.send_once(&body, session_affinity, true).await?;
            status = rs;
            content_type = rct;
            bytes = rb;
        }
        if !status.is_success() {
            let snippet = sanitize_error_snippet(&bytes);
            let combined = format!("HTTP {}: {snippet}", status.as_u16());
            if let Some(sev) = classify_quota_exhaustion_error(&combined).or_else(|| {
                if status == StatusCode::TOO_MANY_REQUESTS || status.as_u16() == 529 {
                    Some(ExhaustionSeverity::TransientRateLimit)
                } else if status == StatusCode::PAYMENT_REQUIRED {
                    Some(ExhaustionSeverity::HardQuota)
                } else if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
                    Some(ExhaustionSeverity::AuthError)
                } else {
                    None
                }
            }) {
                record_provider_quota_exhausted(self.pool, &combined, sev);
                return Err(normalize_provider_failover_error(
                    sev,
                    &format!("OpenAI {}", self.display_model),
                    &combined,
                ));
            }
            return Err(HarnessError::Model(format!(
                "OpenAI returned {combined}"
            )));
        }

        let parsed: Value = if content_type.contains("text/event-stream")
            || bytes.starts_with(b"event:")
            || bytes.starts_with(b"data:")
        {
            match parse_openai_sse_completed(&bytes) {
                Ok(v) => v,
                Err(e) => {
                    return Err(format_and_record_provider_error(
                        self.pool,
                        &format!("OpenAI stream ({})", self.display_model),
                        &e.to_string(),
                    ));
                }
            }
        } else {
            serde_json::from_slice(&bytes).map_err(|e| {
                HarnessError::Model(format!("OpenAI response was not valid JSON: {e}"))
            })?
        };
        clear_provider_quota_exhausted(self.pool);

        let returned_model = qualify_response_model(
            &self.display_model,
            parsed.get("model").and_then(Value::as_str),
        );
        let (usage, cached_tokens) = extract_openai_usage(&parsed);
        let calls = extract_openai_tool_calls(&parsed);
        let text = extract_openai_output_text(&parsed).unwrap_or_default();

        let mut message = if calls.is_empty() {
            Message::assistant(text)
        } else {
            Message::assistant_with_tool_calls(text, calls)
        };
        message = message
            .with_metadata(META_RESPONSE_MODEL, Value::String(returned_model))
            .with_metadata(META_CACHED_INPUT_TOKENS, Value::from(cached_tokens));

        let stop_reason = if message.tool_calls.is_empty() {
            StopReason::EndTurn
        } else {
            StopReason::ToolUse
        };
        let mut resp = ModelResponse {
            message,
            stop_reason,
            usage,
        };
        if let Some(u) = usage {
            resp = resp.with_usage(u);
        }
        Ok(resp)
    }
}

fn extract_openai_usage(parsed: &Value) -> (Option<Usage>, u64) {
    let Some(u) = parsed.get("usage") else {
        return (None, 0);
    };
    let input_tokens = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
    let output_tokens = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
    let cached = u
        .pointer("/input_tokens_details/cached_tokens")
        .or_else(|| u.get("cached_input_tokens"))
        .or_else(|| u.get("cache_read_input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(input_tokens);
    (
        Some(Usage {
            input_tokens,
            output_tokens,
        }),
        cached,
    )
}

fn parse_openai_sse_completed(bytes: &[u8]) -> HarnessResult<Value> {
    let raw = String::from_utf8_lossy(bytes);
    let mut completed: Option<Value> = None;
    let mut text_deltas = String::new();
    let mut last_error: Option<String> = None;

    for line in raw.lines() {
        let trimmed = line.trim();
        let Some(data) = trimmed.strip_prefix("data:") else {
            continue;
        };
        let payload = data.trim();
        if payload.is_empty() || payload == "[DONE]" {
            continue;
        }
        let Ok(event) = serde_json::from_str::<Value>(payload) else {
            continue;
        };
        match event.get("type").and_then(Value::as_str) {
            Some("response.completed" | "response.done") => {
                if let Some(resp) = event.get("response") {
                    completed = Some(resp.clone());
                }
            }
            Some("response.output_text.delta") => {
                if let Some(delta) = event.get("delta").and_then(Value::as_str) {
                    text_deltas.push_str(delta);
                }
            }
            Some("response.failed" | "error") => {
                let msg = event
                    .pointer("/response/error/message")
                    .or_else(|| event.pointer("/error/message"))
                    .or_else(|| event.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("OpenAI stream returned an error");
                last_error = Some(msg.chars().take(240).collect());
            }
            _ => {}
        }
    }

    if let Some(resp) = completed {
        return Ok(resp);
    }
    if let Some(err) = last_error {
        return Err(HarnessError::Model(err));
    }
    if !text_deltas.is_empty() {
        return Ok(json!({ "output_text": text_deltas }));
    }
    Err(HarnessError::Model(
        "OpenAI SSE stream ended without a completed response".into(),
    ))
}

fn extract_openai_tool_calls(parsed: &Value) -> Vec<ToolCall> {
    let mut out = Vec::new();
    let Some(items) = parsed.get("output").and_then(Value::as_array) else {
        return out;
    };
    for (idx, item) in items.iter().enumerate() {
        if item.get("type").and_then(Value::as_str) != Some("function_call") {
            continue;
        }
        let Some(name) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        let call_id = item
            .get("call_id")
            .or_else(|| item.get("id"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("call_{idx}"));
        let arguments = match item.get("arguments") {
            Some(Value::String(s)) => {
                serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!({ "raw": s }))
            }
            Some(v) => v.clone(),
            None => json!({}),
        };
        out.push(ToolCall::new(call_id, name, arguments));
    }
    out
}

fn extract_openai_output_text(parsed: &Value) -> Option<String> {
    if let Some(t) = parsed.get("output_text").and_then(Value::as_str)
        && !t.trim().is_empty()
    {
        return Some(t.to_string());
    }
    let items = parsed.get("output").and_then(Value::as_array)?;
    let mut parts = Vec::new();
    for item in items {
        if item.get("type").and_then(Value::as_str) != Some("message") {
            continue;
        }
        if let Some(content) = item.get("content").and_then(Value::as_array) {
            for c in content {
                if matches!(
                    c.get("type").and_then(Value::as_str),
                    Some("output_text" | "text")
                ) && let Some(txt) = c.get("text").and_then(Value::as_str)
                {
                    parts.push(txt.to_string());
                }
            }
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

// ============================================================================
// 2. Shared JSON Tool-Protocol Envelope for Official Signed-In CLI Models
//    (Pi CLI, Antigravity `agy` CLI, Claude Code `claude` CLI)
// ============================================================================

fn tool_envelope_json_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "type": { "type": "string", "enum": ["tool_calls", "final"] },
            "content": { "type": "string" },
            "tool_calls": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "name": { "type": "string" },
                        "arguments": { "type": "object" }
                    },
                    "required": ["name", "arguments"]
                }
            }
        },
        "required": ["type"]
    })
}

fn render_cli_system_prompt(request: &ModelRequest) -> String {
    let mut out = String::new();
    if let Some(sys) = &request.system_prompt
        && !sys.trim().is_empty()
    {
        out.push_str(sys.trim());
        out.push_str("\n\n");
    }
    if !request.tools.is_empty() {
        out.push_str("## Available Control-Plane Tools\n");
        out.push_str("You do NOT have local shell/file tools in this environment. Instead, you MUST invoke the exact JSON tools listed below by returning a single JSON object (no markdown fences, no commentary outside the JSON).\n\n");
        for t in &request.tools {
            out.push_str(&format!(
                "- `{}`: {}\n  parameters: {}\n",
                t.name,
                t.description,
                serde_json::to_string(&t.parameters).unwrap_or_else(|_| "{}".into())
            ));
        }
        out.push_str(
            "\n## Required Response Envelope (STRICT JSON ONLY)\n\
             To call one or more tools, return ONLY:\n\
             {\"type\":\"tool_calls\",\"content\":\"brief note\",\"tool_calls\":[{\"id\":\"call_1\",\"name\":\"<tool_name>\",\"arguments\":{...}}]}\n\
             When you are done calling tools and ready to give your final answer, return ONLY:\n\
             {\"type\":\"final\",\"content\":\"<your complete final response>\"}\n",
        );
    } else if let Some(schema_cfg) = request.metadata.get(META_JSON_SCHEMA)
        && let Some(schema) = schema_cfg.get("schema")
    {
        out.push_str("## Required Strict JSON Output\n");
        out.push_str(
            "Respond with ONLY one valid JSON object matching this exact JSON Schema (no markdown fences, no extra prose):\n",
        );
        out.push_str(&serde_json::to_string(schema).unwrap_or_else(|_| "{}".into()));
        out.push('\n');
    }
    out
}

/// Hard character budget for any single CLI user prompt, kept safely below `agy` CLI's
/// ~191,771-char single-message tail-truncation cliff so newest tool results and the trailing
/// JSON-envelope instruction are never silently lopped off.
const CLI_PROMPT_MAX_CHARS: usize = 140_000;
const CLI_SINGLE_TOOL_RESULT_MAX_CHARS: usize = 36_000;
const CLI_COMPACT_OLD_TOOL_RESULT_MAX_CHARS: usize = 1_600;
const MAX_TRACKED_CLI_SESSIONS: usize = 64;

struct TempSessionDirGuard(PathBuf);

impl TempSessionDirGuard {
    fn create(prefix: &str) -> std::io::Result<Self> {
        let dir = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempSessionDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone)]
struct CliConversationEntry {
    conversation_id: String,
    session_dir: Option<Arc<TempSessionDirGuard>>,
    prefix_fingerprint: u64,
    synced_messages: usize,
    last_used_seq: u64,
}

#[derive(Default)]
struct CliConversationTrackerInner {
    seq: u64,
    entries: std::collections::HashMap<String, CliConversationEntry>,
}

/// Per-`Harness` state container tracking provider conversation / session IDs across turns
/// (`agy --conversation`, `claude --resume`, `pi --session-dir --session-id`) so Turns 2..N send
/// only incremental deltas and hit server-side prompt caches.
#[derive(Clone, Default)]
struct CliConversationTracker {
    inner: Arc<std::sync::Mutex<CliConversationTrackerInner>>,
}

impl CliConversationTracker {
    fn for_ctx(ctx: &RunContext) -> Self {
        if let Some(existing) = ctx.state().get_cloned::<Self>() {
            return existing;
        }
        let created = Self::default();
        ctx.state().insert(created.clone());
        created
    }

    fn session_key(provider: &str, model: &str, harness_session_id: &str) -> String {
        format!("{provider}:{model}:{harness_session_id}")
    }

    fn lookup_resumable(
        &self,
        key: &str,
        prefix_fingerprint: u64,
        msg_count: usize,
    ) -> Option<CliConversationEntry> {
        let guard = self.inner.lock().ok()?;
        let entry = guard.entries.get(key)?;
        if entry.prefix_fingerprint == prefix_fingerprint
            && entry.synced_messages > 0
            && msg_count > entry.synced_messages
            && !entry.conversation_id.trim().is_empty()
        {
            Some(entry.clone())
        } else {
            None
        }
    }

    fn upsert(&self, key: String, mut entry: CliConversationEntry) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.seq = guard.seq.saturating_add(1);
            entry.last_used_seq = guard.seq;
            guard.entries.insert(key, entry);
            while guard.entries.len() > MAX_TRACKED_CLI_SESSIONS {
                if let Some(oldest_key) = guard
                    .entries
                    .iter()
                    .min_by_key(|(_, v)| v.last_used_seq)
                    .map(|(k, _)| k.clone())
                {
                    guard.entries.remove(&oldest_key);
                } else {
                    break;
                }
            }
        }
    }

    fn remove(&self, key: &str) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.entries.remove(key);
        }
    }
}

fn cli_conversation_prefix_fingerprint(request: &ModelRequest) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        h ^= 0xff;
        h = h.wrapping_mul(0x0100_0000_01b3);
    };
    if let Some(sys) = &request.system_prompt {
        feed(sys.as_bytes());
    }
    for t in &request.tools {
        feed(t.name.as_bytes());
    }
    if let Some(first) = request.messages.first() {
        feed(format!("{:?}", first.role).as_bytes());
        feed(first.content.as_bytes());
    }
    h
}

fn is_quota_or_rate_limit_error(err: &HarnessError) -> bool {
    let s = err.to_string();
    s.contains("HTTP 429")
        || s.contains("HTTP 401")
        || classify_quota_exhaustion_error(&s).is_some()
}

fn truncate_head_tail_with_notice(text: &str, max_chars: usize, label: &str) -> String {
    let total_chars = text.chars().count();
    if total_chars <= max_chars {
        return text.to_string();
    }
    if max_chars < 160 {
        return text.chars().take(max_chars).collect();
    }
    let notice_budget = 140usize;
    let keep = max_chars.saturating_sub(notice_budget);
    let head_chars = (keep * 65) / 100;
    let tail_chars = keep.saturating_sub(head_chars);
    let omitted = total_chars.saturating_sub(head_chars + tail_chars);
    let head: String = text.chars().take(head_chars).collect();
    let tail: String = text
        .chars()
        .skip(total_chars.saturating_sub(tail_chars))
        .collect();
    format!(
        "{head}\n...[{label}: omitted {omitted} chars to stay within CLI prompt budget; query a smaller/more targeted slice if needed]...\n{tail}"
    )
}

fn format_cli_message_entry(msg: &Message, tool_max_chars: Option<usize>) -> String {
    match msg.role {
        Role::System => format!("[SYSTEM]\n{}\n\n", msg.content),
        Role::User => format!("[USER]\n{}\n\n", msg.content),
        Role::Assistant => {
            let mut out = String::new();
            if !msg.content.trim().is_empty() {
                out.push_str(&format!("[ASSISTANT]\n{}\n", msg.content));
            }
            if !msg.tool_calls.is_empty() {
                let calls_json = serde_json::to_string(&msg.tool_calls).unwrap_or_default();
                out.push_str(&format!("[ASSISTANT_TOOL_CALLS]\n{calls_json}\n"));
            }
            out.push('\n');
            out
        }
        Role::Tool => {
            let name = msg.name.as_deref().unwrap_or("tool");
            let call_id = msg.tool_call_id.as_deref().unwrap_or("");
            let status = if msg.is_error { "ERROR" } else { "OK" };
            let body = match tool_max_chars {
                Some(cap) => truncate_head_tail_with_notice(&msg.content, cap, name),
                None => msg.content.clone(),
            };
            format!("[TOOL_RESULT name={name} call_id={call_id} status={status}]\n{body}\n\n")
        }
    }
}

/// Render ONLY the incremental messages appended since `from_idx` for a resumed CLI conversation
/// (`agy --conversation`, `claude --resume`, `pi --session-id`), always budgeting tool outputs so
/// the trailing JSON-envelope reminder is never truncated.
fn render_cli_delta_prompt(request: &ModelRequest, from_idx: usize, max_chars: usize) -> String {
    let slice = &request.messages[from_idx.min(request.messages.len())..];
    let header = "## New Turn Updates\n";
    let suffix = if !request.tools.is_empty() {
        "Respond now with ONLY the strict JSON envelope (`tool_calls` or `final`).\n"
    } else {
        ""
    };
    let fixed_chars = header.chars().count() + suffix.chars().count();
    let body_budget = max_chars.saturating_sub(fixed_chars).max(1_024);

    let mut per_tool_cap = CLI_SINGLE_TOOL_RESULT_MAX_CHARS.min(body_budget);
    for _ in 0..4 {
        let mut body = String::new();
        for msg in slice {
            let cap = (msg.role == Role::Tool).then_some(per_tool_cap);
            body.push_str(&format_cli_message_entry(msg, cap));
        }
        let body_chars = body.chars().count();
        if body_chars <= body_budget {
            return format!("{header}{body}{suffix}");
        }
        let tool_count = slice.iter().filter(|m| m.role == Role::Tool).count();
        if tool_count == 0 {
            let trimmed = truncate_head_tail_with_notice(&body, body_budget, "turn_delta");
            return format!("{header}{trimmed}\n{suffix}");
        }
        let next_cap = (body_budget / tool_count).saturating_sub(180).max(400);
        if next_cap >= per_tool_cap {
            let trimmed = truncate_head_tail_with_notice(&body, body_budget, "turn_delta");
            return format!("{header}{trimmed}\n{suffix}");
        }
        per_tool_cap = next_cap;
    }

    let mut body = String::new();
    for msg in slice {
        let cap = (msg.role == Role::Tool).then_some(per_tool_cap);
        body.push_str(&format_cli_message_entry(msg, cap));
    }
    let trimmed = truncate_head_tail_with_notice(&body, body_budget, "turn_delta");
    format!("{header}{trimmed}\n{suffix}")
}

fn render_cli_conversation_prompt(request: &ModelRequest, include_system_inline: bool) -> String {
    render_cli_conversation_prompt_budgeted(request, include_system_inline, CLI_PROMPT_MAX_CHARS)
}

fn render_cli_conversation_prompt_budgeted(
    request: &ModelRequest,
    include_system_inline: bool,
    max_chars: usize,
) -> String {
    let mut prefix = String::new();
    if include_system_inline {
        let sys = render_cli_system_prompt(request);
        if !sys.trim().is_empty() {
            prefix.push_str("<SYSTEM_INSTRUCTIONS>\n");
            prefix.push_str(sys.trim());
            prefix.push_str("\n</SYSTEM_INSTRUCTIONS>\n\n");
        }
    }
    if request.messages.len() == 1 && request.messages[0].role == Role::User {
        let prefix_chars = prefix.chars().count();
        let avail = max_chars.saturating_sub(prefix_chars).max(2_048);
        let user_text = truncate_head_tail_with_notice(
            &request.messages[0].content,
            avail,
            "initial_user_prompt",
        );
        prefix.push_str(&user_text);
        return prefix;
    }

    prefix.push_str("## Conversation Transcript\n");
    let suffix = if !request.tools.is_empty() {
        "Respond now with ONLY the strict JSON envelope (`tool_calls` or `final`).\n"
    } else {
        ""
    };
    let fixed_chars = prefix.chars().count() + suffix.chars().count();
    let body_budget = max_chars.saturating_sub(fixed_chars).max(2_048);

    // Preserve the most recent turn's tool results (everything after the last assistant message)
    // at high fidelity while compacting older tool results first if the transcript exceeds budget.
    let last_assistant_idx = request
        .messages
        .iter()
        .rposition(|m| m.role == Role::Assistant);

    let render_with_caps = |old_tool_cap: usize, recent_tool_cap: usize| -> String {
        let mut body = String::new();
        for (idx, msg) in request.messages.iter().enumerate() {
            let cap = if msg.role == Role::Tool {
                let is_old = last_assistant_idx.is_some_and(|la| idx < la);
                Some(if is_old { old_tool_cap } else { recent_tool_cap })
            } else {
                None
            };
            body.push_str(&format_cli_message_entry(msg, cap));
        }
        body
    };

    // Pass 1: generous per-tool cap across all turns.
    let body = render_with_caps(
        CLI_SINGLE_TOOL_RESULT_MAX_CHARS,
        CLI_SINGLE_TOOL_RESULT_MAX_CHARS,
    );
    if body.chars().count() <= body_budget {
        return format!("{prefix}{body}{suffix}");
    }

    // Pass 2: compact earlier turns' tool results first, keeping the newest turn intact.
    for old_cap in [CLI_COMPACT_OLD_TOOL_RESULT_MAX_CHARS, 500, 220] {
        let body = render_with_caps(old_cap, CLI_SINGLE_TOOL_RESULT_MAX_CHARS);
        if body.chars().count() <= body_budget {
            return format!("{prefix}{body}{suffix}");
        }
    }

    // Pass 3: still over budget (e.g. many huge tool outputs in the newest turn itself) —
    // proportionally budget the newest turn's tool outputs so every recent result remains visible.
    let recent_tool_count = request
        .messages
        .iter()
        .enumerate()
        .filter(|(idx, m)| {
            m.role == Role::Tool && last_assistant_idx.is_none_or(|la| *idx > la)
        })
        .count()
        .max(1);
    let mut recent_cap = (body_budget / recent_tool_count)
        .saturating_sub(256)
        .clamp(600, CLI_SINGLE_TOOL_RESULT_MAX_CHARS);
    for _ in 0..3 {
        let body = render_with_caps(220, recent_cap);
        if body.chars().count() <= body_budget {
            return format!("{prefix}{body}{suffix}");
        }
        recent_cap = (recent_cap / 2).max(400);
    }

    let body = render_with_caps(220, recent_cap);
    let trimmed = truncate_head_tail_with_notice(&body, body_budget, "conversation_transcript");
    format!("{prefix}{trimmed}\n{suffix}")
}

/// Parse an assistant response produced under our JSON Tool-Protocol Envelope into a
/// [`ModelResponse`] with either [`StopReason::ToolUse`] or [`StopReason::EndTurn`].
pub fn parse_tool_envelope_response(
    raw_text: &str,
    tools_available: &[ToolSpec],
    model_label: &str,
    usage: Option<Usage>,
    cached_tokens: u64,
) -> ModelResponse {
    parse_cli_model_response(
        raw_text,
        tools_available,
        false,
        model_label,
        usage,
        cached_tokens,
    )
}

fn parse_cli_model_response(
    raw_text: &str,
    tools_available: &[ToolSpec],
    expect_json_schema: bool,
    model_label: &str,
    usage: Option<Usage>,
    cached_tokens: u64,
) -> ModelResponse {
    let trimmed = raw_text.trim();
    let json_objects = extract_json_objects_from_text(trimmed);

    if !tools_available.is_empty() && !json_objects.is_empty() {
        let valid_names: std::collections::HashSet<&str> =
            tools_available.iter().map(|t| t.name.as_str()).collect();

        // Prefer the LAST valid envelope object: `agy --json-schema` appends its canonical
        // schema-validated JSON object on line 2 after the raw assistant text object.
        for val in json_objects.iter().rev() {
            let Some(obj) = val.as_object() else {
                continue;
            };
            let kind = obj.get("type").and_then(Value::as_str).unwrap_or("");
            let has_calls = obj
                .get("tool_calls")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty());
            if kind == "tool_calls" || has_calls {
                let mut calls = Vec::new();
                if let Some(arr) = obj.get("tool_calls").and_then(Value::as_array) {
                    for (i, item) in arr.iter().enumerate() {
                        let Some(name) = item.get("name").and_then(Value::as_str) else {
                            continue;
                        };
                        if !valid_names.contains(name) {
                            continue;
                        }
                        let id = item
                            .get("id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.trim().is_empty())
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("call_{}", i + 1));
                        let arguments = match item.get("arguments") {
                            Some(Value::String(s)) => {
                                serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!({}))
                            }
                            Some(v) => v.clone(),
                            None => json!({}),
                        };
                        calls.push(ToolCall::new(id, name, arguments));
                    }
                }
                if !calls.is_empty() {
                    let note = obj
                        .get("content")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let message = Message::assistant_with_tool_calls(note, calls)
                        .with_metadata(
                            META_RESPONSE_MODEL,
                            Value::String(model_label.to_string()),
                        )
                        .with_metadata(META_CACHED_INPUT_TOKENS, Value::from(cached_tokens));
                    return ModelResponse {
                        message,
                        stop_reason: StopReason::ToolUse,
                        usage,
                    };
                }
            }
        }

        // Next, check for a cleanly structured `"type": "final"` envelope (preferring the last
        // canonical object if duplicated by `--json-schema`).
        for val in json_objects.iter().rev() {
            if let Some(obj) = val.as_object()
                && obj.get("type").and_then(Value::as_str) == Some("final")
                && let Some(final_content) = obj.get("content").and_then(Value::as_str)
            {
                let message = Message::assistant(final_content.to_string())
                    .with_metadata(
                        META_RESPONSE_MODEL,
                        Value::String(model_label.to_string()),
                    )
                    .with_metadata(META_CACHED_INPUT_TOKENS, Value::from(cached_tokens));
                return ModelResponse {
                    message,
                    stop_reason: StopReason::EndTurn,
                    usage,
                };
            }
        }

        // Defensive fallback: if the model emitted a `"type": "tool_calls"` envelope with empty or
        // unrecognized tool calls, surface its `"content"` note cleanly instead of leaking raw JSON.
        for val in json_objects.iter().rev() {
            if let Some(obj) = val.as_object()
                && obj.get("type").and_then(Value::as_str) == Some("tool_calls")
                && let Some(note) = obj
                    .get("content")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                let message = Message::assistant(note.to_string())
                    .with_metadata(
                        META_RESPONSE_MODEL,
                        Value::String(model_label.to_string()),
                    )
                    .with_metadata(META_CACHED_INPUT_TOKENS, Value::from(cached_tokens));
                return ModelResponse {
                    message,
                    stop_reason: StopReason::EndTurn,
                    usage,
                };
            }
        }
    }

    // For strict JSON-Schema non-tool calls (e.g. Categorizer `StrictCutBurst`), normalize
    // duplicated or markdown-fenced JSON into one clean canonical JSON object string.
    if tools_available.is_empty()
        && expect_json_schema
        && let Some(last_obj) = json_objects.last()
        && let Ok(serialized) = serde_json::to_string(last_obj)
    {
        let message = Message::assistant(serialized)
            .with_metadata(META_RESPONSE_MODEL, Value::String(model_label.to_string()))
            .with_metadata(META_CACHED_INPUT_TOKENS, Value::from(cached_tokens));
        return ModelResponse {
            message,
            stop_reason: StopReason::EndTurn,
            usage,
        };
    }

    let message = Message::assistant(trimmed.to_string())
        .with_metadata(META_RESPONSE_MODEL, Value::String(model_label.to_string()))
        .with_metadata(META_CACHED_INPUT_TOKENS, Value::from(cached_tokens));
    ModelResponse {
        message,
        stop_reason: StopReason::EndTurn,
        usage,
    }
}

fn collect_json_objects_streaming(slice: &str, out: &mut Vec<Value>) {
    let mut de = serde_json::Deserializer::from_str(slice).into_iter::<Value>();
    while let Some(Ok(v)) = de.next() {
        if v.is_object() {
            out.push(v);
        }
    }
}

fn extract_json_objects_from_text(raw: &str) -> Vec<Value> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    // 1. Fast path: one or more concatenated/newline-separated JSON objects (exact shape emitted
    //    by `agy --output-format json --json-schema <schema>` when raw text + canonical schema JSON
    //    are joined with `\n`).
    if trimmed.starts_with('{') {
        collect_json_objects_streaming(trimmed, &mut out);
        if !out.is_empty() {
            return out;
        }
    }
    // 2. Markdown code fences (```json ... ``` or ``` ... ```), possibly multiple blocks.
    let mut rest = trimmed;
    while let Some(start) = rest.find("```") {
        let after_ticks = &rest[start + 3..];
        let after_lang = if let Some(nl) = after_ticks.find('\n') {
            let header = after_ticks[..nl].trim();
            if header.is_empty()
                || header
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                &after_ticks[nl + 1..]
            } else {
                after_ticks
            }
        } else {
            after_ticks
        };
        if let Some(end) = after_lang.find("```") {
            let inner = after_lang[..end].trim();
            collect_json_objects_streaming(inner, &mut out);
            rest = &after_lang[end + 3..];
        } else {
            break;
        }
    }
    if !out.is_empty() {
        return out;
    }
    // 3. Prose with embedded JSON object(s): scan `{` byte positions (ASCII `0x7B`, always a valid
    //    UTF-8 char boundary) using serde_json's streaming deserializer so adjacent objects or
    //    trailing prose never break parsing.
    let bytes = trimmed.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() {
        if bytes[idx] == b'{' {
            let mut stream =
                serde_json::Deserializer::from_str(&trimmed[idx..]).into_iter::<Value>();
            if let Some(Ok(v)) = stream.next() {
                let consumed = stream.byte_offset();
                if v.is_object() {
                    out.push(v);
                }
                if consumed > 0 {
                    idx += consumed;
                    continue;
                }
            }
        }
        idx += 1;
    }
    out
}

// ============================================================================
// 2b. Shared Hardened CLI Subprocess Driver (C-2)
//     Concurrently writes stdin + drains bounded head+tail stdout/stderr inside
//     the timeout, preserves drop ordering (`pg_guard` before `child`), and
//     classifies full bounded error output BEFORE display truncation.
// ============================================================================

const CLI_STDOUT_HEAD_TAIL_HALF: usize = 2 * 1024 * 1024;
const CLI_STDERR_HEAD_TAIL_HALF: usize = 64 * 1024;

struct CliAbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> CliAbortOnDrop<T> {
    fn new(handle: tokio::task::JoinHandle<T>) -> Self {
        Self(handle)
    }
}

impl<T> std::ops::Deref for CliAbortOnDrop<T> {
    type Target = tokio::task::JoinHandle<T>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> std::ops::DerefMut for CliAbortOnDrop<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl<T> Drop for CliAbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct CliHeadTailBuffer {
    head_cap: usize,
    tail_cap: usize,
    head: Vec<u8>,
    tail: VecDeque<u8>,
    omitted: bool,
}

impl CliHeadTailBuffer {
    fn new(head_cap: usize, tail_cap: usize) -> Self {
        Self {
            head_cap,
            tail_cap,
            head: Vec::new(),
            tail: VecDeque::new(),
            omitted: false,
        }
    }

    fn push_bytes(&mut self, chunk: &[u8]) {
        let take = self
            .head_cap
            .saturating_sub(self.head.len())
            .min(chunk.len());
        self.head.extend_from_slice(&chunk[..take]);
        let rest = &chunk[take..];
        if rest.is_empty() {
            return;
        }
        if self.tail_cap == 0 {
            self.omitted = true;
            return;
        }
        if rest.len() >= self.tail_cap {
            if !self.tail.is_empty() || rest.len() > self.tail_cap {
                self.omitted = true;
            }
            self.tail.clear();
            self.tail.extend(&rest[rest.len() - self.tail_cap..]);
        } else {
            self.tail.extend(rest);
            if self.tail.len() > self.tail_cap {
                self.omitted = true;
                let excess = self.tail.len() - self.tail_cap;
                self.tail.drain(..excess);
            }
        }
    }

    fn render_lossy(&self, omission_marker: &str) -> String {
        let mut combined = Vec::with_capacity(
            self.head.len()
                + self.tail.len()
                + if self.omitted {
                    omission_marker.len()
                } else {
                    0
                },
        );
        combined.extend_from_slice(&self.head);
        if self.omitted {
            combined.extend_from_slice(omission_marker.as_bytes());
        }
        let (a, b) = self.tail.as_slices();
        combined.extend_from_slice(a);
        combined.extend_from_slice(b);
        String::from_utf8_lossy(&combined).into_owned()
    }
}

struct CliSubprocessOutput {
    status: std::process::ExitStatus,
    stdout: String,
    stderr: String,
}

fn describe_exit_status(status: std::process::ExitStatus) -> String {
    let rendered = status.to_string();
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal()
            && !rendered.contains("signal")
        {
            return format!("signal {sig} ({rendered})");
        }
    }
    rendered
}

fn truncate_head_tail_chars(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    let total = trimmed.chars().count();
    if total <= max_chars {
        return trimmed.to_string();
    }
    let sep = " ... ";
    let budget = max_chars.saturating_sub(sep.len());
    let head_len = budget / 2;
    let tail_len = budget.saturating_sub(head_len);
    let head: String = trimmed.chars().take(head_len).collect();
    let tail: String = trimmed.chars().skip(total.saturating_sub(tail_len)).collect();
    format!("{head}{sep}{tail}")
}

fn combine_cli_error_corpus(primary: Option<&str>, stderr: &str, stdout: &str) -> String {
    let mut parts = Vec::new();
    if let Some(p) = primary.map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(p);
    }
    let se = stderr.trim();
    if !se.is_empty() {
        parts.push(se);
    }
    let so = stdout.trim();
    if !so.is_empty() {
        let mut tail_start = so.len().saturating_sub(4096);
        while tail_start < so.len() && !so.is_char_boundary(tail_start) {
            tail_start += 1;
        }
        parts.push(&so[tail_start..]);
    }
    parts.join("\n")
}

/// Classify quota/auth exhaustion against the FULL bounded primary error + stderr + stdout tail
/// BEFORE truncating display text to 260 chars, so verbose warning headers never mask trailing
/// 429 / monthly allowance / auth errors.
fn format_and_record_cli_provider_error(
    pool: &str,
    context: &str,
    primary_err: Option<&str>,
    stderr: &str,
    stdout: &str,
) -> HarnessError {
    let full_corpus = combine_cli_error_corpus(primary_err, stderr, stdout);
    let display_source = primary_err
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let se = stderr.trim();
            (!se.is_empty()).then_some(se)
        })
        .or_else(|| {
            let so = stdout.trim();
            (!so.is_empty()).then_some(so)
        })
        .unwrap_or("empty output");
    let display_detail = truncate_head_tail_chars(display_source, 260);

    if let Some(sev) = classify_quota_exhaustion_error(&full_corpus) {
        let record_reason = if classify_quota_exhaustion_error(&display_detail) == Some(sev) {
            display_detail.clone()
        } else {
            let total = full_corpus.chars().count();
            if total <= 260 {
                full_corpus
            } else {
                full_corpus.chars().skip(total.saturating_sub(260)).collect()
            }
        };
        record_provider_quota_exhausted(pool, &record_reason, sev);
        return normalize_provider_failover_error(sev, context, &display_detail);
    }
    HarnessError::Model(format!("{context}: {display_detail}"))
}

async fn run_cli_subprocess(
    cmd: &mut Command,
    stdin_payload: Vec<u8>,
    timeout: Duration,
    label: &str,
) -> HarnessResult<CliSubprocessOutput> {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_process_group(cmd);

    let mut child = cmd
        .spawn()
        .map_err(|e| HarnessError::Model(format!("failed spawning {label}: {e}")))?;
    let child_pid = child.id();
    // Declared AFTER `child` so Rust's LIFO drop order ALWAYS runs `pg_guard` (reaping the
    // process group and escaped `/proc` descendants while `root_pid` is alive) BEFORE `child`
    // drops and triggers `kill_on_drop`. Never move `child` into `wait_with_output()`.
    let mut pg_guard = ProcessGroupKillGuard::new(child_pid);

    let stdout_buf = Arc::new(std::sync::Mutex::new(CliHeadTailBuffer::new(
        CLI_STDOUT_HEAD_TAIL_HALF,
        CLI_STDOUT_HEAD_TAIL_HALF,
    )));
    let stderr_buf = Arc::new(std::sync::Mutex::new(CliHeadTailBuffer::new(
        CLI_STDERR_HEAD_TAIL_HALF,
        CLI_STDERR_HEAD_TAIL_HALF,
    )));

    let mut stdout_task = child.stdout.take().map(|mut pipe| {
        let buf = Arc::clone(&stdout_buf);
        CliAbortOnDrop::new(tokio::spawn(async move {
            let mut chunk = [0u8; 8192];
            while let Ok(n) = pipe.read(&mut chunk).await {
                if n == 0 {
                    break;
                }
                buf.lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push_bytes(&chunk[..n]);
            }
        }))
    });

    let mut stderr_task = child.stderr.take().map(|mut pipe| {
        let buf = Arc::clone(&stderr_buf);
        CliAbortOnDrop::new(tokio::spawn(async move {
            let mut chunk = [0u8; 8192];
            while let Ok(n) = pipe.read(&mut chunk).await {
                if n == 0 {
                    break;
                }
                buf.lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push_bytes(&chunk[..n]);
            }
        }))
    });

    // Write stdin concurrently INSIDE the timeout lifecycle while stdout & stderr drain so >64 KiB
    // prompts and early stderr bursts never deadlock.
    let mut stdin_task = child.stdin.take().map(|mut stdin| {
        CliAbortOnDrop::new(tokio::spawn(async move {
            let _ = stdin.write_all(&stdin_payload).await;
            let _ = stdin.shutdown().await;
        }))
    });

    let status = match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) => status,
        Ok(Err(e)) => {
            pg_guard.capture_descendants();
            if kill_and_confirm_process_group(&mut child, child_pid, Duration::from_secs(3))
                .await
                .is_ok()
            {
                pg_guard.disarm();
            }
            drop(stdin_task);
            drop(stdout_task);
            drop(stderr_task);
            return Err(HarnessError::Model(format!("{label} wait failed: {e}")));
        }
        Err(_) => {
            pg_guard.capture_descendants();
            if kill_and_confirm_process_group(&mut child, child_pid, Duration::from_secs(3))
                .await
                .is_ok()
            {
                pg_guard.disarm();
            }
            drop(stdin_task);
            drop(stdout_task);
            drop(stderr_task);
            return Err(HarnessError::Model(format!(
                "{label} timed out after {timeout:?}"
            )));
        }
    };

    // Child exited; drain any remaining pipe bytes briefly while keeping `CliAbortOnDrop` armed.
    let _ = tokio::time::timeout(Duration::from_millis(500), async {
        let _ = tokio::join!(
            async {
                if let Some(ref mut task) = stdout_task {
                    let _ = (&mut **task).await;
                }
            },
            async {
                if let Some(ref mut task) = stderr_task {
                    let _ = (&mut **task).await;
                }
            },
        );
    })
    .await;
    if let Some(ref mut task) = stdin_task {
        let _ = tokio::time::timeout(Duration::from_millis(100), &mut **task).await;
    }

    // Reap any lingering process-group children before disarming `pg_guard`.
    if let Some(pid) = child_pid
        && is_process_group_alive(pid)
    {
        let _ = kill_and_confirm_process_group(&mut child, child_pid, Duration::from_secs(2)).await;
    }
    pg_guard.disarm();

    drop(stdin_task);
    drop(stdout_task);
    drop(stderr_task);

    let stdout = stdout_buf
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .render_lossy("\n[stdout truncated]\n");
    let stderr = stderr_buf
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .render_lossy("\n[stderr truncated]\n");

    Ok(CliSubprocessOutput {
        status,
        stdout,
        stderr,
    })
}

// ============================================================================
// 3. Official Signed-In `pi` CLI Model (`pi/<provider>/<model>[:thinking]`)
//    Draws from Google AI Ultra External Harnesses (`google-ai-ultra-external`)
// ============================================================================

#[derive(Clone)]
pub struct PiCliModel {
    pi_bin: PathBuf,
    /// Full display label (e.g. `"pi/google-ai-ultra/gemini-4-neon"`).
    display_name: String,
    /// Exact `--model` argument passed to `pi` (e.g. `"google-ai-ultra/gemini-4-neon:xhigh"`).
    pi_model_arg: String,
    pool: &'static str,
    timeout: Duration,
    respect_exhaustion_latch: bool,
}

impl PiCliModel {
    pub fn new(raw_spec: &str) -> HarnessResult<Self> {
        let pi_bin = resolve_cli_binary("ANVIL_PI_BIN", "pi").ok_or_else(|| {
            HarnessError::Config("`pi` CLI binary not found (set ANVIL_PI_BIN or install pi)".into())
        })?;
        let trimmed = raw_spec.trim();
        let pi_model_arg = trimmed
            .strip_prefix("pi/")
            .unwrap_or(trimmed)
            .trim()
            .to_string();
        if pi_model_arg.is_empty() {
            return Err(HarnessError::Config("Pi model spec cannot be empty".into()));
        }
        let display_name = if trimmed.starts_with("pi/") {
            trimmed.to_string()
        } else {
            format!("pi/{pi_model_arg}")
        };
        let pool = pool_for_model_spec(&display_name).unwrap_or("google-ai-ultra-external");
        Ok(Self {
            pi_bin,
            display_name,
            pi_model_arg,
            pool,
            timeout: DEFAULT_CLI_TIMEOUT,
            respect_exhaustion_latch: true,
        })
    }

    pub fn with_bypass_exhaustion_latch(mut self) -> Self {
        self.respect_exhaustion_latch = false;
        self
    }

    #[cfg(test)]
    fn with_binary_for_test(pi_bin: PathBuf, raw_spec: &str) -> Self {
        let trimmed = raw_spec.trim();
        let pi_model_arg = trimmed.strip_prefix("pi/").unwrap_or(trimmed).trim().to_string();
        let display_name = if trimmed.starts_with("pi/") {
            trimmed.to_string()
        } else {
            format!("pi/{pi_model_arg}")
        };
        let pool = pool_for_model_spec(&display_name).unwrap_or("google-ai-ultra-external");
        Self {
            pi_bin,
            display_name,
            pi_model_arg,
            pool,
            timeout: Duration::from_secs(30),
            respect_exhaustion_latch: false,
        }
    }

    async fn run_pi_once(
        &self,
        sys_prompt: &str,
        user_prompt: &str,
        session: Option<(&Path, &str)>,
        tools: &[ToolSpec],
        expect_json_schema: bool,
    ) -> HarnessResult<ModelResponse> {
        let mut cmd = Command::new(&self.pi_bin);
        cmd.arg("--model")
            .arg(&self.pi_model_arg)
            .arg("--no-tools")
            .arg("--no-extensions")
            .arg("--no-skills")
            .arg("--no-prompt-templates")
            .arg("--no-themes")
            .arg("--no-context-files")
            .arg("--no-mcp")
            .arg("--mode")
            .arg("json");
        if let Some((session_dir, session_id)) = session {
            cmd.arg("--session-dir")
                .arg(session_dir)
                .arg("--session-id")
                .arg(session_id);
        } else {
            cmd.arg("--no-session");
        }
        if !sys_prompt.trim().is_empty() {
            cmd.arg("--system-prompt").arg(sys_prompt);
        }
        // Always pipe the user prompt over stdin (`-p` with no positional message arg) so
        // large multi-turn control-plane prompts never hit Linux MAX_ARG_STRLEN.
        cmd.arg("-p");
        let output = run_cli_subprocess(
            &mut cmd,
            user_prompt.as_bytes().to_vec(),
            self.timeout,
            "pi CLI",
        )
        .await?;

        let (text, usage, cached, err_msg) = parse_pi_json_events(&output.stdout);
        if !output.status.success() {
            return Err(format_and_record_cli_provider_error(
                self.pool,
                &format!(
                    "pi CLI ({}) exited with {}",
                    self.pi_model_arg,
                    describe_exit_status(output.status)
                ),
                err_msg.as_deref(),
                &output.stderr,
                &output.stdout,
            ));
        }
        if let Some(err) = err_msg.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            return Err(format_and_record_cli_provider_error(
                self.pool,
                &format!("pi CLI ({}) error", self.pi_model_arg),
                Some(err),
                &output.stderr,
                &output.stdout,
            ));
        }
        if text.trim().is_empty() {
            return Err(format_and_record_cli_provider_error(
                self.pool,
                &format!("pi CLI ({}) returned empty output", self.pi_model_arg),
                None,
                &output.stderr,
                &output.stdout,
            ));
        }
        clear_provider_quota_exhausted(self.pool);
        Ok(parse_cli_model_response(
            &text,
            tools,
            expect_json_schema,
            &self.display_name,
            usage,
            cached,
        ))
    }
}

#[async_trait]
impl Model for PiCliModel {
    fn name(&self) -> &str {
        &self.display_name
    }

    async fn complete(
        &self,
        request: ModelRequest,
        ctx: &RunContext,
    ) -> HarnessResult<ModelResponse> {
        check_provider_not_exhausted(
            self.pool,
            self.respect_exhaustion_latch,
            &format!("pi CLI ({})", self.pi_model_arg),
        )?;
        let sys_prompt = render_cli_system_prompt(&request);
        let expect_json_schema = request.metadata.contains_key(META_JSON_SCHEMA);
        let tracker = CliConversationTracker::for_ctx(ctx);
        let key = CliConversationTracker::session_key("pi", &self.display_name, ctx.session_id());
        let fp = cli_conversation_prefix_fingerprint(&request);

        if let Some(existing) = tracker.lookup_resumable(&key, fp, request.messages.len())
            && let Some(dir_guard) = existing.session_dir.clone()
        {
            let delta = render_cli_delta_prompt(&request, existing.synced_messages, CLI_PROMPT_MAX_CHARS);
            match self
                .run_pi_once(
                    &sys_prompt,
                    &delta,
                    Some((dir_guard.path(), &existing.conversation_id)),
                    &request.tools,
                    expect_json_schema,
                )
                .await
            {
                Ok(resp) => {
                    tracker.upsert(
                        key,
                        CliConversationEntry {
                            conversation_id: existing.conversation_id,
                            session_dir: Some(dir_guard),
                            prefix_fingerprint: fp,
                            synced_messages: request.messages.len() + 1,
                            last_used_seq: 0,
                        },
                    );
                    return Ok(resp);
                }
                Err(err) if is_quota_or_rate_limit_error(&err) => return Err(err),
                Err(err) => {
                    tracing::debug!(
                        model = %self.display_name,
                        session_id = %existing.conversation_id,
                        error = %err,
                        "pi CLI session resume failed; retrying with fresh session"
                    );
                    tracker.remove(&key);
                }
            }
        }

        let user_prompt = render_cli_conversation_prompt(&request, false);
        let should_persist = !request.tools.is_empty() || request.messages.len() > 1;
        let fresh_session = if should_persist {
            TempSessionDirGuard::create("anvil-pi-ctrl")
                .ok()
                .map(|g| (Arc::new(g), uuid::Uuid::new_v4().to_string()))
        } else {
            None
        };
        let session_ref = fresh_session
            .as_ref()
            .map(|(g, sid)| (g.path(), sid.as_str()));
        let resp = self
            .run_pi_once(
                &sys_prompt,
                &user_prompt,
                session_ref,
                &request.tools,
                expect_json_schema,
            )
            .await?;
        if let Some((dir_guard, sid)) = fresh_session {
            tracker.upsert(
                key,
                CliConversationEntry {
                    conversation_id: sid,
                    session_dir: Some(dir_guard),
                    prefix_fingerprint: fp,
                    synced_messages: request.messages.len() + 1,
                    last_used_seq: 0,
                },
            );
        }
        Ok(resp)
    }
}

pub fn parse_pi_json_events(stdout: &str) -> (String, Option<Usage>, u64, Option<String>) {
    let mut final_text = String::new();
    let mut usage: Option<Usage> = None;
    let mut cached: u64 = 0;
    let mut err_msg: Option<String> = None;

    for line in stdout.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(ev) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let extract_assistant = |msg: &Value| -> (String, Option<Usage>, u64, Option<String>) {
            let mut text = String::new();
            if let Some(arr) = msg.get("content").and_then(Value::as_array) {
                for block in arr {
                    if block.get("type").and_then(Value::as_str) == Some("text")
                        && let Some(t) = block.get("text").and_then(Value::as_str)
                    {
                        text.push_str(t);
                    }
                }
            }
            let u = msg.get("usage");
            let parsed_usage = u.map(|u| {
                let input = u.get("input").and_then(Value::as_u64).unwrap_or(0);
                let cache_read = u.get("cacheRead").and_then(Value::as_u64).unwrap_or(0);
                let cache_write = u.get("cacheWrite").and_then(Value::as_u64).unwrap_or(0);
                let output = u.get("output").and_then(Value::as_u64).unwrap_or(0);
                let total_in = input.saturating_add(cache_read).saturating_add(cache_write);
                (
                    Usage {
                        input_tokens: total_in,
                        output_tokens: output,
                    },
                    cache_read,
                )
            });
            let error = msg
                .get("errorMessage")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            match parsed_usage {
                Some((us, c)) => (text, Some(us), c, error),
                None => (text, None, 0, error),
            }
        };

        match ev.get("type").and_then(Value::as_str) {
            Some("message_end") => {
                if let Some(msg) = ev.get("message")
                    && msg.get("role").and_then(Value::as_str) == Some("assistant")
                {
                    let (t, u, c, e) = extract_assistant(msg);
                    if !t.is_empty() {
                        final_text = t;
                    }
                    if u.is_some() {
                        usage = u;
                        cached = c;
                    }
                    if e.is_some() {
                        err_msg = e;
                    }
                }
            }
            Some("agent_end") => {
                if let Some(msgs) = ev.get("messages").and_then(Value::as_array) {
                    for msg in msgs.iter().rev() {
                        if msg.get("role").and_then(Value::as_str) == Some("assistant") {
                            let (t, u, c, e) = extract_assistant(msg);
                            if !t.is_empty() {
                                final_text = t;
                            }
                            if u.is_some() {
                                usage = u;
                                cached = c;
                            }
                            if e.is_some() {
                                err_msg = e;
                            }
                            break;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    (final_text, usage, cached, err_msg)
}

// ============================================================================
// 4. Official Signed-In Antigravity `agy` CLI Model (`agy/<model>`)
//    Powers both `google-ai-ultra` (Gemini) and `antigravity-3p` (Claude 5.5)
// ============================================================================

#[derive(Clone)]
pub struct AgyCliModel {
    agy_bin: PathBuf,
    display_name: String,
    agy_model: String,
    agy_effort: Option<String>,
    pool: &'static str,
    timeout: Duration,
    respect_exhaustion_latch: bool,
}

impl AgyCliModel {
    fn parse_model_and_display(raw_spec: &str) -> HarnessResult<(String, Option<String>, String)> {
        let trimmed = raw_spec.trim();
        let raw_after_prefix = trimmed
            .strip_prefix("agy/")
            .or_else(|| trimmed.strip_prefix("antigravity/"))
            .unwrap_or(trimmed)
            .trim();
        if raw_after_prefix.is_empty() {
            return Err(HarnessError::Config("agy model spec cannot be empty".into()));
        }
        let (agy_model, agy_effort) = anvil_projects::normalize_agy_model_and_effort(trimmed);
        let display_name = match &agy_effort {
            Some(e)
                if !agy_model
                    .to_ascii_lowercase()
                    .ends_with(&format!("-{}", e.to_ascii_lowercase())) =>
            {
                format!("agy/{agy_model}:{e}")
            }
            _ => format!("agy/{agy_model}"),
        };
        Ok((agy_model, agy_effort, display_name))
    }

    pub fn new(raw_spec: &str) -> HarnessResult<Self> {
        let agy_bin = resolve_cli_binary("ANVIL_AGY_BIN", "agy").ok_or_else(|| {
            HarnessError::Config(
                "`agy` CLI binary not found (set ANVIL_AGY_BIN or install Antigravity CLI)".into(),
            )
        })?;
        let (agy_model, agy_effort, display_name) = Self::parse_model_and_display(raw_spec)?;
        let pool = pool_for_model_spec(&display_name).unwrap_or("google-ai-ultra");
        Ok(Self {
            agy_bin,
            display_name,
            agy_model,
            agy_effort,
            pool,
            timeout: DEFAULT_CLI_TIMEOUT,
            respect_exhaustion_latch: true,
        })
    }

    pub fn with_bypass_exhaustion_latch(mut self) -> Self {
        self.respect_exhaustion_latch = false;
        self
    }

    #[cfg(test)]
    fn with_binary_for_test(agy_bin: PathBuf, raw_spec: &str) -> Self {
        let (agy_model, agy_effort, display_name) =
            Self::parse_model_and_display(raw_spec).expect("valid agy test spec");
        let pool = pool_for_model_spec(&display_name).unwrap_or("google-ai-ultra");
        Self {
            agy_bin,
            display_name,
            agy_model,
            agy_effort,
            pool,
            timeout: Duration::from_secs(30),
            respect_exhaustion_latch: false,
        }
    }

    async fn run_agy_once(
        &self,
        prompt: &str,
        conversation_id: Option<&str>,
        schema_opt: Option<&str>,
        tools: &[ToolSpec],
        expect_json_schema: bool,
    ) -> HarnessResult<(ModelResponse, Option<String>)> {
        let mut cmd = Command::new(&self.agy_bin);
        if let Some(cid) = conversation_id
            && !cid.trim().is_empty()
        {
            cmd.arg("--conversation").arg(cid);
        }
        cmd.arg("--output-format")
            .arg("stream-json")
            .arg("--input-format")
            .arg("stream-json")
            .arg("--disable-slash-commands")
            .arg("--model")
            .arg(&self.agy_model);
        if let Some(ref effort) = self.agy_effort {
            cmd.arg("--effort").arg(effort);
        }
        if let Some(schema_json) = schema_opt {
            cmd.arg("--json-schema").arg(schema_json);
        }
        // Always pass the prompt via NDJSON stdin (`--input-format stream-json`) so arbitrarily
        // large multi-turn control-plane prompts never hit Linux MAX_ARG_STRLEN or `--print` errors.
        let mut turn_line = serde_json::to_string(&json!({
            "event": "user",
            "message": { "content": prompt }
        }))
        .map_err(|e| HarnessError::Model(format!("failed encoding agy stream-json turn: {e}")))?;
        turn_line.push('\n');

        let output =
            run_cli_subprocess(&mut cmd, turn_line.into_bytes(), self.timeout, "agy CLI").await?;
        let returned_conv_id = extract_agy_conversation_id_from_stdout(&output.stdout)
            .or_else(|| conversation_id.map(str::to_string));
        let resp = parse_agy_cli_output(
            &output,
            self.pool,
            &self.agy_model,
            &self.display_name,
            tools,
            expect_json_schema,
        )?;
        Ok((resp, returned_conv_id))
    }
}

#[async_trait]
impl Model for AgyCliModel {
    fn name(&self) -> &str {
        &self.display_name
    }

    async fn complete(
        &self,
        request: ModelRequest,
        ctx: &RunContext,
    ) -> HarnessResult<ModelResponse> {
        check_provider_not_exhausted(
            self.pool,
            self.respect_exhaustion_latch,
            &format!("agy CLI ({})", self.agy_model),
        )?;
        let schema_opt: Option<String> = if !request.tools.is_empty() {
            Some(tool_envelope_json_schema().to_string())
        } else {
            request
                .metadata
                .get(META_JSON_SCHEMA)
                .and_then(|s| s.get("schema"))
                .map(|s| s.to_string())
        };
        let expect_json_schema = request.metadata.contains_key(META_JSON_SCHEMA);
        let tracker = CliConversationTracker::for_ctx(ctx);
        let key = CliConversationTracker::session_key("agy", &self.display_name, ctx.session_id());
        let fp = cli_conversation_prefix_fingerprint(&request);

        if let Some(existing) = tracker.lookup_resumable(&key, fp, request.messages.len()) {
            let delta =
                render_cli_delta_prompt(&request, existing.synced_messages, CLI_PROMPT_MAX_CHARS);
            match self
                .run_agy_once(
                    &delta,
                    Some(&existing.conversation_id),
                    schema_opt.as_deref(),
                    &request.tools,
                    expect_json_schema,
                )
                .await
            {
                Ok((resp, cid)) => {
                    if let Some(cid) = cid {
                        tracker.upsert(
                            key,
                            CliConversationEntry {
                                conversation_id: cid,
                                session_dir: None,
                                prefix_fingerprint: fp,
                                synced_messages: request.messages.len() + 1,
                                last_used_seq: 0,
                            },
                        );
                    }
                    return Ok(resp);
                }
                Err(err) if is_quota_or_rate_limit_error(&err) => return Err(err),
                Err(err) => {
                    tracing::debug!(
                        model = %self.display_name,
                        conversation_id = %existing.conversation_id,
                        error = %err,
                        "agy CLI conversation resume failed; retrying with fresh conversation"
                    );
                    tracker.remove(&key);
                }
            }
        }

        let prompt = render_cli_conversation_prompt(&request, true);
        let (resp, cid) = self
            .run_agy_once(
                &prompt,
                None,
                schema_opt.as_deref(),
                &request.tools,
                expect_json_schema,
            )
            .await?;
        if let Some(cid) = cid {
            tracker.upsert(
                key,
                CliConversationEntry {
                    conversation_id: cid,
                    session_dir: None,
                    prefix_fingerprint: fp,
                    synced_messages: request.messages.len() + 1,
                    last_used_seq: 0,
                },
            );
        }
        Ok(resp)
    }
}

fn extract_agy_conversation_id_from_stdout(stdout: &str) -> Option<String> {
    let mut found: Option<String> = None;
    for line in stdout.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if let Some(cid) = v
            .get("conversation_id")
            .or_else(|| v.pointer("/result/conversation_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            found = Some(cid.to_string());
        }
    }
    found
}

fn extract_agy_result_payload(stdout: &str) -> Option<Value> {
    // Require an explicit NDJSON `{"event":"result","result":{...}}` frame from
    // `--output-format stream-json`; never fall back to `{"event":"init"}` or other frames.
    let mut stream_result: Option<Value> = None;
    for line in stdout.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Value>(trimmed)
            && v.get("event").and_then(Value::as_str) == Some("result")
        {
            if let Some(inner) = v.get("result").filter(|r| r.is_object()) {
                stream_result = Some(inner.clone());
            } else if v.is_object() {
                stream_result = Some(v);
            }
        }
    }
    stream_result
}

fn parse_agy_cli_output(
    output: &CliSubprocessOutput,
    pool: &str,
    agy_model: &str,
    display_name: &str,
    tools: &[ToolSpec],
    expect_json_schema: bool,
) -> HarnessResult<ModelResponse> {
    let parsed = extract_agy_result_payload(&output.stdout);
    let frame_err: Option<String> = parsed.as_ref().and_then(|p| {
        let bad_status = p
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.eq_ignore_ascii_case("SUCCESS"));
        let is_error = p.get("is_error").and_then(Value::as_bool).unwrap_or(false);
        let err_text = p
            .get("error")
            .or_else(|| p.get("message"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if bad_status || is_error {
            Some(err_text.unwrap_or_else(|| "agy CLI failed".to_string()))
        } else {
            err_text
        }
    });

    if !output.status.success() {
        return Err(format_and_record_cli_provider_error(
            pool,
            &format!(
                "agy CLI ({agy_model}) exited with {}",
                describe_exit_status(output.status)
            ),
            frame_err.as_deref(),
            &output.stderr,
            &output.stdout,
        ));
    }

    let Some(parsed) = parsed else {
        return Err(format_and_record_cli_provider_error(
            pool,
            &format!(
                "agy CLI ({agy_model}) returned no result frame (status {})",
                describe_exit_status(output.status)
            ),
            None,
            &output.stderr,
            &output.stdout,
        ));
    };

    if let Some(err) = frame_err {
        return Err(format_and_record_cli_provider_error(
            pool,
            &format!("agy CLI ({agy_model})"),
            Some(&err),
            &output.stderr,
            &output.stdout,
        ));
    }

    let response_text = parsed
        .get("structured_output")
        .filter(|v| v.is_object())
        .and_then(|v| serde_json::to_string(v).ok())
        .or_else(|| {
            parsed
                .get("response")
                .or_else(|| parsed.get("text"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();
    if response_text.trim().is_empty() {
        return Err(format_and_record_cli_provider_error(
            pool,
            &format!("agy CLI ({agy_model}) returned empty result"),
            None,
            &output.stderr,
            &output.stdout,
        ));
    }
    clear_provider_quota_exhausted(pool);
    let (usage, cached) = match parsed.get("usage") {
        Some(u) => {
            let raw_in = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
            let cache_create = u
                .get("cache_creation_input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let output_tokens = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
            let raw_cached = u
                .get("cache_read_tokens")
                .or_else(|| u.get("cache_read_input_tokens"))
                .or_else(|| u.get("cached_input_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let total_reported = u.get("total_tokens").and_then(Value::as_u64).unwrap_or(0);
            // `agy` CLI reports `input_tokens` separately from `cache_read_tokens` (uncached vs cached).
            let input_already_includes_cached = raw_cached > 0
                && raw_in >= raw_cached
                && total_reported > 0
                && total_reported
                    <= raw_in
                        .saturating_add(output_tokens)
                        .saturating_add(cache_create)
                        .saturating_add(64);
            let total_input = if input_already_includes_cached {
                raw_in.saturating_add(cache_create)
            } else {
                raw_in.saturating_add(cache_create).saturating_add(raw_cached)
            };
            let cached = raw_cached.min(total_input);
            (
                Some(Usage {
                    input_tokens: total_input,
                    output_tokens,
                }),
                cached,
            )
        }
        None => (None, 0),
    };
    Ok(parse_cli_model_response(
        &response_text,
        tools,
        expect_json_schema,
        display_name,
        usage,
        cached,
    ))
}

// ============================================================================
// 5. Official Signed-In Claude Code CLI Model (`claude-cli/<model>`)
// ============================================================================

#[derive(Clone)]
pub struct ClaudeCliModel {
    claude_bin: PathBuf,
    display_name: String,
    claude_model: String,
    claude_effort: Option<String>,
    timeout: Duration,
    respect_exhaustion_latch: bool,
}

impl ClaudeCliModel {
    fn parse_model_and_display(raw_spec: &str) -> HarnessResult<(String, Option<String>, String)> {
        let trimmed = raw_spec.trim();
        let raw_after_prefix = trimmed
            .strip_prefix("claude-cli/")
            .or_else(|| trimmed.strip_prefix("claude/"))
            .unwrap_or(trimmed)
            .trim();
        if raw_after_prefix.is_empty() {
            return Err(HarnessError::Config(
                "claude-cli model spec cannot be empty".into(),
            ));
        }
        let (claude_model, claude_effort) =
            anvil_projects::normalize_claude_model_and_effort(trimmed);
        let display_name = match &claude_effort {
            Some(e) => format!("claude-cli/{claude_model}:{e}"),
            None => format!("claude-cli/{claude_model}"),
        };
        Ok((claude_model, claude_effort, display_name))
    }

    pub fn new(raw_spec: &str) -> HarnessResult<Self> {
        let claude_bin = resolve_cli_binary("ANVIL_CLAUDE_BIN", "claude").ok_or_else(|| {
            HarnessError::Config("`claude` CLI binary not found (set ANVIL_CLAUDE_BIN)".into())
        })?;
        let (claude_model, claude_effort, display_name) = Self::parse_model_and_display(raw_spec)?;
        Ok(Self {
            claude_bin,
            display_name,
            claude_model,
            claude_effort,
            timeout: DEFAULT_CLI_TIMEOUT,
            respect_exhaustion_latch: true,
        })
    }

    pub fn with_bypass_exhaustion_latch(mut self) -> Self {
        self.respect_exhaustion_latch = false;
        self
    }

    #[cfg(test)]
    fn with_binary_for_test(claude_bin: PathBuf, raw_spec: &str) -> Self {
        let (claude_model, claude_effort, display_name) =
            Self::parse_model_and_display(raw_spec).expect("valid claude-cli test spec");
        Self {
            claude_bin,
            display_name,
            claude_model,
            claude_effort,
            timeout: Duration::from_secs(30),
            respect_exhaustion_latch: false,
        }
    }

    async fn run_claude_once(
        &self,
        sys_prompt: &str,
        user_prompt: &str,
        resume_session_id: Option<&str>,
        persist_session: bool,
        tools: &[ToolSpec],
        expect_json_schema: bool,
    ) -> HarnessResult<(ModelResponse, Option<String>)> {
        let mut cmd = Command::new(&self.claude_bin);
        cmd.arg("-p")
            .arg("--output-format")
            .arg("json")
            .arg("--tools")
            .arg("")
            .arg("--strict-mcp-config")
            .arg("--model")
            .arg(&self.claude_model);
        if let Some(ref effort) = self.claude_effort {
            cmd.arg("--effort").arg(effort);
        }
        if let Some(sid) = resume_session_id
            && !sid.trim().is_empty()
        {
            // Resuming reuses the Turn-1 system prompt verbatim so Anthropic hits ~99% cache.
            cmd.arg("--resume").arg(sid);
        } else {
            if !persist_session {
                cmd.arg("--no-session-persistence");
            }
            cmd.arg("--system-prompt").arg(if sys_prompt.trim().is_empty() {
                "You are a concise, precise Anvil Agents control-plane assistant."
            } else {
                sys_prompt
            });
        }
        let output = run_cli_subprocess(
            &mut cmd,
            user_prompt.as_bytes().to_vec(),
            self.timeout,
            "claude CLI",
        )
        .await?;

        let parsed = extract_json_objects_from_text(&output.stdout)
            .into_iter()
            .rev()
            .find(|v| {
                v.get("type").and_then(Value::as_str) == Some("result")
                    || (v.get("type").and_then(Value::as_str) != Some("system")
                        && (v.get("result").is_some()
                            || v.get("is_error").is_some()
                            || v.get("structured_output").is_some()))
            });
        let frame_err: Option<String> = parsed.as_ref().and_then(|p| {
            if p.get("is_error").and_then(Value::as_bool).unwrap_or(false) {
                Some(
                    p.get("result")
                        .or_else(|| p.get("error"))
                        .or_else(|| p.get("message"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("claude CLI error")
                        .to_string(),
                )
            } else {
                None
            }
        });

        if !output.status.success() {
            return Err(format_and_record_cli_provider_error(
                "anthropic-claude",
                &format!(
                    "claude CLI ({}) exited with {}",
                    self.claude_model,
                    describe_exit_status(output.status)
                ),
                frame_err.as_deref(),
                &output.stderr,
                &output.stdout,
            ));
        }
        let Some(parsed) = parsed else {
            return Err(format_and_record_cli_provider_error(
                "anthropic-claude",
                &format!(
                    "claude CLI ({}) returned no result JSON (status {})",
                    self.claude_model,
                    describe_exit_status(output.status)
                ),
                None,
                &output.stderr,
                &output.stdout,
            ));
        };
        if let Some(err) = frame_err {
            return Err(format_and_record_cli_provider_error(
                "anthropic-claude",
                &format!("claude CLI ({})", self.claude_model),
                Some(&err),
                &output.stderr,
                &output.stdout,
            ));
        }
        let returned_session_id = parsed
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| resume_session_id.map(str::to_string));
        let result_text = parsed
            .get("structured_output")
            .filter(|v| v.is_object())
            .and_then(|v| serde_json::to_string(v).ok())
            .or_else(|| {
                parsed
                    .get("result")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_default();
        if result_text.trim().is_empty() {
            return Err(format_and_record_cli_provider_error(
                "anthropic-claude",
                &format!("claude CLI ({}) returned empty result", self.claude_model),
                None,
                &output.stderr,
                &output.stdout,
            ));
        }
        clear_provider_quota_exhausted("anthropic-claude");
        let (usage, cached) = match parsed.get("usage") {
            Some(u) => {
                let raw_in = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                let cache_create = u
                    .get("cache_creation_input_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let cache_read = u
                    .get("cache_read_input_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let out_tok = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
                let total_in = raw_in
                    .saturating_add(cache_create)
                    .saturating_add(cache_read);
                (
                    Some(Usage {
                        input_tokens: total_in,
                        output_tokens: out_tok,
                    }),
                    cache_read,
                )
            }
            None => (None, 0),
        };
        let resp = parse_cli_model_response(
            &result_text,
            tools,
            expect_json_schema,
            &self.display_name,
            usage,
            cached,
        );
        Ok((resp, returned_session_id))
    }
}

#[async_trait]
impl Model for ClaudeCliModel {
    fn name(&self) -> &str {
        &self.display_name
    }

    async fn complete(
        &self,
        request: ModelRequest,
        ctx: &RunContext,
    ) -> HarnessResult<ModelResponse> {
        check_provider_not_exhausted(
            "anthropic-claude",
            self.respect_exhaustion_latch,
            &format!("claude CLI ({})", self.claude_model),
        )?;
        let sys_prompt = render_cli_system_prompt(&request);
        let expect_json_schema = request.metadata.contains_key(META_JSON_SCHEMA);
        let tracker = CliConversationTracker::for_ctx(ctx);
        let key = CliConversationTracker::session_key("claude", &self.display_name, ctx.session_id());
        let fp = cli_conversation_prefix_fingerprint(&request);

        if let Some(existing) = tracker.lookup_resumable(&key, fp, request.messages.len()) {
            let delta =
                render_cli_delta_prompt(&request, existing.synced_messages, CLI_PROMPT_MAX_CHARS);
            match self
                .run_claude_once(
                    &sys_prompt,
                    &delta,
                    Some(&existing.conversation_id),
                    true,
                    &request.tools,
                    expect_json_schema,
                )
                .await
            {
                Ok((resp, sid)) => {
                    if let Some(sid) = sid {
                        tracker.upsert(
                            key,
                            CliConversationEntry {
                                conversation_id: sid,
                                session_dir: None,
                                prefix_fingerprint: fp,
                                synced_messages: request.messages.len() + 1,
                                last_used_seq: 0,
                            },
                        );
                    }
                    return Ok(resp);
                }
                Err(err) if is_quota_or_rate_limit_error(&err) => return Err(err),
                Err(err) => {
                    tracing::debug!(
                        model = %self.display_name,
                        session_id = %existing.conversation_id,
                        error = %err,
                        "claude CLI session resume failed; retrying with fresh session"
                    );
                    tracker.remove(&key);
                }
            }
        }

        let user_prompt = render_cli_conversation_prompt(&request, false);
        let persist_session = !request.tools.is_empty() || request.messages.len() > 1;
        let (resp, sid) = self
            .run_claude_once(
                &sys_prompt,
                &user_prompt,
                None,
                persist_session,
                &request.tools,
                expect_json_schema,
            )
            .await?;
        if persist_session && let Some(sid) = sid {
            tracker.upsert(
                key,
                CliConversationEntry {
                    conversation_id: sid,
                    session_dir: None,
                    prefix_fingerprint: fp,
                    synced_messages: request.messages.len() + 1,
                    last_used_seq: 0,
                },
            );
        }
        Ok(resp)
    }
}

// ============================================================================
// 6. Native Google Gemini Developer HTTP API (`gemini/<model>`)
// ============================================================================

#[derive(Clone)]
pub struct GeminiHttpModel {
    client: Client,
    api_key: String,
    base_url: String,
    display_name: String,
    wire_model: String,
    respect_exhaustion_latch: bool,
}

impl GeminiHttpModel {
    pub fn new(api_key: impl Into<String>, raw_spec: &str) -> HarnessResult<Self> {
        let wire_model = raw_spec
            .trim()
            .strip_prefix("gemini/")
            .unwrap_or(raw_spec.trim())
            .trim()
            .to_string();
        if wire_model.is_empty() {
            return Err(HarnessError::Config("Gemini model cannot be empty".into()));
        }
        let base_url = read_secret_setting("GEMINI_API_BASE_URL")
            .unwrap_or_else(|| DEFAULT_GEMINI_API_BASE.to_string());
        Ok(Self {
            client: build_http_client()?,
            api_key: api_key.into(),
            base_url,
            display_name: format!("gemini/{wire_model}"),
            wire_model,
            respect_exhaustion_latch: true,
        })
    }

    pub fn with_bypass_exhaustion_latch(mut self) -> Self {
        self.respect_exhaustion_latch = false;
        self
    }
}

#[async_trait]
impl Model for GeminiHttpModel {
    fn name(&self) -> &str {
        &self.display_name
    }

    async fn complete(
        &self,
        request: ModelRequest,
        _ctx: &RunContext,
    ) -> HarnessResult<ModelResponse> {
        check_provider_not_exhausted(
            "google-gemini-api",
            self.respect_exhaustion_latch,
            &format!("Gemini API ({})", self.wire_model),
        )?;
        let mut contents: Vec<Value> = Vec::new();
        for msg in &request.messages {
            match msg.role {
                Role::System => {
                    contents.push(json!({
                        "role": "user",
                        "parts": [{"text": format!("[System]\n{}", msg.content)}]
                    }));
                }
                Role::User => {
                    contents.push(json!({
                        "role": "user",
                        "parts": [{"text": msg.content}]
                    }));
                }
                Role::Assistant => {
                    let mut parts: Vec<Value> = Vec::new();
                    if !msg.content.is_empty() {
                        parts.push(json!({"text": msg.content}));
                    }
                    for c in &msg.tool_calls {
                        parts.push(json!({
                            "functionCall": { "name": c.name, "args": c.arguments }
                        }));
                    }
                    if !parts.is_empty() {
                        contents.push(json!({"role": "model", "parts": parts}));
                    }
                }
                Role::Tool => {
                    let name = msg.name.as_deref().unwrap_or("tool");
                    let resp_obj = serde_json::from_str::<Value>(&msg.content)
                        .unwrap_or_else(|_| json!({ "result": msg.content }));
                    let resp_map = if resp_obj.is_object() {
                        resp_obj
                    } else {
                        json!({ "result": resp_obj })
                    };
                    let part = json!({
                        "functionResponse": {
                            "name": name,
                            "response": resp_map
                        }
                    });
                    if let Some(last) = contents.last_mut()
                        && last.get("role").and_then(Value::as_str) == Some("user")
                        && let Some(parts) = last.get_mut("parts").and_then(Value::as_array_mut)
                    {
                        parts.push(part);
                    } else {
                        contents.push(json!({
                            "role": "user",
                            "parts": [part]
                        }));
                    }
                }
            }
        }

        let mut body = json!({ "contents": contents });
        if let Some(obj) = body.as_object_mut() {
            if let Some(sys) = &request.system_prompt
                && !sys.trim().is_empty()
            {
                obj.insert(
                    "systemInstruction".into(),
                    json!({ "parts": [{ "text": sys }] }),
                );
            }
            if !request.tools.is_empty() {
                let decls: Vec<Value> = request
                    .tools
                    .iter()
                    .map(|t| {
                        json!({
                            "name": t.name,
                            "description": t.description,
                            "parameters": sanitize_gemini_schema(&t.parameters),
                        })
                    })
                    .collect();
                obj.insert("tools".into(), json!([{ "functionDeclarations": decls }]));
            }
            if request.metadata.contains_key(META_JSON_SCHEMA) {
                obj.insert(
                    "generationConfig".into(),
                    json!({ "responseMimeType": "application/json" }),
                );
            }
        }

        let url = format!(
            "{}/models/{}:generateContent",
            self.base_url.trim_end_matches('/'),
            self.wire_model
        );
        let resp = self
            .client
            .post(&url)
            .header("x-goog-api-key", &self.api_key)
            .json(&body)
            .send()
            .await
            .map_err(|e| HarnessError::Model(format!("Gemini HTTP request failed: {e}")))?;
        let status = resp.status();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| HarnessError::Model(format!("Gemini response read failed: {e}")))?;
        if !status.is_success() {
            let detail = format!("HTTP {}: {}", status.as_u16(), sanitize_error_snippet(&bytes));
            return Err(format_and_record_provider_error(
                "google-gemini-api",
                &format!("Gemini API ({})", self.wire_model),
                &detail,
            ));
        }
        clear_provider_quota_exhausted("google-gemini-api");
        let parsed: Value = serde_json::from_slice(&bytes)
            .map_err(|e| HarnessError::Model(format!("Gemini invalid JSON: {e}")))?;

        let mut text_parts = Vec::new();
        let mut tool_calls = Vec::new();
        if let Some(parts) = parsed
            .pointer("/candidates/0/content/parts")
            .and_then(Value::as_array)
        {
            for (idx, p) in parts.iter().enumerate() {
                if let Some(t) = p.get("text").and_then(Value::as_str) {
                    text_parts.push(t.to_string());
                }
                if let Some(fc) = p.get("functionCall")
                    && let Some(name) = fc.get("name").and_then(Value::as_str)
                {
                    let args = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                    tool_calls.push(ToolCall::new(format!("gem_call_{idx}"), name, args));
                }
            }
        }
        let (usage, cached) = match parsed.get("usageMetadata") {
            Some(u) => {
                let input = u
                    .get("promptTokenCount")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let output = u
                    .get("candidatesTokenCount")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let cached = u
                    .get("cachedContentTokenCount")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
                    .min(input);
                (
                    Some(Usage {
                        input_tokens: input,
                        output_tokens: output,
                    }),
                    cached,
                )
            }
            None => (None, 0),
        };
        let text = text_parts.join("\n");
        let mut message = if tool_calls.is_empty() {
            Message::assistant(text)
        } else {
            Message::assistant_with_tool_calls(text, tool_calls)
        };
        message = message
            .with_metadata(META_RESPONSE_MODEL, Value::String(self.display_name.clone()))
            .with_metadata(META_CACHED_INPUT_TOKENS, Value::from(cached));
        let stop_reason = if message.tool_calls.is_empty() {
            StopReason::EndTurn
        } else {
            StopReason::ToolUse
        };
        Ok(ModelResponse {
            message,
            stop_reason,
            usage,
        })
    }
}

/// Strip JSON Schema keywords unsupported by Gemini's OpenAPI-subset `functionDeclarations` schema.
fn sanitize_gemini_schema(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                if matches!(k.as_str(), "additionalProperties" | "$schema" | "default") {
                    continue;
                }
                if k == "type"
                    && let Some(arr) = v.as_array()
                {
                    let primary = arr
                        .iter()
                        .filter_map(Value::as_str)
                        .find(|t| *t != "null")
                        .unwrap_or("string");
                    out.insert(k.clone(), Value::String(primary.to_string()));
                    continue;
                }
                out.insert(k.clone(), sanitize_gemini_schema(v));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(sanitize_gemini_schema).collect()),
        other => other.clone(),
    }
}

// ============================================================================
// 7. Native Anthropic Messages HTTP API (`anthropic/<model>`)
// ============================================================================

#[derive(Clone)]
pub struct AnthropicHttpModel {
    client: Client,
    api_key: String,
    endpoint: String,
    display_name: String,
    wire_model: String,
    respect_exhaustion_latch: bool,
}

impl AnthropicHttpModel {
    pub fn new(api_key: impl Into<String>, raw_spec: &str) -> HarnessResult<Self> {
        let wire_model = raw_spec
            .trim()
            .strip_prefix("anthropic/")
            .unwrap_or(raw_spec.trim())
            .trim()
            .to_string();
        if wire_model.is_empty() {
            return Err(HarnessError::Config(
                "Anthropic model cannot be empty".into(),
            ));
        }
        let endpoint = read_secret_setting("ANTHROPIC_MESSAGES_URL")
            .unwrap_or_else(|| DEFAULT_ANTHROPIC_MESSAGES_URL.to_string());
        Ok(Self {
            client: build_http_client()?,
            api_key: api_key.into(),
            endpoint,
            display_name: format!("anthropic/{wire_model}"),
            wire_model,
            respect_exhaustion_latch: true,
        })
    }

    pub fn with_bypass_exhaustion_latch(mut self) -> Self {
        self.respect_exhaustion_latch = false;
        self
    }
}

#[async_trait]
impl Model for AnthropicHttpModel {
    fn name(&self) -> &str {
        &self.display_name
    }

    async fn complete(
        &self,
        request: ModelRequest,
        _ctx: &RunContext,
    ) -> HarnessResult<ModelResponse> {
        check_provider_not_exhausted(
            "anthropic-api",
            self.respect_exhaustion_latch,
            &format!("Anthropic API ({})", self.wire_model),
        )?;
        let mut messages: Vec<Value> = Vec::new();
        for msg in &request.messages {
            match msg.role {
                Role::System | Role::User => {
                    messages.push(json!({ "role": "user", "content": msg.content }));
                }
                Role::Assistant => {
                    let mut blocks = Vec::new();
                    if !msg.content.is_empty() {
                        blocks.push(json!({ "type": "text", "text": msg.content }));
                    }
                    for c in &msg.tool_calls {
                        blocks.push(json!({
                            "type": "tool_use",
                            "id": c.id,
                            "name": c.name,
                            "input": c.arguments
                        }));
                    }
                    if !blocks.is_empty() {
                        messages.push(json!({ "role": "assistant", "content": blocks }));
                    }
                }
                Role::Tool => {
                    let id = msg.tool_call_id.as_deref().unwrap_or("call_0");
                    let block = json!({
                        "type": "tool_result",
                        "tool_use_id": id,
                        "content": msg.content,
                        "is_error": msg.is_error
                    });
                    if let Some(last) = messages.last_mut()
                        && last.get("role").and_then(Value::as_str) == Some("user")
                        && let Some(blocks) = last.get_mut("content").and_then(Value::as_array_mut)
                    {
                        blocks.push(block);
                    } else {
                        messages.push(json!({
                            "role": "user",
                            "content": [block]
                        }));
                    }
                }
            }
        }
        // Attach a rolling ephemeral cache breakpoint to the last user/tool turn so multi-turn
        // Anthropic API runs read all prior turns from prompt cache (within Anthropic's 4-breakpoint cap).
        apply_anthropic_rolling_cache_breakpoint(&mut messages);

        let mut body = json!({
            "model": self.wire_model,
            "max_tokens": 8192,
            "messages": messages,
        });
        if let Some(obj) = body.as_object_mut() {
            if let Some(sys) = &request.system_prompt
                && !sys.trim().is_empty()
            {
                obj.insert(
                    "system".into(),
                    json!([{
                        "type": "text",
                        "text": sys,
                        "cache_control": { "type": "ephemeral" }
                    }]),
                );
            }
            if !request.tools.is_empty() {
                let len = request.tools.len();
                let tools: Vec<Value> = request
                    .tools
                    .iter()
                    .enumerate()
                    .map(|(i, t)| {
                        let mut spec = json!({
                            "name": t.name,
                            "description": t.description,
                            "input_schema": t.parameters
                        });
                        if i + 1 == len
                            && let Some(m) = spec.as_object_mut()
                        {
                            m.insert("cache_control".into(), json!({ "type": "ephemeral" }));
                        }
                        spec
                    })
                    .collect();
                obj.insert("tools".into(), Value::Array(tools));
            }
        }

        let resp = self
            .client
            .post(&self.endpoint)
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", "2023-06-01")
            .json(&body)
            .send()
            .await
            .map_err(|e| HarnessError::Model(format!("Anthropic request failed: {e}")))?;
        let status = resp.status();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| HarnessError::Model(format!("Anthropic response read failed: {e}")))?;
        if !status.is_success() {
            let detail = format!("HTTP {}: {}", status.as_u16(), sanitize_error_snippet(&bytes));
            return Err(format_and_record_provider_error(
                "anthropic-api",
                &format!("Anthropic API ({})", self.wire_model),
                &detail,
            ));
        }
        clear_provider_quota_exhausted("anthropic-api");
        let parsed: Value = serde_json::from_slice(&bytes)
            .map_err(|e| HarnessError::Model(format!("Anthropic invalid JSON: {e}")))?;

        let mut text_parts = Vec::new();
        let mut tool_calls = Vec::new();
        if let Some(blocks) = parsed.get("content").and_then(Value::as_array) {
            for b in blocks {
                match b.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(t) = b.get("text").and_then(Value::as_str) {
                            text_parts.push(t.to_string());
                        }
                    }
                    Some("tool_use") => {
                        if let Some(name) = b.get("name").and_then(Value::as_str) {
                            let id = b
                                .get("id")
                                .and_then(Value::as_str)
                                .unwrap_or("ant_call")
                                .to_string();
                            let input = b.get("input").cloned().unwrap_or_else(|| json!({}));
                            tool_calls.push(ToolCall::new(id, name, input));
                        }
                    }
                    _ => {}
                }
            }
        }
        let (usage, cached) = match parsed.get("usage") {
            Some(u) => {
                let raw_in = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                let cache_create = u
                    .get("cache_creation_input_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let cache_read = u
                    .get("cache_read_input_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let out_tok = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
                let total_in = raw_in
                    .saturating_add(cache_create)
                    .saturating_add(cache_read);
                (
                    Some(Usage {
                        input_tokens: total_in,
                        output_tokens: out_tok,
                    }),
                    cache_read,
                )
            }
            None => (None, 0),
        };
        let text = text_parts.join("\n");
        let mut message = if tool_calls.is_empty() {
            Message::assistant(text)
        } else {
            Message::assistant_with_tool_calls(text, tool_calls)
        };
        message = message
            .with_metadata(META_RESPONSE_MODEL, Value::String(self.display_name.clone()))
            .with_metadata(META_CACHED_INPUT_TOKENS, Value::from(cached));
        let stop_reason = if message.tool_calls.is_empty() {
            StopReason::EndTurn
        } else {
            StopReason::ToolUse
        };
        Ok(ModelResponse {
            message,
            stop_reason,
            usage,
        })
    }
}

fn apply_anthropic_rolling_cache_breakpoint(messages: &mut [Value]) {
    let Some(last_user) = messages
        .iter_mut()
        .rev()
        .find(|m| m.get("role").and_then(Value::as_str) == Some("user"))
    else {
        return;
    };
    let Some(obj) = last_user.as_object_mut() else {
        return;
    };
    match obj.get_mut("content") {
        Some(Value::Array(blocks)) => {
            if let Some(last_block) = blocks.last_mut().and_then(Value::as_object_mut) {
                last_block.insert("cache_control".into(), json!({ "type": "ephemeral" }));
            }
        }
        Some(Value::String(text)) if !text.is_empty() => {
            let owned = std::mem::take(text);
            obj.insert(
                "content".into(),
                json!([{
                    "type": "text",
                    "text": owned,
                    "cache_control": { "type": "ephemeral" }
                }]),
            );
        }
        _ => {}
    }
}

fn build_http_client() -> HarnessResult<Client> {
    Client::builder()
        .redirect(redirect::Policy::none())
        .timeout(DEFAULT_HTTP_TIMEOUT)
        .build()
        .map_err(|e| HarnessError::Model(format!("failed to build HTTP client: {e}")))
}

fn sanitize_error_snippet(bytes: &[u8]) -> String {
    let raw = String::from_utf8_lossy(bytes);
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(260)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_reasoning_effort_extracts_suffixes_cleanly() {
        assert_eq!(
            split_model_reasoning_effort("gpt-6.3-astra:xhigh"),
            ("gpt-6.3-astra".into(), Some("xhigh".into()))
        );
        assert_eq!(
            split_model_reasoning_effort("gpt-6.3-astra"),
            ("gpt-6.3-astra".into(), None)
        );
        assert_eq!(
            split_model_reasoning_effort("qwen2.5-coder:7b"),
            ("qwen2.5-coder:7b".into(), None)
        );
    }

    #[test]
    fn parse_tool_envelope_handles_tool_calls_and_final_answers() {
        let tools = vec![ToolSpec::new(
            "inspect_quota_pacing",
            "Inspect quotas",
            json!({"type":"object"}),
        )];
        let tc = parse_tool_envelope_response(
            r#"```json
            {"type":"tool_calls","content":"checking","tool_calls":[{"id":"c1","name":"inspect_quota_pacing","arguments":{}}]}
            ```"#,
            &tools,
            "pi/google-ai-ultra/gemini-4-neon",
            Some(Usage {
                input_tokens: 1200,
                output_tokens: 45,
            }),
            900,
        );
        assert_eq!(tc.stop_reason, StopReason::ToolUse);
        assert_eq!(tc.message.tool_calls.len(), 1);
        assert_eq!(tc.message.tool_calls[0].name, "inspect_quota_pacing");
        assert_eq!(response_cached_input_tokens(&tc.message), 900);

        let fin = parse_tool_envelope_response(
            r#"{"type":"final","content":"All clear."}"#,
            &tools,
            "agy/claude-sonnet-5-5-high",
            None,
            0,
        );
        assert_eq!(fin.stop_reason, StopReason::EndTurn);
        assert_eq!(fin.message.content, "All clear.");
    }

    #[test]
    fn parse_cli_response_handles_agy_duplicated_json_schema_tool_calls_final_and_strict_json() {
        let tools = vec![
            ToolSpec::new(
                "prove_model_for_role",
                "Prove model",
                json!({"type":"object"}),
            ),
            ToolSpec::new(
                "stage_quota_dispatch",
                "Stage dispatch",
                json!({"type":"object"}),
            ),
        ];

        // Exact real shape produced by `agy --output-format json --json-schema <schema>`:
        // line 1 = raw assistant JSON text, line 2 = canonicalized sorted-key JSON output.
        let agy_dup_tool_calls = concat!(
            r#"{"type":"tool_calls","content":"Proving candidate first.","tool_calls":[{"id":"call_1","name":"prove_model_for_role","arguments":{"model_id":"pi/google-ai-ultra/gemini-4-neon","target_role":"project_manager"}}]}"#,
            "\n",
            r#"{"content":"Proving candidate first.","tool_calls":[{"arguments":{"model_id":"pi/google-ai-ultra/gemini-4-neon","target_role":"project_manager"},"id":"call_1","name":"prove_model_for_role"}],"type":"tool_calls"}"#,
        );
        let parsed = parse_tool_envelope_response(
            agy_dup_tool_calls,
            &tools,
            "agy/claude-sonnet-5-5-high",
            None,
            0,
        );
        assert_eq!(parsed.stop_reason, StopReason::ToolUse);
        assert_eq!(parsed.message.tool_calls.len(), 1);
        assert_eq!(parsed.message.tool_calls[0].name, "prove_model_for_role");
        assert_eq!(
            parsed.message.tool_calls[0].arguments["model_id"],
            "pi/google-ai-ultra/gemini-4-neon"
        );

        // Duplicated `"type": "final"` response must unwrap cleanly to plain text.
        let agy_dup_final = concat!(
            r#"{"type":"final","content":"Dispatched wi-39 cleanly."}"#,
            "\n",
            r#"{"content":"Dispatched wi-39 cleanly.","type":"final"}"#,
        );
        let fin = parse_tool_envelope_response(
            agy_dup_final,
            &tools,
            "agy/claude-sonnet-5-5-high",
            None,
            0,
        );
        assert_eq!(fin.stop_reason, StopReason::EndTurn);
        assert_eq!(fin.message.content, "Dispatched wi-39 cleanly.");

        // Stringified tool arguments must be parsed into a JSON object.
        let stringified_args = r#"{"type":"tool_calls","content":"testing","tool_calls":[{"id":"c1","name":"prove_model_for_role","arguments":"{\"model_id\":\"pi/google-ai-ultra/gemini-4-hydrogen\",\"target_role\":\"categorizer\"}"}]}"#;
        let parsed_str = parse_tool_envelope_response(
            stringified_args,
            &tools,
            "pi/google-ai-ultra/gemini-4-neon",
            None,
            0,
        );
        assert_eq!(parsed_str.stop_reason, StopReason::ToolUse);
        assert_eq!(
            parsed_str.message.tool_calls[0].arguments["target_role"],
            "categorizer"
        );

        // Non-tool strict JSON schema responses (e.g. Categorizer `StrictCutBurst`) must deduplicate
        // `obj1\nobj2` into a single valid JSON object string.
        let dup_schema = concat!(
            r#"{"clauses":[{"lane":"project","project_id":"world-economy"}]}"#,
            "\n",
            r#"{"clauses":[{"lane":"project","project_id":"world-economy"}]}"#,
        );
        let schema_resp = parse_cli_model_response(
            dup_schema,
            &[],
            true,
            "agy/claude-sonnet-5-5-low",
            None,
            0,
        );
        assert_eq!(schema_resp.stop_reason, StopReason::EndTurn);
        let v: Value = serde_json::from_str(&schema_resp.message.content)
            .expect("normalized strict JSON must parse cleanly");
        assert_eq!(v["clauses"][0]["project_id"], "world-economy");
    }

    #[test]
    fn parse_pi_json_events_extracts_text_and_cached_usage() {
        let sample = r#"{"type":"turn_start"}
{"type":"agent_end","messages":[{"role":"assistant","content":[{"type":"text","text":"{\"ok\":true}"}],"usage":{"input":520,"output":6,"cacheRead":400,"cacheWrite":0}}]}"#;
        let (text, usage, cached, err) = parse_pi_json_events(sample);
        assert_eq!(text, "{\"ok\":true}");
        assert!(err.is_none());
        let u = usage.expect("usage");
        assert_eq!(u.input_tokens, 920);
        assert_eq!(u.output_tokens, 6);
        assert_eq!(cached, 400);
    }

    #[test]
    fn extract_openai_usage_captures_cached_tokens() {
        let v = json!({
            "usage": {
                "input_tokens": 12000,
                "output_tokens": 350,
                "input_tokens_details": { "cached_tokens": 9600 }
            }
        });
        let (usage, cached) = extract_openai_usage(&v);
        assert_eq!(usage.unwrap().input_tokens, 12000);
        assert_eq!(cached, 9600);
    }

    #[test]
    fn quota_exhaustion_classifier_detects_google_ultra_429_and_normalizes_for_fallback() {
        let real_pi_429 = "429 You've reached your monthly Google AI Ultra allowance in third-party apps. Switch to a Gemini API key (https://aistudio.google.com/apikey) or wait for it to reset. Learn more: https://ai.dev/connect";
        assert_eq!(
            classify_quota_exhaustion_error(real_pi_429),
            Some(ExhaustionSeverity::HardQuota)
        );
        assert_eq!(
            classify_quota_exhaustion_error("HTTP 429 Too Many Requests"),
            Some(ExhaustionSeverity::TransientRateLimit)
        );
        assert_eq!(
            classify_quota_exhaustion_error(
                "You've hit your 5-hour limit · resets 2:50pm (America/Chicago)"
            ),
            Some(ExhaustionSeverity::BurstLimit)
        );
        assert_eq!(
            classify_quota_exhaustion_error("model returned invalid JSON"),
            None
        );

        let dir = std::env::temp_dir().join(format!(
            "anvil-exhaustion-latch-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let latch_file = dir.join("provider-exhaustion.json");
        let _ = std::fs::remove_file(&latch_file);

        let t0 = 1_800_000_000u64;
        record_provider_quota_exhausted_at(
            Some(&latch_file),
            "google-ai-ultra-external",
            real_pi_429,
            ExhaustionSeverity::HardQuota,
            t0,
        );
        let rec = get_provider_quota_exhausted_at(Some(&latch_file), "google-ai-ultra-external", t0 + 60)
            .expect("active hard-quota latch must persist and be readable");
        assert_eq!(rec.severity, ExhaustionSeverity::HardQuota);
        assert!(rec.reason.contains("monthly Google AI Ultra allowance"));
        assert!(
            get_provider_quota_exhausted_at(
                Some(&latch_file),
                "google-ai-ultra-external",
                t0 + ExhaustionSeverity::HardQuota.cooldown_secs() + 5
            )
            .is_none(),
            "latch must expire cleanly after cooldown"
        );

        clear_provider_quota_exhausted_at(Some(&latch_file), "google-ai-ultra-external");
        assert!(
            get_provider_quota_exhausted_at(Some(&latch_file), "google-ai-ultra-external", t0 + 60)
                .is_none(),
            "successful call must clear exhaustion latch"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pool_mapping_identifies_all_five_subscription_pools() {
        assert_eq!(
            pool_for_model_spec("pi/google-ai-ultra/gemini-4-neon"),
            Some("google-ai-ultra-external")
        );
        assert_eq!(
            pool_for_model_spec("agy/gemini-4-neon-xhigh"),
            Some("google-ai-ultra")
        );
        assert_eq!(
            pool_for_model_spec("agy/claude-opus-5-6-high"),
            Some("antigravity-3p")
        );
        assert_eq!(
            pool_for_model_spec("agy/claude-opus-5-5-high"),
            Some("antigravity-3p")
        );
        assert_eq!(
            pool_for_model_spec("claude-cli/opus"),
            Some("anthropic-claude")
        );
        assert_eq!(
            pool_for_model_spec("codex/gpt-6.3-astra:xhigh"),
            Some("openai-codex")
        );
        assert_eq!(
            pool_for_harness_and_model("pi", Some("google-ai-ultra/gemini-4-neon")),
            Some("google-ai-ultra-external")
        );
        assert_eq!(
            pool_for_harness_and_model("agy", Some("claude-sonnet-5-5-high")),
            Some("antigravity-3p")
        );
        assert_eq!(
            pool_for_harness_and_model("agy", Some("gemini-4-neon-xhigh")),
            Some("google-ai-ultra")
        );
        assert_eq!(
            pool_for_harness_and_model("claude", Some("claude-opus-5-6")),
            Some("anthropic-claude")
        );
        assert_eq!(
            pool_for_harness_and_model("claude", Some("claude-opus-5-5")),
            Some("anthropic-claude")
        );
    }

    #[tokio::test]
    async fn fallback_model_fails_over_on_normalized_cli_429_error() {
        use harness::prelude::{FallbackModel, FallbackTier};

        struct ExhaustedPiMock;
        #[async_trait]
        impl Model for ExhaustedPiMock {
            fn name(&self) -> &str {
                "pi/google-ai-ultra/gemini-4-neon"
            }
            async fn complete(
                &self,
                _request: ModelRequest,
                _ctx: &RunContext,
            ) -> HarnessResult<ModelResponse> {
                // Exact error normalized by `format_and_record_provider_error` for Google Ultra 429
                Err(HarnessError::Model(
                    "HTTP 429 quota exceeded (pi CLI (google-ai-ultra/gemini-4-neon) error): 429 You've reached your monthly Google AI Ultra allowance in third-party apps."
                        .into(),
                ))
            }
        }

        struct HealthyAgyMock;
        #[async_trait]
        impl Model for HealthyAgyMock {
            fn name(&self) -> &str {
                "agy/gemini-4-neon-xhigh"
            }
            async fn complete(
                &self,
                _request: ModelRequest,
                _ctx: &RunContext,
            ) -> HarnessResult<ModelResponse> {
                Ok(ModelResponse::text("rescued by agy"))
            }
        }

        let fb = FallbackModel::new(vec![
            FallbackTier::new("pi-cli", Arc::new(ExhaustedPiMock)),
            FallbackTier::new("agy-cli", Arc::new(HealthyAgyMock)),
        ])
        .unwrap();
        let harness = harness::prelude::Harness::builder(fb)
            .max_turns(1)
            .build()
            .unwrap();
        let out = harness
            .run("ping")
            .await
            .expect("FallbackModel MUST fail over immediately from normalized 429 error");
        assert_eq!(out.final_message.content, "rescued by agy");
    }

    #[tokio::test]
    async fn fallback_model_fails_over_on_normalized_cli_oauth_login_error() {
        use harness::prelude::{FallbackModel, FallbackTier};

        let raw_pi_oauth_err = "OAuth refresh failed for google-ai-ultra: Your Google AI Ultra plan sign-in is no longer valid. Run /login to sign in again.";
        let sev = classify_quota_exhaustion_error(raw_pi_oauth_err)
            .expect("must classify Pi OAuth refresh failure");
        assert_eq!(sev, ExhaustionSeverity::AuthError);
        let normalized_err = normalize_provider_failover_error(
            sev,
            "pi CLI (google-ai-ultra/gemini-4-neon:xhigh) error",
            raw_pi_oauth_err,
        );

        struct AuthBrokenPiMock {
            err_msg: String,
        }
        #[async_trait]
        impl Model for AuthBrokenPiMock {
            fn name(&self) -> &str {
                "pi/google-ai-ultra/gemini-4-neon:xhigh"
            }
            async fn complete(
                &self,
                _request: ModelRequest,
                _ctx: &RunContext,
            ) -> HarnessResult<ModelResponse> {
                Err(HarnessError::Model(self.err_msg.clone()))
            }
        }

        struct HealthyAgyMock;
        #[async_trait]
        impl Model for HealthyAgyMock {
            fn name(&self) -> &str {
                "agy/gemini-4-neon-xhigh"
            }
            async fn complete(
                &self,
                _request: ModelRequest,
                _ctx: &RunContext,
            ) -> HarnessResult<ModelResponse> {
                Ok(ModelResponse::text("rescued system_ops by agy"))
            }
        }

        let fb = FallbackModel::new(vec![
            FallbackTier::new(
                "pi-cli",
                Arc::new(AuthBrokenPiMock {
                    err_msg: normalized_err.to_string(),
                }),
            ),
            FallbackTier::new("agy-cli", Arc::new(HealthyAgyMock)),
        ])
        .unwrap();
        let harness = harness::prelude::Harness::builder(fb)
            .max_turns(1)
            .build()
            .unwrap();
        let out = harness
            .run("ping")
            .await
            .expect("FallbackModel MUST fail over immediately on normalized Pi OAuth login error");
        assert_eq!(out.final_message.content, "rescued system_ops by agy");
    }

    #[test]
    fn extract_agy_result_payload_parses_stream_json_and_structured_output() {
        let ndjson = concat!(
            r#"{"event":"init","conversation_id":"c1","init":{"model":"gemini-4-neon-xhigh"}}"#,
            "\n",
            r#"{"event":"step_update","step_update":{"state":"DONE","step_type":"agent_response","text_delta":"{\"type\":\"final\",\"content\":\"OK\"}\n"}}"#,
            "\n",
            r#"{"event":"result","result":{"status":"SUCCESS","response":"{\"type\":\"final\",\"content\":\"OK\"}\n","structured_output":{"type":"final","content":"OK"},"usage":{"input_tokens":18365,"output_tokens":198,"cache_read_tokens":12000}}}"#,
            "\n",
        );
        let payload = extract_agy_result_payload(ndjson).expect("must extract result frame");
        assert_eq!(payload["status"], "SUCCESS");
        assert_eq!(payload["structured_output"]["content"], "OK");
        assert_eq!(payload["usage"]["cache_read_tokens"], 12000);
    }

    #[test]
    fn pool_for_model_spec_maps_decisions_and_jev_variants_accurately() {
        assert_eq!(
            pool_for_model_spec("decisions/gemini-decision-2"),
            Some("google-gemini-api")
        );
        assert_eq!(
            pool_for_model_spec("gemini-decision-2"),
            Some("google-gemini-api")
        );
        assert_eq!(
            pool_for_model_spec("gemini-decision-1"),
            Some("google-gemini-api")
        );
        assert_eq!(pool_for_model_spec("jev/jev-latest"), Some("typesafe-jev"));
        assert_eq!(
            pool_for_model_spec("typesafe/jev-preview"),
            Some("typesafe-jev")
        );
        assert_eq!(pool_for_model_spec("jev-latest"), Some("typesafe-jev"));
    }

    #[test]
    fn cli_prompt_budget_compacts_older_tool_results_and_preserves_newest_turn_and_envelope() {
        let huge_old = "OLD_BLOB_".repeat(12_000); // ~108k chars
        let recent_payload = "RECENT_CRITICAL_EVIDENCE_4242";
        let req = ModelRequest {
            system_prompt: Some("You are the Project Manager.".into()),
            messages: vec![
                Message::user("Reconcile wi-25."),
                Message::assistant_with_tool_calls(
                    "Reading old entries",
                    vec![ToolCall::new("call_1", "read_thread_entries", json!({"from_seq": 1}))],
                ),
                Message::tool_result(
                    "call_1",
                    "read_thread_entries",
                    harness::prelude::ToolOutput::text(huge_old),
                ),
                Message::assistant_with_tool_calls(
                    "Reading final entry",
                    vec![ToolCall::new("call_2", "read_thread_entries", json!({"from_seq": 8680}))],
                ),
                Message::tool_result(
                    "call_2",
                    "read_thread_entries",
                    harness::prelude::ToolOutput::text(recent_payload),
                ),
            ],
            tools: vec![ToolSpec::new("read_thread_entries", "Read entries", json!({"type":"object"}))],
            metadata: Default::default(),
        };

        let rendered = render_cli_conversation_prompt_budgeted(&req, true, 12_000);
        assert!(
            rendered.chars().count() <= 12_200,
            "prompt must stay within budget, got {} chars",
            rendered.chars().count()
        );
        assert!(
            rendered.contains(recent_payload),
            "newest turn tool result MUST be preserved verbatim"
        );
        assert!(
            rendered.contains("omitted"),
            "older huge tool result must include an explicit omission marker"
        );
        assert!(
            rendered.ends_with(
                "Respond now with ONLY the strict JSON envelope (`tool_calls` or `final`).\n"
            ),
            "trailing JSON envelope instruction MUST never be clipped off"
        );
    }

    #[test]
    fn cli_delta_prompt_includes_only_new_messages_and_budgets_oversized_outputs() {
        let req = ModelRequest {
            system_prompt: Some("System instructions".into()),
            messages: vec![
                Message::user("OLD_USER_PROMPT_SHOULD_NOT_APPEAR"),
                Message::assistant_with_tool_calls(
                    "calling tool",
                    vec![ToolCall::new("c1", "read_thread_entries", json!({}))],
                ),
                Message::tool_result(
                    "c1",
                    "read_thread_entries",
                    harness::prelude::ToolOutput::text("X".repeat(25_000)),
                ),
            ],
            tools: vec![ToolSpec::new("read_thread_entries", "Read entries", json!({"type":"object"}))],
            metadata: Default::default(),
        };

        let delta = render_cli_delta_prompt(&req, 2, 6_000);
        assert!(!delta.contains("OLD_USER_PROMPT_SHOULD_NOT_APPEAR"));
        assert!(!delta.contains("System instructions"));
        assert!(delta.contains("[TOOL_RESULT name=read_thread_entries call_id=c1 status=OK]"));
        assert!(delta.chars().count() <= 6_200);
        assert!(delta.ends_with(
            "Respond now with ONLY the strict JSON envelope (`tool_calls` or `final`).\n"
        ));
    }

    #[test]
    fn anthropic_rolling_cache_breakpoint_marks_last_user_and_tool_result() {
        let mut msgs = vec![
            json!({"role": "user", "content": "first turn"}),
            json!({"role": "assistant", "content": [{"type": "text", "text": "ok"}]}),
            json!({"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "t1", "content": "r1", "is_error": false},
                {"type": "tool_result", "tool_use_id": "t2", "content": "r2", "is_error": false}
            ]}),
        ];
        apply_anthropic_rolling_cache_breakpoint(&mut msgs);
        assert_eq!(msgs[2]["content"][1]["cache_control"]["type"], "ephemeral");
        assert!(msgs[2]["content"][0].get("cache_control").is_none());

        let mut single = vec![json!({"role": "user", "content": "hello"})];
        apply_anthropic_rolling_cache_breakpoint(&mut single);
        assert_eq!(single[0]["content"][0]["text"], "hello");
        assert_eq!(single[0]["content"][0]["cache_control"]["type"], "ephemeral");
    }

    #[cfg(unix)]
    fn write_mock_cli_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join(name);
        std::fs::write(&p, body).expect("write mock cli script");
        let mut perms = std::fs::metadata(&p).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&p, perms).unwrap();
        p
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn agy_cli_reuses_conversation_id_across_turns_and_falls_back_on_resume_error() {
        let _lock = WI92_EXHAUSTION_ENV_LOCK
            .get_or_init(|| tokio::sync::Mutex::new(()))
            .lock()
            .await;
        let tmp = TempSessionDirGuard::create("anvil-test-agy-conv").unwrap();
        let latch_file = tmp.path().join("exhaustion.json");
        let _env = ExhaustionFileEnvGuard::set(&latch_file);
        let log_file = tmp.path().join("invocations.log");
        let fail_flag = tmp.path().join("fail-once");
        let script = format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
STDIN_CONTENT="$(cat)"
CONV=""
args=("$@")
for ((i=0; i<${{#args[@]}}; i++)); do
  if [[ "${{args[$i]}}" == "--conversation" ]]; then
    CONV="${{args[$((i+1))]}}"
  fi
done
printf 'CONV=%s|STDIN=%s\n' "$CONV" "$STDIN_CONTENT" >> "{log}"
if [[ -n "$CONV" && -f "{fail_flag}" ]]; then
  rm -f "{fail_flag}"
  echo '{{"event":"result","result":{{"status":"ERROR","error":"conversation not found"}}}}'
  exit 0
fi
if [[ -z "$CONV" ]]; then
  if [[ "$STDIN_CONTENT" == *"TOOL_RESULT"* ]]; then
    echo '{{"event":"init","conversation_id":"agy-conv-fallback"}}'
    echo '{{"event":"result","result":{{"conversation_id":"agy-conv-fallback","status":"SUCCESS","structured_output":{{"type":"final","content":"recovered_fresh"}},"usage":{{"input_tokens":100,"output_tokens":10,"cache_read_tokens":0}}}}}}'
  else
    echo '{{"event":"init","conversation_id":"agy-conv-1"}}'
    echo '{{"event":"result","result":{{"conversation_id":"agy-conv-1","status":"SUCCESS","structured_output":{{"type":"tool_calls","content":"calling ping","tool_calls":[{{"id":"call_1","name":"ping","arguments":{{}}}}]}},"usage":{{"input_tokens":100,"output_tokens":10,"cache_read_tokens":0}}}}}}'
  fi
else
  echo '{{"event":"init","conversation_id":"'"$CONV"'"}}'
  echo '{{"event":"result","result":{{"conversation_id":"'"$CONV"'","status":"SUCCESS","structured_output":{{"type":"final","content":"done_resumed"}},"usage":{{"input_tokens":20,"output_tokens":10,"cache_read_tokens":90}}}}}}'
fi
"#,
            log = log_file.display(),
            fail_flag = fail_flag.display(),
        );
        let bin = write_mock_cli_script(tmp.path(), "mock-agy", &script);
        let model = AgyCliModel::with_binary_for_test(bin, "agy/gemini-4-neon-xhigh");

        // 1. Happy path: Turn 1 captures `agy-conv-1`, Turn 2 resumes with `--conversation agy-conv-1` and delta-only stdin!
        let h = harness::prelude::Harness::builder(model.clone())
            .system_prompt("UNIQUE_SYS_PROMPT_AGY")
            .max_turns(4)
            .tool_fn(
                ToolSpec::new("ping", "Ping", json!({"type":"object"})),
                |_args: Value, _ctx: RunContext| async {
                    Ok(harness::prelude::ToolOutput::text("PONG_RESULT_123"))
                },
            )
            .build()
            .unwrap();
        let out = h.run("INITIAL_USER_TASK_AGY").await.unwrap();
        assert_eq!(out.final_message.content, "done_resumed");

        let log = std::fs::read_to_string(&log_file).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 2, "expected exactly 2 CLI invocations: {log}");
        assert!(lines[0].starts_with("CONV=|"));
        assert!(lines[0].contains("UNIQUE_SYS_PROMPT_AGY"));
        assert!(lines[1].starts_with("CONV=agy-conv-1|"));
        assert!(
            !lines[1].contains("UNIQUE_SYS_PROMPT_AGY"),
            "resumed turn must send ONLY delta, not re-send system prompt"
        );
        assert!(lines[1].contains("PONG_RESULT_123"));

        // 2. Fallback path: if `--conversation` returns a non-quota error, transparently retries fresh!
        std::fs::write(&fail_flag, "1").unwrap();
        let _ = std::fs::write(&log_file, "");
        let h2 = harness::prelude::Harness::builder(model)
            .system_prompt("UNIQUE_SYS_PROMPT_AGY")
            .max_turns(4)
            .tool_fn(
                ToolSpec::new("ping", "Ping", json!({"type":"object"})),
                |_args: Value, _ctx: RunContext| async {
                    Ok(harness::prelude::ToolOutput::text("PONG_FALLBACK_456"))
                },
            )
            .build()
            .unwrap();
        let out2 = h2.run("INITIAL_USER_TASK_AGY").await.unwrap();
        assert_eq!(out2.final_message.content, "recovered_fresh");
        let log2 = std::fs::read_to_string(&log_file).unwrap();
        let lines2: Vec<&str> = log2.lines().collect();
        assert_eq!(lines2.len(), 3, "expected Turn 1 + failed resume + fresh retry: {log2}");
        assert!(lines2[1].starts_with("CONV=agy-conv-1|"));
        assert!(lines2[2].starts_with("CONV=|"));
        assert!(lines2[2].contains("PONG_FALLBACK_456"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn claude_and_pi_cli_reuse_session_ids_across_multi_turn_runs() {
        let _lock = WI92_EXHAUSTION_ENV_LOCK
            .get_or_init(|| tokio::sync::Mutex::new(()))
            .lock()
            .await;
        let tmp = TempSessionDirGuard::create("anvil-test-claude-pi-conv").unwrap();
        let latch_file = tmp.path().join("exhaustion.json");
        let _env = ExhaustionFileEnvGuard::set(&latch_file);

        // Mock Claude CLI
        let claude_log = tmp.path().join("claude.log");
        let claude_script = format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
STDIN_CONTENT="$(cat)"
printf '===TURN===\nARGS=%s\nSTDIN=%s\n' "$*" "$STDIN_CONTENT" >> "{log}"
if [[ "$*" == *"--resume"* ]]; then
  echo '{{"session_id":"claude-sid-99","is_error":false,"result":"{{\"type\":\"final\",\"content\":\"claude_resumed_ok\"}}","usage":{{"input_tokens":5,"cache_read_input_tokens":3900,"cache_creation_input_tokens":10,"output_tokens":8}}}}'
else
  echo '{{"session_id":"claude-sid-99","is_error":false,"result":"{{\"type\":\"tool_calls\",\"content\":\"calling\",\"tool_calls\":[{{\"id\":\"c1\",\"name\":\"ping\",\"arguments\":{{}}}}]}}","usage":{{"input_tokens":5,"cache_read_input_tokens":0,"cache_creation_input_tokens":3900,"output_tokens":12}}}}'
fi
"#,
            log = claude_log.display(),
        );
        let claude_bin = write_mock_cli_script(tmp.path(), "mock-claude", &claude_script);
        let claude = ClaudeCliModel::with_binary_for_test(claude_bin, "claude-cli/sonnet");
        let hc = harness::prelude::Harness::builder(claude)
            .system_prompt("CLAUDE_SYS_PROMPT")
            .max_turns(4)
            .tool_fn(
                ToolSpec::new("ping", "Ping", json!({"type":"object"})),
                |_args: Value, _ctx: RunContext| async {
                    Ok(harness::prelude::ToolOutput::text("CLAUDE_PONG"))
                },
            )
            .build()
            .unwrap();
        let out_c = hc.run("CLAUDE_INIT_MSG").await.unwrap();
        assert_eq!(out_c.final_message.content, "claude_resumed_ok");
        let clog = std::fs::read_to_string(&claude_log).unwrap();
        let cturns: Vec<&str> = clog.split("===TURN===\n").filter(|s| !s.is_empty()).collect();
        assert_eq!(cturns.len(), 2, "expected 2 claude turns: {clog}");
        assert!(!cturns[0].contains("--no-session-persistence"));
        assert!(cturns[0].contains("--system-prompt"));
        assert!(cturns[1].contains("--resume claude-sid-99"));
        assert!(!cturns[1].contains("--system-prompt"));
        assert!(cturns[1].contains("CLAUDE_PONG"));
        assert!(!cturns[1].contains("CLAUDE_INIT_MSG"));

        // Mock Pi CLI
        let pi_log = tmp.path().join("pi.log");
        let pi_script = format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
STDIN_CONTENT="$(cat)"
printf '===TURN===\nARGS=%s\nSTDIN=%s\n' "$*" "$STDIN_CONTENT" >> "{log}"
if [[ "$STDIN_CONTENT" == *"PI_PONG"* ]]; then
  echo '{{"type":"agent_end","messages":[{{"role":"assistant","content":[{{"type":"text","text":"{{\"type\":\"final\",\"content\":\"pi_resumed_ok\"}}"}}],"usage":{{"input":20,"output":8,"cacheRead":1500,"cacheWrite":0}}}}]}}'
else
  echo '{{"type":"agent_end","messages":[{{"role":"assistant","content":[{{"type":"text","text":"{{\"type\":\"tool_calls\",\"content\":\"calling\",\"tool_calls\":[{{\"id\":\"p1\",\"name\":\"ping\",\"arguments\":{{}}}}]}}"}}],"usage":{{"input":1500,"output":10,"cacheRead":0,"cacheWrite":0}}}}]}}'
fi
"#,
            log = pi_log.display(),
        );
        let pi_bin = write_mock_cli_script(tmp.path(), "mock-pi", &pi_script);
        let pi = PiCliModel::with_binary_for_test(pi_bin, "pi/google-ai-ultra/gemini-4-neon");
        let hp = harness::prelude::Harness::builder(pi)
            .system_prompt("PI_SYS_PROMPT")
            .max_turns(4)
            .tool_fn(
                ToolSpec::new("ping", "Ping", json!({"type":"object"})),
                |_args: Value, _ctx: RunContext| async {
                    Ok(harness::prelude::ToolOutput::text("PI_PONG"))
                },
            )
            .build()
            .unwrap();
        let out_p = hp.run("PI_INIT_MSG").await.unwrap();
        assert_eq!(out_p.final_message.content, "pi_resumed_ok");
        let plog = std::fs::read_to_string(&pi_log).unwrap();
        let pturns: Vec<&str> = plog.split("===TURN===\n").filter(|s| !s.is_empty()).collect();
        assert_eq!(pturns.len(), 2, "expected 2 pi turns: {plog}");
        assert!(pturns[0].contains("--session-dir "));
        assert!(pturns[0].contains("--session-id "));
        assert!(!pturns[0].contains("--no-session"));
        assert!(pturns[1].contains("--session-id "));
        assert!(pturns[1].contains("PI_PONG"));
        assert!(!pturns[1].contains("PI_INIT_MSG"));
        // Verify the exact same session-id was passed on both turns!
        let extract_sid = |turn: &str| -> String {
            let args_line = turn.lines().next().unwrap();
            let parts: Vec<&str> = args_line.split_whitespace().collect();
            let pos = parts.iter().position(|p| *p == "--session-id").unwrap();
            parts[pos + 1].to_string()
        };
        assert_eq!(extract_sid(pturns[0]), extract_sid(pturns[1]));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn claude_and_agy_cli_models_split_effort_into_flag_instead_of_model_arg() {
        let _lock = WI92_EXHAUSTION_ENV_LOCK
            .get_or_init(|| tokio::sync::Mutex::new(()))
            .lock()
            .await;
        let tmp = TempSessionDirGuard::create("anvil-test-cli-effort").unwrap();
        let latch_file = tmp.path().join("exhaustion.json");
        let _env = ExhaustionFileEnvGuard::set(&latch_file);

        // 1. ClaudeCliModel: `claude-cli/claude-sonnet-5-5:high` -> `--model claude-sonnet-5-5 --effort high`
        let claude_log = tmp.path().join("claude-effort.log");
        let claude_script = format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
cat >/dev/null
printf '%s\n' "$*" > "{log}"
echo '{{"session_id":"c-eff","is_error":false,"result":"ok_claude","usage":{{"input_tokens":10,"output_tokens":4}}}}'
"#,
            log = claude_log.display(),
        );
        let claude_bin = write_mock_cli_script(tmp.path(), "mock-claude-eff", &claude_script);
        let claude =
            ClaudeCliModel::with_binary_for_test(claude_bin, "claude-cli/claude-sonnet-5-5:high");
        let hc = harness::prelude::Harness::builder(claude)
            .max_turns(2)
            .build()
            .unwrap();
        let out_c = hc.run("ping").await.unwrap();
        assert_eq!(out_c.final_message.content, "ok_claude");
        let cargs = std::fs::read_to_string(&claude_log).unwrap();
        assert!(
            cargs.contains("--model claude-sonnet-5-5") && cargs.contains("--effort high"),
            "expected split --model and --effort for ClaudeCliModel, got: {cargs}"
        );
        assert!(
            !cargs.contains("claude-sonnet-5-5:high"),
            "effort suffix must not be passed inside --model: {cargs}"
        );

        // 2. AgyCliModel: `agy/gemini-4-neon-high:low` -> `--model gemini-4-neon-low --effort low`
        let agy_log = tmp.path().join("agy-effort.log");
        let agy_script = format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
cat >/dev/null
printf '%s\n' "$*" > "{log}"
echo '{{"event":"result","result":{{"status":"SUCCESS","response":"ok_agy","usage":{{"input_tokens":10,"output_tokens":4}}}}}}'
"#,
            log = agy_log.display(),
        );
        let agy_bin = write_mock_cli_script(tmp.path(), "mock-agy-eff", &agy_script);
        let agy = AgyCliModel::with_binary_for_test(agy_bin, "agy/gemini-4-neon-high:low");
        let ha = harness::prelude::Harness::builder(agy)
            .max_turns(2)
            .build()
            .unwrap();
        let out_a = ha.run("ping").await.unwrap();
        assert_eq!(out_a.final_message.content, "ok_agy");
        let aargs = std::fs::read_to_string(&agy_log).unwrap();
        assert!(
            aargs.contains("--model gemini-4-neon-low") && aargs.contains("--effort low"),
            "expected normalized --model and --effort for AgyCliModel, got: {aargs}"
        );
        assert!(
            !aargs.contains(":low"),
            "effort suffix must not be passed inside --model: {aargs}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn phase3_h12_codex_oauth_tokens_written_atomically_with_0600_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "anvil-codex-oauth-h12-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let auth_path = dir.join("auth.json");
        let tokens = LocalCodexTokens {
            access_token: "tok-access-secret".into(),
            refresh_token: Some("tok-refresh-secret".into()),
            account_id: Some("acct-1".into()),
            id_token: None,
            nested_tokens_object: true,
        };
        let oauth = LocalCodexOAuth {
            path: auth_path.clone(),
            cached: Arc::new(Mutex::new(tokens.clone())),
        };
        oauth
            .persist_tokens(&tokens)
            .expect("persist codex oauth tokens");
        let mode = std::fs::metadata(&auth_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "H12: Codex OAuth token file must have 0o600 mode");
        let entries: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        assert_eq!(entries, vec!["auth.json".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    static WI92_EXHAUSTION_ENV_LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> =
        std::sync::OnceLock::new();

    #[cfg(unix)]
    struct ExhaustionFileEnvGuard {
        prev: Option<std::ffi::OsString>,
    }

    #[cfg(unix)]
    impl ExhaustionFileEnvGuard {
        fn set(path: &Path) -> Self {
            let prev = std::env::var_os("ANVIL_PROVIDER_EXHAUSTION_FILE");
            // SAFETY: serialized via `WI92_EXHAUSTION_ENV_LOCK` within this test binary.
            unsafe {
                std::env::set_var("ANVIL_PROVIDER_EXHAUSTION_FILE", path);
            }
            Self { prev }
        }
    }

    #[cfg(unix)]
    impl Drop for ExhaustionFileEnvGuard {
        fn drop(&mut self) {
            // SAFETY: serialized via `WI92_EXHAUSTION_ENV_LOCK` within this test binary.
            unsafe {
                match &self.prev {
                    Some(v) => std::env::set_var("ANVIL_PROVIDER_EXHAUSTION_FILE", v),
                    None => std::env::remove_var("ANVIL_PROVIDER_EXHAUSTION_FILE"),
                }
            }
        }
    }

    #[cfg(all(unix, target_os = "linux"))]
    fn linux_pid_non_zombie(pid: i32) -> bool {
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return false;
        };
        let Some(rparen) = stat.rfind(')') else {
            return false;
        };
        let state = stat[rparen + 1..].split_whitespace().next();
        !matches!(state, Some("Z") | Some("X") | None)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn wi92_cli_providers_handle_128k_prompt_and_96k_early_stderr_without_deadlock() {
        let _lock = WI92_EXHAUSTION_ENV_LOCK
            .get_or_init(|| tokio::sync::Mutex::new(()))
            .lock()
            .await;
        let tmp = TempSessionDirGuard::create("anvil-wi92-pipe-deadlock").unwrap();
        let latch_file = tmp.path().join("exhaustion.json");
        let _env = ExhaustionFileEnvGuard::set(&latch_file);

        // Emit 96 KiB to stderr BEFORE reading stdin, then read all >=128 KiB of stdin and emit a
        // valid result frame for each provider CLI format.
        let make_script = |response_json: &str| {
            format!(
                "#!/usr/bin/env python3\n\
                 import sys\n\
                 sys.stderr.write('E' * (96 * 1024) + '\\n')\n\
                 sys.stderr.flush()\n\
                 data = sys.stdin.read()\n\
                 assert len(data) >= 128 * 1024, f'short stdin: {{len(data)}}'\n\
                 print({response_json:?}, flush=True)\n",
                response_json = response_json,
            )
        };

        let big_prompt = "P".repeat(128 * 1024);

        // 1. PiCliModel
        let pi_bin = write_mock_cli_script(
            tmp.path(),
            "mock-pi-big",
            &make_script(
                r#"{"type":"agent_end","messages":[{"role":"assistant","content":[{"type":"text","text":"pi_big_ok"}],"usage":{"input":10,"output":2}}]}"#,
            ),
        );
        let pi = PiCliModel::with_binary_for_test(pi_bin, "pi/google-ai-ultra/gemini-4-neon");
        let resp_pi = tokio::time::timeout(
            Duration::from_secs(10),
            harness::prelude::Harness::builder(pi)
                .max_turns(1)
                .build()
                .unwrap()
                .run(big_prompt.clone()),
        )
        .await
        .expect("pi 128K stdin + 96K stderr must not deadlock")
        .expect("pi big prompt must succeed");
        assert_eq!(resp_pi.final_message.content, "pi_big_ok");

        // 2. AgyCliModel
        let agy_bin = write_mock_cli_script(
            tmp.path(),
            "mock-agy-big",
            &make_script(
                r#"{"event":"result","result":{"status":"SUCCESS","response":"agy_big_ok","usage":{"input_tokens":10,"output_tokens":2}}}"#,
            ),
        );
        let agy = AgyCliModel::with_binary_for_test(agy_bin, "agy/gemini-4-neon-xhigh");
        let resp_agy = tokio::time::timeout(
            Duration::from_secs(10),
            harness::prelude::Harness::builder(agy)
                .max_turns(1)
                .build()
                .unwrap()
                .run(big_prompt.clone()),
        )
        .await
        .expect("agy 128K stdin + 96K stderr must not deadlock")
        .expect("agy big prompt must succeed");
        assert_eq!(resp_agy.final_message.content, "agy_big_ok");

        // 3. ClaudeCliModel
        let claude_bin = write_mock_cli_script(
            tmp.path(),
            "mock-claude-big",
            &make_script(
                r#"{"type":"result","session_id":"s1","is_error":false,"result":"claude_big_ok","usage":{"input_tokens":10,"output_tokens":2}}"#,
            ),
        );
        let claude = ClaudeCliModel::with_binary_for_test(claude_bin, "claude-cli/sonnet");
        let resp_claude = tokio::time::timeout(
            Duration::from_secs(10),
            harness::prelude::Harness::builder(claude)
                .max_turns(1)
                .build()
                .unwrap()
                .run(big_prompt),
        )
        .await
        .expect("claude 128K stdin + 96K stderr must not deadlock")
        .expect("claude big prompt must succeed");
        assert_eq!(resp_claude.final_message.content, "claude_big_ok");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn wi92_stalled_stdin_times_out_within_1s_and_kills_setsid_grandchild() {
        let _lock = WI92_EXHAUSTION_ENV_LOCK
            .get_or_init(|| tokio::sync::Mutex::new(()))
            .lock()
            .await;
        let tmp = TempSessionDirGuard::create("anvil-wi92-stalled-stdin").unwrap();
        let latch_file = tmp.path().join("exhaustion.json");
        let _env = ExhaustionFileEnvGuard::set(&latch_file);
        let grandchild_pid_file = tmp.path().join("grandchild.pid");

        // Never reads stdin (stalling >64 KiB pipe writer), spawns a setsid() grandchild, sleeps 30s.
        let script = format!(
            concat!(
                "#!/usr/bin/env python3\n",
                "import subprocess, time\n",
                "p = subprocess.Popen(['sleep', '120'], start_new_session=True)\n",
                "with open({pid_file:?}, 'w') as f:\n",
                "    f.write(str(p.pid))\n",
                "time.sleep(30)\n",
            ),
            pid_file = grandchild_pid_file.to_string_lossy(),
        );
        let bin = write_mock_cli_script(tmp.path(), "mock-agy-stall", &script);
        let mut agy = AgyCliModel::with_binary_for_test(bin, "agy/gemini-4-neon-xhigh");
        agy.timeout = Duration::from_secs(1);

        let start = std::time::Instant::now();
        let err = harness::prelude::Harness::builder(agy)
            .max_turns(1)
            .build()
            .unwrap()
            .run("S".repeat(128 * 1024))
            .await
            .expect_err("stalled stdin CLI must time out");
        let elapsed = start.elapsed();

        assert!(
            err.to_string().contains("timed out"),
            "expected timeout error, got: {err}"
        );
        assert!(
            elapsed < Duration::from_secs(5),
            "1s timeout must complete promptly, took {elapsed:?}"
        );

        #[cfg(target_os = "linux")]
        {
            let gpid: i32 = std::fs::read_to_string(&grandchild_pid_file)
                .expect("grandchild pid written")
                .trim()
                .parse()
                .expect("parse grandchild pid");
            let alive = linux_pid_non_zombie(gpid);
            if alive {
                anvil_cli_runtime::kill_process_group(gpid as u32);
            }
            assert!(
                !alive,
                "setsid() grandchild pid {gpid} must be killed and confirmed dead on timeout"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn wi92_agy_init_only_with_exit_1_and_429_fails_and_latches_pool() {
        let _lock = WI92_EXHAUSTION_ENV_LOCK
            .get_or_init(|| tokio::sync::Mutex::new(()))
            .lock()
            .await;
        let tmp = TempSessionDirGuard::create("anvil-wi92-agy-init-429").unwrap();
        let latch_file = tmp.path().join("exhaustion.json");
        let _env = ExhaustionFileEnvGuard::set(&latch_file);

        let script = r#"#!/usr/bin/env bash
cat >/dev/null
echo '{"event":"init","conversation_id":"conv-init-only"}'
echo 'HTTP 429 Too Many Requests' >&2
exit 1
"#;
        let bin = write_mock_cli_script(tmp.path(), "mock-agy-429", script);
        let agy = AgyCliModel::with_binary_for_test(bin, "agy/gemini-4-neon-xhigh");
        let err = harness::prelude::Harness::builder(agy)
            .max_turns(1)
            .build()
            .unwrap()
            .run("ping")
            .await
            .expect_err("agy init-only + exit 1 + 429 MUST fail");
        assert!(
            err.to_string().contains("429"),
            "error must normalize 429 for failover: {err}"
        );
        let rec = get_provider_quota_exhausted("google-ai-ultra")
            .expect("google-ai-ultra pool MUST be latched");
        assert_eq!(rec.severity, ExhaustionSeverity::TransientRateLimit);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn wi92_claude_system_frame_plus_sigkill_fails_with_signal_and_preserves_latch() {
        let _lock = WI92_EXHAUSTION_ENV_LOCK
            .get_or_init(|| tokio::sync::Mutex::new(()))
            .lock()
            .await;
        let tmp = TempSessionDirGuard::create("anvil-wi92-claude-sigkill").unwrap();
        let latch_file = tmp.path().join("exhaustion.json");
        let _env = ExhaustionFileEnvGuard::set(&latch_file);

        // Pre-seed an active latch for anthropic-claude and confirm failed/killed runs NEVER clear it.
        record_provider_quota_exhausted(
            "anthropic-claude",
            "weekly limit reached",
            ExhaustionSeverity::HardQuota,
        );

        let script = r#"#!/usr/bin/env bash
cat >/dev/null
echo '{"type":"system","subtype":"init","session_id":"s-killed"}'
kill -9 $$
"#;
        let bin = write_mock_cli_script(tmp.path(), "mock-claude-sigkill", script);
        let claude = ClaudeCliModel::with_binary_for_test(bin, "claude-cli/sonnet");
        let err = harness::prelude::Harness::builder(claude)
            .max_turns(1)
            .build()
            .unwrap()
            .run("ping")
            .await
            .expect_err("claude system frame + SIGKILL MUST fail");
        let msg = err.to_string();
        assert!(
            msg.contains("signal") || msg.contains("SIGKILL") || msg.contains('9'),
            "error must surface Unix signal death: {msg}"
        );
        let still_latched = get_provider_quota_exhausted("anthropic-claude")
            .expect("failed/killed claude run MUST NOT clear existing exhaustion latch");
        assert_eq!(still_latched.severity, ExhaustionSeverity::HardQuota);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn wi92_pi_partial_message_end_exit_1_429_and_empty_error_message_handling() {
        let _lock = WI92_EXHAUSTION_ENV_LOCK
            .get_or_init(|| tokio::sync::Mutex::new(()))
            .lock()
            .await;
        let tmp = TempSessionDirGuard::create("anvil-wi92-pi-partial-429").unwrap();
        let latch_file = tmp.path().join("exhaustion.json");
        let _env = ExhaustionFileEnvGuard::set(&latch_file);

        // 1. Partial `message_end` with empty `"errorMessage": ""` + exit 1 + stderr 429
        //    must fail (never return partial text, never let "" shadow stderr) and latch the pool.
        let script1 = r#"#!/usr/bin/env bash
cat >/dev/null
echo '{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"partial truncated output"}],"errorMessage":""}}'
echo 'HTTP 429 Too Many Requests' >&2
exit 1
"#;
        let bin1 = write_mock_cli_script(tmp.path(), "mock-pi-partial-429", script1);
        let pi1 = PiCliModel::with_binary_for_test(bin1, "pi/google-ai-ultra/gemini-4-neon");
        let err1 = harness::prelude::Harness::builder(pi1)
            .max_turns(1)
            .build()
            .unwrap()
            .run("ping")
            .await
            .expect_err("pi partial text + exit 1 + stderr 429 MUST fail");
        assert!(err1.to_string().contains("429"), "expected 429 error: {err1}");
        let rec1 = get_provider_quota_exhausted("google-ai-ultra-external")
            .expect("google-ai-ultra-external MUST be latched");
        assert_eq!(rec1.severity, ExhaustionSeverity::TransientRateLimit);

        clear_provider_quota_exhausted("google-ai-ultra-external");

        // 2. Exit 0 + empty stdout + non-empty stderr auth error MUST fail and latch AuthError.
        let script2 = r#"#!/usr/bin/env bash
cat >/dev/null
echo 'Error: not authenticated. Run /login' >&2
exit 0
"#;
        let bin2 = write_mock_cli_script(tmp.path(), "mock-pi-empty-stderr", script2);
        let pi2 = PiCliModel::with_binary_for_test(bin2, "pi/google-ai-ultra/gemini-4-neon");
        let err2 = harness::prelude::Harness::builder(pi2)
            .max_turns(1)
            .build()
            .unwrap()
            .run("ping")
            .await
            .expect_err("pi exit 0 + empty stdout + stderr auth error MUST fail");
        assert!(err2.to_string().contains("401"), "expected normalized 401: {err2}");
        let rec2 = get_provider_quota_exhausted("google-ai-ultra-external")
            .expect("google-ai-ultra-external AuthError MUST be latched");
        assert_eq!(rec2.severity, ExhaustionSeverity::AuthError);

        clear_provider_quota_exhausted("google-ai-ultra-external");

        // 3. Exit 0 + partial text + non-empty `errorMessage` MUST still fail and latch.
        let script3 = r#"#!/usr/bin/env bash
cat >/dev/null
echo '{"type":"agent_end","messages":[{"role":"assistant","content":[{"type":"text","text":"half-finished response"}],"errorMessage":"rate limit exceeded"}]}'
exit 0
"#;
        let bin3 = write_mock_cli_script(tmp.path(), "mock-pi-partial-errmsg", script3);
        let pi3 = PiCliModel::with_binary_for_test(bin3, "pi/google-ai-ultra/gemini-4-neon");
        let err3 = harness::prelude::Harness::builder(pi3)
            .max_turns(1)
            .build()
            .unwrap()
            .run("ping")
            .await
            .expect_err("pi exit 0 + partial text + non-empty errorMessage MUST fail");
        assert!(err3.to_string().contains("429"), "expected normalized 429: {err3}");
        let rec3 = get_provider_quota_exhausted("google-ai-ultra-external")
            .expect("google-ai-ultra-external MUST be latched on non-empty errorMessage");
        assert_eq!(rec3.severity, ExhaustionSeverity::TransientRateLimit);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn wi92_long_warning_header_before_trailing_429_monthly_allowance_latches_hard_quota() {
        let _lock = WI92_EXHAUSTION_ENV_LOCK
            .get_or_init(|| tokio::sync::Mutex::new(()))
            .lock()
            .await;
        let tmp = TempSessionDirGuard::create("anvil-wi92-long-stderr-429").unwrap();
        let latch_file = tmp.path().join("exhaustion.json");
        let _env = ExhaustionFileEnvGuard::set(&latch_file);

        let warning_header = "WARN: ".to_string() + &"W".repeat(420);
        let script = format!(
            "#!/usr/bin/env bash\n\
             cat >/dev/null\n\
             printf '%s\\n429 monthly allowance exhausted in third-party apps\\n' {hdr:?} >&2\n\
             exit 1\n",
            hdr = warning_header,
        );
        let bin = write_mock_cli_script(tmp.path(), "mock-pi-long-hdr", &script);
        let pi = PiCliModel::with_binary_for_test(bin, "pi/google-ai-ultra/gemini-4-neon");
        let err = harness::prelude::Harness::builder(pi)
            .max_turns(1)
            .build()
            .unwrap()
            .run("ping")
            .await
            .expect_err("long stderr header + trailing 429 monthly allowance MUST fail");
        assert!(
            err.to_string().contains("429") && err.to_string().contains("monthly allowance"),
            "expected normalized 429 with preserved trailing allowance detail: {err}"
        );
        let rec = get_provider_quota_exhausted("google-ai-ultra-external")
            .expect("HardQuota latch MUST be recorded even after 400+ char warning header");
        assert_eq!(rec.severity, ExhaustionSeverity::HardQuota);
    }
}
