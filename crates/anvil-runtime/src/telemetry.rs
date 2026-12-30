//! Read-only subscription quota & cluster node resource telemetry.
//!
//! Strictly observational and secret-safe:
//! - Reads live remaining quota percentages and reset windows across configured AI subscriptions:
//!   * `google-ai-ultra` (Antigravity Gemini Models via `agy usage --json`)
//!   * `antigravity-3p` (Antigravity Claude & GPT Models via `agy usage --json`, plus any additional
//!     Antigravity quota groups dynamically reported by `agy usage --json`)
//!   * `google-ai-ultra-external` (Google AI Ultra External Harnesses monthly pool via Pi / OpenCode OAuth)
//!   * `openai-codex` (ChatGPT / Codex subscription via WHAM usage API)
//!   * `anthropic-claude` (Anthropic Claude subscription via OAuth usage API with 429 cooldown caching)
//! - Samples live CPU %, load average, RAM, swap, disk usage, and active builder counts.
//! - NEVER leaks OAuth access/refresh tokens in responses or logs, and NEVER applies automatic
//!   downgrades or hidden throttling.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use anvil_protocol::{
    ClusterResourcesSnapshot, NodeResourceSnapshot, QuotaWindowDto, SubscriptionQuotaDto,
    SubscriptionQuotasSnapshot, TelemetryThresholdBreach, TelemetryWatchConfig,
};
use chrono::{DateTime, Utc};
use serde_json::Value;

const HTTP_TIMEOUT: Duration = Duration::from_secs(6);
const CLI_TIMEOUT: Duration = Duration::from_secs(6);
/// Minimum interval between live Anthropic OAuth `/api/oauth/usage` HTTP requests so repeated
/// Studio / Goal Director / Doctor refreshes never trigger HTTP 429 storms.
const ANTHROPIC_LIVE_POLL_MIN_INTERVAL: Duration = Duration::from_secs(180);
/// Default cooldown when Anthropic returns HTTP 429 without a `Retry-After` header.
const ANTHROPIC_429_DEFAULT_COOLDOWN: Duration = Duration::from_secs(300);
/// Maximum age of a cached Anthropic `"ok"` snapshot served during a transient HTTP 429 cooldown.
const ANTHROPIC_STALE_OK_MAX_AGE: Duration = Duration::from_secs(4 * 3600);

#[derive(Default)]
struct AnthropicQuotaCache {
    last_ok: Option<(Instant, SubscriptionQuotaDto)>,
    cooldown_until: Option<Instant>,
}

fn anthropic_quota_cache() -> &'static tokio::sync::Mutex<AnthropicQuotaCache> {
    static CACHE: OnceLock<tokio::sync::Mutex<AnthropicQuotaCache>> = OnceLock::new();
    CACHE.get_or_init(|| tokio::sync::Mutex::new(AnthropicQuotaCache::default()))
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn clamp_pct(v: f64) -> f64 {
    round1(v.clamp(0.0, 100.0))
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn reset_after_from_iso(resets_at: Option<&str>, now: DateTime<Utc>) -> Option<u64> {
    let raw = resets_at?.trim();
    if raw.is_empty() {
        return None;
    }
    let dt = DateTime::parse_from_rfc3339(raw).ok()?.with_timezone(&Utc);
    let diff = dt.signed_duration_since(now).num_seconds();
    Some(diff.max(0) as u64)
}

fn format_window_seconds(secs: u64) -> (String, String) {
    if secs >= 6 * 86_400 && secs <= 8 * 86_400 {
        ("weekly".to_string(), "7-Day Limit".to_string())
    } else if secs >= 4 * 3600 && secs <= 6 * 3600 {
        ("5h".to_string(), "5-Hour Limit".to_string())
    } else if secs >= 86_400 {
        let days = secs / 86_400;
        (format!("{days}d"), format!("{days}-Day Limit"))
    } else if secs >= 3600 {
        let hours = secs / 3600;
        (format!("{hours}h"), format!("{hours}-Hour Limit"))
    } else {
        let mins = (secs / 60).max(1);
        (format!("{mins}m"), format!("{mins}-Min Limit"))
    }
}

/// Probe all configured AI subscriptions locally on this node in parallel.
pub async fn probe_local_subscription_quotas(source_node: &str) -> Vec<SubscriptionQuotaDto> {
    let http = match reqwest::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .connect_timeout(Duration::from_secs(4))
        .build()
    {
        Ok(c) => c,
        Err(err) => {
            let now = Utc::now().to_rfc3339();
            return vec![SubscriptionQuotaDto {
                provider: "telemetry".to_string(),
                display_name: "Telemetry HTTP Client".to_string(),
                harnesses: Vec::new(),
                plan: None,
                account: None,
                source_node: source_node.to_string(),
                status: "error".to_string(),
                windows: Vec::new(),
                credits_balance: None,
                model_availability: BTreeMap::new(),
                pool_note: None,
                error: Some(format!("failed to initialize HTTP client: {err}")),
                fetched_at: now,
            }];
        }
    };

    let (antigravity_pools, ultra_external, codex, claude) = tokio::join!(
        probe_antigravity_quotas(source_node),
        probe_google_ai_ultra_external_quota(source_node),
        probe_openai_codex_quota(&http, source_node),
        probe_anthropic_claude_quota(&http, source_node),
    );
    let mut out = antigravity_pools;
    // Only emit the dedicated external-harness pool card when not already reported natively by
    // `agy usage --json` under an identical provider key.
    if !out
        .iter()
        .any(|s| s.provider == ultra_external.provider && s.status == "ok")
    {
        out.push(ultra_external);
    }
    out.push(codex);
    out.push(claude);
    let now = Utc::now();
    apply_local_exhaustion_latches_to_subscriptions(&mut out, now);
    out
}

/// Overlay active local `HardQuota` and `AuthError` latches onto a subscription quota snapshot so
/// telemetry, Studio UI, and Quota Strategist immediately reflect live 429 exhaustion and OAuth /
/// login failures (even when cached or merged with a peer whose file-only probe still says `"ok"`).
pub(crate) fn apply_local_exhaustion_latches_to_subscriptions(
    subs: &mut [SubscriptionQuotaDto],
    now: DateTime<Utc>,
) {
    apply_local_exhaustion_latches_to_subscriptions_for_data_dir(subs, now, None);
}

pub(crate) fn provider_quota_exhausted_for_data_dir(
    pool: &str,
    data_dir: Option<&std::path::Path>,
    now: DateTime<Utc>,
) -> Option<anvil_cli_runtime::ProviderExhaustionRecord> {
    let default_path = anvil_cli_runtime::default_provider_exhaustion_path();
    let explicit_env = std::env::var("ANVIL_PROVIDER_EXHAUSTION_FILE")
        .ok()
        .is_some_and(|v| !v.trim().is_empty());
    let isolated_path = if explicit_env {
        None
    } else {
        data_dir
            .map(|d| d.join("provider-exhaustion.json"))
            .filter(|p| default_path.as_deref() != Some(p.as_path()))
    };
    match isolated_path.as_deref() {
        Some(path) => anvil_cli_runtime::get_provider_quota_exhausted_at(
            Some(path),
            pool,
            now.timestamp().max(0) as u64,
        ),
        None => anvil_categorizer::get_provider_quota_exhausted(pool),
    }
}

pub(crate) fn apply_local_exhaustion_latches_to_subscriptions_for_data_dir(
    subs: &mut [SubscriptionQuotaDto],
    now: DateTime<Utc>,
    data_dir: Option<&std::path::Path>,
) {
    for sub in subs {
        let Some(rec) = provider_quota_exhausted_for_data_dir(&sub.provider, data_dir, now) else {
            continue;
        };
        match rec.severity {
            anvil_categorizer::ExhaustionSeverity::HardQuota if sub.status == "ok" => {
                apply_observed_exhaustion_to_subscription(sub, &rec, now);
            }
            anvil_categorizer::ExhaustionSeverity::AuthError if sub.status != "unconfigured" => {
                apply_observed_auth_error_to_subscription(sub, &rec, now);
            }
            _ => {}
        }
    }
}

/// Overlay an observed authentication/OAuth/login failure onto a subscription quota card so
/// telemetry, Studio UI, dispatch gates, and Quota Strategist immediately treat the pool as
/// unavailable and evacuate stranded slots until re-login succeeds.
pub(crate) fn apply_observed_auth_error_to_subscription(
    sub: &mut SubscriptionQuotaDto,
    rec: &anvil_categorizer::ProviderExhaustionRecord,
    now: DateTime<Utc>,
) {
    let now_secs = now.timestamp().max(0) as u64;
    let cooldown_mins = (rec.remaining_cooldown_secs_at(now_secs) / 60).max(1);
    let note = format!(
        "AUTH ERROR (re-login required; auto-clears on login or after ~{cooldown_mins}m): {}",
        rec.reason
    );
    sub.status = "error".to_string();
    for w in &mut sub.windows {
        w.metered = false;
        w.note = Some(note.clone());
    }
    for available in sub.model_availability.values_mut() {
        *available = false;
    }
    sub.error = Some(format!("Authentication required: {}", rec.reason));
    sub.pool_note = Some(note);
}

/// Overlay a hard-quota 429 observation (e.g. Google AI Ultra external monthly allowance cap) onto
/// a subscription quota card so telemetry, pacing insights, Studio UI, and dispatch gates accurately
/// see `0.0% remaining` instead of stale/unmetered `100.0%`.
pub(crate) fn apply_observed_exhaustion_to_subscription(
    sub: &mut SubscriptionQuotaDto,
    rec: &anvil_categorizer::ProviderExhaustionRecord,
    now: DateTime<Utc>,
) {
    let now_secs = now.timestamp().max(0) as u64;
    let cooldown_mins = (rec.remaining_cooldown_secs_at(now_secs) / 60).max(1);
    let note_prefix = format!(
        "EXHAUSTED (HTTP 429 observed; re-probe cooldown ~{cooldown_mins}m): {}",
        rec.reason
    );
    let single_window = sub.windows.len() == 1;
    for w in &mut sub.windows {
        if !w.is_short_burst_window() || single_window {
            w.metered = true;
            w.remaining_percent = 0.0;
            w.used_percent = 100.0;
            w.note = Some(note_prefix.clone());
        }
    }
    for available in sub.model_availability.values_mut() {
        *available = false;
    }
    sub.error = Some(format!("HTTP 429 observed: {}", rec.reason));
    sub.pool_note = Some(note_prefix);
}

fn provider_sort_rank(provider: &str) -> u8 {
    match provider {
        "google-ai-ultra" => 0,
        "antigravity-3p" => 1,
        "google-ai-ultra-external" => 2,
        "openai-codex" => 3,
        "anthropic-claude" => 4,
        p if p.starts_with("antigravity-") => 5,
        _ => 10,
    }
}

fn status_rank(status: &str) -> u8 {
    match status {
        "ok" => 3,
        "error" => 2,
        "unconfigured" => 1,
        _ => 0,
    }
}

/// Merge subscription quota results collected across local + online peer nodes.
///
/// Prefers `"ok"` over `"error"` over `"unconfigured"`, deduplicating identical
/// `(provider, account)` pairs while preserving distinct signed-in accounts if multiple exist.
pub fn merge_cluster_subscription_quotas(raw: Vec<SubscriptionQuotaDto>) -> Vec<SubscriptionQuotaDto> {
    let mut by_provider: BTreeMap<String, Vec<SubscriptionQuotaDto>> = BTreeMap::new();
    for item in raw {
        by_provider
            .entry(item.provider.clone())
            .or_default()
            .push(item);
    }

    let mut out = Vec::new();
    for (_provider, entries) in by_provider {
        let has_ok = entries.iter().any(|e| e.status == "ok");
        if has_ok {
            // Keep one entry per distinct normalized account among `"ok"` entries.
            let mut by_account: HashMap<String, SubscriptionQuotaDto> = HashMap::new();
            for entry in entries.into_iter().filter(|e| e.status == "ok") {
                let acct_key = entry
                    .account
                    .as_deref()
                    .map(|a| a.trim().to_ascii_lowercase())
                    .unwrap_or_default();
                let replace = match by_account.get(&acct_key) {
                    None => true,
                    Some(prev) => {
                        let entry_metered = entry.windows.iter().any(|w| w.metered);
                        let prev_metered = prev.windows.iter().any(|w| w.metered);
                        let entry_min_rem = entry
                            .windows
                            .iter()
                            .map(|w| w.remaining_percent)
                            .fold(f64::INFINITY, f64::min);
                        let prev_min_rem = prev
                            .windows
                            .iter()
                            .map(|w| w.remaining_percent)
                            .fold(f64::INFINITY, f64::min);
                        let entry_exhausted =
                            entry_metered && entry_min_rem <= 0.1 && entry.error.is_some();
                        let prev_exhausted =
                            prev_metered && prev_min_rem <= 0.1 && prev.error.is_some();
                        if entry_exhausted != prev_exhausted {
                            entry_exhausted
                        } else if entry_metered != prev_metered {
                            entry_metered
                        } else if entry.windows.len() != prev.windows.len() {
                            entry.windows.len() > prev.windows.len()
                        } else {
                            entry_min_rem < prev_min_rem
                        }
                    }
                };
                if replace {
                    by_account.insert(acct_key, entry);
                }
            }
            let mut merged: Vec<SubscriptionQuotaDto> = by_account.into_values().collect();
            merged.sort_by(|a, b| a.account.cmp(&b.account));
            out.extend(merged);
        } else if let Some(best) = entries
            .into_iter()
            .max_by_key(|e| (status_rank(&e.status), e.windows.len()))
        {
            out.push(best);
        }
    }

    out.sort_by(|a, b| {
        provider_sort_rank(&a.provider)
            .cmp(&provider_sort_rank(&b.provider))
            .then_with(|| a.provider.cmp(&b.provider))
            .then_with(|| a.account.cmp(&b.account))
    });
    out
}

fn find_agy_binary() -> Option<PathBuf> {
    anvil_cli_runtime::resolve_cli_binary("ANVIL_AGY_BIN", "agy")
}

fn slugify_group_name(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "extra".to_string()
    } else {
        trimmed
    }
}

/// Extract model identifiers from an Antigravity group description such as
/// `"Models within this group: Claude Opus 5.5, Claude Sonnet 5.5"` into canonical availability keys.
fn parse_agy_group_models(description: Option<&str>) -> BTreeMap<String, bool> {
    let mut out = BTreeMap::new();
    let Some(desc) = description.map(str::trim).filter(|s| !s.is_empty()) else {
        return out;
    };
    let list_part = desc
        .split_once(':')
        .map(|(_, rhs)| rhs)
        .unwrap_or(desc)
        .trim();
    for raw_item in list_part.split(',') {
        let item = raw_item.trim().trim_end_matches('.');
        if item.is_empty() {
            continue;
        }
        let lower = item.to_ascii_lowercase();
        let slug = match lower.as_str() {
            "gemini 4 neon" => "gemini-4-neon".to_string(),
            "gemini 4 carbon" => "gemini-4-carbon".to_string(),
            "gemini 4 hydrogen" => "gemini-4-hydrogen".to_string(),
            "orchestrator (neon)" => "gemini-pro-orchestrator-neon".to_string(),
            "orchestrator (carbon)" => "gemini-pro-orchestrator".to_string(),
            "orchestrator (argon)" => "gemini-pro-orchestrator-argon".to_string(),
            "claude opus 5.6" => "claude-opus-5-6".to_string(),
            "claude opus 5.5" => "claude-opus-5-5".to_string(),
            "claude sonnet 5.5" => "claude-sonnet-5-5".to_string(),
            _ => slugify_group_name(item),
        };
        if !slug.is_empty() {
            out.insert(slug, true);
        }
    }
    out
}

fn classify_agy_group(
    group_name: &str,
    bucket_ids: &[String],
) -> (String, String, Vec<String>, Option<String>) {
    let lower = group_name.to_ascii_lowercase();
    let has_gemini_id = bucket_ids
        .iter()
        .any(|id| id.to_ascii_lowercase().starts_with("gemini"));
    let has_3p_id = bucket_ids
        .iter()
        .any(|id| id.to_ascii_lowercase().starts_with("3p"));
    let has_ext_id = bucket_ids.iter().any(|id| {
        let l = id.to_ascii_lowercase();
        l.contains("external") || l.contains("harness") || l.contains("third-party-app")
    });

    if has_gemini_id || (lower.contains("gemini") && !lower.contains("external")) {
        (
            "google-ai-ultra".to_string(),
            "Antigravity · Gemini Models".to_string(),
            vec!["agy".to_string()],
            Some("Antigravity native Gemini pool — run via `agy` (e.g. `gemini-4-neon-xhigh`, `gemini-4-hydrogen-low` for search).".to_string()),
        )
    } else if has_3p_id
        || lower.contains("claude")
        || lower.contains("gpt")
        || lower.contains("codex")
        || lower.contains("partner")
    {
        (
            "antigravity-3p".to_string(),
            "Antigravity · Claude & GPT Models".to_string(),
            vec!["agy".to_string()],
            Some("Separate Antigravity 3P Claude/GPT quota pool — run via `agy --model claude-sonnet-5-5-low` (search/research) or `claude-opus-5-5-high`.".to_string()),
        )
    } else if has_ext_id || lower.contains("external") || lower.contains("harness") {
        (
            "google-ai-ultra-external".to_string(),
            format!("Antigravity · {group_name}"),
            vec!["pi".to_string()],
            Some("Separate Google AI Ultra external-harness pool — run via `pi` (does not consume Antigravity weekly pools).".to_string()),
        )
    } else {
        (
            format!("antigravity-{}", slugify_group_name(group_name)),
            format!("Antigravity · {group_name}"),
            vec!["agy".to_string()],
            None,
        )
    }
}

async fn probe_antigravity_quotas(source_node: &str) -> Vec<SubscriptionQuotaDto> {
    let now = Utc::now();
    let fetched_at = now.to_rfc3339();
    let Some(bin) = find_agy_binary() else {
        return vec![SubscriptionQuotaDto {
            provider: "google-ai-ultra".to_string(),
            display_name: "Antigravity · Gemini Models".to_string(),
            harnesses: vec!["agy".to_string()],
            plan: None,
            account: None,
            source_node: source_node.to_string(),
            status: "unconfigured".to_string(),
            windows: Vec::new(),
            credits_balance: None,
            model_availability: BTreeMap::new(),
            pool_note: None,
            error: Some("agy CLI not installed on this node".to_string()),
            fetched_at,
        }];
    };

    probe_antigravity_quotas_with_binary(&bin, source_node, CLI_TIMEOUT).await
}

async fn probe_antigravity_quotas_with_binary(
    bin: &std::path::Path,
    source_node: &str,
    timeout: Duration,
) -> Vec<SubscriptionQuotaDto> {
    let now = Utc::now();
    let fetched_at = now.to_rfc3339();
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(["usage", "--json"]);
    let out = match crate::process_util::run_bounded_command_capture(
        &mut cmd,
        "agy usage --json",
        timeout,
        256 * 1024,
        None,
    )
    .await
    {
        Ok(o) => o,
        Err(err) => {
            return vec![SubscriptionQuotaDto {
                provider: "google-ai-ultra".to_string(),
                display_name: "Antigravity · Gemini Models".to_string(),
                harnesses: vec!["agy".to_string()],
                plan: None,
                account: None,
                source_node: source_node.to_string(),
                status: "error".to_string(),
                windows: Vec::new(),
                credits_balance: None,
                model_availability: BTreeMap::new(),
                pool_note: None,
                error: Some(format!("failed to run agy usage: {err}")),
                fetched_at,
            }];
        }
    };

    if out.timed_out {
        return vec![SubscriptionQuotaDto {
            provider: "google-ai-ultra".to_string(),
            display_name: "Antigravity · Gemini Models".to_string(),
            harnesses: vec!["agy".to_string()],
            plan: None,
            account: None,
            source_node: source_node.to_string(),
            status: "error".to_string(),
            windows: Vec::new(),
            credits_balance: None,
            model_availability: BTreeMap::new(),
            pool_note: None,
            error: Some("agy usage --json timed out".to_string()),
            fetched_at,
        }];
    }

    if !out.success {
        let full_diag = crate::process_util::combine_diagnostic_signal_text(&[
            &out.stderr,
            &out.stdout,
        ]);
        let lower = full_diag.to_ascii_lowercase();
        let status = if anvil_cli_runtime::classify_provider_auth_error(&full_diag)
            || lower.contains("login")
            || lower.contains("auth")
        {
            "unconfigured"
        } else {
            "error"
        };
        let error_msg = if full_diag.is_empty() {
            format!("agy usage failed ({})", out.exit_status_detail)
        } else {
            let excerpt: String = full_diag.chars().take(240).collect();
            if out.signal.is_some() {
                format!("agy usage failed ({}): {excerpt}", out.exit_status_detail)
            } else {
                excerpt
            }
        };
        return vec![SubscriptionQuotaDto {
            provider: "google-ai-ultra".to_string(),
            display_name: "Antigravity · Gemini Models".to_string(),
            harnesses: vec!["agy".to_string()],
            plan: None,
            account: None,
            source_node: source_node.to_string(),
            status: status.to_string(),
            windows: Vec::new(),
            credits_balance: None,
            model_availability: BTreeMap::new(),
            pool_note: None,
            error: Some(error_msg),
            fetched_at,
        }];
    }

    parse_agy_usage_json(&out.stdout, source_node, now)
}

/// Parse `agy usage --json` into one distinct [`SubscriptionQuotaDto`] per Antigravity quota group
/// (e.g. `"google-ai-ultra"` for Gemini Models, `"antigravity-3p"` for Claude & GPT models, plus
/// any additional groups returned by Antigravity).
pub(crate) fn parse_agy_usage_json(
    raw: &str,
    source_node: &str,
    now: DateTime<Utc>,
) -> Vec<SubscriptionQuotaDto> {
    let fetched_at = now.to_rfc3339();
    let parsed: Value = match serde_json::from_str(raw.trim()) {
        Ok(v) => v,
        Err(err) => {
            return vec![SubscriptionQuotaDto {
                provider: "google-ai-ultra".to_string(),
                display_name: "Antigravity · Gemini Models".to_string(),
                harnesses: vec!["agy".to_string()],
                plan: None,
                account: None,
                source_node: source_node.to_string(),
                status: "error".to_string(),
                windows: Vec::new(),
                credits_balance: None,
                model_availability: BTreeMap::new(),
                pool_note: None,
                error: Some(format!("invalid JSON from agy usage: {err}")),
                fetched_at,
            }];
        }
    };

    let account = read_google_account_email();
    let mut pools = Vec::new();
    if let Some(groups) = parsed
        .pointer("/command/data/groups")
        .and_then(|v| v.as_array())
    {
        for group in groups {
            let group_name = group
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Models");
            let group_desc = group
                .get("description")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let mut windows = Vec::new();
            let mut bucket_ids = Vec::new();
            if let Some(buckets) = group.get("buckets").and_then(|v| v.as_array()) {
                for b in buckets {
                    let id = b
                        .get("id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("bucket")
                        .to_string();
                    bucket_ids.push(id.clone());
                    let Some(frac) = b.get("remaining_fraction").and_then(|v| v.as_f64()) else {
                        continue;
                    };
                    let remaining_percent = clamp_pct(frac * 100.0);
                    let used_percent = clamp_pct(100.0 - remaining_percent);
                    let window = b
                        .get("window")
                        .and_then(|v| v.as_str())
                        .unwrap_or("custom")
                        .to_string();
                    let short_win = match window.as_str() {
                        "5h" => "5h",
                        "weekly" => "Weekly",
                        "monthly" => "Monthly",
                        other => other,
                    };
                    let resets_at = b
                        .get("reset_time")
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                    let reset_after_secs = reset_after_from_iso(resets_at.as_deref(), now);
                    let note = b
                        .get("description")
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                    windows.push(QuotaWindowDto {
                        id,
                        label: format!("{group_name} ({short_win})"),
                        window,
                        remaining_percent,
                        used_percent,
                        metered: true,
                        resets_at,
                        reset_after_secs,
                        limit_dollars: None,
                        used_dollars: None,
                        remaining_dollars: None,
                        note,
                    });
                }
            }
            if windows.is_empty() {
                continue;
            }
            let (provider, display_name, harnesses, routing_hint) =
                classify_agy_group(group_name, &bucket_ids);
            let model_availability = parse_agy_group_models(group_desc);
            let pool_note = match (group_desc, routing_hint) {
                (Some(d), Some(h)) => Some(format!("{d}. {h}")),
                (Some(d), None) => Some(d.to_string()),
                (None, Some(h)) => Some(h),
                (None, None) => None,
            };
            pools.push(SubscriptionQuotaDto {
                provider,
                display_name,
                harnesses,
                plan: Some("Google AI Ultra".to_string()),
                account: account.clone(),
                source_node: source_node.to_string(),
                status: "ok".to_string(),
                windows,
                credits_balance: None,
                model_availability,
                pool_note,
                error: None,
                fetched_at: fetched_at.clone(),
            });
        }
    }

    if pools.is_empty() {
        return vec![SubscriptionQuotaDto {
            provider: "google-ai-ultra".to_string(),
            display_name: "Antigravity · Gemini Models".to_string(),
            harnesses: vec!["agy".to_string()],
            plan: Some("Google AI Ultra".to_string()),
            account,
            source_node: source_node.to_string(),
            status: "error".to_string(),
            windows: Vec::new(),
            credits_balance: None,
            model_availability: BTreeMap::new(),
            pool_note: None,
            error: Some("agy usage returned no quota buckets".to_string()),
            fetched_at,
        }];
    }
    pools
}

fn has_google_ai_ultra_oauth_entry(raw: Option<&str>) -> bool {
    let Some(raw) = raw else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return false;
    };
    let Some(entry) = val.get("google-ai-ultra") else {
        return false;
    };
    let has_token = |k: &str| {
        entry
            .get(k)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .is_some_and(|s| !s.is_empty())
    };
    has_token("access") || has_token("access_token") || has_token("refresh") || has_token("refresh_token")
}

/// Pure constructor for the Google AI Ultra External Harnesses monthly quota pool (`pi`, `opencode`,
/// etc. — separate monthly allowance with zero impact on Antigravity Gemini or Claude/GPT limits).
pub(crate) fn build_google_ai_ultra_external_quota(
    pi_auth_json: Option<&str>,
    opencode_auth_json: Option<&str>,
    has_pi_web_access: bool,
    account: Option<String>,
    source_node: &str,
    now: DateTime<Utc>,
) -> SubscriptionQuotaDto {
    let fetched_at = now.to_rfc3339();
    let pi_ok = has_google_ai_ultra_oauth_entry(pi_auth_json);
    let opencode_ok = has_google_ai_ultra_oauth_entry(opencode_auth_json);

    let mut harnesses = Vec::new();
    if pi_ok {
        harnesses.push("pi".to_string());
    }
    if opencode_ok {
        harnesses.push("opencode".to_string());
    }

    if harnesses.is_empty() {
        return SubscriptionQuotaDto {
            provider: "google-ai-ultra-external".to_string(),
            display_name: "Google AI Ultra · External Harnesses".to_string(),
            harnesses: vec!["pi".to_string()],
            plan: None,
            account,
            source_node: source_node.to_string(),
            status: "unconfigured".to_string(),
            windows: Vec::new(),
            credits_balance: None,
            model_availability: BTreeMap::new(),
            pool_note: Some(
                "Sign in via `pi` (`/login google-ai-ultra`) to unlock Google AI Ultra's separate monthly external-harness allowance."
                    .to_string(),
            ),
            error: Some(
                "no `google-ai-ultra` OAuth entry in ~/.pi/agent/auth.json".to_string(),
            ),
            fetched_at,
        };
    }

    // Known Google AI Ultra external-harness models (Pi / eligible third-party coding agents).
    let mut model_availability = BTreeMap::new();
    for m in [
        "google-ai-ultra/gemini-4-neon",
        "google-ai-ultra/gemini-4-carbon",
        "google-ai-ultra/gemini-4-hydrogen",
        "google-ai-ultra/gemini-3.5-flash-lite",
    ] {
        model_availability.insert(m.to_string(), true);
    }

    // Official Google AI Ultra External Harnesses pilot window runs through 2027-01-09T23:59:59Z;
    // omit reset date automatically once past that date.
    let pilot_end_iso = "2027-01-09T23:59:59Z";
    let (resets_at, reset_after_secs) =
        if let Some(secs) = reset_after_from_iso(Some(pilot_end_iso), now).filter(|s| *s > 0) {
            (Some(pilot_end_iso.to_string()), Some(secs))
        } else {
            (None, None)
        };

    let web_note = if has_pi_web_access {
        " `pi-web-access` is installed for read-only web searching."
    } else {
        ""
    };

    SubscriptionQuotaDto {
        provider: "google-ai-ultra-external".to_string(),
        display_name: "Google AI Ultra · External Harnesses".to_string(),
        harnesses,
        plan: Some("Google AI Ultra · External Pool".to_string()),
        account,
        source_node: source_node.to_string(),
        status: "ok".to_string(),
        windows: vec![QuotaWindowDto {
            id: "ultra-external-monthly".to_string(),
            label: "External Harnesses (Monthly Pool)".to_string(),
            window: "monthly".to_string(),
            remaining_percent: 100.0,
            used_percent: 0.0,
            metered: false,
            resets_at,
            reset_after_secs,
            limit_dollars: None,
            used_dollars: None,
            remaining_dollars: None,
            note: Some(
                "Separate pooled monthly allowance for eligible external harnesses (Pi, OpenCode, etc.) — zero impact on Antigravity Gemini or Claude/GPT limits. Exact % is not exposed by Google's API; Anvil tracks runs & tokens locally."
                    .to_string(),
            ),
        }],
        credits_balance: None,
        model_availability,
        pool_note: Some(format!(
            "Separate monthly pool independent from Antigravity — run via `pi` (`google-ai-ultra/gemini-3.5-flash-lite`, `gemini-4-hydrogen`, `gemini-4-carbon`, `gemini-4-neon`).{web_note}"
        )),
        error: None,
        fetched_at,
    }
}

async fn probe_google_ai_ultra_external_quota(source_node: &str) -> SubscriptionQuotaDto {
    let now = Utc::now();
    let home = home_dir();
    let pi_auth = home
        .as_ref()
        .and_then(|h| std::fs::read_to_string(h.join(".pi").join("agent").join("auth.json")).ok());
    let opencode_auth = home.as_ref().and_then(|h| {
        std::fs::read_to_string(
            h.join(".local")
                .join("share")
                .join("opencode")
                .join("auth.json"),
        )
        .ok()
    });
    let has_pi_web_access = home.as_ref().is_some_and(|h| {
        h.join(".pi")
            .join("agent")
            .join("npm")
            .join("node_modules")
            .join("pi-web-access")
            .join("index.ts")
            .is_file()
    });
    let account = read_google_account_email();
    build_google_ai_ultra_external_quota(
        pi_auth.as_deref(),
        opencode_auth.as_deref(),
        has_pi_web_access,
        account,
        source_node,
        now,
    )
}

fn read_google_account_email() -> Option<String> {
    let home = home_dir()?;
    let raw = std::fs::read_to_string(home.join(".gemini").join("google_accounts.json")).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    val.get("active")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn load_codex_bearer_token() -> Option<(String, Option<String>)> {
    anvil_cli_runtime::load_codex_bearer_token(true)
}

async fn probe_openai_codex_quota(http: &reqwest::Client, source_node: &str) -> SubscriptionQuotaDto {
    let now = Utc::now();
    let fetched_at = now.to_rfc3339();
    let Some((token, account_id)) = load_codex_bearer_token() else {
        return SubscriptionQuotaDto {
            provider: "openai-codex".to_string(),
            display_name: "OpenAI Codex (ChatGPT Subscription)".to_string(),
            harnesses: vec!["codex".to_string(), "pi".to_string()],
            plan: None,
            account: None,
            source_node: source_node.to_string(),
            status: "unconfigured".to_string(),
            windows: Vec::new(),
            credits_balance: None,
            model_availability: BTreeMap::new(),
            pool_note: None,
            error: Some("no ~/.codex/auth.json or ~/.pi/agent/auth.json openai-codex OAuth token".to_string()),
            fetched_at,
        };
    };

    let mut req = http
        .get("https://chatgpt.com/backend-api/wham/usage")
        .header("Authorization", format!("Bearer {token}"))
        .header("User-Agent", "anvil-agents/0.1")
        .header("Accept", "application/json");
    if let Some(acct) = account_id {
        req = req.header("ChatGPT-Account-Id", acct);
    }

    let resp = match req.send().await {
        Ok(r) => r,
        Err(err) => {
            return SubscriptionQuotaDto {
                provider: "openai-codex".to_string(),
                display_name: "OpenAI Codex (ChatGPT Subscription)".to_string(),
                harnesses: vec!["codex".to_string(), "pi".to_string()],
                plan: None,
                account: None,
                source_node: source_node.to_string(),
                status: "error".to_string(),
                windows: Vec::new(),
                credits_balance: None,
                model_availability: BTreeMap::new(),
                pool_note: None,
                error: Some(format!("ChatGPT usage request failed: {err}")),
                fetched_at,
            };
        }
    };

    let code = resp.status();
    if !code.is_success() {
        return SubscriptionQuotaDto {
            provider: "openai-codex".to_string(),
            display_name: "OpenAI Codex (ChatGPT Subscription)".to_string(),
            harnesses: vec!["codex".to_string(), "pi".to_string()],
            plan: None,
            account: None,
            source_node: source_node.to_string(),
            status: "error".to_string(),
            windows: Vec::new(),
            credits_balance: None,
            model_availability: BTreeMap::new(),
            pool_note: None,
            error: Some(format!("ChatGPT usage endpoint returned HTTP {code}")),
            fetched_at,
        };
    }

    match resp.json::<Value>().await {
        Ok(val) => parse_codex_wham_usage_json(&val, source_node, now),
        Err(err) => SubscriptionQuotaDto {
            provider: "openai-codex".to_string(),
            display_name: "OpenAI Codex (ChatGPT Subscription)".to_string(),
            harnesses: vec!["codex".to_string(), "pi".to_string()],
            plan: None,
            account: None,
            source_node: source_node.to_string(),
            status: "error".to_string(),
            windows: Vec::new(),
            credits_balance: None,
            model_availability: BTreeMap::new(),
            pool_note: None,
            error: Some(format!("invalid ChatGPT usage JSON: {err}")),
            fetched_at,
        },
    }
}

pub(crate) fn parse_codex_wham_usage_json(
    val: &Value,
    source_node: &str,
    now: DateTime<Utc>,
) -> SubscriptionQuotaDto {
    let fetched_at = now.to_rfc3339();
    let plan = val
        .get("plan_type")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let account = val
        .get("email")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let mut windows = Vec::new();
    let parse_win = |obj: &Value, id_prefix: &str, title_prefix: &str| -> Option<QuotaWindowDto> {
        let used_raw = obj.get("used_percent").and_then(|v| v.as_f64())?;
        let used_percent = clamp_pct(used_raw);
        let remaining_percent = clamp_pct(100.0 - used_percent);
        let win_secs = obj
            .get("limit_window_seconds")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let (window, default_label) = if win_secs > 0 {
            format_window_seconds(win_secs)
        } else {
            ("custom".to_string(), "Usage Limit".to_string())
        };
        let resets_at = obj
            .get("reset_at")
            .and_then(|v| v.as_i64())
            .and_then(|ts| DateTime::<Utc>::from_timestamp(ts, 0))
            .map(|dt| dt.to_rfc3339());
        let reset_after_secs = obj
            .get("reset_after_seconds")
            .and_then(|v| v.as_u64())
            .or_else(|| reset_after_from_iso(resets_at.as_deref(), now));
        Some(QuotaWindowDto {
            id: format!("{id_prefix}-{window}"),
            label: if title_prefix.is_empty() {
                default_label
            } else {
                format!("{title_prefix} ({default_label})")
            },
            window,
            remaining_percent,
            used_percent,
            metered: true,
            resets_at,
            reset_after_secs,
            limit_dollars: None,
            used_dollars: None,
            remaining_dollars: None,
            note: None,
        })
    };

    if let Some(rl) = val.get("rate_limit") {
        if let Some(primary) = rl.get("primary_window").filter(|v| v.is_object())
            && let Some(w) = parse_win(primary, "codex-primary", "")
        {
            windows.push(w);
        }
        if let Some(secondary) = rl.get("secondary_window").filter(|v| v.is_object())
            && let Some(w) = parse_win(secondary, "codex-secondary", "")
        {
            windows.push(w);
        }
    }
    if let Some(cr) = val.get("code_review_rate_limit").filter(|v| v.is_object())
        && let Some(primary) = cr.get("primary_window").filter(|v| v.is_object())
        && let Some(w) = parse_win(primary, "codex-review", "Code Review")
    {
        windows.push(w);
    }
    if let Some(extra_limits) = val
        .get("additional_rate_limits")
        .and_then(|v| v.as_array())
    {
        for (idx, item) in extra_limits.iter().enumerate() {
            let name = item
                .get("limit_name")
                .or_else(|| item.get("name"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Additional");
            let slug = slugify_group_name(name);
            let rl = item.get("rate_limit").unwrap_or(item);
            if let Some(primary) = rl.get("primary_window").filter(|v| v.is_object())
                && let Some(w) = parse_win(primary, &format!("codex-extra-{idx}-{slug}"), name)
            {
                windows.push(w);
            }
            if let Some(secondary) = rl.get("secondary_window").filter(|v| v.is_object())
                && let Some(w) =
                    parse_win(secondary, &format!("codex-extra-{idx}-{slug}-2"), name)
            {
                windows.push(w);
            }
        }
    }

    let credits_balance = val.pointer("/credits/balance").and_then(|v| {
        v.as_f64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
    });

    let mut model_availability = BTreeMap::new();
    if let Some(mu) = val.get("model_usage").and_then(|v| v.as_object()) {
        for (model_id, info) in mu {
            if let Some(avail) = info.get("available").and_then(|v| v.as_bool()) {
                model_availability.insert(model_id.clone(), avail);
            }
        }
    }

    SubscriptionQuotaDto {
        provider: "openai-codex".to_string(),
        display_name: "OpenAI Codex (ChatGPT Subscription)".to_string(),
        harnesses: vec!["codex".to_string(), "pi".to_string()],
        plan,
        account,
        source_node: source_node.to_string(),
        status: "ok".to_string(),
        windows,
        credits_balance: credits_balance.map(|c| (c * 100.0).round() / 100.0),
        model_availability,
        pool_note: None,
        error: None,
        fetched_at,
    }
}

fn load_claude_oauth_token() -> Option<(String, Option<String>)> {
    let home = home_dir()?;
    let raw = std::fs::read_to_string(home.join(".claude").join(".credentials.json")).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    let oauth = val.get("claudeAiOauth")?;
    let tok = oauth
        .get("accessToken")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let plan = oauth
        .get("subscriptionType")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    Some((tok.to_string(), plan))
}

async fn probe_anthropic_claude_quota(
    http: &reqwest::Client,
    source_node: &str,
) -> SubscriptionQuotaDto {
    let now = Utc::now();
    let fetched_at = now.to_rfc3339();
    let Some((token, plan)) = load_claude_oauth_token() else {
        return SubscriptionQuotaDto {
            provider: "anthropic-claude".to_string(),
            display_name: "Anthropic Claude".to_string(),
            harnesses: vec!["claude".to_string()],
            plan: None,
            account: None,
            source_node: source_node.to_string(),
            status: "unconfigured".to_string(),
            windows: Vec::new(),
            credits_balance: None,
            model_availability: BTreeMap::new(),
            pool_note: None,
            error: Some("no ~/.claude/.credentials.json claudeAiOauth token".to_string()),
            fetched_at,
        };
    };

    // Guard against Anthropic's strict `/api/oauth/usage` rate limit: serve fresh cached results
    // within `ANTHROPIC_LIVE_POLL_MIN_INTERVAL`, and honor active 429 cooldowns without hammering.
    {
        let cache = anthropic_quota_cache().lock().await;
        let now_inst = Instant::now();
        if let Some((at, ref prev)) = cache.last_ok
            && now_inst.saturating_duration_since(at) < ANTHROPIC_LIVE_POLL_MIN_INTERVAL
        {
            let mut cached = prev.clone();
            cached.source_node = source_node.to_string();
            return cached;
        }
        if let Some(until) = cache.cooldown_until
            && now_inst < until
        {
            let wait_secs = until.saturating_duration_since(now_inst).as_secs().max(1);
            if let Some((at, ref prev)) = cache.last_ok
                && now_inst.saturating_duration_since(at) < ANTHROPIC_STALE_OK_MAX_AGE
            {
                let mut cached = prev.clone();
                cached.source_node = source_node.to_string();
                cached.pool_note = Some(format!(
                    "Cached Anthropic snapshot (usage API rate-limited HTTP 429; next live check in {}s)",
                    wait_secs
                ));
                return cached;
            }
            return SubscriptionQuotaDto {
                provider: "anthropic-claude".to_string(),
                display_name: "Anthropic Claude".to_string(),
                harnesses: vec!["claude".to_string()],
                plan,
                account: None,
                source_node: source_node.to_string(),
                status: "error".to_string(),
                windows: Vec::new(),
                credits_balance: None,
                model_availability: BTreeMap::new(),
                pool_note: None,
                error: Some(format!(
                    "Anthropic OAuth usage API rate-limited (HTTP 429); retrying in {wait_secs}s"
                )),
                fetched_at,
            };
        }
    }

    let resp = match http
        .get("https://api.anthropic.com/api/oauth/usage")
        .header("Authorization", format!("Bearer {token}"))
        .header("anthropic-beta", "oauth-2025-04-20")
        .header("User-Agent", "claude-code/2.1")
        .header("Accept", "application/json")
        .send()
        .await
    {
        Ok(r) => r,
        Err(err) => {
            return SubscriptionQuotaDto {
                provider: "anthropic-claude".to_string(),
                display_name: "Anthropic Claude".to_string(),
                harnesses: vec!["claude".to_string()],
                plan,
                account: None,
                source_node: source_node.to_string(),
                status: "error".to_string(),
                windows: Vec::new(),
                credits_balance: None,
                model_availability: BTreeMap::new(),
                pool_note: None,
                error: Some(format!("Anthropic OAuth usage request failed: {err}")),
                fetched_at,
            };
        }
    };

    let code = resp.status();
    if code == reqwest::StatusCode::TOO_MANY_REQUESTS {
        let retry_secs = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map(|s| s.clamp(120, 900))
            .unwrap_or(ANTHROPIC_429_DEFAULT_COOLDOWN.as_secs());
        let now_inst = Instant::now();
        let mut cache = anthropic_quota_cache().lock().await;
        cache.cooldown_until = Some(now_inst + Duration::from_secs(retry_secs));
        if let Some((at, ref prev)) = cache.last_ok
            && now_inst.saturating_duration_since(at) < ANTHROPIC_STALE_OK_MAX_AGE
        {
            let mut cached = prev.clone();
            cached.source_node = source_node.to_string();
            cached.pool_note = Some(format!(
                "Cached Anthropic snapshot (usage API returned HTTP 429; next live check in {retry_secs}s)"
            ));
            return cached;
        }
        return SubscriptionQuotaDto {
            provider: "anthropic-claude".to_string(),
            display_name: "Anthropic Claude".to_string(),
            harnesses: vec!["claude".to_string()],
            plan,
            account: None,
            source_node: source_node.to_string(),
            status: "error".to_string(),
            windows: Vec::new(),
            credits_balance: None,
            model_availability: BTreeMap::new(),
            pool_note: None,
            error: Some(format!(
                "Anthropic OAuth usage endpoint returned HTTP 429 Too Many Requests (cooling down {retry_secs}s)"
            )),
            fetched_at,
        };
    }
    if !code.is_success() {
        return SubscriptionQuotaDto {
            provider: "anthropic-claude".to_string(),
            display_name: "Anthropic Claude".to_string(),
            harnesses: vec!["claude".to_string()],
            plan,
            account: None,
            source_node: source_node.to_string(),
            status: "error".to_string(),
            windows: Vec::new(),
            credits_balance: None,
            model_availability: BTreeMap::new(),
            pool_note: None,
            error: Some(format!("Anthropic OAuth usage endpoint returned HTTP {code}")),
            fetched_at,
        };
    }

    match resp.json::<Value>().await {
        Ok(val) => {
            let parsed = parse_claude_oauth_usage_json(&val, plan, source_node, now);
            let mut cache = anthropic_quota_cache().lock().await;
            cache.last_ok = Some((Instant::now(), parsed.clone()));
            cache.cooldown_until = None;
            parsed
        }
        Err(err) => SubscriptionQuotaDto {
            provider: "anthropic-claude".to_string(),
            display_name: "Anthropic Claude".to_string(),
            harnesses: vec!["claude".to_string()],
            plan,
            account: None,
            source_node: source_node.to_string(),
            status: "error".to_string(),
            windows: Vec::new(),
            credits_balance: None,
            model_availability: BTreeMap::new(),
            pool_note: None,
            error: Some(format!("invalid Anthropic usage JSON: {err}")),
            fetched_at,
        },
    }
}

pub(crate) fn parse_claude_oauth_usage_json(
    val: &Value,
    plan: Option<String>,
    source_node: &str,
    now: DateTime<Utc>,
) -> SubscriptionQuotaDto {
    let fetched_at = now.to_rfc3339();
    let mut windows = Vec::new();

    let buckets = [
        ("five_hour", "5h", "5-Hour Session Limit"),
        ("seven_day", "weekly", "7-Day All Models"),
        ("seven_day_sonnet", "weekly", "7-Day Sonnet"),
        ("seven_day_opus", "weekly", "7-Day Opus"),
        ("seven_day_oauth_apps", "weekly", "7-Day OAuth Apps"),
    ];

    for (key, win_kind, label) in buckets {
        let Some(obj) = val.get(key).filter(|v| v.is_object()) else {
            continue;
        };
        let used_raw = obj
            .get("utilization_precise")
            .and_then(|v| v.as_f64())
            .or_else(|| obj.get("utilization").and_then(|v| v.as_f64()));
        let Some(used_raw) = used_raw else {
            continue;
        };
        let used_percent = clamp_pct(used_raw);
        let remaining_percent = clamp_pct(100.0 - used_percent);
        let resets_at = obj
            .get("resets_at")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let reset_after_secs = reset_after_from_iso(resets_at.as_deref(), now);
        windows.push(QuotaWindowDto {
            id: format!("claude-{key}"),
            label: label.to_string(),
            window: win_kind.to_string(),
            remaining_percent,
            used_percent,
            metered: true,
            resets_at,
            reset_after_secs,
            limit_dollars: obj.get("limit_dollars").and_then(|v| v.as_f64()),
            used_dollars: obj.get("used_dollars").and_then(|v| v.as_f64()),
            remaining_dollars: obj.get("remaining_dollars").and_then(|v| v.as_f64()),
            note: obj
                .get("locked_reason")
                .and_then(|v| v.as_str())
                .map(ToString::to_string),
        });
    }

    // Surface extra_usage if enabled and reporting utilization.
    if let Some(extra) = val.get("extra_usage").filter(|v| v.is_object())
        && extra
            .get("is_enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        && let Some(util) = extra.get("utilization").and_then(|v| v.as_f64())
    {
        let used_percent = clamp_pct(util);
        let remaining_percent = clamp_pct(100.0 - used_percent);
        windows.push(QuotaWindowDto {
            id: "claude-extra-usage".to_string(),
            label: "Extra Usage".to_string(),
            window: "monthly".to_string(),
            remaining_percent,
            used_percent,
            metered: true,
            resets_at: None,
            reset_after_secs: None,
            limit_dollars: extra.get("monthly_limit").and_then(|v| v.as_f64()),
            used_dollars: extra.get("used_credits").and_then(|v| v.as_f64()),
            remaining_dollars: None,
            note: None,
        });
    }

    SubscriptionQuotaDto {
        provider: "anthropic-claude".to_string(),
        display_name: "Anthropic Claude".to_string(),
        harnesses: vec!["claude".to_string()],
        plan,
        account: None,
        source_node: source_node.to_string(),
        status: "ok".to_string(),
        windows,
        credits_balance: None,
        model_availability: BTreeMap::new(),
        pool_note: None,
        error: None,
        fetched_at,
    }
}

/// Sample live CPU %, load average, memory, swap, and disk metrics for the local node.
pub async fn sample_local_node_resources(
    node_id: &str,
    node_label: &str,
    role: &str,
    disk_path: &Path,
    active_builders: usize,
    active_harnesses: Vec<String>,
    active_builder_entries: Vec<anvil_protocol::NodeActiveBuilderDto>,
) -> NodeResourceSnapshot {
    let nid = node_id.to_string();
    let label = node_label.to_string();
    let role_s = role.to_string();
    let disk_pb = disk_path.to_path_buf();

    tokio::task::spawn_blocking(move || {
        sample_local_node_resources_blocking(
            &nid,
            &label,
            &role_s,
            &disk_pb,
            active_builders,
            active_harnesses,
            active_builder_entries,
        )
    })
    .await
    .unwrap_or_else(|err| NodeResourceSnapshot {
        node_id: node_id.to_string(),
        node_label: node_label.to_string(),
        role: role.to_string(),
        online: true,
        logical_cpus: std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1),
        cpu_usage_percent: None,
        load_avg_1m: None,
        load_avg_5m: None,
        load_avg_15m: None,
        mem_total_mib: 0,
        mem_used_mib: 0,
        mem_available_mib: 0,
        mem_used_percent: 0.0,
        swap_total_mib: 0,
        swap_used_mib: 0,
        disk_path: disk_path.to_string_lossy().to_string(),
        disk_total_gib: 0.0,
        disk_used_gib: 0.0,
        disk_available_gib: 0.0,
        disk_used_percent: 0.0,
        disk_total_bytes: 0,
        disk_used_bytes: 0,
        disk_available_bytes: 0,
        disk_reserved_bytes: 0,
        disk_available_percent: 0.0,
        disk_actual_used_percent: None,
        active_builders,
        active_builders_known: false,
        active_harnesses: Vec::new(),
        active_builder_entries: Vec::new(),
        physical_host_id: None,
        physical_host_label: None,
        shared_hardware_peers: Vec::new(),
        sampled_at: Utc::now().to_rfc3339(),
        error: Some(format!("resource sampling task failed: {err}")),
    })
}

/// Group online nodes by underlying `physical_host_id` (e.g. WSL2 Ubuntu + Arch sharing one
/// Windows VM), deduplicating shared CPU & RAM while summing combined active builders and keeping
/// per-node disk metrics independent (AA-011).
pub fn compute_shared_host_pools(
    nodes: &mut [NodeResourceSnapshot],
) -> Vec<anvil_protocol::SharedHostPoolDto> {
    let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (idx, node) in nodes.iter().enumerate() {
        if !node.online {
            continue;
        }
        let host_key = node
            .physical_host_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| node.node_id.clone());
        groups.entry(host_key).or_default().push(idx);
    }

    let mut pools = Vec::with_capacity(groups.len());
    for (host_id, member_indices) in groups {
        let member_node_ids: Vec<String> = member_indices
            .iter()
            .map(|&i| nodes[i].node_id.clone())
            .collect();
        let member_node_labels: Vec<String> = member_indices
            .iter()
            .map(|&i| nodes[i].node_label.clone())
            .collect();

        if member_indices.len() > 1 {
            for &i in &member_indices {
                let my_id = nodes[i].node_id.clone();
                let siblings: Vec<String> = member_indices
                    .iter()
                    .filter(|&&j| nodes[j].node_id != my_id)
                    .map(|&j| nodes[j].node_label.clone())
                    .collect();
                nodes[i].shared_hardware_peers = siblings;
            }
        }

        let host_label = member_indices
            .iter()
            .find_map(|&i| nodes[i].physical_host_label.clone())
            .unwrap_or_else(|| {
                if member_node_labels.len() > 1 {
                    format!("Shared Host ({})", member_node_labels.join(" + "))
                } else {
                    member_node_labels
                        .first()
                        .cloned()
                        .unwrap_or_else(|| host_id.clone())
                }
            });

        // Deduplicated physical CPU & RAM: take max across sibling distros sharing one VM/host,
        // NEVER sum! Active builders ARE summed across sibling nodes sharing the hardware!
        let logical_cpus = member_indices
            .iter()
            .map(|&i| nodes[i].logical_cpus as u32)
            .max()
            .unwrap_or(0);
        let cpu_usage_percent = member_indices
            .iter()
            .filter_map(|&i| nodes[i].cpu_usage_percent)
            .reduce(f64::max);
        let mem_total_mib = member_indices
            .iter()
            .map(|&i| nodes[i].mem_total_mib)
            .max()
            .unwrap_or(0);
        let mem_used_mib = member_indices
            .iter()
            .map(|&i| nodes[i].mem_used_mib)
            .max()
            .unwrap_or(0);
        let mem_used_percent = member_indices
            .iter()
            .filter(|&&i| nodes[i].mem_total_mib > 0)
            .map(|&i| nodes[i].mem_used_percent)
            .reduce(f64::max);
        let combined_active_builders: usize = member_indices
            .iter()
            .map(|&i| nodes[i].canonical_active_builders().unwrap_or(0))
            .sum();

        pools.push(anvil_protocol::SharedHostPoolDto {
            physical_host_id: host_id,
            physical_host_label: host_label,
            member_node_ids,
            member_node_labels,
            logical_cpus,
            cpu_usage_percent,
            mem_total_mib,
            mem_used_mib,
            mem_used_percent,
            combined_active_builders,
            independent_disks_count: member_indices.len(),
        });
    }
    pools
}

fn sample_local_node_resources_blocking(
    node_id: &str,
    node_label: &str,
    role: &str,
    disk_path: &Path,
    active_builders: usize,
    active_harnesses: Vec<String>,
    active_builder_entries: Vec<anvil_protocol::NodeActiveBuilderDto>,
) -> NodeResourceSnapshot {
    let logical_cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);

    let cpu_usage_percent = sample_host_cpu_percent();
    let (load_avg_1m, load_avg_5m, load_avg_15m) = read_host_loadavg();
    let (mem_total_mib, mem_available_mib, swap_total_mib, swap_used_mib) = read_host_meminfo();
    let mem_used_mib = mem_total_mib.saturating_sub(mem_available_mib);
    let mem_used_percent = if mem_total_mib > 0 {
        clamp_pct((mem_used_mib as f64 / mem_total_mib as f64) * 100.0)
    } else {
        0.0
    };

    let effective_disk_path = if disk_path.exists() {
        disk_path
    } else {
        Path::new("/")
    };
    let disk = read_df_disk_usage(effective_disk_path).unwrap_or_else(|| {
        anvil_protocol::compute_disk_space_stats(0, 0, 0)
    });

    let (physical_host_id, physical_host_label) = {
        let os = std::env::consts::OS;
        let is_wsl = std::env::var("WSL_DISTRO_NAME")
            .ok()
            .is_some_and(|v| !v.trim().is_empty())
            || std::fs::read_to_string("/proc/version")
                .ok()
                .is_some_and(|v| {
                    let low = v.to_ascii_lowercase();
                    low.contains("microsoft") || low.contains("wsl")
                });
        let env = if is_wsl { "wsl" } else { os };
        crate::capabilities::detect_physical_host_fingerprint(os, env)
    };

    NodeResourceSnapshot {
        node_id: node_id.to_string(),
        node_label: node_label.to_string(),
        role: role.to_string(),
        online: true,
        logical_cpus,
        cpu_usage_percent,
        load_avg_1m,
        load_avg_5m,
        load_avg_15m,
        mem_total_mib,
        mem_used_mib,
        mem_available_mib,
        mem_used_percent,
        swap_total_mib,
        swap_used_mib,
        disk_path: effective_disk_path.to_string_lossy().to_string(),
        disk_total_gib: disk.total_gib,
        disk_used_gib: disk.used_gib,
        disk_available_gib: disk.available_gib,
        disk_used_percent: disk.effective_used_percent,
        disk_total_bytes: disk.total_bytes,
        disk_used_bytes: disk.used_bytes,
        disk_available_bytes: disk.available_bytes,
        disk_reserved_bytes: disk.reserved_bytes,
        disk_available_percent: disk.available_percent,
        disk_actual_used_percent: (disk.total_bytes > 0).then_some(disk.actual_used_percent),
        active_builders,
        active_builders_known: true,
        active_harnesses,
        active_builder_entries,
        physical_host_id,
        physical_host_label,
        shared_hardware_peers: Vec::new(),
        sampled_at: Utc::now().to_rfc3339(),
        error: None,
    }
}

pub(crate) fn parse_proc_stat_cpu_totals(contents: &str) -> Option<(u64, u64)> {
    let first = contents.lines().find(|l| l.starts_with("cpu "))?;
    let nums: Vec<u64> = first
        .split_whitespace()
        .skip(1)
        .filter_map(|s| s.parse::<u64>().ok())
        .collect();
    if nums.len() < 4 {
        return None;
    }
    let idle = nums[3].saturating_add(*nums.get(4).unwrap_or(&0));
    let total: u64 = nums.iter().copied().sum();
    Some((idle, total))
}

fn sample_host_cpu_percent() -> Option<f64> {
    #[cfg(target_os = "macos")]
    {
        if let Some(pct) = sample_macos_cpu_percent() {
            return Some(pct);
        }
    }
    sample_linux_cpu_percent()
}

fn read_host_loadavg() -> (Option<f64>, Option<f64>, Option<f64>) {
    #[cfg(target_os = "macos")]
    {
        let mac = read_macos_loadavg();
        if mac.0.is_some() {
            return mac;
        }
    }
    read_linux_loadavg()
}

fn read_host_meminfo() -> (u64, u64, u64, u64) {
    #[cfg(target_os = "macos")]
    {
        let mac = read_macos_meminfo();
        if mac.0 > 0 {
            return mac;
        }
    }
    read_linux_meminfo()
}

#[cfg(target_os = "macos")]
fn sample_macos_cpu_percent() -> Option<f64> {
    let out = std::process::Command::new("top")
        .args(["-l", "1", "-n", "0", "-s", "0"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_macos_top_cpu_usage(&text)
}

#[cfg(target_os = "macos")]
fn read_macos_loadavg() -> (Option<f64>, Option<f64>, Option<f64>) {
    let Ok(out) = std::process::Command::new("sysctl")
        .args(["-n", "vm.loadavg"])
        .output()
    else {
        return (None, None, None);
    };
    if !out.status.success() {
        return (None, None, None);
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let cleaned = raw.trim().trim_matches(|c| c == '{' || c == '}');
    let mut parts = cleaned.split_whitespace();
    let parse_one = |p: Option<&str>| {
        p.and_then(|s| s.parse::<f64>().ok())
            .map(|v| (v * 100.0).round() / 100.0)
    };
    (parse_one(parts.next()), parse_one(parts.next()), parse_one(parts.next()))
}

#[cfg(target_os = "macos")]
fn read_macos_meminfo() -> (u64, u64, u64, u64) {
    let total_bytes: u64 = std::process::Command::new("sysctl")
        .args(["-n", "hw.memsize"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<u64>().ok())
        .unwrap_or(0);
    if total_bytes == 0 {
        return (0, 0, 0, 0);
    }
    let total_mib = total_bytes / (1024 * 1024);
    let vm_out = std::process::Command::new("vm_stat")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();
    let avail_mib = parse_macos_vm_stat_available_mib(&vm_out).unwrap_or(total_mib / 2);
    (total_mib, avail_mib.min(total_mib), 0, 0)
}

#[allow(dead_code)]
pub(crate) fn parse_macos_top_cpu_usage(contents: &str) -> Option<f64> {
    let line = contents.lines().find(|l| l.contains("CPU usage:"))?;
    let mut idle_pct: Option<f64> = None;
    for part in line.split(',') {
        let low = part.to_ascii_lowercase();
        if low.contains("idle") {
            let num_str = part
                .split_whitespace()
                .find_map(|tok| tok.strip_suffix('%'))?;
            if let Ok(v) = num_str.parse::<f64>() {
                idle_pct = Some(v);
            }
        }
    }
    idle_pct.map(|idle| clamp_pct(100.0 - idle))
}

#[allow(dead_code)]
pub(crate) fn parse_macos_vm_stat_available_mib(contents: &str) -> Option<u64> {
    let mut page_size: u64 = 4096;
    let mut free_pages: u64 = 0;
    let mut inactive_pages: u64 = 0;
    let mut speculative_pages: u64 = 0;
    let mut purgeable_pages: u64 = 0;
    let mut saw_any = false;
    for line in contents.lines() {
        if let Some(rest) = line.split("page size of ").nth(1) {
            if let Some(sz) = rest.split_whitespace().next().and_then(|s| s.parse::<u64>().ok()) {
                page_size = sz;
            }
            continue;
        }
        let Some((label, val_part)) = line.split_once(':') else {
            continue;
        };
        let pages = val_part
            .trim()
            .trim_end_matches('.')
            .parse::<u64>()
            .unwrap_or(0);
        match label.trim() {
            "Pages free" => {
                free_pages = pages;
                saw_any = true;
            }
            "Pages inactive" => {
                inactive_pages = pages;
                saw_any = true;
            }
            "Pages speculative" => {
                speculative_pages = pages;
                saw_any = true;
            }
            "Pages purgeable" => {
                purgeable_pages = pages;
                saw_any = true;
            }
            _ => {}
        }
    }
    if !saw_any {
        return None;
    }
    let avail_bytes = (free_pages + inactive_pages + speculative_pages + purgeable_pages)
        .saturating_mul(page_size);
    Some(avail_bytes / (1024 * 1024))
}

fn sample_linux_cpu_percent() -> Option<f64> {
    let s1 = std::fs::read_to_string("/proc/stat").ok()?;
    let (idle1, total1) = parse_proc_stat_cpu_totals(&s1)?;
    std::thread::sleep(Duration::from_millis(120));
    let s2 = std::fs::read_to_string("/proc/stat").ok()?;
    let (idle2, total2) = parse_proc_stat_cpu_totals(&s2)?;
    let d_total = total2.saturating_sub(total1);
    let d_idle = idle2.saturating_sub(idle1);
    if d_total == 0 {
        return Some(0.0);
    }
    let busy = d_total.saturating_sub(d_idle);
    Some(clamp_pct((busy as f64 / d_total as f64) * 100.0))
}

fn read_linux_loadavg() -> (Option<f64>, Option<f64>, Option<f64>) {
    let Ok(raw) = std::fs::read_to_string("/proc/loadavg") else {
        return (None, None, None);
    };
    let mut parts = raw.split_whitespace();
    let l1 = parts
        .next()
        .and_then(|s| s.parse::<f64>().ok())
        .map(|v| (v * 100.0).round() / 100.0);
    let l5 = parts
        .next()
        .and_then(|s| s.parse::<f64>().ok())
        .map(|v| (v * 100.0).round() / 100.0);
    let l15 = parts
        .next()
        .and_then(|s| s.parse::<f64>().ok())
        .map(|v| (v * 100.0).round() / 100.0);
    (l1, l5, l15)
}

pub(crate) fn parse_proc_meminfo(contents: &str) -> (u64, u64, u64, u64) {
    let mut mem_total_kib = 0u64;
    let mut mem_avail_kib = 0u64;
    let mut mem_free_kib = 0u64;
    let mut swap_total_kib = 0u64;
    let mut swap_free_kib = 0u64;

    for line in contents.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let val = rest
            .split_whitespace()
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        match key.trim() {
            "MemTotal" => mem_total_kib = val,
            "MemAvailable" => mem_avail_kib = val,
            "MemFree" => mem_free_kib = val,
            "SwapTotal" => swap_total_kib = val,
            "SwapFree" => swap_free_kib = val,
            _ => {}
        }
    }
    if mem_avail_kib == 0 {
        mem_avail_kib = mem_free_kib;
    }
    let swap_used_kib = swap_total_kib.saturating_sub(swap_free_kib);
    (
        mem_total_kib / 1024,
        mem_avail_kib / 1024,
        swap_total_kib / 1024,
        swap_used_kib / 1024,
    )
}

fn read_linux_meminfo() -> (u64, u64, u64, u64) {
    match std::fs::read_to_string("/proc/meminfo") {
        Ok(raw) => parse_proc_meminfo(&raw),
        Err(_) => (0, 0, 0, 0),
    }
}

pub(crate) fn parse_df_kp_output(stdout: &str) -> Option<anvil_protocol::DiskSpaceStats> {
    // POSIX `df -kP <path>` output:
    // Filesystem 1024-blocks Used Available Capacity Mounted on
    // /dev/sdd   1055762868  902912060 99147336 91% /
    // Locate the `%` capacity token so filesystem names containing spaces still parse cleanly.
    let data_line = stdout.lines().skip(1).find(|l| !l.trim().is_empty())?;
    let cols: Vec<&str> = data_line.split_whitespace().collect();
    if cols.len() < 5 {
        return None;
    }
    let cap_idx = cols
        .iter()
        .rposition(|c| c.ends_with('%') && c[..c.len() - 1].chars().all(|ch| ch.is_ascii_digit()))
        .unwrap_or(4);
    if cap_idx < 4 {
        return None;
    }
    let total_kib = cols[cap_idx - 3].parse::<u64>().ok()?;
    let used_kib = cols[cap_idx - 2].parse::<u64>().ok()?;
    let avail_kib = cols[cap_idx - 1].parse::<u64>().ok()?;
    Some(anvil_protocol::compute_disk_space_stats(
        total_kib.saturating_mul(1024),
        used_kib.saturating_mul(1024),
        avail_kib.saturating_mul(1024),
    ))
}

fn read_df_disk_usage(path: &Path) -> Option<anvil_protocol::DiskSpaceStats> {
    let out = std::process::Command::new("df")
        .arg("-kP")
        .arg(path)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_df_kp_output(&String::from_utf8_lossy(&out.stdout))
}

#[derive(Debug, Clone)]
struct AlertTrackState {
    consecutive_breaches: u8,
    armed: bool,
    last_fired_at: Option<std::time::Instant>,
}

impl Default for AlertTrackState {
    fn default() -> Self {
        Self {
            consecutive_breaches: 0,
            armed: true,
            last_fired_at: None,
        }
    }
}

/// Pure, deterministic, zero-LLM threshold evaluator with consecutive-sample confirmation,
/// recovery hysteresis, and per-alert cooldown so transient spikes never trigger noisy wakeups.
#[derive(Debug, Default)]
pub struct TelemetryThresholdWatcher {
    alerts: HashMap<String, AlertTrackState>,
}

impl TelemetryThresholdWatcher {
    pub fn new() -> Self {
        Self::default()
    }

    /// Evaluate one metric against an alert condition (`is_breached`) and a hysteresis recovery
    /// condition (`is_recovered`). Returns `true` only on a confirmed `OK -> BREACHED` firing
    /// outside cooldown.
    fn step_alert(
        &mut self,
        alert_key: &str,
        is_breached: bool,
        is_recovered: bool,
        required_samples: u8,
        cooldown: Duration,
        now: std::time::Instant,
    ) -> bool {
        let st = self.alerts.entry(alert_key.to_string()).or_default();
        if is_breached {
            st.consecutive_breaches = st.consecutive_breaches.saturating_add(1);
            let enough_samples = st.consecutive_breaches >= required_samples.max(1);
            let cooldown_elapsed = st
                .last_fired_at
                .is_none_or(|prev| now.saturating_duration_since(prev) >= cooldown);
            if st.armed && enough_samples && cooldown_elapsed {
                st.armed = false;
                st.last_fired_at = Some(now);
                return true;
            }
            false
        } else {
            st.consecutive_breaches = 0;
            if is_recovered {
                st.armed = true;
            }
            false
        }
    }

    /// Deterministically check all online nodes' disk free %, RAM used %, and CPU used % against
    /// `cfg`. Returns only newly confirmed threshold breaches.
    pub fn evaluate_resources(
        &mut self,
        cfg: &TelemetryWatchConfig,
        snap: &ClusterResourcesSnapshot,
        now: std::time::Instant,
    ) -> Vec<TelemetryThresholdBreach> {
        if !cfg.enabled {
            return Vec::new();
        }
        let cfg = cfg.clone().clamped();
        let cooldown = Duration::from_secs(cfg.cooldown_secs);
        let req = cfg.consecutive_samples_required;
        let buf = cfg.hysteresis_buffer_percent;
        let mut breaches = Vec::new();
        // AA-011: Deduplicate shared-host CPU & RAM alert keys by physical_host_id so sibling
        // WSL2 distros (e.g. Ubuntu + Arch) do not emit duplicate CPU/RAM alerts while keeping
        // independent per-node disk_low alerts.
        let mut evaluated_mem_hosts = std::collections::HashSet::<String>::new();
        let mut evaluated_cpu_hosts = std::collections::HashSet::<String>::new();

        for node in &snap.nodes {
            if !node.online {
                continue;
            }
            let host_key = node
                .physical_host_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&node.node_id)
                .to_string();
            let host_subject = if node.shared_hardware_peers.is_empty() {
                node.node_label.clone()
            } else {
                node.physical_host_label
                    .clone()
                    .unwrap_or_else(|| format!("{} (+{})", node.node_label, node.shared_hardware_peers.join(", ")))
            };

            // 1. Low disk free % (strictly per-node; evaluate exact available_bytes / total_bytes
            // BEFORE rounding so boundary cases like 7.96% never escape a < 8.0% threshold; ANV-34).
            if cfg.disk_free_warn_percent > 0.0
                && let Some(free_pct_exact) = node.canonical_disk_available_percent_exact()
            {
                let free_pct_display = node
                    .canonical_disk_available_percent()
                    .unwrap_or(free_pct_exact);
                let key = format!("disk_low:{}", node.node_id);
                let breached = free_pct_exact < cfg.disk_free_warn_percent;
                let recovered = free_pct_exact >= cfg.disk_free_warn_percent + buf;
                if self.step_alert(&key, breached, recovered, req, cooldown, now) {
                    let reserved_gib = node.canonical_disk_reserved_gib();
                    let reserved_note = if reserved_gib >= 0.5 {
                        format!(", {reserved_gib:.1} GiB reserved")
                    } else {
                        String::new()
                    };
                    let used_note = node
                        .canonical_disk_actual_used_percent()
                        .map(|u| format!(", {u:.1}% used"))
                        .unwrap_or_default();
                    breaches.push(TelemetryThresholdBreach {
                        alert_key: key,
                        kind: "disk_low".to_string(),
                        subject: node.node_label.clone(),
                        measured_percent: free_pct_display,
                        threshold_percent: cfg.disk_free_warn_percent,
                        detail: format!(
                            "Node `{}` disk available dropped to {:.1}% ({:.1} GiB available / {:.1} GiB total{}{} on {}, threshold < {:.1}%)",
                            node.node_label,
                            free_pct_display,
                            node.disk_available_gib,
                            node.disk_total_gib,
                            used_note,
                            reserved_note,
                            node.disk_path,
                            cfg.disk_free_warn_percent
                        ),
                    });
                }
            }

            // 2. High RAM usage % (deduplicated per physical host when nodes share RAM; AA-011)
            if cfg.mem_used_warn_percent > 0.0
                && node.mem_total_mib > 0
                && evaluated_mem_hosts.insert(host_key.clone())
            {
                let key = format!("memory_high:{host_key}");
                let breached = node.mem_used_percent > cfg.mem_used_warn_percent;
                let recovered = node.mem_used_percent <= (cfg.mem_used_warn_percent - buf).max(0.0);
                if self.step_alert(&key, breached, recovered, req, cooldown, now) {
                    breaches.push(TelemetryThresholdBreach {
                        alert_key: key,
                        kind: "memory_high".to_string(),
                        subject: host_subject.clone(),
                        measured_percent: node.mem_used_percent,
                        threshold_percent: cfg.mem_used_warn_percent,
                        detail: format!(
                            "Host `{}` RAM usage sustained at {:.1}% ({:.1}/{:.1} GiB used, {} active builders, threshold > {:.1}%)",
                            host_subject,
                            node.mem_used_percent,
                            node.mem_used_mib as f64 / 1024.0,
                            node.mem_total_mib as f64 / 1024.0,
                            node.active_builders,
                            cfg.mem_used_warn_percent
                        ),
                    });
                }
            }

            // 3. Sustained high CPU % (deduplicated per physical host when nodes share CPU; AA-011)
            if cfg.cpu_used_warn_percent > 0.0
                && let Some(cpu_pct) = node.cpu_usage_percent
                && evaluated_cpu_hosts.insert(host_key.clone())
            {
                let key = format!("cpu_high:{host_key}");
                let breached = cpu_pct > cfg.cpu_used_warn_percent;
                let recovered = cpu_pct <= (cfg.cpu_used_warn_percent - buf).max(0.0);
                if self.step_alert(&key, breached, recovered, req, cooldown, now) {
                    let load_str = node
                        .load_avg_1m
                        .map(|l| format!("load1={l:.2}"))
                        .unwrap_or_else(|| "load=n/a".to_string());
                    breaches.push(TelemetryThresholdBreach {
                        alert_key: key,
                        kind: "cpu_high".to_string(),
                        subject: host_subject.clone(),
                        measured_percent: cpu_pct,
                        threshold_percent: cfg.cpu_used_warn_percent,
                        detail: format!(
                            "Host `{}` CPU sustained at {:.1}% ({}, {} vCPU, {} active builders, threshold > {:.1}%)",
                            host_subject,
                            cpu_pct,
                            load_str,
                            node.logical_cpus,
                            node.active_builders,
                            cfg.cpu_used_warn_percent
                        ),
                    });
                }
            }
        }

        breaches
    }

    /// Deterministically check all `"ok"` subscription quota windows against
    /// `cfg.quota_remaining_warn_percent`. Returns only newly confirmed threshold breaches.
    pub fn evaluate_quotas(
        &mut self,
        cfg: &TelemetryWatchConfig,
        snap: &SubscriptionQuotasSnapshot,
        now: std::time::Instant,
    ) -> Vec<TelemetryThresholdBreach> {
        if !cfg.enabled || cfg.quota_remaining_warn_percent <= 0.0 {
            return Vec::new();
        }
        let cfg = cfg.clone().clamped();
        let cooldown = Duration::from_secs(cfg.cooldown_secs);
        let req = cfg.consecutive_samples_required;
        let buf = cfg.hysteresis_buffer_percent;
        let mut breaches = Vec::new();

        for sub in &snap.subscriptions {
            if sub.status != "ok" {
                continue;
            }
            for w in &sub.windows {
                if !w.metered {
                    continue;
                }
                let key = format!("quota_low:{}:{}", sub.provider, w.id);
                let breached = w.remaining_percent < cfg.quota_remaining_warn_percent;
                let recovered = w.remaining_percent >= cfg.quota_remaining_warn_percent + buf;
                if self.step_alert(&key, breached, recovered, req, cooldown, now) {
                    let reset_part = w
                        .resets_at
                        .as_deref()
                        .map(|r| format!(", resets {r}"))
                        .unwrap_or_default();
                    breaches.push(TelemetryThresholdBreach {
                        alert_key: key,
                        kind: "quota_low".to_string(),
                        subject: format!("{}/{}", sub.provider, w.id),
                        measured_percent: w.remaining_percent,
                        threshold_percent: cfg.quota_remaining_warn_percent,
                        detail: format!(
                            "{} `{}` ({}) dropped to {:.1}% remaining (threshold < {:.1}%{})",
                            sub.display_name,
                            w.label,
                            sub.harnesses.join("/"),
                            w.remaining_percent,
                            cfg.quota_remaining_warn_percent,
                            reset_part
                        ),
                    });
                }
            }
        }

        breaches
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_agy_codex_and_claude_quota_payloads_accurately() {
        let now = DateTime::parse_from_rfc3339("2026-12-11T06:00:00Z")
            .unwrap()
            .with_timezone(&Utc);

        let agy_raw = r#"{
            "status":"SUCCESS",
            "command":{
                "name":"usage",
                "data":{
                    "groups":[
                        {
                            "name":"Gemini Models",
                            "description":"Models within this group: Gemini 4 Neon, Gemini 4 Carbon, Gemini 4 Hydrogen",
                            "buckets":[
                                {"id":"gemini-weekly","window":"weekly","remaining_fraction":0.9267,"reset_time":"2026-12-16T22:21:18Z"},
                                {"id":"gemini-5h","window":"5h","remaining_fraction":0.9879,"reset_time":"2026-12-11T09:49:27Z"}
                            ]
                        },
                        {
                            "name":"Claude and GPT models",
                            "description":"Models within this group: Claude Opus 5.5, Claude Sonnet 5.5",
                            "buckets":[
                                {"id":"3p-weekly","window":"weekly","remaining_fraction":1.0},
                                {"id":"3p-5h","window":"5h","remaining_fraction":0.995}
                            ]
                        }
                    ]
                }
            }
        }"#;
        let pools = parse_agy_usage_json(agy_raw, "ubuntu-wsl", now);
        assert_eq!(pools.len(), 2);
        let g = &pools[0];
        assert_eq!(g.provider, "google-ai-ultra");
        assert_eq!(g.status, "ok");
        assert_eq!(g.harnesses, vec!["agy"]);
        assert_eq!(g.windows.len(), 2);
        assert_eq!(g.windows[0].remaining_percent, 92.7);
        assert_eq!(g.windows[0].used_percent, 7.3);
        assert_eq!(g.windows[1].remaining_percent, 98.8);
        assert_eq!(g.model_availability.get("gemini-4-neon"), Some(&true));

        let agy_3p = &pools[1];
        assert_eq!(agy_3p.provider, "antigravity-3p");
        assert_eq!(agy_3p.status, "ok");
        assert_eq!(agy_3p.harnesses, vec!["agy"]);
        assert_eq!(agy_3p.windows.len(), 2);
        assert_eq!(agy_3p.windows[0].id, "3p-weekly");
        assert_eq!(agy_3p.windows[0].remaining_percent, 100.0);
        assert_eq!(agy_3p.windows[1].remaining_percent, 99.5);
        assert_eq!(agy_3p.model_availability.get("claude-opus-5-5"), Some(&true));
        assert_eq!(agy_3p.model_availability.get("claude-sonnet-5-5"), Some(&true));

        let agy_56_raw = r#"{
            "status":"SUCCESS",
            "command":{
                "name":"usage",
                "data":{
                    "groups":[{
                        "name":"Claude and GPT models",
                        "description":"Models within this group: Claude Opus 5.6, Claude Opus 5.5, Claude Sonnet 5.5",
                        "buckets":[{"id":"3p-weekly","window":"weekly","remaining_fraction":0.9}]
                    }]
                }
            }
        }"#;
        let pools_56 = parse_agy_usage_json(agy_56_raw, "ubuntu-wsl", now);
        assert_eq!(pools_56[0].model_availability.get("claude-opus-5-6"), Some(&true));
        assert_eq!(pools_56[0].model_availability.get("claude-opus-5-5"), Some(&true));

        let ext = build_google_ai_ultra_external_quota(
            Some(r#"{"google-ai-ultra":{"type":"oauth","access":"redacted","refresh":"redacted"}}"#),
            None,
            true,
            Some("user@gmail.com".into()),
            "ubuntu-wsl",
            now,
        );
        assert_eq!(ext.provider, "google-ai-ultra-external");
        assert_eq!(ext.status, "ok");
        assert_eq!(ext.harnesses, vec!["pi"]);
        assert_eq!(ext.windows.len(), 1);
        assert!(!ext.windows[0].metered);
        assert_eq!(
            ext.model_availability
                .get("google-ai-ultra/gemini-3.5-flash-lite"),
            Some(&true)
        );
        assert!(
            ext.pool_note
                .as_deref()
                .unwrap_or("")
                .contains("pi-web-access")
        );

        let ext_unconf =
            build_google_ai_ultra_external_quota(Some(r#"{}"#), None, false, None, "archlinux", now);
        assert_eq!(ext_unconf.provider, "google-ai-ultra-external");
        assert_eq!(ext_unconf.status, "unconfigured");

        // Observed 429 hard-quota exhaustion MUST turn unmetered 100% into metered 0% AND win
        // cluster merge over a sibling peer still reporting unmetered 100%!
        let mut ext_exhausted = ext.clone();
        let rec = anvil_categorizer::ProviderExhaustionRecord {
            pool: "google-ai-ultra-external".into(),
            severity: anvil_categorizer::ExhaustionSeverity::HardQuota,
            reason: "429 You've reached your monthly Google AI Ultra allowance in third-party apps.".into(),
            observed_at_epoch_secs: now.timestamp().max(0) as u64,
            cooldown_until_epoch_secs: (now.timestamp().max(0) as u64) + 3600,
            credential_stamp: None,
        };
        apply_observed_exhaustion_to_subscription(&mut ext_exhausted, &rec, now);
        assert_eq!(ext_exhausted.status, "ok");
        assert!(ext_exhausted.windows[0].metered);
        assert_eq!(ext_exhausted.windows[0].remaining_percent, 0.0);
        assert_eq!(ext_exhausted.windows[0].used_percent, 100.0);
        assert_eq!(
            ext_exhausted
                .model_availability
                .get("google-ai-ultra/gemini-4-neon"),
            Some(&false)
        );

        // Observed AuthError MUST turn file-only `ok` into `error` and mark models unavailable.
        let mut ext_auth_broken = ext.clone();
        let auth_rec = anvil_categorizer::ProviderExhaustionRecord {
            pool: "google-ai-ultra-external".into(),
            severity: anvil_categorizer::ExhaustionSeverity::AuthError,
            reason: "OAuth refresh failed for google-ai-ultra: Your Google AI Ultra plan sign-in is no longer valid. Run /login to sign in again.".into(),
            observed_at_epoch_secs: now.timestamp().max(0) as u64,
            cooldown_until_epoch_secs: (now.timestamp().max(0) as u64) + 3600,
            credential_stamp: Some("100:0:512".into()),
        };
        apply_observed_auth_error_to_subscription(&mut ext_auth_broken, &auth_rec, now);
        assert_eq!(ext_auth_broken.status, "error");
        assert!(
            ext_auth_broken
                .error
                .as_deref()
                .unwrap_or("")
                .contains("OAuth refresh failed")
        );
        assert_eq!(
            ext_auth_broken
                .model_availability
                .get("google-ai-ultra/gemini-4-neon"),
            Some(&false)
        );
        let mut peer_unmetered = ext.clone();
        peer_unmetered.source_node = "archlinux".into();
        let merged = merge_cluster_subscription_quotas(vec![peer_unmetered, ext_exhausted]);
        assert_eq!(merged.len(), 1);
        assert!(merged[0].windows[0].metered);
        assert_eq!(merged[0].windows[0].remaining_percent, 0.0);
        assert_eq!(merged[0].source_node, "ubuntu-wsl");

        let codex_val: Value = serde_json::json!({
            "email": "user@example.com",
            "plan_type": "pro",
            "rate_limit": {
                "primary_window": {
                    "used_percent": 12.5,
                    "limit_window_seconds": 604800,
                    "reset_after_seconds": 500000,
                    "reset_at": 1797516012
                },
                "secondary_window": null
            },
            "credits": { "balance": "10160.3878" },
            "model_usage": { "gpt-6-astra": { "available": true } }
        });
        let c = parse_codex_wham_usage_json(&codex_val, "ubuntu-wsl", now);
        assert_eq!(c.status, "ok");
        assert_eq!(c.plan.as_deref(), Some("pro"));
        assert_eq!(c.windows.len(), 1);
        assert_eq!(c.windows[0].window, "weekly");
        assert_eq!(c.windows[0].remaining_percent, 87.5);
        assert_eq!(c.credits_balance, Some(10160.39));
        assert_eq!(c.model_availability.get("gpt-6-astra"), Some(&true));

        let claude_val: Value = serde_json::json!({
            "five_hour": { "utilization": 0.0, "utilization_precise": 0.0, "resets_at": null },
            "seven_day": { "utilization": 18.0, "utilization_precise": 17.3, "resets_at": "2026-12-12T19:59:59Z" }
        });
        let a = parse_claude_oauth_usage_json(&claude_val, Some("pro".into()), "ubuntu-wsl", now);
        assert_eq!(a.status, "ok");
        assert_eq!(a.windows.len(), 2);
        assert_eq!(a.windows[0].remaining_percent, 100.0);
        assert_eq!(a.windows[1].remaining_percent, 82.7);
    }

    #[test]
    fn merges_cluster_quotas_preferring_ok_nodes_over_unconfigured_peers() {
        let now = Utc::now().to_rfc3339();
        let unconf = SubscriptionQuotaDto {
            provider: "anthropic-claude".into(),
            display_name: "Anthropic Claude".into(),
            harnesses: vec!["claude".into()],
            plan: None,
            account: None,
            source_node: "archlinux".into(),
            status: "unconfigured".into(),
            windows: vec![],
            credits_balance: None,
            model_availability: BTreeMap::new(),
            pool_note: None,
            error: Some("no creds".into()),
            fetched_at: now.clone(),
        };
        let ok = SubscriptionQuotaDto {
            source_node: "ubuntu-wsl".into(),
            status: "ok".into(),
            windows: vec![QuotaWindowDto {
                id: "claude-seven_day".into(),
                label: "7-Day All Models".into(),
                window: "weekly".into(),
                remaining_percent: 82.7,
                used_percent: 17.3,
                metered: true,
                resets_at: None,
                reset_after_secs: None,
                limit_dollars: None,
                used_dollars: None,
                remaining_dollars: None,
                note: None,
            }],
            error: None,
            ..unconf.clone()
        };
        let merged = merge_cluster_subscription_quotas(vec![unconf, ok]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].status, "ok");
        assert_eq!(merged[0].source_node, "ubuntu-wsl");
    }

    #[test]
    fn parses_linux_proc_and_df_metrics() {
        let (idle, total) =
            parse_proc_stat_cpu_totals("cpu  100 20 80 800 50 0 0 0 0 0\n").unwrap();
        assert_eq!(idle, 850);
        assert_eq!(total, 1050);

        let mem = parse_proc_meminfo(
            "MemTotal:       65011712 kB\nMemFree:        10485760 kB\nMemAvailable:   51380224 kB\nSwapTotal:      16777216 kB\nSwapFree:       16674816 kB\n",
        );
        assert_eq!(mem, (63488, 50176, 16384, 100));

        let df = parse_df_kp_output(
            "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/sdd 1048576000 943718400 104857600 90% /\n",
        )
        .unwrap();
        assert_eq!(df.total_gib, 1000.0);
        assert_eq!(df.used_gib, 900.0);
        assert_eq!(df.available_gib, 100.0);
        assert_eq!(df.reserved_gib, 0.0);
        assert_eq!(df.available_percent, 10.0);
        assert_eq!(df.effective_used_percent, 90.0);

        // AA-009: ext4 5.1% root-reserved blocks fixture (0.6% actually available, NOT 5.7%!)
        let df_ext4 = parse_df_kp_output(
            "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/sdd 1055762868 995580000 6334577 100% /\n",
        )
        .unwrap();
        assert_eq!(df_ext4.available_percent, 0.6);
        assert_eq!(df_ext4.effective_used_percent, 99.4);
        assert!(df_ext4.reserved_bytes > 50 * 1024 * 1024 * 1024);

        // AA-009: Verify live host `df -kP /` agrees with read_df_disk_usage(/)!
        if let Some(live) = read_df_disk_usage(Path::new("/")) {
            let out = std::process::Command::new("df")
                .args(["-kP", "/"])
                .output()
                .expect("run df -kP /");
            assert!(out.status.success());
            let expected = parse_df_kp_output(&String::from_utf8_lossy(&out.stdout)).unwrap();
            assert!((live.available_percent - expected.available_percent).abs() <= 0.2);
            assert_eq!(
                live.reserved_bytes,
                live.total_bytes
                    .saturating_sub(live.used_bytes.saturating_add(live.available_bytes))
            );
        }
    }

    #[test]
    fn aa009_disk_low_watcher_accounts_for_reserved_blocks_and_tests_warning_and_recovery_thresholds() {
        let mut watcher = TelemetryThresholdWatcher::new();
        let cfg = TelemetryWatchConfig {
            enabled: true,
            quota_remaining_warn_percent: 15.0,
            disk_free_warn_percent: 5.0,
            mem_used_warn_percent: 95.0,
            cpu_used_warn_percent: 95.0,
            consecutive_samples_required: 2,
            hysteresis_buffer_percent: 5.0,
            cooldown_secs: 600,
            ..TelemetryWatchConfig::default()
        };
        let t0 = std::time::Instant::now();
        // Construct snapshot with ext4 5% reserved space: total=1000 GiB, reserved=51 GiB
        let mk_disk = |avail_gib: f64| {
            let total_bytes = (1000.0 * 1024.0 * 1024.0 * 1024.0) as u64;
            let avail_bytes = (avail_gib * 1024.0 * 1024.0 * 1024.0) as u64;
            let reserved_bytes = (51.0 * 1024.0 * 1024.0 * 1024.0) as u64;
            let used_bytes = total_bytes.saturating_sub(avail_bytes + reserved_bytes);
            let st = anvil_protocol::compute_disk_space_stats(total_bytes, used_bytes, avail_bytes);
            ClusterResourcesSnapshot {
                sampled_at: Utc::now().to_rfc3339(),
                nodes: vec![NodeResourceSnapshot {
                    node_id: "node-ubuntu".into(),
                    node_label: "ubuntu-wsl".into(),
                    role: "leader".into(),
                    online: true,
                    logical_cpus: 24,
                    cpu_usage_percent: Some(10.0),
                    load_avg_1m: Some(1.0),
                    load_avg_5m: Some(1.0),
                    load_avg_15m: Some(1.0),
                    mem_total_mib: 64000,
                    mem_used_mib: 16000,
                    mem_available_mib: 48000,
                    mem_used_percent: 25.0,
                    swap_total_mib: 16000,
                    swap_used_mib: 0,
                    disk_path: "/".into(),
                    disk_total_gib: st.total_gib,
                    disk_used_gib: st.used_gib,
                    disk_available_gib: st.available_gib,
                    disk_used_percent: st.effective_used_percent,
                    disk_total_bytes: st.total_bytes,
                    disk_used_bytes: st.used_bytes,
                    disk_available_bytes: st.available_bytes,
                    disk_reserved_bytes: st.reserved_bytes,
                    disk_available_percent: st.available_percent,
                    disk_actual_used_percent: Some(st.actual_used_percent),
                    active_builders: 0,
                    active_builders_known: true,
                    active_harnesses: Vec::new(),
                    active_builder_entries: Vec::new(),
                    physical_host_id: Some("wsl2-shared-1".into()),
                    physical_host_label: Some("WSL2 Shared VM".into()),
                    shared_hardware_peers: Vec::new(),
                    sampled_at: Utc::now().to_rfc3339(),
                    error: None,
                }],
                shared_host_pools: Vec::new(),
            }
        };

        // 0.6% available (6 GiB / 1000 GiB, with 51 GiB reserved -> naive used/total would say 5.7% free!)
        // Must breach < 5.0% after 2 consecutive samples and report ~0.6%, NOT 5.7%!
        assert!(watcher.evaluate_resources(&cfg, &mk_disk(6.0), t0).is_empty());
        let fired = watcher.evaluate_resources(&cfg, &mk_disk(6.0), t0 + Duration::from_secs(30));
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].kind, "disk_low");
        assert!((fired[0].measured_percent - 0.6).abs() < 0.05);

        // Inside hysteresis band (7.5% free: >= 5.0% warn, < 10.0% recovery) -> stays disarmed!
        assert!(
            watcher
                .evaluate_resources(&cfg, &mk_disk(75.0), t0 + Duration::from_secs(700))
                .is_empty()
        );
        // Dropping back to 2% before full recovery must NOT re-fire!
        assert!(
            watcher
                .evaluate_resources(&cfg, &mk_disk(20.0), t0 + Duration::from_secs(730))
                .is_empty()
        );
        assert!(
            watcher
                .evaluate_resources(&cfg, &mk_disk(20.0), t0 + Duration::from_secs(760))
                .is_empty()
        );

        // Full recovery (>= 10.0% free) re-arms alert; next sustained drop after cooldown fires again!
        assert!(
            watcher
                .evaluate_resources(&cfg, &mk_disk(120.0), t0 + Duration::from_secs(800))
                .is_empty()
        );
        assert!(
            watcher
                .evaluate_resources(&cfg, &mk_disk(20.0), t0 + Duration::from_secs(830))
                .is_empty()
        );
        let refired = watcher.evaluate_resources(&cfg, &mk_disk(20.0), t0 + Duration::from_secs(860));
        assert_eq!(refired.len(), 1);
        assert_eq!(refired[0].kind, "disk_low");
        assert!((refired[0].measured_percent - 2.0).abs() < 0.05);
    }

    #[test]
    fn threshold_watcher_requires_sustained_samples_respects_hysteresis_and_cooldown() {
        let mut watcher = TelemetryThresholdWatcher::new();
        let cfg = TelemetryWatchConfig {
            enabled: true,
            quota_remaining_warn_percent: 15.0,
            disk_free_warn_percent: 8.0,
            mem_used_warn_percent: 88.0,
            cpu_used_warn_percent: 90.0,
            consecutive_samples_required: 2,
            hysteresis_buffer_percent: 5.0,
            cooldown_secs: 600,
            ..TelemetryWatchConfig::default()
        };
        let t0 = std::time::Instant::now();
        let mk_res = |cpu: f64, disk_used: f64| ClusterResourcesSnapshot {
            sampled_at: Utc::now().to_rfc3339(),
            nodes: vec![NodeResourceSnapshot {
                node_id: "node-ubuntu".into(),
                node_label: "ubuntu-wsl".into(),
                role: "leader".into(),
                online: true,
                logical_cpus: 24,
                cpu_usage_percent: Some(cpu),
                load_avg_1m: Some(12.0),
                load_avg_5m: Some(8.0),
                load_avg_15m: Some(4.0),
                mem_total_mib: 64000,
                mem_used_mib: 16000,
                mem_available_mib: 48000,
                mem_used_percent: 25.0,
                swap_total_mib: 16000,
                swap_used_mib: 0,
                disk_path: "/".into(),
                disk_total_gib: 1000.0,
                disk_used_gib: disk_used * 10.0,
                disk_available_gib: (100.0 - disk_used) * 10.0,
                disk_used_percent: disk_used,
                disk_total_bytes: 0,
                disk_used_bytes: 0,
                disk_available_bytes: 0,
                disk_reserved_bytes: 0,
                disk_available_percent: 100.0 - disk_used,
                disk_actual_used_percent: Some(disk_used),
                active_builders: 1,
                active_builders_known: true,
                active_harnesses: vec!["codex".into()],
                active_builder_entries: Vec::new(),
                physical_host_id: Some("wsl2-shared-1".into()),
                physical_host_label: Some("WSL2 Shared VM".into()),
                shared_hardware_peers: Vec::new(),
                sampled_at: Utc::now().to_rfc3339(),
                error: None,
            }],
            shared_host_pools: Vec::new(),
        };

        // 1st transient CPU spike (95%) must NOT fire yet (requires 2 consecutive samples).
        assert!(watcher.evaluate_resources(&cfg, &mk_res(95.0, 90.0), t0).is_empty());
        // Recovery sample resets streak -> still 0 breaches.
        assert!(
            watcher
                .evaluate_resources(&cfg, &mk_res(40.0, 90.0), t0 + Duration::from_secs(30))
                .is_empty()
        );
        // 2 consecutive sustained CPU spikes (94%, 96%) fire EXACTLY ONCE.
        assert!(
            watcher
                .evaluate_resources(&cfg, &mk_res(94.0, 90.0), t0 + Duration::from_secs(60))
                .is_empty()
        );
        let fired = watcher.evaluate_resources(&cfg, &mk_res(96.0, 90.0), t0 + Duration::from_secs(90));
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].kind, "cpu_high");
        assert_eq!(fired[0].subject, "ubuntu-wsl");

        // 3rd sustained spike stays suppressed (disarmed + within cooldown).
        assert!(
            watcher
                .evaluate_resources(&cfg, &mk_res(97.0, 90.0), t0 + Duration::from_secs(120))
                .is_empty()
        );

        // Partial dip to 87% is inside the 5% hysteresis buffer (threshold 90 - 5 = 85), so still disarmed!
        assert!(
            watcher
                .evaluate_resources(&cfg, &mk_res(87.0, 90.0), t0 + Duration::from_secs(800))
                .is_empty()
        );
        assert!(
            watcher
                .evaluate_resources(&cfg, &mk_res(95.0, 90.0), t0 + Duration::from_secs(830))
                .is_empty()
        );
        assert!(
            watcher
                .evaluate_resources(&cfg, &mk_res(96.0, 90.0), t0 + Duration::from_secs(860))
                .is_empty()
        );

        // Clean recovery to 80% (<= 85%) re-arms; once cooldown elapsed, 2 sustained spikes fire again.
        assert!(
            watcher
                .evaluate_resources(&cfg, &mk_res(80.0, 90.0), t0 + Duration::from_secs(900))
                .is_empty()
        );
        assert!(
            watcher
                .evaluate_resources(&cfg, &mk_res(95.0, 90.0), t0 + Duration::from_secs(930))
                .is_empty()
        );
        let refired =
            watcher.evaluate_resources(&cfg, &mk_res(96.0, 90.0), t0 + Duration::from_secs(960));
        assert_eq!(refired.len(), 1);
        assert_eq!(refired[0].kind, "cpu_high");

        // Quota breach test: Claude drops to 12.0% (< 15%) across 2 consecutive checks.
        let mk_quota = |rem: f64| SubscriptionQuotasSnapshot {
            fetched_at: Utc::now().to_rfc3339(),
            cached: false,
            subscriptions: vec![SubscriptionQuotaDto {
                provider: "anthropic-claude".into(),
                display_name: "Anthropic Claude".into(),
                harnesses: vec!["claude".into()],
                plan: Some("pro".into()),
                account: None,
                source_node: "ubuntu-wsl".into(),
                status: "ok".into(),
                windows: vec![QuotaWindowDto {
                    id: "claude-seven_day".into(),
                    label: "7-Day All Models".into(),
                    window: "weekly".into(),
                    remaining_percent: rem,
                    used_percent: 100.0 - rem,
                    metered: true,
                    resets_at: Some("2026-12-12T20:00:00Z".into()),
                    reset_after_secs: Some(36000),
                    limit_dollars: None,
                    used_dollars: None,
                    remaining_dollars: None,
                    note: None,
                }],
                credits_balance: None,
                model_availability: BTreeMap::new(),
                pool_note: None,
                error: None,
                fetched_at: Utc::now().to_rfc3339(),
            }],
        };
        assert!(watcher.evaluate_quotas(&cfg, &mk_quota(12.0), t0).is_empty());
        let qfired = watcher.evaluate_quotas(&cfg, &mk_quota(11.5), t0 + Duration::from_secs(300));
        assert_eq!(qfired.len(), 1);
        assert_eq!(qfired[0].kind, "quota_low");
        assert_eq!(qfired[0].subject, "anthropic-claude/claude-seven_day");
    }

    #[test]
    fn aa011_shared_wsl_host_deduplicates_cpu_ram_retains_independent_disks_and_deduplicates_alerts() {
        let mut nodes = vec![
            NodeResourceSnapshot {
                node_id: "node-ubuntu".into(),
                node_label: "ubuntu-wsl".into(),
                role: "leader".into(),
                online: true,
                logical_cpus: 24,
                cpu_usage_percent: Some(95.0),
                load_avg_1m: Some(18.0),
                load_avg_5m: None,
                load_avg_15m: None,
                mem_total_mib: 64200,
                mem_used_mib: 59000,
                mem_available_mib: 5200,
                mem_used_percent: 91.9,
                swap_total_mib: 16000,
                swap_used_mib: 0,
                disk_path: "/".into(),
                disk_total_gib: 1006.9,
                disk_used_gib: 949.0,
                disk_available_gib: 5.7,
                disk_used_percent: 99.4,
                disk_total_bytes: 0,
                disk_used_bytes: 0,
                disk_available_bytes: 0,
                disk_reserved_bytes: 0,
                disk_available_percent: 0.6,
                disk_actual_used_percent: Some(94.2),
                active_builders: 1,
                active_builders_known: true,
                active_harnesses: vec!["pi".into()],
                active_builder_entries: Vec::new(),
                physical_host_id: Some("wsl2-abc123".into()),
                physical_host_label: Some("WSL2 Shared VM (DESKTOP)".into()),
                shared_hardware_peers: Vec::new(),
                sampled_at: Utc::now().to_rfc3339(),
                error: None,
            },
            NodeResourceSnapshot {
                node_id: "node-arch".into(),
                node_label: "archlinux".into(),
                role: "follower".into(),
                online: true,
                logical_cpus: 24,
                cpu_usage_percent: Some(94.0),
                load_avg_1m: Some(18.0),
                load_avg_5m: None,
                load_avg_15m: None,
                mem_total_mib: 64200,
                mem_used_mib: 59000,
                mem_available_mib: 5200,
                mem_used_percent: 91.9,
                swap_total_mib: 16000,
                swap_used_mib: 0,
                disk_path: "/".into(),
                disk_total_gib: 1006.9,
                disk_used_gib: 6.0,
                disk_available_gib: 950.0,
                disk_used_percent: 5.7,
                disk_total_bytes: 0,
                disk_used_bytes: 0,
                disk_available_bytes: 0,
                disk_reserved_bytes: 0,
                disk_available_percent: 94.3,
                disk_actual_used_percent: Some(0.6),
                active_builders: 2,
                active_builders_known: true,
                active_harnesses: vec!["codex".into()],
                active_builder_entries: Vec::new(),
                physical_host_id: Some("wsl2-abc123".into()),
                physical_host_label: Some("WSL2 Shared VM (DESKTOP)".into()),
                shared_hardware_peers: Vec::new(),
                sampled_at: Utc::now().to_rfc3339(),
                error: None,
            },
        ];

        let pools = compute_shared_host_pools(&mut nodes);
        assert_eq!(pools.len(), 1, "Ubuntu and Arch on same WSL2 host must collapse into 1 physical host pool");
        assert_eq!(pools[0].logical_cpus, 24, "CPU cores must NOT be double-counted (24, not 48)");
        assert_eq!(pools[0].mem_total_mib, 64200, "RAM must NOT be double-counted");
        assert_eq!(pools[0].combined_active_builders, 3, "combined builders must sum across sibling nodes (1 + 2 = 3)");
        assert_eq!(pools[0].independent_disks_count, 2, "independent VHDX disks must stay separate");
        assert_eq!(nodes[0].shared_hardware_peers, vec!["archlinux".to_string()]);
        assert_eq!(nodes[1].shared_hardware_peers, vec!["ubuntu-wsl".to_string()]);

        // Verify CPU/RAM alerts deduplicate by physical_host_id while disk_low stays strictly per-node!
        let snap = ClusterResourcesSnapshot {
            sampled_at: Utc::now().to_rfc3339(),
            nodes,
            shared_host_pools: pools,
        };
        let cfg = TelemetryWatchConfig {
            enabled: true,
            disk_free_warn_percent: 5.0,
            mem_used_warn_percent: 88.0,
            cpu_used_warn_percent: 90.0,
            consecutive_samples_required: 1,
            cooldown_secs: 600,
            ..TelemetryWatchConfig::default()
        };
        let mut watcher = TelemetryThresholdWatcher::new();
        let fired = watcher.evaluate_resources(&cfg, &snap, std::time::Instant::now());
        assert_eq!(fired.iter().filter(|b| b.kind == "disk_low").count(), 1, "only Ubuntu disk is low");
        assert_eq!(fired.iter().filter(|b| b.kind == "memory_high").count(), 1, "shared RAM must alert ONCE, not twice");
        assert_eq!(fired.iter().filter(|b| b.kind == "cpu_high").count(), 1, "shared CPU must alert ONCE, not twice");
    }

    #[test]
    fn anv34_reserved_blocks_1_5_gib_on_1006_9_gib_consistent_across_stats_watcher_and_pre_rounding() {
        // Exact ANV-34 repro: 1.5 GiB available on a 1,006.9 GiB filesystem with ~5% reserved blocks!
        let gib: f64 = 1024.0 * 1024.0 * 1024.0;
        let total_bytes = (1006.9 * gib).round() as u64;
        let avail_bytes = (1.5 * gib).round() as u64;
        let reserved_bytes = (50.8 * gib).round() as u64;
        let used_bytes = total_bytes.saturating_sub(avail_bytes + reserved_bytes);

        let st = anvil_protocol::compute_disk_space_stats(total_bytes, used_bytes, avail_bytes);
        // Must report ~0.1% available (NOT ~5.2% naive free!), while keeping actual_used_percent distinct (~94.8%)!
        assert!(
            (st.available_percent - 0.1).abs() < 0.06,
            "expected ~0.1% available, got {}",
            st.available_percent
        );
        assert!(
            st.actual_used_percent < 96.0 && st.actual_used_percent > 93.0,
            "actual_used_percent must stay distinct from reserved space, got {}",
            st.actual_used_percent
        );
        assert!(st.reserved_bytes > 0);

        // Pre-rounding threshold check: 7.96% exact available rounds to 8.0% for display,
        // but MUST still breach an 8.0% warning threshold BEFORE rounding!
        let pre_round_total = 100_000_000_000u64;
        let pre_round_avail = 7_960_000_000u64; // 7.96% exact
        let pre_st = anvil_protocol::compute_disk_space_stats(
            pre_round_total,
            pre_round_total - pre_round_avail,
            pre_round_avail,
        );
        assert_eq!(pre_st.available_percent, 8.0, "display rounds to 8.0%");
        assert!(pre_st.available_percent_exact < 8.0, "exact value must stay < 8.0%");

        let mut watcher = TelemetryThresholdWatcher::new();
        let cfg = TelemetryWatchConfig {
            enabled: true,
            disk_free_warn_percent: 8.0,
            consecutive_samples_required: 1,
            cooldown_secs: 600,
            ..TelemetryWatchConfig::default()
        };
        let snap = ClusterResourcesSnapshot {
            sampled_at: Utc::now().to_rfc3339(),
            nodes: vec![
                NodeResourceSnapshot {
                    node_id: "node-preround".into(),
                    node_label: "preround-node".into(),
                    role: "leader".into(),
                    online: true,
                    logical_cpus: 8,
                    cpu_usage_percent: Some(5.0),
                    load_avg_1m: None,
                    load_avg_5m: None,
                    load_avg_15m: None,
                    mem_total_mib: 16000,
                    mem_used_mib: 4000,
                    mem_available_mib: 12000,
                    mem_used_percent: 25.0,
                    swap_total_mib: 0,
                    swap_used_mib: 0,
                    disk_path: "/".into(),
                    disk_total_gib: pre_st.total_gib,
                    disk_used_gib: pre_st.used_gib,
                    disk_available_gib: pre_st.available_gib,
                    disk_used_percent: pre_st.effective_used_percent,
                    disk_total_bytes: pre_st.total_bytes,
                    disk_used_bytes: pre_st.used_bytes,
                    disk_available_bytes: pre_st.available_bytes,
                    disk_reserved_bytes: pre_st.reserved_bytes,
                    disk_available_percent: pre_st.available_percent,
                    disk_actual_used_percent: Some(pre_st.actual_used_percent),
                    active_builders: 0,
                    active_builders_known: true,
                    active_harnesses: Vec::new(),
                    active_builder_entries: Vec::new(),
                    physical_host_id: None,
                    physical_host_label: None,
                    shared_hardware_peers: Vec::new(),
                    sampled_at: Utc::now().to_rfc3339(),
                    error: None,
                },
                // Zero-total unknown disk must NEVER emit a false low-disk warning!
                NodeResourceSnapshot {
                    node_id: "node-zero".into(),
                    node_label: "zero-disk-node".into(),
                    role: "follower".into(),
                    online: true,
                    logical_cpus: 8,
                    cpu_usage_percent: Some(5.0),
                    load_avg_1m: None,
                    load_avg_5m: None,
                    load_avg_15m: None,
                    mem_total_mib: 16000,
                    mem_used_mib: 4000,
                    mem_available_mib: 12000,
                    mem_used_percent: 25.0,
                    swap_total_mib: 0,
                    swap_used_mib: 0,
                    disk_path: String::new(),
                    disk_total_gib: 0.0,
                    disk_used_gib: 0.0,
                    disk_available_gib: 0.0,
                    disk_used_percent: 0.0,
                    disk_total_bytes: 0,
                    disk_used_bytes: 0,
                    disk_available_bytes: 0,
                    disk_reserved_bytes: 0,
                    disk_available_percent: 0.0,
                    disk_actual_used_percent: None,
                    active_builders: 0,
                    active_builders_known: true,
                    active_harnesses: Vec::new(),
                    active_builder_entries: Vec::new(),
                    physical_host_id: None,
                    physical_host_label: None,
                    shared_hardware_peers: Vec::new(),
                    sampled_at: Utc::now().to_rfc3339(),
                    error: None,
                },
            ],
            shared_host_pools: Vec::new(),
        };
        assert_eq!(snap.nodes[1].canonical_disk_available_percent(), None);
        let breaches = watcher.evaluate_resources(&cfg, &snap, std::time::Instant::now());
        assert_eq!(breaches.len(), 1, "only preround-node (<8.0% exact) should breach, not zero-disk-node: {breaches:?}");
        assert_eq!(breaches[0].subject, "preround-node");
        assert_eq!(breaches[0].kind, "disk_low");
    }

    #[test]
    fn apply_observed_auth_error_marks_windows_unmetered_and_annotated() {
        let now = Utc::now();
        let mut sub = build_google_ai_ultra_external_quota(
            Some(r#"{"google-ai-ultra":{"type":"oauth","access":"redacted","refresh":"redacted"}}"#),
            None,
            true,
            Some("user@example.com".into()),
            "test-node",
            now,
        );
        let rec = anvil_categorizer::ProviderExhaustionRecord {
            pool: "google-ai-ultra-external".to_string(),
            severity: anvil_categorizer::ExhaustionSeverity::AuthError,
            reason: "OAuth refresh failed".to_string(),
            observed_at_epoch_secs: now.timestamp().max(0) as u64,
            cooldown_until_epoch_secs: now.timestamp().max(0) as u64 + 600,
            credential_stamp: None,
        };
        apply_observed_auth_error_to_subscription(&mut sub, &rec, now);
        assert_eq!(sub.status, "error");
        assert!(!sub.windows.is_empty());
        for w in &sub.windows {
            assert!(!w.metered, "auth-errored window must be marked unmetered");
            assert!(w.note.as_deref().is_some_and(|n| n.contains("AUTH ERROR")));
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn wi94_agy_usage_probe_classifies_auth_before_truncation_and_formats_signal() {
        use std::os::unix::fs::PermissionsExt;

        let base = std::env::temp_dir().join(format!(
            "anvil-wi94-telemetry-agy-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&base).unwrap();

        // 1. Auth error occurring after >300 chars of stderr prefix still classifies as unconfigured.
        let auth_bin = base.join("fake-agy-auth.py");
        std::fs::write(
            &auth_bin,
            "#!/usr/bin/env python3\n\
             import sys\n\
             sys.stderr.write(('prefix ' * 60) + '\\nHTTP 401 Unauthorized: token_expired\\n')\n\
             sys.exit(1)\n",
        )
        .unwrap();
        std::fs::set_permissions(&auth_bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let auth_res =
            probe_antigravity_quotas_with_binary(&auth_bin, "test-node", Duration::from_secs(5))
                .await;
        assert_eq!(auth_res.len(), 1);
        assert_eq!(auth_res[0].status, "unconfigured");

        // 2. SIGKILL termination reports explicit signal name.
        let sig_bin = base.join("fake-agy-sig.sh");
        std::fs::write(&sig_bin, "#!/usr/bin/env sh\nkill -KILL $$\n").unwrap();
        std::fs::set_permissions(&sig_bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let sig_res =
            probe_antigravity_quotas_with_binary(&sig_bin, "test-node", Duration::from_secs(5))
                .await;
        assert_eq!(sig_res.len(), 1);
        assert_eq!(sig_res[0].status, "error");
        assert!(
            sig_res[0]
                .error
                .as_deref()
                .is_some_and(|e| e.contains("SIGKILL")),
            "expected SIGKILL in telemetry error, got {:?}",
            sig_res[0].error
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
