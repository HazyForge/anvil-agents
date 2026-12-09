use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use harness::adapters::{
    DEFAULT_LOCAL_CHAT_COMPLETIONS_URL, OpenAiChatCompletionsModel, OpenAiResponsesModel,
};
use harness::prelude::{FallbackModel, FallbackTier, HarnessError, Model, ReloadableModel};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{CategorizerError, Result};

pub const DEFAULT_MODEL: &str = "gpt-5.4-mini";
pub const DEFAULT_CODEX_OAUTH_MODEL: &str = "gpt-6.2-sol";
pub const DEFAULT_SECRETS_REL_PATH: &str = ".config/anvil-agents/secrets.env";

/// Observable runtime status of the configured real LLM provider (never hides missing credentials).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmProviderStatus {
    pub configured: bool,
    pub provider: String,
    pub model: String,
    pub auth_source: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fallback_tiers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Resolve the local secrets `.env` file path (`ANVIL_SECRETS_FILE` or `~/.config/anvil-agents/secrets.env`).
pub fn default_secrets_env_path() -> Option<PathBuf> {
    if let Some(explicit) = env_non_empty("ANVIL_SECRETS_FILE") {
        return Some(PathBuf::from(explicit));
    }
    std::env::var("HOME")
        .ok()
        .map(|h| PathBuf::from(h).join(DEFAULT_SECRETS_REL_PATH))
}

/// Parse a single `KEY=VALUE` entry from a local dotenv-style file (never logging its value).
pub fn parse_env_file_value(path: &Path, key: &str) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let body = trimmed.strip_prefix("export ").map(str::trim).unwrap_or(trimmed);
        let Some((k, v)) = body.split_once('=') else {
            continue;
        };
        if k.trim() != key {
            continue;
        }
        let mut val = v.trim();
        if (val.starts_with('"') && val.ends_with('"') && val.len() >= 2)
            || (val.starts_with('\'') && val.ends_with('\'') && val.len() >= 2)
        {
            val = &val[1..val.len() - 1];
        } else if let Some((before_comment, _)) = val.split_once(" #") {
            val = before_comment.trim();
        }
        let val = val.trim();
        if !val.is_empty() {
            return Some(val.to_string());
        }
    }
    None
}

/// Read a setting preferring a live non-empty value in `secrets.env` (for zero-restart hot reload),
/// falling back to process environment variables.
fn read_setting(key: &str, secrets_path: Option<&Path>) -> Option<String> {
    if let Some(p) = secrets_path
        && let Some(v) = parse_env_file_value(p, key)
    {
        return Some(v);
    }
    env_non_empty(key)
}

/// Auto-discover and construct a resilient multi-tier [`FallbackModel`] backed by:
/// 1. **Tier 1 (Primary):** Codex OAuth (`~/.codex/auth.json` or `CODEX_AUTH_FILE`) — hot-reloads on sign-in
/// 2. **Tier 2 (API Key Fallback):** `OPENAI_API_KEY` (from `~/.config/anvil-agents/secrets.env` or env) — hot-reloads when saved
/// 3. **Tier 3 (Local Last Resort):** Local Ollama / OpenAI-compatible `/v1/chat/completions` (`ANVIL_LOCAL_LLM_URL` + `ANVIL_LOCAL_LLM_MODEL`, or auto-discovered localhost Ollama)
///
/// Set `ANVIL_PRIMARY_AUTH=api_key` to put `OPENAI_API_KEY` ahead of Codex OAuth.
/// Never falls back to fake heuristics — returns `Err(CategorizerError::NotConfigured(_))` if no
/// credential source or local model exists.
pub fn build_live_openai_model() -> Result<(FallbackModel, LlmProviderStatus)> {
    build_live_openai_model_with_override(None)
}

/// Construct the dedicated low-latency instant model socket for the Output Bus AI factory
/// (`HarnessOutboundComposer`), preserving the full fallback chain.
pub fn build_outbound_instant_model() -> Result<(FallbackModel, LlmProviderStatus)> {
    let override_model = read_setting(
        "OUTBOUND_COMPOSER_MODEL",
        default_secrets_env_path().as_deref(),
    );
    build_live_openai_model_with_override(override_model.as_deref())
}

fn build_live_openai_model_with_override(
    model_override: Option<&str>,
) -> Result<(FallbackModel, LlmProviderStatus)> {
    let secrets_path = default_secrets_env_path();
    let secrets_exists = secrets_path.as_deref().is_some_and(Path::is_file);

    let codex_auth_path = read_setting("CODEX_AUTH_FILE", secrets_path.as_deref())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .map(|h| PathBuf::from(h).join(".codex").join("auth.json"))
        });
    let has_codex_auth = codex_auth_path.as_deref().is_some_and(Path::is_file);
    let has_api_key = read_setting("OPENAI_API_KEY", secrets_path.as_deref()).is_some();
    let has_explicit_local = read_setting("ANVIL_LOCAL_LLM_MODEL", secrets_path.as_deref()).is_some()
        || read_setting("ANVIL_LOCAL_LLM_URL", secrets_path.as_deref()).is_some();

    if !has_codex_auth && !has_api_key && !has_explicit_local {
        return Err(CategorizerError::NotConfigured(
            "Set OPENAI_API_KEY (in ~/.config/anvil-agents/secrets.env or env), sign in with Codex CLI (~/.codex/auth.json), or configure ANVIL_LOCAL_LLM_MODEL to enable real LLM inference".to_string(),
        ));
    }

    let primary_pref = read_setting("ANVIL_PRIMARY_AUTH", secrets_path.as_deref())
        .map(|s| s.to_ascii_lowercase());
    let prefer_api_key_primary = match primary_pref.as_deref() {
        Some("api_key" | "apikey" | "openai") => true,
        Some("oauth" | "codex") => false,
        _ => !has_codex_auth && has_api_key,
    };

    let oauth_tier = codex_auth_path
        .clone()
        .filter(|p| p.is_file())
        .map(|path| build_codex_oauth_tier(path, secrets_path.clone(), model_override));

    let api_key_tier = if has_api_key || secrets_exists {
        Some(build_openai_api_key_tier(
            secrets_path.clone(),
            model_override,
        ))
    } else {
        None
    };

    let local_tier = if has_explicit_local || secrets_exists {
        Some(build_local_llm_tier(secrets_path.clone()))
    } else {
        None
    };

    let mut tiers: Vec<(FallbackTier, String, String, String)> = Vec::new();
    if prefer_api_key_primary {
        if let Some(t) = api_key_tier {
            tiers.push(t);
        }
        if let Some(t) = oauth_tier {
            tiers.push(t);
        }
    } else {
        if let Some(t) = oauth_tier {
            tiers.push(t);
        }
        if let Some(t) = api_key_tier {
            tiers.push(t);
        }
    }
    if let Some(t) = local_tier {
        tiers.push(t);
    }

    if tiers.is_empty() {
        return Err(CategorizerError::NotConfigured(
            "No usable LLM provider tiers configured".to_string(),
        ));
    }

    let primary_provider = tiers[0].1.clone();
    let primary_model = tiers[0].2.clone();
    let primary_auth = tiers[0].3.clone();
    let fallback_tiers: Vec<String> = tiers
        .iter()
        .skip(1)
        .map(|(tier, _, model_label, _)| format!("{}:{model_label}", tier.label))
        .collect();

    let raw_tiers: Vec<FallbackTier> = tiers.into_iter().map(|(t, _, _, _)| t).collect();
    let model = FallbackModel::new(raw_tiers)?;
    let status = LlmProviderStatus {
        configured: true,
        provider: primary_provider,
        model: primary_model,
        auth_source: primary_auth,
        fallback_tiers,
        error: None,
    };
    Ok((model, status))
}

fn build_codex_oauth_tier(
    auth_path: PathBuf,
    secrets_path: Option<PathBuf>,
    model_override: Option<&str>,
) -> (FallbackTier, String, String, String) {
    let model_name = model_override
        .map(str::to_string)
        .or_else(|| read_setting("HARNESS_OAUTH_MODEL", secrets_path.as_deref()))
        .or_else(|| read_setting("OPENAI_MODEL", secrets_path.as_deref()))
        .or_else(|| auth_path.parent().and_then(read_codex_config_model))
        .unwrap_or_else(|| DEFAULT_CODEX_OAUTH_MODEL.to_string());

    let auth_path_c = auth_path.clone();
    let secrets_c = secrets_path;
    let model_c = model_name.clone();
    let reloadable = Arc::new(ReloadableModel::new(
        model_name.clone(),
        Some(auth_path.clone()),
        move || {
            if !auth_path_c.is_file() {
                return Err(HarnessError::Model(format!(
                    "Codex OAuth file '{}' not configured",
                    auth_path_c.display()
                )));
            }
            let mut builder = OpenAiResponsesModel::builder_oauth_file(&auth_path_c, &model_c);
            if let Some(ep) = read_setting("CODEX_RESPONSES_URL", secrets_c.as_deref()) {
                builder = builder.endpoint(ep);
            }
            let inner = builder.build()?;
            Ok(Arc::new(inner) as Arc<dyn Model>)
        },
    ));

    let tier = FallbackTier::new("codex-oauth", reloadable).with_watch_path(&auth_path);
    (
        tier,
        "codex-oauth-responses".to_string(),
        model_name,
        auth_path.display().to_string(),
    )
}

fn build_openai_api_key_tier(
    secrets_path: Option<PathBuf>,
    model_override: Option<&str>,
) -> (FallbackTier, String, String, String) {
    let initial_model = model_override
        .map(str::to_string)
        .or_else(|| read_setting("OPENAI_FALLBACK_MODEL", secrets_path.as_deref()))
        .or_else(|| read_setting("OPENAI_MODEL", secrets_path.as_deref()))
        .unwrap_or_else(|| DEFAULT_MODEL.to_string());

    let override_owned = model_override.map(str::to_string);
    let secrets_c = secrets_path.clone();
    let reloadable = Arc::new(ReloadableModel::new(
        initial_model.clone(),
        secrets_path.clone(),
        move || {
            let Some(api_key) = read_setting("OPENAI_API_KEY", secrets_c.as_deref()) else {
                return Err(HarnessError::Model(
                    "OPENAI_API_KEY not configured (paste into ~/.config/anvil-agents/secrets.env)"
                        .into(),
                ));
            };
            let model_name = override_owned
                .clone()
                .or_else(|| read_setting("OPENAI_FALLBACK_MODEL", secrets_c.as_deref()))
                .or_else(|| read_setting("OPENAI_MODEL", secrets_c.as_deref()))
                .unwrap_or_else(|| DEFAULT_MODEL.to_string());
            let mut builder = OpenAiResponsesModel::builder(api_key, &model_name);
            if let Some(ep) = read_setting("OPENAI_RESPONSES_URL", secrets_c.as_deref()) {
                builder = builder.endpoint(ep);
            }
            let inner = builder.build()?;
            Ok(Arc::new(inner) as Arc<dyn Model>)
        },
    ));

    let mut tier = FallbackTier::new("openai-api-key", reloadable);
    if let Some(ref sp) = secrets_path {
        tier = tier.with_watch_path(sp);
    }
    let auth_src = if secrets_path
        .as_deref()
        .and_then(|p| parse_env_file_value(p, "OPENAI_API_KEY"))
        .is_some()
    {
        secrets_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "OPENAI_API_KEY".to_string())
    } else {
        "OPENAI_API_KEY".to_string()
    };
    (tier, "openai-responses".to_string(), initial_model, auth_src)
}

fn build_local_llm_tier(
    secrets_path: Option<PathBuf>,
) -> (FallbackTier, String, String, String) {
    let configured_model = read_setting("ANVIL_LOCAL_LLM_MODEL", secrets_path.as_deref())
        .unwrap_or_else(|| "ollama-auto".to_string());
    let secrets_c = secrets_path.clone();
    let reloadable = Arc::new(ReloadableModel::new(
        configured_model.clone(),
        secrets_path.clone(),
        move || {
            let endpoint = read_setting("ANVIL_LOCAL_LLM_URL", secrets_c.as_deref())
                .unwrap_or_else(|| DEFAULT_LOCAL_CHAT_COMPLETIONS_URL.to_string());
            let model_name = match read_setting("ANVIL_LOCAL_LLM_MODEL", secrets_c.as_deref()) {
                Some(m) => m,
                None => discover_local_ollama_model(&endpoint).ok_or_else(|| {
                    HarnessError::Model(
                        "local LLM fallback not configured (start Ollama or set ANVIL_LOCAL_LLM_MODEL in ~/.config/anvil-agents/secrets.env)".into(),
                    )
                })?,
            };
            let mut builder = OpenAiChatCompletionsModel::builder(endpoint, model_name)
                .timeout(Duration::from_secs(90));
            if let Some(key) = read_setting("ANVIL_LOCAL_LLM_API_KEY", secrets_c.as_deref()) {
                builder = builder.api_key(key);
            }
            let inner = builder.build()?;
            Ok(Arc::new(inner) as Arc<dyn Model>)
        },
    ));

    let mut tier = FallbackTier::new("local-llm", reloadable);
    if let Some(ref sp) = secrets_path {
        tier = tier.with_watch_path(sp);
    }
    (
        tier,
        "local-openai-compat".to_string(),
        configured_model,
        "local-llm".to_string(),
    )
}

/// Best-effort fast probe for a running local Ollama instance (`/api/tags`) when
/// `ANVIL_LOCAL_LLM_MODEL` wasn't set explicitly. Uses a strict 300ms connect timeout so
/// unreachable localhost never stalls failover.
fn discover_local_ollama_model(chat_endpoint: &str) -> Option<String> {
    let base = chat_endpoint
        .strip_suffix("/v1/chat/completions")
        .or_else(|| chat_endpoint.strip_suffix("/v1/responses"))
        .unwrap_or("http://127.0.0.1:11434");
    let host_port = base
        .strip_prefix("http://")
        .unwrap_or(base)
        .split('/')
        .next()?;
    let addr: std::net::SocketAddr = host_port.parse().ok()?;
    let mut stream =
        std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(250)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(300)));
    use std::io::{Read, Write};
    let req = format!(
        "GET /api/tags HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).ok()?;
    let mut buf = Vec::new();
    let _ = stream.take(64 * 1024).read_to_end(&mut buf);
    let raw = String::from_utf8_lossy(&buf);
    let (_, body) = raw.split_once("\r\n\r\n")?;
    let parsed: Value = serde_json::from_str(body.trim()).ok()?;
    parsed
        .get("models")
        .and_then(Value::as_array)?
        .first()?
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_env_file_value_handles_comments_quotes_exports_and_blank_keys() {
        let dir = std::env::temp_dir().join(format!(
            "anvil-secrets-parse-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("secrets.env");
        std::fs::write(
            &f,
            "# comment\n\
             OPENAI_API_KEY=\n\
             export OPENAI_FALLBACK_MODEL=\"gpt-5.4-mini\"\n\
             ANVIL_LOCAL_LLM_MODEL='qwen2.5-coder:7b'\n\
             ANVIL_PRIMARY_AUTH=oauth # inline comment\n",
        )
        .unwrap();

        assert_eq!(parse_env_file_value(&f, "OPENAI_API_KEY"), None);
        assert_eq!(
            parse_env_file_value(&f, "OPENAI_FALLBACK_MODEL").as_deref(),
            Some("gpt-5.4-mini")
        );
        assert_eq!(
            parse_env_file_value(&f, "ANVIL_LOCAL_LLM_MODEL").as_deref(),
            Some("qwen2.5-coder:7b")
        );
        assert_eq!(
            parse_env_file_value(&f, "ANVIL_PRIMARY_AUTH").as_deref(),
            Some("oauth")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
