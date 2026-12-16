//! Reusable Rust client speaking the `anvil-protocol` wire over EITHER:
//! - Local Unix Domain Socket (JSONL, trusted local operator), OR
//! - Remote HTTP + WebSocket (bearer token / paired device auth, works over NetBird/Tailscale/LAN).

use std::path::PathBuf;
use std::time::Duration;

use anvil_protocol::{
    ActiveSessionDto, AuthScope, BrowserHandoffFrameDto, BrowserHandoffInput,
    BrowserHandoffSessionDto, ChatArchiveSearchHitDto, ChatStackSummaryDto, ChatTimelinePage,
    ClaimedDeviceTokenDto, ClientIdentity, ClientRequest, ClientRequestFrame,
    ClientResponsePayload, ClientSurface, ClusterResourcesSnapshot, ClusterStatus,
    DaemonEventEnvelope, DaemonHealthDto, DaemonWireFrame, EventCursor, OpsCodeBatchResult,
    OpsCodeExecRequest, OpsPolicySummary, PROTOCOL_VERSION, PairedDeviceDto, PairingCodeDto,
    PeerFsDiffResponse, PeerFsTreeResponse, PendingReplyItem, ProfileCatalogDto, ProfileSeedMode,
    ProjectOverviewDto, QuestionAnswerDto, QuestionPromptDto, ReconciliationStrategy,
    RuntimeProfileDto, RuntimeSnapshotDto, SubscriptionQuotasSnapshot, SubscriptionTopic,
    WorkspaceSyncConflictDto, WorkspaceSyncResolution,
};
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message as WsMsg;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub enum DaemonClientTarget {
    UnixSocket(PathBuf),
    RemoteHttp {
        base_url: String,
        bearer_token: Option<String>,
    },
}

/// Handle to a live topic-filtered event subscription stream.
pub struct EventStreamHandle {
    pub rx: mpsc::UnboundedReceiver<DaemonWireFrame>,
    _task: JoinHandle<()>,
}

impl EventStreamHandle {
    pub async fn recv(&mut self) -> Option<DaemonWireFrame> {
        self.rx.recv().await
    }

    pub fn close(self) {
        self._task.abort();
    }
}

#[derive(Clone)]
pub struct DaemonClient {
    target: DaemonClientTarget,
    http: reqwest::Client,
}

impl DaemonClient {
    pub fn unix(socket_path: impl Into<PathBuf>) -> Self {
        Self {
            target: DaemonClientTarget::UnixSocket(socket_path.into()),
            http: reqwest::Client::new(),
        }
    }

    pub fn remote(base_url: impl Into<String>, bearer_token: Option<String>) -> Self {
        Self {
            target: DaemonClientTarget::RemoteHttp {
                base_url: base_url.into().trim_end_matches('/').to_string(),
                bearer_token,
            },
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
        }
    }

    pub fn target(&self) -> &DaemonClientTarget {
        &self.target
    }

    /// Execute one request/response round-trip over UDS or HTTP `POST /v1/rpc`.
    pub async fn call(
        &self,
        request: ClientRequest,
        idempotency_key: Option<String>,
    ) -> Result<DaemonWireFrame, String> {
        let frame = ClientRequestFrame {
            request_id: format!("req-{}", &Uuid::new_v4().simple().to_string()[..12]),
            idempotency_key,
            request,
        };
        match &self.target {
            DaemonClientTarget::UnixSocket(path) => {
                let mut stream = UnixStream::connect(path)
                    .await
                    .map_err(|e| format!("connect UDS {}: {e}", path.display()))?;
                let mut encoded = serde_json::to_string(&frame).map_err(|e| e.to_string())?;
                encoded.push('\n');
                stream
                    .write_all(encoded.as_bytes())
                    .await
                    .map_err(|e| format!("write UDS: {e}"))?;
                stream.flush().await.map_err(|e| format!("flush UDS: {e}"))?;

                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                let n = reader
                    .read_line(&mut line)
                    .await
                    .map_err(|e| format!("read UDS: {e}"))?;
                if n == 0 {
                    return Err("daemon closed UDS connection unexpectedly".to_string());
                }
                serde_json::from_str(line.trim()).map_err(|e| format!("parse UDS response: {e}"))
            }
            DaemonClientTarget::RemoteHttp {
                base_url,
                bearer_token,
            } => {
                let url = format!("{base_url}/v1/rpc");
                let mut req = self.http.post(&url).json(&frame);
                match &frame.request {
                    ClientRequest::RunOpsCode { request } => {
                        let secs = request
                            .timeout_secs
                            .unwrap_or(30)
                            .saturating_add(20)
                            .clamp(20, 620);
                        req = req.timeout(Duration::from_secs(secs));
                    }
                    ClientRequest::GetClusterDoctor => {
                        req = req.timeout(Duration::from_secs(35));
                    }
                    ClientRequest::TriggerGoalDirectorSweep { .. }
                    | ClientRequest::SyncProjectWorkspace { .. } => {
                        req = req.timeout(Duration::from_secs(90));
                    }
                    ClientRequest::CaptureBrowserHandoffFrame { .. }
                    | ClientRequest::DispatchBrowserHandoffInput { .. }
                    | ClientRequest::RelayBrowserOAuthCallback { .. } => {
                        req = req.timeout(Duration::from_secs(60));
                    }
                    _ => {}
                }
                if let Some(tok) = bearer_token {
                    req = req.bearer_auth(tok);
                }
                let resp = req
                    .send()
                    .await
                    .map_err(|e| format!("POST {url} failed: {e}"))?;
                if !resp.status().is_success() {
                    return Err(format!("POST {url} returned HTTP {}", resp.status()));
                }
                resp.json::<DaemonWireFrame>()
                    .await
                    .map_err(|e| format!("parse RPC response: {e}"))
            }
        }
    }

    /// Open a persistent topic-filtered subscription stream with `(term, seq)` replay cursor.
    pub async fn subscribe(
        &self,
        topics: Vec<SubscriptionTopic>,
        since: Option<EventCursor>,
        destination: Option<String>,
        surface: ClientSurface,
    ) -> Result<EventStreamHandle, String> {
        let sub_frame = ClientRequestFrame {
            request_id: format!("sub-{}", &Uuid::new_v4().simple().to_string()[..8]),
            idempotency_key: None,
            request: ClientRequest::Subscribe {
                topics,
                since,
                destination,
            },
        };

        let (tx, rx) = mpsc::unbounded_channel::<DaemonWireFrame>();
        match &self.target {
            DaemonClientTarget::UnixSocket(path) => {
                let stream = UnixStream::connect(path)
                    .await
                    .map_err(|e| format!("connect UDS {}: {e}", path.display()))?;
                let (read_half, mut write_half) = stream.into_split();
                let mut encoded = serde_json::to_string(&sub_frame).map_err(|e| e.to_string())?;
                encoded.push('\n');
                write_half
                    .write_all(encoded.as_bytes())
                    .await
                    .map_err(|e| format!("write UDS subscribe: {e}"))?;
                write_half
                    .flush()
                    .await
                    .map_err(|e| format!("flush UDS subscribe: {e}"))?;

                let task = tokio::spawn(async move {
                    let _keep_write = write_half;
                    let mut reader = BufReader::new(read_half);
                    let mut line = String::new();
                    loop {
                        line.clear();
                        match reader.read_line(&mut line).await {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {
                                let trimmed = line.trim();
                                if trimmed.is_empty() {
                                    continue;
                                }
                                if let Ok(frame) = serde_json::from_str::<DaemonWireFrame>(trimmed)
                                    && tx.send(frame).is_err()
                                {
                                    break;
                                }
                            }
                        }
                    }
                });
                Ok(EventStreamHandle { rx, _task: task })
            }
            DaemonClientTarget::RemoteHttp {
                base_url,
                bearer_token,
            } => {
                let ws_base = if let Some(rest) = base_url.strip_prefix("https://") {
                    format!("wss://{rest}")
                } else if let Some(rest) = base_url.strip_prefix("http://") {
                    format!("ws://{rest}")
                } else {
                    base_url.clone()
                };
                let ws_url = match bearer_token {
                    Some(tok) => format!("{ws_base}/v1/ws?token={tok}"),
                    None => format!("{ws_base}/v1/ws"),
                };
                let (mut ws_stream, _) = tokio_tungstenite::connect_async(&ws_url)
                    .await
                    .map_err(|e| format!("connect WS {ws_url}: {e}"))?;

                let hello = ClientRequestFrame {
                    request_id: "hello-1".to_string(),
                    idempotency_key: None,
                    request: ClientRequest::Hello {
                        protocol_version: PROTOCOL_VERSION,
                        client: ClientIdentity {
                            client_id: format!("cli-{}", &Uuid::new_v4().simple().to_string()[..8]),
                            surface,
                            label: None,
                        },
                        token: bearer_token.clone(),
                    },
                };
                let hello_json = serde_json::to_string(&hello).map_err(|e| e.to_string())?;
                ws_stream
                    .send(WsMsg::Text(hello_json.into()))
                    .await
                    .map_err(|e| format!("send WS hello: {e}"))?;

                // Wait for HelloAck (or auth error).
                if let Some(Ok(WsMsg::Text(raw))) = ws_stream.next().await {
                    let parsed: DaemonWireFrame =
                        serde_json::from_str(&raw).map_err(|e| e.to_string())?;
                    if let DaemonWireFrame::Response {
                        ok: false,
                        error: Some(err),
                        ..
                    } = parsed
                    {
                        return Err(format!("WS auth failed ({:?}): {}", err.code, err.message));
                    }
                }

                let sub_json = serde_json::to_string(&sub_frame).map_err(|e| e.to_string())?;
                ws_stream
                    .send(WsMsg::Text(sub_json.into()))
                    .await
                    .map_err(|e| format!("send WS subscribe: {e}"))?;

                let task = tokio::spawn(async move {
                    while let Some(msg) = ws_stream.next().await {
                        match msg {
                            Ok(WsMsg::Text(raw)) => {
                                if let Ok(frame) = serde_json::from_str::<DaemonWireFrame>(&raw)
                                    && tx.send(frame).is_err()
                                {
                                    break;
                                }
                            }
                            Ok(WsMsg::Close(_)) | Err(_) => break,
                            _ => {}
                        }
                    }
                });
                Ok(EventStreamHandle { rx, _task: task })
            }
        }
    }

    // --- Typed Ergonomic Helpers ---

    pub async fn health(&self) -> Result<DaemonHealthDto, String> {
        match self.call(ClientRequest::GetHealth, None).await? {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Health(h)),
                ..
            } => Ok(h),
            other => Err(format!("unexpected health response: {other:?}")),
        }
    }

    pub async fn list_chats(&self, limit: usize) -> Result<Vec<ChatStackSummaryDto>, String> {
        match self.call(ClientRequest::ListChats { limit }, None).await? {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Chats { chats }),
                ..
            } => Ok(chats),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected list_chats response: {other:?}")),
        }
    }

    pub async fn create_chat(&self, title: Option<String>) -> Result<ChatStackSummaryDto, String> {
        match self.call(ClientRequest::CreateChat { title }, None).await? {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::ChatCreated(chat)),
                ..
            } => Ok(chat),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected create_chat response: {other:?}")),
        }
    }

    pub async fn search_chat_archive(
        &self,
        query: String,
        destination: Option<String>,
        exclude_destination: Option<String>,
        limit: usize,
    ) -> Result<(String, Vec<ChatArchiveSearchHitDto>), String> {
        match self
            .call(
                ClientRequest::SearchChatArchive {
                    query,
                    destination,
                    exclude_destination,
                    limit,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::ChatArchiveSearch { query, hits }),
                ..
            } => Ok((query, hits)),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected search_chat_archive response: {other:?}")),
        }
    }

    pub async fn cluster_status(&self) -> Result<ClusterStatus, String> {
        match self.call(ClientRequest::GetClusterStatus, None).await? {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::ClusterStatus(c)),
                ..
            } => Ok(c),
            other => Err(format!("unexpected cluster response: {other:?}")),
        }
    }

    pub async fn send_message(
        &self,
        content: impl Into<String>,
        destination: Option<String>,
        surface: ClientSurface,
        idempotency_key: Option<String>,
    ) -> Result<(String, u64, EventCursor, bool), String> {
        self.send_message_targeted(content, destination, surface, idempotency_key, None)
            .await
    }

    pub async fn send_message_targeted(
        &self,
        content: impl Into<String>,
        destination: Option<String>,
        surface: ClientSurface,
        idempotency_key: Option<String>,
        target_worker: Option<String>,
    ) -> Result<(String, u64, EventCursor, bool), String> {
        self.send_message_with_reply(
            content,
            destination,
            surface,
            idempotency_key,
            target_worker,
            None,
        )
        .await
    }

    pub async fn send_message_with_reply(
        &self,
        content: impl Into<String>,
        destination: Option<String>,
        surface: ClientSurface,
        idempotency_key: Option<String>,
        target_worker: Option<String>,
        reply_context: Option<anvil_protocol::ReplyContextDto>,
    ) -> Result<(String, u64, EventCursor, bool), String> {
        match self
            .call(
                ClientRequest::SendMessage {
                    content: content.into(),
                    sender: None,
                    destination,
                    source_surface: Some(surface),
                    target_worker,
                    reply_context,
                },
                idempotency_key,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload:
                    Some(ClientResponsePayload::MessageAccepted {
                        message_id,
                        history_seq,
                        cursor,
                        deduplicated,
                    }),
                ..
            } => Ok((message_id, history_seq, cursor, deduplicated)),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected send_message response: {other:?}")),
        }
    }

    pub async fn chat_timeline(
        &self,
        destination: Option<String>,
        before_seq: Option<u64>,
        after_seq: Option<u64>,
        limit: usize,
    ) -> Result<ChatTimelinePage, String> {
        match self
            .call(
                ClientRequest::GetChatTimeline {
                    destination,
                    before_seq,
                    after_seq,
                    limit,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::ChatTimeline(page)),
                ..
            } => Ok(page),
            other => Err(format!("unexpected chat_timeline response: {other:?}")),
        }
    }

    pub async fn pending_replies(
        &self,
        destination: Option<String>,
    ) -> Result<Vec<PendingReplyItem>, String> {
        match self
            .call(ClientRequest::GetPendingReplies { destination }, None)
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::PendingReplies { items }),
                ..
            } => Ok(items),
            other => Err(format!("unexpected pending_replies response: {other:?}")),
        }
    }

    pub async fn list_question_prompts(
        &self,
        destination: Option<String>,
        include_resolved: bool,
    ) -> Result<Vec<QuestionPromptDto>, String> {
        match self
            .call(
                ClientRequest::ListQuestionPrompts {
                    destination,
                    include_resolved,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::QuestionPrompts { prompts }),
                ..
            } => Ok(prompts),
            other => Err(format!("unexpected list_question_prompts response: {other:?}")),
        }
    }

    pub async fn answer_question(
        &self,
        prompt_id: impl Into<String>,
        answers: Vec<QuestionAnswerDto>,
        destination: Option<String>,
    ) -> Result<QuestionPromptDto, String> {
        match self
            .call(
                ClientRequest::AnswerQuestion {
                    prompt_id: prompt_id.into(),
                    answers,
                    destination,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::QuestionPrompt(prompt)),
                ..
            } => Ok(prompt),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected answer_question response: {other:?}")),
        }
    }

    pub async fn dismiss_question(
        &self,
        prompt_id: impl Into<String>,
        reason: Option<String>,
    ) -> Result<QuestionPromptDto, String> {
        match self
            .call(
                ClientRequest::DismissQuestion {
                    prompt_id: prompt_id.into(),
                    reason,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::QuestionPrompt(prompt)),
                ..
            } => Ok(prompt),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected dismiss_question response: {other:?}")),
        }
    }

    pub async fn list_projects(&self) -> Result<Vec<ProjectOverviewDto>, String> {
        match self.call(ClientRequest::ListProjects, None).await? {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Projects { projects }),
                ..
            } => Ok(projects),
            other => Err(format!("unexpected projects response: {other:?}")),
        }
    }

    pub async fn create_pairing_code(
        &self,
        label: impl Into<String>,
        surface: ClientSurface,
        ttl_secs: u64,
    ) -> Result<PairingCodeDto, String> {
        self.create_pairing_code_with_scopes(label, surface, ttl_secs, Vec::new())
            .await
    }

    pub async fn create_pairing_code_with_scopes(
        &self,
        label: impl Into<String>,
        surface: ClientSurface,
        ttl_secs: u64,
        scopes: Vec<AuthScope>,
    ) -> Result<PairingCodeDto, String> {
        match self
            .call(
                ClientRequest::CreatePairingCode {
                    label: label.into(),
                    surface,
                    ttl_secs,
                    scopes,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::PairingCode(code)),
                ..
            } => Ok(code),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected pairing response: {other:?}")),
        }
    }

    pub async fn update_device_scopes(
        &self,
        device_id: &str,
        scopes: Vec<AuthScope>,
    ) -> Result<PairedDeviceDto, String> {
        match self
            .call(
                ClientRequest::UpdateDeviceScopes {
                    device_id: device_id.to_string(),
                    scopes,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Device(dev)),
                ..
            } => Ok(dev),
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Json(v)),
                ..
            } => serde_json::from_value(v).map_err(|e| format!("decode updated device: {e}")),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected update_device_scopes response: {other:?}")),
        }
    }

    pub async fn list_active_sessions(&self) -> Result<Vec<ActiveSessionDto>, String> {
        match self.call(ClientRequest::ListActiveSessions, None).await? {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::ActiveSessions { sessions }),
                ..
            } => Ok(sessions),
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Json(v)),
                ..
            } => {
                let arr = v.get("sessions").cloned().unwrap_or(v);
                serde_json::from_value(arr).map_err(|e| format!("decode sessions: {e}"))
            }
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected list_active_sessions response: {other:?}")),
        }
    }

    pub async fn disconnect_session(&self, session_id: &str) -> Result<String, String> {
        match self
            .call(
                ClientRequest::DisconnectSession {
                    session_id: session_id.to_string(),
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Ack { message }),
                ..
            } => Ok(message),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected disconnect_session response: {other:?}")),
        }
    }

    pub async fn claim_pairing_code_http(
        base_url: &str,
        code: &str,
        label: Option<String>,
        surface: Option<ClientSurface>,
    ) -> Result<ClaimedDeviceTokenDto, String> {
        let url = format!("{}/v1/pair/claim", base_url.trim_end_matches('/'));
        let resp = reqwest::Client::new()
            .post(&url)
            .json(&serde_json::json!({
                "code": code,
                "label": label,
                "surface": surface,
            }))
            .send()
            .await
            .map_err(|e| format!("POST {url}: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("claim failed with HTTP {}", resp.status()));
        }
        resp.json::<ClaimedDeviceTokenDto>()
            .await
            .map_err(|e| format!("parse claimed token: {e}"))
    }

    pub async fn list_devices(&self) -> Result<Vec<PairedDeviceDto>, String> {
        match self.call(ClientRequest::ListDevices, None).await? {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Devices { devices }),
                ..
            } => Ok(devices),
            other => Err(format!("unexpected devices response: {other:?}")),
        }
    }

    pub async fn revoke_device(&self, device_id: &str) -> Result<String, String> {
        match self
            .call(
                ClientRequest::RevokeDevice {
                    device_id: device_id.to_string(),
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Ack { message }),
                ..
            } => Ok(message),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected revoke response: {other:?}")),
        }
    }

    pub async fn sync_project_workspace(
        &self,
        project_id: &str,
        target_worker: &str,
        source_worker: Option<String>,
        target_path: Option<String>,
        promote_primary: bool,
    ) -> Result<serde_json::Value, String> {
        self.sync_project_workspace_with_options(
            project_id,
            target_worker,
            source_worker,
            target_path,
            promote_primary,
            false,
            false,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn sync_project_workspace_with_options(
        &self,
        project_id: &str,
        target_worker: &str,
        source_worker: Option<String>,
        target_path: Option<String>,
        promote_primary: bool,
        force_overwrite: bool,
        create_backup_ref: bool,
    ) -> Result<serde_json::Value, String> {
        match self
            .call(
                ClientRequest::SyncProjectWorkspace {
                    project_id: project_id.to_string(),
                    target_worker: target_worker.to_string(),
                    source_worker,
                    target_path,
                    promote_primary,
                    force_overwrite,
                    create_backup_ref,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Json(v)),
                ..
            } => Ok(v),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected sync response: {other:?}")),
        }
    }

    pub async fn list_workspace_sync_conflicts(
        &self,
        project_id: Option<String>,
    ) -> Result<Vec<WorkspaceSyncConflictDto>, String> {
        match self
            .call(ClientRequest::ListWorkspaceSyncConflicts { project_id }, None)
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::WorkspaceSyncConflicts { conflicts }),
                ..
            } => Ok(conflicts),
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Json(v)),
                ..
            } => {
                let arr = v.get("conflicts").cloned().unwrap_or(v);
                serde_json::from_value(arr).map_err(|e| format!("decode sync conflicts: {e}"))
            }
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected list_workspace_sync_conflicts response: {other:?}")),
        }
    }

    pub async fn resolve_workspace_sync_conflict(
        &self,
        conflict_id: &str,
        resolution: WorkspaceSyncResolution,
    ) -> Result<serde_json::Value, String> {
        match self
            .call(
                ClientRequest::ResolveWorkspaceSyncConflict {
                    conflict_id: conflict_id.to_string(),
                    resolution,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Ack { message }),
                ..
            } => Ok(serde_json::json!({ "ok": true, "message": message })),
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Json(v)),
                ..
            } => Ok(v),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected resolve_workspace_sync_conflict response: {other:?}")),
        }
    }

    pub async fn inspect_replica_recovery(
        &self,
        project_id: &str,
    ) -> Result<anvil_protocol::ReplicaRecoveryAssessmentDto, String> {
        match self
            .call(
                ClientRequest::InspectReplicaRecovery {
                    project_id: project_id.to_string(),
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Json(v)),
                ..
            } => serde_json::from_value(v)
                .map_err(|e| format!("decode replica recovery assessment: {e}")),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected inspect_replica_recovery response: {other:?}")),
        }
    }

    pub async fn promote_replica_for_recovery(
        &self,
        project_id: &str,
        target_worker: Option<String>,
        force: bool,
    ) -> Result<serde_json::Value, String> {
        match self
            .call(
                ClientRequest::PromoteReplicaForRecovery {
                    project_id: project_id.to_string(),
                    target_worker,
                    force,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Json(v)),
                ..
            } => Ok(v),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected promote_replica_for_recovery response: {other:?}")),
        }
    }

    pub async fn reconcile_cluster(
        &self,
        strategy: ReconciliationStrategy,
    ) -> Result<serde_json::Value, String> {
        match self
            .call(ClientRequest::ReconcileCluster { strategy }, None)
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Ack { message }),
                ..
            } => Ok(serde_json::json!({ "ok": true, "message": message })),
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Json(v)),
                ..
            } => Ok(v),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected reconcile_cluster response: {other:?}")),
        }
    }

    pub async fn retry_message_processing(
        &self,
        message_id: &str,
        destination: Option<String>,
    ) -> Result<serde_json::Value, String> {
        match self
            .call(
                ClientRequest::RetryMessageProcessing {
                    message_id: message_id.to_string(),
                    destination,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Ack { message }),
                ..
            } => Ok(serde_json::json!({ "ok": true, "message": message })),
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Json(v)),
                ..
            } => Ok(v),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected retry_message_processing response: {other:?}")),
        }
    }

    pub async fn fetch_events_page(
        &self,
        after_seq: u64,
        limit: usize,
        topics: Vec<SubscriptionTopic>,
        destination: Option<String>,
    ) -> Result<serde_json::Value, String> {
        match self
            .call(
                ClientRequest::FetchEventsPage {
                    after_seq,
                    limit,
                    topics,
                    destination,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload:
                    Some(ClientResponsePayload::EventsPage {
                        events,
                        next_after_seq,
                        has_more,
                        head_cursor,
                        state_epoch,
                    }),
                ..
            } => Ok(serde_json::json!({
                "events": events,
                "next_after_seq": next_after_seq,
                "has_more": has_more,
                "head_cursor": head_cursor,
                "state_epoch": state_epoch,
            })),
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Json(v)),
                ..
            } => Ok(v),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected fetch_events_page response: {other:?}")),
        }
    }

    pub async fn claim_next_work(&self, project_id: &str) -> Result<serde_json::Value, String> {
        match self
            .call(
                ClientRequest::ClaimNextWork {
                    project_id: project_id.to_string(),
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Json(v)),
                ..
            } => Ok(v),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected claim_next_work response: {other:?}")),
        }
    }

    pub async fn update_work_progress(
        &self,
        project_id: &str,
        work_item_id: Option<String>,
        summary: String,
    ) -> Result<serde_json::Value, String> {
        match self
            .call(
                ClientRequest::UpdateWorkProgress {
                    project_id: project_id.to_string(),
                    work_item_id,
                    summary,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Json(v)),
                ..
            } => Ok(v),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected update_work_progress response: {other:?}")),
        }
    }

    pub async fn steer_work(
        &self,
        project_id: &str,
        work_item_id: Option<String>,
        note: String,
    ) -> Result<serde_json::Value, String> {
        match self
            .call(
                ClientRequest::SteerWork {
                    project_id: project_id.to_string(),
                    work_item_id,
                    note,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Json(v)),
                ..
            } => Ok(v),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected steer_work response: {other:?}")),
        }
    }

    pub async fn complete_work(
        &self,
        project_id: &str,
        work_item_id: Option<String>,
        summary: String,
    ) -> Result<serde_json::Value, String> {
        match self
            .call(
                ClientRequest::CompleteWork {
                    project_id: project_id.to_string(),
                    work_item_id,
                    summary,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Json(v)),
                ..
            } => Ok(v),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected complete_work response: {other:?}")),
        }
    }

    pub async fn fail_work(
        &self,
        project_id: &str,
        work_item_id: Option<String>,
        reason: String,
    ) -> Result<serde_json::Value, String> {
        match self
            .call(
                ClientRequest::FailWork {
                    project_id: project_id.to_string(),
                    work_item_id,
                    reason,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Json(v)),
                ..
            } => Ok(v),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected fail_work response: {other:?}")),
        }
    }

    pub async fn cancel_work(
        &self,
        project_id: &str,
        work_item_id: Option<String>,
        reason: String,
    ) -> Result<serde_json::Value, String> {
        match self
            .call(
                ClientRequest::CancelWork {
                    project_id: project_id.to_string(),
                    work_item_id,
                    reason,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Json(v)),
                ..
            } => Ok(v),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected cancel_work response: {other:?}")),
        }
    }

    pub async fn reroute_work(
        &self,
        from_project_id: &str,
        work_item_id: Option<String>,
        to_project_id: &str,
        reason: Option<String>,
    ) -> Result<serde_json::Value, String> {
        match self
            .call(
                ClientRequest::RerouteWork {
                    from_project_id: from_project_id.to_string(),
                    work_item_id,
                    to_project_id: to_project_id.to_string(),
                    reason,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Json(v)),
                ..
            } => Ok(v),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected reroute_work response: {other:?}")),
        }
    }

    pub async fn dismiss_git_repo(&self, project_id: &str) -> Result<serde_json::Value, String> {
        match self
            .call(
                ClientRequest::DismissGitRepo {
                    project_id: project_id.to_string(),
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Project(project)),
                ..
            } => serde_json::to_value(project).map_err(|e| format!("encode project: {e}")),
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Json(v)),
                ..
            } => Ok(v),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected dismiss_git_repo response: {other:?}")),
        }
    }

    pub async fn get_project_threads(&self, project_id: &str) -> Result<serde_json::Value, String> {
        match self
            .call(
                ClientRequest::GetProjectThreads {
                    project_id: project_id.to_string(),
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Json(v)),
                ..
            } => Ok(v),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected get_project_threads response: {other:?}")),
        }
    }

    pub async fn get_project_harness_events(
        &self,
        project_id: &str,
        limit: usize,
    ) -> Result<serde_json::Value, String> {
        match self
            .call(
                ClientRequest::GetProjectHarnessEvents {
                    project_id: project_id.to_string(),
                    limit,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Json(v)),
                ..
            } => Ok(v),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected get_project_harness_events response: {other:?}")),
        }
    }

    pub async fn get_project_evidence(&self, project_id: &str) -> Result<serde_json::Value, String> {
        match self
            .call(
                ClientRequest::GetProjectEvidence {
                    project_id: project_id.to_string(),
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Json(v)),
                ..
            } => Ok(v),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected get_project_evidence response: {other:?}")),
        }
    }

    pub async fn get_project_leases(
        &self,
        project_id: &str,
        limit: usize,
    ) -> Result<serde_json::Value, String> {
        match self
            .call(
                ClientRequest::GetProjectLeases {
                    project_id: project_id.to_string(),
                    limit,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Json(v)),
                ..
            } => Ok(v),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected get_project_leases response: {other:?}")),
        }
    }

    pub async fn inspect_workspace_fs_tree(
        &self,
        project_id: &str,
        worker_id: Option<String>,
        workspace_path: Option<String>,
        worktree_path: Option<String>,
        include_worktrees: bool,
    ) -> Result<PeerFsTreeResponse, String> {
        match self
            .call(
                ClientRequest::InspectWorkspaceFsTree {
                    project_id: project_id.to_string(),
                    worker_id,
                    workspace_path,
                    worktree_path,
                    include_worktrees,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::WorkspaceFsTree(resp)),
                ..
            } => Ok(resp),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected fs tree response: {other:?}")),
        }
    }

    pub async fn inspect_workspace_file_diff(
        &self,
        project_id: &str,
        worker_id: Option<String>,
        workspace_path: Option<String>,
        worktree_path: Option<String>,
        path: &str,
    ) -> Result<PeerFsDiffResponse, String> {
        match self
            .call(
                ClientRequest::InspectWorkspaceFileDiff {
                    project_id: project_id.to_string(),
                    worker_id,
                    workspace_path,
                    worktree_path,
                    path: path.to_string(),
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::WorkspaceFileDiff(resp)),
                ..
            } => Ok(resp),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected fs diff response: {other:?}")),
        }
    }

    pub async fn inspect_subscription_quotas(
        &self,
        refresh: bool,
    ) -> Result<SubscriptionQuotasSnapshot, String> {
        match self
            .call(ClientRequest::InspectSubscriptionQuotas { refresh }, None)
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::SubscriptionQuotas(snap)),
                ..
            } => Ok(snap),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected quotas response: {other:?}")),
        }
    }

    pub async fn get_cluster_doctor(&self) -> Result<anvil_protocol::ClusterDoctorReport, String> {
        match self.call(ClientRequest::GetClusterDoctor, None).await? {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::ClusterDoctor(report)),
                ..
            } => Ok(report),
            DaemonWireFrame::Response { error: Some(err), .. } => {
                Err(format!("{:?}: {}", err.code, err.message))
            }
            other => Err(format!("unexpected cluster doctor response: {other:?}")),
        }
    }

    pub async fn inspect_node_resources(
        &self,
        target_node: Option<String>,
    ) -> Result<ClusterResourcesSnapshot, String> {
        match self
            .call(ClientRequest::InspectNodeResources { target_node }, None)
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::NodeResources(snap)),
                ..
            } => Ok(snap),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected node resources response: {other:?}")),
        }
    }

    pub async fn goal_director_overview(
        &self,
        days: u32,
    ) -> Result<anvil_protocol::GoalDirectorOverviewDto, String> {
        match self
            .call(ClientRequest::GetGoalDirectorOverview { days }, None)
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::GoalDirectorOverview(ov)),
                ..
            } => Ok(ov),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected goal overview response: {other:?}")),
        }
    }

    pub async fn upsert_global_goal(
        &self,
        goal: anvil_protocol::GlobalGoalDto,
    ) -> Result<anvil_protocol::GlobalGoalDto, String> {
        match self
            .call(ClientRequest::UpsertGlobalGoal { goal }, None)
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::GlobalGoal { goal: saved }),
                ..
            } => Ok(saved),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected upsert goal response: {other:?}")),
        }
    }

    pub async fn delete_global_goal(&self, goal_id: String) -> Result<String, String> {
        match self
            .call(ClientRequest::DeleteGlobalGoal { goal_id }, None)
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Ack { message }),
                ..
            } => Ok(message),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected delete goal response: {other:?}")),
        }
    }

    pub async fn update_goal_director_config(
        &self,
        config: anvil_protocol::GoalDirectorConfigDto,
    ) -> Result<anvil_protocol::GoalDirectorConfigDto, String> {
        match self
            .call(ClientRequest::UpdateGoalDirectorConfig { config }, None)
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::GoalDirectorConfig(saved)),
                ..
            } => Ok(saved),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected goal config response: {other:?}")),
        }
    }

    pub async fn get_model_expertise_kb(&self) -> Result<anvil_protocol::ModelExpertiseKbDto, String> {
        match self.call(ClientRequest::GetModelExpertiseKb, None).await? {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::ModelExpertiseKb(kb)),
                ..
            } => Ok(kb),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected model expertise KB response: {other:?}")),
        }
    }

    pub async fn update_model_expertise_kb(
        &self,
        kb: anvil_protocol::ModelExpertiseKbDto,
    ) -> Result<anvil_protocol::ModelExpertiseKbDto, String> {
        match self
            .call(ClientRequest::UpdateModelExpertiseKb { kb }, None)
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::ModelExpertiseKb(saved)),
                ..
            } => Ok(saved),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected update model expertise KB response: {other:?}")),
        }
    }

    pub async fn trigger_goal_director_sweep(
        &self,
        reason: Option<String>,
        force: bool,
    ) -> Result<serde_json::Value, String> {
        match self
            .call(ClientRequest::TriggerGoalDirectorSweep { reason, force }, None)
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Json(val)),
                ..
            } => Ok(val),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected goal sweep response: {other:?}")),
        }
    }

    pub async fn veto_goal_dispatch(
        &self,
        dispatch_id: String,
        reason: Option<String>,
    ) -> Result<anvil_protocol::GoalDispatchDto, String> {
        match self
            .call(
                ClientRequest::VetoGoalDispatch {
                    dispatch_id,
                    reason,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::GoalDispatch(d)),
                ..
            } => Ok(d),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected veto dispatch response: {other:?}")),
        }
    }

    pub async fn execute_goal_dispatch_now(
        &self,
        dispatch_id: String,
    ) -> Result<anvil_protocol::GoalDispatchDto, String> {
        match self
            .call(ClientRequest::ExecuteGoalDispatchNow { dispatch_id }, None)
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::GoalDispatch(d)),
                ..
            } => Ok(d),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected execute dispatch response: {other:?}")),
        }
    }

    pub async fn daily_usage_analytics(
        &self,
        days: u32,
    ) -> Result<anvil_protocol::DailyUsageAnalyticsDto, String> {
        match self
            .call(ClientRequest::GetDailyUsageAnalytics { days }, None)
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::DailyUsageAnalytics(a)),
                ..
            } => Ok(a),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected usage analytics response: {other:?}")),
        }
    }

    pub async fn run_ops_code(
        &self,
        request: OpsCodeExecRequest,
    ) -> Result<OpsCodeBatchResult, String> {
        match self.call(ClientRequest::RunOpsCode { request }, None).await? {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::OpsCodeResult(batch)),
                ..
            } => Ok(batch),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected ops code response: {other:?}")),
        }
    }

    pub async fn cancel_ops_code(&self, exec_id: &str) -> Result<String, String> {
        match self
            .call(
                ClientRequest::CancelOpsCode {
                    exec_id: exec_id.to_string(),
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Ack { message }),
                ..
            } => Ok(message),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected ops cancel response: {other:?}")),
        }
    }

    pub async fn ops_policy(&self) -> Result<OpsPolicySummary, String> {
        match self.call(ClientRequest::GetOpsPolicy, None).await? {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::OpsPolicy(policy)),
                ..
            } => Ok(policy),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected ops policy response: {other:?}")),
        }
    }

    pub async fn list_browser_handoffs(&self) -> Result<Vec<BrowserHandoffSessionDto>, String> {
        match self.call(ClientRequest::ListBrowserHandoffs, None).await? {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::BrowserHandoffs { sessions }),
                ..
            } => Ok(sessions),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected browser handoffs response: {other:?}")),
        }
    }

    pub async fn capture_browser_handoff_frame(
        &self,
        session_id: &str,
    ) -> Result<BrowserHandoffFrameDto, String> {
        match self
            .call(
                ClientRequest::CaptureBrowserHandoffFrame {
                    session_id: session_id.to_string(),
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::BrowserHandoffFrame(frame)),
                ..
            } => Ok(frame),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected browser frame response: {other:?}")),
        }
    }

    pub async fn dispatch_browser_handoff_input(
        &self,
        session_id: &str,
        input: BrowserHandoffInput,
    ) -> Result<BrowserHandoffFrameDto, String> {
        match self
            .call(
                ClientRequest::DispatchBrowserHandoffInput {
                    session_id: session_id.to_string(),
                    input,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::BrowserHandoffFrame(frame)),
                ..
            } => Ok(frame),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected browser input response: {other:?}")),
        }
    }

    pub async fn relay_browser_oauth_callback(
        &self,
        session_id: &str,
        callback_url: &str,
    ) -> Result<String, String> {
        match self
            .call(
                ClientRequest::RelayBrowserOAuthCallback {
                    session_id: session_id.to_string(),
                    callback_url: callback_url.to_string(),
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Ack { message }),
                ..
            } => Ok(message),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected oauth relay response: {other:?}")),
        }
    }

    pub async fn complete_browser_handoff(
        &self,
        session_id: &str,
        note: Option<String>,
    ) -> Result<BrowserHandoffSessionDto, String> {
        match self
            .call(
                ClientRequest::CompleteBrowserHandoff {
                    session_id: session_id.to_string(),
                    note,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::BrowserHandoff(session)),
                ..
            } => Ok(session),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected complete handoff response: {other:?}")),
        }
    }

    pub async fn close_browser_handoff(
        &self,
        session_id: &str,
    ) -> Result<BrowserHandoffSessionDto, String> {
        match self
            .call(
                ClientRequest::CloseBrowserHandoff {
                    session_id: session_id.to_string(),
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::BrowserHandoff(session)),
                ..
            } => Ok(session),
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(format!("{:?}: {}", err.code, err.message)),
            other => Err(format!("unexpected close handoff response: {other:?}")),
        }
    }

    // --- Runtime Profiles & Immutable Snapshots ---

    pub async fn list_profiles(&self) -> Result<ProfileCatalogDto, String> {
        match self.call(ClientRequest::ListProfiles, None).await? {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::ProfileCatalog(catalog)),
                ..
            } => Ok(catalog),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected list_profiles response: {other:?}")),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_profile(
        &self,
        name: String,
        description: Option<String>,
        tags: Vec<String>,
        seed_mode: ProfileSeedMode,
        source_profile_id: Option<String>,
        source_snapshot_id: Option<String>,
        switch_immediately: bool,
    ) -> Result<ProfileCatalogDto, String> {
        match self
            .call(
                ClientRequest::CreateProfile {
                    name,
                    description,
                    tags,
                    seed_mode,
                    source_profile_id,
                    source_snapshot_id,
                    switch_immediately,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::ProfileCatalog(catalog)),
                ..
            } => Ok(catalog),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected create_profile response: {other:?}")),
        }
    }

    pub async fn switch_profile(&self, profile_id: &str) -> Result<ProfileCatalogDto, String> {
        match self
            .call(
                ClientRequest::SwitchProfile {
                    profile_id: profile_id.to_string(),
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::ProfileCatalog(catalog)),
                ..
            } => Ok(catalog),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected switch_profile response: {other:?}")),
        }
    }

    pub async fn update_profile(
        &self,
        profile_id: &str,
        name: Option<String>,
        description: Option<String>,
        tags: Option<Vec<String>>,
    ) -> Result<RuntimeProfileDto, String> {
        match self
            .call(
                ClientRequest::UpdateProfile {
                    profile_id: profile_id.to_string(),
                    name,
                    description,
                    tags,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::RuntimeProfile(profile)),
                ..
            } => Ok(profile),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected update_profile response: {other:?}")),
        }
    }

    pub async fn delete_profile(&self, profile_id: &str) -> Result<ProfileCatalogDto, String> {
        match self
            .call(
                ClientRequest::DeleteProfile {
                    profile_id: profile_id.to_string(),
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::ProfileCatalog(catalog)),
                ..
            } => Ok(catalog),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected delete_profile response: {other:?}")),
        }
    }

    pub async fn capture_snapshot(
        &self,
        name: Option<String>,
        description: Option<String>,
        tags: Vec<String>,
    ) -> Result<RuntimeSnapshotDto, String> {
        self.capture_snapshot_with_options(name, description, tags, false, None)
            .await
    }

    pub async fn capture_snapshot_with_options(
        &self,
        name: Option<String>,
        description: Option<String>,
        tags: Vec<String>,
        incremental: bool,
        base_snapshot_id: Option<String>,
    ) -> Result<RuntimeSnapshotDto, String> {
        match self
            .call(
                ClientRequest::CaptureSnapshot {
                    name,
                    description,
                    tags,
                    incremental,
                    base_snapshot_id,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::RuntimeSnapshot(snap)),
                ..
            } => Ok(snap),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected capture_snapshot response: {other:?}")),
        }
    }

    pub async fn restore_snapshot(
        &self,
        snapshot_id: &str,
        backup_current: bool,
    ) -> Result<ProfileCatalogDto, String> {
        match self
            .call(
                ClientRequest::RestoreSnapshot {
                    snapshot_id: snapshot_id.to_string(),
                    backup_current,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::ProfileCatalog(catalog)),
                ..
            } => Ok(catalog),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected restore_snapshot response: {other:?}")),
        }
    }

    pub async fn update_snapshot(
        &self,
        snapshot_id: &str,
        name: Option<String>,
        description: Option<String>,
        tags: Option<Vec<String>>,
    ) -> Result<RuntimeSnapshotDto, String> {
        match self
            .call(
                ClientRequest::UpdateSnapshot {
                    snapshot_id: snapshot_id.to_string(),
                    name,
                    description,
                    tags,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::RuntimeSnapshot(snap)),
                ..
            } => Ok(snap),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected update_snapshot response: {other:?}")),
        }
    }

    pub async fn delete_snapshot(&self, snapshot_id: &str) -> Result<ProfileCatalogDto, String> {
        match self
            .call(
                ClientRequest::DeleteSnapshot {
                    snapshot_id: snapshot_id.to_string(),
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::ProfileCatalog(catalog)),
                ..
            } => Ok(catalog),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected delete_snapshot response: {other:?}")),
        }
    }

    // --- ANV-14..ANV-24 Workbench Typed Helpers ---

    pub async fn inspect_building_execution(
        &self,
        building_id: &str,
        limit: usize,
    ) -> Result<anvil_protocol::BuildingDebugSnapshotDto, String> {
        match self
            .call(
                ClientRequest::InspectBuildingExecution {
                    building_id: building_id.to_string(),
                    limit,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::BuildingDebugSnapshot(snap)),
                ..
            } => Ok(snap),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected inspect_building_execution response: {other:?}")),
        }
    }

    pub async fn inspect_context_composition(
        &self,
        project_id: Option<String>,
        target_role: &str,
        harness: Option<String>,
    ) -> Result<anvil_protocol::ContextCompositionReportDto, String> {
        match self
            .call(
                ClientRequest::InspectContextComposition {
                    project_id,
                    target_role: target_role.to_string(),
                    harness,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::ContextComposition(report)),
                ..
            } => Ok(report),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected inspect_context_composition response: {other:?}")),
        }
    }

    pub async fn list_system_prompts(
        &self,
    ) -> Result<anvil_protocol::SystemPromptCatalogDto, String> {
        match self.call(ClientRequest::ListSystemPrompts, None).await? {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::SystemPromptCatalog(catalog)),
                ..
            } => Ok(catalog),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected list_system_prompts response: {other:?}")),
        }
    }

    pub async fn get_message_trace(
        &self,
        message_id: &str,
    ) -> Result<anvil_protocol::MessageTraceDto, String> {
        match self
            .call(
                ClientRequest::GetMessageTrace {
                    message_id: message_id.to_string(),
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::MessageTrace(trace)),
                ..
            } => Ok(trace),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected get_message_trace response: {other:?}")),
        }
    }

    pub async fn list_recent_message_traces(
        &self,
        limit: usize,
    ) -> Result<Vec<anvil_protocol::MessageTraceSummaryDto>, String> {
        match self
            .call(ClientRequest::ListRecentMessageTraces { limit }, None)
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::MessageTraces { traces }),
                ..
            } => Ok(traces),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected list_recent_message_traces response: {other:?}")),
        }
    }

    pub async fn get_execution_inbox(&self) -> Result<anvil_protocol::ExecutionInboxDto, String> {
        match self.call(ClientRequest::GetExecutionInbox, None).await? {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::ExecutionInbox(inbox)),
                ..
            } => Ok(inbox),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected get_execution_inbox response: {other:?}")),
        }
    }

    pub async fn dismiss_inbox_entry(
        &self,
        entry_id: &str,
        fingerprint: Option<String>,
        snooze_secs: Option<u64>,
    ) -> Result<String, String> {
        match self
            .call(
                ClientRequest::DismissInboxEntry {
                    entry_id: entry_id.to_string(),
                    fingerprint,
                    snooze_secs,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Ack { message }),
                ..
            } => Ok(message),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected dismiss_inbox_entry response: {other:?}")),
        }
    }

    pub async fn trigger_inbox_curation(
        &self,
        force: bool,
    ) -> Result<anvil_protocol::ExecutionInboxDto, String> {
        match self
            .call(ClientRequest::TriggerInboxCuration { force }, None)
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::ExecutionInbox(inbox)),
                ..
            } => Ok(inbox),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected trigger_inbox_curation response: {other:?}")),
        }
    }

    pub async fn restore_inbox_curation(
        &self,
        entry_id: &str,
    ) -> Result<anvil_protocol::ExecutionInboxDto, String> {
        match self
            .call(
                ClientRequest::RestoreInboxCuration {
                    entry_id: entry_id.to_string(),
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::ExecutionInbox(inbox)),
                ..
            } => Ok(inbox),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected restore_inbox_curation response: {other:?}")),
        }
    }

    pub async fn get_inbox_steward_config(
        &self,
    ) -> Result<anvil_protocol::InboxStewardConfigDto, String> {
        match self.call(ClientRequest::GetInboxStewardConfig, None).await? {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::InboxStewardConfig(cfg)),
                ..
            } => Ok(cfg),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!(
                "unexpected get_inbox_steward_config response: {other:?}"
            )),
        }
    }

    pub async fn update_inbox_steward_config(
        &self,
        config: anvil_protocol::InboxStewardConfigDto,
    ) -> Result<anvil_protocol::InboxStewardConfigDto, String> {
        match self
            .call(ClientRequest::UpdateInboxStewardConfig { config }, None)
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::InboxStewardConfig(cfg)),
                ..
            } => Ok(cfg),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!(
                "unexpected update_inbox_steward_config response: {other:?}"
            )),
        }
    }

    pub async fn get_work_item_detail(
        &self,
        project_id: &str,
        work_item_id: &str,
    ) -> Result<anvil_protocol::WorkItemDetailDto, String> {
        match self
            .call(
                ClientRequest::GetWorkItemDetail {
                    project_id: project_id.to_string(),
                    work_item_id: work_item_id.to_string(),
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::WorkItemDetail(detail)),
                ..
            } => Ok(detail),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected get_work_item_detail response: {other:?}")),
        }
    }

    pub async fn list_all_work_items(
        &self,
        project_id: Option<String>,
    ) -> Result<serde_json::Value, String> {
        match self
            .call(ClientRequest::ListAllWorkItems { project_id }, None)
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Json(val)),
                ..
            } => Ok(val),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected list_all_work_items response: {other:?}")),
        }
    }

    pub async fn record_work_evidence(
        &self,
        project_id: &str,
        work_item_id: &str,
        evidence: anvil_protocol::WorkVerificationEvidenceDto,
    ) -> Result<anvil_protocol::WorkItemDetailDto, String> {
        match self
            .call(
                ClientRequest::RecordWorkEvidence {
                    project_id: project_id.to_string(),
                    work_item_id: work_item_id.to_string(),
                    evidence,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::WorkItemDetail(detail)),
                ..
            } => Ok(detail),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected record_work_evidence response: {other:?}")),
        }
    }

    pub async fn reopen_work(
        &self,
        project_id: &str,
        work_item_id: &str,
        reason: String,
    ) -> Result<anvil_protocol::WorkItemDetailDto, String> {
        match self
            .call(
                ClientRequest::ReopenWork {
                    project_id: project_id.to_string(),
                    work_item_id: work_item_id.to_string(),
                    reason,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::WorkItemDetail(detail)),
                ..
            } => Ok(detail),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected reopen_work response: {other:?}")),
        }
    }

    pub async fn acknowledge_work_review(
        &self,
        project_id: &str,
        work_item_id: &str,
        accepted: bool,
        note: Option<String>,
    ) -> Result<anvil_protocol::WorkItemDetailDto, String> {
        match self
            .call(
                ClientRequest::AcknowledgeWorkReview {
                    project_id: project_id.to_string(),
                    work_item_id: work_item_id.to_string(),
                    accepted,
                    note,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::WorkItemDetail(detail)),
                ..
            } => Ok(detail),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected acknowledge_work_review response: {other:?}")),
        }
    }

    pub async fn update_work_scope(
        &self,
        project_id: &str,
        work_item_id: &str,
        title: Option<String>,
        prompt: Option<String>,
        priority: Option<i32>,
        depends_on: Option<Vec<String>>,
    ) -> Result<anvil_protocol::WorkItemDetailDto, String> {
        match self
            .call(
                ClientRequest::UpdateWorkScope {
                    project_id: project_id.to_string(),
                    work_item_id: work_item_id.to_string(),
                    title,
                    prompt,
                    priority,
                    depends_on,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::WorkItemDetail(detail)),
                ..
            } => Ok(detail),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected update_work_scope response: {other:?}")),
        }
    }

    pub async fn list_execution_checkpoints(
        &self,
        project_id: Option<String>,
    ) -> Result<Vec<anvil_protocol::ExecutionCheckpointDto>, String> {
        match self
            .call(ClientRequest::ListExecutionCheckpoints { project_id }, None)
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::ExecutionCheckpoints { checkpoints }),
                ..
            } => Ok(checkpoints),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected list_execution_checkpoints response: {other:?}")),
        }
    }

    pub async fn capture_execution_checkpoint(
        &self,
        project_id: &str,
        thread_id: Option<String>,
        reason: Option<String>,
    ) -> Result<anvil_protocol::ExecutionCheckpointDto, String> {
        match self
            .call(
                ClientRequest::CaptureExecutionCheckpoint {
                    project_id: project_id.to_string(),
                    thread_id,
                    reason,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::ExecutionCheckpoint(cp)),
                ..
            } => Ok(cp),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected capture_execution_checkpoint response: {other:?}")),
        }
    }

    pub async fn assess_checkpoint_recovery(
        &self,
        checkpoint_id: &str,
    ) -> Result<anvil_protocol::CheckpointRecoveryAssessmentDto, String> {
        match self
            .call(
                ClientRequest::AssessCheckpointRecovery {
                    checkpoint_id: checkpoint_id.to_string(),
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::CheckpointRecoveryAssessment(a)),
                ..
            } => Ok(a),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected assess_checkpoint_recovery response: {other:?}")),
        }
    }

    pub async fn resume_from_checkpoint(
        &self,
        checkpoint_id: &str,
        target_worker_id: Option<String>,
        target_harness: Option<String>,
        target_model: Option<String>,
        extra_instructions: Option<String>,
    ) -> Result<anvil_protocol::CheckpointResumeResultDto, String> {
        match self
            .call(
                ClientRequest::ResumeFromCheckpoint {
                    checkpoint_id: checkpoint_id.to_string(),
                    target_worker_id,
                    target_harness,
                    target_model,
                    extra_instructions,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::CheckpointResumeResult(res)),
                ..
            } => Ok(res),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected resume_from_checkpoint response: {other:?}")),
        }
    }

    pub async fn execute_intervention(
        &self,
        action: anvil_protocol::InterventionActionDto,
    ) -> Result<anvil_protocol::InterventionRecordDto, String> {
        match self
            .call(ClientRequest::ExecuteIntervention { action }, None)
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Intervention(rec)),
                ..
            } => Ok(rec),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected execute_intervention response: {other:?}")),
        }
    }

    pub async fn list_interventions(
        &self,
        project_id: Option<String>,
        limit: usize,
    ) -> Result<Vec<anvil_protocol::InterventionRecordDto>, String> {
        match self
            .call(ClientRequest::ListInterventions { project_id, limit }, None)
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Interventions { interventions }),
                ..
            } => Ok(interventions),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected list_interventions response: {other:?}")),
        }
    }

    pub async fn get_cluster_capacity_report(
        &self,
        refresh_quotas: bool,
    ) -> Result<anvil_protocol::ClusterCapacityReportDto, String> {
        match self
            .call(ClientRequest::GetClusterCapacityReport { refresh_quotas }, None)
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::ClusterCapacityReport(rep)),
                ..
            } => Ok(rep),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected get_cluster_capacity_report response: {other:?}")),
        }
    }

    pub async fn branch_from_history(
        &self,
        name: String,
        source_snapshot_id: Option<String>,
        up_to_seq: Option<u64>,
        description: Option<String>,
        switch_immediately: bool,
    ) -> Result<anvil_protocol::HistoricalBranchResultDto, String> {
        match self
            .call(
                ClientRequest::BranchFromHistory {
                    name,
                    source_snapshot_id,
                    up_to_seq,
                    description,
                    switch_immediately,
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::HistoricalBranch(res)),
                ..
            } => Ok(res),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected branch_from_history response: {other:?}")),
        }
    }

    pub async fn resolve_pending_reply(&self, message_id: &str) -> Result<String, String> {
        match self
            .call(
                ClientRequest::ResolvePendingReply {
                    message_id: message_id.to_string(),
                },
                None,
            )
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Ack { message }),
                ..
            } => Ok(message),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected resolve_pending_reply response: {other:?}")),
        }
    }

    pub async fn cluster_update_status(
        &self,
    ) -> Result<anvil_protocol::ClusterUpdateStatusDto, String> {
        match self.call(ClientRequest::GetClusterUpdateStatus, None).await? {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::ClusterUpdateStatus(status)),
                ..
            } => Ok(status),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected cluster_update_status response: {other:?}")),
        }
    }

    pub async fn update_cluster_update_policy(
        &self,
        patch: anvil_protocol::ClusterUpdatePolicyPatch,
    ) -> Result<anvil_protocol::ClusterUpdatePolicy, String> {
        match self
            .call(ClientRequest::UpdateClusterUpdatePolicy { patch }, None)
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::ClusterUpdatePolicy(policy)),
                ..
            } => Ok(policy),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!(
                "unexpected update_cluster_update_policy response: {other:?}"
            )),
        }
    }

    pub async fn trigger_cluster_update_rollout(
        &self,
        request: anvil_protocol::ClusterUpdateRolloutRequest,
    ) -> Result<anvil_protocol::ClusterUpdateRolloutResponse, String> {
        match self
            .call(ClientRequest::TriggerClusterUpdateRollout { request }, None)
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::ClusterUpdateRollout(res)),
                ..
            } => Ok(res),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!(
                "unexpected trigger_cluster_update_rollout response: {other:?}"
            )),
        }
    }

    pub async fn rollback_peer_update(
        &self,
        request: anvil_protocol::ClusterUpdateRollbackRequest,
    ) -> Result<anvil_protocol::ClusterUpdateRollbackResponse, String> {
        match self
            .call(ClientRequest::RollbackPeerUpdate { request }, None)
            .await?
        {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::ClusterUpdateRollback(res)),
                ..
            } => Ok(res),
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => Err(err.message),
            other => Err(format!("unexpected rollback_peer_update response: {other:?}")),
        }
    }

    pub async fn collect_next_event(
        stream: &mut EventStreamHandle,
        timeout: Duration,
    ) -> Option<DaemonEventEnvelope> {
        let deadline = tokio::time::Instant::now() + timeout;
        while tokio::time::Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(rem, stream.recv()).await {
                Ok(Some(DaemonWireFrame::Event { envelope })) => return Some(envelope),
                Ok(Some(_)) => continue,
                _ => return None,
            }
        }
        None
    }
}
