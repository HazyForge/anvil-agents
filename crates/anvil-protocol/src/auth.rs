use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::cursor::ClientSurface;
use crate::workbench::{InboxCategory, InboxSeverity};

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

impl NotificationHookDto {
    /// Return a copy safe for external API/RPC responses with secret webhook bearer tokens redacted.
    #[must_use]
    pub fn redacted(&self) -> Self {
        let mut cloned = self.clone();
        if let NotificationHookTarget::Webhook { bearer_token, .. } = &mut cloned.target
            && bearer_token.as_deref().is_some_and(|s| !s.is_empty())
        {
            *bearer_token = Some("[REDACTED]".to_string());
        }
        cloned
    }
}

fn default_true() -> bool {
    true
}

/// Default Apple bundle identifier for the native Anvil Agents iOS app.
pub const DEFAULT_IOS_BUNDLE_ID: &str = "io.hazyforge.anvilchat";

/// Mobile push delivery platform.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PushPlatform {
    #[default]
    Apns,
}

impl PushPlatform {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Apns => "apns",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "apns" | "ios" | "apple" => Some(Self::Apns),
            _ => None,
        }
    }
}

/// Target APNs environment (`production` for TestFlight/App Store, `sandbox` for Xcode debug).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApnsEnvironment {
    #[default]
    Production,
    Sandbox,
}

impl ApnsEnvironment {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Production => "production",
            Self::Sandbox => "sandbox",
        }
    }

    pub const fn host(self) -> &'static str {
        match self {
            Self::Production => "https://api.push.apple.com",
            Self::Sandbox => "https://api.sandbox.push.apple.com",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "production" | "prod" | "release" | "testflight" => Some(Self::Production),
            "sandbox" | "dev" | "development" | "debug" => Some(Self::Sandbox),
            _ => None,
        }
    }
}

fn default_push_categories() -> Vec<InboxCategory> {
    InboxCategory::default_push_categories()
}

fn default_push_min_severity() -> InboxSeverity {
    InboxSeverity::Low
}

/// Per-device notification filtering preferences stored alongside the registered push token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushPreferencesDto {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Curated Execution Inbox categories that trigger push notifications on this device.
    #[serde(default = "default_push_categories")]
    pub categories: Vec<InboxCategory>,
    /// Minimum severity threshold (defaults to `Low` so all selected action-needed categories fire).
    #[serde(default = "default_push_min_severity")]
    pub min_severity: InboxSeverity,
    /// Optional toggle to also notify on general outbound chat messages that do not require a reply.
    #[serde(default)]
    pub include_chat_messages: bool,
}

impl Default for PushPreferencesDto {
    fn default() -> Self {
        Self {
            enabled: true,
            categories: InboxCategory::default_push_categories(),
            min_severity: InboxSeverity::Low,
            include_chat_messages: false,
        }
    }
}

impl PushPreferencesDto {
    pub fn matches_inbox_item(&self, category: InboxCategory, severity: InboxSeverity) -> bool {
        if !self.enabled {
            return false;
        }
        if severity.urgency_level() < self.min_severity.urgency_level() {
            return false;
        }
        self.categories.contains(&category)
    }
}

/// Safe metadata describing one registered mobile push device (never exposes full raw device token).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevicePushRegistrationDto {
    pub device_id: String,
    pub device_label: String,
    #[serde(default)]
    pub platform: PushPlatform,
    /// Last 8 hex characters of the registered device token for debugging without exposing the full token.
    pub token_suffix: String,
    pub bundle_id: String,
    #[serde(default)]
    pub environment: ApnsEnvironment,
    #[serde(default)]
    pub preferences: PushPreferencesDto,
    pub registered_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_pushed_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub invalidated: bool,
}

/// Safe status summary of the daemon's APNs configuration (never exposes `.p8` key material).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApnsStatusDto {
    pub configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_id: Option<String>,
    pub bundle_id: String,
    #[serde(default)]
    pub default_environment: ApnsEnvironment,
    #[serde(default)]
    pub registered_device_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_delivery_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_delivery_error: Option<String>,
}

/// Admin-only input payload to persist Apple APNs `.p8` JWT signing credentials on the Leader daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApnsConfigInputDto {
    pub key_id: String,
    pub team_id: String,
    #[serde(default = "default_ios_bundle_id")]
    pub bundle_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_key_pem: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_key_path: Option<String>,
    #[serde(default)]
    pub default_environment: ApnsEnvironment,
}

fn default_ios_bundle_id() -> String {
    DEFAULT_IOS_BUNDLE_ID.to_string()
}

/// Result summary returned by `SendTestPush`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushTestResultDto {
    pub attempted: usize,
    pub delivered: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
}
