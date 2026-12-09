//! Canonical runtime [`Model`] failover chain and hot-reloadable model wrapper.
//!
//! [`FallbackModel`] composes an ordered list of [`Model`] tiers (for example:
//! Tier 1 OAuth subscription -> Tier 2 API key -> Tier 3 local Ollama/OpenAI-compatible server).
//! When a higher-priority tier fails with a recoverable provider error (HTTP 401/403 auth expiry,
//! HTTP 429 rate limit/quota, HTTP 5xx server error, or transport/connection failure),
//! [`FallbackModel`] transparently fails over to the next tier on the **same turn**, applies a
//! bounded cooldown to the failing tier, and automatically clears that cooldown early whenever
//! an optional watched credential/config file changes on disk.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use async_trait::async_trait;
use serde_json::Value;

use crate::error::{HarnessError, Result};
use crate::model::{Model, ModelStream};
use crate::state::RunContext;
use crate::types::{ModelRequest, ModelResponse};

/// `Message.metadata` key naming the [`FallbackTier`] label that served the response.
pub const META_FALLBACK_TIER: &str = "fallback_tier";

/// `Message.metadata` boolean key set to `true` whenever a non-primary fallback tier handled the turn.
pub const META_FALLBACK_USED: &str = "fallback_used";

/// `Message.metadata` string key summarizing why the primary tier failed over (when fallback was used).
pub const META_FALLBACK_PRIMARY_ERROR: &str = "fallback_primary_error";

/// Default cooldown applied after an auth/session failure (401/403).
pub const DEFAULT_AUTH_COOLDOWN: Duration = Duration::from_secs(45);

/// Default cooldown applied after a rate-limit/quota failure (429).
pub const DEFAULT_RATE_LIMIT_COOLDOWN: Duration = Duration::from_secs(30);

/// Default cooldown applied after a transient 5xx/transport/unreachable failure.
pub const DEFAULT_TRANSIENT_COOLDOWN: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
}

fn read_file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some(FileStamp {
        modified: meta.modified().ok(),
        len: meta.len(),
    })
}

/// Classification of a provider error for [`FallbackModel`] failover decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailoverKind {
    Auth,
    RateLimit,
    Transient,
}

impl FailoverKind {
    pub fn default_cooldown(self) -> Duration {
        match self {
            Self::Auth => DEFAULT_AUTH_COOLDOWN,
            Self::RateLimit => DEFAULT_RATE_LIMIT_COOLDOWN,
            Self::Transient => DEFAULT_TRANSIENT_COOLDOWN,
        }
    }
}

/// Classify whether a [`HarnessError`] should trigger failover to the next configured tier.
pub fn classify_failover_error(err: &HarnessError) -> Option<FailoverKind> {
    let msg = match err {
        HarnessError::Model(m) | HarnessError::Config(m) => m.to_ascii_lowercase(),
        _ => return None,
    };

    if msg.contains("http 401")
        || msg.contains("http 403")
        || msg.contains("unauthorized")
        || msg.contains("invalid_api_key")
        || msg.contains("incorrect api key")
        || msg.contains("session has ended")
        || msg.contains("refresh_token_reused")
        || msg.contains("refresh token")
        || msg.contains("not configured")
        || msg.contains("re-authenticate")
    {
        return Some(FailoverKind::Auth);
    }

    if msg.contains("http 429")
        || msg.contains("rate limit")
        || msg.contains("rate_limit")
        || msg.contains("insufficient_quota")
        || msg.contains("quota exceeded")
        || msg.contains("too many requests")
    {
        return Some(FailoverKind::RateLimit);
    }

    if msg.contains("http 500")
        || msg.contains("http 502")
        || msg.contains("http 503")
        || msg.contains("http 504")
        || msg.contains("http 404")
        || msg.contains("http 408")
        || msg.contains("http 529")
        || msg.contains("overloaded")
        || msg.contains("timed out")
        || msg.contains("timeout")
        || msg.contains("connection refused")
        || msg.contains("connection reset")
        || msg.contains("request failed")
        || msg.contains("dns error")
        || msg.contains("broken pipe")
        || msg.contains("unreachable")
        || msg.contains("unavailable")
    {
        return Some(FailoverKind::Transient);
    }

    None
}

/// Snapshot of a [`FallbackModel`]'s live tier status for health endpoints and diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FallbackTierStatus {
    pub label: String,
    pub model_name: String,
    pub in_cooldown: bool,
    pub last_error: Option<String>,
}

/// One ordered tier inside a [`FallbackModel`].
#[derive(Clone)]
pub struct FallbackTier {
    pub label: String,
    pub model: Arc<dyn Model>,
    /// Optional credential/config file whose modification clears cooldown immediately.
    pub watch_path: Option<PathBuf>,
    /// Optional fixed cooldown override (when `None`, uses [`FailoverKind::default_cooldown`]).
    pub cooldown_override: Option<Duration>,
}

impl std::fmt::Debug for FallbackTier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FallbackTier")
            .field("label", &self.label)
            .field("model", &self.model.name())
            .field("watch_path", &self.watch_path)
            .finish()
    }
}

impl FallbackTier {
    /// Create a new tier with a human-readable label and model implementation.
    pub fn new(label: impl Into<String>, model: Arc<dyn Model>) -> Self {
        Self {
            label: label.into(),
            model,
            watch_path: None,
            cooldown_override: None,
        }
    }

    /// Watch a credential/config file so any on-disk update immediately clears cooldown.
    pub fn with_watch_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.watch_path = Some(path.into());
        self
    }

    /// Override the cooldown duration applied when this tier fails.
    pub fn with_cooldown(mut self, cooldown: Duration) -> Self {
        self.cooldown_override = Some(cooldown);
        self
    }
}

#[derive(Debug, Default)]
struct TierRuntimeState {
    cooldown_until: Option<Instant>,
    failed_file_stamp: Option<FileStamp>,
    last_error: Option<String>,
}

struct FallbackShared {
    display_name: String,
    tiers: Vec<FallbackTier>,
    states: Mutex<Vec<TierRuntimeState>>,
    last_active_idx: Mutex<usize>,
}

/// Ordered multi-tier [`Model`] adapter with automatic failover, bounded cooldowns,
/// and instant recovery when watched credential files update on disk.
#[derive(Clone)]
pub struct FallbackModel {
    inner: Arc<FallbackShared>,
}

impl std::fmt::Debug for FallbackModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let labels: Vec<&str> = self.inner.tiers.iter().map(|t| t.label.as_str()).collect();
        f.debug_struct("FallbackModel")
            .field("name", &self.inner.display_name)
            .field("tiers", &labels)
            .finish()
    }
}

impl FallbackModel {
    /// Construct a [`FallbackModel`] from one or more ordered tiers.
    pub fn new(tiers: Vec<FallbackTier>) -> Result<Self> {
        if tiers.is_empty() {
            return Err(HarnessError::Config(
                "FallbackModel requires at least one tier".to_string(),
            ));
        }
        let display_name = tiers[0].model.name().to_string();
        let states = (0..tiers.len())
            .map(|_| TierRuntimeState::default())
            .collect();
        Ok(Self {
            inner: Arc::new(FallbackShared {
                display_name,
                tiers,
                states: Mutex::new(states),
                last_active_idx: Mutex::new(0),
            }),
        })
    }

    /// Labels of all configured tiers in priority order.
    pub fn tier_labels(&self) -> Vec<String> {
        self.inner.tiers.iter().map(|t| t.label.clone()).collect()
    }

    /// Inspect live status of each tier.
    pub fn tier_statuses(&self) -> Vec<FallbackTierStatus> {
        let now = Instant::now();
        let states = self
            .inner
            .states
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.inner
            .tiers
            .iter()
            .enumerate()
            .map(|(idx, tier)| {
                let st = &states[idx];
                let in_cooldown = Self::is_cooled_down(tier, st, now);
                FallbackTierStatus {
                    label: tier.label.clone(),
                    model_name: tier.model.name().to_string(),
                    in_cooldown,
                    last_error: st.last_error.clone(),
                }
            })
            .collect()
    }

    /// Index of the most recent tier that succeeded.
    pub fn last_active_tier_index(&self) -> usize {
        *self
            .inner
            .last_active_idx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn is_cooled_down(tier: &FallbackTier, st: &TierRuntimeState, now: Instant) -> bool {
        let Some(until) = st.cooldown_until else {
            return false;
        };
        if now >= until {
            return false;
        }
        // If the watched credential/config file changed on disk, clear cooldown immediately!
        if let Some(ref path) = tier.watch_path {
            let current_stamp = read_file_stamp(path);
            if current_stamp != st.failed_file_stamp {
                return false;
            }
        }
        true
    }

    /// Compute attempt order: healthy (non-cooled-down) tiers first in priority order,
    /// followed by cooled-down tiers as a last-chance safety net so a transient blip never
    /// leaves all tiers permanently locked out.
    fn ordered_attempt_indices(&self) -> Vec<usize> {
        let now = Instant::now();
        let mut states = self
            .inner
            .states
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut ready = Vec::with_capacity(self.inner.tiers.len());
        let mut cooled = Vec::new();
        for (idx, tier) in self.inner.tiers.iter().enumerate() {
            if Self::is_cooled_down(tier, &states[idx], now) {
                cooled.push(idx);
            } else {
                // Cooldown expired or watched file changed on disk — clear stale markers.
                if states[idx].cooldown_until.is_some() {
                    states[idx].cooldown_until = None;
                    states[idx].failed_file_stamp = None;
                }
                ready.push(idx);
            }
        }
        ready.extend(cooled);
        ready
    }

    fn record_success(&self, idx: usize) {
        let mut states = self
            .inner
            .states
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        states[idx].cooldown_until = None;
        states[idx].failed_file_stamp = None;
        states[idx].last_error = None;
        *self
            .inner
            .last_active_idx
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = idx;
    }

    fn record_failure(&self, idx: usize, kind: FailoverKind, err_msg: String) {
        let tier = &self.inner.tiers[idx];
        let cooldown = tier.cooldown_override.unwrap_or_else(|| kind.default_cooldown());
        let stamp = tier.watch_path.as_deref().and_then(read_file_stamp);
        let mut states = self
            .inner
            .states
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        states[idx].cooldown_until = Some(Instant::now() + cooldown);
        states[idx].failed_file_stamp = stamp;
        states[idx].last_error = Some(err_msg);
    }
}

#[async_trait]
impl Model for FallbackModel {
    fn name(&self) -> &str {
        &self.inner.display_name
    }

    async fn complete(&self, request: ModelRequest, ctx: &RunContext) -> Result<ModelResponse> {
        let attempt_order = self.ordered_attempt_indices();
        let mut errors: Vec<(usize, String)> = Vec::new();
        let mut primary_error: Option<String> = None;

        for (attempt_pos, idx) in attempt_order.iter().copied().enumerate() {
            let tier = &self.inner.tiers[idx];
            match tier.model.complete(request.clone(), ctx).await {
                Ok(mut resp) => {
                    self.record_success(idx);
                    resp.message = resp
                        .message
                        .with_metadata(META_FALLBACK_TIER, Value::String(tier.label.clone()));
                    if idx > 0 {
                        resp.message = resp
                            .message
                            .with_metadata(META_FALLBACK_USED, Value::Bool(true));
                        if let Some(ref pe) = primary_error {
                            resp.message = resp.message.with_metadata(
                                META_FALLBACK_PRIMARY_ERROR,
                                Value::String(pe.clone()),
                            );
                        }
                    } else {
                        resp.message = resp
                            .message
                            .with_metadata(META_FALLBACK_USED, Value::Bool(false));
                    }
                    return Ok(resp);
                }
                Err(err) => {
                    let err_text = err.to_string();
                    if idx == 0 && primary_error.is_none() {
                        primary_error = Some(err_text.clone());
                    }
                    let has_more = attempt_pos + 1 < attempt_order.len();
                    if let Some(kind) = classify_failover_error(&err) {
                        self.record_failure(idx, kind, err_text.clone());
                        errors.push((idx, err_text));
                        if has_more {
                            continue;
                        }
                    } else if has_more && idx > 0 {
                        // A non-primary tier might be unconfigured/unsupported for a specific request shape;
                        // allow falling through to the remaining tiers.
                        errors.push((idx, err_text));
                        continue;
                    } else {
                        return Err(err);
                    }
                }
            }
        }

        let summary = errors
            .into_iter()
            .map(|(idx, msg)| format!("[{}] {}", self.inner.tiers[idx].label, msg))
            .collect::<Vec<_>>()
            .join(" | ");
        Err(HarnessError::Model(format!(
            "all fallback model tiers failed: {summary}"
        )))
    }

    async fn stream(&self, request: ModelRequest, ctx: &RunContext) -> Result<ModelStream> {
        let attempt_order = self.ordered_attempt_indices();
        let mut errors: Vec<(usize, String)> = Vec::new();

        for (attempt_pos, idx) in attempt_order.iter().copied().enumerate() {
            let tier = &self.inner.tiers[idx];
            match tier.model.stream(request.clone(), ctx).await {
                Ok(stream) => {
                    self.record_success(idx);
                    return Ok(stream);
                }
                Err(err) => {
                    let err_text = err.to_string();
                    let has_more = attempt_pos + 1 < attempt_order.len();
                    if let Some(kind) = classify_failover_error(&err) {
                        self.record_failure(idx, kind, err_text.clone());
                        errors.push((idx, err_text));
                        if has_more {
                            continue;
                        }
                    } else if has_more && idx > 0 {
                        errors.push((idx, err_text));
                        continue;
                    } else {
                        return Err(err);
                    }
                }
            }
        }

        let summary = errors
            .into_iter()
            .map(|(idx, msg)| format!("[{}] {}", self.inner.tiers[idx].label, msg))
            .collect::<Vec<_>>()
            .join(" | ");
        Err(HarnessError::Model(format!(
            "all fallback model tiers failed: {summary}"
        )))
    }
}

/// A lazy / hot-reloadable [`Model`] wrapper that rebuilds its inner [`Model`] automatically
/// whenever an optional watched credential/config file changes on disk (or whenever no inner
/// model has been constructed yet).
///
/// Ideal for mounting credentials from files like `~/.codex/auth.json` or
/// `~/.config/anvil-agents/secrets.env` inside a [`FallbackModel`] so editing the file activates
/// or recovers a tier with zero daemon restart!
pub struct ReloadableModel {
    fallback_name: String,
    watch_path: Option<PathBuf>,
    factory: Arc<dyn Fn() -> Result<Arc<dyn Model>> + Send + Sync>,
    cached: Mutex<Option<(Option<FileStamp>, Arc<dyn Model>)>>,
}

impl std::fmt::Debug for ReloadableModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReloadableModel")
            .field("name", &self.fallback_name)
            .field("watch_path", &self.watch_path)
            .finish()
    }
}

impl ReloadableModel {
    /// Create a reloadable model backed by `factory`, invalidating cache whenever `watch_path` changes.
    pub fn new(
        name: impl Into<String>,
        watch_path: Option<PathBuf>,
        factory: impl Fn() -> Result<Arc<dyn Model>> + Send + Sync + 'static,
    ) -> Self {
        let factory = Arc::new(factory);
        let initial_stamp = watch_path.as_deref().and_then(read_file_stamp);
        let initial = factory().ok().map(|m| (initial_stamp, m));
        Self {
            fallback_name: name.into(),
            watch_path,
            factory,
            cached: Mutex::new(initial),
        }
    }

    fn resolve_inner(&self) -> Result<Arc<dyn Model>> {
        let current_stamp = self.watch_path.as_deref().and_then(read_file_stamp);
        let mut guard = self.cached.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((ref prev_stamp, ref model)) = *guard
            && *prev_stamp == current_stamp
        {
            return Ok(Arc::clone(model));
        }
        let built = (self.factory)()?;
        *guard = Some((current_stamp, Arc::clone(&built)));
        Ok(built)
    }
}

#[async_trait]
impl Model for ReloadableModel {
    fn name(&self) -> &str {
        &self.fallback_name
    }

    async fn complete(&self, request: ModelRequest, ctx: &RunContext) -> Result<ModelResponse> {
        let inner = self.resolve_inner()?;
        inner.complete(request, ctx).await
    }

    async fn stream(&self, request: ModelRequest, ctx: &RunContext) -> Result<ModelStream> {
        let inner = self.resolve_inner()?;
        inner.stream(request, ctx).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::types::Message;

    struct ScriptedModel {
        model_name: String,
        calls: AtomicUsize,
        fail_until_call: usize,
        error_msg: String,
    }

    impl ScriptedModel {
        fn always_fail(name: &str, err: &str) -> Arc<Self> {
            Arc::new(Self {
                model_name: name.to_string(),
                calls: AtomicUsize::new(0),
                fail_until_call: usize::MAX,
                error_msg: err.to_string(),
            })
        }

        fn always_ok(name: &str) -> Arc<Self> {
            Arc::new(Self {
                model_name: name.to_string(),
                calls: AtomicUsize::new(0),
                fail_until_call: 0,
                error_msg: String::new(),
            })
        }

        fn fail_first_n(name: &str, n: usize, err: &str) -> Arc<Self> {
            Arc::new(Self {
                model_name: name.to_string(),
                calls: AtomicUsize::new(0),
                fail_until_call: n,
                error_msg: err.to_string(),
            })
        }
    }

    #[async_trait]
    impl Model for ScriptedModel {
        fn name(&self) -> &str {
            &self.model_name
        }

        async fn complete(&self, _req: ModelRequest, _ctx: &RunContext) -> Result<ModelResponse> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            if n <= self.fail_until_call {
                return Err(HarnessError::Model(self.error_msg.clone()));
            }
            let msg = Message::assistant(format!("reply-from-{}", self.model_name))
                .with_metadata("response_model", Value::String(self.model_name.clone()));
            Ok(ModelResponse {
                message: msg,
                stop_reason: crate::types::StopReason::EndTurn,
                usage: None,
            })
        }
    }

    #[tokio::test]
    async fn fails_over_on_oauth_401_and_recovers_immediately_when_watched_file_changes() {
        let dir = std::env::temp_dir().join(format!(
            "harness-fallback-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let auth_file = dir.join("auth.json");
        std::fs::write(&auth_file, r#"{"v":1}"#).unwrap();

        let primary = ScriptedModel::fail_first_n(
            "gpt-6.2-sol",
            1,
            "OpenAI OAuth token refresh returned HTTP 401: Your session has ended.",
        );
        let fallback = ScriptedModel::always_ok("gpt-5.4-mini");

        let chain = FallbackModel::new(vec![
            FallbackTier::new("codex-oauth", primary.clone())
                .with_watch_path(&auth_file)
                .with_cooldown(Duration::from_secs(60)),
            FallbackTier::new("openai-api-key", fallback.clone()),
        ])
        .unwrap();

        let ctx = RunContext::new("test-fallback", crate::state::State::new());
        let req = ModelRequest {
            system_prompt: None,
            messages: vec![Message::user("hello")],
            tools: Vec::new(),
            metadata: Default::default(),
        };

        // Call 1: Primary fails 401 -> immediately fails over to Tier 2 on the same turn!
        let r1 = chain.complete(req.clone(), &ctx).await.unwrap();
        assert_eq!(r1.message.content, "reply-from-gpt-5.4-mini");
        assert_eq!(
            r1.message.metadata.get(META_FALLBACK_TIER).and_then(Value::as_str),
            Some("openai-api-key")
        );
        assert_eq!(
            r1.message.metadata.get(META_FALLBACK_USED).and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(primary.calls.load(Ordering::SeqCst), 1);
        assert_eq!(fallback.calls.load(Ordering::SeqCst), 1);

        // Call 2: Primary is still in cooldown -> goes straight to Tier 2 without hitting primary!
        let r2 = chain.complete(req.clone(), &ctx).await.unwrap();
        assert_eq!(r2.message.content, "reply-from-gpt-5.4-mini");
        assert_eq!(primary.calls.load(Ordering::SeqCst), 1);
        assert_eq!(fallback.calls.load(Ordering::SeqCst), 2);

        // Now user re-signs in and updates auth.json on disk -> cooldown clears instantly!
        std::fs::write(&auth_file, r#"{"v":2,"fresh":true}"#).unwrap();

        // Call 3: Primary is tried again immediately and succeeds!
        let r3 = chain.complete(req, &ctx).await.unwrap();
        assert_eq!(r3.message.content, "reply-from-gpt-6.2-sol");
        assert_eq!(
            r3.message.metadata.get(META_FALLBACK_TIER).and_then(Value::as_str),
            Some("codex-oauth")
        );
        assert_eq!(
            r3.message.metadata.get(META_FALLBACK_USED).and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(primary.calls.load(Ordering::SeqCst), 2);
        assert_eq!(fallback.calls.load(Ordering::SeqCst), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn reloadable_model_activates_hot_when_secrets_file_gets_key() {
        let dir = std::env::temp_dir().join(format!(
            "harness-reload-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let secrets = dir.join("secrets.env");
        std::fs::write(&secrets, "OPENAI_API_KEY=\n").unwrap();

        let secrets_c = secrets.clone();
        let reloadable = Arc::new(ReloadableModel::new(
            "openai-api-key",
            Some(secrets.clone()),
            move || {
                let raw = std::fs::read_to_string(&secrets_c).unwrap_or_default();
                let has_key = raw
                    .lines()
                    .any(|l| l.starts_with("OPENAI_API_KEY=") && l.len() > "OPENAI_API_KEY=".len());
                if has_key {
                    Ok(ScriptedModel::always_ok("gpt-5.4-mini"))
                } else {
                    Err(HarnessError::Model("OPENAI_API_KEY not configured".into()))
                }
            },
        ));

        let primary = ScriptedModel::always_fail("gpt-6.2-sol", "HTTP 401: session has ended");
        let chain = FallbackModel::new(vec![
            FallbackTier::new("codex-oauth", primary),
            FallbackTier::new("openai-api-key", reloadable).with_watch_path(&secrets),
        ])
        .unwrap();

        let ctx = RunContext::new("test-fallback", crate::state::State::new());
        let req = ModelRequest {
            system_prompt: None,
            messages: vec![Message::user("ping")],
            tools: Vec::new(),
            metadata: Default::default(),
        };

        // Before pasting key: both tiers fail cleanly.
        assert!(chain.complete(req.clone(), &ctx).await.is_err());

        // User pastes key into secrets.env -> next call succeeds immediately without restart!
        std::fs::write(&secrets, "OPENAI_API_KEY=sk-live-test\n").unwrap();
        let resp = chain.complete(req, &ctx).await.unwrap();
        assert_eq!(resp.message.content, "reply-from-gpt-5.4-mini");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
