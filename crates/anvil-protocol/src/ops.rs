//! Wire types for cluster-wide streaming Ops Code Execution (`run_ops_code`) and
//! ZITADEL-ready caller identity & policy descriptors.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::cursor::ClientSurface;
use crate::node::NodeId;

/// Node-local execution gate controlling where `run_ops_code` is permitted to run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpsCodeMode {
    /// Reject all `run_ops_code` executions (both local and remote peer requests).
    Disabled,
    /// Permit local execution on this node, but refuse incoming remote `/v1/peer/ops/ws` requests.
    LocalOnly,
    /// Permit both local execution and authenticated peer-mesh streaming execution.
    #[default]
    Cluster,
}

impl OpsCodeMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::LocalOnly => "local_only",
            Self::Cluster => "cluster",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "disabled" | "off" | "none" | "false" => Some(Self::Disabled),
            "local" | "local_only" | "local-only" => Some(Self::LocalOnly),
            "cluster" | "enabled" | "on" | "all" | "true" => Some(Self::Cluster),
            _ => None,
        }
    }
}

impl fmt::Display for OpsCodeMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Scripting runtime supported by `run_ops_code`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpsCodeLanguage {
    #[default]
    Python,
    Bash,
    Sh,
    Node,
    Ruby,
    Powershell,
}

impl OpsCodeLanguage {
    pub const ALL: &'static [Self] = &[
        Self::Python,
        Self::Bash,
        Self::Sh,
        Self::Node,
        Self::Ruby,
        Self::Powershell,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Python => "python",
            Self::Bash => "bash",
            Self::Sh => "sh",
            Self::Node => "node",
            Self::Ruby => "ruby",
            Self::Powershell => "powershell",
        }
    }

    pub const fn file_extension(self) -> &'static str {
        match self {
            Self::Python => "py",
            Self::Bash => "sh",
            Self::Sh => "sh",
            Self::Node => "mjs",
            Self::Ruby => "rb",
            Self::Powershell => "ps1",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "python" | "python3" | "py" => Some(Self::Python),
            "bash" => Some(Self::Bash),
            "sh" | "shell" | "posix" => Some(Self::Sh),
            "node" | "nodejs" | "js" | "javascript" => Some(Self::Node),
            "ruby" | "rb" => Some(Self::Ruby),
            "powershell" | "pwsh" | "ps1" | "ps" => Some(Self::Powershell),
            _ => None,
        }
    }
}

impl fmt::Display for OpsCodeLanguage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Output stream discriminator for live terminal chunks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpsStreamKind {
    Stdout,
    Stderr,
}

impl OpsStreamKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
        }
    }
}

/// Extensible caller identity passed into `OpsCodeAuthorizer` hooks.
///
/// Today this captures local admin, paired device, or `system_ops_agent` identity; when OIDC /
/// ZITADEL authentication is attached, `subject`, `issuer`, and `roles` carry the verified JWT
/// claims (`sub`, `iss`, `urn:zitadel:iam:org:project:roles`) without changing wire formats.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpsCallerPrincipal {
    pub subject: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<ClientSurface>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_node: Option<NodeId>,
}

impl Default for OpsCallerPrincipal {
    fn default() -> Self {
        Self {
            subject: "system_ops_agent".to_string(),
            issuer: None,
            roles: Vec::new(),
            surface: None,
            origin_node: None,
        }
    }
}

impl OpsCallerPrincipal {
    pub fn system_ops_agent(origin_node: Option<NodeId>) -> Self {
        Self {
            subject: "system_ops_agent".to_string(),
            issuer: None,
            roles: vec!["anvil:ops:agent".to_string()],
            surface: None,
            origin_node,
        }
    }

    pub fn local_admin(surface: Option<ClientSurface>, origin_node: Option<NodeId>) -> Self {
        Self {
            subject: "local_admin".to_string(),
            issuer: None,
            roles: vec!["anvil:ops:admin".to_string()],
            surface,
            origin_node,
        }
    }

    pub fn paired_device(
        device_label: impl Into<String>,
        surface: Option<ClientSurface>,
        origin_node: Option<NodeId>,
    ) -> Self {
        Self {
            subject: format!("device:{}", device_label.into()),
            issuer: None,
            roles: vec!["anvil:ops:device".to_string()],
            surface,
            origin_node,
        }
    }

    pub fn has_role(&self, role: &str) -> bool {
        self.roles.iter().any(|r| r.eq_ignore_ascii_case(role))
    }
}

/// Request to execute a short script on the Leader, a named peer, or `"all"` online nodes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpsCodeExecRequest {
    #[serde(default)]
    pub exec_id: String,
    #[serde(default)]
    pub language: OpsCodeLanguage,
    pub code: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    /// Target selector: `None`/`"local"` for Leader, a peer label or `node_id` (e.g. `"archlinux"`),
    /// comma-separated node labels/IDs, or `"all"` for every online cluster node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_node: Option<String>,
    #[serde(default)]
    pub principal: OpsCallerPrincipal,
}

/// Completed execution result from one cluster node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpsCodeNodeResult {
    pub exec_id: String,
    pub node_id: NodeId,
    pub node_label: String,
    pub language: OpsCodeLanguage,
    pub ok: bool,
    pub exit_code: i32,
    #[serde(default)]
    pub timed_out: bool,
    #[serde(default)]
    pub cancelled: bool,
    #[serde(default)]
    pub truncated: bool,
    pub duration_ms: u64,
    #[serde(default)]
    pub stdout: String,
    #[serde(default)]
    pub stderr: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Aggregate result returned by `ClientRequest::RunOpsCode` and the `run_ops_code` tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpsCodeBatchResult {
    pub exec_id: String,
    pub language: OpsCodeLanguage,
    pub all_ok: bool,
    pub results: Vec<OpsCodeNodeResult>,
}

/// Read-only inspection summary of a node's active ops code execution policy & runtimes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpsPolicySummary {
    pub mode: OpsCodeMode,
    pub require_cluster_token_for_remote: bool,
    pub max_timeout_secs: u64,
    pub default_timeout_secs: u64,
    pub max_output_bytes: usize,
    pub max_concurrent: usize,
    pub allowed_languages: Vec<OpsCodeLanguage>,
    pub available_interpreters: Vec<OpsCodeLanguage>,
    pub custom_authorizer_attached: bool,
}

/// Client-to-peer control frame sent from Leader to a target peer over `GET /v1/peer/ops/ws`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PeerOpsWsClientFrame {
    Start { request: OpsCodeExecRequest },
    Cancel { exec_id: String },
}

/// Peer-to-leader streaming frame sent back over `GET /v1/peer/ops/ws`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "frame", rename_all = "snake_case")]
pub enum PeerOpsWsServerFrame {
    Started {
        exec_id: String,
        node_id: NodeId,
        node_label: String,
        language: OpsCodeLanguage,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pid: Option<u32>,
    },
    Chunk {
        exec_id: String,
        node_id: NodeId,
        node_label: String,
        stream: OpsStreamKind,
        seq: u64,
        data: String,
    },
    Finished {
        result: OpsCodeNodeResult,
    },
    Error {
        exec_id: String,
        message: String,
    },
}
