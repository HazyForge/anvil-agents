//! Cross-platform native OS notification dispatch (Windows 11 Toast + Linux D-Bus/libnotify).

use tauri::{AppHandle, Manager};
use tauri_plugin_notification::NotificationExt;
use tracing::warn;

use crate::config::NotificationPrefs;
use crate::state::NotificationEvent;

pub fn dispatch_notifications(
    app: &AppHandle,
    prefs: &NotificationPrefs,
    events: &[NotificationEvent],
) {
    if !prefs.enabled || events.is_empty() {
        return;
    }

    if prefs.only_when_unfocused && is_main_window_actively_focused(app) {
        return;
    }

    for ev in events {
        match ev {
            NotificationEvent::PendingReply { title, body, .. } => {
                if !prefs.pending_replies {
                    continue;
                }
                send_native_notification(app, title, body);
            }
            NotificationEvent::BrowserHandoff {
                title,
                node_label,
                reason,
                ..
            } => {
                if !prefs.browser_handoffs {
                    continue;
                }
                let heading = format!("Browser handoff · {node_label}");
                let body = format!("{title} — {reason}");
                send_native_notification(app, &heading, &body);
            }
            NotificationEvent::RunFinished {
                project_id,
                harness,
                succeeded,
                summary,
                ..
            } => {
                if !prefs.finished_runs {
                    continue;
                }
                let status = if *succeeded { "finished" } else { "stopped" };
                let heading = if harness.is_empty() {
                    format!("Run {status} · {project_id}")
                } else {
                    format!("{harness} {status} · {project_id}")
                };
                let body = if summary.trim().is_empty() {
                    format!("Builder run on {project_id} {status}.")
                } else {
                    summary.clone()
                };
                send_native_notification(app, &heading, &body);
            }
        }
    }
}

pub fn send_test_notification(app: &AppHandle) -> Result<(), String> {
    app.notification()
        .builder()
        .title("Anvil Agents Desktop")
        .body("Native notifications are working on this machine.")
        .show()
        .map_err(|e| format!("failed to show notification: {e}"))
}

fn send_native_notification(app: &AppHandle, title: &str, body: &str) {
    if let Err(err) = app.notification().builder().title(title).body(body).show() {
        warn!("native notification delivery failed: {err}");
    }
}

fn is_main_window_actively_focused(app: &AppHandle) -> bool {
    let Some(win) = app.get_webview_window("main") else {
        return false;
    };
    win.is_visible().unwrap_or(false) && win.is_focused().unwrap_or(false)
}
