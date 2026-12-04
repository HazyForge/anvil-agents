use std::sync::Arc;
use std::time::Duration;

use anvil_messages::{HistoryStore, InboundMessage, Sender, StoredMessage};
use anvil_tools::{HarnessFactoryId, OutboundComposerCapability};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use harness::openai::response_model;
use harness::prelude::*;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc, oneshot};
use uuid::Uuid;

use crate::capability_hook::{CapabilitySink, MiniFactoryCapabilityHook, emit_capability_step};
use crate::error::{CategorizerError, Result};
use crate::ports::SpeakerOutput;

const OUTBOUND_COMPOSER_PROMPT: &str = r#"You are Anvil Agents' Outbound Chat Bus Composer.
You receive two or more typed outbound updates published close together by Anvil components (progress reports, blockers, questions, or results) all headed to the same local Chat.
Combine them into ONE crisp, natural, easy-to-scan chat message for the user:
- Preserve EVERY distinct fact, project name/ID, work item ID, priority, blocker, result, and question/ask from every item. Never drop, invent, or silently merge away distinct details.
- Clearly keep any questions or asks actionable so the user can reply directly in Chat.
- Attribute each distinct update cleanly to its component or project using concise plain-text lines or short bullets (avoid raw Markdown tables).
- Keep it direct and free of redundant filler."#;

/// Typed classification for an outbound update published onto the shared [`OutboundChatBus`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboundKind {
    ProgressReport,
    Blocker,
    Question,
    Result,
}

impl OutboundKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ProgressReport => "progress_report",
            Self::Blocker => "blocker",
            Self::Question => "question",
            Self::Result => "result",
        }
    }

    pub fn short_badge(self) -> &'static str {
        match self {
            Self::ProgressReport => "PROG",
            Self::Blocker => "BLOCK",
            Self::Question => "ASK",
            Self::Result => "RES",
        }
    }
}

/// Destination for outbound delivery. Only `LocalChat` exists in this iteration.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboundDestination {
    #[default]
    LocalChat,
}

fn default_true() -> bool {
    true
}

/// A typed outbound item published by any Anvil component (General `Q`, `?` Lookback,
/// Project AI, Router, coding agent, or independent background worker) onto the shared bus.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboundItem {
    pub id: String,
    /// Producer identity, e.g. `"general_q"`, `"lookback_ai"`, `"project:scout"`, `"worker:hazy-trade"`.
    pub source_component: String,
    /// Visual/routing lane hint (`"general"`, `"project"`, `"unsure"`, `"new_project"`, `"background"`).
    pub lane: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burst_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_id: Option<String>,
    pub kind: OutboundKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub content: String,
    #[serde(default)]
    pub requires_reply: bool,
    #[serde(default)]
    pub destination: OutboundDestination,
    /// Whether this item may be grouped with other compatible items arriving in the same batching window.
    #[serde(default = "default_true")]
    pub batchable: bool,
    pub created_at: DateTime<Utc>,
}

impl OutboundItem {
    pub fn new(
        source_component: impl Into<String>,
        kind: OutboundKind,
        content: impl Into<String>,
    ) -> Self {
        let src = source_component.into();
        let lane = if src == "general_q" {
            "general".to_string()
        } else if src == "lookback_ai" {
            "unsure".to_string()
        } else if src.starts_with("project:") {
            "project".to_string()
        } else {
            "background".to_string()
        };
        let requires_reply = matches!(kind, OutboundKind::Question | OutboundKind::Blocker);
        Self {
            id: format!("out-{}", &Uuid::new_v4().simple().to_string()[..12]),
            source_component: src,
            lane,
            project_id: None,
            burst_id: None,
            work_id: None,
            kind,
            title: None,
            content: content.into(),
            requires_reply,
            destination: OutboundDestination::LocalChat,
            batchable: true,
            created_at: Utc::now(),
        }
    }

    pub fn progress_report(
        source_component: impl Into<String>,
        content: impl Into<String>,
    ) -> Self {
        Self::new(source_component, OutboundKind::ProgressReport, content)
    }

    pub fn blocker(source_component: impl Into<String>, content: impl Into<String>) -> Self {
        Self::new(source_component, OutboundKind::Blocker, content)
    }

    pub fn question(source_component: impl Into<String>, content: impl Into<String>) -> Self {
        Self::new(source_component, OutboundKind::Question, content)
    }

    pub fn result(source_component: impl Into<String>, content: impl Into<String>) -> Self {
        Self::new(source_component, OutboundKind::Result, content)
    }

    pub fn with_lane(mut self, lane: impl Into<String>) -> Self {
        self.lane = lane.into();
        self
    }

    pub fn with_project(mut self, project_id: impl Into<String>) -> Self {
        self.project_id = Some(project_id.into());
        self
    }

    pub fn with_burst(mut self, burst_id: impl Into<String>) -> Self {
        self.burst_id = Some(burst_id.into());
        self
    }

    pub fn with_work(mut self, work_id: impl Into<String>) -> Self {
        self.work_id = Some(work_id.into());
        self
    }

    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn with_requires_reply(mut self, requires_reply: bool) -> Self {
        self.requires_reply = requires_reply;
        self
    }

    pub fn with_batchable(mut self, batchable: bool) -> Self {
        self.batchable = batchable;
        self
    }

    /// Two outbound items are compatible for grouping when both opt into batching
    /// and target the same destination (`LocalChat`), even across different components or kinds.
    pub fn is_compatible_with(&self, other: &Self) -> bool {
        self.batchable && other.batchable && self.destination == other.destination
    }
}

/// How an outbound batch was delivered into local Chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboundDeliveryMode {
    /// Single item arrived alone in the batching window — delivered unchanged without calling an LLM.
    Passthrough,
    /// Two or more compatible items grouped and composed via one real LLM call.
    Composed,
    /// Composer LLM call failed (or unavailable) — originals delivered verbatim without loss.
    FallbackOriginals,
}

impl OutboundDeliveryMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Passthrough => "passthrough",
            Self::Composed => "composed",
            Self::FallbackOriginals => "fallback_originals",
        }
    }
}

/// Short, bounded batching window tuning for the shared [`OutboundChatBus`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboundBatchConfig {
    /// Short quiet window after each item arrives before flushing the bus batch.
    pub quiet_window_ms: u64,
    /// Hard upper bound from the first item in a batch to keep latency bounded.
    pub max_window_ms: u64,
    /// Maximum items coalesced into one composed outbound update.
    pub max_items: usize,
}

impl Default for OutboundBatchConfig {
    fn default() -> Self {
        Self {
            quiet_window_ms: 800,
            max_window_ms: 2000,
            max_items: 6,
        }
    }
}

impl OutboundBatchConfig {
    pub fn validate(&self) -> Result<()> {
        if self.max_items == 0 {
            return Err(CategorizerError::Outbound(
                "outbound max_items must be >= 1".to_string(),
            ));
        }
        if self.max_window_ms < self.quiet_window_ms {
            return Err(CategorizerError::Outbound(
                "outbound max_window_ms must be >= quiet_window_ms".to_string(),
            ));
        }
        Ok(())
    }
}

/// Delivery receipt emitted when a passthrough, composed, or fallback outbound reply reaches Chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboundDelivery {
    pub batch_id: String,
    pub mode: OutboundDeliveryMode,
    pub items: Vec<OutboundItem>,
    pub composed: bool,
    pub fallback_used: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub message_id: String,
    pub seq: u64,
    pub lane: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burst_id: Option<String>,
    pub content: String,
}

/// Real-time lifecycle events emitted by [`OutboundChatBus`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum OutboundBusEvent {
    /// A component published a typed outbound item onto the shared bus.
    ItemQueued {
        item: OutboundItem,
        pending_count: usize,
        quiet_window_ms: u64,
        max_window_ms: u64,
    },
    /// Two or more compatible items are being composed by a real LLM call at the Composer building.
    ComposeStarted {
        batch_id: String,
        call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        items: Vec<OutboundItem>,
    },
    /// Composer LLM call succeeded with real model attribution and token usage.
    ComposeCompleted {
        batch_id: String,
        call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        input_tokens: u64,
        output_tokens: u64,
        item_count: usize,
        output_preview: String,
    },
    /// Composer LLM call failed; the bus falls back to delivering the originals unchanged.
    ComposeFailed {
        batch_id: String,
        call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        error: String,
        item_count: usize,
    },
    /// Outbound update persisted directly to local Chat (`HistoryStore`) without entering input ingress.
    BatchDelivered(OutboundDelivery),
    /// Real hook, contract, or tool execution began on the Outbound Composer mini harness factory.
    FactoryCapabilityStarted {
        factory_id: String,
        call_id: String,
        invocation_id: String,
        capability_name: String,
        capability_kind: String,
        arguments_summary: String,
    },
    /// Real hook, contract, or tool execution completed on the Outbound Composer mini harness factory.
    FactoryCapabilityCompleted {
        factory_id: String,
        call_id: String,
        invocation_id: String,
        capability_name: String,
        capability_kind: String,
        success: bool,
        result_summary: String,
    },
}

/// Shared publish abstraction implemented by [`OutboundChatBus`] so any Anvil component
/// (pipeline handlers, background project agents, monitors, HTTP endpoints) can publish
/// typed updates to local Chat independently of user requests finishing.
#[async_trait]
pub trait OutboundPublisher: Send + Sync {
    async fn publish(&self, item: OutboundItem) -> Result<String>;
}

/// Pluggable LLM composer invoked ONLY when two or more compatible items land in the same
/// outbound batching window.
#[async_trait]
pub trait OutboundComposer: Send + Sync {
    /// Configured model identifier if known (`None` renders explicitly as `unknown`).
    fn model_name(&self) -> Option<&str> {
        None
    }

    async fn compose(
        &self,
        items: &[OutboundItem],
        history_tail: &[StoredMessage],
    ) -> Result<SpeakerOutput>;

    async fn compose_with_events(
        &self,
        items: &[OutboundItem],
        history_tail: &[StoredMessage],
        _call_id: &str,
        _events: Option<&broadcast::Sender<OutboundBusEvent>>,
    ) -> Result<SpeakerOutput> {
        self.compose(items, history_tail).await
    }
}

/// Real LLM-backed [`OutboundComposer`] built on bare [`harness::Harness`].
pub struct HarnessOutboundComposer<M: Model + Clone + 'static> {
    model: M,
}

impl<M: Model + Clone + 'static> HarnessOutboundComposer<M> {
    pub fn new(model: M) -> Self {
        Self { model }
    }

    async fn run_compose(
        &self,
        items: &[OutboundItem],
        history_tail: &[StoredMessage],
        call_id: &str,
        events: Option<&broadcast::Sender<OutboundBusEvent>>,
    ) -> Result<SpeakerOutput> {
        let sink = events.cloned().map(CapabilitySink::Outbound);
        let mut prompt = String::new();
        if !history_tail.is_empty() {
            prompt.push_str("## Recent Local Chat Context\n");
            for m in history_tail.iter().rev().take(4).rev() {
                prompt.push_str(&format!("- [{}] {}\n", m.sender, m.content));
            }
            prompt.push('\n');
        }
        prompt.push_str(&format!(
            "## Outbound Items To Compose ({} compatible items)\n",
            items.len()
        ));
        for (idx, item) in items.iter().enumerate() {
            prompt.push_str(&format!(
                "{}. [{}] source=`{}`",
                idx + 1,
                item.kind.as_str(),
                item.source_component
            ));
            if let Some(pid) = &item.project_id {
                prompt.push_str(&format!(" project=`{pid}`"));
            }
            if let Some(wid) = &item.work_id {
                prompt.push_str(&format!(" work=`{wid}`"));
            }
            if item.requires_reply {
                prompt.push_str(" requires_reply=true");
            }
            if let Some(title) = &item.title {
                prompt.push_str(&format!(" title=\"{title}\""));
            }
            prompt.push('\n');
            prompt.push_str(item.content.trim());
            prompt.push_str("\n\n");
        }
        prompt.push_str(
            "Compose ONE concise local Chat message keeping every distinct fact, project/work identifier, blocker, and ask:",
        );

        emit_capability_step(
            sink.as_ref(),
            HarnessFactoryId::OutboundComposer,
            call_id,
            OutboundComposerCapability::BatchItemsPrompt.descriptor(),
            format!(
                "{} item(s) · {} history msg(s)",
                items.len(),
                history_tail.len()
            ),
            true,
            format!("batch prompt built ({} chars)", prompt.len()),
        );

        let mut builder = Harness::builder(self.model.clone())
            .system_prompt(OUTBOUND_COMPOSER_PROMPT)
            .max_turns(2);
        if let Some(s) = sink {
            builder = builder.hook(MiniFactoryCapabilityHook::new(
                HarnessFactoryId::OutboundComposer,
                call_id,
                OutboundComposerCapability::ComposeTurnHook.descriptor(),
                s,
            ));
        }
        let h = builder.build()?;
        let out = h.run(prompt).await?;
        let model = response_model(&out.final_message)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let configured = self.model.name().trim();
                if configured.is_empty() {
                    None
                } else {
                    Some(configured)
                }
            })
            .map(str::to_string);

        Ok(SpeakerOutput {
            content: out.final_message.content.trim().to_string(),
            model,
            input_tokens: out.usage.input_tokens,
            output_tokens: out.usage.output_tokens,
        })
    }
}

#[async_trait]
impl<M: Model + Clone + 'static> OutboundComposer for HarnessOutboundComposer<M> {
    fn model_name(&self) -> Option<&str> {
        let name = self.model.name().trim();
        if name.is_empty() { None } else { Some(name) }
    }

    async fn compose(
        &self,
        items: &[OutboundItem],
        history_tail: &[StoredMessage],
    ) -> Result<SpeakerOutput> {
        self.run_compose(items, history_tail, "compose", None).await
    }

    async fn compose_with_events(
        &self,
        items: &[OutboundItem],
        history_tail: &[StoredMessage],
        call_id: &str,
        events: Option<&broadcast::Sender<OutboundBusEvent>>,
    ) -> Result<SpeakerOutput> {
        self.run_compose(items, history_tail, call_id, events).await
    }
}

enum OutboundCommand {
    Publish(OutboundItem),
    Flush(oneshot::Sender<Vec<OutboundDelivery>>),
    Shutdown(oneshot::Sender<Vec<OutboundDelivery>>),
}

/// Shared Outbound Chat Bus:
/// - Accepts typed updates (`ProgressReport`, `Blocker`, `Question`, `Result`) from any component
///   at any time, including background tasks independent of user requests.
/// - Applies a short, bounded batching window:
///   * 1 item -> delivered unchanged directly to local Chat with ZERO composer LLM call.
///   * 2+ compatible items -> composed into ONE update via ONE LLM call, preserving distinct
///     facts and asks, falling back to delivering the originals verbatim if composing fails.
/// - Writes directly to [`HistoryStore`] (`Sender::Assistant`) and NEVER feeds delivered output
///   back into `MessageIngress` / `BurstHandle` / `Categorizer`.
#[derive(Clone)]
pub struct OutboundChatBus {
    tx: mpsc::UnboundedSender<OutboundCommand>,
    events: broadcast::Sender<OutboundBusEvent>,
    config: OutboundBatchConfig,
    composer_model: Option<String>,
}

impl OutboundChatBus {
    pub fn spawn(
        history: Arc<dyn HistoryStore>,
        composer: Option<Arc<dyn OutboundComposer>>,
        config: OutboundBatchConfig,
    ) -> Result<Self> {
        config.validate()?;
        let composer_model = composer
            .as_ref()
            .and_then(|c| c.model_name())
            .map(str::to_string);
        let (tx, rx) = mpsc::unbounded_channel();
        let (events, _) = broadcast::channel(256);
        let events_bg = events.clone();

        tokio::spawn(run_outbound_bus_loop(
            history,
            composer,
            config,
            rx,
            events_bg,
        ));

        Ok(Self {
            tx,
            events,
            config,
            composer_model,
        })
    }

    pub fn config(&self) -> OutboundBatchConfig {
        self.config
    }

    pub fn composer_model_name(&self) -> Option<&str> {
        self.composer_model.as_deref()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<OutboundBusEvent> {
        self.events.subscribe()
    }

    /// Publish a typed [`OutboundItem`] onto the shared bus (returns its unique item ID).
    pub async fn publish(&self, item: OutboundItem) -> Result<String> {
        if item.content.trim().is_empty() {
            return Err(CategorizerError::Outbound(
                "outbound item content must not be empty".to_string(),
            ));
        }
        let id = item.id.clone();
        self.tx
            .send(OutboundCommand::Publish(item))
            .map_err(|_| CategorizerError::Outbound("outbound chat bus is closed".into()))?;
        Ok(id)
    }

    /// Immediately flush any queued outbound items and return all resulting deliveries.
    pub async fn flush_now(&self) -> Vec<OutboundDelivery> {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self.tx.send(OutboundCommand::Flush(reply_tx)).is_err() {
            return Vec::new();
        }
        reply_rx.await.unwrap_or_default()
    }

    /// Flush remaining queued items and stop the bus loop cleanly.
    pub async fn shutdown(&self) -> Vec<OutboundDelivery> {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self.tx.send(OutboundCommand::Shutdown(reply_tx)).is_err() {
            return Vec::new();
        }
        reply_rx.await.unwrap_or_default()
    }
}

#[async_trait]
impl OutboundPublisher for OutboundChatBus {
    async fn publish(&self, item: OutboundItem) -> Result<String> {
        OutboundChatBus::publish(self, item).await
    }
}

/// Partition pending items into compatible groups preserving arrival order.
/// All `batchable` items sharing the same destination group together (even across different components).
fn partition_compatible_groups(items: Vec<OutboundItem>) -> Vec<Vec<OutboundItem>> {
    let mut groups: Vec<Vec<OutboundItem>> = Vec::new();
    for item in items {
        if let Some(existing) = groups
            .iter_mut()
            .find(|g| g.first().is_some_and(|head| head.is_compatible_with(&item)))
        {
            existing.push(item);
        } else {
            groups.push(vec![item]);
        }
    }
    groups
}

async fn run_outbound_bus_loop(
    history: Arc<dyn HistoryStore>,
    composer: Option<Arc<dyn OutboundComposer>>,
    config: OutboundBatchConfig,
    mut rx: mpsc::UnboundedReceiver<OutboundCommand>,
    events: broadcast::Sender<OutboundBusEvent>,
) {
    let mut pending: Vec<OutboundItem> = Vec::new();
    let mut quiet_deadline: Option<tokio::time::Instant> = None;
    let mut max_deadline: Option<tokio::time::Instant> = None;

    let quiet_dur = Duration::from_millis(config.quiet_window_ms);
    let max_dur = Duration::from_millis(config.max_window_ms);

    loop {
        if pending.is_empty() {
            match rx.recv().await {
                Some(OutboundCommand::Publish(item)) => {
                    let now = tokio::time::Instant::now();
                    let batchable = item.batchable;
                    pending.push(item.clone());
                    let _ = events.send(OutboundBusEvent::ItemQueued {
                        item,
                        pending_count: pending.len(),
                        quiet_window_ms: config.quiet_window_ms,
                        max_window_ms: config.max_window_ms,
                    });
                    if pending.len() >= config.max_items || !batchable || quiet_dur.is_zero() {
                        let batch = std::mem::take(&mut pending);
                        quiet_deadline = None;
                        max_deadline = None;
                        let _ =
                            deliver_pending(&history, composer.as_deref(), &events, batch).await;
                    } else {
                        quiet_deadline = Some(now + quiet_dur);
                        max_deadline = Some(now + max_dur);
                    }
                }
                Some(OutboundCommand::Flush(reply)) => {
                    let _ = reply.send(Vec::new());
                }
                Some(OutboundCommand::Shutdown(reply)) => {
                    let _ = reply.send(Vec::new());
                    break;
                }
                None => break,
            }
            continue;
        }

        let deadline = match (quiet_deadline, max_deadline) {
            (Some(q), Some(m)) if m < q => m,
            (Some(q), _) => q,
            (None, Some(m)) => m,
            (None, None) => tokio::time::Instant::now(),
        };

        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => {
                let batch = std::mem::take(&mut pending);
                quiet_deadline = None;
                max_deadline = None;
                let _ = deliver_pending(&history, composer.as_deref(), &events, batch).await;
            }
            cmd = rx.recv() => {
                match cmd {
                    Some(OutboundCommand::Publish(item)) => {
                        let now = tokio::time::Instant::now();
                        pending.push(item.clone());
                        let _ = events.send(OutboundBusEvent::ItemQueued {
                            item,
                            pending_count: pending.len(),
                            quiet_window_ms: config.quiet_window_ms,
                            max_window_ms: config.max_window_ms,
                        });
                        if pending.len() >= config.max_items {
                            let batch = std::mem::take(&mut pending);
                            quiet_deadline = None;
                            max_deadline = None;
                            let _ = deliver_pending(&history, composer.as_deref(), &events, batch).await;
                        } else {
                            // Extend quiet window while keeping max_deadline anchored to the first item.
                            quiet_deadline = Some(now + quiet_dur);
                        }
                    }
                    Some(OutboundCommand::Flush(reply)) => {
                        let batch = std::mem::take(&mut pending);
                        quiet_deadline = None;
                        max_deadline = None;
                        let delivered = deliver_pending(&history, composer.as_deref(), &events, batch).await;
                        let _ = reply.send(delivered);
                    }
                    Some(OutboundCommand::Shutdown(reply)) => {
                        let batch = std::mem::take(&mut pending);
                        let delivered = deliver_pending(&history, composer.as_deref(), &events, batch).await;
                        let _ = reply.send(delivered);
                        break;
                    }
                    None => {
                        let batch = std::mem::take(&mut pending);
                        let _ = deliver_pending(&history, composer.as_deref(), &events, batch).await;
                        break;
                    }
                }
            }
        }
    }
}

async fn deliver_pending(
    history: &Arc<dyn HistoryStore>,
    composer: Option<&dyn OutboundComposer>,
    events: &broadcast::Sender<OutboundBusEvent>,
    items: Vec<OutboundItem>,
) -> Vec<OutboundDelivery> {
    if items.is_empty() {
        return Vec::new();
    }

    let groups = partition_compatible_groups(items);
    let mut out = Vec::new();

    for group in groups {
        let batch_id = format!("out-batch-{}", &Uuid::new_v4().simple().to_string()[..10]);
        if group.len() == 1 {
            // Single item -> deliver verbatim with ZERO extra LLM call!
            let item = group.into_iter().next().expect("non-empty group");
            if let Some(d) = deliver_single_unchanged(
                history,
                events,
                batch_id,
                item,
                OutboundDeliveryMode::Passthrough,
                false,
                None,
            )
            .await
            {
                out.push(d);
            }
            continue;
        }

        // 2+ compatible items -> ONE real LLM call via OutboundComposer; fallback to originals on error!
        let call_id = format!("compose-{batch_id}");
        let configured_model = composer.and_then(|c| c.model_name()).map(str::to_string);
        let _ = events.send(OutboundBusEvent::ComposeStarted {
            batch_id: batch_id.clone(),
            call_id: call_id.clone(),
            model: configured_model.clone(),
            items: group.clone(),
        });

        let history_tail = history.recent(6).await.unwrap_or_default();
        let compose_res = match composer {
            Some(c) => match c
                .compose_with_events(&group, &history_tail, &call_id, Some(events))
                .await
            {
                Ok(out) if !out.content.trim().is_empty() => Ok(out),
                Ok(_) => Err("outbound composer returned empty content".to_string()),
                Err(e) => Err(e.to_string()),
            },
            None => Err("no outbound composer LLM configured".to_string()),
        };

        match compose_res {
            Ok(composed) => {
                let actual_model = composed.model.or(configured_model);
                let content = composed.content.trim().to_string();
                let _ = events.send(OutboundBusEvent::ComposeCompleted {
                    batch_id: batch_id.clone(),
                    call_id: call_id.clone(),
                    model: actual_model.clone(),
                    input_tokens: composed.input_tokens,
                    output_tokens: composed.output_tokens,
                    item_count: group.len(),
                    output_preview: content.clone(),
                });

                // Write directly to local Chat HistoryStore (NEVER back into MessageIngress!)
                if let Ok(stored) = history
                    .append(InboundMessage::new(Sender::Assistant, content))
                    .await
                {
                    let any_requires_reply = group.iter().any(|i| i.requires_reply);
                    let unique_project = {
                        let first_pid = group.first().and_then(|i| i.project_id.clone());
                        if first_pid.is_some()
                            && group.iter().all(|i| i.project_id == first_pid)
                        {
                            first_pid
                        } else {
                            None
                        }
                    };
                    let burst_id = group.iter().find_map(|i| i.burst_id.clone());
                    let lane = if any_requires_reply {
                        "bus_clarify".to_string()
                    } else {
                        "bus".to_string()
                    };

                    let delivery = OutboundDelivery {
                        batch_id,
                        mode: OutboundDeliveryMode::Composed,
                        items: group,
                        composed: true,
                        fallback_used: false,
                        fallback_error: None,
                        model: actual_model,
                        input_tokens: composed.input_tokens,
                        output_tokens: composed.output_tokens,
                        message_id: stored.id.to_string(),
                        seq: stored.seq,
                        lane,
                        project_id: unique_project,
                        burst_id,
                        content: stored.content,
                    };
                    let _ = events.send(OutboundBusEvent::BatchDelivered(delivery.clone()));
                    out.push(delivery);
                }
            }
            Err(err) => {
                let _ = events.send(OutboundBusEvent::ComposeFailed {
                    batch_id: batch_id.clone(),
                    call_id,
                    model: configured_model,
                    error: err.clone(),
                    item_count: group.len(),
                });

                // Fall back to delivering each original item verbatim so zero facts or asks are lost.
                for (idx, item) in group.into_iter().enumerate() {
                    let fb_batch_id = format!("{batch_id}-fb{idx}");
                    if let Some(d) = deliver_single_unchanged(
                        history,
                        events,
                        fb_batch_id,
                        item,
                        OutboundDeliveryMode::FallbackOriginals,
                        true,
                        Some(err.clone()),
                    )
                    .await
                    {
                        out.push(d);
                    }
                }
            }
        }
    }

    out
}

async fn deliver_single_unchanged(
    history: &Arc<dyn HistoryStore>,
    events: &broadcast::Sender<OutboundBusEvent>,
    batch_id: String,
    item: OutboundItem,
    mode: OutboundDeliveryMode,
    fallback_used: bool,
    fallback_error: Option<String>,
) -> Option<OutboundDelivery> {
    // Persist directly to HistoryStore (Sender::Assistant) — NEVER feed back into MessageIngress!
    let stored = history
        .append(InboundMessage::new(Sender::Assistant, item.content.clone()))
        .await
        .ok()?;

    let delivery = OutboundDelivery {
        batch_id,
        mode,
        lane: item.lane.clone(),
        project_id: item.project_id.clone(),
        burst_id: item.burst_id.clone(),
        items: vec![item],
        composed: false,
        fallback_used,
        fallback_error,
        model: None,
        input_tokens: 0,
        output_tokens: 0,
        message_id: stored.id.to_string(),
        seq: stored.seq,
        content: stored.content,
    };
    let _ = events.send(OutboundBusEvent::BatchDelivered(delivery.clone()));
    Some(delivery)
}
