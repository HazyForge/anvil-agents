//! Single canonical CLI binary resolver across control-plane, builders, and telemetry probes.

use std::path::{Path, PathBuf};

/// Resolve a CLI binary path checking:
/// 1. Explicit `env_var` override (when non-empty and pointing to an existing file)
/// 2. User-local install directories (`~/.gemini/bin`, `~/.local/bin`, `~/.cargo/bin`,
///    `~/.npm-global/bin`, and `~/.nvm/versions/node/*/bin` sorted newest-first)
/// 3. `$PATH`
/// 4. Common system locations (`/usr/local/bin`, `/usr/bin`)
pub fn resolve_cli_binary(env_var: &str, binary_name: &str) -> Option<PathBuf> {
    if !env_var.trim().is_empty()
        && let Ok(explicit) = std::env::var(env_var)
    {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    if let Ok(home) = std::env::var("HOME") {
        let h = PathBuf::from(&home);
        for candidate in [
            h.join(".gemini/bin").join(binary_name),
            h.join(".local/bin").join(binary_name),
            h.join(".cargo/bin").join(binary_name),
            h.join(".npm-global/bin").join(binary_name),
        ] {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        let nvm_dir = h.join(".nvm/versions/node");
        if let Ok(entries) = std::fs::read_dir(&nvm_dir) {
            let mut versions: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
            versions.sort();
            for ver in versions.into_iter().rev() {
                let candidate = ver.join("bin").join(binary_name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    if let Ok(path_env) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_env) {
            let candidate = dir.join(binary_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    for sys_dir in ["/usr/local/bin", "/usr/bin"] {
        let candidate = Path::new(sys_dir).join(binary_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    None
}

/// Resolve a CLI binary, falling back to `PathBuf::from(explicit_env)` if set or `PathBuf::from(binary_name)`
/// so callers that unconditionally pass a `PathBuf` to `Command::new` keep clean error messages.
pub fn resolve_cli_binary_or_name(env_var: &str, binary_name: &str) -> PathBuf {
    if let Some(found) = resolve_cli_binary(env_var, binary_name) {
        return found;
    }
    if !env_var.trim().is_empty()
        && let Ok(explicit) = std::env::var(env_var)
        && !explicit.trim().is_empty()
    {
        return PathBuf::from(explicit.trim());
    }
    PathBuf::from(binary_name)
}
