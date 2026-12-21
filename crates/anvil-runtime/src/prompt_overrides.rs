//! Durable, `AutonomyEngine`-governed system prompt override & entity privilege store.
//!
//! - Human operators (`SettingActor::Operator`) always have final say: instant hot-apply,
//!   pin-locking (`pinned_by_operator`), privilege updates, and 1-click revert to any prior
//!   revision or canonical built-in Rust prompt.
//! - Autonomous agents MUST hold [`AgentPrivilege::MutateAgentPrompts`], supply concrete rationale
//!   and telemetry evidence, respect a 30-minute per-prompt anti-oscillation cooldown, and NEVER
//!   overwrite operator-pinned prompts (or self-escalate security core prompts) without staging a
//!   Tier-2 approval request.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use anvil_categorizer::LivePromptRegistry;
use anvil_protocol::{
    AgentPrivilege, AutonomyTier, ChangeEvidence, PromptMutationOutcomeDto, PromptOverrideDto,
    PromptOverrideRevisionDto, SettingActor, SettingAddress, SettingScope, canonical_patch_hash,
};
use chrono::{DateTime, Utc};
use serde_json::json;

use crate::autonomy::AutonomyEngine;
use crate::event_log::DaemonStore;

const META_PROMPT_OVERRIDES_JSON: &str = "entities:prompt_overrides_json";
const META_PROMPT_REVISIONS_JSON: &str = "entities:prompt_revisions_json";
const META_ENTITY_PRIVILEGES_JSON: &str = "entities:privilege_overrides_json";

const MAX_PROMPT_REVISIONS: usize = 300;
const PROMPT_OVERRIDE_COOLDOWN_SECS: i64 = 1_800; // 30 minutes per prompt_id
const MIN_PROMPT_OVERRIDE_CHARS: usize = 40;
const MAX_PROMPT_OVERRIDE_CHARS: usize = 64_000;

static PROMPT_STORE_LOCK: std::sync::OnceLock<Mutex<()>> = std::sync::OnceLock::new();

fn store_lock() -> &'static Mutex<()> {
    PROMPT_STORE_LOCK.get_or_init(|| Mutex::new(()))
}

/// Canonical default privilege grants for built-in control-plane entities before any operator
/// overrides are applied.
pub fn default_privileges_for_builtin_entity(entity_id: &str) -> Vec<AgentPrivilege> {
    let norm = entity_id.trim().to_ascii_lowercase();
    if norm == "efficiency_architect" {
        return vec![
            AgentPrivilege::MutateAgentPrompts,
            AgentPrivilege::DispatchSelfImprovement,
            AgentPrivilege::RouteInterAgentComms,
            AgentPrivilege::ForgeCustomEntities,
        ];
    }
    if norm == "system_ops" || norm == "lane_ops" {
        return vec![
            AgentPrivilege::MutateAgentPrompts,
            AgentPrivilege::RouteInterAgentComms,
        ];
    }
    if norm == "quota_strategist"
        || norm == "goal_director"
        || norm == "inbox_steward"
        || norm == "project_manager"
        || norm.starts_with("project_manager:")
    {
        return vec![AgentPrivilege::RouteInterAgentComms];
    }
    Vec::new()
}

/// Durable SQLite-backed prompt override & entity privilege governance manager.
#[derive(Clone)]
pub struct PromptOverrideManager {
    store: Arc<DaemonStore>,
    autonomy: AutonomyEngine,
    live: LivePromptRegistry,
}

impl PromptOverrideManager {
    pub fn new(store: Arc<DaemonStore>, live: LivePromptRegistry) -> Self {
        let autonomy = AutonomyEngine::new(Arc::clone(&store));
        let mgr = Self {
            store,
            autonomy,
            live,
        };
        mgr.hydrate_live_registry();
        mgr
    }

    pub fn live_registry(&self) -> LivePromptRegistry {
        self.live.clone()
    }

    /// Sync the in-memory [`LivePromptRegistry`] from durable `DaemonStore` metadata (called on
    /// boot, profile switch, or snapshot restore).
    pub fn hydrate_live_registry(&self) {
        let _g = store_lock().lock().unwrap_or_else(|e| e.into_inner());
        let active = self.load_active_locked();
        let map: HashMap<String, String> = active
            .into_iter()
            .map(|(k, v)| (k, v.override_text))
            .collect();
        self.live.replace_all(map);
    }

    pub fn list_active(&self) -> Vec<PromptOverrideDto> {
        let _g = store_lock().lock().unwrap_or_else(|e| e.into_inner());
        self.load_active_locked().into_values().collect()
    }

    pub fn get_active(&self, prompt_id: &str) -> Option<PromptOverrideDto> {
        let _g = store_lock().lock().unwrap_or_else(|e| e.into_inner());
        self.load_active_locked().get(prompt_id.trim()).cloned()
    }

    pub fn history_for(&self, prompt_id: &str) -> Vec<PromptOverrideRevisionDto> {
        let _g = store_lock().lock().unwrap_or_else(|e| e.into_inner());
        let target = prompt_id.trim();
        self.load_revisions_locked()
            .into_iter()
            .filter(|r| r.prompt_id == target)
            .collect()
    }

    pub fn resolve_privileges(
        &self,
        entity_id: &str,
        profile_privileges: &[String],
    ) -> Vec<AgentPrivilege> {
        let key = entity_id.trim().to_ascii_lowercase();
        let _g = store_lock().lock().unwrap_or_else(|e| e.into_inner());
        let overrides = self.load_privilege_overrides_locked();
        if let Some(list) = overrides.get(&key) {
            return list.clone();
        }
        drop(_g);
        if !profile_privileges.is_empty() {
            let mut parsed = Vec::new();
            for raw in profile_privileges {
                if let Some(p) = AgentPrivilege::parse_loose(raw)
                    && !parsed.contains(&p)
                {
                    parsed.push(p);
                }
            }
            return parsed;
        }
        default_privileges_for_builtin_entity(&key)
    }

    pub fn has_privilege(
        &self,
        entity_id: &str,
        profile_privileges: &[String],
        required: AgentPrivilege,
    ) -> bool {
        self.resolve_privileges(entity_id, profile_privileges)
            .contains(&required)
    }

    /// Operator-only mutation of explicit privileges for any entity.
    pub fn set_entity_privileges(
        &self,
        actor: SettingActor,
        entity_id: &str,
        privileges: Vec<AgentPrivilege>,
        now: DateTime<Utc>,
    ) -> Result<Vec<AgentPrivilege>, String> {
        if !actor.is_operator() {
            return Err(
                "PRIVILEGE GUARD: only the human operator may grant or revoke agent privileges."
                    .to_string(),
            );
        }
        let key = entity_id.trim().to_ascii_lowercase();
        if key.is_empty() {
            return Err("entity_id must not be empty".to_string());
        }
        let mut deduped = Vec::new();
        for p in privileges {
            if !deduped.contains(&p) {
                deduped.push(p);
            }
        }
        let before = {
            let _g = store_lock().lock().unwrap_or_else(|e| e.into_inner());
            self.store
                .update_meta_json_tx::<BTreeMap<String, Vec<AgentPrivilege>>, _, _>(
                    META_ENTITY_PRIVILEGES_JSON,
                    |map| {
                        let prev = map
                            .get(&key)
                            .cloned()
                            .unwrap_or_else(|| default_privileges_for_builtin_entity(&key));
                        map.insert(key.clone(), deduped.clone());
                        Ok((true, prev))
                    },
                )
                .map_err(|e| format!("failed persisting entity privileges: {e}"))?
        };

        let ev = ChangeEvidence {
            rationale: format!("Operator updated privileges for `{key}`"),
            telemetry_evidence: None,
            proof_id: None,
            approval_grant_id: None,
        };
        let _ = self.autonomy.record_change(
            SettingAddress::new(
                "entity.privileges",
                SettingScope::AgentProfile {
                    profile_id: key.clone(),
                },
            ),
            actor,
            AutonomyTier::Tier0Free,
            json!(before),
            json!(deduped),
            format!("Updated privileges for `{key}`"),
            &ev,
            now,
        );
        Ok(deduped)
    }

    /// Apply or evaluate a live system prompt override.
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_override(
        &self,
        actor: SettingActor,
        actor_has_mutate_privilege: bool,
        prompt_id: &str,
        override_text: &str,
        canonical_baseline: &str,
        pinned_by_operator: Option<bool>,
        rationale: String,
        evidence: Option<String>,
        now: DateTime<Utc>,
    ) -> PromptMutationOutcomeDto {
        let pid = prompt_id.trim();
        let trimmed = override_text.trim();
        if pid.is_empty() {
            return PromptMutationOutcomeDto {
                status: "rejected".to_string(),
                prompt_id: String::new(),
                message: "prompt_id cannot be empty".to_string(),
                active_override: None,
                question_prompt_id: None,
                change_id: None,
            };
        }
        let char_len = trimmed.chars().count();
        if char_len < MIN_PROMPT_OVERRIDE_CHARS || char_len > MAX_PROMPT_OVERRIDE_CHARS {
            return PromptMutationOutcomeDto {
                status: "rejected".to_string(),
                prompt_id: pid.to_string(),
                message: format!(
                    "Prompt override for `{pid}` must be between {MIN_PROMPT_OVERRIDE_CHARS} and {MAX_PROMPT_OVERRIDE_CHARS} chars (got {char_len})."
                ),
                active_override: self.get_active(pid),
                question_prompt_id: None,
                change_id: None,
            };
        }

        let is_op = actor.is_operator();
        let existing = self.get_active(pid);

        if !is_op {
            if !actor_has_mutate_privilege {
                return PromptMutationOutcomeDto {
                    status: "rejected".to_string(),
                    prompt_id: pid.to_string(),
                    message: format!(
                        "PRIVILEGE DENIED: actor lacks `{}` privilege required to modify prompt `{pid}`.",
                        AgentPrivilege::MutateAgentPrompts.as_str()
                    ),
                    active_override: existing,
                    question_prompt_id: None,
                    change_id: None,
                };
            }

            // Prevent self-modification / self-escalation of privileged controller prompts without approval.
            let actor_self_match = match &actor {
                SettingActor::Agent {
                    factory_id,
                    agent_role,
                    ..
                } => {
                    factory_id.eq_ignore_ascii_case(pid)
                        || agent_role.eq_ignore_ascii_case(pid)
                }
                _ => false,
            };
            let is_pinned = existing.as_ref().is_some_and(|e| e.pinned_by_operator);
            if is_pinned || actor_self_match {
                let reason = if is_pinned {
                    format!(
                        "Prompt `{pid}` is operator-pinned (`pinned_by_operator=true`); human approval is required before an agent may alter it."
                    )
                } else {
                    format!(
                        "Self-modification of `{pid}` requires human operator approval."
                    )
                };
                return PromptMutationOutcomeDto {
                    status: "approval_required".to_string(),
                    prompt_id: pid.to_string(),
                    message: reason,
                    active_override: existing,
                    question_prompt_id: None,
                    change_id: None,
                };
            }

            let ev = ChangeEvidence {
                rationale: rationale.clone(),
                telemetry_evidence: evidence.clone(),
                proof_id: None,
                approval_grant_id: None,
            };
            if let Err(err) = AutonomyEngine::verify_evidence(&ev, 16, 20) {
                return PromptMutationOutcomeDto {
                    status: "rejected".to_string(),
                    prompt_id: pid.to_string(),
                    message: err,
                    active_override: existing,
                    question_prompt_id: None,
                    change_id: None,
                };
            }

            if let Some(cd) = self.autonomy.check_cooldown("prompt_override", pid, now) {
                return PromptMutationOutcomeDto {
                    status: "rejected".to_string(),
                    prompt_id: pid.to_string(),
                    message: format!(
                        "ANTI-OSCILLATION COOLDOWN: `{pid}` was patched at {} (cooldown active until {}; reason: {}). Operator may still edit directly.",
                        cd.last_triggered_at.to_rfc3339(),
                        cd.cooldown_until.to_rfc3339(),
                        cd.reason
                    ),
                    active_override: existing,
                    question_prompt_id: None,
                    change_id: None,
                };
            }
        }

        let baseline_hash = canonical_patch_hash(&json!({ "baseline": canonical_baseline }));
        let next_version = existing.as_ref().map(|e| e.version + 1).unwrap_or(1);
        let next_pinned = if is_op {
            pinned_by_operator.unwrap_or_else(|| existing.as_ref().is_some_and(|e| e.pinned_by_operator))
        } else {
            false
        };
        let clean_rationale = if rationale.trim().is_empty() {
            if is_op {
                "Operator live prompt update".to_string()
            } else {
                "Autonomous adverse-action prompt patch".to_string()
            }
        } else {
            rationale.trim().to_string()
        };

        let dto = PromptOverrideDto {
            prompt_id: pid.to_string(),
            override_text: trimmed.to_string(),
            baseline_hash,
            version: next_version,
            pinned_by_operator: next_pinned,
            updated_by: actor.clone(),
            rationale: clean_rationale.clone(),
            evidence: evidence.clone(),
            updated_at: now,
        };

        let before_val = existing
            .as_ref()
            .map(|e| json!({ "version": e.version, "chars": e.override_text.chars().count(), "pinned": e.pinned_by_operator }))
            .unwrap_or_else(|| json!({ "version": 0, "canonical": true }));

        let persist_res: Result<(), String> = (|| {
            let _g = store_lock().lock().unwrap_or_else(|e| e.into_inner());
            let dto_clone = dto.clone();
            self.store
                .update_meta_json_tx::<BTreeMap<String, PromptOverrideDto>, _, _>(
                    META_PROMPT_OVERRIDES_JSON,
                    |active| {
                        active.insert(pid.to_string(), dto_clone);
                        Ok((true, ()))
                    },
                )
                .map_err(|e| format!("failed persisting prompt overrides: {e}"))?;

            let rev = PromptOverrideRevisionDto {
                revision_id: format!(
                    "prv-{}",
                    &uuid::Uuid::new_v4().simple().to_string()[..12]
                ),
                prompt_id: pid.to_string(),
                version: next_version,
                prompt_text: Some(trimmed.to_string()),
                pinned_by_operator: next_pinned,
                actor: actor.clone(),
                rationale: clean_rationale.clone(),
                evidence: evidence.clone(),
                created_at: now,
            };
            self.store
                .update_meta_json_tx::<Vec<PromptOverrideRevisionDto>, _, _>(
                    META_PROMPT_REVISIONS_JSON,
                    |revisions| {
                        revisions.insert(0, rev);
                        revisions.truncate(MAX_PROMPT_REVISIONS);
                        Ok((true, ()))
                    },
                )
                .map_err(|e| format!("failed persisting prompt revisions: {e}"))?;
            Ok(())
        })();
        if let Err(err) = persist_res {
            tracing::error!(error = %err, prompt_id = pid, "prompt override persistence failed");
            return PromptMutationOutcomeDto {
                status: "rejected".to_string(),
                prompt_id: pid.to_string(),
                message: err,
                active_override: existing,
                question_prompt_id: None,
                change_id: None,
            };
        }

        // Hot-reload immediately into the live prompt registry (active on next LLM turn!).
        self.live.set_override(pid, trimmed.to_string());

        if !is_op {
            self.autonomy.set_cooldown(
                "prompt_override",
                pid,
                PROMPT_OVERRIDE_COOLDOWN_SECS,
                clean_rationale.clone(),
                now,
            );
        } else {
            self.autonomy.clear_cooldown("prompt_override", pid);
        }

        let tier = if is_op {
            AutonomyTier::Tier0Free
        } else {
            AutonomyTier::Tier1Bounded
        };
        let change_ev = ChangeEvidence {
            rationale: clean_rationale.clone(),
            telemetry_evidence: evidence,
            proof_id: None,
            approval_grant_id: None,
        };
        let record = self.autonomy.record_change(
            SettingAddress::new(
                "prompt.override",
                SettingScope::BuildingSlot {
                    slot: pid.to_string(),
                },
            ),
            actor,
            tier,
            before_val,
            json!({ "version": next_version, "chars": char_len, "pinned": next_pinned }),
            format!("Applied prompt override v{next_version} for `{pid}` ({clean_rationale})"),
            &change_ev,
            now,
        );

        PromptMutationOutcomeDto {
            status: "applied".to_string(),
            prompt_id: pid.to_string(),
            message: format!(
                "Live prompt override v{next_version} applied for `{pid}` ({char_len} chars; hot-active on next LLM turn)."
            ),
            active_override: Some(dto),
            question_prompt_id: None,
            change_id: Some(record.change_id),
        }
    }

    /// Revert `prompt_id` to its canonical built-in Rust constant (`to_version == None`) or to an
    /// earlier saved revision (`to_version == Some(v)`).
    pub fn revert_override(
        &self,
        actor: SettingActor,
        prompt_id: &str,
        to_version: Option<u32>,
        rationale: String,
        now: DateTime<Utc>,
    ) -> PromptMutationOutcomeDto {
        let pid = prompt_id.trim();
        let existing = self.get_active(pid);
        let clean_rationale = if rationale.trim().is_empty() {
            match to_version {
                Some(v) => format!("Reverted `{pid}` to revision v{v}"),
                None => format!("Reverted `{pid}` to canonical built-in prompt"),
            }
        } else {
            rationale.trim().to_string()
        };

        if let Some(target_v) = to_version {
            let prior = self
                .history_for(pid)
                .into_iter()
                .find(|r| r.version == target_v);
            match prior.and_then(|r| r.prompt_text) {
                Some(text) => {
                    return self.upsert_override(
                        actor,
                        true,
                        pid,
                        &text,
                        "",
                        existing.as_ref().map(|e| e.pinned_by_operator),
                        clean_rationale,
                        None,
                        now,
                    );
                }
                None => {
                    return PromptMutationOutcomeDto {
                        status: "rejected".to_string(),
                        prompt_id: pid.to_string(),
                        message: format!(
                            "Revision v{target_v} for `{pid}` was not found (or was a revert to canonical)."
                        ),
                        active_override: existing,
                        question_prompt_id: None,
                        change_id: None,
                    };
                }
            }
        }

        let next_version = existing.as_ref().map(|e| e.version + 1).unwrap_or(1);
        let persist_res: Result<(), String> = (|| {
            let _g = store_lock().lock().unwrap_or_else(|e| e.into_inner());
            self.store
                .update_meta_json_tx::<BTreeMap<String, PromptOverrideDto>, _, _>(
                    META_PROMPT_OVERRIDES_JSON,
                    |active| {
                        let existed = active.remove(pid).is_some();
                        Ok((existed, ()))
                    },
                )
                .map_err(|e| format!("failed persisting prompt override revert: {e}"))?;

            let rev = PromptOverrideRevisionDto {
                revision_id: format!(
                    "prv-{}",
                    &uuid::Uuid::new_v4().simple().to_string()[..12]
                ),
                prompt_id: pid.to_string(),
                version: next_version,
                prompt_text: None,
                pinned_by_operator: false,
                actor: actor.clone(),
                rationale: clean_rationale.clone(),
                evidence: None,
                created_at: now,
            };
            self.store
                .update_meta_json_tx::<Vec<PromptOverrideRevisionDto>, _, _>(
                    META_PROMPT_REVISIONS_JSON,
                    |revisions| {
                        revisions.insert(0, rev);
                        revisions.truncate(MAX_PROMPT_REVISIONS);
                        Ok((true, ()))
                    },
                )
                .map_err(|e| format!("failed persisting prompt revision revert: {e}"))?;
            Ok(())
        })();
        if let Err(err) = persist_res {
            tracing::error!(error = %err, prompt_id = pid, "prompt override revert failed");
            return PromptMutationOutcomeDto {
                status: "rejected".to_string(),
                prompt_id: pid.to_string(),
                message: err,
                active_override: existing,
                question_prompt_id: None,
                change_id: None,
            };
        }

        self.live.clear_override(pid);
        self.autonomy.clear_cooldown("prompt_override", pid);

        let revert_ev = ChangeEvidence {
            rationale: clean_rationale.clone(),
            telemetry_evidence: None,
            proof_id: None,
            approval_grant_id: None,
        };
        let record = self.autonomy.record_change(
            SettingAddress::new(
                "prompt.override",
                SettingScope::BuildingSlot {
                    slot: pid.to_string(),
                },
            ),
            actor,
            AutonomyTier::Tier0Free,
            existing
                .as_ref()
                .map(|e| json!({ "version": e.version }))
                .unwrap_or_else(|| json!({ "version": 0 })),
            json!({ "canonical": true }),
            format!("Reverted `{pid}` to canonical baseline ({clean_rationale})"),
            &revert_ev,
            now,
        );

        PromptMutationOutcomeDto {
            status: "reverted".to_string(),
            prompt_id: pid.to_string(),
            message: format!("Reverted `{pid}` to canonical built-in Rust prompt."),
            active_override: None,
            question_prompt_id: None,
            change_id: Some(record.change_id),
        }
    }

    fn load_active_locked(&self) -> BTreeMap<String, PromptOverrideDto> {
        match self
            .store
            .get_meta_json::<BTreeMap<String, PromptOverrideDto>>(META_PROMPT_OVERRIDES_JSON)
        {
            Ok(opt) => opt.unwrap_or_default(),
            Err(err) => {
                tracing::error!(error = %err, "failed decoding prompt overrides metadata");
                BTreeMap::new()
            }
        }
    }

    fn load_revisions_locked(&self) -> Vec<PromptOverrideRevisionDto> {
        match self
            .store
            .get_meta_json::<Vec<PromptOverrideRevisionDto>>(META_PROMPT_REVISIONS_JSON)
        {
            Ok(opt) => opt.unwrap_or_default(),
            Err(err) => {
                tracing::error!(error = %err, "failed decoding prompt override revisions metadata");
                Vec::new()
            }
        }
    }

    fn load_privilege_overrides_locked(&self) -> BTreeMap<String, Vec<AgentPrivilege>> {
        match self.store.get_meta_json::<BTreeMap<String, Vec<AgentPrivilege>>>(
            META_ENTITY_PRIVILEGES_JSON,
        ) {
            Ok(opt) => opt.unwrap_or_default(),
            Err(err) => {
                tracing::error!(error = %err, "failed decoding entity privilege overrides metadata");
                BTreeMap::new()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn privileged_hot_patch_respects_privilege_evidence_cooldown_operator_pin_and_revert() {
        let store = Arc::new(DaemonStore::open_in_memory().unwrap());
        let live = LivePromptRegistry::new();
        let mgr = PromptOverrideManager::new(Arc::clone(&store), live.clone());
        let now = Utc::now();

        let unprivileged_agent = SettingActor::agent("goal_director", "goal_director");
        let denied = mgr.upsert_override(
            unprivileged_agent,
            false,
            "categorizer",
            "You are a focused categorizer with strict deterministic routing rules and zero fluff.",
            "CANONICAL_CATEGORIZER",
            None,
            "Tighten routing precision after misrouted burst".into(),
            Some("Observed 4 misrouted bursts in last 10m".into()),
            now,
        );
        assert_eq!(denied.status, "rejected");
        assert!(denied.message.contains("PRIVILEGE DENIED"));
        assert_eq!(live.resolve("categorizer", "CANONICAL_CATEGORIZER"), "CANONICAL_CATEGORIZER");

        // Privileged Efficiency Architect hot-patch with evidence succeeds and hot-reloads immediately.
        let eff_actor = SettingActor::agent("efficiency_architect", "efficiency_architect");
        let applied = mgr.upsert_override(
            eff_actor.clone(),
            true,
            "categorizer",
            "You are a focused categorizer with strict deterministic routing rules and zero fluff.",
            "CANONICAL_CATEGORIZER",
            None,
            "Fix misrouting on multi-project status questions".into(),
            Some("Trace tr-101..tr-104 showed 40% misroutes to lane_unsure".into()),
            now,
        );
        assert_eq!(applied.status, "applied");
        assert_eq!(
            live.resolve("categorizer", "CANONICAL_CATEGORIZER"),
            "You are a focused categorizer with strict deterministic routing rules and zero fluff."
        );

        // Immediate second autonomous patch hits 30m anti-oscillation cooldown.
        let throttled = mgr.upsert_override(
            eff_actor.clone(),
            true,
            "categorizer",
            "Another autonomous rewrite trying to oscillate within cooldown window.",
            "CANONICAL_CATEGORIZER",
            None,
            "Oscillating tweak right after prior patch".into(),
            Some("Observed 1 marginal span with extra tokens".into()),
            now,
        );
        assert_eq!(throttled.status, "rejected");
        assert!(throttled.message.contains("ANTI-OSCILLATION COOLDOWN"));

        // Human operator pins prompt -> clears cooldown, updates text, locks against autonomous edits.
        let op = SettingActor::operator("local-operator", "studio");
        let pinned = mgr.upsert_override(
            op.clone(),
            true,
            "categorizer",
            "Human-pinned categorizer system prompt with strict explicit operator wording.",
            "CANONICAL_CATEGORIZER",
            Some(true),
            "Operator tuned wording and pinned".into(),
            None,
            now,
        );
        assert_eq!(pinned.status, "applied");
        assert!(pinned.active_override.as_ref().unwrap().pinned_by_operator);

        // Autonomous privileged agent now gets `approval_required` on the operator-pinned prompt!
        let blocked_pin = mgr.upsert_override(
            eff_actor,
            true,
            "categorizer",
            "Agent attempting to overwrite operator-pinned categorizer prompt directly.",
            "CANONICAL_CATEGORIZER",
            None,
            "Want to tweak pinned prompt autonomously".into(),
            Some("Observed 500 extra tokens per categorization span".into()),
            now + chrono::Duration::hours(2),
        );
        assert_eq!(blocked_pin.status, "approval_required");

        // Operator 1-click revert back to canonical built-in prompt restores default immediately.
        let reverted = mgr.revert_override(op, "categorizer", None, "Back to default".into(), now);
        assert_eq!(reverted.status, "reverted");
        assert_eq!(live.resolve("categorizer", "CANONICAL_CATEGORIZER"), "CANONICAL_CATEGORIZER");
        assert!(mgr.history_for("categorizer").len() >= 3);
    }

    #[test]
    fn phase3_m5_corrupt_prompt_overrides_meta_fails_closed_without_overwriting() {
        let store = Arc::new(DaemonStore::open_in_memory().unwrap());
        store.set_meta(META_PROMPT_OVERRIDES_JSON, "{corrupt-overrides").unwrap();
        let live = LivePromptRegistry::new();
        let mgr = PromptOverrideManager::new(Arc::clone(&store), live);
        let now = Utc::now();
        let op = SettingActor::operator("local-operator", "studio");

        let outcome = mgr.upsert_override(
            op,
            true,
            "categorizer",
            "A valid long operator prompt override that must not wipe corrupt metadata.",
            "CANONICAL",
            Some(true),
            "Attempt update".into(),
            None,
            now,
        );
        assert_eq!(outcome.status, "rejected", "M5: corrupt metadata must reject write");
        assert_eq!(
            store.get_meta(META_PROMPT_OVERRIDES_JSON).unwrap().as_deref(),
            Some("{corrupt-overrides"),
            "M5: corrupt metadata must NOT be overwritten"
        );
    }
}
