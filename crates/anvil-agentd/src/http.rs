//! Authenticated HTTP + WebSocket transport for mobile apps (chat slice), remote TUIs,
//! desktop apps, Iso Studio, and peer-to-peer daemon replication & election RPCs.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use anvil_protocol::{
    BrowserHandoffInput, ClientRequest, ClientRequestFrame, ClientResponsePayload, ClientSurface,
    DaemonWireFrame, PeerBrowserRpcRequest, PeerEventsResponse, PeerForwardRequest,
    PeerForwardResponse, PeerFsApplyRequest, PeerFsApplyResponse, PeerFsDiffRequest,
    PeerFsDiffResponse, PeerFsExportRequest, PeerFsExportResponse, PeerFsTreeRequest,
    PeerFsTreeResponse, PeerHeartbeatRequest, PeerRepoBundleApplyRequest,
    PeerRepoBundleApplyResponse, PeerRepoBundleExportRequest, PeerRepoBundleExportResponse,
    PeerRepoStateRequest, PeerRepoStateResponse, PeerTelemetryRequest, PeerVoteRequest,
    QuestionAnswerDto, SubscriptionTopic, WireError, WireErrorCode,
};
use axum::extract::DefaultBodyLimit;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc};
use tower_http::cors::{Any, CorsLayer};

use crate::config::DaemonAuthMode;
use crate::mobile_web::{
    mobile_chat_html, mobile_favicon_png, mobile_icon_192_png, mobile_manifest_json,
};
use crate::peer_mesh::{CLUSTER_TOKEN_HEADER, PeerMeshManager};
use crate::remote_ops::{serve_peer_ops_events_ws, serve_peer_ops_exec_ws};
use crate::remote_worker::{
    PeerWorkerRpcRequest, execute_peer_worker_rpc, serve_peer_worker_events_ws,
};

#[derive(Clone)]
pub struct HttpState {
    pub mesh: PeerMeshManager,
    pub admin_token: Option<String>,
    pub auth_mode: DaemonAuthMode,
    pub allow_unauthenticated_loopback: bool,
}

fn is_local_or_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                // CGNAT / Tailscale / NetBird overlay space (100.64.0.0/10)
                || (a == 100 && (64..=127).contains(&b))
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_local_or_private_ip(IpAddr::V4(v4));
            }
            let seg0 = v6.segments()[0];
            v6.is_loopback()
                || (seg0 & 0xfe00) == 0xfc00 // Unique Local Address (fc00::/7)
                || (seg0 & 0xffc0) == 0xfe80 // Link-local (fe80::/10)
        }
    }
}

fn allows_unauthenticated_client(state: &HttpState, remote: SocketAddr) -> bool {
    match state.auth_mode {
        DaemonAuthMode::Local => is_local_or_private_ip(remote.ip()),
        DaemonAuthMode::Paired => state.allow_unauthenticated_loopback && remote.ip().is_loopback(),
        DaemonAuthMode::Strict => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClientAuthLevel {
    Admin,
    PairedDevice,
}

pub fn build_http_router(state: HttpState) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    Router::new()
        // Embedded mobile-first PWA chat surface (speaks `/v1/*` directly for instant phone testing)
        .route("/mobile", get(mobile_chat_html))
        .route("/mobile/", get(mobile_chat_html))
        .route("/mobile/manifest.json", get(mobile_manifest_json))
        .route("/mobile/favicon.png", get(mobile_favicon_png))
        .route("/mobile/icon-192.png", get(mobile_icon_192_png))
        .route("/favicon.png", get(mobile_favicon_png))
        // Public health & one-time pairing claim
        .route("/v1/health", get(health))
        .route("/v1/pair/claim", post(claim_pairing_code))
        // Authenticated client endpoints (Mobile, TUI, Desktop, Studio)
        .route("/v1/cluster", get(cluster_status))
        .route("/v1/mesh/peers", get(discover_mesh_peers))
        .route("/v1/rpc", post(rpc_handler))
        .route("/v1/chat/timeline", get(chat_timeline))
        .route("/v1/chat/pending", get(chat_pending))
        .route("/v1/chat/questions", get(list_question_prompts))
        .route("/v1/chat/questions/{id}/answer", post(answer_question_http))
        .route(
            "/v1/chat/questions/{id}/dismiss",
            post(dismiss_question_http),
        )
        .route("/v1/chats", get(list_chats).post(create_chat))
        .route("/v1/chats/search", get(search_chat_archive))
        .route("/v1/projects", get(list_projects))
        .route("/v1/profiles", get(list_profiles))
        .route("/v1/doctor", get(get_cluster_doctor))
        .route("/v1/quotas", get(inspect_quotas))
        .route("/v1/resources", get(inspect_resources))
        .route("/v1/goals", get(get_goals_overview).post(upsert_goal_http))
        .route("/v1/goals/config", post(update_goal_config_http))
        .route("/v1/goals/sweep", post(trigger_goal_sweep_http))
        .route("/v1/goals/dispatches/{id}/veto", post(veto_goal_dispatch_http))
        .route(
            "/v1/goals/dispatches/{id}/run-now",
            post(execute_goal_dispatch_http),
        )
        .route("/v1/usage/daily", get(get_daily_usage_http))
        .route("/v1/browser/handoffs", get(list_browser_handoffs))
        .route("/v1/browser/handoffs/{id}/frame", get(browser_handoff_frame))
        .route("/v1/browser/handoffs/{id}/input", post(browser_handoff_input))
        .route(
            "/v1/browser/handoffs/{id}/relay-oauth",
            post(browser_handoff_relay_oauth),
        )
        .route(
            "/v1/browser/handoffs/{id}/complete",
            post(browser_handoff_complete),
        )
        .route("/v1/browser/handoffs/{id}/close", post(browser_handoff_close))
        .route("/v1/ws", get(ws_upgrade))
        // Symmetric Peer Mesh RPC endpoints
        .route("/v1/peer/vote", post(peer_vote))
        .route("/v1/peer/heartbeat", post(peer_heartbeat))
        .route("/v1/peer/events", get(peer_events))
        .route("/v1/peer/snapshot", get(peer_snapshot))
        .route("/v1/peer/forward", post(peer_forward))
        .route("/v1/peer/worker/rpc", post(peer_worker_rpc))
        .route("/v1/peer/worker/ws", get(peer_worker_ws))
        .route("/v1/peer/ops/ws", get(peer_ops_ws))
        .route("/v1/peer/ops/events/ws", get(peer_ops_events_ws))
        .route("/v1/peer/browser/rpc", post(peer_browser_rpc))
        // Peer-to-peer JIT Git bundle & dirty working-tree workspace replication
        .route("/v1/peer/repo/state", post(peer_repo_state))
        .route(
            "/v1/peer/repo/export",
            post(peer_repo_export).layer(DefaultBodyLimit::max(128 * 1024 * 1024)),
        )
        .route(
            "/v1/peer/repo/apply",
            post(peer_repo_apply).layer(DefaultBodyLimit::max(128 * 1024 * 1024)),
        )
        // Peer-to-peer JIT arbitrary file/directory tar.gz copy over the wire
        .route(
            "/v1/peer/fs/export",
            post(peer_fs_export).layer(DefaultBodyLimit::max(128 * 1024 * 1024)),
        )
        .route(
            "/v1/peer/fs/apply",
            post(peer_fs_apply).layer(DefaultBodyLimit::max(128 * 1024 * 1024)),
        )
        // Peer-to-peer read-only workspace FS tree, git worktrees, and visual diff inspection
        .route("/v1/peer/fs/tree", post(peer_fs_tree))
        .route("/v1/peer/fs/diff", post(peer_fs_diff))
        // Peer-to-peer read-only node resources & subscription quota telemetry
        .route("/v1/peer/telemetry", post(peer_telemetry))
        .layer(cors)
        .with_state(Arc::new(state))
}

fn extract_bearer(headers: &HeaderMap, query_token: Option<&str>) -> Option<String> {
    if let Some(auth) = headers.get("authorization").and_then(|v| v.to_str().ok())
        && let Some(rest) = auth.strip_prefix("Bearer ").or_else(|| auth.strip_prefix("bearer "))
        && !rest.trim().is_empty()
    {
        return Some(rest.trim().to_string());
    }
    query_token
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn authorize_client(
    state: &HttpState,
    remote: SocketAddr,
    headers: &HeaderMap,
    query_token: Option<&str>,
) -> Result<ClientAuthLevel, StatusCode> {
    if let Some(tok) = extract_bearer(headers, query_token) {
        if state
            .admin_token
            .as_deref()
            .is_some_and(|expected| expected == tok)
        {
            return Ok(ClientAuthLevel::Admin);
        }
        if state
            .mesh
            .runtime()
            .store()
            .verify_device_token(&tok)
            .ok()
            .flatten()
            .is_some()
        {
            return Ok(ClientAuthLevel::PairedDevice);
        }
        return Err(StatusCode::UNAUTHORIZED);
    }

    if allows_unauthenticated_client(state, remote) {
        return Ok(ClientAuthLevel::Admin);
    }

    Err(StatusCode::UNAUTHORIZED)
}

fn authorize_peer(state: &HttpState, headers: &HeaderMap) -> Result<(), StatusCode> {
    let Some(expected) = state.mesh.cluster_token() else {
        return Ok(());
    };
    let supplied = headers
        .get(CLUSTER_TOKEN_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .or_else(|| {
            headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .and_then(|a| a.strip_prefix("Bearer ").or_else(|| a.strip_prefix("bearer ")))
                .map(str::trim)
        });
    if supplied == Some(expected) {
        Ok(())
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

async fn health(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
) -> Json<Value> {
    let h = state.mesh.runtime().health().await;
    let mut val = serde_json::to_value(h).unwrap_or_else(|_| json!({"ok": true}));
    if let Some(obj) = val.as_object_mut() {
        obj.insert("auth_mode".to_string(), json!(state.auth_mode.as_str()));
        obj.insert(
            "local_open_auth".to_string(),
            json!(allows_unauthenticated_client(&state, remote)),
        );
    }
    Json(val)
}

#[derive(Deserialize)]
struct ClaimPairingReq {
    code: String,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    surface: Option<ClientSurface>,
}

async fn claim_pairing_code(
    State(state): State<Arc<HttpState>>,
    Json(body): Json<ClaimPairingReq>,
) -> impl IntoResponse {
    match state
        .mesh
        .runtime()
        .store()
        .claim_pairing_code(&body.code, body.label, body.surface)
    {
        Ok(claimed) => (
            StatusCode::OK,
            Json(serde_json::to_value(claimed).unwrap_or_else(|_| json!({}))),
        ),
        Err(err) => (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": err.to_string() })),
        ),
    }
}

async fn cluster_status(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(code) = authorize_client(&state, remote, &headers, None) {
        return (code, Json(json!({ "error": "unauthorized" })));
    }
    let st = state.mesh.runtime().cluster_status().await;
    (
        StatusCode::OK,
        Json(serde_json::to_value(st).unwrap_or_else(|_| json!({}))),
    )
}

async fn discover_mesh_peers(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(code) = authorize_client(&state, remote, &headers, None) {
        return (code, Json(json!({ "error": "unauthorized" })));
    }
    let peers = state.mesh.runtime().discover_mesh_peers().await;
    (StatusCode::OK, Json(json!({ "peers": peers })))
}

async fn rpc_handler(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(frame): Json<ClientRequestFrame>,
) -> impl IntoResponse {
    let auth = match authorize_client(&state, remote, &headers, None) {
        Ok(level) => level,
        Err(code) => return (code, Json(json!({ "error": "unauthorized" }))),
    };
    let trusted_admin = auth == ClientAuthLevel::Admin;
    let resp = state.mesh.execute_or_forward(frame, trusted_admin).await;
    (
        StatusCode::OK,
        Json(serde_json::to_value(resp).unwrap_or_else(|_| json!({}))),
    )
}

#[derive(Deserialize)]
struct TimelineQuery {
    #[serde(default)]
    destination: Option<String>,
    #[serde(default)]
    before_seq: Option<u64>,
    #[serde(default)]
    after_seq: Option<u64>,
    #[serde(default = "default_limit")]
    limit: usize,
}

fn default_limit() -> usize {
    50
}

async fn chat_timeline(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<TimelineQuery>,
) -> impl IntoResponse {
    if let Err(code) = authorize_client(&state, remote, &headers, None) {
        return (code, Json(json!({ "error": "unauthorized" })));
    }
    let dest = q.destination.as_deref().unwrap_or("local_chat");
    match state
        .mesh
        .runtime()
        .store()
        .chat_timeline(dest, q.before_seq, q.after_seq, q.limit)
    {
        Ok(page) => (
            StatusCode::OK,
            Json(serde_json::to_value(page).unwrap_or_else(|_| json!({}))),
        ),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        ),
    }
}

#[derive(Deserialize)]
struct PendingQuery {
    #[serde(default)]
    destination: Option<String>,
}

async fn chat_pending(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<PendingQuery>,
) -> impl IntoResponse {
    if let Err(code) = authorize_client(&state, remote, &headers, None) {
        return (code, Json(json!({ "error": "unauthorized" })));
    }
    match state
        .mesh
        .runtime()
        .store()
        .list_pending_replies(q.destination.as_deref())
    {
        Ok(items) => (StatusCode::OK, Json(json!({ "items": items }))),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        ),
    }
}

#[derive(Deserialize)]
struct QuestionPromptsQuery {
    #[serde(default)]
    destination: Option<String>,
    #[serde(default)]
    include_resolved: bool,
}

async fn list_question_prompts(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<QuestionPromptsQuery>,
) -> impl IntoResponse {
    if let Err(code) = authorize_client(&state, remote, &headers, None) {
        return (code, Json(json!({ "error": "unauthorized" })));
    }
    match state
        .mesh
        .runtime()
        .store()
        .list_question_prompts(q.destination.as_deref(), q.include_resolved)
    {
        Ok(prompts) => (StatusCode::OK, Json(json!({ "prompts": prompts }))),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        ),
    }
}

#[derive(Deserialize)]
struct AnswerQuestionBody {
    answers: Vec<QuestionAnswerDto>,
    #[serde(default)]
    destination: Option<String>,
}

async fn answer_question_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(prompt_id): Path<String>,
    Json(body): Json<AnswerQuestionBody>,
) -> impl IntoResponse {
    let auth = match authorize_client(&state, remote, &headers, None) {
        Ok(level) => level,
        Err(code) => return (code, Json(json!({ "error": "unauthorized" }))),
    };
    let frame = ClientRequestFrame {
        request_id: "http-answer-question".to_string(),
        idempotency_key: None,
        request: ClientRequest::AnswerQuestion {
            prompt_id,
            answers: body.answers,
            destination: body.destination,
        },
    };
    let resp = state
        .mesh
        .execute_or_forward(frame, auth == ClientAuthLevel::Admin)
        .await;
    match resp {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::QuestionPrompt(prompt)),
            ..
        } => (StatusCode::OK, Json(json!({ "prompt": prompt }))),
        DaemonWireFrame::Response {
            error: Some(err), ..
        } => {
            let status = match err.code {
                WireErrorCode::NotFound => StatusCode::NOT_FOUND,
                WireErrorCode::InvalidRequest => StatusCode::BAD_REQUEST,
                WireErrorCode::Unauthorized => StatusCode::UNAUTHORIZED,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            };
            (status, Json(json!({ "error": err.message })))
        }
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "unexpected answer_question response" })),
        ),
    }
}

#[derive(Deserialize)]
struct DismissQuestionBody {
    #[serde(default)]
    reason: Option<String>,
}

async fn dismiss_question_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(prompt_id): Path<String>,
    body: Option<Json<DismissQuestionBody>>,
) -> impl IntoResponse {
    let auth = match authorize_client(&state, remote, &headers, None) {
        Ok(level) => level,
        Err(code) => return (code, Json(json!({ "error": "unauthorized" }))),
    };
    let frame = ClientRequestFrame {
        request_id: "http-dismiss-question".to_string(),
        idempotency_key: None,
        request: ClientRequest::DismissQuestion {
            prompt_id,
            reason: body.and_then(|b| b.0.reason),
        },
    };
    let resp = state
        .mesh
        .execute_or_forward(frame, auth == ClientAuthLevel::Admin)
        .await;
    match resp {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::QuestionPrompt(prompt)),
            ..
        } => (StatusCode::OK, Json(json!({ "prompt": prompt }))),
        DaemonWireFrame::Response {
            error: Some(err), ..
        } => {
            let status = match err.code {
                WireErrorCode::NotFound => StatusCode::NOT_FOUND,
                WireErrorCode::InvalidRequest => StatusCode::BAD_REQUEST,
                WireErrorCode::Unauthorized => StatusCode::UNAUTHORIZED,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            };
            (status, Json(json!({ "error": err.message })))
        }
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "unexpected dismiss_question response" })),
        ),
    }
}

#[derive(Deserialize)]
struct ListChatsQuery {
    #[serde(default)]
    limit: Option<usize>,
}

async fn list_chats(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<ListChatsQuery>,
) -> impl IntoResponse {
    let auth = match authorize_client(&state, remote, &headers, None) {
        Ok(level) => level,
        Err(code) => return (code, Json(json!({ "error": "unauthorized" }))),
    };
    let frame = ClientRequestFrame {
        request_id: "http-list-chats".to_string(),
        idempotency_key: None,
        request: ClientRequest::ListChats {
            limit: q.limit.unwrap_or(40).clamp(1, 200),
        },
    };
    let resp = state
        .mesh
        .execute_or_forward(frame, auth == ClientAuthLevel::Admin)
        .await;
    match resp {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::Chats { chats }),
            ..
        } => (StatusCode::OK, Json(json!({ "chats": chats }))),
        DaemonWireFrame::Response {
            error: Some(err), ..
        } => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.message })),
        ),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "unexpected list_chats response" })),
        ),
    }
}

#[derive(Deserialize)]
struct CreateChatBody {
    #[serde(default)]
    title: Option<String>,
}

async fn create_chat(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<CreateChatBody>,
) -> impl IntoResponse {
    let auth = match authorize_client(&state, remote, &headers, None) {
        Ok(level) => level,
        Err(code) => return (code, Json(json!({ "error": "unauthorized" }))),
    };
    let frame = ClientRequestFrame {
        request_id: "http-create-chat".to_string(),
        idempotency_key: None,
        request: ClientRequest::CreateChat { title: body.title },
    };
    let resp = state
        .mesh
        .execute_or_forward(frame, auth == ClientAuthLevel::Admin)
        .await;
    match resp {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::ChatCreated(chat)),
            ..
        } => (StatusCode::OK, Json(json!({ "chat": chat }))),
        DaemonWireFrame::Response {
            error: Some(err), ..
        } => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.message })),
        ),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "unexpected create_chat response" })),
        ),
    }
}

#[derive(Deserialize)]
struct SearchChatsQuery {
    #[serde(default)]
    q: String,
    #[serde(default)]
    destination: Option<String>,
    #[serde(default)]
    exclude_destination: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

async fn search_chat_archive(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<SearchChatsQuery>,
) -> impl IntoResponse {
    let auth = match authorize_client(&state, remote, &headers, None) {
        Ok(level) => level,
        Err(code) => return (code, Json(json!({ "error": "unauthorized" }))),
    };
    let frame = ClientRequestFrame {
        request_id: "http-search-chats".to_string(),
        idempotency_key: None,
        request: ClientRequest::SearchChatArchive {
            query: q.q,
            destination: q.destination,
            exclude_destination: q.exclude_destination,
            limit: q.limit.unwrap_or(12).clamp(1, 50),
        },
    };
    let resp = state
        .mesh
        .execute_or_forward(frame, auth == ClientAuthLevel::Admin)
        .await;
    match resp {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::ChatArchiveSearch { query, hits }),
            ..
        } => (StatusCode::OK, Json(json!({ "query": query, "hits": hits }))),
        DaemonWireFrame::Response {
            error: Some(err), ..
        } => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.message })),
        ),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "unexpected search_chat_archive response" })),
        ),
    }
}

async fn list_profiles(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let auth = match authorize_client(&state, remote, &headers, None) {
        Ok(level) => level,
        Err(code) => return (code, Json(json!({ "error": "unauthorized" }))),
    };
    let frame = ClientRequestFrame {
        request_id: "http-list-profiles".to_string(),
        idempotency_key: None,
        request: ClientRequest::ListProfiles,
    };
    let resp = state
        .mesh
        .execute_or_forward(frame, auth == ClientAuthLevel::Admin)
        .await;
    match resp {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::ProfileCatalog(catalog)),
            ..
        } => (
            StatusCode::OK,
            Json(serde_json::to_value(catalog).unwrap_or_else(|_| json!({}))),
        ),
        DaemonWireFrame::Response {
            error: Some(err), ..
        } => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.message })),
        ),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "unexpected list_profiles response" })),
        ),
    }
}

async fn list_projects(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(code) = authorize_client(&state, remote, &headers, None) {
        return (code, Json(json!({ "error": "unauthorized" })));
    }
    match state.mesh.runtime().list_project_overviews().await {
        Ok(projects) => (StatusCode::OK, Json(json!({ "projects": projects }))),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        ),
    }
}

#[derive(Deserialize)]
struct WsAuthQuery {
    #[serde(default)]
    token: Option<String>,
}

async fn ws_upgrade(
    ws: WebSocketUpgrade,
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<WsAuthQuery>,
) -> impl IntoResponse {
    let initial_auth = authorize_client(&state, remote, &headers, q.token.as_deref()).ok();
    // Allow upgrade even if token will be presented in the first `Hello` frame,
    // or enforce immediately when no loopback/header auth is present on non-Hello frames.
    ws.on_upgrade(move |socket| handle_ws(socket, state, remote, initial_auth))
}

#[derive(Debug, Clone)]
struct WsSubscription {
    topics: Vec<SubscriptionTopic>,
    destination: Option<String>,
    min_seq: u64,
}

async fn handle_ws(
    mut socket: WebSocket,
    state: Arc<HttpState>,
    remote: SocketAddr,
    mut auth_level: Option<ClientAuthLevel>,
) {
    let mut sub_rx = state.mesh.runtime().subscribe();
    let mut active_sub: Option<WsSubscription> = None;
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<DaemonWireFrame>();

    loop {
        tokio::select! {
            Some(frame) = out_rx.recv() => {
                if let Ok(text) = serde_json::to_string(&frame)
                    && socket.send(Message::Text(text.into())).await.is_err()
                {
                    break;
                }
            }
            ev_res = sub_rx.recv(), if active_sub.is_some() => {
                match ev_res {
                    Ok(env) => {
                        if let Some(sub) = &mut active_sub {
                            if matches!(env.event, anvil_protocol::DaemonEvent::RuntimeReset) {
                                sub.min_seq = 0;
                            }
                            if env.cursor.seq > 0 && env.cursor.seq <= sub.min_seq && env.event.is_durable() {
                                continue;
                            }
                            if env.matches_filter(&sub.topics, sub.destination.as_deref()) {
                                if env.event.is_durable() {
                                    sub.min_seq = sub.min_seq.max(env.cursor.seq);
                                }
                                let _ = out_tx.send(DaemonWireFrame::Event { envelope: env });
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        let frame: ClientRequestFrame = match serde_json::from_str(&text) {
                            Ok(f) => f,
                            Err(err) => {
                                let _ = out_tx.send(DaemonWireFrame::err(
                                    "parse-error",
                                    WireError::new(WireErrorCode::InvalidRequest, format!("invalid frame: {err}")),
                                ));
                                continue;
                            }
                        };

                        // Authenticate via `Hello.token` if not already authenticated via HTTP header/query.
                        if let ClientRequest::Hello { ref token, .. } = frame.request {
                            if auth_level.is_none() {
                                if let Some(tok) = token.as_deref() {
                                    if state.admin_token.as_deref() == Some(tok) {
                                        auth_level = Some(ClientAuthLevel::Admin);
                                    } else if state.mesh.runtime().store().verify_device_token(tok).ok().flatten().is_some() {
                                        auth_level = Some(ClientAuthLevel::PairedDevice);
                                    }
                                } else if allows_unauthenticated_client(&state, remote) {
                                    auth_level = Some(ClientAuthLevel::Admin);
                                }
                            }
                            if auth_level.is_none() {
                                let _ = out_tx.send(DaemonWireFrame::err(
                                    frame.request_id,
                                    WireError::new(WireErrorCode::Unauthorized, "missing or invalid device bearer token"),
                                ));
                                continue;
                            }
                            let ack = state.mesh.runtime().execute_request(frame, false).await;
                            let _ = out_tx.send(ack);
                            continue;
                        }

                        let Some(level) = auth_level else {
                            let _ = out_tx.send(DaemonWireFrame::err(
                                frame.request_id,
                                WireError::new(WireErrorCode::Unauthorized, "unauthorized: send Hello with valid token or Authorization header"),
                            ));
                            continue;
                        };

                        match frame.request {
                            ClientRequest::Subscribe {
                                topics,
                                since,
                                destination,
                            } => {
                                let resolved = if topics.is_empty() {
                                    SubscriptionTopic::all()
                                } else {
                                    topics
                                };
                                let after_seq = since.map(|c| c.seq).unwrap_or(0);
                                let mut last_seq = after_seq;
                                if let Ok(missed) = state.mesh.runtime().store().events_after(
                                    after_seq,
                                    &resolved,
                                    destination.as_deref(),
                                    2000,
                                ) {
                                    for env in missed {
                                        last_seq = last_seq.max(env.cursor.seq);
                                        let _ = out_tx.send(DaemonWireFrame::Event { envelope: env });
                                    }
                                }
                                let _ = out_tx.send(DaemonWireFrame::ReplayComplete {
                                    subscribed_topics: resolved.clone(),
                                    head_cursor: state.mesh.runtime().head_cursor(),
                                });
                                active_sub = Some(WsSubscription {
                                    topics: resolved,
                                    destination,
                                    min_seq: last_seq,
                                });
                            }
                            ClientRequest::Unsubscribe => {
                                active_sub = None;
                                let _ = out_tx.send(DaemonWireFrame::ok(
                                    frame.request_id,
                                    ClientResponsePayload::Ack {
                                        message: "unsubscribed".to_string(),
                                    },
                                ));
                            }
                            _ => {
                                let resp = state
                                    .mesh
                                    .execute_or_forward(frame, level == ClientAuthLevel::Admin)
                                    .await;
                                let _ = out_tx.send(resp);
                            }
                        }
                    }
                    Some(Ok(Message::Ping(p))) => {
                        if socket.send(Message::Pong(p)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    _ => {}
                }
            }
        }
    }
}

// --- Symmetric Peer Mesh Routes (`/v1/peer/*`) ---

async fn peer_vote(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    Json(req): Json<PeerVoteRequest>,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return (code, Json(json!({ "error": "unauthorized peer" })));
    }
    if !req.candidate_addr.trim().is_empty() {
        state
            .mesh
            .runtime()
            .leadership()
            .merge_discovered_peer_addrs(vec![req.candidate_addr.clone()]);
    }
    let my_cursor = state.mesh.runtime().head_cursor();
    let resp = state
        .mesh
        .runtime()
        .leadership()
        .handle_vote_request(req, my_cursor);
    (
        StatusCode::OK,
        Json(serde_json::to_value(resp).unwrap_or_else(|_| json!({}))),
    )
}

async fn peer_heartbeat(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    Json(req): Json<PeerHeartbeatRequest>,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return (code, Json(json!({ "error": "unauthorized peer" })));
    }
    let leader_id = req.leader_id.to_string();
    let leader_label = req.leader_label.clone();
    let leader_addr = req.leader_addr.clone();
    let leader_harnesses = req.leader_harnesses.clone();
    let leader_platform = req.leader_platform.clone();
    let leader_state_epoch = req.state_epoch;
    let my_cursor = state.mesh.runtime().head_cursor();
    let my_epoch = state.mesh.runtime().state_epoch();
    let my_mesh = Some(state.mesh.runtime().mesh().provider_kind());
    let (resp, role_changed) = state
        .mesh
        .runtime()
        .leadership()
        .handle_heartbeat(req, my_cursor, my_mesh);
    if resp.accepted && leader_state_epoch != my_epoch {
        state.mesh.invalidate_snapshot_sync();
    }
    let effective_leader_addr = state
        .mesh
        .resolve_effective_peer_addr(&leader_id, &leader_addr)
        .await;
    state
        .mesh
        .ensure_remote_peer_workers_registered(
            &leader_id,
            &leader_label,
            &effective_leader_addr,
            &leader_harnesses,
            Some(&leader_platform),
        )
        .await;
    if role_changed {
        state.mesh.runtime().notify_leadership_changed().await;
    }
    (
        StatusCode::OK,
        Json(serde_json::to_value(resp).unwrap_or_else(|_| json!({}))),
    )
}

#[derive(Deserialize)]
struct PeerEventsQuery {
    #[serde(default)]
    after_seq: u64,
    #[serde(default = "default_peer_events_limit")]
    limit: usize,
    #[serde(default)]
    state_epoch: Option<u64>,
}

fn default_peer_events_limit() -> usize {
    500
}

async fn peer_events(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    Query(q): Query<PeerEventsQuery>,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return (code, Json(json!({ "error": "unauthorized peer" })));
    }
    let rt = state.mesh.runtime();
    let head_cursor = rt.head_cursor();
    let state_epoch = rt.state_epoch();
    let snapshot_required = q.after_seq > head_cursor.seq
        || q.state_epoch.is_some_and(|e| e != state_epoch);
    let chat_activities = rt.active_chat_activities();
    match rt.store().all_events_after(q.after_seq, q.limit) {
        Ok(events) => {
            let body = PeerEventsResponse {
                term: rt.leadership().current_term(),
                leader_id: rt.identity().node_id.clone(),
                events,
                head_cursor,
                snapshot_required,
                state_epoch,
                chat_activities,
            };
            (
                StatusCode::OK,
                Json(serde_json::to_value(body).unwrap_or_else(|_| json!({}))),
            )
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        ),
    }
}

async fn peer_snapshot(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return (code, Json(json!({ "error": "unauthorized peer" })));
    }
    match state.mesh.runtime().export_snapshot().await {
        Ok(snap) => (
            StatusCode::OK,
            Json(serde_json::to_value(snap).unwrap_or_else(|_| json!({}))),
        ),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        ),
    }
}

async fn peer_forward(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    Json(req): Json<PeerForwardRequest>,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return (code, Json(json!({ "error": "unauthorized peer" })));
    }
    let rt = state.mesh.runtime();
    let response = rt.execute_request(req.frame, false).await;
    let body = PeerForwardResponse {
        handled_by: rt.identity().node_id.clone(),
        term: rt.leadership().current_term(),
        response,
    };
    (
        StatusCode::OK,
        Json(serde_json::to_value(body).unwrap_or_else(|_| json!({}))),
    )
}

async fn peer_worker_rpc(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    Json(req): Json<PeerWorkerRpcRequest>,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return (code, Json(json!({ "error": "unauthorized peer" })));
    }
    let resp = execute_peer_worker_rpc(state.mesh.runtime(), req).await;
    (
        StatusCode::OK,
        Json(serde_json::to_value(resp).unwrap_or_else(|_| json!({}))),
    )
}

async fn peer_worker_ws(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return code.into_response();
    }
    let rt = state.mesh.runtime().clone();
    ws.on_upgrade(move |socket| serve_peer_worker_events_ws(rt, socket))
}

async fn peer_ops_ws(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return code.into_response();
    }
    let rt = state.mesh.runtime().clone();
    let has_token = state.mesh.cluster_token().is_some();
    ws.on_upgrade(move |socket| serve_peer_ops_exec_ws(rt, has_token, socket))
}

async fn peer_ops_events_ws(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return code.into_response();
    }
    let rt = state.mesh.runtime().clone();
    ws.on_upgrade(move |socket| serve_peer_ops_events_ws(rt, socket))
}

async fn peer_browser_rpc(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    Json(req): Json<PeerBrowserRpcRequest>,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return (code, Json(json!({ "error": "unauthorized peer" })));
    }
    let resp = state.mesh.runtime().browser().handle_local_rpc(req).await;
    (
        StatusCode::OK,
        Json(serde_json::to_value(resp).unwrap_or_else(|_| json!({}))),
    )
}

#[derive(Debug, Deserialize)]
struct TokenOnlyQuery {
    token: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RelayOAuthBody {
    callback_url: String,
}

#[derive(Debug, Deserialize)]
struct CompleteHandoffBody {
    #[serde(default)]
    note: Option<String>,
}

async fn call_browser_rpc_for_client(
    state: &Arc<HttpState>,
    remote: SocketAddr,
    headers: &HeaderMap,
    token: Option<&str>,
    request: ClientRequest,
) -> (StatusCode, Json<Value>) {
    let auth = match authorize_client(state, remote, headers, token) {
        Ok(lvl) => lvl,
        Err(code) => return (code, Json(json!({ "error": "unauthorized" }))),
    };
    let trusted_local = auth == ClientAuthLevel::Admin;
    let frame = ClientRequestFrame {
        request_id: format!("http-brw-{}", uuid::Uuid::new_v4().simple()),
        idempotency_key: None,
        request,
    };
    match state
        .mesh
        .execute_or_forward(frame, trusted_local)
        .await
    {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(payload),
            ..
        } => (
            StatusCode::OK,
            Json(serde_json::to_value(payload).unwrap_or_else(|_| json!({}))),
        ),
        DaemonWireFrame::Response {
            ok: false,
            error: Some(err),
            ..
        } => {
            let status = match err.code {
                WireErrorCode::NotFound => StatusCode::NOT_FOUND,
                WireErrorCode::InvalidRequest => StatusCode::BAD_REQUEST,
                WireErrorCode::Unauthorized => StatusCode::UNAUTHORIZED,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            };
            (status, Json(json!({ "error": err.message })))
        }
        other => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("unexpected response: {other:?}") })),
        ),
    }
}

async fn list_browser_handoffs(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<TokenOnlyQuery>,
) -> impl IntoResponse {
    call_browser_rpc_for_client(
        &state,
        remote,
        &headers,
        q.token.as_deref(),
        ClientRequest::ListBrowserHandoffs,
    )
    .await
}

async fn browser_handoff_frame(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<TokenOnlyQuery>,
) -> impl IntoResponse {
    call_browser_rpc_for_client(
        &state,
        remote,
        &headers,
        q.token.as_deref(),
        ClientRequest::CaptureBrowserHandoffFrame { session_id: id },
    )
    .await
}

async fn browser_handoff_input(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<TokenOnlyQuery>,
    Json(input): Json<BrowserHandoffInput>,
) -> impl IntoResponse {
    call_browser_rpc_for_client(
        &state,
        remote,
        &headers,
        q.token.as_deref(),
        ClientRequest::DispatchBrowserHandoffInput {
            session_id: id,
            input,
        },
    )
    .await
}

async fn browser_handoff_relay_oauth(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<TokenOnlyQuery>,
    Json(body): Json<RelayOAuthBody>,
) -> impl IntoResponse {
    call_browser_rpc_for_client(
        &state,
        remote,
        &headers,
        q.token.as_deref(),
        ClientRequest::RelayBrowserOAuthCallback {
            session_id: id,
            callback_url: body.callback_url,
        },
    )
    .await
}

async fn browser_handoff_complete(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<TokenOnlyQuery>,
    body: Option<Json<CompleteHandoffBody>>,
) -> impl IntoResponse {
    call_browser_rpc_for_client(
        &state,
        remote,
        &headers,
        q.token.as_deref(),
        ClientRequest::CompleteBrowserHandoff {
            session_id: id,
            note: body.and_then(|Json(b)| b.note),
        },
    )
    .await
}

async fn browser_handoff_close(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<TokenOnlyQuery>,
) -> impl IntoResponse {
    call_browser_rpc_for_client(
        &state,
        remote,
        &headers,
        q.token.as_deref(),
        ClientRequest::CloseBrowserHandoff { session_id: id },
    )
    .await
}

fn resolve_peer_repo_path(
    state: &HttpState,
    project_id: &str,
    requested: Option<&str>,
) -> String {
    let pid = anvil_projects::ProjectId::new(project_id);
    if let Some(raw) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(slug) = raw.strip_prefix(anvil_workers::REMOTE_SCRATCH_PREFIX) {
            return state
                .mesh
                .runtime()
                .workers()
                .scratch_workspace_path(&anvil_projects::ProjectId::new(slug.trim()));
        }
        return raw.to_string();
    }
    state.mesh.runtime().workers().scratch_workspace_path(&pid)
}

async fn peer_repo_state(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    Json(req): Json<PeerRepoStateRequest>,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return (code, Json(json!({ "error": "unauthorized peer" })));
    }
    let resolved = resolve_peer_repo_path(&state, &req.project_id, req.path.as_deref());
    match anvil_workers::inspect_local_repo_state(&resolved).await {
        Ok(st) => {
            let body = PeerRepoStateResponse {
                resolved_path: st.resolved_path,
                exists: st.exists,
                is_git_repo: st.is_git_repo,
                branch: st.branch,
                head_commit: st.head_commit,
                sync_commit: st.sync_commit,
                is_dirty: st.is_dirty,
                changed_files_count: st.changed_files_count,
                known_oids: st.known_oids,
            };
            (
                StatusCode::OK,
                Json(serde_json::to_value(body).unwrap_or_else(|_| json!({}))),
            )
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        ),
    }
}

async fn peer_repo_export(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    Json(req): Json<PeerRepoBundleExportRequest>,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return (code, Json(json!({ "error": "unauthorized peer" })));
    }
    let resolved = resolve_peer_repo_path(&state, &req.project_id, req.path.as_deref());
    let src_node = if req.source_node_id.trim().is_empty() {
        state.mesh.runtime().identity().node_id.to_string()
    } else {
        req.source_node_id.clone()
    };
    match anvil_workers::export_local_repo_bundle(
        &resolved,
        &src_node,
        &req.exclude_oids,
        req.include_dirty,
    )
    .await
    {
        Ok(exp) => {
            let bundle_base64 = exp.bundle_base64();
            let bundle_bytes_len = exp.bundle_bytes.len();
            let body = PeerRepoBundleExportResponse {
                ok: true,
                resolved_path: exp.resolved_path,
                branch: exp.branch,
                head_commit: exp.head_commit,
                sync_ref: exp.sync_ref,
                sync_commit: exp.sync_commit,
                has_dirty_snapshot: exp.has_dirty_snapshot,
                empty_repo: exp.empty_repo,
                incremental: exp.incremental,
                skipped_up_to_date: exp.skipped_up_to_date,
                bundle_bytes_len,
                bundle_base64,
                changed_files: exp.changed_files,
                error: None,
            };
            (
                StatusCode::OK,
                Json(serde_json::to_value(body).unwrap_or_else(|_| json!({}))),
            )
        }
        Err(err) => {
            let body = PeerRepoBundleExportResponse {
                ok: false,
                resolved_path: resolved,
                branch: None,
                head_commit: None,
                sync_ref: None,
                sync_commit: None,
                has_dirty_snapshot: false,
                empty_repo: false,
                incremental: false,
                skipped_up_to_date: false,
                bundle_bytes_len: 0,
                bundle_base64: String::new(),
                changed_files: Vec::new(),
                error: Some(err.to_string()),
            };
            (
                StatusCode::OK,
                Json(serde_json::to_value(body).unwrap_or_else(|_| json!({}))),
            )
        }
    }
}

async fn peer_repo_apply(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    Json(req): Json<PeerRepoBundleApplyRequest>,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return (code, Json(json!({ "error": "unauthorized peer" })));
    }
    let resolved = resolve_peer_repo_path(&state, &req.project_id, req.target_path.as_deref());
    let bundle_bytes = match anvil_workers::decode_bundle_base64(&req.bundle_base64) {
        Ok(b) => b,
        Err(err) => {
            let body = PeerRepoBundleApplyResponse {
                ok: false,
                resolved_path: resolved,
                branch: None,
                head_commit: None,
                sync_commit: None,
                dirty_restored: false,
                restored_files_count: 0,
                error: Some(err.to_string()),
            };
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::to_value(body).unwrap_or_else(|_| json!({}))),
            );
        }
    };

    match anvil_workers::apply_local_repo_bundle(
        &resolved,
        req.branch.as_deref(),
        req.head_commit.as_deref(),
        req.sync_ref.as_deref(),
        req.sync_commit.as_deref(),
        req.has_dirty_snapshot,
        req.empty_repo,
        &bundle_bytes,
    )
    .await
    {
        Ok(applied) => {
            let body = PeerRepoBundleApplyResponse {
                ok: true,
                resolved_path: applied.resolved_path,
                branch: applied.branch,
                head_commit: applied.head_commit,
                sync_commit: applied.sync_commit,
                dirty_restored: applied.dirty_restored,
                restored_files_count: applied.restored_files_count,
                error: None,
            };
            (
                StatusCode::OK,
                Json(serde_json::to_value(body).unwrap_or_else(|_| json!({}))),
            )
        }
        Err(err) => {
            let body = PeerRepoBundleApplyResponse {
                ok: false,
                resolved_path: resolved,
                branch: None,
                head_commit: None,
                sync_commit: None,
                dirty_restored: false,
                restored_files_count: 0,
                error: Some(err.to_string()),
            };
            (
                StatusCode::OK,
                Json(serde_json::to_value(body).unwrap_or_else(|_| json!({}))),
            )
        }
    }
}

async fn peer_fs_export(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    Json(req): Json<PeerFsExportRequest>,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return (code, Json(json!({ "error": "unauthorized peer" })));
    }
    match anvil_workers::export_local_path_archive(
        &req.path,
        req.exclude_build_artifacts,
        anvil_workers::DEFAULT_MAX_PATH_ARCHIVE_BYTES,
    )
    .await
    {
        Ok(exp) => {
            let archive_base64 = exp.archive_base64();
            let archive_bytes_len = exp.archive_bytes.len();
            let body = PeerFsExportResponse {
                ok: true,
                resolved_path: exp.resolved_path,
                entry_kind: exp.entry_kind,
                files_count: exp.files_count,
                uncompressed_bytes: exp.uncompressed_bytes,
                archive_bytes_len,
                archive_base64,
                error: None,
            };
            (
                StatusCode::OK,
                Json(serde_json::to_value(body).unwrap_or_else(|_| json!({}))),
            )
        }
        Err(err) => {
            let body = PeerFsExportResponse {
                ok: false,
                resolved_path: req.path,
                entry_kind: "unknown".to_string(),
                files_count: 0,
                uncompressed_bytes: 0,
                archive_bytes_len: 0,
                archive_base64: String::new(),
                error: Some(err.to_string()),
            };
            (
                StatusCode::OK,
                Json(serde_json::to_value(body).unwrap_or_else(|_| json!({}))),
            )
        }
    }
}

async fn peer_fs_apply(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    Json(req): Json<PeerFsApplyRequest>,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return (code, Json(json!({ "error": "unauthorized peer" })));
    }
    let archive_bytes = match anvil_workers::decode_bundle_base64(&req.archive_base64) {
        Ok(b) => b,
        Err(err) => {
            let body = PeerFsApplyResponse {
                ok: false,
                resolved_path: req.target_path,
                entry_kind: req.entry_kind,
                files_extracted: 0,
                bytes_extracted: 0,
                error: Some(err.to_string()),
            };
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::to_value(body).unwrap_or_else(|_| json!({}))),
            );
        }
    };
    match anvil_workers::apply_local_path_archive(&req.target_path, &req.entry_kind, &archive_bytes)
        .await
    {
        Ok(applied) => {
            let body = PeerFsApplyResponse {
                ok: true,
                resolved_path: applied.resolved_path,
                entry_kind: applied.entry_kind,
                files_extracted: applied.files_extracted,
                bytes_extracted: applied.bytes_extracted,
                error: None,
            };
            (
                StatusCode::OK,
                Json(serde_json::to_value(body).unwrap_or_else(|_| json!({}))),
            )
        }
        Err(err) => {
            let body = PeerFsApplyResponse {
                ok: false,
                resolved_path: req.target_path,
                entry_kind: req.entry_kind,
                files_extracted: 0,
                bytes_extracted: 0,
                error: Some(err.to_string()),
            };
            (
                StatusCode::OK,
                Json(serde_json::to_value(body).unwrap_or_else(|_| json!({}))),
            )
        }
    }
}

async fn peer_fs_tree(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    Json(req): Json<PeerFsTreeRequest>,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return (code, Json(json!({ "error": "unauthorized peer" })));
    }
    let body = match tokio::task::spawn_blocking(move || anvil_workers::inspect_local_fs_tree(&req)).await {
        Ok(resp) => resp,
        Err(err) => PeerFsTreeResponse {
            ok: false,
            resolved_path: String::new(),
            active_workspace_path: String::new(),
            entries: Vec::new(),
            worktrees: Vec::new(),
            fingerprint: std::collections::BTreeMap::new(),
            error: Some(format!("fs tree inspection panicked: {err}")),
        },
    };
    (
        StatusCode::OK,
        Json(serde_json::to_value(body).unwrap_or_else(|_| json!({}))),
    )
}

async fn peer_fs_diff(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    Json(req): Json<PeerFsDiffRequest>,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return (code, Json(json!({ "error": "unauthorized peer" })));
    }
    let body = match tokio::task::spawn_blocking(move || anvil_workers::inspect_local_fs_diff(&req)).await {
        Ok(resp) => resp,
        Err(err) => PeerFsDiffResponse {
            ok: false,
            diff: None,
            error: Some(format!("fs diff inspection panicked: {err}")),
        },
    };
    (
        StatusCode::OK,
        Json(serde_json::to_value(body).unwrap_or_else(|_| json!({}))),
    )
}

async fn get_cluster_doctor(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<TokenOnlyQuery>,
) -> Result<Json<anvil_protocol::ClusterDoctorReport>, (StatusCode, Json<serde_json::Value>)> {
    let auth = authorize_client(&state, remote, &headers, q.token.as_deref())
        .map_err(|code| (code, Json(json!({ "error": "unauthorized" }))))?;
    let frame = ClientRequestFrame {
        request_id: "http-cluster-doctor".to_string(),
        idempotency_key: None,
        request: ClientRequest::GetClusterDoctor,
    };
    match state
        .mesh
        .execute_or_forward(frame, auth == ClientAuthLevel::Admin)
        .await
    {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::ClusterDoctor(report)),
            ..
        } => Ok(Json(report)),
        DaemonWireFrame::Response { error: Some(err), .. } => {
            let status = if err.code == WireErrorCode::NotLeader {
                StatusCode::SERVICE_UNAVAILABLE
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            Err((status, Json(json!({ "error": err.message }))))
        }
        _ => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "unexpected cluster doctor response" })),
        )),
    }
}

#[derive(Debug, Deserialize, Default)]
struct QuotasQuery {
    #[serde(default)]
    refresh: bool,
    #[serde(default)]
    token: Option<String>,
}

async fn inspect_quotas(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<QuotasQuery>,
) -> impl IntoResponse {
    if let Err(code) = authorize_client(&state, remote, &headers, q.token.as_deref()) {
        return (code, Json(json!({ "error": "unauthorized" })));
    }
    let snap = state
        .mesh
        .runtime()
        .inspect_subscription_quotas(q.refresh)
        .await;
    (
        StatusCode::OK,
        Json(serde_json::to_value(snap).unwrap_or_else(|_| json!({}))),
    )
}

#[derive(Debug, Deserialize, Default)]
struct ResourcesQuery {
    #[serde(default)]
    node: Option<String>,
    #[serde(default)]
    token: Option<String>,
}

async fn inspect_resources(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<ResourcesQuery>,
) -> impl IntoResponse {
    if let Err(code) = authorize_client(&state, remote, &headers, q.token.as_deref()) {
        return (code, Json(json!({ "error": "unauthorized" })));
    }
    let snap = state
        .mesh
        .runtime()
        .inspect_node_resources(q.node.as_deref())
        .await;
    (
        StatusCode::OK,
        Json(serde_json::to_value(snap).unwrap_or_else(|_| json!({}))),
    )
}

async fn peer_telemetry(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    Json(req): Json<PeerTelemetryRequest>,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return (code, Json(json!({ "error": "unauthorized peer" })));
    }
    let body = state.mesh.runtime().handle_peer_telemetry(req).await;
    (
        StatusCode::OK,
        Json(serde_json::to_value(body).unwrap_or_else(|_| json!({}))),
    )
}

#[derive(Debug, Deserialize, Default)]
struct DaysQuery {
    #[serde(default)]
    days: Option<u32>,
    #[serde(default)]
    token: Option<String>,
}

async fn get_goals_overview(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<DaysQuery>,
) -> impl IntoResponse {
    let auth = match authorize_client(&state, remote, &headers, q.token.as_deref()) {
        Ok(level) => level,
        Err(code) => return (code, Json(json!({ "error": "unauthorized" }))),
    };
    let frame = ClientRequestFrame {
        request_id: "http-goals-overview".to_string(),
        idempotency_key: None,
        request: ClientRequest::GetGoalDirectorOverview {
            days: q.days.unwrap_or(7),
        },
    };
    match state
        .mesh
        .execute_or_forward(frame, auth == ClientAuthLevel::Admin)
        .await
    {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::GoalDirectorOverview(ov)),
            ..
        } => (
            StatusCode::OK,
            Json(serde_json::to_value(ov).unwrap_or_else(|_| json!({}))),
        ),
        DaemonWireFrame::Response {
            error: Some(err), ..
        } => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.message })),
        ),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "unexpected goals overview response" })),
        ),
    }
}

async fn upsert_goal_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<DaysQuery>,
    Json(goal): Json<anvil_protocol::GlobalGoalDto>,
) -> impl IntoResponse {
    let auth = match authorize_client(&state, remote, &headers, q.token.as_deref()) {
        Ok(level) => level,
        Err(code) => return (code, Json(json!({ "error": "unauthorized" }))),
    };
    let frame = ClientRequestFrame {
        request_id: "http-upsert-goal".to_string(),
        idempotency_key: None,
        request: ClientRequest::UpsertGlobalGoal { goal },
    };
    match state
        .mesh
        .execute_or_forward(frame, auth == ClientAuthLevel::Admin)
        .await
    {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::GlobalGoal { goal }),
            ..
        } => (
            StatusCode::OK,
            Json(serde_json::to_value(goal).unwrap_or_else(|_| json!({}))),
        ),
        DaemonWireFrame::Response {
            error: Some(err), ..
        } => (StatusCode::BAD_REQUEST, Json(json!({ "error": err.message }))),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "unexpected upsert_goal response" })),
        ),
    }
}

async fn update_goal_config_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<DaysQuery>,
    Json(cfg): Json<anvil_protocol::GoalDirectorConfigDto>,
) -> impl IntoResponse {
    let auth = match authorize_client(&state, remote, &headers, q.token.as_deref()) {
        Ok(level) => level,
        Err(code) => return (code, Json(json!({ "error": "unauthorized" }))),
    };
    let frame = ClientRequestFrame {
        request_id: "http-update-goal-config".to_string(),
        idempotency_key: None,
        request: ClientRequest::UpdateGoalDirectorConfig { config: cfg },
    };
    match state
        .mesh
        .execute_or_forward(frame, auth == ClientAuthLevel::Admin)
        .await
    {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::GoalDirectorConfig(saved)),
            ..
        } => (
            StatusCode::OK,
            Json(serde_json::to_value(saved).unwrap_or_else(|_| json!({}))),
        ),
        DaemonWireFrame::Response {
            error: Some(err), ..
        } => (StatusCode::BAD_REQUEST, Json(json!({ "error": err.message }))),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "unexpected goal config response" })),
        ),
    }
}

#[derive(Debug, Deserialize, Default)]
struct SweepBody {
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    force: bool,
}

async fn trigger_goal_sweep_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<DaysQuery>,
    Json(body): Json<SweepBody>,
) -> impl IntoResponse {
    let auth = match authorize_client(&state, remote, &headers, q.token.as_deref()) {
        Ok(level) => level,
        Err(code) => return (code, Json(json!({ "error": "unauthorized" }))),
    };
    let frame = ClientRequestFrame {
        request_id: "http-goal-sweep".to_string(),
        idempotency_key: None,
        request: ClientRequest::TriggerGoalDirectorSweep {
            reason: body.reason,
            force: body.force,
        },
    };
    match state
        .mesh
        .execute_or_forward(frame, auth == ClientAuthLevel::Admin)
        .await
    {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::Json(v)),
            ..
        } => (StatusCode::OK, Json(v)),
        DaemonWireFrame::Response {
            error: Some(err), ..
        } => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.message })),
        ),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "unexpected goal sweep response" })),
        ),
    }
}

#[derive(Debug, Deserialize, Default)]
struct VetoBody {
    #[serde(default)]
    reason: Option<String>,
}

async fn veto_goal_dispatch_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<DaysQuery>,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(body): Json<VetoBody>,
) -> impl IntoResponse {
    let auth = match authorize_client(&state, remote, &headers, q.token.as_deref()) {
        Ok(level) => level,
        Err(code) => return (code, Json(json!({ "error": "unauthorized" }))),
    };
    let frame = ClientRequestFrame {
        request_id: "http-veto-goal-dispatch".to_string(),
        idempotency_key: None,
        request: ClientRequest::VetoGoalDispatch {
            dispatch_id: id,
            reason: body.reason,
        },
    };
    match state
        .mesh
        .execute_or_forward(frame, auth == ClientAuthLevel::Admin)
        .await
    {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::GoalDispatch(d)),
            ..
        } => (
            StatusCode::OK,
            Json(serde_json::to_value(d).unwrap_or_else(|_| json!({}))),
        ),
        DaemonWireFrame::Response {
            error: Some(err), ..
        } => (StatusCode::BAD_REQUEST, Json(json!({ "error": err.message }))),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "unexpected veto response" })),
        ),
    }
}

async fn execute_goal_dispatch_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<DaysQuery>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> impl IntoResponse {
    let auth = match authorize_client(&state, remote, &headers, q.token.as_deref()) {
        Ok(level) => level,
        Err(code) => return (code, Json(json!({ "error": "unauthorized" }))),
    };
    let frame = ClientRequestFrame {
        request_id: "http-run-goal-dispatch".to_string(),
        idempotency_key: None,
        request: ClientRequest::ExecuteGoalDispatchNow { dispatch_id: id },
    };
    match state
        .mesh
        .execute_or_forward(frame, auth == ClientAuthLevel::Admin)
        .await
    {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::GoalDispatch(d)),
            ..
        } => (
            StatusCode::OK,
            Json(serde_json::to_value(d).unwrap_or_else(|_| json!({}))),
        ),
        DaemonWireFrame::Response {
            error: Some(err), ..
        } => (StatusCode::BAD_REQUEST, Json(json!({ "error": err.message }))),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "unexpected run-now response" })),
        ),
    }
}

async fn get_daily_usage_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<DaysQuery>,
) -> impl IntoResponse {
    if let Err(code) = authorize_client(&state, remote, &headers, q.token.as_deref()) {
        return (code, Json(json!({ "error": "unauthorized" })));
    }
    let analytics = state
        .mesh
        .runtime()
        .daily_usage_analytics(q.days.unwrap_or(7), None)
        .await;
    (
        StatusCode::OK,
        Json(serde_json::to_value(analytics).unwrap_or_else(|_| json!({}))),
    )
}
