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
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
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
