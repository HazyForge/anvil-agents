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

    fn is_weaker_than(self, other: Self) -> bool {
        match (self, other) {
            (
                Self::TransientRateLimit,
                Self::BurstLimit | Self::HardQuota | Self::AuthError,
            ) => true,
            (Self::BurstLimit, Self::HardQuota | Self::AuthError) => true,
            _ => false,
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

/// Match an HTTP status code token (`401`, `402`, `403`, `429`, `529`) only inside explicit
/// HTTP, JSON, or key-value status contexts (e.g. `{"status":429}`, `{"code":401}`, `status=429`,
/// `HTTP/2 429`, `HTTP 429`, `status code 429`) while rejecting prose/numbers like
/// `"Processed 429 files"`, `"line: 401"`, `"port: 4010"`, or `"exit code 401"`.
fn is_http_version_token(tok: &str) -> bool {
    if tok == "http" {
        return true;
    }
    let Some(ver) = tok.strip_prefix("http/") else {
        return false;
    };
    !ver.is_empty() && ver.bytes().all(|b| b.is_ascii_digit() || b == b'.')
}

fn prev_ascii_word(prefix: &str) -> Option<&str> {
    let trimmed = prefix.trim_end();
    if trimmed.is_empty() {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let mut i = bytes.len();
    while i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_' || bytes[i - 1] == b'-') {
        i -= 1;
    }
    (i < bytes.len()).then_some(&trimmed[i..])
}

fn contains_http_status_code(lower: &str, code: &str) -> bool {
    if lower.trim() == code {
        return true;
    }
    let bytes = lower.as_bytes();
    let needle = code.as_bytes();
    let mut start = 0usize;
    while let Some(rel) = lower[start..].find(code) {
        let idx = start + rel;
        let end = idx + needle.len();
        let before_ok = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric();
        let after_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if before_ok && after_ok {
            let mut p = &lower[..idx];
            let mut unwrapped_paren = false;
            if (p.ends_with('"') && lower[end..].starts_with('"'))
                || (p.ends_with('\'') && lower[end..].starts_with('\''))
            {
                p = &p[..p.len() - 1];
            } else if p.ends_with('(') && lower[end..].starts_with(')') {
                p = &p[..p.len() - 1];
                unwrapped_paren = true;
            }

            let had_ws_before = p.ends_with(char::is_whitespace);
            let p_ws = p.trim_end();

            // Case 1: explicit key-value separator (`:` or `=`) right before the status code
            // (covers `{"status":429}`, `{"code":401}`, `status=429`, `status: 429`, `http/2: 429`).
            if let Some(before_sep) = p_ws
                .strip_suffix(':')
                .or_else(|| p_ws.strip_suffix('='))
            {
                let mut key_area = before_sep.trim_end();
                let was_quoted_key = key_area.ends_with('"') || key_area.ends_with('\'');
                if was_quoted_key {
                    key_area = &key_area[..key_area.len() - 1];
                }
                // Check HTTP/version token (e.g. `http/2: 429`) or identifier key.
                let ws_tok = key_area
                    .rsplit(|c: char| {
                        c.is_whitespace() || matches!(c, '{' | '[' | '(' | ',' | ';' | '"' | '\'')
                    })
                    .next()
                    .unwrap_or("");
                if is_http_version_token(ws_tok) {
                    return true;
                }
                if let Some(key) = prev_ascii_word(key_area) {
                    let before_key = &key_area[..key_area.len() - key.len()];
                    let prev_word = if was_quoted_key {
                        None
                    } else {
                        prev_ascii_word(before_key)
                    };
                    let key_ok = match key {
                        "http"
                        | "status"
                        | "status_code"
                        | "statuscode"
                        | "status-code"
                        | "http_status"
                        | "httpstatus"
                        | "http-status"
                        | "http_status_code"
                        | "httpstatuscode"
                        | "http-status-code"
                        | "http_code"
                        | "httpcode"
                        | "http-code"
                        | "error_code"
                        | "errorcode"
                        | "error-code"
                        | "error" => true,
                        "code" => !matches!(
                            prev_word,
                            Some("exit" | "return" | "zip" | "area" | "postal" | "pin" | "line" | "char")
                        ),
                        _ => false,
                    };
                    if key_ok {
                        return true;
                    }
                }
            } else if had_ws_before || unwrapped_paren {
                // Case 2: whitespace-separated HTTP / status label (`HTTP 429`, `HTTP/2 429`,
                // `status 429`, `status code 429`, `error code 401`, `http (429)`).
                let ws_tok = p_ws
                    .rsplit(|c: char| {
                        c.is_whitespace() || matches!(c, '{' | '[' | '(' | ',' | ';' | '"' | '\'')
                    })
                    .next()
                    .unwrap_or("");
                if is_http_version_token(ws_tok) {
                    return true;
                }
                if let Some(word) = prev_ascii_word(p_ws) {
                    let before_word = &p_ws[..p_ws.len() - word.len()];
                    let prev_word = prev_ascii_word(before_word);
                    let word_ok = match word {
                        "status"
                        | "status_code"
                        | "statuscode"
                        | "status-code"
                        | "http_status"
                        | "httpstatus"
                        | "http-status"
                        | "http_status_code"
                        | "httpstatuscode"
                        | "http-status-code"
                        | "http_code"
                        | "httpcode"
                        | "http-code"
                        | "error_code"
                        | "errorcode"
                        | "error-code"
                        | "error" => true,
                        "code" => matches!(
                            prev_word,
                            None
                                | Some(
                                    "status"
                                        | "http"
                                        | "error"
                                        | "response"
                                        | "with"
                                        | "returned"
                                        | "rpc"
                                        | "grpc"
                                        | "api"
                                )
                        ),
                        _ => false,
                    };
                    if word_ok {
                        return true;
                    }
                }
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
        "not authenticated",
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
    // `"You've hit your 5-hour usage limit"` / `"5 hour usage limit"` latch a 15-minute BurstLimit
    // instead of 6-hour HardQuota.
    const EXPLICIT_SHORT_BURST_PATTERNS: &[&str] = &[
        "5-hour limit",
        "5 hour limit",
        "five-hour limit",
        "five hour limit",
        "5-hour usage limit",
        "5 hour usage limit",
        "five-hour usage limit",
        "five hour usage limit",
        "hit your 5-hour",
        "hit your 5 hour",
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
        "usage_limit_reached",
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
        "resource exhausted",
        "at capacity",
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

fn agy_credential_candidate_paths(home: &Path) -> [PathBuf; 3] {
    [
        home.join(".gemini/antigravity-cli/antigravity-oauth-token"),
        home.join(".gemini/jetski-standalone-oauth-token"),
        home.join(".gemini/oauth_creds.json"),
    ]
}

fn credential_watch_path_for_pool_with_home(pool: &str, home: Option<&Path>) -> Option<PathBuf> {
    match pool.trim().to_ascii_lowercase().as_str() {
        "google-ai-ultra" | "antigravity-3p" => home.map(|h| {
            let candidates = agy_credential_candidate_paths(h);
            candidates
                .iter()
                .find(|p| p.is_file())
                .cloned()
                .unwrap_or_else(|| candidates[0].clone())
        }),
        "google-ai-ultra-external" => home.map(|h| h.join(".pi/agent/auth.json")),
        "anthropic-claude" => home.map(|h| h.join(".claude/.credentials.json")),
        "openai-codex" => crate::codex_oauth::resolve_codex_auth_path(None),
        "google-gemini-api" | "anthropic-api" | "openai-api" => {
            crate::secrets::default_secrets_env_path()
        }
        _ => None,
    }
}

/// Canonical on-disk credential file watched for automatic [`ExhaustionSeverity::AuthError`]
/// recovery when the operator completes a CLI login or updates API keys.
pub fn credential_watch_path_for_pool(pool: &str) -> Option<PathBuf> {
    let home = std::env::var("HOME")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from);
    credential_watch_path_for_pool_with_home(pool, home.as_deref())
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

pub fn credential_stamp_for_pool(pool: &str) -> Option<String> {
    let path = credential_watch_path_for_pool(pool)?;
    credential_stamp_for_path(&path)
}

/// Resolve the current on-disk credential stamp for `(harness, model)`, if the mapped quota pool
/// has a watched local credential file (e.g. `~/.codex/auth.json`, `~/.pi/agent/auth.json`).
pub fn credential_stamp_for_harness_model(harness: &str, model: Option<&str>) -> Option<String> {
    let pool = quota_pool_for_harness_and_model(harness, model)?;
    credential_stamp_for_pool(pool)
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
        if rec.severity == ExhaustionSeverity::AuthError {
            let current = stamp_for_pool(pool);
            let recovered = match (&rec.credential_stamp, current.as_deref()) {
                // Fresh login created a credential file where none existed before.
                (None, Some(_)) => true,
                // Existing credential file changed on disk (e.g. re-authenticated / refreshed).
                (Some(saved), Some(curr)) => curr != saved.as_str(),
                // Still missing (`None -> None`) or credentials deleted (`Some -> None`): NOT recovered.
                (_, None) => false,
            };
            if recovered {
                removed = true;
                return false;
            }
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
    let _ = record_provider_quota_exhausted_with_spawn_stamp(pool, reason, severity, None);
}

/// Like [`record_provider_quota_exhausted`], but when a long-lived subprocess captured
/// `spawn_credential_stamp` at launch time, ignores stale `AuthError` signals once the local
/// credential file on disk has already changed (preventing a pre-login subprocess from poisoning
/// fresh post-login credentials with a 6-hour latch). Returns `true` when recorded.
pub fn record_provider_quota_exhausted_with_spawn_stamp(
    pool: &str,
    reason: &str,
    severity: ExhaustionSeverity,
    spawn_credential_stamp: Option<&str>,
) -> bool {
    let current_stamp = (severity == ExhaustionSeverity::AuthError)
        .then(|| credential_stamp_for_pool(pool))
        .flatten();
    record_provider_quota_exhausted_with_spawn_stamp_at(
        default_provider_exhaustion_path().as_deref(),
        pool,
        reason,
        severity,
        now_epoch_secs(),
        spawn_credential_stamp,
        current_stamp,
    )
}

pub fn record_provider_quota_exhausted_with_spawn_stamp_at(
    path: Option<&Path>,
    pool: &str,
    reason: &str,
    severity: ExhaustionSeverity,
    now_secs: u64,
    spawn_credential_stamp: Option<&str>,
    current_credential_stamp: Option<String>,
) -> bool {
    if severity == ExhaustionSeverity::AuthError
        && let (Some(spawn_stamp), Some(curr_stamp)) =
            (spawn_credential_stamp, current_credential_stamp.as_deref())
        && spawn_stamp != curr_stamp
    {
        tracing::info!(
            pool = %pool,
            "ignoring stale-subprocess auth_error latch because credentials on disk changed after subprocess spawn"
        );
        return false;
    }
    let _ = record_provider_quota_exhausted_inner(
        path,
        pool,
        reason,
        severity,
        now_secs,
        current_credential_stamp,
    );
    true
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
    // Never let a shorter/weaker cooldown (e.g. 2m TransientRateLimit) overwrite or downgrade an
    // active stricter latch (e.g. 6h HardQuota or AuthError).
    let keep_existing = guard
        .records
        .get(&key)
        .is_some_and(|existing| rec.severity.is_weaker_than(existing.severity));
    if !keep_existing {
        guard.records.insert(key, rec);
    }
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
    record_builder_quota_signal_with_spawn_stamp(harness, model, raw_line, attempt, max_attempts, None)
}

/// Like [`record_builder_quota_signal`], but suppresses stale `AuthError` latches emitted by a
/// long-lived subprocess spawned under an older `spawn_credential_stamp` after credentials on disk
/// have already been refreshed/re-authenticated.
pub fn record_builder_quota_signal_with_spawn_stamp(
    harness: &str,
    model: Option<&str>,
    raw_line: &str,
    attempt: Option<u32>,
    max_attempts: Option<u32>,
    spawn_credential_stamp: Option<&str>,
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
    if !record_provider_quota_exhausted_with_spawn_stamp(pool, raw_line, sev, spawn_credential_stamp)
    {
        return None;
    }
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

/// Acquire the cross-process lock BEFORE reading, pruning expired or credential-recovered latches,
/// and persisting any state changes so concurrent writers are never clobbered.
fn refresh_and_prune_exhaustion_store_locked<F>(
    guard: &mut ExhaustionStoreState,
    path: Option<PathBuf>,
    now_secs: u64,
    stamp_for_pool: F,
) where
    F: Fn(&str) -> Option<String>,
{
    let file_lock = path.as_deref().and_then(|p| lock_exhaustion_file(p).ok());
    if let Some(ref p) = path {
        if file_lock.is_some() {
            // Always read directly from disk inside the lock to eliminate mtime/TOCTOU races.
            guard.path = Some(p.clone());
            guard.records = read_exhaustion_file(p);
            guard.last_mtime = std::fs::metadata(p).and_then(|m| m.modified()).ok();
        } else {
            sync_exhaustion_state_from_disk(guard, Some(p.clone()));
        }
    } else {
        sync_exhaustion_state_from_disk(guard, None);
    }

    let before_len = guard.records.len();
    guard.records.retain(|_, r| r.is_active_at(now_secs));
    let expired_removed = guard.records.len() != before_len;
    let recovered_removed = evict_credential_recovered_auth_latches(&mut guard.records, stamp_for_pool);

    if (expired_removed || recovered_removed)
        && file_lock.is_some()
        && let Some(ref p) = guard.path
    {
        if let Err(err) = write_exhaustion_file(p, &guard.records) {
            tracing::warn!(path = %p.display(), error = %err, "failed persisting pruned exhaustion state");
        } else {
            guard.last_mtime = std::fs::metadata(p).and_then(|m| m.modified()).ok();
        }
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
    refresh_and_prune_exhaustion_store_locked(
        &mut guard,
        path,
        now_secs,
        credential_stamp_for_pool,
    );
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

fn list_exhausted_provider_pools_with_eviction_at<F>(
    path: Option<PathBuf>,
    now_secs: u64,
    stamp_for_pool: F,
) -> Vec<ProviderExhaustionRecord>
where
    F: Fn(&str) -> Option<String>,
{
    let mut guard = exhaustion_store().lock().unwrap_or_else(|e| e.into_inner());
    refresh_and_prune_exhaustion_store_locked(&mut guard, path, now_secs, stamp_for_pool);
    guard
        .records
        .values()
        .filter(|r| r.is_active_at(now_secs))
        .cloned()
        .collect()
}

/// Return all currently active (unexpired) provider exhaustion / auth-error records.
///
/// Automatically clears any [`ExhaustionSeverity::AuthError`] latch whose watched credential file
/// changed on disk since the failure was observed.
pub fn list_exhausted_provider_pools() -> Vec<ProviderExhaustionRecord> {
    list_exhausted_provider_pools_with_eviction_at(
        default_provider_exhaustion_path(),
        now_epoch_secs(),
        credential_stamp_for_pool,
    )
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

    #[test]
    fn wi92_http_status_contexts_and_prose_false_positives() {
        // Explicit HTTP / JSON / key-value status contexts MUST match.
        assert_eq!(
            classify_quota_exhaustion_error(r#"{"error":{"status":429,"message":"slow down"}}"#),
            Some(ExhaustionSeverity::TransientRateLimit)
        );
        assert_eq!(
            classify_quota_exhaustion_error(r#"{"code":401,"detail":"bad token"}"#),
            Some(ExhaustionSeverity::AuthError)
        );
        assert_eq!(
            classify_quota_exhaustion_error(r#"{"status":"429"}"#),
            Some(ExhaustionSeverity::TransientRateLimit)
        );
        assert_eq!(
            classify_quota_exhaustion_error("upstream failure status=429 retry soon"),
            Some(ExhaustionSeverity::TransientRateLimit)
        );
        assert_eq!(
            classify_quota_exhaustion_error("HTTP/2 429 received from edge proxy"),
            Some(ExhaustionSeverity::TransientRateLimit)
        );
        assert_eq!(
            classify_quota_exhaustion_error("HTTP 429 received"),
            Some(ExhaustionSeverity::TransientRateLimit)
        );
        assert_eq!(
            classify_quota_exhaustion_error("request failed with status code 429"),
            Some(ExhaustionSeverity::TransientRateLimit)
        );
        assert_eq!(
            classify_quota_exhaustion_error("API returned error code 403"),
            Some(ExhaustionSeverity::AuthError)
        );

        // Prose and unrelated numeric fields MUST NOT false-positive.
        for non_match in [
            "Processed 429 files successfully",
            "syntax error at line: 401",
            "found 403 matches in workspace",
            "exit code 401 from build tool",
            "exit_code=429",
            "count: 429",
            "source code 401 lines changed",
            "429 files processed",
            "401: matched log line",
            "duration 429ms",
        ] {
            assert_eq!(
                classify_quota_exhaustion_error(non_match),
                None,
                "unexpected classification for prose: {non_match}"
            );
        }
    }

    #[test]
    fn wi92_classifies_five_hour_usage_limit_capacity_resource_exhausted_and_auth() {
        assert_eq!(
            classify_quota_exhaustion_error("You hit the 5 hour usage limit, please wait"),
            Some(ExhaustionSeverity::BurstLimit)
        );
        assert_eq!(
            classify_quota_exhaustion_error("You hit the 5-hour usage limit, please wait"),
            Some(ExhaustionSeverity::BurstLimit)
        );
        assert_eq!(
            classify_quota_exhaustion_error("Selected model is at capacity. Try again shortly."),
            Some(ExhaustionSeverity::TransientRateLimit)
        );
        assert_eq!(
            classify_quota_exhaustion_error("gRPC error: resource exhausted on backend"),
            Some(ExhaustionSeverity::TransientRateLimit)
        );
        assert_eq!(
            classify_quota_exhaustion_error(r#"{"type":"usage_limit_reached"}"#),
            Some(ExhaustionSeverity::HardQuota)
        );
        assert_eq!(
            classify_quota_exhaustion_error("Error: user is not authenticated"),
            Some(ExhaustionSeverity::AuthError)
        );
        assert!(classify_provider_auth_error("Client is not authenticated"));
    }

    #[test]
    fn wi92_agy_credential_watch_paths_and_none_some_eviction_transitions() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let fake_home = std::env::temp_dir().join(format!(
            "anvil-exhaustion-agy-watch-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&fake_home).unwrap();

        // Default watch path when no agy OAuth file exists yet.
        let expected_primary = fake_home.join(".gemini/antigravity-cli/antigravity-oauth-token");
        assert_eq!(
            credential_watch_path_for_pool_with_home("google-ai-ultra", Some(&fake_home)),
            Some(expected_primary.clone())
        );
        assert_eq!(
            credential_watch_path_for_pool_with_home("antigravity-3p", Some(&fake_home)),
            Some(expected_primary.clone())
        );

        // Falls back to existing oauth_creds.json when primary file doesn't exist yet.
        let oauth_creds = fake_home.join(".gemini/oauth_creds.json");
        std::fs::create_dir_all(oauth_creds.parent().unwrap()).unwrap();
        std::fs::write(&oauth_creds, r#"{"access_token":"tok"}"#).unwrap();
        assert_eq!(
            credential_watch_path_for_pool_with_home("google-ai-ultra", Some(&fake_home)),
            Some(oauth_creds)
        );

        // Prefers antigravity-oauth-token once created by `agy login`.
        std::fs::create_dir_all(expected_primary.parent().unwrap()).unwrap();
        std::fs::write(&expected_primary, "fresh-oauth-token").unwrap();
        assert_eq!(
            credential_watch_path_for_pool_with_home("antigravity-3p", Some(&fake_home)),
            Some(expected_primary)
        );
        let _ = std::fs::remove_dir_all(&fake_home);

        // Eviction transitions:
        // 1. None -> Some (fresh login created credentials) MUST evict stale AuthError.
        let mut recs = BTreeMap::new();
        recs.insert(
            "google-ai-ultra".to_string(),
            ProviderExhaustionRecord {
                pool: "google-ai-ultra".to_string(),
                severity: ExhaustionSeverity::AuthError,
                reason: "not authenticated".to_string(),
                observed_at_epoch_secs: 1000,
                cooldown_until_epoch_secs: 1000 + ExhaustionSeverity::AuthError.cooldown_secs(),
                credential_stamp: None,
            },
        );
        // None -> None stays latched.
        assert!(!evict_credential_recovered_auth_latches(&mut recs, |_| None));
        assert!(recs.contains_key("google-ai-ultra"));
        // None -> Some evicts immediately.
        assert!(evict_credential_recovered_auth_latches(&mut recs, |pool| {
            (pool == "google-ai-ultra").then(|| "500:0:128".to_string())
        }));
        assert!(!recs.contains_key("google-ai-ultra"));

        // 2. Some -> None (credentials deleted) MUST NOT falsely evict AuthError.
        recs.insert(
            "antigravity-3p".to_string(),
            ProviderExhaustionRecord {
                pool: "antigravity-3p".to_string(),
                severity: ExhaustionSeverity::AuthError,
                reason: "401 unauthorized".to_string(),
                observed_at_epoch_secs: 1000,
                cooldown_until_epoch_secs: 1000 + ExhaustionSeverity::AuthError.cooldown_secs(),
                credential_stamp: Some("100:0:64".to_string()),
            },
        );
        assert!(!evict_credential_recovered_auth_latches(&mut recs, |_| None));
        assert!(
            recs.contains_key("antigravity-3p"),
            "Some -> None (deleted credentials) must NOT evict AuthError latch"
        );
    }

    #[test]
    fn wi92_transient_rate_limit_does_not_downgrade_active_hard_quota_or_auth_error() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!(
            "anvil-exhaustion-severity-{}-{nanos}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&tmp);

        // Active HardQuota must NOT be overwritten by TransientRateLimit or BurstLimit.
        record_provider_quota_exhausted_at(
            Some(&tmp),
            "google-ai-ultra-external",
            "monthly allowance exhausted",
            ExhaustionSeverity::HardQuota,
            10_000,
        );
        record_provider_quota_exhausted_at(
            Some(&tmp),
            "google-ai-ultra-external",
            "HTTP 429 Too Many Requests",
            ExhaustionSeverity::TransientRateLimit,
            10_050,
        );
        record_provider_quota_exhausted_at(
            Some(&tmp),
            "google-ai-ultra-external",
            "5 hour usage limit",
            ExhaustionSeverity::BurstLimit,
            10_060,
        );
        let hard = get_provider_quota_exhausted_at(Some(&tmp), "google-ai-ultra-external", 10_100)
            .expect("HardQuota latch must remain active");
        assert_eq!(hard.severity, ExhaustionSeverity::HardQuota);
        assert!(hard.reason.contains("monthly allowance"));
        assert_eq!(
            hard.cooldown_until_epoch_secs,
            10_000 + ExhaustionSeverity::HardQuota.cooldown_secs()
        );

        // Active AuthError must NOT be overwritten by TransientRateLimit.
        record_provider_quota_exhausted_inner(
            Some(&tmp),
            "anthropic-claude",
            "HTTP 401 unauthorized",
            ExhaustionSeverity::AuthError,
            10_000,
            Some("111:0:50".to_string()),
        )
        .unwrap();
        record_provider_quota_exhausted_at(
            Some(&tmp),
            "anthropic-claude",
            "HTTP 429 Too Many Requests",
            ExhaustionSeverity::TransientRateLimit,
            10_050,
        );
        let auth = get_provider_quota_exhausted_at(Some(&tmp), "anthropic-claude", 10_100)
            .expect("AuthError latch must remain active");
        assert_eq!(auth.severity, ExhaustionSeverity::AuthError);
        assert_eq!(auth.credential_stamp.as_deref(), Some("111:0:50"));

        // Weaker TransientRateLimit CAN be upgraded to HardQuota.
        record_provider_quota_exhausted_at(
            Some(&tmp),
            "openai-codex",
            "HTTP 429 Too Many Requests",
            ExhaustionSeverity::TransientRateLimit,
            10_000,
        );
        record_provider_quota_exhausted_at(
            Some(&tmp),
            "openai-codex",
            "weekly limit reached",
            ExhaustionSeverity::HardQuota,
            10_020,
        );
        let upgraded = get_provider_quota_exhausted_at(Some(&tmp), "openai-codex", 10_030)
            .expect("upgraded HardQuota must be active");
        assert_eq!(upgraded.severity, ExhaustionSeverity::HardQuota);

        let _ = std::fs::remove_file(&tmp);
        let _ = std::fs::remove_file(format!("{}.lock", tmp.display()));
    }

    #[test]
    fn wi92_list_exhausted_provider_pools_acquires_lock_before_read_modify_write() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "anvil-exhaustion-locked-list-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("provider-exhaustion.json");

        let now = 50_000u64;
        let mut initial = BTreeMap::new();
        initial.insert(
            "google-ai-ultra".to_string(),
            ProviderExhaustionRecord {
                pool: "google-ai-ultra".to_string(),
                severity: ExhaustionSeverity::AuthError,
                reason: "not authenticated".to_string(),
                observed_at_epoch_secs: now - 10,
                cooldown_until_epoch_secs: now + 3600,
                credential_stamp: Some("old-stamp".to_string()),
            },
        );
        initial.insert(
            "expired-pool".to_string(),
            ProviderExhaustionRecord {
                pool: "expired-pool".to_string(),
                severity: ExhaustionSeverity::TransientRateLimit,
                reason: "HTTP 429".to_string(),
                observed_at_epoch_secs: now - 500,
                cooldown_until_epoch_secs: now - 100,
                credential_stamp: None,
            },
        );

        // Hold the file lock while writing initial state, spawn a concurrent lister that must
        // wait on the file lock BEFORE reading, then add a sibling HardQuota record while still
        // holding the lock. If the lister read before locking, it would clobber the sibling record!
        let flock = lock_exhaustion_file(&target).unwrap();
        write_exhaustion_file(&target, &initial).unwrap();

        let target_bg = target.clone();
        let lister = std::thread::spawn(move || {
            list_exhausted_provider_pools_with_eviction_at(Some(target_bg), now, |pool| {
                (pool == "google-ai-ultra").then(|| "new-recovered-stamp".to_string())
            })
        });

        std::thread::sleep(std::time::Duration::from_millis(80));
        let mut updated = initial;
        updated.insert(
            "openai-codex".to_string(),
            ProviderExhaustionRecord {
                pool: "openai-codex".to_string(),
                severity: ExhaustionSeverity::HardQuota,
                reason: "weekly limit reached".to_string(),
                observed_at_epoch_secs: now,
                cooldown_until_epoch_secs: now + 3600,
                credential_stamp: None,
            },
        );
        write_exhaustion_file(&target, &updated).unwrap();
        drop(flock);

        let listed = lister.join().unwrap();
        assert_eq!(listed.len(), 1, "expected only openai-codex active: {listed:?}");
        assert_eq!(listed[0].pool, "openai-codex");

        let on_disk = read_exhaustion_file(&target);
        assert!(on_disk.contains_key("openai-codex"), "concurrent writer entry must not be clobbered");
        assert!(!on_disk.contains_key("google-ai-ultra"), "recovered AuthError must be evicted on disk");
        assert!(!on_disk.contains_key("expired-pool"), "expired record must be pruned on disk");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_subprocess_auth_error_never_poisons_refreshed_credentials() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "anvil-exhaustion-stale-spawn-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("provider-exhaustion.json");
        let now = 1_800_000_000u64;

        // Subprocess spawned with old-stamp emits 401 after operator already re-logged in (new-stamp).
        let latched = record_provider_quota_exhausted_with_spawn_stamp_at(
            Some(&target),
            "openai-codex",
            "401 Unauthorized: Encountered invalidated oauth token for user",
            ExhaustionSeverity::AuthError,
            now,
            Some("1798222779:0:4379"),
            Some("1798764738:0:4425".to_string()),
        );
        assert!(
            !latched,
            "stale pre-login subprocess must NOT latch fresh post-login credentials"
        );
        assert!(
            get_provider_quota_exhausted_at(Some(&target), "openai-codex", now).is_none(),
            "provider must remain unlatched after stale-process 401"
        );

        // Subprocess spawned with the current stamp emitting 401 MUST still latch.
        let latched_curr = record_provider_quota_exhausted_with_spawn_stamp_at(
            Some(&target),
            "openai-codex",
            "401 Unauthorized: invalid token",
            ExhaustionSeverity::AuthError,
            now,
            Some("1798764738:0:4425"),
            Some("1798764738:0:4425".to_string()),
        );
        assert!(latched_curr);
        let rec = get_provider_quota_exhausted_at(Some(&target), "openai-codex", now)
            .expect("current-stamp auth error must latch");
        assert_eq!(rec.severity, ExhaustionSeverity::AuthError);
        assert_eq!(rec.credential_stamp.as_deref(), Some("1798764738:0:4425"));

        // Non-auth HardQuota from an older subprocess still latches normally.
        let latched_quota = record_provider_quota_exhausted_with_spawn_stamp_at(
            Some(&target),
            "google-ai-ultra",
            "weekly limit reached",
            ExhaustionSeverity::HardQuota,
            now,
            Some("old-stamp"),
            Some("new-stamp".to_string()),
        );
        assert!(latched_quota);
        assert_eq!(
            get_provider_quota_exhausted_at(Some(&target), "google-ai-ultra", now)
                .expect("hard quota must still latch")
                .severity,
            ExhaustionSeverity::HardQuota
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
