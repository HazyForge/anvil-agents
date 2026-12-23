//! Wire types for cluster-wide browser & CUA (`cua-driver` + BrowserOS neo + managed Chromium)
//! provisioning, remote peer MCP/CUA proxying, and Live Browser Handoff sessions.

use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::node::NodeId;

/// Execution backend selected for a browser / CUA automation session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserBackendKind {
    /// Hybrid default: prefer local signed-in BrowserOS neo when targeting the local machine and
    /// reachable; otherwise use `cua-driver` MCP + managed Chromium on the target machine (falling
    /// back to direct Chromium CDP when `cua-driver` is not yet installed).
    #[default]
    Auto,
    /// User's signed-in BrowserOS neo MCP server (HTTP `BROWSEROS_MCP_URL` or WSL bridge).
    BrowserOsNeo,
    /// `trycua/cua` (`cua-driver` MCP server) driving Chromium + native apps on the target node.
    CuaDriver,
    /// Direct managed Chromium + Chrome DevTools Protocol (CDP) session on the target node.
    ChromiumCdp,
}

impl BrowserBackendKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::BrowserOsNeo => "browseros_neo",
            Self::CuaDriver => "cua_driver",
            Self::ChromiumCdp => "chromium_cdp",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" | "hybrid" => Some(Self::Auto),
            "browseros" | "browseros_neo" | "browseros-neo" | "neo" => Some(Self::BrowserOsNeo),
            "cua" | "cua_driver" | "cua-driver" | "trycua" => Some(Self::CuaDriver),
            "chromium" | "cdp" | "chromium_cdp" | "chromium-cdp" | "chrome" => {
                Some(Self::ChromiumCdp)
            }
            _ => None,
        }
    }
}

impl fmt::Display for BrowserBackendKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Request to install/verify a browser + `cua-driver` + virtual display stack on one or more nodes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserStackInstallRequest {
    /// Target selector: `None`/`"local"` for Leader, peer label/node_id (`"archlinux"`),
    /// comma-separated targets, or `"all"` online cluster nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_node: Option<String>,
    /// Install Chromium (and Linux Xvfb/AT-SPI dependencies when headless). Defaults to `true`.
    #[serde(default = "default_true")]
    pub install_browser: bool,
    /// Install `trycua/cua` Rust `cua-driver`. Defaults to `true`.
    #[serde(default = "default_true")]
    pub install_cua_driver: bool,
    /// Ensure virtual X11 display (`Xvfb` + `xauth` + `at-spi2-core`) on Linux. Defaults to `true`.
    #[serde(default = "default_true")]
    pub include_virtual_display: bool,
    /// Optional timeout in seconds (defaults to 300s).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
}

impl Default for BrowserStackInstallRequest {
    fn default() -> Self {
        Self {
            target_node: None,
            install_browser: true,
            install_cua_driver: true,
            include_virtual_display: true,
            timeout_secs: Some(300),
        }
    }
}

/// Observed browser & CUA tooling state on one cluster node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserNodeStatusDto {
    pub node_id: NodeId,
    pub node_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cua_driver_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cua_driver_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xvfb_path: Option<String>,
    #[serde(default)]
    pub browseros_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_cdp_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_display: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
}

/// Installation outcome for one cluster node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserStackNodeResult {
    pub node_id: NodeId,
    pub node_label: String,
    pub ok: bool,
    pub exit_code: i32,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cua_driver_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cua_driver_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xvfb_path: Option<String>,
    #[serde(default)]
    pub browseros_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doctor_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities_after: Vec<String>,
    #[serde(default)]
    pub stdout_excerpt: String,
    #[serde(default)]
    pub stderr_excerpt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Aggregate result across all targeted cluster nodes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserStackInstallBatchResult {
    pub exec_id: String,
    pub all_ok: bool,
    pub results: Vec<BrowserStackNodeResult>,
}

/// Lifecycle state of a Live Browser Handoff session (human takeover for auth/MFA/OAuth/CAPTCHA).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserHandoffStatus {
    WaitingForUser,
    Completed,
    Closed,
}

impl BrowserHandoffStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WaitingForUser => "waiting_for_user",
            Self::Completed => "completed",
            Self::Closed => "closed",
        }
    }
}

/// Durable metadata for an active or completed Live Browser Handoff session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserHandoffSessionDto {
    pub session_id: String,
    pub node_id: NodeId,
    pub node_label: String,
    /// Optional project that triggered this browser handoff (e.g. `"hazy-trade"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub backend: BrowserBackendKind,
    pub title: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_title: Option<String>,
    /// Optional OAuth authorization URL the user can also open directly in their own browser.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_url: Option<String>,
    /// Optional loopback callback port listening on `node_id` (e.g. `1455` for Codex/Pi OAuth)
    /// so Studio/Mobile can relay a pasted `http://localhost:<port>/...` callback directly to the target node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callback_port: Option<u16>,
    /// Managed browser profile slug (e.g. `"default"` or `"ops"`).
    #[serde(default = "default_profile")]
    pub profile: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cdp_port: Option<u16>,
    /// Whether live interactive screenshot + click/type takeover is available via CDP.
    #[serde(default)]
    pub interactive_stream: bool,
    pub status: BrowserHandoffStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_note: Option<String>,
    /// Optional coding harness associated with an in-app sign-in flow (`codex`, `claude`, `pi`, `gemini`, `agy`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    /// Optional provider / quota pool targeted by this login flow (e.g. `google-ai-ultra`, `openai-codex`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_provider: Option<String>,
    /// Lifecycle status of the harness sign-in flow (`starting`, `awaiting_user`, `verifying`, `verified`, `failed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_status: Option<String>,
    /// Optional one-time device verification code for headless device-auth flows (never logged).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_code: Option<String>,
    /// Redacted summary if starting or verifying the harness login flow failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_error: Option<String>,
    /// Timestamp when credentials were verified and any matching auth latch was cleared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Request to start an interactive in-app harness login / re-authentication flow on a target node.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartHarnessLoginRequest {
    /// Target coding harness: `codex`, `claude`, `pi`, `gemini`, or `agy`.
    pub harness: String,
    /// Target node selector (`None`/`"local"`, `node_id`, or peer label such as `"archlinux"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_node: Option<String>,
    /// Optional provider slug (used by `pi auth login <provider>`, defaults to `"google-ai-ultra"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Request headless device-code login mode when supported (`codex login --device-auth`, `pi --no-browser`).
    #[serde(default)]
    pub device_auth: bool,
    /// Optional project context associated with this sign-in request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// Optional managed browser profile slug (defaults to `auth-<harness>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
}

/// Result returned when starting, polling, or verifying a harness login flow on a node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessLoginVerifyResult {
    pub node_id: NodeId,
    pub node_label: String,
    pub harness: String,
    pub credentials_present: bool,
    pub verified: bool,
    pub login_active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ready_harnesses: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cleared_pools: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callback_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Live rendered frame + browser state returned to Studio / Mobile for interactive takeover.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserHandoffFrameDto {
    pub session_id: String,
    pub node_id: NodeId,
    pub node_label: String,
    pub mime_type: String,
    pub image_base64: String,
    pub width: u32,
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_title: Option<String>,
    pub status: BrowserHandoffStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Interactive input action sent from Studio / Mobile into a Live Browser Handoff session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum BrowserHandoffInput {
    Click {
        x: f64,
        y: f64,
    },
    DoubleClick {
        x: f64,
        y: f64,
    },
    RightClick {
        x: f64,
        y: f64,
    },
    Move {
        x: f64,
        y: f64,
    },
    Scroll {
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
    },
    TypeText {
        text: String,
    },
    KeyPress {
        key: String,
    },
    Navigate {
        url: String,
    },
    ResizeViewport {
        width: u32,
        height: u32,
    },
    Back,
    Forward,
    Reload,
}

/// Tool schema description returned by `PeerBrowserRpcRequest::ListCuaTools`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteMcpToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

/// Authenticated peer-to-peer browser / CUA RPC served at `POST /v1/peer/browser/rpc`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PeerBrowserRpcRequest {
    /// Probe installed browser, `cua-driver`, `Xvfb`, BrowserOS neo, and active managed CDP port.
    InspectStatus,
    /// Ensure a persistent-profile managed Chromium (+ Xvfb if headless Linux) is running locally.
    EnsureManagedBrowser {
        #[serde(default = "default_profile")]
        profile: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start_url: Option<String>,
        #[serde(default = "default_viewport_w")]
        viewport_width: u32,
        #[serde(default = "default_viewport_h")]
        viewport_height: u32,
    },
    /// Discover MCP tools advertised by local `cua-driver mcp` (attached to managed Xvfb DISPLAY if any).
    ListCuaTools {
        #[serde(default = "default_profile")]
        profile: String,
    },
    /// Execute one tool against local `cua-driver mcp` (or `cua-driver call` fallback).
    CallCuaTool {
        #[serde(default = "default_profile")]
        profile: String,
        tool_name: String,
        #[serde(default)]
        arguments: Value,
    },
    /// Capture a live JPEG screenshot + URL/title from this node's managed Chromium CDP session.
    CaptureCdpFrame {
        #[serde(default = "default_profile")]
        profile: String,
        #[serde(default)]
        session_id: String,
    },
    /// Dispatch a live interactive mouse/keyboard/navigation input to this node's managed Chromium CDP session.
    DispatchCdpInput {
        #[serde(default = "default_profile")]
        profile: String,
        #[serde(default)]
        session_id: String,
        input: BrowserHandoffInput,
    },
    /// Read a compact page summary (URL, title, visible text excerpt, interactive elements) via CDP.
    InspectCdpPage {
        #[serde(default = "default_profile")]
        profile: String,
    },
    /// Relay a localhost OAuth callback URL (`http://localhost:<port>/...`) directly to this node's
    /// local loopback listener (e.g. `pi /login` or `codex login` running on `archlinux`).
    RelayOAuthCallback {
        callback_url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_port: Option<u16>,
    },
    /// Cleanly stop the managed browser & any Anvil-started Xvfb for `profile`.
    StopManagedBrowser {
        #[serde(default = "default_profile")]
        profile: String,
    },
    /// Start a coding harness login CLI on this node (`codex`, `claude`, `pi`, `gemini`, `agy`),
    /// capturing its OAuth authorization URL, loopback callback port, and/or device code.
    StartHarnessLogin {
        login_id: String,
        harness: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
        #[serde(default)]
        device_auth: bool,
    },
    /// Poll an active/finished harness login flow, optionally verifying credentials and clearing
    /// matching `AuthError` latches on this node.
    CheckHarnessLogin {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        login_id: Option<String>,
        harness: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
        #[serde(default)]
        verify_and_clear: bool,
    },
    /// Deliver pasted authorization input (e.g. `code#state`) to an active login CLI's stdin.
    DeliverHarnessLoginInput {
        login_id: String,
        text: String,
    },
    /// Terminate an active harness login CLI process and delete temporary capture scripts.
    CancelHarnessLogin {
        login_id: String,
    },
}

/// Response returned from `POST /v1/peer/browser/rpc`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PeerBrowserRpcResponse {
    Status(BrowserNodeStatusDto),
    ManagedBrowserReady {
        profile: String,
        cdp_port: u16,
        browser_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        current_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        page_title: Option<String>,
        reused_existing: bool,
    },
    CuaTools {
        server_name: String,
        tools: Vec<RemoteMcpToolSpec>,
    },
    CuaToolResult {
        content: String,
        is_error: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        image_data_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        structured_content: Option<Value>,
    },
    Frame(BrowserHandoffFrameDto),
    PageSummary {
        url: String,
        title: String,
        text_excerpt: String,
        elements: Vec<Value>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        console_errors: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        failed_resources: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        broken_images: Vec<String>,
    },
    OAuthCallbackRelayed {
        status_code: u16,
        target_url: String,
        body_excerpt: String,
    },
    HarnessLoginStatus(HarnessLoginVerifyResult),
    Ack {
        message: String,
    },
    Error {
        message: String,
    },
}

fn default_true() -> bool {
    true
}

fn default_profile() -> String {
    "default".to_string()
}

fn default_viewport_w() -> u32 {
    1280
}

fn default_viewport_h() -> u32 {
    800
}

/// Canonical list of coding harnesses supported by in-app login / re-auth flows.
pub const SUPPORTED_AUTH_HARNESSES: &[&str] = &["codex", "claude", "pi", "gemini", "agy"];

/// Normalize a user- or UI-supplied harness identifier to one of [`SUPPORTED_AUTH_HARNESSES`].
pub fn normalize_auth_harness(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "codex" | "openai-codex" | "openai" => Some("codex"),
        "claude" | "claude-cli" | "anthropic" | "anthropic-claude" => Some("claude"),
        "pi" | "opencode" => Some("pi"),
        "gemini" | "gemini-cli" => Some("gemini"),
        "agy" | "antigravity" => Some("agy"),
        _ => None,
    }
}

/// Map a subscription quota pool identifier (from `SubscriptionQuotaDto.provider`) to the
/// canonical `(harness, optional_provider)` pair used to start an in-app login flow.
pub fn harness_login_target_for_quota_pool(pool: &str) -> Option<(&'static str, Option<&'static str>)> {
    let lower = pool.trim().to_ascii_lowercase();
    match lower.as_str() {
        "openai-codex" => Some(("codex", None)),
        "anthropic-claude" => Some(("claude", None)),
        "google-ai-ultra-external" => Some(("pi", Some("google-ai-ultra"))),
        "google-ai-ultra" | "antigravity-3p" => Some(("agy", None)),
        p if p.starts_with("antigravity-") => Some(("agy", None)),
        "google-gemini-api" => Some(("gemini", None)),
        _ => None,
    }
}

/// Normalize a `pi auth login <provider>` target (mapping pool slugs to CLI provider names).
pub fn normalize_pi_auth_provider(raw: Option<&str>) -> String {
    let trimmed = raw.map(str::trim).unwrap_or("");
    if trimmed.is_empty() {
        return "google-ai-ultra".to_string();
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "google-ai-ultra-external" | "google-ai-ultra" | "google-ultra" | "google" => {
            "google-ai-ultra".to_string()
        }
        "openai-codex" | "codex" | "openai" => "openai-codex".to_string(),
        "anthropic-claude" | "anthropic" | "claude" => "anthropic".to_string(),
        other => other
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .take(64)
            .collect(),
    }
}

/// Quota pool key(s) whose `AuthError` exhaustion latches should be cleared once `harness`
/// verifies fresh local credentials.
pub fn auth_pools_for_harness(harness: &str, provider: Option<&str>) -> Vec<&'static str> {
    match normalize_auth_harness(harness) {
        Some("codex") => vec!["openai-codex"],
        Some("claude") => vec!["anthropic-claude"],
        Some("pi") => match normalize_pi_auth_provider(provider).as_str() {
            "openai-codex" => vec!["openai-codex"],
            "anthropic" => vec!["anthropic-claude"],
            _ => vec!["google-ai-ultra-external"],
        },
        Some("agy") => vec!["google-ai-ultra", "antigravity-3p"],
        Some("gemini") => vec!["google-ai-ultra", "google-gemini-api"],
        _ => Vec::new(),
    }
}

fn is_sensitive_query_key(key: &str) -> bool {
    matches!(
        key.trim().to_ascii_lowercase().as_str(),
        "code"
            | "state"
            | "access_token"
            | "refresh_token"
            | "id_token"
            | "token"
            | "code_verifier"
            | "code_challenge"
            | "client_secret"
            | "api_key"
            | "apikey"
            | "key"
            | "session_token"
            | "jwt"
            | "password"
            | "sig"
            | "signature"
            | "auth"
    )
}

fn is_loopback_host(host: &str) -> bool {
    let lower = host.trim().to_ascii_lowercase();
    lower == "localhost" || lower == "127.0.0.1" || lower == "[::1]" || lower == "::1"
}

/// Redact sensitive query parameters and fragments from URLs before storing, displaying, or logging.
/// For loopback callback URLs (`localhost` / `127.0.0.1` / `[::1]`), drops the entire query string.
pub fn redact_sensitive_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return redact_auth_secrets(trimmed);
    };
    let rest_no_frag = rest.split('#').next().unwrap_or(rest);
    let (authority_and_path, query_opt) = match rest_no_frag.split_once('?') {
        Some((ap, q)) => (ap, Some(q)),
        None => (rest_no_frag, None),
    };
    let authority = authority_and_path
        .split('/')
        .next()
        .unwrap_or(authority_and_path);
    let host = if authority.starts_with('[') {
        authority
            .split(']')
            .next()
            .map(|h| format!("{h}]"))
            .unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or(authority).to_string()
    };
    let Some(query) = query_opt else {
        return format!("{scheme}://{authority_and_path}");
    };
    if query.is_empty() {
        return format!("{scheme}://{authority_and_path}");
    }
    if is_loopback_host(&host) {
        return format!("{scheme}://{authority_and_path}?[redacted]");
    }
    let mut kept = Vec::new();
    let mut redacted_any = false;
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let k = pair.split('=').next().unwrap_or(pair);
        if is_sensitive_query_key(k) {
            redacted_any = true;
            kept.push(format!("{k}=[redacted]"));
        } else {
            kept.push(pair.to_string());
        }
    }
    if !redacted_any && kept.is_empty() {
        format!("{scheme}://{authority_and_path}")
    } else {
        format!("{scheme}://{authority_and_path}?{}", kept.join("&"))
    }
}

/// Validate an OAuth initiation URL before surfacing it to an authenticated client.
/// Refuses non-http(s) schemes and URLs that already contain authorization codes, tokens, or secrets.
pub fn sanitize_oauth_initiation_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let (scheme, rest) = trimmed.split_once("://")?;
    let scheme_lc = scheme.to_ascii_lowercase();
    if scheme_lc != "https" && scheme_lc != "http" {
        return None;
    }
    if rest.is_empty() || trimmed.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return None;
    }
    if let Some((_, query)) = rest.split('#').next().unwrap_or(rest).split_once('?') {
        for pair in query.split('&') {
            let k = pair
                .split('=')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if matches!(
                k.as_str(),
                "code"
                    | "access_token"
                    | "refresh_token"
                    | "id_token"
                    | "client_secret"
                    | "code_verifier"
                    | "api_key"
                    | "password"
            ) {
                return None;
            }
        }
    }
    Some(trimmed.to_string())
}

/// Redact tokens, authorization codes, cookies, JWTs, API keys, and sensitive URL query strings
/// from arbitrary diagnostic or error text before returning or logging it.
pub fn redact_auth_secrets(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for chunk in raw.split_inclusive(char::is_whitespace) {
        let trimmed_end = chunk.trim_end();
        let ws = &chunk[trimmed_end.len()..];
        let cleaned = redact_secret_token(trimmed_end);
        out.push_str(&cleaned);
        out.push_str(ws);
    }
    out
}

fn redact_secret_token(tok: &str) -> String {
    if tok.is_empty() {
        return String::new();
    }
    let lower = tok.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let trimmed = tok.trim_end_matches(|c| matches!(c, ',' | '.' | ')' | ']' | '"' | '\''));
        let suffix = &tok[trimmed.len()..];
        return format!("{}{}", redact_sensitive_url(trimmed), suffix);
    }
    if tok.starts_with("sk-") && tok.len() > 12 {
        return "[redacted-api-key]".to_string();
    }
    if tok.starts_with("ya29.") && tok.len() > 12 {
        return "[redacted-token]".to_string();
    }
    if tok.starts_with("eyJ") && tok.split('.').count() == 3 && tok.len() > 24 {
        return "[redacted-jwt]".to_string();
    }
    for prefix in [
        "code=",
        "state=",
        "access_token=",
        "refresh_token=",
        "id_token=",
        "client_secret=",
        "code_verifier=",
        "api_key=",
        "token=",
        "authorization:",
        "cookie:",
        "set-cookie:",
    ] {
        if let Some(idx) = lower.find(prefix) {
            let head = &tok[..idx + prefix.len()];
            return format!("{head}[redacted]");
        }
    }
    if let Some((left, right)) = tok.split_once('#')
        && left.len() >= 12
        && right.len() >= 8
        && left
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && right
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return "[redacted-code#state]".to_string();
    }
    tok.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_auth_harnesses_and_quota_pool_targets() {
        assert_eq!(normalize_auth_harness("Codex"), Some("codex"));
        assert_eq!(normalize_auth_harness("claude-cli"), Some("claude"));
        assert_eq!(normalize_auth_harness("pi"), Some("pi"));
        assert_eq!(normalize_auth_harness("gemini-cli"), Some("gemini"));
        assert_eq!(normalize_auth_harness("antigravity"), Some("agy"));
        assert_eq!(normalize_auth_harness("unknown-tool"), None);

        assert_eq!(
            harness_login_target_for_quota_pool("openai-codex"),
            Some(("codex", None))
        );
        assert_eq!(
            harness_login_target_for_quota_pool("anthropic-claude"),
            Some(("claude", None))
        );
        assert_eq!(
            harness_login_target_for_quota_pool("google-ai-ultra-external"),
            Some(("pi", Some("google-ai-ultra")))
        );
        assert_eq!(
            harness_login_target_for_quota_pool("antigravity-3p"),
            Some(("agy", None))
        );
        assert_eq!(
            auth_pools_for_harness("pi", Some("google-ai-ultra")),
            vec!["google-ai-ultra-external"]
        );
        assert_eq!(
            auth_pools_for_harness("pi", Some("openai-codex")),
            vec!["openai-codex"]
        );
    }

    #[test]
    fn redacts_callback_urls_tokens_and_code_hash_state() {
        assert_eq!(
            redact_sensitive_url("http://127.0.0.1:1455/auth/callback?code=secret&state=xyz#frag"),
            "http://127.0.0.1:1455/auth/callback?[redacted]"
        );
        assert_eq!(
            redact_sensitive_url(
                "https://auth.example.com/oauth?client_id=abc&code=secret&state=s1"
            ),
            "https://auth.example.com/oauth?client_id=abc&code=[redacted]&state=[redacted]"
        );
        assert!(
            sanitize_oauth_initiation_url("https://auth.example.com/oauth?code=secret").is_none()
        );
        assert!(
            sanitize_oauth_initiation_url("https://auth.example.com/oauth?client_id=abc&state=s1")
                .is_some()
        );
        let msg = redact_auth_secrets(
            "failed GET http://localhost:1455/cb?code=abc123&state=s1 with sk-1234567890abcdef and abcdefghijkl#state12345",
        );
        assert!(!msg.contains("abc123"));
        assert!(!msg.contains("sk-1234567890abcdef"));
        assert!(!msg.contains("state12345"));
    }
}
