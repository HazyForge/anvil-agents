//! Authenticated HTTP + WebSocket transport for mobile apps (chat slice), remote TUIs,
//! desktop apps, Iso Studio, and peer-to-peer daemon replication & election RPCs.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anvil_protocol::{
    ActiveSessionDto, AuthScope, BrowserHandoffInput, ClientRequest, ClientRequestFrame,
    ClientResponsePayload, ClientSurface, ClusterUpdatePolicyPatch, ClusterUpdateRollbackRequest,
    ClusterUpdateRolloutRequest, DaemonWireFrame, PeerAnnounceRequest, PeerBrowserRpcRequest,
    PeerEventsResponse, PeerForwardRequest, PeerForwardResponse, PeerFsApplyRequest,
    PeerFsApplyResponse, PeerFsDiffRequest, PeerFsDiffResponse, PeerFsExportRequest,
    PeerFsExportResponse, PeerFsTreeRequest, PeerFsTreeResponse, PeerHeartbeatRequest,
    PeerRepoBundleApplyRequest, PeerRepoBundleApplyResponse, PeerRepoBundleExportRequest,
    PeerRepoBundleExportResponse, PeerRepoStateRequest, PeerRepoStateResponse,
    PeerTelemetryRequest, PeerUpdateApplyRequest, PeerUpdateRollbackRequest, PeerVoteRequest,
    QuestionAnswerDto, StartHarnessLoginRequest, SubscriptionTopic, VoiceCallChannel,
    VoiceConfigUpdateDto,
    VoiceProviderKind, WireError, WireErrorCode, constant_time_eq_str,
    is_allowed_origin, is_loopback_ip,
};
use axum::body::Body;
use axum::extract::DefaultBodyLimit;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc};
use tower_http::cors::{AllowOrigin, Any, CorsLayer};

use crate::config::DaemonAuthMode;
use crate::mobile_web::mobile_web_routes;
use crate::peer_mesh::{CLUSTER_TOKEN_HEADER, PeerMeshManager};
use crate::remote_ops::{serve_peer_ops_events_ws, serve_peer_ops_exec_ws};
use crate::remote_worker::{
    PeerWorkerRpcRequest, execute_peer_worker_rpc, serve_peer_worker_events_ws,
};

#[derive(Debug, Clone)]
pub struct ArtifactStreamTokenGrant {
    pub project_id: String,
    pub artifact_id: String,
    pub expires_at: chrono::DateTime<Utc>,
}

const ARTIFACT_STREAM_TOKEN_TTL_SECS: i64 = 15 * 60;
const ARTIFACT_STREAM_TOKEN_MAX_ENTRIES: usize = 512;

#[derive(Clone)]
pub struct HttpState {
    pub mesh: PeerMeshManager,
    pub admin_token: Option<String>,
    pub auth_mode: DaemonAuthMode,
    pub allow_unauthenticated_loopback: bool,
    pub pair_failures: Arc<Mutex<HashMap<IpAddr, (u32, Instant)>>>,
    pub artifact_stream_tokens: Arc<tokio::sync::RwLock<HashMap<String, ArtifactStreamTokenGrant>>>,
}

/// ANV-04: Never grant unauthenticated access to non-loopback / LAN / private-network clients.
/// Only loopback (`127.0.0.1` / `::1` / `::ffff:127.0.0.1`) is eligible for unauthenticated local
/// access when not in `Strict` mode.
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

fn configured_extra_origins() -> Vec<String> {
    std::env::var("ANVIL_ALLOWED_ORIGINS")
        .ok()
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn is_allowed_cors_origin(origin: &HeaderValue, advertise_origin: Option<&str>) -> bool {
    let Ok(raw) = origin.to_str() else {
        return false;
    };
    let configured = configured_extra_origins();
    let mut extras: Vec<&str> = configured.iter().map(String::as_str).collect();
    if let Some(adv) = advertise_origin {
        extras.push(adv);
    }
    is_allowed_origin(raw, &extras)
}

fn state_advertise_origin(state: &HttpState) -> Option<String> {
    state
        .mesh
        .runtime()
        .leadership()
        .self_advertise_addr()
        .map(|s| s.trim_end_matches('/').to_string())
}

fn is_cross_site_fetch_metadata(headers: &HeaderMap) -> bool {
    headers
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_ascii_lowercase())
        .is_some_and(|site| !matches!(site.as_str(), "same-origin" | "same-site" | "none"))
}

fn validate_browser_origin_header(state: &HttpState, headers: &HeaderMap) -> Result<(), StatusCode> {
    if let Some(origin) = headers.get(axum::http::header::ORIGIN) {
        let adv = state_advertise_origin(state);
        if !is_allowed_cors_origin(origin, adv.as_deref()) {
            return Err(StatusCode::FORBIDDEN);
        }
    }
    Ok(())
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
        // Embedded mobile-first PWA surface (Inbox Reels, Chat, Guidelines, Manifest, Service Worker & assets)
        .merge(mobile_web_routes())
        // Public health & rate-limited one-time pairing claim
        .route("/v1/health", get(health))
        .route(
            "/v1/runtime/pause",
            get(get_global_pause_http).post(pause_all_http),
        )
        .route("/v1/runtime/resume", post(resume_all_http))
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
        .route("/v1/inbox", get(get_execution_inbox_http))
        .route("/v1/inbox/curate", post(curate_execution_inbox_http))
        .route("/v1/inbox/dismiss", post(dismiss_inbox_entry_http))
        .route("/v1/inbox/restore", post(restore_inbox_curation_http))
        .route(
            "/v1/voice/config",
            get(get_voice_config_http).post(update_voice_config_http),
        )
        .route("/v1/voice/agenda", get(get_voice_agenda_http))
        .route("/v1/voice/session", post(start_voice_session_http))
        .route("/v1/voice/tool", post(execute_voice_tool_http))
        .route("/v1/voice/session/{call_id}/end", post(end_voice_session_http))
        .route("/v1/voice/call", post(place_outbound_voice_call_http))
        .route("/v1/voice/calls", get(list_voice_calls_http))
        .route("/v1/voice/webhook/{call_id}", post(voice_webhook_http))
        .route("/v1/push/status", get(get_push_status_http))
        .route("/v1/push/test", post(send_test_push_http))
        .route("/v1/devices/push-token", post(register_push_token_http))
        .route(
            "/v1/devices/push-token/unregister",
            post(unregister_push_token_http),
        )
        .route(
            "/v1/devices/push-preferences",
            post(update_push_preferences_http),
        )
        .route("/v1/chat/questions", get(list_question_prompts))
        .route("/v1/chat/questions/{id}/answer", post(answer_question_http))
        .route(
            "/v1/chat/questions/{id}/dismiss",
            post(dismiss_question_http),
        )
        .route("/v1/chats", get(list_chats).post(create_chat))
        .route("/v1/chats/search", get(search_chat_archive))
        .route("/v1/projects", get(list_projects))
        .route("/v1/artifacts", get(list_artifacts_http))
        .route(
            "/v1/artifacts/{project_id}/{artifact_id}",
            get(get_artifact_http),
        )
        .route(
            "/v1/artifacts/{project_id}/{artifact_id}/viewed",
            post(mark_artifact_viewed_http),
        )
        .route(
            "/v1/artifacts/{project_id}/{artifact_id}/stream-token",
            post(mint_artifact_stream_token_http),
        )
        .route(
            "/v1/artifacts/{project_id}/{artifact_id}/content",
            get(stream_artifact_content_http).head(stream_artifact_content_http),
        )
        .route(
            "/v1/projects/{project_id}/product-spec",
            get(get_project_product_spec_http).post(update_project_product_spec_http),
        )
        .route(
            "/v1/projects/{project_id}/product-spec/changes",
            post(stage_project_product_spec_changes_http),
        )
        .route(
            "/v1/projects/{project_id}/product-spec/changes/{prompt_id}/resolve",
            post(resolve_project_product_spec_change_http),
        )
        .route("/v1/profiles", get(list_profiles))
        .route("/v1/doctor", get(get_cluster_doctor))
        .route("/v1/quotas", get(inspect_quotas))
        .route(
            "/v1/quotas/drains",
            get(list_quota_drains_http).post(upsert_quota_drain_http),
        )
        .route("/v1/quotas/drains/ingest", post(ingest_quota_reset_notice_http))
        .route("/v1/quotas/drains/{id}/cancel", post(cancel_quota_drain_http))
        .route("/v1/quotas/drains/{id}", delete(delete_quota_drain_http))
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
        .route("/v1/browser/handoffs/login", post(start_harness_login_http))
        .route("/v1/browser/handoffs/{id}/frame", get(browser_handoff_frame))
        .route("/v1/browser/handoffs/{id}/input", post(browser_handoff_input))
        .route(
            "/v1/browser/handoffs/{id}/relay-oauth",
            post(browser_handoff_relay_oauth),
        )
        .route(
            "/v1/browser/handoffs/{id}/verify",
            post(browser_handoff_verify_auth),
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
        .route("/v1/peer/workspace/checkpoint-refs", post(peer_checkpoint_refs))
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

fn extract_bearer(headers: &HeaderMap) -> Option<String> {
    if let Some(auth) = headers.get("authorization").and_then(|v| v.to_str().ok())
        && let Some(rest) = auth.strip_prefix("Bearer ").or_else(|| auth.strip_prefix("bearer "))
        && !rest.trim().is_empty()
    {
        return Some(rest.trim().to_string());
    }
    None
}

async fn authorize_client(
    state: &HttpState,
    remote: SocketAddr,
    headers: &HeaderMap,
) -> Result<AuthenticatedCaller, StatusCode> {
    validate_browser_origin_header(state, headers)?;

    if let Some(tok) = extract_bearer(headers) {
        if state
            .admin_token
            .as_deref()
            .is_some_and(|expected| constant_time_eq_str(expected, &tok))
        {
            return Ok(AuthenticatedCaller {
                scopes: AuthScope::full_admin(),
                device_id: None,
                device_label: "Admin Token".to_string(),
                surface: ClientSurface::Cli,
                auth_kind: "admin",
            });
        }
        let store = Arc::clone(state.mesh.runtime().store());
        let tok_owned = tok;
        let verified = tokio::task::spawn_blocking(move || store.verify_device_token(&tok_owned))
            .await
            .ok()
            .and_then(|r| r.ok())
            .flatten();
        if let Some(device) = verified {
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
        if headers.get(axum::http::header::ORIGIN).is_none()
            && is_cross_site_fetch_metadata(headers)
        {
            return Err(StatusCode::FORBIDDEN);
        }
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

/// Fail-closed peer mesh authentication (`C1`):
/// Requires a non-empty configured `ANVIL_CLUSTER_TOKEN` and a constant-time matching
/// `x-anvil-cluster-token` or `Authorization: Bearer` header on every `/v1/peer/*` request.
fn authorize_peer(state: &HttpState, headers: &HeaderMap) -> Result<(), StatusCode> {
    let Some(expected) = state
        .mesh
        .cluster_token()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Err(StatusCode::UNAUTHORIZED);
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
    if supplied.is_some_and(|s| constant_time_eq_str(s, expected)) {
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
    let caller_auth = authorize_client(&state, remote, &headers).await;
    let peer_auth = authorize_peer(&state, &headers).is_ok();
    let is_loopback = is_loopback_ip(remote.ip());

    // L5: Return minimal liveness payload to unauthenticated non-loopback callers so host/node
    // identity, active profile, LLM model, mesh IP, and build SHA are never leaked to LAN/public
    // scanners. Loopback callers, authenticated clients, and authenticated cluster peers retain
    // full diagnostics.
    if !is_loopback && caller_auth.is_err() && !peer_auth {
        return Json(json!({
            "ok": true,
            "service": "anvil-agentd",
            "protocol_version": anvil_protocol::PROTOCOL_VERSION,
            "auth_mode": state.auth_mode.as_str(),
        }));
    }

    let mut h = state.mesh.runtime().health().await;
    if let Ok(caller) = caller_auth {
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

fn check_pair_ip_rate_limit(state: &HttpState, ip: IpAddr) -> bool {
    let mut guard = state
        .pair_failures
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if guard.len() > 256 {
        guard.retain(|_, (_, since)| since.elapsed() < Duration::from_secs(300));
    }
    if let Some((fails, since)) = guard.get(&ip).copied() {
        if since.elapsed() < Duration::from_secs(300) && fails >= 10 {
            return false;
        }
        if since.elapsed() >= Duration::from_secs(300) {
            guard.remove(&ip);
        }
    }
    true
}

fn record_pair_ip_outcome(state: &HttpState, ip: IpAddr, ok: bool) {
    if let Ok(mut guard) = state.pair_failures.lock() {
        if ok {
            guard.remove(&ip);
        } else {
            let entry = guard.entry(ip).or_insert_with(|| (0, Instant::now()));
            if entry.1.elapsed() >= Duration::from_secs(300) {
                *entry = (1, Instant::now());
            } else {
                entry.0 = entry.0.saturating_add(1);
            }
        }
    }
}

fn map_pairing_claim_result(
    state: &HttpState,
    remote_ip: IpAddr,
    res: anvil_runtime::Result<anvil_protocol::ClaimedDeviceTokenDto>,
) -> (StatusCode, Json<Value>) {
    match res {
        Ok(claimed) => {
            record_pair_ip_outcome(state, remote_ip, true);
            (
                StatusCode::OK,
                Json(serde_json::to_value(claimed).unwrap_or_else(|_| json!({}))),
            )
        }
        Err(anvil_runtime::RuntimeError::RateLimited(msg)) => {
            record_pair_ip_outcome(state, remote_ip, false);
            (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({ "error": msg, "code": WireErrorCode::RateLimited })),
            )
        }
        Err(
            err @ (anvil_runtime::RuntimeError::Storage(_)
            | anvil_runtime::RuntimeError::Internal(_)
            | anvil_runtime::RuntimeError::Io(_)
            | anvil_runtime::RuntimeError::Serde(_)),
        ) => {
            // H-6: Storage/internal failures must return 500 WITHOUT applying a brute-force IP penalty.
            tracing::error!(
                remote = %remote_ip,
                error = %err,
                "pairing code claim failed due to internal/storage error"
            );
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string(), "code": WireErrorCode::Internal })),
            )
        }
        Err(anvil_runtime::RuntimeError::NotLeader(msg)) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "error": msg,
                "code": WireErrorCode::NotLeader,
                "leader_addr": state.mesh.runtime().leadership().leader_addr(),
            })),
        ),
        Err(err) => {
            record_pair_ip_outcome(state, remote_ip, false);
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": err.to_string(), "code": WireErrorCode::Unauthorized })),
            )
        }
    }
}

async fn claim_pairing_code(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    Json(body): Json<ClaimPairingReq>,
) -> impl IntoResponse {
    // ANV-04 / M1: Brute-force rate limiting on pairing code redemption (max 10 failures / 5 min per IP).
    if !check_pair_ip_rate_limit(&state, remote.ip()) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({
                "error": "too many failed pairing attempts; try again later",
                "code": WireErrorCode::RateLimited
            })),
        );
    }

    let caller_bucket = format!("ip:{}", remote.ip());
    let store = Arc::clone(state.mesh.runtime().store());
    let code = body.code;
    let label = body.label;
    let surface = body.surface;
    let claim_res = tokio::task::spawn_blocking(move || {
        store.claim_pairing_code_for_caller(&code, label, surface, &caller_bucket)
    })
    .await;
    match claim_res {
        Ok(res) => map_pairing_claim_result(&state, remote.ip(), res),
        Err(_) => {
            tracing::error!(remote = %remote.ip(), "pairing claim blocking worker aborted");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "error": "pairing claim worker aborted",
                    "code": WireErrorCode::Internal
                })),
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

fn wire_error_to_http_status(code: &WireErrorCode) -> StatusCode {
    match code {
        WireErrorCode::Unauthorized => StatusCode::FORBIDDEN,
        WireErrorCode::InvalidRequest => StatusCode::BAD_REQUEST,
        WireErrorCode::NotFound => StatusCode::NOT_FOUND,
        WireErrorCode::Conflict => StatusCode::CONFLICT,
        WireErrorCode::RateLimited => StatusCode::TOO_MANY_REQUESTS,
        WireErrorCode::NotLeader | WireErrorCode::HostOffline => StatusCode::SERVICE_UNAVAILABLE,
        WireErrorCode::Internal => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

fn runtime_error_to_http_status_and_code(
    err: &anvil_runtime::RuntimeError,
) -> (StatusCode, WireErrorCode) {
    let code = match err {
        anvil_runtime::RuntimeError::InvalidArgument(_) => WireErrorCode::InvalidRequest,
        anvil_runtime::RuntimeError::Unauthorized(_) => WireErrorCode::Unauthorized,
        anvil_runtime::RuntimeError::RateLimited(_) => WireErrorCode::RateLimited,
        anvil_runtime::RuntimeError::NotFound(_) => WireErrorCode::NotFound,
        anvil_runtime::RuntimeError::NotLeader(_) => WireErrorCode::NotLeader,
        anvil_runtime::RuntimeError::Conflict(_) => WireErrorCode::Conflict,
        anvil_runtime::RuntimeError::Storage(_)
        | anvil_runtime::RuntimeError::Io(_)
        | anvil_runtime::RuntimeError::Serde(_)
        | anvil_runtime::RuntimeError::Internal(_) => WireErrorCode::Internal,
    };
    (wire_error_to_http_status(&code), code)
}

async fn dispatch_http_rpc(
    state: &Arc<HttpState>,
    remote: SocketAddr,
    headers: &HeaderMap,
    req_id: &str,
    request: ClientRequest,
    map_payload: impl FnOnce(ClientResponsePayload) -> Option<Value>,
) -> (StatusCode, Json<Value>) {
    let auth = match authorize_client(state, remote, headers).await {
        Ok(c) => c,
        Err(code) => {
            let msg = if code == StatusCode::FORBIDDEN {
                "forbidden origin"
            } else {
                "unauthorized"
            };
            return (
                code,
                Json(json!({ "error": msg, "code": WireErrorCode::Unauthorized })),
            );
        }
    };
    let frame = ClientRequestFrame {
        request_id: req_id.to_string(),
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
        } => match map_payload(payload) {
            Some(val) => (StatusCode::OK, Json(val)),
            None => {
                tracing::error!(
                    request_id = %req_id,
                    remote = %remote.ip(),
                    "HTTP RPC received unexpected daemon response payload variant"
                );
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({
                        "error": format!("unexpected {req_id} response"),
                        "code": WireErrorCode::Internal
                    })),
                )
            }
        },
        DaemonWireFrame::Response {
            error: Some(err), ..
        } => {
            let status = wire_error_to_http_status(&err.code);
            if status.is_server_error() {
                tracing::error!(
                    request_id = %req_id,
                    remote = %remote.ip(),
                    code = ?err.code,
                    status = status.as_u16(),
                    leader_addr = ?err.leader_addr,
                    error = %err.message,
                    "HTTP RPC failed with 5xx response"
                );
            }
            let mut body = json!({
                "error": err.message,
                "code": err.code,
            });
            if let Some(leader_addr) = err.leader_addr {
                body["leader_addr"] = Value::String(leader_addr);
            }
            (status, Json(body))
        }
        other => {
            tracing::error!(
                request_id = %req_id,
                remote = %remote.ip(),
                frame = ?other,
                "HTTP RPC received unexpected non-response daemon wire frame"
            );
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "error": format!("unexpected {req_id} response"),
                    "code": WireErrorCode::Internal
                })),
            )
        }
    }
}

async fn list_devices_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-list-devices",
        ClientRequest::ListDevices,
        |p| match p {
            ClientResponsePayload::Devices { devices } => Some(json!({ "devices": devices })),
            _ => None,
        },
    )
    .await
}

async fn create_pairing_code_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<CreatePairingCodeHttpBody>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-create-pair-code",
        ClientRequest::CreatePairingCode {
            label: body.label,
            surface: body.surface,
            ttl_secs: body.ttl_secs,
            scopes: body.scopes,
        },
        |p| match p {
            ClientResponsePayload::PairingCode(code) => {
                Some(serde_json::to_value(code).unwrap_or_else(|_| json!({})))
            }
            _ => None,
        },
    )
    .await
}

async fn update_device_scopes_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(device_id): Path<String>,
    Json(body): Json<UpdateScopesHttpBody>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-update-device-scopes",
        ClientRequest::UpdateDeviceScopes {
            device_id,
            scopes: body.scopes,
        },
        |p| match p {
            ClientResponsePayload::Device(device) => Some(json!({ "device": device })),
            _ => None,
        },
    )
    .await
}

async fn revoke_device_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(device_id): Path<String>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-revoke-device",
        ClientRequest::RevokeDevice { device_id },
        |p| match p {
            ClientResponsePayload::Ack { message } => Some(json!({ "ok": true, "message": message })),
            _ => None,
        },
    )
    .await
}

async fn list_active_sessions_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-list-sessions",
        ClientRequest::ListActiveSessions,
        |p| match p {
            ClientResponsePayload::ActiveSessions { sessions } => {
                Some(json!({ "sessions": sessions }))
            }
            _ => None,
        },
    )
    .await
}

async fn disconnect_session_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-disconnect-session",
        ClientRequest::DisconnectSession { session_id },
        |p| match p {
            ClientResponsePayload::Ack { message } => Some(json!({ "ok": true, "message": message })),
            _ => None,
        },
    )
    .await
}

async fn cluster_status(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(code) = authorize_client(&state, remote, &headers).await {
        let msg = if code == StatusCode::FORBIDDEN {
            "forbidden"
        } else {
            "unauthorized"
        };
        return (code, Json(json!({ "error": msg })));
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
    if let Err(code) = authorize_client(&state, remote, &headers).await {
        let msg = if code == StatusCode::FORBIDDEN {
            "forbidden"
        } else {
            "unauthorized"
        };
        return (code, Json(json!({ "error": msg })));
    }
    let peers = state.mesh.runtime().discover_mesh_peers().await;
    (StatusCode::OK, Json(json!({ "peers": peers })))
}

#[derive(Deserialize, Default)]
struct PauseAllHttpRequest {
    #[serde(default)]
    reason: Option<String>,
    #[serde(default = "default_pause_abort_active")]
    abort_active: bool,
}

fn default_pause_abort_active() -> bool {
    true
}

async fn get_global_pause_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-runtime-pause-get",
        ClientRequest::GetGlobalPause,
        |p| match p {
            ClientResponsePayload::Json(val) => Some(val),
            _ => None,
        },
    )
    .await
}

async fn pause_all_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Option<Json<PauseAllHttpRequest>>,
) -> impl IntoResponse {
    let req = body.map(|Json(b)| b).unwrap_or(PauseAllHttpRequest {
        reason: None,
        abort_active: true,
    });
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-runtime-pause",
        ClientRequest::PauseAll {
            reason: req.reason,
            abort_active: req.abort_active,
        },
        |p| match p {
            ClientResponsePayload::Json(val) => Some(val),
            _ => None,
        },
    )
    .await
}

async fn resume_all_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-runtime-resume",
        ClientRequest::ResumeAll,
        |p| match p {
            ClientResponsePayload::Json(val) => Some(val),
            _ => None,
        },
    )
    .await
}

async fn rpc_handler(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(frame): Json<ClientRequestFrame>,
) -> impl IntoResponse {
    let auth = match authorize_client(&state, remote, &headers).await {
        Ok(caller) => caller,
        Err(code) => {
            let msg = if code == StatusCode::FORBIDDEN {
                "forbidden origin"
            } else {
                "unauthorized"
            };
            return (code, Json(json!({ "error": msg })));
        }
    };
    let is_claim = matches!(frame.request, ClientRequest::ClaimPairingCode { .. });
    if is_claim && !check_pair_ip_rate_limit(&state, remote.ip()) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": "too many failed pairing attempts; try again later" })),
        );
    }
    let caller_bucket = format!("ip:{}", remote.ip());
    let resp = state
        .mesh
        .execute_or_forward_with_scopes_and_caller(
            frame,
            &auth.scopes,
            auth.device_id.as_deref(),
            Some(caller_bucket.as_str()),
        )
        .await;
    if is_claim {
        let ok = matches!(&resp, DaemonWireFrame::Response { ok: true, .. });
        record_pair_ip_outcome(&state, remote.ip(), ok);
    }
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
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-chat-timeline",
        ClientRequest::GetChatTimeline {
            destination: Some(q.destination.unwrap_or_else(|| "local_chat".to_string())),
            before_seq: q.before_seq,
            after_seq: q.after_seq,
            limit: q.limit,
        },
        |p| match p {
            ClientResponsePayload::ChatTimeline(page) => {
                Some(serde_json::to_value(page).unwrap_or_else(|_| json!({})))
            }
            _ => None,
        },
    )
    .await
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
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-chat-pending",
        ClientRequest::GetPendingReplies {
            destination: q.destination,
        },
        |p| match p {
            ClientResponsePayload::PendingReplies { items } => Some(json!({ "items": items })),
            _ => None,
        },
    )
    .await
}

async fn get_execution_inbox_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-get-inbox",
        ClientRequest::GetExecutionInbox,
        |p| match p {
            ClientResponsePayload::ExecutionInbox(inbox) => Some(json!({ "inbox": inbox })),
            _ => None,
        },
    )
    .await
}

#[derive(Deserialize)]
struct CurateInboxBody {
    #[serde(default)]
    force: bool,
}

async fn curate_execution_inbox_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Option<Json<CurateInboxBody>>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-curate-inbox",
        ClientRequest::TriggerInboxCuration {
            force: body.map(|b| b.0.force).unwrap_or(true),
        },
        |p| match p {
            ClientResponsePayload::ExecutionInbox(inbox) => Some(json!({ "inbox": inbox })),
            _ => None,
        },
    )
    .await
}

#[derive(Deserialize)]
struct DismissInboxBody {
    entry_id: String,
    #[serde(default)]
    fingerprint: Option<String>,
    #[serde(default)]
    snooze_secs: Option<u64>,
}

async fn dismiss_inbox_entry_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<DismissInboxBody>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-dismiss-inbox",
        ClientRequest::DismissInboxEntry {
            entry_id: body.entry_id,
            fingerprint: body.fingerprint,
            snooze_secs: body.snooze_secs,
        },
        |p| match p {
            ClientResponsePayload::Ack { message } => Some(json!({ "ok": true, "message": message })),
            _ => None,
        },
    )
    .await
}

#[derive(Deserialize)]
struct RestoreInboxBody {
    entry_id: String,
}

async fn restore_inbox_curation_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<RestoreInboxBody>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-restore-inbox",
        ClientRequest::RestoreInboxCuration {
            entry_id: body.entry_id,
        },
        |p| match p {
            ClientResponsePayload::ExecutionInbox(inbox) => Some(json!({ "inbox": inbox })),
            _ => None,
        },
    )
    .await
}

async fn get_voice_config_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-get-voice-config",
        ClientRequest::GetVoiceConfig,
        |p| match p {
            ClientResponsePayload::VoiceConfig(config) => Some(json!({ "ok": true, "config": config })),
            _ => None,
        },
    )
    .await
}

async fn update_voice_config_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(update): Json<VoiceConfigUpdateDto>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-update-voice-config",
        ClientRequest::UpdateVoiceConfig { update },
        |p| match p {
            ClientResponsePayload::VoiceConfig(config) => Some(json!({ "ok": true, "config": config })),
            _ => None,
        },
    )
    .await
}

async fn get_voice_agenda_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-get-voice-agenda",
        ClientRequest::GetVoiceAgenda,
        |p| match p {
            ClientResponsePayload::VoiceAgenda(agenda) => Some(json!({ "ok": true, "agenda": agenda })),
            _ => None,
        },
    )
    .await
}

#[derive(Deserialize, Default)]
struct StartVoiceSessionBody {
    #[serde(default)]
    entity_id: Option<String>,
    #[serde(default)]
    provider: Option<VoiceProviderKind>,
    #[serde(default)]
    channel: Option<VoiceCallChannel>,
    #[serde(default)]
    trigger_reason: Option<String>,
}

async fn start_voice_session_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Option<Json<StartVoiceSessionBody>>,
) -> impl IntoResponse {
    let b = body.map(|j| j.0).unwrap_or_default();
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-start-voice-session",
        ClientRequest::StartVoiceSession {
            entity_id: b.entity_id,
            provider: b.provider,
            channel: b.channel,
            trigger_reason: b.trigger_reason,
        },
        |p| match p {
            ClientResponsePayload::VoiceSession(session) => {
                Some(json!({ "ok": true, "session": session }))
            }
            _ => None,
        },
    )
    .await
}

#[derive(Deserialize)]
struct ExecuteVoiceToolBody {
    call_id: String,
    tool_name: String,
    #[serde(default)]
    arguments: Value,
}

async fn execute_voice_tool_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<ExecuteVoiceToolBody>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-exec-voice-tool",
        ClientRequest::ExecuteVoiceTool {
            call_id: body.call_id,
            tool_name: body.tool_name,
            arguments: body.arguments,
        },
        |p| match p {
            ClientResponsePayload::VoiceToolResult(res) => {
                Some(json!({ "ok": res.ok, "result": res }))
            }
            _ => None,
        },
    )
    .await
}

#[derive(Deserialize, Default)]
struct EndVoiceSessionBody {
    #[serde(default)]
    summary: Option<String>,
}

async fn end_voice_session_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(call_id): Path<String>,
    body: Option<Json<EndVoiceSessionBody>>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-end-voice-session",
        ClientRequest::EndVoiceSession {
            call_id,
            summary: body.and_then(|j| j.0.summary),
        },
        |p| match p {
            ClientResponsePayload::VoiceCall(call) => Some(json!({ "ok": true, "call": call })),
            _ => None,
        },
    )
    .await
}

#[derive(Deserialize, Default)]
struct PlaceOutboundVoiceCallBody {
    #[serde(default)]
    entity_id: Option<String>,
    #[serde(default)]
    provider: Option<VoiceProviderKind>,
    #[serde(default)]
    phone_number: Option<String>,
    #[serde(default)]
    trigger_reason: Option<String>,
}

async fn place_outbound_voice_call_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Option<Json<PlaceOutboundVoiceCallBody>>,
) -> impl IntoResponse {
    let b = body.map(|j| j.0).unwrap_or_default();
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-place-voice-call",
        ClientRequest::PlaceOutboundVoiceCall {
            entity_id: b.entity_id,
            provider: b.provider,
            phone_number: b.phone_number,
            trigger_reason: b.trigger_reason,
        },
        |p| match p {
            ClientResponsePayload::VoiceCall(call) => Some(json!({ "ok": true, "call": call })),
            _ => None,
        },
    )
    .await
}

#[derive(Deserialize, Default)]
struct ListVoiceCallsQuery {
    #[serde(default)]
    limit: Option<usize>,
}

async fn list_voice_calls_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<ListVoiceCallsQuery>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-list-voice-calls",
        ClientRequest::ListVoiceCalls {
            limit: q.limit.unwrap_or(20).clamp(1, 50),
        },
        |p| match p {
            ClientResponsePayload::VoiceCalls { calls } => {
                Some(json!({ "ok": true, "calls": calls }))
            }
            _ => None,
        },
    )
    .await
}

/// HMAC-verified webhook entrypoint for ElevenLabs Conversational AI server-side tool calls.
async fn voice_webhook_http(
    State(state): State<Arc<HttpState>>,
    Path(call_id): Path<String>,
    headers: HeaderMap,
    raw_body: axum::body::Bytes,
) -> impl IntoResponse {
    let sig_header = headers
        .get("elevenlabs-signature")
        .or_else(|| headers.get("x-anvil-voice-signature"))
        .and_then(|v| v.to_str().ok());
    if !state
        .mesh
        .runtime()
        .verify_voice_webhook_signature(sig_header, &raw_body)
    {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "invalid or missing voice webhook signature" })),
        );
    }
    let payload: Value = match serde_json::from_slice(&raw_body) {
        Ok(v) => v,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": format!("invalid webhook JSON: {err}") })),
            );
        }
    };
    let tool_name = payload
        .get("tool_name")
        .or_else(|| payload.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if tool_name.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "missing tool_name in webhook payload" })),
        );
    }
    let arguments = payload
        .get("arguments")
        .or_else(|| payload.get("parameters"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    match state
        .mesh
        .runtime()
        .execute_voice_tool(&call_id, &tool_name, arguments)
        .await
    {
        Ok(res) => (StatusCode::OK, Json(json!({ "ok": res.ok, "result": res }))),
        Err(err) => {
            let (status, code) = runtime_error_to_http_status_and_code(&err);
            if status.is_server_error() {
                tracing::error!(
                    call_id = %call_id,
                    tool = %tool_name,
                    code = ?code,
                    status = status.as_u16(),
                    error = %err,
                    "voice webhook tool execution failed with 5xx"
                );
            }
            (
                status,
                Json(json!({ "ok": false, "error": err.to_string(), "code": code })),
            )
        }
    }
}

async fn get_push_status_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-push-status",
        ClientRequest::GetPushStatus,
        |p| match p {
            ClientResponsePayload::PushStatus {
                apns,
                current_device,
            } => Some(json!({ "apns": apns, "current_device": current_device })),
            _ => None,
        },
    )
    .await
}

#[derive(Deserialize)]
struct RegisterPushTokenBody {
    push_token: String,
    #[serde(default)]
    platform: anvil_protocol::PushPlatform,
    #[serde(default)]
    bundle_id: Option<String>,
    #[serde(default)]
    environment: Option<anvil_protocol::ApnsEnvironment>,
    #[serde(default)]
    device_label: Option<String>,
    #[serde(default)]
    preferences: Option<anvil_protocol::PushPreferencesDto>,
}

async fn register_push_token_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<RegisterPushTokenBody>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-register-push",
        ClientRequest::RegisterPushToken {
            push_token: body.push_token,
            platform: body.platform,
            bundle_id: body.bundle_id,
            environment: body.environment,
            device_label: body.device_label,
            preferences: body.preferences,
        },
        |p| match p {
            ClientResponsePayload::PushRegistration(reg) => Some(json!({ "device": reg })),
            _ => None,
        },
    )
    .await
}

#[derive(Deserialize)]
struct UpdatePushPrefsBody {
    #[serde(default)]
    device_id: Option<String>,
    preferences: anvil_protocol::PushPreferencesDto,
}

async fn update_push_preferences_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<UpdatePushPrefsBody>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-update-push-prefs",
        ClientRequest::UpdatePushPreferences {
            device_id: body.device_id,
            preferences: body.preferences,
        },
        |p| match p {
            ClientResponsePayload::PushRegistration(reg) => Some(json!({ "device": reg })),
            _ => None,
        },
    )
    .await
}

#[derive(Deserialize)]
struct UnregisterPushBody {
    #[serde(default)]
    device_id: Option<String>,
    #[serde(default)]
    push_token: Option<String>,
}

async fn unregister_push_token_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Option<Json<UnregisterPushBody>>,
) -> impl IntoResponse {
    let b = body.map(|j| j.0);
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-unregister-push",
        ClientRequest::UnregisterPushToken {
            device_id: b.as_ref().and_then(|v| v.device_id.clone()),
            push_token: b.and_then(|v| v.push_token),
        },
        |p| match p {
            ClientResponsePayload::Ack { message } => Some(json!({ "ok": true, "message": message })),
            _ => None,
        },
    )
    .await
}

#[derive(Deserialize)]
struct TestPushBody {
    #[serde(default)]
    device_id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    body: Option<String>,
}

async fn send_test_push_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Option<Json<TestPushBody>>,
) -> impl IntoResponse {
    let b = body.map(|j| j.0);
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-test-push",
        ClientRequest::SendTestPush {
            device_id: b.as_ref().and_then(|v| v.device_id.clone()),
            title: b.as_ref().and_then(|v| v.title.clone()),
            body: b.and_then(|v| v.body),
        },
        |p| match p {
            ClientResponsePayload::PushTestResult(res) => Some(json!({ "result": res })),
            _ => None,
        },
    )
    .await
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
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-list-question-prompts",
        ClientRequest::ListQuestionPrompts {
            destination: q.destination,
            include_resolved: q.include_resolved,
        },
        |p| match p {
            ClientResponsePayload::QuestionPrompts { prompts } => {
                Some(json!({ "prompts": prompts }))
            }
            _ => None,
        },
    )
    .await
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
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-answer-question",
        ClientRequest::AnswerQuestion {
            prompt_id,
            answers: body.answers,
            destination: body.destination,
        },
        |p| match p {
            ClientResponsePayload::QuestionPrompt(prompt) => Some(json!({ "prompt": prompt })),
            _ => None,
        },
    )
    .await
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
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-dismiss-question",
        ClientRequest::DismissQuestion {
            prompt_id,
            reason: body.and_then(|b| b.0.reason),
        },
        |p| match p {
            ClientResponsePayload::QuestionPrompt(prompt) => Some(json!({ "prompt": prompt })),
            _ => None,
        },
    )
    .await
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
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-list-chats",
        ClientRequest::ListChats {
            limit: q.limit.unwrap_or(40).clamp(1, 200),
        },
        |p| match p {
            ClientResponsePayload::Chats { chats } => Some(json!({ "chats": chats })),
            _ => None,
        },
    )
    .await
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
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-create-chat",
        ClientRequest::CreateChat { title: body.title },
        |p| match p {
            ClientResponsePayload::ChatCreated(chat) => Some(json!({ "chat": chat })),
            _ => None,
        },
    )
    .await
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
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-search-chats",
        ClientRequest::SearchChatArchive {
            query: q.q,
            destination: q.destination,
            exclude_destination: q.exclude_destination,
            limit: q.limit.unwrap_or(12).clamp(1, 50),
        },
        |p| match p {
            ClientResponsePayload::ChatArchiveSearch { query, hits } => {
                Some(json!({ "query": query, "hits": hits }))
            }
            _ => None,
        },
    )
    .await
}

#[derive(Deserialize)]
struct ListArtifactsHttpQuery {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    include_purged: bool,
    #[serde(default)]
    unread_only: bool,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Deserialize)]
struct ArtifactContentQuery {
    #[serde(default)]
    stream_token: Option<String>,
    #[serde(default)]
    download: Option<String>,
}

fn artifact_stream_url(project_id: &str, artifact_id: &str) -> String {
    format!("/v1/artifacts/{project_id}/{artifact_id}/content")
}

fn parse_http_byte_range(raw: &str, total_len: u64) -> Option<(u64, u64)> {
    if total_len == 0 {
        return None;
    }
    let spec = raw.trim().strip_prefix("bytes=")?;
    let first = spec.split(',').next()?.trim();
    let (start_str, end_str) = first.split_once('-')?;
    if start_str.is_empty() {
        let suffix: u64 = end_str.trim().parse().ok()?;
        if suffix == 0 {
            return None;
        }
        return Some((total_len.saturating_sub(suffix), total_len - 1));
    }
    let start: u64 = start_str.trim().parse().ok()?;
    if start >= total_len {
        return None;
    }
    let end = if end_str.trim().is_empty() {
        total_len - 1
    } else {
        end_str.trim().parse::<u64>().ok()?.min(total_len - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

fn sanitize_artifact_download_filename(title: &str, ext: &str) -> String {
    let mut out = String::new();
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            out.push(ch);
        } else if ch.is_whitespace() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches(|c| c == '-' || c == '.');
    let base = if trimmed.is_empty() { "artifact" } else { trimmed };
    let suffix = format!(".{ext}");
    if base.to_ascii_lowercase().ends_with(&suffix) {
        base.to_string()
    } else {
        format!("{base}{suffix}")
    }
}

fn is_active_artifact_web_content(mime: &str, ext: &str) -> bool {
    let m = mime.to_ascii_lowercase();
    m.starts_with("text/html")
        || m.contains("svg")
        || m.contains("javascript")
        || m.contains("xhtml")
        || matches!(ext, "html" | "htm" | "xhtml" | "svg" | "js" | "mjs")
}

fn apply_v1_artifact_security_headers(
    headers: &mut HeaderMap,
    mime: &str,
    ext: &str,
    download_name: Option<String>,
    fallback_name: &str,
) {
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if let Some(name) = download_name {
        if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{name}\"")) {
            headers.insert(header::CONTENT_DISPOSITION, v);
        }
    } else if is_active_artifact_web_content(mime, ext) {
        if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{fallback_name}\"")) {
            headers.insert(header::CONTENT_DISPOSITION, v);
        }
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("sandbox; default-src 'none'"),
        );
    } else {
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'none'; media-src 'self'; img-src 'self'"),
        );
    }
}

fn caller_has_view_scope(caller: &AuthenticatedCaller) -> bool {
    caller
        .scopes
        .iter()
        .any(|s| matches!(s, AuthScope::View | AuthScope::Execute | AuthScope::Admin))
}

async fn validate_artifact_stream_token(
    state: &HttpState,
    token: &str,
    project_id: &str,
    artifact_id: &str,
) -> bool {
    let now = Utc::now();
    let mut map = state.artifact_stream_tokens.write().await;
    map.retain(|_, g| g.expires_at > now);
    for (stored_tok, grant) in map.iter() {
        if constant_time_eq_str(stored_tok, token) {
            return grant.project_id == project_id && grant.artifact_id == artifact_id;
        }
    }
    false
}

async fn list_artifacts_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<ListArtifactsHttpQuery>,
) -> (StatusCode, Json<Value>) {
    let unread_only = q.unread_only;
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-list-artifacts",
        ClientRequest::ListProjectArtifacts {
            project_id: q.project_id,
            include_purged: q.include_purged,
            limit: Some(q.limit.unwrap_or(100).clamp(1, 500)),
        },
        move |p| match p {
            ClientResponsePayload::Json(val) => {
                let raw_items = val
                    .get("artifacts")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let mut unread_count = 0usize;
                let mut artifacts = Vec::new();
                for mut item in raw_items {
                    let is_unread = item.get("viewed_at").and_then(|v| v.as_str()).is_none();
                    if is_unread {
                        unread_count += 1;
                    }
                    if unread_only && !is_unread {
                        continue;
                    }
                    if let (Some(pid), Some(aid)) = (
                        item.get("project_id").and_then(|v| v.as_str()),
                        item.get("id").and_then(|v| v.as_str()),
                    ) {
                        let url = artifact_stream_url(pid, aid);
                        if let Some(obj) = item.as_object_mut() {
                            obj.insert("stream_url".into(), Value::String(url));
                        }
                    }
                    artifacts.push(item);
                }
                Some(json!({
                    "ok": true,
                    "artifacts": artifacts,
                    "unread_count": unread_count,
                }))
            }
            _ => None,
        },
    )
    .await
}

async fn get_artifact_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    Path((project_id, artifact_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    let url = artifact_stream_url(&project_id, &artifact_id);
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-get-artifact",
        ClientRequest::GetProjectArtifact {
            project_id,
            artifact_id,
        },
        move |p| match p {
            ClientResponsePayload::Json(val) => Some(json!({
                "ok": true,
                "artifact": val.get("artifact").cloned(),
                "exists": val.get("exists").and_then(|v| v.as_bool()).unwrap_or(false),
                "stream_url": url,
            })),
            _ => None,
        },
    )
    .await
}

async fn mark_artifact_viewed_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    Path((project_id, artifact_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-mark-artifact-viewed",
        ClientRequest::MarkProjectArtifactViewed {
            project_id,
            artifact_id,
        },
        |p| match p {
            ClientResponsePayload::Json(val) => Some(json!({
                "ok": true,
                "artifact": val.get("artifact").cloned(),
            })),
            _ => None,
        },
    )
    .await
}

async fn mint_artifact_stream_token_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    Path((project_id, artifact_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    let caller = match authorize_client(&state, remote, &headers).await {
        Ok(c) => c,
        Err(code) => {
            let msg = if code == StatusCode::FORBIDDEN {
                "forbidden origin"
            } else {
                "unauthorized"
            };
            return (code, Json(json!({ "ok": false, "error": msg })));
        }
    };
    if !caller_has_view_scope(&caller) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "missing required view scope" })),
        );
    }

    let pid = anvil_projects::ProjectId::new(project_id.clone());
    let art = match state
        .mesh
        .runtime()
        .registry()
        .get_artifact(&pid, &artifact_id)
        .await
    {
        Ok(Some(a)) => a,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({
                    "ok": false,
                    "error": format!("artifact `{artifact_id}` not found on `{project_id}`"),
                })),
            );
        }
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": err.to_string() })),
            );
        }
    };
    if art.is_purged() {
        return (
            StatusCode::GONE,
            Json(json!({
                "ok": false,
                "purged": true,
                "error": "artifact was purged per retention policy",
            })),
        );
    }

    let now = Utc::now();
    let expires_at = now + chrono::Duration::seconds(ARTIFACT_STREAM_TOKEN_TTL_SECS);
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    {
        let mut map = state.artifact_stream_tokens.write().await;
        map.retain(|_, g| g.expires_at > now);
        if map.len() >= ARTIFACT_STREAM_TOKEN_MAX_ENTRIES {
            if let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, g)| g.expires_at)
                .map(|(k, _)| k.clone())
            {
                map.remove(&oldest_key);
            }
        }
        map.insert(
            token.clone(),
            ArtifactStreamTokenGrant {
                project_id: project_id.clone(),
                artifact_id: artifact_id.clone(),
                expires_at,
            },
        );
    }
    let stream_url = format!(
        "{}?stream_token={token}",
        artifact_stream_url(&project_id, &artifact_id)
    );
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "stream_token": token,
            "expires_at": expires_at.to_rfc3339(),
            "stream_url": stream_url,
        })),
    )
}

/// Stream a project artifact over `/v1/artifacts/{project_id}/{artifact_id}/content` with HTTP
/// byte-range (`206 Partial Content`) and `HEAD` support for native iOS `AVURLAsset` and Mobile Web.
///
/// NOTE: Deliberately does NOT mark the artifact as viewed, because `<video preload="metadata">`
/// and `AVPlayer` issue `HEAD` / probe `Range` requests before the operator actually opens playback.
/// Clients call `POST /v1/artifacts/{project_id}/{artifact_id}/viewed` explicitly when opening.
async fn stream_artifact_content_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    Path((project_id, artifact_id)): Path<(String, String)>,
    Query(q): Query<ArtifactContentQuery>,
    method: Method,
    headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(code) = validate_browser_origin_header(&state, &headers) {
        return (code, Json(json!({ "ok": false, "error": "forbidden origin" }))).into_response();
    }

    let authed_by_stream_token = if let Some(tok) = q
        .stream_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        validate_artifact_stream_token(&state, tok, &project_id, &artifact_id).await
    } else {
        false
    };

    if !authed_by_stream_token {
        let caller = match authorize_client(&state, remote, &headers).await {
            Ok(c) => c,
            Err(code) => {
                let msg = if code == StatusCode::FORBIDDEN {
                    "forbidden origin"
                } else {
                    "unauthorized"
                };
                return (code, Json(json!({ "ok": false, "error": msg }))).into_response();
            }
        };
        if !caller_has_view_scope(&caller) {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "ok": false, "error": "missing required view scope" })),
            )
                .into_response();
        }
    }

    let rt = state.mesh.runtime();
    let pid = anvil_projects::ProjectId::new(project_id.clone());
    let artifact = match rt.registry().get_artifact(&pid, &artifact_id).await {
        Ok(Some(a)) => a,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({
                    "ok": false,
                    "error": format!("artifact `{artifact_id}` not found on `{project_id}`"),
                })),
            )
                .into_response();
        }
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": err.to_string() })),
            )
                .into_response();
        }
    };

    if artifact.is_purged() {
        return (
            StatusCode::GONE,
            Json(json!({
                "ok": false,
                "purged": true,
                "error": "artifact was purged per retention policy",
            })),
        )
            .into_response();
    }

    let Ok(resolved_path) = rt
        .artifact_store()
        .resolve_artifact_path(&artifact.storage_rel_path)
    else {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "invalid artifact storage path" })),
        )
            .into_response();
    };
    let Ok(canonical_file) = std::fs::canonicalize(&resolved_path) else {
        return (
            StatusCode::GONE,
            Json(json!({
                "ok": false,
                "purged": true,
                "error": "artifact file is no longer on disk (purged)",
            })),
        )
            .into_response();
    };
    let Ok(canonical_root) = std::fs::canonicalize(rt.artifact_store().root_dir()) else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": "artifact storage root unavailable" })),
        )
            .into_response();
    };
    if !canonical_file.starts_with(&canonical_root) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "artifact path outside storage root" })),
        )
            .into_response();
    }
    if !canonical_file.is_file() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "artifact path is not a file" })),
        )
            .into_response();
    }

    let Ok(file_meta) = tokio::fs::metadata(&canonical_file).await else {
        return (
            StatusCode::GONE,
            Json(json!({
                "ok": false,
                "purged": true,
                "error": "artifact file unreadable",
            })),
        )
            .into_response();
    };
    let total_len = file_meta.len();
    let mime_str = if artifact.mime_type.trim().is_empty() {
        "application/octet-stream".to_string()
    } else {
        artifact.mime_type.clone()
    };
    let content_type_val = HeaderValue::from_str(&mime_str)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    let ext = canonical_file
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("bin")
        .to_ascii_lowercase();
    let fallback_name = sanitize_artifact_download_filename(&artifact.title, &ext);
    let download_name = q
        .download
        .as_deref()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .then(|| fallback_name.clone());

    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(header::CONTENT_TYPE, content_type_val);
    resp_headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    resp_headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=60"),
    );
    apply_v1_artifact_security_headers(
        &mut resp_headers,
        &mime_str,
        &ext,
        download_name,
        &fallback_name,
    );

    if method == Method::HEAD {
        if let Ok(v) = HeaderValue::from_str(&total_len.to_string()) {
            resp_headers.insert(header::CONTENT_LENGTH, v);
        }
        return (StatusCode::OK, resp_headers, Body::empty()).into_response();
    }

    if let Some(raw_range) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        let Some((start, end)) = parse_http_byte_range(raw_range, total_len) else {
            let mut err_headers = HeaderMap::new();
            if let Ok(v) = HeaderValue::from_str(&format!("bytes */{total_len}")) {
                err_headers.insert(header::CONTENT_RANGE, v);
            }
            return (StatusCode::RANGE_NOT_SATISFIABLE, err_headers).into_response();
        };
        let chunk_len = ((end - start) + 1).min(16 * 1024 * 1024);
        let actual_end = start + chunk_len - 1;
        let Ok(mut file) = tokio::fs::File::open(&canonical_file).await else {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": "failed to open artifact file" })),
            )
                .into_response();
        };
        use tokio::io::AsyncSeekExt;
        if file.seek(std::io::SeekFrom::Start(start)).await.is_err() {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": "failed to seek artifact range" })),
            )
                .into_response();
        }
        if let Ok(v) = HeaderValue::from_str(&format!("bytes {start}-{actual_end}/{total_len}")) {
            resp_headers.insert(header::CONTENT_RANGE, v);
        }
        if let Ok(v) = HeaderValue::from_str(&chunk_len.to_string()) {
            resp_headers.insert(header::CONTENT_LENGTH, v);
        }
        let stream = futures_util::stream::try_unfold(
            (file, chunk_len),
            |(mut f, remaining)| async move {
                use tokio::io::AsyncReadExt;
                if remaining == 0 {
                    return Ok(None);
                }
                let to_read = (remaining as usize).min(64 * 1024);
                let mut buf = vec![0u8; to_read];
                match f.read(&mut buf).await {
                    Ok(0) => Ok(None),
                    Ok(n) => {
                        buf.truncate(n);
                        Ok(Some((buf, (f, remaining - n as u64))))
                    }
                    Err(e) => Err(std::io::Error::other(e)),
                }
            },
        );
        return (
            StatusCode::PARTIAL_CONTENT,
            resp_headers,
            Body::from_stream(stream),
        )
            .into_response();
    }

    let Ok(file) = tokio::fs::File::open(&canonical_file).await else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": "failed to open artifact file" })),
        )
            .into_response();
    };
    if let Ok(v) = HeaderValue::from_str(&total_len.to_string()) {
        resp_headers.insert(header::CONTENT_LENGTH, v);
    }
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
    (StatusCode::OK, resp_headers, Body::from_stream(stream)).into_response()
}

async fn list_profiles(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-list-profiles",
        ClientRequest::ListProfiles,
        |p| match p {
            ClientResponsePayload::ProfileCatalog(catalog) => {
                Some(serde_json::to_value(catalog).unwrap_or_else(|_| json!({})))
            }
            _ => None,
        },
    )
    .await
}

async fn list_projects(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-list-projects",
        ClientRequest::ListProjects,
        |p| match p {
            ClientResponsePayload::Projects { projects } => Some(json!({ "projects": projects })),
            _ => None,
        },
    )
    .await
}

#[derive(Deserialize)]
struct UpdateProjectProductSpecHttpBody {
    content: String,
}

#[derive(Deserialize)]
struct StageProductSpecChangesHttpBody {
    #[serde(default)]
    changes: Vec<anvil_protocol::StageProductSpecChangeRequestDto>,
    #[serde(flatten)]
    single: Option<anvil_protocol::StageProductSpecChangeRequestDto>,
}

#[derive(Deserialize)]
struct ResolveProductSpecChangeHttpBody {
    action: anvil_protocol::ProductSpecChangeResolutionAction,
    #[serde(default)]
    edited_markdown: Option<String>,
    #[serde(default)]
    edited_section_heading: Option<String>,
    #[serde(default)]
    edited_mode: Option<anvil_protocol::ProductSpecApplyMode>,
    #[serde(default)]
    note: Option<String>,
}

async fn get_project_product_spec_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-get-project-product-spec",
        ClientRequest::GetProjectProductSpec { project_id },
        |p| match p {
            ClientResponsePayload::Json(v) => Some(v),
            _ => None,
        },
    )
    .await
}

async fn update_project_product_spec_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Json(body): Json<UpdateProjectProductSpecHttpBody>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-update-project-product-spec",
        ClientRequest::UpdateProjectProductSpec {
            project_id,
            content: body.content,
        },
        |p| match p {
            ClientResponsePayload::Json(v) => Some(v),
            _ => None,
        },
    )
    .await
}

async fn stage_project_product_spec_changes_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Json(body): Json<StageProductSpecChangesHttpBody>,
) -> impl IntoResponse {
    let changes = if !body.changes.is_empty() {
        body.changes
    } else if let Some(single) = body.single {
        vec![single]
    } else {
        Vec::new()
    };
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-stage-project-product-spec-changes",
        ClientRequest::StageProductSpecChange {
            project_id,
            changes,
        },
        |p| match p {
            ClientResponsePayload::Json(v) => Some(v),
            _ => None,
        },
    )
    .await
}

async fn resolve_project_product_spec_change_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path((project_id, prompt_id)): Path<(String, String)>,
    Json(body): Json<ResolveProductSpecChangeHttpBody>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-resolve-project-product-spec-change",
        ClientRequest::ResolveProductSpecChange {
            request: anvil_protocol::ResolveProductSpecChangeRequestDto {
                project_id,
                prompt_id,
                action: body.action,
                edited_markdown: body.edited_markdown,
                edited_section_heading: body.edited_section_heading,
                edited_mode: body.edited_mode,
                note: body.note,
            },
        },
        |p| match p {
            ClientResponsePayload::Json(v) => Some(v),
            _ => None,
        },
    )
    .await
}

/// Explicit WebSocket message/frame caps enforced on all daemon WS upgrades (`H11`).
const WS_MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
const WS_MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

async fn ws_upgrade(
    ws: WebSocketUpgrade,
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> impl IntoResponse {
    // C2 / H10: Reject cross-site WebSocket handshakes (CSWSH) when an Origin header fails the
    // strict allowlist, OR when Sec-Fetch-Site indicates a cross-site browser handshake without
    // a valid Bearer token (preventing loopback `Hello` from bypassing Sec-Fetch-Site).
    if let Err(code) = validate_browser_origin_header(&state, &headers) {
        return (
            code,
            Json(json!({ "error": "forbidden WebSocket origin" })),
        )
            .into_response();
    }
    let initial_auth = match authorize_client(&state, remote, &headers).await {
        Ok(c) => Some(c),
        Err(StatusCode::FORBIDDEN) => {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": "forbidden cross-site WebSocket handshake" })),
            )
                .into_response();
        }
        Err(_) => {
            if headers.get(axum::http::header::ORIGIN).is_none()
                && is_cross_site_fetch_metadata(&headers)
            {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({ "error": "forbidden cross-site WebSocket handshake" })),
                )
                    .into_response();
            }
            None
        }
    };
    // Allow upgrade even if token will be presented in the first `Hello` frame,
    // or enforce immediately when no loopback/header auth is present on non-Hello frames.
    ws.max_message_size(WS_MAX_MESSAGE_BYTES)
        .max_frame_size(WS_MAX_FRAME_BYTES)
        .on_upgrade(move |socket| handle_ws(socket, state, remote, initial_auth))
        .into_response()
}

#[derive(Debug, Clone)]
struct WsSubscription {
    topics: Vec<SubscriptionTopic>,
    destination: Option<String>,
    min_seq: u64,
}

async fn send_ws_frame_bounded(
    out_tx: &mpsc::Sender<DaemonWireFrame>,
    frame: DaemonWireFrame,
) -> bool {
    tokio::time::timeout(crate::uds::SLOW_CONSUMER_SEND_TIMEOUT, out_tx.send(frame))
        .await
        .map_or(false, |r| r.is_ok())
}

async fn handle_ws(
    socket: WebSocket,
    state: Arc<HttpState>,
    remote: SocketAddr,
    mut caller: Option<AuthenticatedCaller>,
) {
    use futures_util::{SinkExt, StreamExt};

    let mut sub_rx = state.mesh.runtime().subscribe();
    let mut active_sub: Option<WsSubscription> = None;
    let (out_tx, mut out_rx) =
        mpsc::channel::<DaemonWireFrame>(crate::uds::outbound_wire_queue_cap());
    let (pong_tx, mut pong_rx) = mpsc::channel::<axum::body::Bytes>(16);
    let session_id = format!("ws-{}", uuid::Uuid::new_v4().simple());
    let (disconnect_tx, mut disconnect_rx) = tokio::sync::oneshot::channel::<()>();
    let mut disconnect_tx_opt = Some(disconnect_tx);
    let mut session_registered = false;

    let (mut ws_sink, mut ws_stream) = socket.split();
    let writer_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                maybe_pong = pong_rx.recv() => {
                    match maybe_pong {
                        Some(payload) => {
                            if tokio::time::timeout(
                                crate::uds::SLOW_CONSUMER_SEND_TIMEOUT,
                                ws_sink.send(Message::Pong(payload)),
                            )
                            .await
                            .map_or(true, |r| r.is_err())
                            {
                                break;
                            }
                        }
                        None => break,
                    }
                }
                maybe_frame = out_rx.recv() => {
                    match maybe_frame {
                        Some(frame) => {
                            let Ok(text) = serde_json::to_string(&frame) else { break; };
                            if tokio::time::timeout(
                                crate::uds::SLOW_CONSUMER_SEND_TIMEOUT,
                                ws_sink.send(Message::Text(text.into())),
                            )
                            .await
                            .map_or(true, |r| r.is_err())
                            {
                                break;
                            }
                        }
                        None => {
                            let _ = tokio::time::timeout(
                                std::time::Duration::from_secs(2),
                                ws_sink.send(Message::Close(None)),
                            )
                            .await;
                            break;
                        }
                    }
                }
            }
        }
    });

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
            // A failed writer drops both receivers even if the client keeps
            // its read side idle forever.
            _ = out_tx.closed() => break,
            _ = &mut disconnect_rx => {
                break;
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
                                match out_tx.try_send(DaemonWireFrame::Event { envelope: env }) {
                                    Ok(()) => {}
                                    Err(mpsc::error::TrySendError::Full(_)) => {
                                        tracing::warn!(
                                            session_id = %session_id,
                                            remote = %remote,
                                            "disconnecting slow WS subscriber (outbound queue full)"
                                        );
                                        break;
                                    }
                                    Err(mpsc::error::TrySendError::Closed(_)) => break,
                                }
                            }
                        }
                    }
                    // ANV-08: Automatically backfill lagged durable events from SQLite.
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        if let Some(sub) = &mut active_sub {
                            match crate::uds::backfill_lagged_events(
                                state.mesh.runtime(),
                                &sub.topics,
                                sub.destination.as_deref(),
                                sub.min_seq,
                                &out_tx,
                            )
                            .await
                            {
                                Ok(new_seq) => sub.min_seq = new_seq,
                                Err(err) => {
                                    tracing::warn!(
                                        ?err, session_id = %session_id,
                                        remote = %remote,
                                        "disconnecting WS subscriber after incomplete backfill"
                                    );
                                    break;
                                }
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = ws_stream.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        let frame: ClientRequestFrame = match serde_json::from_str(&text) {
                            Ok(f) => f,
                            Err(err) => {
                                if !send_ws_frame_bounded(
                                    &out_tx,
                                    DaemonWireFrame::err(
                                        "parse-error",
                                        WireError::new(WireErrorCode::InvalidRequest, format!("invalid frame: {err}")),
                                    ),
                                )
                                .await
                                {
                                    break;
                                }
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
                                        .is_some_and(|expected| constant_time_eq_str(expected, tok))
                                    {
                                        caller = Some(AuthenticatedCaller {
                                            scopes: AuthScope::full_admin(),
                                            device_id: None,
                                            device_label: client.client_id.clone(),
                                            surface: client.surface.clone(),
                                            auth_kind: "admin",
                                        });
                                    } else {
                                        let store = Arc::clone(state.mesh.runtime().store());
                                        let tok_owned = tok.to_string();
                                        let verified = tokio::task::spawn_blocking(move || {
                                            store.verify_device_token(&tok_owned)
                                        })
                                        .await
                                        .ok()
                                        .and_then(|r| r.ok())
                                        .flatten();
                                        if let Some(device) = verified {
                                            caller = Some(AuthenticatedCaller {
                                                scopes: device.scopes,
                                                device_id: Some(device.device_id),
                                                device_label: device.label,
                                                surface: device.surface,
                                                auth_kind: "paired_device",
                                            });
                                        }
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
                                if !send_ws_frame_bounded(
                                    &out_tx,
                                    DaemonWireFrame::err(
                                        frame.request_id,
                                        WireError::new(WireErrorCode::Unauthorized, "missing or invalid device bearer token"),
                                    ),
                                )
                                .await
                                {
                                    break;
                                }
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
                            if !send_ws_frame_bounded(&out_tx, ack).await {
                                break;
                            }
                            continue;
                        }

                        let Some(ref c) = caller else {
                            if !send_ws_frame_bounded(
                                &out_tx,
                                DaemonWireFrame::err(
                                    frame.request_id,
                                    WireError::new(WireErrorCode::Unauthorized, "unauthorized: send Hello with valid token or Authorization header"),
                                ),
                            )
                            .await
                            {
                                break;
                            }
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
                                let Ok(last_seq) = crate::uds::stream_paginated_replay(
                                    state.mesh.runtime(),
                                    &resolved,
                                    destination.as_deref(),
                                    after_seq,
                                    &out_tx,
                                )
                                .await
                                else {
                                    tracing::warn!(
                                        session_id = %session_id,
                                        remote = %remote,
                                        "disconnecting WS subscriber after incomplete replay"
                                    );
                                    break;
                                };
                                active_sub = Some(WsSubscription {
                                    topics: resolved,
                                    destination,
                                    min_seq: last_seq,
                                });
                            }
                            ClientRequest::Unsubscribe => {
                                active_sub = None;
                                if !send_ws_frame_bounded(
                                    &out_tx,
                                    DaemonWireFrame::ok(
                                        frame.request_id,
                                        ClientResponsePayload::Ack {
                                            message: "unsubscribed".to_string(),
                                        },
                                    ),
                                )
                                .await
                                {
                                    break;
                                }
                            }
                            _ => {
                                let is_claim =
                                    matches!(frame.request, ClientRequest::ClaimPairingCode { .. });
                                if is_claim && !check_pair_ip_rate_limit(&state, remote.ip()) {
                                    if !send_ws_frame_bounded(
                                        &out_tx,
                                        DaemonWireFrame::err(
                                            frame.request_id,
                                            WireError::new(
                                                WireErrorCode::RateLimited,
                                                "too many failed pairing attempts; try again later",
                                            ),
                                        ),
                                    )
                                    .await
                                    {
                                        break;
                                    }
                                    continue;
                                }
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
                                let caller_bucket = format!("ip:{}", remote.ip());
                                let resp = state
                                    .mesh
                                    .execute_or_forward_with_scopes_and_caller(
                                        frame,
                                        &live_scopes,
                                        c.device_id.as_deref(),
                                        Some(caller_bucket.as_str()),
                                    )
                                    .await;
                                if is_claim {
                                    let ok = matches!(
                                        &resp,
                                        DaemonWireFrame::Response { ok: true, .. }
                                    );
                                    record_pair_ip_outcome(&state, remote.ip(), ok);
                                }
                                if !send_ws_frame_bounded(&out_tx, resp).await {
                                    break;
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Ping(p))) => {
                        if pong_tx.try_send(p).is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(err)) => {
                        tracing::debug!(
                            session_id = %session_id,
                            remote = %remote,
                            error = %err,
                            "closing WS session after transport error"
                        );
                        break;
                    }
                    _ => {}
                }
            }
        }
    }
    drop(out_tx);
    // Closing the biased pong branch first would discard already queued replay
    // pages. Let the writer drain them within the same bounded deadline.
    if session_registered {
        state.mesh.runtime().unregister_active_session(&session_id);
    }
    crate::uds::finish_writer(writer_task).await;
    drop(pong_tx);
}

// --- Symmetric Peer Mesh Routes (`/v1/peer/*`) ---

/// Reject un-fenced, stale-term, or obsolete-leader mutating peer execution RPCs (`C7` / `AA-003` / `M1`).
///
/// Strictly fails closed and returns the verified `(caller_term, caller_id)` so upgraded streams
/// (such as `/v1/peer/ops/ws`) can continue re-verifying fencing post-upgrade.
fn authorize_leader_fencing(
    state: &HttpState,
    headers: &HeaderMap,
) -> Result<(u64, String), (StatusCode, String)> {
    let caller_term = headers
        .get(crate::peer_mesh::LEADER_TERM_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&t| t > 0);
    let caller_id = headers
        .get(crate::peer_mesh::LEADER_ID_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let (Some(ct), Some(cid)) = (caller_term, caller_id) else {
        return Err((
            StatusCode::CONFLICT,
            "fenced mutating RPC: missing required x-anvil-leader-term or x-anvil-leader-id header"
                .to_string(),
        ));
    };

    crate::remote_ops::verify_leader_fencing_for_runtime(state.mesh.runtime(), ct, cid)
        .map_err(|msg| (StatusCode::CONFLICT, msg))?;
    Ok((ct, cid.to_string()))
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
        // C8: Persist dynamically announced peer URL immediately before awaiting health probe,
        // then update if `resolve_effective_peer_addr` resolves a better reachable fallback.
        state.mesh.runtime().record_persisted_peer_endpoint(
            &peer_id,
            &peer_label,
            &peer_addr,
            peer_platform.is_worker_only(),
            peer_platform.is_sandbox(),
        );
        let effective_addr = state
            .mesh
            .resolve_effective_peer_addr(&peer_id, &peer_addr)
            .await;
        if effective_addr != peer_addr.trim().trim_end_matches('/') {
            state.mesh.runtime().record_persisted_peer_endpoint(
                &peer_id,
                &peer_label,
                &effective_addr,
                peer_platform.is_worker_only(),
                peer_platform.is_sandbox(),
            );
        }
        state.mesh.clear_missed_heartbeats(&effective_addr).await;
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
    state.mesh.runtime().refresh_workspace_host_statuses().await;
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
    let previous = state.mesh.runtime().leadership().peers_snapshot();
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
    if resp.accepted {
        let current = state.mesh.runtime().leadership().peers_snapshot();
        let previous_leader_addr = previous
            .iter()
            .find(|p| p.node_id.as_str() == leader_id)
            .map(|p| p.advertise_addr.clone());
        for peer in previous {
            if !current.iter().any(|p| p.node_id == peer.node_id) {
                if let Err(e) = state
                    .mesh
                    .forget_remote(peer.node_id.as_str(), &peer.advertise_addr)
                    .await
                {
                    tracing::warn!(%e,"failed to forget removed peer");
                }
            }
        }
        // Never block the heartbeat response on network discovery. The relay reconnects
        // independently, and the replication loop probes fallback addresses when necessary.
        let effective_leader_addr = if previous_leader_addr
            .as_deref()
            .is_some_and(|a| a != leader_addr)
        {
            state
                .mesh
                .remember_reachable_peer_addr(&leader_id, &leader_addr)
                .await;
            leader_addr
        } else {
            state
                .mesh
                .resolve_reachable_peer_addr(Some(&leader_id), &leader_addr)
                .await
        };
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
    }
    if role_changed {
        // H2: Same-node dual-leader / stale-takeover term bumps keep this node as continuous
        // Leader; skip destructive takeover reconciliation while still emitting `LeadershipChanged`.
        let same_node_leader_bump = was_leader && is_now_leader;
        state
            .mesh
            .runtime()
            .notify_leadership_changed_with_options(!same_node_leader_bump)
            .await;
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
) -> axum::response::Response {
    if let Err(code) = authorize_peer(&state, &headers) {
        return (code, Json(json!({ "error": "unauthorized peer" }))).into_response();
    }
    let rt = state.mesh.runtime();
    let state_epoch = rt.state_epoch();
    let store = Arc::clone(rt.store());
    let after_seq = q.after_seq;
    let limit = q.limit;
    // L1: Query head_cursor, event_term_at_seq, min_event_seq, and all_events_after together
    // inside one `spawn_blocking` closure and propagate any DB error as HTTP 500 rather than
    // swallowing errors with `.ok().flatten()`.
    let db_res = tokio::task::spawn_blocking(move || -> anvil_runtime::Result<_> {
        let head_cursor = store.head_cursor()?;
        let term_at_after_seq = store.event_term_at_seq(after_seq)?;
        let min_retained_seq = store.min_event_seq()?.unwrap_or(0);
        let events = store.all_events_after(after_seq, limit)?;
        Ok((head_cursor, term_at_after_seq, min_retained_seq, events))
    })
    .await;
    let (head_cursor, term_at_after_seq, min_retained_seq, events) = match db_res {
        Ok(Ok(tuple)) => tuple,
        Ok(Err(err)) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "event replication worker aborted" })),
            )
                .into_response();
        }
    };
    let state_epoch_after = rt.state_epoch();
    let epoch_changed_during_read = state_epoch_after != state_epoch;
    let term_diverged = q.after_seq > 0
        && q.after_seq_term
            .is_some_and(|ft| term_at_after_seq.is_some_and(|lt| lt != ft));
    let pruned_below_cursor =
        q.after_seq > 0 && min_retained_seq > 1 && q.after_seq < min_retained_seq;
    let snapshot_required = q.after_seq > head_cursor.seq
        || pruned_below_cursor
        || epoch_changed_during_read
        || q.state_epoch.is_some_and(|e| e != state_epoch_after)
        || term_diverged;
    let chat_activities = rt.active_chat_activities();
    let last_seq = events.last().map(|e| e.cursor.seq).unwrap_or(q.after_seq);
    let has_more = !events.is_empty() && last_seq < head_cursor.seq;
    let body = PeerEventsResponse {
        term: rt.leadership().current_term(),
        leader_id: rt.identity().node_id.clone(),
        events,
        head_cursor,
        snapshot_required,
        state_epoch: state_epoch_after,
        chat_activities,
        term_at_after_seq,
        term_diverged,
        has_more,
    };
    (StatusCode::OK, Json(body)).into_response()
}

async fn peer_snapshot(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
) -> axum::response::Response {
    if let Err(code) = authorize_peer(&state, &headers) {
        return (code, Json(json!({ "error": "unauthorized peer" }))).into_response();
    }
    let wants_gzip = headers
        .get(axum::http::header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.to_ascii_lowercase().contains("gzip"));
    match state.mesh.runtime().export_snapshot().await {
        Ok(snap) if wants_gzip => {
            let encoded = tokio::task::spawn_blocking(move || -> std::result::Result<Vec<u8>, String> {
                use flate2::Compression;
                use flate2::write::GzEncoder;
                use std::io::Write;
                let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
                serde_json::to_writer(&mut enc, &snap)
                    .map_err(|e| format!("serialize snapshot: {e}"))?;
                enc.flush().map_err(|e| format!("flush gzip snapshot: {e}"))?;
                enc.finish().map_err(|e| format!("finish gzip snapshot: {e}"))
            })
            .await;
            match encoded {
                Ok(Ok(bytes)) => {
                    let mut resp_headers = HeaderMap::new();
                    resp_headers.insert(
                        axum::http::header::CONTENT_TYPE,
                        HeaderValue::from_static("application/json"),
                    );
                    resp_headers.insert(
                        axum::http::header::CONTENT_ENCODING,
                        HeaderValue::from_static("gzip"),
                    );
                    (StatusCode::OK, resp_headers, Body::from(bytes)).into_response()
                }
                Ok(Err(err)) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": err })),
                )
                    .into_response(),
                Err(err) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": format!("snapshot compression task failed: {err}") })),
                )
                    .into_response(),
            }
        }
        Ok(snap) => (StatusCode::OK, Json(snap)).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn peer_forward(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    Json(req): Json<PeerForwardRequest>,
) -> impl IntoResponse {
    // C1: Peer authentication MUST succeed before trusting forwarded `caller_scopes` or device ID.
    if let Err(code) = authorize_peer(&state, &headers) {
        return (code, Json(json!({ "error": "unauthorized peer" })));
    }
    let rt = state.mesh.runtime();
    let scopes = if req.caller_scopes.is_empty() {
        vec![AuthScope::View]
    } else {
        AuthScope::normalize_list(req.caller_scopes)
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
    // M11 / wi-68 M2: Delegate peer HTTP drain gating to the centralized `WorkerRegistry`
    // workload admission policy (matching local registry checks and preserving cooperative
    // `DispatchMode::Steer` strictly on adapters that support mid-turn steering).
    let admission_target = match &req {
        PeerWorkerRpcRequest::Dispatch { harness, mode, .. } => Some((
            *harness,
            anvil_workers::WorkloadAdmissionKind::Dispatch(*mode),
        )),
        PeerWorkerRpcRequest::RunEphemeralSpecialist { harness, .. } => Some((
            *harness,
            anvil_workers::WorkloadAdmissionKind::RunEphemeralSpecialist,
        )),
        PeerWorkerRpcRequest::EnsureManagedThread { harness, .. } => Some((
            *harness,
            anvil_workers::WorkloadAdmissionKind::EnsureManagedThread,
        )),
        PeerWorkerRpcRequest::ConsultSideThread { harness, .. } => Some((
            *harness,
            anvil_workers::WorkloadAdmissionKind::ConsultSideThread,
        )),
        _ => None,
    };
    if let Some((harness, kind)) = admission_target
        && let Err(reason) = state
            .mesh
            .runtime()
            .workers()
            .check_peer_drain_admission(harness, kind, state.mesh.updater().is_draining())
            .await
    {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "ok": false,
                "error": reason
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
    ws.max_message_size(WS_MAX_MESSAGE_BYTES)
        .max_frame_size(WS_MAX_FRAME_BYTES)
        .on_upgrade(move |socket| serve_peer_worker_events_ws(rt, socket))
}

async fn peer_ops_ws(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return code.into_response();
    }
    let (caller_term, caller_leader_id) = match authorize_leader_fencing(&state, &headers) {
        Ok(pair) => pair,
        Err((code, _)) => return code.into_response(),
    };
    // M2: Block new remote ops executions while this peer is draining for an update.
    if state.mesh.updater().is_draining()
        || state.mesh.runtime().workers().is_draining_for_update()
    {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "ok": false,
                "error": "peer is draining for update; ops execution deferred until restart completes"
            })),
        )
            .into_response();
    }
    let rt = state.mesh.runtime().clone();
    let has_token = state.mesh.cluster_token().is_some();
    ws.max_message_size(WS_MAX_MESSAGE_BYTES)
        .max_frame_size(WS_MAX_FRAME_BYTES)
        .on_upgrade(move |socket| {
            serve_peer_ops_exec_ws(rt, has_token, caller_term, caller_leader_id, socket)
        })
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
    ws.max_message_size(WS_MAX_MESSAGE_BYTES)
        .max_frame_size(WS_MAX_FRAME_BYTES)
        .on_upgrade(move |socket| serve_peer_ops_events_ws(rt, socket))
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
    let mut resp = state.mesh.runtime().browser().handle_local_rpc(req).await;
    if let anvil_protocol::PeerBrowserRpcResponse::HarnessLoginStatus(ref mut status) = resp
        && (status.verified || status.credentials_present)
    {
        let probed = state.mesh.runtime().refresh_local_platform_capabilities().await;
        status.ready_harnesses = probed.ready_harnesses;
    }
    (
        StatusCode::OK,
        Json(serde_json::to_value(resp).unwrap_or_else(|_| json!({}))),
    )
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
    request: ClientRequest,
) -> (StatusCode, Json<Value>) {
    let req_id = format!("http-brw-{}", uuid::Uuid::new_v4().simple());
    dispatch_http_rpc(state, remote, headers, &req_id, request, |payload| {
        Some(serde_json::to_value(payload).unwrap_or_else(|_| json!({})))
    })
    .await
}

async fn list_browser_handoffs(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> impl IntoResponse {
    call_browser_rpc_for_client(&state, remote, &headers, ClientRequest::ListBrowserHandoffs).await
}

async fn browser_handoff_frame(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> impl IntoResponse {
    call_browser_rpc_for_client(
        &state,
        remote,
        &headers,
        ClientRequest::CaptureBrowserHandoffFrame { session_id: id },
    )
    .await
}

async fn browser_handoff_input(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<BrowserHandoffInput>,
) -> impl IntoResponse {
    call_browser_rpc_for_client(
        &state,
        remote,
        &headers,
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
    Json(body): Json<RelayOAuthBody>,
) -> impl IntoResponse {
    call_browser_rpc_for_client(
        &state,
        remote,
        &headers,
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
    body: Option<Json<CompleteHandoffBody>>,
) -> impl IntoResponse {
    call_browser_rpc_for_client(
        &state,
        remote,
        &headers,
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
) -> impl IntoResponse {
    call_browser_rpc_for_client(
        &state,
        remote,
        &headers,
        ClientRequest::CloseBrowserHandoff { session_id: id },
    )
    .await
}

async fn start_harness_login_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(request): Json<StartHarnessLoginRequest>,
) -> impl IntoResponse {
    call_browser_rpc_for_client(
        &state,
        remote,
        &headers,
        ClientRequest::StartHarnessLogin { request },
    )
    .await
}

async fn browser_handoff_verify_auth(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> impl IntoResponse {
    call_browser_rpc_for_client(
        &state,
        remote,
        &headers,
        ClientRequest::VerifyBrowserHandoffAuth { session_id: id },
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

async fn peer_checkpoint_refs(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    Json((project_id, path, op)): Json<(String, String, anvil_workers::workspace::CheckpointRefs)>,
) -> impl IntoResponse {
    if let Err(code) = authorize_peer(&state, &headers) {
        return (
            code,
            Json(json!({ "ok": false, "error": "unauthorized peer" })),
        );
    }
    if let Err((code, msg)) = authorize_leader_fencing(&state, &headers) {
        return (code, Json(json!({ "ok": false, "error": msg })));
    }
    let resolved = match resolve_peer_repo_path(&state, &project_id, Some(path.as_str())) {
        Ok(p) => p,
        Err(err) => {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "ok": false, "error": err })),
            );
        }
    };
    match anvil_workers::workspace::manage_checkpoint_refs(&resolved, op).await {
        Ok(ok) => (StatusCode::OK, Json(json!(ok))),
        Err(e) => (StatusCode::CONFLICT, Json(json!({"error": e.to_string()}))),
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
    if let Err((code, msg)) = authorize_leader_fencing(&state, &headers) {
        return (code, Json(json!({ "ok": false, "error": msg })));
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
    match tokio::task::spawn_blocking(move || anvil_workers::inspect_local_fs_tree(&req)).await {
        Ok(resp) => (
            StatusCode::OK,
            Json(serde_json::to_value(resp).unwrap_or_else(|_| json!({}))),
        ),
        Err(err) => {
            let body = PeerFsTreeResponse {
                ok: false,
                resolved_path: String::new(),
                active_workspace_path: String::new(),
                entries: Vec::new(),
                worktrees: Vec::new(),
                fingerprint: std::collections::BTreeMap::new(),
                error: Some(format!("fs tree inspection panicked: {err}")),
            };
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::to_value(body).unwrap_or_else(|_| json!({}))),
            )
        }
    }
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
    match tokio::task::spawn_blocking(move || anvil_workers::inspect_local_fs_diff(&req)).await {
        Ok(resp) => (
            StatusCode::OK,
            Json(serde_json::to_value(resp).unwrap_or_else(|_| json!({}))),
        ),
        Err(err) => {
            let body = PeerFsDiffResponse {
                ok: false,
                diff: None,
                error: Some(format!("fs diff inspection panicked: {err}")),
            };
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::to_value(body).unwrap_or_else(|_| json!({}))),
            )
        }
    }
}

async fn get_cluster_doctor(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-cluster-doctor",
        ClientRequest::GetClusterDoctor,
        |p| match p {
            ClientResponsePayload::ClusterDoctor(report) => {
                Some(serde_json::to_value(report).unwrap_or_else(|_| json!({})))
            }
            _ => None,
        },
    )
    .await
}

#[derive(Debug, Deserialize, Default)]
struct QuotasQuery {
    #[serde(default)]
    refresh: bool,
}

async fn inspect_quotas(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<QuotasQuery>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-inspect-quotas",
        ClientRequest::InspectSubscriptionQuotas { refresh: q.refresh },
        |p| match p {
            ClientResponsePayload::SubscriptionQuotas(snap) => {
                Some(serde_json::to_value(snap).unwrap_or_else(|_| json!({})))
            }
            _ => None,
        },
    )
    .await
}

#[derive(Debug, Deserialize, Default)]
struct ResourcesQuery {
    #[serde(default)]
    node: Option<String>,
}

async fn inspect_resources(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<ResourcesQuery>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-inspect-resources",
        ClientRequest::InspectNodeResources {
            target_node: q.node,
        },
        |p| match p {
            ClientResponsePayload::NodeResources(snap) => {
                Some(serde_json::to_value(snap).unwrap_or_else(|_| json!({})))
            }
            _ => None,
        },
    )
    .await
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
}

async fn get_goals_overview(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<DaysQuery>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-goals-overview",
        ClientRequest::GetGoalDirectorOverview {
            days: q.days.unwrap_or(7),
        },
        |p| match p {
            ClientResponsePayload::GoalDirectorOverview(ov) => {
                Some(serde_json::to_value(ov).unwrap_or_else(|_| json!({})))
            }
            _ => None,
        },
    )
    .await
}

async fn upsert_goal_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(goal): Json<anvil_protocol::GlobalGoalDto>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-upsert-goal",
        ClientRequest::UpsertGlobalGoal { goal },
        |p| match p {
            ClientResponsePayload::GlobalGoal { goal } => {
                Some(serde_json::to_value(goal).unwrap_or_else(|_| json!({})))
            }
            _ => None,
        },
    )
    .await
}

async fn update_goal_config_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(cfg): Json<anvil_protocol::GoalDirectorConfigDto>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-update-goal-config",
        ClientRequest::UpdateGoalDirectorConfig { config: cfg },
        |p| match p {
            ClientResponsePayload::GoalDirectorConfig(saved) => {
                Some(serde_json::to_value(saved).unwrap_or_else(|_| json!({})))
            }
            _ => None,
        },
    )
    .await
}

async fn get_model_expertise_kb_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-get-model-kb",
        ClientRequest::GetModelExpertiseKb,
        |p| match p {
            ClientResponsePayload::ModelExpertiseKb(kb) => {
                Some(serde_json::to_value(kb).unwrap_or_else(|_| json!({})))
            }
            _ => None,
        },
    )
    .await
}

async fn update_model_expertise_kb_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(kb): Json<anvil_protocol::ModelExpertiseKbDto>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-update-model-kb",
        ClientRequest::UpdateModelExpertiseKb { kb },
        |p| match p {
            ClientResponsePayload::ModelExpertiseKb(saved) => {
                Some(serde_json::to_value(saved).unwrap_or_else(|_| json!({})))
            }
            _ => None,
        },
    )
    .await
}

async fn list_quota_drains_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-list-quota-drains",
        ClientRequest::ListQuotaDrains,
        |p| match p {
            ClientResponsePayload::QuotaDrains { drains } => Some(json!({ "drains": drains })),
            _ => None,
        },
    )
    .await
}

async fn upsert_quota_drain_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(drain): Json<anvil_protocol::QuotaDrainCampaignDto>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-upsert-quota-drain",
        ClientRequest::UpsertQuotaDrain { drain },
        |p| match p {
            ClientResponsePayload::QuotaDrain { drain } => {
                Some(serde_json::to_value(drain).unwrap_or_else(|_| json!({})))
            }
            _ => None,
        },
    )
    .await
}

async fn ingest_quota_reset_notice_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(request): Json<anvil_protocol::QuotaResetNoticeIngestRequestDto>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-ingest-quota-reset",
        ClientRequest::IngestQuotaResetNotice { request },
        |p| match p {
            ClientResponsePayload::QuotaDrain { drain } => {
                Some(serde_json::to_value(drain).unwrap_or_else(|_| json!({})))
            }
            _ => None,
        },
    )
    .await
}

#[derive(Debug, Deserialize, Default)]
struct CancelQuotaDrainBody {
    #[serde(default)]
    reason: Option<String>,
}

async fn cancel_quota_drain_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(drain_id): Path<String>,
    body: Option<Json<CancelQuotaDrainBody>>,
) -> impl IntoResponse {
    let reason = body.and_then(|Json(b)| b.reason);
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-cancel-quota-drain",
        ClientRequest::CancelQuotaDrain { drain_id, reason },
        |p| match p {
            ClientResponsePayload::QuotaDrain { drain } => {
                Some(serde_json::to_value(drain).unwrap_or_else(|_| json!({})))
            }
            _ => None,
        },
    )
    .await
}

async fn delete_quota_drain_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(drain_id): Path<String>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-delete-quota-drain",
        ClientRequest::DeleteQuotaDrain { drain_id },
        |p| match p {
            ClientResponsePayload::Ack { message } => Some(json!({ "ok": true, "message": message })),
            _ => None,
        },
    )
    .await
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
    Json(body): Json<SweepBody>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-goal-sweep",
        ClientRequest::TriggerGoalDirectorSweep {
            reason: body.reason,
            force: body.force,
        },
        |p| match p {
            ClientResponsePayload::Json(v) => Some(v),
            _ => None,
        },
    )
    .await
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
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(body): Json<VetoBody>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-veto-goal-dispatch",
        ClientRequest::VetoGoalDispatch {
            dispatch_id: id,
            reason: body.reason,
        },
        |p| match p {
            ClientResponsePayload::GoalDispatch(d) => {
                Some(serde_json::to_value(d).unwrap_or_else(|_| json!({})))
            }
            _ => None,
        },
    )
    .await
}

async fn execute_goal_dispatch_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-run-goal-dispatch",
        ClientRequest::ExecuteGoalDispatchNow { dispatch_id: id },
        |p| match p {
            ClientResponsePayload::GoalDispatch(d) => {
                Some(serde_json::to_value(d).unwrap_or_else(|_| json!({})))
            }
            _ => None,
        },
    )
    .await
}

async fn get_daily_usage_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<DaysQuery>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-daily-usage",
        ClientRequest::GetDailyUsageAnalytics {
            days: q.days.unwrap_or(7),
        },
        |p| match p {
            ClientResponsePayload::DailyUsageAnalytics(analytics) => {
                Some(serde_json::to_value(analytics).unwrap_or_else(|_| json!({})))
            }
            _ => None,
        },
    )
    .await
}

async fn get_cluster_update_status_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-cluster-update-status",
        ClientRequest::GetClusterUpdateStatus,
        |p| match p {
            ClientResponsePayload::ClusterUpdateStatus(status) => {
                Some(serde_json::to_value(status).unwrap_or_else(|_| json!({})))
            }
            _ => None,
        },
    )
    .await
}

async fn update_cluster_update_policy_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(patch): Json<ClusterUpdatePolicyPatch>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-cluster-update-policy",
        ClientRequest::UpdateClusterUpdatePolicy { patch },
        |p| match p {
            ClientResponsePayload::ClusterUpdatePolicy(policy) => {
                Some(serde_json::to_value(policy).unwrap_or_else(|_| json!({})))
            }
            _ => None,
        },
    )
    .await
}

async fn trigger_cluster_update_rollout_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(request): Json<ClusterUpdateRolloutRequest>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-cluster-update-rollout",
        ClientRequest::TriggerClusterUpdateRollout { request },
        |p| match p {
            ClientResponsePayload::ClusterUpdateRollout(res) => {
                Some(serde_json::to_value(res).unwrap_or_else(|_| json!({})))
            }
            _ => None,
        },
    )
    .await
}

async fn rollback_peer_update_http(
    State(state): State<Arc<HttpState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(request): Json<ClusterUpdateRollbackRequest>,
) -> impl IntoResponse {
    dispatch_http_rpc(
        &state,
        remote,
        &headers,
        "http-cluster-update-rollback",
        ClientRequest::RollbackPeerUpdate { request },
        |p| match p {
            ClientResponsePayload::ClusterUpdateRollback(res) => {
                Some(serde_json::to_value(res).unwrap_or_else(|_| json!({})))
            }
            _ => None,
        },
    )
    .await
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
    if let Err((code, msg)) = authorize_leader_fencing(&state, &headers) {
        return (
            code,
            Json(json!({
                "accepted": false,
                "status": "fenced",
                "detail": msg,
                "error": msg
            })),
        );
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
    if let Err((code, msg)) = authorize_leader_fencing(&state, &headers) {
        return (
            code,
            Json(json!({
                "accepted": false,
                "status": "fenced",
                "detail": msg,
                "error": msg
            })),
        );
    }
    let resp = state.mesh.updater().handle_peer_rollback(req).await;
    (
        StatusCode::OK,
        Json(serde_json::to_value(resp).unwrap_or_else(|_| json!({}))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cors_origin_allows_valid_loopback_ports_and_rejects_domain_suffix_bypass() {
        let ok = |s: &str| is_allowed_cors_origin(&HeaderValue::from_str(s).unwrap(), None);
        assert!(ok("http://localhost"));
        assert!(ok("http://localhost:4177"));
        assert!(ok("http://127.0.0.1:4180"));
        assert!(ok("http://[::1]:4180"));
        assert!(ok("https://localhost:8443"));
        assert!(ok("tauri://localhost"));

        // Must reject crafted origins using localhost prefix with evil suffix or invalid port.
        assert!(!ok("http://localhost:80.evil.com"));
        assert!(!ok("http://127.0.0.1:4180.attacker.test"));
        assert!(!ok("http://[::1]:80/path"));
        assert!(!ok("http://localhost:"));
        assert!(!ok("http://localhost:99999"));
        assert!(!ok("https://evil.example"));
    }

    #[tokio::test]
    async fn l5_health_returns_minimal_payload_to_unauth_non_loopback_and_full_to_loopback_or_auth() {
        let rt = anvil_runtime::AnvilRuntime::start(anvil_runtime::AnvilRuntimeConfig {
            enable_live_llm: false,
            ..Default::default()
        })
        .await
        .expect("runtime");
        let updater = crate::peer_update::PeerUpdateManager::new(
            rt.clone(),
            Some("cluster-tok".into()),
            None,
            None,
            true,
        );
        let mesh = PeerMeshManager::new(
            rt.clone(),
            updater,
            Some("cluster-tok".into()),
            Duration::from_secs(1),
            Duration::from_secs(5),
            Duration::from_secs(1),
            Duration::from_secs(60),
        );
        let state = Arc::new(HttpState {
            mesh,
            admin_token: Some("admin-tok".into()),
            auth_mode: DaemonAuthMode::Paired,
            allow_unauthenticated_loopback: true,
            pair_failures: Arc::new(Mutex::new(HashMap::new())),
            artifact_stream_tokens: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
        });

        let remote_lan = SocketAddr::from(([192, 168, 1, 99], 54321));
        let remote_loopback = SocketAddr::from(([127, 0, 0, 1], 54321));

        // 1. Unauthenticated non-loopback caller gets minimal liveness JSON only.
        let Json(minimal) = health(
            State(Arc::clone(&state)),
            ConnectInfo(remote_lan),
            HeaderMap::new(),
        )
        .await;
        assert_eq!(minimal["ok"], true);
        assert_eq!(minimal["service"], "anvil-agentd");
        assert!(minimal.get("node").is_none());
        assert!(minimal.get("llm_model").is_none());
        assert!(minimal.get("mesh_ip").is_none());

        // 2. Authenticated non-loopback caller gets full diagnostics.
        let mut auth_headers = HeaderMap::new();
        auth_headers.insert(
            axum::http::header::AUTHORIZATION,
            HeaderValue::from_static("Bearer admin-tok"),
        );
        let Json(authed) = health(
            State(Arc::clone(&state)),
            ConnectInfo(remote_lan),
            auth_headers,
        )
        .await;
        assert!(authed.get("node").is_some());
        assert!(authed.get("llm_model").is_some());

        // 3. Loopback caller gets full diagnostics.
        let Json(local) = health(
            State(Arc::clone(&state)),
            ConnectInfo(remote_loopback),
            HeaderMap::new(),
        )
        .await;
        assert!(local.get("node").is_some());
        assert!(local.get("llm_model").is_some());

        rt.shutdown().await;
    }

    #[tokio::test]
    async fn v1_artifacts_streaming_token_scoping_and_viewed_tracking() {
        use axum::http::header::{ACCEPT_RANGES, AUTHORIZATION, CONTENT_RANGE, RANGE};
        use tokio::io::AsyncWriteExt;

        let dir = std::env::temp_dir().join(format!(
            "anvil-agentd-art-http-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let rt = anvil_runtime::AnvilRuntime::start(anvil_runtime::AnvilRuntimeConfig {
            enable_live_llm: false,
            ..Default::default()
        })
        .await
        .expect("runtime");

        let pid = anvil_projects::ProjectId::new("demo-proj");
        rt.registry()
            .register_project(anvil_projects::Project::new(pid.clone(), "Demo Project"))
            .await
            .expect("register project");

        // Write a tiny sample file and ingest it into the daemon's artifact storage root.
        let sample_src = dir.join("sample.mp4");
        let sample_bytes = b"0123456789abcdef-video-bytes";
        {
            let mut f = tokio::fs::File::create(&sample_src).await.expect("create src");
            f.write_all(sample_bytes).await.expect("write src");
        }
        let art = rt
            .artifact_store()
            .ingest_file(
                &rt.registry(),
                &sample_src,
                anvil_runtime::artifacts::NewArtifactInput {
                    project_id: pid.clone(),
                    title: "Demo Walkthrough".into(),
                    caption: Some("end-to-end sample".into()),
                    source_kind: anvil_projects::ArtifactSourceKind::ArtifactProducer,
                    source_id: Some("videographer".into()),
                    backing_project_id: Some("hazy-media-suite".into()),
                    work_item_id: None,
                    requested_by_user: true,
                    retention_override: None,
                    duration_ms: Some(12_000),
                },
            )
            .await
            .expect("ingest artifact");

        // Pair a View-only device token.
        let pairing = rt
            .store()
            .create_pairing_code_with_scopes(
                "iPhone Test".into(),
                ClientSurface::Mobile,
                120,
                vec![AuthScope::View],
                None,
            )
            .expect("create pairing code");
        let claimed = rt
            .store()
            .claim_pairing_code(&pairing.code, None, None)
            .expect("claim pairing code");
        let view_tok = claimed.token;

        let updater = crate::peer_update::PeerUpdateManager::new(
            rt.clone(),
            Some("cluster-tok".into()),
            None,
            None,
            true,
        );
        let mesh = PeerMeshManager::new(
            rt.clone(),
            updater,
            Some("cluster-tok".into()),
            Duration::from_secs(1),
            Duration::from_secs(5),
            Duration::from_secs(1),
            Duration::from_secs(60),
        );
        let state = Arc::new(HttpState {
            mesh,
            admin_token: Some("admin-tok".into()),
            auth_mode: DaemonAuthMode::Strict,
            allow_unauthenticated_loopback: false,
            pair_failures: Arc::new(Mutex::new(HashMap::new())),
            artifact_stream_tokens: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
        });

        let remote_lan = SocketAddr::from(([198, 51, 100, 12], 51234));
        let mut view_headers = HeaderMap::new();
        view_headers.insert(
            AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {view_tok}")).unwrap(),
        );

        // 1. Unauthenticated access to content is rejected (401).
        let unauth_resp = stream_artifact_content_http(
            State(Arc::clone(&state)),
            ConnectInfo(remote_lan),
            Path((pid.to_string(), art.id.clone())),
            Query(ArtifactContentQuery { stream_token: None, download: None }),
            Method::GET,
            HeaderMap::new(),
        )
        .await
        .into_response();
        assert_eq!(unauth_resp.status(), StatusCode::UNAUTHORIZED);

        // 2. View-scope Bearer HEAD returns 200 with Accept-Ranges and does NOT mark read.
        let head_resp = stream_artifact_content_http(
            State(Arc::clone(&state)),
            ConnectInfo(remote_lan),
            Path((pid.to_string(), art.id.clone())),
            Query(ArtifactContentQuery { stream_token: None, download: None }),
            Method::HEAD,
            view_headers.clone(),
        )
        .await
        .into_response();
        assert_eq!(head_resp.status(), StatusCode::OK);
        assert_eq!(
            head_resp.headers().get(ACCEPT_RANGES).and_then(|v| v.to_str().ok()),
            Some("bytes")
        );
        let after_head = rt
            .registry()
            .get_artifact(&pid, &art.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after_head.viewed_at, None, "HEAD probe must not mark artifact read");

        // 3. View-scope Bearer Range GET returns 206 Partial Content with exact slice & still unread.
        let mut range_headers = view_headers.clone();
        range_headers.insert(RANGE, HeaderValue::from_static("bytes=0-3"));
        let range_resp = stream_artifact_content_http(
            State(Arc::clone(&state)),
            ConnectInfo(remote_lan),
            Path((pid.to_string(), art.id.clone())),
            Query(ArtifactContentQuery { stream_token: None, download: None }),
            Method::GET,
            range_headers,
        )
        .await
        .into_response();
        assert_eq!(range_resp.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            range_resp.headers().get(CONTENT_RANGE).and_then(|v| v.to_str().ok()),
            Some(&format!("bytes 0-3/{}", sample_bytes.len()) as &str)
        );
        let bytes = axum::body::to_bytes(range_resp.into_body(), 1024).await.unwrap();
        assert_eq!(&bytes[..], b"0123");
        let after_range = rt.registry().get_artifact(&pid, &art.id).await.unwrap().unwrap();
        assert_eq!(after_range.viewed_at, None, "range probe must not mark artifact read");

        // 4. Scoped stream-token works ONLY for its bound (project_id, artifact_id).
        let (tok_status, Json(tok_json)) = mint_artifact_stream_token_http(
            State(Arc::clone(&state)),
            ConnectInfo(remote_lan),
            Path((pid.to_string(), art.id.clone())),
            view_headers.clone(),
        )
        .await;
        assert_eq!(tok_status, StatusCode::OK);
        let stream_tok = tok_json["stream_token"].as_str().expect("stream_token").to_string();

        let ok_tok_resp = stream_artifact_content_http(
            State(Arc::clone(&state)),
            ConnectInfo(remote_lan),
            Path((pid.to_string(), art.id.clone())),
            Query(ArtifactContentQuery {
                stream_token: Some(stream_tok.clone()),
                download: None,
            }),
            Method::GET,
            HeaderMap::new(),
        )
        .await
        .into_response();
        assert_eq!(ok_tok_resp.status(), StatusCode::OK);

        let wrong_art_resp = stream_artifact_content_http(
            State(Arc::clone(&state)),
            ConnectInfo(remote_lan),
            Path((pid.to_string(), "art-different".to_string())),
            Query(ArtifactContentQuery {
                stream_token: Some(stream_tok),
                download: None,
            }),
            Method::GET,
            HeaderMap::new(),
        )
        .await
        .into_response();
        assert_eq!(wrong_art_resp.status(), StatusCode::UNAUTHORIZED);

        // 5. Explicit POST .../viewed marks read in DB and updates unread_only filtering.
        let (list_status, Json(before_list)) = list_artifacts_http(
            State(Arc::clone(&state)),
            ConnectInfo(remote_lan),
            view_headers.clone(),
            Query(ListArtifactsHttpQuery {
                project_id: Some(pid.to_string()),
                include_purged: false,
                unread_only: true,
                limit: Some(50),
            }),
        )
        .await;
        assert_eq!(list_status, StatusCode::OK);
        assert_eq!(before_list["unread_count"], 1);
        assert_eq!(before_list["artifacts"].as_array().unwrap().len(), 1);

        let (viewed_status, Json(viewed_json)) = mark_artifact_viewed_http(
            State(Arc::clone(&state)),
            ConnectInfo(remote_lan),
            Path((pid.to_string(), art.id.clone())),
            view_headers.clone(),
        )
        .await;
        assert_eq!(viewed_status, StatusCode::OK);
        assert!(viewed_json["artifact"]["viewed_at"].as_str().is_some());
        assert_eq!(viewed_json["artifact"]["view_count"], 1);

        let (after_status, Json(after_list)) = list_artifacts_http(
            State(Arc::clone(&state)),
            ConnectInfo(remote_lan),
            view_headers,
            Query(ListArtifactsHttpQuery {
                project_id: Some(pid.to_string()),
                include_purged: false,
                unread_only: true,
                limit: Some(50),
            }),
        )
        .await;
        assert_eq!(after_status, StatusCode::OK);
        assert_eq!(after_list["unread_count"], 0);
        assert_eq!(after_list["artifacts"].as_array().unwrap().len(), 0);

        rt.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn wi102_h6_http_error_mapping_structured_code_pairing_500_and_voice_webhook() {
        let dir = std::env::temp_dir().join(format!(
            "anvil-wi102-http-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let rt = anvil_runtime::AnvilRuntime::start(anvil_runtime::AnvilRuntimeConfig {
            data_dir: Some(dir.clone()),
            enable_live_llm: false,
            ..anvil_runtime::AnvilRuntimeConfig::default()
        })
        .await
        .expect("start runtime");
        let updater = crate::peer_update::PeerUpdateManager::new(
            rt.clone(),
            Some("cluster-tok".into()),
            None,
            None,
            true,
        );
        let mesh = PeerMeshManager::new(
            rt.clone(),
            updater,
            Some("cluster-tok".into()),
            Duration::from_secs(1),
            Duration::from_secs(5),
            Duration::from_secs(1),
            Duration::from_secs(60),
        );
        let state = Arc::new(HttpState {
            mesh,
            admin_token: Some("adm-secret".to_string()),
            auth_mode: DaemonAuthMode::Strict,
            allow_unauthenticated_loopback: true,
            pair_failures: Arc::new(Mutex::new(HashMap::new())),
            artifact_stream_tokens: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
        });
        let remote_lan: SocketAddr = "10.20.30.40:5555".parse().unwrap();
        let mut admin_headers = HeaderMap::new();
        admin_headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer adm-secret"),
        );

        // 1. `dispatch_http_rpc` includes structured `code` and maps 404/409/500 accurately.
        let (st_nf, Json(body_nf)) = dispatch_http_rpc(
            &state,
            remote_lan,
            &admin_headers,
            "test-handoff-404",
            ClientRequest::CaptureBrowserHandoffFrame {
                session_id: "brw-unknown".into(),
            },
            |_| Some(json!({ "ok": true })),
        )
        .await;
        assert_eq!(st_nf, StatusCode::NOT_FOUND);
        assert_eq!(body_nf["code"], "not_found");
        assert!(body_nf["error"].as_str().unwrap_or("").contains("brw-unknown"));

        // 2. `map_pairing_claim_result`: Storage/Internal -> 500 with ZERO IP brute-force penalty;
        //    Unauthorized/bad code -> 401 WITH IP penalty!
        let (st_500, Json(body_500)) = map_pairing_claim_result(
            &state,
            remote_lan.ip(),
            Err(anvil_runtime::RuntimeError::Storage("sqlite disk full".into())),
        );
        assert_eq!(st_500, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(body_500["code"], "internal");
        assert!(
            !state.pair_failures.lock().unwrap().contains_key(&remote_lan.ip()),
            "H-6: storage 500 on pairing claim must NOT penalize client IP"
        );

        let (st_401, Json(body_401)) = map_pairing_claim_result(
            &state,
            remote_lan.ip(),
            Err(anvil_runtime::RuntimeError::Unauthorized("invalid pairing code".into())),
        );
        assert_eq!(st_401, StatusCode::UNAUTHORIZED);
        assert_eq!(body_401["code"], "unauthorized");
        assert_eq!(
            state.pair_failures.lock().unwrap().get(&remote_lan.ip()).map(|e| e.0),
            Some(1),
            "invalid pairing code must still increment IP failure count"
        );

        // 3. `runtime_error_to_http_status_and_code` maps every RuntimeError cleanly (used by voice_webhook_http).
        assert_eq!(
            runtime_error_to_http_status_and_code(&anvil_runtime::RuntimeError::NotFound("x".into())),
            (StatusCode::NOT_FOUND, WireErrorCode::NotFound)
        );
        assert_eq!(
            runtime_error_to_http_status_and_code(&anvil_runtime::RuntimeError::Conflict("x".into())),
            (StatusCode::CONFLICT, WireErrorCode::Conflict)
        );
        assert_eq!(
            runtime_error_to_http_status_and_code(&anvil_runtime::RuntimeError::Storage("x".into())),
            (StatusCode::INTERNAL_SERVER_ERROR, WireErrorCode::Internal)
        );
        assert_eq!(
            runtime_error_to_http_status_and_code(&anvil_runtime::RuntimeError::NotLeader("x".into())),
            (StatusCode::SERVICE_UNAVAILABLE, WireErrorCode::NotLeader)
        );
        assert_eq!(
            runtime_error_to_http_status_and_code(&anvil_runtime::RuntimeError::InvalidArgument("x".into())),
            (StatusCode::BAD_REQUEST, WireErrorCode::InvalidRequest)
        );

        // End-to-end signed `voice_webhook_http` with unknown `prompt_id` returns 404 (not hardcoded 400)!
        let webhook_secret = "wi102-voice-secret";
        rt.update_voice_config(VoiceConfigUpdateDto {
            webhook_secret: Some(webhook_secret.to_string()),
            ..VoiceConfigUpdateDto::default()
        })
        .expect("configure voice webhook secret");
        let webhook_body = axum::body::Bytes::from_static(
            br#"{"tool_name":"answer_question_card","arguments":{"prompt_id":"missing-prompt","answer_text":"yes"}}"#,
        );
        // Compute RFC 2104 HMAC-SHA256 hex signature using `sha2`.
        let hmac_sha256_hex = |key: &[u8], msg: &[u8]| -> String {
            use sha2::{Digest, Sha256};
            let mut key_block = [0u8; 64];
            if key.len() > 64 {
                let hashed = Sha256::digest(key);
                key_block[..32].copy_from_slice(&hashed);
            } else {
                key_block[..key.len()].copy_from_slice(key);
            }
            let mut ipad = [0x36u8; 64];
            let mut opad = [0x5cu8; 64];
            for i in 0..64 {
                ipad[i] ^= key_block[i];
                opad[i] ^= key_block[i];
            }
            let mut inner = Sha256::new();
            inner.update(ipad);
            inner.update(msg);
            let inner_hash = inner.finalize();
            let mut outer = Sha256::new();
            outer.update(opad);
            outer.update(inner_hash);
            outer
                .finalize()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect()
        };
        let sig_hex = hmac_sha256_hex(webhook_secret.as_bytes(), &webhook_body);
        let mut wh_headers = HeaderMap::new();
        wh_headers.insert(
            "elevenlabs-signature",
            HeaderValue::from_str(&format!("v0={sig_hex}")).unwrap(),
        );
        let wh_resp = voice_webhook_http(
            State(Arc::clone(&state)),
            Path("voice-call-1".to_string()),
            wh_headers,
            webhook_body,
        )
        .await
        .into_response();
        assert_eq!(
            wh_resp.status(),
            StatusCode::NOT_FOUND,
            "H-6: voice_webhook_http must map NotFound to 404 instead of 400"
        );
        let wh_bytes = axum::body::to_bytes(wh_resp.into_body(), 4096).await.unwrap();
        let wh_json: Value = serde_json::from_slice(&wh_bytes).unwrap();
        assert_eq!(wh_json["code"], "not_found");

        rt.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
