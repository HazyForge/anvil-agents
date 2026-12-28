//! Pure, deterministic desktop state reducer (zero network or Tauri runtime coupling).

use std::collections::{BTreeMap, HashMap, HashSet};

use anvil_protocol::{
    BrowserHandoffSessionDto, BrowserHandoffStatus, ChatActivityState, ChatStackSummaryDto,
    ChatTimelineEntry, ChatTimelinePage, ChatWidgetDto, ClientSurface, ClusterResourcesSnapshot,
    ClusterStatus, DaemonEvent, DaemonEventEnvelope, DaemonHealthDto, EventCursor,
    ExecutionInboxDto, GlobalPauseStateDto, GoalDirectorOverviewDto, GoalDispatchStatus, NodeRole, PendingReplyItem,
    PmInboxItemDto, ProfileCatalogDto, ProjectOverviewDto, QuestionPromptDto, ReplyContextDto,
    SubscriptionQuotasSnapshot,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::config::{DesktopConfig, DesktopPreferences, PublicConnectionProfile};

pub const DEFAULT_DESTINATION: &str = "local_chat";
const MAX_OPS_RUNS: usize = 24;
const MAX_OPS_CHUNKS_PER_RUN: usize = 300;
const MAX_RECENT_RUNS: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionPhase {
    Disconnected,
    Connecting,
    Reconnecting,
    Connected,
    AuthFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SenderKind {
    User,
    Assistant,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    Sending,
    Sent,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopChatMessage {
    pub id: String,
    pub seq: u64,
    pub destination: String,
    pub sender_kind: SenderKind,
    pub sender_label: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    #[serde(default)]
    pub widgets: Vec<ChatWidgetDto>,
    #[serde(default)]
    pub requires_reply: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_surface: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_context: Option<ReplyContextDto>,
    pub delivery_state: DeliveryState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processing_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_stage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actionable_hint: Option<String>,
    #[serde(default)]
    pub retryable: bool,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopWorkItem {
    pub project_id: String,
    pub work_item_id: String,
    pub title: String,
    pub status: String,
    pub priority: i32,
    pub summary: String,
    pub stack_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    pub agent_name: String,
    pub origin: String,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopActiveRun {
    pub run_key: String,
    pub project_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    pub worker_id: String,
    pub harness: String,
    pub model: String,
    pub status: String,
    pub is_active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_tool: Option<String>,
    pub summary: String,
    #[serde(default)]
    pub claimed_work_ids: Vec<String>,
    #[serde(default)]
    pub plan_items: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopPmInbox {
    pub project_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<PmInboxItemDto>,
    #[serde(default)]
    pub queued: Vec<PmInboxItemDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpsChunk {
    pub stream: String,
    pub seq: u64,
    pub data: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopOpsRun {
    pub key: String,
    pub exec_id: String,
    pub node_id: String,
    pub node_label: String,
    pub language: String,
    pub caller: String,
    pub code_preview: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub started_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<i64>,
    pub chunks: Vec<OpsChunk>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrayMood {
    Offline,
    Attention,
    Active,
    Online,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttentionSummary {
    pub pending_reply_count: usize,
    pub waiting_handoff_count: usize,
    pub active_run_count: usize,
    pub unread_chat_count: usize,
    pub total_attention_count: usize,
    #[serde(default)]
    pub critical_attention_count: usize,
    pub tray_mood: TrayMood,
    pub status_line: String,
}

/// Native OS notification trigger emitted strictly on live post-replay state transitions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotificationEvent {
    PendingReply {
        message_id: String,
        destination: String,
        project_id: Option<String>,
        title: String,
        body: String,
    },
    BrowserHandoff {
        session_id: String,
        title: String,
        node_label: String,
        reason: String,
    },
    RunFinished {
        run_key: String,
        project_id: String,
        harness: String,
        succeeded: bool,
        summary: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopSnapshot {
    pub connection_phase: ConnectionPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub active_profile_id: String,
    pub profiles: Vec<PublicConnectionProfile>,
    pub preferences: DesktopPreferences,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<DaemonHealthDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster: Option<ClusterStatus>,
    pub active_destination: String,
    pub chats: Vec<ChatStackSummaryDto>,
    pub unread_by_destination: BTreeMap<String, usize>,
    pub messages: Vec<DesktopChatMessage>,
    pub has_more_history: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_seq: Option<u64>,
    pub activity: ChatActivityState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_worker: Option<String>,
    pub pending_replies: Vec<PendingReplyItem>,
    pub browser_handoffs: Vec<BrowserHandoffSessionDto>,
    pub projects: Vec<ProjectOverviewDto>,
    pub work_items_by_project: BTreeMap<String, Vec<DesktopWorkItem>>,
    pub active_runs: Vec<DesktopActiveRun>,
    pub pm_inboxes: BTreeMap<String, DesktopPmInbox>,
    pub ops_runs: Vec<DesktopOpsRun>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_catalog: Option<ProfileCatalogDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quotas: Option<SubscriptionQuotasSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<ClusterResourcesSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goals_overview: Option<GoalDirectorOverviewDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_inbox: Option<ExecutionInboxDto>,
    pub attention: AttentionSummary,
}

#[derive(Debug)]
struct DestinationTimeline {
    messages_by_id: HashMap<String, DesktopChatMessage>,
    idempotency_to_id: HashMap<String, String>,
    has_more_history: bool,
    oldest_seq: Option<u64>,
    activity: ChatActivityState,
}

impl Default for DestinationTimeline {
    fn default() -> Self {
        Self {
            messages_by_id: HashMap::new(),
            idempotency_to_id: HashMap::new(),
            has_more_history: false,
            oldest_seq: None,
            activity: ChatActivityState::Idle,
        }
    }
}

pub struct DesktopStateStore {
    pub config: DesktopConfig,
    pub connection_phase: ConnectionPhase,
    pub last_error: Option<String>,
    pub head_cursor: EventCursor,
    pub replay_complete: bool,
    pub health: Option<DaemonHealthDto>,
    pub cluster: Option<ClusterStatus>,
    pub active_destination: String,
    pub selected_worker: Option<String>,
    chats: Vec<ChatStackSummaryDto>,
    unread_by_destination: BTreeMap<String, usize>,
    timelines: HashMap<String, DestinationTimeline>,
    pending_replies: HashMap<String, PendingReplyItem>,
    browser_handoffs: HashMap<String, BrowserHandoffSessionDto>,
    projects: BTreeMap<String, ProjectOverviewDto>,
    work_items: BTreeMap<String, BTreeMap<String, DesktopWorkItem>>,
    runs: HashMap<String, DesktopActiveRun>,
    pm_inboxes: BTreeMap<String, DesktopPmInbox>,
    ops_runs: Vec<DesktopOpsRun>,
    pub profile_catalog: Option<ProfileCatalogDto>,
    pub quotas: Option<SubscriptionQuotasSnapshot>,
    pub resources: Option<ClusterResourcesSnapshot>,
    pub goals_overview: Option<GoalDirectorOverviewDto>,
    pub execution_inbox: Option<ExecutionInboxDto>,
    notified_keys: HashSet<String>,
}

impl DesktopStateStore {
    pub fn new(config: DesktopConfig) -> Self {
        Self {
            config,
            connection_phase: ConnectionPhase::Disconnected,
            last_error: None,
            head_cursor: EventCursor::ZERO,
            replay_complete: false,
            health: None,
            cluster: None,
            active_destination: DEFAULT_DESTINATION.to_string(),
            selected_worker: None,
            chats: Vec::new(),
            unread_by_destination: BTreeMap::new(),
            timelines: HashMap::new(),
            pending_replies: HashMap::new(),
            browser_handoffs: HashMap::new(),
            projects: BTreeMap::new(),
            work_items: BTreeMap::new(),
            runs: HashMap::new(),
            pm_inboxes: BTreeMap::new(),
            ops_runs: Vec::new(),
            profile_catalog: None,
            quotas: None,
            resources: None,
            goals_overview: None,
            execution_inbox: None,
            notified_keys: HashSet::new(),
        }
    }

    pub fn clear_daemon_session(&mut self) {
        self.head_cursor = EventCursor::ZERO;
        self.replay_complete = false;
        self.health = None;
        self.cluster = None;
        self.active_destination = DEFAULT_DESTINATION.to_string();
        self.selected_worker = None;
        self.chats.clear();
        self.unread_by_destination.clear();
        self.timelines.clear();
        self.pending_replies.clear();
        self.browser_handoffs.clear();
        self.projects.clear();
        self.work_items.clear();
        self.runs.clear();
        self.pm_inboxes.clear();
        self.ops_runs.clear();
        self.profile_catalog = None;
        self.quotas = None;
        self.resources = None;
        self.goals_overview = None;
        self.execution_inbox = None;
        self.notified_keys.clear();
    }

    pub fn set_phase(&mut self, phase: ConnectionPhase, error: Option<String>) {
        self.connection_phase = phase;
        self.last_error = error;
    }

    pub fn set_active_destination(&mut self, destination: String) {
        let dest = destination.trim();
        if dest.is_empty() {
            return;
        }
        self.active_destination = dest.to_string();
        self.unread_by_destination.remove(dest);
    }

    pub fn should_prefetch_timeline_before_switch(&self, destination: &str) -> bool {
        let dest = destination.trim();
        if dest.is_empty() {
            return false;
        }
        let has_cached = self
            .timelines
            .get(dest)
            .is_some_and(|tl| !tl.messages_by_id.is_empty());
        if has_cached {
            return false;
        }
        self.chats
            .iter()
            .find(|c| c.destination == dest)
            .is_some_and(|c| c.message_count > 0)
    }

    pub fn set_selected_worker(&mut self, worker: Option<String>) {
        self.selected_worker = worker
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
            .map(ToString::to_string);
    }

    pub fn mark_replay_complete(&mut self, head_cursor: EventCursor) {
        self.advance_cursor(head_cursor);
        self.replay_complete = true;
    }

    pub fn set_health_and_cluster(
        &mut self,
        health: Option<DaemonHealthDto>,
        cluster: Option<ClusterStatus>,
    ) {
        if let Some(ref h) = health {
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

    /// Adopt daemon-wide Pause All state carried on the health record.
    pub fn set_global_pause(&mut self, state: GlobalPauseStateDto) {
        if let Some(ref mut h) = self.health {
            h.global_paused = state.global_paused;
            h.global_pause = Some(state);
        }
    }

    pub fn set_chats(&mut self, mut chats: Vec<ChatStackSummaryDto>) {
        chats.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        self.chats = chats;
        if !self.chats.is_empty()
            && !self
                .chats
                .iter()
                .any(|c| c.destination == self.active_destination)
            && self.active_destination != DEFAULT_DESTINATION
        {
            self.active_destination = self.chats[0].destination.clone();
        }
    }

    pub fn upsert_chat_summary(&mut self, chat: ChatStackSummaryDto) {
        if let Some(existing) = self
            .chats
            .iter_mut()
            .find(|c| c.destination == chat.destination)
        {
            *existing = chat;
        } else {
            self.chats.push(chat);
        }
        self.chats.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    }

    pub fn apply_timeline_page(&mut self, page: ChatTimelinePage) {
        self.advance_cursor(page.head_cursor);
        let dest = if page.destination.trim().is_empty() {
            DEFAULT_DESTINATION.to_string()
        } else {
            page.destination.clone()
        };
        let tl = self.timelines.entry(dest).or_default();
        tl.has_more_history = page.has_more;
        if let Some(oldest) = page.oldest_seq {
            tl.oldest_seq = Some(match tl.oldest_seq {
                Some(prev) => prev.min(oldest),
                None => oldest,
            });
        }
        for entry in page.entries {
            upsert_timeline_entry(tl, entry);
        }
    }

    pub fn set_pending_replies(&mut self, items: Vec<PendingReplyItem>) {
        self.pending_replies.clear();
        for item in items {
            if !item.resolved {
                self.notified_keys
                    .insert(format!("pending:{}", item.message_id));
                self.pending_replies.insert(item.message_id.clone(), item);
            }
        }
    }

    pub fn resolve_pending_local(&mut self, message_id: &str) {
        self.pending_replies.remove(message_id);
    }

    pub fn apply_question_prompt_update(&mut self, destination: &str, prompt: QuestionPromptDto) {
        let prompt_id = prompt.prompt_id.clone();
        let mut updated_any = false;
        if let Some(tl) = self.timelines.get_mut(destination) {
            for msg in tl.messages_by_id.values_mut() {
                for w in &mut msg.widgets {
                    if let ChatWidgetDto::QuestionPrompt(existing) = w
                        && existing.prompt_id == prompt_id
                    {
                        *existing = prompt.clone();
                        updated_any = true;
                    }
                }
            }
        }
        if !updated_any {
            for tl in self.timelines.values_mut() {
                for msg in tl.messages_by_id.values_mut() {
                    for w in &mut msg.widgets {
                        if let ChatWidgetDto::QuestionPrompt(existing) = w
                            && existing.prompt_id == prompt_id
                        {
                            *existing = prompt.clone();
                        }
                    }
                }
            }
        }
        if !prompt.status.is_open() {
            self.pending_replies.retain(|_, item| {
                item.question_prompt
                    .as_ref()
                    .is_none_or(|qp| qp.prompt_id != prompt_id)
            });
        } else {
            for item in self.pending_replies.values_mut() {
                if item
                    .question_prompt
                    .as_ref()
                    .is_some_and(|qp| qp.prompt_id == prompt_id)
                {
                    item.question_prompt = Some(prompt.clone());
                }
            }
        }
    }

    pub fn set_projects(&mut self, projects: Vec<ProjectOverviewDto>) {
        self.projects.clear();
        for p in projects {
            self.projects.insert(p.project_id.clone(), p);
        }
    }

    pub fn set_browser_handoffs(&mut self, sessions: Vec<BrowserHandoffSessionDto>) {
        self.browser_handoffs.clear();
        for s in sessions {
            if s.status == BrowserHandoffStatus::WaitingForUser {
                self.notified_keys
                    .insert(format!("handoff:{}", s.session_id));
            }
            self.browser_handoffs.insert(s.session_id.clone(), s);
        }
    }

    pub fn upsert_browser_handoff(&mut self, session: BrowserHandoffSessionDto) {
        self.browser_handoffs
            .insert(session.session_id.clone(), session);
    }

    pub fn remove_browser_handoff(&mut self, session_id: &str) -> bool {
        self.browser_handoffs.remove(session_id).is_some()
    }

    pub fn begin_optimistic_send(
        &mut self,
        destination: &str,
        content: String,
        reply_context: Option<ReplyContextDto>,
    ) -> (String, String) {
        let local_id = format!("local-{}", &Uuid::new_v4().simple().to_string()[..12]);
        let idem = format!("desk-{}", Uuid::new_v4());
        let label = self
            .config
            .active_profile()
            .and_then(|p| p.device_label.clone())
            .unwrap_or_else(|| "You".to_string());
        let project_id = reply_context.as_ref().and_then(|rc| rc.project_id.clone());
        let msg = DesktopChatMessage {
            id: local_id.clone(),
            seq: 0,
            destination: destination.to_string(),
            sender_kind: SenderKind::User,
            sender_label: label,
            content,
            project_id,
            lane: None,
            widgets: Vec::new(),
            requires_reply: false,
            source_surface: Some(ClientSurface::Desktop.as_label().to_string()),
            reply_context,
            delivery_state: DeliveryState::Sending,
            idempotency_key: Some(idem.clone()),
            processing_error: None,
            failed_stage: None,
            actionable_hint: None,
            retryable: false,
            created_at_ms: Utc::now().timestamp_millis(),
        };
        let tl = self.timelines.entry(destination.to_string()).or_default();
        tl.idempotency_to_id.insert(idem.clone(), local_id.clone());
        tl.messages_by_id.insert(local_id.clone(), msg);
        (local_id, idem)
    }

    pub fn mark_send_accepted(
        &mut self,
        destination: &str,
        local_id: &str,
        idem: &str,
        message_id: String,
        cursor: EventCursor,
    ) {
        self.advance_cursor(cursor);
        let tl = self.timelines.entry(destination.to_string()).or_default();
        if let Some(canon) = tl.messages_by_id.get_mut(&message_id) {
            if cursor.seq > 0 {
                canon.seq = canon.seq.max(cursor.seq);
            }
            canon.delivery_state = DeliveryState::Sent;
            if local_id != message_id {
                tl.messages_by_id.remove(local_id);
            }
            tl.idempotency_to_id.insert(idem.to_string(), message_id);
            return;
        }
        if let Some(mut local) = tl.messages_by_id.remove(local_id) {
            local.id = message_id.clone();
            local.seq = cursor.seq;
            local.delivery_state = DeliveryState::Sent;
            tl.idempotency_to_id
                .insert(idem.to_string(), message_id.clone());
            tl.messages_by_id.insert(message_id, local);
        }
    }

    pub fn mark_send_failed(&mut self, destination: &str, local_id: &str) {
        if let Some(tl) = self.timelines.get_mut(destination)
            && let Some(msg) = tl.messages_by_id.get_mut(local_id)
        {
            msg.delivery_state = DeliveryState::Failed;
        }
    }

    pub fn prepare_retry(
        &mut self,
        destination: &str,
        message_id: &str,
    ) -> Option<(String, String, Option<ReplyContextDto>)> {
        let tl = self.timelines.get_mut(destination)?;
        let msg = tl.messages_by_id.get_mut(message_id)?;
        if msg.delivery_state != DeliveryState::Failed {
            return None;
        }
        msg.delivery_state = DeliveryState::Sending;
        let idem = msg
            .idempotency_key
            .clone()
            .unwrap_or_else(|| format!("desk-{}", Uuid::new_v4()));
        msg.idempotency_key = Some(idem.clone());
        let content = msg.content.clone();
        let reply_context = msg.reply_context.clone();
        tl.idempotency_to_id
            .insert(idem.clone(), message_id.to_string());
        Some((content, idem, reply_context))
    }

    pub fn is_post_ingest_processing_failure(&self, destination: &str, message_id: &str) -> bool {
        self.timelines
            .get(destination)
            .and_then(|tl| tl.messages_by_id.get(message_id))
            .is_some_and(|m| m.processing_error.is_some() && m.seq > 0)
    }

    pub fn mark_processing_retrying(&mut self, destination: &str, message_id: &str) {
        if let Some(tl) = self.timelines.get_mut(destination) {
            if let Some(m) = tl.messages_by_id.get_mut(message_id) {
                m.processing_error = None;
                m.failed_stage = None;
                m.actionable_hint = None;
                m.retryable = false;
            }
            tl.activity = ChatActivityState::Buffering { count: 1 };
        }
    }

    pub fn apply_envelope(&mut self, env: DaemonEventEnvelope) -> Vec<NotificationEvent> {
        let mut notifications = Vec::new();
        let live = self.replay_complete;
        let event_seq = env.cursor.seq;
        self.advance_cursor(env.cursor);
        let ts_ms = env.timestamp.timestamp_millis();
        let origin_node = env.origin_node.to_string();

        match env.event {
            DaemonEvent::UserMessageAccepted {
                message_id,
                history_seq,
                sender,
                destination,
                content,
                idempotency_key,
                source_surface,
                reply_context,
                ..
            } => {
                // `/v1/chat/timeline` entries & `oldest_seq` are indexed by daemon event log
                // cursor seq (`env.cursor.seq`), NOT chat-history seq (`history_seq`). Keeping all
                // timeline messages in the event-cursor seq space prevents newly sent messages
                // (small `history_seq`) from sorting above hydrated timeline entries.
                let msg_seq = if event_seq > 0 {
                    event_seq
                } else {
                    history_seq
                };
                let tl = self.timelines.entry(destination.clone()).or_default();
                let outside_hydrated_window = !live
                    && msg_seq > 0
                    && tl.oldest_seq.is_some_and(|oldest| msg_seq < oldest);
                let already_hydrated = !live && tl.messages_by_id.contains_key(&message_id);
                if let Some(ref idem) = idempotency_key
                    && let Some(prev_id) = tl.idempotency_to_id.get(idem).cloned()
                    && prev_id != message_id
                {
                    tl.messages_by_id.remove(&prev_id);
                }
                if let Some(ref idem) = idempotency_key {
                    tl.idempotency_to_id
                        .insert(idem.clone(), message_id.clone());
                }
                if !outside_hydrated_window && !already_hydrated {
                    let sender_kind = classify_sender(&sender);
                    let reply_project_id =
                        reply_context.as_ref().and_then(|rc| rc.project_id.clone());
                    tl.messages_by_id.insert(
                        message_id.clone(),
                        DesktopChatMessage {
                            id: message_id,
                            seq: msg_seq,
                            destination: destination.clone(),
                            sender_kind,
                            sender_label: if sender_kind == SenderKind::User {
                                "You".to_string()
                            } else {
                                sender
                            },
                            content: content.clone(),
                            project_id: reply_project_id,
                            lane: None,
                            widgets: Vec::new(),
                            requires_reply: false,
                            source_surface: source_surface.map(|s| s.as_label().to_string()),
                            reply_context,
                            delivery_state: DeliveryState::Sent,
                            idempotency_key,
                            processing_error: None,
                            failed_stage: None,
                            actionable_hint: None,
                            retryable: false,
                            created_at_ms: ts_ms,
                        },
                    );
                }
                self.touch_chat_preview(&destination, history_seq, &content, env.timestamp);
            }
            DaemonEvent::OutboundDelivered {
                message_id,
                history_seq,
                destination,
                project_id,
                lane,
                content,
                widgets,
                items,
                requires_reply,
                ..
            } => {
                let msg_seq = if event_seq > 0 {
                    event_seq
                } else {
                    history_seq
                };
                let question_prompt = widgets.iter().find_map(|w| match w {
                    ChatWidgetDto::QuestionPrompt(p) => Some(p.clone()),
                    _ => None,
                });
                let tl = self.timelines.entry(destination.clone()).or_default();
                let outside_hydrated_window = !live
                    && msg_seq > 0
                    && tl.oldest_seq.is_some_and(|oldest| msg_seq < oldest);
                let already_hydrated = !live && tl.messages_by_id.contains_key(&message_id);
                tl.activity = ChatActivityState::Idle;
                if !outside_hydrated_window && !already_hydrated {
                    tl.messages_by_id.insert(
                        message_id.clone(),
                        DesktopChatMessage {
                            id: message_id.clone(),
                            seq: msg_seq,
                            destination: destination.clone(),
                            sender_kind: SenderKind::Assistant,
                            sender_label: "Anvil".to_string(),
                            content: content.clone(),
                            project_id: project_id.clone(),
                            lane: Some(lane.clone()),
                            widgets,
                            requires_reply,
                            source_surface: None,
                            reply_context: None,
                            delivery_state: DeliveryState::Sent,
                            idempotency_key: None,
                            processing_error: None,
                            failed_stage: None,
                            actionable_hint: None,
                            retryable: false,
                            created_at_ms: ts_ms,
                        },
                    );
                }
                if live && destination != self.active_destination {
                    *self
                        .unread_by_destination
                        .entry(destination.clone())
                        .or_insert(0) += 1;
                }
                self.touch_chat_preview(&destination, history_seq, &content, env.timestamp);

                if requires_reply {
                    let first_item = items.iter().find(|i| i.requires_reply).or(items.first());
                    let title = first_item
                        .and_then(|i| i.title.clone())
                        .or_else(|| question_prompt.as_ref().map(|q| q.title.clone()));
                    let question = first_item.and_then(|i| i.question.clone()).or_else(|| {
                        question_prompt
                            .as_ref()
                            .and_then(|q| q.questions.first().map(|sq| sq.question.clone()))
                    });
                    let choices = first_item
                        .map(|i| i.choices.clone())
                        .filter(|c| !c.is_empty())
                        .unwrap_or_else(|| {
                            question_prompt
                                .as_ref()
                                .and_then(|q| q.questions.first())
                                .map(|sq| sq.options.iter().map(|o| o.label.clone()).collect())
                                .unwrap_or_default()
                        });
                    let kind = first_item
                        .map(|i| i.kind.clone())
                        .unwrap_or_else(|| lane.clone());
                    let effective_question = question.filter(|q| {
                        !(kind == "blocker" && is_generic_blocker_question(q))
                    });
                    self.pending_replies.insert(
                        message_id.clone(),
                        PendingReplyItem {
                            seq: msg_seq,
                            message_id: message_id.clone(),
                            destination: destination.clone(),
                            project_id: project_id.clone(),
                            kind,
                            title: title.clone(),
                            content: content.clone(),
                            question: effective_question.clone(),
                            choices,
                            question_prompt,
                            created_at: env.timestamp,
                            resolved: false,
                        },
                    );
                    let key = format!("pending:{message_id}");
                    if live && self.notified_keys.insert(key) {
                        let notif_title = title
                            .or_else(|| {
                                project_id
                                    .as_ref()
                                    .map(|p| format!("Reply needed · {p}"))
                            })
                            .unwrap_or_else(|| "Anvil Agents needs your reply".to_string());
                        let notif_body = truncate_preview(
                            effective_question.as_deref().unwrap_or(content.as_str()),
                            160,
                        );
                        notifications.push(NotificationEvent::PendingReply {
                            message_id,
                            destination,
                            project_id,
                            title: notif_title,
                            body: notif_body,
                        });
                    }
                }
            }
            DaemonEvent::ChatActivityChanged {
                destination,
                activity,
                ..
            } => {
                let tl = self.timelines.entry(destination).or_default();
                tl.activity = activity;
            }
            DaemonEvent::PendingReplyResolved { message_id, .. } => {
                self.pending_replies.remove(&message_id);
            }
            DaemonEvent::QuestionPromptUpdated {
                destination,
                prompt,
            } => {
                self.apply_question_prompt_update(&destination, prompt);
            }
            DaemonEvent::ProjectUpserted {
                project_id,
                name,
                summary,
                aliases,
                workspace_host,
                workspace_path,
                host_status,
                preferred_harness,
                preferred_model,
                builder_paused,
                stack_revision,
                properties_json,
                ..
            } => {
                let existing = self.projects.get(&project_id);
                let active_work_title = existing.and_then(|p| p.active_work_title.clone());
                let queued_count = existing.map(|p| p.queued_count).unwrap_or(0);
                let replicas = existing.map(|p| p.replicas.clone()).unwrap_or_default();
                let recovery_assessment = existing.and_then(|p| p.recovery_assessment.clone());
                let machine_locked = properties_json
                    .as_ref()
                    .and_then(|v| v.get("machine_locked").and_then(|b| b.as_bool()))
                    .unwrap_or_else(|| existing.map(|p| p.machine_locked).unwrap_or(true));
                let focus_rank = properties_json
                    .as_ref()
                    .map(|v| {
                        v.get("focus_rank")
                            .and_then(|r| r.as_u64())
                            .map(|r| r as u32)
                    })
                    .unwrap_or_else(|| existing.and_then(|p| p.focus_rank));
                self.projects.insert(
                    project_id.clone(),
                    ProjectOverviewDto {
                        project_id,
                        name,
                        summary,
                        aliases,
                        workspace_host,
                        workspace_path,
                        host_status,
                        preferred_harness,
                        preferred_model,
                        builder_paused,
                        machine_locked,
                        focus_rank,
                        stack_revision,
                        active_work_title,
                        queued_count,
                        replicas,
                        recovery_assessment,
                    },
                );
            }
            DaemonEvent::WorkspaceHostStatusChanged {
                project_id,
                status,
                ..
            } => {
                if let Some(p) = self.projects.get_mut(&project_id) {
                    p.host_status = status;
                }
            }
            DaemonEvent::WorkItemChanged {
                project_id,
                work_item_id,
                title,
                status,
                priority,
                summary,
                stack_revision,
                prompt,
                agent_name,
                origin,
                ..
            } => {
                let items = self.work_items.entry(project_id.clone()).or_default();
                items.insert(
                    work_item_id.clone(),
                    DesktopWorkItem {
                        project_id: project_id.clone(),
                        work_item_id,
                        title,
                        status,
                        priority,
                        summary,
                        stack_revision,
                        prompt,
                        agent_name,
                        origin,
                        updated_at_ms: ts_ms,
                    },
                );
                self.recompute_project_work_counts(&project_id);
            }
            DaemonEvent::LeaseChanged {
                project_id,
                lease_id,
                state,
                summary,
                harness,
                worker_id,
                thread_id,
                claimed_work_ids,
                worktree_path,
                ..
            } => {
                let lease_key = format!("{project_id}:{lease_id}");
                let run_key = if !thread_id.trim().is_empty() {
                    let thread_key = format!("{project_id}:{}", thread_id.trim());
                    // Merge earlier lease-only card into the thread-keyed card once thread_id is assigned
                    if lease_key != thread_key {
                        if let Some(prev) = self.runs.remove(&lease_key) {
                            self.runs.entry(thread_key.clone()).or_insert(prev);
                        }
                    }
                    thread_key
                } else if let Some(existing_key) = self
                    .runs
                    .iter()
                    .find(|(_, r)| r.project_id == project_id && r.lease_id.as_deref() == Some(lease_id.as_str()))
                    .map(|(k, _)| k.clone())
                {
                    existing_key
                } else {
                    lease_key
                };
                let resolved_worker = resolve_worker_id(&worker_id, &origin_node);
                let was_active = self.runs.get(&run_key).is_some_and(|r| r.is_active);
                let is_active = is_run_status_active(&state);
                let is_terminal = is_run_status_terminal(&state);

                let entry = self.runs.entry(run_key.clone()).or_insert_with(|| {
                    DesktopActiveRun {
                        run_key: run_key.clone(),
                        project_id: project_id.clone(),
                        lease_id: Some(lease_id.clone()),
                        thread_id: non_empty(&thread_id),
                        worker_id: resolved_worker.clone(),
                        harness: harness.clone(),
                        model: String::new(),
                        status: state.clone(),
                        is_active,
                        active_tool: None,
                        summary: summary.clone(),
                        claimed_work_ids: claimed_work_ids.clone(),
                        plan_items: Vec::new(),
                        worktree_path: worktree_path.clone(),
                        updated_at_ms: ts_ms,
                    }
                });
                entry.lease_id = Some(lease_id);
                if let Some(tid) = non_empty(&thread_id) {
                    entry.thread_id = Some(tid);
                }
                if !resolved_worker.is_empty() {
                    entry.worker_id = resolved_worker;
                }
                if !harness.is_empty() {
                    entry.harness = harness.clone();
                }
                entry.status = state.clone();
                entry.is_active = is_active;
                if !summary.trim().is_empty() {
                    entry.summary = summary.clone();
                }
                if !claimed_work_ids.is_empty() {
                    entry.claimed_work_ids = claimed_work_ids;
                }
                if worktree_path.is_some() {
                    entry.worktree_path = worktree_path;
                }
                entry.updated_at_ms = ts_ms;

                if live && was_active && is_terminal {
                    let key = format!("run_done:{run_key}");
                    if self.notified_keys.insert(key) {
                        notifications.push(NotificationEvent::RunFinished {
                            run_key,
                            project_id,
                            harness: entry.harness.clone(),
                            succeeded: !is_run_status_failed(&state),
                            summary: truncate_preview(&entry.summary, 160),
                        });
                    }
                }
                self.trim_runs();
            }
            DaemonEvent::BuilderThreadChanged {
                project_id,
                thread_id,
                worker_id,
                harness,
                model,
                status,
                active_tool,
                rolling_summary,
                ..
            } => {
                let run_key = format!("{project_id}:{thread_id}");
                let resolved_worker = resolve_worker_id(&worker_id, &origin_node);
                let was_active = self.runs.get(&run_key).is_some_and(|r| r.is_active);
                let is_active = is_run_status_active(&status);
                let is_terminal = is_run_status_terminal(&status);

                let entry = self.runs.entry(run_key.clone()).or_insert_with(|| {
                    DesktopActiveRun {
                        run_key: run_key.clone(),
                        project_id: project_id.clone(),
                        lease_id: None,
                        thread_id: Some(thread_id.clone()),
                        worker_id: resolved_worker.clone(),
                        harness: harness.clone(),
                        model: model.clone(),
                        status: status.clone(),
                        is_active,
                        active_tool: active_tool.clone(),
                        summary: rolling_summary.clone(),
                        claimed_work_ids: Vec::new(),
                        plan_items: Vec::new(),
                        worktree_path: None,
                        updated_at_ms: ts_ms,
                    }
                });
                entry.thread_id = Some(thread_id);
                if !resolved_worker.is_empty() {
                    entry.worker_id = resolved_worker;
                }
                if !harness.is_empty() {
                    entry.harness = harness;
                }
                if !model.is_empty() {
                    entry.model = model;
                }
                entry.status = status.clone();
                entry.is_active = is_active;
                entry.active_tool = active_tool;
                if !rolling_summary.trim().is_empty() {
                    entry.summary = rolling_summary;
                }
                entry.updated_at_ms = ts_ms;

                if live && was_active && is_terminal {
                    let key = format!("run_done:{run_key}");
                    if self.notified_keys.insert(key) {
                        notifications.push(NotificationEvent::RunFinished {
                            run_key,
                            project_id,
                            harness: entry.harness.clone(),
                            succeeded: !is_run_status_failed(&status),
                            summary: truncate_preview(&entry.summary, 160),
                        });
                    }
                }
                self.trim_runs();
            }
            DaemonEvent::BuilderToolActivity {
                project_id,
                thread_id,
                tool_name,
                phase,
                summary,
                ..
            } => {
                let run_key = format!("{project_id}:{thread_id}");
                if let Some(entry) = self.runs.get_mut(&run_key) {
                    if phase.eq_ignore_ascii_case("start")
                        || phase.eq_ignore_ascii_case("running")
                        || phase.eq_ignore_ascii_case("started")
                    {
                        entry.active_tool = Some(tool_name);
                    } else if !summary.trim().is_empty() {
                        entry.summary = summary;
                    }
                    entry.updated_at_ms = ts_ms;
                }
            }
            DaemonEvent::BuilderPlanUpdated {
                project_id,
                thread_id,
                items,
            } => {
                let run_key = format!("{project_id}:{thread_id}");
                if let Some(entry) = self.runs.get_mut(&run_key) {
                    entry.plan_items = items;
                    entry.updated_at_ms = ts_ms;
                }
            }
            DaemonEvent::PmInboxUpdated {
                project_id,
                active,
                queued,
            } => {
                if active.is_none() && queued.is_empty() {
                    self.pm_inboxes.remove(&project_id);
                } else {
                    self.pm_inboxes.insert(
                        project_id.clone(),
                        DesktopPmInbox {
                            project_id,
                            active,
                            queued,
                        },
                    );
                }
            }
            DaemonEvent::LeadershipChanged {
                term,
                role,
                leader_id,
                leader_addr,
            } => {
                if let Some(ref mut h) = self.health {
                    h.role = role.clone();
                }
                if let Some(ref mut c) = self.cluster {
                    c.term = term;
                    c.role = role;
                    c.leader_id = leader_id;
                    c.leader_addr = leader_addr;
                }
            }
            DaemonEvent::GlobalPauseChanged { state } => self.set_global_pause(state),
            DaemonEvent::PeerStatusChanged { peer } => {
                if let Some(ref mut c) = self.cluster {
                    if let Some(existing) =
                        c.peers.iter_mut().find(|p| p.node_id == peer.node_id)
                    {
                        *existing = peer;
                    } else {
                        c.peers.push(peer);
                    }
                }
            }
            DaemonEvent::OpsCodeStarted {
                exec_id,
                target_node_id,
                target_node_label,
                language,
                caller,
                code_preview,
                code,
                cwd,
            } => {
                let key = format!("{exec_id}:{target_node_id}");
                if let Some(existing) = self.ops_runs.iter_mut().find(|r| r.key == key) {
                    existing.status = "running".to_string();
                    existing.language = language.as_str().to_string();
                    existing.caller = caller;
                    existing.code_preview = code_preview;
                    existing.code = code;
                    existing.cwd = cwd;
                    existing.started_at_ms = ts_ms;
                } else {
                    self.ops_runs.push(DesktopOpsRun {
                        key,
                        exec_id,
                        node_id: target_node_id.to_string(),
                        node_label: target_node_label,
                        language: language.as_str().to_string(),
                        caller,
                        code_preview,
                        code,
                        cwd,
                        status: "running".to_string(),
                        exit_code: None,
                        duration_ms: None,
                        truncated: false,
                        error: None,
                        started_at_ms: ts_ms,
                        finished_at_ms: None,
                        chunks: Vec::new(),
                    });
                }
                if self.ops_runs.len() > MAX_OPS_RUNS {
                    let drop_n = self.ops_runs.len() - MAX_OPS_RUNS;
                    self.ops_runs.drain(0..drop_n);
                }
            }
            DaemonEvent::OpsCodeChunk {
                exec_id,
                target_node_id,
                target_node_label,
                stream,
                seq,
                data,
            } => {
                let key = format!("{exec_id}:{target_node_id}");
                if let Some(run) = self.ops_runs.iter_mut().find(|r| r.key == key) {
                    if run.chunks.len() < MAX_OPS_CHUNKS_PER_RUN {
                        run.chunks.push(OpsChunk {
                            stream: format!("{stream:?}").to_ascii_lowercase(),
                            seq,
                            data,
                        });
                    } else {
                        run.truncated = true;
                    }
                } else {
                    self.ops_runs.push(DesktopOpsRun {
                        key,
                        exec_id,
                        node_id: target_node_id.to_string(),
                        node_label: target_node_label,
                        language: "script".to_string(),
                        caller: "ops".to_string(),
                        code_preview: String::new(),
                        code: None,
                        cwd: None,
                        status: "running".to_string(),
                        exit_code: None,
                        duration_ms: None,
                        truncated: false,
                        error: None,
                        started_at_ms: ts_ms,
                        finished_at_ms: None,
                        chunks: vec![OpsChunk {
                            stream: format!("{stream:?}").to_ascii_lowercase(),
                            seq,
                            data,
                        }],
                    });
                }
            }
            DaemonEvent::OpsCodeFinished {
                exec_id,
                target_node_id,
                target_node_label,
                language,
                ok,
                exit_code,
                timed_out,
                cancelled,
                truncated,
                duration_ms,
                output_excerpt,
                error,
            } => {
                let status = if cancelled {
                    "cancelled"
                } else if timed_out {
                    "timed_out"
                } else if ok {
                    "ok"
                } else {
                    "failed"
                }
                .to_string();
                let key = format!("{exec_id}:{target_node_id}");
                if let Some(run) = self.ops_runs.iter_mut().find(|r| r.key == key) {
                    run.status = status;
                    run.exit_code = Some(exit_code);
                    run.duration_ms = Some(duration_ms);
                    run.truncated = run.truncated || truncated;
                    run.error = error;
                    run.finished_at_ms = Some(ts_ms);
                    if run.chunks.is_empty() && !output_excerpt.trim().is_empty() {
                        run.chunks.push(OpsChunk {
                            stream: if ok { "stdout" } else { "stderr" }.to_string(),
                            seq: 0,
                            data: output_excerpt,
                        });
                    }
                } else {
                    let chunks = if output_excerpt.trim().is_empty() {
                        Vec::new()
                    } else {
                        vec![OpsChunk {
                            stream: if ok { "stdout" } else { "stderr" }.to_string(),
                            seq: 0,
                            data: output_excerpt,
                        }]
                    };
                    self.ops_runs.push(DesktopOpsRun {
                        key,
                        exec_id,
                        node_id: target_node_id.to_string(),
                        node_label: target_node_label,
                        language: language.as_str().to_string(),
                        caller: "ops".to_string(),
                        code_preview: String::new(),
                        code: None,
                        cwd: None,
                        status,
                        exit_code: Some(exit_code),
                        duration_ms: Some(duration_ms),
                        truncated,
                        error,
                        started_at_ms: ts_ms,
                        finished_at_ms: Some(ts_ms),
                        chunks,
                    });
                }
            }
            DaemonEvent::BrowserHandoffUpdated { session } => {
                // Live browser handoffs live strictly in daemon memory and do not survive
                // daemon restarts. Ignore historical replay items and rely on authoritative
                // `GET /v1/browser/handoffs` hydration & post-replay resync.
                if live {
                    let prev_waiting = self
                        .browser_handoffs
                        .get(&session.session_id)
                        .is_some_and(|s| s.status == BrowserHandoffStatus::WaitingForUser);
                    let now_waiting = session.status == BrowserHandoffStatus::WaitingForUser;
                    let session_id = session.session_id.clone();
                    let title = session.title.clone();
                    let node_label = session.node_label.clone();
                    let reason = session.reason.clone();
                    self.browser_handoffs.insert(session_id.clone(), session);
                    if now_waiting && !prev_waiting {
                        let key = format!("handoff:{session_id}");
                        if self.notified_keys.insert(key) {
                            notifications.push(NotificationEvent::BrowserHandoff {
                                session_id,
                                title,
                                node_label,
                                reason: truncate_preview(&reason, 160),
                            });
                        }
                    }
                }
            }
            DaemonEvent::RuntimeReset => {
                self.head_cursor = EventCursor::ZERO;
                self.replay_complete = false;
                self.timelines.clear();
                self.pending_replies.clear();
                self.projects.clear();
                self.work_items.clear();
                self.runs.clear();
                self.pm_inboxes.clear();
                self.ops_runs.clear();
                self.browser_handoffs.clear();
                self.unread_by_destination.clear();
                self.goals_overview = None;
                self.execution_inbox = None;
                self.notified_keys.clear();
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
                let tl = self.timelines.entry(destination).or_default();
                tl.activity = ChatActivityState::Idle;
                let stage_str = stage.as_str().to_string();
                // Only attach processing failures to explicitly referenced user message IDs.
                // Never fall back to mutating the latest unrelated user message when
                // `message_ids` is empty (e.g. historical background checkpoint failures).
                for mid in &message_ids {
                    if let Some(msg) = tl.messages_by_id.get_mut(mid) {
                        msg.processing_error = Some(error.clone());
                        msg.failed_stage = Some(stage_str.clone());
                        msg.actionable_hint = Some(actionable_hint.clone());
                        msg.retryable = retryable;
                    }
                }
            }
            DaemonEvent::MessageProcessingRetrying {
                message_id,
                destination,
                ..
            } => {
                let tl = self.timelines.entry(destination).or_default();
                if let Some(msg) = tl.messages_by_id.get_mut(&message_id) {
                    msg.processing_error = None;
                    msg.failed_stage = None;
                    msg.actionable_hint = None;
                    msg.retryable = false;
                }
                tl.activity = ChatActivityState::Buffering { count: 1 };
            }
            DaemonEvent::RuntimeStateLoaded {
                active_profile_id,
                active_profile_name,
                state_epoch,
                ..
            } => {
                // ANV-09: Clear all conversation/project/run state and reset cursor before rehydrating!
                self.head_cursor = EventCursor::ZERO;
                self.replay_complete = false;
                self.timelines.clear();
                self.pending_replies.clear();
                self.projects.clear();
                self.work_items.clear();
                self.runs.clear();
                self.pm_inboxes.clear();
                self.ops_runs.clear();
                self.browser_handoffs.clear();
                self.unread_by_destination.clear();
                self.goals_overview = None;
                self.execution_inbox = None;
                self.notified_keys.clear();
                if let Some(ref mut h) = self.health {
                    h.active_profile_id = Some(active_profile_id);
                    h.active_profile_name = Some(active_profile_name);
                    h.state_epoch = state_epoch;
                }
            }
            DaemonEvent::GlobalGoalUpdated { goal } => {
                if let Some(ref mut ov) = self.goals_overview {
                    if let Some(slot) = ov.goals.iter_mut().find(|g| g.id == goal.id) {
                        *slot = goal;
                    } else {
                        ov.goals.insert(0, goal);
                    }
                }
            }
            DaemonEvent::GlobalGoalDeleted { goal_id } => {
                if let Some(ref mut ov) = self.goals_overview {
                    ov.goals.retain(|g| g.id != goal_id);
                }
            }
            DaemonEvent::GoalDirectorConfigUpdated { config } => {
                if let Some(ref mut ov) = self.goals_overview {
                    ov.config = config;
                }
            }
            DaemonEvent::QuotaDrainUpdated { drain } => {
                if let Some(ref mut ov) = self.goals_overview {
                    if let Some(slot) = ov.quota_drains.iter_mut().find(|d| d.id == drain.id) {
                        *slot = drain;
                    } else {
                        ov.quota_drains.insert(0, drain);
                    }
                }
            }
            DaemonEvent::QuotaDrainDeleted { drain_id } => {
                if let Some(ref mut ov) = self.goals_overview {
                    ov.quota_drains.retain(|d| d.id != drain_id);
                }
            }
            DaemonEvent::GoalDispatchUpdated { dispatch } => {
                let is_new_pending = dispatch.status == GoalDispatchStatus::PendingVeto;
                let dispatch_id = dispatch.id.clone();
                let title = dispatch.title.clone();
                let project_id = dispatch.project_id.clone();
                let provider = dispatch.provider.clone();
                let harness = dispatch.required_harness.clone();
                if let Some(ref mut ov) = self.goals_overview {
                    if let Some(slot) = ov.dispatches.iter_mut().find(|d| d.id == dispatch.id) {
                        *slot = dispatch;
                    } else {
                        ov.dispatches.insert(0, dispatch);
                    }
                }
                if live && is_new_pending {
                    let key = format!("goal_dispatch:{dispatch_id}");
                    if self.notified_keys.insert(key) {
                        notifications.push(NotificationEvent::PendingReply {
                            message_id: dispatch_id,
                            destination: self.active_destination.clone(),
                            project_id: Some(project_id.clone()),
                            title: format!("Goal Director: {title}"),
                            body: format!(
                                "Starting on {project_id} via {harness} ({provider}) after veto countdown — open Anvil to stop or run now."
                            ),
                        });
                    }
                }
            }
            _ => {}
        }

        notifications
    }

    pub fn attention_summary(&self) -> AttentionSummary {
        let waiting_handoffs: Vec<&BrowserHandoffSessionDto> = self
            .browser_handoffs
            .values()
            .filter(|s| s.status == BrowserHandoffStatus::WaitingForUser)
            .collect();
        let waiting_handoff_count = waiting_handoffs.len();
        let pending_reply_count = self
            .pending_replies
            .values()
            .filter(|pr| !is_pending_covered_by_handoffs(pr, &waiting_handoffs))
            .count();
        let active_run_count = self.runs.values().filter(|r| r.is_active).count();
        let unread_chat_count: usize = self.unread_by_destination.values().sum();
        let (total_attention_count, critical_attention_count) = match self.execution_inbox.as_ref()
        {
            Some(inbox) => (inbox.total_count, inbox.critical_count),
            None => (
                pending_reply_count + waiting_handoff_count,
                waiting_handoff_count,
            ),
        };

        let tray_mood = if self.connection_phase != ConnectionPhase::Connected {
            TrayMood::Offline
        } else if total_attention_count > 0 {
            TrayMood::Attention
        } else if active_run_count > 0 {
            TrayMood::Active
        } else {
            TrayMood::Online
        };

        let status_line = match self.connection_phase {
            ConnectionPhase::Connected => {
                let node_name = self
                    .health
                    .as_ref()
                    .map(|h| h.node.label.as_str())
                    .or_else(|| self.config.active_profile().map(|p| p.name.as_str()))
                    .unwrap_or("daemon");
                let role = self
                    .health
                    .as_ref()
                    .map(|h| role_label(&h.role))
                    .unwrap_or("online");
                let mut parts = vec![format!("{node_name} ({role})")];
                if self.health.as_ref().is_some_and(|h| h.global_paused) {
                    parts.push("all work paused".to_string());
                }
                if active_run_count > 0 {
                    parts.push(format!(
                        "{active_run_count} active {}",
                        if active_run_count == 1 { "run" } else { "runs" }
                    ));
                }
                if total_attention_count > 0 {
                    parts.push(format!("{total_attention_count} needs you"));
                }
                parts.join(" · ")
            }
            ConnectionPhase::Connecting => "Connecting…".to_string(),
            ConnectionPhase::Reconnecting => "Reconnecting…".to_string(),
            ConnectionPhase::AuthFailed => "Pairing required".to_string(),
            ConnectionPhase::Disconnected => "Offline".to_string(),
        };

        AttentionSummary {
            pending_reply_count,
            waiting_handoff_count,
            active_run_count,
            unread_chat_count,
            total_attention_count,
            critical_attention_count,
            tray_mood,
            status_line,
        }
    }

    pub fn snapshot(&self) -> DesktopSnapshot {
        let tl = self.timelines.get(&self.active_destination);
        let mut messages: Vec<DesktopChatMessage> = tl
            .map(|t| t.messages_by_id.values().cloned().collect())
            .unwrap_or_default();
        messages.sort_by(|a, b| {
            let a_key = if a.seq > 0 { a.seq } else { u64::MAX };
            let b_key = if b.seq > 0 { b.seq } else { u64::MAX };
            a_key
                .cmp(&b_key)
                .then_with(|| a.created_at_ms.cmp(&b.created_at_ms))
                .then_with(|| a.id.cmp(&b.id))
        });

        let mut pending_replies: Vec<PendingReplyItem> =
            self.pending_replies.values().cloned().collect();
        pending_replies.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(b.seq.cmp(&a.seq)));

        let mut browser_handoffs: Vec<BrowserHandoffSessionDto> =
            self.browser_handoffs.values().cloned().collect();
        browser_handoffs.sort_by(|a, b| {
            let a_wait = a.status == BrowserHandoffStatus::WaitingForUser;
            let b_wait = b.status == BrowserHandoffStatus::WaitingForUser;
            b_wait
                .cmp(&a_wait)
                .then_with(|| b.updated_at.cmp(&a.updated_at))
        });

        let mut projects: Vec<ProjectOverviewDto> = self.projects.values().cloned().collect();
        projects.sort_by(|a, b| {
            a.focus_rank
                .unwrap_or(u32::MAX)
                .cmp(&b.focus_rank.unwrap_or(u32::MAX))
                .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
                .then_with(|| a.project_id.cmp(&b.project_id))
        });
        let mut work_items_by_project: BTreeMap<String, Vec<DesktopWorkItem>> = BTreeMap::new();
        for (pid, map) in &self.work_items {
            let mut list: Vec<DesktopWorkItem> = map.values().cloned().collect();
            list.sort_by(|a, b| {
                let a_active = is_run_status_active(&a.status);
                let b_active = is_run_status_active(&b.status);
                b_active
                    .cmp(&a_active)
                    .then_with(|| b.priority.cmp(&a.priority))
                    .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
            });
            work_items_by_project.insert(pid.clone(), list);
        }

        let mut active_runs: Vec<DesktopActiveRun> = self.runs.values().cloned().collect();
        active_runs.sort_by(|a, b| {
            b.is_active
                .cmp(&a.is_active)
                .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
        });

        DesktopSnapshot {
            connection_phase: self.connection_phase,
            last_error: self.last_error.clone(),
            active_profile_id: self.config.active_profile_id.clone(),
            profiles: self.config.public_profiles(),
            preferences: self.config.preferences.clone(),
            health: self.health.clone(),
            cluster: self.cluster.clone(),
            active_destination: self.active_destination.clone(),
            chats: self.chats.clone(),
            unread_by_destination: self.unread_by_destination.clone(),
            messages,
            has_more_history: tl.is_some_and(|t| t.has_more_history),
            oldest_seq: tl.and_then(|t| t.oldest_seq),
            activity: tl
                .map(|t| t.activity.clone())
                .unwrap_or(ChatActivityState::Idle),
            selected_worker: self.selected_worker.clone(),
            pending_replies,
            browser_handoffs,
            projects,
            work_items_by_project,
            active_runs,
            pm_inboxes: self.pm_inboxes.clone(),
            ops_runs: self.ops_runs.clone(),
            profile_catalog: self.profile_catalog.clone(),
            quotas: self.quotas.clone(),
            resources: self.resources.clone(),
            goals_overview: self.goals_overview.clone(),
            execution_inbox: self.execution_inbox.clone(),
            attention: self.attention_summary(),
        }
    }

    fn advance_cursor(&mut self, cursor: EventCursor) {
        if cursor.term > self.head_cursor.term
            || (cursor.term == self.head_cursor.term && cursor.seq > self.head_cursor.seq)
            || cursor.seq > self.head_cursor.seq
        {
            self.head_cursor.term = self.head_cursor.term.max(cursor.term);
            self.head_cursor.seq = self.head_cursor.seq.max(cursor.seq);
        }
    }

    fn touch_chat_preview(
        &mut self,
        destination: &str,
        seq: u64,
        content: &str,
        timestamp: chrono::DateTime<Utc>,
    ) {
        let preview = truncate_preview(content, 110);
        if let Some(chat) = self
            .chats
            .iter_mut()
            .find(|c| c.destination == destination)
        {
            if seq == 0 || seq > chat.last_seq {
                chat.last_seq = chat.last_seq.max(seq);
                chat.message_count = chat.message_count.saturating_add(1);
                chat.last_preview = preview;
                chat.updated_at = chat.updated_at.max(timestamp);
            }
        } else {
            let title = if destination == DEFAULT_DESTINATION {
                "Main Chat".to_string()
            } else {
                destination.to_string()
            };
            self.chats.push(ChatStackSummaryDto {
                destination: destination.to_string(),
                title,
                message_count: 1,
                first_seq: seq,
                last_seq: seq,
                last_preview: preview,
                created_at: timestamp,
                updated_at: timestamp,
            });
        }
        self.chats.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    }

    fn recompute_project_work_counts(&mut self, project_id: &str) {
        let Some(items) = self.work_items.get(project_id) else {
            return;
        };
        let Some(proj) = self.projects.get_mut(project_id) else {
            return;
        };
        let active_title = items
            .values()
            .find(|w| is_run_status_active(&w.status))
            .map(|w| w.title.clone());
        let queued = items
            .values()
            .filter(|w| {
                matches!(
                    w.status.to_ascii_lowercase().as_str(),
                    "queued" | "pending" | "ready" | "waiting" | "waiting_to_start"
                )
            })
            .count();
        proj.active_work_title = active_title;
        proj.queued_count = queued;
    }

    fn trim_runs(&mut self) {
        if self.runs.len() <= MAX_RECENT_RUNS {
            return;
        }
        let mut inactive: Vec<(String, i64)> = self
            .runs
            .iter()
            .filter(|(_, r)| !r.is_active)
            .map(|(k, r)| (k.clone(), r.updated_at_ms))
            .collect();
        inactive.sort_by_key(|(_, ts)| *ts);
        let overflow = self.runs.len().saturating_sub(MAX_RECENT_RUNS);
        for (k, _) in inactive.into_iter().take(overflow) {
            self.runs.remove(&k);
        }
    }
}

fn upsert_timeline_entry(tl: &mut DestinationTimeline, entry: ChatTimelineEntry) {
    let sender_kind = classify_sender(&entry.sender);
    let sender_label = match sender_kind {
        SenderKind::User => "You".to_string(),
        SenderKind::Assistant => "Anvil".to_string(),
        SenderKind::System => entry.sender.clone(),
    };
    tl.messages_by_id.insert(
        entry.message_id.clone(),
        DesktopChatMessage {
            id: entry.message_id,
            seq: entry.seq,
            destination: entry.destination,
            sender_kind,
            sender_label,
            content: entry.content,
            project_id: entry.project_id,
            lane: entry.lane,
            widgets: entry.widgets,
            requires_reply: entry.requires_reply,
            source_surface: entry.source_surface.map(|s| s.as_label().to_string()),
            reply_context: entry.reply_context,
            delivery_state: DeliveryState::Sent,
            idempotency_key: None,
            processing_error: None,
            failed_stage: None,
            actionable_hint: None,
            retryable: false,
            created_at_ms: entry.created_at.timestamp_millis(),
        },
    );
}

fn classify_sender(sender: &str) -> SenderKind {
    let s = sender.trim().to_ascii_lowercase();
    if s == "anvil" || s == "assistant" || s == "bot" || s == "outbound" {
        SenderKind::Assistant
    } else if s == "system" {
        SenderKind::System
    } else {
        SenderKind::User
    }
}

fn role_label(role: &NodeRole) -> &'static str {
    match role {
        NodeRole::Leader { .. } => "Leader",
        NodeRole::Follower { .. } => "Follower",
        NodeRole::Electing { .. } => "Electing",
    }
}

fn resolve_worker_id(raw: &str, origin: &str) -> String {
    let t = raw.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("local") {
        origin.to_string()
    } else {
        t.to_string()
    }
}

fn non_empty(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

fn is_run_status_active(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "running"
            | "in_progress"
            | "active"
            | "working"
            | "claimed"
            | "negotiating"
            | "starting"
            | "streaming"
            | "executing"
    )
}

fn is_run_status_terminal(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "completed"
            | "complete"
            | "succeeded"
            | "settled"
            | "done"
            | "released"
            | "failed"
            | "error"
            | "aborted"
            | "cancelled"
            | "canceled"
            | "idle"
    )
}

fn is_run_status_failed(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "failed" | "error" | "aborted" | "cancelled" | "canceled"
    )
}

use anvil_client::{is_generic_blocker_question, truncate_preview};

fn is_pending_covered_by_handoffs(
    pr: &PendingReplyItem,
    waiting_handoffs: &[&BrowserHandoffSessionDto],
) -> bool {
    if pr.kind != "blocker"
        || !pr.choices.is_empty()
        || pr.question_prompt.is_some()
        || waiting_handoffs.is_empty()
    {
        return false;
    }
    waiting_handoffs.iter().any(|h| {
        if h.status != BrowserHandoffStatus::WaitingForUser {
            return false;
        }
        let mentions_session = pr.content.contains(&h.session_id);
        let same_project = matches!(
            (h.project_id.as_deref(), pr.project_id.as_deref()),
            (Some(hp), Some(pp)) if hp.eq_ignore_ascii_case(pp)
        );
        mentions_session || same_project
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use anvil_protocol::{
        BrowserBackendKind, BrowserHandoffSessionDto, NodeId, SubscriptionTopic,
    };

    fn make_env(seq: u64, event: DaemonEvent) -> DaemonEventEnvelope {
        DaemonEventEnvelope {
            cursor: EventCursor::new(1, seq),
            origin_node: NodeId::from("node-1".to_string()),
            timestamp: Utc::now(),
            topic: event.topic(),
            destination: event.destination().map(ToString::to_string),
            event,
        }
    }

    #[test]
    fn global_pause_event_updates_health_and_status_line() {
        let mut store = DesktopStateStore::new(DesktopConfig::default());
        store.set_phase(ConnectionPhase::Connected, None);
        let health: DaemonHealthDto = serde_json::from_value(serde_json::json!({
            "ok": true,
            "service": "anvil-agentd",
            "protocol_version": 1,
            "node": { "node_id": "node-1", "label": "test-node", "created_at": Utc::now() },
            "role": NodeRole::Electing { term: 1 },
            "head_cursor": EventCursor::ZERO,
            "llm_configured": false,
            "llm_provider": "none",
            "llm_model": "none",
            "mesh_provider": "static",
            "mesh_online": false,
        }))
        .expect("health without pause fields (older daemon)");
        store.set_health_and_cluster(Some(health), None);
        assert!(!store.snapshot().health.unwrap().global_paused);

        let paused = GlobalPauseStateDto {
            global_paused: true,
            reason: Some("demo".into()),
            prior_project_paused: BTreeMap::from([("atlas".to_string(), true)]),
            ..Default::default()
        };
        let _ = store.apply_envelope(make_env(
            1,
            DaemonEvent::GlobalPauseChanged {
                state: paused.clone(),
            },
        ));
        let snap = store.snapshot();
        assert!(snap.attention.status_line.contains("all work paused"));
        assert_eq!(snap.health.unwrap().global_pause, Some(paused));

        let _ = store.apply_envelope(make_env(
            2,
            DaemonEvent::GlobalPauseChanged {
                state: GlobalPauseStateDto::default(),
            },
        ));
        let snap = store.snapshot();
        assert!(!snap.attention.status_line.contains("paused"));
        assert!(!snap.health.unwrap().global_paused);
    }

    #[test]
    fn suppresses_notifications_during_replay_and_emits_live_transitions() {
        let mut store = DesktopStateStore::new(DesktopConfig::default());
        store.set_phase(ConnectionPhase::Connected, None);

        // During replay: pending reply should be stored, zero notifications emitted
        let replay_notifs = store.apply_envelope(make_env(
            1,
            DaemonEvent::OutboundDelivered {
                delivery_id: "d1".into(),
                message_id: "m1".into(),
                history_seq: 1,
                destination: "local_chat".into(),
                project_id: Some("hazy-trade".into()),
                lane: "clarify".into(),
                content: "Old question?".into(),
                widgets: vec![],
                items: vec![],
                requires_reply: true,
                composed: true,
                fallback_used: false,
                model: None,
                input_tokens: 0,
                output_tokens: 0,
                metadata_json: None,
            },
        ));
        assert!(replay_notifs.is_empty());
        assert_eq!(store.snapshot().pending_replies.len(), 1);

        // Now mark replay complete
        store.mark_replay_complete(EventCursor::new(1, 1));

        // Live pending reply -> emits PendingReply notification once
        let live_notifs = store.apply_envelope(make_env(
            2,
            DaemonEvent::OutboundDelivered {
                delivery_id: "d2".into(),
                message_id: "m2".into(),
                history_seq: 2,
                destination: "local_chat".into(),
                project_id: Some("hazy-trade".into()),
                lane: "clarify".into(),
                content: "Approve deploy?".into(),
                widgets: vec![],
                items: vec![],
                requires_reply: true,
                composed: true,
                fallback_used: false,
                model: None,
                input_tokens: 0,
                output_tokens: 0,
                metadata_json: None,
            },
        ));
        assert_eq!(live_notifs.len(), 1);
        assert!(matches!(live_notifs[0], NotificationEvent::PendingReply { .. }));
        assert_eq!(store.attention_summary().tray_mood, TrayMood::Attention);

        // Live browser handoff waiting -> emits BrowserHandoff notification
        let handoff_notifs = store.apply_envelope(make_env(
            3,
            DaemonEvent::BrowserHandoffUpdated {
                session: BrowserHandoffSessionDto {
                    session_id: "bh-1".into(),
                    node_id: NodeId::from("node-1".to_string()),
                    node_label: "ubuntu-wsl".into(),
                    project_id: Some("hazy-trade".into()),
                    backend: BrowserBackendKind::ChromiumCdp,
                    status: BrowserHandoffStatus::WaitingForUser,
                    title: "GitHub Sign-In".into(),
                    reason: "Complete 2FA challenge".into(),
                    target_url: None,
                    current_url: Some("https://github.com/login".into()),
                    page_title: None,
                    oauth_url: None,
                    callback_port: None,
                    profile: "default".into(),
                    cdp_port: None,
                    interactive_stream: true,
                    completion_note: None,
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                },
            },
        ));
        assert_eq!(handoff_notifs.len(), 1);
        assert!(matches!(
            handoff_notifs[0],
            NotificationEvent::BrowserHandoff { .. }
        ));

        // Active run transitions to completed -> emits RunFinished notification
        let _ = store.apply_envelope(make_env(
            4,
            DaemonEvent::BuilderThreadChanged {
                project_id: "hazy-trade".into(),
                thread_id: "t-1".into(),
                worker_id: "local".into(),
                harness: "pi".into(),
                model: "gemini-4-neon".into(),
                requested_model: None,
                effective_access: None,
                effective_sandbox: None,
                status: "running".into(),
                active_tool: Some("cargo test".into()),
                rolling_summary: "Running tests".into(),
                active_turn_id: None,
                provider_backoff: None,
                thread_json: None,
            },
        ));
        let done_notifs = store.apply_envelope(make_env(
            5,
            DaemonEvent::BuilderThreadChanged {
                project_id: "hazy-trade".into(),
                thread_id: "t-1".into(),
                worker_id: "local".into(),
                harness: "pi".into(),
                model: "gemini-4-neon".into(),
                requested_model: None,
                effective_access: None,
                effective_sandbox: None,
                status: "completed".into(),
                active_tool: None,
                rolling_summary: "All 14 tests passed".into(),
                active_turn_id: None,
                provider_backoff: None,
                thread_json: None,
            },
        ));
        assert_eq!(done_notifs.len(), 1);
        assert!(matches!(
            done_notifs[0],
            NotificationEvent::RunFinished {
                succeeded: true,
                ..
            }
        ));
        let _ = SubscriptionTopic::Chat;
    }

    #[test]
    fn optimistic_send_dedupes_when_server_event_arrives() {
        let mut store = DesktopStateStore::new(DesktopConfig::default());
        let (local_id, idem) =
            store.begin_optimistic_send("local_chat", "check status".into(), None);
        assert_eq!(store.snapshot().messages.len(), 1);
        assert_eq!(store.snapshot().messages[0].delivery_state, DeliveryState::Sending);

        let _ = store.apply_envelope(make_env(
            10,
            DaemonEvent::UserMessageAccepted {
                message_id: "msg-server-10".into(),
                history_seq: 10,
                sender: "user".into(),
                destination: "local_chat".into(),
                content: "check status".into(),
                idempotency_key: Some(idem.clone()),
                source_surface: Some(ClientSurface::Desktop),
                bypasses_burst_crate: false,
                reply_context: None,
            },
        ));
        store.mark_send_accepted(
            "local_chat",
            &local_id,
            &idem,
            "msg-server-10".into(),
            EventCursor::new(1, 10),
        );
        let snap = store.snapshot();
        assert_eq!(snap.messages.len(), 1);
        assert_eq!(snap.messages[0].id, "msg-server-10");
        assert_eq!(snap.messages[0].delivery_state, DeliveryState::Sent);
    }

    #[test]
    fn ignores_historical_browser_handoff_replay_and_strips_generic_blocker_question() {
        let mut store = DesktopStateStore::new(DesktopConfig::default());
        store.set_phase(ConnectionPhase::Connected, None);

        // Historical BrowserHandoffUpdated received during replay (before mark_replay_complete)
        // MUST NOT resurrect a stale in-memory session from an earlier daemon run.
        let stale_handoff = BrowserHandoffSessionDto {
            session_id: "brw-handoff-stale1".into(),
            node_id: NodeId::from("node-arch".to_string()),
            node_label: "archlinux".into(),
            project_id: Some("hazy-trade".into()),
            backend: BrowserBackendKind::CuaDriver,
            status: BrowserHandoffStatus::WaitingForUser,
            title: "Sign in to Claude Code on archlinux".into(),
            reason: "Complete Claude Code sign-in for the daemon on archlinux.".into(),
            target_url: None,
            current_url: None,
            page_title: None,
            oauth_url: None,
            callback_port: Some(44532),
            profile: "default".into(),
            cdp_port: Some(44198),
            interactive_stream: true,
            completion_note: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let replay_notifs = store.apply_envelope(make_env(
            1,
            DaemonEvent::BrowserHandoffUpdated {
                session: stale_handoff.clone(),
            },
        ));
        assert!(replay_notifs.is_empty());
        assert!(
            store.snapshot().browser_handoffs.is_empty(),
            "historical replay must not resurrect ephemeral browser handoffs"
        );

        // Now complete replay and deliver a live blocker with generic placeholder question.
        store.mark_replay_complete(EventCursor::new(1, 1));
        let blocker_notifs = store.apply_envelope(make_env(
            2,
            DaemonEvent::OutboundDelivered {
                delivery_id: "d-blk".into(),
                message_id: "m-blk".into(),
                history_seq: 2,
                destination: "local_chat".into(),
                project_id: Some("hazy-trade".into()),
                lane: "project".into(),
                content: "**hazy-trade** (blocker): Blocked: Claude Code returned Not logged in on archlinux (brw-handoff-live1).".into(),
                widgets: vec![],
                items: vec![anvil_protocol::ChatDeliveryItemDto {
                    id: "item-1".into(),
                    source: "project:hazy-trade".into(),
                    kind: "blocker".into(),
                    title: Some("Project Floor (hazy-trade)".into()),
                    project_id: Some("hazy-trade".into()),
                    lane: "project".into(),
                    requires_reply: true,
                    question: Some("How would you like to proceed?".into()),
                    choices: vec![],
                }],
                requires_reply: true,
                composed: false,
                fallback_used: true,
                model: None,
                input_tokens: 0,
                output_tokens: 0,
                metadata_json: None,
            },
        ));
        assert_eq!(blocker_notifs.len(), 1);
        match &blocker_notifs[0] {
            NotificationEvent::PendingReply { body, .. } => {
                assert!(
                    body.contains("Claude Code returned Not logged in"),
                    "notification body should show actual blocker details, got: {body}"
                );
            }
            other => panic!("expected PendingReply notification, got {other:?}"),
        }
        assert_eq!(
            store.snapshot().pending_replies[0].question,
            None,
            "generic blocker placeholder question should be stripped"
        );
        assert_eq!(store.attention_summary().total_attention_count, 1);

        // Opening a live browser handoff for the same session/project must not double-count attention.
        let mut live_handoff = stale_handoff;
        live_handoff.session_id = "brw-handoff-live1".into();
        let live_notifs = store.apply_envelope(make_env(
            3,
            DaemonEvent::BrowserHandoffUpdated {
                session: live_handoff,
            },
        ));
        assert_eq!(live_notifs.len(), 1);
        assert_eq!(store.snapshot().browser_handoffs.len(), 1);
        assert_eq!(
            store.attention_summary().total_attention_count,
            1,
            "blocker pending reply covered by active waiting handoff must not double-count"
        );

        // Evicting expired session removes it cleanly.
        assert!(store.remove_browser_handoff("brw-handoff-live1"));
        assert!(store.snapshot().browser_handoffs.is_empty());
    }

    #[test]
    fn preserves_reply_context_across_optimistic_send_and_live_event() {
        let mut store = DesktopStateStore::new(DesktopConfig::default());
        let rc = ReplyContextDto {
            reply_to_message_id: Some("msg-q-7".into()),
            prompt_id: Some("qprompt-7".into()),
            project_id: Some("hazy-trade".into()),
            question_title: Some("Deploy Target".into()),
            question_preview: Some("Staging or production?".into()),
        };
        let (local_id, idem) =
            store.begin_optimistic_send("local_chat", "Staging".into(), Some(rc.clone()));
        assert_eq!(store.snapshot().messages[0].reply_context.as_ref(), Some(&rc));

        let _ = store.apply_envelope(make_env(
            22,
            DaemonEvent::UserMessageAccepted {
                message_id: "msg-server-22".into(),
                history_seq: 22,
                sender: "user".into(),
                destination: "local_chat".into(),
                content: "Staging".into(),
                idempotency_key: Some(idem.clone()),
                source_surface: Some(ClientSurface::Desktop),
                bypasses_burst_crate: false,
                reply_context: Some(rc.clone()),
            },
        ));
        store.mark_send_accepted(
            "local_chat",
            &local_id,
            &idem,
            "msg-server-22".into(),
            EventCursor::new(1, 22),
        );
        let snap = store.snapshot();
        assert_eq!(snap.messages.len(), 1);
        assert_eq!(snap.messages[0].reply_context.as_ref(), Some(&rc));
        assert_eq!(snap.messages[0].project_id.as_deref(), Some("hazy-trade"));
    }

    #[test]
    fn sent_message_stays_at_bottom_after_hydrated_timeline_using_event_cursor_seq() {
        let mut store = DesktopStateStore::new(DesktopConfig::default());
        let now = Utc::now();
        store.set_chats(vec![ChatStackSummaryDto {
            destination: "local_chat".into(),
            title: "Main Chat".into(),
            message_count: 116,
            first_seq: 1,
            last_seq: 116,
            last_preview: "Previous reply".into(),
            created_at: now,
            updated_at: now,
        }]);
        // `/v1/chat/timeline` returns entries keyed by event-log cursor seq (e.g. 4950..5000).
        store.apply_timeline_page(ChatTimelinePage {
            destination: "local_chat".into(),
            entries: vec![
                ChatTimelineEntry {
                    message_id: "msg-prev-115".into(),
                    seq: 4950,
                    term: 1,
                    sender: "user".into(),
                    destination: "local_chat".into(),
                    content: "Earlier prompt".into(),
                    project_id: None,
                    lane: None,
                    widgets: vec![],
                    requires_reply: false,
                    kind: Some("user_message".into()),
                    source_surface: None,
                    reply_context: None,
                    origin_node: NodeId::from("node-1".to_string()),
                    created_at: now,
                },
                ChatTimelineEntry {
                    message_id: "msg-prev-116".into(),
                    seq: 5000,
                    term: 1,
                    sender: "assistant".into(),
                    destination: "local_chat".into(),
                    content: "Previous reply".into(),
                    project_id: None,
                    lane: Some("general".into()),
                    widgets: vec![],
                    requires_reply: false,
                    kind: None,
                    source_surface: None,
                    reply_context: None,
                    origin_node: NodeId::from("node-1".to_string()),
                    created_at: now,
                },
            ],
            has_more: true,
            oldest_seq: Some(4950),
            newest_seq: Some(5000),
            head_cursor: EventCursor::new(1, 5000),
        });
        store.mark_replay_complete(EventCursor::new(1, 5000));

        // 1. Optimistic send immediately appends at bottom.
        let (local_id, idem) =
            store.begin_optimistic_send("local_chat", "status please".into(), None);
        let snap_opt = store.snapshot();
        assert_eq!(snap_opt.messages.len(), 3);
        assert_eq!(snap_opt.messages[2].id, local_id);
        assert_eq!(snap_opt.messages[2].delivery_state, DeliveryState::Sending);

        // 2. RPC acceptance returns history_seq=117 and cursor=5001 BEFORE or AFTER WS echo.
        store.mark_send_accepted(
            "local_chat",
            &local_id,
            &idem,
            "msg-user-117".into(),
            EventCursor::new(1, 5001),
        );
        let snap_rpc = store.snapshot();
        assert_eq!(snap_rpc.messages.len(), 3);
        assert_eq!(snap_rpc.messages[2].id, "msg-user-117");
        assert_eq!(snap_rpc.messages[2].seq, 5001);
        assert_eq!(snap_rpc.messages[2].delivery_state, DeliveryState::Sent);

        // 3. Live WS UserMessageAccepted arrives with history_seq=117, event cursor=5001.
        let _ = store.apply_envelope(make_env(
            5001,
            DaemonEvent::UserMessageAccepted {
                message_id: "msg-user-117".into(),
                history_seq: 117,
                sender: "user".into(),
                destination: "local_chat".into(),
                content: "status please".into(),
                idempotency_key: Some(idem.clone()),
                source_surface: Some(ClientSurface::Desktop),
                bypasses_burst_crate: false,
                reply_context: None,
            },
        ));
        let snap_ws = store.snapshot();
        assert_eq!(snap_ws.messages.len(), 3);
        assert_eq!(snap_ws.messages[2].id, "msg-user-117");
        assert_eq!(snap_ws.messages[2].seq, 5001);
        assert_eq!(snap_ws.chats[0].last_seq, 117);
        assert_eq!(snap_ws.chats[0].last_preview, "status please");

        // 4. Subsequent assistant reply has history_seq=118, event cursor=5002 -> sorts last.
        let _ = store.apply_envelope(make_env(
            5002,
            DaemonEvent::OutboundDelivered {
                delivery_id: "d-118".into(),
                message_id: "msg-asst-118".into(),
                history_seq: 118,
                destination: "local_chat".into(),
                project_id: None,
                lane: "general".into(),
                content: "All systems green.".into(),
                widgets: vec![],
                items: vec![],
                requires_reply: false,
                composed: true,
                fallback_used: false,
                model: None,
                input_tokens: 0,
                output_tokens: 0,
                metadata_json: None,
            },
        ));

        let snap = store.snapshot();
        assert_eq!(snap.messages.len(), 4);
        assert_eq!(snap.messages[0].id, "msg-prev-115");
        assert_eq!(snap.messages[1].id, "msg-prev-116");
        assert_eq!(snap.messages[2].id, "msg-user-117");
        assert_eq!(snap.messages[2].seq, 5001);
        assert_eq!(snap.messages[3].id, "msg-asst-118");
        assert_eq!(snap.messages[3].seq, 5002);
        assert_eq!(snap.chats[0].last_seq, 118);
    }

    #[test]
    fn historical_replay_preserves_paginated_window_and_chat_count() {
        let mut store = DesktopStateStore::new(DesktopConfig::default());
        let now = Utc::now();
        store.set_chats(vec![ChatStackSummaryDto {
            destination: "local_chat".into(),
            title: "Main Chat".into(),
            message_count: 100,
            first_seq: 1,
            last_seq: 100,
            last_preview: "Latest reply".into(),
            created_at: now,
            updated_at: now,
        }]);
        store.apply_timeline_page(ChatTimelinePage {
            destination: "local_chat".into(),
            entries: vec![ChatTimelineEntry {
                message_id: "msg-100".into(),
                seq: 100,
                term: 1,
                sender: "assistant".into(),
                destination: "local_chat".into(),
                content: "Latest reply".into(),
                project_id: None,
                lane: Some("general".into()),
                widgets: vec![],
                requires_reply: false,
                kind: None,
                source_surface: None,
                reply_context: None,
                origin_node: NodeId::from("node-1".to_string()),
                created_at: now,
            }],
            has_more: true,
            oldest_seq: Some(61),
            newest_seq: Some(100),
            head_cursor: EventCursor::new(1, 1000),
        });

        // Replay an old message (seq 12 < oldest_seq 61) before replay completes.
        let _ = store.apply_envelope(make_env(
            12,
            DaemonEvent::UserMessageAccepted {
                message_id: "msg-12".into(),
                history_seq: 12,
                sender: "user".into(),
                destination: "local_chat".into(),
                content: "Very old message".into(),
                idempotency_key: None,
                source_surface: None,
                bypasses_burst_crate: false,
                reply_context: None,
            },
        ));

        let snap = store.snapshot();
        assert_eq!(snap.messages.len(), 1);
        assert_eq!(snap.messages[0].id, "msg-100");
        assert!(snap.has_more_history);
        assert_eq!(snap.chats[0].message_count, 100);
        assert_eq!(snap.chats[0].last_preview, "Latest reply");
    }

    #[test]
    fn attention_summary_reflects_canonical_execution_inbox_counts() {
        let mut store = DesktopStateStore::new(DesktopConfig::default());
        store.set_phase(ConnectionPhase::Connected, None);

        // Even with 0 pending_replies and 0 browser_handoffs, canonical execution_inbox drives
        // total_attention_count, critical_attention_count, tray_mood, and status_line.
        store.execution_inbox = Some(ExecutionInboxDto {
            total_count: 4,
            critical_count: 2,
            counts_by_category: BTreeMap::from([
                ("conflicting_change".into(), 2),
                ("completed_awaiting_inspection".into(), 2),
            ]),
            entries: vec![],
            curated_entries: vec![],
            steward_status: None,
            generated_at: Utc::now(),
        });

        let summary = store.attention_summary();
        assert_eq!(summary.total_attention_count, 4);
        assert_eq!(summary.critical_attention_count, 2);
        assert_eq!(summary.tray_mood, TrayMood::Attention);
        assert!(
            summary.status_line.contains("4 needs you"),
            "status_line should advertise canonical inbox count, got: {}",
            summary.status_line
        );

        // Clearing execution_inbox to 0 returns tray_mood to Online.
        store.execution_inbox = Some(ExecutionInboxDto {
            total_count: 0,
            critical_count: 0,
            counts_by_category: BTreeMap::new(),
            entries: vec![],
            curated_entries: vec![],
            steward_status: None,
            generated_at: Utc::now(),
        });
        let zero_summary = store.attention_summary();
        assert_eq!(zero_summary.total_attention_count, 0);
        assert_eq!(zero_summary.tray_mood, TrayMood::Online);
    }

    #[test]
    fn empty_or_unmatched_message_processing_failed_never_taints_unrelated_user_message() {
        let mut store = DesktopStateStore::new(DesktopConfig::default());
        let _ = store.apply_envelope(make_env(
            1,
            DaemonEvent::UserMessageAccepted {
                message_id: "msg-hazy-trade".into(),
                history_seq: 1,
                sender: "user".into(),
                destination: "local_chat".into(),
                content: "Discard it after the backup".into(),
                idempotency_key: None,
                source_surface: None,
                bypasses_burst_crate: true,
                reply_context: None,
            },
        ));

        // Background checkpoint failure with empty `message_ids` must NOT attach to the user bubble.
        let _ = store.apply_envelope(make_env(
            2,
            DaemonEvent::MessageProcessingFailed {
                message_ids: vec![],
                burst_id: Some("burst-bg-checkpoint".into()),
                destination: "local_chat".into(),
                stage: anvil_protocol::ChatProcessingStage::Responder,
                error: "harness runtime error: maximum turns (12) exceeded".into(),
                actionable_hint: "hint".into(),
                retryable: true,
                failed_at: Utc::now(),
            },
        ));

        let snap = store.snapshot();
        assert_eq!(snap.messages.len(), 1);
        assert!(
            snap.messages[0].processing_error.is_none(),
            "empty message_ids failure must never taint an unrelated user message"
        );

        // Explicit matching message_id MUST still attach cleanly.
        let _ = store.apply_envelope(make_env(
            3,
            DaemonEvent::MessageProcessingFailed {
                message_ids: vec!["msg-hazy-trade".into()],
                burst_id: Some("burst-real".into()),
                destination: "local_chat".into(),
                stage: anvil_protocol::ChatProcessingStage::Responder,
                error: "explicit failure".into(),
                actionable_hint: "retry hint".into(),
                retryable: true,
                failed_at: Utc::now(),
            },
        ));
        let snap2 = store.snapshot();
        assert_eq!(
            snap2.messages[0].processing_error.as_deref(),
            Some("explicit failure")
        );
    }
}
