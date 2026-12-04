use std::path::{Path, PathBuf};

use harness::adapters::OpenAiResponsesModel;
use serde::{Deserialize, Serialize};

use crate::error::{CategorizerError, Result};

pub const DEFAULT_MODEL: &str = "gpt-5.4-mini";
pub const DEFAULT_CODEX_OAUTH_MODEL: &str = "gpt-6.2-sol";

/// Observable runtime status of the configured real LLM provider (never hides missing credentials).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmProviderStatus {
    pub configured: bool,
    pub provider: String,
    pub model: String,
    pub auth_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Auto-discover and construct a real [`OpenAiResponsesModel`] from environment or local Codex OAuth.
///
/// Resolution order:
/// 1. `OPENAI_API_KEY` (+ optional `OPENAI_MODEL`, `OPENAI_RESPONSES_URL`)
/// 2. `CODEX_AUTH_FILE` or `~/.codex/auth.json` (+ optional `HARNESS_OAUTH_MODEL` / `OPENAI_MODEL` / `~/.codex/config.toml`, `CODEX_RESPONSES_URL`)
///
/// Never falls back to fake heuristics — returns `Err(CategorizerError::NotConfigured(_))` if neither exists.
pub fn build_live_openai_model() -> Result<(OpenAiResponsesModel, LlmProviderStatus)> {
    build_live_openai_model_with_override(None)
}

/// Construct the dedicated low-latency instant model socket for the Output Bus AI factory
/// (`HarnessOutboundComposer`).
///
/// Uses `OUTBOUND_COMPOSER_MODEL` when explicitly set so the Output Bus can target a faster
/// instant tier independently of the main reasoning/categorizer model, and falls back cleanly
/// to the primary live model when unset.
pub fn build_outbound_instant_model() -> Result<(OpenAiResponsesModel, LlmProviderStatus)> {
    let override_model = env_non_empty("OUTBOUND_COMPOSER_MODEL");
    build_live_openai_model_with_override(override_model.as_deref())
}

fn build_live_openai_model_with_override(
    model_override: Option<&str>,
) -> Result<(OpenAiResponsesModel, LlmProviderStatus)> {
    if let Ok(api_key) = std::env::var("OPENAI_API_KEY")
        && !api_key.trim().is_empty()
    {
        let model_name = model_override
            .map(str::to_string)
            .or_else(|| env_non_empty("OPENAI_MODEL"))
            .unwrap_or_else(|| DEFAULT_MODEL.to_string());
        let mut builder = OpenAiResponsesModel::builder(api_key, &model_name);
        if let Some(ep) = env_non_empty("OPENAI_RESPONSES_URL") {
            builder = builder.endpoint(ep);
        }
        let model = builder.build()?;
        let status = LlmProviderStatus {
            configured: true,
            provider: "openai-responses".to_string(),
            model: model_name,
            auth_source: "OPENAI_API_KEY".to_string(),
            error: None,
        };
        return Ok((model, status));
    }

    let codex_auth_path = env_non_empty("CODEX_AUTH_FILE")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .map(|h| PathBuf::from(h).join(".codex").join("auth.json"))
        });

    if let Some(path) = codex_auth_path
        && path.is_file()
    {
        let model_name = model_override
            .map(str::to_string)
            .or_else(|| env_non_empty("HARNESS_OAUTH_MODEL"))
            .or_else(|| env_non_empty("OPENAI_MODEL"))
            .or_else(|| path.parent().and_then(read_codex_config_model))
            .unwrap_or_else(|| DEFAULT_CODEX_OAUTH_MODEL.to_string());

        let mut builder = OpenAiResponsesModel::builder_oauth_file(&path, &model_name);
        if let Some(ep) = env_non_empty("CODEX_RESPONSES_URL") {
            builder = builder.endpoint(ep);
        }
        let model = builder.build()?;
        let status = LlmProviderStatus {
            configured: true,
            provider: "codex-oauth-responses".to_string(),
            model: model_name,
            auth_source: path.display().to_string(),
            error: None,
        };
        return Ok((model, status));
    }

    Err(CategorizerError::NotConfigured(
        "Set OPENAI_API_KEY or sign in with Codex CLI (~/.codex/auth.json) to enable real LLM categorization".to_string(),
    ))
}

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn read_codex_config_model(codex_dir: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(codex_dir.join("config.toml")).ok()?;
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("model") {
            let rest = rest.trim_start();
            if let Some(rhs) = rest.strip_prefix('=') {
                let val = rhs.trim().trim_matches('"').trim_matches('\'').trim();
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}
