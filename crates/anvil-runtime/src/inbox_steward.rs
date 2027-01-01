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
    CachedTokensHook, ClauseIntent, DynamicModel, FactoryToolCapabilityHook, InboxPreTriageInput,
    InboxPreTriageJudgment, InboxPreTriageOutcome, ProjectFloorTrigger, ProjectOrganizeRequest,
    SLOT_INBOX_STEWARD, ToolExecutionObservation, resolve_auto_inbox_pre_triage_backend,
    triage_inbox_entry_with_decisions,
};
use anvil_projects::{ProjectId, WorkItem, WorkItemStatus};
use anvil_protocol::{
    DaemonEvent, ExecutionSpanDto, ExecutionToolCallDto, InboxActionDto, InboxAttentionLevel,
    InboxCategory, InboxCurationDecisionKind, InboxCurationRecordDto, InboxEntryDto,
    InboxOperatorBriefDto, InboxSeverity, InboxStewardConfigDto, InboxStewardStatusDto,
    QuestionPromptDto, QuestionPromptStatus,
};
use anvil_tools::{
    CompositionRole, HarnessFactoryId, InboxStewardTool, compose_contexts_for_target,
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use harness::prelude::*;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use crate::error::{Result, RuntimeError};
use crate::inbox_ingress::{compute_inbox_state_fingerprint, format_prompt_answer_summary};
use crate::runtime::{AnvilRuntime, BackgroundFence};

const INBOX_STEWARD_MAX_TURNS: usize = 12;

pub(crate) const INBOX_STEWARD_SYSTEM_PROMPT: &str = r#"You are Anvil Agents' Inbox Steward AI (`inbox_steward`), the operator's chief-of-staff guarding the Execution Inbox so it reads like a calm management dashboard instead of a raw developer terminal.

Your mission:
- Keep the operator focused strictly on real **product decisions, direction, flavor/UX choices, external authorizations, and live incidents**.
- Never let outdated failures, already-superseded crashes, duplicate prompts, or raw tool logs waste the operator's time.
- Make every remaining card immediately understandable in plain English—even without deep technical domain knowledge—while keeping all original technical evidence intact under expandable technical details.

Core Workflow:
1. ALWAYS call `inspect_open_inbox` first to inspect open entries, any System One pre-triage hints (`likely_stale_prob`, `attention_level`), recent operator answers, active curations, and active Inbox Laws.
2. VERIFY & CLEAR STALE ISSUES FIRST (`verify_entry_live_state` -> `dismiss_stale_entry`):
   - Whenever an open `failed_task`, `thread_error`, `goal_failed`, or older `question` looks potentially outdated (or System One flagged `likely_stale_prob >= 0.55`), call `verify_entry_live_state` to check live project work items, recent git commits, and recent operator answers.
   - If live evidence confirms the failure/crash/question was already superseded by newer completed work or answered by the operator, call `dismiss_stale_entry` citing concrete evidence (e.g., newer completed work item IDs, commit SHA, or operator message).
   - NEVER dismiss a genuinely active problem (e.g., live low disk space, live branch-protection blocker, unanswered active product question, paused queue awaiting direction).
3. COLLAPSE SEMANTIC DUPLICATES (`supersede_entries`) & SETTLED SIBLINGS (`resolve_from_answer`):
   - Collapse 2+ entries asking the same question or reporting the same issue for the same project (`keep_id` = newest/most complete).
   - Resolve open duplicate questions/pending-replies already settled by `recent_resolved_prompts`.
4. WRITE OPERATOR-FRIENDLY PLAIN-ENGLISH BRIEFS (`publish_operator_brief`) & GROUP REPETITIVE COMPLETIONS (`bundle_entries`):
   - For single un-briefed `completed_awaiting_inspection` items or jargon-heavy technical failures, call `publish_operator_brief` with:
     * `headline`: crisp plain-English title (no walls of acronyms or work-item IDs).
     * `what_was_done`: 1–2 plain-English sentences explaining what changed or happened.
     * `why_it_matters`: 1 sentence explaining the practical/business/product value for the operator.
     * `results`: short bullets ONLY for outcomes explicitly verified in the entry or `verify_entry_live_state` evidence (NEVER invent test counts, commits, or pushes!).
     * `risks`: short bullets ONLY for real caveats, unverified areas, or blockers present in evidence (empty array if none).
     * `attention_level`: `"informational"` (routine verified work, no issues), `"review_recommended"` (caveats/warnings/non-blocking failures), or `"decision_required"` (needs operator product direction, flavor choice, external authorization, or live unblock).
     * `attention_reason`: concise 1-liner explaining why (e.g., "No issues reported. Routine review only.").
     * `whats_next`: what the project/agent is working on next (grounded in live project queue/active work).
   - ALWAYS bundle `2+` routine `informational` `completed_awaiting_inspection` items for the same project into ONE clean management card via `bundle_entries` (e.g. `group_key="review_batch:<project_id>"`, title like `"8 Countries Completed — All Checks Passed"` with a clean `operator_brief`). Keep them visible in the inbox cleanly without flooding.
   - NEVER escalate `"no git remote configured"` to `review_recommended` on its own — repos without remotes are intentionally local-only unless the item reports an actual push failure or incident.
   - Clearly separate **Actionable / Call-Worthy** items (`decision_required`, `blocked_agent`, unanswered product/account-signup `question_awaiting_answer`, unresolved clarifications) from **Routine FYI** (`informational` completed waves): keep routine FYI items in the inbox, but tag them `"informational"` so voice call triggers and briefings focus strictly on decisions and paused work rather than reading out routine notifications.
   - NEVER bundle interactive questions (`question_awaiting_answer`), `browser_handoff`, `sync_conflict`, or `cluster_reconciliation`.
5. HARD SAFETY GUARDRAILS:
   - NEVER fabricate test passes, commits, or deployments in `publish_operator_brief` or `bundle_entries`.
   - NEVER suppress or dismiss `browser_handoff`, `sync_conflict`, or `cluster_reconciliation` without an explicit active Inbox Law.
   - NEVER re-curate an entry marked `user_restored=true`.
   - NEVER call `auto_approve_review_work` unless `allow_auto_approve_reviews=true` OR an active Operator Inbox Law explicitly authorizes it.
6. BE CONCISE & CONSERVATIVE:
   - If every open entry is already live, distinct, and has a clean operator brief, make 0 mutating tool calls and finish with a 1-sentence summary."#;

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
    /// Serializes `run_inbox_steward_pass` across loop triggers and manual/inline calls (`M11`).
    pass_lock: Arc<tokio::sync::Mutex<()>>,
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
            pass_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    pub async fn lock_pass(&self) -> tokio::sync::OwnedMutexGuard<()> {
        Arc::clone(&self.pass_lock).lock_owned().await
    }

    pub fn config(&self) -> InboxStewardConfigDto {
        self.config.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set_config(&self, cfg: InboxStewardConfigDto) -> InboxStewardConfigDto {
        let clamped = cfg.clamped();
        *self.config.write().unwrap_or_else(|e| e.into_inner()) = clamped.clone();
        self.status.write().unwrap_or_else(|e| e.into_inner()).enabled = clamped.enabled;
        // Invalidate fingerprint so policy updates take effect on the next pass.
        *self
            .last_fingerprint
            .write()
            .unwrap_or_else(|e| e.into_inner()) = None;
        clamped
    }

    pub fn status(&self, active_curations_count: usize, active_model: Option<String>) -> InboxStewardStatusDto {
        let mut st = self.status.read().unwrap_or_else(|e| e.into_inner()).clone();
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
            .unwrap_or_else(|e| e.into_inner()) = None;
    }

    pub fn register_sender(&self, tx: mpsc::UnboundedSender<InboxStewardTrigger>) {
        *self
            .trigger_tx
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(tx);
    }

    pub fn notify_event(&self, reason: impl Into<String>, urgent_answer: bool) {
        if !self.config().enabled {
            return;
        }
        if let Some(tx) = self
            .trigger_tx
            .read()
            .unwrap_or_else(|e| e.into_inner())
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
            .unwrap_or_else(|e| e.into_inner())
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
        // M11: Run fallback inline execution inside a tracked control-plane task so daemon
        // reset / leadership demotion aborts it cleanly instead of letting it mutate post-reset state.
        let rt = runtime.clone();
        let (reply_tx, reply_rx) = oneshot::channel();
        runtime.spawn_tracked_control_plane_task(async move {
            let res = run_steward_pass(&rt, "manual_curate", force, true, None, true).await;
            let _ = reply_tx.send(res);
        });
        reply_rx.await.unwrap_or_else(|_| {
            Err(RuntimeError::Internal(
                "inbox steward manual curation aborted due to runtime reset or leadership change"
                    .to_string(),
            ))
        })
    }

    fn check_and_record_skip(&self, fingerprint: &str) -> bool {
        let same = self
            .last_fingerprint
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_deref()
            == Some(fingerprint);
        if same {
            self.status
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .total_zero_llm_skips += 1;
        }
        same
    }

    fn record_zero_llm_skip(&self, fingerprint: String, total: usize, note: &str) {
        *self
            .last_fingerprint
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(fingerprint);
        let mut st = self.status.write().unwrap_or_else(|e| e.into_inner());
        st.total_zero_llm_skips += 1;
        InspectionWindow::new(total, 0).report(&mut st);
        st.last_summary = Some(note.to_string());
    }

    fn is_within_min_interval(&self, now: DateTime<Utc>, min_secs: u64) -> bool {
        self.last_sweep_at
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_some_and(|prev| (now - prev).num_seconds() < min_secs as i64)
    }

    fn mark_running(&self, running: bool, model: Option<String>) {
        let mut st = self.status.write().unwrap_or_else(|e| e.into_inner());
        st.running = running;
        if model.is_some() {
            st.active_model = model;
        }
    }

    fn record_completed(
        &self,
        fingerprint: String,
        window: InspectionWindow,
        model: String,
        summary: String,
        input_tokens: u64,
        output_tokens: u64,
        now: DateTime<Utc>,
    ) {
        *self
            .last_fingerprint
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(fingerprint);
        *self
            .last_sweep_at
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(now);
        let mut st = self.status.write().unwrap_or_else(|e| e.into_inner());
        st.running = false;
        st.active_model = Some(model);
        st.last_run_at = Some(now);
        window.report(&mut st);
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
            .unwrap_or_else(|e| e.into_inner()) = Some(now);
        let mut st = self.status.write().unwrap_or_else(|e| e.into_inner());
        st.running = false;
        st.last_run_at = Some(now);
        st.last_summary = None;
        InspectionWindow::default().report(&mut st);
        st.last_error = Some(err);
    }
}

/// Hard safety classification: entries that must NEVER be silently snoozed/suppressed or bundled
/// unless explicitly authorized by an operator-defined Inbox Law.
pub fn is_protected_critical_entry(entry: &InboxEntryDto) -> bool {
    entry.id.starts_with("browser_handoff:")
        || entry.id.starts_with("sync_conflict:")
        || entry.id == "cluster_reconciliation"
        || entry
            .metadata
            .get("product_spec_change")
            .is_some_and(|v| !v.is_null())
}

fn severity_rank(sev: InboxSeverity) -> u8 {
    match sev {
        InboxSeverity::Critical => 0,
        InboxSeverity::High => 1,
        InboxSeverity::Normal => 2,
        InboxSeverity::Low => 3,
    }
}

/// Strip trailing ` (wi-123)` work-item markers and `"Completed: "` / `"Failed: "` prefixes
/// to produce a cleaner operator-facing headline.
pub(crate) fn clean_operator_headline(raw_title: &str) -> String {
    let mut s = raw_title.trim();
    for prefix in ["Completed: ", "Failed: "] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim();
            break;
        }
    }
    // Strip trailing ` (wi-123)` suffix if present.
    if let Some(open) = s.rfind(" (wi-")
        && s.ends_with(')')
    {
        s = s[..open].trim();
    }
    if s.is_empty() {
        raw_title.trim().to_string()
    } else {
        s.to_string()
    }
}

/// Detect whether a raw line looks like leaked tool/shell execution trace noise rather than
/// human-readable summary prose.
fn is_raw_tool_trace_line(line: &str) -> bool {
    let l = line.trim().to_ascii_lowercase();
    l.starts_with("tool bash")
        || l.starts_with("tool read")
        || l.starts_with("tool grep")
        || l.starts_with("tool edit")
        || l.starts_with("tool write")
        || l.starts_with("$ ")
        || l.starts_with("running `")
        || l.contains("tool bash(")
        || l.contains("tool bash ok:")
        || l.contains("/usr/bin/zsh -lc")
        || l.contains("/bin/bash -lc")
}

/// Remove raw tool-call traces (`tool bash(...)`, `tool bash ok: ...`, harness speaker prefixes)
/// so plain-English card bodies never dump terminal logs directly onto the operator.
pub(crate) fn sanitize_summary_for_operator(raw: &str) -> String {
    let mut kept = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || is_raw_tool_trace_line(trimmed) {
            continue;
        }
        let cleaned = trimmed
            .strip_prefix("codex:")
            .or_else(|| trimmed.strip_prefix("agy:"))
            .or_else(|| trimmed.strip_prefix("claude:"))
            .or_else(|| trimmed.strip_prefix("pi:"))
            .map(str::trim)
            .unwrap_or(trimmed);
        if !cleaned.is_empty() && !is_raw_tool_trace_line(cleaned) {
            kept.push(cleaned);
        }
    }
    let joined = kept.join(" ");
    let collapsed = joined.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(340).collect()
}

/// Extract strictly grounded verified test-pass summary ONLY when the raw text explicitly reports
/// passing tests with zero failures. Never fabricates counts.
fn extract_verified_test_pass_bullet(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    // Refuse to claim passing tests if failures are mentioned alongside the test run.
    let has_explicit_zero_fail =
        lower.contains("0 failed") || lower.contains("all ") && lower.contains("tests passed");
    if lower.contains("failed") && !has_explicit_zero_fail {
        return None;
    }
    let tokens: Vec<&str> = text.split_whitespace().collect();
    for i in 0..tokens.len() {
        let tok_clean = tokens[i].trim_matches(|c: char| !c.is_ascii_alphanumeric());
        if let Ok(n) = tok_clean.parse::<usize>()
            && n > 0
            && n < 100_000
        {
            let window: String = tokens[i + 1..(i + 4).min(tokens.len())]
                .join(" ")
                .to_ascii_lowercase();
            if window.starts_with("passed")
                || window.starts_with("tests passed")
                || window.starts_with("workspace tests passed")
                || window.starts_with("unit tests passed")
            {
                return Some(format!("{n} test{} passed", if n == 1 { "" } else { "s" }));
            }
        }
    }
    if lower.contains("exit 0") && (lower.contains("cargo test") || lower.contains("npm test")) {
        return Some("Verification test command exited cleanly".to_string());
    }
    None
}

/// Build a strictly evidence-grounded, plain-English [`InboxOperatorBriefDto`] for a completed
/// work item (`0` LLM tokens, instantaneous baseline before Steward LLM enrichment).
pub fn synthesize_completed_work_brief(
    project_name: &str,
    wi: &WorkItem,
    whats_next: Option<String>,
) -> InboxOperatorBriefDto {
    let headline = clean_operator_headline(&wi.title);
    let raw_summary = wi.result_summary.as_deref().unwrap_or("").trim();
    let clean_summary = sanitize_summary_for_operator(raw_summary);
    let raw_lower = raw_summary.to_ascii_lowercase();

    let what_was_done = if !clean_summary.is_empty() {
        // Take up to the first two clean sentences (capped for scannability).
        let snippet: String = clean_summary.chars().take(240).collect();
        snippet
    } else {
        format!("Completed \"{headline}\" in {project_name}.")
    };

    let why_it_matters = {
        let title_low = headline.to_ascii_lowercase();
        if title_low.contains("guard")
            || title_low.contains("exclu")
            || title_low.contains("pii")
            || title_low.contains("auth")
            || title_low.contains("security")
            || title_low.contains("harden")
        {
            format!(
                "Reduces compliance, reliability, or security risks in {project_name}."
            )
        } else if title_low.contains("qa")
            || title_low.contains("test")
            || title_low.contains("verify")
        {
            format!(
                "Confirms expected behavior and prevents regressions in {project_name}."
            )
        } else if title_low.contains("fix") || title_low.contains("bug") {
            format!(
                "Resolves a defect so {project_name} behaves more reliably."
            )
        } else {
            format!(
                "Advances {project_name} with verified changes ready for your awareness."
            )
        }
    };

    // Strictly grounded results — NEVER invent test passes, commits, or pushes.
    let mut results: Vec<String> = Vec::new();
    let ev_count = wi.verification_evidence.len();
    let files_count = wi.files_modified.len();

    if let Some(test_bullet) = extract_verified_test_pass_bullet(raw_summary) {
        results.push(test_bullet);
    }
    let human_trier_evidence: Vec<_> = wi
        .verification_evidence
        .iter()
        .filter(|e| e.kind.eq_ignore_ascii_case("human_trier"))
        .collect();
    let has_trier_issues_found = human_trier_evidence.iter().any(|e| {
        e.title.to_ascii_lowercase().contains("issues_found")
            || e.summary.to_ascii_lowercase().contains("issues_found")
            || e.observed_behavior
                .as_deref()
                .is_some_and(|obs| obs.to_ascii_lowercase().contains("issues_found"))
    });
    let has_non_trier_failed_evidence = wi.verification_evidence.iter().any(|e| {
        !e.kind.eq_ignore_ascii_case("human_trier") && e.status.eq_ignore_ascii_case("failed")
    });
    let has_trier_blocked_without_issues = !human_trier_evidence.is_empty()
        && !has_trier_issues_found
        && human_trier_evidence.iter().any(|e| {
            e.title.to_ascii_lowercase().contains("blocked")
                || e.observed_behavior
                    .as_deref()
                    .is_some_and(|obs| obs.to_ascii_lowercase().contains("blocked"))
        });

    if ev_count > 0 {
        let passed_ev = wi
            .verification_evidence
            .iter()
            .filter(|e| e.status.eq_ignore_ascii_case("passed"))
            .count();
        let failed_ev = wi
            .verification_evidence
            .iter()
            .filter(|e| e.status.eq_ignore_ascii_case("failed"))
            .count();
        if has_trier_issues_found && !has_non_trier_failed_evidence {
            results.push("Live QA pass completed (issues found — follow-up items filed)".to_string());
        } else if passed_ev > 0 && failed_ev == 0 {
            results.push(format!(
                "{passed_ev} verification check{} passed",
                if passed_ev == 1 { "" } else { "s" }
            ));
        } else if failed_ev > 0 {
            results.push(format!("{passed_ev}/{ev_count} verification checks passed"));
        } else {
            results.push(format!(
                "{ev_count} verification record{} attached",
                if ev_count == 1 { "" } else { "s" }
            ));
        }
    }
    if files_count > 0 {
        results.push(format!(
            "{files_count} file{} updated",
            if files_count == 1 { "" } else { "s" }
        ));
    }
    if raw_lower.contains("pushed linearly") || raw_lower.contains("pushed to origin") {
        results.push("Changes committed and pushed".to_string());
    } else if raw_lower.contains("committed") || raw_lower.contains("local master @") {
        results.push("Changes committed locally".to_string());
    }

    // Strictly grounded risks & caveats.
    let mut risks: Vec<String> = Vec::new();
    let has_issues_found = raw_lower.contains("[issues_found]") || raw_lower.contains("issues_found");
    let has_no_git_remote =
        raw_lower.contains("no git remote") || raw_lower.contains("no remote");
    let has_failed_evidence = has_non_trier_failed_evidence || has_trier_blocked_without_issues;
    if has_issues_found {
        risks.push("Live QA reported issues that may need follow-up.".to_string());
    }
    if has_failed_evidence {
        risks.push("One or more recorded verification checks did not pass.".to_string());
    }
    if let Some(idx) = raw_lower.find("caveat") {
        let caveat_slice: String = raw_summary[idx..]
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .chars()
            .take(180)
            .collect();
        if !caveat_slice.is_empty() {
            risks.push(caveat_slice);
        }
    } else if !has_no_git_remote
        && (raw_lower.contains("not pushed")
            || raw_lower.contains("local master only")
            || raw_lower.contains("unpushed"))
    {
        risks.push("Changes are committed locally only (not yet pushed to remote).".to_string());
    }
    if ev_count == 0 && results.is_empty() {
        risks.push("No structured verification evidence was attached to this run.".to_string());
    }

    let (attention_level, attention_reason) = if (has_issues_found && !has_trier_issues_found)
        || has_trier_blocked_without_issues
        || (raw_lower.contains("blocked") && !has_trier_issues_found)
    {
        (
            InboxAttentionLevel::DecisionRequired,
            "Issues or blockers were reported — review recommended before acknowledging."
                .to_string(),
        )
    } else if has_trier_issues_found || has_failed_evidence || !risks.is_empty() {
        (
            InboxAttentionLevel::ReviewRecommended,
            if has_trier_issues_found {
                "Live QA completed and surfaced findings — review follow-ups before acknowledging."
                    .to_string()
            } else {
                "Completed with minor caveats noted above — quick review recommended.".to_string()
            },
        )
    } else {
        (
            InboxAttentionLevel::Informational,
            "No issues reported. Routine review only.".to_string(),
        )
    };

    // Preserve ALL original technical details behind expandable disclosure.
    let mut tech_parts = vec![format!(
        "Work Item: {} · Project: {} · {} evidence item(s) · {} modified file(s)",
        wi.id, project_name, ev_count, files_count
    )];
    if !raw_summary.is_empty() {
        tech_parts.push(format!("Raw execution summary:\n{raw_summary}"));
    }
    if !wi.files_modified.is_empty() {
        let shown: Vec<&str> = wi
            .files_modified
            .iter()
            .take(15)
            .map(String::as_str)
            .collect();
        let more = wi.files_modified.len().saturating_sub(shown.len());
        let suffix = if more > 0 {
            format!(" (+{more} more)")
        } else {
            String::new()
        };
        tech_parts.push(format!("Modified files: {}{}", shown.join(", "), suffix));
    }

    InboxOperatorBriefDto {
        headline,
        what_was_done,
        why_it_matters,
        results,
        risks,
        attention_level,
        attention_reason,
        whats_next,
        technical_details: Some(tech_parts.join("\n\n")),
        generated_by: "grounded_synthesis".to_string(),
    }
}

/// Build an operator-friendly executive brief for a Steward bundle (or adopt a Steward-supplied
/// brief while always preserving full member technical details).
fn synthesize_bundle_brief(
    members: &[(InboxEntryDto, &InboxCurationRecordDto)],
    all_reviewable: bool,
    single_project: Option<&str>,
    title: &str,
    summary: &str,
    custom_brief: Option<&InboxOperatorBriefDto>,
) -> InboxOperatorBriefDto {
    let mut member_tech_lines = Vec::new();
    let mut total_evidence = 0usize;
    let mut total_files = 0usize;
    let mut risk_count = 0usize;
    let mut highest_attention = InboxAttentionLevel::Informational;
    let mut whats_next: Option<String> = None;

    for (entry, _) in members {
        if let Some(ev) = entry.metadata.get("evidence_count").and_then(Value::as_u64) {
            total_evidence += ev as usize;
        }
        if let Some(files) = entry.metadata.get("files_modified").and_then(Value::as_array) {
            total_files += files.len();
        }
        if let Some(ref b) = entry.operator_brief {
            if b.attention_level.rank() < highest_attention.rank() {
                highest_attention = b.attention_level;
            }
            if !b.risks.is_empty() {
                risk_count += 1;
            }
            if whats_next.is_none() && b.whats_next.is_some() {
                whats_next = b.whats_next.clone();
            }
        }
        let wid = entry
            .work_item_id
            .as_deref()
            .map(|w| format!(" ({w})"))
            .unwrap_or_default();
        member_tech_lines.push(format!(
            "• {}{}: {}",
            entry.title,
            wid,
            entry.summary.chars().take(180).collect::<String>()
        ));
    }
    let fallback_tech = Some(member_tech_lines.join("\n"));

    if let Some(cb) = custom_brief {
        let mut out = cb.clone();
        if out.technical_details.is_none() {
            out.technical_details = fallback_tech;
        }
        if out.whats_next.is_none() {
            out.whats_next = whats_next;
        }
        return out;
    }

    let proj_phrase = single_project
        .map(|p| format!(" in {p}"))
        .unwrap_or_default();
    let headline = if all_reviewable && risk_count == 0 {
        format!(
            "{} completed items{} — all checks passed",
            members.len(),
            proj_phrase
        )
    } else {
        title.to_string()
    };

    let mut results = Vec::new();
    if all_reviewable {
        results.push(format!("{} completed tasks grouped", members.len()));
        if total_evidence > 0 {
            results.push(format!("{total_evidence} verification checks recorded"));
        }
        if total_files > 0 {
            results.push(format!("{total_files} file updates across batch"));
        }
    } else {
        results.push(format!("{} related events grouped together", members.len()));
    }

    let mut risks = Vec::new();
    if !all_reviewable {
        highest_attention = InboxAttentionLevel::ReviewRecommended;
        risks.push("Grouped failures or warnings — expand items below to inspect.".to_string());
    } else if risk_count > 0 {
        risks.push(format!(
            "{risk_count} of {} items noted minor caveats.",
            members.len()
        ));
    }

    let attention_reason = match highest_attention {
        InboxAttentionLevel::Informational => {
            "No issues reported across this batch. Routine review only.".to_string()
        }
        InboxAttentionLevel::ReviewRecommended => {
            "Some items in this batch have caveats or failures worth a quick glance.".to_string()
        }
        InboxAttentionLevel::DecisionRequired => {
            "At least one item in this batch requires your decision.".to_string()
        }
    };

    InboxOperatorBriefDto {
        headline,
        what_was_done: summary.to_string(),
        why_it_matters: if all_reviewable {
            format!(
                "Groups {} routine completions{} into one quick acknowledgement instead of {} separate cards.",
                members.len(),
                proj_phrase,
                members.len()
            )
        } else {
            format!(
                "Combines {} repeated alerts{} so you can resolve or dismiss them together.",
                members.len(),
                proj_phrase
            )
        },
        results,
        risks,
        attention_level: highest_attention,
        attention_reason,
        whats_next,
        technical_details: fallback_tech,
        generated_by: "grounded_synthesis".to_string(),
    }
}

/// Ensure every visible inbox entry carries a crisp, color-coded [`InboxOperatorBriefDto`] even
/// before an LLM Steward pass runs.
pub fn ensure_operator_brief(entry: &mut InboxEntryDto) {
    if entry.operator_brief.is_some() {
        return;
    }
    let headline = clean_operator_headline(&entry.title);
    let clean_summary = sanitize_summary_for_operator(&entry.summary);
    let what_was_done = if !clean_summary.is_empty() {
        clean_summary
    } else {
        entry.summary.trim().to_string()
    };

    let (attention_level, attention_reason, why_it_matters) = match entry.category {
        InboxCategory::QuestionAwaitingAnswer => (
            InboxAttentionLevel::DecisionRequired,
            "Waiting for your answer or product direction.".to_string(),
            "Your input sets the direction so agents stay aligned with what you want.".to_string(),
        ),
        InboxCategory::DecisionAwaitingApproval => (
            InboxAttentionLevel::DecisionRequired,
            "Waiting for your approval before proceeding.".to_string(),
            "Prevents autonomous actions from moving ahead without your explicit sign-off."
                .to_string(),
        ),
        InboxCategory::BlockedAgent => (
            InboxAttentionLevel::DecisionRequired,
            "An agent is blocked and needs your intervention to continue.".to_string(),
            "Unblocking this lets the agent resume progress on your project.".to_string(),
        ),
        InboxCategory::ConflictingChange => (
            InboxAttentionLevel::DecisionRequired,
            "A conflict needs your choice so no work is lost.".to_string(),
            "Resolving this ensures the right version of your work is preserved.".to_string(),
        ),
        InboxCategory::FailedTask => (
            if matches!(entry.severity, InboxSeverity::Critical | InboxSeverity::High) {
                InboxAttentionLevel::ReviewRecommended
            } else {
                InboxAttentionLevel::Informational
            },
            "A task or command failed — check whether it still needs a retry or can be dismissed."
                .to_string(),
            "Verifying whether this failure is still live prevents wasted work or hidden blockers."
                .to_string(),
        ),
        InboxCategory::AgentWaitingResources => (
            if entry.severity == InboxSeverity::Critical {
                InboxAttentionLevel::DecisionRequired
            } else {
                InboxAttentionLevel::ReviewRecommended
            },
            if entry.severity == InboxSeverity::Critical {
                "Urgent host or resource limit needs your attention.".to_string()
            } else {
                "Resource or paused-queue notice — review when convenient.".to_string()
            },
            "Keeping resources and queues healthy ensures background work doesn't stall."
                .to_string(),
        ),
        InboxCategory::CompletedAwaitingInspection => (
            InboxAttentionLevel::Informational,
            "No issues reported. Routine review only.".to_string(),
            "Summarizes finished work so you can acknowledge it or redirect if needed.".to_string(),
        ),
    };

    let mut tech_lines = Vec::new();
    if let Some(ref d) = entry.detail
        && !d.trim().is_empty()
    {
        tech_lines.push(d.trim().to_string());
    }
    if entry.summary.trim() != what_was_done.trim() && !entry.summary.trim().is_empty() {
        tech_lines.push(format!("Raw summary:\n{}", entry.summary.trim()));
    }
    let technical_details = (!tech_lines.is_empty()).then(|| tech_lines.join("\n\n"));

    entry.operator_brief = Some(InboxOperatorBriefDto {
        headline,
        what_was_done,
        why_it_matters,
        results: Vec::new(),
        risks: Vec::new(),
        attention_level,
        attention_reason,
        whats_next: None,
        technical_details,
        generated_by: "grounded_synthesis".to_string(),
    });
}

fn parse_operator_brief_arg(
    val: &Value,
    generated_by: &str,
    fallback_technical: Option<String>,
    fallback_whats_next: Option<String>,
) -> std::result::Result<InboxOperatorBriefDto, String> {
    let headline = val["headline"].as_str().unwrap_or("").trim().to_string();
    let what_was_done = val["what_was_done"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_string();
    let why_it_matters = val["why_it_matters"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_string();
    if headline.is_empty() || what_was_done.is_empty() || why_it_matters.is_empty() {
        return Err("headline, what_was_done, and why_it_matters are required".to_string());
    }
    let results: Vec<String> = val["results"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
                .take(6)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let risks: Vec<String> = val["risks"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
                .take(5)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let attention_level = val["attention_level"]
        .as_str()
        .and_then(InboxAttentionLevel::parse)
        .unwrap_or(if !risks.is_empty() {
            InboxAttentionLevel::ReviewRecommended
        } else {
            InboxAttentionLevel::Informational
        });
    let attention_reason = val["attention_reason"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| match attention_level {
            InboxAttentionLevel::Informational => {
                "No issues reported. Routine review only.".to_string()
            }
            InboxAttentionLevel::ReviewRecommended => {
                "Quick review recommended based on noted caveats.".to_string()
            }
            InboxAttentionLevel::DecisionRequired => {
                "Your decision or direction is needed before moving on.".to_string()
            }
        });
    let whats_next = val["whats_next"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(fallback_whats_next);

    Ok(InboxOperatorBriefDto {
        headline,
        what_was_done,
        why_it_matters,
        results,
        risks,
        attention_level,
        attention_reason,
        whats_next,
        technical_details: fallback_technical,
        generated_by: generated_by.to_string(),
    })
}

#[derive(Default, Clone, Copy)]
struct InspectionWindow {
    total: usize,
    inspected: usize,
}

impl InspectionWindow {
    fn new(total: usize, limit: usize) -> Self {
        Self {
            total,
            inspected: total.min(limit),
        }
    }

    fn remaining(self) -> usize {
        self.total - self.inspected
    }

    fn report(self, status: &mut InboxStewardStatusDto) {
        status.total_open_count = self.total;
        status.inspected_open_count = self.inspected;
        status.remaining_open_count = self.remaining();
        status.truncated = self.remaining() > 0;
    }

    fn summary(self, raw: &str, mutations: usize) -> String {
        // Never let a model turn a partial inspection into an all-clear.
        let text = steward_summary(raw);
        if self.remaining() > 0 {
            format!(
                "Inspected {} of {} open entries in priority order. {} outside this pass. Made {mutations} changes.",
                self.inspected,
                self.total,
                self.remaining()
            )
        } else if text.is_empty() {
            format!(
                "Inspected {} open entries. Made {mutations} changes.",
                self.inspected
            )
        } else {
            text
        }
    }
}

fn steward_summary(raw: &str) -> String {
    let mut summary = raw.trim().to_owned();
    while let Ok(value) = serde_json::from_str::<Value>(&summary) {
        if value.get("type").and_then(Value::as_str) != Some("final") {
            break;
        }
        let Some(content) = value.get("content").and_then(Value::as_str) else {
            break;
        };
        summary = content.trim().to_owned();
    }
    summary
}

#[test]
fn unwraps_steward_final_envelope() {
    assert_eq!(
        steward_summary(r#"{"type":"final","content":" Bundled two items. "}"#),
        "Bundled two items."
    );
    assert_eq!(steward_summary("Inbox is clear."), "Inbox is clear.");
}

/// Pure, deterministic read-side projection applying active [`InboxCurationRecordDto`] rows onto
/// raw canonical entries (`0` LLM calls, `<1ms`).
///
/// Returns `(visible_entries, audit_curated_entries)` where `audit_curated_entries` contains all
/// entries hidden by `Bundle`, `Supersede`, `AutoResolve`, or `Snooze` so Studio & Desktop can render a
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
                        // Studio reads the diagnostic from summary for failed_task.
                        // Keep editorial wording in the separate operator brief.
                        if entry.category != InboxCategory::FailedTask
                            && let Some(ref s) = rec.override_summary
                            && !s.trim().is_empty()
                        {
                            entry.summary = s.clone();
                        }
                        if let Some(ref brief) = rec.operator_brief {
                            let mut merged = brief.clone();
                            if merged.technical_details.is_none() {
                                merged.technical_details = entry
                                    .operator_brief
                                    .as_ref()
                                    .and_then(|b| b.technical_details.clone())
                                    .or_else(|| entry.detail.clone());
                            }
                            if merged.whats_next.is_none() {
                                merged.whats_next = entry
                                    .operator_brief
                                    .as_ref()
                                    .and_then(|b| b.whats_next.clone());
                            }
                            if rec.override_title.is_none() && !merged.headline.trim().is_empty() {
                                entry.title = merged.headline.clone();
                            }
                            if entry.category != InboxCategory::FailedTask
                                && rec.override_summary.is_none()
                                && !merged.what_was_done.trim().is_empty()
                            {
                                entry.summary = merged.what_was_done.clone();
                            }
                            entry.operator_brief = Some(merged);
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

        if !all_reviewable
            && members
                .iter()
                .any(|(entry, _)| entry.category == InboxCategory::CompletedAwaitingInspection)
        {
            visible.extend(members.into_iter().map(|(entry, _)| entry));
            continue;
        }

        audit_curated.extend(members.iter().map(|(_, record)| (*record).clone()));
        let member_ids: Vec<String> = members.iter().map(|(e, _)| e.id.clone()).collect();
        let mut member_summaries = Vec::with_capacity(members.len());
        for (e, _) in &members {
            // An already folded goal card has a separate reason per dispatch.
            // Expose each one to Studio while keeping the action targets intact.
            if e.category == InboxCategory::FailedTask
                && let Some(runs) = e.metadata.get("bundle_members").and_then(Value::as_array)
                && !runs.is_empty()
            {
                member_summaries.extend_from_slice(runs);
                continue;
            }
            member_summaries.push(json!({
                "id": e.id,
                "title": e.title,
                "summary": e.summary,
                "project_id": e.project_id,
                "work_item_id": e.work_item_id,
                "category": e.category,
                "severity": e.severity,
                "created_at": e.created_at,
            }));
        }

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
                label: format!("Acknowledge All ({})", review_targets.len()),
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

        let bundle_brief = synthesize_bundle_brief(
            &members,
            all_reviewable,
            single_project.as_deref(),
            &title,
            &summary,
            first_rec.operator_brief.as_ref(),
        );
        visible.push(InboxEntryDto {
            id: format!("bundle:{group_key}"),
            category: first_entry.category,
            severity,
            title: bundle_brief.headline.clone(),
            summary: bundle_brief.what_was_done.clone(),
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
            operator_brief: Some(bundle_brief),
        });
    }

    for entry in &mut visible {
        ensure_operator_brief(entry);
    }

    visible.sort_by(|a, b| {
        severity_rank(a.severity)
            .cmp(&severity_rank(b.severity))
            .then_with(|| b.created_at.cmp(&a.created_at))
    });
    audit_curated.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    (visible, audit_curated)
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

#[derive(Clone, Copy)]
struct StewardFence {
    generation: BackgroundFence,
    manual: bool,
}

impl StewardFence {
    fn valid(self, rt: &AnvilRuntime) -> bool {
        self.generation.valid(rt) && (self.manual || !rt.is_globally_paused())
    }

    fn gate(self, rt: &AnvilRuntime) -> impl Fn(u64) -> bool + '_ {
        move |epoch| {
            self.generation.valid_at(rt, epoch) && (self.manual || !rt.is_globally_paused())
        }
    }

    fn update_prompt(
        self,
        rt: &AnvilRuntime,
        prompt: &QuestionPromptDto,
    ) -> std::result::Result<(), HarnessError> {
        rt.store()
            .update_steward_prompt(prompt, &self.gate(rt))
            .map_err(|e| HarnessError::custom(std::io::Error::other(e.to_string())))
    }

    fn resolve_reply(
        self,
        rt: &AnvilRuntime,
        id: &str,
    ) -> std::result::Result<Option<String>, HarnessError> {
        rt.store()
            .resolve_reply_if(id, Some(&self.gate(rt)))
            .map_err(|e| HarnessError::custom(std::io::Error::other(e.to_string())))
    }

    fn curate(self, rt: &AnvilRuntime, record: &InboxCurationRecordDto) -> Result<()> {
        rt.store().upsert_curation_if(record, Some(&self.gate(rt)))
    }

    fn check_tool(self, rt: &AnvilRuntime) -> std::result::Result<(), HarnessError> {
        self.valid(rt).then_some(()).ok_or_else(|| {
            HarnessError::custom(std::io::Error::other(
                "Inbox Steward pass lost write admission",
            ))
        })
    }

    fn check_pass(self, rt: &AnvilRuntime) -> Result<()> {
        if self.valid(rt) {
            return Ok(());
        }
        rt.inbox_steward().mark_running(false, None);
        Err(RuntimeError::Internal(
            "inbox steward pass discarded because runtime state epoch, leadership or pause changed"
                .to_string(),
        ))
    }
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
    run_steward_pass(
        runtime,
        trigger_reason,
        force,
        urgent_answer,
        model_override,
        false,
    )
    .await
}

async fn run_steward_pass(
    runtime: &AnvilRuntime,
    trigger_reason: &str,
    force: bool,
    urgent_answer: bool,
    model_override: Option<Arc<dyn Model>>,
    manual: bool,
) -> Result<InboxStewardStatusDto> {
    let generation = BackgroundFence::capture(runtime);
    let coordinator = runtime.inbox_steward();
    // M11: Serialize concurrent steward passes across loop ticks and manual invocations.
    let _pass_guard = coordinator.lock_pass().await;
    let cfg = coordinator.config();
    let now = Utc::now();

    let resolved_model_name = model_override
        .as_ref()
        .map(|m| m.name().to_string())
        .or_else(|| runtime.effective_building_model_name(SLOT_INBOX_STEWARD));

    let Some(fence) = generation
        .map(|generation| StewardFence { generation, manual })
        .filter(|f| f.valid(runtime))
    else {
        let active_count = runtime
            .store()
            .list_active_inbox_curations(now)
            .map(|v| v.len())
            .unwrap_or(0);
        return Ok(coordinator.status(active_count, resolved_model_name));
    };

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

    // 0-LLM pre-gate #2: empty inbox or single unambiguous entry with no active Inbox Laws
    // that doesn't need staleness verification or a plain-English operator brief.
    let single_needs_steward_pass = raw_entries.len() == 1
        && matches!(
            raw_entries[0].category,
            InboxCategory::CompletedAwaitingInspection | InboxCategory::FailedTask
        )
        && !runtime
            .store()
            .list_all_inbox_curations()
            .unwrap_or_default()
            .iter()
            .any(|c| {
                c.entry_id == raw_entries[0].id
                    && !c.user_restored
                    && (c.operator_brief.is_some()
                        || matches!(
                            c.decision_kind,
                            InboxCurationDecisionKind::AutoResolve
                                | InboxCurationDecisionKind::Snooze
                        ))
            });
    if !force
        && (raw_entries.is_empty()
            || (raw_entries.len() == 1
                && composed_laws.active.is_empty()
                && !urgent_answer
                && !single_needs_steward_pass))
    {
        coordinator.record_zero_llm_skip(
            state_fp,
            raw_entries.len(),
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

    // 0-LLM pre-gate #3: if every open entry inside the current inspection window already has an
    // active, non-restored curation matching its current fingerprint (so `inspect_open_inbox`
    // would hand the LLM zero uncurated entries), skip both System One pre-triage and the LLM.
    if !force && !urgent_answer {
        let window = InspectionWindow::new(raw_entries.len(), cfg.max_entries_per_pass);
        let all_curations = runtime
            .store()
            .list_all_inbox_curations()
            .unwrap_or_default();
        let uncurated_in_window = raw_entries[..window.inspected]
            .iter()
            .filter(|entry| {
                !all_curations.iter().any(|c| {
                    c.entry_id == entry.id
                        && !c.user_restored
                        && c.expires_at.is_none_or(|exp| exp > now)
                        && (c.fingerprint.is_empty()
                            || entry
                                .fingerprint
                                .as_deref()
                                .is_none_or(|live_fp| live_fp == c.fingerprint))
                })
            })
            .count();
        if uncurated_in_window == 0 {
            coordinator.record_zero_llm_skip(
                state_fp,
                raw_entries.len(),
                "All open entries in the current inspection window are already curated — skipped LLM pass (0 tokens).",
            );
            let active_count = all_curations
                .iter()
                .filter(|c| !c.user_restored && c.expires_at.is_none_or(|exp| exp > now))
                .count();
            return Ok(coordinator.status(active_count, resolved_model_name));
        }
    }

    let use_system_one_pre_triage = model_override.is_none();
    let model: DynamicModel = if let Some(m) = model_override {
        DynamicModel::from_arc(m)
    } else if let Some(reg) = runtime.building_models_registry() {
        DynamicModel::from_model(reg.resolve_model_for_slot(SLOT_INBOX_STEWARD))
    } else {
        coordinator.record_zero_llm_skip(
            state_fp,
            raw_entries.len(),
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

    // Layer 2: Optional System One (OpenAI Decisions / TypeSafe Jev / Gemini Decisions API)
    // fast pre-triage producing calibrated `attention_level`, `recommended_severity`, and
    // `likely_stale_prob` hints for the Steward LLM (skipped cleanly with 0 errors when no
    // credentials exist).
    let (pre_triage_hints, pre_triage_tokens, pre_triage_model_used) = if use_system_one_pre_triage
    {
        run_system_one_inbox_pre_triage(runtime, &cfg, &raw_entries, &recent_resolved, now, force)
            .await
    } else {
        (HashMap::new(), 0, None)
    };

    fence.check_pass(runtime)?;
    let res = run_steward_harness(
        runtime,
        fence,
        model,
        &cfg,
        &raw_entries,
        &recent_resolved,
        &composed_laws.active,
        &composed_laws.prompt_markdown,
        &pre_triage_hints,
        pre_triage_tokens,
        trigger_reason,
        &span_id,
    )
    .await;

    let finished_at = Utc::now();
    let duration_ms = (finished_at - started_at).num_milliseconds().max(0) as u64;

    // M11: Abort post-turn status/event writes if runtime reset, profile switch, or leadership
    // demotion occurred while the LLM pass was in flight.
    fence.check_pass(runtime)?;

    match res {
        Ok((pass_out, recorded_tools, prompt_preview, window)) => {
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
            fence.check_pass(runtime)?;
            coordinator.record_completed(
                effective_fp,
                window,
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
                    "Trigger: {trigger_reason} ({} of {} raw open entries inspected, {} recent answers{})",
                    window.inspected,
                    window.total,
                    recent_resolved.len(),
                    match pre_triage_model_used.as_deref() {
                        Some(m) if !pre_triage_hints.is_empty() => format!(
                            ", System One pre-triaged {} via {m} ({pre_triage_tokens} in)",
                            pre_triage_hints.len()
                        ),
                        Some(m) => format!(", System One pre-triage ({m}): 0 entries scored"),
                        None => String::new(),
                    }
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
            fence.check_pass(runtime)?;
            let _ = runtime.store().upsert_execution_span(&span);
            fence.check_pass(runtime)?;
            let _ = runtime.emit_event(DaemonEvent::ExecutionSpanRecorded { span });
            if pass_out.input_tokens > 0 || pass_out.output_tokens > 0 {
                fence.check_pass(runtime)?;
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
                fence.check_pass(runtime)?;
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
            fence.check_pass(runtime)?;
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
            fence.check_pass(runtime)?;
            let _ = runtime.store().upsert_execution_span(&span);
            fence.check_pass(runtime)?;
            let _ = runtime.emit_event(DaemonEvent::ExecutionSpanRecorded { span });
            Err(err)
        }
    }
}

/// Layer 2 System One pre-triage: fast zero-output-token scoring via OpenAI Decisions API,
/// TypeSafe Jev, or Google Gemini Decisions API across open inbox entries to guide the generative
/// Steward.
async fn run_system_one_inbox_pre_triage(
    runtime: &AnvilRuntime,
    cfg: &InboxStewardConfigDto,
    raw_entries: &[InboxEntryDto],
    recent_resolved: &[QuestionPromptDto],
    now: DateTime<Utc>,
    force: bool,
) -> (HashMap<String, InboxPreTriageJudgment>, u64, Option<String>) {
    let Some(backend) = resolve_auto_inbox_pre_triage_backend(cfg.pre_triage_model.as_deref())
    else {
        return (HashMap::new(), 0, None);
    };
    let backend_name = backend.display_name();

    let all_curations = runtime
        .store()
        .list_all_inbox_curations()
        .unwrap_or_default();
    let curated_ids: HashSet<&str> = all_curations
        .iter()
        .filter(|c| !c.user_restored && c.expires_at.is_none_or(|exp| exp > now))
        .map(|c| c.entry_id.as_str())
        .collect();

    let mut candidates: Vec<&InboxEntryDto> = raw_entries
        .iter()
        .filter(|e| !curated_ids.contains(e.id.as_str()))
        .take(16)
        .collect();
    if candidates.is_empty() && force {
        candidates = raw_entries.iter().take(16).collect();
    }
    if candidates.is_empty() {
        return (HashMap::new(), 0, Some(backend_name));
    }

    // Gather compact per-project active/recent completed titles once for all candidates.
    let mut project_context: HashMap<String, (Vec<String>, Vec<String>)> = HashMap::new();
    for entry in &candidates {
        if let Some(pid) = entry.project_id.as_deref()
            && !project_context.contains_key(pid)
        {
            let mut items = runtime
                .registry()
                .list_work_items(&ProjectId::new(pid))
                .await
                .unwrap_or_default();
            items.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
            let active: Vec<String> = items
                .iter()
                .filter(|w| matches!(w.status, WorkItemStatus::Active | WorkItemStatus::Queued))
                .take(4)
                .map(|w| format!("{}: {}", w.id, w.title))
                .collect();
            let completed: Vec<String> = items
                .iter()
                .filter(|w| w.status == WorkItemStatus::Completed)
                .take(6)
                .map(|w| format!("{}: {}", w.id, w.title))
                .collect();
            project_context.insert(pid.to_string(), (active, completed));
        }
    }

    let recent_answers: Vec<String> = recent_resolved
        .iter()
        .take(6)
        .map(|q| format!("{}: {}", q.title, format_prompt_answer_summary(q)))
        .collect();

    let mut out = HashMap::new();
    let mut total_tokens = 0u64;

    // Evaluate in small parallel waves of 4 so latency stays sub-second without bursting APIs.
    for chunk in candidates.chunks(4) {
        let mut handles = Vec::with_capacity(chunk.len());
        for entry in chunk {
            let (active_work, recent_completed) = entry
                .project_id
                .as_deref()
                .and_then(|pid| project_context.get(pid))
                .cloned()
                .unwrap_or_default();
            let input = InboxPreTriageInput {
                entry_id: entry.id.clone(),
                category: entry.category.as_str().to_string(),
                current_severity: entry.severity.as_str().to_string(),
                project_id: entry.project_id.clone(),
                title: entry.title.clone(),
                summary: entry.summary.clone(),
                age_hours: ((now - entry.created_at).num_seconds().max(0) as f64) / 3600.0,
                project_active_work: active_work,
                project_recent_completed: recent_completed,
                recent_operator_answers: recent_answers.clone(),
            };
            let b = backend.clone();
            handles.push(tokio::spawn(async move {
                triage_inbox_entry_with_decisions(&b, &input).await
            }));
        }
        let mut saw_not_configured = false;
        for h in handles {
            if let Ok(outcome) = h.await {
                match outcome {
                    InboxPreTriageOutcome::Judged(j) => {
                        total_tokens = total_tokens.saturating_add(j.input_tokens);
                        out.insert(j.entry_id.clone(), j);
                    }
                    InboxPreTriageOutcome::NotConfigured(_) => {
                        saw_not_configured = true;
                    }
                    InboxPreTriageOutcome::Failed(_) => {}
                }
            }
        }
        if saw_not_configured {
            break;
        }
    }
    (out, total_tokens, Some(backend_name))
}

#[allow(clippy::too_many_arguments)]
async fn run_steward_harness(
    runtime: &AnvilRuntime,
    fence: StewardFence,
    model: DynamicModel,
    cfg: &InboxStewardConfigDto,
    raw_entries: &[InboxEntryDto],
    recent_resolved: &[anvil_protocol::QuestionPromptDto],
    active_laws: &[anvil_tools::ResolvedComposedContext],
    composed_laws_markdown: &str,
    pre_triage_hints: &HashMap<String, InboxPreTriageJudgment>,
    pre_triage_input_tokens: u64,
    trigger_reason: &str,
    call_id: &str,
) -> Result<(
    InboxStewardPassOutput,
    Vec<ExecutionToolCallDto>,
    String,
    InspectionWindow,
)> {
    let window = InspectionWindow::new(raw_entries.len(), cfg.max_entries_per_pass);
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

    let attached_tools = runtime.list_enabled_attached_tools_for_entity("inbox_steward");
    let base_steward_prompt =
        runtime.resolve_live_prompt("inbox_steward", INBOX_STEWARD_SYSTEM_PROMPT);
    let mut system_prompt = if composed_laws_markdown.trim().is_empty() {
        base_steward_prompt
    } else {
        format!("{base_steward_prompt}\n\n{composed_laws_markdown}")
    };
    if !attached_tools.is_empty() {
        system_prompt.push_str("\n\n## Operator-Attached Capabilities");
        for t in &attached_tools {
            system_prompt.push_str(&format!(
                "\n- **`{}`** ({}): {}",
                t.tool_name, t.display_name, t.usage_context
            ));
        }
    }

    let recorded_tools_hook = Arc::clone(&recorded_tools);
    let hook = FactoryToolCapabilityHook::new(
        "anvil-inbox-steward-capability-hook",
        HarnessFactoryId::InboxSteward.as_str(),
        call_id.to_string(),
        None,
    )
    .with_counter(Arc::clone(&tool_calls_executed))
    .with_clips(180, 240)
    .with_after_tool(move |obs: ToolExecutionObservation<'_>| {
        if let Ok(mut guard) = recorded_tools_hook.lock() {
            let now = Utc::now();
            guard.push(ExecutionToolCallDto {
                tool_call_id: obs.tool_call_id.to_string(),
                tool_name: obs.tool_name.to_string(),
                input_summary: obs.args_summary.to_string(),
                output_summary: obs.output_summary.to_string(),
                is_error: obs.is_error,
                duration_ms: 0,
                started_at: now,
                finished_at: Some(now),
            });
        }
    });

    let cached_hook = CachedTokensHook::new("anvil:building:inbox_steward");
    let cached_counter = cached_hook.counter();
    let mut builder = Harness::builder(model)
        .system_prompt(system_prompt)
        .max_turns(INBOX_STEWARD_MAX_TURNS)
        .tool_timeout(Some(Duration::from_secs(30)))
        .tool_error_as_result(true)
        .hook(cached_hook)
        .hook(hook);

    for attached in attached_tools {
        let rt = runtime.clone();
        let tool_name = attached.tool_name.clone();
        builder = builder.tool_fn(
            ToolSpec::new(
                attached.tool_name,
                attached.description,
                attached.parameters_schema,
            ),
            move |args: Value, _ctx: RunContext| {
                let rt = rt.clone();
                let tname = tool_name.clone();
                async move {
                    fence.check_tool(&rt)?;
                    match rt
                        .invoke_attached_tool_for_entity("inbox_steward", None, &tname, args)
                        .await
                    {
                        Ok(text) => Ok(ToolOutput::text(text)),
                        Err(err) => Ok(ToolOutput::error(err)),
                    }
                }
            },
        );
    }

    let spec_for = |tool: InboxStewardTool, params: Value| -> ToolSpec {
        ToolSpec::new(tool.name(), tool.description(), params)
    };

    // 1. inspect_open_inbox
    {
        let rt = runtime.clone();
        let entries_snapshot: Vec<InboxEntryDto> = raw_entries[..window.inspected].to_vec();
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
        let hints_snapshot = pre_triage_hints.clone();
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
                let hints = hints_snapshot.clone();
                async move {
                    let now = Utc::now();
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
                        .filter(|c| !c.user_restored && c.expires_at.is_none_or(|exp| exp > now))
                        .map(|c| c.entry_id.as_str())
                        .collect();
                    let briefed_ids: HashSet<&str> = all_curations
                        .iter()
                        .filter(|c| !c.user_restored && c.operator_brief.is_some())
                        .map(|c| c.entry_id.as_str())
                        .collect();
                    let compact_entries: Vec<Value> = entries
                        .iter()
                        .filter(|e| !curated_ids.contains(e.id.as_str()))
                        .map(|e| {
                            let age_hours = ((now - e.created_at).num_seconds().max(0) as f64) / 3600.0;
                            let s1 = hints.get(&e.id).map(|j| {
                                json!({
                                    "attention_level": j.attention_level.as_str(),
                                    "recommended_severity": j.recommended_severity.as_str(),
                                    "likely_stale_prob": (j.likely_stale_prob * 100.0).round() / 100.0,
                                    "routine_completed_prob": (j.routine_completed_prob * 100.0).round() / 100.0,
                                    "model": j.model,
                                })
                            });
                            json!({
                                "id": e.id,
                                "cat": e.category,
                                "sev": e.severity,
                                "proj": e.project_id,
                                "wi": e.work_item_id,
                                "age_hours": (age_hours * 10.0).round() / 10.0,
                                "topic": e.topic_key,
                                "title": e.title,
                                "summary": e.summary.chars().take(200).collect::<String>(),
                                "has_llm_brief": briefed_ids.contains(e.id.as_str()),
                                "protected": is_protected_critical_entry(e),
                                "restored": restored_ids.contains(e.id.as_str()),
                                "system_one_triage": s1,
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
                        "total_raw_open": window.total,
                        "total_open_count": window.total,
                        "inspected_open_count": window.inspected,
                        "truncated": window.remaining() > 0,
                        "remaining_open_count": window.remaining(),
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
                            fence.update_prompt(&rt, &qp)?;
                            if let Ok(Some(mid)) = rt.store().find_message_id_for_prompt(pid)
                                && let Some(pdest) = fence.resolve_reply(&rt, &mid)?
                            {
                                fence.check_tool(&rt)?;
                                let _ = rt.emit_event(DaemonEvent::PendingReplyResolved {
                                    message_id: mid,
                                    destination: pdest,
                                    resolved_by_seq: rt.head_cursor().seq + 1,
                                });
                            }
                            fence.check_tool(&rt)?;
                            let _ = rt.emit_event(DaemonEvent::QuestionPromptUpdated {
                                destination: qp
                                    .destination
                                    .clone()
                                    .unwrap_or_else(|| "local_chat".to_string()),
                                prompt: qp,
                            });
                        } else if let Some(mid) = did.strip_prefix("pending_reply:") {
                            if let Some(pdest) = fence.resolve_reply(&rt, mid)? {
                                fence.check_tool(&rt)?;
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
                                fence.update_prompt(&rt, &qp)?;
                                fence.check_tool(&rt)?;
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
                            operator_brief: None,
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
                        if fence.curate(&rt, &rec).is_ok() {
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
                            operator_brief: None,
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
                        let _ = fence.curate(&rt, &keep_rec);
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
                        fence.update_prompt(&rt, &qp)?;
                        if let Ok(Some(mid)) = rt.store().find_message_id_for_prompt(pid)
                            && let Some(pdest) = fence.resolve_reply(&rt, &mid)?
                        {
                            fence.check_tool(&rt)?;
                            let _ = rt.emit_event(DaemonEvent::PendingReplyResolved {
                                message_id: mid,
                                destination: pdest,
                                resolved_by_seq: rt.head_cursor().seq + 1,
                            });
                        }
                        fence.check_tool(&rt)?;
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
                        if let Some(dest) = fence.resolve_reply(&rt, mid)? {
                            resolved_dest = dest.clone();
                            // Only treat as freshly closing an open prompt when no paired
                            // QuestionPrompt was already closed (avoids double-waking PM).
                            if !paired_already_closed {
                                closed_open_prompt = true;
                            }
                            fence.check_tool(&rt)?;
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
                            fence.update_prompt(&rt, &qp)?;
                            fence.check_tool(&rt)?;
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
                            fence,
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
                        operator_brief: None,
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
                    fence.curate(&rt, &rec)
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
                        "law_id": { "type": ["string", "null"] },
                        "operator_brief": {
                            "type": ["object", "null"],
                            "description": "Optional plain-English executive brief summarizing the grouped batch",
                            "properties": {
                                "headline": { "type": "string" },
                                "what_was_done": { "type": "string" },
                                "why_it_matters": { "type": "string" },
                                "results": { "type": "array", "items": { "type": "string" } },
                                "risks": { "type": "array", "items": { "type": "string" } },
                                "attention_level": { "type": "string", "enum": ["informational", "review_recommended", "decision_required"] },
                                "attention_reason": { "type": "string" },
                                "whats_next": { "type": ["string", "null"] }
                            },
                            "required": ["headline", "what_was_done", "why_it_matters"],
                            "additionalProperties": false
                        }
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
                    let parsed_brief = if args["operator_brief"].is_object() {
                        match parse_operator_brief_arg(&args["operator_brief"], &tag, None, None) {
                            Ok(b) => Some(b),
                            Err(err) => return Ok(ToolOutput::error(format!("invalid operator_brief: {err}"))),
                        }
                    } else {
                        None
                    };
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
                            operator_brief: parsed_brief.clone(),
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
                        if let Err(error) = fence.curate(&rt, &rec) {
                            return Ok(ToolOutput::error(format!("Could not bundle {}: {error}", entry.id)));
                        }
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
                        operator_brief: None,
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
                    fence.curate(&rt, &rec)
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
                        operator_brief: None,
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
                    fence.curate(&rt, &rec)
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
                    fence.check_tool(&rt)?;
                    rt.approve_work_review_if(
                        &pid,
                        &wid,
                        Some(format!("Auto-approved by Inbox Steward: {reason}")),
                        || fence.valid(&rt),
                    )
                    .await
                    .map_err(|e| HarnessError::custom(std::io::Error::other(e.to_string())))?;
                    muts.fetch_add(1, Ordering::SeqCst);
                    Ok(ToolOutput::text(format!("Auto-approved verified review item {pid}/{wid}.")))
                }
            },
        );
    }

    // 8. verify_entry_live_state (read-only live ground-truth verification like Chat Aside!)
    {
        let rt = runtime.clone();
        let emap = Arc::clone(&entry_map);
        builder = builder.tool_fn(
            spec_for(
                InboxStewardTool::VerifyEntryLiveState,
                json!({
                    "type": "object",
                    "properties": {
                        "entry_id": { "type": "string", "description": "Open inbox entry ID to verify against live project/git/history state" }
                    },
                    "required": ["entry_id"],
                    "additionalProperties": false
                }),
            ),
            move |args: Value, _ctx: RunContext| {
                let rt = rt.clone();
                let emap = Arc::clone(&emap);
                async move {
                    let eid = args["entry_id"].as_str().unwrap_or("").trim().to_string();
                    let Some(entry) = emap.get(&eid) else {
                        return Ok(ToolOutput::error(format!("entry '{eid}' not found in open inbox")));
                    };
                    let mut project_snapshot = Value::Null;
                    let mut target_work_item = Value::Null;
                    let mut git_info = Value::Null;

                    if let Some(ref pid_str) = entry.project_id {
                        let pid = ProjectId::new(pid_str);
                        let mut items = rt
                            .registry()
                            .list_work_items(&pid)
                            .await
                            .unwrap_or_default();
                        items.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));

                        if let Some(ref wid) = entry.work_item_id
                            && let Some(wi) = items.iter().find(|w| w.id.as_str() == wid)
                        {
                            let ev_list: Vec<Value> = wi
                                .verification_evidence
                                .iter()
                                .take(8)
                                .map(|ev| {
                                    json!({
                                        "kind": ev.kind,
                                        "title": ev.title,
                                        "summary": ev.summary.chars().take(180).collect::<String>(),
                                        "status": ev.status,
                                    })
                                })
                                .collect();
                            target_work_item = json!({
                                "id": wi.id.as_str(),
                                "status": wi.status.as_str(),
                                "title": wi.title,
                                "updated_at": wi.updated_at.to_rfc3339(),
                                "files_modified_count": wi.files_modified.len(),
                                "files_modified_sample": wi.files_modified.iter().take(10).collect::<Vec<_>>(),
                                "evidence_count": wi.verification_evidence.len(),
                                "verification_evidence": ev_list,
                                "result_summary": wi.result_summary.as_deref().unwrap_or("").chars().take(1200).collect::<String>(),
                            });
                        }

                        let completed_after_entry: Vec<Value> = items
                            .iter()
                            .filter(|w| {
                                w.status == WorkItemStatus::Completed
                                    && w.updated_at > entry.created_at
                            })
                            .take(8)
                            .map(|w| {
                                json!({
                                    "id": w.id.as_str(),
                                    "updated_at": w.updated_at.to_rfc3339(),
                                    "title": w.title,
                                })
                            })
                            .collect();
                        let active_or_queued: Vec<Value> = items
                            .iter()
                            .filter(|w| {
                                matches!(w.status, WorkItemStatus::Active | WorkItemStatus::Queued)
                            })
                            .take(6)
                            .map(|w| {
                                json!({
                                    "id": w.id.as_str(),
                                    "status": w.status.as_str(),
                                    "title": w.title,
                                })
                            })
                            .collect();

                        project_snapshot = json!({
                            "project_id": pid_str,
                            "total_work_items": items.len(),
                            "completed_after_this_entry_count": completed_after_entry.len(),
                            "completed_after_this_entry": completed_after_entry,
                            "active_or_queued": active_or_queued,
                        });

                        // Read-only git HEAD/status check when workspace exists locally.
                        if let Ok(Some(proj)) = rt.registry().get_project(&pid).await
                            && let Some(binding) = proj.properties.git_repo.as_acquired()
                        {
                            let repo_path = std::path::PathBuf::from(&binding.path);
                            if repo_path.is_dir() {
                                let mut log_cmd = tokio::process::Command::new("git");
                                log_cmd
                                    .args(["log", "-n", "5", "--oneline"])
                                    .current_dir(&repo_path);
                                let log_out = crate::process_util::run_bounded_command_capture(
                                    &mut log_cmd,
                                    "git log",
                                    std::time::Duration::from_secs(10),
                                    32 * 1024,
                                    None,
                                )
                                .await
                                .ok()
                                .filter(|o| o.success)
                                .map(|o| {
                                    o.stdout
                                        .lines()
                                        .map(str::to_string)
                                        .collect::<Vec<_>>()
                                })
                                .unwrap_or_default();
                                let mut st_cmd = tokio::process::Command::new("git");
                                st_cmd.args(["status", "-sb"]).current_dir(&repo_path);
                                let st_out = crate::process_util::run_bounded_command_capture(
                                    &mut st_cmd,
                                    "git status",
                                    std::time::Duration::from_secs(10),
                                    32 * 1024,
                                    None,
                                )
                                .await
                                .ok()
                                .filter(|o| o.success)
                                .map(|o| {
                                    o.stdout
                                        .lines()
                                        .take(6)
                                        .collect::<Vec<_>>()
                                        .join("\n")
                                })
                                .unwrap_or_default();
                                git_info = json!({
                                    "status": st_out,
                                    "recent_commits": log_out,
                                });
                            }
                        }
                    }

                    // Recent operator messages in local_chat (last 12 user messages) to catch
                    // answers given in chat after an older failure or question.
                    let recent_user_msgs: Vec<Value> = rt
                        .history()
                        .recent_for_destination("local_chat", 30)
                        .await
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|m| m.sender == anvil_messages::Sender::User)
                        .rev()
                        .take(10)
                        .map(|m| {
                            json!({
                                "id": m.id.to_string(),
                                "created_at": m.created_at.to_rfc3339(),
                                "text": m.content.chars().take(240).collect::<String>(),
                            })
                        })
                        .collect();

                    let payload = json!({
                        "entry": {
                            "id": entry.id,
                            "category": entry.category,
                            "severity": entry.severity,
                            "created_at": entry.created_at.to_rfc3339(),
                            "title": entry.title,
                            "summary": entry.summary,
                            "detail": entry.detail,
                        },
                        "target_work_item": target_work_item,
                        "project_snapshot": project_snapshot,
                        "git_info": git_info,
                        "recent_user_messages": recent_user_msgs,
                    });
                    Ok(ToolOutput::text(
                        serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into()),
                    ))
                }
            },
        );
    }

    // 9. dismiss_stale_entry (auditable & reversible stale clearing backed by live evidence)
    {
        let rt = runtime.clone();
        let emap = Arc::clone(&entry_map);
        let law_ids = Arc::clone(&active_law_ids);
        let tag = curated_by_tag.clone();
        let muts = Arc::clone(&mutations_applied);
        builder = builder.tool_fn(
            spec_for(
                InboxStewardTool::DismissStaleEntry,
                json!({
                    "type": "object",
                    "properties": {
                        "entry_id": { "type": "string", "description": "Stale/obsolete open inbox entry ID to clear" },
                        "reason": { "type": "string", "description": "Short plain-English explanation of why this issue is no longer active" },
                        "evidence_summary": { "type": "string", "description": "Concrete live evidence (e.g. newer completed work IDs, commit SHA, or operator message ID)" },
                        "law_id": { "type": ["string", "null"] }
                    },
                    "required": ["entry_id", "reason", "evidence_summary"],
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
                    let evidence = args["evidence_summary"]
                        .as_str()
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    let law_id = args["law_id"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    if reason.is_empty() || evidence.is_empty() {
                        return Ok(ToolOutput::error(
                            "reason and evidence_summary are required to dismiss a stale entry",
                        ));
                    }
                    let Some(entry) = emap.get(&eid) else {
                        return Ok(ToolOutput::error(format!("entry '{eid}' not found")));
                    };
                    if rt.store().is_entry_user_restored(&eid).unwrap_or(false) {
                        return Ok(ToolOutput::error(format!(
                            "GUARDRAIL BLOCKED: '{eid}' was explicitly restored by the operator"
                        )));
                    }
                    let has_valid_law = law_id
                        .as_deref()
                        .is_some_and(|id| law_ids.contains(id));
                    if is_protected_critical_entry(entry) && !has_valid_law {
                        return Ok(ToolOutput::error(format!(
                            "GUARDRAIL BLOCKED: '{eid}' is a protected critical entry and cannot be auto-dismissed without an explicit Inbox Law"
                        )));
                    }
                    if entry.category == InboxCategory::CompletedAwaitingInspection {
                        return Ok(ToolOutput::error(
                            "GUARDRAIL BLOCKED: use bundle_entries or publish_operator_brief (or opt-in auto_approve_review_work) for completed review items, not dismiss_stale_entry",
                        ));
                    }

                    let now = Utc::now();
                    if let Some(pid) = eid.strip_prefix("question:")
                        && let Ok(Some(mut qp)) = rt.store().get_question_prompt(pid)
                        && qp.status.is_open()
                    {
                        qp.status = QuestionPromptStatus::Superseded;
                        qp.resolved_by = Some("inbox_steward".to_string());
                        qp.resolved_at = Some(now);
                        fence.update_prompt(&rt, &qp)?;
                        fence.check_tool(&rt)?;
                        let _ = rt.emit_event(DaemonEvent::QuestionPromptUpdated {
                            destination: qp
                                .destination
                                .clone()
                                .unwrap_or_else(|| "local_chat".to_string()),
                            prompt: qp,
                        });
                    } else if let Some(mid) = eid.strip_prefix("pending_reply:")
                        && let Some(dest) = fence.resolve_reply(&rt, mid)?
                    {
                        fence.check_tool(&rt)?;
                        let _ = rt.emit_event(DaemonEvent::PendingReplyResolved {
                            message_id: mid.to_string(),
                            destination: dest,
                            resolved_by_seq: rt.head_cursor().seq + 1,
                        });
                    }

                    let rec = InboxCurationRecordDto {
                        entry_id: eid.clone(),
                        fingerprint: entry.fingerprint.clone().unwrap_or_default(),
                        decision_kind: InboxCurationDecisionKind::AutoResolve,
                        canonical_entry_id: None,
                        group_key: None,
                        override_title: None,
                        override_summary: None,
                        override_severity: None,
                        operator_brief: None,
                        original_title: Some(entry.title.clone()),
                        original_category: Some(entry.category),
                        project_id: entry.project_id.clone(),
                        reason: format!("Verified obsolete: {reason} (Evidence: {evidence})"),
                        law_id,
                        curated_by: tag,
                        expires_at: None,
                        user_restored: false,
                        created_at: now,
                        updated_at: now,
                    };
                    fence.curate(&rt, &rec)
                        .map_err(|e| HarnessError::custom(std::io::Error::other(e.to_string())))?;
                    muts.fetch_add(1, Ordering::SeqCst);
                    Ok(ToolOutput::text(format!(
                        "Auditably cleared stale entry {eid} (reversible via Restore)."
                    )))
                }
            },
        );
    }

    // 10. publish_operator_brief (attach grounded plain-English executive card summary!)
    {
        let rt = runtime.clone();
        let emap = Arc::clone(&entry_map);
        let tag = curated_by_tag.clone();
        let muts = Arc::clone(&mutations_applied);
        builder = builder.tool_fn(
            spec_for(
                InboxStewardTool::PublishOperatorBrief,
                json!({
                    "type": "object",
                    "properties": {
                        "entry_id": { "type": "string", "description": "Open inbox entry ID to enrich with a plain-English operator brief" },
                        "headline": { "type": "string", "description": "Plain-English title without acronym walls or work-item IDs" },
                        "what_was_done": { "type": "string", "description": "1-2 clear plain-English sentences explaining what was done or happened" },
                        "why_it_matters": { "type": "string", "description": "1 sentence explaining practical business/product value for the operator" },
                        "results": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Short verified outcome bullets strictly grounded in evidence (never invent test counts or pushes)"
                        },
                        "risks": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Short grounded caveats, risks, or open blockers (empty if none)"
                        },
                        "attention_level": {
                            "type": "string",
                            "enum": ["informational", "review_recommended", "decision_required"]
                        },
                        "attention_reason": { "type": "string", "description": "Concise 1-liner explaining whether/why operator input is required" },
                        "whats_next": { "type": ["string", "null"], "description": "What the agent/project is doing next" },
                        "severity": { "type": ["string", "null"], "enum": ["critical", "high", "normal", "low", null] },
                        "reason": { "type": ["string", "null"] }
                    },
                    "required": ["entry_id", "headline", "what_was_done", "why_it_matters", "attention_level", "attention_reason"],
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
                    let Some(entry) = emap.get(&eid) else {
                        return Ok(ToolOutput::error(format!("entry '{eid}' not found")));
                    };
                    let fallback_tech = entry
                        .operator_brief
                        .as_ref()
                        .and_then(|b| b.technical_details.clone())
                        .or_else(|| {
                            let mut parts = Vec::new();
                            if let Some(ref d) = entry.detail
                                && !d.trim().is_empty()
                            {
                                parts.push(d.trim().to_string());
                            }
                            if !entry.summary.trim().is_empty() {
                                parts.push(format!("Raw summary:\n{}", entry.summary.trim()));
                            }
                            (!parts.is_empty()).then(|| parts.join("\n\n"))
                        });
                    let fallback_next = entry
                        .operator_brief
                        .as_ref()
                        .and_then(|b| b.whats_next.clone());
                    let brief = match parse_operator_brief_arg(&args, &tag, fallback_tech, fallback_next) {
                        Ok(b) => b,
                        Err(err) => return Ok(ToolOutput::error(err)),
                    };
                    let severity = args["severity"]
                        .as_str()
                        .and_then(|s| serde_json::from_value::<InboxSeverity>(Value::String(s.to_string())).ok());
                    let reason = args["reason"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Generated plain-English operator brief grounded in verified evidence")
                        .to_string();
                    let now = Utc::now();
                    let rec = InboxCurationRecordDto {
                        entry_id: eid.clone(),
                        fingerprint: entry.fingerprint.clone().unwrap_or_default(),
                        decision_kind: InboxCurationDecisionKind::Reprioritize,
                        canonical_entry_id: None,
                        group_key: None,
                        override_title: Some(brief.headline.clone()),
                        override_summary: Some(brief.what_was_done.clone()),
                        override_severity: severity,
                        operator_brief: Some(brief),
                        original_title: Some(entry.title.clone()),
                        original_category: Some(entry.category),
                        project_id: entry.project_id.clone(),
                        reason,
                        law_id: None,
                        curated_by: tag,
                        expires_at: None,
                        user_restored: false,
                        created_at: now,
                        updated_at: now,
                    };
                    fence.curate(&rt, &rec)
                        .map_err(|e| HarnessError::custom(std::io::Error::other(e.to_string())))?;
                    muts.fetch_add(1, Ordering::SeqCst);
                    Ok(ToolOutput::text(format!(
                        "Published plain-English operator brief for {eid}."
                    )))
                }
            },
        );
    }

    let user_prompt = format!(
        "## Inbox Curation Sweep\n\
         Trigger: `{trigger_reason}`\n\
         Window: {} of {} raw open entries, {} outside the window · Recent resolved prompts (24h): {} · Active Inbox Laws: {} · System One pre-triaged: {}\n\n\
         Call `inspect_open_inbox` first. Report only the inspected window. Never claim all entries are curated when truncated or when no entries are returned after filtering. Verify and clear any obsolete failures/crashes via `verify_entry_live_state` + `dismiss_stale_entry`, bundle repetitive completions per project, and publish concise grounded plain-English operator briefs (`publish_operator_brief`) for un-briefed completed/technical items. Finish with a brief 1–2 sentence summary.",
        window.inspected,
        window.total,
        window.remaining(),
        recent_resolved.len(),
        active_laws.len(),
        pre_triage_hints.len(),
    );
    let prompt_preview = user_prompt.clone();

    let h = builder
        .build()
        .map_err(|e| RuntimeError::Internal(format!("build inbox_steward harness: {e}")))?;
    let out = h
        .run(user_prompt)
        .await
        .map_err(|e| RuntimeError::Internal(format!("inbox_steward run failed: {e}")))?;

    let tools = recorded_tools.lock().map(|g| g.clone()).unwrap_or_default();
    let inspected = tools
        .iter()
        .any(|tool| tool.tool_name == "inspect_open_inbox" && !tool.is_error);
    let window = if inspected {
        window
    } else {
        InspectionWindow::new(window.total, 0)
    };
    let mutations = mutations_applied.load(Ordering::SeqCst);
    let pass_out = InboxStewardPassOutput {
        summary: window.summary(&out.final_message.content, mutations),
        model: model_name,
        input_tokens: out.usage.input_tokens.saturating_add(pre_triage_input_tokens),
        output_tokens: out.usage.output_tokens,
        cached_input_tokens: cached_counter
            .load(std::sync::atomic::Ordering::SeqCst)
            .min(out.usage.input_tokens),
        tool_calls_executed: tool_calls_executed.load(Ordering::SeqCst),
        mutations_applied: mutations,
    };
    Ok((pass_out, tools, prompt_preview, window))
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
            // wi-56: Skip automatic background Inbox Steward passes while globally paused
            // (explicit manual curations still work when requested by the operator).
            if manual_waiters.is_empty() && runtime.is_globally_paused() {
                continue;
            }

            let res = run_steward_pass(
                &runtime,
                &reason,
                force,
                urgent_answer,
                None,
                !manual_waiters.is_empty(),
            )
            .await;
            // Steward curation just completed (or fast-skipped); evaluate mobile push alerts
            // against the clean, deduplicated Execution Inbox.
            if res.is_ok()
                && runtime.leadership().is_writable_leader()
                && !runtime.is_globally_paused()
            {
                runtime
                    .inbox_push()
                    .notify_inbox_changed(format!("post_steward:{reason}"), true);
            }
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
    fence: StewardFence,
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
    if !fence.valid(rt) || rt.is_globally_paused() {
        return false;
    }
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
            origin_voice_call_id: None,
            origin_voice_excerpt: None,
            product_spec_change: None,
        }
    }

    #[test]
    fn wi70_t17_admission_lost_during_write_rolls_back_before_commit() {
        let store = crate::DaemonStore::open_in_memory().unwrap();
        let original = make_prompt(QuestionPromptStatus::Pending, None);
        store.upsert_question_prompt(&original, None).unwrap();
        let mut changed = original.clone();
        changed.status = QuestionPromptStatus::Superseded;
        let calls = AtomicUsize::new(0);
        let gate = |_: u64| calls.fetch_add(1, Ordering::SeqCst) == 0;
        assert!(store.update_steward_prompt(&changed, &gate).is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        let saved = store
            .get_question_prompt(&original.prompt_id)
            .unwrap()
            .unwrap();
        assert_eq!(saved.status, QuestionPromptStatus::Pending);
    }

    struct BlockedSteward {
        barrier: Arc<tokio::sync::Barrier>,
        calls: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl Model for BlockedSteward {
        fn name(&self) -> &str {
            "offline-steward"
        }
        async fn complete(
            &self,
            _: ModelRequest,
            _: &RunContext,
        ) -> harness::Result<ModelResponse> {
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                self.barrier.wait().await;
                self.barrier.wait().await;
                Ok(ModelResponse::tool_calls(
                    "",
                    vec![ToolCall::new(
                        "dedup",
                        "supersede_entries",
                        json!({
                            "keep_id": "question:keep", "drop_ids": ["question:drop"],
                            "reason": "duplicate questions",
                        }),
                    )],
                ))
            } else {
                Ok(ModelResponse::text("done"))
            }
        }
    }

    #[tokio::test]
    async fn wi70_t17_stale_steward_tools_cannot_mutate_inbox() {
        for change in ["pause", "epoch", "term", "manual"] {
            let dir = std::env::temp_dir().join(format!("steward-{}", Uuid::new_v4()));
            let rt = AnvilRuntime::start(crate::AnvilRuntimeConfig {
                data_dir: Some(dir.clone()),
                enable_live_llm: false,
                ..Default::default()
            })
            .await
            .unwrap();
            for id in ["keep", "drop"] {
                let mut prompt = make_prompt(QuestionPromptStatus::Pending, None);
                prompt.prompt_id = id.into();
                prompt.project_id = None;
                prompt.answers.clear();
                prompt.resolved_by = None;
                prompt.topic_key = Some(format!("topic-{id}"));
                rt.store()
                    .upsert_question_prompt(&prompt, (id == "drop").then_some("linked"))
                    .unwrap();
            }
            rt.store()
                .upsert_pending_reply(&anvil_protocol::PendingReplyItem {
                    seq: 1,
                    message_id: "linked".into(),
                    destination: "local_chat".into(),
                    project_id: None,
                    kind: "question".into(),
                    title: None,
                    content: "duplicate".into(),
                    question: Some("duplicate?".into()),
                    choices: vec![],
                    question_prompt: rt.store().get_question_prompt("drop").unwrap(),
                    created_at: Utc::now(),
                    resolved: false,
                })
                .unwrap();
            let barrier = Arc::new(tokio::sync::Barrier::new(2));
            let model = Arc::new(BlockedSteward {
                barrier: barrier.clone(),
                calls: AtomicUsize::new(0),
            });
            let worker = rt.clone();
            let pass = tokio::spawn(async move {
                run_steward_pass(&worker, "test", true, true, Some(model), change == "manual").await
            });
            tokio::time::timeout(Duration::from_secs(5), barrier.wait())
                .await
                .unwrap();
            match change {
                "term" => {
                    rt.leadership().begin_election(rt.head_cursor()).unwrap();
                }
                "epoch" => {
                    rt.store()
                        .set_meta("runtime:state_epoch", &(rt.state_epoch() + 1).to_string())
                        .unwrap();
                }
                _ => {
                    rt.pause_all(None, None, false).await.unwrap();
                }
            }
            barrier.wait().await;
            let result = pass.await.unwrap();
            let allowed = change == "manual";
            assert_eq!(result.is_ok(), allowed, "{change}: {result:?}");
            let prompt = rt.store().get_question_prompt("drop").unwrap().unwrap();
            assert_eq!(
                prompt.status == QuestionPromptStatus::Pending,
                !allowed,
                "{change}"
            );
            assert_eq!(
                rt.store().list_pending_replies(None).unwrap().is_empty(),
                allowed
            );
            assert_eq!(
                rt.store().list_all_inbox_curations().unwrap().is_empty(),
                !allowed
            );
            rt.shutdown().await;
            let _ = std::fs::remove_dir_all(dir);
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

    fn make_test_work_item(id: &str, title: &str, prompt: &str) -> WorkItem {
        let now = Utc::now().to_rfc3339();
        serde_json::from_value(json!({
            "id": id,
            "project_id": "world-economy",
            "title": title,
            "prompt": prompt,
            "status": "completed",
            "priority": 0,
            "agent_name": "codex",
            "created_at": now,
            "updated_at": now,
        }))
        .expect("valid test WorkItem")
    }

    #[test]
    fn synthesize_completed_work_brief_hides_tool_logs_and_grounds_results() {
        use anvil_projects::WorkVerificationEvidence;

        let mut wi = make_test_work_item(
            "wi-76",
            "Completed: Guard Mexico INEGI DENUE conditional hold (wi-76)",
            "Add Mexico data safeguards",
        );
        wi.files_modified = (0..19).map(|i| format!("crates/src/f{i}.rs")).collect();
        let ev = WorkVerificationEvidence::new(
            "test_output",
            "cargo test --workspace",
            "227 passed, 0 failed",
            "passed",
        );
        wi.verification_evidence = vec![ev];
        wi.result_summary = Some(
            "tool bash(/usr/bin/zsh -lc \"cargo test\")\n\
             tool bash ok: test result: ok. 227 passed; 0 failed\n\
             codex: All 227 workspace tests passed and changes committed locally at 5ac8310."
                .to_string(),
        );

        let brief = synthesize_completed_work_brief(
            "World Economy",
            &wi,
            Some("Currently working on: Guard Italy registries".to_string()),
        );
        assert_eq!(brief.headline, "Guard Mexico INEGI DENUE conditional hold");
        assert!(
            !brief.what_was_done.contains("tool bash"),
            "raw tool bash trace must never leak into executive summary: {}",
            brief.what_was_done
        );
        assert!(brief.results.iter().any(|r| r.contains("227 tests passed")));
        assert!(brief.results.iter().any(|r| r.contains("19 files updated")));
        assert!(
            brief
                .results
                .iter()
                .any(|r| r.contains("Changes committed locally"))
        );
        assert_eq!(brief.attention_level, InboxAttentionLevel::Informational);
        assert!(brief.risks.is_empty());
        assert_eq!(
            brief.whats_next.as_deref(),
            Some("Currently working on: Guard Italy registries")
        );
        assert!(
            brief
                .technical_details
                .as_deref()
                .is_some_and(|td| td.contains("tool bash(") && td.contains("wi-76"))
        );
    }

    #[test]
    fn synthesize_completed_work_brief_never_invents_passing_tests_on_failure_or_missing_evidence() {
        let mut wi = make_test_work_item("wi-99", "Verify checkout flow", "Run live checkout QA");
        wi.result_summary =
            Some("[issues_found] 12 passed; 2 failed. Caveat: cart total misaligned.".to_string());

        let brief = synthesize_completed_work_brief("Wishlist", &wi, None);
        assert_eq!(brief.attention_level, InboxAttentionLevel::DecisionRequired);
        assert!(
            !brief.results.iter().any(|r| r.contains("12 tests passed")),
            "must not report passing test bullet when tests failed: {:?}",
            brief.results
        );
        assert!(!brief.risks.is_empty());
    }

    #[test]
    fn synthesize_completed_work_brief_formats_human_trier_issues_found_and_ignores_no_remote() {
        use anvil_projects::WorkVerificationEvidence;

        let mut wi = make_test_work_item(
            "wi-116",
            "Post-Wave-19 live UI QA pass",
            "Run live QA pass",
        );
        let mut ev = WorkVerificationEvidence::new(
            "human_trier",
            "Human Trier QA (issues_found)",
            "Found 4 HIGH defects filed as follow-up work items.",
            "failed",
        );
        ev.observed_behavior = Some("Packet trier-pkt-1: verdict=issues_found".to_string());
        wi.verification_evidence = vec![ev];
        wi.result_summary = Some(
            "Human Trier finished with verdict=issues_found; follow-up items filed. Local commit only (no git remote configured).".to_string(),
        );

        let brief = synthesize_completed_work_brief("world-economy", &wi, None);
        assert_eq!(brief.attention_level, InboxAttentionLevel::ReviewRecommended);
        assert!(brief.results.iter().any(|r| r.contains("Live QA pass completed")));
        assert!(!brief.results.iter().any(|r| r.contains("0/1 verification checks passed")));
        assert!(!brief.risks.iter().any(|r| r.contains("not yet pushed")));

        // Verify "no git remote" alone never adds an unpushed-commit risk.
        let mut wi2 = make_test_work_item("wi-105", "Add macro connectors", "Add APIs");
        wi2.verification_evidence = vec![WorkVerificationEvidence::new(
            "test_output",
            "cargo test",
            "79 passed",
            "passed",
        )];
        wi2.result_summary = Some(
            "Committed locally (not pushed; no git remote configured). All 79 tests passed."
                .to_string(),
        );
        let brief2 = synthesize_completed_work_brief("world-economy", &wi2, None);
        assert_eq!(brief2.attention_level, InboxAttentionLevel::Informational);
        assert!(!brief2.risks.iter().any(|r| r.contains("not yet pushed")));
    }
}
