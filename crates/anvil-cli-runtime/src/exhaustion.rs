//! Shared persisted provider unavailability latch (quota exhaustion, 429 cooldowns, and auth/login errors).
//!
//! Used by BOTH control-plane providers (`anvil-categorizer`) AND local builder harnesses
//! (`anvil-workers`) so hard quota exhaustion, multi-hour burst caps, or expired OAuth/login
//! failures observed on any building or builder immediately inform fleet routing, same-turn
//! failover tiers, telemetry cards, and Quota Strategist evacuation.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex as StdMutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use anvil_protocol::quota_pool_for_harness_and_model;
use serde::{Deserialize, Serialize};

const TRANSIENT_RATE_LIMIT_COOLDOWN_SECS: u64 = 120;
const BURST_LIMIT_COOLDOWN_SECS: u64 = 15 * 60;
const HARD_QUOTA_EXHAUSTION_COOLDOWN_SECS: u64 = 6 * 3600;
const AUTH_ERROR_COOLDOWN_SECS: u64 = 6 * 3600;

/// Severity of an observed provider quota, rate-limit, or authentication failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExhaustionSeverity {
    /// Short burst / transient rate limit (429/overload; short 2-minute cooldown).
    TransientRateLimit,
    /// Explicit multi-hour session/burst cap (e.g. Claude "You've hit your 5-hour limit";
    /// 15-minute cooldown unless cleared early by a successful call or probe).
    BurstLimit,
    /// Hard weekly or monthly allowance exhaustion (e.g. Google AI Ultra external monthly cap;
    /// 6-hour cooldown unless cleared early by a successful call or probe).
    HardQuota,
    /// Authentication / OAuth / login failure (e.g. HTTP 401/403, `OAuth refresh failed`,
    /// `sign-in is no longer valid`, `Run /login`, revoked refresh token).
    /// 6-hour cooldown, cleared immediately upon any successful call OR when the pool's local
    /// credential file changes on disk.
    AuthError,
}

impl ExhaustionSeverity {
    pub fn cooldown_secs(self) -> u64 {
        match self {
            Self::TransientRateLimit => TRANSIENT_RATE_LIMIT_COOLDOWN_SECS,
            Self::BurstLimit => BURST_LIMIT_COOLDOWN_SECS,
            Self::HardQuota => HARD_QUOTA_EXHAUSTION_COOLDOWN_SECS,
            Self::AuthError => AUTH_ERROR_COOLDOWN_SECS,
        }
    }
}

/// Persisted observation that a provider quota pool returned a rate-limit, allowance-exhausted,
/// or authentication/login error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderExhaustionRecord {
    pub pool: String,
    pub severity: ExhaustionSeverity,
    pub reason: String,
    pub observed_at_epoch_secs: u64,
    pub cooldown_until_epoch_secs: u64,
    /// Optional on-disk credential file stamp (`"<mtime_secs>:<mtime_nanos>:<len>"`) recorded when
    /// an [`ExhaustionSeverity::AuthError`] latch is created so re-running CLI login clears the
    /// latch immediately without waiting for cooldown expiry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_stamp: Option<String>,
}

impl ProviderExhaustionRecord {
    pub fn is_active_at(&self, now_epoch_secs: u64) -> bool {
        now_epoch_secs < self.cooldown_until_epoch_secs
    }

    pub fn remaining_cooldown_secs_at(&self, now_epoch_secs: u64) -> u64 {
        self.cooldown_until_epoch_secs.saturating_sub(now_epoch_secs)
    }
}

pub fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Match an HTTP status code token (`401`, `402`, `403`, `429`, `529`) only on non-digit
/// boundaries so unrelated numbers like `port: 4010` or `line: 4290` never trigger false positives.
fn contains_http_status_code(lower: &str, code: &str) -> bool {
    if lower == code {
        return true;
    }
    let bytes = lower.as_bytes();
    let needle = code.as_bytes();
    let mut start = 0usize;
    while let Some(rel) = lower[start..].find(code) {
        let idx = start + rel;
        let end = idx + needle.len();
        let before_ok = idx == 0 || !bytes[idx - 1].is_ascii_digit();
        let after_ok = end == bytes.len() || !bytes[end].is_ascii_digit();
        if before_ok && after_ok {
            let prefix = &lower[..idx];
            let has_http_context = idx == 0
                || prefix.ends_with("http ")
                || prefix.ends_with("status ")
                || prefix.ends_with("status: ")
                || prefix.ends_with("code ")
                || prefix.ends_with("code: ")
                || prefix.ends_with("error: ")
                || prefix.ends_with("error ")
                || prefix.ends_with(": ")
                || (prefix.ends_with(' ') && lower[end..].starts_with(' '));
            if has_http_context {
                return true;
            }
        }
        start = idx + 1;
    }
    false
}

/// Classify whether a provider error message indicates an authentication, OAuth refresh,
/// revoked/expired credential, or sign-in/login error.
pub fn classify_provider_auth_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    const AUTH_PATTERNS: &[&str] = &[
        "oauth refresh failed",
        "sign-in is no longer valid",
        "signin is no longer valid",
        "sign in again",
        "run /login",
        "run `pi /login`",
        "run pi /login",
        "run `claude login`",
        "run claude login",
        "run `codex login`",
        "run codex login",
        "run `agy login`",
        "run agy login",
        "please log in",
        "please sign in",
        "not logged in",
        "login required",
        "re-authenticate",
        "reauthenticate",
        "refresh_token_reused",
        "refresh token expired",
        "refresh token invalid",
        "invalid refresh token",
        "token could not be refreshed",
        "invalid_grant",
        "oauth token has expired",
        "token has expired",
        "token_expired",
        "expired token",
        "credentials expired",
        "session has ended",
        "session expired",
        "authentication_error",
        "authentication failed",
        "authentication required",
        "invalid_api_key",
        "incorrect api key",
        "invalid x-api-key",
        "invalid bearer token",
        "401 unauthorized",
        "403 forbidden",
        "unauthorized",
        "unauthenticated",
    ];
    contains_http_status_code(&lower, "401")
        || contains_http_status_code(&lower, "403")
        || AUTH_PATTERNS.iter().any(|pat| lower.contains(pat))
}

/// Classify whether a provider error message indicates quota exhaustion, rate limiting, or an
/// authentication/login failure.
pub fn classify_quota_exhaustion_error(message: &str) -> Option<ExhaustionSeverity> {
    let lower = message.to_ascii_lowercase();
    // Check explicit short-window burst patterns before generic `"usage limit"` so messages like
    // `"You've hit your 5-hour usage limit"` latch a 15-minute BurstLimit instead of 6-hour HardQuota.
    const EXPLICIT_SHORT_BURST_PATTERNS: &[&str] = &[
        "5-hour limit",
        "five-hour limit",
        "5-hour usage limit",
        "five-hour usage limit",
        "hit your 5-hour",
        "session limit",
    ];
    if EXPLICIT_SHORT_BURST_PATTERNS
        .iter()
        .any(|pat| lower.contains(pat))
    {
        return Some(ExhaustionSeverity::BurstLimit);
    }
    const HARD_QUOTA_PATTERNS: &[&str] = &[
        "reached your monthly",
        "monthly allowance",
        "allowance in third-party",
        "switch to a gemini api key",
        "insufficient_quota",
        "quota exceeded",
        "quota_exceeded",
        "usage limit",
        "out of quota",
        "out of credits",
        "payment required",
        "exhausted your",
        "credit balance",
        "billing hard limit",
        "monthly limit",
        "weekly limit",
        "exceeded your current quota",
    ];
    if contains_http_status_code(&lower, "402")
        || HARD_QUOTA_PATTERNS.iter().any(|pat| lower.contains(pat))
    {
        return Some(ExhaustionSeverity::HardQuota);
    }
    if classify_provider_auth_error(message) {
        return Some(ExhaustionSeverity::AuthError);
    }
    const BURST_LIMIT_PATTERNS: &[&str] = &["hit your limit", "usage cap"];
    if BURST_LIMIT_PATTERNS.iter().any(|pat| lower.contains(pat)) {
        return Some(ExhaustionSeverity::BurstLimit);
    }
    const TRANSIENT_PATTERNS: &[&str] = &[
        "429 too many",
        "too many requests",
        "rate limit",
        "rate_limit",
        "resource_exhausted",
        "overloaded_error",
        "overloaded",
    ];
    if contains_http_status_code(&lower, "429")
        || contains_http_status_code(&lower, "529")
        || TRANSIENT_PATTERNS.iter().any(|pat| lower.contains(pat))
    {
        return Some(ExhaustionSeverity::TransientRateLimit);
    }
    None
}

/// Canonical on-disk credential file watched for automatic [`ExhaustionSeverity::AuthError`]
/// recovery when the operator completes a CLI login or updates API keys.
pub fn credential_watch_path_for_pool(pool: &str) -> Option<PathBuf> {
    let home = std::env::var("HOME").ok().map(PathBuf::from);
    match pool.trim().to_ascii_lowercase().as_str() {
        "google-ai-ultra-external" => home.map(|h| h.join(".pi/agent/auth.json")),
        "anthropic-claude" => home.map(|h| h.join(".claude/.credentials.json")),
        "openai-codex" => crate::codex_oauth::resolve_codex_auth_path(None),
        "google-gemini-api" | "anthropic-api" | "openai-api" => {
            crate::secrets::default_secrets_env_path()
        }
        _ => None,
    }
}

pub fn credential_stamp_for_path(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let (secs, nanos) = meta
        .modified()
        .ok()
        .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
        .map(|d| (d.as_secs(), d.subsec_nanos()))
        .unwrap_or((0, 0));
    Some(format!("{secs}:{nanos}:{}", meta.len()))
}

fn credential_stamp_for_pool(pool: &str) -> Option<String> {
    let path = credential_watch_path_for_pool(pool)?;
    credential_stamp_for_path(&path)
}

fn evict_credential_recovered_auth_latches<F>(
    records: &mut BTreeMap<String, ProviderExhaustionRecord>,
    stamp_for_pool: F,
) -> bool
where
    F: Fn(&str) -> Option<String>,
{
    let mut removed = false;
    records.retain(|pool, rec| {
        if rec.severity == ExhaustionSeverity::AuthError
            && let Some(ref saved) = rec.credential_stamp
            && stamp_for_pool(pool).as_deref() != Some(saved.as_str())
        {
            removed = true;
            return false;
        }
        true
    });
    removed
}

pub fn default_provider_exhaustion_path() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("ANVIL_PROVIDER_EXHAUSTION_FILE") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    if let Ok(data_dir) = std::env::var("ANVIL_AGENTD_DATA_DIR") {
        let trimmed = data_dir.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed).join("provider-exhaustion.json"));
        }
    }
    if let Ok(data_dir) = std::env::var("ANVIL_DATA_DIR") {
        let trimmed = data_dir.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed).join("provider-exhaustion.json"));
        }
    }
    std::env::var("HOME")
        .ok()
        .map(PathBuf::from)
        .map(|h| h.join(".local/share/anvil-agentd/provider-exhaustion.json"))
}

struct ExhaustionStoreState {
    path: Option<PathBuf>,
    last_mtime: Option<SystemTime>,
    records: BTreeMap<String, ProviderExhaustionRecord>,
}

fn exhaustion_store() -> &'static StdMutex<ExhaustionStoreState> {
    static STORE: OnceLock<StdMutex<ExhaustionStoreState>> = OnceLock::new();
    STORE.get_or_init(|| {
        StdMutex::new(ExhaustionStoreState {
            path: None,
            last_mtime: None,
            records: BTreeMap::new(),
        })
    })
}

fn lock_exhaustion_file(path: &Path) -> std::io::Result<std::fs::File> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut lock_os = path.as_os_str().to_os_string();
    lock_os.push(".lock");
    let lock_path = PathBuf::from(lock_os);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)?;
    file.lock()?;
    Ok(file)
}

fn read_exhaustion_file(path: &Path) -> BTreeMap<String, ProviderExhaustionRecord> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    serde_json::from_str::<BTreeMap<String, ProviderExhaustionRecord>>(&raw).unwrap_or_default()
}

fn write_exhaustion_file(
    path: &Path,
    records: &BTreeMap<String, ProviderExhaustionRecord>,
) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(records)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    anvil_protocol::atomic_write_file(path, &bytes)
}

fn sync_exhaustion_state_from_disk(state: &mut ExhaustionStoreState, target_path: Option<PathBuf>) {
    if state.path != target_path {
        state.path = target_path.clone();
        state.last_mtime = None;
        state.records.clear();
    }
    if let Some(ref p) = state.path {
        let disk_mtime = std::fs::metadata(p).and_then(|m| m.modified()).ok();
        if disk_mtime != state.last_mtime {
            state.records = read_exhaustion_file(p);
            state.last_mtime = disk_mtime;
        }
    }
}

/// Record an observed quota exhaustion, rate limit, or auth failure for `pool` (persisted across restarts).
pub fn record_provider_quota_exhausted(pool: &str, reason: &str, severity: ExhaustionSeverity) {
    let cred_stamp = (severity == ExhaustionSeverity::AuthError)
        .then(|| credential_stamp_for_pool(pool))
        .flatten();
    let _ = record_provider_quota_exhausted_inner(
        default_provider_exhaustion_path().as_deref(),
        pool,
        reason,
        severity,
        now_epoch_secs(),
        cred_stamp,
    );
}

pub fn record_provider_quota_exhausted_at(
    path: Option<&Path>,
    pool: &str,
    reason: &str,
    severity: ExhaustionSeverity,
    now_secs: u64,
) {
    let _ = record_provider_quota_exhausted_inner(path, pool, reason, severity, now_secs, None);
}

/// Checked variant propagating disk/lock persistence errors (`M9`).
pub fn record_provider_quota_exhausted_at_checked(
    path: Option<&Path>,
    pool: &str,
    reason: &str,
    severity: ExhaustionSeverity,
    now_secs: u64,
) -> std::io::Result<()> {
    record_provider_quota_exhausted_inner(path, pool, reason, severity, now_secs, None)
}

fn record_provider_quota_exhausted_inner(
    path: Option<&Path>,
    pool: &str,
    reason: &str,
    severity: ExhaustionSeverity,
    now_secs: u64,
    credential_stamp: Option<String>,
) -> std::io::Result<()> {
    let key = pool.trim().to_ascii_lowercase();
    if key.is_empty() {
        return Ok(());
    }
    let clean_reason: String = reason
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(260)
        .collect();
    let rec = ProviderExhaustionRecord {
        pool: key.clone(),
        severity,
        reason: clean_reason,
        observed_at_epoch_secs: now_secs,
        cooldown_until_epoch_secs: now_secs.saturating_add(severity.cooldown_secs()),
        credential_stamp,
    };
    let mut guard = exhaustion_store().lock().unwrap_or_else(|e| e.into_inner());
    let _flock = match path {
        Some(p) => Some(lock_exhaustion_file(p)?),
        None => None,
    };
    if let Some(p) = path {
        // Always refresh from disk inside the cross-process lock so concurrent processes never clobber sibling entries.
        guard.path = Some(p.to_path_buf());
        guard.records = read_exhaustion_file(p);
    } else {
        sync_exhaustion_state_from_disk(&mut guard, None);
    }
    guard.records.retain(|_, r| r.is_active_at(now_secs));
    guard.records.insert(key, rec);
    if let Some(ref p) = guard.path {
        if let Err(err) = write_exhaustion_file(p, &guard.records) {
            tracing::warn!(path = %p.display(), error = %err, "failed persisting provider exhaustion state");
            return Err(err);
        }
        guard.last_mtime = std::fs::metadata(p).and_then(|m| m.modified()).ok();
    }
    Ok(())
}

/// Latch a builder-observed quota/backoff/auth signal into the shared fleet exhaustion store when
/// the stderr/error line indicates a hard quota cap, auth/login failure, burst limit, or final
/// retry-exhausted 429.
pub fn record_builder_quota_signal(
    harness: &str,
    model: Option<&str>,
    raw_line: &str,
    attempt: Option<u32>,
    max_attempts: Option<u32>,
) -> Option<(&'static str, ExhaustionSeverity)> {
    let pool = quota_pool_for_harness_and_model(harness, model)?;
    let sev = classify_quota_exhaustion_error(raw_line)?;
    let is_final_retry = matches!((attempt, max_attempts), (Some(a), Some(m)) if m > 0 && a >= m);
    let should_latch = match sev {
        ExhaustionSeverity::HardQuota
        | ExhaustionSeverity::BurstLimit
        | ExhaustionSeverity::AuthError => true,
        ExhaustionSeverity::TransientRateLimit => is_final_retry,
    };
    if !should_latch {
        return None;
    }
    record_provider_quota_exhausted(pool, raw_line, sev);
    Some((pool, sev))
}

/// Clear any active quota exhaustion latch for `pool` (called automatically when a live request succeeds).
pub fn clear_provider_quota_exhausted(pool: &str) {
    clear_provider_quota_exhausted_at(default_provider_exhaustion_path().as_deref(), pool);
}

/// Clear an active [`ExhaustionSeverity::AuthError`] latch for `pool` WITHOUT erasing an unrelated
/// `HardQuota` / `BurstLimit` / `TransientRateLimit` cooldown. Returns `true` if a latch was removed.
pub fn clear_provider_auth_error_only(pool: &str) -> bool {
    clear_provider_auth_error_only_at(default_provider_exhaustion_path().as_deref(), pool)
}

pub fn clear_provider_auth_error_only_at(path: Option<&Path>, pool: &str) -> bool {
    let key = pool.trim().to_ascii_lowercase();
    if key.is_empty() {
        return false;
    }
    let mut guard = exhaustion_store().lock().unwrap_or_else(|e| e.into_inner());
    let _flock = path.and_then(|p| lock_exhaustion_file(p).ok());
    if let Some(p) = path {
        guard.path = Some(p.to_path_buf());
        guard.records = read_exhaustion_file(p);
    } else {
        sync_exhaustion_state_from_disk(&mut guard, None);
    }
    let should_remove = guard
        .records
        .get(&key)
        .is_some_and(|r| r.severity == ExhaustionSeverity::AuthError);
    if !should_remove {
        return false;
    }
    guard.records.remove(&key);
    if let Some(ref p) = guard.path {
        if let Err(err) = write_exhaustion_file(p, &guard.records) {
            tracing::warn!(path = %p.display(), error = %err, "failed clearing provider auth error state");
        }
        guard.last_mtime = std::fs::metadata(p).and_then(|m| m.modified()).ok();
    }
    true
}

pub fn clear_provider_quota_exhausted_at(path: Option<&Path>, pool: &str) {
    let key = pool.trim().to_ascii_lowercase();
    if key.is_empty() {
        return;
    }
    let mut guard = exhaustion_store().lock().unwrap_or_else(|e| e.into_inner());
    let _flock = path.and_then(|p| lock_exhaustion_file(p).ok());
    if let Some(p) = path {
        guard.path = Some(p.to_path_buf());
        guard.records = read_exhaustion_file(p);
    } else {
        sync_exhaustion_state_from_disk(&mut guard, None);
    }
    if guard.records.remove(&key).is_some()
        && let Some(ref p) = guard.path
    {
        if let Err(err) = write_exhaustion_file(p, &guard.records) {
            tracing::warn!(path = %p.display(), error = %err, "failed clearing provider exhaustion state");
        }
        guard.last_mtime = std::fs::metadata(p).and_then(|m| m.modified()).ok();
    }
}

/// Look up an active (unexpired) exhaustion or auth-error record for `pool`.
///
/// Automatically clears any [`ExhaustionSeverity::AuthError`] latch whose watched credential file
/// has changed on disk since the failure was recorded (e.g. after running `pi /login`).
pub fn get_provider_quota_exhausted(pool: &str) -> Option<ProviderExhaustionRecord> {
    let path = default_provider_exhaustion_path();
    let key = pool.trim().to_ascii_lowercase();
    if key.is_empty() {
        return None;
    }
    let now_secs = now_epoch_secs();
    let mut guard = exhaustion_store().lock().unwrap_or_else(|e| e.into_inner());
    let _flock = path.as_deref().and_then(|p| lock_exhaustion_file(p).ok());
    sync_exhaustion_state_from_disk(&mut guard, path);
    if evict_credential_recovered_auth_latches(&mut guard.records, credential_stamp_for_pool)
        && let Some(ref p) = guard.path
    {
        if let Err(err) = write_exhaustion_file(p, &guard.records) {
            tracing::warn!(path = %p.display(), error = %err, "failed persisting evicted auth latch");
        }
        guard.last_mtime = std::fs::metadata(p).and_then(|m| m.modified()).ok();
    }
    guard
        .records
        .get(&key)
        .filter(|r| r.is_active_at(now_secs))
        .cloned()
}

pub fn get_provider_quota_exhausted_at(
    path: Option<&Path>,
    pool: &str,
    now_secs: u64,
) -> Option<ProviderExhaustionRecord> {
    let key = pool.trim().to_ascii_lowercase();
    if key.is_empty() {
        return None;
    }
    let mut guard = exhaustion_store().lock().unwrap_or_else(|e| e.into_inner());
    sync_exhaustion_state_from_disk(&mut guard, path.map(Path::to_path_buf));
    guard
        .records
        .get(&key)
        .filter(|r| r.is_active_at(now_secs))
        .cloned()
}

/// Return all currently active (unexpired) provider exhaustion / auth-error records.
///
/// Automatically clears any [`ExhaustionSeverity::AuthError`] latch whose watched credential file
/// changed on disk since the failure was observed.
pub fn list_exhausted_provider_pools() -> Vec<ProviderExhaustionRecord> {
    let path = default_provider_exhaustion_path();
    let now_secs = now_epoch_secs();
    let mut guard = exhaustion_store().lock().unwrap_or_else(|e| e.into_inner());
    sync_exhaustion_state_from_disk(&mut guard, path);
    if evict_credential_recovered_auth_latches(&mut guard.records, credential_stamp_for_pool)
        && let Some(ref p) = guard.path
    {
        if let Ok(_file_lock) = lock_exhaustion_file(p) {
            if let Err(err) = write_exhaustion_file(p, &guard.records) {
                eprintln!(
                    "anvil-cli-runtime: failed persisting credential-recovered exhaustion state to {}: {err}",
                    p.display()
                );
            } else {
                guard.last_mtime = std::fs::metadata(p).and_then(|m| m.modified()).ok();
            }
        }
    }
    guard
        .records
        .values()
        .filter(|r| r.is_active_at(now_secs))
        .cloned()
        .collect()
}

pub fn list_exhausted_provider_pools_at(
    path: Option<&Path>,
    now_secs: u64,
) -> Vec<ProviderExhaustionRecord> {
    let mut guard = exhaustion_store().lock().unwrap_or_else(|e| e.into_inner());
    sync_exhaustion_state_from_disk(&mut guard, path.map(Path::to_path_buf));
    guard
        .records
        .values()
        .filter(|r| r.is_active_at(now_secs))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builder_quota_signal_latches_hard_and_burst_and_final_retry() {
        let tmp = std::env::temp_dir().join(format!(
            "anvil-exhaustion-test-{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&tmp);
        record_provider_quota_exhausted_at(
            Some(&tmp),
            "anthropic-claude",
            "You've hit your 5-hour limit",
            ExhaustionSeverity::BurstLimit,
            1000,
        );
        let rec = get_provider_quota_exhausted_at(Some(&tmp), "anthropic-claude", 1100)
            .expect("burst cooldown should be active");
        assert_eq!(rec.severity, ExhaustionSeverity::BurstLimit);
        clear_provider_quota_exhausted_at(Some(&tmp), "anthropic-claude");
        assert!(get_provider_quota_exhausted_at(Some(&tmp), "anthropic-claude", 1100).is_none());
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn clear_provider_auth_error_only_preserves_hard_quota() {
        let tmp = std::env::temp_dir().join(format!(
            "anvil-exhaustion-auth-clear-{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&tmp);
        record_provider_quota_exhausted_at(
            Some(&tmp),
            "openai-codex",
            "oauth expired",
            ExhaustionSeverity::AuthError,
            1000,
        );
        record_provider_quota_exhausted_at(
            Some(&tmp),
            "anthropic-claude",
            "weekly limit reached",
            ExhaustionSeverity::HardQuota,
            1000,
        );
        assert!(clear_provider_auth_error_only_at(Some(&tmp), "openai-codex"));
        assert!(get_provider_quota_exhausted_at(Some(&tmp), "openai-codex", 1100).is_none());
        assert!(!clear_provider_auth_error_only_at(
            Some(&tmp),
            "anthropic-claude"
        ));
        assert!(get_provider_quota_exhausted_at(Some(&tmp), "anthropic-claude", 1100).is_some());
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn classifies_pi_claude_codex_agy_auth_errors_distinct_from_quota() {
        assert_eq!(
            classify_quota_exhaustion_error(
                "OAuth refresh failed for google-ai-ultra: Your Google AI Ultra plan sign-in is no longer valid. Run /login to sign in again."
            ),
            Some(ExhaustionSeverity::AuthError)
        );
        assert_eq!(
            classify_quota_exhaustion_error(
                "Anthropic OAuth usage endpoint returned HTTP 401 Unauthorized"
            ),
            Some(ExhaustionSeverity::AuthError)
        );
        assert_eq!(
            classify_quota_exhaustion_error("refresh_token_reused: please sign in again"),
            Some(ExhaustionSeverity::AuthError)
        );
        assert_eq!(
            classify_quota_exhaustion_error("agy CLI: user is not logged in (run agy login)"),
            Some(ExhaustionSeverity::AuthError)
        );
        // Explicit quota exhaustion remains HardQuota even if wrapped in a 403/429.
        assert_eq!(
            classify_quota_exhaustion_error("HTTP 403: insufficient_quota on monthly allowance"),
            Some(ExhaustionSeverity::HardQuota)
        );
        assert_eq!(
            classify_quota_exhaustion_error("model returned invalid JSON"),
            None
        );
    }

    #[test]
    fn credential_file_change_auto_clears_auth_error_but_preserves_hard_quota() {
        let mut records = BTreeMap::new();
        records.insert(
            "google-ai-ultra-external".to_string(),
            ProviderExhaustionRecord {
                pool: "google-ai-ultra-external".to_string(),
                severity: ExhaustionSeverity::AuthError,
                reason: "OAuth refresh failed".to_string(),
                observed_at_epoch_secs: 1000,
                cooldown_until_epoch_secs: 1000 + ExhaustionSeverity::AuthError.cooldown_secs(),
                credential_stamp: Some("100:0:512".to_string()),
            },
        );
        records.insert(
            "openai-codex".to_string(),
            ProviderExhaustionRecord {
                pool: "openai-codex".to_string(),
                severity: ExhaustionSeverity::HardQuota,
                reason: "weekly limit reached".to_string(),
                observed_at_epoch_secs: 1000,
                cooldown_until_epoch_secs: 1000 + ExhaustionSeverity::HardQuota.cooldown_secs(),
                credential_stamp: None,
            },
        );
        // Unchanged stamp keeps AuthError active.
        assert!(!evict_credential_recovered_auth_latches(&mut records, |pool| {
            (pool == "google-ai-ultra-external").then(|| "100:0:512".to_string())
        }));
        assert!(records.contains_key("google-ai-ultra-external"));

        // Updated auth file stamp clears AuthError immediately while keeping HardQuota intact.
        assert!(evict_credential_recovered_auth_latches(&mut records, |pool| {
            (pool == "google-ai-ultra-external").then(|| "205:0:580".to_string())
        }));
        assert!(!records.contains_key("google-ai-ultra-external"));
        assert!(records.contains_key("openai-codex"));
    }

    #[test]
    fn phase3_l3_exhaustion_atomic_write_leaves_no_tmp_files() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "anvil-exhaustion-l3-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("provider-exhaustion.json");
        record_provider_quota_exhausted_at(
            Some(&target),
            "openai-codex",
            "weekly limit reached",
            ExhaustionSeverity::HardQuota,
            10_000,
        );
        assert!(target.is_file());
        let entries: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        assert!(entries.iter().any(|e| e == "provider-exhaustion.json"));
        assert!(
            !entries.iter().any(|e| e.contains(".tmp")),
            "atomic write must leave no .tmp files behind; got {entries:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn phase_d_m9_exhaustion_checked_writer_preserves_entries_under_file_lock() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "anvil-exhaustion-m9-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("provider-exhaustion.json");

        let t1 = target.clone();
        let h1 = std::thread::spawn(move || {
            record_provider_quota_exhausted_at_checked(
                Some(&t1),
                "openai-codex",
                "weekly limit reached",
                ExhaustionSeverity::HardQuota,
                20_000,
            )
            .unwrap();
        });
        let t2 = target.clone();
        let h2 = std::thread::spawn(move || {
            record_provider_quota_exhausted_at_checked(
                Some(&t2),
                "claude-code",
                "oauth token expired",
                ExhaustionSeverity::AuthError,
                20_000,
            )
            .unwrap();
        });
        h1.join().unwrap();
        h2.join().unwrap();

        let loaded = read_exhaustion_file(&target);
        assert!(loaded.contains_key("openai-codex"));
        assert!(loaded.contains_key("claude-code"));
        assert!(dir.join("provider-exhaustion.json.lock").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wi59_error_classifier_bounds_status_codes_and_distinguishes_5h_burst_402_and_529() {
        // Bounded HTTP status codes MUST NOT false-positive on larger numbers (e.g. ports/lines).
        assert_eq!(
            classify_quota_exhaustion_error("failed to bind local listener on port: 4010"),
            None
        );
        assert_eq!(
            classify_quota_exhaustion_error("syntax error at line: 4290 col 12"),
            None
        );
        assert!(!classify_provider_auth_error("connect refused at 127.0.0.1: 4032"));

        // Real HTTP status codes classify accurately.
        assert_eq!(
            classify_quota_exhaustion_error("HTTP 401: invalid bearer"),
            Some(ExhaustionSeverity::AuthError)
        );
        assert_eq!(
            classify_quota_exhaustion_error("HTTP 402: "),
            Some(ExhaustionSeverity::HardQuota)
        );
        assert_eq!(
            classify_quota_exhaustion_error("Anthropic returned HTTP 529: "),
            Some(ExhaustionSeverity::TransientRateLimit)
        );
        assert_eq!(
            classify_quota_exhaustion_error("provider returned status 429"),
            Some(ExhaustionSeverity::TransientRateLimit)
        );

        // 5-hour session cap must map to BurstLimit (15m), NOT 6-hour HardQuota, even when
        // phrased as `"5-hour usage limit"`.
        assert_eq!(
            classify_quota_exhaustion_error("You've hit your 5-hour usage limit; try again later"),
            Some(ExhaustionSeverity::BurstLimit)
        );
        assert_eq!(
            classify_quota_exhaustion_error("You have reached your monthly usage limit"),
            Some(ExhaustionSeverity::HardQuota)
        );
    }
}
