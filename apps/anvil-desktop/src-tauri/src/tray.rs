//! Cross-platform System Tray (Windows 11 + Linux) with live status icon, unread/pending badge,
//! close-to-tray toggling, and one-click connection profile switching.

use std::sync::Arc;

use serde_json::json;
use tauri::image::Image;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tracing::warn;

use crate::config::PublicConnectionProfile;
use crate::engine::DesktopEngine;
use crate::state::{AttentionSummary, TrayMood};

pub const TRAY_ID: &str = "anvil-tray";

const ICON_ONLINE: &[u8] = include_bytes!("../icons/tray-online.png");
const ICON_ACTIVE: &[u8] = include_bytes!("../icons/tray-active.png");
const ICON_ATTENTION: &[u8] = include_bytes!("../icons/tray-attention.png");
const ICON_OFFLINE: &[u8] = include_bytes!("../icons/tray-offline.png");

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayFingerprint {
    pub mood: TrayMood,
    pub status_line: String,
    pub pending_reply_count: usize,
    pub waiting_handoff_count: usize,
    pub total_attention_count: usize,
    pub critical_attention_count: usize,
    pub active_profile_id: String,
    pub profile_ids_and_names: Vec<(String, String)>,
}

impl TrayFingerprint {
    pub fn from_state(
        attention: &AttentionSummary,
        active_profile_id: &str,
        profiles: &[PublicConnectionProfile],
    ) -> Self {
        Self {
            mood: attention.tray_mood,
            status_line: attention.status_line.clone(),
            pending_reply_count: attention.pending_reply_count,
            waiting_handoff_count: attention.waiting_handoff_count,
            total_attention_count: attention.total_attention_count,
            critical_attention_count: attention.critical_attention_count,
            active_profile_id: active_profile_id.to_string(),
            profile_ids_and_names: profiles
                .iter()
                .map(|p| (p.id.clone(), p.name.clone()))
                .collect(),
        }
    }
}

pub fn show_and_focus_main_window<R: Runtime>(app: &AppHandle<R>) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
    }
}

pub fn toggle_main_window<R: Runtime>(app: &AppHandle<R>) {
    if let Some(win) = app.get_webview_window("main") {
        let visible = win.is_visible().unwrap_or(false);
        let minimized = win.is_minimized().unwrap_or(false);
        if visible && !minimized {
            let _ = win.hide();
        } else {
            let _ = win.unminimize();
            let _ = win.show();
            let _ = win.set_focus();
        }
    }
}

pub fn setup_tray(app: &AppHandle, engine: Arc<DesktopEngine>) -> tauri::Result<()> {
    let snap = engine.snapshot();
    let menu = build_tray_menu(
        app,
        &snap.attention,
        &snap.active_profile_id,
        &snap.profiles,
    )?;
    let icon = tray_icon_for_mood(snap.attention.tray_mood)?;
    let tooltip = format!("Anvil Agents — {}", snap.attention.status_line);

    let engine_for_menu = Arc::clone(&engine);
    TrayIconBuilder::with_id(TRAY_ID)
        .icon(icon)
        .tooltip(tooltip)
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                toggle_main_window(tray.app_handle());
            }
        })
        .on_menu_event(move |app, event| {
            let id = event.id().as_ref();
            match id {
                "tray:show" => show_and_focus_main_window(app),
                "tray:hide" => {
                    if let Some(win) = app.get_webview_window("main") {
                        let _ = win.hide();
                    }
                }
                "tray:inbox" => {
                    show_and_focus_main_window(app);
                    let _ = app.emit("desktop:navigate", json!({ "view": "inbox" }));
                }
                "tray:new_chat" => {
                    show_and_focus_main_window(app);
                    let _ = app.emit("desktop:navigate", json!({ "view": "new_chat" }));
                }
                "tray:iso_studio" => {
                    if let Err(err) = engine_for_menu.open_iso_studio(None, None) {
                        warn!("tray open_iso_studio failed: {err}");
                    }
                }
                "tray:connections" => {
                    show_and_focus_main_window(app);
                    let _ = app.emit("desktop:navigate", json!({ "view": "connections" }));
                }
                "tray:quit" => {
                    engine_for_menu.mark_quitting();
                    app.exit(0);
                }
                other => {
                    if let Some(profile_id) = other.strip_prefix("tray:profile:") {
                        let eng = Arc::clone(&engine_for_menu);
                        let pid = profile_id.to_string();
                        let handle = app.clone();
                        tauri::async_runtime::spawn(async move {
                            if let Err(err) = eng.switch_connection_profile(&handle, &pid) {
                                warn!("tray profile switch failed: {err}");
                            }
                        });
                    }
                }
            }
        })
        .build(app)?;

    Ok(())
}

pub fn refresh_tray(
    app: &AppHandle,
    attention: &AttentionSummary,
    active_profile_id: &str,
    profiles: &[PublicConnectionProfile],
) {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };
    if let Ok(icon) = tray_icon_for_mood(attention.tray_mood) {
        let _ = tray.set_icon(Some(icon));
    }
    let tooltip = format!("Anvil Agents — {}", attention.status_line);
    let _ = tray.set_tooltip(Some(tooltip));
    if let Ok(menu) = build_tray_menu(app, attention, active_profile_id, profiles) {
        let _ = tray.set_menu(Some(menu));
    }
}

fn tray_icon_for_mood(mood: TrayMood) -> tauri::Result<Image<'static>> {
    let bytes = match mood {
        TrayMood::Offline => ICON_OFFLINE,
        TrayMood::Attention => ICON_ATTENTION,
        TrayMood::Active => ICON_ACTIVE,
        TrayMood::Online => ICON_ONLINE,
    };
    Image::from_bytes(bytes)
}

fn build_tray_menu<R: Runtime>(
    app: &AppHandle<R>,
    attention: &AttentionSummary,
    active_profile_id: &str,
    profiles: &[PublicConnectionProfile],
) -> tauri::Result<Menu<R>> {
    let status_item = MenuItem::with_id(
        app,
        "tray:status",
        &attention.status_line,
        false,
        None::<&str>,
    )?;
    let sep1 = PredefinedMenuItem::separator(app)?;
    let open_item = MenuItem::with_id(app, "tray:show", "Open Anvil Agents", true, None::<&str>)?;
    let new_chat_item = MenuItem::with_id(app, "tray:new_chat", "New Chat", true, None::<&str>)?;
    let studio_item = MenuItem::with_id(
        app,
        "tray:iso_studio",
        "Open Iso Studio",
        true,
        None::<&str>,
    )?;

    let mut switch_items: Vec<CheckMenuItem<R>> = Vec::with_capacity(profiles.len());
    for p in profiles {
        let checked = p.id == active_profile_id;
        let item = CheckMenuItem::with_id(
            app,
            format!("tray:profile:{}", p.id),
            &p.name,
            true,
            checked,
            None::<&str>,
        )?;
        switch_items.push(item);
    }
    let switch_refs: Vec<&dyn tauri::menu::IsMenuItem<R>> = switch_items
        .iter()
        .map(|i| i as &dyn tauri::menu::IsMenuItem<R>)
        .collect();
    let switch_submenu =
        Submenu::with_items(app, "Switch Connection", true, &switch_refs)?;

    let connections_item = MenuItem::with_id(
        app,
        "tray:connections",
        "Manage Connections & Pairing…",
        true,
        None::<&str>,
    )?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    let hide_item = MenuItem::with_id(app, "tray:hide", "Hide to Tray", true, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, "tray:quit", "Quit Anvil Agents", true, None::<&str>)?;

    if attention.total_attention_count > 0 {
        let mut label_parts = Vec::new();
        if attention.pending_reply_count > 0 {
            label_parts.push(format!(
                "{} pending {}",
                attention.pending_reply_count,
                if attention.pending_reply_count == 1 {
                    "reply"
                } else {
                    "replies"
                }
            ));
        }
        if attention.waiting_handoff_count > 0 {
            label_parts.push(format!(
                "{} browser {}",
                attention.waiting_handoff_count,
                if attention.waiting_handoff_count == 1 {
                    "handoff"
                } else {
                    "handoffs"
                }
            ));
        }
        let other_count = attention
            .total_attention_count
            .saturating_sub(attention.pending_reply_count + attention.waiting_handoff_count);
        if other_count > 0 {
            label_parts.push(format!(
                "{other_count} inbox {}",
                if other_count == 1 { "item" } else { "items" }
            ));
        }
        let inbox_label = if label_parts.is_empty() {
            format!("Inbox ({} needs you)", attention.total_attention_count)
        } else {
            format!("Needs You: {}", label_parts.join(" · "))
        };
        let inbox_item = MenuItem::with_id(
            app,
            "tray:inbox",
            inbox_label,
            true,
            None::<&str>,
        )?;
        Menu::with_items(
            app,
            &[
                &status_item,
                &inbox_item,
                &sep1,
                &open_item,
                &new_chat_item,
                &studio_item,
                &switch_submenu,
                &connections_item,
                &sep2,
                &hide_item,
                &quit_item,
            ],
        )
    } else {
        Menu::with_items(
            app,
            &[
                &status_item,
                &sep1,
                &open_item,
                &new_chat_item,
                &studio_item,
                &switch_submenu,
                &connections_item,
                &sep2,
                &hide_item,
                &quit_item,
            ],
        )
    }
}
