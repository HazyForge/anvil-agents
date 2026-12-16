//! Canonical protocol DTOs and composable bounded-autonomy primitives for agent-tunable settings.
//!
//! Rather than collapsing heterogeneous settings into an untyped key/value bag, each domain keeps
//! its strongly typed configuration struct (`GoalDirectorConfigDto`, `TelemetryWatchConfig`,
//! `BurstConfig`, `ProjectProperties`, `ScheduledTask`, `ComposableContext`, etc.) while sharing
//! one uniform governance lifecycle:
//! - Structured addressing (`SettingAddress` + `SettingScope`)
//! - Actor & authorship provenance (`SettingActor` + `AuthorshipOrigin`)
//! - Declarative bounded numeric transitions (`BoundedNumeric<T>` + `ProtectiveDirection`)
//! - Server-issued, single-use, patch-bound approval grants (`ApprovalGrantDto`)
//! - Durable audit ledger (`SettingChangeRecordDto`) with 1-click rollback support
//! - Durable anti-oscillation cooldown tracking (`AutonomyCooldownDto`)

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Canonical address of any tunable setting or policy entity.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SettingAddress {
    /// Stable dotted namespace, e.g. `"quota.pacing"`, `"model.building"`,
    /// `"model.project_builder"`, `"model.agent_profile"`, `"model.expertise_kb"`,
    /// `"runtime.telemetry_watch"`, `"runtime.burst"`, `"runtime.node_capabilities"`,
    /// `"context.entry"`, `"context.project_policy"`, `"schedule.interval"`,
    /// `"project.worktree_limit"`.
    pub setting_key: String,
    pub scope: SettingScope,
}

impl SettingAddress {
    pub fn new(setting_key: impl Into<String>, scope: SettingScope) -> Self {
        Self {
            setting_key: setting_key.into(),
            scope,
        }
    }

    pub fn cluster(setting_key: impl Into<String>) -> Self {
        Self::new(setting_key, SettingScope::Cluster)
    }

    pub fn canonical_scope_key(&self) -> String {
        match &self.scope {
            SettingScope::Cluster => "cluster".to_string(),
            SettingScope::Node { node_id } => format!("node:{node_id}"),
            SettingScope::Project { project_id } => format!("project:{project_id}"),
            SettingScope::BuildingSlot { slot } => format!("slot:{slot}"),
            SettingScope::AgentProfile { profile_id } => format!("profile:{profile_id}"),
            SettingScope::Schedule { task_id } => format!("schedule:{task_id}"),
            SettingScope::Context { context_id } => format!("context:{context_id}"),
        }
    }
}

/// Scope of a tunable setting.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SettingScope {
    Cluster,
    Node { node_id: String },
    Project { project_id: String },
    BuildingSlot { slot: String },
    AgentProfile { profile_id: String },
    Schedule { task_id: String },
    Context { context_id: String },
}

/// Who initiated a setting mutation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SettingActor {
    Operator {
        principal: String,
        surface: String,
    },
    Agent {
        factory_id: String,
        agent_role: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
    },
    AutomatedWatcher {
        watcher_id: String,
    },
    SystemMigration,
}

impl SettingActor {
    pub fn agent(factory_id: impl Into<String>, agent_role: impl Into<String>) -> Self {
        Self::Agent {
            factory_id: factory_id.into(),
            agent_role: agent_role.into(),
            run_id: None,
        }
    }

    pub fn watcher(watcher_id: impl Into<String>) -> Self {
        Self::AutomatedWatcher {
            watcher_id: watcher_id.into(),
        }
    }

    pub fn operator(principal: impl Into<String>, surface: impl Into<String>) -> Self {
        Self::Operator {
            principal: principal.into(),
            surface: surface.into(),
        }
    }

    pub fn is_operator(&self) -> bool {
        matches!(self, Self::Operator { .. })
    }
}

/// Unified authorship/ownership marker shared across settings, contexts, profiles, goals, and schedules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AuthorshipOrigin {
    #[default]
    Operator,
    Agent,
    Builtin,
}

impl AuthorshipOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Operator => "operator",
            Self::Agent => "agent",
            Self::Builtin => "builtin",
        }
    }

    /// Returns `true` when an autonomous agent should NOT overwrite or delete this entity
    /// without explicit operator approval.
    pub fn is_protected_from_agent(self) -> bool {
        matches!(self, Self::Operator | Self::Builtin)
    }
}

/// Policy tier evaluated for a proposed setting transition (`before -> after`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutonomyTier {
    /// Safe/unbounded autonomous mutation (still durably audited).
    Tier0Free,
    /// Autonomous within numeric/step/direction bounds + cooldown + verification gates.
    Tier1Bounded,
    /// Requires a verified server-issued `ApprovalGrantDto` (or explicit operator action).
    Tier2ApprovalRequired,
    /// Strictly operator-only (agents may inspect & recommend, never mutate).
    Tier3OperatorOnly,
}

impl AutonomyTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tier0Free => "tier0_free",
            Self::Tier1Bounded => "tier1_bounded",
            Self::Tier2ApprovalRequired => "tier2_approval_required",
            Self::Tier3OperatorOnly => "tier3_operator_only",
        }
    }
}

/// Structured rationale, telemetry evidence, empirical proof, and optional server approval grant.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeEvidence {
    #[serde(default)]
    pub rationale: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry_evidence: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof_id: Option<String>,
    /// Server-verified single-use grant minted when the operator answers an escalation QuestionPrompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_grant_id: Option<String>,
}

/// Direction considered conservative/protective for a bounded numeric setting
/// (e.g., increasing a safety reserve or decreasing concurrency/burn speed).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProtectiveDirection {
    None,
    Increasing,
    Decreasing,
}

/// Declarative numeric bounds: hard clamp, Tier-1 autonomous band, max single-step delta,
/// and whether moving in a protective direction may bypass anti-oscillation cooldowns.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoundedNumeric<T> {
    pub hard_min: T,
    pub hard_max: T,
    pub auto_min: T,
    pub auto_max: T,
    pub max_step: T,
    pub protective_direction: ProtectiveDirection,
}

impl BoundedNumeric<f64> {
    pub fn clamp(self, value: f64) -> f64 {
        value.clamp(self.hard_min, self.hard_max)
    }

    pub fn is_protective_move(self, before: f64, after: f64) -> bool {
        match self.protective_direction {
            ProtectiveDirection::None => false,
            ProtectiveDirection::Increasing => after > before + f64::EPSILON,
            ProtectiveDirection::Decreasing => after + f64::EPSILON < before,
        }
    }

    pub fn check_tier1(self, field: &str, before: f64, after: f64) -> Result<bool, String> {
        if (after - before).abs() <= 1e-6 {
            return Ok(false);
        }
        if after < self.auto_min - 1e-6 || after > self.auto_max + 1e-6 {
            return Err(format!(
                "`{field}`={after:.2} exceeds Tier-1 autonomous band [{:.2}..={:.2}] (requires operator approval)",
                self.auto_min, self.auto_max
            ));
        }
        let delta = (after - before).abs();
        if delta > self.max_step + 1e-6 {
            return Err(format!(
                "`{field}` step {:.2} ({before:.2} -> {after:.2}) exceeds max autonomous step ±{:.2}",
                delta, self.max_step
            ));
        }
        Ok(self.is_protective_move(before, after))
    }
}

impl BoundedNumeric<u64> {
    pub fn clamp(self, value: u64) -> u64 {
        value.clamp(self.hard_min, self.hard_max)
    }

    pub fn is_protective_move(self, before: u64, after: u64) -> bool {
        match self.protective_direction {
            ProtectiveDirection::None => false,
            ProtectiveDirection::Increasing => after > before,
            ProtectiveDirection::Decreasing => after < before,
        }
    }

    pub fn check_tier1(self, field: &str, before: u64, after: u64) -> Result<bool, String> {
        if after == before {
            return Ok(false);
        }
        if after < self.auto_min || after > self.auto_max {
            return Err(format!(
                "`{field}`={after} exceeds Tier-1 autonomous band [{}..={}] (requires operator approval)",
                self.auto_min, self.auto_max
            ));
        }
        let delta = after.abs_diff(before);
        if delta > self.max_step {
            return Err(format!(
                "`{field}` step {delta} ({before} -> {after}) exceeds max autonomous step ±{}",
                self.max_step
            ));
        }
        Ok(self.is_protective_move(before, after))
    }
}

/// Durable audit record for any operator, agent, or watcher setting mutation.
/// Captures `before_json` and `after_json` to enable deterministic 1-click rollback.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingChangeRecordDto {
    pub change_id: String,
    pub address: SettingAddress,
    pub actor: SettingActor,
    pub tier: AutonomyTier,
    pub before_json: Value,
    pub after_json: Value,
    pub diff_summary: String,
    #[serde(default)]
    pub rationale: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry_evidence: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_grant_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reverted_by_change_id: Option<String>,
    pub changed_at: DateTime<Utc>,
}

/// Durable anti-oscillation cooldown marker stored independently of ring-buffered model logs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutonomyCooldownDto {
    pub namespace: String,
    pub scope_key: String,
    pub last_triggered_at: DateTime<Utc>,
    pub cooldown_until: DateTime<Utc>,
    #[serde(default)]
    pub reason: String,
}

impl AutonomyCooldownDto {
    pub fn is_active_at(&self, now: DateTime<Utc>) -> bool {
        now < self.cooldown_until
    }

    pub fn remaining_secs_at(&self, now: DateTime<Utc>) -> i64 {
        (self.cooldown_until - now).num_seconds().max(0)
    }
}

/// Server-minted, single-use, TTL-bound operator approval grant bound to a concrete setting patch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalGrantDto {
    pub grant_id: String,
    pub address: SettingAddress,
    pub patch_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_prompt_id: Option<String>,
    pub granted_by: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consumed_by_change_id: Option<String>,
}

impl ApprovalGrantDto {
    pub fn is_usable_at(&self, now: DateTime<Utc>) -> bool {
        self.consumed_by_change_id.is_none() && now < self.expires_at
    }
}

/// Compute a deterministic, key-order-independent fingerprint for a JSON patch value.
/// Used to bind server-issued `ApprovalGrantDto` tokens to the exact approved setting change.
pub fn canonical_patch_hash(value: &Value) -> String {
    let mut buf = String::new();
    write_canonical_json(value, &mut buf);
    // 128-bit double FNV-1a (two independent seeds) for zero-dependency collision resistance.
    let mut h1: u64 = 0xcbf29ce484222325;
    let mut h2: u64 = 0x84222325cbf29ce4;
    for byte in buf.as_bytes() {
        h1 ^= u64::from(*byte);
        h1 = h1.wrapping_mul(0x00000100000001B3);
        h2 ^= u64::from(*byte).wrapping_add(0x9e);
        h2 = h2.wrapping_mul(0x00000100000001B3);
    }
    format!("ph-{h1:016x}{h2:016x}")
}

fn write_canonical_json(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            out.push('{');
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            for (idx, k) in keys.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).unwrap_or_default());
                out.push(':');
                if let Some(v) = map.get(*k) {
                    write_canonical_json(v, out);
                }
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_canonical_json(item, out);
            }
            out.push(']');
        }
        other => {
            out.push_str(&serde_json::to_string(other).unwrap_or_default());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn canonical_patch_hash_is_order_independent_and_change_sensitive() {
        let a = json!({"b": 2, "a": {"y": true, "x": 1}});
        let b = json!({"a": {"x": 1, "y": true}, "b": 2});
        let c = json!({"a": {"x": 2, "y": true}, "b": 2});
        assert_eq!(canonical_patch_hash(&a), canonical_patch_hash(&b));
        assert_ne!(canonical_patch_hash(&a), canonical_patch_hash(&c));
    }

    #[test]
    fn bounded_numeric_enforces_band_step_and_protective_direction() {
        let ramp = BoundedNumeric {
            hard_min: 0.25_f64,
            hard_max: 2.0_f64,
            auto_min: 0.40_f64,
            auto_max: 1.60_f64,
            max_step: 0.35_f64,
            protective_direction: ProtectiveDirection::Decreasing,
        };
        assert_eq!(ramp.check_tier1("ramp", 1.0, 0.70), Ok(true));
        assert_eq!(ramp.check_tier1("ramp", 1.0, 1.30), Ok(false));
        assert!(ramp.check_tier1("ramp", 1.0, 0.50).is_err()); // step 0.50 > 0.35
        assert!(ramp.check_tier1("ramp", 1.5, 1.75).is_err()); // 1.75 > auto_max 1.60
    }
}
