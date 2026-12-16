//! Authenticated HTTP + WebSocket transport for mobile apps (chat slice), remote TUIs,
//! desktop apps, Iso Studio, and peer-to-peer daemon replication & election RPCs.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anvil_protocol::{
    ActiveSessionDto, AuthScope, BrowserHandoffInput, ClientRequest, ClientRequestFrame,
    ClientResponsePayload, ClientSurface, ClusterUpdatePolicyPatch, ClusterUpdateRollbackRequest,
    ClusterUpdateRolloutRequest, DaemonWireFrame, PeerAnnounceRequest,
    PeerBrowserRpcRequest, PeerEventsResponse, PeerForwardRequest, PeerForwardResponse,
    PeerFsApplyRequest, PeerFsApplyResponse, PeerFsDiffRequest, PeerFsDiffResponse,
    PeerFsExportRequest, PeerFsExportResponse, PeerFsTreeRequest, PeerFsTreeResponse,
    PeerHeartbeatRequest, PeerRepoBundleApplyRequest, PeerRepoBundleApplyResponse,
    PeerRepoBundleExportRequest, PeerRepoBundleExportResponse, PeerRepoStateRequest,
    PeerRepoStateResponse, PeerTelemetryRequest, PeerUpdateApplyRequest, PeerUpdateRollbackRequest,
    PeerVoteRequest, QuestionAnswerDto, SubscriptionTopic, WireError, WireErrorCode,
};
use axum::body::Body;
use axum::extract::DefaultBodyLimit;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc};
use tower_http::cors::{AllowOrigin, Any, CorsLayer};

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
    pub pair_failures: Arc<Mutex<HashMap<IpAddr, (u32, Instant)>>>,
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let len_diff = ab.len() ^ bb.len();
    let max_len = ab.len().max(bb.len());
    let mut diff = len_diff;
    for i in 0..max_len {
        let x = ab.get(i).copied().unwrap_or(0);
        let y = bb.get(i).copied().unwrap_or(0);
        diff |= (x ^ y) as usize;
    }
    diff == 0
}

fn is_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

/// ANV-04: Never grant unauthenticated access to non-loopback / LAN / private-network clients.
/// Only loopback (`127.0.0.1` / `::1`) is eligible for unauthenticated local access when not in `Strict` mode.
fn allows_unauthenticated_client(state: &HttpState, remote: SocketAddr) -> bool {
    if !is_loopback_ip(remote.ip()) {
        return false;
    }
    match state.auth_mode {
        DaemonAuthMode::Local => true,
        DaemonAuthMode::Paired => state.allow_unauthenticated_loopback,
        DaemonAuthMode::Strict => false,
    }
}

#[derive(Debug, Clone)]
struct AuthenticatedCaller {
    scopes: Vec<AuthScope>,
    device_id: Option<String>,
    device_label: String,
    surface: ClientSurface,
    auth_kind: &'static str,
}

fn is_allowed_cors_origin(origin: &HeaderValue, advertise_origin: Option<&str>) -> bool {
    let Ok(raw) = origin.to_str() else {
        return false;
    };
    let lower = raw.trim().to_ascii_lowercase();
    if lower.starts_with("http://localhost:")
        || lower == "http://localhost"
        || lower.starts_with("http://127.0.0.1:")
        || lower == "http://127.0.0.1"
        || lower.starts_with("http://[::1]:")
        || lower == "http://[::1]"
        || lower.starts_with("https://localhost:")
        || lower == "https://localhost"
        || lower == "tauri://localhost"
        || lower == "https://tauri.localhost"
    {
        return true;
    }
    if let Some(adv) = advertise_origin
        && lower == adv.to_ascii_lowercase()
    {
        return true;
    }
    false
}

pub fn build_http_router(state: HttpState) -> Router {
    let adv_origin = state
        .mesh
        .runtime()
        .leadership()
        .self_advertise_addr()
        .map(|s| s.trim_end_matches('/').to_string());
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(move |origin: &HeaderValue, _| {
            is_allowed_cors_origin(origin, adv_origin.as_deref())
        }))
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
        // Public health & rate-limited one-time pairing claim
        .route("/v1/health", get(health))
        .route("/v1/pair/claim", post(claim_pairing_code))
        // Admin connected-device & active remote session management (ANV-04)
        .route("/v1/devices", get(list_devices_http))
        .route("/v1/pair/code", post(create_pairing_code_http))
        .route("/v1/devices/{id}/scopes", post(update_device_scopes_http))
        .route("/v1/devices/{id}/revoke", post(revoke_device_http))
        .route("/v1/sessions", get(list_active_sessions_http))
        .route(
            "/v1/sessions/{id}/disconnect",
            post(disconnect_session_http),
        )
        // Authenticated client endpoints (Mobile, TUI, Desktop, Studio)
        .route("/v1/cluster", get(cluster_status))
        .route("/v1/cluster/update/status", get(get_cluster_update_status_http))
        .route("/v1/cluster/update/policy", post(update_cluster_update_policy_http))
        .route("/v1/cluster/update/rollout", post(trigger_cluster_update_rollout_http))
        .route("/v1/cluster/update/rollback", post(rollback_peer_update_http))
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
        .route(
            "/v1/goals/model-kb",
            get(get_model_expertise_kb_http).post(update_model_expertise_kb_http),
        )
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
        .route("/v1/peer/announce", post(peer_announce))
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
        // Peer-to-peer execution checkpoint capture & recovery fingerprint on workspace owner (Cross-Node #1)
        .route("/v1/peer/workspace/checkpoint", post(peer_workspace_checkpoint))
        .route("/v1/peer/workspace/fingerprint", post(peer_workspace_fingerprint))
        // Peer-to-peer read-only node resources & subscription quota telemetry
        .route("/v1/peer/telemetry", post(peer_telemetry))
        // Peer-to-peer authenticated cluster self-update artifact distribution & control
        .route("/v1/peer/update/manifest", get(peer_update_manifest))
        .route("/v1/peer/update/artifact/{target}", get(peer_update_artifact))
        .route("/v1/peer/update/status", get(peer_update_status))
        .route("/v1/peer/update/apply", post(peer_update_apply))
        .route("/v1/peer/update/rollback", post(peer_update_rollback))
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
) -> Result<AuthenticatedCaller, StatusCode> {
    if let Some(tok) = extract_bearer(headers, query_token) {
        if state
            .admin_token
            .as_deref()
            .is_some_and(|expected| constant_time_eq(expected, &tok))
        {
            return Ok(AuthenticatedCaller {
                scopes: AuthScope::full_admin(),
                device_id: None,
                device_label: "Admin Token".to_string(),
                surface: ClientSurface::Cli,
                auth_kind: "admin",
            });
        }
        if let Some(device) = state
            .mesh
            .runtime()
            .store()
            .verify_device_token(&tok)
            .ok()
            .flatten()
        {
            return Ok(AuthenticatedCaller {
                scopes: device.scopes,
                device_id: Some(device.device_id),
                device_label: device.label,
                surface: device.surface,
                auth_kind: "paired_device",
            });
        }
        return Err(StatusCode::UNAUTHORIZED);
    }

    if allows_unauthenticated_client(state, remote) {
        return Ok(AuthenticatedCaller {
            scopes: AuthScope::full_admin(),
            device_id: None,
            device_label: "Loopback Local".to_string(),
            surface: ClientSurface::Studio,
            auth_kind: "loopback",
        });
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
    if supplied.is_some_and(|s| constant_time_eq(s, expected)) {
        Ok(())
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

async fn health(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Json<Value> {
    let mut h = state.mesh.runtime().health().await;
    if let Ok(caller) = authorize_client(&state, remote, &headers, None) {
        h.auth_scopes = caller.scopes;
    }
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
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    Json(body): Json<ClaimPairingReq>,
) -> impl IntoResponse {
    // ANV-04: Brute-force rate limiting on pairing code redemption (max 10 failures / 5 min per IP).
    {
        let mut guard = state.pair_failures.lock().expect("pair_failures lock");
        if let Some((fails, since)) = guard.get(&remote.ip()).copied() {
            if since.elapsed() < Duration::from_secs(300) && fails >= 10 {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(json!({ "error": "too many failed pairing attempts; try again later" })),
                );
            }
            if since.elapsed() >= Duration::from_secs(300) {
                guard.remove(&remote.ip());
            }
        }
    }

    match state
        .mesh
        .runtime()
        .store()
        .claim_pairing_code(&body.code, body.label, body.surface)
    {
        Ok(claimed) => {
            if let Ok(mut guard) = state.pair_failures.lock() {
                guard.remove(&remote.ip());
            }
            (
                StatusCode::OK,
                Json(serde_json::to_value(claimed).unwrap_or_else(|_| json!({}))),
            )
        }
        Err(err) => {
            if let Ok(mut guard) = state.pair_failures.lock() {
                let entry = guard
                    .entry(remote.ip())
                    .or_insert_with(|| (0, Instant::now()));
                if entry.1.elapsed() >= Duration::from_secs(300) {
                    *entry = (1, Instant::now());
                } else {
                    entry.0 = entry.0.saturating_add(1);
                }
            }
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": err.to_string() })),
            )
        }
    }
}

#[derive(Deserialize)]
struct CreatePairingCodeHttpBody {
    label: String,
    #[serde(default)]
    surface: ClientSurface,
    #[serde(default = "default_pair_ttl")]
    ttl_secs: u64,
    #[serde(default)]
    scopes: Vec<AuthScope>,
}

fn default_pair_ttl() -> u64 {
    300
}

#[derive(Deserialize)]
struct UpdateScopesHttpBody {
    scopes: Vec<AuthScope>,
}

async fn list_devices_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let auth = match authorize_client(&state, remote, &headers, None) {
        Ok(c) => c,
        Err(code) => return (code, Json(json!({ "error": "unauthorized" }))),
    };
    let frame = ClientRequestFrame {
        request_id: "http-list-devices".to_string(),
        idempotency_key: None,
        request: ClientRequest::ListDevices,
    };
    let resp = state
        .mesh
        .execute_or_forward_with_scopes(frame, &auth.scopes, auth.device_id.as_deref())
        .await;
    match resp {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::Devices { devices }),
            ..
        } => (StatusCode::OK, Json(json!({ "devices": devices }))),
        DaemonWireFrame::Response {
            error: Some(err), ..
        } => (
            if err.code == WireErrorCode::Unauthorized {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            },
            Json(json!({ "error": err.message })),
        ),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "unexpected list_devices response" })),
        ),
    }
}

async fn create_pairing_code_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<CreatePairingCodeHttpBody>,
) -> impl IntoResponse {
    let auth = match authorize_client(&state, remote, &headers, None) {
        Ok(c) => c,
        Err(code) => return (code, Json(json!({ "error": "unauthorized" }))),
    };
    let frame = ClientRequestFrame {
        request_id: "http-create-pair-code".to_string(),
        idempotency_key: None,
        request: ClientRequest::CreatePairingCode {
            label: body.label,
            surface: body.surface,
            ttl_secs: body.ttl_secs,
            scopes: body.scopes,
        },
    };
    let resp = state
        .mesh
        .execute_or_forward_with_scopes(frame, &auth.scopes, auth.device_id.as_deref())
        .await;
    match resp {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::PairingCode(code)),
            ..
        } => (
            StatusCode::OK,
            Json(serde_json::to_value(code).unwrap_or_else(|_| json!({}))),
        ),
        DaemonWireFrame::Response {
            error: Some(err), ..
        } => (
            if err.code == WireErrorCode::Unauthorized {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::BAD_REQUEST
            },
            Json(json!({ "error": err.message })),
        ),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "unexpected create_pairing_code response" })),
        ),
    }
}

async fn update_device_scopes_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(device_id): Path<String>,
    Json(body): Json<UpdateScopesHttpBody>,
) -> impl IntoResponse {
    let auth = match authorize_client(&state, remote, &headers, None) {
        Ok(c) => c,
        Err(code) => return (code, Json(json!({ "error": "unauthorized" }))),
    };
    let frame = ClientRequestFrame {
        request_id: "http-update-device-scopes".to_string(),
        idempotency_key: None,
        request: ClientRequest::UpdateDeviceScopes {
            device_id,
            scopes: body.scopes,
        },
    };
    let resp = state
        .mesh
        .execute_or_forward_with_scopes(frame, &auth.scopes, auth.device_id.as_deref())
        .await;
    match resp {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::Device(device)),
            ..
        } => (StatusCode::OK, Json(json!({ "device": device }))),
        DaemonWireFrame::Response {
            error: Some(err), ..
        } => (
            match err.code {
                WireErrorCode::Unauthorized => StatusCode::FORBIDDEN,
                WireErrorCode::NotFound => StatusCode::NOT_FOUND,
                _ => StatusCode::BAD_REQUEST,
            },
            Json(json!({ "error": err.message })),
        ),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "unexpected update_device_scopes response" })),
        ),
    }
}

async fn revoke_device_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(device_id): Path<String>,
) -> impl IntoResponse {
    let auth = match authorize_client(&state, remote, &headers, None) {
        Ok(c) => c,
        Err(code) => return (code, Json(json!({ "error": "unauthorized" }))),
    };
    let frame = ClientRequestFrame {
        request_id: "http-revoke-device".to_string(),
        idempotency_key: None,
        request: ClientRequest::RevokeDevice { device_id },
    };
    let resp = state
        .mesh
        .execute_or_forward_with_scopes(frame, &auth.scopes, auth.device_id.as_deref())
        .await;
    match resp {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::Ack { message }),
            ..
        } => (StatusCode::OK, Json(json!({ "ok": true, "message": message }))),
        DaemonWireFrame::Response {
            error: Some(err), ..
        } => (
            match err.code {
                WireErrorCode::Unauthorized => StatusCode::FORBIDDEN,
                WireErrorCode::NotFound => StatusCode::NOT_FOUND,
                _ => StatusCode::BAD_REQUEST,
            },
            Json(json!({ "error": err.message })),
        ),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "unexpected revoke_device response" })),
        ),
    }
}

async fn list_active_sessions_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let auth = match authorize_client(&state, remote, &headers, None) {
        Ok(c) => c,
        Err(code) => return (code, Json(json!({ "error": "unauthorized" }))),
    };
    let frame = ClientRequestFrame {
        request_id: "http-list-sessions".to_string(),
        idempotency_key: None,
        request: ClientRequest::ListActiveSessions,
    };
    let resp = state
        .mesh
        .execute_or_forward_with_scopes(frame, &auth.scopes, auth.device_id.as_deref())
        .await;
    match resp {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::ActiveSessions { sessions }),
            ..
        } => (StatusCode::OK, Json(json!({ "sessions": sessions }))),
        DaemonWireFrame::Response {
            error: Some(err), ..
        } => (
            if err.code == WireErrorCode::Unauthorized {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            },
            Json(json!({ "error": err.message })),
        ),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "unexpected list_sessions response" })),
        ),
    }
}

async fn disconnect_session_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
) -> impl IntoResponse {
    let auth = match authorize_client(&state, remote, &headers, None) {
        Ok(c) => c,
        Err(code) => return (code, Json(json!({ "error": "unauthorized" }))),
    };
    let frame = ClientRequestFrame {
        request_id: "http-disconnect-session".to_string(),
        idempotency_key: None,
        request: ClientRequest::DisconnectSession { session_id },
    };
    let resp = state
        .mesh
        .execute_or_forward_with_scopes(frame, &auth.scopes, auth.device_id.as_deref())
        .await;
    match resp {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::Ack { message }),
            ..
        } => (StatusCode::OK, Json(json!({ "ok": true, "message": message }))),
        DaemonWireFrame::Response {
            error: Some(err), ..
        } => (
            match err.code {
                WireErrorCode::Unauthorized => StatusCode::FORBIDDEN,
                WireErrorCode::NotFound => StatusCode::NOT_FOUND,
                _ => StatusCode::BAD_REQUEST,
            },
            Json(json!({ "error": err.message })),
        ),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "unexpected disconnect_session response" })),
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
        Ok(caller) => caller,
        Err(code) => return (code, Json(json!({ "error": "unauthorized" }))),
    };
    let resp = state
        .mesh
        .execute_or_forward_with_scopes(frame, &auth.scopes, auth.device_id.as_deref())
        .await;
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
        .execute_or_forward_with_scopes(frame, &auth.scopes, auth.device_id.as_deref())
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
        .execute_or_forward_with_scopes(frame, &auth.scopes, auth.device_id.as_deref())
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
        .execute_or_forward_with_scopes(frame, &auth.scopes, auth.device_id.as_deref())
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
        .execute_or_forward_with_scopes(frame, &auth.scopes, auth.device_id.as_deref())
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
        .execute_or_forward_with_scopes(frame, &auth.scopes, auth.device_id.as_deref())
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
        .execute_or_forward_with_scopes(frame, &auth.scopes, auth.device_id.as_deref())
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
    mut caller: Option<AuthenticatedCaller>,
) {
    let mut sub_rx = state.mesh.runtime().subscribe();
    let mut active_sub: Option<WsSubscription> = None;
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<DaemonWireFrame>();
    let session_id = format!("ws-{}", uuid::Uuid::new_v4().simple());
    let (disconnect_tx, mut disconnect_rx) = tokio::sync::oneshot::channel::<()>();
    let mut disconnect_tx_opt = Some(disconnect_tx);
    let mut session_registered = false;

    if let Some(ref c) = caller {
        let now = Utc::now();
        state.mesh.runtime().register_active_session(
            ActiveSessionDto {
                session_id: session_id.clone(),
                transport: "ws".to_string(),
                device_id: c.device_id.clone(),
                device_label: c.device_label.clone(),
                surface: c.surface.clone(),
                remote_addr: remote.to_string(),
                auth_kind: c.auth_kind.to_string(),
                scopes: c.scopes.clone(),
                connected_at: now,
                last_seen_at: now,
            },
            disconnect_tx_opt.take(),
        );
        session_registered = true;
    }

    loop {
        tokio::select! {
            _ = &mut disconnect_rx => {
                let _ = socket.send(Message::Close(None)).await;
                break;
            }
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
                            // ANV-09: Reset min_seq on BOTH RuntimeReset and RuntimeStateLoaded!
                            if matches!(
                                env.event,
                                anvil_protocol::DaemonEvent::RuntimeReset
                                    | anvil_protocol::DaemonEvent::RuntimeStateLoaded { .. }
                            ) {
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
                    // ANV-08: Automatically backfill lagged durable events from SQLite.
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        if let Some(sub) = &mut active_sub {
                            sub.min_seq = crate::uds::backfill_lagged_events(
                                state.mesh.runtime(),
                                &sub.topics,
                                sub.destination.as_deref(),
                                sub.min_seq,
                                &out_tx,
                            );
                        }
                    }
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
                        if let ClientRequest::Hello { ref token, ref client, .. } = frame.request {
                            if caller.is_none() {
                                if let Some(tok) = token.as_deref() {
                                    if state
                                        .admin_token
                                        .as_deref()
                                        .is_some_and(|expected| constant_time_eq(expected, tok))
                                    {
                                        caller = Some(AuthenticatedCaller {
                                            scopes: AuthScope::full_admin(),
                                            device_id: None,
                                            device_label: client.client_id.clone(),
                                            surface: client.surface.clone(),
                                            auth_kind: "admin",
                                        });
                                    } else if let Some(device) = state
                                        .mesh
                                        .runtime()
                                        .store()
                                        .verify_device_token(tok)
                                        .ok()
                                        .flatten()
                                    {
                                        caller = Some(AuthenticatedCaller {
                                            scopes: device.scopes,
                                            device_id: Some(device.device_id),
                                            device_label: device.label,
                                            surface: device.surface,
                                            auth_kind: "paired_device",
                                        });
                                    }
                                } else if allows_unauthenticated_client(&state, remote) {
                                    caller = Some(AuthenticatedCaller {
                                        scopes: AuthScope::full_admin(),
                                        device_id: None,
                                        device_label: client.client_id.clone(),
                                        surface: client.surface.clone(),
                                        auth_kind: "loopback",
                                    });
                                }
                            }
                            let Some(ref c) = caller else {
                                let _ = out_tx.send(DaemonWireFrame::err(
                                    frame.request_id,
                                    WireError::new(WireErrorCode::Unauthorized, "missing or invalid device bearer token"),
                                ));
                                continue;
                            };
                            if !session_registered {
                                let now = Utc::now();
                                state.mesh.runtime().register_active_session(
                                    ActiveSessionDto {
                                        session_id: session_id.clone(),
                                        transport: "ws".to_string(),
                                        device_id: c.device_id.clone(),
                                        device_label: c.device_label.clone(),
                                        surface: client.surface.clone(),
                                        remote_addr: remote.to_string(),
                                        auth_kind: c.auth_kind.to_string(),
                                        scopes: c.scopes.clone(),
                                        connected_at: now,
                                        last_seen_at: now,
                                    },
                                    disconnect_tx_opt.take(),
                                );
                                session_registered = true;
                            } else {
                                state.mesh.runtime().touch_active_session(&session_id);
                            }
                            let ack = state
                                .mesh
                                .runtime()
                                .execute_request_with_scopes(frame, &c.scopes, c.device_id.as_deref())
                                .await;
                            let _ = out_tx.send(ack);
                            continue;
                        }

                        let Some(ref c) = caller else {
                            let _ = out_tx.send(DaemonWireFrame::err(
                                frame.request_id,
                                WireError::new(WireErrorCode::Unauthorized, "unauthorized: send Hello with valid token or Authorization header"),
                            ));
                            continue;
                        };
                        if session_registered {
                            state.mesh.runtime().touch_active_session(&session_id);
                        }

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
                                let last_seq = crate::uds::stream_paginated_replay(
                                    state.mesh.runtime(),
                                    &resolved,
                                    destination.as_deref(),
                                    after_seq,
                                    &out_tx,
                                );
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
                                let live_scopes = if c.device_id.is_some() {
                                    state
                                        .mesh
                                        .runtime()
                                        .list_active_sessions()
                                        .into_iter()
                                        .find(|s| s.session_id == session_id)
                                        .map(|s| s.scopes)
                                        .unwrap_or_else(|| c.scopes.clone())
                                } else {
                                    c.scopes.clone()
                                };
                                let resp = state
                                    .mesh
                                    .execute_or_forward_with_scopes(
                                        frame,
                                        &live_scopes,
                                        c.device_id.as_deref(),
                                    )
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
    if session_registered {
        state.mesh.runtime().unregister_active_session(&session_id);
    }
}

// --- Symmetric Peer Mesh Routes (`/v1/peer/*`) ---

/// Reject stale-term or obsolete-leader mutating peer execution RPCs (AA-003).
fn authorize_leader_fencing(state: &HttpState, headers: &HeaderMap) -> Result<(), (StatusCode, String)> {
    let leadership = state.mesh.runtime().leadership();
    let local_term = leadership.current_term();
    let caller_term = headers
        .get(crate::peer_mesh::LEADER_TERM_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok());
    let caller_id = headers
        .get(crate::peer_mesh::LEADER_ID_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(ct) = caller_term
        && ct < local_term
    {
        return Err((
            StatusCode::CONFLICT,
            format!("fenced obsolete leader: caller term {ct} < local term {local_term}"),
        ));
    }

    match leadership.role() {
        anvil_protocol::NodeRole::Follower {
            term, leader_id, ..
        } => {
            if let (Some(ct), Some(cid)) = (caller_term, caller_id)
                && ct == term
                && cid != leader_id.as_str()
            {
                return Err((
                    StatusCode::CONFLICT,
                    format!(
                        "fenced obsolete leader: caller '{cid}' is not current leader '{leader_id}' for term {term}"
                    ),
                ));
            }
        }
        anvil_protocol::NodeRole::Leader { term, .. } => {
            let self_id = state.mesh.runtime().identity().node_id.as_str();
            if let Some(cid) = caller_id
                && cid != self_id
                && caller_term.is_none_or(|ct| ct <= term)
            {
                return Err((
                    StatusCode::CONFLICT,
                    format!(
                        "fenced obsolete leader: this node '{self_id}' holds leadership at term {term}"
                    ),
                ));
            }
        }
        anvil_protocol::NodeRole::Electing { term } => {
            // ANV-27: Reject mutating execution RPCs while node has no established leader/election in progress.
            return Err((
                StatusCode::CONFLICT,
                format!("fenced mutating RPC: peer is currently electing at term {term}"),
            ));
        }
    }
    Ok(())
}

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
    let (resp, stepped_down) = state
        .mesh
        .runtime()
        .leadership()
        .handle_vote_request_with_stepdown(req, my_cursor);
    if stepped_down {
        state.mesh.runtime().suspend_conflicting_execution().await;
        state.mesh.runtime().notify_leadership_changed().await;
    }
    (
        StatusCode::OK,
        Json(serde_json::to_value(resp).unwrap_or_else(|_| json!({}))),
    )
}

async fn peer_announce(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    Json(req): Json<PeerAnnounceRequest>,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return (code, Json(json!({ "error": "unauthorized peer" })));
    }
    let peer_id = req.node_id.to_string();
    let peer_label = req.label.clone();
    let peer_addr = req.advertise_addr.clone();
    let peer_harnesses = req.harnesses.clone();
    let peer_platform = req.platform.clone();
    let (resp, info) = state
        .mesh
        .runtime()
        .leadership()
        .record_peer_announce(req);
    if !peer_addr.trim().is_empty() {
        let effective_addr = state
            .mesh
            .resolve_effective_peer_addr(&peer_id, &peer_addr)
            .await;
        state
            .mesh
            .ensure_remote_peer_workers_registered(
                &peer_id,
                &peer_label,
                &effective_addr,
                &peer_harnesses,
                Some(&peer_platform),
            )
            .await;
    }
    let _ = state
        .mesh
        .runtime()
        .emit_event(anvil_protocol::DaemonEvent::PeerStatusChanged { peer: info });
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
    let was_leader = state.mesh.runtime().leadership().is_leader();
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
    let is_now_leader = state.mesh.runtime().leadership().is_leader();
    if was_leader && !is_now_leader {
        state.mesh.runtime().suspend_conflicting_execution().await;
    }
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
    #[serde(default)]
    after_seq_term: Option<u64>,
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
    let term_at_after_seq = rt.store().event_term_at_seq(q.after_seq).ok().flatten();
    let term_diverged = q.after_seq > 0
        && q.after_seq_term
            .is_some_and(|ft| term_at_after_seq.is_some_and(|lt| lt != ft));
    let snapshot_required = q.after_seq > head_cursor.seq
        || q.state_epoch.is_some_and(|e| e != state_epoch)
        || term_diverged;
    let chat_activities = rt.active_chat_activities();
    match rt.store().all_events_after(q.after_seq, q.limit) {
        Ok(events) => {
            let last_seq = events.last().map(|e| e.cursor.seq).unwrap_or(q.after_seq);
            let has_more = !events.is_empty() && last_seq < head_cursor.seq;
            let body = PeerEventsResponse {
                term: rt.leadership().current_term(),
                leader_id: rt.identity().node_id.clone(),
                events,
                head_cursor,
                snapshot_required,
                state_epoch,
                chat_activities,
                term_at_after_seq,
                term_diverged,
                has_more,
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
    let scopes = if req.caller_scopes.is_empty() {
        vec![AuthScope::View]
    } else {
        req.caller_scopes
    };
    let response = state
        .mesh
        .execute_forwarded_request_with_scopes(req.frame, &scopes, req.caller_device_id.as_deref())
        .await;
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
    if req.is_mutating_exec()
        && let Err((code, msg)) = authorize_leader_fencing(&state, &headers)
    {
        return (code, Json(json!({ "ok": false, "error": msg })));
    }
    if state.mesh.updater().is_draining()
        && matches!(
            req,
            PeerWorkerRpcRequest::Dispatch { .. }
                | PeerWorkerRpcRequest::RunEphemeralSpecialist { .. }
                | PeerWorkerRpcRequest::EnsureManagedThread { .. }
                | PeerWorkerRpcRequest::ConsultSideThread { .. }
        )
    {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "ok": false,
                "error": "peer is draining for cluster auto-update; retry after restart"
            })),
        );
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
    if let Err((code, _)) = authorize_leader_fencing(&state, &headers) {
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
    if let Err((code, msg)) = authorize_leader_fencing(&state, &headers) {
        return (code, Json(json!({ "error": msg })));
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
        Ok(c) => c,
        Err(code) => return (code, Json(json!({ "error": "unauthorized" }))),
    };
    let frame = ClientRequestFrame {
        request_id: format!("http-brw-{}", uuid::Uuid::new_v4().simple()),
        idempotency_key: None,
        request,
    };
    match state
        .mesh
        .execute_or_forward_with_scopes(frame, &auth.scopes, auth.device_id.as_deref())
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
) -> std::result::Result<String, String> {
    let pid = anvil_projects::ProjectId::new(project_id);
    let candidate = if let Some(raw) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(slug) = raw.strip_prefix(anvil_workers::REMOTE_SCRATCH_PREFIX) {
            state
                .mesh
                .runtime()
                .workers()
                .scratch_workspace_path(&anvil_projects::ProjectId::new(slug.trim()))
        } else {
            raw.to_string()
        }
    } else {
        state.mesh.runtime().workers().scratch_workspace_path(&pid)
    };
    state
        .mesh
        .runtime()
        .enforce_sandbox_path_if_enabled(&candidate)
}

async fn peer_repo_state(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    Json(req): Json<PeerRepoStateRequest>,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return (code, Json(json!({ "error": "unauthorized peer" })));
    }
    let resolved = match resolve_peer_repo_path(&state, &req.project_id, req.path.as_deref()) {
        Ok(p) => p,
        Err(err) => return (StatusCode::FORBIDDEN, Json(json!({ "error": err }))),
    };
    match anvil_workers::inspect_local_repo_state(&resolved).await {
        Ok(st) => {
            let body = PeerRepoStateResponse {
                resolved_path: st.resolved_path,
                exists: st.exists,
                is_git_repo: st.is_git_repo,
                branch: st.branch,
                head_commit: st.head_commit,
                sync_commit: st.sync_commit,
                working_tree_oid: st.working_tree_oid,
                is_dirty: st.is_dirty,
                changed_files_count: st.changed_files_count,
                dirty_files: st.dirty_files,
                known_oids: st.known_oids,
                has_staged_changes: st.has_staged_changes,
                integrity_issues: st.integrity_issues,
                detected_toolchains: st.detected_toolchains,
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
    let resolved = match resolve_peer_repo_path(&state, &req.project_id, req.path.as_deref()) {
        Ok(p) => p,
        Err(err) => {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "ok": false, "error": err })),
            );
        }
    };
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
                working_tree_oid: exp.working_tree_oid,
                has_dirty_snapshot: exp.has_dirty_snapshot,
                empty_repo: exp.empty_repo,
                incremental: exp.incremental,
                skipped_up_to_date: exp.skipped_up_to_date,
                bundle_bytes_len,
                bundle_base64,
                changed_files: exp.changed_files,
                source_branch_refs: exp.source_branch_refs,
                source_tag_refs: exp.source_tag_refs,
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
                working_tree_oid: None,
                has_dirty_snapshot: false,
                empty_repo: false,
                incremental: false,
                skipped_up_to_date: false,
                bundle_bytes_len: 0,
                bundle_base64: String::new(),
                changed_files: Vec::new(),
                source_branch_refs: Default::default(),
                source_tag_refs: Default::default(),
                error: Some(err.to_string()),
            };
            (
                StatusCode::OK,
                Json(serde_json::to_value(body).unwrap_or_else(|_| json!({}))),
            )
        }
    }
}

async fn peer_workspace_checkpoint(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    Json(req): Json<anvil_protocol::PeerWorkspaceCheckpointRequest>,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return (code, Json(json!({ "ok": false, "error": "unauthorized peer" })));
    }
    let resolved = match resolve_peer_repo_path(&state, &req.project_id, Some(req.path.as_str())) {
        Ok(p) => p,
        Err(err) => {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "ok": false, "error": err })),
            );
        }
    };
    match anvil_workers::capture_local_workspace_checkpoint(&resolved, &req.checkpoint_id).await {
        Ok(snap) => {
            let body = anvil_protocol::PeerWorkspaceCheckpointResponse {
                ok: true,
                workspace_path: snap.workspace_path,
                exists: snap.exists,
                is_git_repo: snap.is_git_repo,
                git_head: snap.git_head,
                git_checkpoint_ref: snap.git_checkpoint_ref,
                dirty_files: snap.dirty_files,
                fingerprint: snap.fingerprint,
                error: None,
            };
            (
                StatusCode::OK,
                Json(serde_json::to_value(body).unwrap_or_else(|_| json!({}))),
            )
        }
        Err(err) => {
            let body = anvil_protocol::PeerWorkspaceCheckpointResponse {
                ok: false,
                workspace_path: resolved,
                exists: false,
                is_git_repo: false,
                git_head: None,
                git_checkpoint_ref: None,
                dirty_files: Vec::new(),
                fingerprint: String::new(),
                error: Some(err.to_string()),
            };
            (
                StatusCode::OK,
                Json(serde_json::to_value(body).unwrap_or_else(|_| json!({}))),
            )
        }
    }
}

async fn peer_workspace_fingerprint(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    Json(req): Json<anvil_protocol::PeerWorkspaceFingerprintRequest>,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return (code, Json(json!({ "ok": false, "error": "unauthorized peer" })));
    }
    let resolved = match resolve_peer_repo_path(&state, &req.project_id, Some(req.path.as_str())) {
        Ok(p) => p,
        Err(err) => {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "ok": false, "error": err })),
            );
        }
    };
    match anvil_workers::compute_workspace_fingerprint_detailed(&resolved).await {
        Ok((exists, is_git_repo, git_head, dirty_files, fingerprint)) => {
            let body = anvil_protocol::PeerWorkspaceFingerprintResponse {
                ok: true,
                workspace_path: resolved,
                exists,
                is_git_repo,
                git_head,
                dirty_files,
                fingerprint,
                error: None,
            };
            (
                StatusCode::OK,
                Json(serde_json::to_value(body).unwrap_or_else(|_| json!({}))),
            )
        }
        Err(err) => {
            let body = anvil_protocol::PeerWorkspaceFingerprintResponse {
                ok: false,
                workspace_path: resolved,
                exists: false,
                is_git_repo: false,
                git_head: None,
                dirty_files: Vec::new(),
                fingerprint: String::new(),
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
    if let Err((code, msg)) = authorize_leader_fencing(&state, &headers) {
        return (code, Json(json!({ "ok": false, "error": msg })));
    }
    let resolved = match resolve_peer_repo_path(&state, &req.project_id, req.target_path.as_deref()) {
        Ok(p) => p,
        Err(err) => {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "ok": false, "error": err })),
            );
        }
    };
    let bundle_bytes = match anvil_workers::decode_bundle_base64(&req.bundle_base64) {
        Ok(b) => b,
        Err(err) => {
            let body = PeerRepoBundleApplyResponse {
                ok: false,
                resolved_path: resolved,
                branch: None,
                head_commit: None,
                sync_commit: None,
                working_tree_oid: None,
                dirty_restored: false,
                restored_files_count: 0,
                skipped_no_op: false,
                backup_ref: None,
                conflict: None,
                error: Some(err.to_string()),
            };
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::to_value(body).unwrap_or_else(|_| json!({}))),
            );
        }
    };

    let apply_opts = anvil_workers::ApplyRepoBundleOptions {
        project_id: Some(req.project_id.clone()),
        source_worker: Some(req.source_node_id.clone()),
        source_label: req.source_label.clone(),
        source_path: req.source_path.clone(),
        target_worker: Some(state.mesh.runtime().identity().node_id.to_string()),
        target_label: Some(state.mesh.runtime().identity().label.clone()),
        source_tree_oid: req.source_tree_oid.clone().or(req.working_tree_oid.clone()),
        source_changed_files: req.source_changed_files.clone(),
        baseline_head: req.baseline_head.clone(),
        baseline_tree_oid: req.baseline_tree_oid.clone(),
        force_overwrite: req.force_overwrite,
        create_backup_ref: req.create_backup_ref,
        skipped_up_to_date: req.skipped_up_to_date,
        source_branch_refs: req.source_branch_refs.clone(),
        source_tag_refs: req.source_tag_refs.clone(),
    };

    match anvil_workers::apply_local_repo_bundle_with_options(
        &resolved,
        req.branch.as_deref(),
        req.head_commit.as_deref(),
        req.sync_ref.as_deref(),
        req.sync_commit.as_deref(),
        req.has_dirty_snapshot,
        req.empty_repo,
        &bundle_bytes,
        apply_opts,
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
                working_tree_oid: applied.working_tree_oid,
                dirty_restored: applied.dirty_restored,
                restored_files_count: applied.restored_files_count,
                skipped_no_op: applied.skipped_no_op,
                backup_ref: applied.backup_ref,
                conflict: applied.conflict,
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
                working_tree_oid: None,
                dirty_restored: false,
                restored_files_count: 0,
                skipped_no_op: false,
                backup_ref: None,
                conflict: None,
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
    let safe_path = match state.mesh.runtime().enforce_sandbox_path_if_enabled(&req.path) {
        Ok(p) => p,
        Err(err) => {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "ok": false, "error": err })),
            );
        }
    };
    match anvil_workers::export_local_path_archive(
        &safe_path,
        req.exclude_build_artifacts,
        anvil_workers::DEFAULT_MAX_PATH_ARCHIVE_BYTES,
    )
    .await
    {
        Ok(exp) => {
            let archive_base64 = exp.archive_base64();
            let archive_bytes_len = exp.archive_bytes.len();
            let sha256 = Some(anvil_runtime::sha256_hex(&exp.archive_bytes));
            let body = PeerFsExportResponse {
                ok: true,
                resolved_path: exp.resolved_path,
                entry_kind: exp.entry_kind,
                files_count: exp.files_count,
                uncompressed_bytes: exp.uncompressed_bytes,
                archive_bytes_len,
                archive_base64,
                sha256,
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
                sha256: None,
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
    if let Err((code, msg)) = authorize_leader_fencing(&state, &headers) {
        return (code, Json(json!({ "ok": false, "error": msg })));
    }
    let safe_target_path = match state
        .mesh
        .runtime()
        .enforce_sandbox_path_if_enabled(&req.target_path)
    {
        Ok(p) => p,
        Err(err) => {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "ok": false, "error": err })),
            );
        }
    };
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
    // AA-014: Enforce SHA-256 checksum integrity when provided on peer archive transfers.
    if let Some(ref expected) = req.expected_sha256 {
        let actual = anvil_runtime::sha256_hex(&archive_bytes);
        if !actual.eq_ignore_ascii_case(expected.trim()) {
            let body = PeerFsApplyResponse {
                ok: false,
                resolved_path: req.target_path,
                entry_kind: req.entry_kind,
                files_extracted: 0,
                bytes_extracted: 0,
                error: Some(format!(
                    "archive SHA-256 checksum mismatch: expected {}, got {actual}",
                    expected.trim()
                )),
            };
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::to_value(body).unwrap_or_else(|_| json!({}))),
            );
        }
    }
    match anvil_workers::apply_local_path_archive(&safe_target_path, &req.entry_kind, &archive_bytes)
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
    Json(mut req): Json<PeerFsTreeRequest>,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return (code, Json(json!({ "error": "unauthorized peer" })));
    }
    match state
        .mesh
        .runtime()
        .enforce_sandbox_path_if_enabled(&req.path)
    {
        Ok(p) => req.path = p,
        Err(err) => {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "ok": false, "error": err })),
            );
        }
    }
    if let Some(wt) = req.worktree_path.as_deref() {
        match state.mesh.runtime().enforce_sandbox_path_if_enabled(wt) {
            Ok(p) => req.worktree_path = Some(p),
            Err(err) => {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({ "ok": false, "error": err })),
                );
            }
        }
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
    Json(mut req): Json<PeerFsDiffRequest>,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return (code, Json(json!({ "error": "unauthorized peer" })));
    }
    match state
        .mesh
        .runtime()
        .enforce_sandbox_path_if_enabled(&req.workspace_path)
    {
        Ok(p) => req.workspace_path = p,
        Err(err) => {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "ok": false, "error": err })),
            );
        }
    }
    if let Some(wt) = req.worktree_path.as_deref() {
        match state.mesh.runtime().enforce_sandbox_path_if_enabled(wt) {
            Ok(p) => req.worktree_path = Some(p),
            Err(err) => {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({ "ok": false, "error": err })),
                );
            }
        }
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
        .execute_or_forward_with_scopes(frame, &auth.scopes, auth.device_id.as_deref())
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
        .execute_or_forward_with_scopes(frame, &auth.scopes, auth.device_id.as_deref())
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
        .execute_or_forward_with_scopes(frame, &auth.scopes, auth.device_id.as_deref())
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
        .execute_or_forward_with_scopes(frame, &auth.scopes, auth.device_id.as_deref())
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

async fn get_model_expertise_kb_http(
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
        request_id: "http-get-model-kb".to_string(),
        idempotency_key: None,
        request: ClientRequest::GetModelExpertiseKb,
    };
    match state
        .mesh
        .execute_or_forward_with_scopes(frame, &auth.scopes, auth.device_id.as_deref())
        .await
    {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::ModelExpertiseKb(kb)),
            ..
        } => (
            StatusCode::OK,
            Json(serde_json::to_value(kb).unwrap_or_else(|_| json!({}))),
        ),
        DaemonWireFrame::Response {
            error: Some(err), ..
        } => (StatusCode::BAD_REQUEST, Json(json!({ "error": err.message }))),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "unexpected model expertise KB response" })),
        ),
    }
}

async fn update_model_expertise_kb_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<DaysQuery>,
    Json(kb): Json<anvil_protocol::ModelExpertiseKbDto>,
) -> impl IntoResponse {
    let auth = match authorize_client(&state, remote, &headers, q.token.as_deref()) {
        Ok(level) => level,
        Err(code) => return (code, Json(json!({ "error": "unauthorized" }))),
    };
    let frame = ClientRequestFrame {
        request_id: "http-update-model-kb".to_string(),
        idempotency_key: None,
        request: ClientRequest::UpdateModelExpertiseKb { kb },
    };
    match state
        .mesh
        .execute_or_forward_with_scopes(frame, &auth.scopes, auth.device_id.as_deref())
        .await
    {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::ModelExpertiseKb(saved)),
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
            Json(json!({ "error": "unexpected update model expertise KB response" })),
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
        .execute_or_forward_with_scopes(frame, &auth.scopes, auth.device_id.as_deref())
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
        .execute_or_forward_with_scopes(frame, &auth.scopes, auth.device_id.as_deref())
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
        .execute_or_forward_with_scopes(frame, &auth.scopes, auth.device_id.as_deref())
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

async fn get_cluster_update_status_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<TokenOnlyQuery>,
) -> impl IntoResponse {
    let auth = match authorize_client(&state, remote, &headers, q.token.as_deref()) {
        Ok(level) => level,
        Err(code) => return (code, Json(json!({ "error": "unauthorized" }))),
    };
    let frame = ClientRequestFrame {
        request_id: "http-cluster-update-status".to_string(),
        idempotency_key: None,
        request: ClientRequest::GetClusterUpdateStatus,
    };
    match state
        .mesh
        .execute_or_forward_with_scopes(frame, &auth.scopes, auth.device_id.as_deref())
        .await
    {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::ClusterUpdateStatus(status)),
            ..
        } => (
            StatusCode::OK,
            Json(serde_json::to_value(status).unwrap_or_else(|_| json!({}))),
        ),
        DaemonWireFrame::Response {
            error: Some(err), ..
        } => (StatusCode::BAD_REQUEST, Json(json!({ "error": err.message }))),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "unexpected cluster update status response" })),
        ),
    }
}

async fn update_cluster_update_policy_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<TokenOnlyQuery>,
    Json(patch): Json<ClusterUpdatePolicyPatch>,
) -> impl IntoResponse {
    let auth = match authorize_client(&state, remote, &headers, q.token.as_deref()) {
        Ok(level) => level,
        Err(code) => return (code, Json(json!({ "error": "unauthorized" }))),
    };
    let frame = ClientRequestFrame {
        request_id: "http-cluster-update-policy".to_string(),
        idempotency_key: None,
        request: ClientRequest::UpdateClusterUpdatePolicy { patch },
    };
    match state
        .mesh
        .execute_or_forward_with_scopes(frame, &auth.scopes, auth.device_id.as_deref())
        .await
    {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::ClusterUpdatePolicy(policy)),
            ..
        } => (
            StatusCode::OK,
            Json(serde_json::to_value(policy).unwrap_or_else(|_| json!({}))),
        ),
        DaemonWireFrame::Response {
            error: Some(err), ..
        } => (StatusCode::BAD_REQUEST, Json(json!({ "error": err.message }))),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "unexpected cluster update policy response" })),
        ),
    }
}

async fn trigger_cluster_update_rollout_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<TokenOnlyQuery>,
    Json(request): Json<ClusterUpdateRolloutRequest>,
) -> impl IntoResponse {
    let auth = match authorize_client(&state, remote, &headers, q.token.as_deref()) {
        Ok(level) => level,
        Err(code) => return (code, Json(json!({ "error": "unauthorized" }))),
    };
    let frame = ClientRequestFrame {
        request_id: "http-cluster-update-rollout".to_string(),
        idempotency_key: None,
        request: ClientRequest::TriggerClusterUpdateRollout { request },
    };
    match state
        .mesh
        .execute_or_forward_with_scopes(frame, &auth.scopes, auth.device_id.as_deref())
        .await
    {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::ClusterUpdateRollout(res)),
            ..
        } => (
            StatusCode::OK,
            Json(serde_json::to_value(res).unwrap_or_else(|_| json!({}))),
        ),
        DaemonWireFrame::Response {
            error: Some(err), ..
        } => (StatusCode::BAD_REQUEST, Json(json!({ "error": err.message }))),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "unexpected cluster update rollout response" })),
        ),
    }
}

async fn rollback_peer_update_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<TokenOnlyQuery>,
    Json(request): Json<ClusterUpdateRollbackRequest>,
) -> impl IntoResponse {
    let auth = match authorize_client(&state, remote, &headers, q.token.as_deref()) {
        Ok(level) => level,
        Err(code) => return (code, Json(json!({ "error": "unauthorized" }))),
    };
    let frame = ClientRequestFrame {
        request_id: "http-cluster-update-rollback".to_string(),
        idempotency_key: None,
        request: ClientRequest::RollbackPeerUpdate { request },
    };
    match state
        .mesh
        .execute_or_forward_with_scopes(frame, &auth.scopes, auth.device_id.as_deref())
        .await
    {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::ClusterUpdateRollback(res)),
            ..
        } => (
            StatusCode::OK,
            Json(serde_json::to_value(res).unwrap_or_else(|_| json!({}))),
        ),
        DaemonWireFrame::Response {
            error: Some(err), ..
        } => (StatusCode::BAD_REQUEST, Json(json!({ "error": err.message }))),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "unexpected cluster update rollback response" })),
        ),
    }
}

async fn peer_update_manifest(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return (code, Json(json!({ "error": "unauthorized peer" })));
    }
    let manifest = state.mesh.updater().release_manifest();
    (
        StatusCode::OK,
        Json(serde_json::to_value(manifest).unwrap_or_else(|_| json!({}))),
    )
}

async fn peer_update_artifact(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    Path(target): Path<String>,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return (code, HeaderMap::new(), Body::from("unauthorized peer")).into_response();
    }
    let Some((desc, path)) = state.mesh.updater().artifact_for_target(&target) else {
        return (
            StatusCode::NOT_FOUND,
            HeaderMap::new(),
            Body::from(format!("no staged release binary for target '{target}'")),
        )
            .into_response();
    };
    let file = match tokio::fs::File::open(&path).await {
        Ok(f) => f,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                HeaderMap::new(),
                Body::from(format!("open staged binary failed: {e}")),
            )
                .into_response();
        }
    };
    let stream = futures_util::stream::try_unfold(file, |mut f| async move {
        use tokio::io::AsyncReadExt;
        let mut buf = vec![0u8; 64 * 1024];
        match f.read(&mut buf).await {
            Ok(0) => Ok(None),
            Ok(n) => {
                buf.truncate(n);
                Ok(Some((buf, f)))
            }
            Err(e) => Err(std::io::Error::other(e)),
        }
    });
    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    if let Ok(v) = HeaderValue::from_str(&desc.size_bytes.to_string()) {
        resp_headers.insert(axum::http::header::CONTENT_LENGTH, v);
    }
    if let Ok(v) = HeaderValue::from_str(&desc.binary_sha256) {
        resp_headers.insert("x-anvil-binary-sha256", v);
    }
    (StatusCode::OK, resp_headers, Body::from_stream(stream)).into_response()
}

async fn peer_update_status(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return (code, Json(json!({ "error": "unauthorized peer" })));
    }
    let st = state.mesh.updater().local_status();
    (
        StatusCode::OK,
        Json(serde_json::to_value(st).unwrap_or_else(|_| json!({}))),
    )
}

async fn peer_update_apply(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    Json(req): Json<PeerUpdateApplyRequest>,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return (code, Json(json!({ "error": "unauthorized peer" })));
    }
    let resp = state.mesh.updater().handle_peer_apply(req).await;
    (
        StatusCode::OK,
        Json(serde_json::to_value(resp).unwrap_or_else(|_| json!({}))),
    )
}

async fn peer_update_rollback(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    Json(req): Json<PeerUpdateRollbackRequest>,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return (code, Json(json!({ "error": "unauthorized peer" })));
    }
    let resp = state.mesh.updater().handle_peer_rollback(req).await;
    (
        StatusCode::OK,
        Json(serde_json::to_value(resp).unwrap_or_else(|_| json!({}))),
    )
}
