//! Typed Tauri IPC commands bridging the React WebView to the Rust `DesktopEngine`.

use std::sync::Arc;

use anvil_protocol::{
    BrowserHandoffFrameDto, BrowserHandoffInput, BrowserHandoffSessionDto,
    ChatArchiveSearchHitDto, ChatAsideAnchorDto,
    ChatAsideThreadDto, ChatStackSummaryDto,
    ContextCompositionReportDto, DiscoveredMeshPeer, GlobalGoalDto, GoalDirectorConfigDto,
    GoalDispatchDto, InterAgentMessageDto, InterAgentRouteRequestDto, InterventionActionDto,
    PeerFsDiffResponse, PeerFsTreeResponse,
    QuestionAnswerDto, QuotaResetNoticeIngestRequestDto, ReconciliationStrategy, ReplyContextDto,
    ResolveProductSpecChangeRequestDto, StageProductSpecChangeRequestDto, StartHarnessLoginRequest,
    SystemPromptCatalogDto,
    WorkspaceSyncResolution,
};
use tauri::{AppHandle, State};

use crate::config::{ConnectionKind, DesktopPreferences};
use crate::engine::DesktopEngine;
use crate::notify;
use crate::state::DesktopSnapshot;
use crate::transport::ConnectionProbeResult;

#[tauri::command]
pub fn get_snapshot(engine: State<'_, Arc<DesktopEngine>>) -> DesktopSnapshot {
    engine.snapshot()
}

#[tauri::command]
pub async fn select_chat(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    destination: String,
) -> Result<DesktopSnapshot, String> {
    engine.select_chat(&app, destination).await
}

#[tauri::command]
pub async fn create_chat(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    title: Option<String>,
) -> Result<ChatStackSummaryDto, String> {
    engine.create_chat(&app, title).await
}

#[tauri::command]
pub async fn load_older_history(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
) -> Result<DesktopSnapshot, String> {
    engine.load_older_history(&app).await
}

#[tauri::command]
pub async fn send_message(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    content: String,
    destination: Option<String>,
    target_worker: Option<String>,
    reply_context: Option<ReplyContextDto>,
) -> Result<DesktopSnapshot, String> {
    engine
        .send_message(&app, content, destination, target_worker, reply_context)
        .await
}

#[tauri::command]
pub async fn retry_message(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    message_id: String,
    destination: Option<String>,
) -> Result<DesktopSnapshot, String> {
    engine.retry_message(&app, message_id, destination).await
}

#[tauri::command]
pub async fn flush_burst(engine: State<'_, Arc<DesktopEngine>>) -> Result<(), String> {
    engine.flush_burst().await
}

#[tauri::command]
pub fn set_selected_worker(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    worker: Option<String>,
) -> DesktopSnapshot {
    engine.store.lock().unwrap().set_selected_worker(worker);
    engine.emit_and_sync_tray(&app);
    engine.snapshot()
}

#[tauri::command]
pub async fn resolve_pending_reply(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    message_id: String,
) -> Result<DesktopSnapshot, String> {
    engine.resolve_pending_reply(&app, message_id).await
}

#[tauri::command]
pub async fn search_chat_archive(
    engine: State<'_, Arc<DesktopEngine>>,
    query: String,
) -> Result<Vec<ChatArchiveSearchHitDto>, String> {
    engine.search_archive(query).await
}

#[tauri::command]
pub async fn set_builder_paused(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    project_id: String,
    paused: bool,
) -> Result<DesktopSnapshot, String> {
    engine.set_builder_paused(&app, project_id, paused).await
}

#[tauri::command]
pub async fn pause_all(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    reason: Option<String>,
    abort_active: bool,
) -> Result<serde_json::Value, String> {
    engine.pause_all(&app, reason, abort_active).await
}

#[tauri::command]
pub async fn resume_all(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
) -> Result<serde_json::Value, String> {
    engine.resume_all(&app).await
}

#[tauri::command]
pub async fn set_project_machine_lock(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    project_id: String,
    locked: bool,
) -> Result<DesktopSnapshot, String> {
    engine.set_project_machine_lock(&app, project_id, locked).await
}

#[tauri::command]
pub async fn set_project_focus_order(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    project_ids: Vec<String>,
) -> Result<DesktopSnapshot, String> {
    engine.set_project_focus_order(&app, project_ids).await
}

#[tauri::command]
pub async fn abort_builder(
    engine: State<'_, Arc<DesktopEngine>>,
    project_id: String,
) -> Result<(), String> {
    engine.abort_builder(project_id).await
}

#[tauri::command]
pub async fn trigger_feeder(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    project_id: String,
) -> Result<(), String> {
    engine.trigger_feeder(&app, project_id).await
}

#[tauri::command]
pub async fn steer_work(
    engine: State<'_, Arc<DesktopEngine>>,
    project_id: String,
    work_item_id: String,
    note: String,
) -> Result<(), String> {
    engine.steer_work(project_id, work_item_id, note).await
}

#[tauri::command]
pub async fn cancel_work(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    project_id: String,
    work_item_id: String,
    reason: String,
) -> Result<(), String> {
    engine.cancel_work(&app, project_id, work_item_id, reason).await
}

#[tauri::command]
pub async fn cancel_ops_code(
    engine: State<'_, Arc<DesktopEngine>>,
    exec_id: String,
) -> Result<(), String> {
    engine.cancel_ops_code(exec_id).await
}

#[tauri::command]
pub fn switch_connection_profile(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    profile_id: String,
) -> Result<DesktopSnapshot, String> {
    engine.switch_connection_profile(&app, &profile_id)
}

#[tauri::command]
pub fn upsert_connection_profile(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    id: Option<String>,
    name: String,
    base_url: String,
    studio_url: Option<String>,
    kind: ConnectionKind,
    bearer_token: Option<String>,
    switch_immediately: bool,
) -> Result<DesktopSnapshot, String> {
    engine.upsert_connection_profile(
        &app,
        id,
        name,
        base_url,
        studio_url,
        kind,
        bearer_token,
        switch_immediately,
    )
}

#[tauri::command]
pub fn delete_connection_profile(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    profile_id: String,
) -> Result<DesktopSnapshot, String> {
    engine.delete_connection_profile(&app, &profile_id)
}

#[tauri::command]
pub async fn pair_connection(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    base_url: String,
    code: String,
    profile_name: Option<String>,
    device_label: Option<String>,
) -> Result<DesktopSnapshot, String> {
    engine
        .pair_connection(&app, base_url, code, profile_name, device_label)
        .await
}

#[tauri::command]
pub async fn probe_connection(
    engine: State<'_, Arc<DesktopEngine>>,
    base_url: String,
    profile_id: Option<String>,
) -> Result<ConnectionProbeResult, String> {
    Ok(engine.probe_endpoint(base_url, profile_id).await)
}

#[tauri::command]
pub fn reconnect_now(engine: State<'_, Arc<DesktopEngine>>) {
    engine.trigger_reconnect();
}

#[tauri::command]
pub fn update_preferences(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    preferences: DesktopPreferences,
) -> Result<DesktopSnapshot, String> {
    engine.update_preferences(&app, preferences)
}

#[tauri::command]
pub fn test_notification(app: AppHandle) -> Result<(), String> {
    notify::send_test_notification(&app)
}

#[tauri::command]
pub async fn switch_runtime_profile(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    profile_id: String,
) -> Result<DesktopSnapshot, String> {
    engine.switch_runtime_profile(&app, profile_id).await
}

#[tauri::command]
pub async fn refresh_telemetry(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    refresh_quotas: bool,
) -> Result<DesktopSnapshot, String> {
    engine.refresh_telemetry(&app, refresh_quotas).await
}

#[tauri::command]
pub async fn refresh_goals_overview(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    days: Option<u32>,
) -> Result<DesktopSnapshot, String> {
    engine.refresh_goals_overview(&app, days.unwrap_or(7)).await
}

#[tauri::command]
pub async fn refresh_execution_inbox(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
) -> Result<DesktopSnapshot, String> {
    engine.refresh_execution_inbox(&app).await
}

#[tauri::command]
pub async fn dismiss_inbox_entry(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    entry_id: String,
    fingerprint: Option<String>,
    snooze_secs: Option<u64>,
) -> Result<DesktopSnapshot, String> {
    engine
        .dismiss_inbox_entry(&app, entry_id, fingerprint, snooze_secs)
        .await
}

#[tauri::command]
pub async fn trigger_inbox_curation(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    force: Option<bool>,
) -> Result<DesktopSnapshot, String> {
    engine
        .trigger_inbox_curation(&app, force.unwrap_or(true))
        .await
}

#[tauri::command]
pub async fn restore_inbox_curation(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    entry_id: String,
) -> Result<DesktopSnapshot, String> {
    engine.restore_inbox_curation(&app, entry_id).await
}

#[tauri::command]
pub async fn acknowledge_work_review(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    project_id: String,
    work_item_id: String,
    accepted: bool,
    note: Option<String>,
) -> Result<DesktopSnapshot, String> {
    engine
        .acknowledge_work_review(&app, project_id, work_item_id, accepted, note)
        .await
}

#[tauri::command]
pub async fn reopen_work_item(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    project_id: String,
    work_item_id: String,
    reason: String,
) -> Result<DesktopSnapshot, String> {
    engine
        .reopen_work_item(&app, project_id, work_item_id, reason)
        .await
}

#[tauri::command]
pub async fn resume_checkpoint(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    checkpoint_id: String,
) -> Result<DesktopSnapshot, String> {
    engine.resume_checkpoint(&app, checkpoint_id).await
}

#[tauri::command]
pub async fn resolve_workspace_sync_conflict(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    conflict_id: String,
    resolution: WorkspaceSyncResolution,
) -> Result<DesktopSnapshot, String> {
    engine
        .resolve_workspace_sync_conflict(&app, conflict_id, resolution)
        .await
}

#[tauri::command]
pub async fn reconcile_cluster(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    strategy: ReconciliationStrategy,
) -> Result<DesktopSnapshot, String> {
    engine.reconcile_cluster(&app, strategy).await
}

#[tauri::command]
pub async fn execute_intervention(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    action: InterventionActionDto,
) -> Result<DesktopSnapshot, String> {
    engine.execute_intervention(&app, action).await
}

#[tauri::command]
pub async fn upsert_global_goal(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    goal: GlobalGoalDto,
) -> Result<DesktopSnapshot, String> {
    engine.upsert_global_goal(&app, goal).await
}

#[tauri::command]
pub async fn delete_global_goal(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    goal_id: String,
) -> Result<DesktopSnapshot, String> {
    engine.delete_global_goal(&app, goal_id).await
}

#[tauri::command]
pub async fn update_goal_director_config(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    config: GoalDirectorConfigDto,
) -> Result<DesktopSnapshot, String> {
    engine.update_goal_director_config(&app, config).await
}

#[tauri::command]
pub async fn trigger_goal_director_sweep(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    reason: Option<String>,
    force: Option<bool>,
) -> Result<serde_json::Value, String> {
    engine
        .trigger_goal_director_sweep(&app, reason, force.unwrap_or(false))
        .await
}

#[tauri::command]
pub async fn ingest_quota_reset_notice(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    request: QuotaResetNoticeIngestRequestDto,
) -> Result<DesktopSnapshot, String> {
    engine.ingest_quota_reset_notice(&app, request).await
}

#[tauri::command]
pub async fn cancel_quota_drain(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    drain_id: String,
    reason: Option<String>,
) -> Result<DesktopSnapshot, String> {
    engine.cancel_quota_drain(&app, drain_id, reason).await
}

#[tauri::command]
pub async fn delete_quota_drain(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    drain_id: String,
) -> Result<DesktopSnapshot, String> {
    engine.delete_quota_drain(&app, drain_id).await
}

#[tauri::command]
pub async fn veto_goal_dispatch(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    dispatch_id: String,
    reason: Option<String>,
) -> Result<GoalDispatchDto, String> {
    engine.veto_goal_dispatch(&app, dispatch_id, reason).await
}

#[tauri::command]
pub async fn execute_goal_dispatch_now(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    dispatch_id: String,
) -> Result<GoalDispatchDto, String> {
    engine.execute_goal_dispatch_now(&app, dispatch_id).await
}

#[tauri::command]
pub async fn answer_question(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    prompt_id: String,
    answers: Vec<QuestionAnswerDto>,
    destination: Option<String>,
) -> Result<DesktopSnapshot, String> {
    engine
        .answer_question(&app, prompt_id, answers, destination)
        .await
}

#[tauri::command]
pub async fn dismiss_question(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    prompt_id: String,
    reason: Option<String>,
) -> Result<DesktopSnapshot, String> {
    engine.dismiss_question(&app, prompt_id, reason).await
}

#[tauri::command]
pub async fn get_project_product_spec(
    engine: State<'_, Arc<DesktopEngine>>,
    project_id: String,
) -> Result<serde_json::Value, String> {
    engine.get_project_product_spec(project_id).await
}

#[tauri::command]
pub async fn update_project_product_spec(
    engine: State<'_, Arc<DesktopEngine>>,
    project_id: String,
    content: String,
) -> Result<serde_json::Value, String> {
    engine.update_project_product_spec(project_id, content).await
}

#[tauri::command]
pub async fn stage_project_product_spec_changes(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    project_id: String,
    changes: Vec<StageProductSpecChangeRequestDto>,
) -> Result<serde_json::Value, String> {
    engine
        .stage_project_product_spec_changes(&app, project_id, changes)
        .await
}

#[tauri::command]
pub async fn resolve_project_product_spec_change(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    request: ResolveProductSpecChangeRequestDto,
) -> Result<serde_json::Value, String> {
    engine
        .resolve_project_product_spec_change(&app, request)
        .await
}

#[tauri::command]
pub async fn route_inter_agent_message(
    engine: State<'_, Arc<DesktopEngine>>,
    request: InterAgentRouteRequestDto,
) -> Result<InterAgentMessageDto, String> {
    engine.route_inter_agent_message(request).await
}

#[tauri::command]
pub async fn send_chat_aside(
    engine: State<'_, Arc<DesktopEngine>>,
    destination: Option<String>,
    thread_id: Option<String>,
    anchor: Option<ChatAsideAnchorDto>,
    message: String,
) -> Result<ChatAsideThreadDto, String> {
    engine
        .send_chat_aside(destination, thread_id, anchor, message)
        .await
}

#[tauri::command]
pub async fn list_chat_asides(
    engine: State<'_, Arc<DesktopEngine>>,
    destination: Option<String>,
    limit: Option<usize>,
) -> Result<Vec<ChatAsideThreadDto>, String> {
    engine.list_chat_asides(destination, limit).await
}

#[tauri::command]
pub async fn clear_chat_aside(
    engine: State<'_, Arc<DesktopEngine>>,
    thread_id: String,
) -> Result<bool, String> {
    engine.clear_chat_aside(thread_id).await
}

#[tauri::command]
pub async fn discover_mesh_peers(
    engine: State<'_, Arc<DesktopEngine>>,
) -> Result<Vec<DiscoveredMeshPeer>, String> {
    engine.discover_mesh_peers().await
}

#[tauri::command]
pub async fn capture_handoff_frame(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    session_id: String,
) -> Result<BrowserHandoffFrameDto, String> {
    engine.capture_handoff_frame(&app, session_id).await
}

#[tauri::command]
pub async fn dispatch_handoff_input(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    session_id: String,
    input: BrowserHandoffInput,
) -> Result<BrowserHandoffFrameDto, String> {
    engine.dispatch_handoff_input(&app, session_id, input).await
}

#[tauri::command]
pub async fn relay_handoff_oauth(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    session_id: String,
    callback_url: String,
) -> Result<(), String> {
    engine
        .relay_handoff_oauth(&app, session_id, callback_url)
        .await
}

#[tauri::command]
pub async fn complete_handoff(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    session_id: String,
    note: Option<String>,
) -> Result<DesktopSnapshot, String> {
    engine.complete_handoff(&app, session_id, note).await
}

#[tauri::command]
pub async fn close_handoff(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    session_id: String,
) -> Result<DesktopSnapshot, String> {
    engine.close_handoff(&app, session_id).await
}

#[tauri::command]
pub async fn start_harness_login(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    request: StartHarnessLoginRequest,
) -> Result<BrowserHandoffSessionDto, String> {
    engine.start_harness_login(&app, request).await
}

#[tauri::command]
pub async fn verify_handoff_auth(
    app: AppHandle,
    engine: State<'_, Arc<DesktopEngine>>,
    session_id: String,
) -> Result<BrowserHandoffSessionDto, String> {
    engine.verify_handoff_auth(&app, session_id).await
}

#[tauri::command]
pub async fn inspect_workspace_tree(
    engine: State<'_, Arc<DesktopEngine>>,
    project_id: String,
) -> Result<PeerFsTreeResponse, String> {
    engine.inspect_workspace_tree(project_id).await
}

#[tauri::command]
pub async fn inspect_workspace_file_diff(
    engine: State<'_, Arc<DesktopEngine>>,
    project_id: String,
    path: String,
) -> Result<PeerFsDiffResponse, String> {
    engine.inspect_workspace_file_diff(project_id, path).await
}

#[tauri::command]
pub async fn inspect_context_composition(
    engine: State<'_, Arc<DesktopEngine>>,
    project_id: Option<String>,
    target_role: String,
    harness: Option<String>,
) -> Result<ContextCompositionReportDto, String> {
    engine
        .inspect_context_composition(project_id, target_role, harness)
        .await
}

#[tauri::command]
pub async fn list_system_prompts(
    engine: State<'_, Arc<DesktopEngine>>,
) -> Result<SystemPromptCatalogDto, String> {
    engine.list_system_prompts().await
}

#[tauri::command]
pub fn open_iso_studio(
    engine: State<'_, Arc<DesktopEngine>>,
    view: Option<String>,
    project_id: Option<String>,
) -> Result<String, String> {
    engine.open_iso_studio(view, project_id)
}

#[tauri::command]
pub fn open_external_url(url: String) -> Result<(), String> {
    let trimmed = url.trim();
    if !trimmed.starts_with("https://") && !trimmed.starts_with("http://") {
        return Err("Only http:// and https:// URLs can be opened externally.".to_string());
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("rundll32.exe")
            .args(["url.dll,FileProtocolHandler", trimmed])
            .spawn()
            .map_err(|e| format!("failed to launch browser: {e}"))?;
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open")
            .arg(trimmed)
            .spawn()
            .map_err(|e| format!("failed to launch browser via xdg-open: {e}"))?;
        return Ok(());
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        std::process::Command::new("open")
            .arg(trimmed)
            .spawn()
            .map_err(|e| format!("failed to launch browser: {e}"))?;
        Ok(())
    }
}

#[tauri::command]
pub fn quit_app(app: AppHandle, engine: State<'_, Arc<DesktopEngine>>) {
    engine.mark_quitting();
    app.exit(0);
}
