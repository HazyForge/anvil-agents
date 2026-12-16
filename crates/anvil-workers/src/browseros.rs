//! Canonical local BrowserOS neo MCP discovery and per-harness config generation.
//!
//! Used uniformly across:
//! - `anvil-runtime` (`capabilities.rs`, `browser.rs`, `system_ops.rs`, and Specialist BrowserOS MCP port)
//! - `anvil-workers` (`claude_local.rs`, `codex_local.rs`/`skills.rs`, `pi_local.rs`/`skills.rs`)
//!
//! Strictly avoids exposing sensitive credential/payment/upload tools to automated research agents.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

/// Sensitive & script-executing BrowserOS neo tools ALWAYS excluded from automated research
/// agents & read-only leases (`credentials`, `payment_cards`, `upload`, `run`, `evaluate_in_page`).
pub const BROWSEROS_RESEARCH_DISALLOWED_TOOLS: &[&str] = &[
    "credentials",
    "payment_cards",
    "upload",
    "run",
    "evaluate_in_page",
];

/// Safe BrowserOS neo tools exposed to read-only Agent Hall research specialists.
pub const BROWSEROS_RESEARCH_ALLOWED_TOOLS: &[&str] = &[
    "name_session",
    "tabs",
    "tab_groups",
    "navigate",
    "snapshot",
    "diff",
    "act",
    "read",
    "read_output",
    "grep",
    "screenshot",
    "wait",
    "windows",
];

/// Detected local BrowserOS neo MCP connection endpoint (HTTP or WSL stdio bridge).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalBrowserOsEndpoint {
    Http(String),
    WslStdioBridge {
        node_exe: String,
        bridge_path: String,
    },
}

impl LocalBrowserOsEndpoint {
    /// Convert a Linux WSL path (e.g. `/home/user/.local/share/browseros-neo-mcp/windows-bridge.cjs`)
    /// into the Windows UNC path consumed by Windows `node.exe`.
    pub fn wsl_bridge_windows_arg(bridge_path: &str) -> String {
        let distro = std::env::var("WSL_DISTRO_NAME")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Ubuntu".to_string());
        format!(
            r"\\wsl.localhost\{distro}{}",
            bridge_path.replace('/', "\\")
        )
    }

    /// Generate a strict Claude Code `--mcp-config` JSON containing ONLY `browseros-neo`.
    pub fn to_claude_mcp_config_json(&self) -> String {
        let server: Value = match self {
            Self::Http(url) => json!({
                "type": "http",
                "url": url,
            }),
            Self::WslStdioBridge {
                node_exe,
                bridge_path,
            } => json!({
                "type": "stdio",
                "command": node_exe,
                "args": [Self::wsl_bridge_windows_arg(bridge_path)],
            }),
        };
        json!({
            "mcpServers": {
                "browseros-neo": server,
            }
        })
        .to_string()
    }

    /// Generate a Codex `config.toml` `[mcp_servers.browseros-neo]` section.
    pub fn to_codex_config_toml_section(&self, restrict_sensitive_tools: bool) -> String {
        let mut out = String::from("\n[mcp_servers.browseros-neo]\n");
        match self {
            Self::Http(url) => {
                out.push_str(&format!("url = {}\n", toml_basic_string(url)));
            }
            Self::WslStdioBridge {
                node_exe,
                bridge_path,
            } => {
                let win_arg = Self::wsl_bridge_windows_arg(bridge_path);
                out.push_str(&format!("command = {}\n", toml_basic_string(node_exe)));
                out.push_str(&format!("args = [{}]\n", toml_basic_string(&win_arg)));
            }
        }
        // Staged CODEX_HOME runs non-interactively with `approval_policy = "never"`; without a
        // per-server `default_tools_approval_mode`, Codex rejects every MCP call as requiring
        // approval. Pre-approve vetted non-disabled BrowserOS tools while keeping `--sandbox read-only`.
        out.push_str("default_tools_approval_mode = \"approve\"\n");
        if restrict_sensitive_tools {
            let list: Vec<String> = BROWSEROS_RESEARCH_DISALLOWED_TOOLS
                .iter()
                .map(|t| toml_basic_string(t))
                .collect();
            out.push_str(&format!("disabled_tools = [{}]\n", list.join(", ")));
        }
        out
    }

    /// Generate a Pi (`--agent-dir/mcp.json`) configuration exposing ONLY `browseros-neo` directly
    /// while hiding sensitive credential/payment/upload tools when `restrict_sensitive_tools` is set.
    pub fn to_pi_mcp_json(&self, restrict_sensitive_tools: bool) -> String {
        let mut entry = serde_json::Map::new();
        match self {
            Self::Http(url) => {
                entry.insert("url".to_string(), json!(url));
            }
            Self::WslStdioBridge {
                node_exe,
                bridge_path,
            } => {
                entry.insert("command".to_string(), json!(node_exe));
                entry.insert(
                    "args".to_string(),
                    json!([Self::wsl_bridge_windows_arg(bridge_path)]),
                );
            }
        }
        entry.insert("exposure".to_string(), json!("direct"));
        if restrict_sensitive_tools {
            let mut hidden = serde_json::Map::new();
            for tool in BROWSEROS_RESEARCH_DISALLOWED_TOOLS {
                hidden.insert((*tool).to_string(), json!("hidden"));
            }
            entry.insert("toolExposure".to_string(), Value::Object(hidden));
        }
        serde_json::to_string_pretty(&json!({
            "mcpServers": {
                "browseros-neo": Value::Object(entry),
            }
        }))
        .unwrap_or_else(|_| "{}".to_string())
    }
}

fn toml_basic_string(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\""))
}

fn find_binary_on_path(name: &str) -> Option<String> {
    let path_env = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_env) {
        let cand = dir.join(name);
        if cand.is_file() {
            return Some(cand.to_string_lossy().into_owned());
        }
    }
    None
}

/// Detect whether local signed-in BrowserOS neo MCP is configured on this machine
/// (via `BROWSEROS_MCP_URL` or the WSL Windows bridge at `~/.local/share/browseros-neo-mcp/windows-bridge.cjs`).
pub fn detect_local_browseros_neo() -> Option<LocalBrowserOsEndpoint> {
    if let Ok(url) = std::env::var("BROWSEROS_MCP_URL") {
        let trimmed = url.trim();
        if !trimmed.is_empty() {
            return Some(LocalBrowserOsEndpoint::Http(trimmed.to_string()));
        }
    }

    if let Ok(home) = std::env::var("HOME") {
        let bridge = PathBuf::from(&home).join(".local/share/browseros-neo-mcp/windows-bridge.cjs");
        if bridge.is_file() {
            let node_candidates = [
                "/mnt/c/nvm4w/nodejs/node.exe",
                "/mnt/c/Program Files/nodejs/node.exe",
            ];
            let node_exe = node_candidates
                .iter()
                .find(|p| Path::new(p).is_file())
                .map(|s| (*s).to_string())
                .or_else(|| find_binary_on_path("node.exe"));
            if let Some(node_exe) = node_exe {
                return Some(LocalBrowserOsEndpoint::WslStdioBridge {
                    node_exe,
                    bridge_path: bridge.to_string_lossy().into_owned(),
                });
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_claude_codex_and_pi_browseros_configs_with_sensitive_tools_blocked() {
        let ep = LocalBrowserOsEndpoint::WslStdioBridge {
            node_exe: "/mnt/c/nvm4w/nodejs/node.exe".to_string(),
            bridge_path: "/home/tester/.local/share/browseros-neo-mcp/windows-bridge.cjs"
                .to_string(),
        };

        let claude_json: Value =
            serde_json::from_str(&ep.to_claude_mcp_config_json()).expect("valid claude mcp json");
        assert_eq!(
            claude_json["mcpServers"]["browseros-neo"]["type"],
            json!("stdio")
        );
        assert_eq!(
            claude_json["mcpServers"]["browseros-neo"]["command"],
            json!("/mnt/c/nvm4w/nodejs/node.exe")
        );
        let arg0 = claude_json["mcpServers"]["browseros-neo"]["args"][0]
            .as_str()
            .unwrap();
        assert!(arg0.contains("windows-bridge.cjs"));

        let codex_toml = ep.to_codex_config_toml_section(true);
        assert!(codex_toml.contains("[mcp_servers.browseros-neo]"));
        assert!(codex_toml.contains("default_tools_approval_mode = \"approve\""));
        assert!(codex_toml.contains(
            "disabled_tools = [\"credentials\", \"payment_cards\", \"upload\", \"run\", \"evaluate_in_page\"]"
        ));

        let codex_http_toml = LocalBrowserOsEndpoint::Http("http://127.0.0.1:9222/mcp".to_string())
            .to_codex_config_toml_section(true);
        assert!(codex_http_toml.contains("url = \"http://127.0.0.1:9222/mcp\""));
        assert!(codex_http_toml.contains("default_tools_approval_mode = \"approve\""));
        assert!(codex_http_toml.contains(
            "disabled_tools = [\"credentials\", \"payment_cards\", \"upload\", \"run\", \"evaluate_in_page\"]"
        ));

        // Disallowed tools must never overlap the safe QA allowlist.
        for blocked in BROWSEROS_RESEARCH_DISALLOWED_TOOLS {
            assert!(
                !BROWSEROS_RESEARCH_ALLOWED_TOOLS.contains(blocked),
                "disallowed BrowserOS tool `{blocked}` must not appear in BROWSEROS_RESEARCH_ALLOWED_TOOLS"
            );
        }
        for qa_tool in ["tabs", "navigate", "snapshot", "screenshot", "act", "read", "wait"] {
            assert!(
                BROWSEROS_RESEARCH_ALLOWED_TOOLS.contains(&qa_tool),
                "QA BrowserOS tool `{qa_tool}` must remain allowed"
            );
        }

        let pi_json: Value =
            serde_json::from_str(&ep.to_pi_mcp_json(true)).expect("valid pi mcp json");
        assert_eq!(
            pi_json["mcpServers"]["browseros-neo"]["exposure"],
            json!("direct")
        );
        for blocked in ["credentials", "payment_cards", "upload", "run", "evaluate_in_page"] {
            assert_eq!(
                pi_json["mcpServers"]["browseros-neo"]["toolExposure"][blocked],
                json!("hidden"),
                "Pi browseros config must hide `{blocked}`"
            );
        }
    }
}
