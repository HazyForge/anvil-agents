//! Single canonical loader for `~/.config/anvil-agents/secrets.env` and process environment secrets.

use std::path::{Path, PathBuf};

/// Return the default path to Anvil Agents' user-local secrets `.env` file.
pub fn default_secrets_env_path() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("ANVIL_SECRETS_FILE") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.trim().is_empty()
    {
        return Some(PathBuf::from(xdg.trim()).join("anvil-agents/secrets.env"));
    }
    std::env::var("HOME")
        .ok()
        .filter(|h| !h.trim().is_empty())
        .map(|h| PathBuf::from(h).join(".config/anvil-agents/secrets.env"))
}

/// Parse a single `KEY=VALUE` (or `export KEY="VALUE"`) entry from a `.env` file.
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

/// Read a secret/setting checking `secrets_path` first (if present), then the process environment.
pub fn read_secret_or_env_with_path(key: &str, secrets_path: Option<&Path>) -> Option<String> {
    if let Some(sp) = secrets_path
        && let Some(val) = parse_env_file_value(sp, key)
    {
        return Some(val);
    }
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Read a secret/setting checking the default `secrets.env` file first, then the process environment.
pub fn read_secret_or_env(key: &str) -> Option<String> {
    let sp = default_secrets_env_path();
    read_secret_or_env_with_path(key, sp.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quoted_and_exported_env_values() {
        let dir = std::env::temp_dir().join(format!("anvil-secrets-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("secrets.env");
        std::fs::write(
            &file,
            "# comment\nGEMINI_API_KEY=\"gem-secret-123\"\nexport TYPESAFE_API_KEY='ts-456'\nEMPTY=\n",
        )
        .unwrap();
        assert_eq!(
            parse_env_file_value(&file, "GEMINI_API_KEY").as_deref(),
            Some("gem-secret-123")
        );
        assert_eq!(
            parse_env_file_value(&file, "TYPESAFE_API_KEY").as_deref(),
            Some("ts-456")
        );
        assert_eq!(parse_env_file_value(&file, "EMPTY"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
