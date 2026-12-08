//! System Ops & Cluster primitive agent gate (`lane_ops`, `HarnessFactoryId::SystemOps`).
//!
//! Handles chat messages regarding Anvil Agents internal configurations, daemon/mesh debugging,
//! diagnosing & connecting other peer nodes (e.g. Arch Linux, macOS for iOS builds, WSL),
//! managing node capability tags, and evaluating smooth capability-aware node placement.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anvil_categorizer::{
    CategorizerError, CategorizerEvent, ClusterContextProvider, Result as CategorizerResult,
    SystemOpsAgent, SystemOpsOutput, SystemOpsRequest,
};
use anvil_messages::BurstConfig;
use anvil_projects::{
    ClusterNodeSummary, HarnessKind, NodePlacementDecision, WorkerId, resolve_node_placement,
};
use anvil_protocol::{
    NodeId, NodePlatform, OpsCallerPrincipal, OpsCodeExecRequest, OpsCodeLanguage,
    OpsCodeNodeResult, PeerOpsWsServerFrame,
};
use anvil_tools::{CapabilityKind, HarnessFactoryId, SystemOpsTool};
use async_trait::async_trait;
use harness::openai::response_model;
use harness::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc, watch};

use crate::runtime::AnvilRuntime;

const SYSTEM_OPS_MAX_TURNS: usize = 20;

const SYSTEM_OPS_SYSTEM_PROMPT: &str = r#"You are Anvil Agents' System Ops & Cluster Agent (`OPS` primitive gate).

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
5. Delegated Project Manager Ops Packets (Autonomous Environment & Node Prep):
   - Requests may be delegated internally by a Project Manager AI (`[Delegated from Project Manager: <project_id>]`, e.g. `hazy-trade` needing `archlinux` prepared to build/test a project) instead of interrupting the human user.
   - When handling a PM-delegated packet: inspect the target node (`inspect_cluster_nodes` + 1 batched `run_ops_code` diagnostic script), diagnose what is missing or broken (toolchains like `cargo`/`rustc`/`python`/`node`/`git`, `PATH`, packages, permissions, peer connection, AND builder CLI availability + auth status such as `codex login status` vs `pi` auth!), fix/install safe non-destructive local dev prerequisites when feasible on the target machine, verify readiness with a concrete check command, and return a crisp report starting with `READY:` (including verified tool paths/versions AND which coding harness — e.g. `codex` or `pi` — is both installed AND authenticated to run immediately!) or `MANUAL_BLOCKER:` (only if something genuinely requires human credentials, missing hardware like macOS for iOS builds, or destructive confirmation). Always leave your final turn to emit that concise report!
6. Internal Runtime Configuration & Capabilities:
   - Use `inspect_runtime_config` / `update_runtime_config` for burst windows, checkpoint intervals, ops code policy/interpreters, and harness session persistence.
   - Use `manage_node_capabilities` to add/remove capability tags on this node or test which node auto-matches a workload.
7. Be concise, concrete, and honest: report exact findings, tool results, and next steps in crisp plain prose (with short copy-paste commands only when helpful)."#;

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
}

/// Real [`harness::Hook`] observing every `SystemOpsTool` execution so Iso Studio's
/// `ftool_deck_system_ops` Tool Board lights up 1-to-1 with live runtime tool calls.
struct SystemOpsCapabilityHook {
    call_id: String,
    events: Option<broadcast::Sender<CategorizerEvent>>,
    tool_calls_executed: Arc<AtomicUsize>,
}

#[async_trait]
impl Hook for SystemOpsCapabilityHook {
    fn name(&self) -> &str {
        "anvil-system-ops-capability-hook"
    }

    async fn before_tool(
        &self,
        call: &mut ToolCall,
        _ctx: &RunContext,
    ) -> harness::Result<ToolHookAction> {
        if let Some(ref tx) = self.events {
            let clipped: String = call.arguments.to_string().chars().take(120).collect();
            let _ = tx.send(CategorizerEvent::FactoryCapabilityStarted {
                factory_id: HarnessFactoryId::SystemOps.as_str().to_string(),
                call_id: self.call_id.clone(),
                invocation_id: call.id.clone(),
                capability_name: call.name.clone(),
                capability_kind: match CapabilityKind::Tool {
                    CapabilityKind::Tool => "tool".to_string(),
                    CapabilityKind::Hook => "hook".to_string(),
                    CapabilityKind::Contract => "contract".to_string(),
                },
                arguments_summary: clipped,
            });
        }
        Ok(ToolHookAction::Continue)
    }

    async fn after_tool(
        &self,
        call: &ToolCall,
        output: &mut ToolOutput,
        _ctx: &RunContext,
    ) -> harness::Result<HookAction> {
        self.tool_calls_executed.fetch_add(1, Ordering::SeqCst);
        if let Some(ref tx) = self.events {
            let clipped: String = output.content.chars().take(140).collect();
            let _ = tx.send(CategorizerEvent::FactoryCapabilityCompleted {
                factory_id: HarnessFactoryId::SystemOps.as_str().to_string(),
                call_id: self.call_id.clone(),
                invocation_id: call.id.clone(),
                capability_name: call.name.clone(),
                capability_kind: "tool".to_string(),
                success: !output.is_error,
                result_summary: clipped,
            });
        }
        Ok(HookAction::Continue)
    }
}

/// Real tool-calling System Ops & Cluster agent built directly on bare [`harness::Harness`].
pub struct HarnessSystemOpsAgent<M: Model + Clone + 'static> {
    model: M,
    runtime: AnvilRuntime,
}

impl<M: Model + Clone + 'static> HarnessSystemOpsAgent<M> {
    pub fn new(model: M, runtime: AnvilRuntime) -> Self {
        Self { model, runtime }
    }

    fn build_tools(&self) -> Vec<Arc<dyn Tool>> {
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
                        let payload = json!({
                            "node": health.node,
                            "role": health.role,
                            "platform": health.platform,
                            "data_dir": rt.data_dir().map(|p| p.display().to_string()),
                            "default_peer_port": rt.default_peer_port(),
                            "cluster_token_configured": rt.has_cluster_token(),
                            "ops_code_policy": ops_policy,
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
                            "codex_persist_external_sessions": { "type": ["boolean", "null"], "description": "Whether Codex persists Anvil-managed sessions into external Codex history." }
                        },
                        "additionalProperties": false
                    }),
                ),
                move |args, _ctx| {
                    let rt = rt.clone();
                    async move {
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

                        if args.get("quiet_window_ms").and_then(Value::as_u64).is_some()
                            || args.get("max_window_ms").and_then(Value::as_u64).is_some()
                            || args.get("max_messages").and_then(Value::as_u64).is_some()
                            || chk_secs.is_some()
                        {
                            let next_cfg = BurstConfig {
                                quiet_window: Duration::from_millis(q_ms),
                                max_window: Duration::from_millis(m_ms),
                                max_messages: max_msgs,
                            };
                            match rt.update_burst_config(next_cfg, chk_secs).await {
                                Ok((saved, saved_chk)) => {
                                    updates.push(format!(
                                        "burst(quiet={}ms, max={}ms, cap={}), checkpoint={}s",
                                        saved.quiet_window.as_millis(),
                                        saved.max_window.as_millis(),
                                        saved.max_messages,
                                        saved_chk
                                    ));
                                }
                                Err(err) => return Ok(ToolOutput::error(err.to_string())),
                            }
                        }

                        if let Some(persist) = args
                            .get("codex_persist_external_sessions")
                            .and_then(Value::as_bool)
                        {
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
                                    updates.push(format!(
                                        "codex_persist_external_sessions={persist}"
                                    ));
                                }
                                Ok(false) => {
                                    return Ok(ToolOutput::error(
                                        "codex adapter does not support toggling external session persistence",
                                    ));
                                }
                                Err(err) => return Ok(ToolOutput::error(err.to_string())),
                            }
                        }

                        if updates.is_empty() {
                            return Ok(ToolOutput::text(
                                json!({ "updated": false, "note": "No configuration fields were supplied." }).to_string(),
                            ));
                        }
                        Ok(ToolOutput::text(
                            json!({ "updated": true, "changes": updates }).to_string(),
                        ))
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
                        let placement = args
                            .get("evaluate_workload")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(|hint| {
                                let explicit = args
                                    .get("explicit_target")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty());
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
        ]
    }
}

#[async_trait]
impl<M: Model + Clone + 'static> SystemOpsAgent for HarnessSystemOpsAgent<M> {
    fn model_name(&self) -> Option<&str> {
        let name = self.model.name().trim();
        if name.is_empty() { None } else { Some(name) }
    }

    async fn handle(
        &self,
        req: SystemOpsRequest,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> CategorizerResult<SystemOpsOutput> {
        let tool_calls_executed = Arc::new(AtomicUsize::new(0));
        let hook = SystemOpsCapabilityHook {
            call_id: req.call_id.clone(),
            events: events.cloned(),
            tool_calls_executed: Arc::clone(&tool_calls_executed),
        };

        let mut builder = Harness::builder(self.model.clone())
            .system_prompt(SYSTEM_OPS_SYSTEM_PROMPT)
            .hook(hook)
            .max_turns(SYSTEM_OPS_MAX_TURNS)
            .tool_timeout(Some(Duration::from_secs(300)));
        for tool in self.build_tools() {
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
            .or_else(|| self.model_name())
            .map(str::to_string);

        Ok(SystemOpsOutput {
            content: out.final_message.content.trim().to_string(),
            model,
            input_tokens: out.usage.input_tokens,
            output_tokens: out.usage.output_tokens,
            tool_calls_executed: tool_calls_executed.load(Ordering::SeqCst),
        })
    }
}
