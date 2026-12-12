//! WASM wrapper around the canonical [`MobileChatStore`] reducer for the local React iOS simulator.
//!
//! Guarantees that the local browser simulator exercises the **exact same Rust state machine**
//! and `MobileChatSnapshot` schema that UniFFI exposes to SwiftUI on iPhone.

use anvil_protocol::{
    ChatTimelinePage, ClusterStatus, DaemonEventEnvelope, DaemonHealthDto, EventCursor,
    PendingReplyItem, QuestionPromptDto,
};
use serde_json::json;
use wasm_bindgen::prelude::*;

use crate::state::MobileChatStore;
use crate::types::MobileConnectionPhase;

#[wasm_bindgen]
pub struct WasmMobileChatReducer {
    store: MobileChatStore,
}

#[wasm_bindgen]
impl WasmMobileChatReducer {
    #[wasm_bindgen(constructor)]
    pub fn new(destination: Option<String>) -> Self {
        Self {
            store: MobileChatStore::new(destination),
        }
    }

    pub fn reset_for_connection(&mut self, server_url: String, device_label: Option<String>) {
        self.store.reset_for_connection(server_url, device_label);
    }

    pub fn clear_session(&mut self) {
        self.store.clear_session_data();
        self.store.server_url.clear();
        self.store.device_label = None;
        self.store
            .set_phase(MobileConnectionPhase::Disconnected, None);
    }

    pub fn set_phase(&mut self, phase: String, error: Option<String>) {
        let parsed = match phase.as_str() {
            "connecting" => MobileConnectionPhase::Connecting,
            "connected" => MobileConnectionPhase::Connected,
            "reconnecting" => MobileConnectionPhase::Reconnecting,
            "auth_failed" => MobileConnectionPhase::AuthFailed,
            _ => MobileConnectionPhase::Disconnected,
        };
        self.store.set_phase(parsed, error);
    }

    pub fn set_selected_worker(&mut self, worker: Option<String>) {
        self.store.set_selected_worker(worker);
    }

    pub fn set_draft(&mut self, text: String) {
        self.store.set_draft(text);
    }

    pub fn apply_replay_progress(
        &mut self,
        replayed_count: u64,
        total_to_replay: u64,
        last_replayed_seq: u64,
    ) {
        self.store
            .apply_replay_progress(replayed_count, total_to_replay, last_replayed_seq);
    }

    pub fn apply_replay_complete(
        &mut self,
        term: u64,
        seq: u64,
        last_replayed_seq: u64,
        complete: bool,
    ) -> bool {
        self.store.apply_replay_complete(
            EventCursor::new(term, seq),
            last_replayed_seq,
            complete,
        )
    }

    pub fn mark_processing_retrying(&mut self, message_id: String) -> bool {
        self.store.mark_processing_retrying(&message_id)
    }

    pub fn set_loading_history(&mut self, loading: bool) {
        self.store.is_loading_history = loading;
    }

    pub fn apply_health_and_cluster_json(
        &mut self,
        health_json: Option<String>,
        cluster_json: Option<String>,
    ) {
        let health = health_json
            .as_deref()
            .and_then(|s| serde_json::from_str::<DaemonHealthDto>(s).ok());
        let cluster = cluster_json
            .as_deref()
            .and_then(|s| serde_json::from_str::<ClusterStatus>(s).ok());
        self.store.set_health_and_cluster(health, cluster);
    }

    pub fn apply_timeline_page_json(&mut self, page_json: String, is_older_page: bool) -> bool {
        if let Ok(page) = serde_json::from_str::<ChatTimelinePage>(&page_json) {
            self.store.apply_timeline_page(page, is_older_page);
            true
        } else {
            false
        }
    }

    pub fn set_pending_replies_json(&mut self, items_json: String) -> bool {
        if let Ok(items) = serde_json::from_str::<Vec<PendingReplyItem>>(&items_json) {
            self.store.set_pending_replies(items);
            true
        } else {
            false
        }
    }

    pub fn begin_optimistic_send(&mut self, content: String) -> String {
        let (local_id, idempotency_key) = self.store.begin_optimistic_send(content);
        json!({
            "local_id": local_id,
            "idempotency_key": idempotency_key,
        })
        .to_string()
    }

    pub fn mark_send_accepted(
        &mut self,
        local_id: String,
        idempotency_key: String,
        message_id: String,
        term: u64,
        seq: u64,
    ) {
        self.store.mark_send_accepted(
            &local_id,
            &idempotency_key,
            message_id,
            EventCursor::new(term, seq),
        );
    }

    pub fn mark_send_failed(&mut self, local_id: String, reason: String) {
        self.store.mark_send_failed(&local_id, reason);
    }

    pub fn prepare_retry(&mut self, local_id: String) -> Option<String> {
        self.store
            .prepare_retry(&local_id)
            .map(|(lid, idem, content)| {
                json!({
                    "local_id": lid,
                    "idempotency_key": idem,
                    "content": content,
                })
                .to_string()
            })
    }

    pub fn resolve_pending_local(&mut self, message_id: String) {
        self.store.resolve_pending_local(&message_id);
    }

    pub fn apply_question_prompt_update_json(
        &mut self,
        destination: String,
        prompt_json: String,
    ) -> bool {
        if let Ok(prompt) = serde_json::from_str::<QuestionPromptDto>(&prompt_json) {
            self.store
                .apply_question_prompt_update(&destination, &prompt)
        } else {
            false
        }
    }

    pub fn apply_event_json(&mut self, envelope_json: String) -> bool {
        if let Ok(env) = serde_json::from_str::<DaemonEventEnvelope>(&envelope_json) {
            self.store.apply_event(&env)
        } else {
            false
        }
    }

    pub fn head_cursor_json(&self) -> String {
        serde_json::to_string(&self.store.head_cursor).unwrap_or_else(|_| r#"{"term":0,"seq":0}"#.into())
    }

    pub fn oldest_seq(&self) -> Option<u64> {
        self.store.oldest_seq
    }

    pub fn snapshot_json(&self) -> String {
        serde_json::to_string(&self.store.snapshot()).unwrap_or_else(|_| "{}".to_string())
    }
}
