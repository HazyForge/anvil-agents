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
use futures_util::{SinkExt, StreamExt};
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
                | Self::ConsultSideThread { .. }
                | Self::RunEphemeralSpecialist { .. }
                | Self::EnsureManagedThread { .. }
                | Self::Dispatch { .. }
                | Self::RespondToUserInput { .. }
                | Self::Abort { .. }
                | Self::ClearQueue { .. }
                | Self::TakeDeltaSinceLastCheck { .. }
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
    Canonical {
        event: CanonicalThreadEvent,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        terminal_id: Option<uuid::Uuid>,
    },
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
        } => {
            let outcome = workers.abort_confirmed(&project_id, &local_wid, harness).await;
            if outcome.confirmed {
                clear_local_thread_busy(runtime, &project_id, &self_wid, harness).await;
                PeerWorkerRpcResponse::ok_val(true)
            } else {
                PeerWorkerRpcResponse::err(outcome.error.unwrap_or_else(|| "abort unconfirmed".into()))
            }
        }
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
        } => {
            let outcome = workers.shutdown_for_project_confirmed(&project_id, &local_wid, harness).await;
            if outcome.confirmed {
                clear_local_thread_busy(runtime, &project_id, &self_wid, harness).await;
                PeerWorkerRpcResponse::ok_val(true)
            } else {
                PeerWorkerRpcResponse::err(outcome.error.unwrap_or_else(|| "shutdown unconfirmed".into()))
            }
        }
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
    let (mut canonical_rx, terminals) = runtime.workers().subscribe_local_with_terminals().await;
    for (terminal_id, event) in terminals {
        let Ok(txt) =
            serde_json::to_string(&PeerWorkerEventFrame::Canonical { event, terminal_id })
        else {
            return;
        };
        if socket.send(AxumWsMessage::Text(txt.into())).await.is_err() {
            return;
        }
    }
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
        let frame = PeerWorkerEventFrame::Canonical {
            event: catchup_ev,
            terminal_id: None,
        };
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
                    Ok((terminal_id,mut ev)) => {
                        match &mut ev {
                            CanonicalThreadEvent::ThreadStarted { worker_id, .. }
                            | CanonicalThreadEvent::TokenUsageReported { worker_id, .. }
                            | CanonicalThreadEvent::UserInputRequested { worker_id, .. } => {
                                *worker_id = self_wid.clone();
                            }
                            _ => {}
                        }
                        let frame = PeerWorkerEventFrame::Canonical { event: ev,terminal_id };
                        let Ok(txt) = serde_json::to_string(&frame) else { continue };
                        if socket.send(AxumWsMessage::Text(txt.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => break,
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
    pub peer_addr: String,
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

        let address = peer_addr.clone();
        let task = tokio::spawn(async move {
            let mut settled = std::collections::HashSet::new();
            let mut recent = std::collections::VecDeque::new();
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

                match tokio::time::timeout(
                    Duration::from_secs(5),
                    tokio_tungstenite::connect_async(req),
                )
                .await
                {
                    Ok(Ok((ws_stream, _))) => {
                        debug!(peer = %peer_id, url = %ws_url, "connected remote worker event stream");
                        let (mut write, mut read) = ws_stream.split();
                        let mut ping = tokio::time::interval(Duration::from_secs(5));
                        let mut last_read = tokio::time::Instant::now();
                        loop {
                            let msg = tokio::select! {
                                _=ping.tick()=>{
                                    if last_read.elapsed()>=Duration::from_secs(15) {break;}
                                    let frame=tokio_tungstenite::tungstenite::Message::Ping(Default::default());
                                    if !matches!(tokio::time::timeout(Duration::from_secs(3),write.send(frame)).await,Ok(Ok(()))) { break; }
                                    continue;
                                }
                                frame=read.next()=>match frame {Some(msg)=>msg,None=>break},
                            };
                            last_read = tokio::time::Instant::now();
                            match msg {
                                Ok(tokio_tungstenite::tungstenite::Message::Text(txt)) => {
                                    match serde_json::from_str::<PeerWorkerEventFrame>(&txt) {
                                        Ok(PeerWorkerEventFrame::Canonical {
                                            event,
                                            terminal_id,
                                        }) => {
                                            // A thread can finish a whole new turn during an outage. Only
                                            // suppress an exact replay of the previous terminal receipt.
                                            if let Some(id) = terminal_id {
                                                if !settled.insert(id) {
                                                    continue;
                                                }
                                                recent.push_back(id);
                                                if recent.len() > 4096
                                                    && let Some(old) = recent.pop_front()
                                                {
                                                    settled.remove(&old);
                                                }
                                            }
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
                    Err(_) => debug!(peer=%peer_id,"worker websocket connect timeout"),
                    Ok(Err(err)) => {
                        debug!(peer = %peer_id, url = %ws_url, "remote worker ws connect failed (will retry): {err}");
                    }
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });

        Arc::new(Self {
            events_tx,
            raw_events_tx,
            peer_addr: address,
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
    /// Tracks the last ensured model per project so remote `dispatch` execution failures can map
    /// accurately to the active provider quota pool on the Leader.
    project_models: RwLock<HashMap<ProjectId, String>>,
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

/// Distinguishes peer HTTP/transport/auth/fencing errors from remote harness execution errors
/// (`PeerWorkerRpcResponse { ok: false, error }`) so cluster-token 401/403 or proxy 429 failures
/// NEVER falsely latch AI provider quota/auth pools on the Leader (`wi-94`).
enum PeerRpcCallError {
    Transport(WorkerError),
    RemoteExecution(String),
}

impl PeerRpcCallError {
    fn into_worker_error(self) -> WorkerError {
        match self {
            Self::Transport(err) => err,
            Self::RemoteExecution(msg) => WorkerError::Process(msg),
        }
    }
}

/// Bounded HTTP error body reader so non-2xx proxy/HTML responses cannot allocate unbounded RAM.
async fn read_bounded_http_error_body(mut resp: reqwest::Response, max_bytes: usize) -> String {
    let mut buf = anvil_runtime::process_util::HeadTailBuffer::with_total_cap(max_bytes);
    while let Ok(Some(chunk)) = resp.chunk().await {
        buf.push_bytes(&chunk);
    }
    buf.render_lossy("\n…[http error body truncated]…\n")
}

/// Extract strictly the harness/CLI diagnostic sections (`header`, `stderr:`, `stdout:`) from a
/// remote worker execution error while stripping salvaged assistant narration (`pre-tool text:`,
/// `last assistant text:`, `result:`) so app-side HTTP 401/429 text narrated during QA cannot
/// falsely trip the Leader's provider exhaustion latch.
///
/// Inspects the FULL bounded diagnostic text before selecting a concise signal line for latch
/// persistence.
fn extract_remote_quota_signal_text(raw_err: &str) -> Option<String> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Section {
        Header,
        Stderr,
        Stdout,
        Narration,
    }

    let mut section = Section::Header;
    let mut header_lines = Vec::new();
    let mut stderr_lines = Vec::new();
    let mut stdout_lines = Vec::new();

    for line in raw_err.lines() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("stderr:") {
            section = Section::Stderr;
            let r = rest.trim();
            if !r.is_empty() {
                stderr_lines.push(r);
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("stdout:") {
            section = Section::Stdout;
            let r = rest.trim();
            if !r.is_empty() {
                stdout_lines.push(r);
            }
            continue;
        }
        if trimmed.starts_with("pre-tool text:")
            || trimmed.starts_with("last assistant text:")
            || trimmed.starts_with("result:")
        {
            section = Section::Narration;
            continue;
        }
        match section {
            Section::Header => {
                if !trimmed.is_empty() {
                    header_lines.push(trimmed);
                }
            }
            Section::Stderr => {
                if !trimmed.is_empty() {
                    stderr_lines.push(trimmed);
                }
            }
            Section::Stdout => {
                if !trimmed.is_empty() {
                    stdout_lines.push(trimmed);
                }
            }
            Section::Narration => {}
        }
    }

    let header_text = header_lines.join("\n");
    let stderr_text = stderr_lines.join("\n");
    let stdout_text = stdout_lines.join("\n");
    let combined = anvil_runtime::process_util::combine_diagnostic_signal_text(&[
        &stderr_text,
        &header_text,
        &stdout_text,
    ]);
    if combined.is_empty() {
        return None;
    }

    // Classify over the FULL bounded diagnostics before any persistence truncation!
    let full_sev = anvil_cli_runtime::classify_quota_exhaustion_error(&combined)?;

    // Prefer the most specific diagnostic section/line matching `full_sev` so the persisted
    // 260-char exhaustion reason surfaces the actual quota/auth error rather than prefix noise.
    for candidate_lines in [&stderr_lines, &header_lines, &stdout_lines] {
        for line in candidate_lines.iter().rev() {
            if anvil_cli_runtime::classify_quota_exhaustion_error(line) == Some(full_sev) {
                return Some((*line).to_string());
            }
        }
    }
    if !stderr_text.is_empty()
        && anvil_cli_runtime::classify_quota_exhaustion_error(&stderr_text) == Some(full_sev)
    {
        return Some(stderr_text);
    }
    Some(combined)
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
            .redirect(reqwest::redirect::Policy::none())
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
            project_models: RwLock::new(HashMap::new()),
            events_tx,
            raw_events_tx,
            _relay_guard: relay_if_primary,
            leadership,
            local_node_id,
        }
    }

    fn record_remote_execution_quota_signal(&self, model: Option<&str>, raw_err: &str) {
        if let Some(signal) = extract_remote_quota_signal_text(raw_err) {
            let _ = anvil_cli_runtime::record_builder_quota_signal(
                self.harness_kind.as_str(),
                model.filter(|m| !m.trim().is_empty()),
                &signal,
                Some(1),
                Some(1),
            );
        }
    }

    async fn call_rpc<T: for<'de> Deserialize<'de>>(
        &self,
        req_body: PeerWorkerRpcRequest,
    ) -> WorkerResult<T> {
        self.call_rpc_classified(req_body)
            .await
            .map_err(PeerRpcCallError::into_worker_error)
    }

    async fn call_rpc_classified<T: for<'de> Deserialize<'de>>(
        &self,
        req_body: PeerWorkerRpcRequest,
    ) -> std::result::Result<T, PeerRpcCallError> {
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
            return Err(PeerRpcCallError::Transport(WorkerError::Process(format!(
                "refused mutating remote worker RPC on '{}': local node is no longer writable leader (term {})",
                self.worker_id,
                leadership.current_term()
            ))));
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
            PeerRpcCallError::Transport(WorkerError::Process(format!(
                "remote worker '{}' ({}) HTTP call failed: {e}",
                self.worker_id, self.peer_addr
            )))
        })?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = read_bounded_http_error_body(resp, 8 * 1024).await;
            return Err(PeerRpcCallError::Transport(WorkerError::Process(format!(
                "remote worker '{}' returned HTTP {}: {}",
                self.worker_id, status, body
            ))));
        }
        let parsed: PeerWorkerRpcResponse = resp.json().await.map_err(|e| {
            PeerRpcCallError::Transport(WorkerError::Process(format!(
                "remote worker '{}' invalid JSON response: {e}",
                self.worker_id
            )))
        })?;
        if !parsed.ok {
            return Err(PeerRpcCallError::RemoteExecution(
                parsed
                    .error
                    .unwrap_or_else(|| "remote worker rpc failed".to_string()),
            ));
        }
        serde_json::from_value(parsed.payload).map_err(|e| {
            PeerRpcCallError::Transport(WorkerError::Process(format!(
                "remote worker '{}' response decode failed: {e}",
                self.worker_id
            )))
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
        let res = self
            .call_rpc_classified(PeerWorkerRpcRequest::ConsultSideThread {
                harness: self.harness_kind,
                binding: binding.clone(),
                model: model.to_string(),
                question: question.to_string(),
            })
            .await;
        if let Err(PeerRpcCallError::RemoteExecution(ref raw_err)) = res {
            self.record_remote_execution_quota_signal(Some(model), raw_err);
        }
        res.map_err(PeerRpcCallError::into_worker_error)
    }

    async fn run_ephemeral_specialist(
        &self,
        binding: &WorkspaceBinding,
        spec: &anvil_workers::EphemeralHarnessRunSpec,
    ) -> WorkerResult<anvil_workers::EphemeralHarnessRunOutput> {
        let res = self
            .call_rpc_classified(PeerWorkerRpcRequest::RunEphemeralSpecialist {
                harness: self.harness_kind,
                binding: binding.clone(),
                spec: spec.clone(),
            })
            .await;
        if let Err(PeerRpcCallError::RemoteExecution(ref raw_err)) = res {
            // M2 / wi-94: Classify ONLY remote harness execution errors (never peer HTTP 401/403
            // transport errors or salvaged QA narration) so quota/rate-limit/auth exhaustion on
            // remote followers updates the Leader's exhaustion latch accurately.
            self.record_remote_execution_quota_signal(Some(&spec.model), raw_err);
        }
        res.map_err(PeerRpcCallError::into_worker_error)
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
        let tracked_res: std::result::Result<TrackedThread, PeerRpcCallError> = self
            .call_rpc_classified(PeerWorkerRpcRequest::EnsureManagedThread {
                harness: self.harness_kind,
                project_id: project_id.clone(),
                binding: binding.clone(),
                model: model.to_string(),
                launch_scope: Some(requested_scope.clone()),
            })
            .await;
        let tracked = match tracked_res {
            Ok(t) => t,
            Err(PeerRpcCallError::RemoteExecution(ref raw_err)) => {
                self.record_remote_execution_quota_signal(Some(model), raw_err);
                return Err(WorkerError::Process(raw_err.clone()));
            }
            Err(PeerRpcCallError::Transport(err)) => return Err(err),
        };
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
        let tracked_model = if !tracked.model.trim().is_empty() {
            tracked.model.clone()
        } else {
            model.to_string()
        };
        self.project_models
            .write()
            .await
            .insert(project_id.clone(), tracked_model);
        Ok(tracked)
    }

    async fn dispatch(
        &self,
        project_id: &ProjectId,
        mode: DispatchMode,
        message: &str,
    ) -> WorkerResult<String> {
        let res = self
            .call_rpc_classified(PeerWorkerRpcRequest::Dispatch {
                harness: self.harness_kind,
                project_id: project_id.clone(),
                mode,
                message: message.to_string(),
            })
            .await;
        if let Err(PeerRpcCallError::RemoteExecution(ref raw_err)) = res {
            let model = self.project_models.read().await.get(project_id).cloned();
            self.record_remote_execution_quota_signal(model.as_deref(), raw_err);
        }
        res.map_err(PeerRpcCallError::into_worker_error)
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
        let confirmed: bool = self.call_rpc(PeerWorkerRpcRequest::Abort {
            harness: self.harness_kind,
            project_id: project_id.clone(),
        }).await?;
        confirmed.then_some(()).ok_or_else(|| WorkerError::Process("remote abort unconfirmed".into()))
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
        let confirmed: bool = self
            .call_rpc(PeerWorkerRpcRequest::ShutdownProject {
                harness: self.harness_kind,
                project_id: project_id.clone(),
            })
            .await?;
        confirmed.then_some(()).ok_or_else(|| WorkerError::Process("remote shutdown unconfirmed".into()))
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

    #[test]
    fn phase2_run_ephemeral_specialist_is_mutating_exec_and_allow_shell_wire_compat() {
        let spec_false = anvil_workers::EphemeralHarnessRunSpec {
            model: "sonnet".into(),
            prompt: "audit".into(),
            allow_web_research: true,
            allow_browseros: false,
            allow_shell: false,
            timeout_secs: 60,
        };
        let req = PeerWorkerRpcRequest::RunEphemeralSpecialist {
            harness: HarnessKind::Claude,
            binding: WorkspaceBinding::local("/tmp/ws"),
            spec: spec_false.clone(),
        };
        assert!(
            req.is_mutating_exec(),
            "RunEphemeralSpecialist MUST be leader-fenced via is_mutating_exec()"
        );

        // Wire round-trip preserves allow_shell=true and defaults missing allow_shell to false.
        let mut spec_true = spec_false;
        spec_true.allow_shell = true;
        let wire_true = serde_json::to_string(&PeerWorkerRpcRequest::RunEphemeralSpecialist {
            harness: HarnessKind::Claude,
            binding: WorkspaceBinding::local("/tmp/ws"),
            spec: spec_true,
        })
        .unwrap();
        let decoded_true: PeerWorkerRpcRequest = serde_json::from_str(&wire_true).unwrap();
        match decoded_true {
            PeerWorkerRpcRequest::RunEphemeralSpecialist { spec, .. } => {
                assert!(spec.allow_shell);
            }
            other => panic!("unexpected variant: {other:?}"),
        }

        let legacy_json = serde_json::json!({
            "op": "run_ephemeral_specialist",
            "harness": "claude",
            "binding": WorkspaceBinding::local("/tmp/ws"),
            "spec": {
                "model": "sonnet",
                "prompt": "legacy prompt",
                "allow_web_research": false,
                "allow_browseros": false,
                "timeout_secs": 60
            }
        });
        let decoded_legacy: PeerWorkerRpcRequest = serde_json::from_value(legacy_json).unwrap();
        match decoded_legacy {
            PeerWorkerRpcRequest::RunEphemeralSpecialist { spec, .. } => {
                assert!(
                    !spec.allow_shell,
                    "omitted allow_shell in legacy wire JSON must default to false"
                );
            }
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    #[tokio::test]
    async fn phase2_remote_ephemeral_specialist_fences_stale_leader_and_demoted_caller() {
        use anvil_protocol::{EventCursor, NodeId, NodePlatform, PeerHeartbeatRequest};

        let tmp = std::env::temp_dir().join(format!(
            "anvil-remote-fence-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let token = "fence-secret-token".to_string();
        let mut cfg = crate::DaemonConfig::default();
        cfg.data_dir = Some(tmp.join("data"));
        cfg.socket_path = Some(tmp.join("daemon.sock"));
        cfg.http_bind = Some(format!("127.0.0.1:{port}").parse().unwrap());
        cfg.node_id = Some("peer-target".into());
        cfg.node_label = Some("peer-target".into());
        cfg.cluster_token = Some(token.clone());
        cfg.enable_live_llm = false;

        let daemon = crate::DaemonServer::start(cfg).await.expect("start daemon");
        // Advance target node's local term to 5 via higher-term heartbeat from `real-leader`.
        let (_hb, _) = daemon.runtime.leadership().handle_heartbeat(
            PeerHeartbeatRequest {
                term: 5,
                leader_id: NodeId::new("real-leader"),
                leader_label: "real-leader".into(),
                leader_addr: "http://127.0.0.1:19992".into(),
                head_cursor: EventCursor::new(5, 10),
                known_peers: Vec::new(),
                leader_harnesses: Vec::new(),
                mesh_provider: None,
                leader_platform: NodePlatform::default(),
                state_epoch: 0,
                quorum_size: 1,
                lease_duration_ms: 4000,
                leader_build: None,
                staged_releases: Vec::new(),
                auto_update_enabled: None,
            },
            daemon.runtime.head_cursor(),
            None,
        );
        assert_eq!(daemon.runtime.leadership().current_term(), 5);

        let spec = anvil_workers::EphemeralHarnessRunSpec {
            model: "sonnet".into(),
            prompt: "audit".into(),
            allow_web_research: false,
            allow_browseros: false,
            allow_shell: false,
            timeout_secs: 60,
        };
        let req_body = PeerWorkerRpcRequest::RunEphemeralSpecialist {
            harness: HarnessKind::Claude,
            binding: WorkspaceBinding::local(tmp.to_string_lossy().to_string()),
            spec: spec.clone(),
        };

        // 1. Server-side leader fencing rejects stale term (term 1 < local term 5) with HTTP 409!
        let http = reqwest::Client::new();
        let resp = http
            .post(format!("http://127.0.0.1:{port}/v1/peer/worker/rpc"))
            .header(CLUSTER_TOKEN_HEADER, &token)
            .header(LEADER_TERM_HEADER, "1")
            .header(LEADER_ID_HEADER, "stale-leader")
            .json(&req_body)
            .send()
            .await
            .expect("send stale-term rpc");
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::CONFLICT,
            "stale leader term MUST be fenced with HTTP 409 for RunEphemeralSpecialist"
        );
        let body_text = resp.text().await.unwrap_or_default();
        assert!(
            body_text.contains("fenced obsolete leader"),
            "unexpected fence error body: {body_text}"
        );

        // 2. Client-side fencing on RemotePeerWorkerAdapter refuses locally when caller is demoted!
        let demoted_adapter = RemotePeerWorkerAdapter::new_with_fencing(
            WorkerId::new("peer-target"),
            HarnessKind::Claude,
            format!("http://127.0.0.1:{port}"),
            Some(token),
            None,
            Some(Arc::clone(daemon.runtime.leadership())),
            Some("peer-target".to_string()),
        );
        let local_err = demoted_adapter
            .run_ephemeral_specialist(
                &WorkspaceBinding::local(tmp.to_string_lossy().to_string()),
                &spec,
            )
            .await
            .unwrap_err();
        assert!(
            local_err.to_string().contains("no longer writable leader"),
            "demoted caller must refuse RunEphemeralSpecialist locally: {local_err}"
        );

        daemon.shutdown().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    static EXHAUSTION_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct ExhaustionEnvGuard {
        prev: Option<String>,
    }

    impl Drop for ExhaustionEnvGuard {
        fn drop(&mut self) {
            unsafe {
                if let Some(ref v) = self.prev {
                    std::env::set_var("ANVIL_PROVIDER_EXHAUSTION_FILE", v);
                } else {
                    std::env::remove_var("ANVIL_PROVIDER_EXHAUSTION_FILE");
                }
            }
        }
    }

    #[tokio::test]
    async fn phase2_remote_ephemeral_specialist_records_leader_quota_signal_on_failure() {
        use axum::routing::post;
        use axum::{Json, Router};

        let _lock = EXHAUSTION_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "anvil-remote-quota-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let exhaustion_path = tmp.join("provider-exhaustion.json");
        let _env_guard = ExhaustionEnvGuard {
            prev: std::env::var("ANVIL_PROVIDER_EXHAUSTION_FILE").ok(),
        };
        unsafe {
            std::env::set_var("ANVIL_PROVIDER_EXHAUSTION_FILE", &exhaustion_path);
        }

        let app = Router::new().route(
            "/v1/peer/worker/rpc",
            post(|| async {
                Json(PeerWorkerRpcResponse::err(
                    "HTTP 429 rate limit exceeded: anthropic-claude quota exhausted",
                ))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let adapter = RemotePeerWorkerAdapter::new_with_fencing(
            WorkerId::new("peer-quota"),
            HarnessKind::Claude,
            format!("http://{addr}"),
            None,
            None,
            None,
            None,
        );
        let spec = anvil_workers::EphemeralHarnessRunSpec {
            model: "claude-sonnet-4-6".into(),
            prompt: "audit".into(),
            allow_web_research: false,
            allow_browseros: false,
            allow_shell: false,
            timeout_secs: 60,
        };
        let err = adapter
            .run_ephemeral_specialist(&WorkspaceBinding::local("/tmp/ws"), &spec)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("429"));

        let recorded = anvil_cli_runtime::get_provider_quota_exhausted("anthropic-claude");
        assert!(
            recorded.is_some(),
            "Leader-side RemotePeerWorkerAdapter MUST record quota/429 exhaustion signal for anthropic-claude"
        );

        srv.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn phase2_remote_ephemeral_specialist_cancellation_reaps_subprocess_group() {
        use axum::extract::State;
        use axum::routing::post;
        use axum::{Json, Router};
        use std::os::unix::fs::PermissionsExt;

        let tmp = std::env::temp_dir().join(format!(
            "anvil-remote-cancel-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let ws = tmp.join("ws");
        let contracts = tmp.join("contracts");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&contracts).unwrap();

        let pid_file = tmp.join("grandchild.pid");
        let mock_bin = tmp.join("mock-claude.sh");
        let script = format!(
            "#!/usr/bin/env bash\n\
             set -euo pipefail\n\
             cat >/dev/null &\n\
             python3 -c 'import os, time; os.setsid(); open({pid_path:?}, \"w\").write(str(os.getpid())); time.sleep(60)' &\n\
             sleep 60\n",
            pid_path = pid_file.to_string_lossy()
        );
        std::fs::write(&mock_bin, script).unwrap();
        let mut perms = std::fs::metadata(&mock_bin).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&mock_bin, perms).unwrap();

        let rt = anvil_runtime::AnvilRuntime::start(anvil_runtime::AnvilRuntimeConfig {
            data_dir: Some(tmp.join("data")),
            enable_live_llm: false,
            ..anvil_runtime::AnvilRuntimeConfig::default()
        })
        .await
        .expect("start runtime");

        let local_claude = Arc::new(
            anvil_workers::ClaudeLocalAdapter::new(contracts)
                .with_claude_binary(mock_bin)
                .with_ephemeral_min_timeout_secs(5),
        );
        rt.workers().register(local_claude).await;

        let app = Router::new()
            .route(
                "/v1/peer/worker/rpc",
                post(
                    |State(rt): State<anvil_runtime::AnvilRuntime>,
                     Json(req): Json<PeerWorkerRpcRequest>| async move {
                        Json(execute_peer_worker_rpc(&rt, req).await)
                    },
                ),
            )
            .with_state(rt.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let remote_adapter = RemotePeerWorkerAdapter::new_with_fencing(
            WorkerId::new("peer-cancel"),
            HarnessKind::Claude,
            format!("http://{addr}"),
            None,
            None,
            None,
            None,
        );
        let binding = WorkspaceBinding::local(ws.to_string_lossy().to_string());
        let spec = anvil_workers::EphemeralHarnessRunSpec {
            model: "sonnet".into(),
            prompt: "audit".into(),
            allow_web_research: false,
            allow_browseros: false,
            allow_shell: false,
            timeout_secs: 60,
        };

        let call_task = tokio::spawn(async move {
            let _ = remote_adapter.run_ephemeral_specialist(&binding, &spec).await;
        });

        let mut gpid: Option<u32> = None;
        for _ in 0..80 {
            if let Ok(raw) = std::fs::read_to_string(&pid_file)
                && let Ok(p) = raw.trim().parse::<u32>()
            {
                gpid = Some(p);
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let gpid = gpid.expect("remote setsid() grandchild should start and write pid");

        let is_alive = |pid: u32| -> bool {
            let stat_path = format!("/proc/{pid}/stat");
            if let Ok(stat) = std::fs::read_to_string(&stat_path) {
                if let Some(after_comm) = stat.rsplit_once(')') {
                    let state = after_comm.1.trim_start().chars().next();
                    return state != Some('Z');
                }
                return true;
            }
            std::process::Command::new("kill")
                .args(["-0", &pid.to_string()])
                .status()
                .is_ok_and(|s| s.success())
        };
        assert!(is_alive(gpid), "grandchild pid {gpid} must be alive before cancellation");

        // Abort/drop the client HTTP request mid-flight!
        call_task.abort();
        let _ = call_task.await;

        let mut dead = false;
        for _ in 0..80 {
            if !is_alive(gpid) {
                dead = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if !dead {
            let _ = std::process::Command::new("kill")
                .args(["-9", &gpid.to_string()])
                .status();
        }
        srv.abort();
        rt.shutdown().await;
        let _ = std::fs::remove_dir_all(&tmp);
        assert!(
            dead,
            "aborting/dropping an in-flight RunEphemeralSpecialist HTTP request MUST tear down remote subprocess group & setsid grandchild {gpid}"
        );
    }

    #[tokio::test]
    async fn wi94_remote_peer_http_401_and_403_do_not_falsely_latch_provider_pool() {
        use axum::http::StatusCode;
        use axum::routing::post;
        use axum::Router;

        let _lock = EXHAUSTION_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "anvil-wi94-remote-401-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let exhaustion_path = tmp.join("provider-exhaustion.json");
        let _env_guard = ExhaustionEnvGuard {
            prev: std::env::var("ANVIL_PROVIDER_EXHAUSTION_FILE").ok(),
        };
        unsafe {
            std::env::set_var("ANVIL_PROVIDER_EXHAUSTION_FILE", &exhaustion_path);
        }

        let app = Router::new().route(
            "/v1/peer/worker/rpc",
            post(|| async { (StatusCode::UNAUTHORIZED, "401 Unauthorized: invalid cluster token") }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let adapter = RemotePeerWorkerAdapter::new_with_fencing(
            WorkerId::new("peer-auth-mismatch"),
            HarnessKind::Claude,
            format!("http://{addr}"),
            Some("wrong-token".into()),
            None,
            None,
            None,
        );
        let spec = anvil_workers::EphemeralHarnessRunSpec {
            model: "claude-opus-5-6".into(),
            prompt: "audit".into(),
            allow_web_research: false,
            allow_browseros: false,
            allow_shell: false,
            timeout_secs: 60,
        };
        let err = adapter
            .run_ephemeral_specialist(&WorkspaceBinding::local("/tmp/ws"), &spec)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("401"));
        assert!(
            anvil_cli_runtime::get_provider_quota_exhausted("anthropic-claude").is_none(),
            "peer cluster-token HTTP 401 MUST NOT falsely latch AI provider pool anthropic-claude"
        );

        let side_err = adapter
            .consult_side_thread(&WorkspaceBinding::local("/tmp/ws"), "claude-opus-5-6", "hi")
            .await
            .unwrap_err();
        assert!(side_err.to_string().contains("401"));
        assert!(
            anvil_cli_runtime::get_provider_quota_exhausted("anthropic-claude").is_none(),
            "peer cluster-token HTTP 401 on consult_side_thread MUST NOT latch anthropic-claude"
        );

        srv.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn wi94_remote_narration_does_not_false_latch_while_deep_stderr_and_side_thread_do() {
        use axum::routing::post;
        use axum::{Json, Router};

        let _lock = EXHAUSTION_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "anvil-wi94-remote-diag-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let exhaustion_path = tmp.join("provider-exhaustion.json");
        let _env_guard = ExhaustionEnvGuard {
            prev: std::env::var("ANVIL_PROVIDER_EXHAUSTION_FILE").ok(),
        };
        unsafe {
            std::env::set_var("ANVIL_PROVIDER_EXHAUSTION_FILE", &exhaustion_path);
        }

        // 1. Assistant narration mentioning app-side 401/429 during timeout MUST NOT latch pool.
        let narration_err = "agy ephemeral specialist timed out (elapsed=60000ms)\n\
                             last assistant text: The web app under test returned HTTP 401 Unauthorized and HTTP 429 Too Many Requests\n\
                             pre-tool text: Checking login wall 403 Forbidden";
        assert!(
            extract_remote_quota_signal_text(narration_err).is_none(),
            "salvaged QA narration mentioning 401/429 MUST NOT classify as provider exhaustion"
        );

        // 2. Deep stderr after >350 chars of prefix MUST classify BEFORE truncation and preserve
        //    the real error line in the persisted reason.
        let long_prefix = "x".repeat(380);
        let deep_stderr = format!(
            "claude ephemeral specialist incomplete: {long_prefix}\n\
             stderr: telemetry header\n\
             OAuth refresh failed: sign-in is no longer valid\n\
             last assistant text: partial output"
        );
        let extracted = extract_remote_quota_signal_text(&deep_stderr)
            .expect("deep stderr auth error must classify before truncation");
        assert!(
            extracted.contains("OAuth refresh failed"),
            "extracted reason should prioritize real stderr auth error line: {extracted}"
        );

        // 3. Remote consult_side_thread and dispatch propagate quota/auth exhaustion to Leader latch.
        let app = Router::new().route(
            "/v1/peer/worker/rpc",
            post(|Json(req): Json<PeerWorkerRpcRequest>| async move {
                match req {
                    PeerWorkerRpcRequest::ConsultSideThread { .. } => Json(
                        PeerWorkerRpcResponse::err(
                            "codex side consultation failed: exited with exit code: 1\n\
                             stderr: HTTP 429 Too Many Requests: rate limit exceeded",
                        ),
                    ),
                    PeerWorkerRpcRequest::EnsureManagedThread {
                        project_id,
                        harness,
                        model,
                        ..
                    } => {
                        let mut tracked = TrackedThread::new_managed(
                            "thr-remote-1",
                            project_id,
                            WorkerId::new("peer-diag"),
                            harness,
                            "sess-1",
                            model,
                        );
                        tracked.effective_permissions = Some(
                            anvil_projects::EffectiveLaunchPermissions {
                                requested_access: anvil_projects::LeaseAccess::ReadWrite,
                                effective_access: anvil_projects::LeaseAccess::ReadWrite,
                                sandbox_mode: "workspace-write".into(),
                                permission_mode: "bypassPermissions".into(),
                                enforced_allowed_tools: Vec::new(),
                                enforced_disallowed_tools: Vec::new(),
                                enforced_context_policy: anvil_projects::ContextPolicy::Strict,
                                enforced_owned_paths: Vec::new(),
                                enforced_by_worker_id: "peer-diag".into(),
                                acknowledged_at: chrono::Utc::now(),
                            },
                        );
                        Json(PeerWorkerRpcResponse::ok_val(tracked))
                    }
                    PeerWorkerRpcRequest::Dispatch { .. } => Json(PeerWorkerRpcResponse::err(
                        "agy dispatch failed (signal: 15 (SIGTERM))\n\
                         stderr: You've hit your 5-hour limit",
                    )),
                    _ => Json(PeerWorkerRpcResponse::ok_val(true)),
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let codex_adapter = RemotePeerWorkerAdapter::new_with_fencing(
            WorkerId::new("peer-diag"),
            HarnessKind::Codex,
            format!("http://{addr}"),
            None,
            None,
            None,
            None,
        );
        let _ = codex_adapter
            .consult_side_thread(&WorkspaceBinding::local("/tmp/ws"), "gpt-6.3-astra", "q")
            .await
            .unwrap_err();
        let codex_latch = anvil_cli_runtime::get_provider_quota_exhausted("openai-codex")
            .expect("consult_side_thread remote 429 must latch openai-codex on Leader");
        assert_eq!(
            codex_latch.severity,
            anvil_cli_runtime::ExhaustionSeverity::TransientRateLimit
        );

        let agy_adapter = RemotePeerWorkerAdapter::new_with_fencing(
            WorkerId::new("peer-diag"),
            HarnessKind::Agy,
            format!("http://{addr}"),
            None,
            None,
            None,
            None,
        );
        let pid = ProjectId::new("proj-remote-dispatch");
        let _ = agy_adapter
            .ensure_managed_thread(
                &pid,
                &WorkspaceBinding::local("/tmp/ws"),
                "claude-opus-5-5-high",
            )
            .await
            .expect("ensure managed thread");
        let _ = agy_adapter
            .dispatch(&pid, DispatchMode::Prompt, "hello")
            .await
            .unwrap_err();
        let agy_3p_latch = anvil_cli_runtime::get_provider_quota_exhausted("antigravity-3p")
            .expect("remote dispatch 5-hour limit must latch cached model pool antigravity-3p");
        assert_eq!(
            agy_3p_latch.severity,
            anvil_cli_runtime::ExhaustionSeverity::BurstLimit
        );

        srv.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

#[cfg(test)]
#[tokio::test]
async fn wi90_half_open_worker_stream_is_replaced() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = format!("http://{}", listener.local_addr().unwrap());
    let relay = PeerWorkerEventRelay::spawn(WorkerId::new("half-open"), addr, None);
    let (socket, _) = listener.accept().await.unwrap();
    let mut server = tokio_tungstenite::accept_async(socket).await.unwrap();
    let ping = tokio::time::timeout(Duration::from_secs(6), server.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(ping.is_ping());
    // Leave both the buffered pong and all subsequent pings untouched.
    let _retry = tokio::time::timeout(Duration::from_secs(24), listener.accept())
        .await
        .expect("relay did not reconnect after read deadline")
        .unwrap();
    relay.abort();
}
