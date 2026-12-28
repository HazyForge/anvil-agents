//! Unified Execution Inbox Ingress & Deterministic Idempotency Gateway (Layer 1, 0 LLM).
//!
//! Every producer that asks the operator a question or surfaces a recurring watcher signal
//! (Project Managers, Builder Harnesses, Global Scheduler, Discovery AI, Lookback Clarifier,
//! Worktree Hygiene) routes through this module so duplicates are collapsed *before* reaching
//! Chat or the Execution Inbox, and recently settled decisions are returned directly to the
//! calling agent instead of re-prompting the operator.

use anvil_protocol::{
    InboxEntryDto, QuestionPromptDto, QuestionPromptStatus, StructuredQuestionDto,
};
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};

use crate::error::Result;
use crate::event_log::DaemonStore;

/// Outcome of admitting a candidate [`QuestionPromptDto`] through the unified inbox ingress.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuestionAdmissionResult {
    /// Brand-new prompt persisted cleanly; caller should deliver it onto `OutboundChatBus`.
    AdmittedNew(QuestionPromptDto),
    /// An open prompt already existed for this `(project_id, topic_key)` (or identical fingerprint);
    /// it was updated in-place so neither Chat nor Inbox receives a duplicate card.
    UpdatedExisting(QuestionPromptDto),
    /// An identical `(project_id, topic_key, fingerprint)` was recently answered or dismissed by
    /// the operator; caller should NOT re-ask and should obey `answer_summary`.
    AlreadyResolved {
        prompt: QuestionPromptDto,
        answer_summary: String,
    },
}

/// Normalize free text into a lossless lowercase ASCII kebab string (`a-z0-9-`, collapsing
/// non-alphanumeric runs to `-`, trimmed) with NO length truncation.
///
/// Used for content fingerprints and collision-free hashing so long titles or shared preambles
/// (such as `Product Spec Proposal (<project>): ...`) never collide after 64 characters (`wi-58`).
pub fn normalize_fingerprint_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(256));
    let mut prev_dash = false;
    for ch in raw.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "general".to_string()
    } else {
        trimmed
    }
}

/// Normalize free text into a compact lowercase kebab slug (`a-z0-9-`, max 64 chars).
///
/// Short inputs (`<= 64` normalized chars) are returned verbatim; inputs longer than 64 chars
/// preserve a 55-char readable prefix plus a deterministic 8-hex-char SHA-256 suffix of the full
/// normalized text so distinct long titles sharing a 64+ char prefix never collide (`wi-58`).
pub fn normalize_topic_slug(raw: &str) -> String {
    let full = normalize_fingerprint_text(raw);
    if full.len() <= 64 {
        return full;
    }
    let digest = Sha256::digest(full.as_bytes());
    let suffix = hex_prefix(&digest, 4);
    let prefix = full[..55].trim_end_matches('-');
    if prefix.is_empty() {
        suffix
    } else {
        format!("{prefix}-{suffix}")
    }
}

/// Normalize an explicit namespaced `topic_key` while preserving `:` namespace boundaries
/// (e.g., `"worktree_hygiene:hazy-trade"`, `"schedule_question:sch-12"`).
pub fn normalize_topic_key(raw: &str) -> Option<String> {
    let parts: Vec<String> = raw
        .split(':')
        .map(|seg| {
            seg.trim()
                .to_ascii_lowercase()
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                        c
                    } else {
                        '-'
                    }
                })
                .collect::<String>()
                .trim_matches('-')
                .to_string()
        })
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(":"))
    }
}

/// Derive a canonical deterministic `topic_key` for any question prompt.
///
/// 1. Honors an explicit caller-supplied `topic_key` (normalized cleanly).
/// 2. Recognizes canonical recurring hygiene topics (e.g. worktree cleanup/preservation for a
///    project) even when a PM rewords the title across turns (`"HazyTrade worktree cleanup"` vs.
///    `"Preserve detached HazyTrade worktrees?"`), mapping both onto `worktree_hygiene:<pid>`.
/// 3. Falls back to `<scope>:<normalized-title-or-question-slug>`.
pub fn derive_question_topic_key(
    explicit_topic: Option<&str>,
    project_id: Option<&str>,
    title: &str,
    first_question: Option<&str>,
) -> String {
    if let Some(norm) = explicit_topic.and_then(normalize_topic_key) {
        return norm;
    }

    let scope = project_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "global".to_string());

    let combined = format!(
        "{} {}",
        title.to_ascii_lowercase(),
        first_question.unwrap_or("").to_ascii_lowercase()
    );
    let mentions_worktree = combined.contains("worktree");
    let mentions_hygiene_action = combined.contains("clean")
        || combined.contains("prune")
        || combined.contains("detach")
        || combined.contains("unmerged")
        || combined.contains("stale")
        || combined.contains("remove")
        || combined.contains("delete")
        || combined.contains("preserve")
        || combined.contains("leftover");
    if mentions_worktree && mentions_hygiene_action && scope != "global" {
        return format!("worktree_hygiene:{scope}");
    }

    let seed = if !title.trim().is_empty() {
        title
    } else {
        first_question.unwrap_or("question")
    };
    format!("q:{scope}:{}", normalize_topic_slug(seed))
}

/// Deterministic SHA-256 content fingerprint (16 hex chars) for a structured question prompt.
///
/// Insensitive to cosmetic capitalization or whitespace differences while hashing the FULL
/// untruncated title, question body, and offered choices so distinct prompts sharing a long
/// prefix (e.g. `Product Spec Proposal (<project>): ...`) never collide (`wi-58`).
pub fn compute_question_fingerprint(
    title: &str,
    questions: &[StructuredQuestionDto],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(normalize_fingerprint_text(title).as_bytes());
    hasher.update(b"\n");
    for q in questions {
        hasher.update(normalize_fingerprint_text(&q.question).as_bytes());
        hasher.update(b"|");
        let mut opts: Vec<String> = q
            .options
            .iter()
            .map(|o| normalize_fingerprint_text(&o.label))
            .collect();
        opts.sort();
        for opt in opts {
            hasher.update(opt.as_bytes());
            hasher.update(b",");
        }
        hasher.update(b"\n");
    }
    let digest = hasher.finalize();
    hex_prefix(&digest, 8)
}

/// Deterministic SHA-256 content fingerprint (16 hex chars) for a full [`QuestionPromptDto`],
/// incorporating untruncated `product_spec_change` metadata (change kind, mode, title, target
/// section, conflicting instruction, rationale, and full `proposed_markdown`) when present so
/// distinct Product Spec cards never collide even when their question preview is truncated (`wi-58`).
pub fn compute_prompt_fingerprint(prompt: &QuestionPromptDto) -> String {
    let Some(ref card) = prompt.product_spec_change else {
        return compute_question_fingerprint(&prompt.title, &prompt.questions);
    };
    let mut hasher = Sha256::new();
    hasher.update(b"product_spec_change\n");
    hasher.update(normalize_fingerprint_text(&prompt.title).as_bytes());
    hasher.update(b"\n");
    hasher.update(card.change_kind.as_str().as_bytes());
    hasher.update(b"|");
    hasher.update(card.mode.as_str().as_bytes());
    hasher.update(b"|");
    hasher.update(normalize_fingerprint_text(&card.title).as_bytes());
    hasher.update(b"|");
    if let Some(ref sec) = card.section_heading {
        hasher.update(normalize_fingerprint_text(sec).as_bytes());
    }
    hasher.update(b"|");
    if let Some(ref conflict) = card.conflicting_instruction {
        hasher.update(normalize_fingerprint_text(conflict).as_bytes());
    }
    hasher.update(b"|");
    hasher.update(normalize_fingerprint_text(&card.proposed_markdown).as_bytes());
    hasher.update(b"|");
    hasher.update(normalize_fingerprint_text(&card.rationale).as_bytes());
    hasher.update(b"|");
    hasher.update(card.target_path.trim().as_bytes());
    let digest = hasher.finalize();
    hex_prefix(&digest, 8)
}

/// Compute a deterministic SHA-256 hash of the entire open inbox + recent resolved answers +
/// active Inbox Laws so the Inbox Steward's 0-LLM pre-gate never re-runs on an unchanged state.
pub fn compute_inbox_state_fingerprint(
    raw_entries: &[InboxEntryDto],
    recent_resolved: &[QuestionPromptDto],
    active_law_fingerprints: &[String],
) -> String {
    let mut hasher = Sha256::new();
    let mut entry_sigs: Vec<String> = raw_entries
        .iter()
        .map(|e| {
            // `AgentWaitingResources` alerts (quotas, disk/RAM gauges) embed fluctuating numbers
            // in `title` and `fingerprint` (e.g. 14.3% -> 14.2%) on every telemetry poll. Hash
            // only their stable identity (`id | category | severity | topic_key`) so minor gauge
            // ticks do not churn the Inbox Steward LLM every few minutes.
            if e.category == anvil_protocol::InboxCategory::AgentWaitingResources {
                format!(
                    "{}|{}|{}|{}",
                    e.id,
                    serde_json::to_string(&e.category).unwrap_or_default(),
                    serde_json::to_string(&e.severity).unwrap_or_default(),
                    e.topic_key.as_deref().unwrap_or("")
                )
            } else {
                format!(
                    "{}|{}|{}|{}|{}|{}",
                    e.id,
                    serde_json::to_string(&e.category).unwrap_or_default(),
                    serde_json::to_string(&e.severity).unwrap_or_default(),
                    e.topic_key.as_deref().unwrap_or(""),
                    e.fingerprint.as_deref().unwrap_or(""),
                    e.title
                )
            }
        })
        .collect();
    entry_sigs.sort();
    for sig in entry_sigs {
        hasher.update(sig.as_bytes());
        hasher.update(b"\n");
    }
    hasher.update(b"--RESOLVED--\n");
    let mut res_sigs: Vec<String> = recent_resolved
        .iter()
        .map(|q| {
            format!(
                "{}|{}|{}",
                q.prompt_id,
                q.status.as_str(),
                q.resolved_at
                    .map(|t| t.timestamp().to_string())
                    .unwrap_or_default()
            )
        })
        .collect();
    res_sigs.sort();
    for sig in res_sigs {
        hasher.update(sig.as_bytes());
        hasher.update(b"\n");
    }
    hasher.update(b"--LAWS--\n");
    let mut laws = active_law_fingerprints.to_vec();
    laws.sort();
    for law in laws {
        hasher.update(law.as_bytes());
        hasher.update(b"\n");
    }
    let digest = hasher.finalize();
    hex_prefix(&digest, 16)
}

fn hex_prefix(bytes: &[u8], byte_len: usize) -> String {
    let mut out = String::with_capacity(byte_len * 2);
    for b in bytes.iter().take(byte_len) {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Format a concise single-line summary of how a resolved [`QuestionPromptDto`] was answered.
pub fn format_prompt_answer_summary(prompt: &QuestionPromptDto) -> String {
    if prompt.answers.is_empty() {
        return match prompt.status {
            QuestionPromptStatus::Dismissed => "Dismissed by operator".to_string(),
            QuestionPromptStatus::Superseded => format!(
                "Superseded by {}",
                prompt.superseded_by.as_deref().unwrap_or("newer prompt")
            ),
            QuestionPromptStatus::Expired => "Expired".to_string(),
            _ => format!("Resolved ({})", prompt.status.as_str()),
        };
    }
    let parts: Vec<String> = prompt
        .answers
        .iter()
        .filter_map(|a| {
            let vals = a.flattened_values();
            if vals.is_empty() {
                None
            } else {
                Some(vals.join(", "))
            }
        })
        .collect();
    if parts.is_empty() {
        format!("Resolved ({})", prompt.status.as_str())
    } else {
        parts.join(" | ")
    }
}

/// Admit a candidate [`QuestionPromptDto`] through the unified Layer 1 idempotency gateway.
///
/// Guarantees:
/// - Stamps deterministic `topic_key` and `fingerprint` if missing.
/// - Updates any existing **open** prompt matching `(project_id, topic_key)` (or matching exact
///   `(project_id, fingerprint)`) in-place instead of minting a duplicate card or Chat bubble.
/// - Suppresses re-asking when an identical `(project_id, topic_key, fingerprint)` was already
///   answered or dismissed within `cooldown_hours`, returning the operator's prior decision.
pub fn admit_question_prompt(
    store: &DaemonStore,
    candidate: QuestionPromptDto,
    cooldown_hours: u64,
    now: DateTime<Utc>,
) -> Result<QuestionAdmissionResult> {
    store.admit_question_prompt_atomic(candidate, cooldown_hours, now)
}

/// Build a compact markdown block summarizing currently open and recently answered operator
/// questions for `project_id`, injected into Project Manager turns so PMs never re-ask an
/// already-open or recently-settled question.
pub fn format_project_question_memory(store: &DaemonStore, project_id: &str) -> Option<String> {
    let rows = store
        .list_recent_question_prompts_for_project(project_id, 8)
        .ok()?;
    if rows.is_empty() {
        return None;
    }
    let mut lines = Vec::new();
    lines.push(
        "### Open & Recently Answered Operator Questions (DO NOT RE-ASK DUPLICATES)".to_string(),
    );
    for qp in rows {
        let tk = qp
            .topic_key
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("(no topic_key)");
        if qp.status.is_open() {
            let first_q = qp
                .questions
                .first()
                .map(|q| q.question.as_str())
                .unwrap_or(&qp.title);
            lines.push(format!(
                "- **[OPEN · awaiting user]** `{}` (`topic_key={tk}`): {} — \"{}\"",
                qp.prompt_id,
                qp.title,
                truncate_single_line(first_q, 140),
            ));
        } else {
            let ans = format_prompt_answer_summary(&qp);
            lines.push(format!(
                "- **[{}]** `{}` (`topic_key={tk}`): {} → {}",
                qp.status.as_str().to_uppercase(),
                qp.prompt_id,
                qp.title,
                truncate_single_line(&ans, 140),
            ));
        }
    }
    lines.push(
        "If an open question already covers the topic, wait for the user's answer instead of calling `publish_update` again. Always pass a stable `topic_key` (e.g. `worktree_hygiene:<project_id>`) when publishing recurring questions."
            .to_string(),
    );
    Some(lines.join("\n"))
}

fn truncate_single_line(raw: &str, max_chars: usize) -> String {
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        collapsed
    } else {
        let mut s: String = collapsed.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    use anvil_protocol::{QuestionAnswerDto, QuestionOptionDto, QuestionPromptSource};

    fn sample_prompt(
        prompt_id: &str,
        project_id: &str,
        title: &str,
        question: &str,
        options: &[&str],
        topic_key: Option<&str>,
    ) -> QuestionPromptDto {
        QuestionPromptDto {
            prompt_id: prompt_id.to_string(),
            source: QuestionPromptSource::AnvilAgent,
            title: title.to_string(),
            summary: Some(question.to_string()),
            project_id: Some(project_id.to_string()),
            harness: None,
            worker_id: None,
            thread_id: None,
            destination: Some("local_chat".to_string()),
            topic_key: topic_key.map(str::to_string),
            fingerprint: None,
            superseded_by: None,
            questions: vec![StructuredQuestionDto {
                id: "q1".to_string(),
                header: Some(title.to_string()),
                question: question.to_string(),
                options: options
                    .iter()
                    .map(|label| QuestionOptionDto {
                        label: (*label).to_string(),
                        description: None,
                        recommended: false,
                    })
                    .collect(),
                multi_select: false,
                allow_other: true,
                is_secret: false,
            }],
            status: QuestionPromptStatus::Pending,
            answers: Vec::new(),
            resolved_by: None,
            created_at: Utc::now(),
            resolved_at: None,
            origin_voice_call_id: None,
            origin_voice_excerpt: None,
            product_spec_change: None,
        }
    }

    struct TestTempDir(std::path::PathBuf);
    impl TestTempDir {
        fn new() -> Self {
            let p = std::env::temp_dir()
                .join(format!("anvil-inbox-ingress-test-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&p).expect("create temp test dir");
            Self(p)
        }
        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }
    impl Drop for TestTempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn reworded_worktree_prompts_share_canonical_topic_key_and_collapse_in_place() {
        let dir = TestTempDir::new();
        let store = DaemonStore::open(&dir.path().join("daemon.db")).expect("open store");
        let now = Utc::now();

        let p1 = sample_prompt(
            "qprompt-1",
            "hazy-trade",
            "HazyTrade worktree cleanup",
            "How should I handle detached worktrees in hazy-trade?",
            &["Preserve them", "Delete them"],
            None,
        );
        let r1 = admit_question_prompt(&store, p1, 12, now).expect("admit p1");
        let admitted = match r1 {
            QuestionAdmissionResult::AdmittedNew(qp) => qp,
            other => panic!("expected AdmittedNew, got {other:?}"),
        };
        assert_eq!(admitted.topic_key.as_deref(), Some("worktree_hygiene:hazy-trade"));

        // Second differently-worded worktree cleanup prompt for the same project must update in place.
        let p2 = sample_prompt(
            "qprompt-2",
            "hazy-trade",
            "Preserve detached HazyTrade worktrees?",
            "Should I preserve or remove the 2 detached worktrees?",
            &["Preserve", "Remove"],
            None,
        );
        let r2 = admit_question_prompt(&store, p2, 12, now).expect("admit p2");
        match r2 {
            QuestionAdmissionResult::UpdatedExisting(qp) => {
                assert_eq!(qp.prompt_id, "qprompt-1");
                assert_eq!(qp.title, "Preserve detached HazyTrade worktrees?");
            }
            other => panic!("expected UpdatedExisting, got {other:?}"),
        }

        let open = store.list_question_prompts(None, false).expect("list open");
        assert_eq!(open.len(), 1, "must keep exactly 1 open prompt, not duplicates");
    }

    #[test]
    fn recently_answered_prompt_suppresses_identical_reask_but_allows_changed_fingerprint() {
        let dir = TestTempDir::new();
        let store = DaemonStore::open(&dir.path().join("daemon.db")).expect("open store");
        let now = Utc::now();

        let p1 = sample_prompt(
            "qprompt-10",
            "hazy-trade",
            "Preserve detached HazyTrade worktrees?",
            "Should I preserve the detached worktrees?",
            &["Preserve", "Delete"],
            Some("worktree_hygiene:hazy-trade"),
        );
        let mut admitted = match admit_question_prompt(&store, p1, 12, now).expect("admit") {
            QuestionAdmissionResult::AdmittedNew(qp) => qp,
            other => panic!("expected AdmittedNew, got {other:?}"),
        };

        // Mark it answered by the operator.
        admitted.status = QuestionPromptStatus::Answered;
        admitted.answers = vec![QuestionAnswerDto {
            question_id: "q1".to_string(),
            selected: vec!["Delete".to_string()],
            other_text: None,
        }];
        admitted.resolved_by = Some("user".to_string());
        admitted.resolved_at = Some(now);
        store.upsert_question_prompt(&admitted, None).expect("save answered");

        // Re-asking the identical topic + fingerprint within cooldown is suppressed with prior decision.
        let p2 = sample_prompt(
            "qprompt-11",
            "hazy-trade",
            "Preserve detached HazyTrade worktrees?",
            "Should I preserve the detached worktrees?",
            &["Delete", "Preserve"],
            Some("worktree_hygiene:hazy-trade"),
        );
        match admit_question_prompt(&store, p2, 12, now + Duration::minutes(30)).expect("re-admit")
        {
            QuestionAdmissionResult::AlreadyResolved {
                prompt,
                answer_summary,
            } => {
                assert_eq!(prompt.prompt_id, "qprompt-10");
                assert_eq!(answer_summary, "Delete");
            }
            other => panic!("expected AlreadyResolved, got {other:?}"),
        }

        // Materially different options / new worktree set changes fingerprint -> admitted cleanly.
        let p3 = sample_prompt(
            "qprompt-12",
            "hazy-trade",
            "New unmerged worktree feat/orderbook-v2",
            "A new unmerged worktree appeared — merge or keep?",
            &["Merge to master", "Keep worktree"],
            Some("worktree_hygiene:hazy-trade"),
        );
        assert!(matches!(
            admit_question_prompt(&store, p3, 12, now + Duration::minutes(35)).expect("admit new"),
            QuestionAdmissionResult::AdmittedNew(_)
        ));
    }

    #[test]
    fn watcher_cooldown_survives_sqlite_reopen_across_daemon_restart() {
        let dir = TestTempDir::new();
        let db_path = dir.path().join("daemon.db");
        let now = Utc::now();

        {
            let store = DaemonStore::open(&db_path).expect("open 1");
            assert!(!store
                .is_watcher_on_cooldown("worktree_hygiene", "hazy-trade", "fp-abc", now)
                .unwrap());
            store
                .record_watcher_cooldown("worktree_hygiene", "hazy-trade", "fp-abc", 43_200, now)
                .unwrap();
        }

        // Simulate full daemon restart by re-opening SQLite from disk.
        let store2 = DaemonStore::open(&db_path).expect("open 2");
        assert!(store2
            .is_watcher_on_cooldown(
                "worktree_hygiene",
                "hazy-trade",
                "fp-abc",
                now + Duration::hours(2)
            )
            .unwrap());
        // Different fingerprint immediately bypasses cooldown.
        assert!(!store2
            .is_watcher_on_cooldown(
                "worktree_hygiene",
                "hazy-trade",
                "fp-def",
                now + Duration::hours(2)
            )
            .unwrap());
        // After cooldown expires, same fingerprint is eligible again.
        assert!(!store2
            .is_watcher_on_cooldown(
                "worktree_hygiene",
                "hazy-trade",
                "fp-abc",
                now + Duration::hours(13)
            )
            .unwrap());
    }

    #[test]
    fn resolving_pending_reply_message_atomically_resolves_linked_question_prompt() {
        let dir = TestTempDir::new();
        let store = DaemonStore::open(&dir.path().join("daemon.db")).expect("open store");
        let now = Utc::now();

        let p = sample_prompt(
            "qprompt-link-1",
            "hazy-trade",
            "Confirm deploy",
            "Deploy now?",
            &["Yes", "No"],
            Some("deploy:hazy-trade"),
        );
        store
            .upsert_question_prompt(&p, Some("msg-linked-99"))
            .expect("insert prompt with message_id");

        assert!(store.has_pending_operator_input("hazy-trade").unwrap());
        assert!(!store.has_pending_operator_input("other").unwrap());
        let resolved = store
            .resolve_question_prompts_for_message(
                "msg-linked-99",
                QuestionPromptStatus::Answered,
                "user_chat_reply",
                now,
            )
            .expect("resolve linked prompts");
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].status, QuestionPromptStatus::Answered);
        assert!(!store.has_pending_operator_input("hazy-trade").unwrap());

        let open = store.list_question_prompts(None, false).expect("list open");
        assert!(open.is_empty(), "linked prompt must no longer be pending");

        // Stale replay of the older pending widget must NOT revive it back to pending.
        store
            .upsert_question_prompt(&p, Some("msg-linked-99"))
            .expect("stale replay");
        let open_after = store.list_question_prompts(None, false).expect("list open after");
        assert!(open_after.is_empty(), "stale replay must not reopen resolved prompt");
    }

    #[test]
    fn inbox_state_fingerprint_ignores_volatile_resource_gauge_fluctuations() {
        use anvil_protocol::{InboxCategory, InboxEntryDto, InboxSeverity};

        let make_quota_entry = |pct: &str| InboxEntryDto {
            id: "quota_low:openai-codex:primary".into(),
            category: InboxCategory::AgentWaitingResources,
            severity: InboxSeverity::High,
            title: format!("OpenAI Codex dropped to {pct}% remaining"),
            summary: format!("Remaining {pct}%"),
            detail: None,
            project_id: None,
            work_item_id: None,
            iso_node_id: Some("cluster_mesh".into()),
            created_at: Utc::now(),
            metadata: serde_json::json!({}),
            actions: Vec::new(),
            topic_key: Some("quota_low:openai-codex:primary".into()),
            fingerprint: Some(format!("fp-{pct}")),
            bundled_entry_ids: Vec::new(),
            superseded_entry_ids: Vec::new(),
            curation_note: None,
            operator_brief: None,
        };
        let fp1 = compute_inbox_state_fingerprint(&[make_quota_entry("14.3")], &[], &[]);
        let fp2 = compute_inbox_state_fingerprint(&[make_quota_entry("14.2")], &[], &[]);
        assert_eq!(
            fp1, fp2,
            "minor quota/resource percentage fluctuations must not trigger redundant Inbox Steward sweeps"
        );
    }

    #[test]
    fn wi58_long_titles_and_question_prefixes_never_collide_on_slug_or_fingerprint() {
        // 1. Short slugs remain verbatim (<= 64 chars); long slugs sharing a 64+ char prefix
        //    stay bounded (<= 64 chars), deterministic, and distinct.
        assert_eq!(normalize_topic_slug("OAuth sign-out keeps IdP SSO"), "oauth-sign-out-keeps-idp-sso");
        let long_a = "Clarify Section 3 Multi-Node Consensus & Failover Architecture: require Raft quorum";
        let long_b = "Clarify Section 3 Multi-Node Consensus & Failover Architecture: allow single-node";
        let slug_a = normalize_topic_slug(long_a);
        let slug_b = normalize_topic_slug(long_b);
        assert!(slug_a.len() <= 64 && slug_b.len() <= 64);
        assert_eq!(slug_a, normalize_topic_slug(long_a));
        assert_ne!(slug_a, slug_b, "long titles sharing a 64+ char prefix must produce distinct slugs");

        // 2. Two prompts sharing a >64-char title prefix and >64-char question boilerplate
        //    MUST produce distinct fingerprints.
        let shared_body_prefix = "Approve writing this Product Spec update (`replace_section` under `## 3. Core Architecture & Invariants`) to `docs/PRODUCT_SPEC.md` for `Anvil Enterprise Platform`?\n\nProposed spec Markdown:\n```markdown\n";
        let p_a = sample_prompt(
            "qp-wi58-a",
            "anvil-enterprise",
            "Product Spec Proposal (Anvil Enterprise Platform): Update Section 3 auth passkeys",
            &format!("{shared_body_prefix}- Require WebAuthn passkeys.\n```"),
            &["Approve & apply to Product Spec", "Edit & apply", "Keep baseline / Reject"],
            Some("product_spec:anvil-enterprise:amendment:sec3:auth-passkeys"),
        );
        let p_b = sample_prompt(
            "qp-wi58-b",
            "anvil-enterprise",
            "Product Spec Proposal (Anvil Enterprise Platform): Update Section 3 auth sessions",
            &format!("{shared_body_prefix}- Revoke inactive sessions after 7 days.\n```"),
            &["Approve & apply to Product Spec", "Edit & apply", "Keep baseline / Reject"],
            Some("product_spec:anvil-enterprise:amendment:sec3:auth-sessions"),
        );
        assert_ne!(
            compute_question_fingerprint(&p_a.title, &p_a.questions),
            compute_question_fingerprint(&p_b.title, &p_b.questions),
            "distinct questions sharing long title/body prefixes must never collide on fingerprint"
        );

        // 3. Even when `proposed_markdown` matches for the first 1,500 chars (beyond 1,200-char preview),
        //    `compute_prompt_fingerprint` distinguishes them cleanly.
        let padding = "a".repeat(1_500);
        let mut spec_a = p_a.clone();
        spec_a.product_spec_change = Some(anvil_protocol::ProductSpecChangeCardDto {
            base_revision: None,
            pending_write: None,
            prompt_id: "qp-wi58-a".into(),
            project_id: "anvil-enterprise".into(),
            change_kind: anvil_protocol::ProductSpecChangeKind::Amendment,
            mode: anvil_protocol::ProductSpecApplyMode::AppendSection,
            title: "Update Section 3 auth passkeys".into(),
            section_heading: Some("## 3. Core Architecture".into()),
            baseline_excerpt: None,
            conflicting_instruction: None,
            proposed_markdown: format!("{padding}- tail-one"),
            rationale: "Keep auth strict".into(),
            topic_key: "product_spec:anvil-enterprise:amendment:sec3:auth-passkeys".into(),
            target_path: "docs/PRODUCT_SPEC.md".into(),
            created_at: Utc::now(),
        });
        let mut spec_b = spec_a.clone();
        spec_b.prompt_id = "qp-wi58-b".into();
        spec_b.topic_key = Some("product_spec:anvil-enterprise:amendment:sec3:auth-sessions".into());
        spec_b.product_spec_change.as_mut().unwrap().proposed_markdown = format!("{padding}- tail-two");
        assert_ne!(
            compute_prompt_fingerprint(&spec_a),
            compute_prompt_fingerprint(&spec_b),
            "full proposed_markdown differences past 1,200 chars must yield distinct fingerprints"
        );

        // 4. Admitting both open cards keeps BOTH open; re-admitting exact same topic_key updates in-place.
        let dir = TestTempDir::new();
        let store = DaemonStore::open(&dir.path().join("daemon.db")).expect("open store");
        let now = Utc::now();
        assert!(matches!(
            admit_question_prompt(&store, spec_a.clone(), 12, now).unwrap(),
            QuestionAdmissionResult::AdmittedNew(_)
        ));
        assert!(matches!(
            admit_question_prompt(&store, spec_b.clone(), 12, now).unwrap(),
            QuestionAdmissionResult::AdmittedNew(_)
        ));
        assert_eq!(store.list_question_prompts(None, false).unwrap().len(), 2);

        let mut dup_a = spec_a.clone();
        dup_a.prompt_id = "qp-wi58-a-retry".into();
        match admit_question_prompt(&store, dup_a, 12, now).unwrap() {
            QuestionAdmissionResult::UpdatedExisting(updated) => {
                assert_eq!(updated.prompt_id, "qp-wi58-a");
            }
            other => panic!("expected UpdatedExisting for identical topic_key, got {other:?}"),
        }
        assert_eq!(store.list_question_prompts(None, false).unwrap().len(), 2);
    }
}
