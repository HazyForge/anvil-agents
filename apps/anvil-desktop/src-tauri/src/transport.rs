//! Pure-Rust HTTP + WebSocket transport speaking `anvil-protocol` `/v1/*` directly.

use std::time::{Duration, Instant};

use anvil_protocol::{
    BrowserHandoffFrameDto, BrowserHandoffInput, BrowserHandoffSessionDto, ChatArchiveSearchHitDto,
    ChatStackSummaryDto, ChatTimelinePage, ClaimedDeviceTokenDto, ClientIdentity, ClientRequest,
    ClientRequestFrame, ClientResponsePayload, ClientSurface, ClusterResourcesSnapshot,
    ClusterStatus, ContextCompositionReportDto, DaemonHealthDto, DaemonWireFrame,
    DiscoveredMeshPeer, EventCursor, ExecutionInboxDto, GoalDirectorOverviewDto, PROTOCOL_VERSION,
    PeerFsDiffResponse, PeerFsTreeResponse, PendingReplyItem, ProfileCatalogDto,
    ProjectOverviewDto, StartHarnessLoginRequest, SubscriptionQuotasSnapshot, SubscriptionTopic,
    SystemPromptCatalogDto,
    WireErrorCode,
};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use uuid::Uuid;

use crate::config::normalize_base_url;

pub type DaemonWsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[derive(Debug, Clone)]
pub enum TransportError {
    Unauthorized(String),
    Network(String),
    Protocol(String),
}

impl std::fmt::Display for TransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unauthorized(m) | Self::Network(m) | Self::Protocol(m) => f.write_str(m),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionProbeResult {
    pub reachable: bool,
    pub authorized: bool,
    pub latency_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_mode: Option<String>,
    #[serde(default)]
    pub local_open_auth: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<DaemonHealthDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Deserialize)]
struct PendingListResp {
    #[serde(default)]
    items: Vec<PendingReplyItem>,
}

#[derive(Deserialize)]
struct ChatsListResp {
    #[serde(default)]
    chats: Vec<ChatStackSummaryDto>,
}

#[derive(Deserialize)]
struct ProjectsListResp {
    #[serde(default)]
    projects: Vec<ProjectOverviewDto>,
}

#[derive(Deserialize)]
struct BrowserHandoffsResp {
    #[serde(default)]
    sessions: Vec<BrowserHandoffSessionDto>,
}

#[derive(Deserialize)]
struct MeshPeersResp {
    #[serde(default)]
    peers: Vec<DiscoveredMeshPeer>,
}

pub fn build_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(6))
        .timeout(Duration::from_secs(25))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

pub use anvil_client::to_ws_base_url;
use anvil_client::{format_http_error, request_http_timeout, url_encode};

fn apply_bearer(req: reqwest::RequestBuilder, token: Option<&str>) -> reqwest::RequestBuilder {
    if let Some(t) = token.map(str::trim).filter(|t| !t.is_empty()) {
        req.bearer_auth(t)
    } else {
        req
    }
}

fn check_status(status: reqwest::StatusCode, route: &str) -> Result<(), TransportError> {
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(TransportError::Unauthorized(format!(
            "{route} requires pairing or a valid device token"
        )));
    }
    if !status.is_success() {
        return Err(TransportError::Network(format!(
            "{route} returned HTTP {status}"
        )));
    }
    Ok(())
}

pub async fn probe_connection(
    http: &reqwest::Client,
    raw_base_url: &str,
    token: Option<&str>,
) -> ConnectionProbeResult {
    let base = match normalize_base_url(raw_base_url) {
        Ok(u) => u,
        Err(e) => {
            return ConnectionProbeResult {
                reachable: false,
                authorized: false,
                latency_ms: 0,
                auth_mode: None,
                local_open_auth: false,
                health: None,
                error: Some(e),
            };
        }
    };
    let start = Instant::now();
    let health_url = format!("{base}/v1/health");
    let resp = match http.get(&health_url).timeout(Duration::from_secs(5)).send().await {
        Ok(r) => r,
        Err(e) => {
            return ConnectionProbeResult {
                reachable: false,
                authorized: false,
                latency_ms: start.elapsed().as_millis() as u64,
                auth_mode: None,
                local_open_auth: false,
                health: None,
                error: Some(format!("Unreachable: {e}")),
            };
        }
    };
    let latency_ms = start.elapsed().as_millis() as u64;
    if !resp.status().is_success() {
        return ConnectionProbeResult {
            reachable: false,
            authorized: false,
            latency_ms,
            auth_mode: None,
            local_open_auth: false,
            health: None,
            error: Some(format!("HTTP {}", resp.status())),
        };
    }
    let raw_val: serde_json::Value = match resp.json().await {
        Ok(v) => v,
        Err(e) => {
            return ConnectionProbeResult {
                reachable: true,
                authorized: false,
                latency_ms,
                auth_mode: None,
                local_open_auth: false,
                health: None,
                error: Some(format!("Invalid health payload: {e}")),
            };
        }
    };
    let auth_mode = raw_val
        .get("auth_mode")
        .and_then(|v| v.as_str())
        .map(ToString::to_string);
    let local_open_auth = raw_val
        .get("local_open_auth")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let health = serde_json::from_value::<DaemonHealthDto>(raw_val).ok();

    let cluster_url = format!("{base}/v1/cluster");
    let auth_ok = match apply_bearer(http.get(&cluster_url), token)
        .timeout(Duration::from_secs(5))
        .send()
        .await
    {
        Ok(r) => r.status().is_success(),
        Err(_) => false,
    };

    ConnectionProbeResult {
        reachable: true,
        authorized: auth_ok,
        latency_ms,
        auth_mode,
        local_open_auth,
        health,
        error: if auth_ok {
            None
        } else {
            Some("Reachable, but pairing code or bearer token is required.".to_string())
        },
    }
}

pub async fn claim_pairing_code(
    http: &reqwest::Client,
    raw_base_url: &str,
    code: &str,
    device_label: &str,
) -> Result<(String, ClaimedDeviceTokenDto), TransportError> {
    let base = normalize_base_url(raw_base_url).map_err(TransportError::Protocol)?;
    let trimmed_code = code.trim().to_ascii_uppercase();
    if trimmed_code.is_empty() {
        return Err(TransportError::Protocol(
            "Pairing code cannot be empty.".to_string(),
        ));
    }
    let label = if device_label.trim().is_empty() {
        default_desktop_label()
    } else {
        device_label.trim().to_string()
    };
    let url = format!("{base}/v1/pair/claim");
    let resp = http
        .post(&url)
        .json(&serde_json::json!({
            "code": trimmed_code,
            "label": label,
            "surface": ClientSurface::Desktop,
        }))
        .send()
        .await
        .map_err(|e| TransportError::Network(format!("POST {url} failed: {e}")))?;

    let status = resp.status();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        let body = resp.text().await.unwrap_or_default();
        return Err(TransportError::Unauthorized(extract_error(
            &body,
            "Pairing code rejected or expired.",
        )));
    }
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(TransportError::Network(extract_error(
            &body,
            &format!("Pairing failed (HTTP {status})"),
        )));
    }
    let claimed = resp
        .json::<ClaimedDeviceTokenDto>()
        .await
        .map_err(|e| TransportError::Protocol(format!("Invalid pairing response: {e}")))?;
    Ok((base, claimed))
}

pub async fn fetch_health(
    http: &reqwest::Client,
    base_url: &str,
) -> Result<DaemonHealthDto, TransportError> {
    let url = format!("{base_url}/v1/health");
    let resp = http
        .get(&url)
        .send()
        .await
        .map_err(|e| TransportError::Network(format!("GET /v1/health failed: {e}")))?;
    check_status(resp.status(), "/v1/health")?;
    resp.json::<DaemonHealthDto>()
        .await
        .map_err(|e| TransportError::Protocol(format!("Invalid /v1/health JSON: {e}")))
}

pub async fn fetch_cluster(
    http: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
) -> Result<ClusterStatus, TransportError> {
    let url = format!("{base_url}/v1/cluster");
    let resp = apply_bearer(http.get(&url), token)
        .send()
        .await
        .map_err(|e| TransportError::Network(format!("GET /v1/cluster failed: {e}")))?;
    check_status(resp.status(), "/v1/cluster")?;
    resp.json::<ClusterStatus>()
        .await
        .map_err(|e| TransportError::Protocol(format!("Invalid /v1/cluster JSON: {e}")))
}

pub async fn fetch_mesh_peers(
    http: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
) -> Result<Vec<DiscoveredMeshPeer>, TransportError> {
    let url = format!("{base_url}/v1/mesh/peers");
    let resp = apply_bearer(http.get(&url), token)
        .send()
        .await
        .map_err(|e| TransportError::Network(format!("GET /v1/mesh/peers failed: {e}")))?;
    check_status(resp.status(), "/v1/mesh/peers")?;
    let parsed = resp
        .json::<MeshPeersResp>()
        .await
        .map_err(|e| TransportError::Protocol(format!("Invalid /v1/mesh/peers JSON: {e}")))?;
    Ok(parsed.peers)
}

pub async fn fetch_chats(
    http: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
    limit: usize,
) -> Result<Vec<ChatStackSummaryDto>, TransportError> {
    let url = format!("{base_url}/v1/chats?limit={limit}");
    let resp = apply_bearer(http.get(&url), token)
        .send()
        .await
        .map_err(|e| TransportError::Network(format!("GET /v1/chats failed: {e}")))?;
    check_status(resp.status(), "/v1/chats")?;
    let parsed = resp
        .json::<ChatsListResp>()
        .await
        .map_err(|e| TransportError::Protocol(format!("Invalid /v1/chats JSON: {e}")))?;
    Ok(parsed.chats)
}

pub async fn fetch_timeline(
    http: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
    destination: &str,
    before_seq: Option<u64>,
    limit: usize,
) -> Result<ChatTimelinePage, TransportError> {
    let mut url = format!(
        "{base_url}/v1/chat/timeline?destination={}&limit={limit}",
        url_encode(destination)
    );
    if let Some(before) = before_seq {
        url.push_str(&format!("&before_seq={before}"));
    }
    let resp = apply_bearer(http.get(&url), token)
        .send()
        .await
        .map_err(|e| TransportError::Network(format!("GET /v1/chat/timeline failed: {e}")))?;
    check_status(resp.status(), "/v1/chat/timeline")?;
    resp.json::<ChatTimelinePage>()
        .await
        .map_err(|e| TransportError::Protocol(format!("Invalid /v1/chat/timeline JSON: {e}")))
}

pub async fn fetch_pending_replies(
    http: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
) -> Result<Vec<PendingReplyItem>, TransportError> {
    let url = format!("{base_url}/v1/chat/pending");
    let resp = apply_bearer(http.get(&url), token)
        .send()
        .await
        .map_err(|e| TransportError::Network(format!("GET /v1/chat/pending failed: {e}")))?;
    check_status(resp.status(), "/v1/chat/pending")?;
    let parsed = resp
        .json::<PendingListResp>()
        .await
        .map_err(|e| TransportError::Protocol(format!("Invalid /v1/chat/pending JSON: {e}")))?;
    Ok(parsed.items)
}

pub async fn fetch_projects(
    http: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
) -> Result<Vec<ProjectOverviewDto>, TransportError> {
    let url = format!("{base_url}/v1/projects");
    let resp = apply_bearer(http.get(&url), token)
        .send()
        .await
        .map_err(|e| TransportError::Network(format!("GET /v1/projects failed: {e}")))?;
    check_status(resp.status(), "/v1/projects")?;
    let parsed = resp
        .json::<ProjectsListResp>()
        .await
        .map_err(|e| TransportError::Protocol(format!("Invalid /v1/projects JSON: {e}")))?;
    Ok(parsed.projects)
}

pub async fn fetch_browser_handoffs(
    http: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
) -> Result<Vec<BrowserHandoffSessionDto>, TransportError> {
    let url = format!("{base_url}/v1/browser/handoffs");
    let resp = apply_bearer(http.get(&url), token)
        .send()
        .await
        .map_err(|e| TransportError::Network(format!("GET /v1/browser/handoffs failed: {e}")))?;
    check_status(resp.status(), "/v1/browser/handoffs")?;
    let parsed = resp
        .json::<BrowserHandoffsResp>()
        .await
        .map_err(|e| TransportError::Protocol(format!("Invalid /v1/browser/handoffs JSON: {e}")))?;
    Ok(parsed.sessions)
}

pub async fn fetch_profiles(
    http: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
) -> Result<ProfileCatalogDto, TransportError> {
    let url = format!("{base_url}/v1/profiles");
    let resp = apply_bearer(http.get(&url), token)
        .send()
        .await
        .map_err(|e| TransportError::Network(format!("GET /v1/profiles failed: {e}")))?;
    check_status(resp.status(), "/v1/profiles")?;
    resp.json::<ProfileCatalogDto>()
        .await
        .map_err(|e| TransportError::Protocol(format!("Invalid /v1/profiles JSON: {e}")))
}

pub async fn fetch_quotas(
    http: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
    refresh: bool,
) -> Result<SubscriptionQuotasSnapshot, TransportError> {
    let url = if refresh {
        format!("{base_url}/v1/quotas?refresh=true")
    } else {
        format!("{base_url}/v1/quotas")
    };
    let resp = apply_bearer(http.get(&url), token)
        .send()
        .await
        .map_err(|e| TransportError::Network(format!("GET /v1/quotas failed: {e}")))?;
    check_status(resp.status(), "/v1/quotas")?;
    resp.json::<SubscriptionQuotasSnapshot>()
        .await
        .map_err(|e| TransportError::Protocol(format!("Invalid /v1/quotas JSON: {e}")))
}

pub async fn fetch_resources(
    http: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
) -> Result<ClusterResourcesSnapshot, TransportError> {
    let url = format!("{base_url}/v1/resources");
    let resp = apply_bearer(http.get(&url), token)
        .send()
        .await
        .map_err(|e| TransportError::Network(format!("GET /v1/resources failed: {e}")))?;
    check_status(resp.status(), "/v1/resources")?;
    resp.json::<ClusterResourcesSnapshot>()
        .await
        .map_err(|e| TransportError::Protocol(format!("Invalid /v1/resources JSON: {e}")))
}

pub async fn fetch_execution_inbox(
    http: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
) -> Result<ExecutionInboxDto, TransportError> {
    match call_rpc(
        http,
        base_url,
        token,
        ClientRequest::GetExecutionInbox,
        None,
    )
    .await?
    {
        ClientResponsePayload::ExecutionInbox(inbox) => Ok(inbox),
        other => Err(TransportError::Protocol(format!(
            "Unexpected GetExecutionInbox payload: {other:?}"
        ))),
    }
}

pub async fn trigger_inbox_curation(
    http: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
    force: bool,
) -> Result<ExecutionInboxDto, TransportError> {
    match call_rpc(
        http,
        base_url,
        token,
        ClientRequest::TriggerInboxCuration { force },
        None,
    )
    .await?
    {
        ClientResponsePayload::ExecutionInbox(inbox) => Ok(inbox),
        other => Err(TransportError::Protocol(format!(
            "Unexpected TriggerInboxCuration payload: {other:?}"
        ))),
    }
}

pub async fn restore_inbox_curation(
    http: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
    entry_id: String,
) -> Result<ExecutionInboxDto, TransportError> {
    match call_rpc(
        http,
        base_url,
        token,
        ClientRequest::RestoreInboxCuration { entry_id },
        None,
    )
    .await?
    {
        ClientResponsePayload::ExecutionInbox(inbox) => Ok(inbox),
        other => Err(TransportError::Protocol(format!(
            "Unexpected RestoreInboxCuration payload: {other:?}"
        ))),
    }
}

pub async fn fetch_goals_overview(
    http: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
    days: u32,
) -> Result<GoalDirectorOverviewDto, TransportError> {
    match call_rpc(
        http,
        base_url,
        token,
        ClientRequest::GetGoalDirectorOverview { days },
        None,
    )
    .await?
    {
        ClientResponsePayload::GoalDirectorOverview(ov) => Ok(ov),
        other => Err(TransportError::Protocol(format!(
            "Unexpected GetGoalDirectorOverview payload: {other:?}"
        ))),
    }
}

pub async fn call_rpc(
    http: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
    request: ClientRequest,
    idempotency_key: Option<String>,
) -> Result<ClientResponsePayload, TransportError> {
    let frame = ClientRequestFrame {
        request_id: format!("desk-{}", &Uuid::new_v4().simple().to_string()[..12]),
        idempotency_key,
        request,
    };
    let url = format!("{base_url}/v1/rpc");
    let req_timeout = request_http_timeout(&frame.request);
    let effective_timeout = req_timeout.unwrap_or(Duration::from_secs(25));
    let mut req = apply_bearer(http.post(&url).json(&frame), token);
    if let Some(timeout) = req_timeout {
        req = req.timeout(timeout);
    }
    let resp = req.send().await.map_err(|e| {
        TransportError::Network(format!(
            "POST /v1/rpc failed: {}",
            format_http_error(&e, Some(effective_timeout))
        ))
    })?;
    check_status(resp.status(), "/v1/rpc")?;
    let wire: DaemonWireFrame = resp
        .json()
        .await
        .map_err(|e| TransportError::Protocol(format!("Invalid /v1/rpc response: {e}")))?;
    match wire {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(p),
            ..
        } => Ok(p),
        DaemonWireFrame::Response {
            ok: false,
            error: Some(err),
            ..
        } => {
            if err.code == WireErrorCode::Unauthorized {
                Err(TransportError::Unauthorized(err.message))
            } else {
                Err(TransportError::Protocol(err.message))
            }
        }
        other => Err(TransportError::Protocol(format!(
            "Unexpected RPC frame: {other:?}"
        ))),
    }
}

pub async fn connect_event_stream(
    base_url: &str,
    token: Option<&str>,
    since: Option<EventCursor>,
    client_label: Option<String>,
) -> Result<DaemonWsStream, TransportError> {
    let ws_base = to_ws_base_url(base_url);
    let ws_url = match token.map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) => format!("{ws_base}/v1/ws?token={}", url_encode(t)),
        None => format!("{ws_base}/v1/ws"),
    };
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .map_err(|e| TransportError::Network(format!("WebSocket connect failed: {e}")))?;

    let hello = ClientRequestFrame {
        request_id: format!("hello-{}", &Uuid::new_v4().simple().to_string()[..8]),
        idempotency_key: None,
        request: ClientRequest::Hello {
            protocol_version: PROTOCOL_VERSION,
            client: ClientIdentity {
                client_id: format!("desktop-{}", &Uuid::new_v4().simple().to_string()[..8]),
                surface: ClientSurface::Desktop,
                label: client_label.or_else(|| Some(default_desktop_label())),
            },
            token: token.map(ToString::to_string),
        },
    };
    let hello_json = serde_json::to_string(&hello)
        .map_err(|e| TransportError::Protocol(e.to_string()))?;
    ws.send(WsMessage::Text(hello_json.into()))
        .await
        .map_err(|e| TransportError::Network(format!("WS Hello send failed: {e}")))?;

    match tokio::time::timeout(Duration::from_secs(10), ws.next()).await {
        Ok(Some(Ok(WsMessage::Text(raw)))) => {
            let frame: DaemonWireFrame = serde_json::from_str(&raw)
                .map_err(|e| TransportError::Protocol(format!("Invalid HelloAck: {e}")))?;
            match frame {
                DaemonWireFrame::HelloAck { .. } => {}
                DaemonWireFrame::Response {
                    ok: false,
                    error: Some(err),
                    ..
                } => {
                    if err.code == WireErrorCode::Unauthorized {
                        return Err(TransportError::Unauthorized(err.message));
                    }
                    return Err(TransportError::Protocol(err.message));
                }
                _ => {}
            }
        }
        Ok(Some(Err(e))) => {
            return Err(TransportError::Network(format!(
                "WS Hello read error: {e}"
            )));
        }
        Ok(None) => {
            return Err(TransportError::Network(
                "Daemon closed WebSocket during handshake.".to_string(),
            ));
        }
        Err(_) => {
            return Err(TransportError::Network(
                "Timed out waiting for daemon HelloAck.".to_string(),
            ));
        }
        _ => {}
    }

    let sub = ClientRequestFrame {
        request_id: format!("sub-{}", &Uuid::new_v4().simple().to_string()[..8]),
        idempotency_key: None,
        request: ClientRequest::Subscribe {
            topics: SubscriptionTopic::tui_default(),
            since,
            destination: None,
        },
    };
    let sub_json =
        serde_json::to_string(&sub).map_err(|e| TransportError::Protocol(e.to_string()))?;
    ws.send(WsMessage::Text(sub_json.into()))
        .await
        .map_err(|e| TransportError::Network(format!("WS Subscribe send failed: {e}")))?;

    Ok(ws)
}

pub async fn search_chat_archive(
    http: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
    query: String,
    limit: usize,
) -> Result<Vec<ChatArchiveSearchHitDto>, TransportError> {
    match call_rpc(
        http,
        base_url,
        token,
        ClientRequest::SearchChatArchive {
            query,
            destination: None,
            exclude_destination: None,
            limit,
        },
        None,
    )
    .await?
    {
        ClientResponsePayload::ChatArchiveSearch { hits, .. } => Ok(hits),
        _ => Ok(Vec::new()),
    }
}

pub async fn capture_handoff_frame(
    http: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
    session_id: String,
) -> Result<BrowserHandoffFrameDto, TransportError> {
    match call_rpc(
        http,
        base_url,
        token,
        ClientRequest::CaptureBrowserHandoffFrame { session_id },
        None,
    )
    .await?
    {
        ClientResponsePayload::BrowserHandoffFrame(frame) => Ok(frame),
        other => Err(TransportError::Protocol(format!(
            "Unexpected frame payload: {other:?}"
        ))),
    }
}

pub async fn dispatch_handoff_input(
    http: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
    session_id: String,
    input: BrowserHandoffInput,
) -> Result<BrowserHandoffFrameDto, TransportError> {
    match call_rpc(
        http,
        base_url,
        token,
        ClientRequest::DispatchBrowserHandoffInput { session_id, input },
        None,
    )
    .await?
    {
        ClientResponsePayload::BrowserHandoffFrame(frame) => Ok(frame),
        other => Err(TransportError::Protocol(format!(
            "Unexpected handoff input payload: {other:?}"
        ))),
    }
}

pub async fn start_harness_login(
    http: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
    request: StartHarnessLoginRequest,
) -> Result<BrowserHandoffSessionDto, TransportError> {
    match call_rpc(
        http,
        base_url,
        token,
        ClientRequest::StartHarnessLogin { request },
        None,
    )
    .await?
    {
        ClientResponsePayload::BrowserHandoff(session) => Ok(session),
        other => Err(TransportError::Protocol(format!(
            "Unexpected start harness login payload: {other:?}"
        ))),
    }
}

pub async fn verify_handoff_auth(
    http: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
    session_id: String,
) -> Result<BrowserHandoffSessionDto, TransportError> {
    match call_rpc(
        http,
        base_url,
        token,
        ClientRequest::VerifyBrowserHandoffAuth { session_id },
        None,
    )
    .await?
    {
        ClientResponsePayload::BrowserHandoff(session) => Ok(session),
        other => Err(TransportError::Protocol(format!(
            "Unexpected verify handoff auth payload: {other:?}"
        ))),
    }
}

pub async fn inspect_fs_tree(
    http: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
    project_id: String,
) -> Result<PeerFsTreeResponse, TransportError> {
    match call_rpc(
        http,
        base_url,
        token,
        ClientRequest::InspectWorkspaceFsTree {
            project_id,
            worker_id: None,
            workspace_path: None,
            worktree_path: None,
            include_worktrees: true,
        },
        None,
    )
    .await?
    {
        ClientResponsePayload::WorkspaceFsTree(tree) => Ok(tree),
        other => Err(TransportError::Protocol(format!(
            "Unexpected workspace tree payload: {other:?}"
        ))),
    }
}

pub async fn inspect_context_composition(
    http: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
    project_id: Option<String>,
    target_role: String,
    harness: Option<String>,
) -> Result<ContextCompositionReportDto, TransportError> {
    match call_rpc(
        http,
        base_url,
        token,
        ClientRequest::InspectContextComposition {
            project_id,
            target_role,
            harness,
        },
        None,
    )
    .await?
    {
        ClientResponsePayload::ContextComposition(report) => Ok(report),
        other => Err(TransportError::Protocol(format!(
            "Unexpected context composition payload: {other:?}"
        ))),
    }
}

pub async fn list_system_prompts(
    http: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
) -> Result<SystemPromptCatalogDto, TransportError> {
    match call_rpc(
        http,
        base_url,
        token,
        ClientRequest::ListSystemPrompts,
        None,
    )
    .await?
    {
        ClientResponsePayload::SystemPromptCatalog(catalog) => Ok(catalog),
        other => Err(TransportError::Protocol(format!(
            "Unexpected system prompts catalog payload: {other:?}"
        ))),
    }
}

pub async fn inspect_file_diff(
    http: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
    project_id: String,
    path: String,
) -> Result<PeerFsDiffResponse, TransportError> {
    match call_rpc(
        http,
        base_url,
        token,
        ClientRequest::InspectWorkspaceFileDiff {
            project_id,
            worker_id: None,
            workspace_path: None,
            worktree_path: None,
            path,
        },
        None,
    )
    .await?
    {
        ClientResponsePayload::WorkspaceFileDiff(diff) => Ok(diff),
        other => Err(TransportError::Protocol(format!(
            "Unexpected file diff payload: {other:?}"
        ))),
    }
}

pub fn default_desktop_label() -> String {
    let os = if cfg!(target_os = "windows") {
        "Windows"
    } else if cfg!(target_os = "linux") {
        "Linux"
    } else {
        "Desktop"
    };
    format!("Anvil Desktop ({os})")
}

fn extract_error(body: &str, fallback: &str) -> String {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(body)
        && let Some(msg) = v.get("error").and_then(|e| e.as_str())
        && !msg.trim().is_empty()
    {
        return msg.trim().to_string();
    }
    if !body.trim().is_empty() && body.len() < 240 {
        body.trim().to_string()
    } else {
        fallback.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires live local anvil-agentd on http://127.0.0.1:4180"]
    async fn live_daemon_hydration_and_ws_replay_smoke() {
        let http = build_http_client();
        let base = "http://127.0.0.1:4180";

        let probe = probe_connection(&http, base, None).await;
        assert!(probe.reachable, "local daemon unreachable: {:?}", probe.error);
        assert!(probe.authorized, "local daemon unauthorized: {:?}", probe.error);

        let health = fetch_health(&http, base).await.expect("fetch_health");
        assert!(health.ok);

        let cluster = fetch_cluster(&http, base, None).await.expect("fetch_cluster");
        assert!(!cluster.self_node.label.is_empty());

        let chats = fetch_chats(&http, base, None, 20).await.expect("fetch_chats");
        assert!(!chats.is_empty(), "expected at least one persisted chat");

        let page = fetch_timeline(&http, base, None, &chats[0].destination, None, 20)
            .await
            .expect("fetch_timeline");
        assert_eq!(page.destination, chats[0].destination);

        let _pending = fetch_pending_replies(&http, base, None)
            .await
            .expect("fetch_pending_replies");
        let _projects = fetch_projects(&http, base, None)
            .await
            .expect("fetch_projects");
        let _handoffs = fetch_browser_handoffs(&http, base, None)
            .await
            .expect("fetch_browser_handoffs");
        let _profiles = fetch_profiles(&http, base, None)
            .await
            .expect("fetch_profiles");
        let _quotas = fetch_quotas(&http, base, None, false)
            .await
            .expect("fetch_quotas");
        let _resources = fetch_resources(&http, base, None)
            .await
            .expect("fetch_resources");

        let mut ws = connect_event_stream(base, None, None, Some("smoke-test".into()))
            .await
            .expect("connect_event_stream");
        let mut saw_replay_complete = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_secs(2), ws.next()).await {
                Ok(Some(Ok(WsMessage::Text(txt)))) => {
                    let frame: DaemonWireFrame =
                        serde_json::from_str(&txt).expect("valid DaemonWireFrame");
                    if matches!(frame, DaemonWireFrame::ReplayComplete { .. }) {
                        saw_replay_complete = true;
                        break;
                    }
                }
                _ => break,
            }
        }
        let _ = ws.close(None).await;
        assert!(saw_replay_complete, "did not receive ReplayComplete over WS");
    }
}
