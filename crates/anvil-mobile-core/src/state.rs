//! Pure, deterministic mobile chat state reducer (zero network/IO coupling).

use std::collections::HashMap;

use anvil_protocol::{
    ApnsStatusDto, ChatActivityState, ChatTimelineEntry, ChatTimelinePage, ChatWidgetDto,
    ClusterStatus, DaemonEvent, DaemonEventEnvelope, DaemonHealthDto, DevicePushRegistrationDto,
    EventCursor, ExecutionInboxDto, InboxCategory, InboxEntryDto, NodeRole, PendingReplyItem,
    ProductSpecChangeCardDto, PushPreferencesDto, QuestionPromptDto, QuestionPromptSource,
};
use chrono::Utc;
use serde::Deserialize;
use uuid::Uuid;

use crate::product_spec::map_product_spec_change;
use crate::types::{
    MobileArtifactGallery, MobileArtifactItem, MobileChatActivity, MobileChatMessage,
    MobileChatSnapshot, MobileClusterSummary,
    MobileConnectionPhase, MobileDeliveryState, MobileExecutionInbox, MobileInboxAction,
    MobileInboxBundleMember, MobileInboxCuratedEntry, MobileInboxEntry, MobileInboxOperatorBrief,
    MobileInboxStewardStatus,
    MobilePendingReply, MobilePushPreferences, MobilePushStatus, MobileQuestionAnswer,
    MobileQuestionOption, MobileQuestionPrompt, MobileQueueReceipt, MobileReceiptItem,
    MobileSenderKind, MobileStructuredQuestion, MobileSyncProgress, MobileWorkerHost,
};

pub const DEFAULT_DESTINATION: &str = "local_chat";

#[derive(Debug)]
pub struct MobileChatStore {
    pub server_url: String,
    pub destination: String,
    pub device_label: Option<String>,
    pub active_profile_id: String,
    pub active_profile_name: String,
    pub state_epoch: u64,
    pub connection_phase: MobileConnectionPhase,
    pub head_cursor: EventCursor,
    pub last_durable_seq: u64,
    pub oldest_seq: Option<u64>,
    pub has_more_history: bool,
    pub is_loading_history: bool,
    pub last_error: Option<String>,
    pub health: Option<DaemonHealthDto>,
    pub cluster: Option<ClusterStatus>,
    pub selected_worker: Option<String>,
    pub activity: MobileChatActivity,
    pub sync_progress: Option<MobileSyncProgress>,
    drafts_by_profile: HashMap<String, String>,
    messages_by_id: HashMap<String, MobileChatMessage>,
    idempotency_to_id: HashMap<String, String>,
    pending_replies: HashMap<String, MobilePendingReply>,
    execution_inbox: Option<MobileExecutionInbox>,
    push_status: Option<MobilePushStatus>,
}

impl MobileChatStore {
    pub fn new(destination: Option<String>) -> Self {
        let dest = destination
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_DESTINATION)
            .to_string();
        Self {
            server_url: String::new(),
            destination: dest,
            device_label: None,
            active_profile_id: "main".to_string(),
            active_profile_name: "Main".to_string(),
            state_epoch: 0,
            connection_phase: MobileConnectionPhase::Disconnected,
            head_cursor: EventCursor::ZERO,
            last_durable_seq: 0,
            oldest_seq: None,
            has_more_history: false,
            is_loading_history: false,
            last_error: None,
            health: None,
            cluster: None,
            selected_worker: None,
            activity: MobileChatActivity::Idle,
            sync_progress: None,
            drafts_by_profile: HashMap::new(),
            messages_by_id: HashMap::new(),
            idempotency_to_id: HashMap::new(),
            pending_replies: HashMap::new(),
            execution_inbox: None,
            push_status: None,
        }
    }

    pub fn reset_for_connection(&mut self, server_url: String, device_label: Option<String>) {
        let server_changed = self.server_url != server_url;
        self.server_url = server_url;
        if device_label.is_some() {
            self.device_label = device_label;
        }
        self.last_error = None;
        self.connection_phase = MobileConnectionPhase::Connecting;
        if server_changed {
            self.clear_session_data();
        }
    }

    pub fn clear_session_data(&mut self) {
        self.clear_profile_conversation_state();
        self.health = None;
        self.cluster = None;
        self.active_profile_id = "main".to_string();
        self.active_profile_name = "Main".to_string();
        self.state_epoch = 0;
        self.drafts_by_profile.clear();
        self.push_status = None;
    }

    /// Clear all conversation/timeline state for the current profile while preserving per-profile
    /// unsent drafts so switching Main -> Profile B -> Main restores Main's draft intact.
    pub fn clear_profile_conversation_state(&mut self) {
        self.head_cursor = EventCursor::ZERO;
        self.last_durable_seq = 0;
        self.oldest_seq = None;
        self.has_more_history = false;
        self.is_loading_history = false;
        self.activity = MobileChatActivity::Idle;
        self.sync_progress = None;
        self.last_error = None;
        self.messages_by_id.clear();
        self.idempotency_to_id.clear();
        self.pending_replies.clear();
        self.execution_inbox = None;
    }

    pub fn set_draft(&mut self, text: String) {
        if text.is_empty() {
            self.drafts_by_profile.remove(&self.active_profile_id);
        } else {
            self.drafts_by_profile
                .insert(self.active_profile_id.clone(), text);
        }
    }

    pub fn current_draft(&self) -> String {
        self.drafts_by_profile
            .get(&self.active_profile_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn apply_replay_progress(
        &mut self,
        replayed_count: u64,
        total_to_replay: u64,
        last_replayed_seq: u64,
    ) {
        self.sync_progress = Some(MobileSyncProgress {
            replayed_count,
            total_to_replay,
            last_replayed_seq,
            is_syncing: true,
        });
    }

    pub fn apply_replay_complete(
        &mut self,
        head_cursor: EventCursor,
        last_replayed_seq: u64,
        complete: bool,
    ) -> bool {
        let mut changed = self.sync_progress.take().is_some();
        if complete && head_cursor.seq > self.head_cursor.seq {
            self.head_cursor = head_cursor;
            self.last_durable_seq = self.last_durable_seq.max(head_cursor.seq);
            changed = true;
        } else if last_replayed_seq > self.head_cursor.seq {
            self.head_cursor = EventCursor::new(
                self.head_cursor.term.max(head_cursor.term),
                last_replayed_seq,
            );
            self.last_durable_seq = self.last_durable_seq.max(last_replayed_seq);
            changed = true;
        }
        changed
    }

    pub fn mark_processing_retrying(&mut self, message_id: &str) -> bool {
        let Some(msg) = self.messages_by_id.get_mut(message_id) else {
            return false;
        };
        msg.processing_error = None;
        msg.failed_stage = None;
        msg.actionable_hint = None;
        msg.retryable = false;
        self.last_error = None;
        self.activity = MobileChatActivity::Buffering { count: 1 };
        true
    }

    pub fn is_post_ingest_processing_failure(&self, message_id: &str) -> bool {
        self.messages_by_id
            .get(message_id)
            .is_some_and(|m| m.processing_error.is_some() && m.seq > 0)
    }

    pub fn set_phase(&mut self, phase: MobileConnectionPhase, error: Option<String>) {
        self.connection_phase = phase;
        self.last_error = error;
    }

    pub fn set_selected_worker(&mut self, worker: Option<String>) {
        self.selected_worker = worker
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
    }

    pub fn set_health_and_cluster(
        &mut self,
        health: Option<DaemonHealthDto>,
        cluster: Option<ClusterStatus>,
    ) {
        if let Some(ref h) = health {
            let incoming_profile = h
                .active_profile_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("main")
                .to_string();
            let incoming_name = h
                .active_profile_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(incoming_profile.as_str())
                .to_string();
            let profile_or_epoch_changed = (self.state_epoch != 0
                && h.state_epoch != self.state_epoch)
                || (self.health.is_some() && incoming_profile != self.active_profile_id);
            if profile_or_epoch_changed {
                self.clear_profile_conversation_state();
            }
            self.active_profile_id = incoming_profile;
            self.active_profile_name = incoming_name;
            self.state_epoch = h.state_epoch;
            self.advance_cursor(h.head_cursor);
        }
        if let Some(ref c) = cluster {
            self.advance_cursor(c.head_cursor);
        }
        if health.is_some() {
            self.health = health;
        }
        if cluster.is_some() {
            self.cluster = cluster;
        }
    }

    pub fn apply_timeline_page(&mut self, page: ChatTimelinePage, is_older_page: bool) {
        if !is_older_page {
            // Fresh hydration replaces stale durable timeline entries from any prior profile/epoch.
            self.messages_by_id.retain(|_, m| {
                m.seq == 0
                    && matches!(
                        m.delivery_state,
                        MobileDeliveryState::Sending | MobileDeliveryState::Failed { .. }
                    )
            });
            self.head_cursor = page.head_cursor;
            self.last_durable_seq = page.head_cursor.seq;
            self.oldest_seq = page.oldest_seq;
        } else {
            self.advance_cursor(page.head_cursor);
            if let Some(oldest) = page.oldest_seq {
                self.oldest_seq = Some(match self.oldest_seq {
                    Some(prev) => prev.min(oldest),
                    None => oldest,
                });
            }
        }
        self.has_more_history = page.has_more;
        for entry in page.entries {
            self.upsert_timeline_entry(entry);
        }
        self.is_loading_history = false;
    }

    pub fn set_pending_replies(&mut self, items: Vec<PendingReplyItem>) {
        self.pending_replies.clear();
        for item in items {
            if !item.resolved {
                self.pending_replies
                    .insert(item.message_id.clone(), map_pending_reply(item));
            }
        }
    }

    pub fn resolve_pending_local(&mut self, message_id: &str) {
        self.pending_replies.remove(message_id);
        if let Some(ref mut inbox) = self.execution_inbox {
            let key = format!("pending_reply:{message_id}");
            let before = inbox.entries.len();
            inbox.entries.retain(|e| e.id != key);
            if inbox.entries.len() != before {
                inbox.total_count = inbox.entries.len() as u32;
                inbox.critical_count = inbox
                    .entries
                    .iter()
                    .filter(|e| e.severity == "critical" || e.severity == "high")
                    .count() as u32;
            }
        }
    }

    pub fn set_execution_inbox(&mut self, dto: ExecutionInboxDto) {
        self.execution_inbox = Some(map_execution_inbox(dto, &self.pending_replies));
    }

    pub fn remove_inbox_entry_local(&mut self, entry_id: &str) {
        if let Some(ref mut inbox) = self.execution_inbox {
            let before = inbox.entries.len();
            inbox.entries.retain(|e| e.id != entry_id);
            if inbox.entries.len() != before {
                inbox.total_count = inbox.entries.len() as u32;
                inbox.critical_count = inbox
                    .entries
                    .iter()
                    .filter(|e| e.severity == "critical" || e.severity == "high")
                    .count() as u32;
            }
        }
    }

    pub fn set_push_status(
        &mut self,
        apns: ApnsStatusDto,
        current_device: Option<DevicePushRegistrationDto>,
    ) {
        self.push_status = Some(map_push_status(apns, current_device));
    }

    pub fn apply_push_registration(&mut self, reg: DevicePushRegistrationDto) {
        let base_apns_configured = self
            .push_status
            .as_ref()
            .map(|s| s.apns_configured)
            .unwrap_or(false);
        self.push_status = Some(MobilePushStatus {
            apns_configured: base_apns_configured,
            apns_environment: reg.environment.as_str().to_string(),
            bundle_id: reg.bundle_id,
            registered_on_daemon: !reg.invalidated,
            token_suffix: Some(reg.token_suffix),
            last_pushed_at_epoch_ms: reg.last_pushed_at.map(|t| t.timestamp_millis()),
            last_error: reg.last_error,
            preferences: map_push_prefs_to_mobile(&reg.preferences),
        });
    }

    pub fn apply_question_prompt_update(
        &mut self,
        destination: &str,
        prompt: &QuestionPromptDto,
    ) -> bool {
        if !destination.is_empty() && destination != self.destination {
            return false;
        }
        let mapped = map_question_prompt(prompt);
        let mut changed = false;
        for msg in self.messages_by_id.values_mut() {
            for existing in &mut msg.question_prompts {
                if existing.prompt_id == mapped.prompt_id {
                    *existing = mapped.clone();
                    changed = true;
                }
            }
        }
        if !prompt.status.is_open() {
            let before = self.pending_replies.len();
            self.pending_replies.retain(|_, item| {
                item.question_prompt
                    .as_ref()
                    .is_none_or(|qp| qp.prompt_id != mapped.prompt_id)
            });
            if self.pending_replies.len() != before {
                changed = true;
            }
        } else {
            for item in self.pending_replies.values_mut() {
                if item
                    .question_prompt
                    .as_ref()
                    .is_some_and(|qp| qp.prompt_id == mapped.prompt_id)
                {
                    item.question_prompt = Some(mapped.clone());
                    changed = true;
                }
            }
        }
        changed
    }

    pub fn begin_optimistic_send(&mut self, content: String) -> (String, String) {
        let local_id = format!("local-{}", &Uuid::new_v4().simple().to_string()[..12]);
        let idem = format!("mob-{}", Uuid::new_v4());
        let msg = MobileChatMessage {
            id: local_id.clone(),
            seq: 0,
            sender_kind: MobileSenderKind::User,
            sender_label: self
                .device_label
                .clone()
                .unwrap_or_else(|| "You".to_string()),
            content,
            project_id: None,
            lane: None,
            receipts: Vec::new(),
            question_prompts: Vec::new(),
            artifact_galleries: Vec::new(),
            requires_reply: false,
            delivery_state: MobileDeliveryState::Sending,
            idempotency_key: Some(idem.clone()),
            processing_error: None,
            failed_stage: None,
            actionable_hint: None,
            retryable: false,
            created_at_epoch_ms: Utc::now().timestamp_millis(),
        };
        self.idempotency_to_id.insert(idem.clone(), local_id.clone());
        self.messages_by_id.insert(local_id.clone(), msg);
        (local_id, idem)
    }

    pub fn mark_send_accepted(
        &mut self,
        local_id: &str,
        idem: &str,
        message_id: String,
        cursor: EventCursor,
    ) {
        self.advance_cursor(cursor);
        let existing_canonical = self.messages_by_id.get_mut(&message_id);
        if let Some(canon) = existing_canonical {
            canon.seq = canon.seq.max(cursor.seq);
            canon.delivery_state = MobileDeliveryState::Sent;
            if local_id != message_id {
                self.messages_by_id.remove(local_id);
            }
            self.idempotency_to_id.insert(idem.to_string(), message_id);
            return;
        }
        if let Some(mut local) = self.messages_by_id.remove(local_id) {
            local.id = message_id.clone();
            local.seq = cursor.seq;
            local.delivery_state = MobileDeliveryState::Sent;
            self.messages_by_id.insert(message_id.clone(), local);
            self.idempotency_to_id.insert(idem.to_string(), message_id);
        }
    }

    pub fn mark_send_failed(&mut self, local_id: &str, reason: String) {
        if let Some(msg) = self.messages_by_id.get_mut(local_id)
            && matches!(msg.delivery_state, MobileDeliveryState::Sending)
        {
            msg.delivery_state = MobileDeliveryState::Failed { reason };
        }
    }

    pub fn prepare_retry(&mut self, local_id: &str) -> Option<(String, String, String)> {
        let msg = self.messages_by_id.get_mut(local_id)?;
        if !matches!(msg.delivery_state, MobileDeliveryState::Failed { .. }) {
            return None;
        }
        let idem = msg
            .idempotency_key
            .clone()
            .unwrap_or_else(|| format!("mob-{}", Uuid::new_v4()));
        msg.idempotency_key = Some(idem.clone());
        msg.delivery_state = MobileDeliveryState::Sending;
        self.idempotency_to_id
            .insert(idem.clone(), local_id.to_string());
        Some((local_id.to_string(), idem, msg.content.clone()))
    }

    /// Apply one live or replayed daemon event envelope. Returns `true` if the snapshot changed.
    pub fn apply_event(&mut self, env: &DaemonEventEnvelope) -> bool {
        if env.event.is_durable() {
            self.advance_cursor(env.cursor);
        }
        match &env.event {
            DaemonEvent::UserMessageAccepted {
                message_id,
                sender,
                destination,
                content,
                idempotency_key,
                ..
            } => {
                if destination != &self.destination {
                    return false;
                }
                if let Some(idem) = idempotency_key.as_deref()
                    && let Some(prev_id) = self.idempotency_to_id.insert(idem.to_string(), message_id.clone())
                    && prev_id != *message_id
                {
                    self.messages_by_id.remove(&prev_id);
                }
                let sender_kind = parse_sender_kind(sender);
                let msg = MobileChatMessage {
                    id: message_id.clone(),
                    seq: env.cursor.seq,
                    sender_kind,
                    sender_label: sender.clone(),
                    content: content.clone(),
                    project_id: None,
                    lane: None,
                    receipts: Vec::new(),
                    question_prompts: Vec::new(),
                    artifact_galleries: Vec::new(),
                    requires_reply: false,
                    delivery_state: MobileDeliveryState::Sent,
                    idempotency_key: idempotency_key.clone(),
                    processing_error: None,
                    failed_stage: None,
                    actionable_hint: None,
                    retryable: false,
                    created_at_epoch_ms: env.timestamp.timestamp_millis(),
                };
                self.messages_by_id.insert(message_id.clone(), msg);
                self.update_oldest_seq(env.cursor.seq);
                true
            }
            DaemonEvent::OutboundDelivered {
                message_id,
                destination,
                project_id,
                lane,
                content,
                widgets,
                items,
                requires_reply,
                ..
            } => {
                if destination != &self.destination {
                    return false;
                }
                let (receipts, question_prompts, artifact_galleries) = split_widgets(widgets);
                let primary_prompt = question_prompts.first().cloned();
                let msg = MobileChatMessage {
                    id: message_id.clone(),
                    seq: env.cursor.seq,
                    sender_kind: MobileSenderKind::Assistant,
                    sender_label: "assistant".to_string(),
                    content: content.clone(),
                    project_id: project_id.clone(),
                    lane: Some(lane.clone()),
                    receipts,
                    question_prompts,
                    artifact_galleries,
                    requires_reply: *requires_reply,
                    delivery_state: MobileDeliveryState::Sent,
                    idempotency_key: None,
                    processing_error: None,
                    failed_stage: None,
                    actionable_hint: None,
                    retryable: false,
                    created_at_epoch_ms: env.timestamp.timestamp_millis(),
                };
                self.messages_by_id.insert(message_id.clone(), msg);
                self.update_oldest_seq(env.cursor.seq);
                self.activity = MobileChatActivity::Idle;

                if *requires_reply {
                    let primary = items
                        .iter()
                        .find(|i| i.requires_reply)
                        .or_else(|| items.first());
                    let pending = MobilePendingReply {
                        message_id: message_id.clone(),
                        seq: env.cursor.seq,
                        project_id: project_id.clone(),
                        kind: primary
                            .map(|i| i.kind.clone())
                            .unwrap_or_else(|| "question".to_string()),
                        title: primary
                            .and_then(|i| i.title.clone())
                            .or_else(|| primary_prompt.as_ref().map(|q| q.title.clone())),
                        content: content.clone(),
                        question: primary.and_then(|i| i.question.clone()).or_else(|| {
                            primary_prompt
                                .as_ref()
                                .and_then(|q| q.questions.first().map(|sq| sq.question.clone()))
                        }),
                        choices: primary
                            .map(|i| i.choices.clone())
                            .filter(|c| !c.is_empty())
                            .unwrap_or_else(|| {
                                primary_prompt
                                    .as_ref()
                                    .and_then(|q| q.questions.first())
                                    .map(|sq| sq.options.iter().map(|o| o.label.clone()).collect())
                                    .unwrap_or_default()
                            }),
                        question_prompt: primary_prompt,
                        created_at_epoch_ms: env.timestamp.timestamp_millis(),
                    };
                    self.pending_replies.insert(message_id.clone(), pending);
                }
                true
            }
            DaemonEvent::ChatActivityChanged {
                destination,
                activity,
                ..
            } => {
                if destination != &self.destination {
                    return false;
                }
                let mapped = map_activity(activity);
                if self.activity != mapped {
                    self.activity = mapped;
                    true
                } else {
                    false
                }
            }
            DaemonEvent::PendingReplyResolved {
                message_id,
                destination,
                ..
            } => {
                if destination != &self.destination {
                    return false;
                }
                self.pending_replies.remove(message_id).is_some()
            }
            DaemonEvent::QuestionPromptUpdated {
                destination,
                prompt,
            } => self.apply_question_prompt_update(destination, prompt),
            DaemonEvent::LeadershipChanged {
                term,
                role,
                leader_id,
                leader_addr,
            } => {
                if let Some(ref mut cluster) = self.cluster {
                    cluster.term = *term;
                    cluster.role = role.clone();
                    cluster.leader_id = leader_id.clone();
                    cluster.leader_addr = leader_addr.clone();
                }
                if let Some(ref mut health) = self.health {
                    health.role = role.clone();
                }
                true
            }
            DaemonEvent::PeerStatusChanged { peer } => {
                if let Some(ref mut cluster) = self.cluster {
                    if let Some(existing) = cluster
                        .peers
                        .iter_mut()
                        .find(|p| p.node_id == peer.node_id)
                    {
                        *existing = peer.clone();
                    } else {
                        cluster.peers.push(peer.clone());
                    }
                    true
                } else {
                    false
                }
            }
            DaemonEvent::MessageProcessingFailed {
                message_ids,
                destination,
                stage,
                error,
                actionable_hint,
                retryable,
                ..
            } => {
                if destination != &self.destination {
                    return false;
                }
                self.activity = MobileChatActivity::Idle;
                let stage_str = stage.as_str().to_string();
                let mut attached = false;
                for mid in message_ids {
                    if let Some(msg) = self.messages_by_id.get_mut(mid) {
                        msg.processing_error = Some(error.clone());
                        msg.failed_stage = Some(stage_str.clone());
                        msg.actionable_hint = Some(actionable_hint.clone());
                        msg.retryable = *retryable;
                        attached = true;
                    }
                }
                // Never fall back to attaching empty/unmatched failures onto an unrelated user
                // message; only surface a banner error if real user message_ids weren't loaded yet.
                if !attached && !message_ids.is_empty() {
                    self.last_error = Some(format!("[{stage_str}] {error} — {actionable_hint}"));
                }
                true
            }
            DaemonEvent::MessageProcessingRetrying {
                message_id,
                destination,
                ..
            } => {
                if destination != &self.destination {
                    return false;
                }
                self.mark_processing_retrying(message_id);
                true
            }
            DaemonEvent::RuntimeStateLoaded {
                active_profile_id,
                active_profile_name,
                state_epoch,
                ..
            } => {
                self.clear_profile_conversation_state();
                self.active_profile_id = if active_profile_id.trim().is_empty() {
                    "main".to_string()
                } else {
                    active_profile_id.clone()
                };
                self.active_profile_name = if active_profile_name.trim().is_empty() {
                    self.active_profile_id.clone()
                } else {
                    active_profile_name.clone()
                };
                self.state_epoch = *state_epoch;
                true
            }
            DaemonEvent::RuntimeReset => {
                self.clear_profile_conversation_state();
                true
            }
            _ => false,
        }
    }

    pub fn snapshot(&self) -> MobileChatSnapshot {
        let mut messages: Vec<MobileChatMessage> = self.messages_by_id.values().cloned().collect();
        messages.sort_by(|a, b| {
            let a_key = if a.seq > 0 { a.seq } else { u64::MAX };
            let b_key = if b.seq > 0 { b.seq } else { u64::MAX };
            a_key
                .cmp(&b_key)
                .then_with(|| a.created_at_epoch_ms.cmp(&b.created_at_epoch_ms))
                .then_with(|| a.id.cmp(&b.id))
        });

        let mut pending: Vec<MobilePendingReply> = self.pending_replies.values().cloned().collect();
        pending.sort_by(|a, b| {
            a.seq
                .cmp(&b.seq)
                .then_with(|| a.created_at_epoch_ms.cmp(&b.created_at_epoch_ms))
        });

        MobileChatSnapshot {
            connection_phase: self.connection_phase,
            server_url: self.server_url.clone(),
            destination: self.destination.clone(),
            device_label: self.device_label.clone(),
            active_profile_id: self.active_profile_id.clone(),
            active_profile_name: self.active_profile_name.clone(),
            state_epoch: self.state_epoch,
            draft_text: self.current_draft(),
            cluster: self.build_cluster_summary(),
            available_workers: self.build_available_workers(),
            selected_worker: self.selected_worker.clone(),
            activity: self.activity.clone(),
            sync_progress: self.sync_progress.clone(),
            messages,
            pending_replies: pending,
            execution_inbox: self.execution_inbox.clone(),
            push_status: self.push_status.clone(),
            has_more_history: self.has_more_history,
            is_loading_history: self.is_loading_history,
            last_error: self.last_error.clone(),
        }
    }

    fn build_available_workers(&self) -> Vec<MobileWorkerHost> {
        let mut out = Vec::new();
        if let Some(ref c) = self.cluster {
            out.push(MobileWorkerHost {
                node_id: c.self_node.node_id.to_string(),
                label: c.self_node.label.clone(),
                role: c.role.as_str().to_string(),
                online: true,
                is_self: true,
                os: c.self_platform.os.clone(),
                environment: c.self_platform.environment.clone(),
                capabilities: c.self_platform.capabilities.clone(),
                platform_badge: c.self_platform.short_badge(),
                harnesses: c.self_harnesses.clone(),
            });
            for p in &c.peers {
                if p.node_id == c.self_node.node_id {
                    continue;
                }
                out.push(MobileWorkerHost {
                    node_id: p.node_id.to_string(),
                    label: p.label.clone(),
                    role: p.role.clone(),
                    online: p.online,
                    is_self: false,
                    os: p.platform.os.clone(),
                    environment: p.platform.environment.clone(),
                    capabilities: p.platform.capabilities.clone(),
                    platform_badge: p.platform.short_badge(),
                    harnesses: p.harnesses.clone(),
                });
            }
        } else if let Some(ref h) = self.health {
            out.push(MobileWorkerHost {
                node_id: h.node.node_id.to_string(),
                label: h.node.label.clone(),
                role: h.role.as_str().to_string(),
                online: true,
                is_self: true,
                os: h.platform.os.clone(),
                environment: h.platform.environment.clone(),
                capabilities: h.platform.capabilities.clone(),
                platform_badge: h.platform.short_badge(),
                harnesses: Vec::new(),
            });
        }
        out.sort_by(|a, b| {
            b.online
                .cmp(&a.online)
                .then_with(|| a.label.cmp(&b.label))
        });
        out
    }

    fn upsert_timeline_entry(&mut self, entry: ChatTimelineEntry) {
        let (receipts, question_prompts, artifact_galleries) = split_widgets(&entry.widgets);
        let msg = MobileChatMessage {
            id: entry.message_id.clone(),
            seq: entry.seq,
            sender_kind: parse_sender_kind(&entry.sender),
            sender_label: entry.sender,
            content: entry.content,
            project_id: entry.project_id,
            lane: entry.lane,
            receipts,
            question_prompts,
            artifact_galleries,
            requires_reply: entry.requires_reply,
            delivery_state: MobileDeliveryState::Sent,
            idempotency_key: None,
            processing_error: None,
            failed_stage: None,
            actionable_hint: None,
            retryable: false,
            created_at_epoch_ms: entry.created_at.timestamp_millis(),
        };
        self.messages_by_id.insert(entry.message_id, msg);
    }

    fn advance_cursor(&mut self, cursor: EventCursor) {
        if cursor.term > self.head_cursor.term
            || (cursor.term == self.head_cursor.term && cursor.seq > self.head_cursor.seq)
            || cursor.seq > self.head_cursor.seq
        {
            self.head_cursor = EventCursor::new(
                self.head_cursor.term.max(cursor.term),
                self.head_cursor.seq.max(cursor.seq),
            );
        }
    }

    fn update_oldest_seq(&mut self, seq: u64) {
        if seq == 0 {
            return;
        }
        self.oldest_seq = Some(match self.oldest_seq {
            Some(prev) => prev.min(seq),
            None => seq,
        });
    }

    fn build_cluster_summary(&self) -> Option<MobileClusterSummary> {
        let health = self.health.as_ref();
        let cluster = self.cluster.as_ref();
        if health.is_none() && cluster.is_none() {
            return None;
        }

        let node = cluster
            .map(|c| &c.self_node)
            .or_else(|| health.map(|h| &h.node))?;
        let role = cluster
            .map(|c| &c.role)
            .or_else(|| health.map(|h| &h.role))?;

        let (leader_id, leader_addr, role_leader_label) = match role {
            NodeRole::Leader { .. } => (Some(node.node_id.to_string()), None, Some(node.label.clone())),
            NodeRole::Follower {
                leader_id,
                leader_label,
                leader_addr,
                ..
            } => (
                Some(leader_id.to_string()),
                leader_addr.clone(),
                (!leader_label.trim().is_empty()).then(|| leader_label.clone()),
            ),
            NodeRole::Electing { .. } => (None, None, None),
        };
        let (leader_id, leader_addr) = match cluster {
            Some(c) => (
                c.leader_id.as_ref().map(|id| id.to_string()).or(leader_id),
                c.leader_addr.clone().or(leader_addr),
            ),
            None => (leader_id, leader_addr),
        };

        let leader_label = if role.is_leader() {
            Some(node.label.clone())
        } else if let Some(lbl) = role_leader_label {
            Some(lbl)
        } else if let Some(c) = cluster {
            leader_id
                .as_deref()
                .and_then(|lid| c.peers.iter().find(|p| p.node_id.as_str() == lid))
                .map(|p| p.label.clone())
                .or_else(|| {
                    leader_addr
                        .as_deref()
                        .and_then(|addr| {
                            c.peers.iter().find(|p| {
                                p.advertise_addr.trim_end_matches('/')
                                    == addr.trim_end_matches('/')
                            })
                        })
                        .map(|p| p.label.clone())
                })
                .or_else(|| leader_id.clone())
        } else {
            leader_id.clone()
        };

        let online_peer_count = cluster
            .map(|c| c.peers.iter().filter(|p| p.online).count() as u32)
            .unwrap_or(0);

        Some(MobileClusterSummary {
            target_url: self.server_url.clone(),
            node_id: node.node_id.to_string(),
            node_label: node.label.clone(),
            role: role.as_str().to_string(),
            term: cluster.map(|c| c.term).unwrap_or_else(|| role.term()),
            leader_id,
            leader_label,
            leader_addr,
            head_seq: self.head_cursor.seq,
            llm_provider: health.map(|h| h.llm_provider.clone()).unwrap_or_default(),
            llm_model: health.map(|h| h.llm_model.clone()).unwrap_or_default(),
            llm_configured: health.map(|h| h.llm_configured).unwrap_or(false),
            mesh_provider: health
                .map(|h| h.mesh_provider.clone())
                .or_else(|| cluster.map(|c| c.mesh.provider.to_string()))
                .unwrap_or_default(),
            mesh_online: health
                .map(|h| h.mesh_online)
                .or_else(|| cluster.map(|c| c.mesh.online))
                .unwrap_or(false),
            online_peer_count,
        })
    }
}

fn parse_sender_kind(sender: &str) -> MobileSenderKind {
    match sender.trim().to_ascii_lowercase().as_str() {
        "assistant" => MobileSenderKind::Assistant,
        "system" => MobileSenderKind::System,
        _ => MobileSenderKind::User,
    }
}

fn split_widgets(
    widgets: &[ChatWidgetDto],
) -> (
    Vec<MobileQueueReceipt>,
    Vec<MobileQuestionPrompt>,
    Vec<MobileArtifactGallery>,
) {
    let mut receipts = Vec::new();
    let mut prompts = Vec::new();
    let mut galleries = Vec::new();
    for widget in widgets {
        match widget {
            ChatWidgetDto::QueueReceipt(r) => receipts.push(MobileQueueReceipt {
                receipt_key: r.receipt_key.clone(),
                supersedes_key: r.supersedes_key.clone(),
                project_id: r.project_id.clone(),
                project_name: r.project_name.clone(),
                goal: r.goal.clone(),
                understood: r.understood.clone(),
                status: r.status.clone(),
                next_step: r.next_step.clone(),
                stack_revision: r.stack_revision,
                items: r
                    .items
                    .iter()
                    .map(|it| MobileReceiptItem {
                        title: it.title.clone(),
                        status: it.status.clone(),
                    })
                    .collect(),
            }),
            ChatWidgetDto::GoalDispatchNotice(n) => receipts.push(MobileQueueReceipt {
                receipt_key: format!("goal-dispatch:{}", n.dispatch_id),
                supersedes_key: None,
                project_id: n.project_id.clone(),
                project_name: format!("Goal Director · {}", n.goal_title),
                goal: n.title.clone(),
                understood: n.rationale.clone(),
                status: n.status.as_str().to_string(),
                next_step: Some(format!(
                    "{} -> {} · reply \"stop\" to veto",
                    n.provider, n.required_harness
                )),
                stack_revision: 0,
                items: Vec::new(),
            }),
            ChatWidgetDto::QuestionPrompt(p) => prompts.push(map_question_prompt(p)),
            ChatWidgetDto::ArtifactGallery(g) => galleries.push(MobileArtifactGallery {
                project_id: g.project_id.clone(),
                title: g.title.clone(),
                summary: g.summary.clone(),
                artifacts: g
                    .artifacts
                    .iter()
                    .map(|a| MobileArtifactItem {
                        artifact_id: a.artifact_id.clone(),
                        project_id: a.project_id.clone(),
                        title: a.title.clone(),
                        caption: a.caption.clone(),
                        artifact_kind: a.artifact_kind.clone(),
                        mime_type: a.mime_type.clone(),
                        url: a.url.clone(),
                        size_bytes: a.size_bytes,
                        source_kind: a.source_kind.clone(),
                        retention: a.retention.clone(),
                        expires_at: a.expires_at.clone(),
                        duration_ms: a.duration_ms,
                        viewed_at: a.viewed_at.clone(),
                        view_count: a.view_count,
                    })
                    .collect(),
            }),
        }
    }
    (receipts, prompts, galleries)
}

fn map_question_prompt(p: &QuestionPromptDto) -> MobileQuestionPrompt {
    MobileQuestionPrompt {
        prompt_id: p.prompt_id.clone(),
        source: match p.source {
            QuestionPromptSource::AnvilAgent => "anvil_agent".to_string(),
            QuestionPromptSource::BuilderHarness => "builder_harness".to_string(),
        },
        title: p.title.clone(),
        summary: p.summary.clone(),
        project_id: p.project_id.clone(),
        harness: p.harness.clone(),
        worker_id: p.worker_id.clone(),
        thread_id: p.thread_id.clone(),
        destination: p.destination.clone(),
        questions: p
            .questions
            .iter()
            .map(|q| MobileStructuredQuestion {
                id: q.id.clone(),
                header: q.header.clone(),
                question: q.question.clone(),
                options: q
                    .options
                    .iter()
                    .map(|o| MobileQuestionOption {
                        label: o.label.clone(),
                        description: o.description.clone(),
                        recommended: o.recommended,
                    })
                    .collect(),
                multi_select: q.multi_select,
                allow_other: q.allow_other,
                is_secret: q.is_secret,
            })
            .collect(),
        status: p.status.as_str().to_string(),
        answers: p
            .answers
            .iter()
            .map(|a| MobileQuestionAnswer {
                question_id: a.question_id.clone(),
                selected: a.selected.clone(),
                other_text: a.other_text.clone(),
            })
            .collect(),
        resolved_by: p.resolved_by.clone(),
        created_at_epoch_ms: p.created_at.timestamp_millis(),
        resolved_at_epoch_ms: p.resolved_at.map(|t| t.timestamp_millis()),
        product_spec_change: p.product_spec_change.as_ref().map(map_product_spec_change),
    }
}

fn map_activity(activity: &ChatActivityState) -> MobileChatActivity {
    match activity {
        ChatActivityState::Idle => MobileChatActivity::Idle,
        ChatActivityState::Buffering { count } => MobileChatActivity::Buffering {
            count: (*count).min(u32::MAX as usize) as u32,
        },
        ChatActivityState::Thinking { summary } => MobileChatActivity::Thinking {
            summary: summary.clone(),
        },
        ChatActivityState::Composing => MobileChatActivity::Composing,
        ChatActivityState::Failed { stage, summary, .. } => MobileChatActivity::Failed {
            stage: stage.as_str().to_string(),
            summary: summary.clone(),
        },
    }
}

fn map_pending_reply(item: PendingReplyItem) -> MobilePendingReply {
    MobilePendingReply {
        message_id: item.message_id,
        seq: item.seq,
        project_id: item.project_id,
        kind: item.kind,
        title: item.title,
        content: item.content,
        question: item.question,
        choices: item.choices,
        question_prompt: item.question_prompt.as_ref().map(map_question_prompt),
        created_at_epoch_ms: item.created_at.timestamp_millis(),
    }
}

pub fn is_inbox_affecting_event(ev: &DaemonEvent) -> bool {
    matches!(
        ev,
        DaemonEvent::QuestionPromptUpdated { .. }
            | DaemonEvent::OutboundDelivered {
                requires_reply: true,
                ..
            }
            | DaemonEvent::PendingReplyResolved { .. }
            | DaemonEvent::WorkItemChanged { .. }
            | DaemonEvent::GoalDispatchUpdated { .. }
            | DaemonEvent::WorkspaceSyncConflictDetected { .. }
            | DaemonEvent::BrowserHandoffUpdated { .. }
            | DaemonEvent::InboxStewardConfigUpdated { .. }
            | DaemonEvent::MessageProcessingFailed { .. }
            | DaemonEvent::MessageProcessingRetrying { .. }
            | DaemonEvent::RuntimeStateLoaded { .. }
            | DaemonEvent::RuntimeReset
    )
}

pub fn map_push_prefs_to_mobile(prefs: &PushPreferencesDto) -> MobilePushPreferences {
    MobilePushPreferences {
        enabled: prefs.enabled,
        categories: prefs
            .categories
            .iter()
            .map(|c| c.as_str().to_string())
            .collect(),
        min_severity: prefs.min_severity.as_str().to_string(),
        include_chat_messages: prefs.include_chat_messages,
    }
}

pub fn map_push_prefs_from_mobile(prefs: MobilePushPreferences) -> PushPreferencesDto {
    let categories: Vec<InboxCategory> = prefs
        .categories
        .iter()
        .filter_map(|s| InboxCategory::parse_loose(s))
        .collect();
    PushPreferencesDto {
        enabled: prefs.enabled,
        categories,
        min_severity: anvil_protocol::InboxSeverity::parse_loose(&prefs.min_severity)
            .unwrap_or(anvil_protocol::InboxSeverity::Low),
        include_chat_messages: prefs.include_chat_messages,
    }
}

pub fn map_push_status(
    apns: ApnsStatusDto,
    current_device: Option<DevicePushRegistrationDto>,
) -> MobilePushStatus {
    match current_device {
        Some(dev) => MobilePushStatus {
            apns_configured: apns.configured,
            apns_environment: dev.environment.as_str().to_string(),
            bundle_id: dev.bundle_id,
            registered_on_daemon: !dev.invalidated,
            token_suffix: Some(dev.token_suffix),
            last_pushed_at_epoch_ms: dev.last_pushed_at.map(|t| t.timestamp_millis()),
            last_error: dev.last_error.or(apns.last_delivery_error),
            preferences: map_push_prefs_to_mobile(&dev.preferences),
        },
        None => MobilePushStatus {
            apns_configured: apns.configured,
            apns_environment: apns.default_environment.as_str().to_string(),
            bundle_id: apns.bundle_id,
            registered_on_daemon: false,
            token_suffix: None,
            last_pushed_at_epoch_ms: apns.last_delivery_at.map(|t| t.timestamp_millis()),
            last_error: apns.last_delivery_error,
            preferences: map_push_prefs_to_mobile(&PushPreferencesDto::default()),
        },
    }
}

fn map_execution_inbox(
    dto: ExecutionInboxDto,
    pending_replies: &HashMap<String, MobilePendingReply>,
) -> MobileExecutionInbox {
    let entries = dto
        .entries
        .into_iter()
        .map(|entry| map_inbox_entry(entry, pending_replies))
        .collect();
    let curated_entries = dto
        .curated_entries
        .into_iter()
        .map(|rec| MobileInboxCuratedEntry {
            entry_id: rec.entry_id.clone(),
            decision_kind: rec.decision_kind.as_str().to_string(),
            title: rec.original_title.unwrap_or(rec.entry_id),
            reason: rec.reason,
            law_id: rec.law_id,
        })
        .collect();
    let steward_status = dto.steward_status.map(|st| MobileInboxStewardStatus {
        enabled: st.enabled,
        running: st.running,
        active_model: st.active_model,
        last_summary: st.last_summary,
        active_curations_count: st.active_curations_count as u32,
    });
    MobileExecutionInbox {
        total_count: dto.total_count as u32,
        critical_count: dto.critical_count as u32,
        entries,
        curated_entries,
        steward_status,
        generated_at_epoch_ms: dto.generated_at.timestamp_millis(),
    }
}

fn map_inbox_entry(
    entry: InboxEntryDto,
    pending_replies: &HashMap<String, MobilePendingReply>,
) -> MobileInboxEntry {
    let is_structured_question = entry.category == InboxCategory::QuestionAwaitingAnswer
        && entry.actions.iter().any(|a| a.kind == "answer_question");
    let question_prompt = if is_structured_question {
        synthesize_inbox_question_prompt(&entry, pending_replies)
    } else {
        None
    };
    let pending_reply = if !is_structured_question && entry.id.starts_with("pending_reply:") {
        Some(synthesize_inbox_pending_reply(&entry, pending_replies))
    } else {
        None
    };

    let (discuss_target_entity_id, discuss_target_label, supports_direct_discuss) =
        resolve_inbox_discuss_target(&entry, question_prompt.as_ref());

    let bundle_members = entry
        .metadata
        .get("bundle_members")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .enumerate()
                .map(|(idx, m)| {
                    let id = m
                        .get("id")
                        .and_then(|v| v.as_str())
                        .map(ToString::to_string)
                        .or_else(|| entry.bundled_entry_ids.get(idx).cloned())
                        .unwrap_or_else(|| format!("member-{idx}"));
                    let title = m
                        .get("title")
                        .and_then(|v| v.as_str())
                        .map(ToString::to_string)
                        .unwrap_or_else(|| id.clone());
                    let summary = m
                        .get("summary")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    MobileInboxBundleMember { id, title, summary }
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let can_reopen_work = entry.actions.iter().any(|a| a.kind == "reopen_work");
    let actions = entry
        .actions
        .iter()
        .map(|a| MobileInboxAction {
            kind: a.kind.clone(),
            label: a.label.clone(),
            style: a.style.clone(),
            payload_json: serde_json::to_string(&a.payload).unwrap_or_else(|_| "{}".to_string()),
        })
        .collect();

    let operator_brief = entry.operator_brief.map(|b| MobileInboxOperatorBrief {
        headline: b.headline,
        what_was_done: b.what_was_done,
        why_it_matters: b.why_it_matters,
        results: b.results,
        risks: b.risks,
        attention_level: b.attention_level.as_str().to_string(),
        attention_label: b.attention_level.label().to_string(),
        attention_reason: b.attention_reason,
        whats_next: b.whats_next,
        technical_details: b.technical_details,
        generated_by: b.generated_by,
    });

    MobileInboxEntry {
        id: entry.id,
        category: entry.category.as_str().to_string(),
        category_label: entry.category.short_label().to_string(),
        severity: entry.severity.as_str().to_string(),
        title: entry.title,
        summary: entry.summary,
        detail: entry.detail,
        project_id: entry.project_id,
        work_item_id: entry.work_item_id,
        created_at_epoch_ms: entry.created_at.timestamp_millis(),
        curation_note: entry.curation_note,
        operator_brief,
        bundled_count: entry.bundled_entry_ids.len() as u32,
        superseded_count: entry.superseded_entry_ids.len() as u32,
        bundle_members,
        actions,
        question_prompt,
        pending_reply,
        discuss_target_entity_id,
        discuss_target_label,
        supports_direct_discuss,
        can_reopen_work,
        fingerprint: entry.fingerprint,
    }
}

fn synthesize_inbox_question_prompt(
    entry: &InboxEntryDto,
    pending_replies: &HashMap<String, MobilePendingReply>,
) -> Option<MobileQuestionPrompt> {
    let answer_action = entry.actions.iter().find(|a| a.kind == "answer_question");
    let prompt_id = entry
        .metadata
        .get("prompt_id")
        .and_then(|v| v.as_str())
        .or_else(|| {
            answer_action
                .and_then(|a| a.payload.get("prompt_id"))
                .and_then(|v| v.as_str())
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| entry.id.trim_start_matches("question:").to_string());
    if prompt_id.is_empty() {
        return None;
    }

    if let Some(live) = pending_replies.values().find_map(|pr| {
        pr.question_prompt
            .as_ref()
            .filter(|qp| qp.prompt_id == prompt_id && qp.status == "pending")
            .cloned()
    }) {
        return Some(live);
    }

    let raw_questions = entry
        .metadata
        .get("questions")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let questions: Vec<MobileStructuredQuestion> = if !raw_questions.is_empty() {
        raw_questions
            .iter()
            .enumerate()
            .map(|(idx, q)| {
                let id = q
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| format!("q{}", idx + 1));
                let header = q.get("header").and_then(|v| v.as_str()).map(ToString::to_string);
                let question = q
                    .get("question")
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| entry.summary.clone());
                let options = q
                    .get("options")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|o| {
                                let label = o
                                    .get("label")
                                    .or_else(|| o.get("id"))
                                    .and_then(|v| v.as_str())
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())?
                                    .to_string();
                                Some(MobileQuestionOption {
                                    label,
                                    description: o
                                        .get("description")
                                        .and_then(|v| v.as_str())
                                        .map(ToString::to_string),
                                    recommended: o
                                        .get("recommended")
                                        .and_then(|v| v.as_bool())
                                        .unwrap_or(false),
                                })
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let multi_select = q
                    .get("multi_select")
                    .and_then(|v| v.as_bool())
                    .or_else(|| q.get("allow_multiple").and_then(|v| v.as_bool()))
                    .unwrap_or(false);
                let allow_other = q
                    .get("allow_other")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                let is_secret = q
                    .get("is_secret")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                MobileStructuredQuestion {
                    id,
                    header,
                    question,
                    options,
                    multi_select,
                    allow_other,
                    is_secret,
                }
            })
            .collect()
    } else {
        vec![MobileStructuredQuestion {
            id: "q1".to_string(),
            header: None,
            question: entry.summary.clone(),
            options: Vec::new(),
            multi_select: false,
            allow_other: true,
            is_secret: false,
        }]
    };

    let source = match entry.metadata.get("source").and_then(|v| v.as_str()) {
        Some("builder_harness") => "builder_harness".to_string(),
        _ => "anvil_agent".to_string(),
    };
    let destination = entry
        .metadata
        .get("destination")
        .and_then(|v| v.as_str())
        .or_else(|| {
            answer_action
                .and_then(|a| a.payload.get("destination"))
                .and_then(|v| v.as_str())
        })
        .map(ToString::to_string);

    Some(MobileQuestionPrompt {
        prompt_id,
        source,
        title: entry.title.clone(),
        summary: entry.detail.clone(),
        project_id: entry.project_id.clone(),
        harness: entry
            .metadata
            .get("harness")
            .and_then(|v| v.as_str())
            .map(ToString::to_string),
        worker_id: entry
            .metadata
            .get("worker_id")
            .and_then(|v| v.as_str())
            .map(ToString::to_string),
        thread_id: entry
            .metadata
            .get("thread_id")
            .and_then(|v| v.as_str())
            .map(ToString::to_string),
        destination,
        questions,
        status: "pending".to_string(),
        answers: Vec::new(),
        resolved_by: None,
        created_at_epoch_ms: entry.created_at.timestamp_millis(),
        resolved_at_epoch_ms: None,
        product_spec_change: entry
            .metadata
            .get("product_spec_change")
            .and_then(|v| ProductSpecChangeCardDto::deserialize(v).ok())
            .as_ref()
            .map(map_product_spec_change),
    })
}

fn synthesize_inbox_pending_reply(
    entry: &InboxEntryDto,
    pending_replies: &HashMap<String, MobilePendingReply>,
) -> MobilePendingReply {
    let message_id = entry
        .metadata
        .get("message_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| entry.id.trim_start_matches("pending_reply:").to_string());
    if let Some(matched) = pending_replies.get(&message_id) {
        return matched.clone();
    }
    let choices = entry
        .metadata
        .get("choices")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    MobilePendingReply {
        message_id,
        seq: 0,
        project_id: entry.project_id.clone(),
        kind: entry
            .metadata
            .get("kind")
            .and_then(|v| v.as_str())
            .unwrap_or("clarify")
            .to_string(),
        title: Some(entry.title.clone()),
        content: entry.detail.clone().unwrap_or_else(|| entry.summary.clone()),
        question: entry
            .metadata
            .get("question")
            .and_then(|v| v.as_str())
            .map(ToString::to_string)
            .or_else(|| Some(entry.summary.clone())),
        choices,
        question_prompt: None,
        created_at_epoch_ms: entry.created_at.timestamp_millis(),
    }
}

fn resolve_inbox_discuss_target(
    entry: &InboxEntryDto,
    prompt: Option<&MobileQuestionPrompt>,
) -> (String, String, bool) {
    if let Some(p) = prompt {
        let h = p.harness.as_deref().unwrap_or("").trim().to_ascii_lowercase();
        if p.source == "anvil_agent" {
            if h == "quota_strategist" || h == "quota-strategist" || p.prompt_id.starts_with("qp-qs-") {
                return ("quota_strategist".to_string(), "Quota Strategist".to_string(), true);
            }
            if h == "system_ops" || h == "system-ops" {
                return ("system_ops".to_string(), "System Ops".to_string(), true);
            }
            if h == "goal_director" || h == "goal-director" {
                return ("goal_director".to_string(), "Goal Director".to_string(), true);
            }
            if h == "efficiency_architect" || h == "efficiency-architect" || p.prompt_id.starts_with("qp-eff-") {
                return ("efficiency_architect".to_string(), "Efficiency Architect".to_string(), true);
            }
            if h == "inbox_steward" || h == "inbox-steward" {
                return ("inbox_steward".to_string(), "Inbox Steward".to_string(), true);
            }
        }
        if let Some(pid) = p.project_id.as_deref().filter(|s| !s.is_empty()) {
            return (format!("project_manager:{pid}"), format!("{pid} PM"), true);
        }
        return ("system_ops".to_string(), "System Ops".to_string(), true);
    }

    if entry.category == InboxCategory::DecisionAwaitingApproval {
        return ("goal_director".to_string(), "Goal Director".to_string(), true);
    }
    if entry.category == InboxCategory::AgentWaitingResources && entry.project_id.is_none() {
        return ("quota_strategist".to_string(), "Quota Strategist".to_string(), true);
    }
    if let Some(pid) = entry.project_id.as_deref().filter(|s| !s.is_empty()) {
        return (format!("project_manager:{pid}"), format!("{pid} PM"), true);
    }
    ("system_ops".to_string(), "System Ops".to_string(), true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use anvil_protocol::{
        ChatDeliveryItemDto, ChatReceiptDto, ChatReceiptItemDto, ClientSurface, NodeId,
        SubscriptionTopic,
    };

    #[test]
    fn optimistic_send_reconciles_without_duplicates_regardless_of_order() {
        let mut store = MobileChatStore::new(None);
        let (local_id, idem) = store.begin_optimistic_send("deploy check".to_string());
        let snap1 = store.snapshot();
        assert_eq!(snap1.messages.len(), 1);
        assert_eq!(snap1.messages[0].delivery_state, MobileDeliveryState::Sending);

        // WS echo arrives BEFORE HTTP RPC returns!
        let ws_env = DaemonEventEnvelope {
            cursor: EventCursor::new(1, 10),
            origin_node: NodeId::new("wsl-leader"),
            timestamp: Utc::now(),
            topic: SubscriptionTopic::Chat,
            destination: Some("local_chat".into()),
            event: DaemonEvent::UserMessageAccepted {
                message_id: "msg-10".into(),
                history_seq: 1,
                sender: "user".into(),
                destination: "local_chat".into(),
                content: "deploy check".into(),
                idempotency_key: Some(idem.clone()),
                source_surface: Some(ClientSurface::Mobile),
                bypasses_burst_crate: false,
                reply_context: None,
            },
        };
        assert!(store.apply_event(&ws_env));
        // Now HTTP RPC accept arrives late
        store.mark_send_accepted(&local_id, &idem, "msg-10".into(), EventCursor::new(1, 10));

        let snap2 = store.snapshot();
        assert_eq!(snap2.messages.len(), 1, "must deduplicate optimistic send");
        assert_eq!(snap2.messages[0].id, "msg-10");
        assert_eq!(snap2.messages[0].seq, 10);
        assert_eq!(snap2.messages[0].delivery_state, MobileDeliveryState::Sent);
    }

    #[test]
    fn outbound_delivered_extracts_queue_receipt_and_pending_reply_and_clears_activity() {
        let mut store = MobileChatStore::new(None);
        store.activity = MobileChatActivity::Composing;

        let env = DaemonEventEnvelope {
            cursor: EventCursor::new(2, 15),
            origin_node: NodeId::new("wsl-leader"),
            timestamp: Utc::now(),
            topic: SubscriptionTopic::Chat,
            destination: Some("local_chat".into()),
            event: DaemonEvent::OutboundDelivered {
                delivery_id: "del-1".into(),
                message_id: "msg-15".into(),
                history_seq: 2,
                destination: "local_chat".into(),
                project_id: Some("hazy-trade".into()),
                lane: "project".into(),
                content: "Queued your checks. Should we also restart paper mode?".into(),
                widgets: vec![ChatWidgetDto::QueueReceipt(ChatReceiptDto {
                    receipt_key: "rcpt-1".into(),
                    supersedes_key: None,
                    project_id: "hazy-trade".into(),
                    project_name: "Hazy Trade".into(),
                    goal: "Verify fills".into(),
                    understood: "Check order fills on arch node".into(),
                    status: "in_progress".into(),
                    work_item_ids: vec!["wi-1".into()],
                    active_work_item_id: Some("wi-1".into()),
                    next_step: Some("Report discrepancies".into()),
                    stack_revision: 3,
                    items: vec![
                        ChatReceiptItemDto {
                            title: "Audit fills".into(),
                            status: "in_progress".into(),
                        },
                        ChatReceiptItemDto {
                            title: "Summarize PnL".into(),
                            status: "queued".into(),
                        },
                    ],
                    executing_node: Some("archlinux".into()),
                    project_remaining_active: 1,
                    project_remaining_queued: 1,
                    cluster_remaining_active: 0,
                    cluster_remaining_queued: 0,
                    cluster_active_projects: Vec::new(),
                    warnings: Vec::new(),
                    dependency_issues: Vec::new(),
                    technical_caveats: Vec::new(),
                    files_modified: Vec::new(),
                    verification_evidence: Vec::new(),
                    artifact_paths: Vec::new(),
                })],
                items: vec![ChatDeliveryItemDto {
                    id: "it-1".into(),
                    source: "project:hazy-trade".into(),
                    kind: "question".into(),
                    title: Some("Restart paper mode?".into()),
                    project_id: Some("hazy-trade".into()),
                    lane: "project".into(),
                    requires_reply: true,
                    question: Some("Restart paper trader after audit?".into()),
                    choices: vec!["yes".into(), "no".into()],
                }],
                requires_reply: true,
                composed: true,
                fallback_used: false,
                model: Some("gpt-5".into()),
                input_tokens: 100,
                output_tokens: 50,
                metadata_json: None,
            },
        };

        assert!(store.apply_event(&env));
        let snap = store.snapshot();
        assert_eq!(snap.activity, MobileChatActivity::Idle);
        assert_eq!(snap.messages.len(), 1);
        assert_eq!(snap.messages[0].receipts.len(), 1);
        assert_eq!(snap.messages[0].receipts[0].items.len(), 2);
        assert_eq!(snap.pending_replies.len(), 1);
        assert_eq!(snap.pending_replies[0].choices, vec!["yes", "no"]);

        // Resolving pending reply removes it
        let res_env = DaemonEventEnvelope {
            cursor: EventCursor::new(2, 16),
            origin_node: NodeId::new("wsl-leader"),
            timestamp: Utc::now(),
            topic: SubscriptionTopic::Chat,
            destination: Some("local_chat".into()),
            event: DaemonEvent::PendingReplyResolved {
                message_id: "msg-15".into(),
                destination: "local_chat".into(),
                resolved_by_seq: 16,
            },
        };
        assert!(store.apply_event(&res_env));
        assert!(store.snapshot().pending_replies.is_empty());
    }

    #[test]
    fn empty_message_processing_failed_never_taints_unrelated_user_message() {
        let mut store = MobileChatStore::new(Some("local_chat".into()));
        let user_env = DaemonEventEnvelope {
            cursor: EventCursor::new(1, 1),
            origin_node: NodeId::new("wsl-leader"),
            timestamp: Utc::now(),
            topic: SubscriptionTopic::Chat,
            destination: Some("local_chat".into()),
            event: DaemonEvent::UserMessageAccepted {
                message_id: "msg-user-1".into(),
                history_seq: 1,
                sender: "user".into(),
                destination: "local_chat".into(),
                content: "Discard it after the backup".into(),
                idempotency_key: None,
                source_surface: None,
                bypasses_burst_crate: true,
                reply_context: None,
            },
        };
        assert!(store.apply_event(&user_env));

        let bg_fail = DaemonEventEnvelope {
            cursor: EventCursor::new(1, 2),
            origin_node: NodeId::new("wsl-leader"),
            timestamp: Utc::now(),
            topic: SubscriptionTopic::Chat,
            destination: Some("local_chat".into()),
            event: DaemonEvent::MessageProcessingFailed {
                message_ids: vec![],
                burst_id: Some("burst-bg".into()),
                destination: "local_chat".into(),
                stage: anvil_protocol::ChatProcessingStage::Responder,
                error: "harness runtime error: maximum turns (12) exceeded".into(),
                actionable_hint: "hint".into(),
                retryable: true,
                failed_at: Utc::now(),
            },
        };
        assert!(store.apply_event(&bg_fail));
        let snap = store.snapshot();
        assert_eq!(snap.messages.len(), 1);
        assert!(snap.messages[0].processing_error.is_none());
        assert!(snap.last_error.is_none());
    }

    #[test]
    fn artifact_gallery_widgets_are_preserved_with_read_state() {
        use anvil_protocol::{ArtifactGalleryDto, ArtifactGalleryItemDto};

        let mut store = MobileChatStore::new(Some("local_chat".into()));
        let entry = ChatTimelineEntry {
            seq: 10,
            term: 1,
            message_id: "msg-art-1".into(),
            sender: "assistant".into(),
            destination: "local_chat".into(),
            content: "Here is your walkthrough video.".into(),
            project_id: Some("client-dashboard".into()),
            lane: Some("delivery".into()),
            widgets: vec![ChatWidgetDto::ArtifactGallery(ArtifactGalleryDto {
                project_id: "client-dashboard".into(),
                title: "Client Walkthrough".into(),
                summary: Some("End-to-end flow".into()),
                artifacts: vec![ArtifactGalleryItemDto {
                    artifact_id: "art-abc1234567".into(),
                    project_id: "client-dashboard".into(),
                    title: "Walkthrough MP4".into(),
                    caption: Some("Client view".into()),
                    artifact_kind: "video".into(),
                    mime_type: "video/mp4".into(),
                    url: "/api/artifacts/client-dashboard/art-abc1234567/content".into(),
                    size_bytes: 2_048_000,
                    source_kind: "artifact_producer".into(),
                    retention: "retained".into(),
                    expires_at: None,
                    duration_ms: Some(45_000),
                    viewed_at: Some("2026-12-28T04:10:00Z".into()),
                    view_count: 2,
                }],
            })],
            requires_reply: false,
            kind: None,
            source_surface: None,
            reply_context: None,
            origin_node: NodeId::new("wsl-leader"),
            created_at: Utc::now(),
        };
        store.upsert_timeline_entry(entry);
        let snap = store.snapshot();
        assert_eq!(snap.messages.len(), 1);
        let msg = &snap.messages[0];
        assert!(msg.receipts.is_empty(), "gallery must not be flattened to receipt");
        assert_eq!(msg.artifact_galleries.len(), 1);
        let g = &msg.artifact_galleries[0];
        assert_eq!(g.project_id, "client-dashboard");
        assert_eq!(g.artifacts.len(), 1);
        assert_eq!(g.artifacts[0].artifact_id, "art-abc1234567");
        assert_eq!(g.artifacts[0].viewed_at.as_deref(), Some("2026-12-28T04:10:00Z"));
        assert_eq!(g.artifacts[0].view_count, 2);
    }
}
