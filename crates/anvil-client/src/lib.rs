//! Reusable Rust client speaking the `anvil-protocol` wire over EITHER:
//! - Local Unix Domain Socket (JSONL, trusted local operator), OR
//! - Remote HTTP + WebSocket (bearer token / paired device auth, works over NetBird/Tailscale/LAN).

#[cfg(all(unix, feature = "uds"))]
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
    RuntimeProfileDto, RuntimeSnapshotDto, StartHarnessLoginRequest, SubscriptionQuotasSnapshot,
    SubscriptionTopic,
    VoiceBriefingAgendaDto, VoiceCallChannel, VoiceCallRecordDto, VoiceConfigDto,
    VoiceConfigUpdateDto, VoiceProviderKind, VoiceSessionBootstrapDto, VoiceToolExecResponseDto,
    WireError, WireErrorCode, WorkspaceSyncConflictDto, WorkspaceSyncResolution,
};
use futures_util::{SinkExt, StreamExt};
#[cfg(all(unix, feature = "uds"))]
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
#[cfg(all(unix, feature = "uds"))]
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message as WsMsg;
use uuid::Uuid;

/// Convert an `http://` or `https://` daemon base URL into its matching `ws://` / `wss://` base.
pub fn to_ws_base_url(base_url: &str) -> String {
    if let Some(rest) = base_url.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = base_url.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        base_url.to_string()
    }
}

/// Percent-encode a query parameter value cleanly across CLI, Desktop, and Mobile clients.
pub fn url_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Normalize whitespace into a single line and truncate cleanly on UTF-8 char boundaries.
pub fn truncate_preview(raw: &str, max_chars: usize) -> String {
    let single_line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = single_line.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{taken}…")
    } else {
        taken
    }
}

/// Detect generic filler blocker questions that add no signal above the underlying handoff/blocker.
pub fn is_generic_blocker_question(q: &str) -> bool {
    let normalized = q
        .trim()
        .trim_end_matches(['?', '.', '!'])
        .to_ascii_lowercase();
    matches!(
        normalized.as_str(),
        "how would you like to proceed"
            | "what would you like to do"
            | "how should we proceed"
            | "how should i proceed"
            | "please confirm how to proceed"
    )
}

/// Canonical per-RPC HTTP timeout override shared by [`DaemonClient::call`], Desktop/Mobile
/// clients, and follower-to-leader RPC forwarding (`PeerMeshManager::forward_to_leader`).
pub fn request_http_timeout(req: &ClientRequest) -> Option<Duration> {
    match req {
        ClientRequest::RunOpsCode { request } => {
            let secs = request
                .timeout_secs
                .unwrap_or(30)
                .saturating_add(20)
                .clamp(20, 620);
            Some(Duration::from_secs(secs))
        }
        ClientRequest::GetClusterDoctor
        | ClientRequest::InspectSubscriptionQuotas { .. }
        | ClientRequest::InspectNodeResources { .. }
        | ClientRequest::GetClusterCapacityReport { .. } => Some(Duration::from_secs(35)),
        ClientRequest::InspectReplicaRecovery { .. }
        | ClientRequest::PromoteReplicaForRecovery { .. }
        | ClientRequest::CaptureExecutionCheckpoint { .. }
        | ClientRequest::AssessCheckpointRecovery { .. }
        | ClientRequest::ResumeFromCheckpoint { .. }
        | ClientRequest::InspectWorkspaceFsTree { .. }
        | ClientRequest::InspectWorkspaceFileDiff { .. } => Some(Duration::from_secs(45)),
        ClientRequest::CaptureBrowserHandoffFrame { .. }
        | ClientRequest::DispatchBrowserHandoffInput { .. }
        | ClientRequest::RelayBrowserOAuthCallback { .. }
        | ClientRequest::StartHarnessLogin { .. }
        | ClientRequest::VerifyBrowserHandoffAuth { .. }
        | ClientRequest::CreateProfile { .. }
        | ClientRequest::SwitchProfile { .. }
        | ClientRequest::CaptureSnapshot { .. }
        | ClientRequest::RestoreSnapshot { .. }
        | ClientRequest::BranchFromHistory { .. } => Some(Duration::from_secs(60)),
        ClientRequest::TriggerGoalDirectorSweep { .. }
        | ClientRequest::SyncProjectWorkspace { .. }
        | ClientRequest::ResolveWorkspaceSyncConflict { .. }
        | ClientRequest::RouteInterAgentMessage { .. }
        | ClientRequest::TriggerInboxCuration { .. }
        | ClientRequest::TriggerClusterUpdateRollout { .. }
        | ClientRequest::RollbackPeerUpdate { .. }
        | ClientRequest::PauseAll { .. }
        | ClientRequest::ResumeAll => Some(Duration::from_secs(90)),
        ClientRequest::InvokeEfficiencyArchitect { .. }
        | ClientRequest::SendChatAside { .. } => Some(Duration::from_secs(180)),
        _ => None,
    }
}

/// Format a [`WireError`] preserving its structured [`WireErrorCode`] prefix so downstream
/// bridges (e.g. `anvil-viz-server`) can map exact HTTP status codes (`M12`).
pub fn format_wire_error(err: &WireError) -> String {
    format!("{:?}: {}", err.code, err.message)
}

/// Extract a leading [`WireErrorCode`] encoded by [`format_wire_error`] alongside the clean
/// human-readable message.
pub fn parse_wire_error(raw: &str) -> (Option<WireErrorCode>, &str) {
    let trimmed = raw.trim();
    for (prefix, code) in [
        ("Unauthorized: ", WireErrorCode::Unauthorized),
        ("InvalidRequest: ", WireErrorCode::InvalidRequest),
        ("NotFound: ", WireErrorCode::NotFound),
        ("NotLeader: ", WireErrorCode::NotLeader),
        ("HostOffline: ", WireErrorCode::HostOffline),
        ("Conflict: ", WireErrorCode::Conflict),
        ("RateLimited: ", WireErrorCode::RateLimited),
        ("Internal: ", WireErrorCode::Internal),
    ] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return (Some(code), rest);
        }
    }
    (None, trimmed)
}

/// Format a `reqwest::Error` with explicit timeout and root-cause details so operators never
/// see a bare `"error sending request for url (...)"` hiding whether it timed out or failed
/// to connect.
pub fn format_http_error(err: &reqwest::Error, timeout: Option<Duration>) -> String {
    if err.is_timeout() {
        return match (err.url(), timeout) {
            (Some(url), Some(t)) => format!("timed out after {}s contacting {url}", t.as_secs()),
            (Some(url), None) => format!("request timed out contacting {url}"),
            (None, Some(t)) => format!("timed out after {}s: {err}", t.as_secs()),
            (None, None) => format!("request timed out: {err}"),
        };
    }
    use std::error::Error as _;
    let mut root: Option<String> = None;
    let mut cur = err.source();
    while let Some(src) = cur {
        root = Some(src.to_string());
        cur = src.source();
    }
    let rendered = err.to_string();
    match root {
        Some(detail) if !detail.is_empty() && !rendered.contains(&detail) => {
            format!("{rendered}: {detail}")
        }
        _ => rendered,
    }
}

#[derive(Debug, Clone)]
pub enum DaemonClientTarget {
    #[cfg(all(unix, feature = "uds"))]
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

impl Drop for EventStreamHandle {
    fn drop(&mut self) {
        self._task.abort();
    }
}

#[derive(Clone)]
pub struct DaemonClient {
    target: DaemonClientTarget,
    http: reqwest::Client,
}

impl DaemonClient {
    #[cfg(all(unix, feature = "uds"))]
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
            #[cfg(all(unix, feature = "uds"))]
            DaemonClientTarget::UnixSocket(path) => {
                const MAX_CLIENT_UDS_FRAME_BYTES: usize = 32 * 1024 * 1024;
                let timeout =
                    request_http_timeout(&frame.request).unwrap_or(Duration::from_secs(30));
                let encoded = {
                    let mut s = serde_json::to_string(&frame).map_err(|e| e.to_string())?;
                    s.push('\n');
                    s
                };
                let io_res = tokio::time::timeout(timeout, async {
                    let mut stream = UnixStream::connect(path)
                        .await
                        .map_err(|e| format!("connect UDS {}: {e}", path.display()))?;
                    stream
                        .write_all(encoded.as_bytes())
                        .await
                        .map_err(|e| format!("write UDS: {e}"))?;
                    stream.flush().await.map_err(|e| format!("flush UDS: {e}"))?;

                    let mut reader = BufReader::new(stream).take((MAX_CLIENT_UDS_FRAME_BYTES + 1) as u64);
                    let mut line = String::new();
                    let n = reader
                        .read_line(&mut line)
                        .await
                        .map_err(|e| format!("read UDS: {e}"))?;
                    if n == 0 {
                        return Err("daemon closed UDS connection unexpectedly".to_string());
                    }
                    if line.len() > MAX_CLIENT_UDS_FRAME_BYTES {
                        return Err(format!(
                            "daemon UDS response exceeded maximum size of {} bytes",
                            MAX_CLIENT_UDS_FRAME_BYTES
                        ));
                    }
                    serde_json::from_str(line.trim()).map_err(|e| format!("parse UDS response: {e}"))
                })
                .await;
                match io_res {
                    Ok(res) => res,
                    Err(_) => Err(format!(
                        "UDS RPC to {} timed out after {}s",
                        path.display(),
                        timeout.as_secs()
                    )),
                }
            }
            DaemonClientTarget::RemoteHttp {
                base_url,
                bearer_token,
            } => {
                let url = format!("{base_url}/v1/rpc");
                let req_timeout = request_http_timeout(&frame.request);
                let effective_timeout = req_timeout.unwrap_or(Duration::from_secs(30));
                let mut req = self.http.post(&url).json(&frame);
                if let Some(timeout) = req_timeout {
                    req = req.timeout(timeout);
                }
                if let Some(tok) = bearer_token {
                    req = req.bearer_auth(tok);
                }
                let resp = req.send().await.map_err(|e| {
                    format!(
                        "POST {url} failed: {}",
                        format_http_error(&e, Some(effective_timeout))
                    )
                })?;
                if !resp.status().is_success() {
                    let status = resp.status();
                    let body = resp.text().await.unwrap_or_default();
                    let snippet = truncate_preview(&body, 512);
                    if snippet.is_empty() {
                        return Err(format!("POST {url} returned HTTP {status}"));
                    }
                    return Err(format!("POST {url} returned HTTP {status}: {snippet}"));
                }
                resp.json::<DaemonWireFrame>()
                    .await
                    .map_err(|e| format!("parse RPC response: {e}"))
            }
        }
    }

    /// Execute one RPC and extract the expected response payload with consistent error handling.
    async fn call_expect<T>(
        &self,
        request: ClientRequest,
        idempotency_key: Option<String>,
        label: &str,
        include_err_code: bool,
        extract: impl FnOnce(ClientResponsePayload) -> Result<T, ClientResponsePayload>,
    ) -> Result<T, String> {
        match self.call(request, idempotency_key).await? {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(payload),
                ..
            } => match extract(payload) {
                Ok(val) => Ok(val),
                Err(other) => Err(format!("unexpected {label} response: {other:?}")),
            },
            DaemonWireFrame::Response {
                error: Some(err), ..
            } => {
                let _ = include_err_code;
                Err(format_wire_error(&err))
            }
            other => Err(format!("unexpected {label} response: {other:?}")),
        }
    }

    async fn call_json(
        &self,
        request: ClientRequest,
        label: &str,
        include_err_code: bool,
    ) -> Result<serde_json::Value, String> {
        self.call_expect(request, None, label, include_err_code, |p| match p {
            ClientResponsePayload::Json(v) => Ok(v),
            other => Err(other),
        })
        .await
    }

    async fn call_json_or_ack(
        &self,
        request: ClientRequest,
        label: &str,
    ) -> Result<serde_json::Value, String> {
        self.call_expect(request, None, label, true, |p| match p {
            ClientResponsePayload::Ack { message } => {
                Ok(serde_json::json!({ "ok": true, "message": message }))
            }
            ClientResponsePayload::Json(v) => Ok(v),
            other => Err(other),
        })
        .await
    }

    async fn call_ack(
        &self,
        request: ClientRequest,
        label: &str,
        include_err_code: bool,
    ) -> Result<String, String> {
        self.call_expect(request, None, label, include_err_code, |p| match p {
            ClientResponsePayload::Ack { message } => Ok(message),
            other => Err(other),
        })
        .await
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
            #[cfg(all(unix, feature = "uds"))]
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
                let ws_base = to_ws_base_url(base_url);
                let ws_url = format!("{ws_base}/v1/ws");
                let (mut ws_stream, _) = tokio::time::timeout(
                    Duration::from_secs(15),
                    tokio_tungstenite::connect_async(&ws_url),
                )
                .await
                .map_err(|_| format!("connect WS {ws_url}: timed out after 15s"))?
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

                // Strictly await HelloAck (answering Ping frames, failing on premature close/error/timeout).
                let ack_res = tokio::time::timeout(Duration::from_secs(15), async {
                    loop {
                        match ws_stream.next().await {
                            Some(Ok(WsMsg::Text(raw))) => {
                                let parsed: DaemonWireFrame =
                                    serde_json::from_str(&raw).map_err(|e| {
                                        format!("parse WS HelloAck failed: {e}")
                                    })?;
                                match parsed {
                                    DaemonWireFrame::HelloAck { .. }
                                    | DaemonWireFrame::Response { ok: true, .. } => return Ok(()),
                                    DaemonWireFrame::Response {
                                        ok: false,
                                        error: Some(err),
                                        ..
                                    } => {
                                        return Err(format!(
                                            "WS auth failed ({:?}): {}",
                                            err.code, err.message
                                        ));
                                    }
                                    other => {
                                        return Err(format!(
                                            "unexpected WS HelloAck frame: {other:?}"
                                        ));
                                    }
                                }
                            }
                            Some(Ok(WsMsg::Ping(payload))) => {
                                let _ = ws_stream.send(WsMsg::Pong(payload)).await;
                            }
                            Some(Ok(WsMsg::Pong(_))) => continue,
                            Some(Ok(WsMsg::Close(_))) | None => {
                                return Err(format!(
                                    "WS {ws_url} closed before HelloAck"
                                ));
                            }
                            Some(Err(e)) => {
                                return Err(format!(
                                    "WS {ws_url} error awaiting HelloAck: {e}"
                                ));
                            }
                            Some(Ok(_)) => continue,
                        }
                    }
                })
                .await;
                match ack_res {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => return Err(e),
                    Err(_) => {
                        return Err(format!(
                            "WS {ws_url} timed out awaiting HelloAck"
                        ));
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
                            Ok(WsMsg::Ping(payload)) => {
                                if ws_stream.send(WsMsg::Pong(payload)).await.is_err() {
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
        self.call_expect(ClientRequest::GetHealth, None, "health", false, |p| match p {
            ClientResponsePayload::Health(h) => Ok(h),
            other => Err(other),
        })
        .await
    }

    pub async fn list_chats(&self, limit: usize) -> Result<Vec<ChatStackSummaryDto>, String> {
        self.call_expect(ClientRequest::ListChats { limit }, None, "list_chats", false, |p| match p {
            ClientResponsePayload::Chats { chats } => Ok(chats),
            other => Err(other),
        })
        .await
    }

    pub async fn create_chat(&self, title: Option<String>) -> Result<ChatStackSummaryDto, String> {
        self.call_expect(ClientRequest::CreateChat { title }, None, "create_chat", false, |p| match p {
            ClientResponsePayload::ChatCreated(chat) => Ok(chat),
            other => Err(other),
        })
        .await
    }

    pub async fn search_chat_archive(
        &self,
        query: String,
        destination: Option<String>,
        exclude_destination: Option<String>,
        limit: usize,
    ) -> Result<(String, Vec<ChatArchiveSearchHitDto>), String> {
        self.call_expect(
            ClientRequest::SearchChatArchive { query, destination, exclude_destination, limit },
            None,
            "search_chat_archive",
            false,
            |p| match p {
                ClientResponsePayload::ChatArchiveSearch { query, hits } => Ok((query, hits)),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn cluster_status(&self) -> Result<ClusterStatus, String> {
        self.call_expect(ClientRequest::GetClusterStatus, None, "cluster", false, |p| match p {
            ClientResponsePayload::ClusterStatus(c) => Ok(c),
            other => Err(other),
        })
        .await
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
        self.send_message_with_reply(content, destination, surface, idempotency_key, target_worker, None)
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
        self.call_expect(
            ClientRequest::SendMessage {
                content: content.into(),
                sender: None,
                destination,
                source_surface: Some(surface),
                target_worker,
                reply_context,
            },
            idempotency_key,
            "send_message",
            true,
            |p| match p {
                ClientResponsePayload::MessageAccepted {
                    message_id,
                    history_seq,
                    cursor,
                    deduplicated,
                } => Ok((message_id, history_seq, cursor, deduplicated)),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn chat_timeline(
        &self,
        destination: Option<String>,
        before_seq: Option<u64>,
        after_seq: Option<u64>,
        limit: usize,
    ) -> Result<ChatTimelinePage, String> {
        self.call_expect(
            ClientRequest::GetChatTimeline { destination, before_seq, after_seq, limit },
            None,
            "chat_timeline",
            false,
            |p| match p {
                ClientResponsePayload::ChatTimeline(page) => Ok(page),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn pending_replies(
        &self,
        destination: Option<String>,
    ) -> Result<Vec<PendingReplyItem>, String> {
        self.call_expect(
            ClientRequest::GetPendingReplies { destination },
            None,
            "pending_replies",
            false,
            |p| match p {
                ClientResponsePayload::PendingReplies { items } => Ok(items),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn list_question_prompts(
        &self,
        destination: Option<String>,
        include_resolved: bool,
    ) -> Result<Vec<QuestionPromptDto>, String> {
        self.call_expect(
            ClientRequest::ListQuestionPrompts { destination, include_resolved },
            None,
            "list_question_prompts",
            false,
            |p| match p {
                ClientResponsePayload::QuestionPrompts { prompts } => Ok(prompts),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn answer_question(
        &self,
        prompt_id: impl Into<String>,
        answers: Vec<QuestionAnswerDto>,
        destination: Option<String>,
    ) -> Result<QuestionPromptDto, String> {
        self.call_expect(
            ClientRequest::AnswerQuestion { prompt_id: prompt_id.into(), answers, destination },
            None,
            "answer_question",
            false,
            |p| match p {
                ClientResponsePayload::QuestionPrompt(prompt) => Ok(prompt),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn dismiss_question(
        &self,
        prompt_id: impl Into<String>,
        reason: Option<String>,
    ) -> Result<QuestionPromptDto, String> {
        self.call_expect(
            ClientRequest::DismissQuestion { prompt_id: prompt_id.into(), reason },
            None,
            "dismiss_question",
            false,
            |p| match p {
                ClientResponsePayload::QuestionPrompt(prompt) => Ok(prompt),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn list_projects(&self) -> Result<Vec<ProjectOverviewDto>, String> {
        self.call_expect(ClientRequest::ListProjects, None, "projects", false, |p| match p {
            ClientResponsePayload::Projects { projects } => Ok(projects),
            other => Err(other),
        })
        .await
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
        self.call_expect(
            ClientRequest::CreatePairingCode {
                label: label.into(),
                surface,
                ttl_secs,
                scopes,
            },
            None,
            "pairing",
            true,
            |p| match p {
                ClientResponsePayload::PairingCode(code) => Ok(code),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn update_device_scopes(
        &self,
        device_id: &str,
        scopes: Vec<AuthScope>,
    ) -> Result<PairedDeviceDto, String> {
        let res = self
            .call_expect(
                ClientRequest::UpdateDeviceScopes {
                    device_id: device_id.to_string(),
                    scopes,
                },
                None,
                "update_device_scopes",
                true,
                |p| match p {
                    ClientResponsePayload::Device(dev) => Ok(Ok(dev)),
                    ClientResponsePayload::Json(v) => Ok(serde_json::from_value(v)
                        .map_err(|e| format!("decode updated device: {e}"))),
                    other => Err(other),
                },
            )
            .await?;
        res
    }

    pub async fn list_active_sessions(&self) -> Result<Vec<ActiveSessionDto>, String> {
        let res = self
            .call_expect(
                ClientRequest::ListActiveSessions,
                None,
                "list_active_sessions",
                true,
                |p| match p {
                    ClientResponsePayload::ActiveSessions { sessions } => Ok(Ok(sessions)),
                    ClientResponsePayload::Json(v) => {
                        let arr = v.get("sessions").cloned().unwrap_or(v);
                        Ok(serde_json::from_value(arr).map_err(|e| format!("decode sessions: {e}")))
                    }
                    other => Err(other),
                },
            )
            .await?;
        res
    }

    pub async fn disconnect_session(&self, session_id: &str) -> Result<String, String> {
        self.call_ack(
            ClientRequest::DisconnectSession { session_id: session_id.to_string() },
            "disconnect_session",
            true,
        )
        .await
    }

    pub async fn claim_pairing_code_http(
        base_url: &str,
        code: &str,
        label: Option<String>,
        surface: Option<ClientSurface>,
    ) -> Result<ClaimedDeviceTokenDto, String> {
        let url = format!("{}/v1/pair/claim", base_url.trim_end_matches('/'));
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let resp = http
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
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            let snippet = truncate_preview(&body, 512);
            if snippet.is_empty() {
                return Err(format!("claim failed with HTTP {status}"));
            }
            return Err(format!("claim failed with HTTP {status}: {snippet}"));
        }
        resp.json::<ClaimedDeviceTokenDto>()
            .await
            .map_err(|e| format!("parse claimed token: {e}"))
    }

    pub async fn list_devices(&self) -> Result<Vec<PairedDeviceDto>, String> {
        self.call_expect(ClientRequest::ListDevices, None, "devices", false, |p| match p {
            ClientResponsePayload::Devices { devices } => Ok(devices),
            other => Err(other),
        })
        .await
    }

    pub async fn revoke_device(&self, device_id: &str) -> Result<String, String> {
        self.call_ack(
            ClientRequest::RevokeDevice { device_id: device_id.to_string() },
            "revoke",
            true,
        )
        .await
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
        self.call_json(
            ClientRequest::SyncProjectWorkspace {
                project_id: project_id.to_string(),
                target_worker: target_worker.to_string(),
                source_worker,
                target_path,
                promote_primary,
                force_overwrite,
                create_backup_ref,
            },
            "sync",
            true,
        )
        .await
    }

    pub async fn list_workspace_sync_conflicts(
        &self,
        project_id: Option<String>,
    ) -> Result<Vec<WorkspaceSyncConflictDto>, String> {
        let res = self
            .call_expect(
                ClientRequest::ListWorkspaceSyncConflicts { project_id },
                None,
                "list_workspace_sync_conflicts",
                true,
                |p| match p {
                    ClientResponsePayload::WorkspaceSyncConflicts { conflicts } => Ok(Ok(conflicts)),
                    ClientResponsePayload::Json(v) => {
                        let arr = v.get("conflicts").cloned().unwrap_or(v);
                        Ok(serde_json::from_value(arr)
                            .map_err(|e| format!("decode sync conflicts: {e}")))
                    }
                    other => Err(other),
                },
            )
            .await?;
        res
    }

    pub async fn resolve_workspace_sync_conflict(
        &self,
        conflict_id: &str,
        resolution: WorkspaceSyncResolution,
    ) -> Result<serde_json::Value, String> {
        self.call_json_or_ack(
            ClientRequest::ResolveWorkspaceSyncConflict {
                conflict_id: conflict_id.to_string(),
                resolution,
            },
            "resolve_workspace_sync_conflict",
        )
        .await
    }

    pub async fn inspect_replica_recovery(
        &self,
        project_id: &str,
    ) -> Result<anvil_protocol::ReplicaRecoveryAssessmentDto, String> {
        let v = self
            .call_json(
                ClientRequest::InspectReplicaRecovery { project_id: project_id.to_string() },
                "inspect_replica_recovery",
                true,
            )
            .await?;
        serde_json::from_value(v)
            .map_err(|e| format!("decode replica recovery assessment: {e}"))
    }

    pub async fn set_project_machine_lock(
        &self,
        project_id: &str,
        locked: bool,
    ) -> Result<ProjectOverviewDto, String> {
        self.call_expect(
            ClientRequest::SetProjectMachineLock {
                project_id: project_id.to_string(),
                locked,
            },
            None,
            "set_project_machine_lock",
            true,
            |p| match p {
                ClientResponsePayload::Project(ov) => Ok(ov),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn set_project_focus_order(
        &self,
        project_ids: Vec<String>,
    ) -> Result<Vec<ProjectOverviewDto>, String> {
        self.call_expect(
            ClientRequest::SetProjectFocusOrder { project_ids },
            None,
            "set_project_focus_order",
            true,
            |p| match p {
                ClientResponsePayload::Projects { projects } => Ok(projects),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn promote_replica_for_recovery(
        &self,
        project_id: &str,
        target_worker: Option<String>,
        force: bool,
    ) -> Result<serde_json::Value, String> {
        self.call_json(
            ClientRequest::PromoteReplicaForRecovery {
                project_id: project_id.to_string(),
                target_worker,
                force,
            },
            "promote_replica_for_recovery",
            true,
        )
        .await
    }

    pub async fn reconcile_cluster(
        &self,
        strategy: ReconciliationStrategy,
    ) -> Result<serde_json::Value, String> {
        self.call_json_or_ack(
            ClientRequest::ReconcileCluster { strategy },
            "reconcile_cluster",
        )
        .await
    }

    pub async fn retry_message_processing(
        &self,
        message_id: &str,
        destination: Option<String>,
    ) -> Result<serde_json::Value, String> {
        self.call_json_or_ack(
            ClientRequest::RetryMessageProcessing {
                message_id: message_id.to_string(),
                destination,
            },
            "retry_message_processing",
        )
        .await
    }

    pub async fn fetch_events_page(
        &self,
        after_seq: u64,
        limit: usize,
        topics: Vec<SubscriptionTopic>,
        destination: Option<String>,
    ) -> Result<serde_json::Value, String> {
        self.call_expect(
            ClientRequest::FetchEventsPage { after_seq, limit, topics, destination },
            None,
            "fetch_events_page",
            true,
            |p| match p {
                ClientResponsePayload::EventsPage {
                    events,
                    next_after_seq,
                    has_more,
                    head_cursor,
                    state_epoch,
                } => Ok(serde_json::json!({
                    "events": events,
                    "next_after_seq": next_after_seq,
                    "has_more": has_more,
                    "head_cursor": head_cursor,
                    "state_epoch": state_epoch,
                })),
                ClientResponsePayload::Json(v) => Ok(v),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn claim_next_work(&self, project_id: &str) -> Result<serde_json::Value, String> {
        self.call_json(
            ClientRequest::ClaimNextWork { project_id: project_id.to_string() },
            "claim_next_work",
            true,
        )
        .await
    }

    pub async fn update_work_progress(
        &self,
        project_id: &str,
        work_item_id: Option<String>,
        summary: String,
    ) -> Result<serde_json::Value, String> {
        self.call_json(
            ClientRequest::UpdateWorkProgress {
                project_id: project_id.to_string(),
                work_item_id,
                summary,
            },
            "update_work_progress",
            true,
        )
        .await
    }

    pub async fn steer_work(
        &self,
        project_id: &str,
        work_item_id: Option<String>,
        note: String,
    ) -> Result<serde_json::Value, String> {
        self.call_json(
            ClientRequest::SteerWork {
                project_id: project_id.to_string(),
                work_item_id,
                note,
            },
            "steer_work",
            true,
        )
        .await
    }

    pub async fn complete_work(
        &self,
        project_id: &str,
        work_item_id: Option<String>,
        summary: String,
    ) -> Result<serde_json::Value, String> {
        self.call_json(
            ClientRequest::CompleteWork {
                project_id: project_id.to_string(),
                work_item_id,
                summary,
            },
            "complete_work",
            true,
        )
        .await
    }

    pub async fn fail_work(
        &self,
        project_id: &str,
        work_item_id: Option<String>,
        reason: String,
    ) -> Result<serde_json::Value, String> {
        self.call_json(
            ClientRequest::FailWork {
                project_id: project_id.to_string(),
                work_item_id,
                reason,
            },
            "fail_work",
            true,
        )
        .await
    }

    pub async fn cancel_work(
        &self,
        project_id: &str,
        work_item_id: Option<String>,
        reason: String,
    ) -> Result<serde_json::Value, String> {
        self.call_json(
            ClientRequest::CancelWork {
                project_id: project_id.to_string(),
                work_item_id,
                reason,
            },
            "cancel_work",
            true,
        )
        .await
    }

    pub async fn reroute_work(
        &self,
        from_project_id: &str,
        work_item_id: Option<String>,
        to_project_id: &str,
        reason: Option<String>,
    ) -> Result<serde_json::Value, String> {
        self.call_json(
            ClientRequest::RerouteWork {
                from_project_id: from_project_id.to_string(),
                work_item_id,
                to_project_id: to_project_id.to_string(),
                reason,
            },
            "reroute_work",
            true,
        )
        .await
    }

    pub async fn dismiss_git_repo(&self, project_id: &str) -> Result<serde_json::Value, String> {
        let res = self
            .call_expect(
                ClientRequest::DismissGitRepo { project_id: project_id.to_string() },
                None,
                "dismiss_git_repo",
                true,
                |p| match p {
                    ClientResponsePayload::Project(project) => Ok(serde_json::to_value(project)
                        .map_err(|e| format!("encode project: {e}"))),
                    ClientResponsePayload::Json(v) => Ok(Ok(v)),
                    other => Err(other),
                },
            )
            .await?;
        res
    }

    pub async fn get_project_threads(&self, project_id: &str) -> Result<serde_json::Value, String> {
        self.call_json(
            ClientRequest::GetProjectThreads { project_id: project_id.to_string() },
            "get_project_threads",
            true,
        )
        .await
    }

    pub async fn get_project_harness_events(
        &self,
        project_id: &str,
        limit: usize,
    ) -> Result<serde_json::Value, String> {
        self.call_json(
            ClientRequest::GetProjectHarnessEvents { project_id: project_id.to_string(), limit },
            "get_project_harness_events",
            true,
        )
        .await
    }

    pub async fn get_project_evidence(&self, project_id: &str) -> Result<serde_json::Value, String> {
        self.call_json(
            ClientRequest::GetProjectEvidence { project_id: project_id.to_string() },
            "get_project_evidence",
            true,
        )
        .await
    }

    pub async fn get_project_leases(
        &self,
        project_id: &str,
        limit: usize,
    ) -> Result<serde_json::Value, String> {
        self.call_json(
            ClientRequest::GetProjectLeases { project_id: project_id.to_string(), limit },
            "get_project_leases",
            true,
        )
        .await
    }

    pub async fn inspect_workspace_fs_tree(
        &self,
        project_id: &str,
        worker_id: Option<String>,
        workspace_path: Option<String>,
        worktree_path: Option<String>,
        include_worktrees: bool,
    ) -> Result<PeerFsTreeResponse, String> {
        self.call_expect(
            ClientRequest::InspectWorkspaceFsTree {
                project_id: project_id.to_string(),
                worker_id,
                workspace_path,
                worktree_path,
                include_worktrees,
            },
            None,
            "fs tree",
            true,
            |p| match p {
                ClientResponsePayload::WorkspaceFsTree(resp) => Ok(resp),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn inspect_workspace_file_diff(
        &self,
        project_id: &str,
        worker_id: Option<String>,
        workspace_path: Option<String>,
        worktree_path: Option<String>,
        path: &str,
    ) -> Result<PeerFsDiffResponse, String> {
        self.call_expect(
            ClientRequest::InspectWorkspaceFileDiff {
                project_id: project_id.to_string(),
                worker_id,
                workspace_path,
                worktree_path,
                path: path.to_string(),
            },
            None,
            "fs diff",
            true,
            |p| match p {
                ClientResponsePayload::WorkspaceFileDiff(resp) => Ok(resp),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn inspect_subscription_quotas(
        &self,
        refresh: bool,
    ) -> Result<SubscriptionQuotasSnapshot, String> {
        self.call_expect(
            ClientRequest::InspectSubscriptionQuotas { refresh },
            None,
            "quotas",
            true,
            |p| match p {
                ClientResponsePayload::SubscriptionQuotas(snap) => Ok(snap),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn get_cluster_doctor(&self) -> Result<anvil_protocol::ClusterDoctorReport, String> {
        self.call_expect(
            ClientRequest::GetClusterDoctor,
            None,
            "cluster doctor",
            true,
            |p| match p {
                ClientResponsePayload::ClusterDoctor(report) => Ok(report),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn inspect_node_resources(
        &self,
        target_node: Option<String>,
    ) -> Result<ClusterResourcesSnapshot, String> {
        self.call_expect(
            ClientRequest::InspectNodeResources { target_node },
            None,
            "node resources",
            true,
            |p| match p {
                ClientResponsePayload::NodeResources(snap) => Ok(snap),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn goal_director_overview(
        &self,
        days: u32,
    ) -> Result<anvil_protocol::GoalDirectorOverviewDto, String> {
        self.call_expect(
            ClientRequest::GetGoalDirectorOverview { days },
            None,
            "goal overview",
            true,
            |p| match p {
                ClientResponsePayload::GoalDirectorOverview(ov) => Ok(ov),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn upsert_global_goal(
        &self,
        goal: anvil_protocol::GlobalGoalDto,
    ) -> Result<anvil_protocol::GlobalGoalDto, String> {
        self.call_expect(
            ClientRequest::UpsertGlobalGoal { goal },
            None,
            "upsert goal",
            true,
            |p| match p {
                ClientResponsePayload::GlobalGoal { goal: saved } => Ok(saved),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn delete_global_goal(&self, goal_id: String) -> Result<String, String> {
        self.call_ack(ClientRequest::DeleteGlobalGoal { goal_id }, "delete goal", true)
            .await
    }

    pub async fn update_goal_director_config(
        &self,
        config: anvil_protocol::GoalDirectorConfigDto,
    ) -> Result<anvil_protocol::GoalDirectorConfigDto, String> {
        self.call_expect(
            ClientRequest::UpdateGoalDirectorConfig { config },
            None,
            "goal config",
            true,
            |p| match p {
                ClientResponsePayload::GoalDirectorConfig(saved) => Ok(saved),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn get_model_expertise_kb(&self) -> Result<anvil_protocol::ModelExpertiseKbDto, String> {
        self.call_expect(
            ClientRequest::GetModelExpertiseKb,
            None,
            "model expertise KB",
            true,
            |p| match p {
                ClientResponsePayload::ModelExpertiseKb(kb) => Ok(kb),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn update_model_expertise_kb(
        &self,
        kb: anvil_protocol::ModelExpertiseKbDto,
    ) -> Result<anvil_protocol::ModelExpertiseKbDto, String> {
        self.call_expect(
            ClientRequest::UpdateModelExpertiseKb { kb },
            None,
            "update model expertise KB",
            true,
            |p| match p {
                ClientResponsePayload::ModelExpertiseKb(saved) => Ok(saved),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn list_quota_drains(&self) -> Result<Vec<anvil_protocol::QuotaDrainCampaignDto>, String> {
        self.call_expect(
            ClientRequest::ListQuotaDrains,
            None,
            "list quota drains",
            true,
            |p| match p {
                ClientResponsePayload::QuotaDrains { drains } => Ok(drains),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn upsert_quota_drain(
        &self,
        drain: anvil_protocol::QuotaDrainCampaignDto,
    ) -> Result<anvil_protocol::QuotaDrainCampaignDto, String> {
        self.call_expect(
            ClientRequest::UpsertQuotaDrain { drain },
            None,
            "upsert quota drain",
            true,
            |p| match p {
                ClientResponsePayload::QuotaDrain { drain: saved } => Ok(saved),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn ingest_quota_reset_notice(
        &self,
        request: anvil_protocol::QuotaResetNoticeIngestRequestDto,
    ) -> Result<anvil_protocol::QuotaDrainCampaignDto, String> {
        self.call_expect(
            ClientRequest::IngestQuotaResetNotice { request },
            None,
            "ingest quota reset notice",
            true,
            |p| match p {
                ClientResponsePayload::QuotaDrain { drain: saved } => Ok(saved),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn cancel_quota_drain(
        &self,
        drain_id: String,
        reason: Option<String>,
    ) -> Result<anvil_protocol::QuotaDrainCampaignDto, String> {
        self.call_expect(
            ClientRequest::CancelQuotaDrain { drain_id, reason },
            None,
            "cancel quota drain",
            true,
            |p| match p {
                ClientResponsePayload::QuotaDrain { drain: saved } => Ok(saved),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn delete_quota_drain(&self, drain_id: String) -> Result<String, String> {
        self.call_ack(
            ClientRequest::DeleteQuotaDrain { drain_id },
            "delete quota drain",
            true,
        )
        .await
    }

    pub async fn trigger_goal_director_sweep(
        &self,
        reason: Option<String>,
        force: bool,
    ) -> Result<serde_json::Value, String> {
        self.call_json(
            ClientRequest::TriggerGoalDirectorSweep { reason, force },
            "goal sweep",
            true,
        )
        .await
    }

    pub async fn veto_goal_dispatch(
        &self,
        dispatch_id: String,
        reason: Option<String>,
    ) -> Result<anvil_protocol::GoalDispatchDto, String> {
        self.call_expect(
            ClientRequest::VetoGoalDispatch { dispatch_id, reason },
            None,
            "veto dispatch",
            true,
            |p| match p {
                ClientResponsePayload::GoalDispatch(d) => Ok(d),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn execute_goal_dispatch_now(
        &self,
        dispatch_id: String,
    ) -> Result<anvil_protocol::GoalDispatchDto, String> {
        self.call_expect(
            ClientRequest::ExecuteGoalDispatchNow { dispatch_id },
            None,
            "execute dispatch",
            true,
            |p| match p {
                ClientResponsePayload::GoalDispatch(d) => Ok(d),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn daily_usage_analytics(
        &self,
        days: u32,
    ) -> Result<anvil_protocol::DailyUsageAnalyticsDto, String> {
        self.call_expect(
            ClientRequest::GetDailyUsageAnalytics { days },
            None,
            "usage analytics",
            true,
            |p| match p {
                ClientResponsePayload::DailyUsageAnalytics(a) => Ok(a),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn run_ops_code(
        &self,
        request: OpsCodeExecRequest,
    ) -> Result<OpsCodeBatchResult, String> {
        self.call_expect(
            ClientRequest::RunOpsCode { request },
            None,
            "ops code",
            true,
            |p| match p {
                ClientResponsePayload::OpsCodeResult(batch) => Ok(batch),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn cancel_ops_code(&self, exec_id: &str) -> Result<String, String> {
        self.call_ack(
            ClientRequest::CancelOpsCode { exec_id: exec_id.to_string() },
            "ops cancel",
            true,
        )
        .await
    }

    pub async fn ops_policy(&self) -> Result<OpsPolicySummary, String> {
        self.call_expect(ClientRequest::GetOpsPolicy, None, "ops policy", true, |p| match p {
            ClientResponsePayload::OpsPolicy(policy) => Ok(policy),
            other => Err(other),
        })
        .await
    }

    pub async fn get_runtime_policies(
        &self,
        project_id: Option<String>,
    ) -> Result<anvil_protocol::RuntimePoliciesDto, String> {
        self.call_expect(
            ClientRequest::GetRuntimePolicies { project_id },
            None,
            "runtime policies",
            true,
            |p| match p {
                ClientResponsePayload::RuntimePolicies(policies) => Ok(policies),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn get_skill_content(
        &self,
        skill_name: &str,
        project_id: Option<String>,
        source: Option<String>,
    ) -> Result<anvil_protocol::SkillContentDto, String> {
        self.call_expect(
            ClientRequest::GetSkillContent {
                skill_name: skill_name.to_string(),
                project_id,
                source,
            },
            None,
            "skill content",
            true,
            |p| match p {
                ClientResponsePayload::SkillContent(skill) => Ok(skill),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn list_browser_handoffs(&self) -> Result<Vec<BrowserHandoffSessionDto>, String> {
        self.call_expect(
            ClientRequest::ListBrowserHandoffs,
            None,
            "browser handoffs",
            true,
            |p| match p {
                ClientResponsePayload::BrowserHandoffs { sessions } => Ok(sessions),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn capture_browser_handoff_frame(
        &self,
        session_id: &str,
    ) -> Result<BrowserHandoffFrameDto, String> {
        self.call_expect(
            ClientRequest::CaptureBrowserHandoffFrame { session_id: session_id.to_string() },
            None,
            "browser frame",
            true,
            |p| match p {
                ClientResponsePayload::BrowserHandoffFrame(frame) => Ok(frame),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn dispatch_browser_handoff_input(
        &self,
        session_id: &str,
        input: BrowserHandoffInput,
    ) -> Result<BrowserHandoffFrameDto, String> {
        self.call_expect(
            ClientRequest::DispatchBrowserHandoffInput {
                session_id: session_id.to_string(),
                input,
            },
            None,
            "browser input",
            true,
            |p| match p {
                ClientResponsePayload::BrowserHandoffFrame(frame) => Ok(frame),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn relay_browser_oauth_callback(
        &self,
        session_id: &str,
        callback_url: &str,
    ) -> Result<String, String> {
        self.call_ack(
            ClientRequest::RelayBrowserOAuthCallback {
                session_id: session_id.to_string(),
                callback_url: callback_url.to_string(),
            },
            "oauth relay",
            true,
        )
        .await
    }

    pub async fn complete_browser_handoff(
        &self,
        session_id: &str,
        note: Option<String>,
    ) -> Result<BrowserHandoffSessionDto, String> {
        self.call_expect(
            ClientRequest::CompleteBrowserHandoff {
                session_id: session_id.to_string(),
                note,
            },
            None,
            "complete handoff",
            true,
            |p| match p {
                ClientResponsePayload::BrowserHandoff(session) => Ok(session),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn close_browser_handoff(
        &self,
        session_id: &str,
    ) -> Result<BrowserHandoffSessionDto, String> {
        self.call_expect(
            ClientRequest::CloseBrowserHandoff { session_id: session_id.to_string() },
            None,
            "close handoff",
            true,
            |p| match p {
                ClientResponsePayload::BrowserHandoff(session) => Ok(session),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn start_harness_login(
        &self,
        request: StartHarnessLoginRequest,
    ) -> Result<BrowserHandoffSessionDto, String> {
        self.call_expect(
            ClientRequest::StartHarnessLogin { request },
            None,
            "start harness login",
            true,
            |p| match p {
                ClientResponsePayload::BrowserHandoff(session) => Ok(session),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn verify_browser_handoff_auth(
        &self,
        session_id: &str,
    ) -> Result<BrowserHandoffSessionDto, String> {
        self.call_expect(
            ClientRequest::VerifyBrowserHandoffAuth { session_id: session_id.to_string() },
            None,
            "verify harness auth",
            true,
            |p| match p {
                ClientResponsePayload::BrowserHandoff(session) => Ok(session),
                other => Err(other),
            },
        )
        .await
    }

    // --- Runtime Profiles & Immutable Snapshots ---

    pub async fn list_profiles(&self) -> Result<ProfileCatalogDto, String> {
        self.call_expect(ClientRequest::ListProfiles, None, "list_profiles", false, |p| match p {
            ClientResponsePayload::ProfileCatalog(catalog) => Ok(catalog),
            other => Err(other),
        })
        .await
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
        self.call_expect(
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
            "create_profile",
            false,
            |p| match p {
                ClientResponsePayload::ProfileCatalog(catalog) => Ok(catalog),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn switch_profile(&self, profile_id: &str) -> Result<ProfileCatalogDto, String> {
        self.call_expect(
            ClientRequest::SwitchProfile { profile_id: profile_id.to_string() },
            None,
            "switch_profile",
            false,
            |p| match p {
                ClientResponsePayload::ProfileCatalog(catalog) => Ok(catalog),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn update_profile(
        &self,
        profile_id: &str,
        name: Option<String>,
        description: Option<String>,
        tags: Option<Vec<String>>,
    ) -> Result<RuntimeProfileDto, String> {
        self.call_expect(
            ClientRequest::UpdateProfile {
                profile_id: profile_id.to_string(),
                name,
                description,
                tags,
            },
            None,
            "update_profile",
            false,
            |p| match p {
                ClientResponsePayload::RuntimeProfile(profile) => Ok(profile),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn delete_profile(&self, profile_id: &str) -> Result<ProfileCatalogDto, String> {
        self.call_expect(
            ClientRequest::DeleteProfile { profile_id: profile_id.to_string() },
            None,
            "delete_profile",
            false,
            |p| match p {
                ClientResponsePayload::ProfileCatalog(catalog) => Ok(catalog),
                other => Err(other),
            },
        )
        .await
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
        self.call_expect(
            ClientRequest::CaptureSnapshot {
                name,
                description,
                tags,
                incremental,
                base_snapshot_id,
            },
            None,
            "capture_snapshot",
            false,
            |p| match p {
                ClientResponsePayload::RuntimeSnapshot(snap) => Ok(snap),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn restore_snapshot(
        &self,
        snapshot_id: &str,
        backup_current: bool,
    ) -> Result<ProfileCatalogDto, String> {
        self.call_expect(
            ClientRequest::RestoreSnapshot {
                snapshot_id: snapshot_id.to_string(),
                backup_current,
            },
            None,
            "restore_snapshot",
            false,
            |p| match p {
                ClientResponsePayload::ProfileCatalog(catalog) => Ok(catalog),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn update_snapshot(
        &self,
        snapshot_id: &str,
        name: Option<String>,
        description: Option<String>,
        tags: Option<Vec<String>>,
    ) -> Result<RuntimeSnapshotDto, String> {
        self.call_expect(
            ClientRequest::UpdateSnapshot {
                snapshot_id: snapshot_id.to_string(),
                name,
                description,
                tags,
            },
            None,
            "update_snapshot",
            false,
            |p| match p {
                ClientResponsePayload::RuntimeSnapshot(snap) => Ok(snap),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn delete_snapshot(&self, snapshot_id: &str) -> Result<ProfileCatalogDto, String> {
        self.call_expect(
            ClientRequest::DeleteSnapshot { snapshot_id: snapshot_id.to_string() },
            None,
            "delete_snapshot",
            false,
            |p| match p {
                ClientResponsePayload::ProfileCatalog(catalog) => Ok(catalog),
                other => Err(other),
            },
        )
        .await
    }

    // --- ANV-14..ANV-24 Workbench Typed Helpers ---

    pub async fn inspect_building_execution(
        &self,
        building_id: &str,
        limit: usize,
    ) -> Result<anvil_protocol::BuildingDebugSnapshotDto, String> {
        self.call_expect(
            ClientRequest::InspectBuildingExecution {
                building_id: building_id.to_string(),
                limit,
            },
            None,
            "inspect_building_execution",
            false,
            |p| match p {
                ClientResponsePayload::BuildingDebugSnapshot(snap) => Ok(snap),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn inspect_context_composition(
        &self,
        project_id: Option<String>,
        target_role: &str,
        harness: Option<String>,
    ) -> Result<anvil_protocol::ContextCompositionReportDto, String> {
        self.call_expect(
            ClientRequest::InspectContextComposition {
                project_id,
                target_role: target_role.to_string(),
                harness,
            },
            None,
            "inspect_context_composition",
            false,
            |p| match p {
                ClientResponsePayload::ContextComposition(report) => Ok(report),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn list_system_prompts(
        &self,
    ) -> Result<anvil_protocol::SystemPromptCatalogDto, String> {
        self.call_expect(
            ClientRequest::ListSystemPrompts,
            None,
            "list_system_prompts",
            false,
            |p| match p {
                ClientResponsePayload::SystemPromptCatalog(catalog) => Ok(catalog),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn get_message_trace(
        &self,
        message_id: &str,
    ) -> Result<anvil_protocol::MessageTraceDto, String> {
        self.call_expect(
            ClientRequest::GetMessageTrace { message_id: message_id.to_string() },
            None,
            "get_message_trace",
            false,
            |p| match p {
                ClientResponsePayload::MessageTrace(trace) => Ok(trace),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn list_recent_message_traces(
        &self,
        limit: usize,
    ) -> Result<Vec<anvil_protocol::MessageTraceSummaryDto>, String> {
        self.call_expect(
            ClientRequest::ListRecentMessageTraces { limit },
            None,
            "list_recent_message_traces",
            false,
            |p| match p {
                ClientResponsePayload::MessageTraces { traces } => Ok(traces),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn get_execution_inbox(&self) -> Result<anvil_protocol::ExecutionInboxDto, String> {
        self.call_expect(
            ClientRequest::GetExecutionInbox,
            None,
            "get_execution_inbox",
            false,
            |p| match p {
                ClientResponsePayload::ExecutionInbox(inbox) => Ok(inbox),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn dismiss_inbox_entry(
        &self,
        entry_id: &str,
        fingerprint: Option<String>,
        snooze_secs: Option<u64>,
    ) -> Result<String, String> {
        self.call_ack(
            ClientRequest::DismissInboxEntry {
                entry_id: entry_id.to_string(),
                fingerprint,
                snooze_secs,
            },
            "dismiss_inbox_entry",
            false,
        )
        .await
    }

    pub async fn trigger_inbox_curation(
        &self,
        force: bool,
    ) -> Result<anvil_protocol::ExecutionInboxDto, String> {
        self.call_expect(
            ClientRequest::TriggerInboxCuration { force },
            None,
            "trigger_inbox_curation",
            false,
            |p| match p {
                ClientResponsePayload::ExecutionInbox(inbox) => Ok(inbox),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn restore_inbox_curation(
        &self,
        entry_id: &str,
    ) -> Result<anvil_protocol::ExecutionInboxDto, String> {
        self.call_expect(
            ClientRequest::RestoreInboxCuration { entry_id: entry_id.to_string() },
            None,
            "restore_inbox_curation",
            false,
            |p| match p {
                ClientResponsePayload::ExecutionInbox(inbox) => Ok(inbox),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn get_inbox_steward_config(
        &self,
    ) -> Result<anvil_protocol::InboxStewardConfigDto, String> {
        self.call_expect(
            ClientRequest::GetInboxStewardConfig,
            None,
            "get_inbox_steward_config",
            false,
            |p| match p {
                ClientResponsePayload::InboxStewardConfig(cfg) => Ok(cfg),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn update_inbox_steward_config(
        &self,
        config: anvil_protocol::InboxStewardConfigDto,
    ) -> Result<anvil_protocol::InboxStewardConfigDto, String> {
        self.call_expect(
            ClientRequest::UpdateInboxStewardConfig { config },
            None,
            "update_inbox_steward_config",
            false,
            |p| match p {
                ClientResponsePayload::InboxStewardConfig(cfg) => Ok(cfg),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn get_work_item_detail(
        &self,
        project_id: &str,
        work_item_id: &str,
    ) -> Result<anvil_protocol::WorkItemDetailDto, String> {
        self.call_expect(
            ClientRequest::GetWorkItemDetail {
                project_id: project_id.to_string(),
                work_item_id: work_item_id.to_string(),
            },
            None,
            "get_work_item_detail",
            false,
            |p| match p {
                ClientResponsePayload::WorkItemDetail(detail) => Ok(detail),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn list_all_work_items(
        &self,
        project_id: Option<String>,
    ) -> Result<serde_json::Value, String> {
        self.list_work_items_filtered(project_id, None).await
    }

    pub async fn list_work_items_filtered(
        &self,
        project_id: Option<String>,
        work_item_id: Option<String>,
    ) -> Result<serde_json::Value, String> {
        self.call_json(
            ClientRequest::ListAllWorkItems {
                project_id,
                work_item_id,
            },
            "list_all_work_items",
            false,
        )
        .await
    }

    pub async fn record_work_evidence(
        &self,
        project_id: &str,
        work_item_id: &str,
        evidence: anvil_protocol::WorkVerificationEvidenceDto,
    ) -> Result<anvil_protocol::WorkItemDetailDto, String> {
        self.call_expect(
            ClientRequest::RecordWorkEvidence {
                project_id: project_id.to_string(),
                work_item_id: work_item_id.to_string(),
                evidence,
            },
            None,
            "record_work_evidence",
            false,
            |p| match p {
                ClientResponsePayload::WorkItemDetail(detail) => Ok(detail),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn reopen_work(
        &self,
        project_id: &str,
        work_item_id: &str,
        reason: String,
    ) -> Result<anvil_protocol::WorkItemDetailDto, String> {
        self.call_expect(
            ClientRequest::ReopenWork {
                project_id: project_id.to_string(),
                work_item_id: work_item_id.to_string(),
                reason,
            },
            None,
            "reopen_work",
            false,
            |p| match p {
                ClientResponsePayload::WorkItemDetail(detail) => Ok(detail),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn acknowledge_work_review(
        &self,
        project_id: &str,
        work_item_id: &str,
        accepted: bool,
        note: Option<String>,
    ) -> Result<anvil_protocol::WorkItemDetailDto, String> {
        self.call_expect(
            ClientRequest::AcknowledgeWorkReview {
                project_id: project_id.to_string(),
                work_item_id: work_item_id.to_string(),
                accepted,
                note,
            },
            None,
            "acknowledge_work_review",
            false,
            |p| match p {
                ClientResponsePayload::WorkItemDetail(detail) => Ok(detail),
                other => Err(other),
            },
        )
        .await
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
        self.call_expect(
            ClientRequest::UpdateWorkScope {
                project_id: project_id.to_string(),
                work_item_id: work_item_id.to_string(),
                title,
                prompt,
                priority,
                depends_on,
            },
            None,
            "update_work_scope",
            false,
            |p| match p {
                ClientResponsePayload::WorkItemDetail(detail) => Ok(detail),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn list_execution_checkpoints(
        &self,
        project_id: Option<String>,
    ) -> Result<Vec<anvil_protocol::ExecutionCheckpointDto>, String> {
        self.call_expect(
            ClientRequest::ListExecutionCheckpoints { project_id },
            None,
            "list_execution_checkpoints",
            false,
            |p| match p {
                ClientResponsePayload::ExecutionCheckpoints { checkpoints } => Ok(checkpoints),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn capture_execution_checkpoint(
        &self,
        project_id: &str,
        thread_id: Option<String>,
        reason: Option<String>,
    ) -> Result<anvil_protocol::ExecutionCheckpointDto, String> {
        self.call_expect(
            ClientRequest::CaptureExecutionCheckpoint {
                project_id: project_id.to_string(),
                thread_id,
                reason,
            },
            None,
            "capture_execution_checkpoint",
            false,
            |p| match p {
                ClientResponsePayload::ExecutionCheckpoint(cp) => Ok(cp),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn assess_checkpoint_recovery(
        &self,
        checkpoint_id: &str,
    ) -> Result<anvil_protocol::CheckpointRecoveryAssessmentDto, String> {
        self.call_expect(
            ClientRequest::AssessCheckpointRecovery { checkpoint_id: checkpoint_id.to_string() },
            None,
            "assess_checkpoint_recovery",
            false,
            |p| match p {
                ClientResponsePayload::CheckpointRecoveryAssessment(a) => Ok(a),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn resume_from_checkpoint(
        &self,
        checkpoint_id: &str,
        target_worker_id: Option<String>,
        target_harness: Option<String>,
        target_model: Option<String>,
        extra_instructions: Option<String>,
    ) -> Result<anvil_protocol::CheckpointResumeResultDto, String> {
        self.call_expect(
            ClientRequest::ResumeFromCheckpoint {
                checkpoint_id: checkpoint_id.to_string(),
                target_worker_id,
                target_harness,
                target_model,
                extra_instructions,
            },
            None,
            "resume_from_checkpoint",
            false,
            |p| match p {
                ClientResponsePayload::CheckpointResumeResult(res) => Ok(res),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn execute_intervention(
        &self,
        action: anvil_protocol::InterventionActionDto,
    ) -> Result<anvil_protocol::InterventionRecordDto, String> {
        self.call_expect(
            ClientRequest::ExecuteIntervention { action },
            None,
            "execute_intervention",
            false,
            |p| match p {
                ClientResponsePayload::Intervention(rec) => Ok(rec),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn list_interventions(
        &self,
        project_id: Option<String>,
        limit: usize,
    ) -> Result<Vec<anvil_protocol::InterventionRecordDto>, String> {
        self.call_expect(
            ClientRequest::ListInterventions { project_id, limit },
            None,
            "list_interventions",
            false,
            |p| match p {
                ClientResponsePayload::Interventions { interventions } => Ok(interventions),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn get_cluster_capacity_report(
        &self,
        refresh_quotas: bool,
    ) -> Result<anvil_protocol::ClusterCapacityReportDto, String> {
        self.call_expect(
            ClientRequest::GetClusterCapacityReport { refresh_quotas },
            None,
            "get_cluster_capacity_report",
            false,
            |p| match p {
                ClientResponsePayload::ClusterCapacityReport(rep) => Ok(rep),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn branch_from_history(
        &self,
        name: String,
        source_snapshot_id: Option<String>,
        up_to_seq: Option<u64>,
        description: Option<String>,
        switch_immediately: bool,
    ) -> Result<anvil_protocol::HistoricalBranchResultDto, String> {
        self.call_expect(
            ClientRequest::BranchFromHistory {
                name,
                source_snapshot_id,
                up_to_seq,
                description,
                switch_immediately,
            },
            None,
            "branch_from_history",
            false,
            |p| match p {
                ClientResponsePayload::HistoricalBranch(res) => Ok(res),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn resolve_pending_reply(&self, message_id: &str) -> Result<String, String> {
        self.call_ack(
            ClientRequest::ResolvePendingReply { message_id: message_id.to_string() },
            "resolve_pending_reply",
            false,
        )
        .await
    }

    pub async fn cluster_update_status(
        &self,
    ) -> Result<anvil_protocol::ClusterUpdateStatusDto, String> {
        self.call_expect(
            ClientRequest::GetClusterUpdateStatus,
            None,
            "cluster_update_status",
            false,
            |p| match p {
                ClientResponsePayload::ClusterUpdateStatus(status) => Ok(status),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn update_cluster_update_policy(
        &self,
        patch: anvil_protocol::ClusterUpdatePolicyPatch,
    ) -> Result<anvil_protocol::ClusterUpdatePolicy, String> {
        self.call_expect(
            ClientRequest::UpdateClusterUpdatePolicy { patch },
            None,
            "update_cluster_update_policy",
            false,
            |p| match p {
                ClientResponsePayload::ClusterUpdatePolicy(policy) => Ok(policy),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn trigger_cluster_update_rollout(
        &self,
        request: anvil_protocol::ClusterUpdateRolloutRequest,
    ) -> Result<anvil_protocol::ClusterUpdateRolloutResponse, String> {
        self.call_expect(
            ClientRequest::TriggerClusterUpdateRollout { request },
            None,
            "trigger_cluster_update_rollout",
            false,
            |p| match p {
                ClientResponsePayload::ClusterUpdateRollout(res) => Ok(res),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn rollback_peer_update(
        &self,
        request: anvil_protocol::ClusterUpdateRollbackRequest,
    ) -> Result<anvil_protocol::ClusterUpdateRollbackResponse, String> {
        self.call_expect(
            ClientRequest::RollbackPeerUpdate { request },
            None,
            "rollback_peer_update",
            false,
            |p| match p {
                ClientResponsePayload::ClusterUpdateRollback(res) => Ok(res),
                other => Err(other),
            },
        )
        .await
    }

    // --- Agent Directory, Live Prompt Overrides, Inter-Agent Router & Entity Forge ---

    pub async fn list_agent_directory(&self) -> Result<anvil_protocol::AgentDirectoryDto, String> {
        self.call_expect(
            ClientRequest::ListAgentDirectory,
            None,
            "list_agent_directory",
            true,
            |p| match p {
                ClientResponsePayload::AgentDirectory(dir) => Ok(dir),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn list_prompt_overrides(
        &self,
    ) -> Result<Vec<anvil_protocol::PromptOverrideDto>, String> {
        self.call_expect(
            ClientRequest::ListPromptOverrides,
            None,
            "list_prompt_overrides",
            true,
            |p| match p {
                ClientResponsePayload::PromptOverrides { overrides } => Ok(overrides),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn get_prompt_history(
        &self,
        prompt_id: &str,
    ) -> Result<Vec<anvil_protocol::PromptOverrideRevisionDto>, String> {
        let val = self
            .call_json(
                ClientRequest::GetPromptHistory {
                    prompt_id: prompt_id.to_string(),
                },
                "get_prompt_history",
                true,
            )
            .await?;
        let arr = val.get("history").cloned().unwrap_or(val);
        serde_json::from_value(arr).map_err(|e| format!("decode prompt history: {e}"))
    }

    pub async fn upsert_prompt_override(
        &self,
        prompt_id: &str,
        override_text: String,
        pinned_by_operator: Option<bool>,
        rationale: Option<String>,
        evidence: Option<String>,
    ) -> Result<anvil_protocol::PromptMutationOutcomeDto, String> {
        let val = self
            .call_json(
                ClientRequest::UpsertPromptOverride {
                    prompt_id: prompt_id.to_string(),
                    override_text,
                    pinned_by_operator,
                    rationale: rationale.unwrap_or_default(),
                    evidence,
                },
                "upsert_prompt_override",
                true,
            )
            .await?;
        serde_json::from_value(val).map_err(|e| format!("decode prompt override outcome: {e}"))
    }

    pub async fn revert_prompt_override(
        &self,
        prompt_id: &str,
        to_version: Option<u32>,
        rationale: Option<String>,
    ) -> Result<anvil_protocol::PromptMutationOutcomeDto, String> {
        let val = self
            .call_json(
                ClientRequest::RevertPromptOverride {
                    prompt_id: prompt_id.to_string(),
                    to_version,
                    rationale: rationale.unwrap_or_default(),
                },
                "revert_prompt_override",
                true,
            )
            .await?;
        serde_json::from_value(val).map_err(|e| format!("decode prompt revert outcome: {e}"))
    }

    pub async fn route_inter_agent_message(
        &self,
        request: anvil_protocol::InterAgentRouteRequestDto,
    ) -> Result<anvil_protocol::InterAgentMessageDto, String> {
        let val = self
            .call_json(
                ClientRequest::RouteInterAgentMessage { request },
                "route_inter_agent_message",
                true,
            )
            .await?;
        serde_json::from_value(val).map_err(|e| format!("decode inter-agent message: {e}"))
    }

    pub async fn list_inter_agent_messages(
        &self,
        entity_id: Option<String>,
        limit: Option<usize>,
    ) -> Result<Vec<anvil_protocol::InterAgentMessageDto>, String> {
        let val = self
            .call_json(
                ClientRequest::ListInterAgentMessages {
                    entity_id,
                    limit: limit.unwrap_or(50),
                },
                "list_inter_agent_messages",
                true,
            )
            .await?;
        let arr = val.get("messages").cloned().unwrap_or(val);
        serde_json::from_value(arr).map_err(|e| format!("decode inter-agent messages: {e}"))
    }

    pub async fn invoke_efficiency_architect(
        &self,
        directive: String,
        project_id: Option<String>,
        error_context: Option<String>,
    ) -> Result<serde_json::Value, String> {
        self.call_json(
            ClientRequest::InvokeEfficiencyArchitect {
                directive,
                project_id,
                error_context,
            },
            "invoke_efficiency_architect",
            true,
        )
        .await
    }

    pub async fn create_custom_entity(
        &self,
        request: anvil_protocol::CreateCustomEntityRequestDto,
    ) -> Result<serde_json::Value, String> {
        self.call_json(
            ClientRequest::CreateCustomEntity { request },
            "create_custom_entity",
            true,
        )
        .await
    }

    pub async fn update_entity_privileges(
        &self,
        entity_id: &str,
        privileges: Vec<anvil_protocol::AgentPrivilege>,
    ) -> Result<serde_json::Value, String> {
        self.call_json(
            ClientRequest::UpdateEntityPrivileges {
                entity_id: entity_id.to_string(),
                privileges,
            },
            "update_entity_privileges",
            true,
        )
        .await
    }

    pub async fn list_entity_attached_tools(
        &self,
        entity_id: Option<String>,
    ) -> Result<serde_json::Value, String> {
        self.call_json(
            ClientRequest::ListEntityAttachedTools { entity_id },
            "list_entity_attached_tools",
            false,
        )
        .await
    }

    pub async fn upsert_entity_attached_tool(
        &self,
        request: anvil_protocol::UpsertEntityAttachedToolRequestDto,
    ) -> Result<serde_json::Value, String> {
        self.call_json(
            ClientRequest::UpsertEntityAttachedTool { request },
            "upsert_entity_attached_tool",
            true,
        )
        .await
    }

    pub async fn delete_entity_attached_tool(
        &self,
        entity_id: &str,
        tool_name: &str,
    ) -> Result<serde_json::Value, String> {
        self.call_json(
            ClientRequest::DeleteEntityAttachedTool {
                entity_id: entity_id.to_string(),
                tool_name: tool_name.to_string(),
            },
            "delete_entity_attached_tool",
            true,
        )
        .await
    }

    pub async fn get_project_product_spec(
        &self,
        project_id: &str,
    ) -> Result<serde_json::Value, String> {
        self.call_json(
            ClientRequest::GetProjectProductSpec {
                project_id: project_id.to_string(),
            },
            "get_project_product_spec",
            false,
        )
        .await
    }

    pub async fn update_project_product_spec(
        &self,
        project_id: &str,
        content: String,
    ) -> Result<serde_json::Value, String> {
        self.call_json(
            ClientRequest::UpdateProjectProductSpec {
                project_id: project_id.to_string(),
                content,
            },
            "update_project_product_spec",
            true,
        )
        .await
    }

    pub async fn stage_project_product_spec_changes(
        &self,
        project_id: &str,
        changes: Vec<anvil_protocol::StageProductSpecChangeRequestDto>,
    ) -> Result<serde_json::Value, String> {
        self.call_json(
            ClientRequest::StageProductSpecChange {
                project_id: project_id.to_string(),
                changes,
            },
            "stage_project_product_spec_changes",
            true,
        )
        .await
    }

    pub async fn resolve_project_product_spec_change(
        &self,
        request: anvil_protocol::ResolveProductSpecChangeRequestDto,
    ) -> Result<serde_json::Value, String> {
        self.call_json(
            ClientRequest::ResolveProductSpecChange { request },
            "resolve_project_product_spec_change",
            true,
        )
        .await
    }

    pub async fn send_chat_aside(
        &self,
        destination: Option<String>,
        thread_id: Option<String>,
        anchor: Option<anvil_protocol::ChatAsideAnchorDto>,
        message: String,
    ) -> Result<anvil_protocol::ChatAsideThreadDto, String> {
        let val = self
            .call_json(
                ClientRequest::SendChatAside {
                    destination,
                    thread_id,
                    anchor,
                    message,
                },
                "send_chat_aside",
                true,
            )
            .await?;
        let thread_val = val.get("thread").cloned().unwrap_or(val);
        serde_json::from_value(thread_val).map_err(|e| format!("decode chat aside thread: {e}"))
    }

    pub async fn list_chat_asides(
        &self,
        destination: Option<String>,
        limit: Option<usize>,
    ) -> Result<Vec<anvil_protocol::ChatAsideThreadDto>, String> {
        let val = self
            .call_json(
                ClientRequest::ListChatAsides {
                    destination,
                    limit: limit.unwrap_or(40),
                },
                "list_chat_asides",
                true,
            )
            .await?;
        let arr = val.get("threads").cloned().unwrap_or(val);
        serde_json::from_value(arr).map_err(|e| format!("decode chat aside threads: {e}"))
    }

    pub async fn clear_chat_aside(&self, thread_id: &str) -> Result<bool, String> {
        let val = self
            .call_json(
                ClientRequest::ClearChatAside {
                    thread_id: thread_id.to_string(),
                },
                "clear_chat_aside",
                true,
            )
            .await?;
        Ok(val.get("removed").and_then(|v| v.as_bool()).unwrap_or(false))
    }

    pub async fn get_voice_config(&self) -> Result<VoiceConfigDto, String> {
        self.call_expect(
            ClientRequest::GetVoiceConfig,
            None,
            "get_voice_config",
            false,
            |p| match p {
                ClientResponsePayload::VoiceConfig(cfg) => Ok(cfg),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn update_voice_config(
        &self,
        update: VoiceConfigUpdateDto,
    ) -> Result<VoiceConfigDto, String> {
        self.call_expect(
            ClientRequest::UpdateVoiceConfig { update },
            None,
            "update_voice_config",
            false,
            |p| match p {
                ClientResponsePayload::VoiceConfig(cfg) => Ok(cfg),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn get_voice_agenda(&self) -> Result<VoiceBriefingAgendaDto, String> {
        self.call_expect(
            ClientRequest::GetVoiceAgenda,
            None,
            "get_voice_agenda",
            false,
            |p| match p {
                ClientResponsePayload::VoiceAgenda(agenda) => Ok(agenda),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn start_voice_session(
        &self,
        entity_id: Option<String>,
        provider: Option<VoiceProviderKind>,
        channel: Option<VoiceCallChannel>,
        trigger_reason: Option<String>,
    ) -> Result<VoiceSessionBootstrapDto, String> {
        self.call_expect(
            ClientRequest::StartVoiceSession {
                entity_id,
                provider,
                channel,
                trigger_reason,
            },
            None,
            "start_voice_session",
            false,
            |p| match p {
                ClientResponsePayload::VoiceSession(session) => Ok(session),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn execute_voice_tool(
        &self,
        call_id: &str,
        tool_name: &str,
        arguments: serde_json::Value,
    ) -> Result<VoiceToolExecResponseDto, String> {
        self.call_expect(
            ClientRequest::ExecuteVoiceTool {
                call_id: call_id.to_string(),
                tool_name: tool_name.to_string(),
                arguments,
            },
            None,
            "execute_voice_tool",
            false,
            |p| match p {
                ClientResponsePayload::VoiceToolResult(res) => Ok(res),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn end_voice_session(
        &self,
        call_id: &str,
        summary: Option<String>,
    ) -> Result<VoiceCallRecordDto, String> {
        self.call_expect(
            ClientRequest::EndVoiceSession {
                call_id: call_id.to_string(),
                summary,
            },
            None,
            "end_voice_session",
            false,
            |p| match p {
                ClientResponsePayload::VoiceCall(call) => Ok(call),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn place_outbound_voice_call(
        &self,
        entity_id: Option<String>,
        provider: Option<VoiceProviderKind>,
        phone_number: Option<String>,
        trigger_reason: Option<String>,
    ) -> Result<VoiceCallRecordDto, String> {
        self.call_expect(
            ClientRequest::PlaceOutboundVoiceCall {
                entity_id,
                provider,
                phone_number,
                trigger_reason,
            },
            None,
            "place_outbound_voice_call",
            false,
            |p| match p {
                ClientResponsePayload::VoiceCall(call) => Ok(call),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn list_voice_calls(&self, limit: usize) -> Result<Vec<VoiceCallRecordDto>, String> {
        self.call_expect(
            ClientRequest::ListVoiceCalls { limit },
            None,
            "list_voice_calls",
            false,
            |p| match p {
                ClientResponsePayload::VoiceCalls { calls } => Ok(calls),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn get_push_status(
        &self,
    ) -> Result<
        (
            anvil_protocol::ApnsStatusDto,
            Option<anvil_protocol::DevicePushRegistrationDto>,
        ),
        String,
    > {
        self.call_expect(
            ClientRequest::GetPushStatus,
            None,
            "get_push_status",
            true,
            |p| match p {
                ClientResponsePayload::PushStatus {
                    apns,
                    current_device,
                } => Ok((apns, current_device)),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn list_push_devices(
        &self,
    ) -> Result<Vec<anvil_protocol::DevicePushRegistrationDto>, String> {
        self.call_expect(
            ClientRequest::ListPushDevices,
            None,
            "list_push_devices",
            true,
            |p| match p {
                ClientResponsePayload::PushDevices { devices } => Ok(devices),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn configure_apns(
        &self,
        config: anvil_protocol::ApnsConfigInputDto,
    ) -> Result<anvil_protocol::ApnsStatusDto, String> {
        self.call_expect(
            ClientRequest::ConfigureApns { config },
            None,
            "configure_apns",
            true,
            |p| match p {
                ClientResponsePayload::PushStatus { apns, .. } => Ok(apns),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn send_test_push(
        &self,
        device_id: Option<String>,
        title: Option<String>,
        body: Option<String>,
    ) -> Result<anvil_protocol::PushTestResultDto, String> {
        self.call_expect(
            ClientRequest::SendTestPush {
                device_id,
                title,
                body,
            },
            None,
            "send_test_push",
            true,
            |p| match p {
                ClientResponsePayload::PushTestResult(res) => Ok(res),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn get_global_pause(&self) -> Result<anvil_protocol::GlobalPauseStateDto, String> {
        self.call_expect(
            ClientRequest::GetGlobalPause,
            None,
            "get_global_pause",
            true,
            |p| match p {
                ClientResponsePayload::Json(val) => {
                    Ok(serde_json::from_value(val).unwrap_or_default())
                }
                other => Err(other),
            },
        )
        .await
    }

    pub async fn pause_all(
        &self,
        reason: Option<String>,
        abort_active: bool,
    ) -> Result<anvil_protocol::GlobalPauseActionResultDto, String> {
        self.call_expect(
            ClientRequest::PauseAll {
                reason,
                abort_active,
            },
            None,
            "pause_all",
            false,
            |p| match p {
                ClientResponsePayload::Json(val) => serde_json::from_value(val)
                    .map_err(|_| ClientResponsePayload::Ack {
                        message: "invalid pause_all response".to_string(),
                    }),
                other => Err(other),
            },
        )
        .await
    }

    pub async fn resume_all(&self) -> Result<anvil_protocol::GlobalPauseActionResultDto, String> {
        self.call_expect(
            ClientRequest::ResumeAll,
            None,
            "resume_all",
            false,
            |p| match p {
                ClientResponsePayload::Json(val) => serde_json::from_value(val)
                    .map_err(|_| ClientResponsePayload::Ack {
                        message: "invalid resume_all response".to_string(),
                    }),
                other => Err(other),
            },
        )
        .await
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers_preserve_ws_urls_encoding_truncation_and_timeouts() {
        assert_eq!(to_ws_base_url("https://node.lan:4180"), "wss://node.lan:4180");
        assert_eq!(to_ws_base_url("http://127.0.0.1:4180"), "ws://127.0.0.1:4180");
        assert_eq!(url_encode("a b+c/d"), "a%20b%2Bc%2Fd");
        assert_eq!(truncate_preview("  hello   world  ", 8), "hello wo…");
        assert!(is_generic_blocker_question("How would you like to proceed?"));
        assert!(!is_generic_blocker_question("Choose pi or codex for world-economy?"));
        assert_eq!(
            request_http_timeout(&ClientRequest::TriggerGoalDirectorSweep {
                reason: Some("test".into()),
                force: false,
            }),
            Some(Duration::from_secs(90))
        );
        assert_eq!(
            request_http_timeout(&ClientRequest::GetClusterDoctor),
            Some(Duration::from_secs(35))
        );
        assert_eq!(
            request_http_timeout(&ClientRequest::SendChatAside {
                destination: Some("local_chat".into()),
                thread_id: None,
                anchor: None,
                message: "why?".into(),
            }),
            Some(Duration::from_secs(180))
        );
        assert_eq!(
            request_http_timeout(&ClientRequest::ResolveWorkspaceSyncConflict {
                conflict_id: "sc-1".into(),
                resolution: anvil_protocol::WorkspaceSyncResolution::BackupTargetAndApplySource,
            }),
            Some(Duration::from_secs(90))
        );
        assert_eq!(
            request_http_timeout(&ClientRequest::TriggerInboxCuration { force: true }),
            Some(Duration::from_secs(90))
        );
        assert_eq!(request_http_timeout(&ClientRequest::GetHealth), None);
    }

    #[tokio::test]
    async fn http_call_preserves_non_2xx_error_body_and_ws_redacts_token_on_premature_close() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        // 1. Mock HTTP server returning 400 Bad Request with diagnostic JSON error body.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let body = r#"{"error":"invalid request payload: missing project_id"}"#;
                let resp = format!(
                    "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let client = DaemonClient::remote(format!("http://{addr}"), None);
        let err = client
            .call(ClientRequest::GetHealth, None)
            .await
            .expect_err("HTTP 400 must fail");
        assert!(
            err.contains("400") && err.contains("missing project_id"),
            "error must preserve server body diagnostics, got: {err}"
        );
        let _ = srv.await;

        // 2. Mock TCP server accepting and immediately closing WS connection -> subscribe must
        // fail cleanly AND never leak the bearer token into the error string.
        let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws_addr = ws_listener.local_addr().unwrap();
        let ws_srv = tokio::spawn(async move {
            if let Ok((sock, _)) = ws_listener.accept().await {
                drop(sock);
            }
        });
        let secret_tok = "super-secret-bearer-token-9999";
        let ws_client = DaemonClient::remote(format!("http://{ws_addr}"), Some(secret_tok.into()));
        let ws_err = ws_client
            .subscribe(Vec::new(), None, None, ClientSurface::Cli)
            .await
            .err()
            .expect("closed WS listener must return Err");
        assert!(
            !ws_err.contains(secret_tok),
            "WS subscribe error must redact bearer token, got: {ws_err}"
        );
        let _ = ws_srv.await;
    }

    #[tokio::test]
    async fn event_stream_handle_drop_aborts_background_reader_task() {
        let (tx, rx) = mpsc::unbounded_channel::<DaemonWireFrame>();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
        let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cancelled_clone = std::sync::Arc::clone(&cancelled);

        struct FlagOnDrop(std::sync::Arc<std::sync::atomic::AtomicBool>);
        impl Drop for FlagOnDrop {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }

        let task = tokio::spawn(async move {
            let _keep_tx = tx;
            let _flag = FlagOnDrop(cancelled_clone);
            let _ = started_tx.send(());
            std::future::pending::<()>().await;
        });
        started_rx.await.unwrap();

        let handle = EventStreamHandle { rx, _task: task };
        drop(handle);

        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            cancelled.load(std::sync::atomic::Ordering::SeqCst),
            "dropping EventStreamHandle without calling .close() must abort background task"
        );
    }

    #[tokio::test]
    async fn format_http_error_surfaces_timeout_and_per_request_timeout_overrides_client_default() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            for _ in 0..2 {
                if let Ok((mut sock, _)) = listener.accept().await {
                    tokio::spawn(async move {
                        let mut buf = [0u8; 1024];
                        let _ = sock.read(&mut buf).await;
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        let body = r#"{"ok":true}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    });
                }
            }
        });

        let client = reqwest::Client::builder()
            .timeout(Duration::from_millis(60))
            .build()
            .unwrap();

        // 1. Default 60ms timeout triggers clear timeout wording instead of bare reqwest wrapper.
        let err = client
            .get(format!("http://{addr}/slow"))
            .send()
            .await
            .expect_err("60ms default must time out against 250ms handler");
        let rendered = format_http_error(&err, Some(Duration::from_secs(5)));
        assert!(
            rendered.contains("timed out after 5s") && rendered.contains("/slow"),
            "expected explicit timeout detail, got: {rendered}"
        );

        // 2. Per-request `.timeout(2s)` overrides client's 60ms timeout and succeeds.
        let ok_resp = client
            .get(format!("http://{addr}/slow"))
            .timeout(Duration::from_secs(2))
            .send()
            .await
            .expect("per-request 2s timeout must override 60ms client timeout");
        assert!(ok_resp.status().is_success());
        let _ = srv.await;
    }
}
