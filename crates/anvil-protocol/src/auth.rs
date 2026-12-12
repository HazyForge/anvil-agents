use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::cursor::ClientSurface;

/// Fine-grained authorization scope separating read-only observation, normal execution,
/// and privileged administrative actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthScope {
    /// Read-only access to health, cluster status, chat timelines, projects, and event streams.
    View,
    /// Interactive execution: sending chat messages, managing project work items, answering prompts.
    Execute,
    /// Full administrative control: ops code execution, runtime reset, profile/snapshot mutations,
    /// peer/mesh changes, device pairing/revocation, notification hooks, and workspace binding.
    Admin,
}

impl AuthScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::View => "view",
            Self::Execute => "execute",
            Self::Admin => "admin",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "view" | "read" | "readonly" | "read_only" | "observer" => Some(Self::View),
            "execute" | "exec" | "write" | "operator" => Some(Self::Execute),
            "admin" | "root" | "full" => Some(Self::Admin),
            _ => None,
        }
    }

    /// Default scopes granted to newly paired remote devices when none are specified.
    pub fn default_paired() -> Vec<Self> {
        vec![Self::View, Self::Execute]
    }

    /// Full administrative scope set (e.g. trusted local UDS operator or explicit admin token).
    pub fn full_admin() -> Vec<Self> {
        vec![Self::View, Self::Execute, Self::Admin]
    }

    /// Whether a granted scope set satisfies `required`.
    pub fn set_allows(granted: &[Self], required: Self) -> bool {
        match required {
            Self::View => granted
                .iter()
                .any(|s| matches!(s, Self::View | Self::Execute | Self::Admin)),
            Self::Execute => granted
                .iter()
                .any(|s| matches!(s, Self::Execute | Self::Admin)),
            Self::Admin => granted.contains(&Self::Admin),
        }
    }

    /// Deduplicate and normalize a scope list (falling back to `[View]` if empty).
    pub fn normalize_list(mut scopes: Vec<Self>) -> Vec<Self> {
        if scopes.is_empty() {
            return vec![Self::View];
        }
        if scopes.contains(&Self::Admin) {
            return Self::full_admin();
        }
        if scopes.contains(&Self::Execute) && !scopes.contains(&Self::View) {
            scopes.push(Self::View);
        }
        scopes.sort();
        scopes.dedup();
        scopes
    }
}

fn default_paired_scopes() -> Vec<AuthScope> {
    AuthScope::default_paired()
}

/// Paired remote client device record (raw token is never stored in SQLite; only SHA-256 hash).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedDeviceDto {
    pub device_id: String,
    pub label: String,
    pub surface: ClientSurface,
    #[serde(default = "default_paired_scopes")]
    pub scopes: Vec<AuthScope>,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<DateTime<Utc>>,
}

/// Live connected remote or local client session tracked by `anvil-agentd`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveSessionDto {
    pub session_id: String,
    /// `"ws"`, `"http"`, or `"uds"`.
    pub transport: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    pub device_label: String,
    #[serde(default)]
    pub surface: ClientSurface,
    pub remote_addr: String,
    /// `"admin"`, `"paired_device"`, or `"loopback"`.
    pub auth_kind: String,
    #[serde(default)]
    pub scopes: Vec<AuthScope>,
    pub connected_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
}

/// Short-lived one-time pairing code issued by a trusted local operator for a mobile/TUI/desktop client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingCodeDto {
    pub code: String,
    pub label: String,
    pub surface: ClientSurface,
    #[serde(default = "default_paired_scopes")]
    pub scopes: Vec<AuthScope>,
    pub expires_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_hint: Option<String>,
}

/// One-time response when a client exchanges a pairing code for a persistent bearer token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimedDeviceTokenDto {
    pub device: PairedDeviceDto,
    pub token: String,
}

/// Async notification delivery target for blockers, questions, or completed results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum NotificationHookTarget {
    /// POST JSON payload to an HTTP/HTTPS webhook (e.g. ntfy, Pushover, APNs relay, Slack/Discord bridge).
    Webhook {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bearer_token: Option<String>,
    },
    /// Execute a local notification command (e.g. `notify-send`, custom script) receiving JSON on stdin.
    Command {
        program: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
    },
}

/// Registered notification hook configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationHookDto {
    pub hook_id: String,
    pub label: String,
    pub target: NotificationHookTarget,
    /// Optional outbound kind filter (e.g. `["blocker", "question", "result"]`). Empty matches all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<String>,
    #[serde(default)]
    pub requires_reply_only: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}
