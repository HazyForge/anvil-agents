pub mod commands;
pub mod config;
pub mod engine;
pub mod notify;
pub mod state;
pub mod transport;
pub mod tray;

use std::sync::Arc;

use tauri::WindowEvent;
use tracing_subscriber::EnvFilter;

use crate::config::load_config;
use crate::engine::{DesktopEngine, spawn_daemon_loop};

pub fn run() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("anvil_desktop=info")),
        )
        .try_init();

    let cfg = load_config();
    let engine = DesktopEngine::new(cfg);

    let engine_for_setup = Arc::clone(&engine);
    let engine_for_window = Arc::clone(&engine);

    tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .manage(engine)
        .setup(move |app| {
            let handle = app.handle().clone();
            if let Err(err) = tray::setup_tray(&handle, Arc::clone(&engine_for_setup)) {
                tracing::warn!("system tray initialization skipped/failed: {err}");
            }
            spawn_daemon_loop(handle, Arc::clone(&engine_for_setup));
            Ok(())
        })
        .on_window_event(move |window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                if !engine_for_window.is_quitting() && engine_for_window.close_to_tray_enabled() {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_snapshot,
            commands::select_chat,
            commands::create_chat,
            commands::load_older_history,
            commands::send_message,
            commands::retry_message,
            commands::flush_burst,
            commands::set_selected_worker,
            commands::resolve_pending_reply,
            commands::search_chat_archive,
            commands::set_builder_paused,
            commands::pause_all,
            commands::resume_all,
            commands::set_project_machine_lock,
            commands::set_project_focus_order,
            commands::abort_builder,
            commands::trigger_feeder,
            commands::steer_work,
            commands::cancel_work,
            commands::cancel_ops_code,
            commands::switch_connection_profile,
            commands::upsert_connection_profile,
            commands::delete_connection_profile,
            commands::pair_connection,
            commands::probe_connection,
            commands::reconnect_now,
            commands::update_preferences,
            commands::test_notification,
            commands::switch_runtime_profile,
            commands::refresh_telemetry,
            commands::refresh_goals_overview,
            commands::refresh_execution_inbox,
            commands::dismiss_inbox_entry,
            commands::trigger_inbox_curation,
            commands::restore_inbox_curation,
            commands::acknowledge_work_review,
            commands::reopen_work_item,
            commands::resume_checkpoint,
            commands::resolve_workspace_sync_conflict,
            commands::reconcile_cluster,
            commands::execute_intervention,
            commands::upsert_global_goal,
            commands::delete_global_goal,
            commands::update_goal_director_config,
            commands::trigger_goal_director_sweep,
            commands::ingest_quota_reset_notice,
            commands::cancel_quota_drain,
            commands::delete_quota_drain,
            commands::veto_goal_dispatch,
            commands::execute_goal_dispatch_now,
            commands::answer_question,
            commands::dismiss_question,
            commands::get_project_product_spec,
            commands::update_project_product_spec,
            commands::stage_project_product_spec_changes,
            commands::resolve_project_product_spec_change,
            commands::route_inter_agent_message,
            commands::send_chat_aside,
            commands::list_chat_asides,
            commands::clear_chat_aside,
            commands::discover_mesh_peers,
            commands::capture_handoff_frame,
            commands::dispatch_handoff_input,
            commands::relay_handoff_oauth,
            commands::complete_handoff,
            commands::close_handoff,
            commands::start_harness_login,
            commands::verify_handoff_auth,
            commands::inspect_workspace_tree,
            commands::inspect_workspace_file_diff,
            commands::inspect_context_composition,
            commands::list_system_prompts,
            commands::open_iso_studio,
            commands::open_external_url,
            commands::quit_app,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Anvil Agents Desktop");
}
