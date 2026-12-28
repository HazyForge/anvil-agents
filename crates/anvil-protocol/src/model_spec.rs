//! Canonical model spec parsing, quota-pool attribution, intelligence-tier alignment,
//! reasoning-effort suffix splitting, and building slot constants.
//!
//! Single source of truth shared across `anvil-categorizer`, `anvil-workers`, `anvil-runtime`,
//! `anvil-projects`, `anvil-iso`, and UI catalogs — eliminating drifted pool mappers and
//! lightweight-vs-frontier contradictions.

use crate::goals::{ModelIntelligenceTier, infer_model_intelligence_tier};

/// Canonical control-plane building slots configurable in `BuildingModelRegistry`.
pub const CANONICAL_BUILDING_SLOTS: &[&str] = &[
    "categorizer",
    "outbound_composer",
    "lane_q",
    "lane_unsure",
    "system_ops",
    "goal_director",
    "quota_strategist",
    "efficiency_architect",
    "aside_advisor",
    "human_trier",
    "inbox_steward",
    "project_manager",
];

/// Canonical default model for the Codex harness.
pub const DEFAULT_CODEX_MODEL: &str = "gpt-6.3-astra";

/// Canonical default model for the Antigravity (`agy`) harness.
pub const DEFAULT_AGY_MODEL: &str = "gemini-4-neon-high";

/// Canonical monitored subscription quota pools tracked by the Quota Strategist rotation engine.
pub const CANONICAL_SUBSCRIPTION_QUOTA_POOLS: &[&str] = &[
    "google-ai-ultra",
    "anthropic-claude",
    "antigravity-3p",
    "openai-codex",
    "google-ai-ultra-external",
];

/// Normalize a user-supplied quota pool name or recognized alias into one of
/// [`CANONICAL_SUBSCRIPTION_QUOTA_POOLS`].
///
/// Returns `None` for unknown or misspelled pool names so callers validating
/// `revert_on_pool_reset` fail fast instead of storing a dead pool watcher.
pub fn normalize_subscription_quota_pool(raw: &str) -> Option<&'static str> {
    let norm = raw.trim().to_ascii_lowercase().replace(['_', ' '], "-");
    if norm.is_empty() {
        return None;
    }
    match norm.as_str() {
        "google-ai-ultra" | "google-ultra" | "gemini" | "agy" | "antigravity" => {
            Some("google-ai-ultra")
        }
        "google-ai-ultra-external"
        | "google-ultra-external"
        | "ultra-external"
        | "pi-external"
        | "pi" => Some("google-ai-ultra-external"),
        "antigravity-3p" | "agy-3p" | "antigravity3p" | "agy3p" => Some("antigravity-3p"),
        "openai-codex" | "codex" | "openai" | "chatgpt" | "chatgpt-codex" => Some("openai-codex"),
        "anthropic-claude" | "claude" | "claude-cli" | "anthropic" => Some("anthropic-claude"),
        _ => None,
    }
}

/// Validate and canonicalize an optional `revert_on_pool_reset` quota pool name.
/// `None` or blank strings resolve to `Ok(None)`; unknown/typo pool names return a descriptive error.
pub fn validate_revert_on_pool_reset(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    normalize_subscription_quota_pool(trimmed)
        .map(|canon| Some(canon.to_string()))
        .ok_or_else(|| {
            format!(
                "unknown revert_on_pool_reset quota pool '{trimmed}' (supported pools: {})",
                CANONICAL_SUBSCRIPTION_QUOTA_POOLS.join(", ")
            )
        })
}

/// Validate mutually exclusive temporary override request flags across all entry points
/// (PM tool, HTTP bridge, daemon wire, and Quota Strategist).
pub fn validate_temporary_override_request(
    temporary_ttl_mins: Option<u64>,
    clear_temporary_override: bool,
) -> Result<Option<u64>, String> {
    if clear_temporary_override && temporary_ttl_mins.is_some() {
        return Err(
            "conflicting builder policy request: cannot specify both `temporary_ttl_mins` and `clear_temporary_override=true`"
                .to_string(),
        );
    }
    match temporary_ttl_mins {
        Some(0) => Err("`temporary_ttl_mins` must be >= 1 minute".to_string()),
        other => Ok(other),
    }
}

/// Resolve the resulting `coding_min_tier` after applying an optional policy update
/// (`None` = unchanged, `Some(None)` = cleared, `Some(Some(tier))` = newly set).
pub fn resolve_effective_coding_min_tier(
    existing: Option<&str>,
    update: Option<Option<&str>>,
) -> Option<ModelIntelligenceTier> {
    match update {
        Some(None) => None,
        Some(Some(raw)) => ModelIntelligenceTier::parse_loose(raw),
        None => existing.and_then(ModelIntelligenceTier::parse_loose),
    }
}

/// Validate that `(harness, model)` satisfies an optional `coding_min_tier` floor.
/// Shared identically across install time (PM tool, HTTP bridge, daemon wire, Quota Strategist)
/// and dispatch time (`dispatch_to_builder`).
pub fn validate_coding_model_against_min_tier(
    project_id: &str,
    harness: &str,
    model: &str,
    floor_tier: Option<ModelIntelligenceTier>,
) -> Result<(), String> {
    let Some(floor) = floor_tier else {
        return Ok(());
    };
    let candidate_spec = format!("{harness}/{model}");
    let candidate_tier = infer_model_intelligence_tier(&candidate_spec);
    if !candidate_tier.satisfies(floor) {
        return Err(format!(
            "CODING TIER FLOOR VIOLATION: project `{project_id}` requires read-write coding models >= `{}` — refusing `{candidate_spec}` (inferred tier `{}`; pass `access=\"read_only\"` for research/review leases).",
            floor.as_str(),
            candidate_tier.as_str()
        ));
    }
    Ok(())
}

/// Returns `true` when `token` is a recognized reasoning/thinking effort suffix.
pub fn is_valid_reasoning_effort(token: &str) -> bool {
    matches!(
        token.trim().to_ascii_lowercase().as_str(),
        "none"
            | "minimal"
            | "low"
            | "medium"
            | "high"
            | "xhigh"
            | "max"
            | "ultra"
            | "persistent"
    )
}

/// Split an optional reasoning-effort suffix (`:none`, `:minimal`, `:low`, `:medium`, `:high`,
/// `:xhigh`, `:max`, `:ultra`, `:persistent`) from a model identifier
/// (e.g. `"gpt-6.3-astra:xhigh"` -> `("gpt-6.3-astra", Some("xhigh"))`).
pub fn split_model_and_effort_spec(raw: &str) -> (String, Option<String>) {
    let trimmed = raw.trim();
    if let Some((base, suffix)) = trimmed.rsplit_once(':') {
        let s = suffix.trim().to_ascii_lowercase();
        if is_valid_reasoning_effort(&s) && !base.trim().is_empty() {
            return (base.trim().to_string(), Some(s));
        }
    }
    (trimmed.to_string(), None)
}

/// Normalize a building slot key (preserving `project_manager:<project_id>` per-project overrides).
pub fn normalize_building_slot(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(pid) = lower
        .strip_prefix("project_manager:")
        .or_else(|| lower.strip_prefix("pm:"))
    {
        let pid_clean = trimmed[trimmed.len() - pid.len()..].trim();
        if pid_clean.is_empty() {
            return Some("project_manager".to_string());
        }
        return Some(format!("project_manager:{pid_clean}"));
    }
    let canonical = match lower.as_str() {
        "categorizer" | "belt" | "router" | "machine_categorizer" => "categorizer",
        "outbound_composer" | "outbound_bus" | "outbound" | "composer" => "outbound_composer",
        "lane_q" | "general_q" | "lane_q_ai" | "q" => "lane_q",
        "lane_unsure" | "lookback" | "unsure" | "lane_unsure_ai" => "lane_unsure",
        "system_ops" | "lane_ops" | "lane_ops_ai" | "ops" => "system_ops",
        "goal_director" | "goals" | "lane_goals" | "goal_director_ai" => "goal_director",
        "quota_strategist"
        | "quota"
        | "quota-strategist"
        | "quota_tuner"
        | "quota_optimizer"
        | "lane_quota" => "quota_strategist",
        "efficiency_architect"
        | "efficiency"
        | "efficiency-architect"
        | "perf"
        | "performance"
        | "self_improver"
        | "lane_efficiency" => "efficiency_architect",
        "aside_advisor"
        | "aside"
        | "chat_aside"
        | "aside-advisor"
        | "advisor"
        | "discuss_advisor" => "aside_advisor",
        "human_trier" | "trier" | "human-trier" | "lane_trier" | "human_trier_ai" => "human_trier",
        "inbox_steward" | "inbox" | "steward" | "inbox-steward" | "inbox_curator" => {
            "inbox_steward"
        }
        "project_manager" | "pm" => "project_manager",
        _ => return None,
    };
    Some(canonical.to_string())
}

/// Returns `true` when `agy/<model>` routes to Antigravity's 3P pool (Claude / GPT / Astra)
/// rather than Antigravity's first-party Google AI Ultra Gemini pool.
pub fn is_antigravity_3p_model(model_lower: &str) -> bool {
    model_lower.contains("claude")
        || model_lower.contains("opus")
        || model_lower.contains("sonnet")
        || model_lower.contains("haiku")
        || model_lower.contains("gpt-")
        || model_lower.contains("astra")
}

/// Map any control-plane or builder model spec to its canonical subscription / API quota pool.
///
/// Explicitly distinguishes API-key pools (`openai-api`, `anthropic-api`, `google-gemini-api`,
/// `typesafe-jev`) from subscription CLI pools (`openai-codex`, `anthropic-claude`,
/// `google-ai-ultra`, `google-ai-ultra-external`, `antigravity-3p`) and `local-llm`.
pub fn quota_pool_for_model_spec(raw_spec: &str) -> Option<&'static str> {
    let lower = raw_spec.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    if lower.starts_with("pi/") || lower.starts_with("google-ai-ultra/") {
        if lower.contains("openai-codex") {
            return Some("openai-codex");
        }
        if lower.contains("anthropic") || lower.contains("claude") {
            return Some("anthropic-claude");
        }
        return Some("google-ai-ultra-external");
    }
    if lower.starts_with("agy/") {
        if is_antigravity_3p_model(&lower) {
            return Some("antigravity-3p");
        }
        return Some("google-ai-ultra");
    }
    if lower.starts_with("claude-cli/") || lower.starts_with("claude/") {
        return Some("anthropic-claude");
    }
    if lower.starts_with("codex/") || lower.starts_with("master/") {
        return Some("openai-codex");
    }
    if lower.starts_with("openai/")
        || lower.starts_with("openai-decisions/")
        || lower == "openai-decisions"
        || lower.starts_with("decisions/gpt-")
    {
        return Some("openai-api");
    }
    if lower.starts_with("anthropic/") {
        return Some("anthropic-api");
    }
    if lower.starts_with("gemini/")
        || lower.starts_with("decisions/")
        || lower.starts_with("gemini-decision")
    {
        return Some("google-gemini-api");
    }
    if lower.starts_with("jev/")
        || lower.starts_with("typesafe/")
        || lower.starts_with("jev-")
    {
        return Some("typesafe-jev");
    }
    if lower.starts_with("local/") || lower.starts_with("ollama/") {
        return Some("local-llm");
    }
    // Bare model identifiers (without provider prefix)
    if lower.starts_with("gpt-")
        || lower.contains("gpt-")
        || lower.contains("codex")
        || lower.contains("sol")
        || lower.contains("astra")
        || lower.contains("luna")
        || lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
    {
        return Some("openai-codex");
    }
    if lower.starts_with("claude-")
        || lower.contains("claude")
        || lower.contains("opus")
        || lower.contains("sonnet")
        || lower.contains("haiku")
    {
        return Some("anthropic-claude");
    }
    if lower.starts_with("gemini-")
        || lower.contains("gemini")
        || lower.contains("google-ai")
        || lower.contains("google/")
        || lower.contains("neon")
        || lower.contains("carbon")
        || lower.contains("hydrogen")
    {
        return Some("google-ai-ultra");
    }
    None
}

/// Map an Agent Hall or project builder `(harness, model)` pair to its canonical quota pool.
/// Also accepts `<harness>:<model>` badge format when `harness` is empty.
pub fn quota_pool_for_harness_and_model(harness: &str, model: Option<&str>) -> Option<&'static str> {
    let raw_h = harness.trim().to_ascii_lowercase();
    let raw_m = model.unwrap_or("").trim().to_ascii_lowercase();
    let (h, m_lower) = if raw_h.is_empty()
        && let Some((prefix, rest)) = raw_m.split_once(':')
        && matches!(prefix, "agy" | "pi" | "claude" | "codex" | "master")
        && !rest.trim().is_empty()
    {
        (prefix.to_string(), rest.trim().to_string())
    } else {
        (raw_h, raw_m)
    };

    // Explicit provider-prefixed control-plane specs take precedence when not already scoped to
    // the `pi` harness (where `anthropic/<model>` denotes Pi's Anthropic OAuth/subscription provider).
    if h != "pi"
        && (matches!(
            m_lower.split('/').next().unwrap_or(""),
            "decisions"
                | "openai-decisions"
                | "jev"
                | "typesafe"
                | "local"
                | "ollama"
                | "pi"
                | "google-ai-ultra"
                | "agy"
                | "claude-cli"
                | "anthropic"
                | "gemini"
                | "codex"
                | "openai"
        ) || m_lower.contains("gemini-decision"))
    {
        return quota_pool_for_model_spec(&m_lower);
    }

    match h.as_str() {
        "pi" => {
            if m_lower.contains("openai-codex")
                || ((m_lower.contains("gpt") || m_lower.contains("astra") || m_lower.contains("sol"))
                    && !m_lower.starts_with("google-ai-ultra/"))
            {
                Some("openai-codex")
            } else if m_lower.contains("anthropic")
                || m_lower.contains("claude")
                || m_lower.contains("opus")
                || m_lower.contains("sonnet")
                || m_lower.contains("haiku")
            {
                Some("anthropic-claude")
            } else {
                Some("google-ai-ultra-external")
            }
        }
        "agy" | "antigravity" => {
            if is_antigravity_3p_model(&m_lower) {
                Some("antigravity-3p")
            } else {
                Some("google-ai-ultra")
            }
        }
        "claude" | "claude-cli" => Some("anthropic-claude"),
        "codex" => Some("openai-codex"),
        "master" => {
            if !m_lower.is_empty() {
                quota_pool_for_model_spec(&m_lower).or(Some("openai-codex"))
            } else {
                Some("openai-codex")
            }
        }
        "openai" | "openai-decisions" => Some("openai-api"),
        "anthropic" => Some("anthropic-api"),
        "decisions" => {
            if m_lower.starts_with("gpt-") {
                Some("openai-api")
            } else {
                Some("google-gemini-api")
            }
        }
        "gemini" => Some("google-gemini-api"),
        "jev" | "typesafe" => Some("typesafe-jev"),
        "local" | "ollama" => Some("local-llm"),
        _ => {
            if m_lower.is_empty() {
                None
            } else {
                quota_pool_for_model_spec(&m_lower)
            }
        }
    }
}

/// Returns `true` when `model_spec` is a lightweight / fast / System-One model whose
/// cross-provider fallback tiers should also prefer fast/economical models rather than
/// frontier reasoning models.
///
/// Strictly aligned with [`infer_model_intelligence_tier`]: `FrontierHigh` (including
/// `claude-cli/sonnet`, `gpt-6.3-astra`, `gemini-4-neon`) and `FrontierXhigh` (`opus`,
/// `:xhigh`, `:max`) NEVER classify as lightweight.
pub fn is_lightweight_model_spec(spec: &str) -> bool {
    let tier = infer_model_intelligence_tier(spec);
    match tier {
        ModelIntelligenceTier::SystemOne | ModelIntelligenceTier::FastRouter => true,
        ModelIntelligenceTier::FrontierHigh | ModelIntelligenceTier::FrontierXhigh => false,
        ModelIntelligenceTier::Balanced => {
            let lower = spec.trim().to_ascii_lowercase();
            lower.contains("hydrogen") || lower.contains("flash")
        }
    }
}

/// Preserve provider prefix (`openai/` vs `codex/`) when a wire response returns a bare model ID
/// (e.g. `display_model = "openai/gpt-6.3-astra"`, wire `"gpt-6.3-astra"` -> `"openai/gpt-6.3-astra"`),
/// preventing `OPENAI_API_KEY` calls from being misattributed to the `"openai-codex"` subscription pool.
pub fn qualify_response_model(display_model: &str, wire_model: Option<&str>) -> String {
    let display = display_model.trim();
    let Some(wire) = wire_model.map(str::trim).filter(|s| !s.is_empty()) else {
        return display.to_string();
    };
    if wire.contains('/') {
        return wire.to_string();
    }
    if let Some((prefix, _)) = display.split_once('/') {
        let p = prefix.trim();
        if !p.is_empty() {
            return format!("{p}/{wire}");
        }
    }
    wire.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quota_pool_distinguishes_api_key_from_subscription_pools() {
        assert_eq!(quota_pool_for_model_spec("openai/gpt-6.3-astra"), Some("openai-api"));
        assert_eq!(quota_pool_for_model_spec("codex/gpt-6.3-astra"), Some("openai-codex"));
        assert_eq!(quota_pool_for_model_spec("anthropic/claude-sonnet-5-5"), Some("anthropic-api"));
        assert_eq!(quota_pool_for_model_spec("claude-cli/sonnet"), Some("anthropic-claude"));
        assert_eq!(quota_pool_for_model_spec("decisions/gemini-decision-2"), Some("google-gemini-api"));
        assert_eq!(quota_pool_for_model_spec("openai-decisions/gpt-6-luna"), Some("openai-api"));
        assert_eq!(quota_pool_for_model_spec("decisions/gpt-6-luna"), Some("openai-api"));
        assert_eq!(quota_pool_for_model_spec("jev/jev-latest"), Some("typesafe-jev"));
        assert_eq!(quota_pool_for_model_spec("local/qwen2.5:7b"), Some("local-llm"));
    }

    #[test]
    fn antigravity_3p_includes_haiku_and_astra() {
        assert_eq!(quota_pool_for_model_spec("agy/claude-haiku-5-5"), Some("antigravity-3p"));
        assert_eq!(quota_pool_for_model_spec("agy/gpt-6.3-astra"), Some("antigravity-3p"));
        assert_eq!(quota_pool_for_model_spec("agy/gemini-4-neon-xhigh"), Some("google-ai-ultra"));
        assert_eq!(
            quota_pool_for_harness_and_model("agy", Some("claude-haiku-5-5")),
            Some("antigravity-3p")
        );
        assert_eq!(
            quota_pool_for_harness_and_model("pi", Some("anthropic/claude-sonnet-5-5")),
            Some("anthropic-claude")
        );
    }

    #[test]
    fn lightweight_matches_intelligence_tier_without_contradiction() {
        // FrontierHigh models like claude-cli/sonnet MUST NOT be treated as lightweight.
        assert!(!is_lightweight_model_spec("claude-cli/sonnet"));
        assert!(!is_lightweight_model_spec("claude-cli/opus"));
        assert!(!is_lightweight_model_spec("codex/gpt-6.3-astra:xhigh"));
        assert!(!is_lightweight_model_spec("agy/gemini-4-neon-high"));

        // SystemOne, FastRouter, and Hydrogen/Flash fast models ARE lightweight.
        assert!(is_lightweight_model_spec("decisions/gemini-decision-2"));
        assert!(is_lightweight_model_spec("openai-decisions/gpt-6-luna"));
        assert!(is_lightweight_model_spec("decisions/gpt-6-luna"));
        assert!(is_lightweight_model_spec("jev/jev-latest"));
        assert!(is_lightweight_model_spec("local/qwen2.5:3b"));
        assert!(is_lightweight_model_spec("agy/gemini-4-hydrogen-medium"));
        assert!(is_lightweight_model_spec("codex/gpt-6-luna"));
        assert!(is_lightweight_model_spec("agy/claude-sonnet-5-5-low"));
    }

    #[test]
    fn split_effort_supports_all_canonical_levels() {
        assert_eq!(
            split_model_and_effort_spec("codex/gpt-6.3-astra:xhigh"),
            ("codex/gpt-6.3-astra".into(), Some("xhigh".into()))
        );
        assert_eq!(
            split_model_and_effort_spec("agy/gemini-4-neon:ultra"),
            ("agy/gemini-4-neon".into(), Some("ultra".into()))
        );
        assert_eq!(
            split_model_and_effort_spec("codex/gpt-6.3-astra:persistent"),
            ("codex/gpt-6.3-astra".into(), Some("persistent".into()))
        );
        // Ollama tag `:7b` is NOT a reasoning effort suffix.
        assert_eq!(
            split_model_and_effort_spec("local/qwen2.5:7b"),
            ("local/qwen2.5:7b".into(), None)
        );
    }

    #[test]
    fn qualify_response_model_preserves_openai_api_prefix() {
        assert_eq!(
            qualify_response_model("openai/gpt-6.3-astra", Some("gpt-6.3-astra-2026-10")),
            "openai/gpt-6.3-astra-2026-10"
        );
        assert_eq!(
            qualify_response_model("codex/gpt-6.3-astra", Some("gpt-6.3-astra")),
            "codex/gpt-6.3-astra"
        );
        assert_eq!(
            quota_pool_for_model_spec(&qualify_response_model(
                "openai/gpt-6.3-astra",
                Some("gpt-6.3-astra-2026-10")
            )),
            Some("openai-api")
        );
    }

    #[test]
    fn normalize_building_slot_preserves_project_manager_scope() {
        assert_eq!(normalize_building_slot("router").as_deref(), Some("categorizer"));
        assert_eq!(normalize_building_slot("pm:world-economy").as_deref(), Some("project_manager:world-economy"));
        assert_eq!(normalize_building_slot("outbound_bus").as_deref(), Some("outbound_composer"));
        assert_eq!(normalize_building_slot("unknown_slot"), None);
    }

    #[test]
    fn revert_on_pool_reset_normalizes_valid_pools_and_rejects_typos() {
        assert_eq!(
            validate_revert_on_pool_reset(Some("google-ai-ultra")).unwrap(),
            Some("google-ai-ultra".to_string())
        );
        assert_eq!(
            validate_revert_on_pool_reset(Some("  OPENAI_CODEX ")).unwrap(),
            Some("openai-codex".to_string())
        );
        assert_eq!(
            validate_revert_on_pool_reset(Some("codex")).unwrap(),
            Some("openai-codex".to_string())
        );
        assert_eq!(
            validate_revert_on_pool_reset(Some("agy-3p")).unwrap(),
            Some("antigravity-3p".to_string())
        );
        assert_eq!(
            validate_revert_on_pool_reset(Some("claude")).unwrap(),
            Some("anthropic-claude".to_string())
        );
        assert_eq!(
            validate_revert_on_pool_reset(Some("pi")).unwrap(),
            Some("google-ai-ultra-external".to_string())
        );
        assert_eq!(validate_revert_on_pool_reset(Some("   ")).unwrap(), None);
        assert_eq!(validate_revert_on_pool_reset(None).unwrap(), None);

        let err = validate_revert_on_pool_reset(Some("google-ai-ultr")).unwrap_err();
        assert!(err.contains("unknown revert_on_pool_reset"), "got: {err}");
        assert!(err.contains("google-ai-ultra"), "got: {err}");
    }

    #[test]
    fn temporary_override_request_and_coding_floor_validation() {
        assert_eq!(validate_temporary_override_request(None, false), Ok(None));
        assert_eq!(validate_temporary_override_request(None, true), Ok(None));
        assert_eq!(
            validate_temporary_override_request(Some(60), false),
            Ok(Some(60))
        );
        assert!(validate_temporary_override_request(Some(60), true).is_err());
        assert!(validate_temporary_override_request(Some(0), true).is_err());
        assert!(validate_temporary_override_request(Some(0), false).is_err());

        // Clearing floor (`Some(None)`) MUST NOT fall back to the old floor.
        assert_eq!(
            resolve_effective_coding_min_tier(Some("frontier_xhigh"), Some(None)),
            None
        );
        assert_eq!(
            resolve_effective_coding_min_tier(Some("frontier_xhigh"), None),
            Some(ModelIntelligenceTier::FrontierXhigh)
        );
        assert_eq!(
            resolve_effective_coding_min_tier(None, Some(Some("frontier_high"))),
            Some(ModelIntelligenceTier::FrontierHigh)
        );

        assert!(validate_coding_model_against_min_tier(
            "demo",
            "codex",
            "gpt-6.3-astra:xhigh",
            Some(ModelIntelligenceTier::FrontierXhigh),
        )
        .is_ok());
        assert!(validate_coding_model_against_min_tier(
            "demo",
            "pi",
            "google-ai-ultra/gemini-3.5-flash-lite",
            Some(ModelIntelligenceTier::FrontierXhigh),
        )
        .is_err());
    }
}
