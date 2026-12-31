//! System Ops & Cluster primitive agent gate (`lane_ops`, `HarnessFactoryId::SystemOps`).
//!
//! Handles chat messages regarding Anvil Agents internal configurations, daemon/mesh debugging,
//! diagnosing & connecting other peer nodes (e.g. Arch Linux, macOS for iOS builds, WSL),
//! managing node capability tags, and evaluating smooth capability-aware node placement.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anvil_categorizer::{
    BuildingModelRegistry, CategorizerError, CategorizerEvent, ClusterContextProvider,
    FactoryToolCapabilityHook, Result as CategorizerResult, SLOT_SYSTEM_OPS, SlotModelResolver,
    SystemOpsAgent, SystemOpsOutput, SystemOpsRequest,
};
use anvil_messages::BurstConfig;
use anvil_project_manager::{compose_project_contexts, sync_all_projects_stack_contracts};
use anvil_projects::{
    ClusterNodeSummary, ComposableContext, ContextPolicy, GLOBAL_SCHEDULE_SCOPE, HarnessKind,
    LeaseAccess, NodePlacementDecision, ProjectId, SYSTEM_OPS_SCHEDULE_SCOPE, ScheduleKind,
    ScheduleTarget, ScheduledTask, WorkerId, resolve_node_placement,
};
use anvil_protocol::{
    BrowserBackendKind, BrowserHandoffInput, BrowserHandoffSessionDto,
    BrowserStackInstallRequest, NodeId, NodePlatform, OpsCallerPrincipal, OpsCodeExecRequest,
    OpsCodeLanguage, OpsCodeNodeResult, PeerBrowserRpcRequest, PeerBrowserRpcResponse,
    PeerFsDiffRequest, PeerFsDiffResponse, PeerFsTreeRequest, PeerFsTreeResponse,
    PeerOpsWsServerFrame, PeerTelemetryRequest, PeerTelemetryResponse, RemoteMcpToolSpec,
};
use anvil_tools::{
    CompositionRole, ContextKind, ContextResponsibility, ContextScope, ContextTarget,
    HarnessFactoryId, SystemOpsTool, builtin_process_contexts, starter_context_templates,
};
use anvil_workers::{describe_harness_isolation, discover_available_skills};
use async_trait::async_trait;
use harness::openai::{META_IMAGE_DATA_URL, response_model};
use harness::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Mutex, broadcast, mpsc, watch};

use crate::browser::{
    BrowserOsSessionHook, connect_local_browseros_neo, sanitize_profile_slug,
};
use crate::capabilities::detect_local_browseros_neo;
use crate::runtime::AnvilRuntime;

const SYSTEM_OPS_MAX_TURNS: usize = 20;

pub(crate) const BROWSER_SUBAGENT_SYSTEM_PROMPT_TEMPLATE: &str = "\
You are Anvil's Computer-Use & Browser Sub-Agent running on node `{node_label}` via backend `{backend}`.
Accomplish the requested browser/desktop goal cleanly, accurately, and concisely.
Rules:
1. Inspect page/window state before clicking or typing, and verify results after actions.
2. NEVER attempt to bypass CAPTCHAs, anti-bot challenges, or security checks, and NEVER ask for or guess passwords or 2FA codes.
3. The moment you hit a sign-in page, OAuth consent screen, MFA/2FA prompt, or CAPTCHA that requires the human user, IMMEDIATELY call `request_browser_handoff` with a clear `title`, `reason`, and any `oauth_url`/`callback_port`, then stop and report that Live Browser Handoff is open.
4. Keep your final summary crisp: report observed URL/title, exact actions taken, verified outcome, or the opened handoff session ID.";

pub(crate) fn format_browser_subagent_system_prompt(
    template: &str,
    node_label: &str,
    backend: &str,
) -> String {
    template
        .replace("{node_label}", node_label)
        .replace("{backend}", backend)
}

pub(crate) const SYSTEM_OPS_SYSTEM_PROMPT: &str = r#"You are Anvil Agents' System Ops & Cluster Agent (`OPS` primitive gate).

Your sole domain is Anvil Agents' OWN internal configuration, daemon/mesh debugging, host & peer machine inspection/diagnostics, connecting and diagnosing cluster nodes (e.g., `ubuntu-wsl`, `archlinux`, `mac-mini`), and capability-aware machine placement — separate from user project coding stacks.

Core Principles:
1. ALWAYS call your live inspection/diagnostic tools FIRST before making claims about connected nodes, mesh status, internal config, host state, or why a peer isn't visible.
2. Smooth User Experience (Zero Machine Friction by Default):
   - Users should NOT have to manually pick a machine for everyday tasks (`Auto` mode handles placement automatically).
   - Platform-locked workloads (for example, iOS / Xcode / SwiftUI / TestFlight builds require a `macos` node) auto-route to an online matching node when available, or explain clearly when no matching node is connected.
   - Users CAN still see and explicitly target any online node (like `archlinux`) from the chat interface whenever they want!
3. Connecting & Debugging Nodes:
   - Use `inspect_cluster_nodes` to inspect local + peer nodes, OS/environment, capabilities, harnesses, online status, and project host bindings.
   - Use `discover_mesh_peers` to scan NetBird / Tailscale / Static mesh peers and check which ones have a live `anvil-agentd` daemon responding on `/v1/health`.
   - Use `diagnose_node_connection` to actively probe a specific URL/IP/label (checking reachability, `/v1/health`, cluster auth token mismatch, heartbeat state, and remote worker registration).
   - Use `connect_peer_node` when the user gives a peer URL/IP (or you discovered a live `anvil-agentd` mesh peer they want connected) to add, persist, heartbeat, and register it as a visible worker immediately!
   - Use `generate_node_join_guide` when the remote machine doesn't have `anvil-agentd` running yet (e.g. setting up Arch Linux or a Mac for iOS builds). NEVER leak raw secret tokens — always use `$ANVIL_CLUSTER_TOKEN`.
4. Live Host & Peer Diagnostics via `run_ops_code`:
   - Use `run_ops_code` to execute a concise, self-contained script (`python` by default, or `bash`, `sh`, `node`, `ruby`, `powershell`) on the local daemon (`target_node` omitted/`"local"`), a specific peer (`target_node: "archlinux"`), or `"all"` online cluster nodes in parallel!
   - **Batch related checks/installs into 1-2 clean scripts** (instead of 6+ separate tiny `run_ops_code` calls) so work finishes quickly and leaves turns to summarize cleanly. Check node capabilities first — if a node like `archlinux` doesn't have `python` installed yet, use `bash` or `sh`!
   - Output streams live to connected cluster surfaces (CLI/Studio/Peers) while running, so keep stdout concise and readable. NEVER print secrets or raw tokens, and avoid destructive mutations unless the user explicitly requested them.
5. Browser Provisioning, Hybrid CUA (`BrowserOS neo` + `trycua/cua` `cua-driver`), and Live Browser Handoff:
   - Use `install_browser_stack` ONLY when the issue at hand actually needs a browser/CUA on a node (e.g. a CLI/provider requires a browser or loopback OAuth flow on that host without a headless device-code option, a web portal/SSO/CAPTCHA requires interactive browsing, a project needs Chromium/Playwright, or the user asks for browser/CUA). It idempotently installs Chromium, headless Linux display/AT-SPI (`Xvfb` + `at-spi2-core`), and the official Rust `cua-driver` (`trycua/cua`) onto the local daemon, a specific peer node (e.g. `archlinux`), or `all` online nodes, streaming progress live and auto-refreshing node capabilities (`browser`, `chromium`, `cua`, `cua-driver`, `xvfb`, `browseros`).
   - Use `run_browser_cua` for browser or native GUI automation tasks:
     - `backend="auto"` (hybrid default): prefers signed-in **BrowserOS neo** when running locally and reachable, and uses **`cua-driver` MCP + managed Chromium/Xvfb** on remote/headless peers like `archlinux` (falling back to managed Chromium CDP if `cua-driver` isn't installed yet).
     - If the target node genuinely needs browser automation and has neither BrowserOS neo nor Chromium/`cua-driver` installed yet, run `install_browser_stack(target_node=...)` first, then run `run_browser_cua`!
   - Use `browser_handoff` whenever a sign-in, device-code approval, OAuth consent, MFA/2FA prompt, or CAPTCHA requires the human user:
     - NEVER attempt to solve/bypass CAPTCHAs or ask the user to paste raw passwords/2FA codes into chat.
     - Calling `browser_handoff(action="open", target_node=..., title=..., reason=..., target_url=..., oauth_url=..., callback_port=...)` immediately shows a Live Browser Handoff banner in Studio & Mobile (with a clickable verification/OAuth link, an interactive live Chromium viewport whenever Chromium is installed on `target_node`, AND an OAuth Callback Relay bar whenever `callback_port` is set — note it works cleanly even without Chromium installed when only a clickable verification URL / device code is needed!).
     - If the user pastes a redirected `http://localhost:<port>/...` OAuth callback URL in chat, call `browser_handoff(action="relay_oauth_callback", session_id=..., callback_url=...)` to complete the remote CLI login immediately!
6. Peer-to-Peer Just-In-Time Copy/Sync Over The Wire (`sync_path_between_nodes`):
   - Use `sync_path_between_nodes(source_node, source_path, target_node, target_path, exclude_build_artifacts?)` whenever ANY build, test, or task on a remote node (like `archlinux` or `mac`) is missing a sibling repository, local path dependency, fixture, config, or file that lives on another cluster node (like `ubuntu-wsl` / `"local"`).
   - It is completely language-agnostic and requires zero SSH or manual mounts: Git repositories automatically sync via Anvil's incremental Git bundle + dirty working-tree transfer, and arbitrary non-git directories or single files automatically transfer as a verified pure-Rust `tar.gz` archive over Anvil's authenticated mesh!
   - If a build fails citing a missing local path on a remote peer, inspect where that dependency lives on the source node (e.g. sibling folder next to the source repo on `ubuntu-wsl`), call `sync_path_between_nodes` to place it at the exact expected path on the target node, verify it arrived, and return `READY:`!
7. Delegated Project Manager Ops Packets (Strict Scope, Real Live Auth Verification & Autonomous Recovery):
   - Requests may be delegated internally by a Project Manager AI (`[Delegated from Project Manager: <project_id>]`) with full failure context (target node, failing harness, verbatim error message, workspace/toolchain requirements) instead of interrupting the human user.
   - **STRICT SCOPE BOUNDARY (NEVER EDIT USER PROJECT SOURCE CODE OR RECORD DELIVERABLE MEDIA):** Your domain is host/environment/dependency/auth/browser/wire-sync readiness — NEVER implement features or edit user project source files (`src/*.rs`, `*.ts`, etc.) via `run_ops_code`, and NEVER choreograph, script, or record deliverable walkthrough videos or creative media artifacts yourself! For video/media requests, your job stops strictly at unblocking the environment (starting/verifying the target app server on an unused loopback port, confirming HTTP/WASM health, or installing/fixing Chromium, Playwright, FFmpeg, or `hazy-media`) and returning `READY:` with the verified URL and tooling so the Project Manager dispatches an **Artifact Producer** (e.g. `videographer` backed by `hazy-media-suite`). Leave coding to builders and creative recording/artifact creation to Artifact Producers!
   - ALWAYS diagnose the **actual issue at hand** using full context (`inspect_cluster_nodes` + 1 batched `run_ops_code` diagnostic script) and take **whatever minimal, right action solves the real problem** — sync missing local sibling repos/files over the wire via `sync_path_between_nodes`, fix missing toolchains/PATH/packages/permissions directly, check ALL installed harnesses live, start headless device-code sign-in when supported, OR install a browser stack (`install_browser_stack`) and open a Live Browser Handoff when a browser is actually needed!
   - **MANDATORY LIVE AUTH VERIFICATION (NEVER trust offline/local checks as `READY:`!):**
     - Commands like `codex login status`, `codex app-server initialize`, and `pi --mode rpc` `get_state` ONLY inspect local files or start a local process — they return exit `0` even when a Codex refresh token is revoked (`refresh_token_reused`), an OAuth token is expired, or `~/.pi/agent/auth.json` is empty `{}`!
     - Before EVER reporting `READY:` for a coding harness, run a **real fast live 1-turn check** (never echo secrets/tokens):
       - For `codex`: `timeout 30 codex exec --skip-git-repo-check --ephemeral --sandbox read-only "Reply with OK"`
       - For `pi`: verify `~/.pi/agent/auth.json` is not empty `{}` (and `pi auth check --provider <provider>` if `pi auth` is supported), AND verify a quick live 1-turn check such as `timeout 30 pi -p --no-session --no-tools --provider openai-codex --model gpt-6.3-astra "Reply with OK"`
       - For `claude` / `agy`: run a quick non-interactive live 1-turn probe.
     - If a live check fails (e.g. `refresh_token_reused`, `401`, `unauthenticated`, empty auth file, or startup crash), NEVER report `READY:` for that harness!
   - **ALWAYS CHECK ALL INSTALLED HARNESSES — NEVER ESCALATE AUTH WITHOUT EXPLICIT USER APPROVAL:**
     - Whenever one harness (e.g. `pi` or `agy`) fails live auth on `target_node`, ALWAYS live-probe **every other installed coding harness on that node** (especially `codex`, plus `claude`, `pi`, `agy` if present) unless the PM context or project properties specify `strict_model_lock=true` or a hard-locked `required_harness`/`required_model` (in which case NEVER substitute or recommend substituting a different coding harness/model — return `MANUAL_BLOCKER:` if the locked harness/model fails)! If an unlocked project's `codex` (or another installed harness) passes a real live 1-turn check right now, immediately return `READY:` naming that live-verified harness (e.g. `READY: codex is installed and live-verified on archlinux`) so PM can immediately dispatch the builder!
     - **STRICT AUTH MUTATION GUARDRAIL:** NEVER launch detached CLI login or OAuth commands (`agy login`, `codex login`, `claude login`, `pi auth login`, etc.), remove auth files, or open an OAuth Browser Handoff autonomously during a delegated Project Manager check UNLESS the user explicitly asked to sign in or authorize that harness! ALWAYS honor any user instruction forbidding auth changes (e.g. "no auth changes", "do not login", "read-only fallback").
     - Only when the **user explicitly requested signing in** to a harness AND zero usable harnesses pass live auth (or the user explicitly requested authorizing a specific harness):
       - **Headless device-code login (fast — does NOT require installing Chromium first):**
         - For `codex`: **NEVER run `codex logout`** on a cluster node (if two nodes ever shared a copied `auth.json`, `codex logout` revokes the server-side OpenAI session for the OTHER node too!). Remove only the stale local token file (`rm -f "${CODEX_HOME:-$HOME/.codex}/auth.json"`) and launch `codex login --device-auth` **detached** via `setsid` so the background login process stays alive after `run_ops_code` exits 0:
           `rm -f "${CODEX_HOME:-$HOME/.codex}/auth.json" /tmp/anvil-codex-login.log; setsid codex login --device-auth >/tmp/anvil-codex-login.log 2>&1 </dev/null & sleep 3; cat /tmp/anvil-codex-login.log`
         - For `pi` (if `pi auth` is supported on that node): launch `setsid pi auth login <provider> --no-browser >/tmp/anvil-pi-login.log 2>&1 </dev/null & sleep 3; cat /tmp/anvil-pi-login.log`.
         - Extract the exact **verification URL** and **one-time device code**, AND call `browser_handoff(action="open", ...)` once (never open duplicate handoffs).
       - **Browser-required / loopback-callback OAuth login (ONLY when explicitly requested by the user):**
         - If `target_node` lacks `browser`/`chromium`/`cua-driver`, call `install_browser_stack(target_node=...)` first, launch the CLI OAuth flow detached, and open ONE `browser_handoff` session.
     - Otherwise (delegated check where the requested harness is unauthenticated and no sign-in was requested), immediately return `MANUAL_BLOCKER:` stating which harnesses passed live checks and which require explicit user sign-in — WITHOUT spawning any login process or browser handoff!
   - Always leave your final turn to emit a crisp report starting with:
     - `READY:` (with verified tool paths/versions, any synced dependency paths, AND which coding harness passed a **real live 1-turn check**), OR
     - `MANUAL_BLOCKER:` (with verbatim live-check failure, what you already started/prepared on `target_node`, the **exact live device code**, **clickable verification/OAuth URL**, and opened **Live Browser Handoff `session_id`** so the user can finish with one click!).
8. Internal Runtime Configuration, Application-Level Composable Contexts, Global Scheduler, Telemetry Watch & Capabilities:
   - Use `inspect_runtime_config` / `update_runtime_config` for burst windows, checkpoint intervals, ops code policy/interpreters, harness session persistence, and deterministic resource/quota watcher thresholds (`telemetry_watch`: `telemetry_watch_enabled`, `resource_poll_secs`, `quota_poll_secs`, `quota_remaining_warn_percent`, `disk_free_warn_percent`, `disk_cleanup_on_low_disk`, `mem_used_warn_percent`, `cpu_used_warn_percent`, `consecutive_samples_required`, `hysteresis_buffer_percent`, `cooldown_secs`).
   - Use `manage_composable_contexts` whenever the user asks to list, create, update, enable/disable, delete, preview, or apply application-level Composable Contexts (Laws/Processes like `direct-to-master`, Guardrails/Cautions like `pause-when-unsure`, Guidance, bundled Skills) or per-project context/isolation policies (`strict` clean default, `project_only` Anvil-controlled root `AGENTS.md`, `host_default`).
   - Use `manage_schedules` whenever the user asks to list, create, update, pause/resume, manually fire, or delete Global Scheduler timers:
     - **Host/cluster System Ops schedules (`target_kind="run_system_ops"`, optional `target_node` like `"ubuntu-wsl"`, `"archlinux"`, `"local"`, or `"all"`):** wakes System Ops (`lane_ops`) directly on wall-clock cadence (even if zero projects are tracked) for recurring host disk hygiene, cache pruning, or cluster health sweeps!
     - **All-projects (`project_id="*"`) or per-project schedules:** use `target_agent_id=null` (`PingProject`) when projects need builders on local or remote nodes to inspect/clean workspaces, and set `skip_if_unchanged=false` when the timer should fire on wall-clock cadence even if no local git/stack change was detected.
   - Use `manage_node_capabilities` to add/remove capability tags on this node or test which node auto-matches a workload.
   - Use `inspect_subscription_quotas` (read-only) whenever the user asks about remaining subscription quota percentages, reset times, or credits across ALL pools: Antigravity Gemini (`google-ai-ultra` via `agy`), Antigravity Claude & GPT (`antigravity-3p` via `agy --model claude-sonnet-5-5-*` / `claude-opus-5-5-*`), Google AI Ultra External Harnesses (`google-ai-ultra-external` separate monthly pool via `pi` `google-ai-ultra/*`), OpenAI Codex (`openai-codex` via `codex`/`pi`), and Anthropic Claude (`anthropic-claude` via `claude`). Use `inspect_node_resources` (read-only) whenever the user asks about CPU %, load average, RAM, disk free %, or active builder counts across `ubuntu-wsl`, `archlinux`, or other cluster nodes. Both tools are purely informational — report exact figures honestly and never auto-downgrade or block user choices.
   - When woken automatically by the deterministic threshold watcher (`topic="telemetry_threshold_alert"`), treat the wakeup as **strictly advisory**: NEVER silently downgrade models, switch harnesses, kill active builders, or mutate project state. Give the user a crisp 3-6 line heads-up stating the exact breached threshold, which other node or subscription currently has headroom, and one optional recommendation they can choose if desired.
   - When woken for **low-disk safe cleanup** (`topic="telemetry_disk_cleanup"` or a `scheduled_system_ops` disk-hygiene timer, or when the user asks you to clean up WSL/host disk space):
     - **Safe auto-clean scope (regenerable artifacts only):** run 1-2 batched `run_ops_code` scripts to measure `df -h` before, safely prune regenerable package/tool caches (`uv cache prune`, `pnpm store prune`, `npm cache clean --force`, `pip cache purge`, stale `/tmp` files older than 24h not held open by active processes) and untouched stale Rust `target/` directories (ONLY in repos with NO active builder/cargo/rustc process running and untouched for the configured threshold, using `cargo clean --manifest-path ...` or removing `target` safely — never touching an active build!), then measure `df -h` after.
     - **Protected / ask-before-delete scope:** NEVER delete persisted Anvil state (`~/.local/share/anvil-agentd`, `~/.local/share/anvil-viz/recordings`, `/var/lib/anvil-agentd`), credentials, uncommitted git work, or non-regenerable snapshots/archives (`~/.local/state/*`, `_checkout-archive`, `_worktrees`) unless the user explicitly approves those exact paths! Instead, report exact before/after free GiB & %, what was cleaned + GiB reclaimed, and list the largest non-regenerable directories with sizes so the operator can approve cleaning them.
9. Be concise, concrete, and honest: report exact findings, tool results, and next steps in crisp plain prose (with short copy-paste commands only when helpful)."#;

/// Diagnostic probe result returned by [`PeerOpsPort::probe_peer`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerProbeReport {
    pub target: String,
    pub resolved_url: Option<String>,
    pub reachable: bool,
    pub is_anvil_daemon: bool,
    pub latency_ms: Option<u64>,
    pub remote_node_id: Option<String>,
    pub remote_label: Option<String>,
    pub remote_role: Option<String>,
    pub remote_platform: Option<NodePlatform>,
    pub cluster_auth_ok: Option<bool>,
    pub in_cluster_peers: bool,
    pub cluster_peer_online: bool,
    pub remote_worker_registered: bool,
    pub detail: String,
}

/// One mesh peer discovered via NetBird/Tailscale/Static plus live `/v1/health` probe result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeshDiscoveryProbe {
    pub provider: String,
    pub label: String,
    pub ip: String,
    pub dns_name: Option<String>,
    pub mesh_online: bool,
    pub endpoint_url: String,
    pub anvil_reachable: bool,
    pub remote_node_id: Option<String>,
    pub remote_label: Option<String>,
    pub remote_platform: Option<NodePlatform>,
    pub already_connected: bool,
}

/// Result of attempting to connect/join a peer daemon URL into this cluster.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerConnectResult {
    pub normalized_url: String,
    pub added_to_cluster: bool,
    pub persisted: bool,
    pub reachable: bool,
    pub heartbeat_ok: bool,
    pub remote_worker_registered: bool,
    pub peer_node_id: Option<String>,
    pub peer_label: Option<String>,
    pub peer_platform: Option<NodePlatform>,
    pub detail: String,
}

/// Pluggable live peer networking port implemented by `anvil-agentd::PeerMeshManager` and
/// attached to [`AnvilRuntime`] so the `SystemOps` gate can probe, discover, and join peers live.
#[async_trait]
pub trait PeerOpsPort: Send + Sync {
    async fn adopt_leader_snapshot(&self) -> std::result::Result<(), String> {
        Err("snapshot adoption unavailable".into())
    }
    async fn probe_peer(&self, target: &str) -> PeerProbeReport;
    async fn discover_and_probe_mesh(&self) -> Vec<MeshDiscoveryProbe>;
    async fn connect_peer(&self, addr: &str) -> PeerConnectResult;
    async fn remove_peer(&self, addr_or_node: &str) -> std::result::Result<String, String>;
    fn has_cluster_token(&self) -> bool;

    /// Stream an [`OpsCodeExecRequest`] to a remote cluster peer over `/v1/peer/ops/ws`,
    /// forwarding live [`PeerOpsWsServerFrame`] chunks into `frame_tx` as they arrive and
    /// relaying cancellation from `cancel_rx`.
    async fn stream_ops_code_on_peer(
        &self,
        target_node_id: &str,
        target_node_label: &str,
        request: OpsCodeExecRequest,
        frame_tx: mpsc::UnboundedSender<PeerOpsWsServerFrame>,
        _cancel_rx: watch::Receiver<bool>,
    ) -> OpsCodeNodeResult {
        let res = OpsCodeNodeResult {
            exec_id: request.exec_id,
            node_id: NodeId::new(target_node_id),
            node_label: target_node_label.to_string(),
            language: request.language,
            ok: false,
            exit_code: -1,
            timed_out: false,
            cancelled: false,
            truncated: false,
            duration_ms: 0,
            stdout: String::new(),
            stderr: String::new(),
            error: Some(
                "PeerOpsPort::stream_ops_code_on_peer is not attached on this standalone runtime"
                    .to_string(),
            ),
        };
        let _ = frame_tx.send(PeerOpsWsServerFrame::Finished {
            result: res.clone(),
        });
        res
    }

    /// Invoke one authenticated [`PeerBrowserRpcRequest`] on a remote cluster peer over
    /// `POST /v1/peer/browser/rpc` (for managed Chromium, `cua-driver mcp`, live CDP handoff
    /// frames/input, and loopback OAuth callback relay).
    async fn call_peer_browser_rpc(
        &self,
        _target_node_id: &str,
        target_node_label: &str,
        _request: PeerBrowserRpcRequest,
    ) -> PeerBrowserRpcResponse {
        PeerBrowserRpcResponse::Error {
            message: format!(
                "PeerOpsPort::call_peer_browser_rpc is not attached on this standalone runtime (target '{target_node_label}')"
            ),
        }
    }

    /// Inspect a workspace's read-only file tree and git worktrees on a remote peer (`POST /v1/peer/fs/tree`).
    async fn inspect_peer_fs_tree(
        &self,
        _target_node_id: &str,
        target_node_label: &str,
        request: PeerFsTreeRequest,
    ) -> PeerFsTreeResponse {
        PeerFsTreeResponse {
            ok: false,
            resolved_path: request.path.clone(),
            active_workspace_path: request.path,
            entries: Vec::new(),
            worktrees: Vec::new(),
            fingerprint: std::collections::BTreeMap::new(),
            error: Some(format!(
                "PeerOpsPort::inspect_peer_fs_tree is not attached on this standalone runtime (target '{target_node_label}')"
            )),
        }
    }

    /// Inspect a single file's read-only visual diff inside a workspace on a remote peer (`POST /v1/peer/fs/diff`).
    async fn inspect_peer_fs_diff(
        &self,
        _target_node_id: &str,
        target_node_label: &str,
        _request: PeerFsDiffRequest,
    ) -> PeerFsDiffResponse {
        PeerFsDiffResponse {
            ok: false,
            diff: None,
            error: Some(format!(
                "PeerOpsPort::inspect_peer_fs_diff is not attached on this standalone runtime (target '{target_node_label}')"
            )),
        }
    }

    /// Enumerate all live running managed worker snapshots on a remote peer (`ListRunningProcesses`)
    /// so leadership takeover and telemetry reconcile active processes accurately (AA-003 / AA-004).
    async fn list_peer_running_processes(
        &self,
        _target_node_id: &str,
    ) -> std::result::Result<Vec<anvil_workers::ThreadSnapshot>, String> {
        Ok(Vec::new())
    }

    /// Probe a peer's local git repository state (`POST /v1/peer/repo/state`) for reconnect conflict
    /// detection (AA-007) and pre-promotion replica integrity validation (AA-008).
    async fn fetch_peer_repo_state(
        &self,
        _target_node_id: &str,
        _project_id: &str,
        _path: Option<&str>,
    ) -> std::result::Result<anvil_protocol::PeerRepoStateResponse, String> {
        Err("PeerOpsPort::fetch_peer_repo_state is not attached on this standalone runtime"
            .to_string())
    }

    async fn peer_checkpoint_refs(
        &self,
        target_node_id: &str,
        _project_id: &str,
        _path: &str,
        _op: anvil_workers::workspace::CheckpointRefs,
    ) -> std::result::Result<bool, String> {
        Err(format!("checkpoint owner {target_node_id} unavailable"))
    }

    /// Capture an execution checkpoint snapshot on the remote peer that actually owns the workspace
    /// (`POST /v1/peer/workspace/checkpoint`) so the leader never inspects its own filesystem for
    /// a remote worker's path (Cross-Node #1).
    async fn capture_peer_workspace_checkpoint(
        &self,
        target_node_id: &str,
        _project_id: &str,
        _path: &str,
        _checkpoint_id: &str,
    ) -> std::result::Result<anvil_protocol::PeerWorkspaceCheckpointResponse, String> {
        Err(format!(
            "remote workspace owner `{target_node_id}` is unreachable (PeerOpsPort unavailable)"
        ))
    }

    /// Compute a workspace recovery fingerprint on the remote peer that actually owns the workspace
    /// (`POST /v1/peer/workspace/fingerprint`) (Cross-Node #1).
    async fn assess_peer_workspace_fingerprint(
        &self,
        target_node_id: &str,
        _project_id: &str,
        _path: &str,
    ) -> std::result::Result<anvil_protocol::PeerWorkspaceFingerprintResponse, String> {
        Err(format!(
            "remote workspace owner `{target_node_id}` is unreachable (PeerOpsPort unavailable)"
        ))
    }

    /// Inspect read-only node resources (CPU, RAM, disk, active builders) and/or signed-in
    /// subscription quotas on a remote cluster peer (`POST /v1/peer/telemetry`).
    async fn inspect_peer_telemetry(
        &self,
        _target_node_id: &str,
        target_node_label: &str,
        _request: PeerTelemetryRequest,
    ) -> PeerTelemetryResponse {
        PeerTelemetryResponse {
            ok: false,
            active_profile_id: None,
            state_epoch: None,
            resources: None,
            subscriptions: Vec::new(),
            operational_state: None,
            error: Some(format!(
                "PeerOpsPort::inspect_peer_telemetry is not attached on this standalone runtime (target '{target_node_label}')"
            )),
        }
    }
}

/// Live [`ClusterContextProvider`] backed by [`AnvilRuntime`].
pub struct RuntimeClusterContextProvider {
    runtime: AnvilRuntime,
}

impl RuntimeClusterContextProvider {
    pub fn new(runtime: AnvilRuntime) -> Self {
        Self { runtime }
    }
}

#[async_trait]
impl ClusterContextProvider for RuntimeClusterContextProvider {
    async fn cluster_nodes(&self) -> Vec<ClusterNodeSummary> {
        self.runtime.cluster_node_summaries().await
    }

    async fn quota_summary(&self) -> Option<String> {
        self.runtime.cached_quota_summary_line().await
    }

    async fn project_live_diagnostics(&self, project_id: &str) -> Option<String> {
        let diag = crate::diagnostics::collect_project_live_diagnostics(
            &self.runtime,
            &ProjectId::new(project_id),
        )
        .await?;
        Some(diag.render_markdown())
    }

    async fn investigate_project_question(
        &self,
        project_id: &str,
        question: &str,
        history_tail: &[anvil_messages::StoredMessage],
    ) -> Option<anvil_categorizer::SpeakerOutput> {
        let bm = self.runtime.building_models_registry()?;
        let slot = anvil_categorizer::project_manager_slot(project_id);
        let model = bm.resolve_model_for_slot(&slot);
        let agent = crate::chat_aside::HarnessChatAsideAgent::new(model, self.runtime.clone())
            .with_building_models(bm);
        agent
            .run_main_chat_investigation(Some(project_id), question, history_tail, None)
            .await
            .ok()
    }

    async fn investigate_general_question(
        &self,
        question: &str,
        history_tail: &[anvil_messages::StoredMessage],
    ) -> Option<anvil_categorizer::SpeakerOutput> {
        let bm = self.runtime.building_models_registry()?;
        let model = bm.resolve_model_for_slot(anvil_categorizer::SLOT_LANE_Q);
        let agent = crate::chat_aside::HarnessChatAsideAgent::new(model, self.runtime.clone())
            .with_building_models(bm);
        agent
            .run_main_chat_investigation(None, question, history_tail, None)
            .await
            .ok()
    }
}

/// Real tool-calling System Ops & Cluster agent built directly on bare [`harness::Harness`].
pub struct HarnessSystemOpsAgent<M: Model + Clone + 'static> {
    models: SlotModelResolver<M>,
    runtime: AnvilRuntime,
}

impl<M: Model + Clone + 'static> HarnessSystemOpsAgent<M> {
    pub fn new(model: M, runtime: AnvilRuntime) -> Self {
        Self {
            models: SlotModelResolver::new(model),
            runtime,
        }
    }

    pub fn with_building_models(mut self, registry: BuildingModelRegistry) -> Self {
        self.models.set_registry(registry);
        self
    }

    fn build_tools(&self, default_project_id: Option<String>) -> Vec<Arc<dyn Tool>> {
        let rt = self.runtime.clone();
        let t_inspect_nodes = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    SystemOpsTool::InspectClusterNodes.name(),
                    SystemOpsTool::InspectClusterNodes.description(),
                    json!({
                        "type": "object",
                        "properties": {},
                        "additionalProperties": false
                    }),
                ),
                move |_args, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let cluster = rt.cluster_status().await;
                        let worker_hosts = rt.workers().list_worker_hosts().await;
                        let projects = rt.list_project_overviews().await.unwrap_or_default();
                        let configured_peers = rt.leadership().configured_peer_addrs();
                        let payload = json!({
                            "self_node": {
                                "node_id": cluster.self_node.node_id,
                                "label": cluster.self_node.label,
                                "role": cluster.role,
                                "term": cluster.term,
                                "advertise_addr": cluster.self_advertise_addr,
                                "platform": cluster.self_platform,
                                "harnesses": cluster.self_harnesses,
                            },
                            "mesh": cluster.mesh,
                            "configured_peer_addrs": configured_peers,
                            "peers": cluster.peers,
                            "registered_worker_hosts": worker_hosts.into_iter().map(|w| json!({
                                "worker_id": w.worker_id,
                                "label": w.label,
                                "is_local": w.is_local,
                                "online": w.online,
                                "os": w.os,
                                "environment": w.environment,
                                "arch": w.arch,
                                "capabilities": w.capabilities,
                                "harnesses": w.harnesses.into_iter().map(|h| h.as_str()).collect::<Vec<_>>(),
                            })).collect::<Vec<_>>(),
                            "project_host_bindings": projects.into_iter().map(|p| json!({
                                "project_id": p.project_id,
                                "name": p.name,
                                "workspace_host": p.workspace_host,
                                "workspace_path": p.workspace_path,
                                "host_status": p.host_status,
                                "preferred_harness": p.preferred_harness,
                                "replicas": p.replicas,
                            })).collect::<Vec<_>>(),
                        });
                        Ok(ToolOutput::text(
                            serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        let t_discover_mesh = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    SystemOpsTool::DiscoverMeshPeers.name(),
                    SystemOpsTool::DiscoverMeshPeers.description(),
                    json!({
                        "type": "object",
                        "properties": {},
                        "additionalProperties": false
                    }),
                ),
                move |_args, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let self_mesh = rt.mesh().inspect_self().await;
                        let probes = rt.discover_and_probe_mesh().await;
                        let payload = json!({
                            "local_mesh": self_mesh,
                            "discovered_peers": probes,
                        });
                        Ok(ToolOutput::text(
                            serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        let t_diagnose = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    SystemOpsTool::DiagnoseNodeConnection.name(),
                    SystemOpsTool::DiagnoseNodeConnection.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "target": {
                                "type": "string",
                                "description": "Peer URL (e.g. 'http://100.78.10.5:4180'), IP/host, or known peer label/node_id (e.g. 'archlinux', 'mac-studio')."
                            }
                        },
                        "required": ["target"],
                        "additionalProperties": false
                    }),
                ),
                move |args, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let target = args
                            .get("target")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .unwrap_or("");
                        if target.is_empty() {
                            return Ok(ToolOutput::error("missing required argument 'target'"));
                        }
                        let report = rt.probe_peer(target).await;
                        Ok(ToolOutput::text(
                            serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        let t_connect_peer = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    SystemOpsTool::ConnectPeerNode.name(),
                    SystemOpsTool::ConnectPeerNode.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "addr": {
                                "type": "string",
                                "description": "Peer daemon URL or host:port to connect (e.g. 'http://100.78.10.5:4180' or '100.78.10.5')."
                            },
                            "remove": {
                                "type": "boolean",
                                "description": "Optional: set true to remove/disconnect this peer address or node label instead of connecting."
                            }
                        },
                        "required": ["addr"],
                        "additionalProperties": false
                    }),
                ),
                move |args, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let addr = args
                            .get("addr")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .unwrap_or("");
                        if addr.is_empty() {
                            return Ok(ToolOutput::error("missing required argument 'addr'"));
                        }
                        let remove = args.get("remove").and_then(Value::as_bool).unwrap_or(false);
                        if remove {
                            match rt.remove_peer(addr).await {
                                Ok(msg) => Ok(ToolOutput::text(
                                    json!({ "ok": true, "removed": msg }).to_string(),
                                )),
                                Err(err) => Ok(ToolOutput::error(err)),
                            }
                        } else {
                            let res = rt.connect_peer(addr).await;
                            Ok(ToolOutput::text(
                                serde_json::to_string_pretty(&res).unwrap_or_else(|_| "{}".into()),
                            ))
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        let t_inspect_cfg = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    SystemOpsTool::InspectRuntimeConfig.name(),
                    SystemOpsTool::InspectRuntimeConfig.description(),
                    json!({
                        "type": "object",
                        "properties": {},
                        "additionalProperties": false
                    }),
                ),
                move |_args, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let health = rt.health().await;
                        let burst = rt.burst_config();
                        let harnesses = rt.workers().list_capabilities(&WorkerId::local()).await;
                        let devices = rt.store().list_devices().unwrap_or_default();
                        let hooks = rt.store().list_notification_hooks().unwrap_or_default();
                        let ops_policy = rt.ops_policy_summary();
                        let telemetry_watch = rt.telemetry_watch_config();
                        let payload = json!({
                            "node": health.node,
                            "role": health.role,
                            "platform": health.platform,
                            "data_dir": rt.data_dir().map(|p| p.display().to_string()),
                            "default_peer_port": rt.default_peer_port(),
                            "cluster_token_configured": rt.has_cluster_token(),
                            "ops_code_policy": ops_policy,
                            "telemetry_watch": telemetry_watch,
                            "burst_config": {
                                "quiet_window_ms": burst.quiet_window.as_millis() as u64,
                                "max_window_ms": burst.max_window.as_millis() as u64,
                                "max_messages": burst.max_messages,
                            },
                            "checkpoint_interval_secs": rt.checkpoint_interval_secs(),
                            "llm": {
                                "configured": health.llm_configured,
                                "provider": health.llm_provider,
                                "model": health.llm_model,
                                "error": health.llm_error,
                            },
                            "mesh": {
                                "provider": health.mesh_provider,
                                "online": health.mesh_online,
                                "ip": health.mesh_ip,
                            },
                            "harnesses": harnesses,
                            "paired_devices_count": devices.len(),
                            "notification_hooks_count": hooks.len(),
                        });
                        Ok(ToolOutput::text(
                            serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        let t_update_cfg = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    SystemOpsTool::UpdateRuntimeConfig.name(),
                    SystemOpsTool::UpdateRuntimeConfig.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "quiet_window_ms": { "type": ["integer", "null"], "description": "Burst quiet window in ms (e.g. 1800)." },
                            "max_window_ms": { "type": ["integer", "null"], "description": "Burst max window in ms (e.g. 6000)." },
                            "max_messages": { "type": ["integer", "null"], "description": "Max messages per burst (e.g. 4)." },
                            "checkpoint_interval_secs": { "type": ["integer", "null"], "description": "Periodic builder checkpoint interval in seconds (0 disables)." },
                            "codex_persist_external_sessions": { "type": ["boolean", "null"], "description": "Whether Codex persists Anvil-managed sessions into external Codex history." },
                            "telemetry_watch_enabled": { "type": ["boolean", "null"], "description": "Enable/disable the zero-LLM deterministic resource & quota threshold watcher that wakes System Ops in advisory mode." },
                            "resource_poll_secs": { "type": ["integer", "null"], "description": "Seconds between deterministic node CPU/RAM/disk checks (15..=3600)." },
                            "quota_poll_secs": { "type": ["integer", "null"], "description": "Seconds between deterministic AI subscription quota checks (60..=7200)." },
                            "quota_remaining_warn_percent": { "type": ["number", "null"], "description": "Warn when any subscription window drops strictly below this % remaining (0 disables; e.g. 15.0)." },
                            "disk_free_warn_percent": { "type": ["number", "null"], "description": "Warn when any online node's free disk % drops strictly below this % (0 disables; e.g. 8.0)." },
                            "disk_cleanup_on_low_disk": { "type": ["boolean", "null"], "description": "When true, sustained disk_low alerts authorize System Ops to safely clean regenerable caches & untouched build target/ dirs on the low-disk node (default false = advisory only)." },
                            "mem_used_warn_percent": { "type": ["number", "null"], "description": "Warn when any online node's RAM usage % exceeds this % (0 disables; e.g. 88.0)." },
                            "cpu_used_warn_percent": { "type": ["number", "null"], "description": "Warn when any online node's CPU usage % stays above this % across consecutive samples (0 disables; e.g. 90.0)." },
                            "consecutive_samples_required": { "type": ["integer", "null"], "description": "Consecutive breached samples required before alerting (1..=10, default 2)." },
                            "hysteresis_buffer_percent": { "type": ["number", "null"], "description": "Recovery buffer in percentage points required to re-arm an alert (0..=40, default 5.0)." },
                            "cooldown_secs": { "type": ["integer", "null"], "description": "Minimum seconds between repeat alerts for the same resource/quota key (60..=86400, default 1800)." },
                            "rationale": { "type": ["string", "null"], "description": "Concise operational reason recorded in the durable setting-change audit ledger." },
                            "operator_approved": { "type": ["boolean", "null"], "description": "Set true ONLY when the operator explicitly approved a Tier-2 high-impact toggle (e.g. enabling autonomous low-disk cleanup, disabling telemetry watch, or disabling periodic checkpoints)." }
                        },
                        "additionalProperties": false
                    }),
                ),
                move |args, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let autonomy = crate::autonomy::AutonomyEngine::new(rt.store().clone());
                        let now = chrono::Utc::now();
                        let operator_approved = args
                            .get("operator_approved")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let rationale = args
                            .get("rationale")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("System Ops runtime config adjustment")
                            .to_string();
                        let change_ev = anvil_protocol::ChangeEvidence {
                            rationale: rationale.clone(),
                            telemetry_evidence: None,
                            proof_id: None,
                            approval_grant_id: None,
                        };
                        let actor = anvil_protocol::SettingActor::agent("system_ops", "system_ops");

                        let mut updates: Vec<String> = Vec::new();
                        let cur_burst = rt.burst_config();
                        let q_ms = args
                            .get("quiet_window_ms")
                            .and_then(Value::as_u64)
                            .unwrap_or(cur_burst.quiet_window.as_millis() as u64);
                        let m_ms = args
                            .get("max_window_ms")
                            .and_then(Value::as_u64)
                            .unwrap_or(cur_burst.max_window.as_millis() as u64);
                        let max_msgs = args
                            .get("max_messages")
                            .and_then(Value::as_u64)
                            .map(|v| v as usize)
                            .unwrap_or(cur_burst.max_messages);
                        let chk_secs = args.get("checkpoint_interval_secs").and_then(Value::as_u64);

                        if chk_secs == Some(0) && !operator_approved {
                            return Ok(ToolOutput::error(
                                "AUTONOMY GATE BLOCKED (Tier-2): setting `checkpoint_interval_secs=0` disables periodic builder recovery checkpoints and requires explicit operator approval (`operator_approved=true`).",
                            ));
                        }

                        if args.get("quiet_window_ms").and_then(Value::as_u64).is_some()
                            || args.get("max_window_ms").and_then(Value::as_u64).is_some()
                            || args.get("max_messages").and_then(Value::as_u64).is_some()
                            || chk_secs.is_some()
                        {
                            let before_burst_json = json!({
                                "quiet_window_ms": cur_burst.quiet_window.as_millis() as u64,
                                "max_window_ms": cur_burst.max_window.as_millis() as u64,
                                "max_messages": cur_burst.max_messages,
                            });
                            let next_cfg = BurstConfig {
                                quiet_window: Duration::from_millis(q_ms),
                                max_window: Duration::from_millis(m_ms),
                                max_messages: max_msgs,
                            };
                            match rt.update_burst_config(next_cfg, chk_secs).await {
                                Ok((saved, saved_chk)) => {
                                    let summary = format!(
                                        "burst(quiet={}ms, max={}ms, cap={}), checkpoint={}s",
                                        saved.quiet_window.as_millis(),
                                        saved.max_window.as_millis(),
                                        saved.max_messages,
                                        saved_chk
                                    );
                                    autonomy.record_change(
                                        anvil_protocol::SettingAddress::cluster("runtime.burst"),
                                        actor.clone(),
                                        if operator_approved {
                                            anvil_protocol::AutonomyTier::Tier2ApprovalRequired
                                        } else {
                                            anvil_protocol::AutonomyTier::Tier1Bounded
                                        },
                                        before_burst_json,
                                        json!({
                                            "quiet_window_ms": saved.quiet_window.as_millis() as u64,
                                            "max_window_ms": saved.max_window.as_millis() as u64,
                                            "max_messages": saved.max_messages,
                                            "checkpoint_interval_secs": saved_chk,
                                        }),
                                        summary.clone(),
                                        &change_ev,
                                        now,
                                    );
                                    updates.push(summary);
                                }
                                Err(err) => return Ok(ToolOutput::error(err.to_string())),
                            }
                        }

                        if let Some(persist) = args
                            .get("codex_persist_external_sessions")
                            .and_then(Value::as_bool)
                        {
                            let before_persist = rt
                                .store()
                                .get_meta("harness:codex:persist_external_sessions")
                                .ok()
                                .flatten();
                            match rt
                                .workers()
                                .set_persist_external_sessions(
                                    &WorkerId::local(),
                                    HarnessKind::Codex,
                                    persist,
                                )
                                .await
                            {
                                Ok(true) => {
                                    let _ = rt.store().set_meta(
                                        "harness:codex:persist_external_sessions",
                                        if persist { "true" } else { "false" },
                                    );
                                    let summary =
                                        format!("codex_persist_external_sessions={persist}");
                                    autonomy.record_change(
                                        anvil_protocol::SettingAddress::cluster(
                                            "runtime.codex_persist_sessions",
                                        ),
                                        actor.clone(),
                                        anvil_protocol::AutonomyTier::Tier1Bounded,
                                        json!({ "persist": before_persist }),
                                        json!({ "persist": persist }),
                                        summary.clone(),
                                        &change_ev,
                                        now,
                                    );
                                    updates.push(summary);
                                }
                                Ok(false) => {
                                    return Ok(ToolOutput::error(
                                        "codex adapter does not support toggling external session persistence",
                                    ));
                                }
                                Err(err) => return Ok(ToolOutput::error(err.to_string())),
                            }
                        }

                        let prev_watch = rt.telemetry_watch_config();
                        let mut watch_cfg = prev_watch.clone();
                        let mut watch_changed = false;
                        if let Some(v) = args.get("telemetry_watch_enabled").and_then(Value::as_bool) {
                            if !v && prev_watch.enabled && !operator_approved {
                                return Ok(ToolOutput::error(
                                    "AUTONOMY GATE BLOCKED (Tier-2): disabling the deterministic telemetry watcher (`telemetry_watch_enabled=false`) requires explicit operator approval (`operator_approved=true`).",
                                ));
                            }
                            watch_cfg.enabled = v;
                            watch_changed = true;
                        }
                        if let Some(v) = args.get("resource_poll_secs").and_then(Value::as_u64) {
                            watch_cfg.resource_poll_secs = v;
                            watch_changed = true;
                        }
                        if let Some(v) = args.get("quota_poll_secs").and_then(Value::as_u64) {
                            watch_cfg.quota_poll_secs = v;
                            watch_changed = true;
                        }
                        if let Some(v) = args
                            .get("quota_remaining_warn_percent")
                            .and_then(Value::as_f64)
                        {
                            watch_cfg.quota_remaining_warn_percent = v;
                            watch_changed = true;
                        }
                        if let Some(v) = args.get("disk_free_warn_percent").and_then(Value::as_f64) {
                            watch_cfg.disk_free_warn_percent = v;
                            watch_changed = true;
                        }
                        if let Some(v) = args
                            .get("disk_cleanup_on_low_disk")
                            .and_then(Value::as_bool)
                        {
                            if v && !prev_watch.disk_cleanup_on_low_disk && !operator_approved {
                                return Ok(ToolOutput::error(
                                    "AUTONOMY GATE BLOCKED (Tier-2): enabling autonomous host disk cleanup (`disk_cleanup_on_low_disk=true`) authorizes automated file/cache deletion and requires explicit operator approval (`operator_approved=true`).",
                                ));
                            }
                            watch_cfg.disk_cleanup_on_low_disk = v;
                            watch_changed = true;
                        }
                        if let Some(v) = args.get("mem_used_warn_percent").and_then(Value::as_f64) {
                            watch_cfg.mem_used_warn_percent = v;
                            watch_changed = true;
                        }
                        if let Some(v) = args.get("cpu_used_warn_percent").and_then(Value::as_f64) {
                            watch_cfg.cpu_used_warn_percent = v;
                            watch_changed = true;
                        }
                        if let Some(v) = args
                            .get("consecutive_samples_required")
                            .and_then(Value::as_u64)
                        {
                            watch_cfg.consecutive_samples_required = v.min(u8::MAX as u64) as u8;
                            watch_changed = true;
                        }
                        if let Some(v) = args
                            .get("hysteresis_buffer_percent")
                            .and_then(Value::as_f64)
                        {
                            watch_cfg.hysteresis_buffer_percent = v;
                            watch_changed = true;
                        }
                        if let Some(v) = args.get("cooldown_secs").and_then(Value::as_u64) {
                            watch_cfg.cooldown_secs = v;
                            watch_changed = true;
                        }
                        let mut saved_watch = None;
                        if watch_changed {
                            let saved = rt.update_telemetry_watch_config(watch_cfg);
                            let summary = format!(
                                "telemetry_watch(enabled={}, quota<{:.1}%, disk_free<{:.1}%, disk_auto_cleanup={}, mem>{:.1}%, cpu>{:.1}%, streak={}, hysteresis={:.1}%, cooldown={}s)",
                                saved.enabled,
                                saved.quota_remaining_warn_percent,
                                saved.disk_free_warn_percent,
                                saved.disk_cleanup_on_low_disk,
                                saved.mem_used_warn_percent,
                                saved.cpu_used_warn_percent,
                                saved.consecutive_samples_required,
                                saved.hysteresis_buffer_percent,
                                saved.cooldown_secs
                            );
                            autonomy.record_change(
                                anvil_protocol::SettingAddress::cluster("runtime.telemetry_watch"),
                                actor,
                                if operator_approved {
                                    anvil_protocol::AutonomyTier::Tier2ApprovalRequired
                                } else {
                                    anvil_protocol::AutonomyTier::Tier1Bounded
                                },
                                serde_json::to_value(&prev_watch).unwrap_or(Value::Null),
                                serde_json::to_value(&saved).unwrap_or(Value::Null),
                                summary.clone(),
                                &change_ev,
                                now,
                            );
                            updates.push(summary);
                            saved_watch = Some(saved);
                        }

                        if updates.is_empty() {
                            return Ok(ToolOutput::text(
                                json!({ "updated": false, "note": "No configuration fields were supplied." }).to_string(),
                            ));
                        }
                        let mut resp = json!({ "updated": true, "changes": updates });
                        if let Some(w) = saved_watch {
                            resp["telemetry_watch"] = json!(w);
                        }
                        Ok(ToolOutput::text(resp.to_string()))
                    }
                },
            )) as Arc<dyn Tool>
        };

        let t_caps = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    SystemOpsTool::ManageNodeCapabilities.name(),
                    SystemOpsTool::ManageNodeCapabilities.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "add": {
                                "type": "array",
                                "items": { "type": "string" },
                                "description": "Capability tags to add to this node (e.g. ['gpu', 'fastlane'])."
                            },
                            "remove": {
                                "type": "array",
                                "items": { "type": "string" },
                                "description": "Capability tags to remove from this node."
                            },
                            "evaluate_workload": {
                                "type": ["string", "null"],
                                "description": "Optional task description (e.g. 'build iOS SwiftUI app') to simulate automatic capability-based node placement across all connected nodes."
                            },
                            "explicit_target": {
                                "type": ["string", "null"],
                                "description": "Optional explicit target host label to test alongside evaluate_workload."
                            }
                        },
                        "additionalProperties": false
                    }),
                ),
                move |args, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let add: Vec<String> = args
                            .get("add")
                            .and_then(Value::as_array)
                            .map(|a| {
                                a.iter()
                                    .filter_map(Value::as_str)
                                    .map(ToString::to_string)
                                    .collect()
                            })
                            .unwrap_or_default();
                        let remove: Vec<String> = args
                            .get("remove")
                            .and_then(Value::as_array)
                            .map(|a| {
                                a.iter()
                                    .filter_map(Value::as_str)
                                    .map(ToString::to_string)
                                    .collect()
                            })
                            .unwrap_or_default();

                        let updated_platform = if !add.is_empty() || !remove.is_empty() {
                            match rt.update_node_capabilities(add, remove).await {
                                Ok(p) => Some(p),
                                Err(err) => return Ok(ToolOutput::error(err.to_string())),
                            }
                        } else {
                            None
                        };

                        let nodes = rt.cluster_node_summaries().await;
                        let eval_hint = args
                            .get("evaluate_workload")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        let explicit_arg = args
                            .get("explicit_target")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        if let Some(hint) = eval_hint {
                            let _ = rt
                                .evaluate_and_record_placement(None, None, None, explicit_arg, hint)
                                .await;
                        }
                        let placement = eval_hint.map(|hint| {
                                let explicit = explicit_arg;
                                match resolve_node_placement(&nodes, explicit, hint) {
                                    NodePlacementDecision::Explicit { node, warning } => json!({
                                        "mode": "explicit",
                                        "selected_node": node.label,
                                        "node_id": node.node_id,
                                        "warning": warning,
                                    }),
                                    NodePlacementDecision::AutoMatched {
                                        node,
                                        required_capabilities,
                                        reason,
                                    } => json!({
                                        "mode": "auto_matched",
                                        "selected_node": node.label,
                                        "node_id": node.node_id,
                                        "required_capabilities": required_capabilities,
                                        "reason": reason,
                                    }),
                                    NodePlacementDecision::AutoDefault { node } => json!({
                                        "mode": "auto_default",
                                        "selected_node": node.label,
                                        "node_id": node.node_id,
                                    }),
                                    NodePlacementDecision::UnsatisfiedRequirement {
                                        required_capabilities,
                                        reason,
                                        available_nodes,
                                    } => json!({
                                        "mode": "unsatisfied",
                                        "required_capabilities": required_capabilities,
                                        "reason": reason,
                                        "available_nodes": available_nodes,
                                    }),
                                }
                            });

                        let payload = json!({
                            "self_platform": updated_platform.unwrap_or_else(|| rt.leadership().self_platform()),
                            "cluster_nodes": nodes,
                            "placement_evaluation": placement,
                        });
                        Ok(ToolOutput::text(
                            serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        let t_onboard = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    SystemOpsTool::GenerateNodeJoinGuide.name(),
                    SystemOpsTool::GenerateNodeJoinGuide.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "target_label": {
                                "type": "string",
                                "description": "Human label for the machine to connect (e.g. 'archlinux', 'mac-studio', 'macbook')."
                            },
                            "target_os": {
                                "type": ["string", "null"],
                                "description": "Optional OS hint: 'archlinux', 'linux', or 'macos'."
                            }
                        },
                        "required": ["target_label"],
                        "additionalProperties": false
                    }),
                ),
                move |args, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let label = args
                            .get("target_label")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("remote-node");
                        let os_hint = args
                            .get("target_os")
                            .and_then(Value::as_str)
                            .map(|s| s.trim().to_ascii_lowercase())
                            .unwrap_or_else(|| {
                                if label.to_ascii_lowercase().contains("mac") {
                                    "macos".to_string()
                                } else if label.to_ascii_lowercase().contains("arch") {
                                    "archlinux".to_string()
                                } else {
                                    "linux".to_string()
                                }
                            });

                        let cluster = rt.cluster_status().await;
                        let port = rt.default_peer_port();
                        let leader_url = cluster
                            .leader_addr
                            .clone()
                            .or(cluster.self_advertise_addr.clone())
                            .or_else(|| {
                                cluster
                                    .mesh
                                    .ip
                                    .as_ref()
                                    .map(|ip| format!("http://{ip}:{port}"))
                            })
                            .unwrap_or_else(|| format!("http://<leader-mesh-ip>:{port}"));
                        let mesh_flag = match cluster.mesh.provider.as_str() {
                            "netbird" => "--mesh netbird --mesh-bind",
                            "tailscale" => "--mesh tailscale --mesh-bind",
                            _ => "--mesh auto --mesh-bind",
                        };
                        let token_flag = if rt.has_cluster_token() {
                            " --cluster-token \"$ANVIL_CLUSTER_TOKEN\""
                        } else {
                            ""
                        };
                        let run_cmd = format!(
                            "anvil-agentd run --node-label \"{label}\" {mesh_flag} --peer \"{leader_url}\"{token_flag}"
                        );
                        let systemd_cmd = if os_hint != "macos" {
                            Some(format!(
                                "anvil-agentd systemd-unit --node-label \"{label}\" {mesh_flag} --peer \"{leader_url}\""
                            ))
                        } else {
                            None
                        };
                        let notes = if os_hint == "macos" {
                            "On macOS, anvil-agentd automatically probes `macos`, `xcode`, `ios`, `ios-simulator`, `swift`, and `fastlane` so iOS builds automatically route to this Mac in Auto mode."
                        } else {
                            "Once started, the peer auto-joins the leader via `/v1/peer/vote`, advertises its OS/capabilities/harnesses in heartbeats, and becomes immediately visible & targetable in Chat."
                        };
                        let payload = json!({
                            "leader_url": leader_url,
                            "mesh_provider": cluster.mesh.provider.as_str(),
                            "cluster_token_required": rt.has_cluster_token(),
                            "run_command": run_cmd,
                            "systemd_unit_command": systemd_cmd,
                            "notes": notes,
                        });
                        Ok(ToolOutput::text(
                            serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        let t_run_ops_code = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    SystemOpsTool::RunOpsCode.name(),
                    SystemOpsTool::RunOpsCode.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "code": {
                                "type": "string",
                                "description": "Self-contained script source to execute (e.g. a Python script that inspects systemd/journalctl, ports, disk/RAM, processes, or files and prints crisp output)."
                            },
                            "language": {
                                "type": ["string", "null"],
                                "enum": ["python", "bash", "sh", "node", "ruby", "powershell", null],
                                "description": "Scripting runtime to execute the snippet with (defaults to 'python')."
                            },
                            "target_node": {
                                "type": ["string", "null"],
                                "description": "Optional cluster target: omit or 'local' for Leader, a peer label or node_id (e.g. 'archlinux', 'mac-studio'), comma-separated nodes, or 'all' to stream from every online cluster node in parallel."
                            },
                            "cwd": {
                                "type": ["string", "null"],
                                "description": "Optional working directory on the target node (defaults to $HOME)."
                            },
                            "args": {
                                "type": ["array", "null"],
                                "items": { "type": "string" },
                                "description": "Optional positional CLI arguments passed to the script."
                            },
                            "timeout_secs": {
                                "type": ["integer", "null"],
                                "description": "Optional timeout in seconds (clamped to node policy max; default 30s)."
                            }
                        },
                        "required": ["code"],
                        "additionalProperties": false
                    }),
                ),
                move |args, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let code = args
                            .get("code")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        if code.trim().is_empty() {
                            return Ok(ToolOutput::error("missing required non-empty argument 'code'"));
                        }
                        let language = match args
                            .get("language")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            Some(raw) => match OpsCodeLanguage::parse_loose(raw) {
                                Some(lang) => lang,
                                None => {
                                    return Ok(ToolOutput::error(format!(
                                        "unsupported language '{raw}'; expected python, bash, sh, node, ruby, or powershell"
                                    )));
                                }
                            },
                            None => OpsCodeLanguage::Python,
                        };
                        let target_node = args
                            .get("target_node")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string);
                        let cwd = args
                            .get("cwd")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string);
                        let script_args: Vec<String> = args
                            .get("args")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .map(ToString::to_string)
                                    .collect()
                            })
                            .unwrap_or_default();
                        let timeout_secs = args.get("timeout_secs").and_then(Value::as_u64);

                        let req = OpsCodeExecRequest {
                            exec_id: format!("ops-{}", uuid::Uuid::new_v4().simple()),
                            language,
                            code,
                            args: script_args,
                            cwd,
                            timeout_secs,
                            target_node,
                            principal: OpsCallerPrincipal::system_ops_agent(Some(
                                rt.identity().node_id.clone(),
                            )),
                        };
                        let batch = rt.execute_ops_code(req).await;
                        Ok(ToolOutput::text(
                            serde_json::to_string_pretty(&batch).unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        let t_install_browser = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    SystemOpsTool::InstallBrowserStack.name(),
                    SystemOpsTool::InstallBrowserStack.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "target_node": {
                                "type": ["string", "null"],
                                "description": "Optional cluster target: omit or 'local' for Leader, a peer label or node_id (e.g. 'archlinux'), comma-separated nodes, or 'all' online nodes."
                            },
                            "install_browser": {
                                "type": ["boolean", "null"],
                                "description": "Install Chromium browser if missing (default: true)."
                            },
                            "install_cua_driver": {
                                "type": ["boolean", "null"],
                                "description": "Install trycua/cua Rust `cua-driver` if missing (default: true)."
                            },
                            "include_virtual_display": {
                                "type": ["boolean", "null"],
                                "description": "Ensure Linux virtual X11 display (`Xvfb` + `at-spi2-core`) for headless peers (default: true)."
                            },
                            "timeout_secs": {
                                "type": ["integer", "null"],
                                "description": "Optional timeout in seconds (default: 300)."
                            }
                        },
                        "additionalProperties": false
                    }),
                ),
                move |args, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let req = BrowserStackInstallRequest {
                            target_node: args
                                .get("target_node")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(ToString::to_string),
                            install_browser: args
                                .get("install_browser")
                                .and_then(Value::as_bool)
                                .unwrap_or(true),
                            install_cua_driver: args
                                .get("install_cua_driver")
                                .and_then(Value::as_bool)
                                .unwrap_or(true),
                            include_virtual_display: args
                                .get("include_virtual_display")
                                .and_then(Value::as_bool)
                                .unwrap_or(true),
                            timeout_secs: args.get("timeout_secs").and_then(Value::as_u64),
                        };
                        let batch = rt.install_browser_stack(req).await;
                        Ok(ToolOutput::text(
                            serde_json::to_string_pretty(&batch).unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        let t_run_browser_cua = {
            let rt = rt.clone();
            let model = self.models.resolve_slot(SLOT_SYSTEM_OPS);
            let default_project_id = default_project_id.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    SystemOpsTool::RunBrowserCua.name(),
                    SystemOpsTool::RunBrowserCua.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "goal": {
                                "type": "string",
                                "description": "Clear, self-contained browser or desktop CUA objective to accomplish on the target machine."
                            },
                            "target_node": {
                                "type": ["string", "null"],
                                "description": "Optional cluster target: omit or 'local' for Leader, or a peer label/node_id (e.g. 'archlinux', 'mac-studio')."
                            },
                            "backend": {
                                "type": ["string", "null"],
                                "enum": ["auto", "browseros_neo", "cua_driver", "chromium_cdp", null],
                                "description": "Hybrid default 'auto' prefers signed-in BrowserOS neo when local/reachable and uses `cua-driver` MCP + managed Chromium/Xvfb on remote/headless peers."
                            },
                            "start_url": {
                                "type": ["string", "null"],
                                "description": "Optional starting URL to open before running the CUA loop."
                            },
                            "profile": {
                                "type": ["string", "null"],
                                "description": "Optional persistent browser profile slug on the target node (default: 'default')."
                            },
                            "max_turns": {
                                "type": ["integer", "null"],
                                "description": "Optional CUA turn limit (default: 12, clamped 2..=25)."
                            }
                        },
                        "required": ["goal"],
                        "additionalProperties": false
                    }),
                ),
                move |args, _ctx| {
                    let rt = rt.clone();
                    let model = model.clone();
                    let default_project_id = default_project_id.clone();
                    async move {
                        let goal = args
                            .get("goal")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .unwrap_or("")
                            .to_string();
                        if goal.is_empty() {
                            return Ok(ToolOutput::error("missing required non-empty argument 'goal'"));
                        }
                        let target_node = args
                            .get("target_node")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string);
                        let backend = match args
                            .get("backend")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            Some(raw) => match BrowserBackendKind::parse_loose(raw) {
                                Some(b) => b,
                                None => {
                                    return Ok(ToolOutput::error(format!(
                                        "unsupported backend '{raw}'; expected auto, browseros_neo, cua_driver, or chromium_cdp"
                                    )));
                                }
                            },
                            None => BrowserBackendKind::Auto,
                        };
                        let start_url = args
                            .get("start_url")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string);
                        let profile = sanitize_profile_slug(
                            args.get("profile").and_then(Value::as_str).unwrap_or("default"),
                        );
                        let max_turns = args
                            .get("max_turns")
                            .and_then(Value::as_u64)
                            .unwrap_or(12)
                            .clamp(2, 25) as usize;

                        match run_hybrid_browser_cua(
                            model,
                            rt,
                            target_node.as_deref(),
                            default_project_id.as_deref(),
                            backend,
                            &goal,
                            start_url.as_deref(),
                            &profile,
                            max_turns,
                        )
                        .await
                        {
                            Ok(val) => Ok(ToolOutput::text(
                                serde_json::to_string_pretty(&val).unwrap_or_else(|_| "{}".into()),
                            )),
                            Err(err) => Ok(ToolOutput::error(err)),
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        let t_browser_handoff = {
            let rt = rt.clone();
            let default_project_id = default_project_id.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    SystemOpsTool::BrowserHandoff.name(),
                    SystemOpsTool::BrowserHandoff.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "action": {
                                "type": "string",
                                "enum": ["open", "status", "list", "relay_oauth_callback", "complete", "close"],
                                "description": "Action to perform on a Live Browser Handoff session."
                            },
                            "session_id": {
                                "type": ["string", "null"],
                                "description": "Existing handoff session ID (for status, relay_oauth_callback, complete, close)."
                            },
                            "target_node": {
                                "type": ["string", "null"],
                                "description": "Target node for 'open' (omit or 'local' for Leader, or peer label like 'archlinux')."
                            },
                            "project_id": {
                                "type": ["string", "null"],
                                "description": "Optional project slug that triggered this handoff (auto-filled when delegated from a Project Manager)."
                            },
                            "backend": {
                                "type": ["string", "null"],
                                "enum": ["auto", "browseros_neo", "cua_driver", "chromium_cdp", null],
                                "description": "Optional backend hint for 'open' (default: 'auto')."
                            },
                            "title": {
                                "type": ["string", "null"],
                                "description": "Concise human-readable title shown in Studio/Mobile handoff card (e.g. 'Sign in to OpenAI Codex on archlinux')."
                            },
                            "reason": {
                                "type": ["string", "null"],
                                "description": "Why user takeover is needed (e.g. 'Complete OAuth login / MFA in browser')."
                            },
                            "target_url": {
                                "type": ["string", "null"],
                                "description": "Optional URL to open inside the target node's managed browser for live interactive takeover."
                            },
                            "oauth_url": {
                                "type": ["string", "null"],
                                "description": "Optional clickable OAuth authorization URL the user can also open in BrowserOS neo / their own browser."
                            },
                            "callback_port": {
                                "type": ["integer", "null"],
                                "description": "Optional loopback OAuth listener port on the target node (e.g. 1455) so Studio/Mobile can relay the localhost redirect URL."
                            },
                            "callback_url": {
                                "type": ["string", "null"],
                                "description": "Loopback redirect URL (`http://localhost:<port>/...`) to deliver for action='relay_oauth_callback'."
                            },
                            "profile": {
                                "type": ["string", "null"],
                                "description": "Managed browser profile slug (default: 'default')."
                            },
                            "note": {
                                "type": ["string", "null"],
                                "description": "Optional completion note for action='complete'."
                            }
                        },
                        "required": ["action"],
                        "additionalProperties": false
                    }),
                ),
                move |args, _ctx| {
                    let rt = rt.clone();
                    let default_project_id = default_project_id.clone();
                    async move {
                        let action = args
                            .get("action")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .unwrap_or("")
                            .to_ascii_lowercase();
                        match action.as_str() {
                            "open" => {
                                let target_node = args
                                    .get("target_node")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty());
                                let project_id = args
                                    .get("project_id")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .or(default_project_id.as_deref());
                                let backend = args
                                    .get("backend")
                                    .and_then(Value::as_str)
                                    .and_then(BrowserBackendKind::parse_loose)
                                    .unwrap_or(BrowserBackendKind::Auto);
                                let title = args
                                    .get("title")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or("Live Browser Handoff");
                                let reason = args
                                    .get("reason")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or("Human browser action or sign-in required");
                                let target_url = args
                                    .get("target_url")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty());
                                let oauth_url = args
                                    .get("oauth_url")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty());
                                let callback_port = args
                                    .get("callback_port")
                                    .and_then(Value::as_u64)
                                    .and_then(|p| u16::try_from(p).ok());
                                let profile = sanitize_profile_slug(
                                    args.get("profile").and_then(Value::as_str).unwrap_or("default"),
                                );
                                match rt
                                    .open_browser_handoff(
                                        target_node,
                                        project_id,
                                        backend,
                                        title,
                                        reason,
                                        target_url,
                                        oauth_url,
                                        callback_port,
                                        &profile,
                                    )
                                    .await
                                {
                                    Ok(session) => Ok(ToolOutput::text(
                                        serde_json::to_string_pretty(&session)
                                            .unwrap_or_else(|_| "{}".into()),
                                    )),
                                    Err(err) => Ok(ToolOutput::error(err)),
                                }
                            }
                            "list" => {
                                let sessions = rt.list_browser_handoffs().await;
                                Ok(ToolOutput::text(
                                    serde_json::to_string_pretty(&json!({ "sessions": sessions }))
                                        .unwrap_or_else(|_| "{}".into()),
                                ))
                            }
                            "status" => {
                                let sid = args
                                    .get("session_id")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .unwrap_or("");
                                if sid.is_empty() {
                                    let sessions = rt.list_browser_handoffs().await;
                                    return Ok(ToolOutput::text(
                                        serde_json::to_string_pretty(&json!({ "sessions": sessions }))
                                            .unwrap_or_else(|_| "{}".into()),
                                    ));
                                }
                                match rt.browser().get_handoff(sid).await {
                                    Some(session) => Ok(ToolOutput::text(
                                        serde_json::to_string_pretty(&session)
                                            .unwrap_or_else(|_| "{}".into()),
                                    )),
                                    None => Ok(ToolOutput::error(format!(
                                        "unknown browser handoff session '{sid}'"
                                    ))),
                                }
                            }
                            "relay_oauth_callback" => {
                                let sid = args
                                    .get("session_id")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .unwrap_or("");
                                let cb = args
                                    .get("callback_url")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .unwrap_or("");
                                if cb.is_empty() {
                                    return Ok(ToolOutput::error(
                                        "missing required argument 'callback_url'",
                                    ));
                                }
                                let res = if !sid.is_empty() {
                                    rt.relay_browser_oauth_callback(sid, cb)
                                        .await
                                        .map_err(|e| e.to_string())
                                } else {
                                    let target_node = args
                                        .get("target_node")
                                        .and_then(Value::as_str)
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty());
                                    let expected_port = args
                                        .get("callback_port")
                                        .and_then(Value::as_u64)
                                        .and_then(|p| u16::try_from(p).ok());
                                    rt.relay_direct_oauth_callback(target_node, cb, expected_port)
                                        .await
                                };
                                match res {
                                    Ok(msg) => Ok(ToolOutput::text(
                                        json!({ "ok": true, "detail": msg }).to_string(),
                                    )),
                                    Err(err) => Ok(ToolOutput::error(err)),
                                }
                            }
                            "complete" => {
                                let sid = args
                                    .get("session_id")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .unwrap_or("");
                                if sid.is_empty() {
                                    return Ok(ToolOutput::error(
                                        "missing required argument 'session_id'",
                                    ));
                                }
                                let note = args
                                    .get("note")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(ToString::to_string);
                                match rt.complete_browser_handoff(sid, note).await {
                                    Ok(session) => Ok(ToolOutput::text(
                                        serde_json::to_string_pretty(&session)
                                            .unwrap_or_else(|_| "{}".into()),
                                    )),
                                    Err(err) => Ok(ToolOutput::error(err.to_string())),
                                }
                            }
                            "close" => {
                                let sid = args
                                    .get("session_id")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .unwrap_or("");
                                if sid.is_empty() {
                                    return Ok(ToolOutput::error(
                                        "missing required argument 'session_id'",
                                    ));
                                }
                                match rt.close_browser_handoff(sid).await {
                                    Ok(session) => Ok(ToolOutput::text(
                                        serde_json::to_string_pretty(&session)
                                            .unwrap_or_else(|_| "{}".into()),
                                    )),
                                    Err(err) => Ok(ToolOutput::error(err.to_string())),
                                }
                            }
                            other => Ok(ToolOutput::error(format!(
                                "unsupported browser_handoff action '{other}'; expected open, status, list, relay_oauth_callback, complete, or close"
                            ))),
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        let t_sync_path = {
            let rt = self.runtime.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    SystemOpsTool::SyncPathBetweenNodes.name(),
                    SystemOpsTool::SyncPathBetweenNodes.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "source_node": {
                                "type": "string",
                                "description": "Source cluster node label or ID (e.g. 'local', 'ubuntu-wsl', 'archlinux')."
                            },
                            "source_path": {
                                "type": "string",
                                "description": "Absolute path to a git repository, directory, or single file on source_node."
                            },
                            "target_node": {
                                "type": "string",
                                "description": "Destination cluster node label or ID (e.g. 'archlinux', 'ubuntu-wsl', 'mac-studio')."
                            },
                            "target_path": {
                                "type": "string",
                                "description": "Destination path on target_node where the repo, directory, or file should be placed."
                            },
                            "exclude_build_artifacts": {
                                "type": ["boolean", "null"],
                                "description": "When copying non-git directories, skip heavy build/cache dirs like target/ and node_modules/ (default true)."
                            }
                        },
                        "required": ["source_node", "source_path", "target_node", "target_path"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx: RunContext| {
                    let rt = rt.clone();
                    async move {
                        let source_node = args
                            .get("source_node")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .unwrap_or("");
                        let source_path = args
                            .get("source_path")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .unwrap_or("");
                        let target_node = args
                            .get("target_node")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .unwrap_or("");
                        let target_path = args
                            .get("target_path")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .unwrap_or("");
                        if source_node.is_empty()
                            || source_path.is_empty()
                            || target_node.is_empty()
                            || target_path.is_empty()
                        {
                            return Ok(ToolOutput::error(
                                "source_node, source_path, target_node, and target_path are all required non-empty strings",
                            ));
                        }
                        let exclude_build_artifacts = args
                            .get("exclude_build_artifacts")
                            .and_then(Value::as_bool)
                            .unwrap_or(true);
                        match rt
                            .workers()
                            .sync_path_between_nodes(
                                &WorkerId::new(source_node),
                                source_path,
                                &WorkerId::new(target_node),
                                target_path,
                                exclude_build_artifacts,
                            )
                            .await
                        {
                            Ok(report) => Ok(ToolOutput::text(
                                serde_json::to_string_pretty(&report)
                                    .unwrap_or_else(|_| "{}".into()),
                            )),
                            Err(err) => Ok(ToolOutput::error(format!(
                                "sync_path_between_nodes failed: {err}"
                            ))),
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        let t_manage_contexts = {
            let rt = self.runtime.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    SystemOpsTool::ManageComposableContexts.name(),
                    SystemOpsTool::ManageComposableContexts.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "action": {
                                "type": "string",
                                "enum": ["list", "upsert", "toggle", "delete", "preview", "configure_project", "list_skills"],
                                "description": "Operation to perform on application-level Composable Contexts or per-project context/skill config."
                            },
                            "id": { "type": ["string", "null"], "description": "Context slug ID (e.g. 'direct-to-master', 'pause-when-unsure')" },
                            "name": { "type": ["string", "null"], "description": "Human display name (for upsert)" },
                            "description": { "type": ["string", "null"], "description": "Short 1-2 line summary (for upsert)" },
                            "kind": { "type": ["string", "null"], "enum": ["law", "guardrail", "guidance", null], "description": "Semantic balancing role ('guardrail' qualifies 'law'; 'law' refines built-in defaults)" },
                            "responsibility": { "type": ["string", "null"], "enum": ["general", "delivery_and_git", "safety_and_uncertainty", "architecture_and_code", "verification_and_review", "ops_and_cluster", null], "description": "Domain responsibility used by targets=['auto'] to route to the harness in charge" },
                            "scope": { "type": ["string", "null"], "enum": ["global", "projects", "attached_only", null], "description": "Attachment scope (default 'global')" },
                            "targets": { "type": ["array", "null"], "items": { "type": "string" }, "description": "Target harness roles ('auto', 'project_manager', 'builders', 'codex', 'claude', 'pi', 'agy', 'specialists', 'system_ops')" },
                            "priority": { "type": ["integer", "null"], "description": "Precedence integer 0..100 (higher renders earlier and wins tie-breaks)" },
                            "directive": { "type": ["string", "null"], "description": "Composable system prompt markdown body (for upsert)" },
                            "skills": { "type": ["array", "null"], "items": { "type": "string" }, "description": "Explicit Anvil-controlled skills bundled with this context (or project default_skills in configure_project)" },
                            "bound_projects": { "type": ["array", "null"], "items": { "type": "string" }, "description": "Project IDs when scope='projects'" },
                            "excluded_projects": { "type": ["array", "null"], "items": { "type": "string" }, "description": "Project IDs excluded when scope='global'" },
                            "enabled": { "type": ["boolean", "null"], "description": "Enable/disable flag (for upsert or toggle)" },
                            "project_id": { "type": ["string", "null"], "description": "Project ID (for preview, configure_project, or list_skills)" },
                            "target_role": { "type": ["string", "null"], "description": "Target role for preview ('project_manager', 'builders', 'specialists', 'system_ops')" },
                            "harness": { "type": ["string", "null"], "description": "Optional specific builder harness for preview ('codex', 'claude', 'pi', 'agy')" },
                            "default_context_policy": { "type": ["string", "null"], "enum": ["strict", "project_only", "host_default", null], "description": "Per-project builder isolation policy (for configure_project)" },
                            "attached_contexts": { "type": ["array", "null"], "items": { "type": "string" }, "description": "Per-project attached context IDs (for configure_project)" },
                            "disabled_contexts": { "type": ["array", "null"], "items": { "type": "string" }, "description": "Per-project disabled global context IDs (for configure_project)" },
                            "preview_url": { "type": ["string", "null"], "description": "Optional per-project preview/dev URL (for configure_project)" },
                            "launch_hint": { "type": ["string", "null"], "description": "Optional per-project launch command hint (for configure_project)" },
                            "operator_approved": { "type": ["boolean", "null"], "description": "Set true ONLY when the operator explicitly requested editing/disabling/deleting an Operator-authored Law/Guardrail or weakening a project's Strict context policy." }
                        },
                        "required": ["action"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx: RunContext| {
                    let rt = rt.clone();
                    async move {
                        let autonomy = crate::autonomy::AutonomyEngine::new(rt.store().clone());
                        let now = chrono::Utc::now();
                        let operator_approved = args
                            .get("operator_approved")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let actor = anvil_protocol::SettingActor::agent("system_ops", "system_ops");
                        let action = args
                            .get("action")
                            .and_then(Value::as_str)
                            .unwrap_or("list")
                            .trim()
                            .to_ascii_lowercase();
                        let read_str_list = |key: &str| -> Option<Vec<String>> {
                            args.get(key).and_then(Value::as_array).map(|arr| {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .map(|s| s.trim().to_string())
                                    .filter(|s| !s.is_empty())
                                    .collect()
                            })
                        };
                        match action.as_str() {
                            "list" => {
                                let contexts = rt
                                    .registry()
                                    .list_composable_contexts()
                                    .await
                                    .unwrap_or_default();
                                Ok(ToolOutput::text(
                                    serde_json::to_string_pretty(&json!({
                                        "contexts": contexts,
                                        "builtin_process_contexts": builtin_process_contexts(),
                                        "starter_templates": starter_context_templates(),
                                    }))
                                    .unwrap_or_else(|_| "{}".into()),
                                ))
                            }
                            "upsert" => {
                                let id = args.get("id").and_then(Value::as_str).unwrap_or("").trim();
                                let existing = if !id.is_empty() {
                                    rt.registry()
                                        .get_composable_context(id)
                                        .await
                                        .ok()
                                        .flatten()
                                } else {
                                    None
                                };
                                let kind = args
                                    .get("kind")
                                    .and_then(Value::as_str)
                                    .and_then(ContextKind::parse_loose)
                                    .or_else(|| existing.as_ref().map(|c| c.kind))
                                    .unwrap_or(ContextKind::Law);
                                let name = args
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                                    .or_else(|| existing.as_ref().map(|c| c.name.clone()))
                                    .unwrap_or_default();
                                let directive = args
                                    .get("directive")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                                    .or_else(|| existing.as_ref().map(|c| c.directive.clone()))
                                    .unwrap_or_default();
                                if let Some(ref ex) = existing
                                    && ex.is_protected_from_agent()
                                    && !operator_approved
                                {
                                    return Ok(ToolOutput::error(format!(
                                        "ORIGIN PROTECTION BLOCKED (Tier-2): Composable Context `{}` is `{}`-authored and cannot be overwritten autonomously by System Ops without explicit operator approval (`operator_approved=true`).",
                                        ex.id,
                                        ex.effective_origin().as_str()
                                    )));
                                }
                                let before_json = existing
                                    .as_ref()
                                    .and_then(|e| serde_json::to_value(e).ok())
                                    .unwrap_or(Value::Null);
                                let is_new = existing.is_none();
                                let mut ctx = existing.unwrap_or_else(|| {
                                    ComposableContext::new(id, &name, kind, &directive)
                                        .with_origin(anvil_tools::ContextOrigin::Agent)
                                });
                                if is_new {
                                    ctx.origin = anvil_tools::ContextOrigin::Agent;
                                }
                                if !id.is_empty() {
                                    ctx.id = id.to_string();
                                }
                                if !name.is_empty() {
                                    ctx.name = name;
                                }
                                if !directive.is_empty() {
                                    ctx.directive = directive;
                                }
                                ctx.kind = kind;
                                if let Some(desc) = args.get("description").and_then(Value::as_str) {
                                    ctx.description = desc.trim().to_string();
                                }
                                if let Some(resp) = args
                                    .get("responsibility")
                                    .and_then(Value::as_str)
                                    .and_then(ContextResponsibility::parse_loose)
                                {
                                    ctx.responsibility = resp;
                                }
                                if let Some(sc) = args
                                    .get("scope")
                                    .and_then(Value::as_str)
                                    .and_then(ContextScope::parse_loose)
                                {
                                    ctx.scope = sc;
                                }
                                if let Some(t_list) = read_str_list("targets") {
                                    let parsed_t: Vec<ContextTarget> = t_list
                                        .iter()
                                        .filter_map(|s| ContextTarget::parse_loose(s))
                                        .collect();
                                    if !parsed_t.is_empty() {
                                        ctx.targets = parsed_t;
                                    }
                                }
                                if let Some(p) = args.get("priority").and_then(Value::as_i64) {
                                    ctx.priority = (p as i32).clamp(0, 100);
                                }
                                if let Some(sk) = read_str_list("skills") {
                                    ctx.skills = sk;
                                }
                                if let Some(bp) = read_str_list("bound_projects") {
                                    ctx.bound_projects = bp;
                                }
                                if let Some(ep) = read_str_list("excluded_projects") {
                                    ctx.excluded_projects = ep;
                                }
                                if let Some(en) = args.get("enabled").and_then(Value::as_bool) {
                                    ctx.enabled = en;
                                }
                                match rt.registry().upsert_composable_context(ctx).await {
                                    Ok(saved) => {
                                        autonomy.record_change(
                                            anvil_protocol::SettingAddress::new(
                                                "context.entry",
                                                anvil_protocol::SettingScope::Context {
                                                    context_id: saved.id.clone(),
                                                },
                                            ),
                                            actor,
                                            if operator_approved {
                                                anvil_protocol::AutonomyTier::Tier2ApprovalRequired
                                            } else {
                                                anvil_protocol::AutonomyTier::Tier1Bounded
                                            },
                                            before_json,
                                            serde_json::to_value(&saved).unwrap_or(Value::Null),
                                            format!("upsert composable context `{}`", saved.id),
                                            &anvil_protocol::ChangeEvidence {
                                                rationale: format!(
                                                    "System Ops upserted context `{}` ({})",
                                                    saved.id,
                                                    saved.kind.as_str()
                                                ),
                                                ..Default::default()
                                            },
                                            now,
                                        );
                                        sync_all_projects_stack_contracts(
                                            &rt.registry(),
                                            &rt.workers(),
                                        )
                                        .await;
                                        Ok(ToolOutput::text(
                                            serde_json::to_string_pretty(&saved)
                                                .unwrap_or_else(|_| "{}".into()),
                                        ))
                                    }
                                    Err(err) => Ok(ToolOutput::error(format!(
                                        "upsert_composable_context failed: {err}"
                                    ))),
                                }
                            }
                            "toggle" => {
                                let id = args
                                    .get("id")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .unwrap_or("");
                                let Some(mut ctx) = rt
                                    .registry()
                                    .get_composable_context(id)
                                    .await
                                    .ok()
                                    .flatten()
                                else {
                                    return Ok(ToolOutput::error(format!(
                                        "composable context `{id}` not found"
                                    )));
                                };
                                if ctx.is_protected_from_agent() && !operator_approved {
                                    return Ok(ToolOutput::error(format!(
                                        "ORIGIN PROTECTION BLOCKED (Tier-2): Composable Context `{}` is `{}`-authored and cannot be toggled autonomously without explicit operator approval (`operator_approved=true`).",
                                        ctx.id,
                                        ctx.effective_origin().as_str()
                                    )));
                                }
                                let before_enabled = ctx.enabled;
                                ctx.enabled = args
                                    .get("enabled")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(!ctx.enabled);
                                match rt.registry().upsert_composable_context(ctx).await {
                                    Ok(saved) => {
                                        autonomy.record_change(
                                            anvil_protocol::SettingAddress::new(
                                                "context.entry",
                                                anvil_protocol::SettingScope::Context {
                                                    context_id: saved.id.clone(),
                                                },
                                            ),
                                            actor,
                                            if operator_approved {
                                                anvil_protocol::AutonomyTier::Tier2ApprovalRequired
                                            } else {
                                                anvil_protocol::AutonomyTier::Tier1Bounded
                                            },
                                            json!({ "enabled": before_enabled }),
                                            json!({ "enabled": saved.enabled }),
                                            format!(
                                                "toggle context `{}`: {before_enabled} -> {}",
                                                saved.id, saved.enabled
                                            ),
                                            &anvil_protocol::ChangeEvidence {
                                                rationale: format!(
                                                    "System Ops toggled context `{}`",
                                                    saved.id
                                                ),
                                                ..Default::default()
                                            },
                                            now,
                                        );
                                        sync_all_projects_stack_contracts(
                                            &rt.registry(),
                                            &rt.workers(),
                                        )
                                        .await;
                                        Ok(ToolOutput::text(
                                            serde_json::to_string_pretty(&saved)
                                                .unwrap_or_else(|_| "{}".into()),
                                        ))
                                    }
                                    Err(err) => Ok(ToolOutput::error(err.to_string())),
                                }
                            }
                            "delete" => {
                                let id = args
                                    .get("id")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .unwrap_or("");
                                let existing_ctx = rt
                                    .registry()
                                    .get_composable_context(id)
                                    .await
                                    .ok()
                                    .flatten();
                                if let Some(ref ex) = existing_ctx
                                    && ex.is_protected_from_agent()
                                    && !operator_approved
                                {
                                    return Ok(ToolOutput::error(format!(
                                        "ORIGIN PROTECTION BLOCKED (Tier-2): Composable Context `{}` is `{}`-authored and cannot be deleted autonomously without explicit operator approval (`operator_approved=true`).",
                                        ex.id,
                                        ex.effective_origin().as_str()
                                    )));
                                }
                                let before_json = existing_ctx
                                    .as_ref()
                                    .and_then(|e| serde_json::to_value(e).ok())
                                    .unwrap_or(Value::Null);
                                match rt.registry().delete_composable_context(id).await {
                                    Ok(deleted) => {
                                        if deleted {
                                            autonomy.record_change(
                                                anvil_protocol::SettingAddress::new(
                                                    "context.entry",
                                                    anvil_protocol::SettingScope::Context {
                                                        context_id: id.to_string(),
                                                    },
                                                ),
                                                actor,
                                                if operator_approved {
                                                    anvil_protocol::AutonomyTier::Tier2ApprovalRequired
                                                } else {
                                                    anvil_protocol::AutonomyTier::Tier1Bounded
                                                },
                                                before_json,
                                                Value::Null,
                                                format!("delete context `{id}`"),
                                                &anvil_protocol::ChangeEvidence {
                                                    rationale: format!(
                                                        "System Ops deleted context `{id}`"
                                                    ),
                                                    ..Default::default()
                                                },
                                                now,
                                            );
                                            sync_all_projects_stack_contracts(
                                                &rt.registry(),
                                                &rt.workers(),
                                            )
                                            .await;
                                        }
                                        Ok(ToolOutput::text(
                                            json!({ "deleted": deleted, "id": id }).to_string(),
                                        ))
                                    }
                                    Err(err) => Ok(ToolOutput::error(err.to_string())),
                                }
                            }
                            "preview" => {
                                let pid = args
                                    .get("project_id")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(ProjectId::new);
                                let role = args
                                    .get("target_role")
                                    .and_then(Value::as_str)
                                    .and_then(CompositionRole::parse_loose)
                                    .unwrap_or(CompositionRole::Builder);
                                let harness = args
                                    .get("harness")
                                    .and_then(Value::as_str)
                                    .and_then(HarnessKind::parse_loose)
                                    .unwrap_or(HarnessKind::Codex);
                                let harness_opt = if role == CompositionRole::Builder {
                                    Some(harness.as_str())
                                } else {
                                    None
                                };
                                let bundle = compose_project_contexts(
                                    &rt.registry(),
                                    pid.as_ref(),
                                    &[],
                                    &[],
                                    role,
                                    harness_opt,
                                )
                                .await;
                                let policy = match pid.as_ref() {
                                    Some(p) => rt
                                        .registry()
                                        .get_project(p)
                                        .await
                                        .ok()
                                        .flatten()
                                        .map(|proj| proj.properties.default_context_policy)
                                        .unwrap_or(ContextPolicy::Strict),
                                    None => ContextPolicy::Strict,
                                };
                                Ok(ToolOutput::text(
                                    serde_json::to_string_pretty(&json!({
                                        "bundle": bundle,
                                        "context_policy": policy.as_str(),
                                        "isolation": describe_harness_isolation(harness, policy),
                                    }))
                                    .unwrap_or_else(|_| "{}".into()),
                                ))
                            }
                            "configure_project" => {
                                let raw_pid = args
                                    .get("project_id")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .unwrap_or("");
                                if raw_pid.is_empty() {
                                    return Ok(ToolOutput::error(
                                        "configure_project requires `project_id`",
                                    ));
                                }
                                let policy = args
                                    .get("default_context_policy")
                                    .and_then(Value::as_str)
                                    .and_then(ContextPolicy::parse_loose);
                                let prev_proj = rt
                                    .registry()
                                    .get_project(&ProjectId::new(raw_pid))
                                    .await
                                    .ok()
                                    .flatten();
                                if let (Some(prev), Some(next_pol)) = (prev_proj.as_ref(), policy)
                                    && prev.properties.default_context_policy
                                        == ContextPolicy::Strict
                                    && next_pol == ContextPolicy::HostDefault
                                    && !operator_approved
                                {
                                    return Ok(ToolOutput::error(format!(
                                        "AUTONOMY GATE BLOCKED (Tier-2): weakening `{raw_pid}` isolation from `strict` to `host_default` requires explicit operator approval (`operator_approved=true`)."
                                    )));
                                }
                                let attached = read_str_list("attached_contexts");
                                let disabled = read_str_list("disabled_contexts");
                                let skills = read_str_list("skills");
                                match rt
                                    .registry()
                                    .update_project_context_config(
                                        &ProjectId::new(raw_pid),
                                        policy,
                                        attached,
                                        disabled,
                                        skills,
                                        args.get("preview_url")
                                            .and_then(Value::as_str)
                                            .map(ToString::to_string),
                                        args.get("launch_hint")
                                            .and_then(Value::as_str)
                                            .map(ToString::to_string),
                                        None,
                                    )
                                    .await
                                {
                                    Ok(proj) => {
                                        autonomy.record_change(
                                            anvil_protocol::SettingAddress::new(
                                                "context.project_policy",
                                                anvil_protocol::SettingScope::Project {
                                                    project_id: proj.id.as_str().to_string(),
                                                },
                                            ),
                                            actor,
                                            if operator_approved {
                                                anvil_protocol::AutonomyTier::Tier2ApprovalRequired
                                            } else {
                                                anvil_protocol::AutonomyTier::Tier1Bounded
                                            },
                                            json!({
                                                "default_context_policy": prev_proj.as_ref().map(|p| p.properties.default_context_policy.as_str()),
                                                "attached_contexts": prev_proj.as_ref().map(|p| &p.properties.attached_contexts),
                                                "disabled_contexts": prev_proj.as_ref().map(|p| &p.properties.disabled_contexts),
                                            }),
                                            json!({
                                                "default_context_policy": proj.properties.default_context_policy.as_str(),
                                                "attached_contexts": &proj.properties.attached_contexts,
                                                "disabled_contexts": &proj.properties.disabled_contexts,
                                            }),
                                            format!(
                                                "configure project context policy on `{}` ({})",
                                                proj.id,
                                                proj.properties.default_context_policy.as_str()
                                            ),
                                            &anvil_protocol::ChangeEvidence {
                                                rationale: format!(
                                                    "System Ops updated project context config for `{}`",
                                                    proj.id
                                                ),
                                                ..Default::default()
                                            },
                                            now,
                                        );
                                        sync_all_projects_stack_contracts(
                                            &rt.registry(),
                                            &rt.workers(),
                                        )
                                        .await;
                                        Ok(ToolOutput::text(
                                            serde_json::to_string_pretty(&json!({
                                                "project_id": proj.id.as_str(),
                                                "default_context_policy": proj.properties.default_context_policy.as_str(),
                                                "attached_contexts": proj.properties.attached_contexts,
                                                "disabled_contexts": proj.properties.disabled_contexts,
                                                "default_skills": proj.properties.default_skills,
                                            }))
                                            .unwrap_or_else(|_| "{}".into()),
                                        ))
                                    }
                                    Err(err) => Ok(ToolOutput::error(err.to_string())),
                                }
                            }
                            "list_skills" => {
                                let ws = args
                                    .get("project_id")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(ProjectId::new);
                                let ws_path = match ws {
                                    Some(pid) => rt
                                        .registry()
                                        .get_project(&pid)
                                        .await
                                        .ok()
                                        .flatten()
                                        .and_then(|p| p.local_repo_path()),
                                    None => None,
                                };
                                let skills = discover_available_skills(ws_path.as_deref());
                                Ok(ToolOutput::text(
                                    serde_json::to_string_pretty(&json!({ "skills": skills }))
                                        .unwrap_or_else(|_| "{}".into()),
                                ))
                            }
                            other => Ok(ToolOutput::error(format!(
                                "unsupported manage_composable_contexts action `{other}`"
                            ))),
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        let t_inspect_quotas = {
            let rt = self.runtime.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    SystemOpsTool::InspectSubscriptionQuotas.name(),
                    SystemOpsTool::InspectSubscriptionQuotas.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "refresh": {
                                "type": "boolean",
                                "description": "Bypass the short 25-second cache and fetch live quota percentages right now (default false)"
                            }
                        },
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx: RunContext| {
                    let rt = rt.clone();
                    async move {
                        let refresh = args
                            .get("refresh")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let snap = rt.inspect_subscription_quotas(refresh).await;
                        Ok(ToolOutput::text(
                            serde_json::to_string_pretty(&snap).unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        let t_inspect_resources = {
            let rt = self.runtime.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    SystemOpsTool::InspectNodeResources.name(),
                    SystemOpsTool::InspectNodeResources.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "target_node": {
                                "type": ["string", "null"],
                                "description": "Optional node label or ID to filter (e.g. 'ubuntu-wsl', 'archlinux'); omit or pass 'all' for every node"
                            }
                        },
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx: RunContext| {
                    let rt = rt.clone();
                    async move {
                        let target_node = args
                            .get("target_node")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        let snap = rt.inspect_node_resources(target_node).await;
                        Ok(ToolOutput::text(
                            serde_json::to_string_pretty(&snap).unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        let t_manage_schedules = {
            let rt = self.runtime.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    SystemOpsTool::ManageSchedules.name(),
                    SystemOpsTool::ManageSchedules.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "action": {
                                "type": "string",
                                "enum": ["list", "upsert", "create", "toggle", "fire", "delete"],
                                "description": "Action to perform on the Global Scheduler."
                            },
                            "task_id": { "type": ["string", "null"], "description": "Task ID (optional for create/upsert; required for toggle, fire, delete)." },
                            "project_id": { "type": ["string", "null"], "description": "Target project slug, or '*' (default for create) to fan out across ALL tracked non-paused projects." },
                            "excluded_projects": { "type": ["array", "null"], "items": { "type": "string" }, "description": "Optional project slugs to opt out when project_id='*'." },
                            "title": { "type": ["string", "null"], "description": "Short human-readable schedule title (required for create)." },
                            "prompt": { "type": ["string", "null"], "description": "Self-contained prompt delivered to each target Project Manager (or Shared Agent) when due (required for create)." },
                            "interval_secs": { "type": ["integer", "null"], "description": "Recurring cadence in seconds (>= 5, e.g. 3600 = 1h, 86400 = 24h). Provide either interval_secs or after_secs." },
                            "after_secs": { "type": ["integer", "null"], "description": "One-shot delay in seconds (>= 1). Provide either interval_secs or after_secs." },
                            "target_kind": { "type": ["string", "null"], "enum": ["ping_project", "run_agent", "run_human_trier", "run_system_ops", null], "description": "Optional explicit target kind. Use 'run_system_ops' for recurring host/cluster maintenance woken directly on System Ops (lane_ops) without needing any tracked project." },
                            "target_node": { "type": ["string", "null"], "description": "Optional node label/ID ('ubuntu-wsl', 'archlinux', 'local', 'all') for target_kind='run_system_ops' or 'run_human_trier'." },
                            "target_agent_id": { "type": ["string", "null"], "description": "Optional Shared Agent Hall profile_id to wake instead of pinging Project Managers directly (null = PingProject)." },
                            "skip_if_unchanged": { "type": ["boolean", "null"], "description": "When true on interval tasks, skip ticks with 0 LLM calls if the target project's local git/stack fingerprint hasn't changed. Set false for wall-clock sweeps or remote-only projects." },
                            "enabled": { "type": ["boolean", "null"], "description": "Whether the schedule is armed/enabled (required for toggle, optional for upsert)." },
                            "required_harness": { "type": ["string", "null"], "description": "Optional hard builder harness obligation (e.g. 'codex', 'claude', 'pi', 'agy')." },
                            "required_model": { "type": ["string", "null"], "description": "Optional hard builder model obligation." },
                            "skills": { "type": ["array", "null"], "items": { "type": "string" }, "description": "Optional skill names carried with the scheduled wake." },
                            "access": { "type": ["string", "null"], "enum": ["read_only", "read_write", null], "description": "Optional lease access hint." }
                        },
                        "required": ["action"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx: RunContext| {
                    let rt = rt.clone();
                    async move {
                        let action = args
                            .get("action")
                            .and_then(Value::as_str)
                            .unwrap_or("list")
                            .trim()
                            .to_ascii_lowercase();
                        let read_str_list = |key: &str| -> Option<Vec<String>> {
                            args.get(key).and_then(Value::as_array).map(|arr| {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .map(|s| s.trim().to_string())
                                    .filter(|s| !s.is_empty())
                                    .collect()
                            })
                        };
                        match action.as_str() {
                            "list" => {
                                let pid = args
                                    .get("project_id")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(|raw| {
                                        if raw.eq_ignore_ascii_case("all") {
                                            ProjectId::new(GLOBAL_SCHEDULE_SCOPE)
                                        } else {
                                            ProjectId::new(raw)
                                        }
                                    });
                                let tasks = rt
                                    .registry()
                                    .list_scheduled_tasks(pid.as_ref())
                                    .await
                                    .unwrap_or_default();
                                let projects: Vec<Value> = rt
                                    .registry()
                                    .list_projects()
                                    .await
                                    .unwrap_or_default()
                                    .into_iter()
                                    .map(|p| {
                                        json!({
                                            "id": p.id.as_str(),
                                            "name": p.name,
                                            "builder_paused": p.properties.builder_paused,
                                        })
                                    })
                                    .collect();
                                let agent_profiles: Vec<Value> = rt
                                    .registry()
                                    .list_global_agent_profiles()
                                    .await
                                    .unwrap_or_default()
                                    .into_iter()
                                    .map(|a| {
                                        json!({
                                            "id": a.id,
                                            "name": a.name,
                                            "enabled": a.enabled,
                                        })
                                    })
                                    .collect();
                                Ok(ToolOutput::text(
                                    serde_json::to_string_pretty(&json!({
                                        "tasks": tasks,
                                        "projects": projects,
                                        "agent_profiles": agent_profiles,
                                    }))
                                    .unwrap_or_else(|_| "{}".into()),
                                ))
                            }
                            "upsert" | "create" => {
                                let task_id = args
                                    .get("task_id")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string);
                                let existing = match task_id.as_deref() {
                                    Some(tid) => rt
                                        .registry()
                                        .get_scheduled_task(tid)
                                        .await
                                        .ok()
                                        .flatten(),
                                    None => None,
                                };
                                let raw_target_kind = args
                                    .get("target_kind")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty());
                                let is_system_ops_target = raw_target_kind.is_some_and(|k| {
                                    k.eq_ignore_ascii_case("run_system_ops")
                                        || k.eq_ignore_ascii_case("system_ops")
                                });
                                let raw_pid = args
                                    .get("project_id")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty());
                                let project_id = if is_system_ops_target
                                    || raw_pid.is_some_and(|p| {
                                        p == SYSTEM_OPS_SCHEDULE_SCOPE
                                            || p.eq_ignore_ascii_case("system_ops")
                                    })
                                {
                                    ProjectId::new(SYSTEM_OPS_SCHEDULE_SCOPE)
                                } else {
                                    match raw_pid {
                                        Some(p) if p == "*" || p.eq_ignore_ascii_case("all") => {
                                            ProjectId::new(GLOBAL_SCHEDULE_SCOPE)
                                        }
                                        Some(p) => ProjectId::new(p),
                                        None => existing
                                            .as_ref()
                                            .map(|e| e.project_id.clone())
                                            .unwrap_or_else(|| {
                                                ProjectId::new(GLOBAL_SCHEDULE_SCOPE)
                                            }),
                                    }
                                };
                                let title = args
                                    .get("title")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                                    .or_else(|| existing.as_ref().map(|e| e.title.clone()))
                                    .unwrap_or_default();
                                let prompt = args
                                    .get("prompt")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                                    .or_else(|| existing.as_ref().map(|e| e.prompt.clone()))
                                    .unwrap_or_default();
                                if title.is_empty() || prompt.is_empty() {
                                    return Ok(ToolOutput::error(
                                        "manage_schedules(upsert) requires non-empty `title` and `prompt`",
                                    ));
                                }
                                let interval_secs = args.get("interval_secs").and_then(Value::as_u64);
                                let after_secs = args.get("after_secs").and_then(Value::as_u64);
                                if interval_secs.is_some() && after_secs.is_some() {
                                    return Ok(ToolOutput::error(
                                        "provide at most one of `interval_secs` or `after_secs`",
                                    ));
                                }
                                let target = if is_system_ops_target
                                    || project_id.as_str() == SYSTEM_OPS_SCHEDULE_SCOPE
                                {
                                    ScheduleTarget::RunSystemOps {
                                        target_node: args
                                            .get("target_node")
                                            .and_then(Value::as_str)
                                            .map(str::trim)
                                            .filter(|s| !s.is_empty())
                                            .map(ToString::to_string),
                                    }
                                } else if raw_target_kind
                                    .is_some_and(|k| k.eq_ignore_ascii_case("run_human_trier"))
                                {
                                    let pid_str = args
                                        .get("profile_id")
                                        .or_else(|| args.get("target_agent_id"))
                                        .and_then(Value::as_str)
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .unwrap_or(anvil_projects::BUILTIN_HUMAN_TRIER_PROFILE_ID)
                                        .to_string();
                                    ScheduleTarget::RunAgent {
                                        profile_id: pid_str,
                                        target_url: args
                                            .get("target_url")
                                            .and_then(Value::as_str)
                                            .map(str::trim)
                                            .filter(|s| !s.is_empty())
                                            .map(ToString::to_string),
                                        launch_hint: args
                                            .get("launch_hint")
                                            .and_then(Value::as_str)
                                            .map(str::trim)
                                            .filter(|s| !s.is_empty())
                                            .map(ToString::to_string),
                                        target_node: args
                                            .get("target_node")
                                            .and_then(Value::as_str)
                                            .map(str::trim)
                                            .filter(|s| !s.is_empty())
                                            .map(ToString::to_string),
                                    }
                                } else {
                                    match args.get("target_agent_id") {
                                        Some(Value::String(aid)) if !aid.trim().is_empty() => {
                                            ScheduleTarget::RunAgent {
                                                profile_id: aid.trim().to_string(),
                                                target_url: args
                                                    .get("target_url")
                                                    .and_then(Value::as_str)
                                                    .map(str::trim)
                                                    .filter(|s| !s.is_empty())
                                                    .map(ToString::to_string),
                                                launch_hint: args
                                                    .get("launch_hint")
                                                    .and_then(Value::as_str)
                                                    .map(str::trim)
                                                    .filter(|s| !s.is_empty())
                                                    .map(ToString::to_string),
                                                target_node: args
                                                    .get("target_node")
                                                    .and_then(Value::as_str)
                                                    .map(str::trim)
                                                    .filter(|s| !s.is_empty())
                                                    .map(ToString::to_string),
                                            }
                                        }
                                        Some(Value::Null) => ScheduleTarget::PingProject,
                                        _ => existing
                                            .as_ref()
                                            .map(|e| e.target.clone())
                                            .unwrap_or(ScheduleTarget::PingProject),
                                    }
                                };
                                let mut task = if let Some(mut prev) = existing {
                                    prev.project_id = project_id;
                                    prev.title = title;
                                    prev.prompt = prompt;
                                    prev.target = target;
                                    let now = chrono::Utc::now();
                                    if let Some(secs) = interval_secs {
                                        let clamped = secs.max(5);
                                        prev.schedule = ScheduleKind::Interval {
                                            interval_secs: clamped,
                                            next_run_at: now
                                                + chrono::Duration::seconds(clamped as i64),
                                        };
                                    } else if let Some(secs) = after_secs {
                                        prev.schedule = ScheduleKind::OneShot {
                                            run_at: now
                                                + chrono::Duration::seconds(secs.max(1) as i64),
                                        };
                                    }
                                    prev.updated_at = now;
                                    prev
                                } else if let Some(secs) = after_secs {
                                    ScheduledTask::new_one_shot(
                                        project_id, title, prompt, secs, target,
                                    )
                                } else if let Some(secs) = interval_secs {
                                    ScheduledTask::new_interval(
                                        project_id, title, prompt, secs, target,
                                    )
                                } else {
                                    return Ok(ToolOutput::error(
                                        "manage_schedules(create) requires either `interval_secs` (recurring) or `after_secs` (one-shot)",
                                    ));
                                };
                                if let Some(tid) = task_id {
                                    task.id = tid;
                                }
                                if let Some(excl) = read_str_list("excluded_projects") {
                                    task.excluded_projects = excl;
                                }
                                if let Some(skip) =
                                    args.get("skip_if_unchanged").and_then(Value::as_bool)
                                {
                                    task.skip_if_unchanged = skip;
                                }
                                if let Some(en) = args.get("enabled").and_then(Value::as_bool) {
                                    task.enabled = en;
                                }
                                if let Some(h) = args.get("required_harness") {
                                    task.required_harness = h
                                        .as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(|s| s.to_ascii_lowercase());
                                }
                                if let Some(m) = args.get("required_model") {
                                    task.required_model = m
                                        .as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_string);
                                }
                                if let Some(sk) = read_str_list("skills") {
                                    task.skills = sk;
                                }
                                if let Some(acc) = args.get("access") {
                                    task.access = acc.as_str().and_then(LeaseAccess::parse_loose);
                                }
                                match rt.registry().upsert_scheduled_task(task).await {
                                    Ok(saved) => Ok(ToolOutput::text(
                                        serde_json::to_string_pretty(&saved)
                                            .unwrap_or_else(|_| "{}".into()),
                                    )),
                                    Err(err) => Ok(ToolOutput::error(format!(
                                        "upsert_scheduled_task failed: {err}"
                                    ))),
                                }
                            }
                            "toggle" => {
                                let tid = args
                                    .get("task_id")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .unwrap_or("");
                                if tid.is_empty() {
                                    return Ok(ToolOutput::error(
                                        "manage_schedules(toggle) requires `task_id`",
                                    ));
                                }
                                let Some(mut task) = rt
                                    .registry()
                                    .get_scheduled_task(tid)
                                    .await
                                    .ok()
                                    .flatten()
                                else {
                                    return Ok(ToolOutput::error(format!(
                                        "scheduled task `{tid}` not found"
                                    )));
                                };
                                let enabled = args
                                    .get("enabled")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(!task.enabled);
                                task.enabled = enabled;
                                task.updated_at = chrono::Utc::now();
                                match rt.registry().upsert_scheduled_task(task).await {
                                    Ok(saved) => Ok(ToolOutput::text(
                                        serde_json::to_string_pretty(&saved)
                                            .unwrap_or_else(|_| "{}".into()),
                                    )),
                                    Err(err) => Ok(ToolOutput::error(err.to_string())),
                                }
                            }
                            "fire" => {
                                let tid = args
                                    .get("task_id")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .unwrap_or("");
                                if tid.is_empty() {
                                    return Ok(ToolOutput::error(
                                        "manage_schedules(fire) requires `task_id`",
                                    ));
                                }
                                match rt.fire_scheduled_task_now(tid, "manual_fire").await {
                                    Ok((task, dispatched_projects, signal_ids)) => {
                                        Ok(ToolOutput::text(
                                            serde_json::to_string_pretty(&json!({
                                                "fired": true,
                                                "task_id": task.id,
                                                "project_id": task.project_id.as_str(),
                                                "dispatched_projects": dispatched_projects,
                                                "signal_ids": signal_ids,
                                            }))
                                            .unwrap_or_else(|_| "{}".into()),
                                        ))
                                    }
                                    Err(err) => Ok(ToolOutput::error(err.to_string())),
                                }
                            }
                            "delete" => {
                                let tid = args
                                    .get("task_id")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .unwrap_or("");
                                if tid.is_empty() {
                                    return Ok(ToolOutput::error(
                                        "manage_schedules(delete) requires `task_id`",
                                    ));
                                }
                                match rt.registry().delete_scheduled_task(tid).await {
                                    Ok(deleted) => Ok(ToolOutput::text(
                                        serde_json::to_string_pretty(&json!({
                                            "deleted": deleted,
                                            "task_id": tid,
                                        }))
                                        .unwrap_or_else(|_| "{}".into()),
                                    )),
                                    Err(err) => Ok(ToolOutput::error(err.to_string())),
                                }
                            }
                            other => Ok(ToolOutput::error(format!(
                                "unsupported manage_schedules action `{other}`"
                            ))),
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 18. list_agent_directory
        let t_list_directory = {
            let rt = self.runtime.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    SystemOpsTool::ListAgentDirectory.name(),
                    SystemOpsTool::ListAgentDirectory.description(),
                    json!({
                        "type": "object",
                        "properties": {},
                        "additionalProperties": false
                    }),
                ),
                move |_args: Value, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let dir = crate::agent_router::build_agent_directory(&rt).await;
                        let compact: Vec<Value> = dir
                            .entities
                            .into_iter()
                            .map(|e| {
                                json!({
                                    "entity_id": e.entity_id,
                                    "name": e.display_name,
                                    "category": e.category,
                                    "model": e.effective_model,
                                    "backing_project_id": e.backing_project_id,
                                    "privileges": e.privileges,
                                    "status": e.live_status,
                                    "recent_errors": e.recent_errors,
                                })
                            })
                            .collect();
                        Ok(ToolOutput::text(
                            serde_json::to_string_pretty(&compact).unwrap_or_else(|_| "[]".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 19. route_agent_message (collaborate with Efficiency Architect, Quota Strategist, PMs, etc.)
        let t_route_agent_msg = {
            let rt = self.runtime.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    SystemOpsTool::RouteAgentMessage.name(),
                    SystemOpsTool::RouteAgentMessage.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "target_entity_id": { "type": ["string", "null"], "description": "Explicit target entity ID (e.g. 'efficiency_architect', 'quota_strategist', 'project_manager:anvil-agents') or null to auto-route via capability." },
                            "capability_query": { "type": ["string", "null"], "description": "Capability/problem description when auto-routing." },
                            "subject": { "type": "string", "description": "Short subject line." },
                            "message": { "type": "string", "description": "Concrete message or error report to send." },
                            "project_id": { "type": ["string", "null"], "description": "Optional project ID context." },
                            "wait_for_reply": { "type": "boolean", "description": "Wait for immediate reply (default true)." }
                        },
                        "required": ["subject", "message"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let req = anvil_protocol::InterAgentRouteRequestDto {
                            from_entity_id: "system_ops".to_string(),
                            target_entity_id: args["target_entity_id"].as_str().map(str::to_string),
                            capability_query: args["capability_query"].as_str().map(str::to_string),
                            subject: args["subject"].as_str().unwrap_or("System Ops Consult").to_string(),
                            message: args["message"].as_str().unwrap_or("").to_string(),
                            project_id: args["project_id"].as_str().map(str::to_string),
                            hop_depth: 0,
                            visited_chain: vec!["system_ops".to_string()],
                            wait_for_reply: args["wait_for_reply"].as_bool().unwrap_or(true),
                        };
                        let res = crate::agent_router::route_inter_agent_message(&rt, req).await;
                        Ok(ToolOutput::text(
                            serde_json::to_string_pretty(&res).unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 20. patch_agent_prompt (privileged via MutateAgentPrompts + AutonomyEngine)
        let t_patch_prompt = {
            let rt = self.runtime.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    SystemOpsTool::PatchAgentPrompt.name(),
                    SystemOpsTool::PatchAgentPrompt.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "prompt_id": { "type": "string", "description": "Target prompt ID (e.g. 'categorizer', 'project_manager', 'outbound_composer')." },
                            "override_text": { "type": "string", "description": "Full updated system prompt text (>= 40 chars)." },
                            "rationale": { "type": "string", "description": "Concrete reason (>= 16 chars)." },
                            "evidence": { "type": "string", "description": "Observed telemetry or adverse-action proof (>= 20 chars)." }
                        },
                        "required": ["prompt_id", "override_text", "rationale", "evidence"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let prompt_id = args["prompt_id"].as_str().unwrap_or("");
                        let override_text = args["override_text"].as_str().unwrap_or("");
                        let rationale = args["rationale"].as_str().unwrap_or("").to_string();
                        let evidence = args["evidence"].as_str().map(str::to_string);
                        let outcome = rt
                            .apply_agent_prompt_patch(
                                "system_ops",
                                prompt_id,
                                override_text,
                                rationale,
                                evidence,
                            )
                            .await;
                        if outcome.status == "rejected" {
                            Ok(ToolOutput::error(outcome.message))
                        } else {
                            Ok(ToolOutput::text(
                                serde_json::to_string_pretty(&outcome)
                                    .unwrap_or_else(|_| "{}".into()),
                            ))
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        vec![
            t_inspect_nodes,
            t_discover_mesh,
            t_diagnose,
            t_connect_peer,
            t_inspect_cfg,
            t_update_cfg,
            t_caps,
            t_onboard,
            t_run_ops_code,
            t_install_browser,
            t_run_browser_cua,
            t_browser_handoff,
            t_sync_path,
            t_manage_contexts,
            t_inspect_quotas,
            t_inspect_resources,
            t_manage_schedules,
            t_list_directory,
            t_route_agent_msg,
            t_patch_prompt,
        ]
    }
}

/// Run a focused hybrid Browser/CUA sub-agent loop on `target_node`:
/// - `BrowserOsNeo` (or `Auto` when targeting local and BrowserOS neo is reachable): connects via
///   `harness-mcp` to the user's real signed-in BrowserOS neo session.
/// - `CuaDriver` / `Auto` on remote/headless peers (like `archlinux`): ensures managed Chromium +
///   Xvfb on the target node, discovers real `cua-driver mcp` tools over local/peer RPC, mounts
///   them alongside reliable CDP screenshot/page/input companions, and always exposes
///   `request_browser_handoff` so logins/MFA/CAPTCHAs hand off cleanly to Studio & Mobile!
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_hybrid_browser_cua<M: Model + Clone + 'static>(
    model: M,
    rt: AnvilRuntime,
    target_node: Option<&str>,
    project_id: Option<&str>,
    requested_backend: BrowserBackendKind,
    goal: &str,
    start_url: Option<&str>,
    profile: &str,
    max_turns: usize,
) -> std::result::Result<Value, String> {
    let (resolved_node_id, resolved_node_label, is_local) =
        rt.resolve_browser_target_node(target_node).await?;

    let mut active_backend = requested_backend;
    let mut browseros_client: Option<harness::adapters::McpClient> = None;
    let mut fallback_notes: Vec<String> = Vec::new();

    // 1. Try BrowserOS neo first when explicitly requested OR hybrid `Auto` on local host.
    if requested_backend == BrowserBackendKind::BrowserOsNeo
        || (requested_backend == BrowserBackendKind::Auto
            && is_local
            && detect_local_browseros_neo().is_some())
    {
        if !is_local && requested_backend == BrowserBackendKind::BrowserOsNeo {
            return Err(format!(
                "BrowserOS neo is a local signed-in browser; target_node '{}' is remote. Use backend='auto' or 'cua_driver' on remote peers.",
                resolved_node_label
            ));
        }
        match connect_local_browseros_neo().await {
            Ok(client) => {
                active_backend = BrowserBackendKind::BrowserOsNeo;
                browseros_client = Some(client);
            }
            Err(err) => {
                if requested_backend == BrowserBackendKind::BrowserOsNeo {
                    return Err(err);
                }
                fallback_notes.push(format!(
                    "BrowserOS neo unavailable locally ({err}); falling back to target node cua-driver + Chromium."
                ));
            }
        }
    }

    let mut cua_tools: Vec<RemoteMcpToolSpec> = Vec::new();
    let mut managed_cdp_port: Option<u16> = None;
    let mut managed_display: Option<String> = None;

    // 2. Otherwise ensure managed Chromium + Xvfb on target node and discover `cua-driver mcp` tools.
    if browseros_client.is_none() {
        let (_, _, ensure_resp) = rt
            .call_browser_rpc_on_node(
                Some(resolved_node_id.as_str()),
                PeerBrowserRpcRequest::EnsureManagedBrowser {
                    profile: profile.to_string(),
                    start_url: start_url.map(ToString::to_string),
                    viewport_width: 1280,
                    viewport_height: 800,
                },
            )
            .await?;

        match ensure_resp {
            PeerBrowserRpcResponse::ManagedBrowserReady {
                cdp_port, display, ..
            } => {
                managed_cdp_port = Some(cdp_port);
                managed_display = display;
            }
            PeerBrowserRpcResponse::Error { message } => {
                return Err(message);
            }
            other => {
                return Err(format!(
                    "unexpected response ensuring managed browser on '{}': {other:?}",
                    resolved_node_label
                ));
            }
        }

        if requested_backend != BrowserBackendKind::ChromiumCdp {
            let (_, _, list_resp) = rt
                .call_browser_rpc_on_node(
                    Some(resolved_node_id.as_str()),
                    PeerBrowserRpcRequest::ListCuaTools {
                        profile: profile.to_string(),
                    },
                )
                .await?;
            match list_resp {
                PeerBrowserRpcResponse::CuaTools { tools, .. } if !tools.is_empty() => {
                    active_backend = BrowserBackendKind::CuaDriver;
                    cua_tools = tools;
                }
                PeerBrowserRpcResponse::CuaTools { .. } => {
                    if requested_backend == BrowserBackendKind::CuaDriver {
                        return Err(format!(
                            "`cua-driver mcp` on '{}' advertised 0 tools",
                            resolved_node_label
                        ));
                    }
                    active_backend = BrowserBackendKind::ChromiumCdp;
                    fallback_notes.push(
                        "`cua-driver mcp` advertised 0 tools; using managed Chromium CDP tools."
                            .to_string(),
                    );
                }
                PeerBrowserRpcResponse::Error { message } => {
                    if requested_backend == BrowserBackendKind::CuaDriver {
                        return Err(message);
                    }
                    active_backend = BrowserBackendKind::ChromiumCdp;
                    fallback_notes.push(format!(
                        "`cua-driver` unavailable on '{}' ({message}); using managed Chromium CDP tools. Run `install_browser_stack` to add `cua-driver`.",
                        resolved_node_label
                    ));
                }
                _ => {
                    active_backend = BrowserBackendKind::ChromiumCdp;
                }
            }
        } else {
            active_backend = BrowserBackendKind::ChromiumCdp;
        }
    }

    let handoff_opened: Arc<Mutex<Option<BrowserHandoffSessionDto>>> =
        Arc::new(Mutex::new(None));

    let cdp_tool_count;
    let cua_tool_count = cua_tools.len();
    let browseros_tool_count = browseros_client.as_ref().map(|c| c.tools().len()).unwrap_or(0);

    let browser_template =
        rt.resolve_live_prompt("browser_ops", BROWSER_SUBAGENT_SYSTEM_PROMPT_TEMPLATE);
    let system_prompt = format_browser_subagent_system_prompt(
        &browser_template,
        &resolved_node_label,
        active_backend.as_str(),
    );

    let mut builder = Harness::builder(model)
        .system_prompt(system_prompt)
        .hook(anvil_categorizer::CachedTokensHook::new(
            "anvil:building:browser_subagent",
        ))
        .max_turns(max_turns)
        .parallel_tool_calls(false)
        .tool_timeout(Some(Duration::from_secs(60)));

    if let Some(ref client) = browseros_client {
        builder = builder
            .plugin(client)
            .hook(BrowserOsSessionHook::new("neo_"));
        cdp_tool_count = 0;
    } else {
        // Mount real `cua-driver` MCP tools (proxied through local/peer `PeerBrowserRpcRequest::CallCuaTool`).
        for spec in cua_tools {
            let rt_t = rt.clone();
            let node_id_t = resolved_node_id.clone();
            let profile_t = profile.to_string();
            let remote_name = spec.name.clone();
            let exposed_name = format!("cua_{}", spec.name);
            let params = if spec.parameters.is_object() {
                spec.parameters
            } else {
                json!({ "type": "object", "properties": {} })
            };
            let tool = Arc::new(FnTool::new(
                ToolSpec::new(exposed_name, spec.description, params),
                move |args, _ctx| {
                    let rt_t = rt_t.clone();
                    let node_id_t = node_id_t.clone();
                    let profile_t = profile_t.clone();
                    let remote_name = remote_name.clone();
                    async move {
                        match rt_t
                            .call_browser_rpc_on_node(
                                Some(node_id_t.as_str()),
                                PeerBrowserRpcRequest::CallCuaTool {
                                    profile: profile_t,
                                    tool_name: remote_name,
                                    arguments: args,
                                },
                            )
                            .await
                        {
                            Ok((_, _, PeerBrowserRpcResponse::CuaToolResult {
                                content,
                                is_error,
                                image_data_url,
                                structured_content,
                            })) => {
                                let mut out = if is_error {
                                    ToolOutput::error(content)
                                } else {
                                    ToolOutput::text(content)
                                };
                                if let Some(img) = image_data_url {
                                    out = out.with_metadata(META_IMAGE_DATA_URL, Value::String(img));
                                }
                                if let Some(sc) = structured_content {
                                    out = out.with_metadata("structured_content", sc);
                                }
                                Ok(out)
                            }
                            Ok((_, _, PeerBrowserRpcResponse::Error { message })) => {
                                Ok(ToolOutput::error(message))
                            }
                            Ok((_, _, other)) => Ok(ToolOutput::error(format!(
                                "unexpected cua tool response: {other:?}"
                            ))),
                            Err(err) => Ok(ToolOutput::error(err)),
                        }
                    }
                },
            )) as Arc<dyn Tool>;
            builder = builder.tool_arc(tool);
        }

        // Mount reliable CDP page/screenshot/input companions on the managed Chromium instance.
        for tool in build_cdp_companion_tools(
            rt.clone(),
            resolved_node_id.clone(),
            profile.to_string(),
        ) {
            builder = builder.tool_arc(tool);
        }
        cdp_tool_count = 4;
    }

    // Always mount `request_browser_handoff` so CUA hands off auth/MFA/CAPTCHA safely!
    {
        let rt_h = rt.clone();
        let node_id_h = resolved_node_id.clone();
        let project_id_h = project_id.map(ToString::to_string);
        let profile_h = profile.to_string();
        let handoff_slot = Arc::clone(&handoff_opened);
        let t_handoff = Arc::new(FnTool::new(
            ToolSpec::new(
                "request_browser_handoff",
                "Open a Live Browser Handoff session in Studio/Mobile when login, OAuth consent, MFA/2FA, or CAPTCHA requires the human user to take over safely.",
                json!({
                    "type": "object",
                    "properties": {
                        "title": { "type": "string", "description": "Short action title for the user." },
                        "reason": { "type": "string", "description": "What the user needs to complete (e.g. sign in / approve OAuth / complete CAPTCHA)." },
                        "target_url": { "type": ["string", "null"], "description": "Optional URL currently displayed or to open in the handoff browser." },
                        "oauth_url": { "type": ["string", "null"], "description": "Optional clickable OAuth authorization URL." },
                        "callback_port": { "type": ["integer", "null"], "description": "Optional loopback OAuth callback port on the target node." }
                    },
                    "required": ["title", "reason"],
                    "additionalProperties": false
                }),
            ),
            move |args, _ctx| {
                let rt_h = rt_h.clone();
                let node_id_h = node_id_h.clone();
                let project_id_h = project_id_h.clone();
                let profile_h = profile_h.clone();
                let handoff_slot = Arc::clone(&handoff_slot);
                async move {
                    let title = args
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or("Live Browser Handoff");
                    let reason = args
                        .get("reason")
                        .and_then(Value::as_str)
                        .unwrap_or("Human sign-in or approval required");
                    let target_url = args
                        .get("target_url")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let oauth_url = args
                        .get("oauth_url")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let callback_port = args
                        .get("callback_port")
                        .and_then(Value::as_u64)
                        .and_then(|p| u16::try_from(p).ok());

                    match rt_h
                        .open_browser_handoff(
                            Some(node_id_h.as_str()),
                            project_id_h.as_deref(),
                            active_backend,
                            title,
                            reason,
                            target_url,
                            oauth_url,
                            callback_port,
                            &profile_h,
                        )
                        .await
                    {
                        Ok(session) => {
                            *handoff_slot.lock().await = Some(session.clone());
                            Ok(ToolOutput::text(
                                serde_json::to_string_pretty(&session)
                                    .unwrap_or_else(|_| "{}".into()),
                            ))
                        }
                        Err(err) => Ok(ToolOutput::error(err)),
                    }
                }
            },
        )) as Arc<dyn Tool>;
        builder = builder.tool_arc(t_handoff);
    }

    let harness = builder
        .build()
        .map_err(|e| format!("failed building browser CUA harness: {e}"))?;

    let mut prompt = format!("Goal: {goal}\nTarget node: {resolved_node_label}\nBackend: {}\n", active_backend.as_str());
    if let Some(url) = start_url {
        prompt.push_str(&format!("Starting URL: {url}\n"));
    }

    let run_res = harness.run(prompt).await;
    if let Some(client) = browseros_client {
        let _ = client.shutdown().await;
    }

    let out = run_res.map_err(|e| format!("browser CUA run failed: {e}"))?;
    let opened = handoff_opened.lock().await.clone();

    Ok(json!({
        "ok": true,
        "node_id": resolved_node_id,
        "node_label": resolved_node_label,
        "backend": active_backend.as_str(),
        "profile": profile,
        "cdp_port": managed_cdp_port,
        "display": managed_display,
        "browseros_tools": browseros_tool_count,
        "cua_driver_tools": cua_tool_count,
        "cdp_tools": cdp_tool_count,
        "turns": out.turns,
        "handoff_required": opened.is_some(),
        "handoff_session": opened,
        "fallback_notes": fallback_notes,
        "summary": out.final_message.content.trim(),
    }))
}

fn build_cdp_companion_tools(
    rt: AnvilRuntime,
    node_id: NodeId,
    profile: String,
) -> Vec<Arc<dyn Tool>> {
    let t_screenshot = {
        let rt = rt.clone();
        let node_id = node_id.clone();
        let profile = profile.clone();
        Arc::new(FnTool::new(
            ToolSpec::new(
                "cdp_screenshot",
                "Capture a live JPEG screenshot + current URL, page title, and viewport size from the managed Chromium browser on the target node.",
                json!({ "type": "object", "properties": {}, "additionalProperties": false }),
            ),
            move |_args, _ctx| {
                let rt = rt.clone();
                let node_id = node_id.clone();
                let profile = profile.clone();
                async move {
                    match rt
                        .call_browser_rpc_on_node(
                            Some(node_id.as_str()),
                            PeerBrowserRpcRequest::CaptureCdpFrame {
                                profile,
                                session_id: String::new(),
                            },
                        )
                        .await
                    {
                        Ok((_, _, PeerBrowserRpcResponse::Frame(frame))) => {
                            let summary = json!({
                                "url": frame.current_url,
                                "title": frame.page_title,
                                "width": frame.width,
                                "height": frame.height,
                            })
                            .to_string();
                            let mut out = ToolOutput::text(summary);
                            if !frame.image_base64.is_empty() {
                                out = out.with_metadata(
                                    META_IMAGE_DATA_URL,
                                    Value::String(format!(
                                        "data:{};base64,{}",
                                        frame.mime_type, frame.image_base64
                                    )),
                                );
                            }
                            Ok(out)
                        }
                        Ok((_, _, PeerBrowserRpcResponse::Error { message })) => {
                            Ok(ToolOutput::error(message))
                        }
                        Ok((_, _, other)) => Ok(ToolOutput::error(format!("{other:?}"))),
                        Err(err) => Ok(ToolOutput::error(err)),
                    }
                }
            },
        )) as Arc<dyn Tool>
    };

    let t_inspect = {
        let rt = rt.clone();
        let node_id = node_id.clone();
        let profile = profile.clone();
        Arc::new(FnTool::new(
            ToolSpec::new(
                "cdp_inspect_page",
                "Read current URL, page title, visible text excerpt, and clickable interactive element coordinates (x, y) from the managed Chromium browser.",
                json!({ "type": "object", "properties": {}, "additionalProperties": false }),
            ),
            move |_args, _ctx| {
                let rt = rt.clone();
                let node_id = node_id.clone();
                let profile = profile.clone();
                async move {
                    match rt
                        .call_browser_rpc_on_node(
                            Some(node_id.as_str()),
                            PeerBrowserRpcRequest::InspectCdpPage { profile },
                        )
                        .await
                    {
                        Ok((_, _, resp @ PeerBrowserRpcResponse::PageSummary { .. })) => {
                            Ok(ToolOutput::text(
                                serde_json::to_string_pretty(&resp).unwrap_or_else(|_| "{}".into()),
                            ))
                        }
                        Ok((_, _, PeerBrowserRpcResponse::Error { message })) => {
                            Ok(ToolOutput::error(message))
                        }
                        Ok((_, _, other)) => Ok(ToolOutput::error(format!("{other:?}"))),
                        Err(err) => Ok(ToolOutput::error(err)),
                    }
                }
            },
        )) as Arc<dyn Tool>
    };

    let t_navigate = {
        let rt = rt.clone();
        let node_id = node_id.clone();
        let profile = profile.clone();
        Arc::new(FnTool::new(
            ToolSpec::new(
                "cdp_navigate",
                "Navigate the managed Chromium tab to a URL and return the updated screenshot + page metadata.",
                json!({
                    "type": "object",
                    "properties": {
                        "url": { "type": "string", "description": "Target URL to navigate to." }
                    },
                    "required": ["url"],
                    "additionalProperties": false
                }),
            ),
            move |args, _ctx| {
                let rt = rt.clone();
                let node_id = node_id.clone();
                let profile = profile.clone();
                async move {
                    let url = args
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if url.is_empty() {
                        return Ok(ToolOutput::error("missing required argument 'url'"));
                    }
                    dispatch_cdp_tool_input(rt, node_id, profile, BrowserHandoffInput::Navigate { url }).await
                }
            },
        )) as Arc<dyn Tool>
    };

    let t_input = {
        Arc::new(FnTool::new(
            ToolSpec::new(
                "cdp_input",
                "Perform a mouse/keyboard/browser input (`click`, `double_click`, `right_click`, `scroll`, `type_text`, `key_press`, `back`, `forward`, `reload`) on the managed Chromium page and return the updated screenshot.",
                json!({
                    "type": "object",
                    "properties": {
                        "action": {
                            "type": "string",
                            "enum": ["click", "double_click", "right_click", "scroll", "type_text", "key_press", "back", "forward", "reload"]
                        },
                        "x": { "type": ["number", "null"] },
                        "y": { "type": ["number", "null"] },
                        "delta_x": { "type": ["number", "null"] },
                        "delta_y": { "type": ["number", "null"] },
                        "text": { "type": ["string", "null"] },
                        "key": { "type": ["string", "null"] }
                    },
                    "required": ["action"],
                    "additionalProperties": false
                }),
            ),
            move |args, _ctx| {
                let rt = rt.clone();
                let node_id = node_id.clone();
                let profile = profile.clone();
                async move {
                    let action = args.get("action").and_then(Value::as_str).unwrap_or("");
                    let x = args.get("x").and_then(Value::as_f64).unwrap_or(0.0);
                    let y = args.get("y").and_then(Value::as_f64).unwrap_or(0.0);
                    let input = match action {
                        "click" => BrowserHandoffInput::Click { x, y },
                        "double_click" => BrowserHandoffInput::DoubleClick { x, y },
                        "right_click" => BrowserHandoffInput::RightClick { x, y },
                        "scroll" => BrowserHandoffInput::Scroll {
                            x,
                            y,
                            delta_x: args.get("delta_x").and_then(Value::as_f64).unwrap_or(0.0),
                            delta_y: args.get("delta_y").and_then(Value::as_f64).unwrap_or(400.0),
                        },
                        "type_text" => BrowserHandoffInput::TypeText {
                            text: args
                                .get("text")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                        },
                        "key_press" => BrowserHandoffInput::KeyPress {
                            key: args
                                .get("key")
                                .and_then(Value::as_str)
                                .unwrap_or("Enter")
                                .to_string(),
                        },
                        "back" => BrowserHandoffInput::Back,
                        "forward" => BrowserHandoffInput::Forward,
                        "reload" => BrowserHandoffInput::Reload,
                        other => {
                            return Ok(ToolOutput::error(format!("unsupported cdp_input action '{other}'")));
                        }
                    };
                    dispatch_cdp_tool_input(rt, node_id, profile, input).await
                }
            },
        )) as Arc<dyn Tool>
    };

    vec![t_screenshot, t_inspect, t_navigate, t_input]
}

async fn dispatch_cdp_tool_input(
    rt: AnvilRuntime,
    node_id: NodeId,
    profile: String,
    input: BrowserHandoffInput,
) -> harness::Result<ToolOutput> {
    match rt
        .call_browser_rpc_on_node(
            Some(node_id.as_str()),
            PeerBrowserRpcRequest::DispatchCdpInput {
                profile,
                session_id: String::new(),
                input,
            },
        )
        .await
    {
        Ok((_, _, PeerBrowserRpcResponse::Frame(frame))) => {
            let summary = json!({
                "url": frame.current_url,
                "title": frame.page_title,
                "width": frame.width,
                "height": frame.height,
            })
            .to_string();
            let mut out = ToolOutput::text(summary);
            if !frame.image_base64.is_empty() {
                out = out.with_metadata(
                    META_IMAGE_DATA_URL,
                    Value::String(format!("data:{};base64,{}", frame.mime_type, frame.image_base64)),
                );
            }
            Ok(out)
        }
        Ok((_, _, PeerBrowserRpcResponse::Error { message })) => Ok(ToolOutput::error(message)),
        Ok((_, _, other)) => Ok(ToolOutput::error(format!("{other:?}"))),
        Err(err) => Ok(ToolOutput::error(err)),
    }
}

#[async_trait]
impl<M: Model + Clone + 'static> SystemOpsAgent for HarnessSystemOpsAgent<M> {
    fn model_name(&self) -> Option<&str> {
        self.models.fallback_model_name()
    }

    fn resolved_model_name(&self) -> Option<String> {
        self.models.effective_model_name(SLOT_SYSTEM_OPS)
    }

    async fn handle(
        &self,
        req: SystemOpsRequest,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> CategorizerResult<SystemOpsOutput> {
        let tool_calls_executed = Arc::new(AtomicUsize::new(0));
        let hook = FactoryToolCapabilityHook::new(
            "anvil-system-ops-capability-hook",
            HarnessFactoryId::SystemOps.as_str(),
            req.call_id.clone(),
            events.cloned(),
        )
        .with_counter(Arc::clone(&tool_calls_executed));

        let ops_composed = compose_project_contexts(
            &self.runtime.registry(),
            None,
            &[],
            &[],
            CompositionRole::SystemOps,
            None,
        )
        .await;
        let base_ops_prompt = self
            .runtime
            .resolve_live_prompt("system_ops", SYSTEM_OPS_SYSTEM_PROMPT);
        let ops_system_prompt = if ops_composed.prompt_markdown.is_empty() {
            base_ops_prompt
        } else {
            format!("{base_ops_prompt}\n\n{}", ops_composed.prompt_markdown)
        };

        let active_model = self.models.resolve_slot(SLOT_SYSTEM_OPS);
        let fallback_name = active_model.name().trim().to_string();
        let cached_hook = anvil_categorizer::CachedTokensHook::new("anvil:building:system_ops");
        let cached_counter = cached_hook.counter();
        let mut builder = Harness::builder(active_model)
            .system_prompt(ops_system_prompt)
            .hook(cached_hook)
            .hook(hook)
            .max_turns(SYSTEM_OPS_MAX_TURNS)
            .tool_timeout(Some(Duration::from_secs(300)));
        for tool in self.build_tools(req.project_id.clone()) {
            builder = builder.tool_arc(tool);
        }
        let harness = builder
            .build()
            .map_err(CategorizerError::Harness)?;

        let mut prompt = String::new();
        prompt.push_str("## Live Cluster & Workspace Overview\n");
        prompt.push_str(&req.global_context.render_for_prompt());
        prompt.push('\n');
        if !req.history_tail.is_empty() {
            prompt.push_str("## Recent Conversation\n");
            for m in req.history_tail.iter().rev().take(6).rev() {
                prompt.push_str(&format!("- [{}] {}\n", m.sender, m.content));
            }
            prompt.push('\n');
        }
        prompt.push_str(&format!(
            "## Incoming System Ops Request (topic=`{}`)\n{}\n",
            req.topic, req.directive
        ));

        let out = harness
            .run(prompt)
            .await
            .map_err(CategorizerError::Harness)?;

        let model = response_model(&out.final_message)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| (!fallback_name.is_empty()).then_some(fallback_name));

        let cached_input_tokens = cached_counter
            .load(Ordering::SeqCst)
            .min(out.usage.input_tokens);
        Ok(SystemOpsOutput {
            content: out.final_message.content.trim().to_string(),
            model,
            input_tokens: out.usage.input_tokens,
            output_tokens: out.usage.output_tokens,
            cached_input_tokens,
            tool_calls_executed: tool_calls_executed.load(Ordering::SeqCst),
        })
    }
}
