//! Single canonical reader for local Codex OAuth credentials (`~/.codex/auth.json` +
//! optional `~/.pi/agent/auth.json` `openai-codex` fallback).

use std::path::{Path, PathBuf};

use serde_json::Value;

/// Parsed Codex OAuth credential bundle loaded from disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalCodexCredentials {
    pub access_token: String,
    pub account_id: Option<String>,
    pub refresh_token: Option<String>,
    pub id_token: Option<String>,
    pub nested_tokens_object: bool,
    pub source_path: PathBuf,
}

fn non_empty_str(val: &Value, key: &str) -> Option<String> {
    val.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Resolve the path to the Codex OAuth file checking:
/// 1. Explicit `override_path` (e.g. from `secrets.env` `CODEX_AUTH_FILE`)
/// 2. `CODEX_AUTH_FILE` env var
/// 3. `CODEX_HOME/auth.json` env var
/// 4. `$HOME/.codex/auth.json`
pub fn resolve_codex_auth_path(override_path: Option<&str>) -> Option<PathBuf> {
    override_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("CODEX_AUTH_FILE")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| {
            std::env::var_os("CODEX_HOME")
                .filter(|v| !v.is_empty())
                .map(|d| PathBuf::from(d).join("auth.json"))
        })
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".codex").join("auth.json"))
        })
}

/// Parse a `~/.codex/auth.json` file (supporting both nested `{ "tokens": { ... } }` and flat layouts).
pub fn load_codex_credentials_from_path(path: &Path) -> Option<LocalCodexCredentials> {
    let raw = std::fs::read_to_string(path).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    let (container, nested) = match val.get("tokens").filter(|t| t.is_object()) {
        Some(tokens) => (tokens, true),
        None => (&val, false),
    };
    let access_token = non_empty_str(container, "access_token")
        .or_else(|| non_empty_str(&val, "access_token"))?;
    let account_id =
        non_empty_str(container, "account_id").or_else(|| non_empty_str(&val, "account_id"));
    let refresh_token =
        non_empty_str(container, "refresh_token").or_else(|| non_empty_str(&val, "refresh_token"));
    let id_token = non_empty_str(container, "id_token").or_else(|| non_empty_str(&val, "id_token"));
    Some(LocalCodexCredentials {
        access_token,
        account_id,
        refresh_token,
        id_token,
        nested_tokens_object: nested,
        source_path: path.to_path_buf(),
    })
}

/// Load a `(bearer_token, account_id)` pair from `~/.codex/auth.json` (honoring `CODEX_AUTH_FILE` /
/// `CODEX_HOME`), optionally falling back to `~/.pi/agent/auth.json`'s `openai-codex` entry.
pub fn load_codex_bearer_token(include_pi_fallback: bool) -> Option<(String, Option<String>)> {
    if let Some(auth_path) = resolve_codex_auth_path(None)
        && let Some(creds) = load_codex_credentials_from_path(&auth_path)
    {
        return Some((creds.access_token, creds.account_id));
    }
    if include_pi_fallback
        && let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty())
        && let Ok(raw) = std::fs::read_to_string(PathBuf::from(home).join(".pi/agent/auth.json"))
        && let Ok(val) = serde_json::from_str::<Value>(&raw)
        && let Some(entry) = val.get("openai-codex")
        && let Some(tok) =
            non_empty_str(entry, "access").or_else(|| non_empty_str(entry, "access_token"))
    {
        let acct =
            non_empty_str(entry, "accountId").or_else(|| non_empty_str(entry, "account_id"));
        return Some((tok, acct));
    }
    None
}

/// Check whether local Codex credentials exist under `home` / `codex_home_override` (including
/// `OPENAI_API_KEY`, OAuth `access_token`/`id_token`, or `~/.pi/agent/auth.json` `openai-codex`).
pub fn has_codex_local_credentials(home: &Path, codex_home_override: Option<&Path>) -> bool {
    let codex_home = codex_home_override
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".codex"));
    if let Ok(raw) = std::fs::read_to_string(codex_home.join("auth.json"))
        && let Ok(val) = serde_json::from_str::<Value>(&raw)
    {
        if non_empty_str(&val, "OPENAI_API_KEY").is_some()
            || non_empty_str(&val, "access_token").is_some()
            || val.get("tokens").is_some_and(|t| {
                non_empty_str(t, "access_token").is_some() || non_empty_str(t, "id_token").is_some()
            })
        {
            return true;
        }
    }
    if let Ok(raw) = std::fs::read_to_string(home.join(".pi/agent/auth.json"))
        && let Ok(val) = serde_json::from_str::<Value>(&raw)
        && let Some(entry) = val.get("openai-codex")
        && (non_empty_str(entry, "access").is_some()
            || non_empty_str(entry, "access_token").is_some())
    {
        return true;
    }
    false
}
