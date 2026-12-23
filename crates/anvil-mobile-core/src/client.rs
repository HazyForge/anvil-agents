//! UniFFI-exported `AnvilMobileClient` controller owning the Tokio runtime,
//! self-healing WebSocket reconnect loop, optimistic send queue, and state emission.

use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use anvil_protocol::{
    ApnsEnvironment, ClientRequest, ClientResponsePayload, ClientSurface, DaemonWireFrame,
    InterAgentMessageDto, InterAgentRouteRequestDto, InterventionActionDto,
    ProductSpecChangeResolutionAction, PushPlatform, QuestionAnswerDto, QuestionPromptDto,
    ReconciliationStrategy, ResolveProductSpecChangeRequestDto, WorkspaceSyncResolution,
};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use crate::guidelines::{
    MobileAvailableSkill, MobileComposedContextsPreview, MobileContextCompositionReport,
    MobileContextsCatalog, MobileRuntimePolicies, MobileSkillContent, MobileSystemPromptCatalog,
    decode_available_skills, decode_composed_contexts_preview, decode_contexts_catalog,
    map_context_composition_report, map_runtime_policies, map_skill_content,
    map_system_prompt_catalog,
};
use crate::product_spec::{
    ComposedDocument, MobileProductSpec, MobileProductSpecDecision, MobileProductSpecEdit,
    MobileProductSpecResolution, MobileProductSpecSaveOutcome, MobileProductSpecStageResult,
    build_stage_request, compose_document, decode_product_spec, decode_stage_result,
};
use crate::state::{
    MobileChatStore, is_inbox_affecting_event, map_push_prefs_from_mobile, map_push_status,
};
use crate::transport::{
    build_http_client, connect_ws_chat_stream, fetch_cluster, fetch_execution_inbox, fetch_health,
    fetch_pending, fetch_push_status, fetch_timeline, normalize_base_url, pair_with_code_http,
    rpc_call,
};
use crate::types::{
    MobileChatObserver, MobileChatSnapshot, MobileClientError, MobileConnectionPhase,
    MobileCredentials, MobileDiscussReply, MobilePushPreferences, MobilePushStatus,
    MobileQuestionAnswer,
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
        let store = Arc::clone(&self.store);
        let observer = Arc::clone(&self.observer);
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
            if let Ok(inbox) = fetch_execution_inbox(&http, &base_url, &token).await {
                let snap = {
                    let mut st = store.lock().expect("mobile store lock");
                    st.set_execution_inbox(inbox);
                    st.snapshot()
                };
                notify_observer(&observer, snap);
            }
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
                        st.remove_inbox_entry_local(&format!("question:{}", prompt.prompt_id));
                        st.snapshot()
                    };
                    notify_observer(&observer, snap);
                    if let Ok(inbox) = fetch_execution_inbox(&http, &base_url, &token).await {
                        let snap = {
                            let mut st = store.lock().expect("mobile store lock");
                            st.set_execution_inbox(inbox);
                            st.snapshot()
                        };
                        notify_observer(&observer, snap);
                    }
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
                        st.remove_inbox_entry_local(&format!("question:{}", prompt.prompt_id));
                        st.snapshot()
                    };
                    notify_observer(&observer, snap);
                    if let Ok(inbox) = fetch_execution_inbox(&http, &base_url, &token).await {
                        let snap = {
                            let mut st = store.lock().expect("mobile store lock");
                            st.set_execution_inbox(inbox);
                            st.snapshot()
                        };
                        notify_observer(&observer, snap);
                    }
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

    /// Read a project's live `docs/PRODUCT_SPEC.md`, parsed sections, and open review cards.
    pub fn get_product_spec(
        &self,
        project_id: String,
    ) -> Result<MobileProductSpec, MobileClientError> {
        let (base_url, token, _) = self.require_target()?;
        self.rt
            .block_on(fetch_product_spec(&self.http, &base_url, &token, project_id))
    }

    /// Save an edit straight to the spec (admin scope).
    ///
    /// Always composes on top of the document as it is now; returns `Drifted` without writing when
    /// the edited text changed underneath, unless `overwrite` is set.
    pub fn save_product_spec_edit(
        &self,
        project_id: String,
        edit: MobileProductSpecEdit,
        overwrite: bool,
    ) -> Result<MobileProductSpecSaveOutcome, MobileClientError> {
        let (base_url, token, _) = self.require_target()?;
        self.rt.block_on(async {
            let latest =
                fetch_product_spec(&self.http, &base_url, &token, project_id.clone()).await?;
            let content = match compose_document(&edit, &latest, overwrite)? {
                ComposedDocument::Ready(content) => content,
                ComposedDocument::Drift {
                    message,
                    can_overwrite,
                } => {
                    return Ok(MobileProductSpecSaveOutcome::Drifted {
                        message,
                        can_overwrite,
                        latest,
                    });
                }
            };
            let value = rpc_json(
                &self.http,
                &base_url,
                &token,
                ClientRequest::UpdateProjectProductSpec {
                    project_id,
                    content,
                },
            )
            .await?;
            Ok(MobileProductSpecSaveOutcome::Saved {
                spec: decode_product_spec(value)?,
            })
        })
    }

    /// Send an edit to the Execution Inbox as one focused review card (execute scope).
    pub fn stage_product_spec_edit(
        &self,
        project_id: String,
        edit: MobileProductSpecEdit,
        rationale: Option<String>,
    ) -> Result<MobileProductSpecStageResult, MobileClientError> {
        let (base_url, token, _) = self.require_target()?;
        self.rt.block_on(async {
            let latest =
                fetch_product_spec(&self.http, &base_url, &token, project_id.clone()).await?;
            let change = build_stage_request(&edit, rationale, &latest)?;
            let value = rpc_json(
                &self.http,
                &base_url,
                &token,
                ClientRequest::StageProductSpecChange {
                    project_id,
                    changes: vec![change],
                },
            )
            .await?;
            let result = decode_stage_result(value, &latest.pending_changes)?;
            refresh_inbox_snapshot(&self.http, &base_url, &token, &self.store, &self.observer)
                .await;
            Ok(result)
        })
    }

    /// Approve, edit-and-apply, or reject exactly one Product Spec card (admin scope).
    ///
    /// Settles that card in chat and the Inbox; sibling cards are left untouched.
    pub fn resolve_product_spec_change(
        &self,
        project_id: String,
        prompt_id: String,
        decision: MobileProductSpecDecision,
    ) -> Result<MobileProductSpecResolution, MobileClientError> {
        let (base_url, token, destination) = self.require_target()?;
        let (action, edited_markdown, note) = match decision {
            MobileProductSpecDecision::Approve => {
                (ProductSpecChangeResolutionAction::Approve, None, None)
            }
            MobileProductSpecDecision::EditAndApprove { markdown } => (
                ProductSpecChangeResolutionAction::EditAndApprove,
                Some(markdown),
                None,
            ),
            MobileProductSpecDecision::Reject { note } => (
                ProductSpecChangeResolutionAction::Reject,
                None,
                note.filter(|n| !n.trim().is_empty()),
            ),
        };
        self.rt.block_on(async {
            let value = rpc_json(
                &self.http,
                &base_url,
                &token,
                ClientRequest::ResolveProductSpecChange {
                    request: ResolveProductSpecChangeRequestDto {
                        project_id,
                        prompt_id: prompt_id.clone(),
                        action,
                        edited_markdown,
                        edited_section_heading: None,
                        edited_mode: None,
                        note,
                    },
                },
            )
            .await?;
            let applied = value
                .get("applied")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let prompt = value
                .get("prompt")
                .cloned()
                .and_then(|v| serde_json::from_value::<QuestionPromptDto>(v).ok());
            let snap = {
                let mut st = self.store.lock().expect("mobile store lock");
                if let Some(prompt) = prompt {
                    let dest = prompt.destination.clone().unwrap_or(destination);
                    st.apply_question_prompt_update(&dest, &prompt);
                }
                st.remove_inbox_entry_local(&format!("question:{prompt_id}"));
                st.snapshot()
            };
            notify_observer(&self.observer, snap);
            refresh_inbox_snapshot(&self.http, &base_url, &token, &self.store, &self.observer)
                .await;
            Ok(MobileProductSpecResolution {
                applied,
                spec: decode_product_spec(value)?,
            })
        })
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

    /// Refresh health, cluster topology (leader/follower state), unresolved pending replies,
    /// Execution Inbox, and push registration status.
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
            let inbox = fetch_execution_inbox(&http, &base_url, &token).await.ok();
            let push = fetch_push_status(&http, &base_url, &token).await.ok();
            let snap = {
                let mut st = store.lock().expect("mobile store lock");
                st.set_health_and_cluster(health, cluster);
                if let Some(items) = pending {
                    st.set_pending_replies(items);
                }
                if let Some(ib) = inbox {
                    st.set_execution_inbox(ib);
                }
                if let Some((apns, dev)) = push {
                    st.set_push_status(apns, dev);
                }
                st.snapshot()
            };
            notify_observer(&observer, snap);
        });
    }

    /// Refresh the curated Execution Inbox snapshot asynchronously.
    pub fn refresh_inbox(&self) {
        let Some((base_url, token, _)) = self.active_target() else {
            return;
        };
        let http = self.http.clone();
        let store = Arc::clone(&self.store);
        let observer = Arc::clone(&self.observer);
        self.rt.spawn(async move {
            if let Ok(inbox) = fetch_execution_inbox(&http, &base_url, &token).await {
                let snap = {
                    let mut st = store.lock().expect("mobile store lock");
                    st.set_execution_inbox(inbox);
                    st.snapshot()
                };
                notify_observer(&observer, snap);
            }
        });
    }

    /// Trigger an immediate Inbox Steward curation pass and refresh the mobile inbox snapshot.
    pub fn curate_inbox(&self, force: bool) -> Result<String, MobileClientError> {
        let Some((base_url, token, _)) = self.active_target() else {
            return Err(MobileClientError::Network {
                message: "not connected to a daemon".into(),
            });
        };
        let http = self.http.clone();
        let store = Arc::clone(&self.store);
        let observer = Arc::clone(&self.observer);
        self.rt.block_on(async move {
            match rpc_call(
                &http,
                &base_url,
                &token,
                ClientRequest::TriggerInboxCuration { force },
                None,
            )
            .await?
            {
                DaemonWireFrame::Response {
                    ok: true,
                    payload: Some(ClientResponsePayload::ExecutionInbox(inbox)),
                    ..
                } => {
                    let summary = inbox
                        .steward_status
                        .as_ref()
                        .and_then(|s| s.last_summary.clone())
                        .unwrap_or_else(|| "Inbox Steward curation pass complete.".to_string());
                    let snap = {
                        let mut st = store.lock().expect("mobile store lock");
                        st.set_execution_inbox(inbox);
                        st.snapshot()
                    };
                    notify_observer(&observer, snap);
                    Ok(summary)
                }
                DaemonWireFrame::Response {
                    error: Some(err), ..
                } => Err(MobileClientError::Protocol {
                    message: err.message,
                }),
                other => Err(MobileClientError::Protocol {
                    message: format!("unexpected curate_inbox reply: {other:?}"),
                }),
            }
        })
    }

    /// Restore a Steward-curated inbox entry back into the active Reels feed.
    pub fn restore_inbox_curation(&self, entry_id: String) -> Result<(), MobileClientError> {
        let Some((base_url, token, _)) = self.active_target() else {
            return Err(MobileClientError::Network {
                message: "not connected to a daemon".into(),
            });
        };
        let http = self.http.clone();
        let store = Arc::clone(&self.store);
        let observer = Arc::clone(&self.observer);
        self.rt.block_on(async move {
            match rpc_call(
                &http,
                &base_url,
                &token,
                ClientRequest::RestoreInboxCuration { entry_id },
                None,
            )
            .await?
            {
                DaemonWireFrame::Response {
                    ok: true,
                    payload: Some(ClientResponsePayload::ExecutionInbox(inbox)),
                    ..
                } => {
                    let snap = {
                        let mut st = store.lock().expect("mobile store lock");
                        st.set_execution_inbox(inbox);
                        st.snapshot()
                    };
                    notify_observer(&observer, snap);
                    Ok(())
                }
                DaemonWireFrame::Response {
                    error: Some(err), ..
                } => Err(MobileClientError::Protocol {
                    message: err.message,
                }),
                other => Err(MobileClientError::Protocol {
                    message: format!("unexpected restore_inbox_curation reply: {other:?}"),
                }),
            }
        })
    }

    /// Execute any canonical Execution Inbox action from mobile Reels and immediately refresh the inbox.
    pub fn execute_inbox_action(
        &self,
        entry_id: String,
        action_kind: String,
        payload_json: String,
        note: Option<String>,
    ) -> Result<String, MobileClientError> {
        let Some((base_url, token, destination)) = self.active_target() else {
            return Err(MobileClientError::Network {
                message: "not connected to a daemon".into(),
            });
        };
        let payload: serde_json::Value =
            serde_json::from_str(&payload_json).unwrap_or_else(|_| serde_json::json!({}));
        let http = self.http.clone();
        let store = Arc::clone(&self.store);
        let observer = Arc::clone(&self.observer);

        self.rt.block_on(async move {
            let str_field = |key: &str| -> String {
                payload
                    .get(key)
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string()
            };

            let summary = match action_kind.as_str() {
                "approve_work" => {
                    let pid = str_field("project_id");
                    let wid = str_field("work_item_id");
                    ensure_rpc_ok(
                        rpc_call(
                            &http,
                            &base_url,
                            &token,
                            ClientRequest::AcknowledgeWorkReview {
                                project_id: pid,
                                work_item_id: wid.clone(),
                                accepted: true,
                                note: Some(
                                    note.filter(|s| !s.trim().is_empty())
                                        .unwrap_or_else(|| "Acknowledged from iOS Reels".to_string()),
                                ),
                            },
                            None,
                        )
                        .await?,
                    )?;
                    format!("Acknowledged {wid}.")
                }
                "approve_bundle" => {
                    let items = payload
                        .get("items")
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let mut count = 0usize;
                    for item in items {
                        let pid = item.get("project_id").and_then(|v| v.as_str()).unwrap_or("");
                        let wid = item.get("work_item_id").and_then(|v| v.as_str()).unwrap_or("");
                        if pid.is_empty() || wid.is_empty() {
                            continue;
                        }
                        ensure_rpc_ok(
                            rpc_call(
                                &http,
                                &base_url,
                                &token,
                                ClientRequest::AcknowledgeWorkReview {
                                    project_id: pid.to_string(),
                                    work_item_id: wid.to_string(),
                                    accepted: true,
                                    note: Some("Bundle acknowledged from iOS Reels".to_string()),
                                },
                                None,
                            )
                            .await?,
                        )?;
                        count += 1;
                    }
                    format!("Acknowledged {count} bundled item{}.", if count == 1 { "" } else { "s" })
                }
                "reopen_work" => {
                    let pid = str_field("project_id");
                    let wid = str_field("work_item_id");
                    let reason = note
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Evidence did not satisfy original request")
                        .to_string();
                    ensure_rpc_ok(
                        rpc_call(
                            &http,
                            &base_url,
                            &token,
                            ClientRequest::ReopenWork {
                                project_id: pid,
                                work_item_id: wid.clone(),
                                reason,
                            },
                            None,
                        )
                        .await?,
                    )?;
                    format!("Reopened {wid}.")
                }
                "cancel_work" => {
                    let pid = str_field("project_id");
                    let wid = str_field("work_item_id");
                    ensure_rpc_ok(
                        rpc_call(
                            &http,
                            &base_url,
                            &token,
                            ClientRequest::CancelWork {
                                project_id: pid,
                                work_item_id: (!wid.is_empty()).then_some(wid.clone()),
                                reason: "Cancelled from iOS Reels".to_string(),
                            },
                            None,
                        )
                        .await?,
                    )?;
                    format!("Cancelled {wid}.")
                }
                "dismiss_inbox_entry" => {
                    let target_id = {
                        let p_id = str_field("entry_id");
                        if p_id.is_empty() { entry_id.clone() } else { p_id }
                    };
                    let fp = {
                        let f = str_field("fingerprint");
                        (!f.is_empty()).then_some(f)
                    };
                    let snooze = payload.get("snooze_secs").and_then(|v| v.as_u64());
                    ensure_rpc_ok(
                        rpc_call(
                            &http,
                            &base_url,
                            &token,
                            ClientRequest::DismissInboxEntry {
                                entry_id: target_id,
                                fingerprint: fp,
                                snooze_secs: snooze,
                            },
                            None,
                        )
                        .await?,
                    )?;
                    let custom_label = str_field("dismiss_label");
                    if !custom_label.is_empty() {
                        custom_label
                    } else if let Some(secs) = snooze {
                        format!("Snoozed for {}h.", (secs.max(3600) + 1800) / 3600)
                    } else {
                        "Dismissed.".to_string()
                    }
                }
                "dismiss_bundle" => {
                    let ids: Vec<String> = payload
                        .get("entry_ids")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str().map(ToString::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                    let count = ids.len();
                    for eid in ids {
                        ensure_rpc_ok(
                            rpc_call(
                                &http,
                                &base_url,
                                &token,
                                ClientRequest::DismissInboxEntry {
                                    entry_id: eid,
                                    fingerprint: None,
                                    snooze_secs: None,
                                },
                                None,
                            )
                            .await?,
                        )?;
                    }
                    format!("Dismissed {count} bundled item{}.", if count == 1 { "" } else { "s" })
                }
                "unbundle_entries" => {
                    let ids: Vec<String> = payload
                        .get("entry_ids")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str().map(ToString::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                    let count = ids.len();
                    for eid in ids {
                        ensure_rpc_ok(
                            rpc_call(
                                &http,
                                &base_url,
                                &token,
                                ClientRequest::RestoreInboxCuration { entry_id: eid },
                                None,
                            )
                            .await?,
                        )?;
                    }
                    format!("Expanded {count} bundled item{}.", if count == 1 { "" } else { "s" })
                }
                "resolve_pending_reply" => {
                    let mid = str_field("message_id");
                    ensure_rpc_ok(
                        rpc_call(
                            &http,
                            &base_url,
                            &token,
                            ClientRequest::ResolvePendingReply { message_id: mid },
                            None,
                        )
                        .await?,
                    )?;
                    "Marked resolved.".to_string()
                }
                "retry_message" => {
                    let mid = str_field("message_id");
                    let dest = {
                        let d = str_field("destination");
                        if d.is_empty() { Some(destination.clone()) } else { Some(d) }
                    };
                    ensure_rpc_ok(
                        rpc_call(
                            &http,
                            &base_url,
                            &token,
                            ClientRequest::RetryMessageProcessing {
                                message_id: mid,
                                destination: dest,
                            },
                            None,
                        )
                        .await?,
                    )?;
                    "Message retry requested.".to_string()
                }
                "resume_checkpoint" => {
                    let cid = str_field("checkpoint_id");
                    ensure_rpc_ok(
                        rpc_call(
                            &http,
                            &base_url,
                            &token,
                            ClientRequest::ResumeFromCheckpoint {
                                checkpoint_id: cid,
                                target_worker_id: None,
                                target_harness: None,
                                target_model: None,
                                extra_instructions: Some("Resumed from iOS Reels".to_string()),
                            },
                            None,
                        )
                        .await?,
                    )?;
                    "Checkpoint resumed.".to_string()
                }
                "resolve_conflict" => {
                    let cid = str_field("conflict_id");
                    let res_str = str_field("resolution");
                    let resolution = match res_str.as_str() {
                        "backup_target_and_apply_source" => {
                            WorkspaceSyncResolution::BackupTargetAndApplySource
                        }
                        "overwrite_target_with_source" => {
                            WorkspaceSyncResolution::OverwriteTargetWithSource
                        }
                        "sync_destination_to_source" => {
                            WorkspaceSyncResolution::SyncDestinationToSource
                        }
                        _ => WorkspaceSyncResolution::KeepDestination,
                    };
                    ensure_rpc_ok(
                        rpc_call(
                            &http,
                            &base_url,
                            &token,
                            ClientRequest::ResolveWorkspaceSyncConflict {
                                conflict_id: cid,
                                resolution,
                            },
                            None,
                        )
                        .await?,
                    )?;
                    "Workspace sync conflict resolved.".to_string()
                }
                "reconcile_cluster" => {
                    let strat_str = str_field("strategy");
                    let strategy = match strat_str.as_str() {
                        "adopt_leader" => ReconciliationStrategy::AdoptLeader,
                        "acknowledge" | "acknowledge_local" => ReconciliationStrategy::Acknowledge,
                        _ => ReconciliationStrategy::BackupAndAdoptLeader,
                    };
                    ensure_rpc_ok(
                        rpc_call(
                            &http,
                            &base_url,
                            &token,
                            ClientRequest::ReconcileCluster { strategy },
                            None,
                        )
                        .await?,
                    )?;
                    "Cluster reconciliation applied.".to_string()
                }
                "approve_goal_dispatch" => {
                    let did = str_field("dispatch_id");
                    ensure_rpc_ok(
                        rpc_call(
                            &http,
                            &base_url,
                            &token,
                            ClientRequest::ExecuteGoalDispatchNow { dispatch_id: did },
                            None,
                        )
                        .await?,
                    )?;
                    "Goal dispatch approved and running.".to_string()
                }
                "veto_goal_dispatch" => {
                    let did = str_field("dispatch_id");
                    ensure_rpc_ok(
                        rpc_call(
                            &http,
                            &base_url,
                            &token,
                            ClientRequest::VetoGoalDispatch {
                                dispatch_id: did,
                                reason: Some("Vetoed from iOS Reels".to_string()),
                            },
                            None,
                        )
                        .await?,
                    )?;
                    "Goal dispatch vetoed.".to_string()
                }
                "unpause_builder" => {
                    let pid = str_field("project_id");
                    ensure_rpc_ok(
                        rpc_call(
                            &http,
                            &base_url,
                            &token,
                            ClientRequest::SetBuilderPaused {
                                project_id: pid.clone(),
                                paused: false,
                            },
                            None,
                        )
                        .await?,
                    )?;
                    format!("Resumed builder on {pid}.")
                }
                "trigger_feeder" => {
                    let pid = str_field("project_id");
                    ensure_rpc_ok(
                        rpc_call(
                            &http,
                            &base_url,
                            &token,
                            ClientRequest::TriggerFeeder {
                                project_id: pid.clone(),
                            },
                            None,
                        )
                        .await?,
                    )?;
                    format!("Nudged PM on {pid}.")
                }
                "reassign_machine" => {
                    let pid = str_field("project_id");
                    let target = str_field("target_worker_id");
                    let harness = {
                        let h = str_field("harness");
                        (!h.is_empty()).then_some(h)
                    };
                    ensure_rpc_ok(
                        rpc_call(
                            &http,
                            &base_url,
                            &token,
                            ClientRequest::ExecuteIntervention {
                                action: InterventionActionDto::ReassignMachine {
                                    project_id: pid.clone(),
                                    work_item_id: None,
                                    target_worker_id: target.clone(),
                                    harness,
                                },
                            },
                            None,
                        )
                        .await?,
                    )?;
                    format!("Reassigned {pid} to {target}.")
                }
                "complete_browser_handoff" => {
                    let sid = str_field("session_id");
                    ensure_rpc_ok(
                        rpc_call(
                            &http,
                            &base_url,
                            &token,
                            ClientRequest::CompleteBrowserHandoff {
                                session_id: sid,
                                note: Some("Completed from iOS Reels".to_string()),
                            },
                            None,
                        )
                        .await?,
                    )?;
                    "Browser handoff marked complete.".to_string()
                }
                "close_browser_handoff" => {
                    let sid = str_field("session_id");
                    ensure_rpc_ok(
                        rpc_call(
                            &http,
                            &base_url,
                            &token,
                            ClientRequest::CloseBrowserHandoff { session_id: sid },
                            None,
                        )
                        .await?,
                    )?;
                    "Browser handoff closed.".to_string()
                }
                "ask_ops_disk_cleanup" => {
                    let node_label = {
                        let l = str_field("node_label");
                        if l.is_empty() { "local".to_string() } else { l }
                    };
                    ensure_rpc_ok(
                        rpc_call(
                            &http,
                            &base_url,
                            &token,
                            ClientRequest::SendMessage {
                                content: format!(
                                    "Please run safe regenerable disk cache & untouched target/ cleanup on {node_label} and report before/after free GiB."
                                ),
                                sender: None,
                                destination: Some(destination.clone()),
                                source_surface: Some(ClientSurface::Mobile),
                                target_worker: None,
                                reply_context: None,
                            },
                            None,
                        )
                        .await?,
                    )?;
                    let _ = rpc_call(
                        &http,
                        &base_url,
                        &token,
                        ClientRequest::DismissInboxEntry {
                            entry_id: entry_id.clone(),
                            fingerprint: None,
                            snooze_secs: Some(7200),
                        },
                        None,
                    )
                    .await;
                    format!("Asked System Ops for disk cleanup on {node_label}.")
                }
                other => {
                    return Err(MobileClientError::InvalidInput {
                        message: format!("action '{other}' requires Desktop or Studio"),
                    });
                }
            };

            // Refresh Execution Inbox immediately so the Reels deck advances cleanly.
            if let Ok(inbox) = fetch_execution_inbox(&http, &base_url, &token).await {
                let snap = {
                    let mut st = store.lock().expect("mobile store lock");
                    st.set_execution_inbox(inbox);
                    st.snapshot()
                };
                notify_observer(&observer, snap);
            } else {
                let snap = {
                    let mut st = store.lock().expect("mobile store lock");
                    st.remove_inbox_entry_local(&entry_id);
                    st.snapshot()
                };
                notify_observer(&observer, snap);
            }

            Ok(summary)
        })
    }

    /// Direct Discuss: send an interactive question directly to the owning agent (e.g.
    /// `quota_strategist`, `project_manager:<pid>`, `system_ops`, `goal_director`) via
    /// `RouteInterAgentMessage` without closing or resolving the open Question / Inbox card.
    #[allow(clippy::too_many_arguments)]
    pub fn discuss_inbox_item(
        &self,
        entry_id: String,
        target_entity_id: String,
        target_label: String,
        prompt_id: Option<String>,
        project_id: Option<String>,
        card_title: String,
        card_context: String,
        transcript: String,
        message: String,
    ) -> Result<MobileDiscussReply, MobileClientError> {
        let Some((base_url, token, _)) = self.active_target() else {
            return Err(MobileClientError::Network {
                message: "not connected to a daemon".into(),
            });
        };
        let card_ref = prompt_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(entry_id.as_str());
        let subject = format!("Discuss pending inbox card ({card_ref}): {card_title}");
        let mut full_message = format!(
            "The operator clicked DISCUSS on your open Inbox / Question Card (`{card_ref}`) BEFORE submitting a final answer or action.\n\
             Do NOT close the card or make unrequested mutations unless explicitly instructed — just answer their question honestly, verify live numbers/quotas/state if relevant, and explain exact options or trade-offs concisely.\n\n\
             Card Title: {card_title}\n"
        );
        if let Some(ref pid) = project_id
            && !pid.trim().is_empty()
        {
            full_message.push_str(&format!("Project: {pid}\n"));
        }
        if !card_context.trim().is_empty() {
            full_message.push_str(&format!("{card_context}\n"));
        }
        if !transcript.trim().is_empty() {
            full_message.push_str(&format!("\nDiscussion transcript:\n{transcript}\n"));
        } else {
            full_message.push_str(&format!("\nOperator: {message}\n"));
        }

        let http = self.http.clone();
        self.rt.block_on(async move {
            let req = InterAgentRouteRequestDto {
                from_entity_id: "operator".to_string(),
                target_entity_id: Some(target_entity_id.clone()),
                capability_query: None,
                subject,
                message: full_message,
                project_id,
                hop_depth: 0,
                visited_chain: Vec::new(),
                wait_for_reply: true,
            };
            match rpc_call(
                &http,
                &base_url,
                &token,
                ClientRequest::RouteInterAgentMessage { request: req },
                None,
            )
            .await?
            {
                DaemonWireFrame::Response {
                    ok: true,
                    payload: Some(ClientResponsePayload::Json(val)),
                    ..
                } => {
                    let msg_val = val.get("message").cloned().unwrap_or(val);
                    let dto: InterAgentMessageDto =
                        serde_json::from_value(msg_val).map_err(|e| {
                            MobileClientError::Protocol {
                                message: format!("decode inter-agent discuss reply: {e}"),
                            }
                        })?;
                    let response_text = dto
                        .response_summary
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("No response returned.")
                        .to_string();
                    Ok(MobileDiscussReply {
                        target_entity_id: dto.to_entity_id,
                        target_label,
                        response_text,
                        status: dto.status,
                    })
                }
                DaemonWireFrame::Response {
                    error: Some(err), ..
                } => Err(MobileClientError::Protocol {
                    message: err.message,
                }),
                other => Err(MobileClientError::Protocol {
                    message: format!("unexpected discuss_inbox_item reply: {other:?}"),
                }),
            }
        })
    }

    /// Register or refresh the native iOS APNs push device token on the Leader daemon.
    pub fn register_push_token(
        &self,
        push_token: String,
        environment: String,
        bundle_id: Option<String>,
        preferences: Option<MobilePushPreferences>,
    ) -> Result<MobilePushStatus, MobileClientError> {
        let Some((base_url, token, _)) = self.active_target() else {
            return Err(MobileClientError::Network {
                message: "not connected to a daemon".into(),
            });
        };
        let device_label = self.store.lock().expect("mobile store lock").device_label.clone();
        let env = ApnsEnvironment::parse_loose(&environment).unwrap_or(ApnsEnvironment::Production);
        let prefs = preferences.map(map_push_prefs_from_mobile);
        let http = self.http.clone();
        let store = Arc::clone(&self.store);
        let observer = Arc::clone(&self.observer);
        self.rt.block_on(async move {
            match rpc_call(
                &http,
                &base_url,
                &token,
                ClientRequest::RegisterPushToken {
                    push_token,
                    platform: PushPlatform::Apns,
                    bundle_id,
                    environment: Some(env),
                    device_label,
                    preferences: prefs,
                },
                None,
            )
            .await?
            {
                DaemonWireFrame::Response {
                    ok: true,
                    payload: Some(ClientResponsePayload::PushRegistration(reg)),
                    ..
                } => {
                    let status = match fetch_push_status(&http, &base_url, &token).await {
                        Ok((apns, dev)) => {
                            let s = map_push_status(apns.clone(), dev.clone());
                            let snap = {
                                let mut st = store.lock().expect("mobile store lock");
                                st.set_push_status(apns, dev);
                                st.snapshot()
                            };
                            notify_observer(&observer, snap);
                            s
                        }
                        Err(_) => {
                            let snap = {
                                let mut st = store.lock().expect("mobile store lock");
                                st.apply_push_registration(reg);
                                st.snapshot()
                            };
                            let s = snap.push_status.clone().expect("push status just set");
                            notify_observer(&observer, snap);
                            s
                        }
                    };
                    Ok(status)
                }
                DaemonWireFrame::Response {
                    error: Some(err), ..
                } => Err(MobileClientError::Protocol {
                    message: err.message,
                }),
                other => Err(MobileClientError::Protocol {
                    message: format!("unexpected register_push_token reply: {other:?}"),
                }),
            }
        })
    }

    /// Update per-device push notification category/severity preferences on the Leader daemon.
    pub fn update_push_preferences(
        &self,
        preferences: MobilePushPreferences,
    ) -> Result<MobilePushStatus, MobileClientError> {
        let Some((base_url, token, _)) = self.active_target() else {
            return Err(MobileClientError::Network {
                message: "not connected to a daemon".into(),
            });
        };
        let proto_prefs = map_push_prefs_from_mobile(preferences);
        let http = self.http.clone();
        let store = Arc::clone(&self.store);
        let observer = Arc::clone(&self.observer);
        self.rt.block_on(async move {
            match rpc_call(
                &http,
                &base_url,
                &token,
                ClientRequest::UpdatePushPreferences {
                    device_id: None,
                    preferences: proto_prefs,
                },
                None,
            )
            .await?
            {
                DaemonWireFrame::Response {
                    ok: true,
                    payload: Some(ClientResponsePayload::PushRegistration(reg)),
                    ..
                } => {
                    let snap = {
                        let mut st = store.lock().expect("mobile store lock");
                        st.apply_push_registration(reg);
                        st.snapshot()
                    };
                    let status = snap.push_status.clone().expect("push status just set");
                    notify_observer(&observer, snap);
                    Ok(status)
                }
                DaemonWireFrame::Response {
                    error: Some(err), ..
                } => Err(MobileClientError::Protocol {
                    message: err.message,
                }),
                other => Err(MobileClientError::Protocol {
                    message: format!("unexpected update_push_preferences reply: {other:?}"),
                }),
            }
        })
    }

    /// Unregister the current device's APNs push token on the Leader daemon.
    pub fn unregister_push_token(&self) -> Result<(), MobileClientError> {
        let Some((base_url, token, _)) = self.active_target() else {
            return Ok(());
        };
        let http = self.http.clone();
        self.rt.block_on(async move {
            let _ = rpc_call(
                &http,
                &base_url,
                &token,
                ClientRequest::UnregisterPushToken {
                    device_id: None,
                    push_token: None,
                },
                None,
            )
            .await?;
            Ok(())
        })
    }

    /// Refresh daemon APNs configuration status and current device registration asynchronously.
    pub fn refresh_push_status(&self) {
        let Some((base_url, token, _)) = self.active_target() else {
            return;
        };
        let http = self.http.clone();
        let store = Arc::clone(&self.store);
        let observer = Arc::clone(&self.observer);
        self.rt.spawn(async move {
            if let Ok((apns, dev)) = fetch_push_status(&http, &base_url, &token).await {
                let snap = {
                    let mut st = store.lock().expect("mobile store lock");
                    st.set_push_status(apns, dev);
                    st.snapshot()
                };
                notify_observer(&observer, snap);
            }
        });
    }

    /// Request a test APNs push notification for this device from the Leader daemon.
    pub fn send_test_push(&self) -> Result<String, MobileClientError> {
        let Some((base_url, token, _)) = self.active_target() else {
            return Err(MobileClientError::Network {
                message: "not connected to a daemon".into(),
            });
        };
        let http = self.http.clone();
        self.rt.block_on(async move {
            match rpc_call(
                &http,
                &base_url,
                &token,
                ClientRequest::SendTestPush {
                    device_id: None,
                    title: None,
                    body: None,
                },
                None,
            )
            .await?
            {
                DaemonWireFrame::Response {
                    ok: true,
                    payload: Some(ClientResponsePayload::PushTestResult(res)),
                    ..
                } => {
                    if res.delivered > 0 {
                        Ok(format!("Test push sent ({}/{} delivered).", res.delivered, res.attempted))
                    } else if let Some(first_err) = res.errors.first() {
                        Err(MobileClientError::Protocol {
                            message: first_err.clone(),
                        })
                    } else {
                        Err(MobileClientError::Protocol {
                            message: "Test push was not delivered.".into(),
                        })
                    }
                }
                DaemonWireFrame::Response {
                    error: Some(err), ..
                } => Err(MobileClientError::Protocol {
                    message: err.message,
                }),
                other => Err(MobileClientError::Protocol {
                    message: format!("unexpected send_test_push reply: {other:?}"),
                }),
            }
        })
    }

    // --- Guidelines Viewer Read APIs over `/v1/rpc` (`AuthScope::View`) ---

    /// List all Composable Contexts (Laws, Guardrails, Guidance), built-in Process Contexts,
    /// starter templates, and model-driving playbooks from the Leader via `/v1/rpc`.
    pub fn list_contexts(&self) -> Result<MobileContextsCatalog, MobileClientError> {
        let Some((base_url, token, _)) = self.active_target() else {
            return Err(MobileClientError::Network {
                message: "not connected to a daemon".into(),
            });
        };
        let http = self.http.clone();
        self.rt.block_on(async move {
            match rpc_call(&http, &base_url, &token, ClientRequest::ListComposableContexts, None)
                .await?
            {
                DaemonWireFrame::Response {
                    ok: true,
                    payload: Some(ClientResponsePayload::Json(val)),
                    ..
                } => decode_contexts_catalog(val),
                DaemonWireFrame::Response {
                    error: Some(err), ..
                } => Err(wire_error_to_mobile(err)),
                other => Err(MobileClientError::Protocol {
                    message: format!("unexpected list_contexts reply: {other:?}"),
                }),
            }
        })
    }

    /// List the complete verbatim catalog of all Anvil system prompts (including live override
    /// metadata) from the Leader via `/v1/rpc`.
    pub fn list_system_prompts(&self) -> Result<MobileSystemPromptCatalog, MobileClientError> {
        let Some((base_url, token, _)) = self.active_target() else {
            return Err(MobileClientError::Network {
                message: "not connected to a daemon".into(),
            });
        };
        let http = self.http.clone();
        self.rt.block_on(async move {
            match rpc_call(&http, &base_url, &token, ClientRequest::ListSystemPrompts, None).await?
            {
                DaemonWireFrame::Response {
                    ok: true,
                    payload: Some(ClientResponsePayload::SystemPromptCatalog(catalog)),
                    ..
                } => Ok(map_system_prompt_catalog(catalog)),
                DaemonWireFrame::Response {
                    error: Some(err), ..
                } => Err(wire_error_to_mobile(err)),
                other => Err(MobileClientError::Protocol {
                    message: format!("unexpected list_system_prompts reply: {other:?}"),
                }),
            }
        })
    }

    /// Inspect transparent pre-execution context composition (included buckets, exclusions,
    /// token breakdown, and composed prompt preview) for a role/project/harness via `/v1/rpc`.
    pub fn inspect_context_composition(
        &self,
        project_id: Option<String>,
        target_role: String,
        harness: Option<String>,
    ) -> Result<MobileContextCompositionReport, MobileClientError> {
        let Some((base_url, token, _)) = self.active_target() else {
            return Err(MobileClientError::Network {
                message: "not connected to a daemon".into(),
            });
        };
        let http = self.http.clone();
        self.rt.block_on(async move {
            match rpc_call(
                &http,
                &base_url,
                &token,
                ClientRequest::InspectContextComposition {
                    project_id,
                    target_role,
                    harness,
                },
                None,
            )
            .await?
            {
                DaemonWireFrame::Response {
                    ok: true,
                    payload: Some(ClientResponsePayload::ContextComposition(report)),
                    ..
                } => Ok(map_context_composition_report(report)),
                DaemonWireFrame::Response {
                    error: Some(err), ..
                } => Err(wire_error_to_mobile(err)),
                other => Err(MobileClientError::Protocol {
                    message: format!("unexpected inspect_context_composition reply: {other:?}"),
                }),
            }
        })
    }

    /// Preview effective composed contexts, skipped contexts, composed skills, and isolation
    /// summary for interactive target/project/harness/model/profile selection via `/v1/rpc`.
    pub fn preview_composed_contexts(
        &self,
        project_id: Option<String>,
        target: String,
        harness: Option<String>,
        model: Option<String>,
        profile_id: Option<String>,
    ) -> Result<MobileComposedContextsPreview, MobileClientError> {
        let Some((base_url, token, _)) = self.active_target() else {
            return Err(MobileClientError::Network {
                message: "not connected to a daemon".into(),
            });
        };
        let http = self.http.clone();
        self.rt.block_on(async move {
            match rpc_call(
                &http,
                &base_url,
                &token,
                ClientRequest::PreviewComposedContexts {
                    project_id,
                    target,
                    harness,
                    model,
                    profile_id,
                },
                None,
            )
            .await?
            {
                DaemonWireFrame::Response {
                    ok: true,
                    payload: Some(ClientResponsePayload::Json(val)),
                    ..
                } => decode_composed_contexts_preview(val),
                DaemonWireFrame::Response {
                    error: Some(err), ..
                } => Err(wire_error_to_mobile(err)),
                other => Err(MobileClientError::Protocol {
                    message: format!("unexpected preview_composed_contexts reply: {other:?}"),
                }),
            }
        })
    }

    /// List available skills discovered on the Leader filesystem (optionally scoped with one
    /// project's workspace skill roots) via `/v1/rpc`.
    pub fn list_available_skills(
        &self,
        project_id: Option<String>,
    ) -> Result<Vec<MobileAvailableSkill>, MobileClientError> {
        let Some((base_url, token, _)) = self.active_target() else {
            return Err(MobileClientError::Network {
                message: "not connected to a daemon".into(),
            });
        };
        let http = self.http.clone();
        self.rt.block_on(async move {
            match rpc_call(
                &http,
                &base_url,
                &token,
                ClientRequest::ListAvailableSkills { project_id },
                None,
            )
            .await?
            {
                DaemonWireFrame::Response {
                    ok: true,
                    payload: Some(ClientResponsePayload::Json(val)),
                    ..
                } => decode_available_skills(val),
                DaemonWireFrame::Response {
                    error: Some(err), ..
                } => Err(wire_error_to_mobile(err)),
                other => Err(MobileClientError::Protocol {
                    message: format!("unexpected list_available_skills reply: {other:?}"),
                }),
            }
        })
    }

    /// Safely fetch the full `SKILL.md` body for one catalog skill from the Leader via `/v1/rpc`.
    pub fn get_skill_content(
        &self,
        skill_name: String,
        project_id: Option<String>,
        source: Option<String>,
    ) -> Result<MobileSkillContent, MobileClientError> {
        let Some((base_url, token, _)) = self.active_target() else {
            return Err(MobileClientError::Network {
                message: "not connected to a daemon".into(),
            });
        };
        let http = self.http.clone();
        self.rt.block_on(async move {
            match rpc_call(
                &http,
                &base_url,
                &token,
                ClientRequest::GetSkillContent {
                    skill_name,
                    project_id,
                    source,
                },
                None,
            )
            .await?
            {
                DaemonWireFrame::Response {
                    ok: true,
                    payload: Some(ClientResponsePayload::SkillContent(skill)),
                    ..
                } => Ok(map_skill_content(skill)),
                DaemonWireFrame::Response {
                    error: Some(err), ..
                } => Err(wire_error_to_mobile(err)),
                other => Err(MobileClientError::Protocol {
                    message: format!("unexpected get_skill_content reply: {other:?}"),
                }),
            }
        })
    }

    /// Fetch the read-only consolidated snapshot of active Leader ops, cluster, runtime, and
    /// per-project policies via `/v1/rpc`.
    pub fn get_runtime_policies(
        &self,
        project_id: Option<String>,
    ) -> Result<MobileRuntimePolicies, MobileClientError> {
        let Some((base_url, token, _)) = self.active_target() else {
            return Err(MobileClientError::Network {
                message: "not connected to a daemon".into(),
            });
        };
        let http = self.http.clone();
        self.rt.block_on(async move {
            match rpc_call(
                &http,
                &base_url,
                &token,
                ClientRequest::GetRuntimePolicies { project_id },
                None,
            )
            .await?
            {
                DaemonWireFrame::Response {
                    ok: true,
                    payload: Some(ClientResponsePayload::RuntimePolicies(policies)),
                    ..
                } => Ok(map_runtime_policies(policies)),
                DaemonWireFrame::Response {
                    error: Some(err), ..
                } => Err(wire_error_to_mobile(err)),
                other => Err(MobileClientError::Protocol {
                    message: format!("unexpected get_runtime_policies reply: {other:?}"),
                }),
            }
        })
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

    fn require_target(&self) -> Result<(String, String, String), MobileClientError> {
        self.active_target()
            .ok_or_else(|| MobileClientError::Network {
                message: "not connected to a daemon".into(),
            })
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
        let inbox = fetch_execution_inbox(&http, &base_url, &token).await;
        let push_status = fetch_push_status(&http, &base_url, &token).await;

        let since_cursor = {
            let mut st = store.lock().expect("mobile store lock");
            st.set_health_and_cluster(health.ok(), cluster.ok());
            if let Ok(page) = timeline {
                st.apply_timeline_page(page, false);
            }
            if let Ok(items) = pending {
                st.set_pending_replies(items);
            }
            if let Ok(ib) = inbox {
                st.set_execution_inbox(ib);
            }
            if let Ok((apns, dev)) = push_status {
                st.set_push_status(apns, dev);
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
                                        let mut needs_inbox_refresh = false;
                                        let mut gap_after_seq: Option<u64> = None;
                                        match frame {
                                            DaemonWireFrame::Event { envelope } => {
                                                let is_state_swap = matches!(
                                                    envelope.event,
                                                    anvil_protocol::DaemonEvent::RuntimeStateLoaded { .. }
                                                        | anvil_protocol::DaemonEvent::RuntimeReset
                                                );
                                                if is_inbox_affecting_event(&envelope.event) {
                                                    needs_inbox_refresh = true;
                                                }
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
                                        if needs_inbox_refresh && !needs_rehydrate {
                                            let http_c = http.clone();
                                            let base_c = base_url.clone();
                                            let tok_c = token.clone();
                                            let store_c = Arc::clone(&store);
                                            let obs_c = Arc::clone(&observer);
                                            tokio::spawn(async move {
                                                if let Ok(inbox) =
                                                    fetch_execution_inbox(&http_c, &base_c, &tok_c)
                                                        .await
                                                {
                                                    let snap = {
                                                        let mut st = store_c
                                                            .lock()
                                                            .expect("mobile store lock");
                                                        st.set_execution_inbox(inbox);
                                                        st.snapshot()
                                                    };
                                                    notify_observer(&obs_c, snap);
                                                }
                                            });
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

/// Issue an RPC whose success payload is free-form JSON.
async fn rpc_json(
    http: &reqwest::Client,
    base_url: &str,
    token: &str,
    request: ClientRequest,
) -> Result<serde_json::Value, MobileClientError> {
    match rpc_call(http, base_url, token, request, None).await? {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::Json(value)),
            ..
        } => Ok(value),
        DaemonWireFrame::Response {
            error: Some(err), ..
        } => Err(wire_error_to_mobile(err)),
        other => Err(MobileClientError::Protocol {
            message: format!("unexpected daemon reply: {other:?}"),
        }),
    }
}

async fn fetch_product_spec(
    http: &reqwest::Client,
    base_url: &str,
    token: &str,
    project_id: String,
) -> Result<MobileProductSpec, MobileClientError> {
    decode_product_spec(
        rpc_json(
            http,
            base_url,
            token,
            ClientRequest::GetProjectProductSpec { project_id },
        )
        .await?,
    )
}

/// Best-effort Inbox refresh after a mutation; the live event stream remains the fallback.
async fn refresh_inbox_snapshot(
    http: &reqwest::Client,
    base_url: &str,
    token: &str,
    store: &Arc<Mutex<MobileChatStore>>,
    observer: &Arc<RwLock<Option<Arc<dyn MobileChatObserver>>>>,
) {
    if let Ok(inbox) = fetch_execution_inbox(http, base_url, token).await {
        let snap = {
            let mut st = store.lock().expect("mobile store lock");
            st.set_execution_inbox(inbox);
            st.snapshot()
        };
        notify_observer(observer, snap);
    }
}

fn wire_error_to_mobile(err: anvil_protocol::WireError) -> MobileClientError {
    match err.code {
        anvil_protocol::WireErrorCode::Unauthorized => {
            MobileClientError::Unauthorized { message: err.message }
        }
        anvil_protocol::WireErrorCode::InvalidRequest => {
            MobileClientError::InvalidInput { message: err.message }
        }
        anvil_protocol::WireErrorCode::NotLeader | anvil_protocol::WireErrorCode::HostOffline => {
            MobileClientError::Network { message: err.message }
        }
        anvil_protocol::WireErrorCode::NotFound
        | anvil_protocol::WireErrorCode::Conflict
        | anvil_protocol::WireErrorCode::RateLimited
        | anvil_protocol::WireErrorCode::Internal => {
            MobileClientError::Protocol { message: err.message }
        }
    }
}

fn ensure_rpc_ok(frame: DaemonWireFrame) -> Result<(), MobileClientError> {
    match frame {
        DaemonWireFrame::Response { ok: true, .. } => Ok(()),
        DaemonWireFrame::Response {
            error: Some(err), ..
        } => Err(MobileClientError::Protocol {
            message: err.message,
        }),
        other => Err(MobileClientError::Protocol {
            message: format!("unexpected RPC reply: {other:?}"),
        }),
    }
}
