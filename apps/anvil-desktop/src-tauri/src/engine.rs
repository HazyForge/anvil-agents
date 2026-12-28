//! Persistent background daemon controller managing hydration, live WebSocket replay,
//! reconnects, snapshot emission, system tray updates, and native OS notifications.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anvil_protocol::{
    BrowserHandoffFrameDto, BrowserHandoffInput, BrowserHandoffSessionDto,
    ChatArchiveSearchHitDto, ChatAsideAnchorDto,
    ChatAsideThreadDto, ChatStackSummaryDto,
    ClientRequest, ClientResponsePayload, ClientSurface, ContextCompositionReportDto, DaemonEvent,
    DaemonWireFrame, DiscoveredMeshPeer, ExecutionInboxDto, GlobalGoalDto, GlobalPauseStateDto,
    GoalDirectorConfigDto,
    GoalDirectorOverviewDto, GoalDispatchDto, InterAgentMessageDto, InterAgentRouteRequestDto,
    InterventionActionDto, PeerFsDiffResponse,
    PeerFsTreeResponse, QuestionAnswerDto, QuestionPromptDto, QuotaResetNoticeIngestRequestDto,
    ReconciliationStrategy,
    ResolveProductSpecChangeRequestDto, StageProductSpecChangeRequestDto, StartHarnessLoginRequest,
    SystemPromptCatalogDto,
    WorkspaceSyncResolution,
};
use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use tauri::{AppHandle, Emitter};
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tracing::{info, warn};

use crate::config::{
    ConnectionKind, ConnectionProfile, DesktopConfig, DesktopPreferences, normalize_base_url,
    resolve_studio_url, save_config,
};
use crate::notify;
use crate::state::{ConnectionPhase, DesktopSnapshot, DesktopStateStore};
use crate::transport::{self, ConnectionProbeResult, TransportError};
use crate::tray::{self, TrayFingerprint};

pub const EVENT_SNAPSHOT: &str = "desktop:snapshot";

pub struct DesktopEngine {
    pub store: Mutex<DesktopStateStore>,
    pub http: reqwest::Client,
    reconnect_tx: watch::Sender<u64>,
    last_tray: Mutex<Option<TrayFingerprint>>,
    quitting: AtomicBool,
    inbox_refresh_in_flight: AtomicBool,
    inbox_refresh_pending: AtomicBool,
}

impl DesktopEngine {
    pub fn new(config: DesktopConfig) -> Arc<Self> {
        let (reconnect_tx, _) = watch::channel(0u64);
        Arc::new(Self {
            store: Mutex::new(DesktopStateStore::new(config)),
            http: transport::build_http_client(),
            reconnect_tx,
            last_tray: Mutex::new(None),
            quitting: AtomicBool::new(false),
            inbox_refresh_in_flight: AtomicBool::new(false),
            inbox_refresh_pending: AtomicBool::new(false),
        })
    }

    pub fn schedule_inbox_refresh(self: &Arc<Self>, app: AppHandle) {
        if self.inbox_refresh_in_flight.swap(true, Ordering::SeqCst) {
            self.inbox_refresh_pending.store(true, Ordering::SeqCst);
            return;
        }
        let eng = Arc::clone(self);
        tauri::async_runtime::spawn(async move {
            loop {
                eng.inbox_refresh_pending.store(false, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(120)).await;
                if let Ok(conn) = eng.active_connection()
                    && eng.refresh_execution_inbox_inner(&conn).await.is_ok()
                {
                    eng.emit_and_sync_tray(&app);
                }
                if eng.inbox_refresh_pending.swap(false, Ordering::SeqCst) {
                    continue;
                }
                eng.inbox_refresh_in_flight.store(false, Ordering::SeqCst);
                if eng.inbox_refresh_pending.load(Ordering::SeqCst)
                    && !eng.inbox_refresh_in_flight.swap(true, Ordering::SeqCst)
                {
                    continue;
                }
                break;
            }
        });
    }

    pub fn is_quitting(&self) -> bool {
        self.quitting.load(Ordering::SeqCst)
    }

    pub fn mark_quitting(&self) {
        self.quitting.store(true, Ordering::SeqCst);
    }

    pub fn close_to_tray_enabled(&self) -> bool {
        self.store
            .lock()
            .map(|s| s.config.preferences.close_to_tray)
            .unwrap_or(true)
    }

    pub fn snapshot(&self) -> DesktopSnapshot {
        self.store.lock().unwrap().snapshot()
    }

    pub fn open_iso_studio(
        &self,
        view: Option<String>,
        project_id: Option<String>,
    ) -> Result<String, String> {
        let (base_url, studio_override) = {
            let guard = self.store.lock().unwrap();
            match guard.config.active_profile() {
                Some(p) => (p.base_url.clone(), p.studio_url.clone()),
                None => ("http://127.0.0.1:4180".to_string(), None),
            }
        };
        let url = resolve_studio_url(
            &base_url,
            studio_override.as_deref(),
            view.as_deref(),
            project_id.as_deref(),
        );
        crate::commands::open_external_url(url.clone())?;
        Ok(url)
    }

    pub fn trigger_reconnect(&self) {
        let next = self.reconnect_tx.borrow().wrapping_add(1);
        let _ = self.reconnect_tx.send(next);
    }

    pub fn emit_and_sync_tray(&self, app: &AppHandle) {
        let snap = self.snapshot();
        let fp = TrayFingerprint::from_state(
            &snap.attention,
            &snap.active_profile_id,
            &snap.profiles,
        );
        let should_update_tray = {
            let mut guard = self.last_tray.lock().unwrap();
            if guard.as_ref() != Some(&fp) {
                *guard = Some(fp);
                true
            } else {
                false
            }
        };
        if should_update_tray {
            tray::refresh_tray(
                app,
                &snap.attention,
                &snap.active_profile_id,
                &snap.profiles,
            );
        }
        let _ = app.emit(EVENT_SNAPSHOT, &snap);
    }

    pub fn active_connection(&self) -> Result<ConnectionProfile, String> {
        let guard = self.store.lock().unwrap();
        guard
            .config
            .active_profile()
            .cloned()
            .ok_or_else(|| "No connection profile configured.".to_string())
    }

    pub fn switch_connection_profile(
        &self,
        app: &AppHandle,
        profile_id: &str,
    ) -> Result<DesktopSnapshot, String> {
        {
            let mut guard = self.store.lock().unwrap();
            guard.config.set_active_profile(profile_id)?;
            save_config(&guard.config)?;
            guard.clear_daemon_session();
            guard.set_phase(ConnectionPhase::Connecting, None);
        }
        self.emit_and_sync_tray(app);
        self.trigger_reconnect();
        Ok(self.snapshot())
    }

    pub fn upsert_connection_profile(
        &self,
        app: &AppHandle,
        id: Option<String>,
        name: String,
        base_url: String,
        studio_url: Option<String>,
        kind: ConnectionKind,
        bearer_token: Option<String>,
        switch_immediately: bool,
    ) -> Result<DesktopSnapshot, String> {
        let normalized_url = normalize_base_url(&base_url)?;
        let clean_studio_url = match studio_url
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            Some(raw) => Some(normalize_base_url(&raw)?),
            None => None,
        };
        let clean_name = if name.trim().is_empty() {
            normalized_url.clone()
        } else {
            name.trim().to_string()
        };
        let clean_token = bearer_token
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());

        let switched = {
            let mut guard = self.store.lock().unwrap();
            let saved = guard.config.upsert_profile(ConnectionProfile {
                id: id.unwrap_or_default(),
                name: clean_name,
                base_url: normalized_url,
                studio_url: clean_studio_url,
                bearer_token: clean_token,
                device_id: None,
                device_label: None,
                kind,
                last_connected_at: None,
            });
            let mut reconnect = saved.id == guard.config.active_profile_id;
            if switch_immediately {
                guard.config.active_profile_id = saved.id;
                guard.clear_daemon_session();
                guard.set_phase(ConnectionPhase::Connecting, None);
                reconnect = true;
            }
            save_config(&guard.config)?;
            reconnect
        };
        self.emit_and_sync_tray(app);
        if switched {
            self.trigger_reconnect();
        }
        Ok(self.snapshot())
    }

    pub fn delete_connection_profile(
        &self,
        app: &AppHandle,
        profile_id: &str,
    ) -> Result<DesktopSnapshot, String> {
        let active_changed = {
            let mut guard = self.store.lock().unwrap();
            let prev_active = guard.config.active_profile_id.clone();
            guard.config.delete_profile(profile_id)?;
            save_config(&guard.config)?;
            let changed = prev_active != guard.config.active_profile_id;
            if changed {
                guard.clear_daemon_session();
                guard.set_phase(ConnectionPhase::Connecting, None);
            }
            changed
        };
        self.emit_and_sync_tray(app);
        if active_changed {
            self.trigger_reconnect();
        }
        Ok(self.snapshot())
    }

    pub async fn pair_connection(
        &self,
        app: &AppHandle,
        base_url: String,
        code: String,
        profile_name: Option<String>,
        device_label: Option<String>,
    ) -> Result<DesktopSnapshot, String> {
        let label = device_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(transport::default_desktop_label);
        let (normalized_url, claimed) =
            transport::claim_pairing_code(&self.http, &base_url, &code, &label)
                .await
                .map_err(|e| e.to_string())?;

        {
            let mut guard = self.store.lock().unwrap();
            let existing_id = guard.config.find_by_url(&normalized_url).map(|p| p.id.clone());
            let name = profile_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| {
                    existing_id.as_deref().and_then(|eid| {
                        guard
                            .config
                            .profiles
                            .iter()
                            .find(|p| p.id == eid)
                            .map(|p| p.name.clone())
                    })
                })
                .unwrap_or_else(|| format!("Paired ({normalized_url})"));

            let kind = if normalized_url.contains("127.0.0.1") || normalized_url.contains("localhost") {
                ConnectionKind::Local
            } else {
                ConnectionKind::Remote
            };

            let saved = guard.config.upsert_profile(ConnectionProfile {
                id: existing_id.unwrap_or_default(),
                name,
                base_url: normalized_url,
                studio_url: None,
                bearer_token: Some(claimed.token),
                device_id: Some(claimed.device.device_id),
                device_label: Some(claimed.device.label),
                kind,
                last_connected_at: Some(Utc::now()),
            });
            guard.config.active_profile_id = saved.id;
            guard.clear_daemon_session();
            guard.set_phase(ConnectionPhase::Connecting, None);
            save_config(&guard.config)?;
        }
        self.emit_and_sync_tray(app);
        self.trigger_reconnect();
        Ok(self.snapshot())
    }

    pub fn update_preferences(
        &self,
        app: &AppHandle,
        prefs: DesktopPreferences,
    ) -> Result<DesktopSnapshot, String> {
        {
            let mut guard = self.store.lock().unwrap();
            guard.config.preferences = prefs;
            guard.config.ensure_valid();
            save_config(&guard.config)?;
        }
        self.emit_and_sync_tray(app);
        Ok(self.snapshot())
    }

    pub async fn probe_endpoint(
        &self,
        base_url: String,
        profile_id: Option<String>,
    ) -> ConnectionProbeResult {
        let token = profile_id.and_then(|pid| {
            let guard = self.store.lock().unwrap();
            guard
                .config
                .profiles
                .iter()
                .find(|p| p.id == pid)
                .and_then(|p| p.bearer_token.clone())
        });
        transport::probe_connection(&self.http, &base_url, token.as_deref()).await
    }

    pub async fn select_chat(
        &self,
        app: &AppHandle,
        destination: String,
    ) -> Result<DesktopSnapshot, String> {
        let dest = destination.trim().to_string();
        if dest.is_empty() {
            return Err("Chat destination cannot be empty.".to_string());
        }
        let prefetch_first = self
            .store
            .lock()
            .unwrap()
            .should_prefetch_timeline_before_switch(&dest);
        if !prefetch_first {
            {
                let mut guard = self.store.lock().unwrap();
                guard.set_active_destination(dest.clone());
            }
            self.emit_and_sync_tray(app);
        }

        let conn = self.active_connection()?;
        if let Ok(page) = transport::fetch_timeline(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            &dest,
            None,
            60,
        )
        .await
        {
            {
                let mut guard = self.store.lock().unwrap();
                if prefetch_first {
                    guard.set_active_destination(dest.clone());
                }
                guard.apply_timeline_page(page);
            }
            self.emit_and_sync_tray(app);
        } else if prefetch_first {
            {
                let mut guard = self.store.lock().unwrap();
                guard.set_active_destination(dest.clone());
            }
            self.emit_and_sync_tray(app);
        }
        Ok(self.snapshot())
    }

    pub async fn create_chat(
        &self,
        app: &AppHandle,
        title: Option<String>,
    ) -> Result<ChatStackSummaryDto, String> {
        let conn = self.active_connection()?;
        let clean_title = title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let payload = transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::CreateChat { title: clean_title },
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        let ClientResponsePayload::ChatCreated(chat) = payload else {
            return Err("Unexpected CreateChat response from daemon.".to_string());
        };
        {
            let mut guard = self.store.lock().unwrap();
            guard.upsert_chat_summary(chat.clone());
            guard.set_active_destination(chat.destination.clone());
        }
        self.emit_and_sync_tray(app);
        Ok(chat)
    }

    pub async fn load_older_history(&self, app: &AppHandle) -> Result<DesktopSnapshot, String> {
        let conn = self.active_connection()?;
        let (dest, oldest) = {
            let guard = self.store.lock().unwrap();
            let snap = guard.snapshot();
            (snap.active_destination, snap.oldest_seq)
        };
        let Some(before) = oldest else {
            return Ok(self.snapshot());
        };
        if before <= 1 {
            return Ok(self.snapshot());
        }
        let page = transport::fetch_timeline(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            &dest,
            Some(before),
            60,
        )
        .await
        .map_err(|e| e.to_string())?;
        self.store.lock().unwrap().apply_timeline_page(page);
        self.emit_and_sync_tray(app);
        Ok(self.snapshot())
    }

    pub async fn send_message(
        &self,
        app: &AppHandle,
        content: String,
        destination: Option<String>,
        target_worker: Option<String>,
        reply_context: Option<anvil_protocol::ReplyContextDto>,
    ) -> Result<DesktopSnapshot, String> {
        let trimmed = content.trim().to_string();
        if trimmed.is_empty() {
            return Err("Message cannot be empty.".to_string());
        }
        let clean_reply_context = reply_context.and_then(|rc| rc.normalized());
        let conn = self.active_connection()?;
        let (dest, worker, local_id, idem) = {
            let mut guard = self.store.lock().unwrap();
            let dest = destination
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| guard.active_destination.clone());
            let worker = target_worker
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
                .map(ToString::to_string)
                .or_else(|| guard.selected_worker.clone());
            let (local_id, idem) =
                guard.begin_optimistic_send(&dest, trimmed.clone(), clean_reply_context.clone());
            (dest, worker, local_id, idem)
        };
        self.emit_and_sync_tray(app);

        let sender_label = conn
            .device_label
            .clone()
            .unwrap_or_else(|| "user".to_string());
        let res = transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::SendMessage {
                content: trimmed,
                sender: Some(sender_label),
                destination: Some(dest.clone()),
                source_surface: Some(ClientSurface::Desktop),
                target_worker: worker,
                reply_context: clean_reply_context,
            },
            Some(idem.clone()),
        )
        .await;

        match res {
            Ok(ClientResponsePayload::MessageAccepted {
                message_id,
                cursor,
                ..
            }) => {
                self.store.lock().unwrap().mark_send_accepted(
                    &dest,
                    &local_id,
                    &idem,
                    message_id,
                    cursor,
                );
                self.emit_and_sync_tray(app);
                Ok(self.snapshot())
            }
            Ok(_) => {
                self.emit_and_sync_tray(app);
                Ok(self.snapshot())
            }
            Err(err) => {
                self.store.lock().unwrap().mark_send_failed(&dest, &local_id);
                self.emit_and_sync_tray(app);
                Err(err.to_string())
            }
        }
    }

    pub async fn retry_message(
        &self,
        app: &AppHandle,
        message_id: String,
        destination: Option<String>,
    ) -> Result<DesktopSnapshot, String> {
        let conn = self.active_connection()?;
        let explicit_dest = destination
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let is_post_ingest = {
            let guard = self.store.lock().unwrap();
            let dest = explicit_dest
                .clone()
                .unwrap_or_else(|| guard.active_destination.clone());
            guard.is_post_ingest_processing_failure(&dest, &message_id)
                || (!message_id.starts_with("local-") && explicit_dest.is_some())
        };
        if is_post_ingest {
            let dest = {
                let mut guard = self.store.lock().unwrap();
                let dest = explicit_dest.unwrap_or_else(|| guard.active_destination.clone());
                guard.mark_processing_retrying(&dest, &message_id);
                dest
            };
            self.emit_and_sync_tray(app);
            transport::call_rpc(
                &self.http,
                &conn.base_url,
                conn.bearer_token.as_deref(),
                ClientRequest::RetryMessageProcessing {
                    message_id,
                    destination: Some(dest),
                },
                None,
            )
            .await
            .map_err(|e| e.to_string())?;
            let _ = self.refresh_execution_inbox_inner(&conn).await;
            self.emit_and_sync_tray(app);
            return Ok(self.snapshot());
        }
        let (dest, worker, content, idem, reply_context) = {
            let mut guard = self.store.lock().unwrap();
            let dest = guard.active_destination.clone();
            let worker = guard.selected_worker.clone();
            let Some((content, idem, reply_context)) = guard.prepare_retry(&dest, &message_id)
            else {
                return Err("Message is not in a failed state.".to_string());
            };
            (dest, worker, content, idem, reply_context)
        };
        self.emit_and_sync_tray(app);

        let sender_label = conn
            .device_label
            .clone()
            .unwrap_or_else(|| "user".to_string());
        match transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::SendMessage {
                content,
                sender: Some(sender_label),
                destination: Some(dest.clone()),
                source_surface: Some(ClientSurface::Desktop),
                target_worker: worker,
                reply_context,
            },
            Some(idem.clone()),
        )
        .await
        {
            Ok(ClientResponsePayload::MessageAccepted {
                message_id: canon_id,
                cursor,
                ..
            }) => {
                self.store.lock().unwrap().mark_send_accepted(
                    &dest,
                    &message_id,
                    &idem,
                    canon_id,
                    cursor,
                );
                self.emit_and_sync_tray(app);
                Ok(self.snapshot())
            }
            Ok(_) => Ok(self.snapshot()),
            Err(err) => {
                self.store
                    .lock()
                    .unwrap()
                    .mark_send_failed(&dest, &message_id);
                self.emit_and_sync_tray(app);
                Err(err.to_string())
            }
        }
    }

    pub async fn flush_burst(&self) -> Result<(), String> {
        let conn = self.active_connection()?;
        transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::FlushBurst,
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub async fn resolve_pending_reply(
        &self,
        app: &AppHandle,
        message_id: String,
    ) -> Result<DesktopSnapshot, String> {
        let conn = self.active_connection()?;
        transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::ResolvePendingReply {
                message_id: message_id.clone(),
            },
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        self.store
            .lock()
            .unwrap()
            .resolve_pending_local(&message_id);
        let _ = self.refresh_execution_inbox_inner(&conn).await;
        self.emit_and_sync_tray(app);
        Ok(self.snapshot())
    }

    pub async fn search_archive(
        &self,
        query: String,
    ) -> Result<Vec<ChatArchiveSearchHitDto>, String> {
        let conn = self.active_connection()?;
        transport::search_chat_archive(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            query,
            24,
        )
        .await
        .map_err(|e| e.to_string())
    }

    pub async fn set_builder_paused(
        &self,
        app: &AppHandle,
        project_id: String,
        paused: bool,
    ) -> Result<DesktopSnapshot, String> {
        let conn = self.active_connection()?;
        transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::SetBuilderPaused { project_id, paused },
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        if let Ok(projects) =
            transport::fetch_projects(&self.http, &conn.base_url, conn.bearer_token.as_deref())
                .await
        {
            self.store.lock().unwrap().set_projects(projects);
        }
        let _ = self.refresh_execution_inbox_inner(&conn).await;
        self.emit_and_sync_tray(app);
        Ok(self.snapshot())
    }

    /// Pause every project and background loop on the daemon. With `abort_active = false` an
    /// already-active pause only has its reason updated.
    pub async fn pause_all(
        &self,
        app: &AppHandle,
        reason: Option<String>,
        abort_active: bool,
    ) -> Result<serde_json::Value, String> {
        self.global_pause_rpc(
            app,
            ClientRequest::PauseAll {
                reason,
                abort_active,
            },
        )
        .await
    }

    pub async fn resume_all(&self, app: &AppHandle) -> Result<serde_json::Value, String> {
        self.global_pause_rpc(app, ClientRequest::ResumeAll).await
    }

    async fn global_pause_rpc(
        &self,
        app: &AppHandle,
        request: ClientRequest,
    ) -> Result<serde_json::Value, String> {
        let conn = self.active_connection()?;
        let result = transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            request,
            None,
        )
        .await;
        // Re-read rather than adopt the action's own response: pausing can take a while, and
        // another client may have resumed since.
        let tok = conn.bearer_token.as_deref();
        let (current, projects) = tokio::join!(
            transport::call_rpc(
                &self.http,
                &conn.base_url,
                tok,
                ClientRequest::GetGlobalPause,
                None,
            ),
            transport::fetch_projects(&self.http, &conn.base_url, tok),
        );
        if self.active_connection().is_ok_and(|c| c.id == conn.id) {
            let mut guard = self.store.lock().unwrap();
            if let Ok(ClientResponsePayload::Json(v)) = current
                && let Ok(state) = serde_json::from_value::<GlobalPauseStateDto>(v)
            {
                guard.set_global_pause(state);
            }
            if let Ok(projects) = projects {
                guard.set_projects(projects);
            }
        }
        self.emit_and_sync_tray(app);
        match result.map_err(|e| e.to_string())? {
            ClientResponsePayload::Json(v) => Ok(v),
            other => Err(format!("unexpected Pause All response: {other:?}")),
        }
    }

    pub async fn set_project_machine_lock(
        &self,
        app: &AppHandle,
        project_id: String,
        locked: bool,
    ) -> Result<DesktopSnapshot, String> {
        let conn = self.active_connection()?;
        transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::SetProjectMachineLock { project_id, locked },
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        if let Ok(projects) =
            transport::fetch_projects(&self.http, &conn.base_url, conn.bearer_token.as_deref())
                .await
        {
            self.store.lock().unwrap().set_projects(projects);
        }
        self.emit_and_sync_tray(app);
        Ok(self.snapshot())
    }

    pub async fn set_project_focus_order(
        &self,
        app: &AppHandle,
        project_ids: Vec<String>,
    ) -> Result<DesktopSnapshot, String> {
        let conn = self.active_connection()?;
        transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::SetProjectFocusOrder { project_ids },
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        if let Ok(projects) =
            transport::fetch_projects(&self.http, &conn.base_url, conn.bearer_token.as_deref())
                .await
        {
            self.store.lock().unwrap().set_projects(projects);
        }
        let _ = self.refresh_goals_overview_inner(&conn, 7).await;
        self.emit_and_sync_tray(app);
        Ok(self.snapshot())
    }

    pub async fn abort_builder(&self, project_id: String) -> Result<(), String> {
        let conn = self.active_connection()?;
        transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::AbortBuilder { project_id },
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub async fn trigger_feeder(
        &self,
        app: &AppHandle,
        project_id: String,
    ) -> Result<(), String> {
        let conn = self.active_connection()?;
        transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::TriggerFeeder { project_id },
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        let _ = self.refresh_execution_inbox_inner(&conn).await;
        self.emit_and_sync_tray(app);
        Ok(())
    }

    pub async fn steer_work(
        &self,
        project_id: String,
        work_item_id: String,
        note: String,
    ) -> Result<(), String> {
        let conn = self.active_connection()?;
        transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::SteerWork {
                project_id,
                work_item_id: Some(work_item_id),
                note,
            },
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub async fn cancel_work(
        &self,
        app: &AppHandle,
        project_id: String,
        work_item_id: String,
        reason: String,
    ) -> Result<(), String> {
        let conn = self.active_connection()?;
        transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::CancelWork {
                project_id,
                work_item_id: Some(work_item_id),
                reason,
            },
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        let _ = self.refresh_execution_inbox_inner(&conn).await;
        self.emit_and_sync_tray(app);
        Ok(())
    }

    pub async fn cancel_ops_code(&self, exec_id: String) -> Result<(), String> {
        let conn = self.active_connection()?;
        transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::CancelOpsCode { exec_id },
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub async fn switch_runtime_profile(
        &self,
        app: &AppHandle,
        profile_id: String,
    ) -> Result<DesktopSnapshot, String> {
        let conn = self.active_connection()?;
        transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::SwitchProfile { profile_id },
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        let _ = self.hydrate_active(app, &conn).await;
        Ok(self.snapshot())
    }

    pub async fn refresh_telemetry(
        &self,
        app: &AppHandle,
        refresh_quotas: bool,
    ) -> Result<DesktopSnapshot, String> {
        let conn = self.active_connection()?;
        let (quotas, resources, cluster) = tokio::join!(
            transport::fetch_quotas(
                &self.http,
                &conn.base_url,
                conn.bearer_token.as_deref(),
                refresh_quotas
            ),
            transport::fetch_resources(&self.http, &conn.base_url, conn.bearer_token.as_deref()),
            transport::fetch_cluster(&self.http, &conn.base_url, conn.bearer_token.as_deref()),
        );
        {
            let mut guard = self.store.lock().unwrap();
            if let Ok(q) = quotas {
                guard.quotas = Some(q);
            }
            if let Ok(r) = resources {
                guard.resources = Some(r);
            }
            if let Ok(c) = cluster {
                guard.set_health_and_cluster(None, Some(c));
            }
        }
        let _ = self.refresh_goals_overview_inner(&conn, 7).await;
        let _ = self.refresh_execution_inbox_inner(&conn).await;
        self.emit_and_sync_tray(app);
        Ok(self.snapshot())
    }

    async fn refresh_execution_inbox_inner(
        &self,
        conn: &ConnectionProfile,
    ) -> Result<ExecutionInboxDto, String> {
        let inbox = transport::fetch_execution_inbox(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
        )
        .await
        .map_err(|e| e.to_string())?;
        self.store.lock().unwrap().execution_inbox = Some(inbox.clone());
        Ok(inbox)
    }

    pub async fn refresh_execution_inbox(
        &self,
        app: &AppHandle,
    ) -> Result<DesktopSnapshot, String> {
        let conn = self.active_connection()?;
        let _ = self.refresh_execution_inbox_inner(&conn).await?;
        self.emit_and_sync_tray(app);
        Ok(self.snapshot())
    }

    pub async fn dismiss_inbox_entry(
        &self,
        app: &AppHandle,
        entry_id: String,
        fingerprint: Option<String>,
        snooze_secs: Option<u64>,
    ) -> Result<DesktopSnapshot, String> {
        let conn = self.active_connection()?;
        transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::DismissInboxEntry {
                entry_id,
                fingerprint,
                snooze_secs,
            },
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        let _ = self.refresh_execution_inbox_inner(&conn).await;
        self.emit_and_sync_tray(app);
        Ok(self.snapshot())
    }

    pub async fn trigger_inbox_curation(
        &self,
        app: &AppHandle,
        force: bool,
    ) -> Result<DesktopSnapshot, String> {
        let conn = self.active_connection()?;
        let inbox = transport::trigger_inbox_curation(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            force,
        )
        .await
        .map_err(|e| e.to_string())?;
        self.store.lock().unwrap().execution_inbox = Some(inbox);
        self.emit_and_sync_tray(app);
        Ok(self.snapshot())
    }

    pub async fn restore_inbox_curation(
        &self,
        app: &AppHandle,
        entry_id: String,
    ) -> Result<DesktopSnapshot, String> {
        let conn = self.active_connection()?;
        let inbox = transport::restore_inbox_curation(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            entry_id,
        )
        .await
        .map_err(|e| e.to_string())?;
        self.store.lock().unwrap().execution_inbox = Some(inbox);
        self.emit_and_sync_tray(app);
        Ok(self.snapshot())
    }

    pub async fn acknowledge_work_review(
        &self,
        app: &AppHandle,
        project_id: String,
        work_item_id: String,
        accepted: bool,
        note: Option<String>,
    ) -> Result<DesktopSnapshot, String> {
        let conn = self.active_connection()?;
        transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::AcknowledgeWorkReview {
                project_id,
                work_item_id,
                accepted,
                note,
            },
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        let _ = self.refresh_execution_inbox_inner(&conn).await;
        self.emit_and_sync_tray(app);
        Ok(self.snapshot())
    }

    pub async fn reopen_work_item(
        &self,
        app: &AppHandle,
        project_id: String,
        work_item_id: String,
        reason: String,
    ) -> Result<DesktopSnapshot, String> {
        let conn = self.active_connection()?;
        transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::ReopenWork {
                project_id,
                work_item_id,
                reason,
            },
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        let _ = self.refresh_execution_inbox_inner(&conn).await;
        self.emit_and_sync_tray(app);
        Ok(self.snapshot())
    }

    pub async fn resume_checkpoint(
        &self,
        app: &AppHandle,
        checkpoint_id: String,
    ) -> Result<DesktopSnapshot, String> {
        let conn = self.active_connection()?;
        transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::ResumeFromCheckpoint {
                checkpoint_id,
                target_worker_id: None,
                target_harness: None,
                target_model: None,
                extra_instructions: None,
            },
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        let _ = self.refresh_execution_inbox_inner(&conn).await;
        self.emit_and_sync_tray(app);
        Ok(self.snapshot())
    }

    pub async fn resolve_workspace_sync_conflict(
        &self,
        app: &AppHandle,
        conflict_id: String,
        resolution: WorkspaceSyncResolution,
    ) -> Result<DesktopSnapshot, String> {
        let conn = self.active_connection()?;
        transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::ResolveWorkspaceSyncConflict {
                conflict_id,
                resolution,
            },
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        let _ = self.refresh_execution_inbox_inner(&conn).await;
        self.emit_and_sync_tray(app);
        Ok(self.snapshot())
    }

    pub async fn reconcile_cluster(
        &self,
        app: &AppHandle,
        strategy: ReconciliationStrategy,
    ) -> Result<DesktopSnapshot, String> {
        let conn = self.active_connection()?;
        transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::ReconcileCluster { strategy },
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        let _ = self.refresh_execution_inbox_inner(&conn).await;
        self.emit_and_sync_tray(app);
        Ok(self.snapshot())
    }

    pub async fn execute_intervention(
        &self,
        app: &AppHandle,
        action: InterventionActionDto,
    ) -> Result<DesktopSnapshot, String> {
        let conn = self.active_connection()?;
        transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::ExecuteIntervention { action },
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        let _ = self.refresh_execution_inbox_inner(&conn).await;
        self.emit_and_sync_tray(app);
        Ok(self.snapshot())
    }

    async fn refresh_goals_overview_inner(
        &self,
        conn: &ConnectionProfile,
        days: u32,
    ) -> Result<GoalDirectorOverviewDto, String> {
        match transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::GetGoalDirectorOverview { days },
            None,
        )
        .await
        .map_err(|e| e.to_string())?
        {
            ClientResponsePayload::GoalDirectorOverview(ov) => {
                self.store.lock().unwrap().goals_overview = Some(ov.clone());
                Ok(ov)
            }
            other => Err(format!("unexpected goals overview response: {other:?}")),
        }
    }

    pub async fn refresh_goals_overview(
        &self,
        app: &AppHandle,
        days: u32,
    ) -> Result<DesktopSnapshot, String> {
        let conn = self.active_connection()?;
        let _ = self.refresh_goals_overview_inner(&conn, days).await?;
        self.emit_and_sync_tray(app);
        Ok(self.snapshot())
    }

    pub async fn upsert_global_goal(
        &self,
        app: &AppHandle,
        goal: GlobalGoalDto,
    ) -> Result<DesktopSnapshot, String> {
        let conn = self.active_connection()?;
        transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::UpsertGlobalGoal { goal },
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        let _ = self.refresh_goals_overview_inner(&conn, 7).await;
        self.emit_and_sync_tray(app);
        Ok(self.snapshot())
    }

    pub async fn delete_global_goal(
        &self,
        app: &AppHandle,
        goal_id: String,
    ) -> Result<DesktopSnapshot, String> {
        let conn = self.active_connection()?;
        transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::DeleteGlobalGoal { goal_id },
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        let _ = self.refresh_goals_overview_inner(&conn, 7).await;
        self.emit_and_sync_tray(app);
        Ok(self.snapshot())
    }

    pub async fn update_goal_director_config(
        &self,
        app: &AppHandle,
        config: GoalDirectorConfigDto,
    ) -> Result<DesktopSnapshot, String> {
        let conn = self.active_connection()?;
        transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::UpdateGoalDirectorConfig { config },
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        let _ = self.refresh_goals_overview_inner(&conn, 7).await;
        self.emit_and_sync_tray(app);
        Ok(self.snapshot())
    }

    pub async fn trigger_goal_director_sweep(
        &self,
        app: &AppHandle,
        reason: Option<String>,
        force: bool,
    ) -> Result<serde_json::Value, String> {
        let conn = self.active_connection()?;
        let val = match transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::TriggerGoalDirectorSweep { reason, force },
            None,
        )
        .await
        .map_err(|e| e.to_string())?
        {
            ClientResponsePayload::Json(v) => v,
            other => serde_json::json!({ "ok": true, "payload": format!("{other:?}") }),
        };
        let _ = self.refresh_goals_overview_inner(&conn, 7).await;
        self.emit_and_sync_tray(app);
        Ok(val)
    }

    pub async fn ingest_quota_reset_notice(
        &self,
        app: &AppHandle,
        request: QuotaResetNoticeIngestRequestDto,
    ) -> Result<DesktopSnapshot, String> {
        let conn = self.active_connection()?;
        transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::IngestQuotaResetNotice { request },
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        let _ = self.refresh_goals_overview_inner(&conn, 7).await;
        self.emit_and_sync_tray(app);
        Ok(self.snapshot())
    }

    pub async fn cancel_quota_drain(
        &self,
        app: &AppHandle,
        drain_id: String,
        reason: Option<String>,
    ) -> Result<DesktopSnapshot, String> {
        let conn = self.active_connection()?;
        transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::CancelQuotaDrain { drain_id, reason },
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        let _ = self.refresh_goals_overview_inner(&conn, 7).await;
        self.emit_and_sync_tray(app);
        Ok(self.snapshot())
    }

    pub async fn delete_quota_drain(
        &self,
        app: &AppHandle,
        drain_id: String,
    ) -> Result<DesktopSnapshot, String> {
        let conn = self.active_connection()?;
        transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::DeleteQuotaDrain { drain_id },
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        let _ = self.refresh_goals_overview_inner(&conn, 7).await;
        self.emit_and_sync_tray(app);
        Ok(self.snapshot())
    }

    pub async fn veto_goal_dispatch(
        &self,
        app: &AppHandle,
        dispatch_id: String,
        reason: Option<String>,
    ) -> Result<GoalDispatchDto, String> {
        let conn = self.active_connection()?;
        let updated = match transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::VetoGoalDispatch {
                dispatch_id,
                reason,
            },
            None,
        )
        .await
        .map_err(|e| e.to_string())?
        {
            ClientResponsePayload::GoalDispatch(d) => d,
            other => return Err(format!("unexpected veto response: {other:?}")),
        };
        let _ = self.refresh_goals_overview_inner(&conn, 7).await;
        let _ = self.refresh_execution_inbox_inner(&conn).await;
        self.emit_and_sync_tray(app);
        Ok(updated)
    }

    pub async fn execute_goal_dispatch_now(
        &self,
        app: &AppHandle,
        dispatch_id: String,
    ) -> Result<GoalDispatchDto, String> {
        let conn = self.active_connection()?;
        let updated = match transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::ExecuteGoalDispatchNow { dispatch_id },
            None,
        )
        .await
        .map_err(|e| e.to_string())?
        {
            ClientResponsePayload::GoalDispatch(d) => d,
            other => return Err(format!("unexpected execute response: {other:?}")),
        };
        let _ = self.refresh_goals_overview_inner(&conn, 7).await;
        let _ = self.refresh_execution_inbox_inner(&conn).await;
        self.emit_and_sync_tray(app);
        Ok(updated)
    }

    pub async fn answer_question(
        &self,
        app: &AppHandle,
        prompt_id: String,
        answers: Vec<QuestionAnswerDto>,
        destination: Option<String>,
    ) -> Result<DesktopSnapshot, String> {
        let conn = self.active_connection()?;
        let effective_dest = destination.or_else(|| {
            self.store
                .lock()
                .ok()
                .map(|g| g.active_destination.clone())
        });
        let updated: QuestionPromptDto = match transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::AnswerQuestion {
                prompt_id,
                answers,
                destination: effective_dest.clone(),
            },
            None,
        )
        .await
        .map_err(|e| e.to_string())?
        {
            ClientResponsePayload::QuestionPrompt(p) => p,
            other => return Err(format!("unexpected answer_question response: {other:?}")),
        };
        let dest_key = updated
            .destination
            .clone()
            .or(effective_dest)
            .unwrap_or_else(|| crate::state::DEFAULT_DESTINATION.to_string());
        if let Ok(mut guard) = self.store.lock() {
            guard.apply_question_prompt_update(&dest_key, updated);
        }
        let _ = self.refresh_execution_inbox_inner(&conn).await;
        self.emit_and_sync_tray(app);
        Ok(self.snapshot())
    }

    pub async fn dismiss_question(
        &self,
        app: &AppHandle,
        prompt_id: String,
        reason: Option<String>,
    ) -> Result<DesktopSnapshot, String> {
        let conn = self.active_connection()?;
        let updated: QuestionPromptDto = match transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::DismissQuestion { prompt_id, reason },
            None,
        )
        .await
        .map_err(|e| e.to_string())?
        {
            ClientResponsePayload::QuestionPrompt(p) => p,
            other => return Err(format!("unexpected dismiss_question response: {other:?}")),
        };
        let dest_key = updated
            .destination
            .clone()
            .unwrap_or_else(|| crate::state::DEFAULT_DESTINATION.to_string());
        if let Ok(mut guard) = self.store.lock() {
            guard.apply_question_prompt_update(&dest_key, updated);
        }
        let _ = self.refresh_execution_inbox_inner(&conn).await;
        self.emit_and_sync_tray(app);
        Ok(self.snapshot())
    }

    /// Issue a Product Spec RPC and unwrap its JSON payload for the WebView.
    async fn product_spec_rpc(&self, request: ClientRequest) -> Result<serde_json::Value, String> {
        let conn = self.active_connection()?;
        match transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            request,
            None,
        )
        .await
        .map_err(|e| e.to_string())?
        {
            ClientResponsePayload::Json(v) => Ok(v),
            other => Err(format!("unexpected Product Spec response: {other:?}")),
        }
    }

    async fn refresh_inbox_and_emit(&self, app: &AppHandle) {
        if let Ok(conn) = self.active_connection() {
            let _ = self.refresh_execution_inbox_inner(&conn).await;
        }
        self.emit_and_sync_tray(app);
    }

    pub async fn get_project_product_spec(
        &self,
        project_id: String,
    ) -> Result<serde_json::Value, String> {
        self.product_spec_rpc(ClientRequest::GetProjectProductSpec { project_id })
            .await
    }

    pub async fn update_project_product_spec(
        &self,
        project_id: String,
        content: String,
    ) -> Result<serde_json::Value, String> {
        self.product_spec_rpc(ClientRequest::UpdateProjectProductSpec {
            project_id,
            content,
        })
        .await
    }

    pub async fn stage_project_product_spec_changes(
        &self,
        app: &AppHandle,
        project_id: String,
        changes: Vec<StageProductSpecChangeRequestDto>,
    ) -> Result<serde_json::Value, String> {
        let res = self
            .product_spec_rpc(ClientRequest::StageProductSpecChange {
                project_id,
                changes,
            })
            .await?;
        self.refresh_inbox_and_emit(app).await;
        Ok(res)
    }

    /// Resolve exactly one Product Spec card, settling its chat widget, pending reply, and Inbox
    /// entry while leaving sibling cards untouched.
    pub async fn resolve_project_product_spec_change(
        &self,
        app: &AppHandle,
        request: ResolveProductSpecChangeRequestDto,
    ) -> Result<serde_json::Value, String> {
        let res = self
            .product_spec_rpc(ClientRequest::ResolveProductSpecChange { request })
            .await?;
        if let Some(prompt) = res
            .get("prompt")
            .cloned()
            .and_then(|v| serde_json::from_value::<QuestionPromptDto>(v).ok())
        {
            let dest = prompt
                .destination
                .clone()
                .unwrap_or_else(|| crate::state::DEFAULT_DESTINATION.to_string());
            if let Ok(mut guard) = self.store.lock() {
                guard.apply_question_prompt_update(&dest, prompt);
            }
        }
        self.refresh_inbox_and_emit(app).await;
        Ok(res)
    }

    pub async fn route_inter_agent_message(
        &self,
        request: InterAgentRouteRequestDto,
    ) -> Result<InterAgentMessageDto, String> {
        let conn = self.active_connection()?;
        match transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::RouteInterAgentMessage { request },
            None,
        )
        .await
        .map_err(|e| e.to_string())?
        {
            ClientResponsePayload::Json(val) => serde_json::from_value(val)
                .map_err(|e| format!("failed decoding inter-agent message: {e}")),
            other => Err(format!(
                "unexpected route_inter_agent_message response: {other:?}"
            )),
        }
    }

    pub async fn send_chat_aside(
        &self,
        destination: Option<String>,
        thread_id: Option<String>,
        anchor: Option<ChatAsideAnchorDto>,
        message: String,
    ) -> Result<ChatAsideThreadDto, String> {
        let conn = self.active_connection()?;
        let eff_dest = destination.or_else(|| {
            self.store
                .lock()
                .ok()
                .map(|g| g.active_destination.clone())
        });
        match transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::SendChatAside {
                destination: eff_dest,
                thread_id,
                anchor,
                message,
            },
            None,
        )
        .await
        .map_err(|e| e.to_string())?
        {
            ClientResponsePayload::Json(val) => {
                let thread_val = val.get("thread").cloned().unwrap_or(val);
                serde_json::from_value(thread_val)
                    .map_err(|e| format!("failed decoding chat aside thread: {e}"))
            }
            other => Err(format!("unexpected send_chat_aside response: {other:?}")),
        }
    }

    pub async fn list_chat_asides(
        &self,
        destination: Option<String>,
        limit: Option<usize>,
    ) -> Result<Vec<ChatAsideThreadDto>, String> {
        let conn = self.active_connection()?;
        match transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::ListChatAsides {
                destination,
                limit: limit.unwrap_or(40),
            },
            None,
        )
        .await
        .map_err(|e| e.to_string())?
        {
            ClientResponsePayload::Json(val) => {
                let arr = val.get("threads").cloned().unwrap_or(val);
                serde_json::from_value(arr)
                    .map_err(|e| format!("failed decoding chat aside threads: {e}"))
            }
            other => Err(format!("unexpected list_chat_asides response: {other:?}")),
        }
    }

    pub async fn clear_chat_aside(&self, thread_id: String) -> Result<bool, String> {
        let conn = self.active_connection()?;
        match transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::ClearChatAside { thread_id },
            None,
        )
        .await
        .map_err(|e| e.to_string())?
        {
            ClientResponsePayload::Json(val) => Ok(val
                .get("removed")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)),
            other => Err(format!("unexpected clear_chat_aside response: {other:?}")),
        }
    }

    pub async fn discover_mesh_peers(&self) -> Result<Vec<DiscoveredMeshPeer>, String> {
        let conn = self.active_connection()?;
        transport::fetch_mesh_peers(&self.http, &conn.base_url, conn.bearer_token.as_deref())
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn capture_handoff_frame(
        &self,
        app: &AppHandle,
        session_id: String,
    ) -> Result<BrowserHandoffFrameDto, String> {
        let conn = self.active_connection()?;
        match transport::capture_handoff_frame(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            session_id.clone(),
        )
        .await
        {
            Ok(frame) => Ok(frame),
            Err(err) => {
                let msg = err.to_string();
                if is_unknown_handoff_error(&msg)
                    && self.store.lock().unwrap().remove_browser_handoff(&session_id)
                {
                    self.emit_and_sync_tray(app);
                }
                Err(msg)
            }
        }
    }

    pub async fn dispatch_handoff_input(
        &self,
        app: &AppHandle,
        session_id: String,
        input: BrowserHandoffInput,
    ) -> Result<BrowserHandoffFrameDto, String> {
        let conn = self.active_connection()?;
        match transport::dispatch_handoff_input(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            session_id.clone(),
            input,
        )
        .await
        {
            Ok(frame) => Ok(frame),
            Err(err) => {
                let msg = err.to_string();
                if is_unknown_handoff_error(&msg)
                    && self.store.lock().unwrap().remove_browser_handoff(&session_id)
                {
                    self.emit_and_sync_tray(app);
                }
                Err(msg)
            }
        }
    }

    pub async fn relay_handoff_oauth(
        &self,
        app: &AppHandle,
        session_id: String,
        callback_url: String,
    ) -> Result<(), String> {
        let conn = self.active_connection()?;
        match transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::RelayBrowserOAuthCallback {
                session_id: session_id.clone(),
                callback_url,
            },
            None,
        )
        .await
        {
            Ok(_) => Ok(()),
            Err(err) => {
                let msg = err.to_string();
                if is_unknown_handoff_error(&msg)
                    && self.store.lock().unwrap().remove_browser_handoff(&session_id)
                {
                    self.emit_and_sync_tray(app);
                }
                Err(msg)
            }
        }
    }

    pub async fn start_harness_login(
        &self,
        app: &AppHandle,
        request: StartHarnessLoginRequest,
    ) -> Result<BrowserHandoffSessionDto, String> {
        let conn = self.active_connection()?;
        let session = transport::start_harness_login(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            request,
        )
        .await
        .map_err(|e| e.to_string())?;
        self.store
            .lock()
            .unwrap()
            .upsert_browser_handoff(session.clone());
        if session.auth_status.as_deref() == Some("verified")
            && let Ok(q) =
                transport::fetch_quotas(&self.http, &conn.base_url, conn.bearer_token.as_deref(), true)
                    .await
        {
            self.store.lock().unwrap().quotas = Some(q);
        }
        self.emit_and_sync_tray(app);
        Ok(session)
    }

    pub async fn verify_handoff_auth(
        &self,
        app: &AppHandle,
        session_id: String,
    ) -> Result<BrowserHandoffSessionDto, String> {
        let conn = self.active_connection()?;
        match transport::verify_handoff_auth(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            session_id.clone(),
        )
        .await
        {
            Ok(session) => {
                let verified = session.auth_status.as_deref() == Some("verified");
                self.store
                    .lock()
                    .unwrap()
                    .upsert_browser_handoff(session.clone());
                if verified
                    && let Ok(q) = transport::fetch_quotas(
                        &self.http,
                        &conn.base_url,
                        conn.bearer_token.as_deref(),
                        true,
                    )
                    .await
                {
                    self.store.lock().unwrap().quotas = Some(q);
                }
                self.emit_and_sync_tray(app);
                Ok(session)
            }
            Err(err) => {
                let msg = err.to_string();
                if is_unknown_handoff_error(&msg)
                    && self.store.lock().unwrap().remove_browser_handoff(&session_id)
                {
                    self.emit_and_sync_tray(app);
                }
                Err(msg)
            }
        }
    }

    pub async fn complete_handoff(
        &self,
        app: &AppHandle,
        session_id: String,
        note: Option<String>,
    ) -> Result<DesktopSnapshot, String> {
        let conn = self.active_connection()?;
        match transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::CompleteBrowserHandoff {
                session_id: session_id.clone(),
                note,
            },
            None,
        )
        .await
        {
            Ok(ClientResponsePayload::BrowserHandoff(session)) => {
                let is_verified = session.auth_status.as_deref() == Some("verified");
                self.store.lock().unwrap().upsert_browser_handoff(session);
                let _ = self.refresh_execution_inbox_inner(&conn).await;
                if is_verified
                    && let Ok(q) = transport::fetch_quotas(
                        &self.http,
                        &conn.base_url,
                        conn.bearer_token.as_deref(),
                        true,
                    )
                    .await
                {
                    self.store.lock().unwrap().quotas = Some(q);
                }
                self.emit_and_sync_tray(app);
            }
            Ok(_) => {}
            Err(err) => {
                let msg = err.to_string();
                if is_unknown_handoff_error(&msg) {
                    if self.store.lock().unwrap().remove_browser_handoff(&session_id) {
                        let _ = self.refresh_execution_inbox_inner(&conn).await;
                        self.emit_and_sync_tray(app);
                    }
                } else {
                    return Err(msg);
                }
            }
        }
        Ok(self.snapshot())
    }

    pub async fn close_handoff(
        &self,
        app: &AppHandle,
        session_id: String,
    ) -> Result<DesktopSnapshot, String> {
        let conn = self.active_connection()?;
        match transport::call_rpc(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            ClientRequest::CloseBrowserHandoff {
                session_id: session_id.clone(),
            },
            None,
        )
        .await
        {
            Ok(ClientResponsePayload::BrowserHandoff(session)) => {
                self.store.lock().unwrap().upsert_browser_handoff(session);
                let _ = self.refresh_execution_inbox_inner(&conn).await;
                self.emit_and_sync_tray(app);
            }
            Ok(_) => {}
            Err(err) => {
                let msg = err.to_string();
                if is_unknown_handoff_error(&msg) {
                    if self.store.lock().unwrap().remove_browser_handoff(&session_id) {
                        let _ = self.refresh_execution_inbox_inner(&conn).await;
                        self.emit_and_sync_tray(app);
                    }
                } else {
                    return Err(msg);
                }
            }
        }
        Ok(self.snapshot())
    }

    pub async fn inspect_workspace_tree(
        &self,
        project_id: String,
    ) -> Result<PeerFsTreeResponse, String> {
        let conn = self.active_connection()?;
        transport::inspect_fs_tree(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            project_id,
        )
        .await
        .map_err(|e| e.to_string())
    }

    pub async fn inspect_context_composition(
        &self,
        project_id: Option<String>,
        target_role: String,
        harness: Option<String>,
    ) -> Result<ContextCompositionReportDto, String> {
        let conn = self.active_connection()?;
        transport::inspect_context_composition(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            project_id,
            target_role,
            harness,
        )
        .await
        .map_err(|e| e.to_string())
    }

    pub async fn list_system_prompts(&self) -> Result<SystemPromptCatalogDto, String> {
        let conn = self.active_connection()?;
        transport::list_system_prompts(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
        )
        .await
        .map_err(|e| e.to_string())
    }

    pub async fn inspect_workspace_file_diff(
        &self,
        project_id: String,
        path: String,
    ) -> Result<PeerFsDiffResponse, String> {
        let conn = self.active_connection()?;
        transport::inspect_file_diff(
            &self.http,
            &conn.base_url,
            conn.bearer_token.as_deref(),
            project_id,
            path,
        )
        .await
        .map_err(|e| e.to_string())
    }

    async fn hydrate_active(
        &self,
        app: &AppHandle,
        conn: &ConnectionProfile,
    ) -> Result<(), TransportError> {
        let tok = conn.bearer_token.as_deref();
        let health = transport::fetch_health(&self.http, &conn.base_url).await?;
        let cluster = transport::fetch_cluster(&self.http, &conn.base_url, tok).await?;

        let active_dest = self.store.lock().unwrap().active_destination.clone();
        let (chats, projects, pending, handoffs, profiles, quotas, resources, goals_ov, exec_inbox) =
            tokio::join!(
                transport::fetch_chats(&self.http, &conn.base_url, tok, 60),
                transport::fetch_projects(&self.http, &conn.base_url, tok),
                transport::fetch_pending_replies(&self.http, &conn.base_url, tok),
                transport::fetch_browser_handoffs(&self.http, &conn.base_url, tok),
                transport::fetch_profiles(&self.http, &conn.base_url, tok),
                transport::fetch_quotas(&self.http, &conn.base_url, tok, false),
                transport::fetch_resources(&self.http, &conn.base_url, tok),
                transport::fetch_goals_overview(&self.http, &conn.base_url, tok, 7),
                transport::fetch_execution_inbox(&self.http, &conn.base_url, tok),
            );

        let resolved_dest = {
            let mut guard = self.store.lock().unwrap();
            guard.set_health_and_cluster(Some(health), Some(cluster));
            if let Ok(c) = chats {
                guard.set_chats(c);
            }
            if let Ok(p) = projects {
                guard.set_projects(p);
            }
            if let Ok(items) = pending {
                guard.set_pending_replies(items);
            }
            if let Ok(sessions) = handoffs {
                guard.set_browser_handoffs(sessions);
            }
            if let Ok(cat) = profiles {
                guard.profile_catalog = Some(cat);
            }
            if let Ok(q) = quotas {
                guard.quotas = Some(q);
            }
            if let Ok(r) = resources {
                guard.resources = Some(r);
            }
            if let Ok(ov) = goals_ov {
                guard.goals_overview = Some(ov);
            }
            if let Ok(inbox) = exec_inbox {
                guard.execution_inbox = Some(inbox);
            }
            if guard.active_destination.is_empty() {
                active_dest
            } else {
                guard.active_destination.clone()
            }
        };

        if let Ok(page) =
            transport::fetch_timeline(&self.http, &conn.base_url, tok, &resolved_dest, None, 60)
                .await
        {
            self.store.lock().unwrap().apply_timeline_page(page);
        }

        // Record successful connection timestamp
        {
            let mut guard = self.store.lock().unwrap();
            if let Some(p) = guard
                .config
                .profiles
                .iter_mut()
                .find(|p| p.id == conn.id)
            {
                p.last_connected_at = Some(Utc::now());
            }
            let _ = save_config(&guard.config);
        }

        self.emit_and_sync_tray(app);
        Ok(())
    }
}

pub fn spawn_daemon_loop(app: AppHandle, engine: Arc<DesktopEngine>) {
    let mut reconnect_rx = engine.reconnect_tx.subscribe();
    tauri::async_runtime::spawn(async move {
        let mut backoff_secs: u64 = 1;
        let mut first_connect_for_profile = true;

        loop {
            let conn = match engine.active_connection() {
                Ok(c) => c,
                Err(err) => {
                    engine
                        .store
                        .lock()
                        .unwrap()
                        .set_phase(ConnectionPhase::Disconnected, Some(err));
                    engine.emit_and_sync_tray(&app);
                    let _ = reconnect_rx.changed().await;
                    first_connect_for_profile = true;
                    continue;
                }
            };

            {
                let mut guard = engine.store.lock().unwrap();
                let phase = if first_connect_for_profile {
                    ConnectionPhase::Connecting
                } else {
                    ConnectionPhase::Reconnecting
                };
                guard.set_phase(phase, None);
            }
            engine.emit_and_sync_tray(&app);

            if let Err(err) = engine.hydrate_active(&app, &conn).await {
                match err {
                    TransportError::Unauthorized(msg) => {
                        warn!("daemon unauthorized ({}): {msg}", conn.base_url);
                        engine
                            .store
                            .lock()
                            .unwrap()
                            .set_phase(ConnectionPhase::AuthFailed, Some(msg));
                        engine.emit_and_sync_tray(&app);
                        // Wait until the user pairs or switches profile
                        let _ = reconnect_rx.changed().await;
                        first_connect_for_profile = true;
                        backoff_secs = 1;
                        continue;
                    }
                    other => {
                        warn!("daemon hydration failed ({}): {other}", conn.base_url);
                        engine
                            .store
                            .lock()
                            .unwrap()
                            .set_phase(ConnectionPhase::Reconnecting, Some(other.to_string()));
                        engine.emit_and_sync_tray(&app);
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                            _ = reconnect_rx.changed() => {
                                first_connect_for_profile = true;
                                backoff_secs = 1;
                                continue;
                            }
                        }
                        backoff_secs = (backoff_secs * 2).min(12);
                        first_connect_for_profile = false;
                        continue;
                    }
                }
            }

            let since = if first_connect_for_profile {
                None
            } else {
                let c = engine.store.lock().unwrap().head_cursor;
                if c.seq > 0 { Some(c) } else { None }
            };

            let ws_res = transport::connect_event_stream(
                &conn.base_url,
                conn.bearer_token.as_deref(),
                since,
                conn.device_label.clone(),
            )
            .await;

            let mut ws = match ws_res {
                Ok(stream) => stream,
                Err(TransportError::Unauthorized(msg)) => {
                    engine
                        .store
                        .lock()
                        .unwrap()
                        .set_phase(ConnectionPhase::AuthFailed, Some(msg));
                    engine.emit_and_sync_tray(&app);
                    let _ = reconnect_rx.changed().await;
                    first_connect_for_profile = true;
                    backoff_secs = 1;
                    continue;
                }
                Err(err) => {
                    warn!("WS connect failed ({}): {err}", conn.base_url);
                    engine
                        .store
                        .lock()
                        .unwrap()
                        .set_phase(ConnectionPhase::Reconnecting, Some(err.to_string()));
                    engine.emit_and_sync_tray(&app);
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                        _ = reconnect_rx.changed() => {
                            first_connect_for_profile = true;
                            backoff_secs = 1;
                            continue;
                        }
                    }
                    backoff_secs = (backoff_secs * 2).min(12);
                    first_connect_for_profile = false;
                    continue;
                }
            };

            info!("connected to anvil-agentd at {}", conn.base_url);
            backoff_secs = 1;
            first_connect_for_profile = false;
            engine
                .store
                .lock()
                .unwrap()
                .set_phase(ConnectionPhase::Connected, None);
            engine.emit_and_sync_tray(&app);

            let mut ping_interval = tokio::time::interval(Duration::from_secs(25));
            ping_interval.tick().await;
            let mut telemetry_interval = tokio::time::interval(Duration::from_secs(30));
            telemetry_interval.tick().await;

            let mut switched_profile = false;

            loop {
                tokio::select! {
                    _ = reconnect_rx.changed() => {
                        switched_profile = true;
                        let _ = ws.close(None).await;
                        break;
                    }
                    _ = ping_interval.tick() => {
                        if ws.send(WsMessage::Ping(Vec::new().into())).await.is_err() {
                            break;
                        }
                    }
                    _ = telemetry_interval.tick() => {
                        let _ = engine.refresh_telemetry(&app, false).await;
                    }
                    incoming = ws.next() => {
                        match incoming {
                            Some(Ok(WsMessage::Text(text))) => {
                                let Ok(frame) = serde_json::from_str::<DaemonWireFrame>(&text) else {
                                    continue;
                                };
                                match frame {
                                    DaemonWireFrame::Event { envelope } => {
                                        let needs_rehydrate = matches!(
                                            envelope.event,
                                            DaemonEvent::RuntimeStateLoaded { .. }
                                                | DaemonEvent::RuntimeReset
                                        );
                                        let affects_inbox = event_affects_inbox(&envelope.event);
                                        let (notifs, prefs, should_emit) = {
                                            let mut guard = engine.store.lock().unwrap();
                                            let notifs = guard.apply_envelope(envelope);
                                            let prefs = guard.config.preferences.notifications.clone();
                                            // Coalesce historical WS replay events into one snapshot on
                                            // ReplayComplete, and skip emitting a wiped empty frame right
                                            // before profile/reset rehydration.
                                            let should_emit =
                                                !needs_rehydrate && guard.replay_complete;
                                            (notifs, prefs, should_emit)
                                        };
                                        if !notifs.is_empty() {
                                            notify::dispatch_notifications(&app, &prefs, &notifs);
                                        }
                                        if should_emit {
                                            engine.emit_and_sync_tray(&app);
                                            if affects_inbox {
                                                engine.schedule_inbox_refresh(app.clone());
                                            }
                                        }
                                        if needs_rehydrate {
                                            // ANV-09: Discard stale WS subscription & rehydrate cleanly for new profile!
                                            switched_profile = true;
                                            let _ = ws.close(None).await;
                                            break;
                                        }
                                    }
                                    DaemonWireFrame::ReplayProgress { .. } => {}
                                    DaemonWireFrame::ReplayComplete {
                                        head_cursor,
                                        complete,
                                        last_replayed_seq,
                                        ..
                                    } => {
                                        // ANV-08: When the initial WS replay buffer was capped or
                                        // trailed behind head_cursor, paginate remaining missed
                                        // events via FetchEventsPage before marking replay done.
                                        let needs_gap_fill = !complete
                                            || (last_replayed_seq > 0
                                                && last_replayed_seq < head_cursor.seq);
                                        if needs_gap_fill {
                                            let mut after = {
                                                let guard = engine.store.lock().unwrap();
                                                last_replayed_seq.max(guard.head_cursor.seq)
                                            };
                                            let mut pages = 0usize;
                                            while pages < 32 {
                                                pages += 1;
                                                let Ok(ClientResponsePayload::Json(v)) =
                                                    transport::call_rpc(
                                                        &engine.http,
                                                        &conn.base_url,
                                                        conn.bearer_token.as_deref(),
                                                        ClientRequest::FetchEventsPage {
                                                            after_seq: after,
                                                            limit: 500,
                                                            topics: anvil_protocol::SubscriptionTopic::tui_default(),
                                                            destination: None,
                                                        },
                                                        None,
                                                    )
                                                    .await
                                                else {
                                                    break;
                                                };
                                                let events: Vec<anvil_protocol::DaemonEventEnvelope> = v
                                                    .get("events")
                                                    .cloned()
                                                    .and_then(|arr| serde_json::from_value(arr).ok())
                                                    .unwrap_or_default();
                                                let has_more = v
                                                    .get("has_more")
                                                    .and_then(|b| b.as_bool())
                                                    .unwrap_or(false);
                                                let next_after = v
                                                    .get("last_seq")
                                                    .and_then(|n| n.as_u64())
                                                    .unwrap_or(after);
                                                {
                                                    let mut guard = engine.store.lock().unwrap();
                                                    for ev in events {
                                                        let _ = guard.apply_envelope(ev);
                                                    }
                                                }
                                                if !has_more || next_after <= after {
                                                    break;
                                                }
                                                after = next_after;
                                            }
                                        }
                                        engine.store.lock().unwrap().mark_replay_complete(head_cursor);
                                        let (fresh_handoffs, fresh_pending, fresh_inbox, fresh_goals) = tokio::join!(
                                            transport::fetch_browser_handoffs(
                                                &engine.http,
                                                &conn.base_url,
                                                conn.bearer_token.as_deref(),
                                            ),
                                            transport::fetch_pending_replies(
                                                &engine.http,
                                                &conn.base_url,
                                                conn.bearer_token.as_deref(),
                                            ),
                                            transport::fetch_execution_inbox(
                                                &engine.http,
                                                &conn.base_url,
                                                conn.bearer_token.as_deref(),
                                            ),
                                            transport::fetch_goals_overview(
                                                &engine.http,
                                                &conn.base_url,
                                                conn.bearer_token.as_deref(),
                                                7,
                                            ),
                                        );
                                        let mut guard = engine.store.lock().unwrap();
                                        if let Ok(sessions) = fresh_handoffs {
                                            guard.set_browser_handoffs(sessions);
                                        }
                                        if let Ok(items) = fresh_pending {
                                            guard.set_pending_replies(items);
                                        }
                                        if let Ok(inbox) = fresh_inbox {
                                            guard.execution_inbox = Some(inbox);
                                        }
                                        if let Ok(ov) = fresh_goals {
                                            guard.goals_overview = Some(ov);
                                        }
                                        drop(guard);
                                        engine.emit_and_sync_tray(&app);
                                    }
                                    DaemonWireFrame::Pong { .. } | DaemonWireFrame::HelloAck { .. } => {}
                                    DaemonWireFrame::Response { .. } => {}
                                }
                            }
                            Some(Ok(WsMessage::Ping(payload))) => {
                                let _ = ws.send(WsMessage::Pong(payload)).await;
                            }
                            Some(Ok(WsMessage::Pong(_))) => {}
                            Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => {
                                break;
                            }
                            _ => {}
                        }
                    }
                }
            }

            if switched_profile {
                first_connect_for_profile = true;
                backoff_secs = 1;
                continue;
            }

            engine.store.lock().unwrap().set_phase(
                ConnectionPhase::Reconnecting,
                Some("Connection interrupted — reconnecting…".to_string()),
            );
            engine.emit_and_sync_tray(&app);
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                _ = reconnect_rx.changed() => {
                    first_connect_for_profile = true;
                    backoff_secs = 1;
                    continue;
                }
            }
            backoff_secs = (backoff_secs * 2).min(12);
        }
    });
}

fn event_affects_inbox(ev: &DaemonEvent) -> bool {
    matches!(
        ev,
        DaemonEvent::OutboundDelivered {
            requires_reply: true,
            ..
        } | DaemonEvent::PendingReplyResolved { .. }
            | DaemonEvent::QuestionPromptUpdated { .. }
            | DaemonEvent::BrowserHandoffUpdated { .. }
            | DaemonEvent::WorkspaceSyncConflictDetected { .. }
            | DaemonEvent::WorkspaceSyncConflictResolved { .. }
            | DaemonEvent::GoalDispatchUpdated { .. }
            | DaemonEvent::WorkItemChanged { .. }
            | DaemonEvent::WorkReviewChanged { .. }
            | DaemonEvent::LeaseChanged { .. }
            | DaemonEvent::BuilderThreadChanged { .. }
            | DaemonEvent::MessageProcessingFailed { .. }
            | DaemonEvent::MessageProcessingRetrying { .. }
            | DaemonEvent::InboxEntryDismissed { .. }
            | DaemonEvent::InboxCurationUpdated { .. }
            | DaemonEvent::InboxStewardConfigUpdated { .. }
            | DaemonEvent::LeadershipChanged { .. }
            | DaemonEvent::PeerStatusChanged { .. }
            | DaemonEvent::WorkspaceHostStatusChanged { .. }
            | DaemonEvent::ProjectUpserted { .. }
    )
}

fn is_unknown_handoff_error(err: &str) -> bool {
    err.to_ascii_lowercase()
        .contains("unknown browser handoff session")
}
