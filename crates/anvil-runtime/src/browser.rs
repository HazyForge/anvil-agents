//! Canonical per-node Browser, `trycua/cua` (`cua-driver`), BrowserOS neo, CDP, and Live Browser
//! Handoff runtime manager (`BrowserRuntimeManager`).
//!
//! Responsibilities:
//! - Generate idempotent cross-distro installation scripts (`pacman`, `apt-get`, `dnf`, `brew` +
//!   official Rust `cua-driver` installer + `Xvfb`/`at-spi2-core` for headless Linux).
//! - Manage persistent-profile Chromium (+ optional `Xvfb` virtual display) with local CDP access.
//! - Connect to `cua-driver mcp` (via `harness-mcp`) locally OR expose every primitive over
//!   `PeerBrowserRpcRequest` so the Leader can drive `cua-driver` + Chromium transparently on any
//!   remote cluster peer (e.g. `archlinux`, `mac-studio`).
//! - Connect to local signed-in **BrowserOS neo** MCP (`BROWSEROS_MCP_URL` or WSL bridge) with
//!   automatic `BrowserOsSessionHook` session propagation.
//! - Provide live interactive CDP screenshot/click/type/scroll takeover & loopback-only OAuth
//!   callback relay (`http://127.0.0.1:<port>/...`) for human-in-the-loop sign-ins, MFA, and CAPTCHAs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anvil_protocol::{
    BrowserHandoffFrameDto, BrowserHandoffInput, BrowserHandoffSessionDto, BrowserHandoffStatus,
    BrowserNodeStatusDto, BrowserStackInstallRequest, NodeId, PeerBrowserRpcRequest,
    PeerBrowserRpcResponse, RemoteMcpToolSpec, redact_auth_secrets, redact_sensitive_url,
};
use async_trait::async_trait;
use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use harness::adapters::McpClient;
use harness::mcp::rmcp::model::{ClientCapabilities, ClientConfig, Implementation};
use harness::prelude::*;
use serde_json::{Map, Value, json};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;
use tokio_tungstenite::tungstenite::Message as WsMsg;
use tracing::{debug, warn};

use crate::capabilities::{
    LocalBrowserOsEndpoint, detect_local_browser_binary, detect_local_browseros_neo,
    detect_local_cua_driver_binary, detect_local_xvfb_binary, probe_local_platform,
};

const INSTALL_JSON_PREFIX: &str = "ANVIL_BROWSER_INSTALL_JSON=";
const MAX_HANDOFF_SESSIONS: usize = 64;

/// Parsed machine-readable summary line emitted at the end of [`build_browser_stack_install_script`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedInstallSummary {
    pub browser_path: Option<String>,
    pub browser_version: Option<String>,
    pub cua_driver_path: Option<String>,
    pub cua_driver_version: Option<String>,
    pub xvfb_path: Option<String>,
    pub doctor_summary: Option<String>,
}

/// Build an idempotent, streaming `bash` script that installs a Chromium browser, headless virtual
/// display / accessibility stack (`Xvfb` + `at-spi2-core` on Linux), and the official Rust
/// `trycua/cua` (`cua-driver`) binary on Arch Linux, Ubuntu/Debian, Fedora/RHEL, or macOS.
pub fn build_browser_stack_install_script(req: &BrowserStackInstallRequest) -> String {
    let want_browser = if req.install_browser { "1" } else { "0" };
    let want_cua = if req.install_cua_driver { "1" } else { "0" };
    let want_xvfb = if req.include_virtual_display {
        "1"
    } else {
        "0"
    };

    format!(
        r#"#!/usr/bin/env bash
set -uo pipefail

WANT_BROWSER={want_browser}
WANT_CUA={want_cua}
WANT_XVFB={want_xvfb}

export PATH="$HOME/.local/bin:$HOME/.cua-driver/packages/current:/usr/local/bin:/opt/homebrew/bin:$PATH"

OS_NAME="$(uname -s)"
UID_NOW="$(id -u)"
SUDO=""
if [ "$UID_NOW" -ne 0 ]; then
  if command -v sudo >/dev/null 2>&1 && sudo -n true >/dev/null 2>&1; then
    SUDO="sudo -n"
  fi
fi

is_usable_browser() {{
  local bin="$1"
  [ -n "$bin" ] && [ -x "$bin" ] || return 1
  local sz
  sz="$(wc -c < "$bin" 2>/dev/null || echo 999999)"
  if [ "$sz" -lt 4096 ] && grep -qE "snap install chromium|requires the chromium snap" "$bin" 2>/dev/null; then
    return 1
  fi
  return 0
}}

find_browser() {{
  local cand
  for cand in chromium google-chrome-stable google-chrome chromium-browser brave-browser microsoft-edge; do
    local p
    p="$(command -v "$cand" 2>/dev/null || true)"
    if is_usable_browser "$p"; then
      echo "$p"
      return 0
    fi
  done
  for cand in \
    /usr/bin/chromium /usr/bin/google-chrome-stable /usr/bin/google-chrome /usr/bin/chromium-browser \
    "/Applications/Chromium.app/Contents/MacOS/Chromium" \
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" \
    /opt/homebrew/bin/chromium; do
    if is_usable_browser "$cand"; then
      echo "$cand"
      return 0
    fi
  done
  if [ -d "$HOME/.cache/ms-playwright" ]; then
    local pw
    pw="$(find "$HOME/.cache/ms-playwright" -maxdepth 4 -type f \( -name chrome -o -name Chromium \) -perm -111 2>/dev/null | sort -r | head -n 1 || true)"
    if [ -n "$pw" ] && [ -x "$pw" ]; then
      echo "$pw"
      return 0
    fi
  fi
  return 1
}}

find_cua_driver() {{
  local cand
  for cand in "$(command -v cua-driver 2>/dev/null || true)" "$HOME/.local/bin/cua-driver" "$HOME/.cua-driver/packages/current/cua-driver" /usr/local/bin/cua-driver /opt/homebrew/bin/cua-driver; do
    if [ -n "$cand" ] && [ -x "$cand" ]; then
      echo "$cand"
      return 0
    fi
  done
  return 1
}}

echo "[anvil-browser-install] host=$(hostname 2>/dev/null || echo unknown) os=$OS_NAME uid=$UID_NOW browser=$WANT_BROWSER cua=$WANT_CUA xvfb=$WANT_XVFB"

BROWSER_ERR=""
CUA_ERR=""

if [ "$WANT_BROWSER" = "1" ] || [ "$WANT_XVFB" = "1" ]; then
  EXISTING_BROWSER="$(find_browser || true)"
  EXISTING_XVFB="$(command -v Xvfb 2>/dev/null || true)"

  if [ "$OS_NAME" = "Darwin" ]; then
    if [ "$WANT_BROWSER" = "1" ] && [ -z "$EXISTING_BROWSER" ]; then
      if command -v brew >/dev/null 2>&1; then
        echo "[1/3] Installing Chromium via Homebrew..."
        brew install --cask chromium || BROWSER_ERR="brew install --cask chromium failed"
      else
        BROWSER_ERR="No browser found and Homebrew is unavailable on macOS"
      fi
    fi
  elif [ "$OS_NAME" = "Linux" ]; then
    if command -v pacman >/dev/null 2>&1; then
      PKGS=()
      [ "$WANT_BROWSER" = "1" ] && [ -z "$EXISTING_BROWSER" ] && PKGS+=(chromium ttf-liberation noto-fonts)
      [ "$WANT_XVFB" = "1" ] && PKGS+=(xorg-server-xvfb xorg-xauth at-spi2-core dbus)
      command -v curl >/dev/null 2>&1 || PKGS+=(curl)
      command -v tar >/dev/null 2>&1 || PKGS+=(tar)
      if [ "${{#PKGS[@]}}" -gt 0 ]; then
        if [ "$UID_NOW" -eq 0 ] || [ -n "$SUDO" ]; then
          echo "[1/3] Installing Arch packages via pacman: ${{PKGS[*]}}"
          $SUDO pacman -Sy --noconfirm --needed "${{PKGS[@]}}" || BROWSER_ERR="pacman install failed"
        else
          BROWSER_ERR="pacman requires root or passwordless sudo to install: ${{PKGS[*]}}"
        fi
      fi
    elif command -v apt-get >/dev/null 2>&1; then
      APT_PKGS=()
      [ "$WANT_XVFB" = "1" ] && APT_PKGS+=(xvfb xauth at-spi2-core dbus-x11 fonts-liberation)
      command -v curl >/dev/null 2>&1 || APT_PKGS+=(curl)
      command -v tar >/dev/null 2>&1 || APT_PKGS+=(tar)
      if [ "${{#APT_PKGS[@]}}" -gt 0 ]; then
        if [ "$UID_NOW" -eq 0 ] || [ -n "$SUDO" ]; then
          echo "[1/3] Installing Linux display/AT-SPI dependencies via apt-get: ${{APT_PKGS[*]}}"
          DEBIAN_FRONTEND=noninteractive $SUDO apt-get update -qq || true
          DEBIAN_FRONTEND=noninteractive $SUDO apt-get install -y -qq "${{APT_PKGS[@]}}" || true
        else
          echo "[1/3] Skipping apt-get display deps (no root/passwordless sudo)."
        fi
      fi
      if [ "$WANT_BROWSER" = "1" ] && [ -z "$EXISTING_BROWSER" ]; then
        echo "[1/3] Installing Chromium on Debian/Ubuntu..."
        if [ "$UID_NOW" -eq 0 ] || [ -n "$SUDO" ]; then
          DEBIAN_FRONTEND=noninteractive $SUDO apt-get install -y -qq chromium 2>/dev/null || true
        fi
        EXISTING_BROWSER="$(find_browser || true)"
        if [ -z "$EXISTING_BROWSER" ] && command -v npx >/dev/null 2>&1; then
          echo "[1/3] Falling back to Playwright Chromium binary (avoids Ubuntu snap stub)..."
          npx --yes playwright install chromium || BROWSER_ERR="playwright install chromium failed"
        fi
        if [ -z "$(find_browser || true)" ] && [ -z "$BROWSER_ERR" ]; then
          BROWSER_ERR="Could not install usable non-snap Chromium via apt or Playwright"
        fi
      fi
    elif command -v dnf >/dev/null 2>&1; then
      DNF_PKGS=()
      [ "$WANT_BROWSER" = "1" ] && [ -z "$EXISTING_BROWSER" ] && DNF_PKGS+=(chromium)
      [ "$WANT_XVFB" = "1" ] && DNF_PKGS+=(xorg-x11-server-Xvfb xorg-x11-xauth at-spi2-core dbus-x11)
      command -v curl >/dev/null 2>&1 || DNF_PKGS+=(curl)
      if [ "${{#DNF_PKGS[@]}}" -gt 0 ]; then
        if [ "$UID_NOW" -eq 0 ] || [ -n "$SUDO" ]; then
          echo "[1/3] Installing Fedora/RHEL packages via dnf: ${{DNF_PKGS[*]}}"
          $SUDO dnf install -y "${{DNF_PKGS[@]}}" || BROWSER_ERR="dnf install failed"
        else
          BROWSER_ERR="dnf requires root or passwordless sudo to install: ${{DNF_PKGS[*]}}"
        fi
      fi
    else
      if [ "$WANT_BROWSER" = "1" ] && [ -z "$EXISTING_BROWSER" ]; then
        if command -v npx >/dev/null 2>&1; then
          echo "[1/3] Installing Chromium via Playwright..."
          npx --yes playwright install chromium || BROWSER_ERR="playwright install chromium failed"
        else
          BROWSER_ERR="No supported package manager (pacman/apt-get/dnf/brew) or npx found"
        fi
      fi
    fi
  fi
fi

if [ "$WANT_CUA" = "1" ]; then
  EXISTING_CUA="$(find_cua_driver || true)"
  if [ -n "$EXISTING_CUA" ]; then
    echo "[2/3] cua-driver already installed at $EXISTING_CUA"
  else
    if [ "$UID_NOW" -eq 0 ]; then
      CUA_BIN_DIR="/usr/local/bin"
    else
      CUA_BIN_DIR="$HOME/.local/bin"
    fi
    mkdir -p "$CUA_BIN_DIR"
    echo "[2/3] Installing trycua/cua Rust cua-driver into $CUA_BIN_DIR..."
    if command -v curl >/dev/null 2>&1; then
      CUA_DRIVER_NO_CONNECT=1 CUA_DRIVER_NO_TEST=1 CUA_DRIVER_NO_MODIFY_PATH=1 \
        /bin/bash -c "$(curl -fsSL https://cua.ai/driver/install.sh)" -- \
        --no-connect --no-test --no-modify-path --bin-dir "$CUA_BIN_DIR" \
        || CUA_ERR="cua-driver install script exited non-zero"
    else
      CUA_ERR="curl is required to download cua-driver"
    fi
  fi
fi

echo "[3/3] Verifying installed browser & cua-driver stack..."
FINAL_BROWSER="$(find_browser || true)"
FINAL_BROWSER_VER=""
if [ -n "$FINAL_BROWSER" ]; then
  FINAL_BROWSER_VER="$("$FINAL_BROWSER" --version 2>/dev/null | head -n 1 || true)"
  echo "  browser: $FINAL_BROWSER ($FINAL_BROWSER_VER)"
else
  echo "  browser: NOT FOUND"
fi

FINAL_XVFB="$(command -v Xvfb 2>/dev/null || true)"
echo "  xvfb: ${{FINAL_XVFB:-none}}"

FINAL_CUA="$(find_cua_driver || true)"
FINAL_CUA_VER=""
DOCTOR_OUT=""
if [ -n "$FINAL_CUA" ]; then
  FINAL_CUA_VER="$("$FINAL_CUA" --version 2>/dev/null | head -n 1 || true)"
  echo "  cua-driver: $FINAL_CUA ($FINAL_CUA_VER)"
  DOCTOR_OUT="$("$FINAL_CUA" doctor 2>&1 | tr '\n' ' ' | cut -c1-320 || true)"
  echo "  cua-driver doctor: $DOCTOR_OUT"
else
  echo "  cua-driver: NOT FOUND"
fi

json_escape() {{
  local s="$1"
  s="${{s//\\/\\\\}}"
  s="${{s//\"/\\\"}}"
  s="${{s//$'\n'/ }}"
  s="${{s//$'\r'/ }}"
  s="${{s//$'\t'/ }}"
  printf '%s' "$s"
}}

printf '{INSTALL_JSON_PREFIX}{{"browser_path":"%s","browser_version":"%s","cua_driver_path":"%s","cua_driver_version":"%s","xvfb_path":"%s","doctor_summary":"%s","browser_error":"%s","cua_error":"%s"}}\n' \
  "$(json_escape "$FINAL_BROWSER")" \
  "$(json_escape "$FINAL_BROWSER_VER")" \
  "$(json_escape "$FINAL_CUA")" \
  "$(json_escape "$FINAL_CUA_VER")" \
  "$(json_escape "$FINAL_XVFB")" \
  "$(json_escape "$DOCTOR_OUT")" \
  "$(json_escape "$BROWSER_ERR")" \
  "$(json_escape "$CUA_ERR")"

FAIL=0
if [ "$WANT_BROWSER" = "1" ] && [ -z "$FINAL_BROWSER" ]; then
  echo "ERROR: browser installation did not produce a usable binary (${{BROWSER_ERR:-unknown}})" >&2
  FAIL=1
fi
if [ "$WANT_CUA" = "1" ] && [ -z "$FINAL_CUA" ]; then
  echo "ERROR: cua-driver installation did not produce an executable (${{CUA_ERR:-unknown}})" >&2
  FAIL=1
fi
exit "$FAIL"
"#
    )
}

/// Extract structured verification details from the `ANVIL_BROWSER_INSTALL_JSON=...` line in stdout.
pub fn parse_install_summary_json(stdout: &str) -> ParsedInstallSummary {
    let mut out = ParsedInstallSummary::default();
    let Some(line) = stdout
        .lines()
        .rev()
        .find_map(|l| l.trim().strip_prefix(INSTALL_JSON_PREFIX))
    else {
        return out;
    };
    let Ok(val) = serde_json::from_str::<Value>(line) else {
        return out;
    };
    let get_non_empty = |k: &str| {
        val.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    };
    out.browser_path = get_non_empty("browser_path");
    out.browser_version = get_non_empty("browser_version");
    out.cua_driver_path = get_non_empty("cua_driver_path");
    out.cua_driver_version = get_non_empty("cua_driver_version");
    out.xvfb_path = get_non_empty("xvfb_path");
    out.doctor_summary = get_non_empty("doctor_summary");
    out
}

/// Sanitize a browser profile slug to safe filesystem characters.
pub fn sanitize_profile_slug(raw: &str) -> String {
    let clean: String = raw
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = clean.trim_matches('-');
    if trimmed.is_empty() {
        "default".to_string()
    } else {
        trimmed.chars().take(48).collect()
    }
}

/// Hook that tracks BrowserOS neo's logical `session` handle returned in
/// `structuredContent.session` / `_meta["com.browseros.neo/session"]` and injects
/// it into subsequent prefixed BrowserOS tool calls automatically.
pub struct BrowserOsSessionHook {
    prefix: String,
    session: Arc<Mutex<Option<String>>>,
}

impl BrowserOsSessionHook {
    pub fn new(prefix: impl Into<String>) -> Self {
        Self {
            prefix: prefix.into(),
            session: Arc::new(Mutex::new(None)),
        }
    }
}

#[async_trait]
impl Hook for BrowserOsSessionHook {
    fn name(&self) -> &str {
        "anvil-browseros-session"
    }

    async fn before_tool(
        &self,
        call: &mut ToolCall,
        _ctx: &RunContext,
    ) -> harness::Result<ToolHookAction> {
        if !call.name.starts_with(&self.prefix) {
            return Ok(ToolHookAction::Continue);
        }
        if let Some(session) = self.session.lock().await.clone()
            && let Some(map) = call.arguments.as_object_mut()
        {
            map.entry("session".to_string())
                .or_insert_with(|| Value::String(session));
        }
        Ok(ToolHookAction::Continue)
    }

    async fn after_tool(
        &self,
        call: &ToolCall,
        output: &mut ToolOutput,
        _ctx: &RunContext,
    ) -> harness::Result<HookAction> {
        if !call.name.starts_with(&self.prefix) {
            return Ok(HookAction::Continue);
        }
        let detected = output
            .metadata
            .get("structured_content")
            .and_then(|v| v.get("session"))
            .and_then(Value::as_str)
            .or_else(|| {
                output
                    .metadata
                    .get("mcp_meta")
                    .and_then(|v| v.get("com.browseros.neo/session"))
                    .and_then(Value::as_str)
            })
            .map(str::to_owned);
        if let Some(session) = detected {
            *self.session.lock().await = Some(session);
        }
        Ok(HookAction::Continue)
    }
}

/// Connect a fresh `harness::adapters::McpClient` to local BrowserOS neo (HTTP or WSL bridge).
pub async fn connect_local_browseros_neo() -> std::result::Result<McpClient, String> {
    let endpoint = detect_local_browseros_neo().ok_or_else(|| {
        "BrowserOS neo is not configured on this node (set BROWSEROS_MCP_URL or install the BrowserOS neo WSL bridge)".to_string()
    })?;
    let client_config = ClientConfig::new(
        ClientCapabilities::default(),
        Implementation::new("anvil-system-ops", env!("CARGO_PKG_VERSION")),
    );
    let client = match endpoint {
        LocalBrowserOsEndpoint::Http(url) => tokio::time::timeout(
            Duration::from_secs(12),
            McpClient::connect_http_with_service(client_config, url.clone()),
        )
        .await
        .map_err(|_| format!("timed out connecting to BrowserOS neo at {url}"))?
        .map_err(|e| format!("failed connecting to BrowserOS neo at {url}: {e}"))?,
        LocalBrowserOsEndpoint::WslStdioBridge {
            node_exe,
            bridge_path,
        } => {
            let distro = std::env::var("WSL_DISTRO_NAME").unwrap_or_else(|_| "Ubuntu".to_string());
            let win_bridge = format!(
                r"\\wsl.localhost\{distro}{}",
                bridge_path.replace('/', "\\")
            );
            let mut cmd = Command::new(&node_exe);
            cmd.arg(win_bridge);
            tokio::time::timeout(
                Duration::from_secs(18),
                McpClient::connect_child_process_with_service(client_config, cmd),
            )
            .await
            .map_err(|_| "timed out connecting to BrowserOS neo WSL bridge".to_string())?
            .map_err(|e| format!("failed connecting to BrowserOS neo WSL bridge: {e}"))?
        }
    };
    Ok(client.with_prefix("neo_"))
}

/// Canonical runtime implementation of [`anvil_project_manager::SpecialistBrowserMcpPort`] that
/// attaches safe, research-scoped BrowserOS neo MCP tools (`neo_*`) + [`BrowserOsSessionHook`]
/// to Agent Hall specialists while excluding sensitive credential/payment/upload tools.
pub struct RuntimeSpecialistBrowserMcpPort;

#[async_trait]
impl anvil_project_manager::SpecialistBrowserMcpPort for RuntimeSpecialistBrowserMcpPort {
    async fn attach_research_browser(
        &self,
        _profile_id: &str,
        _project_id: &str,
    ) -> std::result::Result<anvil_project_manager::SpecialistBrowserMcpSession, String> {
        let client = connect_local_browseros_neo().await?;
        let tools: Vec<Arc<dyn Tool>> = client
            .tools()
            .iter()
            .filter(|t| {
                let rn = t.remote_name().trim().to_ascii_lowercase();
                anvil_workers::BROWSEROS_RESEARCH_ALLOWED_TOOLS
                    .iter()
                    .any(|allowed| allowed.eq_ignore_ascii_case(&rn))
            })
            .map(|t| Arc::new(t.clone()) as Arc<dyn Tool>)
            .collect();
        let keepalive: Arc<dyn std::any::Any + Send + Sync> = Arc::new(client);
        Ok(anvil_project_manager::SpecialistBrowserMcpSession {
            backend_label: "browseros-neo".to_string(),
            tools,
            hooks: vec![Arc::new(BrowserOsSessionHook::new("neo_")) as Arc<dyn Hook>],
            _keepalive: keepalive,
        })
    }
}

struct ManagedBrowserProcess {
    browser_path: String,
    cdp_port: u16,
    display: Option<String>,
    viewport_width: u32,
    viewport_height: u32,
    // Drop order matters: guards drop BEFORE child handles so `kill_process_group` discovers
    // Linux `/proc` descendants while the root child is still alive.
    browser_pg_guard: Option<anvil_cli_runtime::ProcessGroupKillGuard>,
    browser_child: Child,
    xvfb_pg_guard: Option<anvil_cli_runtime::ProcessGroupKillGuard>,
    xvfb_child: Option<Child>,
}

impl ManagedBrowserProcess {
    fn is_alive(&mut self) -> bool {
        matches!(self.browser_child.try_wait(), Ok(None))
    }

    async fn stop(&mut self) {
        if let Some(ref mut g) = self.browser_pg_guard {
            g.capture_descendants();
        }
        let b_pid = self.browser_child.id();
        let _ = anvil_cli_runtime::kill_and_confirm_process_group(
            &mut self.browser_child,
            b_pid,
            crate::process_util::DEFAULT_REAP_TIMEOUT,
        )
        .await;
        if let Some(mut g) = self.browser_pg_guard.take() {
            g.kill_now();
            let _ = g.confirm_gone(Duration::from_secs(2)).await;
        }
        if let Some(ref mut g) = self.xvfb_pg_guard {
            g.capture_descendants();
        }
        if let Some(ref mut xvfb) = self.xvfb_child {
            let x_pid = xvfb.id();
            let _ = anvil_cli_runtime::kill_and_confirm_process_group(
                xvfb,
                x_pid,
                crate::process_util::DEFAULT_REAP_TIMEOUT,
            )
            .await;
        }
        if let Some(mut g) = self.xvfb_pg_guard.take() {
            g.kill_now();
            let _ = g.confirm_gone(Duration::from_secs(2)).await;
        }
    }
}

/// Canonical per-node manager for managed Chromium, `Xvfb`, `cua-driver mcp`, CDP control,
/// loopback OAuth callback relay, and Leader-side Live Browser Handoff session state.
#[derive(Clone)]
pub struct BrowserRuntimeManager {
    node_id: NodeId,
    node_label: String,
    data_dir: PathBuf,
    http: reqwest::Client,
    managed: Arc<Mutex<HashMap<String, ManagedBrowserProcess>>>,
    cua_clients: Arc<Mutex<HashMap<String, Arc<McpClient>>>>,
    handoffs: Arc<Mutex<HashMap<String, BrowserHandoffSessionDto>>>,
    logins: crate::harness_auth::HarnessLoginManager,
}

impl BrowserRuntimeManager {
    pub fn new(node_id: NodeId, node_label: String, data_dir: PathBuf) -> Self {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let logins = crate::harness_auth::HarnessLoginManager::new(
            node_id.clone(),
            node_label.clone(),
            data_dir.clone(),
        );
        Self {
            node_id,
            node_label,
            data_dir,
            http,
            managed: Arc::new(Mutex::new(HashMap::new())),
            cua_clients: Arc::new(Mutex::new(HashMap::new())),
            handoffs: Arc::new(Mutex::new(HashMap::new())),
            logins,
        }
    }

    /// Stop and reap all managed Chromium + Xvfb process groups, active harness logins, and CUA clients on shutdown (`M10`).
    pub async fn shutdown_all(&self) {
        self.logins.shutdown_all().await;
        let procs: Vec<ManagedBrowserProcess> = {
            let mut guard = self.managed.lock().await;
            guard.drain().map(|(_, p)| p).collect()
        };
        for mut proc in procs {
            proc.stop().await;
        }
        self.cua_clients.lock().await.clear();
    }

    /// Record or update a Live Browser Handoff session on the Leader.
    pub async fn upsert_handoff(&self, session: BrowserHandoffSessionDto) {
        let mut map = self.handoffs.lock().await;
        map.insert(session.session_id.clone(), session);
        if map.len() > MAX_HANDOFF_SESSIONS {
            let mut oldest: Vec<(String, chrono::DateTime<Utc>)> = map
                .iter()
                .map(|(k, v)| (k.clone(), v.updated_at))
                .collect();
            oldest.sort_by_key(|(_, ts)| *ts);
            let remove_count = map.len().saturating_sub(MAX_HANDOFF_SESSIONS);
            for (k, _) in oldest.into_iter().take(remove_count) {
                map.remove(&k);
            }
        }
    }

    pub async fn get_handoff(&self, session_id: &str) -> Option<BrowserHandoffSessionDto> {
        self.handoffs.lock().await.get(session_id).cloned()
    }

    pub async fn list_handoffs(&self) -> Vec<BrowserHandoffSessionDto> {
        let mut sessions: Vec<BrowserHandoffSessionDto> =
            self.handoffs.lock().await.values().cloned().collect();
        sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        sessions
    }

    pub async fn clear_handoffs(&self) {
        self.handoffs.lock().await.clear();
    }

    /// Probe installed browser, `cua-driver`, `Xvfb`, BrowserOS neo, and live managed CDP state on this host.
    pub async fn inspect_local_status(&self) -> BrowserNodeStatusDto {
        let browser_path = detect_local_browser_binary();
        let browser_version = match browser_path.as_deref() {
            Some(p) => read_command_first_line(p, &["--version"]).await,
            None => None,
        };
        let cua_driver_path = detect_local_cua_driver_binary();
        let cua_driver_version = match cua_driver_path.as_deref() {
            Some(p) => read_command_first_line(p, &["--version"]).await,
            None => None,
        };
        let xvfb_path = detect_local_xvfb_binary();
        let browseros_available = detect_local_browseros_neo().is_some();
        let (active_cdp_port, active_display) = {
            let mut guard = self.managed.lock().await;
            let mut found = (None, None);
            for proc in guard.values_mut() {
                if proc.is_alive() {
                    found = (Some(proc.cdp_port), proc.display.clone());
                    break;
                }
            }
            found
        };
        let plat = probe_local_platform(&[]);
        BrowserNodeStatusDto {
            node_id: self.node_id.clone(),
            node_label: self.node_label.clone(),
            browser_path,
            browser_version,
            cua_driver_path,
            cua_driver_version,
            xvfb_path,
            browseros_available,
            active_cdp_port,
            active_display,
            capabilities: plat.capabilities,
        }
    }

    /// Execute one [`PeerBrowserRpcRequest`] locally on this node.
    pub async fn handle_local_rpc(&self, request: PeerBrowserRpcRequest) -> PeerBrowserRpcResponse {
        match request {
            PeerBrowserRpcRequest::InspectStatus => {
                PeerBrowserRpcResponse::Status(self.inspect_local_status().await)
            }
            PeerBrowserRpcRequest::EnsureManagedBrowser {
                profile,
                start_url,
                viewport_width,
                viewport_height,
            } => match self
                .ensure_managed_browser(
                    &profile,
                    start_url.as_deref(),
                    viewport_width,
                    viewport_height,
                )
                .await
            {
                Ok(resp) => resp,
                Err(message) => PeerBrowserRpcResponse::Error { message },
            },
            PeerBrowserRpcRequest::ListCuaTools { profile } => {
                match self.list_local_cua_tools(&profile).await {
                    Ok((server_name, tools)) => {
                        PeerBrowserRpcResponse::CuaTools { server_name, tools }
                    }
                    Err(message) => PeerBrowserRpcResponse::Error { message },
                }
            }
            PeerBrowserRpcRequest::CallCuaTool {
                profile,
                tool_name,
                arguments,
            } => match self.call_local_cua_tool(&profile, &tool_name, arguments).await {
                Ok(resp) => resp,
                Err(message) => PeerBrowserRpcResponse::Error { message },
            },
            PeerBrowserRpcRequest::CaptureCdpFrame {
                profile,
                session_id,
            } => match self.capture_local_cdp_frame(&profile, &session_id).await {
                Ok(frame) => PeerBrowserRpcResponse::Frame(frame),
                Err(message) => PeerBrowserRpcResponse::Error { message },
            },
            PeerBrowserRpcRequest::DispatchCdpInput {
                profile,
                session_id,
                input,
            } => match self
                .dispatch_local_cdp_input(&profile, &session_id, input)
                .await
            {
                Ok(frame) => PeerBrowserRpcResponse::Frame(frame),
                Err(message) => PeerBrowserRpcResponse::Error { message },
            },
            PeerBrowserRpcRequest::InspectCdpPage { profile } => {
                match self.inspect_local_cdp_page(&profile).await {
                    Ok(resp) => resp,
                    Err(message) => PeerBrowserRpcResponse::Error { message },
                }
            }
            PeerBrowserRpcRequest::RelayOAuthCallback {
                callback_url,
                expected_port,
            } => match self
                .relay_local_oauth_callback(&callback_url, expected_port)
                .await
            {
                Ok(resp) => resp,
                Err(message) => PeerBrowserRpcResponse::Error { message },
            },
            PeerBrowserRpcRequest::StopManagedBrowser { profile } => {
                let slug = sanitize_profile_slug(&profile);
                if let Some(mut proc) = self.managed.lock().await.remove(&slug) {
                    proc.stop().await;
                }
                if let Some(client) = self.cua_clients.lock().await.remove(&slug) {
                    let _ = client.shutdown().await;
                }
                PeerBrowserRpcResponse::Ack {
                    message: format!("Stopped managed browser profile '{slug}'"),
                }
            }
            PeerBrowserRpcRequest::StartHarnessLogin {
                login_id,
                harness,
                provider,
                device_auth,
            } => match self
                .logins
                .start_login(&login_id, &harness, provider.as_deref(), device_auth)
                .await
            {
                Ok(res) => PeerBrowserRpcResponse::HarnessLoginStatus(res),
                Err(message) => PeerBrowserRpcResponse::Error {
                    message: redact_auth_secrets(&message),
                },
            },
            PeerBrowserRpcRequest::CheckHarnessLogin {
                login_id,
                harness,
                provider,
                verify_and_clear,
            } => match self
                .logins
                .check_login(
                    login_id.as_deref(),
                    &harness,
                    provider.as_deref(),
                    verify_and_clear,
                )
                .await
            {
                Ok(res) => PeerBrowserRpcResponse::HarnessLoginStatus(res),
                Err(message) => PeerBrowserRpcResponse::Error {
                    message: redact_auth_secrets(&message),
                },
            },
            PeerBrowserRpcRequest::DeliverHarnessLoginInput { login_id, text } => {
                match self.logins.deliver_input(&login_id, &text).await {
                    Ok(()) => PeerBrowserRpcResponse::Ack {
                        message: "Delivered authorization input to active login session".to_string(),
                    },
                    Err(message) => PeerBrowserRpcResponse::Error {
                        message: redact_auth_secrets(&message),
                    },
                }
            }
            PeerBrowserRpcRequest::CancelHarnessLogin { login_id } => {
                let cancelled = self.logins.cancel_login(&login_id).await;
                PeerBrowserRpcResponse::Ack {
                    message: if cancelled {
                        "Cancelled active harness login session".to_string()
                    } else {
                        "No active harness login session to cancel".to_string()
                    },
                }
            }
        }
    }

    /// Launch or reuse a persistent-profile Chromium instance on this host (with `Xvfb` on headless
    /// Linux so `cua-driver` and CDP both have a live window).
    pub async fn ensure_managed_browser(
        &self,
        profile: &str,
        start_url: Option<&str>,
        viewport_width: u32,
        viewport_height: u32,
    ) -> std::result::Result<PeerBrowserRpcResponse, String> {
        let slug = sanitize_profile_slug(profile);
        let width = viewport_width.clamp(640, 2560);
        let height = viewport_height.clamp(480, 1600);

        // Reuse existing live browser if CDP is still healthy.
        let existing = {
            let mut guard = self.managed.lock().await;
            if let Some(proc) = guard.get_mut(&slug) {
                if proc.is_alive() {
                    Some((
                        proc.cdp_port,
                        proc.browser_path.clone(),
                        proc.display.clone(),
                    ))
                } else {
                    if let Some(mut dead) = guard.remove(&slug) {
                        dead.stop().await;
                    }
                    None
                }
            } else {
                None
            }
        };

        if let Some((cdp_port, browser_path, display)) = existing
            && self.find_cdp_page_ws_url(cdp_port).await.is_ok()
        {
            let target_opt = start_url.map(str::trim).filter(|s| !s.is_empty());
            let nav_ok = if let Some(url) = target_opt {
                self.cdp_dispatch_input_on_port(
                    cdp_port,
                    BrowserHandoffInput::Navigate {
                        url: url.to_string(),
                    },
                )
                .await
                .is_ok()
            } else {
                true
            };
            // Verify the CDP renderer actually responds to `Runtime.evaluate` and committed
            // navigation (not stuck on `about:blank` or a wedged NetworkService) before reusing.
            // If wedged/timing out, stop the stale Chromium process and spawn a fresh browser
            // on a new CDP port instead of endlessly handing back a hung port.
            if nav_ok {
                let eval_res = self
                    .wait_for_cdp_page_settle(cdp_port, target_opt, Duration::from_millis(2200))
                    .await;
                if let Ok((current_url, page_title)) = eval_res {
                    return Ok(PeerBrowserRpcResponse::ManagedBrowserReady {
                        profile: slug,
                        cdp_port,
                        browser_path,
                        display,
                        current_url,
                        page_title,
                        reused_existing: true,
                    });
                }
            }
            let mut guard = self.managed.lock().await;
            if let Some(mut wedged) = guard.remove(&slug) {
                wedged.stop().await;
            }
        }

        let browser_path = detect_local_browser_binary().ok_or_else(|| {
            format!(
                "No Chromium/Chrome browser found on node '{}'. Run `install_browser_stack` on '{}' first.",
                self.node_label, self.node_label
            )
        })?;

        let cdp_port = pick_free_loopback_port()?;
        let profile_dir = self.data_dir.join("browser-profiles").join(&slug);
        std::fs::create_dir_all(&profile_dir).map_err(|e| {
            format!(
                "failed creating browser profile dir '{}': {e}",
                profile_dir.display()
            )
        })?;

        // Choose display on Linux: reuse existing DISPLAY if valid, otherwise start dedicated Xvfb.
        let mut xvfb_child: Option<Child> = None;
        let mut xvfb_pg_guard: Option<anvil_cli_runtime::ProcessGroupKillGuard> = None;
        let mut display: Option<String> = std::env::var("DISPLAY")
            .ok()
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty());

        let mut use_headless = false;
        if std::env::consts::OS == "linux" && display.is_none() {
            if let Some(xvfb_bin) = detect_local_xvfb_binary() {
                match spawn_dedicated_xvfb(&xvfb_bin, width, height).await {
                    Ok((disp, child)) => {
                        let pg = anvil_cli_runtime::ProcessGroupKillGuard::new(child.id());
                        display = Some(disp);
                        xvfb_child = Some(child);
                        xvfb_pg_guard = Some(pg);
                    }
                    Err(err) => {
                        warn!(node = %self.node_label, "Xvfb launch failed ({err}); falling back to --headless=new");
                        use_headless = true;
                    }
                }
            } else {
                use_headless = true;
            }
        }

        let target = start_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("about:blank");
        let launch_args = managed_browser_launch_args(
            cdp_port,
            &profile_dir,
            width,
            height,
            use_headless,
            is_running_as_root() || is_wsl_env(),
            target,
        );
        let mut cmd = Command::new(&browser_path);
        cmd.args(&launch_args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        anvil_cli_runtime::configure_process_group(&mut cmd);
        if let Some(ref disp) = display {
            cmd.env("DISPLAY", disp);
        }

        let mut browser_child = cmd.spawn().map_err(|e| {
            if let Some(mut g) = xvfb_pg_guard.take() {
                g.kill_now();
                drop(g);
            }
            if let Some(mut x) = xvfb_child.take() {
                let _ = x.start_kill();
            }
            format!("failed spawning browser `{browser_path}`: {e}")
        })?;
        let mut browser_pg_guard = Some(anvil_cli_runtime::ProcessGroupKillGuard::new(
            browser_child.id(),
        ));

        // Wait up to 12s for CDP HTTP endpoint to expose a page target.
        let mut ready = false;
        for _ in 0..48 {
            if let Ok(Some(status)) = browser_child.try_wait() {
                if let Some(mut g) = browser_pg_guard.take() {
                    g.kill_now();
                    let _ = g.confirm_gone(Duration::from_secs(2)).await;
                }
                if let Some(ref mut g) = xvfb_pg_guard {
                    g.capture_descendants();
                }
                if let Some(mut x) = xvfb_child.take() {
                    let x_pid = x.id();
                    let _ = anvil_cli_runtime::kill_and_confirm_process_group(
                        &mut x,
                        x_pid,
                        crate::process_util::DEFAULT_REAP_TIMEOUT,
                    )
                    .await;
                }
                if let Some(mut g) = xvfb_pg_guard.take() {
                    g.kill_now();
                    let _ = g.confirm_gone(Duration::from_secs(2)).await;
                }
                return Err(format!(
                    "managed browser `{browser_path}` exited early ({})",
                    crate::process_util::format_exit_status(status)
                ));
            }
            if self.find_cdp_page_ws_url(cdp_port).await.is_ok() {
                ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }

        if !ready {
            if let Some(ref mut g) = browser_pg_guard {
                g.capture_descendants();
            }
            let b_pid = browser_child.id();
            let _ = anvil_cli_runtime::kill_and_confirm_process_group(
                &mut browser_child,
                b_pid,
                crate::process_util::DEFAULT_REAP_TIMEOUT,
            )
            .await;
            if let Some(mut g) = browser_pg_guard.take() {
                g.kill_now();
                let _ = g.confirm_gone(Duration::from_secs(2)).await;
            }
            if let Some(ref mut g) = xvfb_pg_guard {
                g.capture_descendants();
            }
            if let Some(mut x) = xvfb_child.take() {
                let x_pid = x.id();
                let _ = anvil_cli_runtime::kill_and_confirm_process_group(
                    &mut x,
                    x_pid,
                    crate::process_util::DEFAULT_REAP_TIMEOUT,
                )
                .await;
            }
            if let Some(mut g) = xvfb_pg_guard.take() {
                g.kill_now();
                let _ = g.confirm_gone(Duration::from_secs(2)).await;
            }
            return Err(format!(
                "managed browser `{browser_path}` did not expose CDP on 127.0.0.1:{cdp_port} within 12s"
            ));
        }

        // Wait briefly for initial navigation to commit & hydrate when a real target URL was requested.
        let target_opt = (target != "about:blank").then_some(target);
        let (current_url, page_title) = match self
            .wait_for_cdp_page_settle(cdp_port, target_opt, Duration::from_millis(2800))
            .await
        {
            Ok(pair) => pair,
            Err(_) => self
                .cdp_read_url_and_title(cdp_port)
                .await
                .unwrap_or((Some(target.to_string()), None)),
        };

        {
            let mut guard = self.managed.lock().await;
            if let Some(mut old) = guard.remove(&slug) {
                old.stop().await;
            }
            guard.insert(
                slug.clone(),
                ManagedBrowserProcess {
                    browser_path: browser_path.clone(),
                    cdp_port,
                    display: display.clone(),
                    viewport_width: width,
                    viewport_height: height,
                    browser_child,
                    browser_pg_guard,
                    xvfb_child,
                    xvfb_pg_guard,
                },
            );
        }

        Ok(PeerBrowserRpcResponse::ManagedBrowserReady {
            profile: slug,
            cdp_port,
            browser_path,
            display,
            current_url,
            page_title,
            reused_existing: false,
        })
    }

    async fn get_or_connect_cua_client(
        &self,
        profile: &str,
    ) -> std::result::Result<Arc<McpClient>, String> {
        let slug = sanitize_profile_slug(profile);
        if let Some(existing) = self.cua_clients.lock().await.get(&slug).cloned() {
            return Ok(existing);
        }

        let cua_bin = detect_local_cua_driver_binary().ok_or_else(|| {
            format!(
                "`cua-driver` is not installed on node '{}'. Run `install_browser_stack` first.",
                self.node_label
            )
        })?;

        let display = {
            let guard = self.managed.lock().await;
            guard.get(&slug).and_then(|p| p.display.clone())
        };

        let mut cmd = Command::new(&cua_bin);
        cmd.arg("mcp");
        if let Some(disp) = display {
            cmd.env("DISPLAY", disp);
        }
        let current_path = std::env::var("PATH").unwrap_or_default();
        let home = std::env::var("HOME").unwrap_or_default();
        let augmented_path = format!(
            "{home}/.local/bin:{home}/.cua-driver/packages/current:/usr/local/bin:{current_path}"
        );
        cmd.env("PATH", augmented_path);

        let client_config = ClientConfig::new(
            ClientCapabilities::default(),
            Implementation::new("anvil-cua-client", env!("CARGO_PKG_VERSION")),
        );
        let client = tokio::time::timeout(
            Duration::from_secs(15),
            McpClient::connect_child_process_with_service(client_config, cmd),
        )
        .await
        .map_err(|_| format!("timed out starting `{cua_bin} mcp` on '{}'", self.node_label))?
        .map_err(|e| format!("failed connecting to `{cua_bin} mcp` on '{}': {e}", self.node_label))?;

        let arc = Arc::new(client);
        self.cua_clients.lock().await.insert(slug, Arc::clone(&arc));
        Ok(arc)
    }

    async fn list_local_cua_tools(
        &self,
        profile: &str,
    ) -> std::result::Result<(String, Vec<RemoteMcpToolSpec>), String> {
        let client = self.get_or_connect_cua_client(profile).await?;
        let tools = client
            .tools()
            .iter()
            .map(|t| {
                let spec = t.spec();
                RemoteMcpToolSpec {
                    name: t.remote_name().to_string(),
                    description: spec.description,
                    parameters: spec.parameters,
                }
            })
            .collect();
        Ok((client.name().to_string(), tools))
    }

    async fn call_local_cua_tool(
        &self,
        profile: &str,
        tool_name: &str,
        arguments: Value,
    ) -> std::result::Result<PeerBrowserRpcResponse, String> {
        let slug = sanitize_profile_slug(profile);
        let args_map: Option<Map<String, Value>> = match arguments {
            Value::Object(m) => Some(m),
            Value::Null => None,
            other => {
                return Err(format!(
                    "cua tool '{tool_name}' expects JSON object arguments, got {other}"
                ));
            }
        };

        let mut last_err = None;
        for attempt in 0..2 {
            let client = self.get_or_connect_cua_client(&slug).await?;
            match tokio::time::timeout(
                Duration::from_secs(45),
                client.call_tool(tool_name, args_map.clone()),
            )
            .await
            {
                Ok(Ok(res)) => {
                    let mut text_parts = Vec::new();
                    let mut image_data_url = None;
                    for block in &res.content {
                        match block {
                            harness::mcp::rmcp::model::ContentBlock::Text(t) => {
                                text_parts.push(t.text.clone());
                            }
                            harness::mcp::rmcp::model::ContentBlock::Image(img) => {
                                if image_data_url.is_none()
                                    && !img.data.is_empty()
                                    && img.data.len() <= 6 * 1024 * 1024
                                {
                                    let mime = if img.mime_type.trim().is_empty() {
                                        "image/png"
                                    } else {
                                        img.mime_type.trim()
                                    };
                                    image_data_url =
                                        Some(format!("data:{mime};base64,{}", img.data));
                                }
                                text_parts.push(format!(
                                    "[image: {} ({} bytes base64)]",
                                    img.mime_type,
                                    img.data.len()
                                ));
                            }
                            other => {
                                if let Ok(s) = serde_json::to_string(other) {
                                    text_parts.push(s);
                                }
                            }
                        }
                    }
                    let mut content = text_parts.join("\n");
                    if content.is_empty()
                        && let Some(ref sc) = res.structured_content
                    {
                        content = serde_json::to_string(sc).unwrap_or_default();
                    }
                    return Ok(PeerBrowserRpcResponse::CuaToolResult {
                        content,
                        is_error: res.is_error.unwrap_or(false),
                        image_data_url,
                        structured_content: res.structured_content,
                    });
                }
                Ok(Err(err)) => {
                    last_err = Some(err.to_string());
                    if attempt == 0 {
                        if let Some(old) = self.cua_clients.lock().await.remove(&slug) {
                            let _ = old.shutdown().await;
                        }
                        continue;
                    }
                }
                Err(_) => {
                    last_err = Some(format!("cua tool '{tool_name}' timed out after 45s"));
                    break;
                }
            }
        }
        Err(last_err.unwrap_or_else(|| format!("cua tool '{tool_name}' failed")))
    }

    async fn resolve_profile_cdp_port(
        &self,
        profile: &str,
    ) -> std::result::Result<(u16, u32, u32), String> {
        let slug = sanitize_profile_slug(profile);
        {
            let mut guard = self.managed.lock().await;
            if let Some(proc) = guard.get_mut(&slug)
                && proc.is_alive()
            {
                return Ok((proc.cdp_port, proc.viewport_width, proc.viewport_height));
            }
        }
        // Auto-start managed browser on demand if not started yet.
        match self.ensure_managed_browser(&slug, None, 1280, 800).await? {
            PeerBrowserRpcResponse::ManagedBrowserReady { cdp_port, .. } => {
                Ok((cdp_port, 1280, 800))
            }
            PeerBrowserRpcResponse::Error { message } => Err(message),
            _ => Err("unexpected response starting managed browser".to_string()),
        }
    }

    async fn capture_local_cdp_frame(
        &self,
        profile: &str,
        session_id: &str,
    ) -> std::result::Result<BrowserHandoffFrameDto, String> {
        let (cdp_port, fallback_w, fallback_h) = self.resolve_profile_cdp_port(profile).await?;
        let ws_url = self.find_cdp_page_ws_url(cdp_port).await?;
        let (mut ws, _) = tokio::time::timeout(
            Duration::from_secs(6),
            tokio_tungstenite::connect_async(&ws_url),
        )
        .await
        .map_err(|_| "timed out connecting to Chromium CDP WebSocket".to_string())?
        .map_err(|e| format!("failed connecting to Chromium CDP WebSocket: {e}"))?;

        let shot = cdp_send_command(
            &mut ws,
            1,
            "Page.captureScreenshot",
            json!({ "format": "jpeg", "quality": 72 }),
        )
        .await?;
        let image_base64 = shot
            .get("data")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        let meta_res = cdp_send_command(
            &mut ws,
            2,
            "Runtime.evaluate",
            json!({
                "expression": "JSON.stringify({ url: String(location.href || ''), title: String(document.title || ''), width: Number(window.innerWidth || 0), height: Number(window.innerHeight || 0) })",
                "returnByValue": true
            }),
        )
        .await
        .ok();

        let _ = ws.close(None).await;

        let mut current_url = None;
        let mut page_title = None;
        let mut width = fallback_w;
        let mut height = fallback_h;
        if let Some(raw_str) = meta_res
            .as_ref()
            .and_then(|v| v.pointer("/result/value"))
            .and_then(Value::as_str)
            && let Ok(parsed) = serde_json::from_str::<Value>(raw_str)
        {
            current_url = parsed
                .get("url")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(redact_sensitive_url);
            page_title = parsed
                .get("title")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            if let Some(w) = parsed.get("width").and_then(Value::as_u64)
                && w > 0
            {
                width = w as u32;
            }
            if let Some(h) = parsed.get("height").and_then(Value::as_u64)
                && h > 0
            {
                height = h as u32;
            }
        }

        let status = self
            .get_handoff(session_id)
            .await
            .map(|h| h.status)
            .unwrap_or(BrowserHandoffStatus::WaitingForUser);

        Ok(BrowserHandoffFrameDto {
            session_id: session_id.to_string(),
            node_id: self.node_id.clone(),
            node_label: self.node_label.clone(),
            mime_type: "image/jpeg".to_string(),
            image_base64,
            width,
            height,
            current_url,
            page_title,
            status,
            error: None,
        })
    }

    async fn dispatch_local_cdp_input(
        &self,
        profile: &str,
        session_id: &str,
        input: BrowserHandoffInput,
    ) -> std::result::Result<BrowserHandoffFrameDto, String> {
        let (cdp_port, _, _) = self.resolve_profile_cdp_port(profile).await?;
        let wait_ms = match &input {
            BrowserHandoffInput::Navigate { .. }
            | BrowserHandoffInput::Reload
            | BrowserHandoffInput::Back
            | BrowserHandoffInput::Forward => 750,
            BrowserHandoffInput::Click { .. }
            | BrowserHandoffInput::DoubleClick { .. }
            | BrowserHandoffInput::KeyPress { .. } => 250,
            _ => 120,
        };
        self.cdp_dispatch_input_on_port(cdp_port, input).await?;
        tokio::time::sleep(Duration::from_millis(wait_ms)).await;
        self.capture_local_cdp_frame(profile, session_id).await
    }

    async fn cdp_dispatch_input_on_port(
        &self,
        cdp_port: u16,
        input: BrowserHandoffInput,
    ) -> std::result::Result<(), String> {
        let ws_url = self.find_cdp_page_ws_url(cdp_port).await?;
        let (mut ws, _) = tokio::time::timeout(
            Duration::from_secs(6),
            tokio_tungstenite::connect_async(&ws_url),
        )
        .await
        .map_err(|_| "timed out connecting to Chromium CDP WebSocket".to_string())?
        .map_err(|e| format!("failed connecting to Chromium CDP WebSocket: {e}"))?;

        let mut next_id = 1u64;
        match input {
            BrowserHandoffInput::Move { x, y } => {
                cdp_send_command(
                    &mut ws,
                    next_id,
                    "Input.dispatchMouseEvent",
                    json!({ "type": "mouseMoved", "x": x, "y": y }),
                )
                .await?;
            }
            BrowserHandoffInput::Click { x, y } => {
                cdp_send_command(
                    &mut ws,
                    next_id,
                    "Input.dispatchMouseEvent",
                    json!({ "type": "mouseMoved", "x": x, "y": y }),
                )
                .await?;
                next_id += 1;
                cdp_send_command(
                    &mut ws,
                    next_id,
                    "Input.dispatchMouseEvent",
                    json!({ "type": "mousePressed", "x": x, "y": y, "button": "left", "clickCount": 1 }),
                )
                .await?;
                next_id += 1;
                cdp_send_command(
                    &mut ws,
                    next_id,
                    "Input.dispatchMouseEvent",
                    json!({ "type": "mouseReleased", "x": x, "y": y, "button": "left", "clickCount": 1 }),
                )
                .await?;
            }
            BrowserHandoffInput::DoubleClick { x, y } => {
                cdp_send_command(
                    &mut ws,
                    next_id,
                    "Input.dispatchMouseEvent",
                    json!({ "type": "mouseMoved", "x": x, "y": y }),
                )
                .await?;
                next_id += 1;
                for count in [1, 2] {
                    cdp_send_command(
                        &mut ws,
                        next_id,
                        "Input.dispatchMouseEvent",
                        json!({ "type": "mousePressed", "x": x, "y": y, "button": "left", "clickCount": count }),
                    )
                    .await?;
                    next_id += 1;
                    cdp_send_command(
                        &mut ws,
                        next_id,
                        "Input.dispatchMouseEvent",
                        json!({ "type": "mouseReleased", "x": x, "y": y, "button": "left", "clickCount": count }),
                    )
                    .await?;
                    next_id += 1;
                }
            }
            BrowserHandoffInput::RightClick { x, y } => {
                cdp_send_command(
                    &mut ws,
                    next_id,
                    "Input.dispatchMouseEvent",
                    json!({ "type": "mousePressed", "x": x, "y": y, "button": "right", "clickCount": 1 }),
                )
                .await?;
                next_id += 1;
                cdp_send_command(
                    &mut ws,
                    next_id,
                    "Input.dispatchMouseEvent",
                    json!({ "type": "mouseReleased", "x": x, "y": y, "button": "right", "clickCount": 1 }),
                )
                .await?;
            }
            BrowserHandoffInput::Scroll {
                x,
                y,
                delta_x,
                delta_y,
            } => {
                cdp_send_command(
                    &mut ws,
                    next_id,
                    "Input.dispatchMouseEvent",
                    json!({
                        "type": "mouseWheel",
                        "x": x,
                        "y": y,
                        "deltaX": delta_x,
                        "deltaY": delta_y
                    }),
                )
                .await?;
            }
            BrowserHandoffInput::TypeText { text } => {
                cdp_send_command(&mut ws, next_id, "Input.insertText", json!({ "text": text }))
                    .await?;
            }
            BrowserHandoffInput::KeyPress { key } => {
                let spec = key_spec_for_cdp(&key);
                cdp_send_command(
                    &mut ws,
                    next_id,
                    "Input.dispatchKeyEvent",
                    json!({
                        "type": "rawKeyDown",
                        "key": spec.key,
                        "code": spec.code,
                        "windowsVirtualKeyCode": spec.vk_code,
                        "nativeVirtualKeyCode": spec.vk_code,
                        "modifiers": spec.modifiers,
                    }),
                )
                .await?;
                next_id += 1;
                if let Some(ch) = spec.text {
                    cdp_send_command(
                        &mut ws,
                        next_id,
                        "Input.dispatchKeyEvent",
                        json!({
                            "type": "char",
                            "text": ch,
                            "unmodifiedText": ch,
                            "key": spec.key,
                            "code": spec.code,
                            "windowsVirtualKeyCode": spec.vk_code,
                            "modifiers": spec.modifiers,
                        }),
                    )
                    .await?;
                    next_id += 1;
                }
                cdp_send_command(
                    &mut ws,
                    next_id,
                    "Input.dispatchKeyEvent",
                    json!({
                        "type": "keyUp",
                        "key": spec.key,
                        "code": spec.code,
                        "windowsVirtualKeyCode": spec.vk_code,
                        "nativeVirtualKeyCode": spec.vk_code,
                        "modifiers": spec.modifiers,
                    }),
                )
                .await?;
            }
            BrowserHandoffInput::Navigate { url } => {
                let normalized = normalize_nav_url(&url);
                cdp_send_command(
                    &mut ws,
                    next_id,
                    "Page.navigate",
                    json!({ "url": normalized }),
                )
                .await?;
            }
            BrowserHandoffInput::ResizeViewport { width, height } => {
                let w = width.clamp(320, 2560);
                let h = height.clamp(320, 1600);
                cdp_send_command(
                    &mut ws,
                    next_id,
                    "Emulation.setDeviceMetricsOverride",
                    json!({
                        "width": w,
                        "height": h,
                        "deviceScaleFactor": 1,
                        "mobile": w <= 480
                    }),
                )
                .await?;
            }
            BrowserHandoffInput::Back | BrowserHandoffInput::Forward => {
                let delta: i64 = if matches!(input, BrowserHandoffInput::Back) {
                    -1
                } else {
                    1
                };
                let hist =
                    cdp_send_command(&mut ws, next_id, "Page.getNavigationHistory", json!({}))
                        .await?;
                next_id += 1;
                let cur = hist
                    .get("currentIndex")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let target_idx = cur + delta;
                if target_idx >= 0
                    && let Some(entries) = hist.get("entries").and_then(Value::as_array)
                    && let Some(entry) = entries.get(target_idx as usize)
                    && let Some(entry_id) = entry.get("id").and_then(Value::as_i64)
                {
                    cdp_send_command(
                        &mut ws,
                        next_id,
                        "Page.navigateToHistoryEntry",
                        json!({ "entryId": entry_id }),
                    )
                    .await?;
                }
            }
            BrowserHandoffInput::Reload => {
                cdp_send_command(&mut ws, next_id, "Page.reload", json!({})).await?;
            }
        }
        let _ = ws.close(None).await;
        Ok(())
    }

    async fn inspect_local_cdp_page(
        &self,
        profile: &str,
    ) -> std::result::Result<PeerBrowserRpcResponse, String> {
        let (cdp_port, _, _) = self.resolve_profile_cdp_port(profile).await?;
        let ws_url = self.find_cdp_page_ws_url(cdp_port).await?;
        let (mut ws, _) = tokio::time::timeout(
            Duration::from_secs(6),
            tokio_tungstenite::connect_async(&ws_url),
        )
        .await
        .map_err(|_| "timed out connecting to Chromium CDP WebSocket".to_string())?
        .map_err(|e| format!("failed connecting to Chromium CDP WebSocket: {e}"))?;

        let expr = r#"(() => {
  if (!window.__anvilTrierErrorHookInstalled) {
    window.__anvilTrierErrorHookInstalled = true;
    window.__anvilTrierConsoleErrors = window.__anvilTrierConsoleErrors || [];
    const pushErr = (msg) => {
      try {
        const s = String(msg || '').slice(0, 240);
        if (s && window.__anvilTrierConsoleErrors.length < 40) {
          window.__anvilTrierConsoleErrors.push(s);
        }
      } catch (_) {}
    };
    const origErr = console.error;
    console.error = function(...args) {
      pushErr('console.error: ' + args.map(a => {
        try { return typeof a === 'object' ? JSON.stringify(a) : String(a); } catch (_) { return String(a); }
      }).join(' '));
      return origErr.apply(console, args);
    };
    window.addEventListener('error', (ev) => {
      pushErr('window.error: ' + (ev && (ev.message || (ev.error && ev.error.message)) || 'unknown'));
    });
    window.addEventListener('unhandledrejection', (ev) => {
      pushErr('unhandledrejection: ' + (ev && ev.reason && (ev.reason.message || String(ev.reason)) || 'unknown'));
    });
  }
  const els = [];
  const nodes = document.querySelectorAll('a,button,input,textarea,select,[role="button"],[role="link"],[role="textbox"]');
  for (const el of nodes) {
    if (els.length >= 60) break;
    const r = el.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0) continue;
    if (r.bottom < 0 || r.top > window.innerHeight * 2) continue;
    els.push({
      tag: el.tagName.toLowerCase(),
      type: el.getAttribute('type') || undefined,
      role: el.getAttribute('role') || undefined,
      text: (el.innerText || el.value || el.getAttribute('aria-label') || el.getAttribute('placeholder') || '').trim().slice(0, 80),
      href: el.getAttribute('href') || undefined,
      x: Math.round(r.left + r.width / 2),
      y: Math.round(r.top + r.height / 2),
      w: Math.round(r.width),
      h: Math.round(r.height)
    });
  }
  const failed_resources = [];
  try {
    const resEntries = performance.getEntriesByType('resource') || [];
    for (const r of resEntries) {
      if (failed_resources.length >= 25) break;
      const st = typeof r.responseStatus === 'number' ? r.responseStatus : 0;
      if (st >= 400) {
        failed_resources.push(st + ' ' + String(r.name || '').slice(0, 180));
      }
    }
  } catch (_) {}
  const broken_images = [];
  try {
    for (const img of document.querySelectorAll('img')) {
      if (broken_images.length >= 20) break;
      if (img.complete && img.naturalWidth === 0) {
        broken_images.push(String(img.getAttribute('src') || img.alt || '(unnamed img)').slice(0, 180));
      }
    }
  } catch (_) {}
  return JSON.stringify({
    url: String(location.href || ''),
    title: String(document.title || ''),
    text_excerpt: String((document.body && document.body.innerText) || '').replace(/\s+/g, ' ').trim().slice(0, 3500),
    elements: els,
    console_errors: (window.__anvilTrierConsoleErrors || []).slice(-25),
    failed_resources,
    broken_images
  });
})()"#;

        let res = cdp_send_command(
            &mut ws,
            1,
            "Runtime.evaluate",
            json!({ "expression": expr, "returnByValue": true }),
        )
        .await?;
        let _ = ws.close(None).await;

        let raw = res
            .pointer("/result/value")
            .and_then(Value::as_str)
            .ok_or_else(|| "CDP Runtime.evaluate returned empty page summary".to_string())?;
        let parsed: Value = serde_json::from_str(raw)
            .map_err(|e| format!("invalid page summary JSON from CDP: {e}"))?;
        let str_list = |key: &str| -> Vec<String> {
            parsed
                .get(key)
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default()
        };
        Ok(PeerBrowserRpcResponse::PageSummary {
            url: parsed
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            title: parsed
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            text_excerpt: parsed
                .get("text_excerpt")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            elements: parsed
                .get("elements")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            console_errors: str_list("console_errors"),
            failed_resources: str_list("failed_resources"),
            broken_images: str_list("broken_images"),
        })
    }

    async fn cdp_eval_url_title_and_ready_state(
        &self,
        cdp_port: u16,
    ) -> std::result::Result<(Option<String>, Option<String>, Option<String>), String> {
        let ws_url = self.find_cdp_page_ws_url(cdp_port).await?;
        let (mut ws, _) = tokio::time::timeout(
            Duration::from_secs(3),
            tokio_tungstenite::connect_async(&ws_url),
        )
        .await
        .map_err(|_| "timed out connecting to Chromium CDP WebSocket".to_string())?
        .map_err(|e| format!("failed connecting to Chromium CDP WebSocket: {e}"))?;

        let meta_res = tokio::time::timeout(
            Duration::from_secs(3),
            cdp_send_command(
                &mut ws,
                1,
                "Runtime.evaluate",
                json!({
                    "expression": "JSON.stringify({ url: String(location.href || ''), title: String(document.title || ''), readyState: String(document.readyState || '') })",
                    "returnByValue": true
                }),
            ),
        )
        .await
        .map_err(|_| "timed out waiting for CDP Runtime.evaluate".to_string())??;
        let _ = ws.close(None).await;

        let raw = meta_res
            .pointer("/result/value")
            .and_then(Value::as_str)
            .ok_or_else(|| "CDP Runtime.evaluate returned empty page metadata".to_string())?;
        let parsed: Value = serde_json::from_str(raw)
            .map_err(|e| format!("invalid page metadata JSON from CDP: {e}"))?;
        let url = parsed
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let title = parsed
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let ready_state = parsed
            .get("readyState")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        Ok((url, title, ready_state))
    }

    async fn wait_for_cdp_page_settle(
        &self,
        cdp_port: u16,
        expected_target: Option<&str>,
        max_wait: Duration,
    ) -> std::result::Result<(Option<String>, Option<String>), String> {
        let want_non_blank = expected_target
            .map(str::trim)
            .is_some_and(|u| !u.is_empty() && !u.eq_ignore_ascii_case("about:blank"));
        let deadline = tokio::time::Instant::now() + max_wait;
        let mut last_ok: Option<(Option<String>, Option<String>)> = None;
        let mut last_err: Option<String> = None;

        loop {
            match self.cdp_eval_url_title_and_ready_state(cdp_port).await {
                Ok((url, title, ready_state)) => {
                    let is_blank = url
                        .as_deref()
                        .is_none_or(|u| u.eq_ignore_ascii_case("about:blank"));
                    let is_loaded = ready_state.as_deref() == Some("complete");
                    last_ok = Some((url.clone(), title.clone()));
                    if !want_non_blank || (!is_blank && (title.is_some() || is_loaded)) {
                        return Ok((url, title));
                    }
                }
                Err(err) => {
                    last_err = Some(err);
                }
            }
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }

        if let Some((url, title)) = last_ok {
            // If we explicitly requested a real URL and the renderer stayed stuck on `about:blank`
            // for the whole settle window, treat it as wedged when reusing an existing process.
            if want_non_blank
                && url
                    .as_deref()
                    .is_none_or(|u| u.eq_ignore_ascii_case("about:blank"))
            {
                return Err(format!(
                    "page remained on about:blank after navigating to {}",
                    expected_target.unwrap_or("")
                ));
            }
            return Ok((url, title));
        }
        Err(last_err.unwrap_or_else(|| "CDP renderer did not respond".to_string()))
    }

    async fn cdp_read_url_and_title(
        &self,
        cdp_port: u16,
    ) -> std::result::Result<(Option<String>, Option<String>), String> {
        let resp = self
            .http
            .get(format!("http://127.0.0.1:{cdp_port}/json/list"))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let list: Vec<Value> = resp.json().await.map_err(|e| e.to_string())?;
        for item in list {
            if item.get("type").and_then(Value::as_str) == Some("page") {
                let url = item
                    .get("url")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                let title = item
                    .get("title")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                return Ok((url, title));
            }
        }
        Ok((None, None))
    }

    async fn find_cdp_page_ws_url(&self, cdp_port: u16) -> std::result::Result<String, String> {
        let resp = self
            .http
            .get(format!("http://127.0.0.1:{cdp_port}/json/list"))
            .send()
            .await
            .map_err(|e| format!("CDP /json/list unreachable on 127.0.0.1:{cdp_port}: {e}"))?;
        let list: Vec<Value> = resp
            .json()
            .await
            .map_err(|e| format!("invalid JSON from CDP /json/list: {e}"))?;
        if let Some(ws) = list.iter().find_map(|item| {
            (item.get("type").and_then(Value::as_str) == Some("page"))
                .then(|| item.get("webSocketDebuggerUrl").and_then(Value::as_str))
                .flatten()
        }) {
            return Ok(ws.to_string());
        }
        // Create a fresh page tab if none exists.
        if let Ok(new_resp) = self
            .http
            .put(format!("http://127.0.0.1:{cdp_port}/json/new?about:blank"))
            .send()
            .await
            && let Ok(val) = new_resp.json::<Value>().await
            && let Some(ws) = val.get("webSocketDebuggerUrl").and_then(Value::as_str)
        {
            return Ok(ws.to_string());
        }
        Err(format!(
            "no CDP page target exposed on 127.0.0.1:{cdp_port}"
        ))
    }

    /// Relay a strictly validated loopback OAuth callback URL (`http://localhost:<port>/...` or
    /// `http://127.0.0.1:<port>/...`) directly to this node's loopback listener (e.g. `pi /login`
    /// or `codex login` waiting for its local callback).
    pub async fn relay_local_oauth_callback(
        &self,
        callback_url: &str,
        expected_port: Option<u16>,
    ) -> std::result::Result<PeerBrowserRpcResponse, String> {
        let target_url = validate_loopback_oauth_callback(callback_url, expected_port)?;
        let safe_target_url = redact_sensitive_url(&target_url);
        let resp = self
            .http
            .get(&target_url)
            .send()
            .await
            .map_err(|e| {
                format!(
                    "failed delivering OAuth callback to {safe_target_url}: {}",
                    redact_auth_secrets(&e.to_string())
                )
            })?;
        let status_code = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        let body_excerpt: String = redact_auth_secrets(&body).chars().take(400).collect();
        Ok(PeerBrowserRpcResponse::OAuthCallbackRelayed {
            status_code,
            target_url: safe_target_url,
            body_excerpt,
        })
    }
}

/// Strictly validate that an OAuth callback URL targets `http://localhost:<port>/...` or
/// `http://127.0.0.1:<port>/...`, rewriting `localhost` to `127.0.0.1` so it cannot be abused for SSRF.
pub fn validate_loopback_oauth_callback(
    raw: &str,
    expected_port: Option<u16>,
) -> std::result::Result<String, String> {
    let trimmed = raw.trim();
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|e| format!("invalid OAuth callback URL: {e}"))?;
    if parsed.scheme() != "http" {
        return Err(format!(
            "OAuth callback relay only allows loopback http:// URLs (got '{}://')",
            parsed.scheme()
        ));
    }
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    if host != "localhost" && host != "127.0.0.1" && host != "[::1]" && host != "::1" {
        return Err(format!(
            "OAuth callback relay refuses non-loopback host '{host}'; paste the http://localhost:<port>/... redirect URL"
        ));
    }
    let port = parsed
        .port()
        .ok_or_else(|| "OAuth callback URL must include an explicit loopback port".to_string())?;
    if let Some(exp) = expected_port
        && exp != port
    {
        return Err(format!(
            "OAuth callback URL port {port} does not match expected listener port {exp}"
        ));
    }
    let mut rewritten = parsed;
    rewritten
        .set_host(Some("127.0.0.1"))
        .map_err(|_| "failed rewriting callback host to 127.0.0.1".to_string())?;
    Ok(rewritten.to_string())
}

/// Normalize user-pasted OAuth callback input for a handoff session:
/// accepts either a loopback redirect URL (`http://localhost:<port>/...`) or a pasted
/// `<code>#<state>` authorization pair (used by headless Claude Code / Anthropic OAuth flows)
/// whenever a loopback `redirect_uri` in `oauth_url` or an explicit `expected_port` is known.
/// Always validates the resulting URL with [`validate_loopback_oauth_callback`].
pub fn resolve_oauth_callback_input(
    raw: &str,
    oauth_url: Option<&str>,
    expected_port: Option<u16>,
) -> std::result::Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("OAuth callback input cannot be empty".to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return validate_loopback_oauth_callback(trimmed, expected_port);
    }
    if let Some((code, state)) = trimmed.split_once('#') {
        let code = code.trim();
        let state = state.trim();
        if !code.is_empty()
            && !state.is_empty()
            && !code.chars().any(char::is_whitespace)
            && !state.chars().any(char::is_whitespace)
        {
            let mut base_url: Option<reqwest::Url> = None;
            if let Some(auth_raw) = oauth_url.map(str::trim).filter(|s| !s.is_empty())
                && let Ok(auth_parsed) = reqwest::Url::parse(auth_raw)
                && let Some((_, redirect)) = auth_parsed
                    .query_pairs()
                    .find(|(k, _)| k.eq_ignore_ascii_case("redirect_uri"))
                && let Ok(valid_base) = validate_loopback_oauth_callback(&redirect, expected_port)
                && let Ok(parsed_base) = reqwest::Url::parse(&valid_base)
            {
                base_url = Some(parsed_base);
            }
            let mut target = match base_url {
                Some(u) => u,
                None => {
                    let port = expected_port.ok_or_else(|| {
                        "pasted code#state requires a loopback callback port on this handoff session"
                            .to_string()
                    })?;
                    reqwest::Url::parse(&format!("http://127.0.0.1:{port}/callback"))
                        .map_err(|e| format!("failed constructing loopback callback URL: {e}"))?
                }
            };
            target
                .query_pairs_mut()
                .append_pair("code", code)
                .append_pair("state", state);
            return validate_loopback_oauth_callback(target.as_str(), expected_port);
        }
    }
    validate_loopback_oauth_callback(trimmed, expected_port)
}

/// Canonical Chromium launch arguments for managed QA / CUA browser sessions.
///
/// Always includes `--password-store=basic` and `--use-mock-keychain` so headless/WSL Linux
/// Chromium instances never deadlock `NetworkService` waiting on GNOME Keyring / SecretService
/// (`org.freedesktop.secrets`) over D-Bus before sending HTTP requests.
fn managed_browser_launch_args(
    cdp_port: u16,
    profile_dir: &Path,
    width: u32,
    height: u32,
    use_headless: bool,
    no_sandbox: bool,
    target: &str,
) -> Vec<String> {
    let mut args = vec![
        format!("--remote-debugging-port={cdp_port}"),
        "--remote-debugging-address=127.0.0.1".to_string(),
        format!("--user-data-dir={}", profile_dir.display()),
        format!("--window-size={width},{height}"),
        "--window-position=0,0".to_string(),
        "--no-first-run".to_string(),
        "--no-default-browser-check".to_string(),
        "--disable-dev-shm-usage".to_string(),
        "--use-gl=angle".to_string(),
        "--use-angle=swiftshader".to_string(),
        "--enable-unsafe-swiftshader".to_string(),
        "--password-store=basic".to_string(),
        "--use-mock-keychain".to_string(),
        "--disable-background-networking".to_string(),
        "--disable-sync".to_string(),
        "--metrics-recording-only".to_string(),
    ];
    if use_headless {
        args.push("--headless=new".to_string());
    }
    if no_sandbox {
        args.push("--no-sandbox".to_string());
    }
    args.push(target.to_string());
    args
}

fn normalize_nav_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "about:blank".to_string();
    }
    if trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("about:")
    {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    }
}

struct CdpKeySpec {
    key: String,
    code: String,
    vk_code: i32,
    modifiers: i32,
    text: Option<String>,
}

fn key_spec_for_cdp(raw: &str) -> CdpKeySpec {
    let trimmed = raw.trim();
    let mut modifiers = 0i32;
    let mut base = trimmed;
    for prefix in ["Ctrl+", "Control+", "ctrl+", "control+"] {
        if let Some(rest) = base.strip_prefix(prefix) {
            modifiers |= 2;
            base = rest;
        }
    }
    for prefix in ["Alt+", "alt+"] {
        if let Some(rest) = base.strip_prefix(prefix) {
            modifiers |= 1;
            base = rest;
        }
    }
    for prefix in ["Shift+", "shift+"] {
        if let Some(rest) = base.strip_prefix(prefix) {
            modifiers |= 8;
            base = rest;
        }
    }
    for prefix in ["Meta+", "Cmd+", "meta+", "cmd+"] {
        if let Some(rest) = base.strip_prefix(prefix) {
            modifiers |= 4;
            base = rest;
        }
    }

    match base.to_ascii_lowercase().as_str() {
        "enter" | "return" => CdpKeySpec {
            key: "Enter".into(),
            code: "Enter".into(),
            vk_code: 13,
            modifiers,
            text: Some("\r".into()),
        },
        "tab" => CdpKeySpec {
            key: "Tab".into(),
            code: "Tab".into(),
            vk_code: 9,
            modifiers,
            text: None,
        },
        "backspace" => CdpKeySpec {
            key: "Backspace".into(),
            code: "Backspace".into(),
            vk_code: 8,
            modifiers,
            text: None,
        },
        "escape" | "esc" => CdpKeySpec {
            key: "Escape".into(),
            code: "Escape".into(),
            vk_code: 27,
            modifiers,
            text: None,
        },
        "delete" | "del" => CdpKeySpec {
            key: "Delete".into(),
            code: "Delete".into(),
            vk_code: 46,
            modifiers,
            text: None,
        },
        "space" | " " => CdpKeySpec {
            key: " ".into(),
            code: "Space".into(),
            vk_code: 32,
            modifiers,
            text: Some(" ".into()),
        },
        "arrowup" | "up" => CdpKeySpec {
            key: "ArrowUp".into(),
            code: "ArrowUp".into(),
            vk_code: 38,
            modifiers,
            text: None,
        },
        "arrowdown" | "down" => CdpKeySpec {
            key: "ArrowDown".into(),
            code: "ArrowDown".into(),
            vk_code: 40,
            modifiers,
            text: None,
        },
        "arrowleft" | "left" => CdpKeySpec {
            key: "ArrowLeft".into(),
            code: "ArrowLeft".into(),
            vk_code: 37,
            modifiers,
            text: None,
        },
        "arrowright" | "right" => CdpKeySpec {
            key: "ArrowRight".into(),
            code: "ArrowRight".into(),
            vk_code: 39,
            modifiers,
            text: None,
        },
        "pageup" => CdpKeySpec {
            key: "PageUp".into(),
            code: "PageUp".into(),
            vk_code: 33,
            modifiers,
            text: None,
        },
        "pagedown" => CdpKeySpec {
            key: "PageDown".into(),
            code: "PageDown".into(),
            vk_code: 34,
            modifiers,
            text: None,
        },
        "home" => CdpKeySpec {
            key: "Home".into(),
            code: "Home".into(),
            vk_code: 36,
            modifiers,
            text: None,
        },
        "end" => CdpKeySpec {
            key: "End".into(),
            code: "End".into(),
            vk_code: 35,
            modifiers,
            text: None,
        },
        other => {
            let mut chars = other.chars();
            if let (Some(ch), None) = (chars.next(), chars.next()) {
                let upper = ch.to_ascii_uppercase();
                let code = if upper.is_ascii_alphabetic() {
                    format!("Key{upper}")
                } else if upper.is_ascii_digit() {
                    format!("Digit{upper}")
                } else {
                    String::new()
                };
                CdpKeySpec {
                    key: base.to_string(),
                    code,
                    vk_code: upper as i32,
                    modifiers,
                    text: if modifiers == 0 || modifiers == 8 {
                        Some(base.to_string())
                    } else {
                        None
                    },
                }
            } else {
                CdpKeySpec {
                    key: base.to_string(),
                    code: base.to_string(),
                    vk_code: 0,
                    modifiers,
                    text: None,
                }
            }
        }
    }
}

async fn cdp_send_command<S>(
    ws: &mut S,
    id: u64,
    method: &str,
    params: Value,
) -> std::result::Result<Value, String>
where
    S: SinkExt<WsMsg, Error = tokio_tungstenite::tungstenite::Error>
        + StreamExt<Item = std::result::Result<WsMsg, tokio_tungstenite::tungstenite::Error>>
        + Unpin,
{
    let payload = json!({ "id": id, "method": method, "params": params });
    ws.send(WsMsg::Text(payload.to_string().into()))
        .await
        .map_err(|e| format!("CDP send `{method}` failed: {e}"))?;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(format!("CDP `{method}` timed out waiting for response"));
        }
        let next = tokio::time::timeout(remaining, ws.next())
            .await
            .map_err(|_| format!("CDP `{method}` timed out"))?;
        match next {
            Some(Ok(WsMsg::Text(txt))) => {
                let Ok(val) = serde_json::from_str::<Value>(&txt) else {
                    continue;
                };
                if val.get("id").and_then(Value::as_u64) == Some(id) {
                    if let Some(err) = val.get("error") {
                        return Err(format!("CDP `{method}` error: {err}"));
                    }
                    return Ok(val.get("result").cloned().unwrap_or_else(|| json!({})));
                }
            }
            Some(Ok(WsMsg::Ping(p))) => {
                let _ = ws.send(WsMsg::Pong(p)).await;
            }
            Some(Ok(WsMsg::Close(_))) | None => {
                return Err(format!("CDP connection closed while awaiting `{method}`"));
            }
            Some(Err(e)) => {
                return Err(format!("CDP read error during `{method}`: {e}"));
            }
            _ => {}
        }
    }
}

fn pick_free_loopback_port() -> std::result::Result<u16, String> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("failed allocating free loopback CDP port: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("failed reading allocated port: {e}"))?
        .port();
    drop(listener);
    Ok(port)
}

async fn spawn_dedicated_xvfb(
    xvfb_bin: &str,
    width: u32,
    height: u32,
) -> std::result::Result<(String, Child), String> {
    let display_num = (99u32..=189)
        .find(|n| {
            !std::path::Path::new(&format!("/tmp/.X{n}-lock")).exists()
                && !std::path::Path::new(&format!("/tmp/.X11-unix/X{n}")).exists()
        })
        .ok_or_else(|| "no free Xvfb display slot available in :99..:189".to_string())?;
    let display_id = format!(":{display_num}");
    let mut cmd = Command::new(xvfb_bin);
    cmd.arg(&display_id)
        .arg("-screen")
        .arg("0")
        .arg(format!("{width}x{height}x24"))
        .arg("-nolisten")
        .arg("tcp")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    anvil_cli_runtime::configure_process_group(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed spawning `{xvfb_bin} {display_id}`: {e}"))?;
    let mut pg_guard = anvil_cli_runtime::ProcessGroupKillGuard::new(child.id());

    let sock_path = PathBuf::from(format!("/tmp/.X11-unix/X{display_num}"));
    for _ in 0..24 {
        if let Ok(Some(st)) = child.try_wait() {
            pg_guard.disarm();
            return Err(format!(
                "Xvfb {display_id} exited immediately ({})",
                crate::process_util::format_exit_status(st)
            ));
        }
        if sock_path.exists() {
            debug!(xvfb_display = %display_id, "started dedicated Xvfb display for managed browser");
            pg_guard.disarm();
            return Ok((display_id, child));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    pg_guard.disarm();
    Ok((display_id, child))
}

async fn read_command_first_line(bin: &str, args: &[&str]) -> Option<String> {
    let mut cmd = Command::new(bin);
    cmd.args(args);
    let out = crate::process_util::run_bounded_command_capture(
        &mut cmd,
        bin,
        Duration::from_secs(3),
        16 * 1024,
        None,
    )
    .await
    .ok()?;
    if out.timed_out {
        return None;
    }
    let first = out.stdout.lines().next().map(str::trim).unwrap_or("");
    if !first.is_empty() {
        Some(first.to_string())
    } else {
        let efirst = out.stderr.lines().next().map(str::trim).unwrap_or("");
        (!efirst.is_empty()).then(|| efirst.to_string())
    }
}

fn is_running_as_root() -> bool {
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Uid:") {
                let first = rest.split_whitespace().next().unwrap_or("");
                return first == "0";
            }
        }
    }
    std::env::var("USER")
        .map(|u| u.trim() == "root")
        .unwrap_or(false)
}

fn is_wsl_env() -> bool {
    std::env::var("WSL_DISTRO_NAME")
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
        || std::fs::read_to_string("/proc/version")
            .ok()
            .is_some_and(|v| {
                let low = v.to_ascii_lowercase();
                low.contains("microsoft") || low.contains("wsl")
            })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn install_script_includes_distros_cua_driver_and_json_marker() {
        let script = build_browser_stack_install_script(&BrowserStackInstallRequest::default());
        assert!(script.contains("pacman -Sy --noconfirm --needed"));
        assert!(script.contains("https://cua.ai/driver/install.sh"));
        assert!(script.contains("--no-connect --no-test --no-modify-path"));
        assert!(script.contains("xorg-server-xvfb"));
        assert!(script.contains(INSTALL_JSON_PREFIX));
    }

    #[test]
    fn parses_install_summary_json_marker() {
        let stdout = concat!(
            "[1/3] Installing...\n",
            "ANVIL_BROWSER_INSTALL_JSON={\"browser_path\":\"/usr/bin/chromium\",\"browser_version\":\"Chromium 135\",\"cua_driver_path\":\"/usr/local/bin/cua-driver\",\"cua_driver_version\":\"cua-driver 0.6.8\",\"xvfb_path\":\"/usr/bin/Xvfb\",\"doctor_summary\":\"ok\"}\n"
        );
        let parsed = parse_install_summary_json(stdout);
        assert_eq!(parsed.browser_path.as_deref(), Some("/usr/bin/chromium"));
        assert_eq!(parsed.browser_version.as_deref(), Some("Chromium 135"));
        assert_eq!(
            parsed.cua_driver_path.as_deref(),
            Some("/usr/local/bin/cua-driver")
        );
        assert_eq!(
            parsed.cua_driver_version.as_deref(),
            Some("cua-driver 0.6.8")
        );
        assert_eq!(parsed.xvfb_path.as_deref(), Some("/usr/bin/Xvfb"));
        assert_eq!(parsed.doctor_summary.as_deref(), Some("ok"));
    }

    #[test]
    fn validates_loopback_oauth_callback_and_rejects_external_hosts() {
        let ok = validate_loopback_oauth_callback(
            "http://localhost:1455/auth/callback?code=xyz&state=123",
            Some(1455),
        )
        .expect("valid loopback callback");
        assert_eq!(ok, "http://127.0.0.1:1455/auth/callback?code=xyz&state=123");

        assert!(
            validate_loopback_oauth_callback("https://evil.example/cb?code=1", None).is_err(),
            "must reject non-loopback host"
        );
        assert!(
            validate_loopback_oauth_callback("http://localhost:9999/cb", Some(1455)).is_err(),
            "must reject mismatched port"
        );
        assert!(
            validate_loopback_oauth_callback("http://10.0.0.1:1455/cb", None).is_err(),
            "must reject LAN IP"
        );
    }

    #[tokio::test]
    async fn relays_loopback_oauth_callback_to_local_listener() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let n = sock.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            sock.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 14\r\n\r\nlogin complete",
            )
            .await
            .unwrap();
            req
        });

        let mgr = BrowserRuntimeManager::new(
            NodeId::new("node-test"),
            "archlinux".into(),
            std::env::temp_dir().join("anvil-browser-test"),
        );
        let resp = mgr
            .relay_local_oauth_callback(
                &format!("http://localhost:{port}/auth/callback?code=test123"),
                Some(port),
            )
            .await
            .expect("relay should succeed");
        match resp {
            PeerBrowserRpcResponse::OAuthCallbackRelayed {
                status_code,
                body_excerpt,
                ..
            } => {
                assert_eq!(status_code, 200);
                assert_eq!(body_excerpt, "login complete");
            }
            other => panic!("unexpected response: {other:?}"),
        }
        let raw_req = server.await.unwrap();
        assert!(raw_req.contains("GET /auth/callback?code=test123"));
    }

    #[test]
    fn cdp_key_spec_maps_special_and_modified_keys() {
        let enter = key_spec_for_cdp("Enter");
        assert_eq!(enter.vk_code, 13);
        assert_eq!(enter.text.as_deref(), Some("\r"));

        let ctrl_a = key_spec_for_cdp("Ctrl+a");
        assert_eq!(ctrl_a.modifiers, 2);
        assert_eq!(ctrl_a.code, "KeyA");
        assert!(ctrl_a.text.is_none());
    }

    #[test]
    fn resolves_code_hash_state_oauth_input_to_strict_loopback_url() {
        let url = resolve_oauth_callback_input(
            "abcCODE123#stateXYZ_9",
            Some("https://claude.ai/oauth/authorize?redirect_uri=http%3A%2F%2Flocalhost%3A44532%2Fauth%2Fcallback&state=stateXYZ_9"),
            Some(44532),
        )
        .expect("code#state with loopback redirect_uri");
        assert_eq!(
            url,
            "http://127.0.0.1:44532/auth/callback?code=abcCODE123&state=stateXYZ_9"
        );

        let fallback = resolve_oauth_callback_input(
            "abcCODE123#stateXYZ_9",
            Some("https://claude.ai/oauth/authorize?redirect_uri=https%3A%2F%2Fplatform.claude.com%2Foauth%2Fcode%2Fcallback"),
            Some(44532),
        )
        .expect("code#state with expected_port fallback");
        assert_eq!(
            fallback,
            "http://127.0.0.1:44532/callback?code=abcCODE123&state=stateXYZ_9"
        );

        assert!(
            resolve_oauth_callback_input("abcCODE123#stateXYZ_9", None, None).is_err(),
            "code#state without loopback port must be rejected"
        );
    }

    #[test]
    fn managed_browser_launch_args_disable_os_keyring_deadlock() {
        let args = managed_browser_launch_args(
            45123,
            Path::new("/tmp/anvil-prof"),
            1280,
            800,
            true,
            true,
            "http://127.0.0.1:8080/",
        );
        assert!(args.iter().any(|a| a == "--remote-debugging-port=45123"));
        assert!(
            args.iter().any(|a| a == "--password-store=basic"),
            "must disable Linux SecretService/GNOME Keyring D-Bus OSCrypt wait"
        );
        assert!(
            args.iter().any(|a| a == "--use-mock-keychain"),
            "must disable macOS/OS keychain prompts in managed Chromium"
        );
        assert!(args.iter().any(|a| a == "--use-angle=swiftshader"));
        assert!(args.iter().any(|a| a == "--enable-unsafe-swiftshader"));
        assert!(args.iter().any(|a| a == "--headless=new"));
        assert!(args.iter().any(|a| a == "--no-sandbox"));
        assert_eq!(args.last().map(String::as_str), Some("http://127.0.0.1:8080/"));
    }
}
