# 11 — System Ops Browser & CUA Provisioning, Hybrid Execution, and Live Browser Handoff

**Abstraction:** `BrowserRuntimeManager` (`anvil-runtime::browser`) + `PeerBrowserRpcRequest` (`/v1/peer/browser/rpc`) + 3 canonical `SystemOpsTool` capabilities (`install_browser_stack`, `run_browser_cua`, `browser_handoff`) + automatic browser/CUA node capability probing (`browser`, `chromium`, `cua`, `cua-driver`, `xvfb`, `browseros`) + Live Browser Handoff UI in Studio & Mobile PWA.
**Goal:** Give the System Ops agent (`lane_ops`) first-class ability to install Chromium + headless display (`Xvfb`/AT-SPI) + `trycua/cua` (`cua-driver`) onto any cluster node (`ubuntu-wsl`, `archlinux`, `mac-studio`), run hybrid browser/desktop Computer-Use tasks (preferring signed-in **BrowserOS neo** when local/reachable and **`cua-driver` MCP + managed Chromium** on remote/headless peers), and surface a safe **Live Browser Handoff** (interactive remote Chromium viewport + loopback OAuth callback relay) whenever login, OAuth consent (`pi /login`, `codex login`), MFA, or CAPTCHA requires the human user.

---

## Core Architectural Invariants

1. **Idempotent Cross-Distro Provisioning & Self-Advertising Capabilities:**
   - `install_browser_stack` streams live install progress across Studio, Mobile PWA, and CLI over `/v1/peer/ops/ws` (Arch `pacman`, Ubuntu/Debian `apt-get` with non-snap fallback, Fedora `dnf`, macOS `brew`, plus official Rust `cua-driver` installer).
   - Every node automatically probes and advertises `browser`, `chromium`/`chrome`, `cua`, `cua-driver`, `xvfb`, and `browseros` in `capabilities.rs` on startup and immediately after ops installs.

2. **Hybrid CUA Execution (`BrowserOS neo` + `trycua/cua` `cua-driver`):**
   - `run_browser_cua(backend="auto")` prefers local signed-in **BrowserOS neo** MCP (`BROWSEROS_MCP_URL` or WSL bridge with `BrowserOsSessionHook`) when targeting the local host and reachable.
   - On remote/headless peers (e.g. `archlinux`) or when `backend="cua_driver"`, the Leader ensures persistent-profile Chromium (+ `Xvfb` on headless Linux) and proxies real `cua-driver mcp` tools over authenticated `/v1/peer/browser/rpc`, with multimodal screenshot tool outputs forwarded directly to `OpenAiResponsesModel` (`function_call_output` `input_image`) plus managed CDP companions.

3. **Safe Human-in-the-Loop Auth & Loopback-Only OAuth Callback Relay:**
   - Agents NEVER attempt to bypass CAPTCHAs or solicit raw passwords/2FA codes in chat.
   - `browser_handoff` / `request_browser_handoff` broadcasts durable `DaemonEvent::BrowserHandoffUpdated`, opening an interactive remote browser takeover modal in Studio & Mobile PWA (live CDP JPEG viewport + scaled click/double-click/right-click/scroll + keyboard/URL controls) AND a strictly loopback-validated (`http://127.0.0.1:<port>/...` / `http://localhost:<port>/...`) OAuth callback relay targeting the peer running the CLI login listener.
