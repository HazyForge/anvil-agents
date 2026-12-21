//! Unified Bounded-Autonomy Settings Engine (`AutonomyEngine`), durable change ledger,
//! anti-oscillation cooldown store, server-issued `ApprovalGrant` verification, and reusable
//! sliding-window dispatch budgets.
//!
//! Backed directly by `DaemonStore`'s `cluster_meta` SQLite table so state is ACID-durable across
//! restarts, zero-extra-DB-file, and works identically with `DaemonStore::in_memory()` in tests.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anvil_protocol::{
    ApprovalGrantDto, AutonomyCooldownDto, AutonomyTier, BoundedNumeric, ChangeEvidence,
    SettingActor, SettingAddress, SettingChangeRecordDto,
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde_json::Value;

use crate::event_log::DaemonStore;

const META_SETTING_CHANGES_JSON: &str = "autonomy:setting_changes_json";
const META_COOLDOWNS_JSON: &str = "autonomy:cooldowns_json";
const META_APPROVAL_GRANTS_JSON: &str = "autonomy:approval_grants_json";

const MAX_RETAINED_SETTING_CHANGES: usize = 250;
const MAX_RETAINED_APPROVAL_GRANTS: usize = 120;

/// Process-local mutex serializing read-modify-write cycles on autonomy metadata keys.
static AUTONOMY_WRITE_LOCK: std::sync::OnceLock<Mutex<()>> = std::sync::OnceLock::new();

fn write_lock() -> &'static Mutex<()> {
    AUTONOMY_WRITE_LOCK.get_or_init(|| Mutex::new(()))
}

/// Reusable bounded-autonomy governance engine over a [`DaemonStore`].
#[derive(Clone)]
pub struct AutonomyEngine {
    store: Arc<DaemonStore>,
}

impl AutonomyEngine {
    pub fn new(store: Arc<DaemonStore>) -> Self {
        Self { store }
    }

    /// Validate structured `ChangeEvidence` lengths (e.g. Tier-1 autonomous mutations).
    pub fn verify_evidence(
        evidence: &ChangeEvidence,
        min_rationale_chars: usize,
        min_telemetry_chars: usize,
    ) -> std::result::Result<(), String> {
        let rat = evidence.rationale.trim();
        if rat.len() < min_rationale_chars {
            return Err(format!(
                "AUTONOMY GATE BLOCKED: concise `rationale` (at least {min_rationale_chars} chars) is required for autonomous setting changes."
            ));
        }
        if min_telemetry_chars > 0 {
            let tel = evidence.telemetry_evidence.as_deref().unwrap_or("").trim();
            if tel.len() < min_telemetry_chars {
                return Err(format!(
                    "AUTONOMY GATE BLOCKED: concrete `evidence` (at least {min_telemetry_chars} chars citing live metrics/telemetry) is required for autonomous setting changes."
                ));
            }
        }
        Ok(())
    }

    /// Evaluate a `BoundedNumeric<f64>` step under Tier-1 autonomous bounds.
    pub fn check_numeric_f64(
        field: &str,
        before: f64,
        after: f64,
        bounds: BoundedNumeric<f64>,
    ) -> std::result::Result<bool, String> {
        bounds.check_tier1(field, before, after)
    }

    /// Evaluate a `BoundedNumeric<u64>` step under Tier-1 autonomous bounds.
    pub fn check_numeric_u64(
        field: &str,
        before: u64,
        after: u64,
        bounds: BoundedNumeric<u64>,
    ) -> std::result::Result<bool, String> {
        bounds.check_tier1(field, before, after)
    }

    /// Check whether an active durable anti-oscillation cooldown blocks `(namespace, scope_key)`.
    pub fn check_cooldown(
        &self,
        namespace: &str,
        scope_key: &str,
        now: DateTime<Utc>,
    ) -> Option<AutonomyCooldownDto> {
        let _guard = write_lock().lock().unwrap_or_else(|e| e.into_inner());
        let list = match self.load_cooldowns_checked() {
            Ok(v) => v,
            Err(err) => {
                tracing::error!(error = %err, "failed decoding autonomy cooldowns metadata");
                return None;
            }
        };
        list.into_iter().find(|c| {
            c.namespace.eq_ignore_ascii_case(namespace)
                && c.scope_key.eq_ignore_ascii_case(scope_key)
                && c.is_active_at(now)
        })
    }

    /// Record or refresh a durable anti-oscillation cooldown marker in `daemon.db`, propagating
    /// persistence/deserialization errors instead of silently overwriting corrupt metadata (`M5`).
    pub fn try_set_cooldown(
        &self,
        namespace: &str,
        scope_key: &str,
        duration_secs: i64,
        reason: impl Into<String>,
        now: DateTime<Utc>,
    ) -> std::result::Result<(), String> {
        let _guard = write_lock().lock().unwrap_or_else(|e| e.into_inner());
        let reason_str = reason.into();
        self.store
            .update_meta_json_tx::<Vec<AutonomyCooldownDto>, _, _>(META_COOLDOWNS_JSON, |list| {
                list.retain(|c| {
                    c.is_active_at(now)
                        && !(c.namespace.eq_ignore_ascii_case(namespace)
                            && c.scope_key.eq_ignore_ascii_case(scope_key))
                });
                list.push(AutonomyCooldownDto {
                    namespace: namespace.to_string(),
                    scope_key: scope_key.to_string(),
                    last_triggered_at: now,
                    cooldown_until: now + ChronoDuration::seconds(duration_secs.max(1)),
                    reason: reason_str,
                });
                Ok((true, ()))
            })
            .map_err(|e| e.to_string())
    }

    /// Record or refresh a durable anti-oscillation cooldown marker in `daemon.db`.
    pub fn set_cooldown(
        &self,
        namespace: &str,
        scope_key: &str,
        duration_secs: i64,
        reason: impl Into<String>,
        now: DateTime<Utc>,
    ) {
        if let Err(err) = self.try_set_cooldown(namespace, scope_key, duration_secs, reason, now) {
            tracing::error!(error = %err, namespace, scope_key, "failed persisting autonomy cooldown");
        }
    }

    /// Clear an active cooldown marker early (e.g. operator override or recovery).
    pub fn clear_cooldown(&self, namespace: &str, scope_key: &str) {
        let _guard = write_lock().lock().unwrap_or_else(|e| e.into_inner());
        if let Err(err) =
            self.store
                .update_meta_json_tx::<Vec<AutonomyCooldownDto>, _, _>(META_COOLDOWNS_JSON, |list| {
                    let before = list.len();
                    list.retain(|c| {
                        !(c.namespace.eq_ignore_ascii_case(namespace)
                            && c.scope_key.eq_ignore_ascii_case(scope_key))
                    });
                    Ok((list.len() != before, ()))
                })
        {
            tracing::error!(error = %err, namespace, scope_key, "failed clearing autonomy cooldown");
        }
    }

    /// Mint a single-use, TTL-bound operator `ApprovalGrantDto` bound to `(address, patch_hash)`,
    /// failing closed on corrupt metadata or persistence failure (`M5`).
    pub fn try_mint_approval_grant(
        &self,
        address: SettingAddress,
        patch_hash: impl Into<String>,
        question_prompt_id: Option<String>,
        granted_by: impl Into<String>,
        ttl_secs: i64,
        now: DateTime<Utc>,
    ) -> std::result::Result<ApprovalGrantDto, String> {
        let _guard = write_lock().lock().unwrap_or_else(|e| e.into_inner());
        let grant = ApprovalGrantDto {
            grant_id: format!("agr-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]),
            address,
            patch_hash: patch_hash.into(),
            question_prompt_id,
            granted_by: granted_by.into(),
            created_at: now,
            expires_at: now + ChronoDuration::seconds(ttl_secs.clamp(60, 86_400)),
            consumed_by_change_id: None,
        };
        let grant_clone = grant.clone();
        self.store
            .update_meta_json_tx::<Vec<ApprovalGrantDto>, _, _>(
                META_APPROVAL_GRANTS_JSON,
                |grants| {
                    grants.insert(0, grant_clone.clone());
                    // Prune expired consumed grants first, then cap length.
                    grants.retain(|g| g.consumed_by_change_id.is_none() || now < g.expires_at);
                    grants.truncate(MAX_RETAINED_APPROVAL_GRANTS);
                    Ok((true, grant_clone))
                },
            )
            .map_err(|e| e.to_string())
    }

    /// Mint a single-use, TTL-bound operator `ApprovalGrantDto` bound to `(address, patch_hash)`.
    /// Should ONLY be called from authenticated operator paths (e.g. `AnswerQuestion` / Admin RPC).
    pub fn mint_approval_grant(
        &self,
        address: SettingAddress,
        patch_hash: impl Into<String>,
        question_prompt_id: Option<String>,
        granted_by: impl Into<String>,
        ttl_secs: i64,
        now: DateTime<Utc>,
    ) -> ApprovalGrantDto {
        let patch_hash_str = patch_hash.into();
        let granted_by_str = granted_by.into();
        match self.try_mint_approval_grant(
            address.clone(),
            patch_hash_str.clone(),
            question_prompt_id.clone(),
            granted_by_str.clone(),
            ttl_secs,
            now,
        ) {
            Ok(grant) => grant,
            Err(err) => {
                tracing::error!(error = %err, "failed persisting autonomy approval grant");
                ApprovalGrantDto {
                    grant_id: format!("agr-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]),
                    address,
                    patch_hash: patch_hash_str,
                    question_prompt_id,
                    granted_by: granted_by_str,
                    created_at: now,
                    expires_at: now + ChronoDuration::seconds(ttl_secs.clamp(60, 86_400)),
                    consumed_by_change_id: None,
                }
            }
        }
    }

    /// Verify and atomically consume a server-issued `ApprovalGrantDto` for `(address, patch_hash)`
    /// inside an `Immediate` DB transaction (`M5`).
    pub fn verify_and_consume_approval_grant(
        &self,
        grant_id: &str,
        address: &SettingAddress,
        patch_hash: &str,
        change_id: &str,
        now: DateTime<Utc>,
    ) -> std::result::Result<ApprovalGrantDto, String> {
        let _guard = write_lock().lock().unwrap_or_else(|e| e.into_inner());
        let outcome = self
            .store
            .update_meta_json_tx::<Vec<ApprovalGrantDto>, _, std::result::Result<ApprovalGrantDto, String>>(
                META_APPROVAL_GRANTS_JSON,
                |grants| {
                    let Some(grant) = grants
                        .iter_mut()
                        .find(|g| g.grant_id == grant_id.trim())
                    else {
                        return Ok((
                            false,
                            Err(format!(
                                "APPROVAL GRANT INVALID: grant `{grant_id}` does not exist."
                            )),
                        ));
                    };
                    if let Some(ref prev_change) = grant.consumed_by_change_id {
                        return Ok((
                            false,
                            Err(format!(
                                "APPROVAL GRANT ALREADY CONSUMED: grant `{grant_id}` was already used by change `{prev_change}`."
                            )),
                        ));
                    }
                    if now >= grant.expires_at {
                        return Ok((
                            false,
                            Err(format!(
                                "APPROVAL GRANT EXPIRED: grant `{grant_id}` expired at {}.",
                                grant.expires_at.to_rfc3339()
                            )),
                        ));
                    }
                    if &grant.address != address {
                        return Ok((
                            false,
                            Err(format!(
                                "APPROVAL GRANT SCOPE MISMATCH: grant `{grant_id}` was issued for `{}` ({}) rather than `{}` ({}).",
                                grant.address.setting_key,
                                grant.address.canonical_scope_key(),
                                address.setting_key,
                                address.canonical_scope_key()
                            )),
                        ));
                    }
                    if grant.patch_hash != patch_hash {
                        return Ok((
                            false,
                            Err(format!(
                                "APPROVAL GRANT PATCH MISMATCH: proposed setting values differ from what the operator approved in grant `{grant_id}`."
                            )),
                        ));
                    }
                    grant.consumed_by_change_id = Some(change_id.to_string());
                    Ok((true, Ok(grant.clone())))
                },
            )
            .map_err(|e| format!("APPROVAL GRANT STORAGE ERROR: {e}"))?;
        outcome
    }

    /// Persist a durable setting-change audit record (newest-first, capped at 250 entries),
    /// returning an explicit error instead of overwriting corrupt `cluster_meta` JSON (`M5`).
    #[allow(clippy::too_many_arguments)]
    pub fn try_record_change(
        &self,
        address: SettingAddress,
        actor: SettingActor,
        tier: AutonomyTier,
        before_json: Value,
        after_json: Value,
        diff_summary: impl Into<String>,
        evidence: &ChangeEvidence,
        now: DateTime<Utc>,
    ) -> std::result::Result<SettingChangeRecordDto, String> {
        let _guard = write_lock().lock().unwrap_or_else(|e| e.into_inner());
        let rec = SettingChangeRecordDto {
            change_id: format!("sc-{}", &uuid::Uuid::new_v4().simple().to_string()[..10]),
            address,
            actor,
            tier,
            before_json,
            after_json,
            diff_summary: diff_summary.into(),
            rationale: evidence.rationale.trim().to_string(),
            telemetry_evidence: evidence
                .telemetry_evidence
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            proof_id: evidence.proof_id.clone(),
            approval_grant_id: evidence.approval_grant_id.clone(),
            reverted_by_change_id: None,
            changed_at: now,
        };
        let rec_clone = rec.clone();
        self.store
            .update_meta_json_tx::<Vec<SettingChangeRecordDto>, _, _>(
                META_SETTING_CHANGES_JSON,
                |records| {
                    records.insert(0, rec_clone.clone());
                    records.truncate(MAX_RETAINED_SETTING_CHANGES);
                    Ok((true, rec_clone))
                },
            )
            .map_err(|e| e.to_string())
    }

    /// Persist a durable setting-change audit record (newest-first, capped at 250 entries).
    #[allow(clippy::too_many_arguments)]
    pub fn record_change(
        &self,
        address: SettingAddress,
        actor: SettingActor,
        tier: AutonomyTier,
        before_json: Value,
        after_json: Value,
        diff_summary: impl Into<String>,
        evidence: &ChangeEvidence,
        now: DateTime<Utc>,
    ) -> SettingChangeRecordDto {
        let diff_str = diff_summary.into();
        match self.try_record_change(
            address.clone(),
            actor.clone(),
            tier,
            before_json.clone(),
            after_json.clone(),
            diff_str.clone(),
            evidence,
            now,
        ) {
            Ok(rec) => rec,
            Err(err) => {
                tracing::error!(error = %err, "failed persisting autonomy setting change record");
                SettingChangeRecordDto {
                    change_id: format!("sc-{}", &uuid::Uuid::new_v4().simple().to_string()[..10]),
                    address,
                    actor,
                    tier,
                    before_json,
                    after_json,
                    diff_summary: diff_str,
                    rationale: evidence.rationale.trim().to_string(),
                    telemetry_evidence: evidence
                        .telemetry_evidence
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string),
                    proof_id: evidence.proof_id.clone(),
                    approval_grant_id: evidence.approval_grant_id.clone(),
                    reverted_by_change_id: None,
                    changed_at: now,
                }
            }
        }
    }

    /// List recent setting-change audit records, optionally filtered by `setting_key`.
    pub fn list_changes(
        &self,
        setting_key: Option<&str>,
        limit: usize,
    ) -> Vec<SettingChangeRecordDto> {
        let _guard = write_lock().lock().unwrap_or_else(|e| e.into_inner());
        let records = match self.load_changes_checked() {
            Ok(v) => v,
            Err(err) => {
                tracing::error!(error = %err, "failed decoding autonomy setting changes metadata");
                return Vec::new();
            }
        };
        records
            .into_iter()
            .filter(|r| {
                setting_key
                    .map(|k| r.address.setting_key.eq_ignore_ascii_case(k))
                    .unwrap_or(true)
            })
            .take(limit.clamp(1, MAX_RETAINED_SETTING_CHANGES))
            .collect()
    }

    /// Look up one durable change record by `change_id` (e.g. for 1-click rollback).
    pub fn get_change(&self, change_id: &str) -> Option<SettingChangeRecordDto> {
        let _guard = write_lock().lock().unwrap_or_else(|e| e.into_inner());
        match self.load_changes_checked() {
            Ok(records) => records.into_iter().find(|r| r.change_id == change_id),
            Err(err) => {
                tracing::error!(error = %err, "failed decoding autonomy setting changes metadata");
                None
            }
        }
    }

    /// Mark an earlier `SettingChangeRecordDto` as reverted by `rollback_change_id`.
    pub fn mark_reverted(&self, original_change_id: &str, rollback_change_id: &str) -> bool {
        let _guard = write_lock().lock().unwrap_or_else(|e| e.into_inner());
        match self.store.update_meta_json_tx::<Vec<SettingChangeRecordDto>, _, _>(
            META_SETTING_CHANGES_JSON,
            |records| {
                let Some(rec) = records
                    .iter_mut()
                    .find(|r| r.change_id == original_change_id)
                else {
                    return Ok((false, false));
                };
                rec.reverted_by_change_id = Some(rollback_change_id.to_string());
                Ok((true, true))
            },
        ) {
            Ok(found) => found,
            Err(err) => {
                tracing::error!(error = %err, "failed marking autonomy change reverted");
                false
            }
        }
    }

    fn load_changes_checked(&self) -> std::result::Result<Vec<SettingChangeRecordDto>, String> {
        self.store
            .get_meta_json::<Vec<SettingChangeRecordDto>>(META_SETTING_CHANGES_JSON)
            .map(|opt| opt.unwrap_or_default())
            .map_err(|e| e.to_string())
    }

    fn load_cooldowns_checked(&self) -> std::result::Result<Vec<AutonomyCooldownDto>, String> {
        self.store
            .get_meta_json::<Vec<AutonomyCooldownDto>>(META_COOLDOWNS_JSON)
            .map(|opt| opt.unwrap_or_default())
            .map_err(|e| e.to_string())
    }
}

/// Thread-safe sliding-window dispatch rate limiter shared by async bridges
/// (`HumanTrier`, `ArtifactProducer`, etc.) instead of copy-pasted per-bridge maps.
#[derive(Clone, Debug)]
pub struct SlidingWindowBudget {
    label: &'static str,
    max_per_window: usize,
    window: Duration,
    timestamps: Arc<Mutex<HashMap<String, Vec<Instant>>>>,
}

impl SlidingWindowBudget {
    pub fn new(label: &'static str, max_per_window: usize, window: Duration) -> Self {
        Self {
            label,
            max_per_window: max_per_window.max(1),
            window,
            timestamps: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn check_and_record(&self, scope_key: &str) -> std::result::Result<(), String> {
        let now = Instant::now();
        let mut map = self.timestamps.lock().unwrap_or_else(|e| e.into_inner());
        let entry = map.entry(scope_key.to_string()).or_default();
        entry.retain(|ts| now.duration_since(*ts) < self.window);
        if entry.len() >= self.max_per_window {
            return Err(format!(
                "{} dispatch limit ({} per {}s) reached for `{scope_key}`",
                self.label,
                self.max_per_window,
                self.window.as_secs()
            ));
        }
        entry.push(now);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anvil_protocol::{SettingScope, canonical_patch_hash};
    use serde_json::json;

    #[test]
    fn autonomy_engine_persists_cooldowns_changes_and_single_use_grants() {
        let store = Arc::new(DaemonStore::open_in_memory().unwrap());
        let engine = AutonomyEngine::new(store);
        let now = Utc::now();

        // Cooldown lifecycle
        assert!(engine.check_cooldown("quota_policy", "cluster", now).is_none());
        engine.set_cooldown("quota_policy", "cluster", 1800, "ramp tightened", now);
        assert!(engine.check_cooldown("quota_policy", "cluster", now + ChronoDuration::seconds(60)).is_some());
        assert!(engine.check_cooldown("quota_policy", "cluster", now + ChronoDuration::seconds(1801)).is_none());

        // Approval grant verification (single-use + patch-hash bound + scope bound)
        let addr = SettingAddress::new("model.building", SettingScope::BuildingSlot { slot: "project_manager".into() });
        let patch = json!({"model": "agy/claude-sonnet-5-5-high"});
        let hash = canonical_patch_hash(&patch);
        let grant = engine.mint_approval_grant(
            addr.clone(),
            hash.clone(),
            Some("qp-1".into()),
            "operator",
            600,
            now,
        );

        // Wrong patch hash must be rejected without consuming
        assert!(
            engine
                .verify_and_consume_approval_grant(
                    &grant.grant_id,
                    &addr,
                    "ph-wrong",
                    "sc-1",
                    now + ChronoDuration::seconds(10),
                )
                .is_err()
        );
        // Exact match succeeds once
        let used = engine
            .verify_and_consume_approval_grant(
                &grant.grant_id,
                &addr,
                &hash,
                "sc-1",
                now + ChronoDuration::seconds(10),
            )
            .expect("exact grant should verify");
        assert_eq!(used.consumed_by_change_id.as_deref(), Some("sc-1"));
        // Replay must fail
        assert!(
            engine
                .verify_and_consume_approval_grant(
                    &grant.grant_id,
                    &addr,
                    &hash,
                    "sc-2",
                    now + ChronoDuration::seconds(11),
                )
                .is_err()
        );

        // Audit change record + rollback marking
        let ev = ChangeEvidence {
            rationale: "Lateral frontier rotation onto healthy Antigravity 3P pool".into(),
            telemetry_evidence: Some("Codex at 4% remaining; 3P at 82%".into()),
            proof_id: Some("prf-123".into()),
            approval_grant_id: Some(grant.grant_id.clone()),
        };
        let rec = engine.record_change(
            addr,
            SettingActor::agent("quota_strategist", "quota_strategist"),
            AutonomyTier::Tier2ApprovalRequired,
            json!({"model": "codex/gpt-6.3-astra:xhigh"}),
            patch,
            "project_manager: codex -> agy/claude-sonnet-5-5-high",
            &ev,
            now,
        );
        assert_eq!(engine.list_changes(Some("model.building"), 10).len(), 1);
        assert!(engine.mark_reverted(&rec.change_id, "sc-rollback-1"));
        assert_eq!(
            engine.get_change(&rec.change_id).unwrap().reverted_by_change_id.as_deref(),
            Some("sc-rollback-1")
        );
    }

    #[test]
    fn sliding_window_budget_enforces_per_scope_cap() {
        let budget = SlidingWindowBudget::new("async human_trier", 2, Duration::from_secs(60));
        assert!(budget.check_and_record("proj-a").is_ok());
        assert!(budget.check_and_record("proj-a").is_ok());
        assert!(budget.check_and_record("proj-a").is_err());
        assert!(budget.check_and_record("proj-b").is_ok());
    }

    #[test]
    fn phase3_m5_corrupt_autonomy_meta_fails_closed_without_overwriting() {
        let store = Arc::new(DaemonStore::open_in_memory().unwrap());
        store.set_meta(META_APPROVAL_GRANTS_JSON, "{corrupt-grants").unwrap();
        let engine = AutonomyEngine::new(Arc::clone(&store));
        let now = Utc::now();
        let addr = SettingAddress::new(
            "model.building",
            SettingScope::BuildingSlot {
                slot: "project_manager".into(),
            },
        );

        let err = engine
            .try_mint_approval_grant(addr.clone(), "hash-1", None, "operator", 300, now)
            .unwrap_err();
        assert!(
            err.contains("corrupt cluster_meta JSON"),
            "M5: try_mint_approval_grant must fail closed on corrupt JSON, got: {err}"
        );
        assert_eq!(
            store.get_meta(META_APPROVAL_GRANTS_JSON).unwrap().as_deref(),
            Some("{corrupt-grants"),
            "M5: corrupt approval_grants metadata must NOT be overwritten"
        );
    }
}
