use std::net::SocketAddr;
use std::path::{Component, Path as FsPath, PathBuf};

use anvil_categorizer::{OutboundDestination, OutboundFacts, OutboundItem, OutboundKind};
use anvil_protocol::{WireErrorCode, constant_time_eq, is_allowed_origin, is_loopback_ip};
use axum::body::Body;
use axum::extract::{ConnectInfo, Extension, Path, Query, State};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::services::{ServeDir, ServeFile};

use crate::bridge::{BurstConfigDto, LiveBridge};

const HEADER_X_CONTENT_TYPE_OPTIONS: HeaderName = HeaderName::from_static("x-content-type-options");
const HEADER_CONTENT_SECURITY_POLICY: HeaderName = HeaderName::from_static("content-security-policy");

pub(crate) fn is_allowed_studio_origin(origin: &HeaderValue) -> bool {
    let Ok(raw) = origin.to_str() else {
        return false;
    };
    let configured: Vec<String> = std::env::var("ANVIL_VIZ_ALLOWED_ORIGINS")
        .ok()
        .map(|extra| {
            extra
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    let extras: Vec<&str> = configured.iter().map(String::as_str).collect();
    is_allowed_origin(raw, &extras)
}

fn is_mutating_method(method: &Method) -> bool {
    !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
}

fn is_cross_site_fetch_metadata(headers: &HeaderMap) -> bool {
    headers
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_ascii_lowercase())
        .is_some_and(|site| !matches!(site.as_str(), "same-origin" | "same-site" | "none"))
}

fn token_matches_any(provided_token: Option<&str>, valid_tokens: &[String]) -> bool {
    provided_token.is_some_and(|token| {
        valid_tokens
            .iter()
            .any(|expected| constant_time_eq(token.as_bytes(), expected.as_bytes()))
    })
}

fn studio_request_authorized(
    path: &str,
    method: &Method,
    remote_ip: Option<std::net::IpAddr>,
    provided_token: Option<&str>,
    valid_tokens: &[String],
) -> bool {
    let is_protected = path.starts_with("/api/") || path == "/ws";
    if !is_protected || path == "/api/health" || *method == Method::OPTIONS {
        return true;
    }
    // L5: Fail closed when ConnectInfo is absent; honor IPv4-mapped IPv6 loopback (`::ffff:127.0.0.1`).
    if remote_ip.is_some_and(is_loopback_ip) {
        return true;
    }
    token_matches_any(provided_token, valid_tokens)
}

fn extract_studio_request_token(
    path: &str,
    headers: &HeaderMap,
    query: Option<&str>,
) -> Option<String> {
    // M9: Only extract bearer tokens from `Authorization: Bearer` on HTTP `/api/*` routes.
    // Query `?token=` is NOT accepted on non-WS HTTP endpoints (kept narrowly on `/ws` only
    // because browser WebSocket APIs cannot send custom Authorization headers).
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| {
            s.strip_prefix("Bearer ")
                .or_else(|| s.strip_prefix("bearer "))
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            if path != "/ws" {
                return None;
            }
            query.and_then(|q| {
                q.split('&').find_map(|pair| {
                    let (k, v) = pair.split_once('=')?;
                    (k == "token" && !v.trim().is_empty()).then(|| v.trim().to_string())
                })
            })
        })
}

/// ANV-04 / C2 / M9 / L5:
/// - Require authenticated bearer token on non-loopback Studio API and WebSocket requests (and fail
///   closed if `ConnectInfo` is missing).
/// - Reject `?token=` query auth on non-WS HTTP `/api/*` endpoints (only allow `Authorization: Bearer`).
/// - Enforce strict `Origin` allowlist on `/ws` (CSWSH) and mutating `/api/*` routes, plus
///   `Sec-Fetch-Site` check on unauthenticated loopback mutating routes so cross-site browser pages
///   cannot invoke local admin routes like `POST /api/ops/run`.
/// Per-request authorization marker set by `studio_remote_auth_guard` so `/api/health` can return
/// minimal liveness JSON to unauthenticated non-loopback callers while preserving full diagnostics
/// for loopback and authenticated callers (`L5`).
#[derive(Debug, Clone, Copy)]
struct StudioCallerAuthorized(bool);

/// Map a [`DaemonClient`] / `LiveBridge` error string (preserving [`WireErrorCode`] prefixes from
/// `anvil_client::format_wire_error`) into an accurate HTTP status code and clean error message (`M12`).
pub(crate) fn daemon_error_to_http_status(err: &str) -> (StatusCode, String) {
    let (code, clean) = anvil_agentd::client::parse_wire_error(err);
    if let Some(wire_code) = code {
        let status = match wire_code {
            WireErrorCode::Unauthorized => StatusCode::FORBIDDEN,
            WireErrorCode::InvalidRequest => StatusCode::BAD_REQUEST,
            WireErrorCode::NotFound => StatusCode::NOT_FOUND,
            WireErrorCode::Conflict => StatusCode::CONFLICT,
            WireErrorCode::RateLimited => StatusCode::TOO_MANY_REQUESTS,
            WireErrorCode::NotLeader | WireErrorCode::HostOffline => {
                StatusCode::SERVICE_UNAVAILABLE
            }
            WireErrorCode::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        };
        return (status, clean.to_string());
    }

    let lower = clean.to_ascii_lowercase();
    let status = if lower.contains("requires an attached")
        || lower.contains("connect uds")
        || lower.contains("timed out")
        || lower.contains("closed uds connection")
        || lower.contains("returned http 503")
    {
        StatusCode::SERVICE_UNAVAILABLE
    } else if lower.contains("returned http 502") || lower.contains("returned http 504") {
        StatusCode::BAD_GATEWAY
    } else if lower.contains("returned http 500") {
        StatusCode::INTERNAL_SERVER_ERROR
    } else if lower.contains("returned http 429") || lower.contains("too many") {
        StatusCode::TOO_MANY_REQUESTS
    } else if lower.contains("returned http 409") || lower.contains("conflict") {
        StatusCode::CONFLICT
    } else if lower.contains("returned http 404") || lower.contains("not found") {
        StatusCode::NOT_FOUND
    } else if lower.contains("returned http 403")
        || lower.contains("forbidden")
        || lower.contains("unauthorized")
    {
        StatusCode::FORBIDDEN
    } else if lower.contains("returned http 401") {
        StatusCode::UNAUTHORIZED
    } else {
        StatusCode::BAD_REQUEST
    };
    (status, clean.to_string())
}

fn daemon_err_resp(err: String) -> (StatusCode, Json<Value>) {
    let (wire_code, _) = anvil_agentd::client::parse_wire_error(&err);
    let (status, msg) = daemon_error_to_http_status(&err);
    let mut body = json!({ "ok": false, "error": msg });
    if let Some(code) = wire_code {
        body["code"] = json!(code);
    }
    (status, Json(body))
}

async fn studio_remote_auth_guard(
    mut req: axum::extract::Request,
    next: Next,
) -> axum::response::Response {
    let path = req.uri().path().to_string();
    let method = req.method().clone();
    let is_protected = path.starts_with("/api/") || path == "/ws";

    let remote_ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip());

    let provided_token = extract_studio_request_token(&path, req.headers(), req.uri().query());

    let valid_tokens: Vec<String> = [
        "ANVIL_ADMIN_TOKEN",
        "ANVIL_VIZ_TOKEN",
        "ANVIL_DAEMON_TOKEN",
        "ANVIL_AGENTD_TOKEN",
    ]
    .into_iter()
    .filter_map(|k| std::env::var(k).ok())
    .map(|v| v.trim().to_string())
    .filter(|v| !v.is_empty())
    .collect();

    let caller_is_authorized = remote_ip.is_some_and(is_loopback_ip)
        || token_matches_any(provided_token.as_deref(), &valid_tokens);
    req.extensions_mut()
        .insert(StudioCallerAuthorized(caller_is_authorized));

    if is_protected && path != "/api/health" && method != Method::OPTIONS {
        // C2 / H10: Always validate Origin header whenever present on any protected `/api/*` or
        // `/ws` route, and enforce Sec-Fetch-Site on unauthenticated `/ws` and mutating routes.
        if let Some(origin) = req.headers().get(header::ORIGIN) {
            if !is_allowed_studio_origin(origin) {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({
                        "ok": false,
                        "error": "Forbidden Origin header for Studio API / WebSocket."
                    })),
                )
                    .into_response();
            }
        } else if (path == "/ws" || is_mutating_method(&method))
            && !token_matches_any(provided_token.as_deref(), &valid_tokens)
            && is_cross_site_fetch_metadata(req.headers())
        {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({
                    "ok": false,
                    "error": "Cross-site browser request blocked by Sec-Fetch-Site policy."
                })),
            )
                .into_response();
        }
    }

    if studio_request_authorized(
        &path,
        &method,
        remote_ip,
        provided_token.as_deref(),
        &valid_tokens,
    ) {
        return next.run(req).await;
    }

    (
        StatusCode::UNAUTHORIZED,
        Json(json!({
            "ok": false,
            "error": "Remote Studio access requires authentication (provide Authorization: Bearer <ANVIL_ADMIN_TOKEN> or access from localhost)."
        })),
    )
        .into_response()
}

pub fn build_router(bridge: LiveBridge) -> Router {
    build_router_with_static_dir(bridge, None)
}

pub fn build_router_with_static_dir(bridge: LiveBridge, static_dir: Option<PathBuf>) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(|origin, _| {
            is_allowed_studio_origin(origin)
        }))
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([
            header::AUTHORIZATION,
            header::CONTENT_TYPE,
            header::ACCEPT,
            header::RANGE,
        ])
        .expose_headers([
            header::CONTENT_RANGE,
            header::ACCEPT_RANGES,
            header::CONTENT_LENGTH,
        ]);

    let router = Router::new()
        .route("/api/health", get(health))
        .route("/api/daemon/status", get(daemon_status))
        .route("/api/daemon/cluster", get(daemon_cluster))
        .route("/api/cluster/update/status", get(get_cluster_update_status_api))
        .route("/api/cluster/update/policy", post(update_cluster_update_policy_api))
        .route("/api/cluster/update/rollout", post(trigger_cluster_update_rollout_api))
        .route("/api/cluster/update/rollback", post(rollback_peer_update_api))
        .route("/api/daemon/peers/connect", post(connect_daemon_peer))
        .route("/api/ops/runs", get(list_ops_runs))
        .route("/api/ops/run", post(run_ops_code))
        .route("/api/ops/cancel", post(cancel_ops_code))
        .route("/api/browser/handoffs", get(list_browser_handoffs))
        .route("/api/browser/handoffs/login", post(start_harness_login))
        .route(
            "/api/browser/handoffs/{id}/frame",
            get(browser_handoff_frame),
        )
        .route(
            "/api/browser/handoffs/{id}/input",
            post(browser_handoff_input),
        )
        .route(
            "/api/browser/handoffs/{id}/relay-oauth",
            post(browser_handoff_relay_oauth),
        )
        .route(
            "/api/browser/handoffs/{id}/verify",
            post(browser_handoff_verify_auth),
        )
        .route(
            "/api/browser/handoffs/{id}/complete",
            post(browser_handoff_complete),
        )
        .route(
            "/api/browser/handoffs/{id}/close",
            post(browser_handoff_close),
        )
        .route("/api/harnesses", get(list_harnesses))
        .route("/api/catalog", get(get_model_catalog))
        .route("/api/harnesses/persist-sessions", post(set_harness_persist_sessions))
        .route("/api/models/buildings", get(get_building_models))
        .route("/api/models/building", post(set_building_model))
        .route("/api/editors", get(list_editors))
        .route("/api/fs/browse", get(browse_local_fs))
        .route("/api/state", get(state_snapshot))
        .route("/api/recording", get(export_recording))
        .route("/api/recordings", get(list_recordings))
        .route("/api/recordings/save-current", post(save_current_recording))
        .route(
            "/api/recordings/save-remote-worker-walkthrough",
            post(save_remote_worker_walkthrough),
        )
        .route("/api/recordings/{id}", get(get_recording).delete(delete_recording))
        .route("/api/events/archives", get(list_event_archives))
        .route("/api/events/archive", post(archive_events_now))
        .route(
            "/api/events/archives/clear-watermark",
            post(clear_event_archive_watermark),
        )
        .route(
            "/api/events/archives/{id}",
            get(get_event_archive).delete(delete_event_archive),
        )
        .route("/api/simulations/status", get(simulation_status))
        .route("/api/simulations/full-lifecycle/start", post(start_full_lifecycle_simulation))
        .route("/api/simulations/parallel-two/start", post(start_parallel_two_simulation))
        .route("/api/simulations/parallel-chats/start", post(start_parallel_chats_simulation))
        .route("/api/simulations/caveman-parallel/start", post(start_caveman_parallel_simulation))
        .route("/api/simulations/hazy-sites-redesign/start", post(start_hazy_sites_redesign_simulation))
        .route("/api/simulations/stop", post(stop_simulation))
        .route("/api/simulations/exit-isolation", post(exit_simulation_isolation))
        .route("/api/devices", get(list_devices))
        .route("/api/devices/pair", post(create_pairing_code))
        .route("/api/devices/{id}/scopes", post(update_device_scopes))
        .route("/api/devices/{id}/revoke", post(revoke_device))
        .route("/api/sessions", get(list_active_sessions))
        .route("/api/sessions/{id}/disconnect", post(disconnect_session))
        .route("/api/cluster/reconcile", post(reconcile_cluster))
        .route("/api/workspace/conflicts", get(list_workspace_sync_conflicts))
        .route(
            "/api/workspace/conflicts/{id}/resolve",
            post(resolve_workspace_sync_conflict),
        )
        .route("/api/chat/retry", post(retry_message_processing))
        .route("/api/messages", post(ingest_message))
        .route("/api/messages/flush", post(flush_burst))
        .route("/api/messages/config", post(update_burst_config))
        .route("/api/chats", get(list_chats).post(create_chat))
        .route("/api/chats/search", get(search_chat_archive))
        .route("/api/questions", get(list_question_prompts_api))
        .route("/api/questions/{id}/answer", post(answer_question_api))
        .route("/api/questions/{id}/dismiss", post(dismiss_question_api))
        .route("/api/projects", post(register_project))
        .route("/api/projects/seed-workspace", post(seed_workspace))
        .route("/api/projects/enqueue", post(enqueue_work))
        .route("/api/projects/claim", post(claim_next))
        .route("/api/projects/progress", post(update_progress))
        .route("/api/projects/steer", post(steer_work))
        .route("/api/projects/complete", post(complete_work))
        .route("/api/projects/fail", post(fail_work))
        .route("/api/projects/cancel", post(cancel_work))
        .route("/api/projects/reroute", post(reroute_work))
        .route("/api/projects/kb", post(write_kb))
        .route("/api/projects/workspace/bind", post(bind_workspace))
        .route("/api/projects/workspace/init-scratch", post(init_scratch_workspace))
        .route("/api/projects/workspace/sync", post(sync_workspace))
        .route("/api/projects/workspace/dismiss", post(dismiss_git_repo))
        .route("/api/projects/builder/pause", post(set_builder_paused))
        .route("/api/runtime/pause", get(get_global_pause).post(pause_all_runtime))
        .route("/api/runtime/resume", post(resume_all_runtime))
        .route("/api/projects/machine-lock", post(set_project_machine_lock))
        .route("/api/projects/focus-order", post(set_project_focus_order))
        .route("/api/projects/builder/harness", post(set_builder_harness))
        .route("/api/projects/builder/abort", post(abort_builder))
        .route("/api/projects/builder/trigger", post(trigger_feeder))
        .route("/api/projects/threads", get(project_threads))
        .route("/api/projects/harness-events", get(project_harness_events))
        .route("/api/projects/evidence", get(project_evidence))
        .route("/api/projects/lease", get(project_lease))
        .route("/api/projects/agents", get(list_project_agents))
        .route("/api/projects/agents/upsert", post(upsert_project_agent))
        .route("/api/projects/agents/delete", post(delete_project_agent))
        .route("/api/projects/agents/run", post(invoke_project_agent))
        .route("/api/artifacts", get(list_project_artifacts_api))
        .route(
            "/api/artifacts/{project_id}/{artifact_id}/content",
            get(stream_project_artifact_content_api),
        )
        .route("/api/artifacts/retention", post(set_artifact_retention_api))
        .route("/api/artifacts/viewed", post(mark_project_artifact_viewed_api))
        .route("/api/artifacts/delete", post(delete_project_artifact_api))
        .route("/api/artifacts/purge", post(purge_expired_artifacts_api))
        .route("/api/artifacts/feedback", post(submit_artifact_feedback_api))
        .route("/api/process-contexts", get(list_process_contexts))
        .route("/api/process-contexts/upsert", post(upsert_composable_context))
        .route("/api/process-contexts/delete", post(delete_composable_context))
        .route("/api/process-contexts/preview", get(preview_composed_contexts))
        .route("/api/projects/context-config", post(update_project_context_config))
        .route("/api/skills", get(list_available_skills))
        .route("/api/projects/signals/fire", post(fire_project_signal))
        .route("/api/schedules", get(list_schedules))
        .route("/api/schedules/upsert", post(upsert_schedule))
        .route("/api/schedules/delete", post(delete_schedule))
        .route("/api/schedules/fire", post(fire_schedule))
        .route("/api/goals", get(get_goals_overview_api))
        .route("/api/goals/upsert", post(upsert_global_goal_api))
        .route("/api/goals/delete", post(delete_global_goal_api))
        .route("/api/goals/config", post(update_goal_director_config_api))
        .route(
            "/api/goals/model-kb",
            get(get_model_expertise_kb_api).post(update_model_expertise_kb_api),
        )
        .route("/api/goals/sweep", post(trigger_goal_director_sweep_api))
        .route("/api/goals/dispatches/veto", post(veto_goal_dispatch_api))
        .route("/api/goals/dispatches/run-now", post(execute_goal_dispatch_now_api))
        .route("/api/quotas/drains", get(list_quota_drains_api))
        .route("/api/quotas/drains/upsert", post(upsert_quota_drain_api))
        .route("/api/quotas/drains/ingest", post(ingest_quota_reset_notice_api))
        .route("/api/quotas/drains/cancel", post(cancel_quota_drain_api))
        .route("/api/quotas/drains/delete", post(delete_quota_drain_api))
        .route("/api/usage/daily", get(get_daily_usage_api))
        .route("/api/projects/fs-tree", get(project_fs_tree))
        .route("/api/projects/file-diff", get(project_file_diff))
        .route("/api/projects/open-in-editor", post(project_open_in_editor))
        .route("/api/projects/worktrees", get(project_worktrees))
        .route("/api/projects/worktrees/checkout", post(checkout_project_worktree))
        .route("/api/projects/worktrees/delete", post(delete_project_worktree))
        .route("/api/projects/worktrees/policy", post(set_worktree_policy))
        .route("/api/projects/worktrees/consolidate", post(consolidate_project_worktree))
        .route("/api/outbound/publish", post(publish_outbound))
        .route("/api/outbound/flush", post(flush_outbound))
        .route("/api/demos/queue-receipts", post(run_queue_receipts_demo))
        .route("/api/profiles", get(list_profiles))
        .route("/api/profiles/create", post(create_profile))
        .route("/api/profiles/switch", post(switch_profile))
        .route("/api/profiles/update", post(update_profile))
        .route("/api/profiles/delete", post(delete_profile))
        .route("/api/snapshots/capture", post(capture_snapshot))
        .route("/api/snapshots/restore", post(restore_snapshot))
        .route("/api/snapshots/update", post(update_snapshot))
        .route("/api/snapshots/delete", post(delete_snapshot))
        .route("/api/doctor", get(get_cluster_doctor))
        .route("/api/quotas", get(inspect_quotas))
        .route("/api/resources", get(inspect_resources))
        // ANV-14..ANV-24 Workbench, Debugger, Trace, Inbox, Checkpoints, Interventions, Capacity & Branching
        .route("/api/debug/building/{building_id}", get(inspect_building_execution_api))
        .route("/api/context/composition", get(inspect_context_composition_api))
        .route("/api/context/system-prompts", get(list_system_prompts_api))
        // Agent Game-Menu Cockpit, Live Prompt Overrides, Inter-Agent Router, Efficiency Architect & Entity Forge
        .route("/api/agents/directory", get(list_agent_directory_api))
        .route("/api/prompts/overrides", get(list_prompt_overrides_api))
        .route("/api/prompts/{id}/history", get(get_prompt_history_api))
        .route("/api/prompts/{id}/override", post(upsert_prompt_override_api))
        .route("/api/prompts/{id}/revert", post(revert_prompt_override_api))
        .route("/api/agents/comms", get(list_inter_agent_messages_api))
        .route("/api/agents/route", post(route_inter_agent_message_api))
        .route("/api/agents/efficiency/invoke", post(invoke_efficiency_architect_api))
        .route("/api/agents/entities", post(create_custom_entity_api))
        .route("/api/agents/entities/{id}/privileges", post(update_entity_privileges_api))
        .route(
            "/api/agents/entities/{id}/tools",
            get(list_entity_attached_tools_api).post(upsert_entity_attached_tool_api),
        )
        .route(
            "/api/agents/entities/{id}/tools/delete",
            post(delete_entity_attached_tool_api),
        )
        .route(
            "/api/projects/{project_id}/product-spec",
            get(get_project_product_spec_api).post(update_project_product_spec_api),
        )
        .route(
            "/api/projects/{project_id}/product-spec/changes",
            post(stage_project_product_spec_changes_api),
        )
        .route(
            "/api/projects/{project_id}/product-spec/changes/{prompt_id}/resolve",
            post(resolve_project_product_spec_change_api),
        )
        .route("/api/traces/messages", get(list_message_traces_api))
        .route("/api/traces/messages/{message_id}", get(get_message_trace_api))
        .route("/api/inbox", get(get_execution_inbox_api))
        .route("/api/inbox/dismiss", post(dismiss_inbox_entry_api))
        .route("/api/inbox/curate", post(trigger_inbox_curation_api))
        .route("/api/inbox/restore", post(restore_inbox_curation_api))
        .route(
            "/api/inbox/steward/config",
            get(get_inbox_steward_config_api).post(update_inbox_steward_config_api),
        )
        .route(
            "/api/voice/config",
            get(get_voice_config_api).post(update_voice_config_api),
        )
        .route("/api/voice/agenda", get(get_voice_agenda_api))
        .route("/api/voice/session", post(start_voice_session_api))
        .route("/api/voice/tool", post(execute_voice_tool_api))
        .route("/api/voice/session/{call_id}/end", post(end_voice_session_api))
        .route("/api/voice/call", post(place_outbound_voice_call_api))
        .route("/api/voice/calls", get(list_voice_calls_api))
        .route(
            "/api/pending-replies/{message_id}/resolve",
            post(resolve_pending_reply_api),
        )
        .route("/api/work-items", get(list_all_work_items_api))
        .route(
            "/api/work-items/{project_id}/{work_item_id}",
            get(get_work_item_detail_api),
        )
        .route(
            "/api/work-items/{project_id}/{work_item_id}/evidence",
            post(record_work_evidence_api),
        )
        .route("/api/evidence/artifact", get(get_evidence_artifact_api))
        .route(
            "/api/work-items/{project_id}/{work_item_id}/reopen",
            post(reopen_work_api),
        )
        .route(
            "/api/work-items/{project_id}/{work_item_id}/review",
            post(acknowledge_work_review_api),
        )
        .route(
            "/api/work-items/{project_id}/{work_item_id}/scope",
            post(update_work_scope_api),
        )
        .route("/api/checkpoints", get(list_execution_checkpoints_api))
        .route("/api/checkpoints/capture", post(capture_execution_checkpoint_api))
        .route("/api/checkpoints/{id}/assess", get(assess_checkpoint_recovery_api))
        .route("/api/checkpoints/{id}/resume", post(resume_from_checkpoint_api))
        .route("/api/interventions", get(list_interventions_api))
        .route("/api/interventions/execute", post(execute_intervention_api))
        .route("/api/capacity", get(get_cluster_capacity_api))
        .route("/api/history/branch", post(branch_from_history_api))
        .route("/api/reset", post(reset_all))
        .route("/ws", get(ws_upgrade))
        .layer(middleware::from_fn(studio_remote_auth_guard))
        .layer(cors)
        .with_state(bridge);

    if let Some(dir) = static_dir {
        let index = dir.join("index.html");
        if index.is_file() {
            let static_service = ServeDir::new(dir).fallback(ServeFile::new(index));
            return router
                .fallback_service(static_service)
                .layer(middleware::from_fn(no_cache_html_shell));
        }
    }

    router
}

/// Prevent browsers from serving a stale cached SPA `index.html` after WASM/UI rebuilds,
/// while allowing Vite's content-hashed `/assets/*` bundles to remain cacheable.
async fn no_cache_html_shell(
    req: axum::extract::Request,
    next: Next,
) -> axum::response::Response {
    let is_hashed_asset = req.uri().path().starts_with("/assets/");
    let mut resp = next.run(req).await;
    if !is_hashed_asset
        && resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.starts_with("text/html"))
    {
        resp.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache, must-revalidate"),
        );
    }
    resp
}

async fn health(
    State(bridge): State<LiveBridge>,
    caller_auth: Option<Extension<StudioCallerAuthorized>>,
) -> Json<Value> {
    // L5: Return minimal liveness payload to unauthenticated non-loopback callers so daemon node
    // identity, LLM provider/model, and runtime mode are never exposed to external scanners.
    let is_authorized_or_loopback = caller_auth.is_some_and(|Extension(a)| a.0);
    if !is_authorized_or_loopback {
        return Json(json!({
            "ok": true,
            "service": "anvil-viz-server",
        }));
    }
    let daemon_health = bridge.daemon_health().await;
    let runtime_mode = bridge.runtime_mode().await;
    Json(json!({
        "ok": true,
        "service": "anvil-viz-server",
        "daemon_attached": bridge.is_daemon_attached(),
        "daemon": daemon_health,
        "llm_status": bridge.llm_status(),
        "runtime_mode": runtime_mode,
    }))
}

async fn daemon_status(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    match bridge.daemon_health().await {
        Some(h) => (StatusCode::OK, Json(json!({ "attached": true, "daemon": h }))),
        None => (
            StatusCode::OK,
            Json(json!({ "attached": false, "daemon": null })),
        ),
    }
}

async fn daemon_cluster(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    match bridge.daemon_cluster().await {
        Some(c) => (StatusCode::OK, Json(json!({ "attached": true, "cluster": c }))),
        None => (
            StatusCode::OK,
            Json(json!({ "attached": false, "cluster": null })),
        ),
    }
}

#[derive(Deserialize)]
struct ConnectPeerReq {
    addr: String,
}

async fn connect_daemon_peer(
    State(bridge): State<LiveBridge>,
    Json(req): Json<ConnectPeerReq>,
) -> impl IntoResponse {
    ok_field_resp(bridge.connect_daemon_peer(req.addr).await, "result")
}

async fn list_ops_runs(State(bridge): State<LiveBridge>) -> Json<Value> {
    let runs = bridge.ops_runs_snapshot().await;
    Json(json!({ "ok": true, "runs": runs }))
}

#[derive(Deserialize)]
struct StudioRunOpsCodeReq {
    code: String,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    target_node: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    timeout_secs: Option<u64>,
    #[serde(default)]
    args: Vec<String>,
}

async fn run_ops_code(
    State(bridge): State<LiveBridge>,
    Json(req): Json<StudioRunOpsCodeReq>,
) -> impl IntoResponse {
    if req.code.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "code must not be empty" })),
        );
    }
    let language = match req.language.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => match anvil_protocol::OpsCodeLanguage::parse_loose(raw) {
            Some(l) => l,
            None => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": format!("unsupported language '{raw}'") })),
                );
            }
        },
        None => anvil_protocol::OpsCodeLanguage::Python,
    };
    let exec_req = anvil_protocol::OpsCodeExecRequest {
        exec_id: format!("ops-{}", uuid::Uuid::new_v4().simple()),
        language,
        code: req.code,
        args: req.args,
        cwd: req.cwd.filter(|s| !s.trim().is_empty()),
        timeout_secs: req.timeout_secs,
        target_node: req.target_node.filter(|s| !s.trim().is_empty()),
        principal: anvil_protocol::OpsCallerPrincipal::local_admin(
            Some(anvil_protocol::ClientSurface::Studio),
            None,
        ),
    };
    match bridge.run_ops_code(exec_req).await {
        Ok(batch) => (StatusCode::OK, Json(json!({ "ok": true, "result": batch }))),
        Err(err) => daemon_err_resp(err),
    }
}

#[derive(Deserialize)]
struct StudioCancelOpsReq {
    exec_id: String,
}

async fn cancel_ops_code(
    State(bridge): State<LiveBridge>,
    Json(req): Json<StudioCancelOpsReq>,
) -> impl IntoResponse {
    ok_field_resp(bridge.cancel_ops_code(&req.exec_id).await, "message")
}

async fn list_browser_handoffs(State(bridge): State<LiveBridge>) -> Json<Value> {
    let sessions = bridge.browser_handoffs_snapshot().await;
    Json(json!({ "ok": true, "sessions": sessions }))
}

async fn browser_handoff_frame(
    State(bridge): State<LiveBridge>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    ok_field_resp(bridge.capture_browser_handoff_frame(&id).await, "frame")
}

async fn browser_handoff_input(
    State(bridge): State<LiveBridge>,
    Path(id): Path<String>,
    Json(input): Json<anvil_protocol::BrowserHandoffInput>,
) -> impl IntoResponse {
    ok_field_resp(
        bridge.dispatch_browser_handoff_input(&id, input).await,
        "frame",
    )
}

#[derive(Deserialize)]
struct StudioRelayOAuthReq {
    callback_url: String,
}

async fn browser_handoff_relay_oauth(
    State(bridge): State<LiveBridge>,
    Path(id): Path<String>,
    Json(req): Json<StudioRelayOAuthReq>,
) -> impl IntoResponse {
    ok_field_resp(
        bridge
            .relay_browser_oauth_callback(&id, &req.callback_url)
            .await,
        "message",
    )
}

#[derive(Deserialize)]
struct StudioCompleteHandoffReq {
    #[serde(default)]
    note: Option<String>,
}

async fn browser_handoff_complete(
    State(bridge): State<LiveBridge>,
    Path(id): Path<String>,
    body: Option<Json<StudioCompleteHandoffReq>>,
) -> impl IntoResponse {
    ok_field_resp(
        bridge
            .complete_browser_handoff(&id, body.and_then(|Json(b)| b.note))
            .await,
        "session",
    )
}

async fn browser_handoff_close(
    State(bridge): State<LiveBridge>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    ok_field_resp(bridge.close_browser_handoff(&id).await, "session")
}

async fn start_harness_login(
    State(bridge): State<LiveBridge>,
    Json(req): Json<anvil_protocol::StartHarnessLoginRequest>,
) -> impl IntoResponse {
    ok_field_resp(bridge.start_harness_login(req).await, "session")
}

async fn browser_handoff_verify_auth(
    State(bridge): State<LiveBridge>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    ok_field_resp(bridge.verify_browser_handoff_auth(&id).await, "session")
}

fn ok_field_resp<T: serde::Serialize>(
    res: Result<T, String>,
    key: &str,
) -> axum::response::Response {
    match res {
        Ok(val) => (StatusCode::OK, Json(json!({ "ok": true, key: val }))).into_response(),
        Err(err) => {
            let (status, msg) = daemon_error_to_http_status(&err);
            (status, Json(json!({ "ok": false, "error": msg }))).into_response()
        }
    }
}

async fn list_harnesses(State(bridge): State<LiveBridge>) -> Json<Value> {
    let harnesses = bridge.list_harnesses().await;
    Json(json!({
        "ok": true,
        "harnesses": harnesses,
        "master_presets": anvil_projects::BUILTIN_MASTER_PAIR_PRESETS,
    }))
}

async fn get_model_catalog(State(bridge): State<LiveBridge>) -> Json<Value> {
    let harnesses = bridge.list_harnesses().await;
    let default_kb = anvil_protocol::default_model_expertise_kb(chrono::Utc::now());
    Json(json!({
        "ok": true,
        "building_slots": anvil_protocol::CANONICAL_BUILDING_SLOTS,
        "default_codex_model": anvil_protocol::DEFAULT_CODEX_MODEL,
        "default_agy_model": anvil_protocol::DEFAULT_AGY_MODEL,
        "harnesses": harnesses,
        "master_presets": anvil_projects::BUILTIN_MASTER_PAIR_PRESETS,
        "models": default_kb.models,
    }))
}

#[derive(Deserialize)]
struct SetHarnessPersistSessionsReq {
    harness: String,
    persist: bool,
}

async fn set_harness_persist_sessions(
    State(bridge): State<LiveBridge>,
    Json(req): Json<SetHarnessPersistSessionsReq>,
) -> impl IntoResponse {
    match bridge
        .set_harness_persist_sessions(req.harness, req.persist)
        .await
    {
        Ok(harnesses) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "harnesses": harnesses })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

async fn list_editors(State(bridge): State<LiveBridge>) -> Json<Value> {
    let editors = bridge.list_available_editors();
    Json(json!({
        "ok": true,
        "editors": editors,
    }))
}

#[derive(Deserialize)]
struct BrowseFsQuery {
    #[serde(default)]
    path: Option<String>,
}

async fn browse_local_fs(Query(q): Query<BrowseFsQuery>) -> impl IntoResponse {
    let req_path = q.path;
    match tokio::task::spawn_blocking(move || {
        crate::fs_tree::browse_local_directories(req_path.as_deref())
    })
    .await
    {
        Ok(Ok(listing)) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "listing": listing })),
        ),
        Ok(Err(err)) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("browse task failed: {err}") })),
        ),
    }
}

#[derive(Deserialize, Default)]
struct StateSnapshotQuery {
    #[serde(default)]
    include_events: Option<bool>,
}

async fn state_snapshot(
    State(bridge): State<LiveBridge>,
    Query(q): Query<StateSnapshotQuery>,
) -> Json<Value> {
    let snap = bridge
        .snapshot_with_options(q.include_events.unwrap_or(true))
        .await;
    Json(serde_json::to_value(snap).unwrap_or_else(|_| json!({})))
}

async fn export_recording(State(bridge): State<LiveBridge>) -> Json<Value> {
    let rec = bridge.export_recording().await;
    Json(serde_json::to_value(rec).unwrap_or_else(|_| json!({})))
}

async fn list_recordings(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    match bridge.list_saved_recordings().await {
        Ok(recordings) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "recordings": recordings })),
        ),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err })),
        ),
    }
}

#[derive(Deserialize, Default)]
struct SaveCurrentRecordingReq {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
}

async fn save_current_recording(
    State(bridge): State<LiveBridge>,
    body: Option<Json<SaveCurrentRecordingReq>>,
) -> impl IntoResponse {
    let req = body.map(|Json(v)| v).unwrap_or_default();
    match bridge
        .save_current_recording(req.name, req.description, req.source, req.tags)
        .await
    {
        Ok(recording) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "recording": recording })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

async fn save_remote_worker_walkthrough(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    match bridge.save_remote_worker_walkthrough_recording().await {
        Ok(recording) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "recording": recording })),
        ),
        Err(err) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": err }))),
    }
}

async fn get_recording(
    State(bridge): State<LiveBridge>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match bridge.get_saved_recording(id).await {
        Ok(rec) => (
            StatusCode::OK,
            Json(serde_json::to_value(rec).unwrap_or_else(|_| json!({}))),
        ),
        Err(err) => (StatusCode::NOT_FOUND, Json(json!({ "error": err }))),
    }
}

async fn delete_recording(
    State(bridge): State<LiveBridge>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match bridge.delete_saved_recording(id.clone()).await {
        Ok(deleted) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "deleted": deleted, "id": id })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

async fn list_event_archives(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    match bridge.archive_overview().await {
        Ok(overview) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "overview": overview })),
        ),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err })),
        ),
    }
}

#[derive(Deserialize, Default)]
struct ArchiveEventsReq {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    keep_recent: usize,
}

async fn archive_events_now(
    State(bridge): State<LiveBridge>,
    body: Option<Json<ArchiveEventsReq>>,
) -> impl IntoResponse {
    let req = body.map(|Json(v)| v).unwrap_or_default();
    match bridge
        .archive_events(req.name, req.note, req.keep_recent)
        .await
    {
        Ok(result) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "result": result })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

async fn clear_event_archive_watermark(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    match bridge.clear_event_archive_watermark().await {
        Ok(reloaded) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "reloaded": reloaded })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

async fn get_event_archive(
    State(bridge): State<LiveBridge>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match bridge.get_event_archive(id).await {
        Ok(rec) => (
            StatusCode::OK,
            Json(serde_json::to_value(rec).unwrap_or_else(|_| json!({}))),
        ),
        Err(err) => (StatusCode::NOT_FOUND, Json(json!({ "error": err }))),
    }
}

async fn delete_event_archive(
    State(bridge): State<LiveBridge>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match bridge.delete_event_archive(id.clone()).await {
        Ok(deleted) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "deleted": deleted, "id": id })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

async fn simulation_status(State(bridge): State<LiveBridge>) -> Json<Value> {
    let st = bridge.simulation_status().await;
    Json(serde_json::to_value(st).unwrap_or_else(|_| json!({})))
}

async fn start_full_lifecycle_simulation(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    match bridge.start_full_lifecycle_simulation().await {
        Ok(status) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "simulation": status })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

async fn start_parallel_two_simulation(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    match bridge.start_parallel_two_simulation().await {
        Ok(status) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "simulation": status })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

async fn start_parallel_chats_simulation(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    match bridge.start_parallel_chats_simulation().await {
        Ok(status) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "simulation": status })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

async fn start_caveman_parallel_simulation(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    match bridge.start_caveman_parallel_simulation().await {
        Ok(status) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "simulation": status })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

async fn start_hazy_sites_redesign_simulation(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    match bridge.start_hazy_sites_redesign_simulation().await {
        Ok(status) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "simulation": status })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

async fn stop_simulation(State(bridge): State<LiveBridge>) -> Json<Value> {
    let status = bridge.stop_simulation().await;
    Json(json!({ "ok": true, "simulation": status }))
}

#[derive(Deserialize, Default)]
struct ExitIsolationReq {
    #[serde(default)]
    delete_sim_profile: bool,
}

async fn exit_simulation_isolation(
    State(bridge): State<LiveBridge>,
    body: Option<Json<ExitIsolationReq>>,
) -> impl IntoResponse {
    let delete_sim = body.map(|Json(b)| b.delete_sim_profile).unwrap_or(false);
    match bridge.exit_simulation_isolation(delete_sim).await {
        Ok(mode) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "runtime_mode": mode })),
        ),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

async fn list_devices(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    match bridge.list_devices().await {
        Ok(devices) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "devices": devices })),
        ),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

#[derive(Deserialize, Default)]
struct CreatePairingCodeReq {
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    surface: Option<String>,
    #[serde(default)]
    ttl_secs: Option<u64>,
    #[serde(default)]
    scopes: Vec<anvil_protocol::AuthScope>,
}

async fn create_pairing_code(
    State(bridge): State<LiveBridge>,
    body: Option<Json<CreatePairingCodeReq>>,
) -> impl IntoResponse {
    let req = body.map(|Json(b)| b).unwrap_or_default();
    let label = req
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Remote Device")
        .to_string();
    let surface = req
        .surface
        .as_deref()
        .map(anvil_protocol::ClientSurface::parse_loose)
        .unwrap_or(anvil_protocol::ClientSurface::Mobile);
    let ttl_secs = req.ttl_secs.unwrap_or(300).clamp(30, 3600);
    match bridge
        .create_pairing_code(label, surface, ttl_secs, req.scopes)
        .await
    {
        Ok(info) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "pairing": info })),
        ),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

#[derive(Deserialize)]
struct UpdateDeviceScopesReq {
    scopes: Vec<anvil_protocol::AuthScope>,
}

async fn update_device_scopes(
    State(bridge): State<LiveBridge>,
    Path(id): Path<String>,
    Json(req): Json<UpdateDeviceScopesReq>,
) -> impl IntoResponse {
    match bridge.update_device_scopes(&id, req.scopes).await {
        Ok(device) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "device": device })),
        ),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

async fn revoke_device(
    State(bridge): State<LiveBridge>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match bridge.revoke_device(&id).await {
        Ok(message) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "message": message })),
        ),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

async fn list_active_sessions(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    match bridge.list_active_sessions().await {
        Ok(sessions) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "sessions": sessions })),
        ),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

async fn disconnect_session(
    State(bridge): State<LiveBridge>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match bridge.disconnect_session(&id).await {
        Ok(message) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "message": message })),
        ),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

#[derive(Deserialize)]
struct ReconcileClusterReq {
    strategy: anvil_protocol::ReconciliationStrategy,
}

async fn reconcile_cluster(
    State(bridge): State<LiveBridge>,
    Json(req): Json<ReconcileClusterReq>,
) -> impl IntoResponse {
    match bridge.reconcile_cluster(req.strategy).await {
        Ok(summary) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "reconciliation": summary })),
        ),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

#[derive(Deserialize, Default)]
struct ConflictsQuery {
    #[serde(default)]
    project_id: Option<String>,
}

async fn list_workspace_sync_conflicts(
    State(bridge): State<LiveBridge>,
    Query(q): Query<ConflictsQuery>,
) -> impl IntoResponse {
    match bridge.list_workspace_sync_conflicts(q.project_id).await {
        Ok(conflicts) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "conflicts": conflicts })),
        ),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

#[derive(Deserialize)]
struct ResolveConflictReq {
    resolution: anvil_protocol::WorkspaceSyncResolution,
}

async fn resolve_workspace_sync_conflict(
    State(bridge): State<LiveBridge>,
    Path(id): Path<String>,
    Json(req): Json<ResolveConflictReq>,
) -> impl IntoResponse {
    match bridge
        .resolve_workspace_sync_conflict(&id, req.resolution)
        .await
    {
        Ok(result) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "result": result })),
        ),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

#[derive(Deserialize)]
struct RetryMessageReq {
    message_id: String,
    #[serde(default)]
    destination: Option<String>,
}

async fn retry_message_processing(
    State(bridge): State<LiveBridge>,
    Json(req): Json<RetryMessageReq>,
) -> impl IntoResponse {
    match bridge
        .retry_message_processing(&req.message_id, req.destination)
        .await
    {
        Ok(result) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "result": result })),
        ),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

#[derive(Deserialize)]
struct MessageReq {
    content: String,
    #[serde(default)]
    sender: Option<String>,
    #[serde(default)]
    source_surface: Option<String>,
    #[serde(default)]
    origin_node: Option<String>,
    #[serde(default)]
    target_worker: Option<String>,
    #[serde(default)]
    destination: Option<String>,
    #[serde(default)]
    idempotency_key: Option<String>,
    #[serde(default)]
    reply_context: Option<anvil_protocol::ReplyContextDto>,
}

async fn ingest_message(
    State(bridge): State<LiveBridge>,
    Json(req): Json<MessageReq>,
) -> impl IntoResponse {
    match bridge
        .ingest_message_with_origin(
            req.content,
            req.sender,
            req.source_surface,
            req.origin_node,
            req.target_worker,
            req.destination,
            req.idempotency_key,
            req.reply_context,
        )
        .await
    {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": err }))),
    }
}

#[derive(Deserialize)]
struct ListChatsQuery {
    #[serde(default)]
    limit: Option<usize>,
}

async fn list_chats(
    State(bridge): State<LiveBridge>,
    Query(q): Query<ListChatsQuery>,
) -> impl IntoResponse {
    match bridge.list_chats(q.limit.unwrap_or(50)).await {
        Ok(chats) => (StatusCode::OK, Json(json!({ "ok": true, "chats": chats }))),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct CreateChatReq {
    #[serde(default)]
    title: Option<String>,
}

async fn create_chat(
    State(bridge): State<LiveBridge>,
    Json(req): Json<CreateChatReq>,
) -> impl IntoResponse {
    match bridge.create_chat(req.title).await {
        Ok(chat) => (StatusCode::OK, Json(json!({ "ok": true, "chat": chat }))),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct SearchChatsQuery {
    q: String,
    #[serde(default)]
    destination: Option<String>,
    #[serde(default)]
    exclude_destination: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

async fn search_chat_archive(
    State(bridge): State<LiveBridge>,
    Query(q): Query<SearchChatsQuery>,
) -> impl IntoResponse {
    match bridge
        .search_chat_archive(
            q.q,
            q.destination,
            q.exclude_destination,
            q.limit.unwrap_or(12),
        )
        .await
    {
        Ok((query, hits)) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "query": query, "hits": hits })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

async fn flush_burst(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    match bridge.flush_burst().await {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

async fn update_burst_config(
    State(bridge): State<LiveBridge>,
    Json(cfg): Json<BurstConfigDto>,
) -> impl IntoResponse {
    match bridge.update_burst_config(cfg).await {
        Ok(updated) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "burst_config": updated })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

async fn seed_workspace(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    match bridge.seed_tracked_projects().await {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct ProjectReq {
    id: String,
    name: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    default_agent: Option<String>,
}

async fn register_project(
    State(bridge): State<LiveBridge>,
    Json(req): Json<ProjectReq>,
) -> impl IntoResponse {
    match bridge
        .register_project(req.id, req.name, req.summary, req.default_agent)
        .await
    {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct EnqueueReq {
    project_id: String,
    title: String,
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    priority: i32,
}

async fn enqueue_work(
    State(bridge): State<LiveBridge>,
    Json(req): Json<EnqueueReq>,
) -> impl IntoResponse {
    let prompt = if req.prompt.trim().is_empty() {
        req.title.clone()
    } else {
        req.prompt
    };
    match bridge
        .enqueue_work(req.project_id, req.title, prompt, req.priority)
        .await
    {
        Ok(work_id) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "work_id": work_id })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct ClaimReq {
    project_id: String,
}

async fn claim_next(
    State(bridge): State<LiveBridge>,
    Json(req): Json<ClaimReq>,
) -> impl IntoResponse {
    match bridge.claim_next(req.project_id).await {
        Ok(work_id) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "work_id": work_id })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct ProgressReq {
    project_id: String,
    work_id: String,
    progress: String,
}

async fn update_progress(
    State(bridge): State<LiveBridge>,
    Json(req): Json<ProgressReq>,
) -> impl IntoResponse {
    match bridge
        .update_progress(req.project_id, req.work_id, req.progress)
        .await
    {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct SteerReq {
    project_id: String,
    #[serde(default)]
    work_id: Option<String>,
    directive: String,
}

async fn steer_work(
    State(bridge): State<LiveBridge>,
    Json(req): Json<SteerReq>,
) -> impl IntoResponse {
    match bridge.steer(req.project_id, req.work_id, req.directive).await {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct CompleteReq {
    project_id: String,
    work_id: String,
    result_summary: String,
    #[serde(default)]
    updated_project_summary: Option<String>,
}

async fn complete_work(
    State(bridge): State<LiveBridge>,
    Json(req): Json<CompleteReq>,
) -> impl IntoResponse {
    match bridge
        .complete(
            req.project_id,
            req.work_id,
            req.result_summary,
            req.updated_project_summary,
        )
        .await
    {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct FailReq {
    project_id: String,
    work_id: String,
    error: String,
}

async fn fail_work(
    State(bridge): State<LiveBridge>,
    Json(req): Json<FailReq>,
) -> impl IntoResponse {
    match bridge.fail(req.project_id, req.work_id, req.error).await {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct CancelReq {
    project_id: String,
    #[serde(default)]
    work_id: Option<String>,
    reason: String,
}

async fn cancel_work(
    State(bridge): State<LiveBridge>,
    Json(req): Json<CancelReq>,
) -> impl IntoResponse {
    match bridge.cancel(req.project_id, req.work_id, req.reason).await {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct RerouteReq {
    from_project_id: String,
    work_id: String,
    to_project_id: String,
}

async fn reroute_work(
    State(bridge): State<LiveBridge>,
    Json(req): Json<RerouteReq>,
) -> impl IntoResponse {
    match bridge
        .reroute_work(req.from_project_id, req.work_id, req.to_project_id)
        .await
    {
        Ok(work_id) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "work_id": work_id })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct KbReq {
    project_id: String,
    slug: String,
    title: String,
    content: String,
}

async fn write_kb(State(bridge): State<LiveBridge>, Json(req): Json<KbReq>) -> impl IntoResponse {
    match bridge
        .write_kb(req.project_id, req.slug, req.title, req.content)
        .await
    {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct BindWorkspaceReq {
    project_id: String,
    #[serde(default)]
    worker_id: Option<String>,
    path: String,
}

async fn bind_workspace(
    State(bridge): State<LiveBridge>,
    Json(req): Json<BindWorkspaceReq>,
) -> impl IntoResponse {
    match bridge
        .bind_workspace(req.project_id, req.worker_id, req.path)
        .await
    {
        Ok(binding) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "binding": binding })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct InitScratchReq {
    project_id: String,
    #[serde(default)]
    worker_id: Option<String>,
    #[serde(default)]
    path: Option<String>,
}

async fn init_scratch_workspace(
    State(bridge): State<LiveBridge>,
    Json(req): Json<InitScratchReq>,
) -> impl IntoResponse {
    match bridge
        .init_scratch_workspace(req.project_id, req.worker_id, req.path)
        .await
    {
        Ok(binding) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "binding": binding })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
struct SyncWorkspaceReq {
    project_id: String,
    target_worker: String,
    #[serde(default)]
    source_worker: Option<String>,
    #[serde(default)]
    target_path: Option<String>,
    #[serde(default)]
    promote_primary: bool,
    #[serde(default)]
    force_overwrite: bool,
    #[serde(default = "default_true")]
    create_backup_ref: bool,
}

async fn sync_workspace(
    State(bridge): State<LiveBridge>,
    Json(req): Json<SyncWorkspaceReq>,
) -> impl IntoResponse {
    match bridge
        .sync_workspace_with_options(
            req.project_id,
            req.target_worker,
            req.source_worker,
            req.target_path,
            req.promote_primary,
            req.force_overwrite,
            req.create_backup_ref,
        )
        .await
    {
        Ok(report) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "report": report })),
        ),
        Err(err) => {
            let status = if err.to_ascii_lowercase().contains("conflict") {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(json!({ "ok": false, "error": err })))
        }
    }
}

#[derive(Deserialize)]
struct ProjectOnlyReq {
    project_id: String,
}

async fn dismiss_git_repo(
    State(bridge): State<LiveBridge>,
    Json(req): Json<ProjectOnlyReq>,
) -> impl IntoResponse {
    match bridge.dismiss_git_repo(req.project_id).await {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct PauseBuilderReq {
    project_id: String,
    paused: bool,
}

async fn set_builder_paused(
    State(bridge): State<LiveBridge>,
    Json(req): Json<PauseBuilderReq>,
) -> impl IntoResponse {
    match bridge.set_builder_paused(req.project_id, req.paused).await {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize, Default)]
struct PauseAllRuntimeReq {
    #[serde(default)]
    reason: Option<String>,
    #[serde(default = "default_pause_all_abort_active")]
    abort_active: bool,
}

fn default_pause_all_abort_active() -> bool {
    true
}

async fn get_global_pause(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    match bridge.get_global_pause().await {
        Ok(state) => (StatusCode::OK, Json(serde_json::to_value(state).unwrap_or_else(|_| json!({})))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn pause_all_runtime(
    State(bridge): State<LiveBridge>,
    body: Option<Json<PauseAllRuntimeReq>>,
) -> impl IntoResponse {
    let req = body.map(|Json(b)| b).unwrap_or(PauseAllRuntimeReq {
        reason: None,
        abort_active: true,
    });
    match bridge.pause_all(req.reason, req.abort_active).await {
        Ok(res) => (StatusCode::OK, Json(serde_json::to_value(res).unwrap_or_else(|_| json!({})))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn resume_all_runtime(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    match bridge.resume_all().await {
        Ok(res) => (StatusCode::OK, Json(serde_json::to_value(res).unwrap_or_else(|_| json!({})))),
        Err(err) => daemon_err_resp(err),
    }
}

#[derive(Deserialize)]
struct SetProjectMachineLockReq {
    project_id: String,
    locked: bool,
}

async fn set_project_machine_lock(
    State(bridge): State<LiveBridge>,
    Json(req): Json<SetProjectMachineLockReq>,
) -> impl IntoResponse {
    match bridge
        .set_project_machine_lock(req.project_id, req.locked)
        .await
    {
        Ok(val) => (StatusCode::OK, Json(json!({ "ok": true, "project": val }))),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct SetProjectFocusOrderReq {
    project_ids: Vec<String>,
}

async fn set_project_focus_order(
    State(bridge): State<LiveBridge>,
    Json(req): Json<SetProjectFocusOrderReq>,
) -> impl IntoResponse {
    match bridge.set_project_focus_order(req.project_ids).await {
        Ok(val) => (StatusCode::OK, Json(json!({ "ok": true, "result": val }))),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct SetHarnessReq {
    project_id: String,
    #[serde(default)]
    harness: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    strict_model_lock: Option<bool>,
    #[serde(default)]
    coding_min_tier: Option<String>,
    #[serde(default)]
    non_coding_flexible: Option<bool>,
    #[serde(default)]
    temporary_ttl_mins: Option<u64>,
    #[serde(default)]
    revert_on_pool_reset: Option<String>,
    #[serde(default)]
    temporary_reason: Option<String>,
    #[serde(default)]
    clear_temporary_override: bool,
}

async fn set_builder_harness(
    State(bridge): State<LiveBridge>,
    Json(req): Json<SetHarnessReq>,
) -> impl IntoResponse {
    match bridge
        .set_builder_harness_with_policy(
            req.project_id,
            req.harness,
            req.model,
            crate::bridge::SetBuilderPolicyOpts {
                strict_model_lock: req.strict_model_lock,
                coding_min_tier: req.coding_min_tier,
                non_coding_flexible: req.non_coding_flexible,
                temporary_ttl_mins: req.temporary_ttl_mins,
                revert_on_pool_reset: req.revert_on_pool_reset,
                temporary_reason: req.temporary_reason,
                clear_temporary_override: req.clear_temporary_override,
            },
        )
        .await
    {
        Ok(properties) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "properties": properties })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

async fn abort_builder(
    State(bridge): State<LiveBridge>,
    Json(req): Json<ProjectOnlyReq>,
) -> impl IntoResponse {
    match bridge.abort_builder(req.project_id).await {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct TriggerFeederReq {
    project_id: String,
    #[serde(default)]
    reason: Option<String>,
}

async fn trigger_feeder(
    State(bridge): State<LiveBridge>,
    Json(req): Json<TriggerFeederReq>,
) -> impl IntoResponse {
    match bridge.trigger_feeder(req.project_id, req.reason).await {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct ThreadsQuery {
    project_id: String,
}

async fn project_threads(
    State(bridge): State<LiveBridge>,
    Query(q): Query<ThreadsQuery>,
) -> impl IntoResponse {
    match bridge.project_threads(q.project_id).await {
        Ok((threads, live_snapshot)) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "threads": threads,
                "live_snapshot": live_snapshot,
            })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct HarnessEventsQuery {
    project_id: String,
    #[serde(default)]
    after_seq: u64,
    #[serde(default = "default_harness_events_limit")]
    limit: usize,
}

fn default_harness_events_limit() -> usize {
    200
}

async fn project_harness_events(
    State(bridge): State<LiveBridge>,
    Query(q): Query<HarnessEventsQuery>,
) -> impl IntoResponse {
    match bridge
        .project_harness_events(q.project_id, q.after_seq, q.limit)
        .await
    {
        Ok(events) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "count": events.len(),
                "events": events,
            })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

async fn project_evidence(
    State(bridge): State<LiveBridge>,
    Query(q): Query<ThreadsQuery>,
) -> impl IntoResponse {
    match bridge.project_evidence(q.project_id).await {
        Ok(evidence) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "evidence": evidence,
            })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct LeaseQuery {
    project_id: String,
    #[serde(default = "default_lease_limit")]
    limit: usize,
}

fn default_lease_limit() -> usize {
    12
}

async fn project_lease(
    State(bridge): State<LiveBridge>,
    Query(q): Query<LeaseQuery>,
) -> impl IntoResponse {
    match bridge.project_leases(q.project_id, q.limit.clamp(1, 500)).await {
        Ok((active_lease, leases, stack_revision)) => {
            let active_leases: Vec<_> = leases
                .iter()
                .filter(|l| l.state.is_open())
                .cloned()
                .collect();
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "stack_revision": stack_revision,
                    "active_lease": active_lease,
                    "active_leases": active_leases,
                    "leases": leases,
                })),
            )
        }
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct SetBuildingModelReq {
    slot: String,
    #[serde(default)]
    model: Option<String>,
}

async fn get_building_models(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    match bridge.get_building_models().await {
        Ok((models, default_model)) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "models": models,
                "default_model": default_model,
            })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

async fn set_building_model(
    State(bridge): State<LiveBridge>,
    Json(req): Json<SetBuildingModelReq>,
) -> impl IntoResponse {
    match bridge.set_building_model(req.slot, req.model).await {
        Ok((models, default_model)) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "models": models,
                "default_model": default_model,
            })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct ProjectAgentsQuery {
    project_id: String,
}

async fn list_process_contexts(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    match bridge.list_composable_contexts().await {
        Ok(mut payload) => {
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("ok".into(), Value::Bool(true));
            }
            (StatusCode::OK, Json(payload))
        }
        Err(err) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "ok": false,
                "error": err,
                "process_contexts": anvil_tools::builtin_process_contexts(),
                "contexts": [],
                "templates": anvil_tools::starter_context_templates(),
                "driving_playbooks": anvil_tools::builtin_model_driving_contexts(),
                "warning": err,
            })),
        ),
    }
}

async fn upsert_composable_context(
    State(bridge): State<LiveBridge>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    match bridge.upsert_composable_context(body).await {
        Ok(context) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "context": context })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct DeleteComposableContextReq {
    context_id: String,
}

async fn delete_composable_context(
    State(bridge): State<LiveBridge>,
    Json(body): Json<DeleteComposableContextReq>,
) -> impl IntoResponse {
    match bridge.delete_composable_context(body.context_id.clone()).await {
        Ok(deleted) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "deleted": deleted, "context_id": body.context_id })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct PreviewContextsQuery {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default = "default_preview_target")]
    target: String,
    #[serde(default)]
    harness: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    profile_id: Option<String>,
}

fn default_preview_target() -> String {
    "builders".to_string()
}

async fn preview_composed_contexts(
    State(bridge): State<LiveBridge>,
    Query(q): Query<PreviewContextsQuery>,
) -> impl IntoResponse {
    match bridge
        .preview_composed_contexts(q.project_id, q.target, q.harness, q.model, q.profile_id)
        .await
    {
        Ok(mut payload) => {
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("ok".into(), Value::Bool(true));
            }
            (StatusCode::OK, Json(payload))
        }
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct UpdateProjectContextConfigReq {
    project_id: String,
    #[serde(default)]
    default_context_policy: Option<String>,
    #[serde(default)]
    attached_contexts: Option<Vec<String>>,
    #[serde(default)]
    disabled_contexts: Option<Vec<String>>,
    #[serde(default)]
    default_skills: Option<Vec<String>>,
    #[serde(default)]
    preview_url: Option<String>,
    #[serde(default)]
    launch_hint: Option<String>,
    #[serde(default)]
    agent_tunings: Option<std::collections::BTreeMap<String, anvil_projects::ProjectAgentTuning>>,
}

async fn update_project_context_config(
    State(bridge): State<LiveBridge>,
    Json(body): Json<UpdateProjectContextConfigReq>,
) -> impl IntoResponse {
    match bridge
        .update_project_context_config(
            body.project_id,
            body.default_context_policy,
            body.attached_contexts,
            body.disabled_contexts,
            body.default_skills,
            body.preview_url,
            body.launch_hint,
            body.agent_tunings,
        )
        .await
    {
        Ok(project) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "project": project })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct ListSkillsQuery {
    #[serde(default)]
    project_id: Option<String>,
}

async fn list_available_skills(
    State(bridge): State<LiveBridge>,
    Query(q): Query<ListSkillsQuery>,
) -> impl IntoResponse {
    match bridge.list_available_skills(q.project_id).await {
        Ok(skills) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "skills": skills })),
        ),
        Err(err) => daemon_err_resp(err),
    }
}

async fn list_project_agents(
    State(bridge): State<LiveBridge>,
    Query(q): Query<ProjectAgentsQuery>,
) -> impl IntoResponse {
    match bridge.list_agent_profiles(q.project_id).await {
        Ok(profiles) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "profiles": profiles })),
        ),
        Err(err) => daemon_err_resp(err),
    }
}

async fn upsert_project_agent(
    State(bridge): State<LiveBridge>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    match bridge.upsert_agent_profile(body).await {
        Ok(profile) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "profile": profile })),
        ),
        Err(err) => daemon_err_resp(err),
    }
}

#[derive(Deserialize)]
struct DeleteProjectAgentReq {
    project_id: String,
    profile_id: String,
}

async fn delete_project_agent(
    State(bridge): State<LiveBridge>,
    Json(req): Json<DeleteProjectAgentReq>,
) -> impl IntoResponse {
    match bridge
        .delete_agent_profile(req.project_id, req.profile_id)
        .await
    {
        Ok(deleted) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "deleted": deleted })),
        ),
        Err(err) => daemon_err_resp(err),
    }
}

#[derive(Deserialize)]
struct InvokeProjectAgentReq {
    project_id: String,
    profile_id: String,
    #[serde(default)]
    directive: Option<String>,
    #[serde(default)]
    harness_override: Option<String>,
    #[serde(default)]
    model_override: Option<String>,
    #[serde(default)]
    target_url: Option<String>,
    #[serde(default)]
    launch_hint: Option<String>,
    #[serde(default)]
    target_node: Option<String>,
}

async fn invoke_project_agent(
    State(bridge): State<LiveBridge>,
    Json(req): Json<InvokeProjectAgentReq>,
) -> impl IntoResponse {
    match bridge
        .invoke_agent_profile(
            req.project_id,
            req.profile_id,
            req.directive,
            req.harness_override,
            req.model_override,
            req.target_url,
            req.launch_hint,
            req.target_node,
        )
        .await
    {
        Ok(val) => (StatusCode::OK, Json(json!({ "ok": true, "result": val }))),
        Err(err) => daemon_err_resp(err),
    }
}

#[derive(Deserialize)]
struct FireProjectSignalReq {
    project_id: String,
    #[serde(default = "default_listener_kind")]
    source_kind: String,
    source_id: String,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    profile_id: Option<String>,
}

fn default_listener_kind() -> String {
    "listener".to_string()
}

async fn fire_project_signal(
    State(bridge): State<LiveBridge>,
    Json(req): Json<FireProjectSignalReq>,
) -> impl IntoResponse {
    match bridge
        .fire_project_signal(
            req.project_id,
            req.source_kind,
            req.source_id,
            req.summary,
            req.profile_id,
        )
        .await
    {
        Ok(res) => (StatusCode::OK, Json(json!({ "ok": true, "signal": res }))),
        Err(err) => daemon_err_resp(err),
    }
}

#[derive(Deserialize)]
struct ListSchedulesQuery {
    #[serde(default)]
    project_id: Option<String>,
}

async fn list_schedules(
    State(bridge): State<LiveBridge>,
    Query(q): Query<ListSchedulesQuery>,
) -> impl IntoResponse {
    match bridge.list_scheduled_tasks(q.project_id).await {
        Ok(tasks) => (StatusCode::OK, Json(json!({ "ok": true, "tasks": tasks }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn upsert_schedule(
    State(bridge): State<LiveBridge>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    match bridge.upsert_scheduled_task(body).await {
        Ok(task) => (StatusCode::OK, Json(json!({ "ok": true, "task": task }))),
        Err(err) => daemon_err_resp(err),
    }
}

#[derive(Deserialize)]
struct TaskIdReq {
    task_id: String,
}

async fn delete_schedule(
    State(bridge): State<LiveBridge>,
    Json(req): Json<TaskIdReq>,
) -> impl IntoResponse {
    match bridge.delete_scheduled_task(req.task_id).await {
        Ok(deleted) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "deleted": deleted })),
        ),
        Err(err) => daemon_err_resp(err),
    }
}

async fn fire_schedule(
    State(bridge): State<LiveBridge>,
    Json(req): Json<TaskIdReq>,
) -> impl IntoResponse {
    match bridge.fire_scheduled_task(req.task_id).await {
        Ok(res) => (StatusCode::OK, Json(json!({ "ok": true, "result": res }))),
        Err(err) => daemon_err_resp(err),
    }
}

#[derive(Deserialize)]
struct OutboundPublishReq {
    source_component: String,
    kind: OutboundKind,
    #[serde(default)]
    content: String,
    #[serde(default)]
    facts: Option<OutboundFacts>,
    #[serde(default)]
    destination: Option<OutboundDestination>,
    #[serde(default)]
    lane: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    work_id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    requires_reply: Option<bool>,
    #[serde(default)]
    batchable: Option<bool>,
}

async fn publish_outbound(
    State(bridge): State<LiveBridge>,
    Json(req): Json<OutboundPublishReq>,
) -> impl IntoResponse {
    let mut item = match req.facts {
        Some(facts) if !facts.is_empty() => {
            let mut it = OutboundItem::from_facts(req.source_component, req.kind, facts);
            if !req.content.trim().is_empty() {
                it.content = req.content;
            }
            it
        }
        _ => OutboundItem::new(req.source_component, req.kind, req.content),
    };
    if let Some(dest) = req.destination {
        item = item.with_destination(dest);
    }
    if let Some(lane) = req.lane.filter(|s| !s.trim().is_empty()) {
        item = item.with_lane(lane);
    }
    if let Some(pid) = req.project_id.filter(|s| !s.trim().is_empty()) {
        item = item.with_project(pid);
    }
    if let Some(wid) = req.work_id.filter(|s| !s.trim().is_empty()) {
        item = item.with_work(wid);
    }
    if let Some(title) = req.title.filter(|s| !s.trim().is_empty()) {
        item = item.with_title(title);
    }
    if let Some(rr) = req.requires_reply {
        item = item.with_requires_reply(rr);
    }
    if let Some(b) = req.batchable {
        item = item.with_batchable(b);
    }
    match bridge.publish_outbound(item).await {
        Ok(id) => (StatusCode::OK, Json(json!({ "ok": true, "item_id": id }))),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

async fn flush_outbound(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    match bridge.flush_outbound().await {
        Ok(delivered) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "delivered_count": delivered.len() })),
        ),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

async fn run_queue_receipts_demo(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    match bridge.run_queue_receipts_demo().await {
        Ok(deliveries) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "delivered_count": deliveries.len(),
                "deliveries": deliveries,
            })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct FsTreeQuery {
    project_id: String,
    #[serde(default)]
    worker_id: Option<String>,
    #[serde(default)]
    workspace_path: Option<String>,
    #[serde(default)]
    worktree_path: Option<String>,
}

async fn project_fs_tree(
    State(bridge): State<LiveBridge>,
    Query(q): Query<FsTreeQuery>,
) -> impl IntoResponse {
    match bridge
        .refresh_project_fs_tree(
            &q.project_id,
            q.worker_id.as_deref(),
            q.workspace_path.as_deref(),
            q.worktree_path.as_deref(),
        )
        .await
    {
        Ok((resolved_worker_id, workspace_path, entries, worktrees)) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "project_id": q.project_id,
                "worker_id": resolved_worker_id,
                "workspace_path": workspace_path,
                "entries": entries,
                "worktrees": worktrees,
            })),
        ),
        Err(err) => daemon_err_resp(err),
    }
}

#[derive(Deserialize)]
struct FileDiffQuery {
    project_id: String,
    path: String,
    #[serde(default)]
    worker_id: Option<String>,
    #[serde(default)]
    workspace_path: Option<String>,
    #[serde(default)]
    worktree_path: Option<String>,
}

async fn project_file_diff(
    State(bridge): State<LiveBridge>,
    Query(q): Query<FileDiffQuery>,
) -> impl IntoResponse {
    match bridge
        .file_visual_diff(
            &q.project_id,
            q.worker_id.as_deref(),
            q.workspace_path.as_deref(),
            &q.path,
            q.worktree_path.as_deref(),
        )
        .await
    {
        Ok(diff) => (StatusCode::OK, Json(json!({ "ok": true, "diff": diff }))),
        Err(err) => daemon_err_resp(err),
    }
}

#[derive(Deserialize)]
struct OpenInEditorReq {
    project_id: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    editor: Option<String>,
    #[serde(default)]
    worktree_path: Option<String>,
}

async fn project_open_in_editor(
    State(bridge): State<LiveBridge>,
    Json(req): Json<OpenInEditorReq>,
) -> impl IntoResponse {
    match bridge
        .open_in_editor(
            &req.project_id,
            &req.path,
            req.editor,
            req.worktree_path.as_deref(),
        )
        .await
    {
        Ok(result) => (StatusCode::OK, Json(json!({ "ok": true, "opened": result }))),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct WorktreesQuery {
    project_id: String,
}

async fn project_worktrees(
    State(bridge): State<LiveBridge>,
    Query(q): Query<WorktreesQuery>,
) -> impl IntoResponse {
    match bridge.list_project_worktrees(&q.project_id).await {
        Ok((active_workspace_path, worktrees, desired_worktree_limit)) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "project_id": q.project_id,
                "active_workspace_path": active_workspace_path,
                "desired_worktree_limit": desired_worktree_limit,
                "worktrees": worktrees,
            })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct CheckoutWorktreeReq {
    project_id: String,
    worktree_path: String,
}

async fn checkout_project_worktree(
    State(bridge): State<LiveBridge>,
    Json(req): Json<CheckoutWorktreeReq>,
) -> impl IntoResponse {
    match bridge
        .checkout_project_worktree(&req.project_id, &req.worktree_path)
        .await
    {
        Ok((binding, worktrees, entries)) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "project_id": req.project_id,
                "binding": binding,
                "worktrees": worktrees,
                "entries": entries,
            })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct DeleteWorktreeReq {
    project_id: String,
    worktree_path: String,
    #[serde(default)]
    force: bool,
}

async fn delete_project_worktree(
    State(bridge): State<LiveBridge>,
    Json(req): Json<DeleteWorktreeReq>,
) -> impl IntoResponse {
    match bridge
        .delete_project_worktree(&req.project_id, &req.worktree_path, req.force)
        .await
    {
        Ok((active_workspace_path, worktrees, entries)) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "project_id": req.project_id,
                "deleted_path": req.worktree_path,
                "active_workspace_path": active_workspace_path,
                "worktrees": worktrees,
                "entries": entries,
            })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct WorktreePolicyReq {
    project_id: String,
    desired_worktree_limit: u8,
}

async fn set_worktree_policy(
    State(bridge): State<LiveBridge>,
    Json(req): Json<WorktreePolicyReq>,
) -> impl IntoResponse {
    match bridge
        .set_worktree_policy(&req.project_id, req.desired_worktree_limit)
        .await
    {
        Ok((properties, worktrees)) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "project_id": req.project_id,
                "desired_worktree_limit": properties.desired_worktree_limit,
                "properties": properties,
                "worktrees": worktrees,
            })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct ConsolidateWorktreeReq {
    project_id: String,
    worktree_path: String,
}

async fn consolidate_project_worktree(
    State(bridge): State<LiveBridge>,
    Json(req): Json<ConsolidateWorktreeReq>,
) -> impl IntoResponse {
    match bridge
        .consolidate_project_worktree(&req.project_id, &req.worktree_path)
        .await
    {
        Ok((work_id, source_branch, target_branch)) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "project_id": req.project_id,
                "work_id": work_id,
                "source_branch": source_branch,
                "target_branch": target_branch,
            })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

#[derive(Deserialize)]
struct CreateProfileReq {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    seed_mode: Option<String>,
    #[serde(default)]
    source_profile_id: Option<String>,
    #[serde(default)]
    source_snapshot_id: Option<String>,
    #[serde(default)]
    switch_immediately: bool,
}

#[derive(Deserialize)]
struct SwitchProfileReq {
    profile_id: String,
}

#[derive(Deserialize)]
struct UpdateProfileReq {
    profile_id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    tags: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct DeleteProfileReq {
    profile_id: String,
}

#[derive(Deserialize)]
struct CaptureSnapshotReq {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    incremental: bool,
    #[serde(default)]
    base_snapshot_id: Option<String>,
}

#[derive(Deserialize)]
struct RestoreSnapshotReq {
    snapshot_id: String,
    #[serde(default)]
    backup_current: bool,
}

#[derive(Deserialize)]
struct UpdateSnapshotReq {
    snapshot_id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    tags: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct DeleteSnapshotReq {
    snapshot_id: String,
}

async fn list_profiles(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    match bridge.list_profiles().await {
        Ok(catalog) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "catalog": catalog })),
        ),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err })),
        ),
    }
}

async fn create_profile(
    State(bridge): State<LiveBridge>,
    Json(req): Json<CreateProfileReq>,
) -> impl IntoResponse {
    let seed_mode = match req.seed_mode.as_deref() {
        Some(raw) => match anvil_protocol::ProfileSeedMode::parse_loose(raw) {
            Some(m) => m,
            None => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "error": format!("unknown seed_mode '{raw}' (expected blank|seeded_fixtures|clone_current|clone_profile|from_snapshot)")
                    })),
                );
            }
        },
        None => anvil_protocol::ProfileSeedMode::Blank,
    };
    match bridge
        .create_profile(
            req.name,
            req.description,
            req.tags,
            seed_mode,
            req.source_profile_id,
            req.source_snapshot_id,
            req.switch_immediately,
        )
        .await
    {
        Ok(catalog) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "catalog": catalog })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

async fn switch_profile(
    State(bridge): State<LiveBridge>,
    Json(req): Json<SwitchProfileReq>,
) -> impl IntoResponse {
    match bridge.switch_profile(&req.profile_id).await {
        Ok(catalog) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "catalog": catalog })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

async fn update_profile(
    State(bridge): State<LiveBridge>,
    Json(req): Json<UpdateProfileReq>,
) -> impl IntoResponse {
    match bridge
        .update_profile(&req.profile_id, req.name, req.description, req.tags)
        .await
    {
        Ok(profile) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "profile": profile })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

async fn delete_profile(
    State(bridge): State<LiveBridge>,
    Json(req): Json<DeleteProfileReq>,
) -> impl IntoResponse {
    match bridge.delete_profile(&req.profile_id).await {
        Ok(catalog) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "catalog": catalog })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

async fn capture_snapshot(
    State(bridge): State<LiveBridge>,
    Json(req): Json<CaptureSnapshotReq>,
) -> impl IntoResponse {
    match bridge
        .capture_snapshot_with_options(
            req.name,
            req.description,
            req.tags,
            req.incremental,
            req.base_snapshot_id,
        )
        .await
    {
        Ok(snapshot) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "snapshot": snapshot })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": err }))),
    }
}

async fn restore_snapshot(
    State(bridge): State<LiveBridge>,
    Json(req): Json<RestoreSnapshotReq>,
) -> impl IntoResponse {
    match bridge
        .restore_snapshot(&req.snapshot_id, req.backup_current)
        .await
    {
        Ok(catalog) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "catalog": catalog })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

async fn update_snapshot(
    State(bridge): State<LiveBridge>,
    Json(req): Json<UpdateSnapshotReq>,
) -> impl IntoResponse {
    match bridge
        .update_snapshot(&req.snapshot_id, req.name, req.description, req.tags)
        .await
    {
        Ok(snapshot) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "snapshot": snapshot })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

async fn delete_snapshot(
    State(bridge): State<LiveBridge>,
    Json(req): Json<DeleteSnapshotReq>,
) -> impl IntoResponse {
    match bridge.delete_snapshot(&req.snapshot_id).await {
        Ok(catalog) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "catalog": catalog })),
        ),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

async fn reset_all(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    match bridge.reset().await {
        Ok(recovery_snapshot_id) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "recovery_snapshot_id": recovery_snapshot_id,
            })),
        ),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

/// Explicit WebSocket message/frame caps enforced on Studio `/ws` (`H11`).
const STUDIO_WS_MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
const STUDIO_WS_MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
const STUDIO_WS_SEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

async fn ws_upgrade(
    ws: WebSocketUpgrade,
    State(bridge): State<LiveBridge>,
    headers: HeaderMap,
) -> impl IntoResponse {
    // C2 / H10: Defense-in-depth CSWSH check on WebSocket upgrade handler itself.
    if let Some(origin) = headers.get(header::ORIGIN) {
        if !is_allowed_studio_origin(origin) {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "ok": false, "error": "forbidden WebSocket origin" })),
            )
                .into_response();
        }
    } else if is_cross_site_fetch_metadata(&headers)
        && headers.get(header::AUTHORIZATION).is_none()
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "forbidden cross-site WebSocket handshake" })),
        )
            .into_response();
    }
    ws.max_message_size(STUDIO_WS_MAX_MESSAGE_BYTES)
        .max_frame_size(STUDIO_WS_MAX_FRAME_BYTES)
        .on_upgrade(move |socket| handle_ws(socket, bridge))
        .into_response()
}

#[derive(Debug, Deserialize, Default)]
struct QuotasQuery {
    #[serde(default)]
    refresh: bool,
}

async fn get_cluster_doctor(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    match bridge.get_cluster_doctor().await {
        Ok(report) => (StatusCode::OK, Json(json!({ "ok": true, "doctor": report }))),
        Err(err) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

async fn inspect_quotas(
    State(bridge): State<LiveBridge>,
    Query(q): Query<QuotasQuery>,
) -> impl IntoResponse {
    match bridge.inspect_subscription_quotas(q.refresh).await {
        Ok(snap) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "quotas": snap })),
        ),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

#[derive(Debug, Deserialize, Default)]
struct ResourcesQuery {
    #[serde(default)]
    node: Option<String>,
}

async fn inspect_resources(
    State(bridge): State<LiveBridge>,
    Query(q): Query<ResourcesQuery>,
) -> impl IntoResponse {
    match bridge.inspect_node_resources(q.node.as_deref()).await {
        Ok(snap) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "resources": snap })),
        ),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

#[derive(Debug, Deserialize, Default)]
struct GoalsDaysQuery {
    #[serde(default)]
    days: Option<u32>,
}

async fn get_goals_overview_api(
    State(bridge): State<LiveBridge>,
    Query(q): Query<GoalsDaysQuery>,
) -> impl IntoResponse {
    match bridge.goal_director_overview(q.days.unwrap_or(7)).await {
        Ok(overview) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "overview": overview })),
        ),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

async fn upsert_global_goal_api(
    State(bridge): State<LiveBridge>,
    Json(goal): Json<anvil_protocol::GlobalGoalDto>,
) -> impl IntoResponse {
    match bridge.upsert_global_goal(goal).await {
        Ok(saved) => (StatusCode::OK, Json(json!({ "ok": true, "goal": saved }))),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

#[derive(Debug, Deserialize)]
struct DeleteGoalBody {
    goal_id: String,
}

async fn delete_global_goal_api(
    State(bridge): State<LiveBridge>,
    Json(body): Json<DeleteGoalBody>,
) -> impl IntoResponse {
    match bridge.delete_global_goal(body.goal_id).await {
        Ok(message) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "message": message })),
        ),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

async fn update_goal_director_config_api(
    State(bridge): State<LiveBridge>,
    Json(config): Json<anvil_protocol::GoalDirectorConfigDto>,
) -> impl IntoResponse {
    match bridge.update_goal_director_config(config).await {
        Ok(saved) => (StatusCode::OK, Json(json!({ "ok": true, "config": saved }))),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

async fn get_model_expertise_kb_api(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    match bridge.get_model_expertise_kb().await {
        Ok(kb) => (StatusCode::OK, Json(json!({ "ok": true, "kb": kb }))),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

async fn update_model_expertise_kb_api(
    State(bridge): State<LiveBridge>,
    Json(kb): Json<anvil_protocol::ModelExpertiseKbDto>,
) -> impl IntoResponse {
    match bridge.update_model_expertise_kb(kb).await {
        Ok(saved) => (StatusCode::OK, Json(json!({ "ok": true, "kb": saved }))),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

#[derive(Debug, Deserialize, Default)]
struct SweepReqBody {
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    force: bool,
}

async fn trigger_goal_director_sweep_api(
    State(bridge): State<LiveBridge>,
    Json(body): Json<SweepReqBody>,
) -> impl IntoResponse {
    match bridge
        .trigger_goal_director_sweep(body.reason, body.force)
        .await
    {
        Ok(result) => (StatusCode::OK, Json(json!({ "ok": true, "result": result }))),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

async fn list_quota_drains_api(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    match bridge.list_quota_drains().await {
        Ok(drains) => (StatusCode::OK, Json(json!({ "ok": true, "drains": drains }))),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

async fn upsert_quota_drain_api(
    State(bridge): State<LiveBridge>,
    Json(drain): Json<anvil_protocol::QuotaDrainCampaignDto>,
) -> impl IntoResponse {
    match bridge.upsert_quota_drain(drain).await {
        Ok(saved) => (StatusCode::OK, Json(json!({ "ok": true, "drain": saved }))),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

async fn ingest_quota_reset_notice_api(
    State(bridge): State<LiveBridge>,
    Json(request): Json<anvil_protocol::QuotaResetNoticeIngestRequestDto>,
) -> impl IntoResponse {
    match bridge.ingest_quota_reset_notice(request).await {
        Ok(saved) => (StatusCode::OK, Json(json!({ "ok": true, "drain": saved }))),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

#[derive(Debug, Deserialize)]
struct CancelDrainReqBody {
    drain_id: String,
    #[serde(default)]
    reason: Option<String>,
}

async fn cancel_quota_drain_api(
    State(bridge): State<LiveBridge>,
    Json(body): Json<CancelDrainReqBody>,
) -> impl IntoResponse {
    match bridge.cancel_quota_drain(body.drain_id, body.reason).await {
        Ok(saved) => (StatusCode::OK, Json(json!({ "ok": true, "drain": saved }))),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

#[derive(Debug, Deserialize)]
struct DeleteDrainReqBody {
    drain_id: String,
}

async fn delete_quota_drain_api(
    State(bridge): State<LiveBridge>,
    Json(body): Json<DeleteDrainReqBody>,
) -> impl IntoResponse {
    match bridge.delete_quota_drain(body.drain_id).await {
        Ok(message) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "message": message })),
        ),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

#[derive(Debug, Deserialize)]
struct VetoDispatchReqBody {
    dispatch_id: String,
    #[serde(default)]
    reason: Option<String>,
}

async fn veto_goal_dispatch_api(
    State(bridge): State<LiveBridge>,
    Json(body): Json<VetoDispatchReqBody>,
) -> impl IntoResponse {
    match bridge.veto_goal_dispatch(body.dispatch_id, body.reason).await {
        Ok(dispatch) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "dispatch": dispatch })),
        ),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

#[derive(Debug, Deserialize)]
struct ExecDispatchReqBody {
    dispatch_id: String,
}

async fn execute_goal_dispatch_now_api(
    State(bridge): State<LiveBridge>,
    Json(body): Json<ExecDispatchReqBody>,
) -> impl IntoResponse {
    match bridge.execute_goal_dispatch_now(body.dispatch_id).await {
        Ok(dispatch) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "dispatch": dispatch })),
        ),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

#[derive(Debug, Deserialize)]
struct StudioQuestionsQuery {
    #[serde(default)]
    destination: Option<String>,
    #[serde(default)]
    include_resolved: bool,
}

async fn list_question_prompts_api(
    State(bridge): State<LiveBridge>,
    Query(q): Query<StudioQuestionsQuery>,
) -> impl IntoResponse {
    match bridge
        .list_question_prompts(q.destination, q.include_resolved)
        .await
    {
        Ok(prompts) => {
            let viz_prompts: Vec<_> = prompts
                .iter()
                .map(crate::daemon_attach::question_prompt_dto_to_viz)
                .collect();
            (
                StatusCode::OK,
                Json(json!({ "ok": true, "prompts": viz_prompts })),
            )
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

#[derive(Debug, Deserialize)]
struct StudioAnswerQuestionBody {
    answers: Vec<anvil_protocol::QuestionAnswerDto>,
    #[serde(default)]
    destination: Option<String>,
}

async fn answer_question_api(
    State(bridge): State<LiveBridge>,
    Path(id): Path<String>,
    Json(body): Json<StudioAnswerQuestionBody>,
) -> impl IntoResponse {
    match bridge
        .answer_question(id, body.answers, body.destination)
        .await
    {
        Ok(prompt) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "prompt": crate::daemon_attach::question_prompt_dto_to_viz(&prompt)
            })),
        ),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

#[derive(Debug, Deserialize)]
struct StudioDismissQuestionBody {
    #[serde(default)]
    reason: Option<String>,
}

async fn dismiss_question_api(
    State(bridge): State<LiveBridge>,
    Path(id): Path<String>,
    body: Option<Json<StudioDismissQuestionBody>>,
) -> impl IntoResponse {
    let reason = body.and_then(|Json(b)| b.reason);
    match bridge.dismiss_question(id, reason).await {
        Ok(prompt) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "prompt": crate::daemon_attach::question_prompt_dto_to_viz(&prompt)
            })),
        ),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

async fn get_daily_usage_api(
    State(bridge): State<LiveBridge>,
    Query(q): Query<GoalsDaysQuery>,
) -> impl IntoResponse {
    match bridge.daily_usage_analytics(q.days.unwrap_or(7)).await {
        Ok(analytics) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "analytics": analytics })),
        ),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

async fn handle_ws(mut socket: WebSocket, bridge: LiveBridge) {
    let mut rx = bridge.subscribe();

    let snap = bridge.snapshot().await;
    if let Ok(text) = serde_json::to_string(&snap)
        && tokio::time::timeout(
            STUDIO_WS_SEND_TIMEOUT,
            socket.send(Message::Text(text.into())),
        )
        .await
        .map_or(true, |r| r.is_err())
    {
        return;
    }

    loop {
        tokio::select! {
            msg = rx.recv() => {
                match msg {
                    Ok(wire) => {
                        if let Ok(text) = serde_json::to_string(&wire)
                            && tokio::time::timeout(
                                STUDIO_WS_SEND_TIMEOUT,
                                socket.send(Message::Text(text.into())),
                            )
                            .await
                            .map_or(true, |r| r.is_err())
                        {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        let snap = bridge.snapshot().await;
                        if let Ok(text) = serde_json::to_string(&snap)
                            && tokio::time::timeout(
                                STUDIO_WS_SEND_TIMEOUT,
                                socket.send(Message::Text(text.into())),
                            )
                            .await
                            .map_or(true, |r| r.is_err())
                        {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    Some(Ok(Message::Ping(p))) => {
                        if tokio::time::timeout(
                            STUDIO_WS_SEND_TIMEOUT,
                            socket.send(Message::Pong(p)),
                        )
                        .await
                        .map_or(true, |r| r.is_err())
                        {
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}


#[derive(Debug, Deserialize)]
struct BuildingDebugQuery {
    #[serde(default = "default_debug_limit")]
    limit: usize,
}
fn default_debug_limit() -> usize {
    25
}

#[derive(Debug, Deserialize)]
struct ContextCompositionQuery {
    project_id: Option<String>,
    #[serde(default = "default_target_role")]
    target_role: String,
    harness: Option<String>,
}
fn default_target_role() -> String {
    "project_manager".to_string()
}

#[derive(Debug, Deserialize)]
struct TraceListQuery {
    #[serde(default = "default_trace_limit")]
    limit: usize,
}
fn default_trace_limit() -> usize {
    30
}

#[derive(Debug, Deserialize)]
struct OptionalProjectQuery {
    project_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct InterventionsQuery {
    project_id: Option<String>,
    #[serde(default = "default_debug_limit")]
    limit: usize,
}

#[derive(Debug, Deserialize)]
struct CapacityQuery {
    #[serde(default)]
    refresh: bool,
}

#[derive(Debug, Deserialize)]
struct ReopenWorkBody {
    reason: String,
}

#[derive(Debug, Deserialize)]
struct ReviewWorkBody {
    accepted: bool,
    note: Option<String>,
}

#[derive(Debug, Deserialize)]
struct UpdateWorkScopeBody {
    title: Option<String>,
    prompt: Option<String>,
    priority: Option<i32>,
    depends_on: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct CaptureCheckpointBody {
    project_id: String,
    thread_id: Option<String>,
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ResumeCheckpointBody {
    target_worker_id: Option<String>,
    target_harness: Option<String>,
    target_model: Option<String>,
    extra_instructions: Option<String>,
}

#[derive(Debug, Deserialize)]
struct BranchFromHistoryBody {
    name: String,
    source_snapshot_id: Option<String>,
    up_to_seq: Option<u64>,
    description: Option<String>,
    #[serde(default)]
    switch_immediately: bool,
}

fn require_daemon(bridge: &LiveBridge) -> Result<&anvil_agentd::DaemonClient, (StatusCode, Json<Value>)> {
    bridge.daemon_client().ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "ok": false, "error": "This workbench endpoint requires an attached anvil-agentd daemon" })),
        )
    })
}

async fn inspect_building_execution_api(
    State(bridge): State<LiveBridge>,
    Path(building_id): Path<String>,
    Query(q): Query<BuildingDebugQuery>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.inspect_building_execution(&building_id, q.limit).await {
        Ok(snap) => (StatusCode::OK, Json(json!({ "ok": true, "snapshot": snap }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn inspect_context_composition_api(
    State(bridge): State<LiveBridge>,
    Query(q): Query<ContextCompositionQuery>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli
        .inspect_context_composition(q.project_id, &q.target_role, q.harness)
        .await
    {
        Ok(report) => (StatusCode::OK, Json(json!({ "ok": true, "report": report }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn list_system_prompts_api(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.list_system_prompts().await {
        Ok(catalog) => (StatusCode::OK, Json(json!({ "ok": true, "catalog": catalog }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn list_message_traces_api(
    State(bridge): State<LiveBridge>,
    Query(q): Query<TraceListQuery>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.list_recent_message_traces(q.limit).await {
        Ok(traces) => (StatusCode::OK, Json(json!({ "ok": true, "traces": traces }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn get_message_trace_api(
    State(bridge): State<LiveBridge>,
    Path(message_id): Path<String>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.get_message_trace(&message_id).await {
        Ok(trace) => (StatusCode::OK, Json(json!({ "ok": true, "trace": trace }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn get_execution_inbox_api(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.get_execution_inbox().await {
        Ok(inbox) => (StatusCode::OK, Json(json!({ "ok": true, "inbox": inbox }))),
        Err(err) => daemon_err_resp(err),
    }
}

#[derive(Deserialize)]
struct DismissInboxEntryBody {
    entry_id: String,
    #[serde(default)]
    fingerprint: Option<String>,
    #[serde(default)]
    snooze_secs: Option<u64>,
}

async fn dismiss_inbox_entry_api(
    State(bridge): State<LiveBridge>,
    Json(body): Json<DismissInboxEntryBody>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli
        .dismiss_inbox_entry(&body.entry_id, body.fingerprint, body.snooze_secs)
        .await
    {
        Ok(message) => (StatusCode::OK, Json(json!({ "ok": true, "message": message }))),
        Err(err) => daemon_err_resp(err),
    }
}

#[derive(Deserialize, Default)]
struct TriggerInboxCurationBody {
    #[serde(default = "default_true_curate")]
    force: bool,
}

fn default_true_curate() -> bool {
    true
}

async fn trigger_inbox_curation_api(
    State(bridge): State<LiveBridge>,
    body: Option<Json<TriggerInboxCurationBody>>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let force = body.map(|b| b.0.force).unwrap_or(true);
    match cli.trigger_inbox_curation(force).await {
        Ok(inbox) => (StatusCode::OK, Json(json!({ "ok": true, "inbox": inbox }))),
        Err(err) => daemon_err_resp(err),
    }
}

#[derive(Deserialize)]
struct RestoreInboxCurationBody {
    entry_id: String,
}

async fn restore_inbox_curation_api(
    State(bridge): State<LiveBridge>,
    Json(body): Json<RestoreInboxCurationBody>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.restore_inbox_curation(&body.entry_id).await {
        Ok(inbox) => (StatusCode::OK, Json(json!({ "ok": true, "inbox": inbox }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn get_inbox_steward_config_api(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.get_inbox_steward_config().await {
        Ok(config) => (StatusCode::OK, Json(json!({ "ok": true, "config": config }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn update_inbox_steward_config_api(
    State(bridge): State<LiveBridge>,
    Json(config): Json<anvil_protocol::InboxStewardConfigDto>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.update_inbox_steward_config(config).await {
        Ok(saved) => (StatusCode::OK, Json(json!({ "ok": true, "config": saved }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn get_voice_config_api(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.get_voice_config().await {
        Ok(config) => (StatusCode::OK, Json(json!({ "ok": true, "config": config }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn update_voice_config_api(
    State(bridge): State<LiveBridge>,
    Json(update): Json<anvil_protocol::VoiceConfigUpdateDto>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.update_voice_config(update).await {
        Ok(config) => (StatusCode::OK, Json(json!({ "ok": true, "config": config }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn get_voice_agenda_api(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.get_voice_agenda().await {
        Ok(agenda) => (StatusCode::OK, Json(json!({ "ok": true, "agenda": agenda }))),
        Err(err) => daemon_err_resp(err),
    }
}

#[derive(Deserialize, Default)]
struct StartVoiceSessionApiBody {
    #[serde(default)]
    entity_id: Option<String>,
    #[serde(default)]
    provider: Option<anvil_protocol::VoiceProviderKind>,
    #[serde(default)]
    channel: Option<anvil_protocol::VoiceCallChannel>,
    #[serde(default)]
    trigger_reason: Option<String>,
}

async fn start_voice_session_api(
    State(bridge): State<LiveBridge>,
    body: Option<Json<StartVoiceSessionApiBody>>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let b = body.map(|j| j.0).unwrap_or_default();
    match cli
        .start_voice_session(b.entity_id, b.provider, b.channel, b.trigger_reason)
        .await
    {
        Ok(session) => (StatusCode::OK, Json(json!({ "ok": true, "session": session }))),
        Err(err) => daemon_err_resp(err),
    }
}

#[derive(Deserialize)]
struct ExecuteVoiceToolApiBody {
    call_id: String,
    tool_name: String,
    #[serde(default)]
    arguments: Value,
}

async fn execute_voice_tool_api(
    State(bridge): State<LiveBridge>,
    Json(body): Json<ExecuteVoiceToolApiBody>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli
        .execute_voice_tool(&body.call_id, &body.tool_name, body.arguments)
        .await
    {
        Ok(result) => (StatusCode::OK, Json(json!({ "ok": result.ok, "result": result }))),
        Err(err) => daemon_err_resp(err),
    }
}

#[derive(Deserialize, Default)]
struct EndVoiceSessionApiBody {
    #[serde(default)]
    summary: Option<String>,
}

async fn end_voice_session_api(
    State(bridge): State<LiveBridge>,
    Path(call_id): Path<String>,
    body: Option<Json<EndVoiceSessionApiBody>>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli
        .end_voice_session(&call_id, body.and_then(|j| j.0.summary))
        .await
    {
        Ok(call) => (StatusCode::OK, Json(json!({ "ok": true, "call": call }))),
        Err(err) => daemon_err_resp(err),
    }
}

#[derive(Deserialize, Default)]
struct PlaceOutboundVoiceCallApiBody {
    #[serde(default)]
    entity_id: Option<String>,
    #[serde(default)]
    provider: Option<anvil_protocol::VoiceProviderKind>,
    #[serde(default)]
    phone_number: Option<String>,
    #[serde(default)]
    trigger_reason: Option<String>,
}

async fn place_outbound_voice_call_api(
    State(bridge): State<LiveBridge>,
    body: Option<Json<PlaceOutboundVoiceCallApiBody>>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let b = body.map(|j| j.0).unwrap_or_default();
    match cli
        .place_outbound_voice_call(b.entity_id, b.provider, b.phone_number, b.trigger_reason)
        .await
    {
        Ok(call) => (StatusCode::OK, Json(json!({ "ok": true, "call": call }))),
        Err(err) => daemon_err_resp(err),
    }
}

#[derive(Deserialize, Default)]
struct ListVoiceCallsApiQuery {
    #[serde(default)]
    limit: Option<usize>,
}

async fn list_voice_calls_api(
    State(bridge): State<LiveBridge>,
    Query(q): Query<ListVoiceCallsApiQuery>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.list_voice_calls(q.limit.unwrap_or(20).clamp(1, 50)).await {
        Ok(calls) => (StatusCode::OK, Json(json!({ "ok": true, "calls": calls }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn resolve_pending_reply_api(
    State(bridge): State<LiveBridge>,
    Path(message_id): Path<String>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.resolve_pending_reply(&message_id).await {
        Ok(message) => (StatusCode::OK, Json(json!({ "ok": true, "message": message }))),
        Err(err) => daemon_err_resp(err),
    }
}

#[derive(Deserialize)]
struct WorkItemsQuery {
    #[serde(alias = "project")]
    project_id: Option<String>,
    #[serde(alias = "work_id")]
    work_item_id: Option<String>,
}

async fn list_all_work_items_api(
    State(bridge): State<LiveBridge>,
    Query(q): Query<WorkItemsQuery>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.list_work_items_filtered(q.project_id, q.work_item_id).await {
        Ok(val) => (StatusCode::OK, Json(json!({ "ok": true, "items": val["items"] }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn get_work_item_detail_api(
    State(bridge): State<LiveBridge>,
    Path((project_id, work_item_id)): Path<(String, String)>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.get_work_item_detail(&project_id, &work_item_id).await {
        Ok(detail) => (StatusCode::OK, Json(json!({ "ok": true, "detail": detail }))),
        Err(err) => daemon_err_resp(err),
    }
}

/// Resolve canonical `anvil-agentd` data directory roots for artifact/evidence jailing (`H14`).
/// Prefers `ANVIL_AGENTD_DATA_DIR`, falling back to `ANVIL_DATA_DIR` only if unset, plus standard
/// user data directory and dedicated `anvil-agentd` tempdir subdir (NEVER bare `/tmp`).
fn resolve_agentd_data_dir_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(dir) = std::env::var("ANVIL_AGENTD_DATA_DIR")
        && !dir.trim().is_empty()
    {
        roots.push(PathBuf::from(dir.trim()));
    } else if let Ok(dir) = std::env::var("ANVIL_DATA_DIR")
        && !dir.trim().is_empty()
    {
        roots.push(PathBuf::from(dir.trim()));
    }
    if let Some(home) = std::env::var_os("HOME") {
        roots.push(PathBuf::from(home).join(".local/share/anvil-agentd"));
    }
    roots.push(std::env::temp_dir().join("anvil-agentd"));
    roots
}

fn is_active_web_content(mime: &str, ext: &str) -> bool {
    let base_mime = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let ext_lower = ext.trim().to_ascii_lowercase();
    matches!(
        base_mime.as_str(),
        "text/html"
            | "application/xhtml+xml"
            | "image/svg+xml"
            | "application/javascript"
            | "text/javascript"
            | "application/ecmascript"
            | "text/ecmascript"
            | "text/xml"
            | "application/xml"
    ) || matches!(
        ext_lower.as_str(),
        "html" | "htm" | "xhtml" | "svg" | "js" | "mjs" | "cjs" | "xml"
    )
}

fn sanitize_download_filename(raw: &str, fallback_ext: &str) -> String {
    let safe: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .take(64)
        .collect();
    let trimmed = safe.trim_matches(|c| c == '-' || c == '.');
    if trimmed.is_empty() {
        format!("artifact.{fallback_ext}")
    } else {
        trimmed.to_string()
    }
}

fn apply_artifact_security_headers(
    resp_headers: &mut HeaderMap,
    mime: &str,
    ext: &str,
    explicit_download_name: Option<String>,
    fallback_file_name: &str,
) {
    resp_headers.insert(
        HEADER_X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    resp_headers.insert(
        HEADER_CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; sandbox"),
    );
    let disposition_name = if let Some(name) = explicit_download_name {
        Some(name)
    } else if is_active_web_content(mime, ext) {
        Some(sanitize_download_filename(fallback_file_name, if ext.is_empty() { "bin" } else { ext }))
    } else {
        None
    };
    if let Some(fname) = disposition_name
        && let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{fname}\""))
    {
        resp_headers.insert(header::CONTENT_DISPOSITION, v);
    }
}

fn is_safe_workspace_evidence_path(canonical: &FsPath, canon_workspace_root: &FsPath, ext: &str) -> bool {
    let Ok(rel) = canonical.strip_prefix(canon_workspace_root) else {
        return false;
    };
    // Block all dot-files and dot-directories inside project workspaces (`.env`, `.git/config`, etc.).
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => {
                if seg.to_string_lossy().starts_with('.') {
                    return false;
                }
            }
            _ => return false,
        }
    }
    // Only allow safe non-secret evidence media/documents from workspace roots.
    matches!(
        ext,
        "png"
            | "jpg"
            | "jpeg"
            | "webp"
            | "gif"
            | "bmp"
            | "avif"
            | "svg"
            | "mp4"
            | "m4v"
            | "webm"
            | "mov"
            | "mp3"
            | "wav"
            | "pdf"
    )
}

#[derive(Debug, Deserialize)]
struct EvidenceArtifactQuery {
    path: String,
}

async fn get_evidence_artifact_api(
    State(bridge): State<LiveBridge>,
    Query(q): Query<EvidenceArtifactQuery>,
) -> impl IntoResponse {
    let raw = q.path.trim();
    if raw.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "missing artifact path" })),
        )
            .into_response();
    }
    let candidate = PathBuf::from(raw);
    let Ok(canonical) = std::fs::canonicalize(&candidate) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "artifact file not found" })),
        )
            .into_response();
    };
    if !canonical.is_file() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "artifact path is not a file" })),
        )
            .into_response();
    }

    let ext = canonical
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    // H14: Security jail — NEVER include bare `/tmp`. Allow dedicated Anvil evidence/artifact/viz
    // roots, or non-hidden safe media/PDF evidence files inside registered project workspaces.
    let mut dedicated_roots: Vec<PathBuf> = Vec::new();
    for data_root in resolve_agentd_data_dir_roots() {
        dedicated_roots.push(data_root.join("evidence"));
        dedicated_roots.push(data_root.join("artifacts"));
    }
    if let Ok(viz_dir) = std::env::var("ANVIL_VIZ_DATA_DIR")
        && !viz_dir.trim().is_empty()
    {
        dedicated_roots.push(PathBuf::from(viz_dir.trim()));
    }
    if let Some(home) = std::env::var_os("HOME") {
        dedicated_roots.push(PathBuf::from(home).join(".local/share/anvil-viz"));
    }
    let in_dedicated = dedicated_roots.iter().any(|root| {
        std::fs::canonicalize(root)
            .map(|cr| canonical.starts_with(&cr))
            .unwrap_or(false)
    });
    let in_safe_workspace = if in_dedicated {
        false
    } else {
        let ws_roots = bridge.allowed_workspace_roots().await;
        ws_roots.iter().any(|root| {
            std::fs::canonicalize(root)
                .map(|cr| is_safe_workspace_evidence_path(&canonical, &cr, &ext))
                .unwrap_or(false)
        })
    };
    if !in_dedicated && !in_safe_workspace {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "artifact path is outside allowed evidence roots or blocked by workspace secret filter" })),
        )
            .into_response();
    }

    let Ok(file_meta) = tokio::fs::metadata(&canonical).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "artifact metadata unavailable" })),
        )
            .into_response();
    };
    let Ok(file) = tokio::fs::File::open(&canonical).await else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": "failed to open artifact file" })),
        )
            .into_response();
    };

    let content_type = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "avif" => "image/avif",
        "svg" => "image/svg+xml",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "pdf" => "application/pdf",
        "json" => "application/json",
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" | "cjs" => "application/javascript; charset=utf-8",
        "md" | "txt" | "log" | "diff" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    };
    let fallback_name = canonical
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("evidence");

    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    if let Ok(v) = HeaderValue::from_str(&file_meta.len().to_string()) {
        resp_headers.insert(header::CONTENT_LENGTH, v);
    }
    resp_headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=300"),
    );
    apply_artifact_security_headers(&mut resp_headers, content_type, &ext, None, fallback_name);

    let stream = ReaderStream::new(file);
    (StatusCode::OK, resp_headers, Body::from_stream(stream)).into_response()
}

#[derive(Debug, Deserialize)]
struct ListArtifactsQuery {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    include_purged: bool,
    #[serde(default)]
    limit: Option<usize>,
}

async fn list_project_artifacts_api(
    State(bridge): State<LiveBridge>,
    Query(q): Query<ListArtifactsQuery>,
) -> impl IntoResponse {
    match bridge
        .list_project_artifacts(q.project_id, q.include_purged, q.limit)
        .await
    {
        Ok(data) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "artifacts": data.get("artifacts").cloned().unwrap_or_else(|| json!([])),
                "storage_root": data.get("storage_root").cloned(),
            })),
        ),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

#[derive(Debug, Deserialize)]
struct ArtifactContentQuery {
    #[serde(default)]
    download: Option<String>,
}

/// Parse an HTTP `Range: bytes=START-END` header into inclusive `(start, end)` bounds.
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
        let start = total_len.saturating_sub(suffix);
        return Some((start, total_len - 1));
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

async fn stream_project_artifact_content_api(
    State(bridge): State<LiveBridge>,
    Path((project_id, artifact_id)): Path<(String, String)>,
    Query(q): Query<ArtifactContentQuery>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let meta = match bridge
        .get_project_artifact(project_id.clone(), artifact_id.clone())
        .await
    {
        Ok(v) => v,
        Err(err) => {
            let status = if err.to_ascii_lowercase().contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_GATEWAY
            };
            return (status, Json(json!({ "ok": false, "error": err }))).into_response();
        }
    };

    let artifact = &meta["artifact"];
    let purged = artifact["purged_at"].as_str().is_some();
    let exists = meta["exists"].as_bool().unwrap_or(false);
    let Some(raw_path) = meta["file_path"].as_str().filter(|s| !s.is_empty()) else {
        return (
            StatusCode::GONE,
            Json(json!({
                "ok": false,
                "purged": true,
                "error": "artifact was purged per retention policy"
            })),
        )
            .into_response();
    };
    if purged || !exists {
        return (
            StatusCode::GONE,
            Json(json!({
                "ok": false,
                "purged": true,
                "error": "artifact expired and was purged per retention policy"
            })),
        )
            .into_response();
    }

    let Ok(canonical) = std::fs::canonicalize(raw_path) else {
        return (
            StatusCode::GONE,
            Json(json!({
                "ok": false,
                "purged": true,
                "error": "artifact file is no longer on disk (purged)"
            })),
        )
            .into_response();
    };
    if !canonical.is_file() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "artifact path is not a file" })),
        )
            .into_response();
    }

    // H14: Security jail — only serve files inside Anvil's dedicated artifact storage roots
    // (`ANVIL_AGENTD_DATA_DIR` / `ANVIL_DATA_DIR` fallback / `$HOME/.local/share/anvil-agentd` /
    // `<temp>/anvil-agentd/artifacts`). NEVER allow bare `/tmp`.
    let allowed_roots: Vec<PathBuf> = resolve_agentd_data_dir_roots()
        .into_iter()
        .map(|r| r.join("artifacts"))
        .collect();
    let allowed = allowed_roots.iter().any(|root| {
        std::fs::canonicalize(root)
            .map(|cr| canonical.starts_with(&cr))
            .unwrap_or(false)
    });
    if !allowed {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "artifact path outside allowed artifact storage root" })),
        )
            .into_response();
    }

    let mime_str = artifact["mime_type"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("application/octet-stream")
        .to_string();
    let content_type_val = HeaderValue::from_str(&mime_str)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    let ext = canonical
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("bin")
        .to_ascii_lowercase();

    let Ok(file_meta) = tokio::fs::metadata(&canonical).await else {
        return (
            StatusCode::GONE,
            Json(json!({ "ok": false, "purged": true, "error": "artifact file unreadable" })),
        )
            .into_response();
    };
    let total_len = file_meta.len();

    let range_header = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    let fallback_name = {
        let raw_title = artifact["title"].as_str().unwrap_or(&artifact_id);
        let safe = sanitize_download_filename(raw_title, &ext);
        if safe.ends_with(&format!(".{ext}")) {
            safe
        } else {
            format!("{safe}.{ext}")
        }
    };
    let download_name = q
        .download
        .as_deref()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .then(|| fallback_name.clone());

    if let Some(raw_range) = range_header {
        let Some((start, end)) = parse_http_byte_range(&raw_range, total_len) else {
            let mut resp_headers = HeaderMap::new();
            if let Ok(v) = HeaderValue::from_str(&format!("bytes */{total_len}")) {
                resp_headers.insert(header::CONTENT_RANGE, v);
            }
            return (StatusCode::RANGE_NOT_SATISFIABLE, resp_headers).into_response();
        };
        let chunk_len = (end - start) + 1;
        // Cap single range chunk read to 16 MiB so video players stream smoothly in chunks.
        let capped_len = chunk_len.min(16 * 1024 * 1024);
        let actual_end = start + capped_len - 1;
        let Ok(mut file) = tokio::fs::File::open(&canonical).await else {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": "failed to open artifact file" })),
            )
                .into_response();
        };
        if file.seek(std::io::SeekFrom::Start(start)).await.is_err() {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": "failed to seek artifact range" })),
            )
                .into_response();
        }
        let mut resp_headers = HeaderMap::new();
        resp_headers.insert(header::CONTENT_TYPE, content_type_val);
        resp_headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        if let Ok(v) = HeaderValue::from_str(&format!("bytes {start}-{actual_end}/{total_len}")) {
            resp_headers.insert(header::CONTENT_RANGE, v);
        }
        if let Ok(v) = HeaderValue::from_str(&capped_len.to_string()) {
            resp_headers.insert(header::CONTENT_LENGTH, v);
        }
        resp_headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, max-age=60"),
        );
        apply_artifact_security_headers(
            &mut resp_headers,
            &mime_str,
            &ext,
            download_name,
            &fallback_name,
        );
        let stream = ReaderStream::new(file.take(capped_len));
        return (
            StatusCode::PARTIAL_CONTENT,
            resp_headers,
            Body::from_stream(stream),
        )
            .into_response();
    }

    let Ok(file) = tokio::fs::File::open(&canonical).await else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": "failed to open artifact file" })),
        )
            .into_response();
    };
    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(header::CONTENT_TYPE, content_type_val);
    resp_headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Ok(v) = HeaderValue::from_str(&total_len.to_string()) {
        resp_headers.insert(header::CONTENT_LENGTH, v);
    }
    resp_headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=60"),
    );
    apply_artifact_security_headers(
        &mut resp_headers,
        &mime_str,
        &ext,
        download_name,
        &fallback_name,
    );
    let stream = ReaderStream::new(file);
    (StatusCode::OK, resp_headers, Body::from_stream(stream)).into_response()
}

#[derive(Debug, Deserialize)]
struct SetArtifactRetentionBody {
    project_id: String,
    artifact_id: String,
    retention: String,
    #[serde(default)]
    ttl_secs: Option<u64>,
}

async fn set_artifact_retention_api(
    State(bridge): State<LiveBridge>,
    Json(body): Json<SetArtifactRetentionBody>,
) -> impl IntoResponse {
    match bridge
        .set_artifact_retention(body.project_id, body.artifact_id, body.retention, body.ttl_secs)
        .await
    {
        Ok(data) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "artifact": data.get("artifact").cloned() })),
        ),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

#[derive(Debug, Deserialize)]
struct DeleteArtifactBody {
    project_id: String,
    artifact_id: String,
}

#[derive(Debug, Deserialize)]
struct MarkArtifactViewedBody {
    project_id: String,
    artifact_id: String,
}

async fn mark_project_artifact_viewed_api(
    State(bridge): State<LiveBridge>,
    Json(body): Json<MarkArtifactViewedBody>,
) -> impl IntoResponse {
    match bridge
        .mark_project_artifact_viewed(body.project_id, body.artifact_id)
        .await
    {
        Ok(data) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "artifact": data.get("artifact").cloned() })),
        ),
        Err(err) => {
            let status = if err.to_ascii_lowercase().contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(json!({ "ok": false, "error": err })))
        }
    }
}

async fn delete_project_artifact_api(
    State(bridge): State<LiveBridge>,
    Json(body): Json<DeleteArtifactBody>,
) -> impl IntoResponse {
    match bridge
        .delete_project_artifact(body.project_id, body.artifact_id)
        .await
    {
        Ok(data) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "deleted": data["deleted"].as_bool().unwrap_or(false) })),
        ),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

#[derive(Debug, Deserialize)]
struct PurgeArtifactsBody {
    #[serde(default)]
    project_id: Option<String>,
}

async fn purge_expired_artifacts_api(
    State(bridge): State<LiveBridge>,
    Json(body): Json<PurgeArtifactsBody>,
) -> impl IntoResponse {
    match bridge.purge_expired_artifacts(body.project_id).await {
        Ok(data) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "summary": data.get("summary").cloned() })),
        ),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

#[derive(Debug, Deserialize)]
struct SubmitArtifactFeedbackBody {
    project_id: String,
    artifact_id: String,
    rating: String,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default)]
    backing_project_id: Option<String>,
}

async fn submit_artifact_feedback_api(
    State(bridge): State<LiveBridge>,
    Json(body): Json<SubmitArtifactFeedbackBody>,
) -> impl IntoResponse {
    match bridge
        .submit_artifact_feedback(
            body.project_id,
            body.artifact_id,
            body.rating,
            body.notes,
            body.backing_project_id,
        )
        .await
    {
        Ok(data) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "message": data.get("message").cloned(),
            })),
        ),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        ),
    }
}

async fn record_work_evidence_api(
    State(bridge): State<LiveBridge>,
    Path((project_id, work_item_id)): Path<(String, String)>,
    Json(evidence): Json<anvil_protocol::WorkVerificationEvidenceDto>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.record_work_evidence(&project_id, &work_item_id, evidence).await {
        Ok(detail) => (StatusCode::OK, Json(json!({ "ok": true, "detail": detail }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn reopen_work_api(
    State(bridge): State<LiveBridge>,
    Path((project_id, work_item_id)): Path<(String, String)>,
    Json(body): Json<ReopenWorkBody>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.reopen_work(&project_id, &work_item_id, body.reason).await {
        Ok(detail) => (StatusCode::OK, Json(json!({ "ok": true, "detail": detail }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn acknowledge_work_review_api(
    State(bridge): State<LiveBridge>,
    Path((project_id, work_item_id)): Path<(String, String)>,
    Json(body): Json<ReviewWorkBody>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli
        .acknowledge_work_review(&project_id, &work_item_id, body.accepted, body.note)
        .await
    {
        Ok(detail) => (StatusCode::OK, Json(json!({ "ok": true, "detail": detail }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn update_work_scope_api(
    State(bridge): State<LiveBridge>,
    Path((project_id, work_item_id)): Path<(String, String)>,
    Json(body): Json<UpdateWorkScopeBody>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli
        .update_work_scope(
            &project_id,
            &work_item_id,
            body.title,
            body.prompt,
            body.priority,
            body.depends_on,
        )
        .await
    {
        Ok(detail) => (StatusCode::OK, Json(json!({ "ok": true, "detail": detail }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn list_execution_checkpoints_api(
    State(bridge): State<LiveBridge>,
    Query(q): Query<OptionalProjectQuery>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.list_execution_checkpoints(q.project_id).await {
        Ok(checkpoints) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "checkpoints": checkpoints })),
        ),
        Err(err) => daemon_err_resp(err),
    }
}

async fn capture_execution_checkpoint_api(
    State(bridge): State<LiveBridge>,
    Json(body): Json<CaptureCheckpointBody>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli
        .capture_execution_checkpoint(&body.project_id, body.thread_id, body.reason)
        .await
    {
        Ok(checkpoint) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "checkpoint": checkpoint })),
        ),
        Err(err) => daemon_err_resp(err),
    }
}

async fn assess_checkpoint_recovery_api(
    State(bridge): State<LiveBridge>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.assess_checkpoint_recovery(&id).await {
        Ok(assessment) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "assessment": assessment })),
        ),
        Err(err) => daemon_err_resp(err),
    }
}

async fn resume_from_checkpoint_api(
    State(bridge): State<LiveBridge>,
    Path(id): Path<String>,
    Json(body): Json<ResumeCheckpointBody>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli
        .resume_from_checkpoint(
            &id,
            body.target_worker_id,
            body.target_harness,
            body.target_model,
            body.extra_instructions,
        )
        .await
    {
        Ok(result) => (StatusCode::OK, Json(json!({ "ok": true, "result": result }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn list_interventions_api(
    State(bridge): State<LiveBridge>,
    Query(q): Query<InterventionsQuery>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.list_interventions(q.project_id, q.limit).await {
        Ok(interventions) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "interventions": interventions })),
        ),
        Err(err) => daemon_err_resp(err),
    }
}

async fn execute_intervention_api(
    State(bridge): State<LiveBridge>,
    Json(action): Json<anvil_protocol::InterventionActionDto>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.execute_intervention(action).await {
        Ok(intervention) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "intervention": intervention })),
        ),
        Err(err) => daemon_err_resp(err),
    }
}

async fn get_cluster_capacity_api(
    State(bridge): State<LiveBridge>,
    Query(q): Query<CapacityQuery>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.get_cluster_capacity_report(q.refresh).await {
        Ok(report) => (StatusCode::OK, Json(json!({ "ok": true, "report": report }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn branch_from_history_api(
    State(bridge): State<LiveBridge>,
    Json(body): Json<BranchFromHistoryBody>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli
        .branch_from_history(
            body.name,
            body.source_snapshot_id,
            body.up_to_seq,
            body.description,
            body.switch_immediately,
        )
        .await
    {
        Ok(branch) => (StatusCode::OK, Json(json!({ "ok": true, "branch": branch }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn get_cluster_update_status_api(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.cluster_update_status().await {
        Ok(status) => (StatusCode::OK, Json(json!({ "ok": true, "status": status }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn update_cluster_update_policy_api(
    State(bridge): State<LiveBridge>,
    Json(patch): Json<anvil_protocol::ClusterUpdatePolicyPatch>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.update_cluster_update_policy(patch).await {
        Ok(policy) => (StatusCode::OK, Json(json!({ "ok": true, "policy": policy }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn trigger_cluster_update_rollout_api(
    State(bridge): State<LiveBridge>,
    Json(req): Json<anvil_protocol::ClusterUpdateRolloutRequest>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.trigger_cluster_update_rollout(req).await {
        Ok(result) => (StatusCode::OK, Json(json!({ "ok": true, "result": result }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn rollback_peer_update_api(
    State(bridge): State<LiveBridge>,
    Json(req): Json<anvil_protocol::ClusterUpdateRollbackRequest>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.rollback_peer_update(req).await {
        Ok(result) => (StatusCode::OK, Json(json!({ "ok": true, "result": result }))),
        Err(err) => daemon_err_resp(err),
    }
}

#[derive(Debug, Deserialize)]
struct UpsertPromptOverrideBody {
    override_text: String,
    #[serde(default)]
    pinned_by_operator: Option<bool>,
    #[serde(default)]
    rationale: Option<String>,
    #[serde(default)]
    evidence: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RevertPromptOverrideBody {
    #[serde(default)]
    to_version: Option<u32>,
    #[serde(default)]
    rationale: Option<String>,
}

#[derive(Debug, Deserialize)]
struct InterAgentCommsQuery {
    #[serde(default)]
    entity_id: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct InvokeEfficiencyArchitectBody {
    directive: String,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    error_context: Option<String>,
}

#[derive(Debug, Deserialize)]
struct UpdateEntityPrivilegesBody {
    privileges: Vec<anvil_protocol::AgentPrivilege>,
}

async fn list_agent_directory_api(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.list_agent_directory().await {
        Ok(directory) => (StatusCode::OK, Json(json!({ "ok": true, "directory": directory }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn list_prompt_overrides_api(State(bridge): State<LiveBridge>) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.list_prompt_overrides().await {
        Ok(overrides) => (StatusCode::OK, Json(json!({ "ok": true, "overrides": overrides }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn get_prompt_history_api(
    State(bridge): State<LiveBridge>,
    Path(prompt_id): Path<String>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.get_prompt_history(&prompt_id).await {
        Ok(history) => (StatusCode::OK, Json(json!({ "ok": true, "history": history }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn upsert_prompt_override_api(
    State(bridge): State<LiveBridge>,
    Path(prompt_id): Path<String>,
    Json(body): Json<UpsertPromptOverrideBody>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli
        .upsert_prompt_override(
            &prompt_id,
            body.override_text,
            body.pinned_by_operator,
            body.rationale,
            body.evidence,
        )
        .await
    {
        Ok(outcome) => (StatusCode::OK, Json(json!({ "ok": true, "outcome": outcome }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn revert_prompt_override_api(
    State(bridge): State<LiveBridge>,
    Path(prompt_id): Path<String>,
    Json(body): Json<RevertPromptOverrideBody>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli
        .revert_prompt_override(&prompt_id, body.to_version, body.rationale)
        .await
    {
        Ok(outcome) => (StatusCode::OK, Json(json!({ "ok": true, "outcome": outcome }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn list_inter_agent_messages_api(
    State(bridge): State<LiveBridge>,
    Query(q): Query<InterAgentCommsQuery>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.list_inter_agent_messages(q.entity_id, q.limit).await {
        Ok(messages) => (StatusCode::OK, Json(json!({ "ok": true, "messages": messages }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn route_inter_agent_message_api(
    State(bridge): State<LiveBridge>,
    Json(req): Json<anvil_protocol::InterAgentRouteRequestDto>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.route_inter_agent_message(req).await {
        Ok(message) => (StatusCode::OK, Json(json!({ "ok": true, "message": message }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn invoke_efficiency_architect_api(
    State(bridge): State<LiveBridge>,
    Json(body): Json<InvokeEfficiencyArchitectBody>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli
        .invoke_efficiency_architect(body.directive, body.project_id, body.error_context)
        .await
    {
        Ok(result) => (StatusCode::OK, Json(json!({ "ok": true, "result": result }))),
        Err(err) => daemon_err_resp(err),
    }
}

async fn create_custom_entity_api(
    State(bridge): State<LiveBridge>,
    Json(req): Json<anvil_protocol::CreateCustomEntityRequestDto>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.create_custom_entity(req).await {
        Ok(result) => (StatusCode::OK, Json(result)),
        Err(err) => daemon_err_resp(err),
    }
}

async fn update_entity_privileges_api(
    State(bridge): State<LiveBridge>,
    Path(entity_id): Path<String>,
    Json(body): Json<UpdateEntityPrivilegesBody>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli
        .update_entity_privileges(&entity_id, body.privileges)
        .await
    {
        Ok(result) => (StatusCode::OK, Json(result)),
        Err(err) => daemon_err_resp(err),
    }
}

#[derive(Debug, Deserialize)]
struct DeleteEntityAttachedToolBody {
    tool_name: String,
}

async fn list_entity_attached_tools_api(
    State(bridge): State<LiveBridge>,
    Path(entity_id): Path<String>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.list_entity_attached_tools(Some(entity_id)).await {
        Ok(result) => (StatusCode::OK, Json(result)),
        Err(err) => daemon_err_resp(err),
    }
}

async fn upsert_entity_attached_tool_api(
    State(bridge): State<LiveBridge>,
    Path(entity_id): Path<String>,
    Json(mut req): Json<anvil_protocol::UpsertEntityAttachedToolRequestDto>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    // H8: Reject mismatches between URL path `{id}` and JSON `req.entity_id` with 400.
    let path_id = entity_id.trim();
    let body_id = req.entity_id.trim();
    if body_id.is_empty() {
        req.entity_id = path_id.to_string();
    } else if !body_id.eq_ignore_ascii_case(path_id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": format!(
                    "entity_id mismatch: path specifies '{path_id}' but body specifies '{body_id}'"
                )
            })),
        );
    }
    match cli.upsert_entity_attached_tool(req).await {
        Ok(result) => (StatusCode::OK, Json(result)),
        Err(err) => daemon_err_resp(err),
    }
}

async fn delete_entity_attached_tool_api(
    State(bridge): State<LiveBridge>,
    Path(entity_id): Path<String>,
    Json(body): Json<DeleteEntityAttachedToolBody>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli
        .delete_entity_attached_tool(&entity_id, &body.tool_name)
        .await
    {
        Ok(result) => (StatusCode::OK, Json(result)),
        Err(err) => daemon_err_resp(err),
    }
}

#[derive(Debug, Deserialize)]
struct UpdateProjectProductSpecBody {
    content: String,
}

#[derive(Debug, Deserialize)]
struct StageProductSpecChangesBody {
    #[serde(default)]
    changes: Vec<anvil_protocol::StageProductSpecChangeRequestDto>,
    #[serde(flatten)]
    single: Option<anvil_protocol::StageProductSpecChangeRequestDto>,
}

#[derive(Debug, Deserialize)]
struct ResolveProductSpecChangeBody {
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

async fn get_project_product_spec_api(
    State(bridge): State<LiveBridge>,
    Path(project_id): Path<String>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli.get_project_product_spec(&project_id).await {
        Ok(result) => (StatusCode::OK, Json(result)),
        Err(err) => daemon_err_resp(err),
    }
}

async fn update_project_product_spec_api(
    State(bridge): State<LiveBridge>,
    Path(project_id): Path<String>,
    Json(body): Json<UpdateProjectProductSpecBody>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli
        .update_project_product_spec(&project_id, body.content)
        .await
    {
        Ok(result) => (StatusCode::OK, Json(result)),
        Err(err) => daemon_err_resp(err),
    }
}

async fn stage_project_product_spec_changes_api(
    State(bridge): State<LiveBridge>,
    Path(project_id): Path<String>,
    Json(body): Json<StageProductSpecChangesBody>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let changes = if !body.changes.is_empty() {
        body.changes
    } else if let Some(single) = body.single {
        vec![single]
    } else {
        Vec::new()
    };
    match cli
        .stage_project_product_spec_changes(&project_id, changes)
        .await
    {
        Ok(result) => (StatusCode::OK, Json(result)),
        Err(err) => daemon_err_resp(err),
    }
}

async fn resolve_project_product_spec_change_api(
    State(bridge): State<LiveBridge>,
    Path((project_id, prompt_id)): Path<(String, String)>,
    Json(body): Json<ResolveProductSpecChangeBody>,
) -> impl IntoResponse {
    let cli = match require_daemon(&bridge) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match cli
        .resolve_project_product_spec_change(anvil_protocol::ResolveProductSpecChangeRequestDto {
            project_id,
            prompt_id,
            action: body.action,
            edited_markdown: body.edited_markdown,
            edited_section_heading: body.edited_section_heading,
            edited_mode: body.edited_mode,
            note: body.note,
        })
        .await
    {
        Ok(result) => (StatusCode::OK, Json(result)),
        Err(err) => daemon_err_resp(err),
    }
}

#[cfg(test)]
mod anv04_studio_auth_tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    #[test]
    fn anv04_studio_guard_rejects_unauthenticated_private_lan_and_allows_loopback_or_valid_token() {
        let lan_ip = Some(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50)));
        let tailscale_ip = Some(IpAddr::V4(Ipv4Addr::new(100, 64, 0, 12)));
        let loopback_v4 = Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
        let loopback_v6 = Some(IpAddr::V6(Ipv6Addr::LOCALHOST));
        let tokens = vec!["secret-admin-tok".to_string()];

        // 1. Private-LAN & overlay non-loopback clients WITHOUT token are denied on /api/* and /ws!
        assert!(!studio_request_authorized("/api/state", &Method::GET, lan_ip, None, &tokens));
        assert!(!studio_request_authorized("/api/reset", &Method::POST, lan_ip, None, &tokens));
        assert!(!studio_request_authorized("/ws", &Method::GET, tailscale_ip, None, &tokens));
        assert!(!studio_request_authorized(
            "/api/devices",
            &Method::GET,
            lan_ip,
            Some("wrong-token"),
            &tokens
        ));

        // 2. Non-loopback client WITH matching bearer token IS allowed.
        assert!(studio_request_authorized(
            "/api/state",
            &Method::GET,
            lan_ip,
            Some("secret-admin-tok"),
            &tokens
        ));
        assert!(studio_request_authorized(
            "/ws",
            &Method::GET,
            tailscale_ip,
            Some("secret-admin-tok"),
            &tokens
        ));

        // 3. Loopback callers (v4, v6, and IPv4-mapped v6) retain local access; /api/health remains readable.
        assert!(studio_request_authorized("/api/state", &Method::GET, loopback_v4, None, &tokens));
        assert!(studio_request_authorized("/api/reset", &Method::POST, loopback_v6, None, &tokens));
        let mapped_loopback: Option<IpAddr> = Some("::ffff:127.0.0.1".parse().unwrap());
        assert!(studio_request_authorized("/api/state", &Method::GET, mapped_loopback, None, &tokens));
        let mapped_lan: Option<IpAddr> = Some("::ffff:192.168.1.50".parse().unwrap());
        assert!(!studio_request_authorized("/api/state", &Method::GET, mapped_lan, None, &tokens));
        assert!(studio_request_authorized("/api/health", &Method::GET, lan_ip, None, &tokens));

        // 4. L5: Missing ConnectInfo (`None`) MUST fail closed when no valid bearer token is provided!
        assert!(!studio_request_authorized("/api/state", &Method::GET, None, None, &tokens));
        assert!(!studio_request_authorized("/api/ops/run", &Method::POST, None, None, &tokens));
        assert!(studio_request_authorized(
            "/api/state",
            &Method::GET,
            None,
            Some("secret-admin-tok"),
            &tokens
        ));
    }

    #[test]
    fn c2_studio_origin_rejects_prefix_spoofs_and_allows_exact_loopback_and_tauri() {
        let ok = |s: &str| is_allowed_studio_origin(&HeaderValue::from_str(s).unwrap());
        assert!(ok("http://localhost:4177"));
        assert!(ok("http://127.0.0.1:4177"));
        assert!(ok("http://localhost:14177"));
        assert!(ok("http://127.0.0.1:14177"));
        assert!(ok("http://[::1]:4177"));
        assert!(ok("tauri://localhost"));
        assert!(ok("http://tauri.localhost"));
        assert!(ok("https://tauri.localhost"));

        // Prefix spoofs MUST be rejected!
        assert!(!ok("http://localhost.evil.com"));
        assert!(!ok("http://localhost.attacker.example"));
        assert!(!ok("http://127.0.0.1.evil.com"));
        assert!(!ok("http://[::1].evil.com"));
        assert!(!ok("http://tauri.localhost.evil.com"));
        assert!(!ok("http://localhost:4177/path"));
        assert!(!ok("null"));
    }

    #[test]
    fn m9_query_token_auth_is_rejected_on_non_ws_http_endpoints() {
        let empty = HeaderMap::new();
        assert_eq!(
            extract_studio_request_token("/api/state", &empty, Some("token=secret")),
            None
        );
        assert_eq!(
            extract_studio_request_token("/api/ops/run", &empty, Some("token=secret")),
            None
        );
        assert_eq!(
            extract_studio_request_token("/ws", &empty, Some("token=secret")),
            Some("secret".to_string())
        );
        let mut with_bearer = HeaderMap::new();
        with_bearer.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer header-secret"),
        );
        assert_eq!(
            extract_studio_request_token("/api/state", &with_bearer, None),
            Some("header-secret".to_string())
        );
    }

    #[test]
    fn m12_daemon_error_to_http_status_maps_all_wire_error_codes_accurately() {
        assert_eq!(
            daemon_error_to_http_status("NotFound: project 'x' not found"),
            (StatusCode::NOT_FOUND, "project 'x' not found".to_string())
        );
        assert_eq!(
            daemon_error_to_http_status("Conflict: work item already claimed"),
            (StatusCode::CONFLICT, "work item already claimed".to_string())
        );
        assert_eq!(
            daemon_error_to_http_status("RateLimited: too many failed pairing attempts"),
            (
                StatusCode::TOO_MANY_REQUESTS,
                "too many failed pairing attempts".to_string()
            )
        );
        assert_eq!(
            daemon_error_to_http_status("Unauthorized: requires admin scope"),
            (StatusCode::FORBIDDEN, "requires admin scope".to_string())
        );
        assert_eq!(
            daemon_error_to_http_status("NotLeader: follower cannot write"),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "follower cannot write".to_string()
            )
        );
        assert_eq!(
            daemon_error_to_http_status("HostOffline: peer is offline"),
            (StatusCode::SERVICE_UNAVAILABLE, "peer is offline".to_string())
        );
        assert_eq!(
            daemon_error_to_http_status("Internal: database I/O error"),
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "database I/O error".to_string()
            )
        );
        assert_eq!(
            daemon_error_to_http_status("InvalidRequest: missing field"),
            (StatusCode::BAD_REQUEST, "missing field".to_string())
        );
    }

    #[tokio::test]
    async fn l5_api_health_returns_minimal_payload_for_unauth_non_loopback_and_full_for_authorized() {
        let bridge = LiveBridge::start(None, BurstConfigDto::default())
            .await
            .expect("start standalone bridge");

        let Json(minimal) = health(
            State(bridge.clone()),
            Some(Extension(StudioCallerAuthorized(false))),
        )
        .await;
        assert_eq!(minimal["ok"], true);
        assert_eq!(minimal["service"], "anvil-viz-server");
        assert!(minimal.get("daemon").is_none());
        assert!(minimal.get("llm_status").is_none());
        assert!(minimal.get("runtime_mode").is_none());

        let Json(full) = health(
            State(bridge),
            Some(Extension(StudioCallerAuthorized(true))),
        )
        .await;
        assert_eq!(full["ok"], true);
        assert!(full.get("daemon_attached").is_some());
        assert!(full.get("llm_status").is_some());
        assert!(full.get("runtime_mode").is_some());
    }

    #[tokio::test]
    async fn wi102_h6_viz_server_preserves_wire_error_code_and_agent_hall_statuses() {
        // 1. `daemon_err_resp` preserves structured `code` and maps exact HTTP status codes.
        let (st_nf, Json(j_nf)) = daemon_err_resp("NotFound: profile 'ghost' not found".into());
        assert_eq!(st_nf, StatusCode::NOT_FOUND);
        assert_eq!(j_nf["code"], "not_found");
        assert_eq!(j_nf["error"], "profile 'ghost' not found");

        let (st_cf, Json(j_cf)) = daemon_err_resp("Conflict: built-in profile protected".into());
        assert_eq!(st_cf, StatusCode::CONFLICT);
        assert_eq!(j_cf["code"], "conflict");

        let (st_in, Json(j_in)) = daemon_err_resp("Internal: storage failure".into());
        assert_eq!(st_in, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(j_in["code"], "internal");

        let (st_nl, Json(j_nl)) = daemon_err_resp("NotLeader: follower cannot write".into());
        assert_eq!(st_nl, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(j_nl["code"], "not_leader");

        // 2. Agent Hall routes map errors through `daemon_err_resp` (404 / 400 / 503) instead of
        //    hardcoding `400 BAD_REQUEST`.
        let bridge = LiveBridge::start(None, BurstConfigDto::default())
            .await
            .expect("start standalone bridge");

        // `upsert_project_agent` rejects punctuation-only ID `"!!!"` with 400 + code `invalid_request`.
        let bad_upsert = upsert_project_agent(
            State(bridge.clone()),
            Json(json!({
                "id": "!!!",
                "project_id": "*",
                "name": "Bad",
                "description": "Desc",
                "job_instructions": "Instr"
            })),
        )
        .await
        .into_response();
        assert_eq!(bad_upsert.status(), StatusCode::BAD_REQUEST);
        let up_bytes = axum::body::to_bytes(bad_upsert.into_body(), 4096)
            .await
            .unwrap();
        let up_json: Value = serde_json::from_slice(&up_bytes).unwrap();
        assert_eq!(up_json["code"], "invalid_request");

        // `fire_project_signal` on unregistered project returns 404 + code `not_found` (NOT 400!).
        let nf_sig = fire_project_signal(
            State(bridge.clone()),
            Json(FireProjectSignalReq {
                project_id: "unregistered-proj".into(),
                source_kind: "listener".into(),
                source_id: "sig-1".into(),
                summary: None,
                profile_id: None,
            }),
        )
        .await
        .into_response();
        assert_eq!(nf_sig.status(), StatusCode::NOT_FOUND);
        let sig_bytes = axum::body::to_bytes(nf_sig.into_body(), 4096)
            .await
            .unwrap();
        let sig_json: Value = serde_json::from_slice(&sig_bytes).unwrap();
        assert_eq!(sig_json["code"], "not_found");

        // `fire_schedule` on missing task returns 404 (NOT hardcoded 400!).
        let nf_sched = fire_schedule(
            State(bridge),
            Json(TaskIdReq {
                task_id: "sched-missing".into(),
            }),
        )
        .await
        .into_response();
        assert_eq!(nf_sched.status(), StatusCode::NOT_FOUND);
    }
}
