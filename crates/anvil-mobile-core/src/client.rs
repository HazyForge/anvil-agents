//! UniFFI-exported `AnvilMobileClient` controller owning the Tokio runtime,
//! self-healing WebSocket reconnect loop, optimistic send queue, and state emission.

use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use anvil_protocol::{
    ClientRequest, ClientResponsePayload, ClientSurface, DaemonWireFrame, QuestionAnswerDto,
};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use crate::state::MobileChatStore;
use crate::transport::{
    build_http_client, connect_ws_chat_stream, fetch_cluster, fetch_health, fetch_pending,
    fetch_timeline, normalize_base_url, pair_with_code_http, rpc_call,
};
use crate::types::{
    MobileChatObserver, MobileChatSnapshot, MobileClientError, MobileConnectionPhase,
    MobileCredentials, MobileQuestionAnswer,
};

struct ActiveSession {
    base_url: String,
    bearer_token: String,
    shutdown_tx: watch::Sender<bool>,
    worker: JoinHandle<()>,
}

/// Canonical Rust controller for iOS/Android mobile chat clients.
///
/// SwiftUI / Jetpack Compose shells hold one `Arc<AnvilMobileClient>`, register a
/// [`MobileChatObserver`], and render immutable [`MobileChatSnapshot`]s — keeping 100% of
/// networking, auth, reconnection, cursor catch-up, and optimistic send logic inside Rust.
#[derive(uniffi::Object)]
pub struct AnvilMobileClient {
    rt: tokio::runtime::Runtime,
    http: reqwest::Client,
    store: Arc<Mutex<MobileChatStore>>,
    observer: Arc<RwLock<Option<Arc<dyn MobileChatObserver>>>>,
    session: Arc<Mutex<Option<ActiveSession>>>,
}

#[uniffi::export]
impl AnvilMobileClient {
    /// Create a new mobile client bound to a chat destination (defaults to `"local_chat"`).
    #[uniffi::constructor]
    pub fn new(destination: Option<String>) -> Arc<Self> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("anvil-mobile-core")
            .build()
            .expect("failed creating tokio runtime for anvil-mobile-core");

        Arc::new(Self {
            rt,
            http: build_http_client(),
            store: Arc::new(Mutex::new(MobileChatStore::new(destination))),
            observer: Arc::new(RwLock::new(None)),
            session: Arc::new(Mutex::new(None)),
        })
    }

    /// Attach a visual-shell observer and immediately push the current state snapshot.
    pub fn set_observer(&self, observer: Box<dyn MobileChatObserver>) {
        let arc_obs: Arc<dyn MobileChatObserver> = Arc::from(observer);
        if let Ok(mut slot) = self.observer.write() {
            *slot = Some(Arc::clone(&arc_obs));
        }
        let snap = self.current_snapshot();
        arc_obs.on_state_changed(snap);
    }

    /// Detach the current observer (e.g. during teardown).
    pub fn clear_observer(&self) {
        if let Ok(mut slot) = self.observer.write() {
            *slot = None;
        }
    }

    /// Read the latest immutable UI snapshot synchronously.
    pub fn current_snapshot(&self) -> MobileChatSnapshot {
        self.store
            .lock()
            .expect("mobile chat store mutex poisoned")
            .snapshot()
    }

    /// Exchange a one-time pairing code (`anvil-agentd pair`) for a persistent bearer token.
    ///
    /// Runs on Rust's owned Tokio runtime; call from a background task / `Task.detached` in Swift.
    pub fn pair_with_code(
        &self,
        base_url: String,
        code: String,
        device_label: String,
    ) -> Result<MobileCredentials, MobileClientError> {
        let http = self.http.clone();
        self.rt
            .block_on(async move { pair_with_code_http(&http, &base_url, &code, &device_label).await })
    }

    /// Connect to a target daemon (Leader OR Follower — e.g. Arch Linux follower with WSL leader)
    /// and maintain a self-healing chat-only WebSocket stream with gapless cursor catch-up.
    pub fn connect(
        &self,
        base_url: String,
        bearer_token: String,
        device_label: Option<String>,
    ) -> Result<(), MobileClientError> {
        let normalized_url = normalize_base_url(&base_url)?;
        self.stop_active_session();

        {
            let mut st = self.store.lock().expect("mobile store lock");
            st.reset_for_connection(normalized_url.clone(), device_label.clone());
        }
        self.emit_snapshot();

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let http = self.http.clone();
        let store = Arc::clone(&self.store);
        let observer = Arc::clone(&self.observer);
        let url_clone = normalized_url.clone();
        let tok_clone = bearer_token.clone();
        let label_clone = device_label.clone();

        let worker = self.rt.spawn(async move {
            run_connection_loop(
                http,
                store,
                observer,
                url_clone,
                tok_clone,
                label_clone,
                shutdown_rx,
            )
            .await;
        });

        let mut sess = self.session.lock().expect("session lock");
        *sess = Some(ActiveSession {
            base_url: normalized_url,
            bearer_token,
            shutdown_tx,
            worker,
        });
        Ok(())
    }

    /// Disconnect from the daemon and stop background reconnection.
    pub fn disconnect(&self) {
        self.stop_active_session();
        {
            let mut st = self.store.lock().expect("mobile store lock");
            st.set_phase(MobileConnectionPhase::Disconnected, None);
        }
        self.emit_snapshot();
    }

    /// Disconnect and wipe in-memory timeline/session state (used when unpairing a device).
    pub fn clear_and_disconnect(&self) {
        self.stop_active_session();
        {
            let mut st = self.store.lock().expect("mobile store lock");
            st.clear_session_data();
            st.server_url.clear();
            st.device_label = None;
            st.set_phase(MobileConnectionPhase::Disconnected, None);
        }
        self.emit_snapshot();
    }

    /// Select which connected cluster host (`archlinux`, `ubuntu-wsl`, or `None` for auto)
    /// new messages should target for workspace creation and builds.
    pub fn set_target_worker(&self, worker_label: Option<String>) {
        {
            let mut st = self.store.lock().expect("mobile store lock");
            st.set_selected_worker(worker_label);
        }
        self.emit_snapshot();
    }

    /// Optimistically append a user chat message and deliver it with a stable `idempotency_key`.
    /// Works identically whether targeting a Follower (Arch Linux) or Leader (WSL).
    pub fn send_message(&self, content: String) {
        let trimmed = content.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        let Some((base_url, token, destination)) = self.active_target() else {
            return;
        };

        let (local_id, idem, target_worker) = {
            let mut st = self.store.lock().expect("mobile store lock");
            let tw = st.selected_worker.clone();
            let (lid, id) = st.begin_optimistic_send(trimmed.clone());
            (lid, id, tw)
        };
        self.emit_snapshot();

        self.spawn_send_task(
            base_url,
            token,
            destination,
            local_id,
            idem,
            trimmed,
            target_worker,
        );
    }

    /// Persist the unsent draft text under the currently active profile (isolated across profile switches).
    pub fn set_draft(&self, text: String) {
        {
            let mut st = self.store.lock().expect("mobile store lock");
            st.set_draft(text);
        }
        self.emit_snapshot();
    }

    /// Retry a previously failed optimistic send OR a post-ingest message whose LLM processing failed
    /// (without duplicating the message in daemon history).
    pub fn retry_failed_message(&self, local_id: String) {
        let Some((base_url, token, destination)) = self.active_target() else {
            return;
        };
        let is_post_ingest = {
            let st = self.store.lock().expect("mobile store lock");
            st.is_post_ingest_processing_failure(&local_id)
        };
        if is_post_ingest {
            {
                let mut st = self.store.lock().expect("mobile store lock");
                st.mark_processing_retrying(&local_id);
            }
            self.emit_snapshot();
            let http = self.http.clone();
            let store = Arc::clone(&self.store);
            let observer = Arc::clone(&self.observer);
            self.rt.spawn(async move {
                let res = rpc_call(
                    &http,
                    &base_url,
                    &token,
                    ClientRequest::RetryMessageProcessing {
                        message_id: local_id.clone(),
                        destination: Some(destination),
                    },
                    None,
                )
                .await;
                if let Err(err) = res {
                    let snap = {
                        let mut st = store.lock().expect("mobile store lock");
                        st.activity = crate::types::MobileChatActivity::Idle;
                        st.last_error = Some(err.to_string());
                        st.snapshot()
                    };
                    notify_observer(&observer, snap);
                } else if let Ok(DaemonWireFrame::Response {
                    ok: false,
                    error: Some(err),
                    ..
                }) = res
                {
                    let snap = {
                        let mut st = store.lock().expect("mobile store lock");
                        st.activity = crate::types::MobileChatActivity::Idle;
                        st.last_error = Some(err.message);
                        st.snapshot()
                    };
                    notify_observer(&observer, snap);
                }
            });
            return;
        }
        let (prepared, target_worker) = {
            let mut st = self.store.lock().expect("mobile store lock");
            (st.prepare_retry(&local_id), st.selected_worker.clone())
        };
        let Some((lid, idem, content)) = prepared else {
            return;
        };
        self.emit_snapshot();
        self.spawn_send_task(
            base_url,
            token,
            destination,
            lid,
            idem,
            content,
            target_worker,
        );
    }

    /// Reply to a pending question/blocker choice and mark that pending item resolved.
    pub fn reply_to_pending(&self, pending_message_id: String, reply_text: String) {
        let trimmed = reply_text.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        let Some((base_url, token, destination)) = self.active_target() else {
            return;
        };

        let (local_id, idem, target_worker) = {
            let mut st = self.store.lock().expect("mobile store lock");
            st.resolve_pending_local(&pending_message_id);
            let tw = st.selected_worker.clone();
            let (lid, id) = st.begin_optimistic_send(trimmed.clone());
            (lid, id, tw)
        };
        self.emit_snapshot();

        self.spawn_send_task(
            base_url.clone(),
            token.clone(),
            destination,
            local_id,
            idem,
            trimmed,
            target_worker,
        );

        let http = self.http.clone();
        self.rt.spawn(async move {
            let _ = rpc_call(
                &http,
                &base_url,
                &token,
                ClientRequest::ResolvePendingReply {
                    message_id: pending_message_id,
                },
                None,
            )
            .await;
        });
    }

    /// Submit structured answers for an interactive question prompt (Anvil-native or builder-proxied).
    pub fn answer_question(&self, prompt_id: String, answers: Vec<MobileQuestionAnswer>) {
        let Some((base_url, token, destination)) = self.active_target() else {
            return;
        };
        let dto_answers: Vec<QuestionAnswerDto> = answers
            .into_iter()
            .map(|a| QuestionAnswerDto {
                question_id: a.question_id,
                selected: a.selected,
                other_text: a.other_text,
            })
            .collect();
        let http = self.http.clone();
        let store = Arc::clone(&self.store);
        let observer = Arc::clone(&self.observer);
        self.rt.spawn(async move {
            match rpc_call(
                &http,
                &base_url,
                &token,
                ClientRequest::AnswerQuestion {
                    prompt_id,
                    answers: dto_answers,
                    destination: Some(destination.clone()),
                },
                None,
            )
            .await
            {
                Ok(DaemonWireFrame::Response {
                    ok: true,
                    payload: Some(ClientResponsePayload::QuestionPrompt(prompt)),
                    ..
                }) => {
                    let snap = {
                        let mut st = store.lock().expect("mobile store lock");
                        let dest = prompt.destination.as_deref().unwrap_or(&destination);
                        st.apply_question_prompt_update(dest, &prompt);
                        st.snapshot()
                    };
                    notify_observer(&observer, snap);
                }
                Ok(DaemonWireFrame::Response { error, .. }) => {
                    let msg = error
                        .map(|e| e.message)
                        .unwrap_or_else(|| "failed to submit question answer".to_string());
                    let snap = {
                        let mut st = store.lock().expect("mobile store lock");
                        st.last_error = Some(msg);
                        st.snapshot()
                    };
                    notify_observer(&observer, snap);
                }
                Err(err) => {
                    let snap = {
                        let mut st = store.lock().expect("mobile store lock");
                        st.last_error = Some(err.to_string());
                        st.snapshot()
                    };
                    notify_observer(&observer, snap);
                }
                _ => {}
            }
        });
    }

    /// Dismiss / cancel an interactive question prompt without answering.
    pub fn dismiss_question(&self, prompt_id: String, reason: Option<String>) {
        let Some((base_url, token, destination)) = self.active_target() else {
            return;
        };
        let http = self.http.clone();
        let store = Arc::clone(&self.store);
        let observer = Arc::clone(&self.observer);
        self.rt.spawn(async move {
            match rpc_call(
                &http,
                &base_url,
                &token,
                ClientRequest::DismissQuestion { prompt_id, reason },
                None,
            )
            .await
            {
                Ok(DaemonWireFrame::Response {
                    ok: true,
                    payload: Some(ClientResponsePayload::QuestionPrompt(prompt)),
                    ..
                }) => {
                    let snap = {
                        let mut st = store.lock().expect("mobile store lock");
                        let dest = prompt.destination.as_deref().unwrap_or(&destination);
                        st.apply_question_prompt_update(dest, &prompt);
                        st.snapshot()
                    };
                    notify_observer(&observer, snap);
                }
                Err(err) => {
                    let snap = {
                        let mut st = store.lock().expect("mobile store lock");
                        st.last_error = Some(err.to_string());
                        st.snapshot()
                    };
                    notify_observer(&observer, snap);
                }
                _ => {}
            }
        });
    }

    /// Ask the omniscient read-only `aside_advisor` a question right inside mobile chat (blocking
    /// on the Rust runtime thread so SwiftUI can `await` it cleanly off the MainActor).
    pub fn send_chat_aside(
        &self,
        thread_id: Option<String>,
        anchor: Option<crate::types::MobileChatAsideAnchor>,
        message: String,
    ) -> Result<crate::types::MobileChatAsideThread, MobileClientError> {
        let Some((base_url, token, destination)) = self.active_target() else {
            return Err(MobileClientError::Network {
                message: "not connected to a daemon".into(),
            });
        };
        let proto_anchor = anchor.map(|a| anvil_protocol::ChatAsideAnchorDto {
            kind: a.kind,
            message_id: a.message_id,
            prompt_id: a.prompt_id,
            entry_id: a.entry_id,
            project_id: a.project_id,
            title: a.title,
            excerpt: a.excerpt,
        });
        let http = self.http.clone();
        self.rt.block_on(async move {
            match rpc_call(
                &http,
                &base_url,
                &token,
                ClientRequest::SendChatAside {
                    destination: Some(destination),
                    thread_id,
                    anchor: proto_anchor,
                    message,
                },
                None,
            )
            .await
            {
                Ok(DaemonWireFrame::Response {
                    ok: true,
                    payload: Some(ClientResponsePayload::Json(val)),
                    ..
                }) => {
                    let thread_val = val.get("thread").cloned().unwrap_or(val);
                    let dto: anvil_protocol::ChatAsideThreadDto =
                        serde_json::from_value(thread_val).map_err(|e| {
                            MobileClientError::Protocol {
                                message: format!("decode chat aside thread: {e}"),
                            }
                        })?;
                    Ok(map_aside_thread_to_mobile(dto))
                }
                Ok(DaemonWireFrame::Response { error, .. }) => Err(MobileClientError::Protocol {
                    message: error
                        .map(|e| e.message)
                        .unwrap_or_else(|| "aside advisor call failed".into()),
                }),
                Ok(_) => Err(MobileClientError::Protocol {
                    message: "unexpected send_chat_aside response".into(),
                }),
                Err(err) => Err(err),
            }
        })
    }

    /// List persisted in-chat Aside threads for the currently active mobile chat destination.
    pub fn list_chat_asides(
        &self,
        limit: u32,
    ) -> Result<Vec<crate::types::MobileChatAsideThread>, MobileClientError> {
        let Some((base_url, token, destination)) = self.active_target() else {
            return Ok(Vec::new());
        };
        let http = self.http.clone();
        self.rt.block_on(async move {
            match rpc_call(
                &http,
                &base_url,
                &token,
                ClientRequest::ListChatAsides {
                    destination: Some(destination),
                    limit: limit.clamp(1, 60) as usize,
                },
                None,
            )
            .await
            {
                Ok(DaemonWireFrame::Response {
                    ok: true,
                    payload: Some(ClientResponsePayload::Json(val)),
                    ..
                }) => {
                    let arr = val.get("threads").cloned().unwrap_or(val);
                    let dtos: Vec<anvil_protocol::ChatAsideThreadDto> =
                        serde_json::from_value(arr).map_err(|e| MobileClientError::Protocol {
                            message: format!("decode chat aside threads: {e}"),
                        })?;
                    Ok(dtos.into_iter().map(map_aside_thread_to_mobile).collect())
                }
                Ok(DaemonWireFrame::Response { error, .. }) => Err(MobileClientError::Protocol {
                    message: error
                        .map(|e| e.message)
                        .unwrap_or_else(|| "list_chat_asides failed".into()),
                }),
                Ok(_) => Err(MobileClientError::Protocol {
                    message: "unexpected list_chat_asides response".into(),
                }),
                Err(err) => Err(err),
            }
        })
    }

    /// Delete one persisted in-chat Aside thread.
    pub fn clear_chat_aside(&self, thread_id: String) -> Result<bool, MobileClientError> {
        let Some((base_url, token, _)) = self.active_target() else {
            return Ok(false);
        };
        let http = self.http.clone();
        self.rt.block_on(async move {
            match rpc_call(
                &http,
                &base_url,
                &token,
                ClientRequest::ClearChatAside { thread_id },
                None,
            )
            .await
            {
                Ok(DaemonWireFrame::Response {
                    ok: true,
                    payload: Some(ClientResponsePayload::Json(val)),
                    ..
                }) => Ok(val
                    .get("removed")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)),
                Ok(DaemonWireFrame::Response { error, .. }) => Err(MobileClientError::Protocol {
                    message: error
                        .map(|e| e.message)
                        .unwrap_or_else(|| "clear_chat_aside failed".into()),
                }),
                Ok(_) => Err(MobileClientError::Protocol {
                    message: "unexpected clear_chat_aside response".into(),
                }),
                Err(err) => Err(err),
            }
        })
    }

    /// Paginate older durable chat history strictly before the oldest loaded `seq`.
    pub fn load_older_messages(&self) {
        let Some((base_url, token, destination)) = self.active_target() else {
            return;
        };
        let before_seq = {
            let mut st = self.store.lock().expect("mobile store lock");
            if st.is_loading_history || !st.has_more_history {
                return;
            }
            let Some(oldest) = st.oldest_seq else {
                return;
            };
            st.is_loading_history = true;
            oldest
        };
        self.emit_snapshot();

        let http = self.http.clone();
        let store = Arc::clone(&self.store);
        let observer = Arc::clone(&self.observer);
        self.rt.spawn(async move {
            match fetch_timeline(&http, &base_url, &token, &destination, Some(before_seq), 50).await {
                Ok(page) => {
                    let snap = {
                        let mut st = store.lock().expect("mobile store lock");
                        st.apply_timeline_page(page, true);
                        st.snapshot()
                    };
                    notify_observer(&observer, snap);
                }
                Err(err) => {
                    let snap = {
                        let mut st = store.lock().expect("mobile store lock");
                        st.is_loading_history = false;
                        st.last_error = Some(err.to_string());
                        st.snapshot()
                    };
                    notify_observer(&observer, snap);
                }
            }
        });
    }

    /// Refresh health, cluster topology (leader/follower state), and unresolved pending replies.
    pub fn refresh_status(&self) {
        let Some((base_url, token, destination)) = self.active_target() else {
            return;
        };
        let http = self.http.clone();
        let store = Arc::clone(&self.store);
        let observer = Arc::clone(&self.observer);
        self.rt.spawn(async move {
            let health = fetch_health(&http, &base_url).await.ok();
            let cluster = fetch_cluster(&http, &base_url, &token).await.ok();
            let pending = fetch_pending(&http, &base_url, &token, &destination)
                .await
                .ok();
            let snap = {
                let mut st = store.lock().expect("mobile store lock");
                st.set_health_and_cluster(health, cluster);
                if let Some(items) = pending {
                    st.set_pending_replies(items);
                }
                st.snapshot()
            };
            notify_observer(&observer, snap);
        });
    }
}

impl AnvilMobileClient {
    fn stop_active_session(&self) {
        let prev = self.session.lock().expect("session lock").take();
        if let Some(sess) = prev {
            let _ = sess.shutdown_tx.send(true);
            sess.worker.abort();
        }
    }

    fn active_target(&self) -> Option<(String, String, String)> {
        let sess = self.session.lock().expect("session lock");
        let active = sess.as_ref()?;
        let destination = self
            .store
            .lock()
            .expect("mobile store lock")
            .destination
            .clone();
        Some((
            active.base_url.clone(),
            active.bearer_token.clone(),
            destination,
        ))
    }

    fn emit_snapshot(&self) {
        let snap = self.current_snapshot();
        notify_observer(&self.observer, snap);
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_send_task(
        &self,
        base_url: String,
        token: String,
        destination: String,
        local_id: String,
        idem: String,
        content: String,
        target_worker: Option<String>,
    ) {
        let http = self.http.clone();
        let store = Arc::clone(&self.store);
        let observer = Arc::clone(&self.observer);
        self.rt.spawn(async move {
            let result = rpc_call(
                &http,
                &base_url,
                &token,
                ClientRequest::SendMessage {
                    content,
                    sender: None,
                    destination: Some(destination),
                    source_surface: Some(ClientSurface::Mobile),
                    target_worker,
                    reply_context: None,
                },
                Some(idem.clone()),
            )
            .await;

            let snap = {
                let mut st = store.lock().expect("mobile store lock");
                match result {
                    Ok(DaemonWireFrame::Response {
                        ok: true,
                        payload:
                            Some(ClientResponsePayload::MessageAccepted {
                                message_id,
                                cursor,
                                ..
                            }),
                        ..
                    }) => {
                        st.mark_send_accepted(&local_id, &idem, message_id, cursor);
                    }
                    Ok(DaemonWireFrame::Response {
                        ok: false,
                        error: Some(err),
                        ..
                    }) => {
                        st.mark_send_failed(&local_id, err.message);
                    }
                    Ok(other) => {
                        st.mark_send_failed(&local_id, format!("unexpected reply: {other:?}"));
                    }
                    Err(MobileClientError::Unauthorized { message }) => {
                        st.mark_send_failed(&local_id, message.clone());
                        st.set_phase(MobileConnectionPhase::AuthFailed, Some(message));
                    }
                    Err(err) => {
                        st.mark_send_failed(&local_id, err.to_string());
                    }
                }
                st.snapshot()
            };
            notify_observer(&observer, snap);
        });
    }
}

impl Drop for AnvilMobileClient {
    fn drop(&mut self) {
        self.stop_active_session();
    }
}

fn notify_observer(
    observer: &Arc<RwLock<Option<Arc<dyn MobileChatObserver>>>>,
    snapshot: MobileChatSnapshot,
) {
    let target = observer.read().ok().and_then(|slot| slot.clone());
    if let Some(obs) = target {
        obs.on_state_changed(snapshot);
    }
}

async fn run_connection_loop(
    http: reqwest::Client,
    store: Arc<Mutex<MobileChatStore>>,
    observer: Arc<RwLock<Option<Arc<dyn MobileChatObserver>>>>,
    base_url: String,
    token: String,
    device_label: Option<String>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut backoff_ms: u64 = 1000;

    loop {
        if *shutdown_rx.borrow() {
            break;
        }

        let destination = store.lock().expect("mobile store lock").destination.clone();

        // 1. Hydrate health, cluster status, recent timeline, and pending replies.
        let health = fetch_health(&http, &base_url).await;
        let cluster = fetch_cluster(&http, &base_url, &token).await;
        if let Err(MobileClientError::Unauthorized { message }) = &cluster {
            let snap = {
                let mut st = store.lock().expect("mobile store lock");
                st.set_phase(MobileConnectionPhase::AuthFailed, Some(message.clone()));
                st.snapshot()
            };
            notify_observer(&observer, snap);
            break;
        }

        let timeline = fetch_timeline(&http, &base_url, &token, &destination, None, 50).await;
        if let Err(MobileClientError::Unauthorized { message }) = &timeline {
            let snap = {
                let mut st = store.lock().expect("mobile store lock");
                st.set_phase(MobileConnectionPhase::AuthFailed, Some(message.clone()));
                st.snapshot()
            };
            notify_observer(&observer, snap);
            break;
        }

        let pending = fetch_pending(&http, &base_url, &token, &destination).await;

        let since_cursor = {
            let mut st = store.lock().expect("mobile store lock");
            st.set_health_and_cluster(health.ok(), cluster.ok());
            if let Ok(page) = timeline {
                st.apply_timeline_page(page, false);
            }
            if let Ok(items) = pending {
                st.set_pending_replies(items);
            }
            st.head_cursor
        };
        notify_observer(&observer, store.lock().expect("mobile store lock").snapshot());

        // 2. Open topic-filtered Chat WebSocket from our exact `(term, seq)` cursor.
        match connect_ws_chat_stream(
            &base_url,
            &token,
            device_label.as_deref(),
            &destination,
            since_cursor,
        )
        .await
        {
            Ok(mut ws) => {
                backoff_ms = 1000;
                {
                    let mut st = store.lock().expect("mobile store lock");
                    st.set_phase(MobileConnectionPhase::Connected, None);
                }
                notify_observer(&observer, store.lock().expect("mobile store lock").snapshot());

                let mut ping_interval = tokio::time::interval(Duration::from_secs(20));
                ping_interval.tick().await;

                let mut immediate_rehydrate = false;
                loop {
                    tokio::select! {
                        _ = shutdown_rx.changed() => {
                            let _ = ws.close(None).await;
                            return;
                        }
                        _ = ping_interval.tick() => {
                            if ws.send(WsMessage::Ping(Vec::new().into())).await.is_err() {
                                break;
                            }
                        }
                        incoming = ws.next() => {
                            match incoming {
                                Some(Ok(WsMessage::Text(raw))) => {
                                    if let Ok(frame) = serde_json::from_str::<DaemonWireFrame>(&raw) {
                                        let mut changed = false;
                                        let mut needs_rehydrate = false;
                                        let mut gap_after_seq: Option<u64> = None;
                                        match frame {
                                            DaemonWireFrame::Event { envelope } => {
                                                let is_state_swap = matches!(
                                                    envelope.event,
                                                    anvil_protocol::DaemonEvent::RuntimeStateLoaded { .. }
                                                        | anvil_protocol::DaemonEvent::RuntimeReset
                                                );
                                                let mut st = store.lock().expect("mobile store lock");
                                                changed = st.apply_event(&envelope);
                                                if is_state_swap {
                                                    needs_rehydrate = true;
                                                }
                                            }
                                            DaemonWireFrame::ReplayProgress {
                                                replayed_count,
                                                total_to_replay,
                                                last_replayed_seq,
                                                ..
                                            } => {
                                                let mut st = store.lock().expect("mobile store lock");
                                                st.apply_replay_progress(
                                                    replayed_count,
                                                    total_to_replay,
                                                    last_replayed_seq,
                                                );
                                                changed = true;
                                            }
                                            DaemonWireFrame::ReplayComplete {
                                                head_cursor,
                                                last_replayed_seq,
                                                complete,
                                                ..
                                            } => {
                                                let mut st = store.lock().expect("mobile store lock");
                                                changed = st.apply_replay_complete(
                                                    head_cursor,
                                                    last_replayed_seq,
                                                    complete,
                                                );
                                                if !complete
                                                    || (last_replayed_seq > 0
                                                        && last_replayed_seq < head_cursor.seq)
                                                {
                                                    gap_after_seq = Some(
                                                        last_replayed_seq.max(st.head_cursor.seq),
                                                    );
                                                }
                                            }
                                            _ => {}
                                        }
                                        if changed {
                                            let snap = store.lock().expect("mobile store lock").snapshot();
                                            notify_observer(&observer, snap);
                                        }
                                        if let Some(mut after) = gap_after_seq {
                                            // ANV-08: Paginate any remaining missed events via FetchEventsPage.
                                            loop {
                                                let Ok(DaemonWireFrame::Response {
                                                    ok: true,
                                                    payload: Some(ClientResponsePayload::Json(v)),
                                                    ..
                                                }) = rpc_call(
                                                    &http,
                                                    &base_url,
                                                    &token,
                                                    ClientRequest::FetchEventsPage {
                                                        after_seq: after,
                                                        limit: 500,
                                                        topics: vec![
                                                            anvil_protocol::SubscriptionTopic::Chat,
                                                            anvil_protocol::SubscriptionTopic::Cluster,
                                                        ],
                                                        destination: Some(destination.clone()),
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
                                                let mut any = false;
                                                {
                                                    let mut st = store.lock().expect("mobile store lock");
                                                    for ev in &events {
                                                        if st.apply_event(ev) {
                                                            any = true;
                                                        }
                                                    }
                                                }
                                                if any {
                                                    let snap = store.lock().expect("mobile store lock").snapshot();
                                                    notify_observer(&observer, snap);
                                                }
                                                if !has_more || next_after <= after {
                                                    break;
                                                }
                                                after = next_after;
                                            }
                                        }
                                        if needs_rehydrate {
                                            // ANV-09: Discard stale subscription & rehydrate immediately for the new profile.
                                            immediate_rehydrate = true;
                                            let _ = ws.close(None).await;
                                            break;
                                        }
                                    }
                                }
                                Some(Ok(WsMessage::Ping(payload))) => {
                                    if ws.send(WsMessage::Pong(payload)).await.is_err() {
                                        break;
                                    }
                                }
                                Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => {
                                    break;
                                }
                                _ => {}
                            }
                        }
                    }
                }
                if immediate_rehydrate {
                    continue;
                }
            }
            Err(MobileClientError::Unauthorized { message }) => {
                let snap = {
                    let mut st = store.lock().expect("mobile store lock");
                    st.set_phase(MobileConnectionPhase::AuthFailed, Some(message));
                    st.snapshot()
                };
                notify_observer(&observer, snap);
                break;
            }
            Err(err) => {
                let snap = {
                    let mut st = store.lock().expect("mobile store lock");
                    st.set_phase(MobileConnectionPhase::Reconnecting, Some(err.to_string()));
                    st.snapshot()
                };
                notify_observer(&observer, snap);
            }
        }

        if *shutdown_rx.borrow() {
            break;
        }

        {
            let mut st = store.lock().expect("mobile store lock");
            if !matches!(
                st.connection_phase,
                MobileConnectionPhase::Reconnecting | MobileConnectionPhase::AuthFailed
            ) {
                st.set_phase(MobileConnectionPhase::Reconnecting, None);
            }
        }
        notify_observer(&observer, store.lock().expect("mobile store lock").snapshot());

        tokio::select! {
            _ = shutdown_rx.changed() => break,
            _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {}
        }
        backoff_ms = ((backoff_ms as f64) * 1.7).min(15_000.0) as u64;
    }
}

fn map_aside_thread_to_mobile(
    dto: anvil_protocol::ChatAsideThreadDto,
) -> crate::types::MobileChatAsideThread {
    crate::types::MobileChatAsideThread {
        thread_id: dto.thread_id,
        destination: dto.destination,
        anchor: crate::types::MobileChatAsideAnchor {
            kind: dto.anchor.kind,
            message_id: dto.anchor.message_id,
            prompt_id: dto.anchor.prompt_id,
            entry_id: dto.anchor.entry_id,
            project_id: dto.anchor.project_id,
            title: dto.anchor.title,
            excerpt: dto.anchor.excerpt,
        },
        turns: dto
            .turns
            .into_iter()
            .map(|t| crate::types::MobileChatAsideTurn {
                turn_id: t.turn_id,
                role: t.role,
                content: t.content,
                inspected_sources: t.inspected_sources,
                model: t.model,
                duration_ms: t.duration_ms,
                created_at_ms: t.created_at.timestamp_millis(),
            })
            .collect(),
        created_at_ms: dto.created_at.timestamp_millis(),
        updated_at_ms: dto.updated_at.timestamp_millis(),
    }
}
