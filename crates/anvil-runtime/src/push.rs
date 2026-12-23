//! Direct Apple Push Notification service (APNs) HTTP/2 sender and Steward-gated
//! Execution Inbox push notification watcher.
//!
//! Features:
//! - Pure-Rust ES256 (P-256) JWT signing of Apple `.p8` Auth Keys via `ring` (50-minute JWT cache)
//! - Direct HTTP/2 delivery to `api.push.apple.com` / `api.sandbox.push.apple.com` (no relay required)
//! - Loads APNs credentials from `ANVIL_APNS_*` env vars or `0600`-protected `<data_dir>/apns_config.json`
//! - Steward-gated, burst-coalesced inbox watcher with durable SQLite receipt deduplication
//! - Per-device category & severity preferences plus live iOS badge-count synchronization

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use anvil_protocol::{
    ApnsConfigInputDto, ApnsEnvironment, ApnsStatusDto, DEFAULT_IOS_BUNDLE_ID, InboxEntryDto,
    InboxSeverity, PushTestResultDto,
};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as BASE64_STD, URL_SAFE_NO_PAD as BASE64_URL};
use chrono::{DateTime, Utc};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use crate::AnvilRuntime;
use crate::error::{Result, RuntimeError};
use crate::event_log::StoredPushDevice;

const APNS_CONFIG_FILENAME: &str = "apns_config.json";
/// Apple requires APNs provider JWT tokens to be refreshed at most once every 20 minutes
/// and rejects tokens older than 60 minutes. 50 minutes sits safely in the sweet spot.
const JWT_TTL_SECS: u64 = 50 * 60;
/// Coalescing window for non-Steward inbox push triggers so rapid bursts collapse into 1 alert.
const PUSH_COALESCE_QUIET_MS: u64 = 3_200;
const PUSH_COALESCE_MAX_WAIT_MS: u64 = 6_000;
/// Periodic fallback sweep for non-event inbox sources (e.g. leases, disk, host offline).
const PUSH_PERIODIC_SWEEP_SECS: u64 = 30;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedApnsConfig {
    key_id: String,
    team_id: String,
    #[serde(default = "default_bundle_id")]
    bundle_id: String,
    private_key_pem: String,
    #[serde(default)]
    default_environment: ApnsEnvironment,
}

fn default_bundle_id() -> String {
    DEFAULT_IOS_BUNDLE_ID.to_string()
}

#[derive(Clone)]
struct LoadedApnsCredentials {
    source: String,
    key_id: String,
    team_id: String,
    bundle_id: String,
    default_environment: ApnsEnvironment,
    key_pair: Arc<EcdsaKeyPair>,
    public_key_bytes: Vec<u8>,
}

fn build_apns_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .use_rustls_tls()
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

struct CachedJwt {
    token: String,
    key_id: String,
    team_id: String,
    minted_at: Instant,
}

#[derive(Debug, Clone, Default)]
struct PushDeliveryTelemetry {
    last_delivery_at: Option<DateTime<Utc>>,
    last_delivery_error: Option<String>,
}

#[derive(Debug, Clone)]
enum InboxPushTrigger {
    InboxChanged { reason: String, after_steward: bool },
}

/// Outcome of a single APNs HTTP/2 request.
#[derive(Debug, Clone)]
pub struct ApnsSendOutcome {
    pub delivered: bool,
    pub status_code: u16,
    pub apns_reason: Option<String>,
    pub invalidate_token: bool,
    pub error_message: Option<String>,
}

/// Thread-safe APNs push sender & Steward-aware inbox push watcher owned by `AnvilRuntime`.
#[derive(Clone)]
pub struct InboxPushCoordinator {
    data_dir: Option<PathBuf>,
    http: Arc<RwLock<reqwest::Client>>,
    rng: Arc<SystemRandom>,
    credentials: Arc<RwLock<Option<LoadedApnsCredentials>>>,
    jwt_cache: Arc<Mutex<Option<CachedJwt>>>,
    telemetry: Arc<RwLock<PushDeliveryTelemetry>>,
    trigger_tx: Arc<RwLock<Option<mpsc::UnboundedSender<InboxPushTrigger>>>>,
    override_apns_base_url: Option<String>,
}

impl InboxPushCoordinator {
    pub fn new(data_dir: Option<PathBuf>) -> Self {
        let http = Arc::new(RwLock::new(build_apns_http_client()));
        let rng = Arc::new(SystemRandom::new());
        let initial_creds = load_apns_credentials_from_env_or_disk(data_dir.as_deref(), &rng);
        if let Some(ref creds) = initial_creds {
            info!(
                source = %creds.source,
                key_id = %creds.key_id,
                team_id = %creds.team_id,
                bundle_id = %creds.bundle_id,
                env = %creds.default_environment.as_str(),
                "APNs direct HTTP/2 push sender configured"
            );
        }
        Self {
            data_dir,
            http,
            rng,
            credentials: Arc::new(RwLock::new(initial_creds)),
            jwt_cache: Arc::new(Mutex::new(None)),
            telemetry: Arc::new(RwLock::new(PushDeliveryTelemetry::default())),
            trigger_tx: Arc::new(RwLock::new(None)),
            override_apns_base_url: std::env::var("ANVIL_APNS_BASE_URL")
                .ok()
                .map(|s| s.trim().trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty()),
        }
    }

    fn http_client(&self) -> reqwest::Client {
        self.http
            .read()
            .map(|c| c.clone())
            .unwrap_or_else(|_| build_apns_http_client())
    }

    /// Replace the HTTP/2 connection pool so APNs opens a fresh connection instead of reusing a
    /// persistent connection bound to a previous provider JWT (`TooManyProviderTokenUpdates`).
    fn reset_http_client(&self) {
        if let Ok(mut guard) = self.http.write() {
            *guard = build_apns_http_client();
        }
    }

    fn register_sender(&self, tx: mpsc::UnboundedSender<InboxPushTrigger>) {
        if let Ok(mut guard) = self.trigger_tx.write() {
            *guard = Some(tx);
        }
    }

    /// Notify the background push watcher that inbox-affecting state changed.
    pub fn notify_inbox_changed(&self, reason: impl Into<String>, after_steward: bool) {
        if let Ok(guard) = self.trigger_tx.read()
            && let Some(tx) = guard.as_ref()
        {
            let _ = tx.send(InboxPushTrigger::InboxChanged {
                reason: reason.into(),
                after_steward,
            });
        }
    }

    pub fn is_apns_configured(&self) -> bool {
        self.credentials
            .read()
            .map(|c| c.is_some())
            .unwrap_or(false)
    }

    /// Validate and persist APNs `.p8` credentials to `<data_dir>/apns_config.json` (`0600`).
    pub fn configure_apns(&self, input: ApnsConfigInputDto) -> Result<ApnsStatusDto> {
        let key_id = input.key_id.trim().to_string();
        let team_id = input.team_id.trim().to_string();
        if key_id.is_empty() {
            return Err(RuntimeError::InvalidArgument(
                "APNs key_id cannot be empty".to_string(),
            ));
        }
        if team_id.is_empty() {
            return Err(RuntimeError::InvalidArgument(
                "APNs team_id cannot be empty".to_string(),
            ));
        }
        let bundle_id = if input.bundle_id.trim().is_empty() {
            DEFAULT_IOS_BUNDLE_ID.to_string()
        } else {
            input.bundle_id.trim().to_string()
        };

        /// Maximum allowed byte size for an APNs `.p8` private key file or inline PEM (64 KiB, `M3`).
        const MAX_APNS_P8_KEY_BYTES: u64 = 64 * 1024;

        let pem = match (
            input.private_key_pem.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            input.private_key_path.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        ) {
            (Some(pem), _) => {
                if (pem.len() as u64) > MAX_APNS_P8_KEY_BYTES {
                    return Err(RuntimeError::InvalidArgument(format!(
                        "APNs private_key_pem exceeds maximum size of {MAX_APNS_P8_KEY_BYTES} bytes"
                    )));
                }
                pem.to_string()
            }
            (None, Some(path)) => {
                use std::io::Read;
                let meta = std::fs::metadata(path).map_err(|e| {
                    RuntimeError::InvalidArgument(format!(
                        "failed inspecting APNs .p8 key '{path}': {e}"
                    ))
                })?;
                if !meta.is_file() {
                    return Err(RuntimeError::InvalidArgument(format!(
                        "APNs .p8 key '{path}' must be a regular file"
                    )));
                }
                if meta.len() > MAX_APNS_P8_KEY_BYTES {
                    return Err(RuntimeError::InvalidArgument(format!(
                        "APNs .p8 key '{path}' ({} bytes) exceeds maximum size of {MAX_APNS_P8_KEY_BYTES} bytes",
                        meta.len()
                    )));
                }
                let file = std::fs::File::open(path).map_err(|e| {
                    RuntimeError::InvalidArgument(format!(
                        "failed opening APNs .p8 key '{path}': {e}"
                    ))
                })?;
                let mut raw = Vec::with_capacity((meta.len() as usize).min(4096));
                file.take(MAX_APNS_P8_KEY_BYTES.saturating_add(1))
                    .read_to_end(&mut raw)
                    .map_err(|e| {
                        RuntimeError::InvalidArgument(format!(
                            "failed reading APNs .p8 key '{path}': {e}"
                        ))
                    })?;
                if (raw.len() as u64) > MAX_APNS_P8_KEY_BYTES {
                    return Err(RuntimeError::InvalidArgument(format!(
                        "APNs .p8 key '{path}' exceeds maximum size of {MAX_APNS_P8_KEY_BYTES} bytes"
                    )));
                }
                String::from_utf8(raw).map_err(|e| {
                    RuntimeError::InvalidArgument(format!(
                        "APNs .p8 key '{path}' is not valid UTF-8: {e}"
                    ))
                })?
            }
            (None, None) => {
                return Err(RuntimeError::InvalidArgument(
                    "either private_key_pem or private_key_path is required".to_string(),
                ));
            }
        };

        // Parse & cryptographically validate the ES256 PKCS#8 private key before persisting!
        let key_pair = parse_apns_p8_pem(&pem, &self.rng)?;
        let public_key_bytes = key_pair.public_key().as_ref().to_vec();

        if let Some(dir) = self.data_dir.as_deref() {
            let persisted = PersistedApnsConfig {
                key_id: key_id.clone(),
                team_id: team_id.clone(),
                bundle_id: bundle_id.clone(),
                private_key_pem: pem,
                default_environment: input.default_environment,
            };
            write_persisted_apns_config(dir, &persisted)?;
        }

        let signing_identity_changed = self
            .credentials
            .read()
            .ok()
            .and_then(|g| {
                g.as_ref().map(|prev| {
                    prev.key_id != key_id
                        || prev.team_id != team_id
                        || prev.public_key_bytes != public_key_bytes
                })
            })
            .unwrap_or(true);

        let loaded = LoadedApnsCredentials {
            source: if self.data_dir.is_some() {
                "persisted_config".to_string()
            } else {
                "memory".to_string()
            },
            key_id,
            team_id,
            bundle_id,
            default_environment: input.default_environment,
            key_pair: Arc::new(key_pair),
            public_key_bytes,
        };

        if let Ok(mut guard) = self.credentials.write() {
            *guard = Some(loaded);
        }
        if signing_identity_changed {
            if let Ok(mut cache) = self.jwt_cache.lock() {
                *cache = None;
            }
            // Drop any pooled HTTP/2 connection bound to the previous APNs provider token so
            // Apple does not reject the new key's JWT with `429 TooManyProviderTokenUpdates`.
            self.reset_http_client();
        }
        if let Ok(mut tel) = self.telemetry.write() {
            tel.last_delivery_error = None;
        }

        Ok(self.status(0))
    }

    /// Return safe public APNs status (never includes `.p8` private key bytes).
    pub fn status(&self, registered_device_count: usize) -> ApnsStatusDto {
        let tel = self
            .telemetry
            .read()
            .map(|t| t.clone())
            .unwrap_or_default();
        let creds = self.credentials.read().ok().and_then(|c| c.clone());
        match creds {
            Some(c) => ApnsStatusDto {
                configured: true,
                source: Some(c.source),
                team_id: Some(c.team_id),
                key_id: Some(c.key_id),
                bundle_id: c.bundle_id,
                default_environment: c.default_environment,
                registered_device_count,
                last_delivery_at: tel.last_delivery_at,
                last_delivery_error: tel.last_delivery_error,
            },
            None => ApnsStatusDto {
                configured: false,
                source: None,
                team_id: None,
                key_id: None,
                bundle_id: DEFAULT_IOS_BUNDLE_ID.to_string(),
                default_environment: ApnsEnvironment::Production,
                registered_device_count,
                last_delivery_at: tel.last_delivery_at,
                last_delivery_error: tel.last_delivery_error,
            },
        }
    }

    /// Mint or reuse the cached ES256 APNs JWT bearer token.
    fn bearer_jwt(&self) -> Result<(String, LoadedApnsCredentials)> {
        let creds = self
            .credentials
            .read()
            .ok()
            .and_then(|c| c.clone())
            .ok_or_else(|| {
                RuntimeError::InvalidArgument(
                    "APNs is not configured on this daemon. Run `anvil-agentd push configure-apns` or set ANVIL_APNS_KEY_ID, ANVIL_APNS_TEAM_ID, and ANVIL_APNS_KEY_PATH.".to_string(),
                )
            })?;

        if let Ok(guard) = self.jwt_cache.lock()
            && let Some(cached) = guard.as_ref()
            && cached.key_id == creds.key_id
            && cached.team_id == creds.team_id
            && cached.minted_at.elapsed().as_secs() < JWT_TTL_SECS
        {
            return Ok((cached.token.clone(), creds));
        }

        let now_unix = Utc::now().timestamp();
        let token = sign_apns_jwt(&creds.key_pair, &creds.key_id, &creds.team_id, now_unix, &self.rng)?;
        if let Ok(mut guard) = self.jwt_cache.lock() {
            *guard = Some(CachedJwt {
                token: token.clone(),
                key_id: creds.key_id.clone(),
                team_id: creds.team_id.clone(),
                minted_at: Instant::now(),
            });
        }
        Ok((token, creds))
    }

    /// Send one raw APNs HTTP/2 notification to a specific registered device.
    pub async fn send_raw_to_device(
        &self,
        device: &StoredPushDevice,
        payload: &Value,
        push_type: &str,
        priority: u8,
        collapse_id: Option<&str>,
    ) -> ApnsSendOutcome {
        let (jwt, creds) = match self.bearer_jwt() {
            Ok(pair) => pair,
            Err(err) => {
                return ApnsSendOutcome {
                    delivered: false,
                    status_code: 0,
                    apns_reason: None,
                    invalidate_token: false,
                    error_message: Some(err.to_string()),
                };
            }
        };

        let base = self
            .override_apns_base_url
            .as_deref()
            .unwrap_or_else(|| device.environment.host());
        let url = format!("{base}/3/device/{}", device.push_token);
        let topic = if device.bundle_id.trim().is_empty() {
            creds.bundle_id.as_str()
        } else {
            device.bundle_id.as_str()
        };

        for attempt in 0..2 {
            let mut req = self
                .http_client()
                .post(&url)
                .bearer_auth(&jwt)
                .header("apns-topic", topic)
                .header("apns-push-type", push_type)
                .header("apns-priority", priority.to_string())
                .json(payload);

            if let Some(cid) = collapse_id.filter(|s| !s.is_empty()) {
                let clipped: String = cid.chars().take(64).collect();
                req = req.header("apns-collapse-id", clipped);
            }

            match req.send().await {
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    if resp.status().is_success() {
                        let now = Utc::now();
                        if let Ok(mut tel) = self.telemetry.write() {
                            tel.last_delivery_at = Some(now);
                            tel.last_delivery_error = None;
                        }
                        return ApnsSendOutcome {
                            delivered: true,
                            status_code: status,
                            apns_reason: None,
                            invalidate_token: false,
                            error_message: None,
                        };
                    }

                    let body = resp.text().await.unwrap_or_default();
                    let reason = serde_json::from_str::<Value>(&body)
                        .ok()
                        .and_then(|v| v.get("reason").and_then(Value::as_str).map(ToString::to_string));

                    if reason.as_deref() == Some("TooManyProviderTokenUpdates") && attempt == 0 {
                        // A pooled HTTP/2 connection can remain pinned to a prior provider JWT after
                        // a key rotation. Reset the pool and retry once with the exact same cached JWT.
                        self.reset_http_client();
                        continue;
                    }
                    if reason.as_deref() == Some("ExpiredProviderToken")
                        && let Ok(mut cache) = self.jwt_cache.lock()
                    {
                        *cache = None;
                    }

                    let invalidate = status == 410
                        || matches!(
                            reason.as_deref(),
                            Some("Unregistered" | "BadDeviceToken")
                        );
                    let msg = match reason.as_deref() {
                        Some("TopicDisallowed") => format!(
                            "APNs HTTP {status}: TopicDisallowed (verify APNs key '{}' permits topic '{topic}' for environment '{}')",
                            creds.key_id,
                            device.environment.as_str()
                        ),
                        Some(r) => format!("APNs HTTP {status}: {r}"),
                        None if !body.trim().is_empty() => format!("APNs HTTP {status}: {}", body.trim()),
                        None => format!("APNs HTTP {status}"),
                    };
                    if let Ok(mut tel) = self.telemetry.write() {
                        tel.last_delivery_error = Some(msg.clone());
                    }
                    return ApnsSendOutcome {
                        delivered: false,
                        status_code: status,
                        apns_reason: reason,
                        invalidate_token: invalidate,
                        error_message: Some(msg),
                    };
                }
                Err(err) => {
                    let msg = format!("APNs request failed: {err}");
                    if let Ok(mut tel) = self.telemetry.write() {
                        tel.last_delivery_error = Some(msg.clone());
                    }
                    return ApnsSendOutcome {
                        delivered: false,
                        status_code: 0,
                        apns_reason: None,
                        invalidate_token: false,
                        error_message: Some(msg),
                    };
                }
            }
        }

        ApnsSendOutcome {
            delivered: false,
            status_code: 0,
            apns_reason: None,
            invalidate_token: false,
            error_message: Some("APNs delivery exhausted retry attempts".to_string()),
        }
    }

    /// Seed push receipts for a newly registered device using the current open inbox so initial
    /// pairing does not flood the user with old notifications.
    pub async fn seed_receipts_for_device(&self, runtime: &AnvilRuntime, device_id: &str) {
        if let Ok(inbox) = runtime.get_execution_inbox().await {
            let pairs: Vec<(String, String)> = inbox
                .entries
                .iter()
                .map(|e| (e.id.clone(), effective_entry_fingerprint(e)))
                .collect();
            let badge = inbox.total_count as u32;
            let store = Arc::clone(runtime.store());
            let did = device_id.to_string();
            let _ = tokio::task::spawn_blocking(move || {
                if let Err(err) = store.record_push_receipts(&did, &pairs) {
                    warn!(device_id = %did, "failed seeding initial inbox push receipts: {err}");
                }
                let _ = store.record_push_delivery_result(&did, None, None, false, Some(badge));
            })
            .await;
        }
    }

    /// Evaluate the Steward-curated Execution Inbox and send deduplicated, burst-grouped APNs
    /// notifications (plus silent badge syncs) to all active registered mobile devices.
    pub async fn evaluate_and_dispatch_inbox(&self, runtime: &AnvilRuntime, reason: &str) {
        if !runtime.leadership().is_writable_leader() {
            return;
        }
        if !self.is_apns_configured() {
            return;
        }
        let store = Arc::clone(runtime.store());
        let devices = match tokio::task::spawn_blocking(move || store.list_push_devices(false))
            .await
            .ok()
            .and_then(|r| r.ok())
        {
            Some(d) if !d.is_empty() => d,
            _ => return,
        };
        let inbox = match runtime.get_execution_inbox().await {
            Ok(i) => i,
            Err(err) => {
                debug!(reason = %reason, "inbox push watcher could not load inbox: {err}");
                return;
            }
        };

        let open_count = inbox.total_count as u32;

        for device in devices {
            if !device.preferences.enabled {
                continue;
            }

            let candidates: Vec<(usize, String, String)> = inbox
                .entries
                .iter()
                .enumerate()
                .filter(|(_, entry)| {
                    device
                        .preferences
                        .matches_inbox_item(entry.category, entry.severity)
                })
                .map(|(idx, entry)| (idx, entry.id.clone(), effective_entry_fingerprint(entry)))
                .collect();

            let store = Arc::clone(runtime.store());
            let did = device.device_id.clone();
            let fresh_indices = tokio::task::spawn_blocking(move || {
                let mut out = Vec::new();
                for (idx, entry_id, fp) in candidates {
                    let already_sent = store
                        .has_push_receipt(&did, &entry_id, &fp)
                        .unwrap_or(false);
                    if !already_sent {
                        out.push(idx);
                    }
                }
                out
            })
            .await
            .unwrap_or_default();

            let fresh_entries: Vec<&InboxEntryDto> = fresh_indices
                .into_iter()
                .filter_map(|idx| inbox.entries.get(idx))
                .collect();

            if !fresh_entries.is_empty() {
                let (payload, priority, collapse_id) =
                    build_inbox_apns_payload(&fresh_entries, open_count);
                let outcome = self
                    .send_raw_to_device(&device, &payload, "alert", priority, Some(&collapse_id))
                    .await;
                if outcome.delivered {
                    let pairs: Vec<(String, String)> = fresh_entries
                        .iter()
                        .map(|e| (e.id.clone(), effective_entry_fingerprint(e)))
                        .collect();
                    let store = Arc::clone(runtime.store());
                    let did = device.device_id.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = store.record_push_receipts(&did, &pairs);
                        let _ = store.record_push_delivery_result(
                            &did,
                            Some(Utc::now()),
                            None,
                            false,
                            Some(open_count),
                        );
                    })
                    .await;
                    info!(
                        device_id = %device.device_id,
                        count = fresh_entries.len(),
                        badge = open_count,
                        reason = %reason,
                        "delivered APNs inbox push"
                    );
                } else {
                    warn!(
                        device_id = %device.device_id,
                        reason = %reason,
                        err = ?outcome.error_message,
                        invalidate = outcome.invalidate_token,
                        "APNs inbox push failed"
                    );
                    let store = Arc::clone(runtime.store());
                    let did = device.device_id.clone();
                    let err_msg = outcome.error_message.clone();
                    let invalidate = outcome.invalidate_token;
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = store.record_push_delivery_result(
                            &did,
                            None,
                            err_msg.as_deref(),
                            invalidate,
                            None,
                        );
                    })
                    .await;
                }
            } else if device
                .last_badge_count
                .is_some_and(|prev| prev != open_count)
            {
                // Keep iOS home-screen badge accurate when items are cleared on Desktop or by Steward.
                let badge_payload = json!({
                    "aps": {
                        "badge": open_count,
                        "content-available": 1,
                    },
                    "anvil": {
                        "surface": "inbox_reels",
                        "badge_sync": true,
                        "open_count": open_count,
                    }
                });
                let outcome = self
                    .send_raw_to_device(
                        &device,
                        &badge_payload,
                        "background",
                        5,
                        Some("anvil-inbox-badge"),
                    )
                    .await;
                if outcome.delivered {
                    let store = Arc::clone(runtime.store());
                    let did = device.device_id.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = store.record_push_delivery_result(
                            &did,
                            None,
                            None,
                            false,
                            Some(open_count),
                        );
                    })
                    .await;
                } else if outcome.invalidate_token {
                    let store = Arc::clone(runtime.store());
                    let did = device.device_id.clone();
                    let err_msg = outcome.error_message.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = store.record_push_delivery_result(
                            &did,
                            None,
                            err_msg.as_deref(),
                            true,
                            None,
                        );
                    })
                    .await;
                }
            }
        }
    }

    /// Optional push for general outbound chat messages when a device explicitly opted into
    /// `include_chat_messages = true` (non-reply messages; reply-requiring ones go through Inbox).
    pub async fn notify_general_chat_message(
        &self,
        runtime: &AnvilRuntime,
        message_id: &str,
        project_id: Option<&str>,
        content: &str,
    ) {
        if !runtime.leadership().is_writable_leader() || !self.is_apns_configured() {
            return;
        }
        let store = Arc::clone(runtime.store());
        let devices = match tokio::task::spawn_blocking(move || store.list_push_devices(false))
            .await
            .ok()
            .and_then(|r| r.ok())
        {
            Some(d) => d,
            None => return,
        };
        let opted_in: Vec<StoredPushDevice> = devices
            .into_iter()
            .filter(|d| d.preferences.enabled && d.preferences.include_chat_messages)
            .collect();
        if opted_in.is_empty() {
            return;
        }
        let title = match project_id.filter(|s| !s.trim().is_empty()) {
            Some(pid) => format!("Anvil · {pid}"),
            None => "Anvil Agents".to_string(),
        };
        let body = clip_text(content, 180);
        let payload = json!({
            "aps": {
                "alert": {
                    "title": title,
                    "body": body,
                },
                "sound": "default",
                "thread-id": "anvil-chat",
            },
            "anvil": {
                "surface": "chat",
                "message_id": message_id,
                "project_id": project_id,
            }
        });
        for device in opted_in {
            let outcome = self
                .send_raw_to_device(&device, &payload, "alert", 10, Some(message_id))
                .await;
            let store = Arc::clone(runtime.store());
            let did = device.device_id.clone();
            let delivered_at = if outcome.delivered {
                Some(Utc::now())
            } else {
                None
            };
            let err_msg = outcome.error_message.clone();
            let invalidate = outcome.invalidate_token;
            let _ = tokio::task::spawn_blocking(move || {
                let _ = store.record_push_delivery_result(
                    &did,
                    delivered_at,
                    err_msg.as_deref(),
                    invalidate,
                    None,
                );
            })
            .await;
        }
    }

    /// Send an explicit test notification to one device or all active devices.
    pub async fn send_test_push(
        &self,
        runtime: &AnvilRuntime,
        device_id: Option<&str>,
        title: Option<&str>,
        body: Option<&str>,
    ) -> Result<PushTestResultDto> {
        if !self.is_apns_configured() {
            return Err(RuntimeError::InvalidArgument(
                "APNs is not configured on the Leader daemon yet. Run `anvil-agentd push configure-apns --key-id <KEY_ID> --team-id <TEAM_ID> --key-file <AuthKey.p8>` first.".to_string(),
            ));
        }
        let store = Arc::clone(runtime.store());
        let requested_did = device_id
            .filter(|s| !s.trim().is_empty())
            .map(ToString::to_string);
        let targets: Vec<StoredPushDevice> = tokio::task::spawn_blocking(move || {
            if let Some(did) = requested_did {
                match store.get_push_device(&did)? {
                    Some(d) => Ok(vec![d]),
                    None => Err(RuntimeError::NotFound(format!(
                        "no registered push token found for device '{did}'"
                    ))),
                }
            } else {
                store.list_push_devices(false)
            }
        })
        .await
        .map_err(|e| RuntimeError::Internal(format!("push device query worker aborted: {e}")))??;

        if targets.is_empty() {
            return Err(RuntimeError::InvalidArgument(
                "no iOS push devices are registered yet; open the Anvil Agents iOS app and enable notifications first".to_string(),
            ));
        }

        let open_count = runtime
            .get_execution_inbox()
            .await
            .map(|i| i.total_count as u32)
            .unwrap_or(0);
        let top_entry_id = runtime
            .get_execution_inbox()
            .await
            .ok()
            .and_then(|i| i.entries.first().map(|e| e.id.clone()));

        let alert_title = title
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Anvil Inbox Push Active");
        let alert_body = body
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| {
                if open_count > 0 {
                    format!("Tap to swipe through {open_count} open Inbox item{} in Reels.", if open_count == 1 { "" } else { "s" })
                } else {
                    "Push notifications are live. Tap to open Inbox Reels.".to_string()
                }
            });

        let payload = json!({
            "aps": {
                "alert": {
                    "title": alert_title,
                    "body": alert_body,
                },
                "badge": open_count,
                "sound": "default",
                "thread-id": "anvil-inbox",
            },
            "anvil": {
                "surface": "inbox_reels",
                "entry_id": top_entry_id,
                "test": true,
                "open_count": open_count,
            }
        });

        let mut delivered = 0usize;
        let mut errors = Vec::new();
        for device in &targets {
            let outcome = self
                .send_raw_to_device(device, &payload, "alert", 10, Some("anvil-test-push"))
                .await;
            let store = Arc::clone(runtime.store());
            let did = device.device_id.clone();
            if outcome.delivered {
                delivered += 1;
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = store.record_push_delivery_result(
                        &did,
                        Some(Utc::now()),
                        None,
                        false,
                        Some(open_count),
                    );
                })
                .await;
            } else {
                let err_txt = outcome
                    .error_message
                    .clone()
                    .unwrap_or_else(|| "unknown APNs error".to_string());
                errors.push(format!("{} ({}): {err_txt}", device.device_label, device.device_id));
                let invalidate = outcome.invalidate_token;
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = store.record_push_delivery_result(
                        &did,
                        None,
                        Some(&err_txt),
                        invalidate,
                        None,
                    );
                })
                .await;
            }
        }

        Ok(PushTestResultDto {
            attempted: targets.len(),
            delivered,
            errors,
        })
    }
}

/// Spawn the background coalescing Execution Inbox Push Watcher loop on `AnvilRuntime`.
pub fn spawn_inbox_push_loop(runtime: AnvilRuntime) -> tokio::task::JoinHandle<()> {
    let (tx, mut rx) = mpsc::unbounded_channel::<InboxPushTrigger>();
    runtime.inbox_push().register_sender(tx);

    tokio::spawn(async move {
        let mut periodic = tokio::time::interval(Duration::from_secs(PUSH_PERIODIC_SWEEP_SECS));
        periodic.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        periodic.tick().await;

        loop {
            let first = tokio::select! {
                maybe = rx.recv() => match maybe {
                    Some(t) => Some(t),
                    None => return,
                },
                _ = periodic.tick() => None,
            };

            let reason = match first {
                None => "periodic_reconcile".to_string(),
                Some(InboxPushTrigger::InboxChanged {
                    mut reason,
                    mut after_steward,
                }) => {
                    // When triggered directly after Steward finished curating, only coalesce briefly;
                    // otherwise wait slightly longer than Steward's coalesce window so dedup runs first.
                    let quiet = if after_steward {
                        Duration::from_millis(600)
                    } else {
                        Duration::from_millis(PUSH_COALESCE_QUIET_MS)
                    };
                    let deadline =
                        tokio::time::Instant::now() + Duration::from_millis(PUSH_COALESCE_MAX_WAIT_MS);
                    loop {
                        let remaining =
                            deadline.saturating_duration_since(tokio::time::Instant::now());
                        if remaining.is_zero() {
                            break;
                        }
                        let wait = quiet.min(remaining);
                        match tokio::time::timeout(wait, rx.recv()).await {
                            Ok(Some(InboxPushTrigger::InboxChanged {
                                reason: r,
                                after_steward: s,
                            })) => {
                                reason = r;
                                after_steward |= s;
                                if after_steward {
                                    // Steward just completed curation; finish draining shortly.
                                    break;
                                }
                            }
                            Ok(None) => return,
                            Err(_) => break,
                        }
                    }
                    reason
                }
            };

            runtime
                .inbox_push()
                .evaluate_and_dispatch_inbox(&runtime, &reason)
                .await;
        }
    })
}

/// Compute a deterministic state fingerprint for push deduplication.
pub fn effective_entry_fingerprint(entry: &InboxEntryDto) -> String {
    if let Some(fp) = entry.fingerprint.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return fp.to_string();
    }
    let mut hasher = Sha256::new();
    hasher.update(entry.id.as_bytes());
    hasher.update(b"|");
    hasher.update(entry.title.trim().as_bytes());
    hasher.update(b"|");
    hasher.update(entry.summary.trim().as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(16);
    for b in digest.iter().take(8) {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Build an APNs JSON payload (single entry or burst-coalesced batch) with deep-link metadata.
pub fn build_inbox_apns_payload(entries: &[&InboxEntryDto], open_count: u32) -> (Value, u8, String) {
    let top = entries[0];
    let has_urgent = entries
        .iter()
        .any(|e| matches!(e.severity, InboxSeverity::Critical | InboxSeverity::High));
    let interruption_level = if has_urgent {
        "time-sensitive"
    } else {
        "active"
    };
    let priority = if entries.iter().all(|e| e.severity == InboxSeverity::Low) {
        5
    } else {
        10
    };

    if entries.len() == 1 {
        let cat = top.category.short_label();
        let title = match top.project_id.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(pid) => format!("{cat} · {pid}"),
            None => format!("Anvil {cat}"),
        };
        let subtitle = clip_text(&top.title, 90);
        let body = clip_text(&top.summary, 180);
        let payload = json!({
            "aps": {
                "alert": {
                    "title": title,
                    "subtitle": subtitle,
                    "body": body,
                },
                "badge": open_count,
                "sound": "default",
                "thread-id": "anvil-inbox",
                "interruption-level": interruption_level,
            },
            "anvil": {
                "surface": "inbox_reels",
                "entry_id": top.id,
                "category": top.category.as_str(),
                "severity": top.severity.as_str(),
                "project_id": top.project_id,
                "open_count": open_count,
            }
        });
        (payload, priority, format!("inbox:{}", top.id))
    } else {
        let title = format!("{} Inbox Items Need You", entries.len());
        let subtitle = match top.project_id.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(pid) => format!("{} · {} ({pid})", top.category.short_label(), clip_text(&top.title, 56)),
            None => format!("{} · {}", top.category.short_label(), clip_text(&top.title, 64)),
        };
        let other_titles: Vec<String> = entries
            .iter()
            .skip(1)
            .take(2)
            .map(|e| clip_text(&e.title, 48))
            .collect();
        let more_count = entries.len().saturating_sub(3);
        let mut body = other_titles.join(" · ");
        if more_count > 0 {
            if !body.is_empty() {
                body.push_str(&format!(" +{more_count} more"));
            } else {
                body = format!("+{more_count} more items waiting in Inbox Reels");
            }
        }
        if body.is_empty() {
            body = clip_text(&top.summary, 160);
        }
        let entry_ids: Vec<&str> = entries.iter().map(|e| e.id.as_str()).collect();
        let payload = json!({
            "aps": {
                "alert": {
                    "title": title,
                    "subtitle": subtitle,
                    "body": body,
                },
                "badge": open_count,
                "sound": "default",
                "thread-id": "anvil-inbox",
                "interruption-level": interruption_level,
            },
            "anvil": {
                "surface": "inbox_reels",
                "entry_id": top.id,
                "entry_ids": entry_ids,
                "category": top.category.as_str(),
                "severity": top.severity.as_str(),
                "project_id": top.project_id,
                "open_count": open_count,
            }
        });
        (payload, priority, "anvil-inbox-burst".to_string())
    }
}

fn clip_text(raw: &str, max_chars: usize) -> String {
    let normalized = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.chars().count() <= max_chars {
        normalized
    } else {
        let mut out: String = normalized.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// Parse an Apple APNs `.p8` PKCS#8 PEM private key into a `ring` ES256 key pair.
pub fn parse_apns_p8_pem(pem: &str, rng: &SystemRandom) -> Result<EcdsaKeyPair> {
    let b64: String = pem
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("-----"))
        .collect();
    if b64.is_empty() {
        return Err(RuntimeError::InvalidArgument(
            "APNs .p8 PEM key is empty".to_string(),
        ));
    }
    let der = BASE64_STD.decode(&b64).map_err(|e| {
        RuntimeError::InvalidArgument(format!("APNs .p8 PEM base64 decode failed: {e}"))
    })?;
    EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &der, rng).map_err(|e| {
        RuntimeError::InvalidArgument(format!(
            "invalid APNs .p8 PKCS#8 P-256 private key: {e}"
        ))
    })
}

/// Sign an Apple APNs provider JWT (`alg: ES256`, `kid`, `iss`, `iat`).
pub fn sign_apns_jwt(
    key_pair: &EcdsaKeyPair,
    key_id: &str,
    team_id: &str,
    issued_at_unix: i64,
    rng: &SystemRandom,
) -> Result<String> {
    let header_json = serde_json::to_vec(&json!({
        "alg": "ES256",
        "kid": key_id,
    }))
    .map_err(|e| RuntimeError::Internal(format!("serialize APNs JWT header: {e}")))?;
    let claims_json = serde_json::to_vec(&json!({
        "iss": team_id,
        "iat": issued_at_unix,
    }))
    .map_err(|e| RuntimeError::Internal(format!("serialize APNs JWT claims: {e}")))?;

    let signing_input = format!(
        "{}.{}",
        BASE64_URL.encode(&header_json),
        BASE64_URL.encode(&claims_json)
    );
    let sig = key_pair
        .sign(rng, signing_input.as_bytes())
        .map_err(|e| RuntimeError::Internal(format!("APNs ES256 sign failed: {e}")))?;
    Ok(format!("{signing_input}.{}", BASE64_URL.encode(sig.as_ref())))
}

fn load_apns_credentials_from_env_or_disk(
    data_dir: Option<&Path>,
    rng: &SystemRandom,
) -> Option<LoadedApnsCredentials> {
    // 1. Environment variables take precedence for ops/systemd deployments.
    let env_key_id = std::env::var("ANVIL_APNS_KEY_ID")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let env_team_id = std::env::var("ANVIL_APNS_TEAM_ID")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if let (Some(key_id), Some(team_id)) = (env_key_id, env_team_id) {
        let pem = std::env::var("ANVIL_APNS_KEY_PEM")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("ANVIL_APNS_KEY_BASE64")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .and_then(|b64| BASE64_STD.decode(b64.trim()).ok())
                    .and_then(|bytes| String::from_utf8(bytes).ok())
            })
            .or_else(|| {
                std::env::var("ANVIL_APNS_KEY_PATH")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .and_then(|path| std::fs::read_to_string(path.trim()).ok())
            });

        if let Some(pem) = pem {
            match parse_apns_p8_pem(&pem, rng) {
                Ok(key_pair) => {
                    let bundle_id = std::env::var("ANVIL_APNS_BUNDLE_ID")
                        .ok()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(default_bundle_id);
                    let default_environment = std::env::var("ANVIL_APNS_ENV")
                        .ok()
                        .and_then(|raw| ApnsEnvironment::parse_loose(&raw))
                        .unwrap_or(ApnsEnvironment::Production);
                    let public_key_bytes = key_pair.public_key().as_ref().to_vec();
                    return Some(LoadedApnsCredentials {
                        source: "env".to_string(),
                        key_id,
                        team_id,
                        bundle_id,
                        default_environment,
                        key_pair: Arc::new(key_pair),
                        public_key_bytes,
                    });
                }
                Err(err) => {
                    warn!("ignoring invalid ANVIL_APNS_* key configuration: {err}");
                }
            }
        }
    }

    // 2. Fall back to persisted `<data_dir>/apns_config.json`.
    let path = data_dir?.join(APNS_CONFIG_FILENAME);
    let raw = std::fs::read_to_string(&path).ok()?;
    let cfg: PersistedApnsConfig = match serde_json::from_str(&raw) {
        Ok(c) => c,
        Err(err) => {
            warn!(path = %path.display(), "invalid persisted APNs config JSON: {err}");
            return None;
        }
    };
    match parse_apns_p8_pem(&cfg.private_key_pem, rng) {
        Ok(key_pair) => {
            let public_key_bytes = key_pair.public_key().as_ref().to_vec();
            Some(LoadedApnsCredentials {
                source: "persisted_config".to_string(),
                key_id: cfg.key_id,
                team_id: cfg.team_id,
                bundle_id: if cfg.bundle_id.trim().is_empty() {
                    default_bundle_id()
                } else {
                    cfg.bundle_id
                },
                default_environment: cfg.default_environment,
                key_pair: Arc::new(key_pair),
                public_key_bytes,
            })
        }
        Err(err) => {
            warn!(path = %path.display(), "invalid persisted APNs .p8 key: {err}");
            None
        }
    }
}

fn write_persisted_apns_config(data_dir: &Path, cfg: &PersistedApnsConfig) -> Result<()> {
    let path = data_dir.join(APNS_CONFIG_FILENAME);
    let body = serde_json::to_vec_pretty(cfg)
        .map_err(|e| RuntimeError::Internal(format!("serialize APNs config: {e}")))?;
    anvil_protocol::atomic_write_secret_file(&path, &body)
        .map_err(|e| RuntimeError::Storage(format!("persist APNs config: {e}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use anvil_protocol::{InboxCategory, PushPreferencesDto};
    use ring::signature::{ECDSA_P256_SHA256_FIXED, KeyPair, UnparsedPublicKey};

    fn generate_test_p8_pem() -> String {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
            .expect("generate pkcs8");
        let b64 = BASE64_STD.encode(pkcs8.as_ref());
        format!("-----BEGIN PRIVATE KEY-----\n{b64}\n-----END PRIVATE KEY-----\n")
    }

    fn make_entry(id: &str, category: InboxCategory, severity: InboxSeverity, title: &str) -> InboxEntryDto {
        InboxEntryDto {
            id: id.to_string(),
            category,
            severity,
            title: title.to_string(),
            summary: format!("Summary for {title}"),
            detail: None,
            project_id: Some("anvil-agents".to_string()),
            work_item_id: None,
            iso_node_id: None,
            created_at: Utc::now(),
            metadata: Value::Null,
            actions: Vec::new(),
            topic_key: None,
            fingerprint: Some("fp-1".to_string()),
            bundled_entry_ids: Vec::new(),
            superseded_entry_ids: Vec::new(),
            curation_note: None,
            operator_brief: None,
        }
    }

    #[test]
    fn apns_p8_pem_parses_and_signs_verifiable_es256_jwt() {
        let rng = SystemRandom::new();
        let pem = generate_test_p8_pem();
        let key_pair = parse_apns_p8_pem(&pem, &rng).expect("parse valid .p8 PEM");
        let jwt = sign_apns_jwt(&key_pair, "ABC1234567", "CS54B27626", 1_765_000_000, &rng)
            .expect("sign JWT");

        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3, "JWT must have 3 dot-separated segments");

        let header: Value =
            serde_json::from_slice(&BASE64_URL.decode(parts[0]).expect("header b64"))
                .expect("header json");
        assert_eq!(header["alg"], "ES256");
        assert_eq!(header["kid"], "ABC1234567");

        let claims: Value =
            serde_json::from_slice(&BASE64_URL.decode(parts[1]).expect("claims b64"))
                .expect("claims json");
        assert_eq!(claims["iss"], "CS54B27626");
        assert_eq!(claims["iat"], 1_765_000_000);

        let sig_bytes = BASE64_URL.decode(parts[2]).expect("sig b64");
        assert_eq!(sig_bytes.len(), 64, "ES256 fixed signature must be 64 bytes (r || s)");

        let pub_key =
            UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, key_pair.public_key().as_ref());
        let signing_input = format!("{}.{}", parts[0], parts[1]);
        pub_key
            .verify(signing_input.as_bytes(), &sig_bytes)
            .expect("ES256 JWT signature must verify against public key");
    }

    #[test]
    fn default_push_preferences_match_action_needed_categories_only() {
        let prefs = PushPreferencesDto::default();
        assert!(prefs.matches_inbox_item(InboxCategory::QuestionAwaitingAnswer, InboxSeverity::Normal));
        assert!(prefs.matches_inbox_item(InboxCategory::BlockedAgent, InboxSeverity::High));
        assert!(prefs.matches_inbox_item(InboxCategory::FailedTask, InboxSeverity::Normal));
        assert!(prefs.matches_inbox_item(InboxCategory::ConflictingChange, InboxSeverity::High));
        assert!(prefs.matches_inbox_item(InboxCategory::DecisionAwaitingApproval, InboxSeverity::Normal));
        assert!(!prefs.matches_inbox_item(InboxCategory::CompletedAwaitingInspection, InboxSeverity::Normal));
        assert!(!prefs.matches_inbox_item(InboxCategory::AgentWaitingResources, InboxSeverity::High));
    }

    #[test]
    fn single_and_burst_apns_payloads_include_reels_deeplink_and_badge() {
        let e1 = make_entry("question:qp-1", InboxCategory::QuestionAwaitingAnswer, InboxSeverity::High, "Unlock coding tier floor?");
        let (single, prio, collapse) = build_inbox_apns_payload(&[&e1], 3);
        assert_eq!(prio, 10);
        assert_eq!(collapse, "inbox:question:qp-1");
        assert_eq!(single["aps"]["badge"], 3);
        assert_eq!(single["aps"]["interruption-level"], "time-sensitive");
        assert_eq!(single["anvil"]["surface"], "inbox_reels");
        assert_eq!(single["anvil"]["entry_id"], "question:qp-1");

        let e2 = make_entry("failed:wi-9", InboxCategory::FailedTask, InboxSeverity::Normal, "Build failed on archlinux");
        let (burst, _, burst_collapse) = build_inbox_apns_payload(&[&e1, &e2], 4);
        assert_eq!(burst_collapse, "anvil-inbox-burst");
        assert_eq!(burst["aps"]["alert"]["title"], "2 Inbox Items Need You");
        assert_eq!(burst["aps"]["badge"], 4);
        assert_eq!(burst["anvil"]["entry_id"], "question:qp-1");
        assert_eq!(burst["anvil"]["entry_ids"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn configure_apns_persists_and_reloads_cleanly() {
        let dir = std::env::temp_dir().join(format!("anvil-apns-test-{}", uuid::Uuid::new_v4()));
        let coord = InboxPushCoordinator::new(Some(dir.clone()));
        assert!(!coord.is_apns_configured());

        let pem = generate_test_p8_pem();
        let status = coord
            .configure_apns(ApnsConfigInputDto {
                key_id: "KEY9999999".to_string(),
                team_id: "CS54B27626".to_string(),
                bundle_id: DEFAULT_IOS_BUNDLE_ID.to_string(),
                private_key_pem: Some(pem),
                private_key_path: None,
                default_environment: ApnsEnvironment::Production,
            })
            .expect("configure APNs");
        assert!(status.configured);
        assert_eq!(status.key_id.as_deref(), Some("KEY9999999"));
        assert_eq!(status.team_id.as_deref(), Some("CS54B27626"));

        // Reload in a fresh coordinator instance from disk.
        let reloaded = InboxPushCoordinator::new(Some(dir.clone()));
        assert!(reloaded.is_apns_configured());
        let st2 = reloaded.status(1);
        assert_eq!(st2.key_id.as_deref(), Some("KEY9999999"));
        assert_eq!(st2.registered_device_count, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn apns_http_delivery_sends_signed_jwt_and_marks_410_invalidated() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let captured = Arc::new(Mutex::new(Vec::<String>::new()));
        let captured_srv = Arc::clone(&captured);
        let server = tokio::spawn(async move {
            for idx in 0..2 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..n]).to_string();
                captured_srv.lock().unwrap().push(req_str);
                let resp = if idx == 0 {
                    "HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                } else {
                    "HTTP/1.1 410 Gone\r\ncontent-type: application/json\r\ncontent-length: 25\r\nconnection: close\r\n\r\n{\"reason\":\"Unregistered\"}"
                };
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let mut coord = InboxPushCoordinator::new(None);
        coord.override_apns_base_url = Some(format!("http://{addr}"));
        let pem = generate_test_p8_pem();
        coord
            .configure_apns(ApnsConfigInputDto {
                key_id: "TESTKEY123".to_string(),
                team_id: "CS54B27626".to_string(),
                bundle_id: DEFAULT_IOS_BUNDLE_ID.to_string(),
                private_key_pem: Some(pem),
                private_key_path: None,
                default_environment: ApnsEnvironment::Sandbox,
            })
            .expect("configure test APNs");

        let device = StoredPushDevice {
            device_id: "dev-test-1".to_string(),
            device_label: "iPhone".to_string(),
            platform: anvil_protocol::PushPlatform::Apns,
            push_token: "aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899".to_string(),
            bundle_id: DEFAULT_IOS_BUNDLE_ID.to_string(),
            environment: ApnsEnvironment::Sandbox,
            preferences: PushPreferencesDto::default(),
            registered_at: Utc::now(),
            updated_at: Utc::now(),
            last_pushed_at: None,
            last_error: None,
            invalidated_at: None,
            last_badge_count: None,
        };

        let e1 = make_entry("question:qp-42", InboxCategory::QuestionAwaitingAnswer, InboxSeverity::High, "Ship Reels?");
        let (payload, prio, collapse) = build_inbox_apns_payload(&[&e1], 2);

        let ok_res = coord
            .send_raw_to_device(&device, &payload, "alert", prio, Some(&collapse))
            .await;
        assert!(ok_res.delivered, "expected 200 delivery, got: {ok_res:?}");
        assert!(!ok_res.invalidate_token);

        let gone_res = coord
            .send_raw_to_device(&device, &payload, "alert", prio, Some(&collapse))
            .await;
        assert!(!gone_res.delivered);
        assert_eq!(gone_res.status_code, 410);
        assert_eq!(gone_res.apns_reason.as_deref(), Some("Unregistered"));
        assert!(gone_res.invalidate_token, "410 Unregistered must flag token for invalidation");

        let _ = server.await;
        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        let first_lower = reqs[0].to_ascii_lowercase();
        assert!(reqs[0].starts_with("POST /3/device/aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899 "));
        assert!(first_lower.contains("authorization: bearer "), "must send ES256 JWT bearer header");
        assert!(first_lower.contains("apns-topic: io.hazyforge.anvilchat"));
        assert!(first_lower.contains("apns-push-type: alert"));
        assert!(reqs[0].contains("inbox_reels"));
        assert!(reqs[0].contains("question:qp-42"));
    }

    #[test]
    fn configure_apns_preserves_jwt_for_same_key_and_clears_on_rotation() {
        let coord = InboxPushCoordinator::new(None);
        let pem1 = generate_test_p8_pem();
        let pem2 = generate_test_p8_pem();

        coord
            .configure_apns(ApnsConfigInputDto {
                key_id: "KEY1111111".to_string(),
                team_id: "CS54B27626".to_string(),
                bundle_id: DEFAULT_IOS_BUNDLE_ID.to_string(),
                private_key_pem: Some(pem1.clone()),
                private_key_path: None,
                default_environment: ApnsEnvironment::Production,
            })
            .expect("initial configure");
        let (jwt1, _) = coord.bearer_jwt().expect("mint jwt1");

        // Re-configuring with identical signing key keeps the cached JWT (avoids APNs 429).
        coord
            .configure_apns(ApnsConfigInputDto {
                key_id: "KEY1111111".to_string(),
                team_id: "CS54B27626".to_string(),
                bundle_id: "io.hazyforge.other".to_string(),
                private_key_pem: Some(pem1),
                private_key_path: None,
                default_environment: ApnsEnvironment::Sandbox,
            })
            .expect("idempotent reconfigure");
        let (jwt_same, _) = coord.bearer_jwt().expect("reuse jwt1");
        assert_eq!(jwt1, jwt_same, "same signing identity must preserve cached JWT");

        // Rotating to a different key clears cached JWT.
        coord
            .configure_apns(ApnsConfigInputDto {
                key_id: "KEY2222222".to_string(),
                team_id: "CS54B27626".to_string(),
                bundle_id: DEFAULT_IOS_BUNDLE_ID.to_string(),
                private_key_pem: Some(pem2),
                private_key_path: None,
                default_environment: ApnsEnvironment::Production,
            })
            .expect("rotate key");
        let (jwt2, _) = coord.bearer_jwt().expect("mint jwt2");
        assert_ne!(jwt1, jwt2, "key rotation must mint a fresh JWT");
    }

    #[tokio::test]
    async fn apns_retries_once_on_too_many_provider_token_updates_with_same_jwt() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let captured = Arc::new(Mutex::new(Vec::<String>::new()));
        let captured_srv = Arc::clone(&captured);
        let server = tokio::spawn(async move {
            for idx in 0..3 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                captured_srv
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf[..n]).to_string());
                let resp = match idx {
                    0 => {
                        let body = r#"{"reason":"TooManyProviderTokenUpdates"}"#;
                        format!(
                            "HTTP/1.1 429 Too Many Requests\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    }
                    1 => "HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                        .to_string(),
                    _ => {
                        let body = r#"{"reason":"TopicDisallowed"}"#;
                        format!(
                            "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    }
                };
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let mut coord = InboxPushCoordinator::new(None);
        coord.override_apns_base_url = Some(format!("http://{addr}"));
        coord
            .configure_apns(ApnsConfigInputDto {
                key_id: "TESTKEY429".to_string(),
                team_id: "CS54B27626".to_string(),
                bundle_id: DEFAULT_IOS_BUNDLE_ID.to_string(),
                private_key_pem: Some(generate_test_p8_pem()),
                private_key_path: None,
                default_environment: ApnsEnvironment::Production,
            })
            .expect("configure test APNs");

        let device = StoredPushDevice {
            device_id: "dev-test-2".to_string(),
            device_label: "iPhone".to_string(),
            platform: anvil_protocol::PushPlatform::Apns,
            push_token: "11223344556677889900aabbccddeeff11223344556677889900aabbccddeeff"
                .to_string(),
            bundle_id: DEFAULT_IOS_BUNDLE_ID.to_string(),
            environment: ApnsEnvironment::Production,
            preferences: PushPreferencesDto::default(),
            registered_at: Utc::now(),
            updated_at: Utc::now(),
            last_pushed_at: None,
            last_error: None,
            invalidated_at: None,
            last_badge_count: None,
        };

        let e1 = make_entry(
            "question:qp-99",
            InboxCategory::QuestionAwaitingAnswer,
            InboxSeverity::Critical,
            "Approve?",
        );
        let (payload, prio, collapse) = build_inbox_apns_payload(&[&e1], 1);

        let res = coord
            .send_raw_to_device(&device, &payload, "alert", prio, Some(&collapse))
            .await;
        assert!(res.delivered, "should recover on fresh HTTP pool retry: {res:?}");

        let disallowed = coord
            .send_raw_to_device(&device, &payload, "alert", prio, Some(&collapse))
            .await;
        assert!(!disallowed.delivered);
        assert_eq!(disallowed.apns_reason.as_deref(), Some("TopicDisallowed"));
        let err_msg = disallowed.error_message.unwrap_or_default();
        assert!(
            err_msg.contains("TESTKEY429") && err_msg.contains("io.hazyforge.anvilchat"),
            "TopicDisallowed error should include actionable key/topic hint, got: {err_msg}"
        );

        let _ = server.await;
        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 3);
        let auth_header = |raw: &str| {
            raw.lines()
                .find(|l| l.to_ascii_lowercase().starts_with("authorization:"))
                .map(|l| l.trim().to_string())
        };
        assert_eq!(
            auth_header(&reqs[0]),
            auth_header(&reqs[1]),
            "retry on TooManyProviderTokenUpdates must reuse the exact same JWT"
        );
    }

    #[cfg(unix)]
    #[test]
    fn phase3_h12_apns_config_written_atomically_with_0600_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "anvil-apns-h12-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let cfg = PersistedApnsConfig {
            key_id: "KEY1234567".into(),
            team_id: "TEAM123456".into(),
            bundle_id: DEFAULT_IOS_BUNDLE_ID.into(),
            default_environment: ApnsEnvironment::Production,
            private_key_pem: generate_test_p8_pem(),
        };
        write_persisted_apns_config(&dir, &cfg).expect("write apns config");
        let path = dir.join(APNS_CONFIG_FILENAME);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "H12: APNs .p8 config must have 0o600 permissions");
        let entries: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        assert_eq!(entries, vec![APNS_CONFIG_FILENAME.to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
