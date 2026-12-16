//! Event-Driven LLM Inbox Steward AI (`inbox_steward`, `HarnessFactoryId::InboxSteward`).
//!
//! Parallel to `OutboundChatBus` (`SLOT_OUTBOUND_COMPOSER`), the Inbox Steward runs on the
//! writable Leader strictly on write/answer events (never on `GET /api/inbox` reads):
//! 1. Coalesces rapid inbox-mutating bursts (`coalesce_window_ms`, default 1.5s).
//! 2. Runs a 0-LLM fingerprint & overlap pre-gate so unchanged or single-item inboxes with no
//!    active Inbox Laws spend **0 tokens**.
//! 3. Invokes `HarnessInboxStewardAgent` (`SLOT_INBOX_STEWARD`) with compact open-entry metadata,
//!    recent 24h operator answers/dismissals, and active Composable Context **Inbox Laws**
//!    (`ContextTarget::InboxSteward` / `ContextResponsibility::InboxTriage`).
//! 4. Enforces hard runtime safety guardrails (never suppresses `browser_handoff`, `sync_conflict`,
//!    or `cluster_reconciliation` without an explicit Law; never overrides `user_restored` pins;
//!    never auto-approves reviews unless opted in + verified evidence exists).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anvil_categorizer::{
    CachedTokensHook, CategorizerEvent, ClauseIntent, DynamicModel, ProjectFloorTrigger,
    ProjectOrganizeRequest, SLOT_INBOX_STEWARD,
};
use anvil_projects::ProjectId;
use anvil_protocol::{
    DaemonEvent, ExecutionSpanDto, ExecutionToolCallDto, InboxActionDto, InboxCategory,
    InboxCurationDecisionKind, InboxCurationRecordDto, InboxEntryDto, InboxSeverity,
    InboxStewardConfigDto, InboxStewardStatusDto, QuestionPromptDto, QuestionPromptStatus,
};
use anvil_tools::{
    CapabilityKind, CompositionRole, HarnessFactoryId, InboxStewardTool,
    compose_contexts_for_target,
};
use async_trait::async_trait;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use harness::prelude::*;
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc, oneshot};
use uuid::Uuid;

use crate::error::{Result, RuntimeError};
use crate::inbox_ingress::{compute_inbox_state_fingerprint, format_prompt_answer_summary};
use crate::runtime::AnvilRuntime;

const INBOX_STEWARD_MAX_TURNS: usize = 8;

pub(crate) const INBOX_STEWARD_SYSTEM_PROMPT: &str = r#"You are Anvil Agents' Inbox Steward AI (`inbox_steward`), the intelligent curator guarding the operator's Execution Inbox.

Your mission is to keep the Execution Inbox razor-sharp, duplicate-free, well-grouped, and aligned with the operator's standing Inbox Laws—never letting redundant prompts, stale questions, or noisy review dumps drown out real decisions.

Core Rules:
1. ALWAYS call `inspect_open_inbox` first to inspect the live open entries, recent 24h operator answers/dismissals, active curations, and active Inbox Laws.
2. COLLAPSE SEMANTIC DUPLICATES (`supersede_entries`):
   - Whenever 2+ open entries ask essentially the same question or surface the same issue for the same project (even with different phrasing, e.g. "HazyTrade worktree cleanup" vs. "Preserve detached HazyTrade worktrees?"), keep the newest/most complete entry (`keep_id`) and supersede the older duplicate(s) (`drop_ids`).
   - Never collapse entries belonging to different projects unless both are truly identical global alerts.
3. ANSWER-TRIGGERED SIBLING CLEANUP (`resolve_from_answer`):
   - Check `recent_resolved_prompts` (last 24h). If an open question/pending-reply is clearly a duplicate or already settled by an answer the operator just gave, resolve it cleanly referencing that prompt ID and explain why in `reason`.
4. BUNDLE REPETITIVE NOISE (`bundle_entries`):
   - When 2+ `completed_awaiting_inspection` work items accumulate for the same project, bundle them per project into ONE clean card (e.g. `group_key="review_batch:<project_id>"`) with a crisp title and bullet-free summary so the operator can review or batch-approve them in one click.
   - When 2+ repeated `failed_task` entries represent the same recurring subsystem/goal failure, bundle them cleanly.
   - NEVER bundle interactive questions (`question_awaiting_answer`), `browser_handoff`, `sync_conflict`, or `cluster_reconciliation`.
5. CLARIFY & PRIORITIZE (`reprioritize_entry`):
   - Only adjust severity/title/summary when genuinely needed (e.g. clarifying jargon or honoring an Inbox Law). ALWAYS preserve exact project IDs, URLs, device codes, and choices verbatim.
6. HARD SAFETY GUARDRAILS:
   - NEVER call `snooze_or_suppress_entry` on `browser_handoff`, `sync_conflict`, or `cluster_reconciliation` unless an explicit active Inbox Law authorizes it.
   - NEVER re-curate an entry marked `user_restored=true`.
   - NEVER call `auto_approve_review_work` unless `allow_auto_approve_reviews=true` OR an active Inbox Law explicitly instructs auto-approving verified read-only reviews.
7. BE CONCISE & CONSERVATIVE:
   - If the inbox is already clean, make 0 mutating tool calls and finish immediately with a 1-sentence summary."#;

/// Trigger dispatched onto the coalescing [`InboxStewardCoordinator`] loop.
pub enum InboxStewardTrigger {
    Event {
        reason: String,
        urgent_answer: bool,
    },
    Manual {
        force: bool,
        reply: oneshot::Sender<Result<InboxStewardStatusDto>>,
    },
}

/// Shared runtime handle holding Inbox Steward config, live telemetry, fingerprint watermark,
/// and the coalesced trigger channel.
#[derive(Clone)]
pub struct InboxStewardCoordinator {
    config: Arc<RwLock<InboxStewardConfigDto>>,
    status: Arc<RwLock<InboxStewardStatusDto>>,
    last_fingerprint: Arc<RwLock<Option<String>>>,
    last_sweep_at: Arc<RwLock<Option<DateTime<Utc>>>>,
    trigger_tx: Arc<RwLock<Option<mpsc::UnboundedSender<InboxStewardTrigger>>>>,
}

impl InboxStewardCoordinator {
    pub fn new(initial_config: InboxStewardConfigDto, active_model: Option<String>) -> Self {
        let clamped = initial_config.clamped();
        let enabled = clamped.enabled;
        Self {
            config: Arc::new(RwLock::new(clamped)),
            status: Arc::new(RwLock::new(InboxStewardStatusDto {
                enabled,
                active_model,
                ..InboxStewardStatusDto::default()
            })),
            last_fingerprint: Arc::new(RwLock::new(None)),
            last_sweep_at: Arc::new(RwLock::new(None)),
            trigger_tx: Arc::new(RwLock::new(None)),
        }
    }

    pub fn config(&self) -> InboxStewardConfigDto {
        self.config.read().expect("inbox_steward config lock").clone()
    }

    pub fn set_config(&self, cfg: InboxStewardConfigDto) -> InboxStewardConfigDto {
        let clamped = cfg.clamped();
        *self.config.write().expect("inbox_steward config lock") = clamped.clone();
        self.status.write().expect("inbox_steward status lock").enabled = clamped.enabled;
        // Invalidate fingerprint so policy updates take effect on the next pass.
        *self
            .last_fingerprint
            .write()
            .expect("inbox_steward fp lock") = None;
        clamped
    }

    pub fn status(&self, active_curations_count: usize, active_model: Option<String>) -> InboxStewardStatusDto {
        let mut st = self.status.read().expect("inbox_steward status lock").clone();
        st.enabled = self.config().enabled;
        st.active_curations_count = active_curations_count;
        if active_model.is_some() {
            st.active_model = active_model;
        }
        st
    }

    pub fn invalidate_fingerprint(&self) {
        *self
            .last_fingerprint
            .write()
            .expect("inbox_steward fp lock") = None;
    }

    pub fn register_sender(&self, tx: mpsc::UnboundedSender<InboxStewardTrigger>) {
        *self
            .trigger_tx
            .write()
            .expect("inbox_steward trigger_tx lock") = Some(tx);
    }

    pub fn notify_event(&self, reason: impl Into<String>, urgent_answer: bool) {
        if !self.config().enabled {
            return;
        }
        if let Some(tx) = self
            .trigger_tx
            .read()
            .expect("inbox_steward trigger_tx lock")
            .as_ref()
        {
            let _ = tx.send(InboxStewardTrigger::Event {
                reason: reason.into(),
                urgent_answer,
            });
        }
    }

    pub async fn request_manual_curation(
        &self,
        runtime: &AnvilRuntime,
        force: bool,
    ) -> Result<InboxStewardStatusDto> {
        let tx_opt = self
            .trigger_tx
            .read()
            .expect("inbox_steward trigger_tx lock")
            .clone();
        if let Some(tx) = tx_opt {
            let (reply_tx, reply_rx) = oneshot::channel();
            if tx
                .send(InboxStewardTrigger::Manual {
                    force,
                    reply: reply_tx,
                })
                .is_ok()
                && let Ok(res) = reply_rx.await
            {
                return res;
            }
        }
        // Fallback inline execution (e.g. headless test harness without background loops).
        run_inbox_steward_pass(runtime, "manual_curate", force, true, None).await
    }

    fn check_and_record_skip(&self, fingerprint: &str) -> bool {
        let same = self
            .last_fingerprint
            .read()
            .expect("inbox_steward fp lock")
            .as_deref()
            == Some(fingerprint);
        if same {
            self.status
                .write()
                .expect("inbox_steward status lock")
                .total_zero_llm_skips += 1;
        }
        same
    }

    fn record_zero_llm_skip(&self, fingerprint: String, note: &str) {
        *self
            .last_fingerprint
            .write()
            .expect("inbox_steward fp lock") = Some(fingerprint);
        let mut st = self.status.write().expect("inbox_steward status lock");
        st.total_zero_llm_skips += 1;
        st.last_summary = Some(note.to_string());
    }

    fn is_within_min_interval(&self, now: DateTime<Utc>, min_secs: u64) -> bool {
        self.last_sweep_at
            .read()
            .expect("inbox_steward sweep lock")
            .is_some_and(|prev| (now - prev).num_seconds() < min_secs as i64)
    }

    fn mark_running(&self, running: bool, model: Option<String>) {
        let mut st = self.status.write().expect("inbox_steward status lock");
        st.running = running;
        if model.is_some() {
            st.active_model = model;
        }
    }

    fn record_completed(
        &self,
        fingerprint: String,
        model: String,
        summary: String,
        input_tokens: u64,
        output_tokens: u64,
        now: DateTime<Utc>,
    ) {
        *self
            .last_fingerprint
            .write()
            .expect("inbox_steward fp lock") = Some(fingerprint);
        *self
            .last_sweep_at
            .write()
            .expect("inbox_steward sweep lock") = Some(now);
        let mut st = self.status.write().expect("inbox_steward status lock");
        st.running = false;
        st.active_model = Some(model);
        st.last_run_at = Some(now);
        st.last_summary = Some(summary);
        st.last_error = None;
        st.total_passes += 1;
        st.last_input_tokens = input_tokens;
        st.last_output_tokens = output_tokens;
    }

    fn record_failed(&self, err: String, now: DateTime<Utc>) {
        *self
            .last_sweep_at
            .write()
            .expect("inbox_steward sweep lock") = Some(now);
        let mut st = self.status.write().expect("inbox_steward status lock");
        st.running = false;
        st.last_run_at = Some(now);
        st.last_error = Some(err);
    }
}

/// Hard safety classification: entries that must NEVER be silently snoozed/suppressed or bundled
/// unless explicitly authorized by an operator-defined Inbox Law.
pub fn is_protected_critical_entry(entry: &InboxEntryDto) -> bool {
    entry.id.starts_with("browser_handoff:")
        || entry.id.starts_with("sync_conflict:")
        || entry.id == "cluster_reconciliation"
}

fn severity_rank(sev: InboxSeverity) -> u8 {
    match sev {
        InboxSeverity::Critical => 0,
        InboxSeverity::High => 1,
        InboxSeverity::Normal => 2,
        InboxSeverity::Low => 3,
    }
}

/// Pure, deterministic read-side projection applying active [`InboxCurationRecordDto`] rows onto
/// raw canonical entries (`0` LLM calls, `<1ms`).
///
/// Returns `(visible_entries, audit_curated_entries)` where `audit_curated_entries` contains all
/// entries hidden by `Supersede`, `AutoResolve`, or `Snooze` so Studio & Desktop can render a
/// transparent **"Curated by Steward (N)"** drawer with 1-click **Restore**.
pub fn apply_inbox_curations(
    raw_entries: Vec<InboxEntryDto>,
    curations: &[InboxCurationRecordDto],
    now: DateTime<Utc>,
) -> (Vec<InboxEntryDto>, Vec<InboxCurationRecordDto>) {
    let mut by_entry: HashMap<&str, &InboxCurationRecordDto> = HashMap::new();
    for rec in curations {
        if rec.user_restored {
            continue;
        }
        if rec.expires_at.is_some_and(|exp| exp <= now) {
            continue;
        }
        by_entry.insert(rec.entry_id.as_str(), rec);
    }

    let raw_ids: HashSet<String> = raw_entries.iter().map(|e| e.id.clone()).collect();
    let mut superseded_into: HashMap<String, Vec<(String, String)>> = HashMap::new();
    let mut bundles: BTreeMap<String, Vec<(InboxEntryDto, &InboxCurationRecordDto)>> =
        BTreeMap::new();
    let mut visible: Vec<InboxEntryDto> = Vec::new();
    let mut audit_curated: Vec<InboxCurationRecordDto> = Vec::new();

    for mut entry in raw_entries {
        if let Some(rec) = by_entry.get(entry.id.as_str()).copied() {
            // Respect fingerprint invalidation: if the underlying entry state changed materially,
            // ignore the stale curation record and surface the live entry cleanly.
            let fp_matches = rec.fingerprint.is_empty()
                || entry
                    .fingerprint
                    .as_deref()
                    .is_some_and(|live_fp| live_fp == rec.fingerprint);
            if fp_matches {
                match rec.decision_kind {
                    InboxCurationDecisionKind::Supersede => {
                        let target_exists = rec
                            .canonical_entry_id
                            .as_deref()
                            .is_some_and(|cid| raw_ids.contains(cid));
                        if target_exists {
                            if let Some(ref cid) = rec.canonical_entry_id {
                                superseded_into
                                    .entry(cid.clone())
                                    .or_default()
                                    .push((entry.id.clone(), rec.reason.clone()));
                            }
                            let mut audit = rec.clone();
                            if audit.original_title.is_none() {
                                audit.original_title = Some(entry.title.clone());
                            }
                            if audit.original_category.is_none() {
                                audit.original_category = Some(entry.category);
                            }
                            if audit.project_id.is_none() {
                                audit.project_id = entry.project_id.clone();
                            }
                            audit_curated.push(audit);
                            continue;
                        }
                    }
                    InboxCurationDecisionKind::AutoResolve | InboxCurationDecisionKind::Snooze => {
                        let mut audit = rec.clone();
                        if audit.original_title.is_none() {
                            audit.original_title = Some(entry.title.clone());
                        }
                        if audit.original_category.is_none() {
                            audit.original_category = Some(entry.category);
                        }
                        if audit.project_id.is_none() {
                            audit.project_id = entry.project_id.clone();
                        }
                        audit_curated.push(audit);
                        continue;
                    }
                    InboxCurationDecisionKind::Bundle => {
                        if let Some(gk) = rec
                            .group_key
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            bundles
                                .entry(gk.to_string())
                                .or_default()
                                .push((entry, rec));
                            continue;
                        }
                    }
                    InboxCurationDecisionKind::Reprioritize => {
                        if let Some(sev) = rec.override_severity {
                            entry.severity = sev;
                        }
                        if let Some(ref t) = rec.override_title
                            && !t.trim().is_empty()
                        {
                            entry.title = t.clone();
                        }
                        if let Some(ref s) = rec.override_summary
                            && !s.trim().is_empty()
                        {
                            entry.summary = s.clone();
                        }
                        entry.curation_note = Some(rec.reason.clone());
                    }
                }
            }
        }
        visible.push(entry);
    }

    // Also include recent (last 24h) auto-resolved / superseded question prompt curations whose
    // underlying question already transitioned out of `Pending` so the operator can audit & restore them.
    let audit_cutoff = now - ChronoDuration::hours(24);
    let mut seen_audit_ids: HashSet<String> =
        audit_curated.iter().map(|r| r.entry_id.clone()).collect();
    for rec in curations {
        if rec.user_restored || seen_audit_ids.contains(&rec.entry_id) {
            continue;
        }
        if matches!(
            rec.decision_kind,
            InboxCurationDecisionKind::Supersede | InboxCurationDecisionKind::AutoResolve
        ) && rec.updated_at >= audit_cutoff
            && !raw_ids.contains(&rec.entry_id)
        {
            if rec.decision_kind == InboxCurationDecisionKind::Supersede
                && let Some(ref cid) = rec.canonical_entry_id
                && raw_ids.contains(cid)
            {
                superseded_into
                    .entry(cid.clone())
                    .or_default()
                    .push((rec.entry_id.clone(), rec.reason.clone()));
            }
            seen_audit_ids.insert(rec.entry_id.clone());
            audit_curated.push(rec.clone());
        }
    }

    // Attach superseded provenance onto canonical kept entries.
    for entry in &mut visible {
        if let Some(merged) = superseded_into.remove(&entry.id) {
            let mut ids: Vec<String> = merged.into_iter().map(|(id, _)| id).collect();
            ids.sort();
            ids.dedup();
            let count = ids.len();
            entry.superseded_entry_ids = ids;
            if entry.curation_note.is_none() && count > 0 {
                entry.curation_note = Some(format!(
                    "Merged {count} duplicate item{} into this card",
                    if count == 1 { "" } else { "s" }
                ));
            }
        }
    }

    // Materialize bundles (only collapse when >= 2 live entries remain; a 1-item bundle unwraps).
    for (group_key, mut members) in bundles {
        if members.len() < 2 {
            for (single, _) in members {
                visible.push(single);
            }
            continue;
        }
        members.sort_by(|(a, _), (b, _)| b.created_at.cmp(&a.created_at));
        let first_rec = members[0].1;
        let first_entry = &members[0].0;
        let highest_sev = members
            .iter()
            .map(|(e, _)| e.severity)
            .min_by_key(|s| severity_rank(*s))
            .unwrap_or(first_entry.severity);
        let severity = first_rec.override_severity.unwrap_or(highest_sev);
        let newest_at = members
            .iter()
            .map(|(e, _)| e.created_at)
            .max()
            .unwrap_or(now);

        let distinct_projects: Vec<String> = {
            let mut set = std::collections::BTreeSet::new();
            for (e, _) in &members {
                if let Some(ref p) = e.project_id {
                    set.insert(p.clone());
                }
            }
            set.into_iter().collect()
        };
        let single_project = if distinct_projects.len() == 1 {
            Some(distinct_projects[0].clone())
        } else {
            None
        };

        let all_reviewable = members.iter().all(|(e, _)| {
            e.category == InboxCategory::CompletedAwaitingInspection
                && e.project_id.is_some()
                && e.work_item_id.is_some()
        });

        let member_ids: Vec<String> = members.iter().map(|(e, _)| e.id.clone()).collect();
        let member_summaries: Vec<Value> = members
            .iter()
            .map(|(e, _)| {
                json!({
                    "id": e.id,
                    "title": e.title,
                    "summary": e.summary,
                    "project_id": e.project_id,
                    "work_item_id": e.work_item_id,
                    "category": e.category,
                    "severity": e.severity,
                    "created_at": e.created_at,
                })
            })
            .collect();

        let title = first_rec
            .override_title
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                if all_reviewable {
                    match single_project.as_deref() {
                        Some(pid) => format!("{} completed items ready for review ({pid})", members.len()),
                        None => format!("{} completed items ready for review", members.len()),
                    }
                } else {
                    format!("{} grouped items: {}", members.len(), first_entry.title)
                }
            });
        let summary = first_rec
            .override_summary
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                let preview_titles: Vec<&str> =
                    members.iter().take(3).map(|(e, _)| e.title.as_str()).collect();
                if members.len() > 3 {
                    format!(
                        "{} (+{} more)",
                        preview_titles.join(" · "),
                        members.len() - 3
                    )
                } else {
                    preview_titles.join(" · ")
                }
            });

        let mut actions = Vec::new();
        if all_reviewable {
            let review_targets: Vec<Value> = members
                .iter()
                .filter_map(|(e, _)| {
                    Some(json!({
                        "project_id": e.project_id.as_deref()?,
                        "work_item_id": e.work_item_id.as_deref()?,
                    }))
                })
                .collect();
            actions.push(InboxActionDto {
                kind: "approve_bundle".to_string(),
                label: format!("Approve All ({})", review_targets.len()),
                style: "primary".to_string(),
                payload: json!({
                    "group_key": group_key,
                    "items": review_targets,
                }),
            });
        } else {
            actions.push(InboxActionDto {
                kind: "dismiss_bundle".to_string(),
                label: format!("Dismiss All ({})", member_ids.len()),
                style: "primary".to_string(),
                payload: json!({
                    "group_key": group_key,
                    "entry_ids": member_ids,
                }),
            });
        }
        actions.push(InboxActionDto {
            kind: "unbundle_entries".to_string(),
            label: "Unbundle".to_string(),
            style: "secondary".to_string(),
            payload: json!({
                "group_key": group_key,
                "entry_ids": member_ids,
            }),
        });

        visible.push(InboxEntryDto {
            id: format!("bundle:{group_key}"),
            category: first_entry.category,
            severity,
            title,
            summary,
            detail: Some(format!(
                "{} items bundled by Inbox Steward{}",
                members.len(),
                if distinct_projects.is_empty() {
                    String::new()
                } else {
                    format!(" · Projects: {}", distinct_projects.join(", "))
                }
            )),
            project_id: single_project,
            work_item_id: None,
            iso_node_id: first_entry.iso_node_id.clone(),
            created_at: newest_at,
            metadata: json!({
                "group_key": group_key,
                "bundle_members": member_summaries,
                "curated_by": first_rec.curated_by,
            }),
            actions,
            topic_key: Some(format!("bundle:{group_key}")),
            fingerprint: None,
            bundled_entry_ids: member_ids,
            superseded_entry_ids: Vec::new(),
            curation_note: Some(first_rec.reason.clone()),
        });
    }

    visible.sort_by(|a, b| {
        severity_rank(a.severity)
            .cmp(&severity_rank(b.severity))
            .then_with(|| b.created_at.cmp(&a.created_at))
    });
    audit_curated.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    (visible, audit_curated)
}

/// Real [`harness::Hook`] observing every `InboxStewardTool` call so Studio's Building Debugger
/// and Tool Board stay 1-to-1 with live Steward curation calls.
struct InboxStewardCapabilityHook {
    call_id: String,
    events: Option<broadcast::Sender<CategorizerEvent>>,
    tool_calls_executed: Arc<AtomicUsize>,
    recorded_tools: Arc<std::sync::Mutex<Vec<ExecutionToolCallDto>>>,
}

#[async_trait]
impl Hook for InboxStewardCapabilityHook {
    fn name(&self) -> &str {
        "anvil-inbox-steward-capability-hook"
    }

    async fn before_tool(
        &self,
        call: &mut ToolCall,
        _ctx: &RunContext,
    ) -> harness::Result<ToolHookAction> {
        if let Some(ref tx) = self.events {
            let clipped: String = call.arguments.to_string().chars().take(120).collect();
            let _ = tx.send(CategorizerEvent::FactoryCapabilityStarted {
                factory_id: HarnessFactoryId::InboxSteward.as_str().to_string(),
                call_id: self.call_id.clone(),
                invocation_id: call.id.clone(),
                capability_name: call.name.clone(),
                capability_kind: match CapabilityKind::Tool {
                    CapabilityKind::Tool => "tool".to_string(),
                    CapabilityKind::Hook => "hook".to_string(),
                    CapabilityKind::Contract => "contract".to_string(),
                },
                arguments_summary: clipped,
            });
        }
        Ok(ToolHookAction::Continue)
    }

    async fn after_tool(
        &self,
        call: &ToolCall,
        output: &mut ToolOutput,
        _ctx: &RunContext,
    ) -> harness::Result<HookAction> {
        self.tool_calls_executed.fetch_add(1, Ordering::SeqCst);
        let clipped_out: String = output.content.chars().take(240).collect();
        let clipped_arg: String = call.arguments.to_string().chars().take(180).collect();
        if let Ok(mut guard) = self.recorded_tools.lock() {
            guard.push(ExecutionToolCallDto {
                tool_call_id: call.id.clone(),
                tool_name: call.name.clone(),
                input_summary: clipped_arg,
                output_summary: clipped_out.clone(),
                is_error: output.is_error,
                duration_ms: 0,
                started_at: Utc::now(),
                finished_at: Some(Utc::now()),
            });
        }
        if let Some(ref tx) = self.events {
            let _ = tx.send(CategorizerEvent::FactoryCapabilityCompleted {
                factory_id: HarnessFactoryId::InboxSteward.as_str().to_string(),
                call_id: self.call_id.clone(),
                invocation_id: call.id.clone(),
                capability_name: call.name.clone(),
                capability_kind: "tool".to_string(),
                success: !output.is_error,
                result_summary: clipped_out,
            });
        }
        Ok(HookAction::Continue)
    }
}

/// Summary returned by a single [`HarnessInboxStewardAgent`] pass.
#[derive(Debug, Clone)]
pub struct InboxStewardPassOutput {
    pub summary: String,
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
    pub tool_calls_executed: usize,
    pub mutations_applied: usize,
}

/// Execute one complete Inbox Steward curation pass (0-LLM pre-gate + optional LLM pass).
///
/// Accepts an optional explicit `model_override` so unit/integration tests can inject a
/// deterministic stub [`Model`] while production uses `BuildingModelRegistry` (`SLOT_INBOX_STEWARD`).
pub async fn run_inbox_steward_pass(
    runtime: &AnvilRuntime,
    trigger_reason: &str,
    force: bool,
    urgent_answer: bool,
    model_override: Option<Arc<dyn Model>>,
) -> Result<InboxStewardStatusDto> {
    let coordinator = runtime.inbox_steward();
    let cfg = coordinator.config();
    let now = Utc::now();

    let resolved_model_name = model_override
        .as_ref()
        .map(|m| m.name().to_string())
        .or_else(|| runtime.effective_building_model_name(SLOT_INBOX_STEWARD));

    if !cfg.enabled && !force {
        let active_count = runtime
            .store()
            .list_active_inbox_curations(now)
            .map(|v| v.len())
            .unwrap_or(0);
        return Ok(coordinator.status(active_count, resolved_model_name));
    }

    if !force
        && !urgent_answer
        && coordinator.is_within_min_interval(now, cfg.min_sweep_interval_secs)
    {
        let active_count = runtime
            .store()
            .list_active_inbox_curations(now)
            .map(|v| v.len())
            .unwrap_or(0);
        return Ok(coordinator.status(active_count, resolved_model_name));
    }

    let raw_entries = runtime.collect_raw_inbox_entries().await?;
    let recent_resolved = runtime
        .store()
        .list_recent_resolved_question_prompts(now - ChronoDuration::hours(24), 15)
        .unwrap_or_default();

    let all_contexts = runtime
        .registry()
        .list_composable_contexts()
        .await
        .unwrap_or_default();
    let composed_laws = compose_contexts_for_target(
        &all_contexts,
        None,
        &[],
        &[],
        &[],
        &[],
        &[],
        CompositionRole::InboxSteward,
        None,
    );
    let active_law_fps: Vec<String> = composed_laws
        .active
        .iter()
        .map(|c| format!("{}|{}|{}", c.id, c.priority, c.directive.len()))
        .collect();

    let state_fp = compute_inbox_state_fingerprint(&raw_entries, &recent_resolved, &active_law_fps);

    // 0-LLM pre-gate #1: never re-analyze an unchanged raw inbox state unless forced.
    if !force && coordinator.check_and_record_skip(&state_fp) {
        let active_count = runtime
            .store()
            .list_active_inbox_curations(now)
            .map(|v| v.len())
            .unwrap_or(0);
        return Ok(coordinator.status(active_count, resolved_model_name));
    }

    // 0-LLM pre-gate #2: empty inbox or single unambiguous entry with no active Inbox Laws.
    if !force
        && (raw_entries.is_empty()
            || (raw_entries.len() == 1 && composed_laws.active.is_empty() && !urgent_answer))
    {
        coordinator.record_zero_llm_skip(
            state_fp,
            if raw_entries.is_empty() {
                "Inbox zero — skipped LLM curation (0 tokens)."
            } else {
                "Single unambiguous entry with no custom Inbox Laws — passthrough (0 tokens)."
            },
        );
        let active_count = runtime
            .store()
            .list_active_inbox_curations(now)
            .map(|v| v.len())
            .unwrap_or(0);
        return Ok(coordinator.status(active_count, resolved_model_name));
    }

    let model: DynamicModel = if let Some(m) = model_override {
        DynamicModel::from_arc(m)
    } else if let Some(reg) = runtime.building_models_registry() {
        DynamicModel::from_model(reg.resolve_model_for_slot(SLOT_INBOX_STEWARD))
    } else {
        coordinator.record_zero_llm_skip(
            state_fp,
            "Live LLM disabled — deterministic Layer 1 curation only.",
        );
        let active_count = runtime
            .store()
            .list_active_inbox_curations(now)
            .map(|v| v.len())
            .unwrap_or(0);
        return Ok(coordinator.status(active_count, resolved_model_name));
    };

    let active_model_label = model.name().to_string();
    coordinator.mark_running(true, Some(active_model_label.clone()));

    let span_id = format!("steward-{}", &Uuid::new_v4().simple().to_string()[..10]);
    let started_at = Utc::now();
    let res = run_steward_harness(
        runtime,
        model,
        &cfg,
        &raw_entries,
        &recent_resolved,
        &composed_laws.active,
        &composed_laws.prompt_markdown,
        trigger_reason,
        &span_id,
    )
    .await;

    let finished_at = Utc::now();
    let duration_ms = (finished_at - started_at).num_milliseconds().max(0) as u64;

    match res {
        Ok((pass_out, recorded_tools, prompt_preview)) => {
            // Recompute the post-curation state fingerprint whenever the Steward mutated underlying
            // records (e.g., superseding or auto-resolving a question_prompt) so the very next
            // unchanged sweep hits the 0-LLM pre-gate instead of spending tokens on its own output.
            let effective_fp = if pass_out.mutations_applied > 0 {
                let post_raw = runtime
                    .collect_raw_inbox_entries()
                    .await
                    .unwrap_or_else(|_| raw_entries.clone());
                let post_resolved = runtime
                    .store()
                    .list_recent_resolved_question_prompts(
                        finished_at - ChronoDuration::hours(24),
                        15,
                    )
                    .unwrap_or_else(|_| recent_resolved.clone());
                compute_inbox_state_fingerprint(&post_raw, &post_resolved, &active_law_fps)
            } else {
                state_fp
            };
            coordinator.record_completed(
                effective_fp,
                pass_out.model.clone(),
                pass_out.summary.clone(),
                pass_out.input_tokens,
                pass_out.output_tokens,
                finished_at,
            );
            let active_count = runtime
                .store()
                .list_active_inbox_curations(finished_at)
                .map(|v| v.len())
                .unwrap_or(0);
            let span = ExecutionSpanDto {
                span_id: span_id.clone(),
                building_id: "inbox_steward".to_string(),
                building_label: "Inbox Steward AI".to_string(),
                kind: "inbox_steward".to_string(),
                project_id: None,
                work_item_id: None,
                burst_id: None,
                source_message_ids: Vec::new(),
                status: "completed".to_string(),
                input_text: format!(
                    "Trigger: {trigger_reason} ({} raw open entries, {} recent answers)",
                    raw_entries.len(),
                    recent_resolved.len()
                ),
                output_text: pass_out.summary.clone(),
                actual_prompt: prompt_preview,
                supplied_context: composed_laws.prompt_markdown.clone(),
                context_report: None,
                model: pass_out.model.clone(),
                requested_model: Some(active_model_label),
                harness: Some("inbox_steward".to_string()),
                input_tokens: pass_out.input_tokens,
                output_tokens: pass_out.output_tokens,
                cached_input_tokens: pass_out.cached_input_tokens,
                uncached_input_tokens: pass_out
                    .input_tokens
                    .saturating_sub(pass_out.cached_input_tokens),
                latency: None,
                reasoning_summary: None,
                tool_calls: recorded_tools,
                started_at,
                finished_at: Some(finished_at),
                duration_ms,
                failure_detail: None,
                db_changes: Vec::new(),
            };
            let _ = runtime.store().upsert_execution_span(&span);
            let _ = runtime.emit_event(DaemonEvent::ExecutionSpanRecorded { span });
            if pass_out.input_tokens > 0 || pass_out.output_tokens > 0 {
                let _ = runtime.emit_event(DaemonEvent::LlmUsageRecorded {
                    call_id: span_id.clone(),
                    lane: "inbox_steward".to_string(),
                    project_id: None,
                    source_label: "Inbox Steward AI".to_string(),
                    model: Some(pass_out.model.clone()),
                    input_tokens: pass_out.input_tokens,
                    output_tokens: pass_out.output_tokens,
                    cached_input_tokens: pass_out.cached_input_tokens,
                });
            }
            if pass_out.mutations_applied > 0 || force {
                let _ = runtime.emit_event(DaemonEvent::InboxCurationUpdated {
                    active_curations: active_count,
                    last_run_at: finished_at,
                    summary: Some(pass_out.summary.clone()),
                });
            }
            Ok(coordinator.status(active_count, Some(pass_out.model)))
        }
        Err(err) => {
            let err_msg = err.to_string();
            coordinator.record_failed(err_msg.clone(), finished_at);
            let span = ExecutionSpanDto {
                span_id,
                building_id: "inbox_steward".to_string(),
                building_label: "Inbox Steward AI".to_string(),
                kind: "inbox_steward".to_string(),
                project_id: None,
                work_item_id: None,
                burst_id: None,
                source_message_ids: Vec::new(),
                status: "failed".to_string(),
                input_text: format!("Trigger: {trigger_reason}"),
                output_text: String::new(),
                actual_prompt: String::new(),
                supplied_context: composed_laws.prompt_markdown,
                context_report: None,
                model: active_model_label.clone(),
                requested_model: Some(active_model_label),
                harness: Some("inbox_steward".to_string()),
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                uncached_input_tokens: 0,
                latency: None,
                reasoning_summary: None,
                tool_calls: Vec::new(),
                started_at,
                finished_at: Some(finished_at),
                duration_ms,
                failure_detail: Some(err_msg),
                db_changes: Vec::new(),
            };
            let _ = runtime.store().upsert_execution_span(&span);
            let _ = runtime.emit_event(DaemonEvent::ExecutionSpanRecorded { span });
            Err(err)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_steward_harness(
    runtime: &AnvilRuntime,
    model: DynamicModel,
    cfg: &InboxStewardConfigDto,
    raw_entries: &[InboxEntryDto],
    recent_resolved: &[anvil_protocol::QuestionPromptDto],
    active_laws: &[anvil_tools::ResolvedComposedContext],
    composed_laws_markdown: &str,
    trigger_reason: &str,
    call_id: &str,
) -> Result<(InboxStewardPassOutput, Vec<ExecutionToolCallDto>, String)> {
    let model_name = model.name().to_string();
    let curated_by_tag = format!("inbox_steward:{model_name}");
    let tool_calls_executed = Arc::new(AtomicUsize::new(0));
    let mutations_applied = Arc::new(AtomicUsize::new(0));
    let recorded_tools = Arc::new(std::sync::Mutex::new(Vec::<ExecutionToolCallDto>::new()));

    let active_law_ids: Arc<HashSet<String>> =
        Arc::new(active_laws.iter().map(|c| c.id.clone()).collect());
    let has_auto_approve_law = active_laws.iter().any(|c| {
        // Only Operator-authored Inbox Laws may grant auto-approve authority (prevents indirect
        // LLM privilege escalation via agent-authored Composable Contexts).
        if c.origin != anvil_tools::ContextOrigin::Operator {
            return false;
        }
        let low = c.directive.to_ascii_lowercase();
        low.contains("auto-approve") || low.contains("auto_approve")
    });
    let allow_auto_approve = cfg.allow_auto_approve_reviews || has_auto_approve_law;

    let entry_map: Arc<HashMap<String, InboxEntryDto>> = Arc::new(
        raw_entries
            .iter()
            .cloned()
            .map(|e| (e.id.clone(), e))
            .collect(),
    );

    let system_prompt = if composed_laws_markdown.trim().is_empty() {
        INBOX_STEWARD_SYSTEM_PROMPT.to_string()
    } else {
        format!("{INBOX_STEWARD_SYSTEM_PROMPT}\n\n{composed_laws_markdown}")
    };

    let hook = InboxStewardCapabilityHook {
        call_id: call_id.to_string(),
        events: None,
        tool_calls_executed: Arc::clone(&tool_calls_executed),
        recorded_tools: Arc::clone(&recorded_tools),
    };

    let cached_hook = CachedTokensHook::new("anvil:building:inbox_steward");
    let cached_counter = cached_hook.counter();
    let mut builder = Harness::builder(model)
        .system_prompt(system_prompt)
        .max_turns(INBOX_STEWARD_MAX_TURNS)
        .tool_timeout(Some(Duration::from_secs(30)))
        .tool_error_as_result(true)
        .hook(cached_hook)
        .hook(hook);

    let spec_for = |tool: InboxStewardTool, params: Value| -> ToolSpec {
        ToolSpec::new(tool.name(), tool.description(), params)
    };

    // 1. inspect_open_inbox
    {
        let rt = runtime.clone();
        let entries_snapshot: Vec<InboxEntryDto> =
            raw_entries.iter().take(cfg.max_entries_per_pass).cloned().collect();
        let resolved_snapshot = recent_resolved.to_vec();
        let law_summaries: Vec<Value> = active_laws
            .iter()
            .map(|l| {
                json!({
                    "id": l.id,
                    "name": l.name,
                    "kind": l.kind,
                    "directive": l.directive,
                })
            })
            .collect();
        let allow_auto = allow_auto_approve;
        builder = builder.tool_fn(
            spec_for(
                InboxStewardTool::InspectOpenInbox,
                json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
            ),
            move |_args: Value, _ctx: RunContext| {
                let rt = rt.clone();
                let entries = entries_snapshot.clone();
                let resolved = resolved_snapshot.clone();
                let laws = law_summaries.clone();
                async move {
                    let all_curations = rt
                        .store()
                        .list_all_inbox_curations()
                        .unwrap_or_default();
                    let restored_ids: HashSet<&str> = all_curations
                        .iter()
                        .filter(|c| c.user_restored)
                        .map(|c| c.entry_id.as_str())
                        .collect();
                    let curated_ids: HashSet<&str> = all_curations
                        .iter()
                        .filter(|c| !c.user_restored)
                        .map(|c| c.entry_id.as_str())
                        .collect();
                    let compact_entries: Vec<Value> = entries
                        .iter()
                        .filter(|e| !curated_ids.contains(e.id.as_str()))
                        .map(|e| {
                            json!({
                                "id": e.id,
                                "cat": e.category,
                                "sev": e.severity,
                                "proj": e.project_id,
                                "wi": e.work_item_id,
                                "topic": e.topic_key,
                                "title": e.title,
                                "summary": e.summary.chars().take(120).collect::<String>(),
                                "protected": is_protected_critical_entry(e),
                                "restored": restored_ids.contains(e.id.as_str()),
                            })
                        })
                        .collect();
                    let compact_resolved: Vec<Value> = resolved
                        .iter()
                        .take(10)
                        .map(|q| {
                            json!({
                                "id": q.prompt_id,
                                "proj": q.project_id,
                                "topic": q.topic_key,
                                "title": q.title,
                                "status": q.status,
                                "answer": format_prompt_answer_summary(q),
                            })
                        })
                        .collect();
                    let payload = json!({
                        "allow_auto_approve_reviews": allow_auto,
                        "total_raw_open": entries.len(),
                        "uncurated_open_count": compact_entries.len(),
                        "uncurated_open_entries": compact_entries,
                        "recent_resolved_prompts": compact_resolved,
                        "active_inbox_laws": laws,
                        "active_curations_count": curated_ids.len(),
                    });
                    Ok(ToolOutput::text(
                        serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into()),
                    ))
                }
            },
        );
    }

    // 2. supersede_entries
    {
        let rt = runtime.clone();
        let emap = Arc::clone(&entry_map);
        let tag = curated_by_tag.clone();
        let muts = Arc::clone(&mutations_applied);
        builder = builder.tool_fn(
            spec_for(
                InboxStewardTool::SupersedeEntries,
                json!({
                    "type": "object",
                    "properties": {
                        "keep_id": { "type": "string", "description": "Canonical open entry ID to keep" },
                        "drop_ids": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "One or more semantic duplicate entry IDs to supersede"
                        },
                        "merged_title": { "type": ["string", "null"] },
                        "merged_summary": { "type": ["string", "null"] },
                        "reason": { "type": "string" },
                        "law_id": { "type": ["string", "null"] }
                    },
                    "required": ["keep_id", "drop_ids", "reason"],
                    "additionalProperties": false
                }),
            ),
            move |args: Value, _ctx: RunContext| {
                let rt = rt.clone();
                let emap = Arc::clone(&emap);
                let tag = tag.clone();
                let muts = Arc::clone(&muts);
                async move {
                    let keep_id = args["keep_id"].as_str().unwrap_or("").trim().to_string();
                    let Some(keep_entry) = emap.get(&keep_id) else {
                        return Ok(ToolOutput::error(format!(
                            "keep_id '{keep_id}' is not in the current open inbox"
                        )));
                    };
                    let reason = args["reason"].as_str().unwrap_or("").trim().to_string();
                    if reason.is_empty() {
                        return Ok(ToolOutput::error("reason is required"));
                    }
                    let law_id = args["law_id"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let drop_ids: Vec<String> = args["drop_ids"]
                        .as_array()
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty() && *s != keep_id)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    if drop_ids.is_empty() {
                        return Ok(ToolOutput::error("drop_ids must list at least one entry distinct from keep_id"));
                    }

                    let now = Utc::now();
                    let mut dropped_ok = Vec::new();
                    let mut skipped = Vec::new();
                    for did in &drop_ids {
                        let Some(drop_entry) = emap.get(did) else {
                            skipped.push(format!("{did} (not found)"));
                            continue;
                        };
                        if rt.store().is_entry_user_restored(did).unwrap_or(false) {
                            skipped.push(format!("{did} (pinned by user restore)"));
                            continue;
                        }
                        if is_protected_critical_entry(drop_entry) && law_id.is_none() {
                            skipped.push(format!("{did} (protected critical entry)"));
                            continue;
                        }
                        // Refuse cross-project superseding when both carry distinct project_ids.
                        if let (Some(kp), Some(dp)) =
                            (keep_entry.project_id.as_deref(), drop_entry.project_id.as_deref())
                            && !kp.eq_ignore_ascii_case(dp)
                        {
                            skipped.push(format!("{did} (different project {dp} vs {kp})"));
                            continue;
                        }

                        // Transition duplicate open `question_prompts` / `pending_replies` rows cleanly.
                        let keep_ref = keep_id
                            .strip_prefix("question:")
                            .or_else(|| keep_id.strip_prefix("pending_reply:"))
                            .unwrap_or(&keep_id)
                            .to_string();
                        if let Some(pid) = did.strip_prefix("question:")
                            && let Ok(Some(mut qp)) = rt.store().get_question_prompt(pid)
                            && qp.status.is_open()
                        {
                            qp.status = QuestionPromptStatus::Superseded;
                            qp.superseded_by = Some(keep_ref.clone());
                            qp.resolved_by = Some("inbox_steward".to_string());
                            qp.resolved_at = Some(now);
                            let _ = rt.store().upsert_question_prompt(&qp, None);
                            if let Ok(Some(mid)) = rt.store().find_message_id_for_prompt(pid)
                                && let Ok(Some(pdest)) = rt.store().resolve_pending_reply(&mid)
                            {
                                let _ = rt.emit_event(DaemonEvent::PendingReplyResolved {
                                    message_id: mid,
                                    destination: pdest,
                                    resolved_by_seq: rt.head_cursor().seq + 1,
                                });
                            }
                            let _ = rt.emit_event(DaemonEvent::QuestionPromptUpdated {
                                destination: qp
                                    .destination
                                    .clone()
                                    .unwrap_or_else(|| "local_chat".to_string()),
                                prompt: qp,
                            });
                        } else if let Some(mid) = did.strip_prefix("pending_reply:") {
                            if let Ok(Some(pdest)) = rt.store().resolve_pending_reply(mid) {
                                let _ = rt.emit_event(DaemonEvent::PendingReplyResolved {
                                    message_id: mid.to_string(),
                                    destination: pdest,
                                    resolved_by_seq: rt.head_cursor().seq + 1,
                                });
                            }
                            if let Ok(Some(mut qp)) =
                                rt.store().find_question_prompt_by_message_id(mid)
                                && qp.status.is_open()
                            {
                                qp.status = QuestionPromptStatus::Superseded;
                                qp.superseded_by = Some(keep_ref);
                                qp.resolved_by = Some("inbox_steward".to_string());
                                qp.resolved_at = Some(now);
                                let _ = rt.store().upsert_question_prompt(&qp, None);
                                let _ = rt.emit_event(DaemonEvent::QuestionPromptUpdated {
                                    destination: qp
                                        .destination
                                        .clone()
                                        .unwrap_or_else(|| "local_chat".to_string()),
                                    prompt: qp,
                                });
                            }
                        }

                        let rec = InboxCurationRecordDto {
                            entry_id: did.clone(),
                            fingerprint: drop_entry.fingerprint.clone().unwrap_or_default(),
                            decision_kind: InboxCurationDecisionKind::Supersede,
                            canonical_entry_id: Some(keep_id.clone()),
                            group_key: None,
                            override_title: None,
                            override_summary: None,
                            override_severity: None,
                            original_title: Some(drop_entry.title.clone()),
                            original_category: Some(drop_entry.category),
                            project_id: drop_entry.project_id.clone(),
                            reason: reason.clone(),
                            law_id: law_id.clone(),
                            curated_by: tag.clone(),
                            expires_at: None,
                            user_restored: false,
                            created_at: now,
                            updated_at: now,
                        };
                        if rt.store().upsert_inbox_curation(&rec).is_ok() {
                            dropped_ok.push(did.clone());
                            muts.fetch_add(1, Ordering::SeqCst);
                        }
                    }

                    let merged_title = args["merged_title"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let merged_summary = args["merged_summary"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    if !dropped_ok.is_empty() && (merged_title.is_some() || merged_summary.is_some())
                    {
                        let keep_rec = InboxCurationRecordDto {
                            entry_id: keep_id.clone(),
                            fingerprint: keep_entry.fingerprint.clone().unwrap_or_default(),
                            decision_kind: InboxCurationDecisionKind::Reprioritize,
                            canonical_entry_id: None,
                            group_key: None,
                            override_title: merged_title,
                            override_summary: merged_summary,
                            override_severity: None,
                            original_title: Some(keep_entry.title.clone()),
                            original_category: Some(keep_entry.category),
                            project_id: keep_entry.project_id.clone(),
                            reason: format!(
                                "Merged {} duplicate(s): {reason}",
                                dropped_ok.len()
                            ),
                            law_id,
                            curated_by: tag,
                            expires_at: None,
                            user_restored: false,
                            created_at: now,
                            updated_at: now,
                        };
                        let _ = rt.store().upsert_inbox_curation(&keep_rec);
                    }

                    Ok(ToolOutput::text(format!(
                        "Superseded {} duplicate(s) into {keep_id} (skipped: {}).",
                        dropped_ok.len(),
                        if skipped.is_empty() {
                            "none".to_string()
                        } else {
                            skipped.join(", ")
                        }
                    )))
                }
            },
        );
    }

    // 3. resolve_from_answer
    {
        let rt = runtime.clone();
        let emap = Arc::clone(&entry_map);
        let tag = curated_by_tag.clone();
        let muts = Arc::clone(&mutations_applied);
        let resolved_ids: Arc<HashSet<String>> = Arc::new(
            recent_resolved
                .iter()
                .map(|q| q.prompt_id.clone())
                .collect(),
        );
        builder = builder.tool_fn(
            spec_for(
                InboxStewardTool::ResolveFromAnswer,
                json!({
                    "type": "object",
                    "properties": {
                        "entry_id": { "type": "string", "description": "Open question:* or pending_reply:* entry ID already answered" },
                        "answer_ref": { "type": "string", "description": "prompt_id from recent_resolved_prompts that settled this topic" },
                        "reason": { "type": "string" }
                    },
                    "required": ["entry_id", "answer_ref", "reason"],
                    "additionalProperties": false
                }),
            ),
            move |args: Value, _ctx: RunContext| {
                let rt = rt.clone();
                let emap = Arc::clone(&emap);
                let tag = tag.clone();
                let muts = Arc::clone(&muts);
                let resolved_ids = Arc::clone(&resolved_ids);
                async move {
                    let eid = args["entry_id"].as_str().unwrap_or("").trim().to_string();
                    let answer_ref = args["answer_ref"].as_str().unwrap_or("").trim().to_string();
                    let reason = args["reason"].as_str().unwrap_or("").trim().to_string();
                    let Some(entry) = emap.get(&eid) else {
                        return Ok(ToolOutput::error(format!("entry '{eid}' not found in open inbox")));
                    };
                    if !eid.starts_with("question:") && !eid.starts_with("pending_reply:") {
                        return Ok(ToolOutput::error(
                            "resolve_from_answer only applies to question:* or pending_reply:* entries",
                        ));
                    }
                    if rt.store().is_entry_user_restored(&eid).unwrap_or(false) {
                        return Ok(ToolOutput::error(format!(
                            "entry '{eid}' was explicitly restored by the operator"
                        )));
                    }
                    if !resolved_ids.contains(&answer_ref) {
                        return Ok(ToolOutput::error(format!(
                            "answer_ref '{answer_ref}' does not match any recently resolved prompt"
                        )));
                    }
                    let now = Utc::now();
                    let mut closed_open_prompt = false;
                    let mut resolved_dest = "local_chat".to_string();
                    let mut resolved_project_id = entry.project_id.clone();
                    let mut resolved_created_at = entry.created_at;
                    let mut resolved_title = entry.title.clone();

                    if let Some(pid) = eid.strip_prefix("question:")
                        && let Ok(Some(mut qp)) = rt.store().get_question_prompt(pid)
                        && qp.status.is_open()
                    {
                        closed_open_prompt = true;
                        resolved_created_at = qp.created_at;
                        resolved_title = qp.title.clone();
                        if qp.project_id.is_some() {
                            resolved_project_id = qp.project_id.clone();
                        }
                        if let Some(d) = qp.destination.clone().filter(|s| !s.trim().is_empty()) {
                            resolved_dest = d;
                        }
                        qp.status = QuestionPromptStatus::Superseded;
                        qp.superseded_by = Some(answer_ref.clone());
                        qp.resolved_by = Some("inbox_steward".to_string());
                        qp.resolved_at = Some(now);
                        let _ = rt.store().upsert_question_prompt(&qp, None);
                        if let Ok(Some(mid)) = rt.store().find_message_id_for_prompt(pid)
                            && let Ok(Some(pdest)) = rt.store().resolve_pending_reply(&mid)
                        {
                            let _ = rt.emit_event(DaemonEvent::PendingReplyResolved {
                                message_id: mid,
                                destination: pdest,
                                resolved_by_seq: rt.head_cursor().seq + 1,
                            });
                        }
                        let _ = rt.emit_event(DaemonEvent::QuestionPromptUpdated {
                            destination: resolved_dest.clone(),
                            prompt: qp,
                        });
                    } else if let Some(mid) = eid.strip_prefix("pending_reply:") {
                        let paired_prompt = rt
                            .store()
                            .find_question_prompt_by_message_id(mid)
                            .ok()
                            .flatten();
                        let paired_already_closed = paired_prompt
                            .as_ref()
                            .is_some_and(|qp| !qp.status.is_open());
                        if let Ok(Some(dest)) = rt.store().resolve_pending_reply(mid) {
                            resolved_dest = dest.clone();
                            // Only treat as freshly closing an open prompt when no paired
                            // QuestionPrompt was already closed (avoids double-waking PM).
                            if !paired_already_closed {
                                closed_open_prompt = true;
                            }
                            let _ = rt.emit_event(DaemonEvent::PendingReplyResolved {
                                message_id: mid.to_string(),
                                destination: dest,
                                resolved_by_seq: rt.head_cursor().seq + 1,
                            });
                        }
                        if let Some(mut qp) = paired_prompt
                            && qp.status.is_open()
                        {
                            closed_open_prompt = true;
                            resolved_created_at = qp.created_at;
                            resolved_title = qp.title.clone();
                            if qp.project_id.is_some() {
                                resolved_project_id = qp.project_id.clone();
                            }
                            qp.status = QuestionPromptStatus::Superseded;
                            qp.superseded_by = Some(answer_ref.clone());
                            qp.resolved_by = Some("inbox_steward".to_string());
                            qp.resolved_at = Some(now);
                            let _ = rt.store().upsert_question_prompt(&qp, None);
                            let _ = rt.emit_event(DaemonEvent::QuestionPromptUpdated {
                                destination: resolved_dest.clone(),
                                prompt: qp,
                            });
                        }
                    }

                    // If the project PM re-asked a confirmation *after* the operator already
                    // answered `answer_ref`, forward that prior operator approval to the waiting
                    // PM so approved work actually executes instead of stalling silently.
                    let mut forwarded_to_pm = false;
                    if closed_open_prompt
                        && let Some(ref pid_str) = resolved_project_id
                        && let Ok(Some(ref_prompt)) = rt.store().get_question_prompt(&answer_ref)
                        && should_forward_auto_resolved_answer(
                            &ref_prompt,
                            resolved_created_at,
                        )
                    {
                        forwarded_to_pm = forward_auto_resolved_answer_to_pm(
                            &rt,
                            pid_str,
                            &resolved_dest,
                            &resolved_title,
                            &ref_prompt,
                            &reason,
                        )
                        .await;
                    }

                    let rec = InboxCurationRecordDto {
                        entry_id: eid.clone(),
                        fingerprint: entry.fingerprint.clone().unwrap_or_default(),
                        decision_kind: InboxCurationDecisionKind::AutoResolve,
                        canonical_entry_id: Some(format!("question:{answer_ref}")),
                        group_key: None,
                        override_title: None,
                        override_summary: None,
                        override_severity: None,
                        original_title: Some(entry.title.clone()),
                        original_category: Some(entry.category),
                        project_id: entry.project_id.clone(),
                        reason: format!("Settled by {answer_ref}: {reason}"),
                        law_id: None,
                        curated_by: tag,
                        expires_at: None,
                        user_restored: false,
                        created_at: now,
                        updated_at: now,
                    };
                    rt.store()
                        .upsert_inbox_curation(&rec)
                        .map_err(|e| HarnessError::custom(std::io::Error::other(e.to_string())))?;
                    muts.fetch_add(1, Ordering::SeqCst);
                    Ok(ToolOutput::text(if forwarded_to_pm {
                        format!(
                            "Auto-resolved redundant entry {eid} based on operator answer {answer_ref} and forwarded the prior approval to the project PM."
                        )
                    } else {
                        format!(
                            "Auto-resolved redundant entry {eid} based on operator answer {answer_ref}."
                        )
                    }))
                }
            },
        );
    }

    // 4. bundle_entries
    {
        let rt = runtime.clone();
        let emap = Arc::clone(&entry_map);
        let tag = curated_by_tag.clone();
        let muts = Arc::clone(&mutations_applied);
        builder = builder.tool_fn(
            spec_for(
                InboxStewardTool::BundleEntries,
                json!({
                    "type": "object",
                    "properties": {
                        "group_key": { "type": "string", "description": "Stable slug key e.g. 'review_batch:hazy-trade'" },
                        "title": { "type": "string" },
                        "summary": { "type": "string" },
                        "member_ids": {
                            "type": "array",
                            "items": { "type": "string" }
                        },
                        "severity": { "type": ["string", "null"], "enum": ["critical", "high", "normal", "low", null] },
                        "reason": { "type": "string" },
                        "law_id": { "type": ["string", "null"] }
                    },
                    "required": ["group_key", "title", "summary", "member_ids", "reason"],
                    "additionalProperties": false
                }),
            ),
            move |args: Value, _ctx: RunContext| {
                let rt = rt.clone();
                let emap = Arc::clone(&emap);
                let tag = tag.clone();
                let muts = Arc::clone(&muts);
                async move {
                    let group_key = args["group_key"].as_str().unwrap_or("").trim().to_string();
                    let title = args["title"].as_str().unwrap_or("").trim().to_string();
                    let summary = args["summary"].as_str().unwrap_or("").trim().to_string();
                    let reason = args["reason"].as_str().unwrap_or("").trim().to_string();
                    if group_key.is_empty() || title.is_empty() || reason.is_empty() {
                        return Ok(ToolOutput::error("group_key, title, and reason are required"));
                    }
                    let severity = args["severity"]
                        .as_str()
                        .and_then(|s| serde_json::from_value::<InboxSeverity>(Value::String(s.to_string())).ok());
                    let law_id = args["law_id"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let member_ids: Vec<String> = args["member_ids"]
                        .as_array()
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();

                    let mut eligible = Vec::new();
                    for mid in member_ids {
                        let Some(entry) = emap.get(&mid) else {
                            continue;
                        };
                        if is_protected_critical_entry(entry)
                            || entry.category == InboxCategory::QuestionAwaitingAnswer
                        {
                            continue;
                        }
                        if rt.store().is_entry_user_restored(&mid).unwrap_or(false) {
                            continue;
                        }
                        eligible.push(entry.clone());
                    }
                    if eligible.len() < 2 {
                        return Ok(ToolOutput::error(
                            "bundle_entries requires at least 2 eligible non-question, non-protected open entries",
                        ));
                    }
                    let now = Utc::now();
                    for entry in &eligible {
                        let rec = InboxCurationRecordDto {
                            entry_id: entry.id.clone(),
                            fingerprint: entry.fingerprint.clone().unwrap_or_default(),
                            decision_kind: InboxCurationDecisionKind::Bundle,
                            canonical_entry_id: None,
                            group_key: Some(group_key.clone()),
                            override_title: Some(title.clone()),
                            override_summary: Some(summary.clone()),
                            override_severity: severity,
                            original_title: Some(entry.title.clone()),
                            original_category: Some(entry.category),
                            project_id: entry.project_id.clone(),
                            reason: reason.clone(),
                            law_id: law_id.clone(),
                            curated_by: tag.clone(),
                            expires_at: None,
                            user_restored: false,
                            created_at: now,
                            updated_at: now,
                        };
                        let _ = rt.store().upsert_inbox_curation(&rec);
                        muts.fetch_add(1, Ordering::SeqCst);
                    }
                    Ok(ToolOutput::text(format!(
                        "Bundled {} entries under group_key='{group_key}' ('{title}').",
                        eligible.len()
                    )))
                }
            },
        );
    }

    // 5. reprioritize_entry
    {
        let rt = runtime.clone();
        let emap = Arc::clone(&entry_map);
        let tag = curated_by_tag.clone();
        let muts = Arc::clone(&mutations_applied);
        builder = builder.tool_fn(
            spec_for(
                InboxStewardTool::ReprioritizeEntry,
                json!({
                    "type": "object",
                    "properties": {
                        "entry_id": { "type": "string" },
                        "severity": { "type": ["string", "null"], "enum": ["critical", "high", "normal", "low", null] },
                        "title": { "type": ["string", "null"] },
                        "summary": { "type": ["string", "null"] },
                        "reason": { "type": "string" },
                        "law_id": { "type": ["string", "null"] }
                    },
                    "required": ["entry_id", "reason"],
                    "additionalProperties": false
                }),
            ),
            move |args: Value, _ctx: RunContext| {
                let rt = rt.clone();
                let emap = Arc::clone(&emap);
                let tag = tag.clone();
                let muts = Arc::clone(&muts);
                async move {
                    let eid = args["entry_id"].as_str().unwrap_or("").trim().to_string();
                    let reason = args["reason"].as_str().unwrap_or("").trim().to_string();
                    let Some(entry) = emap.get(&eid) else {
                        return Ok(ToolOutput::error(format!("entry '{eid}' not found")));
                    };
                    let severity = args["severity"]
                        .as_str()
                        .and_then(|s| serde_json::from_value::<InboxSeverity>(Value::String(s.to_string())).ok());
                    let title = args["title"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let summary = args["summary"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let law_id = args["law_id"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let now = Utc::now();
                    let rec = InboxCurationRecordDto {
                        entry_id: eid.clone(),
                        fingerprint: entry.fingerprint.clone().unwrap_or_default(),
                        decision_kind: InboxCurationDecisionKind::Reprioritize,
                        canonical_entry_id: None,
                        group_key: None,
                        override_title: title,
                        override_summary: summary,
                        override_severity: severity,
                        original_title: Some(entry.title.clone()),
                        original_category: Some(entry.category),
                        project_id: entry.project_id.clone(),
                        reason,
                        law_id,
                        curated_by: tag,
                        expires_at: None,
                        user_restored: false,
                        created_at: now,
                        updated_at: now,
                    };
                    rt.store()
                        .upsert_inbox_curation(&rec)
                        .map_err(|e| HarnessError::custom(std::io::Error::other(e.to_string())))?;
                    muts.fetch_add(1, Ordering::SeqCst);
                    Ok(ToolOutput::text(format!("Updated presentation for {eid}.")))
                }
            },
        );
    }

    // 6. snooze_or_suppress_entry (with hard critical guardrail!)
    {
        let rt = runtime.clone();
        let emap = Arc::clone(&entry_map);
        let law_ids = Arc::clone(&active_law_ids);
        let tag = curated_by_tag.clone();
        let muts = Arc::clone(&mutations_applied);
        builder = builder.tool_fn(
            spec_for(
                InboxStewardTool::SnoozeOrSuppressEntry,
                json!({
                    "type": "object",
                    "properties": {
                        "entry_id": { "type": "string" },
                        "snooze_secs": { "type": ["integer", "null"], "description": "Optional snooze duration in seconds (null = suppress until state fingerprint changes)" },
                        "reason": { "type": "string" },
                        "law_id": { "type": ["string", "null"] }
                    },
                    "required": ["entry_id", "reason"],
                    "additionalProperties": false
                }),
            ),
            move |args: Value, _ctx: RunContext| {
                let rt = rt.clone();
                let emap = Arc::clone(&emap);
                let law_ids = Arc::clone(&law_ids);
                let tag = tag.clone();
                let muts = Arc::clone(&muts);
                async move {
                    let eid = args["entry_id"].as_str().unwrap_or("").trim().to_string();
                    let reason = args["reason"].as_str().unwrap_or("").trim().to_string();
                    let law_id = args["law_id"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let Some(entry) = emap.get(&eid) else {
                        return Ok(ToolOutput::error(format!("entry '{eid}' not found")));
                    };
                    if rt.store().is_entry_user_restored(&eid).unwrap_or(false) {
                        return Ok(ToolOutput::error(format!(
                            "GUARDRAIL BLOCKED: entry '{eid}' was restored by the operator and cannot be re-suppressed"
                        )));
                    }
                    let has_valid_law = law_id
                        .as_deref()
                        .is_some_and(|id| law_ids.contains(id));
                    if is_protected_critical_entry(entry) && !has_valid_law {
                        return Ok(ToolOutput::error(format!(
                            "GUARDRAIL BLOCKED: '{eid}' is a protected critical entry (browser_handoff / sync_conflict / cluster_reconciliation) and cannot be suppressed without an active authorizing Inbox Law"
                        )));
                    }
                    let now = Utc::now();
                    let expires_at = args["snooze_secs"]
                        .as_u64()
                        .filter(|s| *s > 0)
                        .map(|s| now + ChronoDuration::seconds(s.min(86_400 * 30) as i64));
                    let rec = InboxCurationRecordDto {
                        entry_id: eid.clone(),
                        fingerprint: entry.fingerprint.clone().unwrap_or_default(),
                        decision_kind: InboxCurationDecisionKind::Snooze,
                        canonical_entry_id: None,
                        group_key: None,
                        override_title: None,
                        override_summary: None,
                        override_severity: None,
                        original_title: Some(entry.title.clone()),
                        original_category: Some(entry.category),
                        project_id: entry.project_id.clone(),
                        reason,
                        law_id,
                        curated_by: tag,
                        expires_at,
                        user_restored: false,
                        created_at: now,
                        updated_at: now,
                    };
                    rt.store()
                        .upsert_inbox_curation(&rec)
                        .map_err(|e| HarnessError::custom(std::io::Error::other(e.to_string())))?;
                    muts.fetch_add(1, Ordering::SeqCst);
                    Ok(ToolOutput::text(format!("Snoozed/curated {eid}.")))
                }
            },
        );
    }

    // 7. auto_approve_review_work (opt-in only + verified evidence check!)
    {
        let rt = runtime.clone();
        let muts = Arc::clone(&mutations_applied);
        let allowed = allow_auto_approve;
        builder = builder.tool_fn(
            spec_for(
                InboxStewardTool::AutoApproveReviewWork,
                json!({
                    "type": "object",
                    "properties": {
                        "project_id": { "type": "string" },
                        "work_item_id": { "type": "string" },
                        "reason": { "type": "string" },
                        "law_id": { "type": ["string", "null"] }
                    },
                    "required": ["project_id", "work_item_id", "reason"],
                    "additionalProperties": false
                }),
            ),
            move |args: Value, _ctx: RunContext| {
                let rt = rt.clone();
                let muts = Arc::clone(&muts);
                async move {
                    if !allowed {
                        return Ok(ToolOutput::error(
                            "GUARDRAIL BLOCKED: auto_approve_review_work is disabled (allow_auto_approve_reviews=false and no active auto-approve Inbox Law). Bundle completed review items instead.",
                        ));
                    }
                    let pid = args["project_id"].as_str().unwrap_or("").trim().to_string();
                    let wid = args["work_item_id"].as_str().unwrap_or("").trim().to_string();
                    let reason = args["reason"].as_str().unwrap_or("").trim().to_string();
                    let proj_id = anvil_projects::ProjectId::new(&pid);
                    let wi_id = anvil_projects::WorkItemId::new(&wid);
                    let items = rt
                        .registry()
                        .list_work_items(&proj_id)
                        .await
                        .unwrap_or_default();
                    let Some(wi) = items.into_iter().find(|w| w.id == wi_id) else {
                        return Ok(ToolOutput::error(format!("work item {pid}/{wid} not found")));
                    };
                    if wi.verification_evidence.is_empty() {
                        return Ok(ToolOutput::error(format!(
                            "GUARDRAIL BLOCKED: {pid}/{wid} has 0 verification evidence items — cannot auto-approve"
                        )));
                    }
                    rt.acknowledge_work_review(
                        &pid,
                        &wid,
                        true,
                        Some(format!("Auto-approved by Inbox Steward: {reason}")),
                    )
                    .await
                    .map_err(|e| HarnessError::custom(std::io::Error::other(e.to_string())))?;
                    muts.fetch_add(1, Ordering::SeqCst);
                    Ok(ToolOutput::text(format!("Auto-approved verified review item {pid}/{wid}.")))
                }
            },
        );
    }

    let user_prompt = format!(
        "## Inbox Curation Sweep\n\
         Trigger: `{trigger_reason}`\n\
         Raw open entries: {} · Recent resolved prompts (24h): {} · Active Inbox Laws: {}\n\n\
         Call `inspect_open_inbox` first, then apply only high-confidence deduplication, sibling answer cleanup, bundling, or Inbox Law actions. Finish with a brief 1–2 sentence summary.",
        raw_entries.len(),
        recent_resolved.len(),
        active_laws.len(),
    );
    let prompt_preview = user_prompt.clone();

    let h = builder
        .build()
        .map_err(|e| RuntimeError::Internal(format!("build inbox_steward harness: {e}")))?;
    let out = h
        .run(user_prompt)
        .await
        .map_err(|e| RuntimeError::Internal(format!("inbox_steward run failed: {e}")))?;

    let tools = recorded_tools
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    let pass_out = InboxStewardPassOutput {
        summary: out.final_message.content.trim().to_string(),
        model: model_name,
        input_tokens: out.usage.input_tokens,
        output_tokens: out.usage.output_tokens,
        cached_input_tokens: cached_counter
            .load(std::sync::atomic::Ordering::SeqCst)
            .min(out.usage.input_tokens),
        tool_calls_executed: tool_calls_executed.load(Ordering::SeqCst),
        mutations_applied: mutations_applied.load(Ordering::SeqCst),
    };
    Ok((pass_out, tools, prompt_preview))
}

/// Spawn the background coalescing Inbox Steward worker loop on the runtime.
pub fn spawn_inbox_steward_loop(runtime: AnvilRuntime) -> tokio::task::JoinHandle<()> {
    let (tx, mut rx) = mpsc::unbounded_channel::<InboxStewardTrigger>();
    runtime.inbox_steward().register_sender(tx);

    tokio::spawn(async move {
        while let Some(first) = rx.recv().await {
            let mut manual_waiters: Vec<oneshot::Sender<Result<InboxStewardStatusDto>>> =
                Vec::new();
            let (mut reason, mut urgent_answer, mut force) = match first {
                InboxStewardTrigger::Event {
                    reason: r,
                    urgent_answer: u,
                } => (r, u, false),
                InboxStewardTrigger::Manual { force: f, reply } => {
                    manual_waiters.push(reply);
                    ("manual_curate".to_string(), true, f)
                }
            };

            // Short coalescing quiet window for automatic events (manual triggers run immediately).
            if manual_waiters.is_empty() {
                let cfg = runtime.inbox_steward().config();
                let quiet = Duration::from_millis(cfg.coalesce_window_ms);
                let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
                loop {
                    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    let wait = quiet.min(remaining);
                    match tokio::time::timeout(wait, rx.recv()).await {
                        Ok(Some(InboxStewardTrigger::Event {
                            reason: r,
                            urgent_answer: u,
                        })) => {
                            reason = r;
                            urgent_answer |= u;
                        }
                        Ok(Some(InboxStewardTrigger::Manual { force: f, reply })) => {
                            reason = "manual_curate".to_string();
                            force |= f;
                            urgent_answer = true;
                            manual_waiters.push(reply);
                            break;
                        }
                        Ok(None) => return,
                        Err(_) => break,
                    }
                }
            }

            if !runtime.leadership().is_writable_leader() {
                for waiter in manual_waiters {
                    let _ = waiter.send(Err(RuntimeError::InvalidArgument(
                        "Inbox Steward curation only runs on the writable Leader node".to_string(),
                    )));
                }
                continue;
            }

            let res =
                run_inbox_steward_pass(&runtime, &reason, force, urgent_answer, None).await;
            for waiter in manual_waiters {
                match &res {
                    Ok(st) => {
                        let _ = waiter.send(Ok(st.clone()));
                    }
                    Err(e) => {
                        let _ = waiter.send(Err(RuntimeError::Internal(e.to_string())));
                    }
                }
            }
        }
    })
}

/// Returns `true` when Inbox Steward's `resolve_from_answer` should wake the asking project's PM
/// with the operator's prior answer: specifically when `ref_prompt` was affirmatively answered by
/// the operator (`Answered` with non-empty answer text) AND the newly closed follow-up prompt was
/// created *after* `ref_prompt` was resolved (meaning the PM re-asked for confirmation after the
/// operator already gave the decision and is waiting before acting, rather than being a pre-answer
/// duplicate sibling).
pub(crate) fn should_forward_auto_resolved_answer(
    ref_prompt: &QuestionPromptDto,
    resolved_entry_created_at: DateTime<Utc>,
) -> bool {
    if ref_prompt.status != QuestionPromptStatus::Answered {
        return false;
    }
    if format_prompt_answer_summary(ref_prompt).trim().is_empty() {
        return false;
    }
    let Some(ref_resolved_at) = ref_prompt.resolved_at else {
        return false;
    };
    resolved_entry_created_at > ref_resolved_at
}

async fn forward_auto_resolved_answer_to_pm(
    rt: &AnvilRuntime,
    project_id: &str,
    dest: &str,
    resolved_title: &str,
    ref_prompt: &QuestionPromptDto,
    steward_reason: &str,
) -> bool {
    let pid = ProjectId::new(project_id);
    if rt
        .registry()
        .get_project(&pid)
        .await
        .ok()
        .flatten()
        .is_none()
    {
        return false;
    }
    let answer_summary = format_prompt_answer_summary(ref_prompt);
    if answer_summary.trim().is_empty() {
        return false;
    }
    let directive = format!(
        "Operator's prior decision (from prompt `{}` — \"{}\") already answers \"{}\":\n\
         {}\n\n\
         Inbox Steward auto-resolved the duplicate confirmation ({}). \
         Proceed directly with executing the operator-approved action now without asking the operator again.",
        ref_prompt.prompt_id,
        ref_prompt.title,
        resolved_title,
        answer_summary,
        steward_reason.trim()
    );
    let history_tail = rt
        .history()
        .recent_for_destination(dest, 12)
        .await
        .unwrap_or_default();
    let global_context = rt.registry().global_context().await.unwrap_or_default();
    let project_context = match rt.registry().project_plinth(&pid, 1500, 3).await {
        Ok(plinth) => {
            let mut s = plinth.snapshot.render_compact();
            if !plinth.kb_summary.trim().is_empty() {
                s.push_str("\nKB:\n");
                s.push_str(plinth.kb_summary.trim());
            }
            s
        }
        Err(_) => String::new(),
    };
    let organize_req = ProjectOrganizeRequest {
        call_id: format!("stans-{}", &Uuid::new_v4().simple().to_string()[..10]),
        burst_id: anvil_messages::BurstId::generate(),
        project_id: pid,
        intent: ClauseIntent::Steer,
        title: format!("Prior approval: {resolved_title}"),
        directive,
        priority: 10,
        source_message_ids: Vec::new(),
        target_work_id: None,
        history_tail,
        global_context,
        project_context,
    };
    rt.floor_tx()
        .send(ProjectFloorTrigger::UserDirective(Box::new(organize_req)))
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use anvil_protocol::{QuestionAnswerDto, QuestionPromptSource, StructuredQuestionDto};

    fn make_prompt(status: QuestionPromptStatus, resolved_at: Option<DateTime<Utc>>) -> QuestionPromptDto {
        QuestionPromptDto {
            prompt_id: "qprompt-ref".to_string(),
            source: QuestionPromptSource::AnvilAgent,
            title: "Remove the two backed-up worktrees?".to_string(),
            summary: None,
            project_id: Some("hazy-trade".to_string()),
            harness: None,
            thread_id: None,
            worker_id: None,
            destination: Some("local_chat".to_string()),
            topic_key: None,
            fingerprint: None,
            superseded_by: None,
            questions: vec![StructuredQuestionDto {
                id: "q1".to_string(),
                header: Some("Cleanup".to_string()),
                question: "Remove both?".to_string(),
                options: Vec::new(),
                multi_select: false,
                allow_other: true,
                is_secret: false,
            }],
            status,
            answers: vec![QuestionAnswerDto {
                question_id: "q1".to_string(),
                selected: vec!["Remove both detached worktrees after rechecking backups".to_string()],
                other_text: None,
            }],
            resolved_by: Some("user".to_string()),
            created_at: Utc::now() - ChronoDuration::hours(2),
            resolved_at,
        }
    }

    #[test]
    fn forward_auto_resolved_answer_only_for_post_answer_reasks() {
        let answered_at = Utc::now() - ChronoDuration::minutes(30);
        let ref_prompt = make_prompt(QuestionPromptStatus::Answered, Some(answered_at));

        // Follow-up confirmation asked AFTER the operator answered -> MUST wake PM!
        assert!(should_forward_auto_resolved_answer(
            &ref_prompt,
            answered_at + ChronoDuration::minutes(20),
        ));

        // Older duplicate asked BEFORE the operator answered -> PM already received the answer.
        assert!(!should_forward_auto_resolved_answer(
            &ref_prompt,
            answered_at - ChronoDuration::minutes(20),
        ));

        // Dismissed prompt -> never auto-executes work.
        let dismissed = make_prompt(QuestionPromptStatus::Dismissed, Some(answered_at));
        assert!(!should_forward_auto_resolved_answer(
            &dismissed,
            answered_at + ChronoDuration::minutes(5),
        ));
    }
}
