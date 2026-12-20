//! Remote Machine Worker transport (`RemotePeerWorkerAdapter` + `/v1/peer/worker/rpc` & `/v1/peer/worker/ws`).
//!
//! Lets the elected Leader's Project Manager AI execute any [`WorkerHarnessAdapter`] operation
//! transparently against a remote `anvil-agentd` peer host (e.g., an Arch Linux workstation or
//! remote server) while streaming canonical builder events (`ToolStarted`, `ToolFinished`,
//! `PlanUpdated`, `AgentSettled`) and verbatim `RawHarnessEmit` records back over WebSocket.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use anvil_projects::{HarnessKind, ProjectId, TrackedThread, WorkerId, WorkspaceBinding};
use anvil_runtime::AnvilRuntime;
use anvil_workers::{
    BuilderLaunchScope, BuilderUserInputResolution, CanonicalThreadEvent, DispatchMode,
    ExternalSessionSummary, HarnessCapabilities, REMOTE_SCRATCH_PREFIX, RawHarnessEmit,
    Result as WorkerResult, ThreadSnapshot, WorkerError, WorkerHarnessAdapter,
    WorkspaceCheckResult, WorkspaceEvidence,
};
use async_trait::async_trait;
use axum::extract::ws::{Message as AxumWsMessage, WebSocket as AxumWebSocket};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{RwLock, broadcast};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tracing::{debug, warn};

use crate::peer_mesh::{CLUSTER_TOKEN_HEADER, LEADER_ID_HEADER, LEADER_TERM_HEADER};

/// Typed RPC envelope sent from Leader (`RemotePeerWorkerAdapter`) to a remote peer's
/// `POST /v1/peer/worker/rpc` endpoint.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PeerWorkerRpcRequest {
    Capabilities {
        harness: HarnessKind,
    },
    SetPersistExternalSessions {
        harness: HarnessKind,
        persist: bool,
    },
    VerifyWorkspace {
        harness: HarnessKind,
        path: String,
    },
    InspectWorkspaceDiff {
        harness: HarnessKind,
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        baseline_commit: Option<String>,
    },
    InitGitWorkspace {
        harness: HarnessKind,
        path: String,
    },
    SyncStackContract {
        harness: HarnessKind,
        project_id: ProjectId,
        contract_markdown: String,
    },
    ConfigureLaunchScope {
        harness: HarnessKind,
        project_id: ProjectId,
        scope: BuilderLaunchScope,
    },
    ConsultSideThread {
        harness: HarnessKind,
        binding: WorkspaceBinding,
        model: String,
        question: String,
    },
    RunEphemeralSpecialist {
        harness: HarnessKind,
        binding: WorkspaceBinding,
        spec: anvil_workers::EphemeralHarnessRunSpec,
    },
    DiscoverExternalSessions {
        harness: HarnessKind,
        project_id: ProjectId,
        binding: WorkspaceBinding,
        max_sessions: usize,
    },
    EnsureManagedThread {
        harness: HarnessKind,
        project_id: ProjectId,
        binding: WorkspaceBinding,
        model: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        launch_scope: Option<BuilderLaunchScope>,
    },
    Dispatch {
        harness: HarnessKind,
        project_id: ProjectId,
        mode: DispatchMode,
        message: String,
    },
    RespondToUserInput {
        harness: HarnessKind,
        project_id: ProjectId,
        request_id: String,
        resolution: BuilderUserInputResolution,
    },
    Abort {
        harness: HarnessKind,
        project_id: ProjectId,
    },
    ClearQueue {
        harness: HarnessKind,
        project_id: ProjectId,
    },
    ThreadSnapshot {
        harness: HarnessKind,
        project_id: ProjectId,
    },
    TakeDeltaSinceLastCheck {
        harness: HarnessKind,
        project_id: ProjectId,
    },
    ShutdownProject {
        harness: HarnessKind,
        project_id: ProjectId,
    },
    /// Enumerate all live running managed builder thread snapshots on this peer (AA-003 / AA-004).
    ListRunningProcesses,
}

impl PeerWorkerRpcRequest {
    /// Returns true for execution/mutation operations that MUST be fenced by active leader term & ID (AA-003).
    pub fn is_mutating_exec(&self) -> bool {
        matches!(
            self,
            Self::SetPersistExternalSessions { .. }
                | Self::InitGitWorkspace { .. }
                | Self::SyncStackContract { .. }
                | Self::ConfigureLaunchScope { .. }
                | Self::EnsureManagedThread { .. }
                | Self::Dispatch { .. }
                | Self::RespondToUserInput { .. }
                | Self::Abort { .. }
                | Self::ClearQueue { .. }
                | Self::ShutdownProject { .. }
        )
    }
}

/// JSON response returned by `POST /v1/peer/worker/rpc`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerWorkerRpcResponse {
    pub ok: bool,
    #[serde(default)]
    pub payload: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl PeerWorkerRpcResponse {
    fn ok_val<T: Serialize>(v: T) -> Self {
        match serde_json::to_value(v) {
            Ok(payload) => Self {
                ok: true,
                payload,
                error: None,
            },
            Err(e) => Self::err(format!("serialize worker rpc payload failed: {e}")),
        }
    }

    fn err(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            payload: Value::Null,
            error: Some(msg.into()),
        }
    }
}

/// Live builder telemetry frame streamed from a remote worker peer over `GET /v1/peer/worker/ws`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "stream", rename_all = "snake_case")]
pub enum PeerWorkerEventFrame {
    Canonical { event: CanonicalThreadEvent },
    Raw { event: RawHarnessEmit },
}

/// Execute one [`PeerWorkerRpcRequest`] on this peer host's local [`anvil_workers::WorkerRegistry`],
/// tagging returned records with this peer's persistent `NodeId` so the Leader tracks host ownership accurately.
pub async fn execute_peer_worker_rpc(
    runtime: &AnvilRuntime,
    req: PeerWorkerRpcRequest,
) -> PeerWorkerRpcResponse {
    let local_wid = WorkerId::local();
    let self_wid = WorkerId::new(runtime.identity().node_id.as_str());
    let workers = runtime.workers();

    match req {
        PeerWorkerRpcRequest::Capabilities { harness } => {
            match workers.adapter_for(&local_wid, harness).await {
                Ok(adapter) => PeerWorkerRpcResponse::ok_val(adapter.capabilities()),
                Err(e) => PeerWorkerRpcResponse::err(e.to_string()),
            }
        }
        PeerWorkerRpcRequest::SetPersistExternalSessions { harness, persist } => {
            match workers
                .set_persist_external_sessions(&local_wid, harness, persist)
                .await
            {
                Ok(supported) => PeerWorkerRpcResponse::ok_val(supported),
                Err(e) => PeerWorkerRpcResponse::err(e.to_string()),
            }
        }
        PeerWorkerRpcRequest::VerifyWorkspace { harness, path } => {
            let safe_path = match runtime.enforce_sandbox_path_if_enabled(&path) {
                Ok(p) => p,
                Err(e) => return PeerWorkerRpcResponse::err(e),
            };
            match workers.verify_workspace(&local_wid, harness, &safe_path).await {
                Ok(res) => PeerWorkerRpcResponse::ok_val(res),
                Err(e) => PeerWorkerRpcResponse::err(e.to_string()),
            }
        }
        PeerWorkerRpcRequest::InspectWorkspaceDiff {
            harness,
            path,
            baseline_commit,
        } => {
            let safe_path = match runtime.enforce_sandbox_path_if_enabled(&path) {
                Ok(p) => p,
                Err(e) => return PeerWorkerRpcResponse::err(e),
            };
            match workers
                .inspect_workspace_diff_with_baseline(
                    &local_wid,
                    harness,
                    &safe_path,
                    baseline_commit.as_deref(),
                )
                .await
            {
                Ok(ev) => PeerWorkerRpcResponse::ok_val(ev),
                Err(e) => PeerWorkerRpcResponse::err(e.to_string()),
            }
        }
        PeerWorkerRpcRequest::InitGitWorkspace { harness, path } => {
            let trimmed = path.trim();
            let candidate_path = if trimmed.is_empty() {
                workers.scratch_workspace_path(&ProjectId::new("scratch"))
            } else if let Some(slug) = trimmed.strip_prefix(REMOTE_SCRATCH_PREFIX) {
                workers.scratch_workspace_path(&ProjectId::new(slug.trim()))
            } else {
                trimmed.to_string()
            };
            let resolved_path = match runtime.enforce_sandbox_path_if_enabled(&candidate_path) {
                Ok(p) => p,
                Err(e) => return PeerWorkerRpcResponse::err(e),
            };
            match workers
                .init_git_workspace(&local_wid, harness, &resolved_path)
                .await
            {
                Ok(mut binding) => {
                    binding.worker_id = self_wid;
                    PeerWorkerRpcResponse::ok_val(binding)
                }
                Err(e) => PeerWorkerRpcResponse::err(e.to_string()),
            }
        }
        PeerWorkerRpcRequest::SyncStackContract {
            harness,
            project_id,
            contract_markdown,
        } => {
            match workers
                .sync_stack_contract(&project_id, &local_wid, harness, &contract_markdown)
                .await
            {
                Ok(()) => PeerWorkerRpcResponse::ok_val(true),
                Err(e) => PeerWorkerRpcResponse::err(e.to_string()),
            }
        }
        PeerWorkerRpcRequest::ConfigureLaunchScope {
            harness,
            project_id,
            scope,
        } => {
            match workers
                .configure_launch_scope(&project_id, &local_wid, harness, scope)
                .await
            {
                Ok(()) => PeerWorkerRpcResponse::ok_val(true),
                Err(e) => PeerWorkerRpcResponse::err(e.to_string()),
            }
        }
        PeerWorkerRpcRequest::ConsultSideThread {
            harness,
            mut binding,
            model,
            question,
        } => {
            binding.path = match runtime.enforce_sandbox_path_if_enabled(&binding.path) {
                Ok(p) => p,
                Err(e) => return PeerWorkerRpcResponse::err(e),
            };
            binding.worker_id = local_wid;
            match workers
                .consult_side_thread(&binding, harness, &model, &question)
                .await
            {
                Ok(ans) => PeerWorkerRpcResponse::ok_val(ans),
                Err(e) => PeerWorkerRpcResponse::err(e.to_string()),
            }
        }
        PeerWorkerRpcRequest::RunEphemeralSpecialist {
            harness,
            mut binding,
            spec,
        } => {
            binding.path = match runtime.enforce_sandbox_path_if_enabled(&binding.path) {
                Ok(p) => p,
                Err(e) => return PeerWorkerRpcResponse::err(e),
            };
            binding.worker_id = local_wid;
            match workers
                .run_ephemeral_specialist(&binding, harness, &spec)
                .await
            {
                Ok(out) => PeerWorkerRpcResponse::ok_val(out),
                Err(e) => PeerWorkerRpcResponse::err(e.to_string()),
            }
        }
        PeerWorkerRpcRequest::DiscoverExternalSessions {
            harness,
            project_id,
            mut binding,
            max_sessions,
        } => {
            binding.path = match runtime.enforce_sandbox_path_if_enabled(&binding.path) {
                Ok(p) => p,
                Err(e) => return PeerWorkerRpcResponse::err(e),
            };
            binding.worker_id = local_wid;
            match workers
                .discover_external_sessions(&project_id, &binding, harness, max_sessions)
                .await
            {
                Ok(mut list) => {
                    for s in &mut list {
                        s.worker_id = self_wid.clone();
                    }
                    PeerWorkerRpcResponse::ok_val(list)
                }
                Err(e) => PeerWorkerRpcResponse::err(e.to_string()),
            }
        }
        PeerWorkerRpcRequest::EnsureManagedThread {
            harness,
            project_id,
            mut binding,
            model,
            launch_scope,
        } => {
            binding.path = match runtime.enforce_sandbox_path_if_enabled(&binding.path) {
                Ok(p) => p,
                Err(e) => return PeerWorkerRpcResponse::err(e),
            };
            binding.worker_id = local_wid.clone();
            if let Some(scope) = launch_scope
                && let Err(e) = workers
                    .configure_launch_scope(&project_id, &local_wid, harness, scope)
                    .await
            {
                return PeerWorkerRpcResponse::err(format!(
                    "remote worker '{}' refused launch permissions: {e}",
                    self_wid
                ));
            }
            match workers
                .ensure_managed_thread(&project_id, &binding, harness, &model)
                .await
            {
                Ok(mut tracked) => {
                    tracked.worker_id = self_wid.clone();
                    if let Some(ref mut perms) = tracked.effective_permissions {
                        perms.enforced_by_worker_id = self_wid.to_string();
                    }
                    // AA-004: Persist managed thread row on executing node so DB stays synced.
                    let _ = runtime.registry().store().upsert_thread(&tracked).await;
                    PeerWorkerRpcResponse::ok_val(tracked)
                }
                Err(e) => PeerWorkerRpcResponse::err(e.to_string()),
            }
        }
        PeerWorkerRpcRequest::Dispatch {
            harness,
            project_id,
            mode,
            message,
        } => {
            match workers
                .dispatch(&project_id, &local_wid, harness, mode, &message)
                .await
            {
                Ok(status) => {
                    // AA-004: Immediately persist Busy status on the executing node!
                    let mut thread = match workers.thread_snapshot(&project_id, &local_wid, harness).await.ok().flatten() {
                        Some(snap) => {
                            let mut t = TrackedThread::new_managed(
                                snap.thread_id,
                                project_id.clone(),
                                self_wid.clone(),
                                snap.harness_kind,
                                snap.session_ref,
                                snap.model,
                            );
                            t.requested_model = snap.requested_model;
                            t.effective_permissions = snap.effective_permissions;
                            t.rolling_summary = snap.rolling_summary;
                            t.active_turn_id = snap.active_turn_id;
                            t.provider_backoff = snap.provider_backoff;
                            t
                        }
                        None => runtime
                            .registry()
                            .store()
                            .list_threads(&project_id)
                            .await
                            .ok()
                            .and_then(|list| {
                                list.into_iter().find(|t| {
                                    t.harness_kind == harness
                                        && (t.worker_id == self_wid || t.worker_id.is_local())
                                })
                            })
                            .unwrap_or_else(|| {
                                TrackedThread::new_managed(
                                    format!("remote-{}-{}", harness.as_str(), project_id),
                                    project_id.clone(),
                                    self_wid.clone(),
                                    harness,
                                    "",
                                    String::new(),
                                )
                            }),
                    };
                    thread.worker_id = self_wid.clone();
                    thread.status = if thread.provider_backoff.is_some() {
                        anvil_projects::ThreadStatus::Waiting
                    } else {
                        anvil_projects::ThreadStatus::Busy
                    };
                    thread.updated_at = chrono::Utc::now();
                    let _ = runtime.registry().store().upsert_thread(&thread).await;
                    PeerWorkerRpcResponse::ok_val(status)
                }
                Err(e) => PeerWorkerRpcResponse::err(e.to_string()),
            }
        }
        PeerWorkerRpcRequest::RespondToUserInput {
            harness,
            project_id,
            request_id,
            resolution,
        } => {
            match workers
                .respond_to_user_input(&project_id, &local_wid, harness, &request_id, resolution)
                .await
            {
                Ok(()) => PeerWorkerRpcResponse::ok_val(true),
                Err(e) => PeerWorkerRpcResponse::err(e.to_string()),
            }
        }
        PeerWorkerRpcRequest::Abort {
            harness,
            project_id,
        } => match workers.abort(&project_id, &local_wid, harness).await {
            Ok(()) => {
                clear_local_thread_busy(runtime, &project_id, &self_wid, harness).await;
                PeerWorkerRpcResponse::ok_val(true)
            }
            Err(e) => {
                clear_local_thread_busy(runtime, &project_id, &self_wid, harness).await;
                PeerWorkerRpcResponse::err(e.to_string())
            }
        },
        PeerWorkerRpcRequest::ClearQueue {
            harness,
            project_id,
        } => match workers.adapter_for(&local_wid, harness).await {
            Ok(adapter) => match adapter.clear_queue(&project_id).await {
                Ok(()) => PeerWorkerRpcResponse::ok_val(true),
                Err(e) => PeerWorkerRpcResponse::err(e.to_string()),
            },
            Err(e) => PeerWorkerRpcResponse::err(e.to_string()),
        },
        PeerWorkerRpcRequest::ThreadSnapshot {
            harness,
            project_id,
        } => match workers.thread_snapshot(&project_id, &local_wid, harness).await {
            Ok(mut opt) => {
                if let Some(ref mut snap) = opt {
                    snap.worker_id = self_wid;
                }
                PeerWorkerRpcResponse::ok_val(opt)
            }
            Err(e) => PeerWorkerRpcResponse::err(e.to_string()),
        },
        PeerWorkerRpcRequest::TakeDeltaSinceLastCheck {
            harness,
            project_id,
        } => {
            match workers
                .take_delta_since_last_check(&project_id, &local_wid, harness)
                .await
            {
                Ok(mut opt) => {
                    if let Some((_, ref mut snap)) = opt {
                        snap.worker_id = self_wid;
                    }
                    PeerWorkerRpcResponse::ok_val(opt)
                }
                Err(e) => PeerWorkerRpcResponse::err(e.to_string()),
            }
        }
        PeerWorkerRpcRequest::ShutdownProject {
            harness,
            project_id,
        } => match workers.adapter_for(&local_wid, harness).await {
            Ok(adapter) => match adapter.shutdown_project(&project_id).await {
                Ok(()) => {
                    clear_local_thread_busy(runtime, &project_id, &self_wid, harness).await;
                    PeerWorkerRpcResponse::ok_val(true)
                }
                Err(e) => PeerWorkerRpcResponse::err(e.to_string()),
            },
            Err(e) => PeerWorkerRpcResponse::err(e.to_string()),
        },
        PeerWorkerRpcRequest::ListRunningProcesses => {
            let mut snaps = workers.list_local_active_snapshots().await;
            for snap in &mut snaps {
                snap.worker_id = self_wid.clone();
            }
            PeerWorkerRpcResponse::ok_val(snaps)
        }
    }
}

async fn clear_local_thread_busy(
    runtime: &AnvilRuntime,
    project_id: &ProjectId,
    self_wid: &WorkerId,
    harness: HarnessKind,
) {
    if let Ok(threads) = runtime.registry().store().list_threads(project_id).await {
        for mut t in threads {
            if t.harness_kind == harness
                && (t.worker_id == *self_wid || t.worker_id.is_local())
                && t.status.is_active_turn()
            {
                t.worker_id = self_wid.clone();
                t.status = anvil_projects::ThreadStatus::Idle;
                t.active_tool = None;
                t.active_turn_id = None;
                t.provider_backoff = None;
                t.updated_at = chrono::Utc::now();
                let _ = runtime.registry().store().upsert_thread(&t).await;
            }
        }
    }
}

/// Serve live `CanonicalThreadEvent` + `RawHarnessEmit` frames from this peer host's local
/// builder harnesses over `GET /v1/peer/worker/ws`.
pub async fn serve_peer_worker_events_ws(runtime: AnvilRuntime, mut socket: AxumWebSocket) {
    let self_wid = WorkerId::new(runtime.identity().node_id.as_str());
    let mut canonical_rx = runtime.workers().subscribe_local();
    let mut raw_rx = runtime.workers().subscribe_local_raw();

    // ANV-30 / ANV-33: On WS connect/reconnect, immediately replay active live turn and provider
    // backoff states so the leader recovers any Waiting/Busy transition missed while disconnected.
    for snap in runtime.workers().list_local_active_snapshots().await {
        if !snap.is_busy {
            continue;
        }
        let catchup_ev = if let Some(backoff) = snap.provider_backoff {
            CanonicalThreadEvent::ProviderBackoff {
                project_id: snap.project_id,
                thread_id: snap.thread_id,
                backoff,
            }
        } else {
            CanonicalThreadEvent::TurnStarted {
                project_id: snap.project_id,
                thread_id: snap.thread_id,
            }
        };
        let frame = PeerWorkerEventFrame::Canonical { event: catchup_ev };
        if let Ok(txt) = serde_json::to_string(&frame) {
            if socket.send(AxumWsMessage::Text(txt.into())).await.is_err() {
                return;
            }
        }
    }

    loop {
        tokio::select! {
            res = canonical_rx.recv() => {
                match res {
                    Ok(mut ev) => {
                        match &mut ev {
                            CanonicalThreadEvent::ThreadStarted { worker_id, .. }
                            | CanonicalThreadEvent::TokenUsageReported { worker_id, .. }
                            | CanonicalThreadEvent::UserInputRequested { worker_id, .. } => {
                                *worker_id = self_wid.clone();
                            }
                            _ => {}
                        }
                        let frame = PeerWorkerEventFrame::Canonical { event: ev };
                        let Ok(txt) = serde_json::to_string(&frame) else { continue };
                        if socket.send(AxumWsMessage::Text(txt.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            res = raw_rx.recv() => {
                match res {
                    Ok(mut ev) => {
                        ev.worker_id = self_wid.clone();
                        let frame = PeerWorkerEventFrame::Raw { event: ev };
                        let Ok(txt) = serde_json::to_string(&frame) else { continue };
                        if socket.send(AxumWsMessage::Text(txt.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(AxumWsMessage::Close(_))) | None => break,
                    Some(Ok(AxumWsMessage::Ping(p))) => {
                        if socket.send(AxumWsMessage::Pong(p)).await.is_err() {
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Shared reconnecting WebSocket event relay for one remote peer host (avoids N duplicate streams
/// when registering multiple harnesses like `pi`, `codex`, `claude`, `agy` for the same peer).
pub struct PeerWorkerEventRelay {
    pub events_tx: broadcast::Sender<CanonicalThreadEvent>,
    pub raw_events_tx: broadcast::Sender<RawHarnessEmit>,
    _task: JoinHandle<()>,
}

impl PeerWorkerEventRelay {
    pub fn spawn(
        peer_id: WorkerId,
        peer_addr: String,
        cluster_token: Option<String>,
    ) -> Arc<Self> {
        let (events_tx, _) = broadcast::channel(512);
        let (raw_events_tx, _) = broadcast::channel(1024);
        let ev_tx = events_tx.clone();
        let raw_tx = raw_events_tx.clone();

        let task = tokio::spawn(async move {
            let ws_base = peer_addr
                .trim_end_matches('/')
                .replacen("https://", "wss://", 1)
                .replacen("http://", "ws://", 1);
            let ws_url = format!("{ws_base}/v1/peer/worker/ws");

            loop {
                let mut req = match ws_url.as_str().into_client_request() {
                    Ok(r) => r,
                    Err(err) => {
                        warn!(peer = %peer_id, "invalid remote worker ws url {ws_url}: {err}");
                        tokio::time::sleep(Duration::from_secs(5)).await;
                        continue;
                    }
                };
                if let Some(ref tok) = cluster_token
                    && let Ok(val) = tok.parse()
                {
                    req.headers_mut().insert(CLUSTER_TOKEN_HEADER, val);
                }

                match tokio_tungstenite::connect_async(req).await {
                    Ok((ws_stream, _)) => {
                        debug!(peer = %peer_id, url = %ws_url, "connected remote worker event stream");
                        let (_, mut read) = ws_stream.split();
                        while let Some(msg) = read.next().await {
                            match msg {
                                Ok(tokio_tungstenite::tungstenite::Message::Text(txt)) => {
                                    match serde_json::from_str::<PeerWorkerEventFrame>(&txt) {
                                        Ok(PeerWorkerEventFrame::Canonical { event }) => {
                                            let _ = ev_tx.send(event);
                                        }
                                        Ok(PeerWorkerEventFrame::Raw { event }) => {
                                            let _ = raw_tx.send(event);
                                        }
                                        Err(e) => {
                                            debug!(peer = %peer_id, "ignoring malformed remote worker ws frame: {e}");
                                        }
                                    }
                                }
                                Ok(tokio_tungstenite::tungstenite::Message::Close(_)) => break,
                                Err(_) => break,
                                _ => {}
                            }
                        }
                    }
                    Err(err) => {
                        debug!(peer = %peer_id, url = %ws_url, "remote worker ws connect failed (will retry): {err}");
                    }
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });

        Arc::new(Self {
            events_tx,
            raw_events_tx,
            _task: task,
        })
    }

    pub fn abort(&self) {
        self._task.abort();
    }
}

impl Drop for PeerWorkerEventRelay {
    fn drop(&mut self) {
        self._task.abort();
    }
}

/// Compute an appropriate HTTP RPC timeout for a remote peer worker operation so long-running
/// remote specialist or side-thread runs are not prematurely terminated at the default 75s limit.
pub fn peer_worker_rpc_timeout(req: &PeerWorkerRpcRequest) -> Duration {
    match req {
        PeerWorkerRpcRequest::RunEphemeralSpecialist { spec, .. } => {
            Duration::from_secs(spec.timeout_secs.clamp(30, 900).saturating_add(30))
        }
        PeerWorkerRpcRequest::ConsultSideThread { .. } => Duration::from_secs(90),
        _ => Duration::from_secs(75),
    }
}

/// Client-side [`WorkerHarnessAdapter`] proxying all calls over authenticated HTTP RPC to a remote
/// `anvil-agentd` peer host (`POST /v1/peer/worker/rpc`), while streaming live builder events back
/// via [`PeerWorkerEventRelay`].
pub struct RemotePeerWorkerAdapter {
    worker_id: WorkerId,
    harness_kind: HarnessKind,
    peer_addr: String,
    cluster_token: Option<String>,
    http: reqwest::Client,
    caps: RwLock<HarnessCapabilities>,
    launch_scopes: RwLock<HashMap<ProjectId, BuilderLaunchScope>>,
    /// Live event relay is attached ONLY on the primary adapter per peer so `WorkerRegistry::register`
    /// never fans out duplicate copies of the same remote worker event.
    events_tx: broadcast::Sender<CanonicalThreadEvent>,
    raw_events_tx: broadcast::Sender<RawHarnessEmit>,
    _relay_guard: Option<Arc<PeerWorkerEventRelay>>,
    /// Local leadership handle so obsolete leaders refuse mutating execution RPCs and active
    /// leaders stamp `(x-anvil-leader-term, x-anvil-leader-id)` fencing tokens (AA-003).
    leadership: Option<Arc<anvil_runtime::LeadershipController>>,
    local_node_id: Option<String>,
}

impl RemotePeerWorkerAdapter {
    pub fn new_with_fencing(
        worker_id: WorkerId,
        harness_kind: HarnessKind,
        peer_addr: String,
        cluster_token: Option<String>,
        relay_if_primary: Option<Arc<PeerWorkerEventRelay>>,
        leadership: Option<Arc<anvil_runtime::LeadershipController>>,
        local_node_id: Option<String>,
    ) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(75))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let (events_tx, raw_events_tx) = match &relay_if_primary {
            Some(relay) => (relay.events_tx.clone(), relay.raw_events_tx.clone()),
            None => (broadcast::channel(8).0, broadcast::channel(8).0),
        };
        let default_caps = HarnessCapabilities {
            harness_kind,
            transport: format!("remote-peer-rpc({})", harness_kind.as_str()),
            contract_injection: "remote_mesh_rpc".to_string(),
            native_follow_up_queue: matches!(harness_kind, HarnessKind::Pi),
            supports_mid_turn_steer: !matches!(harness_kind, HarnessKind::Agy),
            native_plan_stream: !matches!(harness_kind, HarnessKind::Pi),
            side_thread_strategy: format!("remote peer {} side thread", harness_kind.as_str()),
            default_model: harness_kind.default_model().to_string(),
            persist_external_sessions: matches!(harness_kind, HarnessKind::Codex).then_some(true),
        };
        Self {
            worker_id,
            harness_kind,
            peer_addr: peer_addr.trim_end_matches('/').to_string(),
            cluster_token,
            http,
            caps: RwLock::new(default_caps),
            launch_scopes: RwLock::new(HashMap::new()),
            events_tx,
            raw_events_tx,
            _relay_guard: relay_if_primary,
            leadership,
            local_node_id,
        }
    }

    async fn call_rpc<T: for<'de> Deserialize<'de>>(
        &self,
        req_body: PeerWorkerRpcRequest,
    ) -> WorkerResult<T> {
        let is_mutating = req_body.is_mutating_exec();
        // AA-003: Refuse mutating remote execution locally if this node lost writable leadership
        // (allow Abort/ShutdownProject cleanup to still be attempted if needed, fenced by term).
        let is_cleanup = matches!(
            req_body,
            PeerWorkerRpcRequest::Abort { .. } | PeerWorkerRpcRequest::ShutdownProject { .. }
        );
        if is_mutating
            && !is_cleanup
            && let Some(ref leadership) = self.leadership
            && !leadership.is_writable_leader()
        {
            return Err(WorkerError::Process(format!(
                "refused mutating remote worker RPC on '{}': local node is no longer writable leader (term {})",
                self.worker_id,
                leadership.current_term()
            )));
        }

        let url = format!("{}/v1/peer/worker/rpc", self.peer_addr);
        let timeout = peer_worker_rpc_timeout(&req_body);
        let mut req = self.http.post(&url).timeout(timeout).json(&req_body);
        if let Some(ref tok) = self.cluster_token {
            req = req.header(CLUSTER_TOKEN_HEADER, tok);
        }
        if let Some(ref leadership) = self.leadership {
            req = req.header(LEADER_TERM_HEADER, leadership.current_term().to_string());
        }
        if let Some(ref nid) = self.local_node_id {
            req = req.header(LEADER_ID_HEADER, nid.as_str());
        }
        let resp = req.send().await.map_err(|e| {
            WorkerError::Process(format!(
                "remote worker '{}' ({}) HTTP call failed: {e}",
                self.worker_id, self.peer_addr
            ))
        })?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(WorkerError::Process(format!(
                "remote worker '{}' returned HTTP {}: {}",
                self.worker_id, status, body
            )));
        }
        let parsed: PeerWorkerRpcResponse = resp.json().await.map_err(|e| {
            WorkerError::Process(format!(
                "remote worker '{}' invalid JSON response: {e}",
                self.worker_id
            ))
        })?;
        if !parsed.ok {
            return Err(WorkerError::Process(
                parsed
                    .error
                    .unwrap_or_else(|| "remote worker rpc failed".to_string()),
            ));
        }
        serde_json::from_value(parsed.payload).map_err(|e| {
            WorkerError::Process(format!(
                "remote worker '{}' response decode failed: {e}",
                self.worker_id
            ))
        })
    }
}

#[async_trait]
impl WorkerHarnessAdapter for RemotePeerWorkerAdapter {
    fn worker_id(&self) -> &WorkerId {
        &self.worker_id
    }

    fn harness_kind(&self) -> HarnessKind {
        self.harness_kind
    }

    fn capabilities(&self) -> HarnessCapabilities {
        self.caps
            .try_read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| HarnessCapabilities {
                harness_kind: self.harness_kind,
                transport: format!("remote-peer-rpc({})", self.harness_kind.as_str()),
                contract_injection: "remote_mesh_rpc".to_string(),
                native_follow_up_queue: matches!(self.harness_kind, HarnessKind::Pi),
                supports_mid_turn_steer: !matches!(self.harness_kind, HarnessKind::Agy),
                native_plan_stream: !matches!(self.harness_kind, HarnessKind::Pi),
                side_thread_strategy: format!(
                    "remote peer {} side thread",
                    self.harness_kind.as_str()
                ),
                default_model: self.harness_kind.default_model().to_string(),
                persist_external_sessions: matches!(self.harness_kind, HarnessKind::Codex)
                    .then_some(true),
            })
    }

    async fn set_persist_external_sessions(&self, persist: bool) -> WorkerResult<bool> {
        let supported: bool = self
            .call_rpc(PeerWorkerRpcRequest::SetPersistExternalSessions {
                harness: self.harness_kind,
                persist,
            })
            .await?;
        if supported {
            self.caps.write().await.persist_external_sessions = Some(persist);
        }
        Ok(supported)
    }

    fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent> {
        self.events_tx.subscribe()
    }

    fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit> {
        self.raw_events_tx.subscribe()
    }

    async fn verify_workspace(&self, path: &str) -> WorkerResult<WorkspaceCheckResult> {
        self.call_rpc(PeerWorkerRpcRequest::VerifyWorkspace {
            harness: self.harness_kind,
            path: path.to_string(),
        })
        .await
    }

    async fn inspect_workspace_diff(&self, path: &str) -> WorkerResult<WorkspaceEvidence> {
        self.inspect_workspace_diff_with_baseline(path, None).await
    }

    async fn inspect_workspace_diff_with_baseline(
        &self,
        path: &str,
        baseline_commit: Option<&str>,
    ) -> WorkerResult<WorkspaceEvidence> {
        self.call_rpc(PeerWorkerRpcRequest::InspectWorkspaceDiff {
            harness: self.harness_kind,
            path: path.to_string(),
            baseline_commit: baseline_commit.map(str::to_string),
        })
        .await
    }

    async fn init_git_workspace(&self, path: &str) -> WorkerResult<WorkspaceBinding> {
        self.call_rpc(PeerWorkerRpcRequest::InitGitWorkspace {
            harness: self.harness_kind,
            path: path.to_string(),
        })
        .await
    }

    async fn sync_stack_contract(
        &self,
        project_id: &ProjectId,
        contract_markdown: &str,
    ) -> WorkerResult<()> {
        let _: bool = self
            .call_rpc(PeerWorkerRpcRequest::SyncStackContract {
                harness: self.harness_kind,
                project_id: project_id.clone(),
                contract_markdown: contract_markdown.to_string(),
            })
            .await?;
        Ok(())
    }

    async fn configure_launch_scope(
        &self,
        project_id: &ProjectId,
        scope: BuilderLaunchScope,
    ) -> WorkerResult<()> {
        let _: bool = self
            .call_rpc(PeerWorkerRpcRequest::ConfigureLaunchScope {
                harness: self.harness_kind,
                project_id: project_id.clone(),
                scope: scope.clone(),
            })
            .await?;
        self.launch_scopes
            .write()
            .await
            .insert(project_id.clone(), scope);
        Ok(())
    }

    async fn consult_side_thread(
        &self,
        binding: &WorkspaceBinding,
        model: &str,
        question: &str,
    ) -> WorkerResult<String> {
        self.call_rpc(PeerWorkerRpcRequest::ConsultSideThread {
            harness: self.harness_kind,
            binding: binding.clone(),
            model: model.to_string(),
            question: question.to_string(),
        })
        .await
    }

    async fn run_ephemeral_specialist(
        &self,
        binding: &WorkspaceBinding,
        spec: &anvil_workers::EphemeralHarnessRunSpec,
    ) -> WorkerResult<anvil_workers::EphemeralHarnessRunOutput> {
        self.call_rpc(PeerWorkerRpcRequest::RunEphemeralSpecialist {
            harness: self.harness_kind,
            binding: binding.clone(),
            spec: spec.clone(),
        })
        .await
    }

    async fn discover_external_sessions(
        &self,
        project_id: &ProjectId,
        binding: &WorkspaceBinding,
        max_sessions: usize,
    ) -> WorkerResult<Vec<ExternalSessionSummary>> {
        self.call_rpc(PeerWorkerRpcRequest::DiscoverExternalSessions {
            harness: self.harness_kind,
            project_id: project_id.clone(),
            binding: binding.clone(),
            max_sessions,
        })
        .await
    }

    async fn ensure_managed_thread(
        &self,
        project_id: &ProjectId,
        binding: &WorkspaceBinding,
        model: &str,
    ) -> WorkerResult<TrackedThread> {
        let requested_scope = self
            .launch_scopes
            .read()
            .await
            .get(project_id)
            .cloned()
            .unwrap_or_default();
        let tracked: TrackedThread = self
            .call_rpc(PeerWorkerRpcRequest::EnsureManagedThread {
                harness: self.harness_kind,
                project_id: project_id.clone(),
                binding: binding.clone(),
                model: model.to_string(),
                launch_scope: Some(requested_scope.clone()),
            })
            .await?;
        let verification = match tracked.effective_permissions.as_ref() {
            Some(perms) => perms.verify_matches(
                requested_scope.access,
                requested_scope.context_policy,
                &requested_scope.allowed_tools,
                &requested_scope.disallowed_tools,
            ),
            None => Err(format!(
                "remote worker '{}' did not acknowledge effective launch permissions",
                self.worker_id
            )),
        };
        if let Err(reason) = verification {
            let _ = self.shutdown_project(project_id).await;
            return Err(WorkerError::Process(format!(
                "remote worker '{}' failed launch permission acknowledgment: {reason}",
                self.worker_id
            )));
        }
        Ok(tracked)
    }

    async fn dispatch(
        &self,
        project_id: &ProjectId,
        mode: DispatchMode,
        message: &str,
    ) -> WorkerResult<String> {
        self.call_rpc(PeerWorkerRpcRequest::Dispatch {
            harness: self.harness_kind,
            project_id: project_id.clone(),
            mode,
            message: message.to_string(),
        })
        .await
    }

    async fn respond_to_user_input(
        &self,
        project_id: &ProjectId,
        request_id: &str,
        resolution: BuilderUserInputResolution,
    ) -> WorkerResult<()> {
        let _: bool = self
            .call_rpc(PeerWorkerRpcRequest::RespondToUserInput {
                harness: self.harness_kind,
                project_id: project_id.clone(),
                request_id: request_id.to_string(),
                resolution,
            })
            .await?;
        Ok(())
    }

    async fn abort(&self, project_id: &ProjectId) -> WorkerResult<()> {
        let _: bool = self
            .call_rpc(PeerWorkerRpcRequest::Abort {
                harness: self.harness_kind,
                project_id: project_id.clone(),
            })
            .await?;
        Ok(())
    }

    async fn clear_queue(&self, project_id: &ProjectId) -> WorkerResult<()> {
        let _: bool = self
            .call_rpc(PeerWorkerRpcRequest::ClearQueue {
                harness: self.harness_kind,
                project_id: project_id.clone(),
            })
            .await?;
        Ok(())
    }

    async fn thread_snapshot(&self, project_id: &ProjectId) -> WorkerResult<Option<ThreadSnapshot>> {
        self.call_rpc(PeerWorkerRpcRequest::ThreadSnapshot {
            harness: self.harness_kind,
            project_id: project_id.clone(),
        })
        .await
    }

    async fn take_delta_since_last_check(
        &self,
        project_id: &ProjectId,
    ) -> WorkerResult<Option<(String, ThreadSnapshot)>> {
        self.call_rpc(PeerWorkerRpcRequest::TakeDeltaSinceLastCheck {
            harness: self.harness_kind,
            project_id: project_id.clone(),
        })
        .await
    }

    async fn shutdown_project(&self, project_id: &ProjectId) -> WorkerResult<()> {
        let _: bool = self
            .call_rpc(PeerWorkerRpcRequest::ShutdownProject {
                harness: self.harness_kind,
                project_id: project_id.clone(),
            })
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_worker_rpc_timeout_scales_for_long_ephemeral_specialists() {
        let default_spec = anvil_workers::EphemeralHarnessRunSpec {
            model: "claude-opus-5-5".into(),
            prompt: "audit".into(),
            allow_web_research: false,
            allow_browseros: false,
            allow_shell: false,
            timeout_secs: 180,
        };
        let req_default = PeerWorkerRpcRequest::RunEphemeralSpecialist {
            harness: HarnessKind::Claude,
            binding: WorkspaceBinding::local("/tmp/ws"),
            spec: default_spec,
        };
        assert!(
            peer_worker_rpc_timeout(&req_default) >= Duration::from_secs(210),
            "default 180s ephemeral specialist must not be clipped at 75s"
        );

        let max_spec = anvil_workers::EphemeralHarnessRunSpec {
            model: "claude-opus-5-5".into(),
            prompt: "audit".into(),
            allow_web_research: false,
            allow_browseros: false,
            allow_shell: false,
            timeout_secs: 900,
        };
        let req_max = PeerWorkerRpcRequest::RunEphemeralSpecialist {
            harness: HarnessKind::Claude,
            binding: WorkspaceBinding::local("/tmp/ws"),
            spec: max_spec,
        };
        assert_eq!(peer_worker_rpc_timeout(&req_max), Duration::from_secs(930));

        let consult = PeerWorkerRpcRequest::ConsultSideThread {
            harness: HarnessKind::Agy,
            binding: WorkspaceBinding::local("/tmp/ws"),
            model: "gemini-4-neon-high".into(),
            question: "hi".into(),
        };
        assert_eq!(peer_worker_rpc_timeout(&consult), Duration::from_secs(90));
    }
}
