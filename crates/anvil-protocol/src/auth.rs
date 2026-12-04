use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::cursor::ClientSurface;

/// Paired remote client device record (raw token is never stored in SQLite; only SHA-256 hash).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedDeviceDto {
    pub device_id: String,
    pub label: String,
    pub surface: ClientSurface,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<DateTime<Utc>>,
}

/// Short-lived one-time pairing code issued by a trusted local operator for a mobile/TUI/desktop client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingCodeDto {
    pub code: String,
    pub label: String,
    pub surface: ClientSurface,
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
