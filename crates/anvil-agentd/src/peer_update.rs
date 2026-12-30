//! Cluster-native, drain-safe automatic peer self-update engine for `anvil-agentd`.
//!
//! Architecture:
//! - **Leader side:** Automatically publishes its own running `anvil-agentd` binary as the
//!   staged release for its `target_triple` (plus any additional cross-target binaries under
//!   `<data_dir>/staged-releases/<target_triple>/anvil-agentd`). A background rolling loop
//!   continuously inspects peer build identities from heartbeats and rolls strictly newer
//!   builds out one peer at a time (`max_concurrent_peers = 1`) whenever `auto_update_enabled`
//!   is on (or on-demand via remote CLI/HTTP/Studio triggers).
//! - **Peer side:** Streams the artifact over authenticated `/v1/peer/update/artifact/{target}`,
//!   verifies SHA-256 and runs `<staged> --version` pre-flight BEFORE touching anything, enters
//!   a drain-safe state refusing new worker dispatches until running builders finish, backs up
//!   the active binary to `.prev`, atomically swaps the binary (in-place when writable, or via
//!   `<data_dir>/bin/anvil-agentd` trampoline when mounted read-only e.g. Bubblewrap/container),
//!   spawns a proven-binary startup rollback watchdog, and gracefully re-execs itself.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anvil_protocol::{
    ClusterReleaseManifest, ClusterUpdatePolicy, ClusterUpdatePolicyPatch,
    ClusterUpdateRollbackRequest, ClusterUpdateRollbackResponse, ClusterUpdateRolloutRequest,
    ClusterUpdateRolloutResponse, ClusterUpdateStatusDto, NodeBuildInfo, NodeId,
    PeerHeartbeatResponse, PeerUpdateApplyRequest, PeerUpdateApplyResponse, PeerUpdateNodeStatus,
    PeerUpdateRollbackRequest, PeerUpdateRollbackResponse, PeerUpdateStateKind,
    PeerUpdateSummaryDto, StagedReleaseDescriptor, is_loopback_http_url,
    url_matches_origin_and_path,
};
use anvil_runtime::AnvilRuntime;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::sync::Notify;
use tracing::{info, warn};

use crate::peer_mesh::{CLUSTER_TOKEN_HEADER, LEADER_ID_HEADER, LEADER_TERM_HEADER};

/// Hard size cap on downloaded peer-update release binaries (256 MiB, `H9`).
pub const MAX_PEER_UPDATE_BINARY_BYTES: u64 = 256 * 1024 * 1024;

/// Returns `true` iff `s` is strictly 64 ASCII hexadecimal characters (`H9`).
#[must_use]
pub fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_valid_target_triple(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !s.contains("..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn short_sha_prefix(s: &str) -> String {
    s.chars().take(8).collect()
}

/// Compile-time crate version (`CARGO_PKG_VERSION`).
pub const BUILD_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Compile-time short Git SHA baked by `build.rs`.
pub const BUILD_GIT_SHA: &str = env!("ANVIL_BUILD_GIT_SHA");
/// Compile-time dirty-tree marker baked by `build.rs`.
pub const BUILD_GIT_DIRTY: bool = matches!(env!("ANVIL_BUILD_GIT_DIRTY").as_bytes(), b"1");
/// Compile-time Rust target triple baked by `build.rs`.
pub const BUILD_TARGET_TRIPLE: &str = env!("ANVIL_BUILD_TARGET");

/// Parse compile-time Unix build epoch seconds baked by `build.rs`.
pub fn build_epoch_secs() -> u64 {
    env!("ANVIL_BUILD_EPOCH_SECS").parse::<u64>().unwrap_or(0)
}

/// Human-readable single-line `--version` output used both by CLI and pre-flight verification.
pub fn format_version_banner() -> String {
    let dirty = if BUILD_GIT_DIRTY { "*" } else { "" };
    format!(
        "anvil-agentd v{BUILD_VERSION} (sha={BUILD_GIT_SHA}{dirty} target={BUILD_TARGET_TRIPLE} built={})",
        build_epoch_secs()
    )
}

/// Compute lowercase hex SHA-256 digest and byte length of a file on disk.
pub fn hash_file_sha256(path: &Path) -> Result<(String, u64), String> {
    use std::io::Read;
    let mut file =
        std::fs::File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total.saturating_add(n as u64);
    }
    Ok((hex_lower(&hasher.finalize()), total))
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Resolve and cache the running `anvil-agentd` binary's [`NodeBuildInfo`].
pub fn current_node_build_info() -> NodeBuildInfo {
    static CACHED: OnceLock<NodeBuildInfo> = OnceLock::new();
    CACHED
        .get_or_init(|| {
            let binary_sha256 = std::env::current_exe()
                .ok()
                .and_then(|p| hash_file_sha256(&p).ok())
                .map(|(h, _)| h)
                .unwrap_or_default();
            NodeBuildInfo {
                version: BUILD_VERSION.to_string(),
                git_sha: BUILD_GIT_SHA.to_string(),
                git_dirty: BUILD_GIT_DIRTY,
                built_at_epoch_secs: build_epoch_secs(),
                target_triple: BUILD_TARGET_TRIPLE.to_string(),
                binary_sha256,
            }
        })
        .clone()
}

/// Infer a peer's Rust target triple from its build info or platform OS/arch metadata.
pub fn infer_peer_target_triple(
    build: Option<&NodeBuildInfo>,
    os: &str,
    arch: &str,
) -> Option<String> {
    if let Some(b) = build
        && !b.target_triple.trim().is_empty()
    {
        return Some(b.target_triple.clone());
    }
    match (
        os.trim().to_ascii_lowercase().as_str(),
        arch.trim().to_ascii_lowercase().as_str(),
    ) {
        ("linux", "x86_64") => Some("x86_64-unknown-linux-gnu".to_string()),
        ("linux", "aarch64" | "arm64") => Some("aarch64-unknown-linux-gnu".to_string()),
        ("macos" | "darwin", "aarch64" | "arm64") => Some("aarch64-apple-darwin".to_string()),
        ("macos" | "darwin", "x86_64") => Some("x86_64-apple-darwin".to_string()),
        ("windows", "x86_64") => Some("x86_64-pc-windows-msvc".to_string()),
        _ => None,
    }
}

/// Append `.prev` without stripping any existing file extension (safe on all platforms).
pub fn prev_backup_path(bin: &Path) -> PathBuf {
    let mut os = bin.as_os_str().to_os_string();
    os.push(".prev");
    PathBuf::from(os)
}

/// How this peer swaps its executable binary on self-update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallTarget {
    /// Current executable's directory is writable; swap directly in place.
    InPlace {
        target_bin: PathBuf,
        backup_bin: PathBuf,
    },
    /// Current executable is on a read-only mount (e.g. Bubblewrap `--ro-bind` or container);
    /// install and re-exec via `<data_dir>/bin/anvil-agentd`.
    DataDirTrampoline {
        target_bin: PathBuf,
        backup_bin: PathBuf,
    },
    /// Self-update explicitly disabled via env/flag or no writable directory available.
    Disabled { reason: String },
}

impl InstallTarget {
    pub fn mode_str(&self) -> &'static str {
        match self {
            Self::InPlace { .. } => "in_place",
            Self::DataDirTrampoline { .. } => "data_dir_trampoline",
            Self::Disabled { .. } => "disabled",
        }
    }

    pub fn paths(&self) -> Option<(&Path, &Path)> {
        match self {
            Self::InPlace {
                target_bin,
                backup_bin,
            }
            | Self::DataDirTrampoline {
                target_bin,
                backup_bin,
            } => Some((target_bin.as_path(), backup_bin.as_path())),
            Self::Disabled { .. } => None,
        }
    }
}

fn dir_is_writable(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let probe = dir.join(format!(
        ".anvil-update-probe-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Choose the safest writable binary swap target for this peer process.
pub fn resolve_install_target(
    current_exe: Option<&Path>,
    data_dir: Option<&Path>,
    disabled: bool,
) -> InstallTarget {
    if disabled {
        return InstallTarget::Disabled {
            reason: "self-update disabled by configuration".to_string(),
        };
    }
    if let Some(exe) = current_exe
        && let Some(parent) = exe.parent()
        && dir_is_writable(parent)
    {
        return InstallTarget::InPlace {
            target_bin: exe.to_path_buf(),
            backup_bin: prev_backup_path(exe),
        };
    }
    if let Some(dd) = data_dir {
        let bin_dir = dd.join("bin");
        if std::fs::create_dir_all(&bin_dir).is_ok() && dir_is_writable(&bin_dir) {
            let target_bin = bin_dir.join("anvil-agentd");
            return InstallTarget::DataDirTrampoline {
                backup_bin: prev_backup_path(&target_bin),
                target_bin,
            };
        }
    }
    InstallTarget::Disabled {
        reason: "neither current executable directory nor data_dir/bin is writable".to_string(),
    }
}

/// Pending re-exec instruction handed from `PeerUpdateManager` back to `cmd_run` after graceful shutdown.
#[derive(Debug, Clone)]
pub struct PendingRestartAction {
    pub target_bin: PathBuf,
    pub backup_bin: PathBuf,
    pub pending_state_file: PathBuf,
    pub health_url: Option<String>,
    pub health_verify_timeout_secs: u64,
}

/// On-disk state persisted across `execve` so startup guard and watchdog verify or roll back reliably.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingVerifyState {
    pub from_sha256: String,
    pub to_sha256: String,
    pub target_bin: PathBuf,
    pub backup_bin: PathBuf,
    pub install_mode: String,
    pub health_url: Option<String>,
    pub health_verify_timeout_secs: u64,
    pub started_at: DateTime<Utc>,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default)]
    pub argv: Vec<String>,
}

/// Active trampoline pointer stored at `<data_dir>/updates/active-trampoline.json` when running
/// from a read-only base binary (e.g. Bubblewrap `--ro-bind` or immutable container image).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveTrampolineRecord {
    pub target_bin: PathBuf,
    pub expected_sha256: String,
    pub updated_at: DateTime<Utc>,
}

/// Durable outcome of the latest peer self-update or rollback attempt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LastUpdateOutcome {
    pub state: PeerUpdateStateKind,
    pub target_sha256: Option<String>,
    pub detail: String,
    pub updated_at: DateTime<Utc>,
}

/// Optional JSON metadata file stored beside `<data_dir>/staged-releases/<target>/anvil-agentd`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StagedReleaseMetadataFile {
    pub version: String,
    pub git_sha: String,
    #[serde(default)]
    pub git_dirty: bool,
    pub built_at_epoch_secs: u64,
    #[serde(default)]
    pub binary_sha256: Option<String>,
}

#[derive(Debug, Clone)]
struct CachedFileHash {
    len: u64,
    mtime_nanos: u128,
    sha256: String,
}

#[derive(Debug, Clone)]
struct PeerRolloutAttempt {
    pending_git_sha: Option<String>,
    target_sha256: String,
    attempted_at: DateTime<Utc>,
    last_result: String,
    cooldown_until: Option<Instant>,
}

struct LeaderRolloutState {
    policy: ClusterUpdatePolicy,
    /// Multi-peer in-flight rollout tracking (`H14`): prevents overwriting sibling in-flight peers
    /// when `max_concurrent_peers > 1` or when forced rollouts run.
    active_rollout_peers: HashMap<NodeId, Instant>,
    attempts_by_peer: HashMap<NodeId, PeerRolloutAttempt>,
}

// Cross-target binaries without git metadata use the "staged" placeholder.
// A persisted local outcome also only carries the artifact hash.
fn matches_rollout_target(build: &NodeBuildInfo, sha: &str, git: Option<&str>) -> bool {
    !sha.is_empty()
        && sha.eq_ignore_ascii_case(&build.binary_sha256)
        && git.is_none_or(|git| git == "staged" || git.eq_ignore_ascii_case(&build.git_sha))
}

impl LeaderRolloutState {
    fn reconcile_attempt(&mut self, id: &NodeId, build: &NodeBuildInfo) {
        // Attempts can outlive the in-flight timeout. Match the actual requested
        // artifact even if the leader has since staged a different release.
        if let Some(attempt) = self.attempts_by_peer.get(id)
            && let Some(git) = &attempt.pending_git_sha
            && matches_rollout_target(build, &attempt.target_sha256, Some(git))
        {
            self.attempts_by_peer.remove(id);
            self.active_rollout_peers.remove(id);
        }
    }

    fn reconcile_heartbeat(&mut self, ack: &mut PeerHeartbeatResponse) {
        if let Some(build) = &ack.follower_build {
            self.reconcile_attempt(&ack.follower_id, build);
            if let Some(status) = &mut ack.update_status {
                reconcile_verified_build(status, build);
            }
        }
    }
}

/// Hard upper bound for `PeerUpdateApplyRequest::drain_timeout_secs` (`M11`) so malformed or
/// `u64::MAX` values never panic in `Instant + Duration` or wedge drain indefinitely.
const MAX_PEER_DRAIN_TIMEOUT_SECS: u64 = 14_400;

/// RAII guard holding both `PeerUpdateManager::draining` and a refcounted `WorkerDrainGuard`
/// (`M11`). Clearing happens automatically on every early return, error, or panic unless disarmed
/// for imminent `execve` restart.
struct PeerDrainGuard {
    draining: Arc<AtomicBool>,
    worker_guard: Option<anvil_workers::WorkerDrainGuard>,
    disarmed: bool,
}

impl PeerDrainGuard {
    fn arm(draining: Arc<AtomicBool>, workers: &anvil_workers::WorkerRegistry) -> Self {
        draining.store(true, Ordering::SeqCst);
        let worker_guard = workers.enter_draining_for_update();
        Self {
            draining,
            worker_guard: Some(worker_guard),
            disarmed: false,
        }
    }

    fn disarm(&mut self) {
        self.disarmed = true;
        // Intentionally forget the refcounted worker guard only because the process is about to
        // replace itself via `execve`; keeping the count > 0 blocks new work until exec completes.
        if let Some(g) = self.worker_guard.take() {
            std::mem::forget(g);
        }
    }
}

impl Drop for PeerDrainGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            self.draining.store(false, Ordering::SeqCst);
            let _ = self.worker_guard.take();
        }
    }
}

/// Optional constructor overrides used by deterministic multi-node unit/E2E tests.
#[derive(Debug, Clone, Default)]
pub struct PeerUpdateOverrides {
    pub self_build: Option<NodeBuildInfo>,
    pub self_exe: Option<PathBuf>,
    pub disable_exec_restart: bool,
    pub skip_version_probe: bool,
}

/// Canonical cluster update coordinator (Leader rollout + Peer self-updater).
#[derive(Clone)]
pub struct PeerUpdateManager {
    runtime: AnvilRuntime,
    cluster_token: Option<String>,
    data_dir: Option<PathBuf>,
    self_build: NodeBuildInfo,
    self_exe: Option<PathBuf>,
    install_target: InstallTarget,
    local_health_url: Option<String>,
    http: reqwest::Client,
    draining: Arc<AtomicBool>,
    updating_lock: Arc<tokio::sync::Mutex<()>>,
    /// Serializes leader rollout passes (`auto_rollout_tick` vs manual `trigger_rollout`) (`H14`).
    rollout_lock: Arc<tokio::sync::Mutex<()>>,
    local_status: Arc<RwLock<PeerUpdateNodeStatus>>,
    leader_state: Arc<Mutex<LeaderRolloutState>>,
    hash_cache: Arc<Mutex<HashMap<PathBuf, CachedFileHash>>>,
    pending_restart: Arc<Mutex<Option<PendingRestartAction>>>,
    restart_notify: Arc<Notify>,
    disable_exec_restart: bool,
    skip_version_probe: bool,
}

fn restore_update_status(
    initial_status: &mut PeerUpdateNodeStatus,
    outcome: Option<LastUpdateOutcome>,
    build: &NodeBuildInfo,
) {
    if let Some(outcome) = outcome {
        initial_status.state = outcome.state;
        initial_status.target_sha256 = outcome.target_sha256;
        if matches!(
            outcome.state,
            PeerUpdateStateKind::Failed | PeerUpdateStateKind::RolledBack
        ) {
            initial_status.last_error = Some(outcome.detail.clone());
        }
        initial_status.detail = Some(outcome.detail);
        initial_status.updated_at = outcome.updated_at;
    }

    reconcile_verified_build(initial_status, build);
}

// A successful receipt belongs to one binary. Manual installs can supersede it
// without replacing the on-disk history, including on peers running older daemons.
fn reconcile_verified_build(status: &mut PeerUpdateNodeStatus, build: &NodeBuildInfo) {
    // Persisted outcomes only carry the artifact hash. Never infer convergence
    // from an absent target or overwrite a live rollback or terminal error.
    if status.state.is_in_progress()
        && let Some(sha) = &status.target_sha256
        && matches_rollout_target(build, sha, status.target_git_sha.as_deref())
    {
        status.state = PeerUpdateStateKind::Idle;
        status.target_sha256 = None;
        status.target_git_sha = None;
        status.detail = None;
        status.last_error = None;
        status.draining_for_update = false;
    }
    if status.state != PeerUpdateStateKind::Succeeded {
        return;
    }
    let mismatch = |target: Option<&str>, current: &str| {
        target.is_some_and(|t| {
            !t.is_empty() && !current.is_empty() && !t.eq_ignore_ascii_case(current)
        })
    };
    if mismatch(status.target_sha256.as_deref(), &build.binary_sha256)
        || mismatch(status.target_git_sha.as_deref(), &build.git_sha)
    {
        status.state = PeerUpdateStateKind::Idle;
        status.target_sha256 = None;
        status.target_git_sha = None;
        status.detail = None;
    }
}

impl PeerUpdateManager {
    pub fn new(
        runtime: AnvilRuntime,
        cluster_token: Option<String>,
        data_dir: Option<PathBuf>,
        local_health_url: Option<String>,
        self_update_disabled: bool,
    ) -> Self {
        Self::new_with_overrides(
            runtime,
            cluster_token,
            data_dir,
            local_health_url,
            self_update_disabled,
            PeerUpdateOverrides::default(),
        )
    }

    pub fn new_with_overrides(
        runtime: AnvilRuntime,
        cluster_token: Option<String>,
        data_dir: Option<PathBuf>,
        local_health_url: Option<String>,
        self_update_disabled: bool,
        overrides: PeerUpdateOverrides,
    ) -> Self {
        let env_disabled = std::env::var("ANVIL_DISABLE_SELF_UPDATE")
            .ok()
            .is_some_and(|v| {
                matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                )
            });
        let self_exe = overrides
            .self_exe
            .or_else(|| std::env::current_exe().ok());
        let self_build = overrides
            .self_build
            .unwrap_or_else(current_node_build_info);
        let install_target = resolve_install_target(
            self_exe.as_deref(),
            data_dir.as_deref(),
            self_update_disabled || env_disabled,
        );

        let policy = data_dir
            .as_deref()
            .and_then(|d| load_policy(d).ok())
            .unwrap_or_default();

        let (can_rollback, rollback_sha256) = inspect_rollback_backup(&install_target);
        let mut initial_status = PeerUpdateNodeStatus {
            state: PeerUpdateStateKind::Idle,
            target_sha256: None,
            target_git_sha: None,
            active_builders: 0,
            draining_for_update: false,
            can_rollback,
            rollback_sha256,
            self_update_enabled: !matches!(install_target, InstallTarget::Disabled { .. }),
            install_mode: install_target.mode_str().to_string(),
            detail: None,
            last_error: None,
            updated_at: Utc::now(),
        };

        restore_update_status(
            &mut initial_status,
            data_dir.as_deref().and_then(load_last_outcome),
            &self_build,
        );
        runtime.leadership().set_self_build(self_build.clone());
        runtime
            .leadership()
            .set_self_update_status(initial_status.clone());

        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        Self {
            runtime,
            cluster_token,
            data_dir,
            self_build,
            self_exe,
            install_target,
            local_health_url,
            http,
            draining: Arc::new(AtomicBool::new(false)),
            updating_lock: Arc::new(tokio::sync::Mutex::new(())),
            rollout_lock: Arc::new(tokio::sync::Mutex::new(())),
            local_status: Arc::new(RwLock::new(initial_status)),
            leader_state: Arc::new(Mutex::new(LeaderRolloutState {
                policy,
                active_rollout_peers: HashMap::new(),
                attempts_by_peer: HashMap::new(),
            })),
            hash_cache: Arc::new(Mutex::new(HashMap::new())),
            pending_restart: Arc::new(Mutex::new(None)),
            restart_notify: Arc::new(Notify::new()),
            disable_exec_restart: overrides.disable_exec_restart,
            skip_version_probe: overrides.skip_version_probe,
        }
    }

    /// Called right after `DaemonServer::start` succeeds: clears `pending-verify.json`, persists
    /// `Succeeded` in `last-update-result.json`, and updates live heartbeat status immediately.
    pub fn mark_verified_on_boot(&self) {
        let Some(ref dd) = self.data_dir else {
            return;
        };
        let pending_file = dd.join("updates").join("pending-verify.json");
        if !pending_file.is_file() {
            return;
        }
        let Ok(bytes) = std::fs::read(&pending_file) else {
            return;
        };
        let Ok(pending) = serde_json::from_slice::<PendingVerifyState>(&bytes) else {
            let _ = std::fs::remove_file(&pending_file);
            return;
        };
        if self
            .self_build
            .binary_sha256
            .eq_ignore_ascii_case(&pending.to_sha256)
        {
            let detail = format!("verified healthy on {}", self.self_build.short_label());
            let _ = save_last_outcome(
                dd,
                &LastUpdateOutcome {
                    state: PeerUpdateStateKind::Succeeded,
                    target_sha256: Some(self.self_build.binary_sha256.clone()),
                    detail: detail.clone(),
                    updated_at: Utc::now(),
                },
            );
            let _ = std::fs::remove_file(&pending_file);
            let mut st = self.local_status();
            st.state = PeerUpdateStateKind::Succeeded;
            st.target_sha256 = Some(self.self_build.binary_sha256.clone());
            st.target_git_sha = Some(self.self_build.git_sha.clone());
            st.last_error = None;
            st.detail = Some(detail);
            self.set_local_status(st);
        }
    }

    pub fn self_build(&self) -> NodeBuildInfo {
        self.self_build.clone()
    }

    pub fn is_draining(&self) -> bool {
        self.draining.load(Ordering::SeqCst)
    }

    pub fn local_status(&self) -> PeerUpdateNodeStatus {
        let mut st = self
            .local_status
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let (can_rb, rb_sha) = inspect_rollback_backup(&self.install_target);
        st.can_rollback = can_rb;
        st.rollback_sha256 = rb_sha;
        st.draining_for_update = self.is_draining();
        st
    }

    fn set_local_status(&self, mut status: PeerUpdateNodeStatus) {
        status.updated_at = Utc::now();
        status.draining_for_update = self.is_draining();
        let (can_rb, rb_sha) = inspect_rollback_backup(&self.install_target);
        status.can_rollback = can_rb;
        status.rollback_sha256 = rb_sha;
        *self.local_status.write().unwrap_or_else(|e| e.into_inner()) = status.clone();
        self.runtime.leadership().set_self_update_status(status);
    }

    /// Wait until a self-update requests a graceful daemon shutdown + re-exec.
    pub async fn wait_for_restart_request(&self) -> PendingRestartAction {
        loop {
            if let Some(action) = self
                .pending_restart
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            {
                return action;
            }
            self.restart_notify.notified().await;
        }
    }

    /// Take any queued restart action after `DaemonServer::shutdown`.
    pub fn take_pending_restart(&self) -> Option<PendingRestartAction> {
        self.pending_restart
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    pub fn policy(&self) -> ClusterUpdatePolicy {
        self.leader_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .policy
            .clone()
    }

    pub fn update_policy(&self, patch: ClusterUpdatePolicyPatch) -> Result<ClusterUpdatePolicy, String> {
        let updated = {
            let mut guard = self.leader_state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(v) = patch.auto_update_enabled {
                guard.policy.auto_update_enabled = v;
            }
            if let Some(v) = patch.drain_timeout_secs {
                guard.policy.drain_timeout_secs = v.clamp(10, 14_400);
            }
            if let Some(v) = patch.health_verify_timeout_secs {
                guard.policy.health_verify_timeout_secs = v.clamp(5, 300);
            }
            if let Some(v) = patch.max_concurrent_peers {
                guard.policy.max_concurrent_peers = v.clamp(1, 8);
            }
            if let Some(v) = patch.cooldown_after_failure_secs {
                guard.policy.cooldown_after_failure_secs = v.clamp(10, 86_400);
            }
            if let Some(v) = patch.allow_downgrade {
                guard.policy.allow_downgrade = v;
            }
            guard.policy.clone()
        };
        if let Some(ref dd) = self.data_dir {
            save_policy(dd, &updated)?;
        }
        Ok(updated)
    }

    /// Stage an external (e.g. cross-compiled) binary into `<data_dir>/staged-releases/<target>/anvil-agentd`.
    pub fn stage_binary_file(
        &self,
        source_bin: &Path,
        target_triple: &str,
        version: Option<String>,
        git_sha: Option<String>,
        built_at_epoch_secs: Option<u64>,
    ) -> Result<StagedReleaseDescriptor, String> {
        let dd = self
            .data_dir
            .as_deref()
            .ok_or_else(|| "cannot stage release binary without durable --data-dir".to_string())?;
        let target = sanitize_target_triple(target_triple)?;
        let (sha256, size_bytes) = hash_file_sha256(source_bin)?;
        let target_dir = dd.join("staged-releases").join(&target);
        std::fs::create_dir_all(&target_dir)
            .map_err(|e| format!("create staged-releases dir: {e}"))?;
        let dst = target_dir.join("anvil-agentd");
        let tmp = target_dir.join(format!("anvil-agentd.tmp.{}", std::process::id()));
        std::fs::copy(source_bin, &tmp).map_err(|e| format!("copy staged binary: {e}"))?;
        set_executable_perms(&tmp)?;
        std::fs::rename(&tmp, &dst).map_err(|e| format!("install staged binary: {e}"))?;

        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let meta = StagedReleaseMetadataFile {
            version: version.unwrap_or_else(|| BUILD_VERSION.to_string()),
            git_sha: git_sha.unwrap_or_else(|| BUILD_GIT_SHA.to_string()),
            git_dirty: false,
            built_at_epoch_secs: built_at_epoch_secs.unwrap_or(now_secs),
            binary_sha256: Some(sha256.clone()),
        };
        let meta_path = target_dir.join("release.json");
        let meta_bytes = serde_json::to_vec_pretty(&meta)
            .map_err(|e| format!("serialize staged metadata: {e}"))?;
        std::fs::write(&meta_path, meta_bytes)
            .map_err(|e| format!("write staged metadata: {e}"))?;

        Ok(StagedReleaseDescriptor {
            target_triple: target,
            version: meta.version,
            git_sha: meta.git_sha,
            git_dirty: meta.git_dirty,
            built_at_epoch_secs: meta.built_at_epoch_secs,
            binary_sha256: sha256,
            size_bytes,
            source: "staged_dir".to_string(),
        })
    }

    /// Resolve all staged releases this Leader can distribute over `/v1/peer/update/artifact/{target}`.
    pub fn staged_releases_with_paths(&self) -> Vec<(StagedReleaseDescriptor, PathBuf)> {
        let mut by_target: HashMap<String, (StagedReleaseDescriptor, PathBuf)> = HashMap::new();

        // 1. Default release: the Leader's own running binary for its target triple.
        if let Some(ref exe) = self.self_exe
            && exe.is_file()
            && let Ok(meta) = std::fs::metadata(exe)
        {
            let sha = if !self.self_build.binary_sha256.is_empty() {
                self.self_build.binary_sha256.clone()
            } else {
                self.cached_sha256(exe).unwrap_or_default()
            };
            if !sha.is_empty() {
                let desc = StagedReleaseDescriptor {
                    target_triple: self.self_build.target_triple.clone(),
                    version: self.self_build.version.clone(),
                    git_sha: self.self_build.git_sha.clone(),
                    git_dirty: self.self_build.git_dirty,
                    built_at_epoch_secs: self.self_build.built_at_epoch_secs,
                    binary_sha256: sha,
                    size_bytes: meta.len(),
                    source: "leader_self".to_string(),
                };
                by_target.insert(desc.target_triple.clone(), (desc, exe.clone()));
            }
        }

        // 2. Optional cross-target (or explicitly staged) binaries in `<data_dir>/staged-releases/<target>/anvil-agentd`.
        if let Some(ref dd) = self.data_dir {
            let root = dd.join("staged-releases");
            if let Ok(entries) = std::fs::read_dir(&root) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if !path.is_dir() {
                        continue;
                    }
                    let Some(target) = path.file_name().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    if sanitize_target_triple(target).is_err() {
                        continue;
                    }
                    let bin = path.join("anvil-agentd");
                    if !bin.is_file() {
                        continue;
                    }
                    let Ok(fs_meta) = std::fs::metadata(&bin) else {
                        continue;
                    };
                    let Ok(sha) = self.cached_sha256(&bin) else {
                        continue;
                    };
                    let meta_file = path.join("release.json");
                    let parsed_meta = std::fs::read(&meta_file)
                        .ok()
                        .and_then(|b| serde_json::from_slice::<StagedReleaseMetadataFile>(&b).ok());
                    let mtime_secs = fs_meta
                        .modified()
                        .ok()
                        .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    let desc = StagedReleaseDescriptor {
                        target_triple: target.to_string(),
                        version: parsed_meta
                            .as_ref()
                            .map(|m| m.version.clone())
                            .unwrap_or_else(|| BUILD_VERSION.to_string()),
                        git_sha: parsed_meta
                            .as_ref()
                            .map(|m| m.git_sha.clone())
                            .unwrap_or_else(|| "staged".to_string()),
                        git_dirty: parsed_meta.as_ref().is_some_and(|m| m.git_dirty),
                        built_at_epoch_secs: parsed_meta
                            .as_ref()
                            .map(|m| m.built_at_epoch_secs)
                            .unwrap_or(mtime_secs),
                        binary_sha256: sha,
                        size_bytes: fs_meta.len(),
                        source: "staged_dir".to_string(),
                    };
                    // Prefer staged dir if no leader_self for this target OR staged is strictly newer.
                    let replace = match by_target.get(target) {
                        None => true,
                        Some((existing, _)) => {
                            desc.built_at_epoch_secs >= existing.built_at_epoch_secs
                        }
                    };
                    if replace {
                        by_target.insert(target.to_string(), (desc, bin));
                    }
                }
            }
        }

        let mut list: Vec<_> = by_target.into_values().collect();
        list.sort_by(|a, b| a.0.target_triple.cmp(&b.0.target_triple));
        list
    }

    pub fn release_manifest(&self) -> ClusterReleaseManifest {
        let id = self.runtime.identity();
        ClusterReleaseManifest {
            leader_id: id.node_id.clone(),
            leader_label: id.label.clone(),
            generated_at: Utc::now(),
            releases: self
                .staged_releases_with_paths()
                .into_iter()
                .map(|(d, _)| d)
                .collect(),
        }
    }

    /// Resolve a staged artifact path and metadata for `GET /v1/peer/update/artifact/{target}`.
    pub fn artifact_for_target(&self, target_triple: &str) -> Option<(StagedReleaseDescriptor, PathBuf)> {
        self.staged_releases_with_paths()
            .into_iter()
            .find(|(d, _)| d.target_triple == target_triple)
    }

    fn cached_sha256(&self, path: &Path) -> Result<String, String> {
        let meta = std::fs::metadata(path).map_err(|e| format!("stat {}: {e}", path.display()))?;
        let len = meta.len();
        let mtime_nanos = meta
            .modified()
            .ok()
            .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        if let Some(hit) = self.hash_cache.lock().expect("hash cache").get(path)
            && hit.len == len
            && hit.mtime_nanos == mtime_nanos
        {
            return Ok(hit.sha256.clone());
        }
        let (sha, _) = hash_file_sha256(path)?;
        self.hash_cache.lock().expect("hash cache").insert(
            path.to_path_buf(),
            CachedFileHash {
                len,
                mtime_nanos,
                sha256: sha.clone(),
            },
        );
        Ok(sha)
    }

    pub(crate) fn reconcile_heartbeat(&self, ack: &mut PeerHeartbeatResponse) {
        self.leader_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reconcile_heartbeat(ack);
    }

    /// Build the full fleet update status snapshot (`GET /v1/cluster/update/status`).
    pub async fn cluster_update_status(&self) -> ClusterUpdateStatusDto {
        let cluster = self.runtime.cluster_status().await;
        let staged_list = self.staged_releases_with_paths();
        let staged_map: HashMap<String, StagedReleaseDescriptor> = staged_list
            .iter()
            .map(|(d, _)| (d.target_triple.clone(), d.clone()))
            .collect();
        let (policy, active_rollout_peer_id, attempts_snapshot) = {
            let mut guard = self.leader_state.lock().unwrap_or_else(|e| e.into_inner());
            // Announcements can precede the first heartbeat after a restart.
            for peer in &cluster.peers {
                if peer.online && let Some(build) = &peer.build {
                    guard.reconcile_attempt(&peer.node_id, build);
                }
            }
            (
                guard.policy.clone(),
                guard
                    .active_rollout_peers
                    .iter()
                    .min_by_key(|(_, started)| *started)
                    .map(|(id, _)| id.clone()),
                guard.attempts_by_peer.clone(),
            )
        };

        let mut peers_out = Vec::new();
        let mut outdated_peer_count = 0usize;
        for peer in &cluster.peers {
            if peer.node_id == cluster.self_node.node_id {
                continue;
            }
            let target_triple = infer_peer_target_triple(
                peer.build.as_ref(),
                &peer.platform.os,
                &peer.platform.arch,
            );
            let staged_release = target_triple
                .as_deref()
                .and_then(|t| staged_map.get(t))
                .cloned();
            let (up_to_date, update_available) = match (&peer.build, &staged_release) {
                (Some(cur), Some(staged)) => {
                    let same = !staged.binary_sha256.is_empty()
                        && cur.binary_sha256 == staged.binary_sha256;
                    let newer = staged.as_build_info().is_strictly_newer_than(cur);
                    (same, !same && (newer || policy.allow_downgrade))
                }
                (None, Some(_)) => (false, true),
                _ => (true, false),
            };
            if update_available && peer.online {
                outdated_peer_count += 1;
            }
            let attempt = attempts_snapshot.get(&peer.node_id);
            let mut update_status = peer.update_status.clone();
            if let (Some(status), Some(build)) = (&mut update_status, &peer.build) {
                reconcile_verified_build(status, build);
            }
            peers_out.push(PeerUpdateSummaryDto {
                node_id: peer.node_id.clone(),
                label: peer.label.clone(),
                advertise_addr: peer.advertise_addr.clone(),
                online: peer.online,
                role: peer.role.clone(),
                target_triple,
                current_build: peer.build.clone(),
                staged_release,
                up_to_date,
                update_available,
                update_status,
                last_attempt_at: attempt.map(|a| a.attempted_at),
                last_result: attempt.map(|a| a.last_result.clone()),
            });
        }

        ClusterUpdateStatusDto {
            leader_id: cluster.self_node.node_id,
            leader_label: cluster.self_node.label,
            leader_build: self.self_build.clone(),
            policy,
            staged_releases: staged_list.into_iter().map(|(d, _)| d).collect(),
            active_rollout_peer_id,
            peers: peers_out,
            outdated_peer_count,
            generated_at: Utc::now(),
        }
    }

    /// Automatic rolling background pass called periodically by `PeerMeshManager` on the Leader.
    pub async fn auto_rollout_tick(&self) {
        // Never auto-roll peers while this Leader is degraded, reconciling, or draining shutdown.
        if !self.runtime.leadership().is_writable_leader() {
            return;
        }
        let policy = self.policy();
        if !policy.auto_update_enabled {
            return;
        }
        let _ = self
            .run_rollout_pass(
                ClusterUpdateRolloutRequest {
                    node_id: None,
                    force: false,
                    allow_downgrade: policy.allow_downgrade,
                },
                true,
            )
            .await;
    }

    /// Trigger a manual (or automatic) rolling update pass across outdated matching peers.
    pub async fn trigger_rollout(
        &self,
        req: ClusterUpdateRolloutRequest,
    ) -> Result<ClusterUpdateRolloutResponse, String> {
        if !self.runtime.leadership().is_leader() {
            return Err("only the elected Leader can orchestrate cluster peer rollouts".to_string());
        }
        self.run_rollout_pass(req, false).await
    }

    async fn run_rollout_pass(
        &self,
        req: ClusterUpdateRolloutRequest,
        is_auto_tick: bool,
    ) -> Result<ClusterUpdateRolloutResponse, String> {
        // H14: Serialize concurrent auto/manual rollout passes and require writable leadership
        // (not just `is_leader()`, avoiding rollouts while takeover reconciliation is in flight).
        let _rollout_guard = self.rollout_lock.lock().await;
        if !self.runtime.leadership().is_writable_leader() {
            let reason = "node is not the writable cluster leader".to_string();
            if is_auto_tick {
                return Ok(ClusterUpdateRolloutResponse {
                    ok: true,
                    triggered_peers: Vec::new(),
                    skipped: vec![reason.clone()],
                    message: format!("no peers updated ({reason})"),
                });
            }
            return Err(reason);
        }
        let cluster = self.runtime.cluster_status().await;
        if is_auto_tick && !req.force && cluster.cluster_health.is_degraded() {
            let reason = format!(
                "cluster health is '{}' (auto-rollout paused until healthy)",
                cluster.cluster_health.as_str()
            );
            return Ok(ClusterUpdateRolloutResponse {
                ok: true,
                triggered_peers: Vec::new(),
                skipped: vec![reason.clone()],
                message: format!("no peers updated ({reason})"),
            });
        }
        let Some(leader_addr) = cluster
            .self_advertise_addr
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
        else {
            return Err("leader has no advertise_addr for peer artifact downloads".to_string());
        };
        let policy = self.policy();
        let staged_map: HashMap<String, StagedReleaseDescriptor> = self
            .staged_releases_with_paths()
            .into_iter()
            .map(|(d, _)| (d.target_triple.clone(), d))
            .collect();

        // Clear stale active_rollout_peers entries if a peer already converged, finished, or timed out.
        let mut tracked_in_flight_ids: std::collections::HashSet<NodeId> =
            std::collections::HashSet::new();
        {
            let mut guard = self.leader_state.lock().unwrap_or_else(|e| e.into_inner());
            let active_snapshot: Vec<(NodeId, Instant)> = guard
                .active_rollout_peers
                .iter()
                .map(|(id, ts)| (id.clone(), *ts))
                .collect();
            for (active_id, started) in active_snapshot {
                let peer_entry = cluster.peers.iter().find(|p| p.node_id == active_id);
                let timed_out = started.elapsed()
                    > Duration::from_secs(policy.drain_timeout_secs.saturating_add(120));
                let settled = peer_entry.is_some_and(|p| {
                    let target = infer_peer_target_triple(
                        p.build.as_ref(),
                        &p.platform.os,
                        &p.platform.arch,
                    );
                    let matched_sha = target
                        .as_deref()
                        .and_then(|t| staged_map.get(t))
                        .is_some_and(|s| {
                            p.build
                                .as_ref()
                                .is_some_and(|b| b.binary_sha256 == s.binary_sha256)
                        });
                    let in_prog = p
                        .update_status
                        .as_ref()
                        .is_some_and(|st| st.state.is_in_progress());
                    let terminal_err = p.update_status.as_ref().is_some_and(|st| {
                        matches!(
                            st.state,
                            PeerUpdateStateKind::Failed | PeerUpdateStateKind::RolledBack
                        )
                    });
                    matched_sha
                        || terminal_err
                        || (!in_prog && started.elapsed() > Duration::from_secs(20))
                });
                if timed_out || settled {
                    if let Some(p) = peer_entry
                        && let Some(st) = &p.update_status
                        && matches!(
                            st.state,
                            PeerUpdateStateKind::Failed | PeerUpdateStateKind::RolledBack
                        )
                    {
                        let cooldown = Instant::now()
                            + Duration::from_secs(policy.cooldown_after_failure_secs);
                        if let Some(att) = guard.attempts_by_peer.get_mut(&active_id) {
                            att.pending_git_sha = None;
                            att.last_result = format!(
                                "{}: {}",
                                st.state.as_str(),
                                st.last_error
                                    .as_deref()
                                    .or(st.detail.as_deref())
                                    .unwrap_or("update did not complete")
                            );
                            att.cooldown_until = Some(cooldown);
                        }
                    }
                    guard.active_rollout_peers.remove(&active_id);
                } else {
                    tracked_in_flight_ids.insert(active_id);
                }
            }
        }

        // Count currently rolling peers across the cluster (union of heartbeat-reported in-progress
        // peers and leader-tracked in-flight peers).
        let mut in_flight_peer_ids = tracked_in_flight_ids;
        for p in &cluster.peers {
            if p.node_id != cluster.self_node.node_id
                && p.update_status
                    .as_ref()
                    .is_some_and(|st| st.state.is_in_progress())
            {
                in_flight_peer_ids.insert(p.node_id.clone());
            }
        }
        let mut active_in_flight = in_flight_peer_ids.len();

        let max_concurrent = if req.force {
            usize::MAX
        } else {
            policy.max_concurrent_peers.max(1)
        };
        if active_in_flight >= max_concurrent {
            return Ok(ClusterUpdateRolloutResponse {
                ok: true,
                triggered_peers: Vec::new(),
                skipped: vec![format!(
                    "rolling concurrency limit reached ({active_in_flight}/{max_concurrent} peer updating)"
                )],
                message: "another peer update is currently in progress".to_string(),
            });
        }

        // H14: Track remaining voting-node quorum headroom across EVERY voting peer triggered in
        // this pass (subtracting any already in-flight voting peers) so multi-peer rollouts can
        // never drop online voting nodes below `quorum_size`.
        let in_flight_voting_peers = cluster
            .peers
            .iter()
            .filter(|p| {
                p.node_id != cluster.self_node.node_id
                    && !p.platform.is_non_voting()
                    && in_flight_peer_ids.contains(&p.node_id)
            })
            .count();
        let mut remaining_voting_headroom: usize = if req.force || cluster.total_voting_nodes <= 2 {
            usize::MAX
        } else {
            cluster
                .reachable_voting_nodes
                .saturating_sub(cluster.quorum_size)
                .saturating_sub(in_flight_voting_peers)
        };

        let mut triggered_peers = Vec::new();
        let mut skipped = Vec::new();
        let filter_norm = req
            .node_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        for peer in &cluster.peers {
            if peer.node_id == cluster.self_node.node_id {
                continue;
            }
            if let Some(filter) = filter_norm
                && peer.node_id.as_str() != filter
                && !peer.label.eq_ignore_ascii_case(filter)
            {
                continue;
            }
            if !peer.online {
                skipped.push(format!("{}: offline", peer.label));
                continue;
            }
            if peer.advertise_addr.trim().is_empty() {
                skipped.push(format!("{}: no advertise_addr", peer.label));
                continue;
            }
            if !peer.platform.is_non_voting() && remaining_voting_headroom == 0 {
                skipped.push(format!(
                    "{}: deferred for quorum protection ({}/{} online, quorum={})",
                    peer.label,
                    cluster.reachable_voting_nodes,
                    cluster.total_voting_nodes,
                    cluster.quorum_size
                ));
                continue;
            }
            if in_flight_peer_ids.contains(&peer.node_id) {
                skipped.push(format!("{}: already updating", peer.label));
                continue;
            }
            if peer
                .update_status
                .as_ref()
                .is_some_and(|st| !st.self_update_enabled)
            {
                skipped.push(format!("{}: self-update disabled on peer", peer.label));
                continue;
            }
            if peer
                .update_status
                .as_ref()
                .is_some_and(|st| st.state.is_in_progress())
            {
                skipped.push(format!("{}: already updating", peer.label));
                continue;
            }

            let Some(target) = infer_peer_target_triple(
                peer.build.as_ref(),
                &peer.platform.os,
                &peer.platform.arch,
            ) else {
                skipped.push(format!("{}: unknown target triple", peer.label));
                continue;
            };
            let Some(staged) = staged_map.get(&target) else {
                skipped.push(format!("{}: no staged release for {target}", peer.label));
                continue;
            };

            // Check whether this peer actually needs the staged binary.
            if let Some(ref cur) = peer.build {
                if !staged.binary_sha256.is_empty() && cur.binary_sha256 == staged.binary_sha256 {
                    if filter_norm.is_some() {
                        skipped.push(format!("{}: already up to date", peer.label));
                    }
                    continue;
                }
                let strictly_newer = staged.as_build_info().is_strictly_newer_than(cur);
                if !strictly_newer && !req.allow_downgrade && !req.force {
                    skipped.push(format!(
                        "{}: peer build is same age or newer (use --allow-downgrade to override)",
                        peer.label
                    ));
                    continue;
                }
            }

            // Respect failure cooldown during automatic ticks.
            if is_auto_tick && !req.force {
                let in_cooldown = self
                    .leader_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .attempts_by_peer
                    .get(&peer.node_id)
                    .is_some_and(|att| {
                        att.target_sha256 == staged.binary_sha256
                            && att.cooldown_until.is_some_and(|until| Instant::now() < until)
                    });
                if in_cooldown {
                    continue;
                }
            }

            if is_loopback_http_url(&leader_addr) && !is_loopback_http_url(&peer.advertise_addr) {
                let msg = format!(
                    "{} (leader advertises loopback '{}' which remote peer '{}' cannot reach; restart leader with a reachable --advertise URL)",
                    peer.label, leader_addr, peer.advertise_addr
                );
                warn!(peer = %peer.label, leader_addr = %leader_addr, peer_addr = %peer.advertise_addr, "skipping peer auto-update rollout because leader advertise URL is loopback");
                skipped.push(msg);
                continue;
            }

            let download_url = format!(
                "{}/v1/peer/update/artifact/{}",
                leader_addr.trim_end_matches('/'),
                staged.target_triple
            );
            let apply_req = PeerUpdateApplyRequest {
                target_triple: staged.target_triple.clone(),
                expected_sha256: staged.binary_sha256.clone(),
                version: staged.version.clone(),
                git_sha: staged.git_sha.clone(),
                built_at_epoch_secs: staged.built_at_epoch_secs,
                download_url,
                force: req.force,
                allow_downgrade: req.allow_downgrade || policy.allow_downgrade,
                drain_timeout_secs: policy.drain_timeout_secs,
                health_verify_timeout_secs: policy.health_verify_timeout_secs,
            };

            let url = format!(
                "{}/v1/peer/update/apply",
                peer.advertise_addr.trim_end_matches('/')
            );
            let mut http_req = self
                .http
                .post(&url)
                .timeout(Duration::from_secs(10))
                .header(
                    LEADER_TERM_HEADER,
                    self.runtime.leadership().current_term().to_string(),
                )
                .header(
                    LEADER_ID_HEADER,
                    self.runtime.identity().node_id.as_str(),
                )
                .json(&apply_req);
            if let Some(ref t) = self.cluster_token {
                http_req = http_req.header(CLUSTER_TOKEN_HEADER, t);
            }

            match http_req.send().await {
                Ok(resp) if resp.status().is_success() => {
                    match resp.json::<PeerUpdateApplyResponse>().await {
                        Ok(parsed) if parsed.accepted => {
                            info!(
                                peer = %peer.label,
                                sha = %staged.binary_sha256,
                                git_sha = %staged.git_sha,
                                "scheduled drain-safe self-update on peer"
                            );
                            let mut guard = self.leader_state.lock().unwrap_or_else(|e| e.into_inner());
                            guard
                                .active_rollout_peers
                                .insert(peer.node_id.clone(), Instant::now());
                            guard.attempts_by_peer.insert(
                                peer.node_id.clone(),
                                PeerRolloutAttempt {
                                    pending_git_sha: Some(staged.git_sha.clone()),
                                    target_sha256: staged.binary_sha256.clone(),
                                    attempted_at: Utc::now(),
                                    last_result: format!("scheduled: {}", parsed.detail),
                                    cooldown_until: None,
                                },
                            );
                            in_flight_peer_ids.insert(peer.node_id.clone());
                            if !peer.platform.is_non_voting() {
                                remaining_voting_headroom =
                                    remaining_voting_headroom.saturating_sub(1);
                            }
                            triggered_peers.push(peer.label.clone());
                            active_in_flight += 1;
                            if active_in_flight >= max_concurrent {
                                break;
                            }
                        }
                        Ok(parsed) => {
                            let cooldown = if parsed.status == "rejected" {
                                Some(
                                    Instant::now()
                                        + Duration::from_secs(policy.cooldown_after_failure_secs),
                                )
                            } else {
                                None
                            };
                            self.leader_state
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .attempts_by_peer
                                .insert(
                                    peer.node_id.clone(),
                                    PeerRolloutAttempt {
                                        pending_git_sha: (parsed.status == "busy")
                                            .then(|| staged.git_sha.clone()),
                                        target_sha256: staged.binary_sha256.clone(),
                                        attempted_at: Utc::now(),
                                        last_result: format!("{}: {}", parsed.status, parsed.detail),
                                        cooldown_until: cooldown,
                                    },
                                );
                            skipped.push(format!("{}: {} ({})", peer.label, parsed.status, parsed.detail));
                        }
                        Err(e) => {
                            skipped.push(format!("{}: decode apply response failed: {e}", peer.label));
                        }
                    }
                }
                Ok(resp) if resp.status() == reqwest::StatusCode::NOT_FOUND => {
                    let msg = "peer binary predates cluster self-update (HTTP 404); upgrade once manually or via refresh-prod.sh";
                    self.leader_state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .attempts_by_peer
                        .insert(
                            peer.node_id.clone(),
                            PeerRolloutAttempt {
                                pending_git_sha: None,
                                target_sha256: staged.binary_sha256.clone(),
                                attempted_at: Utc::now(),
                                last_result: msg.to_string(),
                                cooldown_until: Some(
                                    Instant::now()
                                        + Duration::from_secs(policy.cooldown_after_failure_secs),
                                ),
                            },
                        );
                    skipped.push(format!("{}: {msg}", peer.label));
                }
                Ok(resp) => {
                    let code = resp.status();
                    let body = resp.text().await.unwrap_or_default();
                    let msg = format!("peer apply RPC returned {code}: {body}");
                    warn!(peer = %peer.label, "{msg}");
                    self.leader_state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .attempts_by_peer
                        .insert(
                            peer.node_id.clone(),
                            PeerRolloutAttempt {
                                pending_git_sha: None,
                                target_sha256: staged.binary_sha256.clone(),
                                attempted_at: Utc::now(),
                                last_result: msg.clone(),
                                cooldown_until: Some(
                                    Instant::now()
                                        + Duration::from_secs(policy.cooldown_after_failure_secs),
                                ),
                            },
                        );
                    skipped.push(format!("{}: {msg}", peer.label));
                }
                Err(e) => {
                    let msg = format!("peer apply RPC unreachable: {e}");
                    self.leader_state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .attempts_by_peer
                        .insert(
                            peer.node_id.clone(),
                            PeerRolloutAttempt {
                                pending_git_sha: None,
                                target_sha256: staged.binary_sha256.clone(),
                                attempted_at: Utc::now(),
                                last_result: msg.clone(),
                                cooldown_until: Some(
                                    Instant::now()
                                        + Duration::from_secs(policy.cooldown_after_failure_secs),
                                ),
                            },
                        );
                    skipped.push(format!("{}: {msg}", peer.label));
                }
            }
        }

        let message = if !triggered_peers.is_empty() {
            format!(
                "scheduled drain-safe update on {} peer(s): {}",
                triggered_peers.len(),
                triggered_peers.join(", ")
            )
        } else if !skipped.is_empty() {
            format!("no peers updated ({})", skipped.join("; "))
        } else {
            "all online peers are up to date".to_string()
        };

        Ok(ClusterUpdateRolloutResponse {
            ok: true,
            triggered_peers,
            skipped,
            message,
        })
    }

    /// Remotely trigger a rollback on a specific peer daemon to its `.prev` binary.
    pub async fn trigger_peer_rollback(
        &self,
        req: ClusterUpdateRollbackRequest,
    ) -> Result<ClusterUpdateRollbackResponse, String> {
        if !self.runtime.leadership().is_leader() {
            return Err("only the elected Leader can dispatch peer rollbacks".to_string());
        }
        let cluster = self.runtime.cluster_status().await;
        let query = req.node_id.trim();
        let peer = cluster
            .peers
            .iter()
            .find(|p| p.node_id.as_str() == query || p.label.eq_ignore_ascii_case(query))
            .ok_or_else(|| format!("peer '{query}' not found in cluster"))?;
        if !peer.online {
            return Err(format!("peer '{}' is currently offline", peer.label));
        }
        let policy = self.policy();
        let rb_req = PeerUpdateRollbackRequest {
            force: req.force,
            drain_timeout_secs: policy.drain_timeout_secs,
            health_verify_timeout_secs: policy.health_verify_timeout_secs,
        };
        let url = format!(
            "{}/v1/peer/update/rollback",
            peer.advertise_addr.trim_end_matches('/')
        );
        let mut http_req = self
            .http
            .post(&url)
            .timeout(Duration::from_secs(10))
            .header(
                LEADER_TERM_HEADER,
                self.runtime.leadership().current_term().to_string(),
            )
            .header(
                LEADER_ID_HEADER,
                self.runtime.identity().node_id.as_str(),
            )
            .json(&rb_req);
        if let Some(ref t) = self.cluster_token {
            http_req = http_req.header(CLUSTER_TOKEN_HEADER, t);
        }
        let resp = http_req
            .send()
            .await
            .map_err(|e| format!("rollback RPC to {} failed: {e}", peer.label))?;
        if !resp.status().is_success() {
            let code = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(format!("peer {} rollback returned {code}: {body}", peer.label));
        }
        let parsed: PeerUpdateRollbackResponse = resp
            .json()
            .await
            .map_err(|e| format!("decode rollback response: {e}"))?;
        // Disable auto-update cooldown for the rolled-back target so Leader doesn't immediately re-push it!
        if parsed.accepted {
            let mut guard = self.leader_state.lock().unwrap_or_else(|e| e.into_inner());
            let cur_sha = peer
                .build
                .as_ref()
                .map(|b| b.binary_sha256.clone())
                .unwrap_or_default();
            guard.attempts_by_peer.insert(
                peer.node_id.clone(),
                PeerRolloutAttempt {
                    pending_git_sha: None,
                    target_sha256: cur_sha,
                    attempted_at: Utc::now(),
                    last_result: format!("rollback requested: {}", parsed.detail),
                    cooldown_until: Some(
                        Instant::now() + Duration::from_secs(policy.cooldown_after_failure_secs.max(1800)),
                    ),
                },
            );
        }
        Ok(ClusterUpdateRollbackResponse {
            ok: parsed.accepted,
            node_id: peer.node_id.to_string(),
            status: parsed.status,
            detail: parsed.detail,
        })
    }

    // -------------------------------------------------------------------------
    // Peer-side Self-Update Execution (`/v1/peer/update/apply` & `/rollback`)
    // -------------------------------------------------------------------------

    /// Accept and asynchronously execute a drain-safe binary update on THIS peer daemon.
    pub async fn handle_peer_apply(&self, req: PeerUpdateApplyRequest) -> PeerUpdateApplyResponse {
        if let InstallTarget::Disabled { ref reason } = self.install_target {
            return PeerUpdateApplyResponse {
                accepted: false,
                status: "rejected".to_string(),
                detail: reason.clone(),
                node_status: self.local_status(),
            };
        }
        // H9: Validate `expected_sha256` strictly as 64 ASCII hex chars before any prefix slicing
        // so non-ASCII or malformed inputs can never panic on UTF-8 boundaries.
        if !is_valid_sha256_hex(&req.expected_sha256) {
            return PeerUpdateApplyResponse {
                accepted: false,
                status: "rejected".to_string(),
                detail: "invalid expected_sha256: must be exactly 64 ASCII hex characters"
                    .to_string(),
                node_status: self.local_status(),
            };
        }
        if !is_valid_target_triple(&req.target_triple) {
            return PeerUpdateApplyResponse {
                accepted: false,
                status: "rejected".to_string(),
                detail: "invalid target_triple".to_string(),
                node_status: self.local_status(),
            };
        }
        if req.target_triple != self.self_build.target_triple {
            return PeerUpdateApplyResponse {
                accepted: false,
                status: "rejected".to_string(),
                detail: format!(
                    "target mismatch: peer runs {} but update is for {}",
                    self.self_build.target_triple, req.target_triple
                ),
                node_status: self.local_status(),
            };
        }
        // H9: Restrict `download_url` strictly to the elected leader's verified base URL and
        // `/v1/peer/update/artifact/<target_triple>` path (prevents SSRF & cluster token leak).
        let Some(leader_base) = self.runtime.leadership().leader_addr() else {
            return PeerUpdateApplyResponse {
                accepted: false,
                status: "rejected".to_string(),
                detail: "no elected leader address available to validate download_url".to_string(),
                node_status: self.local_status(),
            };
        };
        let expected_artifact_path = format!("/v1/peer/update/artifact/{}", req.target_triple);
        if !url_matches_origin_and_path(&req.download_url, &leader_base, &expected_artifact_path) {
            return PeerUpdateApplyResponse {
                accepted: false,
                status: "rejected".to_string(),
                detail: format!(
                    "download_url must target the elected leader's artifact path '{expected_artifact_path}'"
                ),
                node_status: self.local_status(),
            };
        }
        if !self.self_build.binary_sha256.is_empty()
            && self
                .self_build
                .binary_sha256
                .eq_ignore_ascii_case(&req.expected_sha256)
        {
            return PeerUpdateApplyResponse {
                accepted: false,
                status: "already_up_to_date".to_string(),
                detail: format!("already running sha256 {}", self.self_build.binary_sha256),
                node_status: self.local_status(),
            };
        }
        let candidate_build = NodeBuildInfo {
            version: req.version.clone(),
            git_sha: req.git_sha.clone(),
            git_dirty: false,
            built_at_epoch_secs: req.built_at_epoch_secs,
            target_triple: req.target_triple.clone(),
            binary_sha256: req.expected_sha256.clone(),
        };
        if !req.force
            && !req.allow_downgrade
            && !candidate_build.is_strictly_newer_than(&self.self_build)
        {
            return PeerUpdateApplyResponse {
                accepted: false,
                status: "rejected".to_string(),
                detail: format!(
                    "candidate build ({}) is not newer than running build ({})",
                    req.built_at_epoch_secs, self.self_build.built_at_epoch_secs
                ),
                node_status: self.local_status(),
            };
        }

        // Acquire non-blocking update lock so concurrent apply requests never overlap.
        let Ok(lock_guard) = self.updating_lock.clone().try_lock_owned() else {
            return PeerUpdateApplyResponse {
                accepted: false,
                status: "busy".to_string(),
                detail: "peer update is already in progress".to_string(),
                node_status: self.local_status(),
            };
        };

        let mut st = self.local_status();
        st.state = PeerUpdateStateKind::Downloading;
        st.target_sha256 = Some(req.expected_sha256.clone());
        st.target_git_sha = Some(req.git_sha.clone());
        st.last_error = None;
        st.detail = Some(format!(
            "downloading v{}@{} ({})",
            req.version,
            req.git_sha,
            short_sha_prefix(&req.expected_sha256)
        ));
        self.set_local_status(st.clone());

        let mgr = self.clone();
        tokio::spawn(async move {
            let _guard = lock_guard;
            mgr.execute_apply_pipeline(req).await;
        });

        PeerUpdateApplyResponse {
            accepted: true,
            status: "scheduled".to_string(),
            detail: "download, verify, drain, and atomic swap scheduled".to_string(),
            node_status: st,
        }
    }

    /// Accept and asynchronously execute a drain-safe rollback to `.prev` on THIS peer daemon.
    pub async fn handle_peer_rollback(
        &self,
        req: PeerUpdateRollbackRequest,
    ) -> PeerUpdateRollbackResponse {
        let Some((target_bin, backup_bin)) = self.install_target.paths() else {
            return PeerUpdateRollbackResponse {
                accepted: false,
                status: "rejected".to_string(),
                detail: "self-update is disabled on this peer".to_string(),
                node_status: self.local_status(),
            };
        };
        if !backup_bin.is_file() {
            return PeerUpdateRollbackResponse {
                accepted: false,
                status: "rejected".to_string(),
                detail: format!("no .prev backup found at {}", backup_bin.display()),
                node_status: self.local_status(),
            };
        }
        let Ok(lock_guard) = self.updating_lock.clone().try_lock_owned() else {
            return PeerUpdateRollbackResponse {
                accepted: false,
                status: "busy".to_string(),
                detail: "peer update or rollback is already in progress".to_string(),
                node_status: self.local_status(),
            };
        };

        let backup_bin_owned = backup_bin.to_path_buf();
        let target_bin_owned = target_bin.to_path_buf();
        let mut st = self.local_status();
        st.state = PeerUpdateStateKind::Draining;
        st.last_error = None;
        // A rollback must not inherit the completed forward update's target.
        st.target_sha256 = st.rollback_sha256.clone();
        st.target_git_sha = None;
        st.detail = Some("draining active builders before rollback to .prev".to_string());
        self.set_local_status(st.clone());

        let mgr = self.clone();
        tokio::spawn(async move {
            let _guard = lock_guard;
            mgr.execute_rollback_pipeline(target_bin_owned, backup_bin_owned, req)
                .await;
        });

        PeerUpdateRollbackResponse {
            accepted: true,
            status: "scheduled".to_string(),
            detail: "drain-safe rollback to .prev scheduled".to_string(),
            node_status: st,
        }
    }

    async fn execute_apply_pipeline(&self, req: PeerUpdateApplyRequest) {
        let Some((target_bin, backup_bin)) = self.install_target.paths() else {
            self.fail_update("install target unavailable");
            return;
        };
        let target_bin = target_bin.to_path_buf();
        let backup_bin = backup_bin.to_path_buf();

        // 1. Download into staging directory under data_dir (or temp_dir) with streaming SHA-256!
        let updates_dir = self.updates_dir();
        if let Err(e) = std::fs::create_dir_all(&updates_dir) {
            self.fail_update(&format!("create updates dir: {e}"));
            return;
        }
        let sha_short: String = req.expected_sha256.chars().take(12).collect();
        let staged_path = updates_dir.join(format!("anvil-agentd.staging.{sha_short}"));
        let download_res = self
            .download_and_verify_sha256(&req.download_url, &staged_path, &req.expected_sha256)
            .await;
        if let Err(e) = download_res {
            let _ = std::fs::remove_file(&staged_path);
            self.fail_update(&e);
            return;
        }

        // 2. Pre-flight binary verification (`chmod +x` + `<staged> --version` smoke probe).
        self.set_state(
            PeerUpdateStateKind::Verifying,
            Some("verifying staged binary executable and --version probe".to_string()),
        );
        if let Err(e) = set_executable_perms(&staged_path) {
            let _ = std::fs::remove_file(&staged_path);
            self.fail_update(&e);
            return;
        }
        if !self.skip_version_probe
            && let Err(e) = probe_binary_version(&staged_path).await
        {
            let _ = std::fs::remove_file(&staged_path);
            self.fail_update(&format!("pre-flight verification failed: {e}"));
            return;
        }

        // 3. Drain-safe gate: refuse new worker dispatches and wait for active builders to settle.
        // M11: Hold RAII `PeerDrainGuard` across swap/write/restart so every early return, error,
        // or panic automatically clears both `self.draining` and the refcounted worker drain gate.
        let mut drain_guard = match self
            .drain_active_builders(req.drain_timeout_secs, req.force)
            .await
        {
            Ok(guard) => guard,
            Err(e) => {
                let _ = std::fs::remove_file(&staged_path);
                let mut st = self.local_status();
                st.state = PeerUpdateStateKind::Idle;
                st.detail = Some(e);
                self.set_local_status(st);
                return;
            }
        };

        // 4. Atomic binary swap + `.prev` backup + pending-verify marker.
        self.set_state(
            PeerUpdateStateKind::Swapping,
            Some(format!(
                "backing up .prev and swapping {}",
                target_bin.display()
            )),
        );
        let current_src = if target_bin.is_file() {
            target_bin.clone()
        } else if let Some(ref exe) = self.self_exe {
            exe.clone()
        } else {
            let _ = std::fs::remove_file(&staged_path);
            self.fail_update("cannot determine current executable for .prev backup");
            return;
        };
        if let Err(e) = atomic_backup_and_swap(&current_src, &staged_path, &target_bin, &backup_bin)
        {
            let _ = std::fs::remove_file(&staged_path);
            self.fail_update(&e);
            return;
        }
        let _ = std::fs::remove_file(&staged_path);

        if matches!(self.install_target, InstallTarget::DataDirTrampoline { .. }) {
            let _ = write_active_trampoline(
                &updates_dir,
                &ActiveTrampolineRecord {
                    target_bin: target_bin.clone(),
                    expected_sha256: req.expected_sha256.clone(),
                    updated_at: Utc::now(),
                },
            );
        }

        let pending_file = updates_dir.join("pending-verify.json");
        let pending_state = PendingVerifyState {
            from_sha256: self.self_build.binary_sha256.clone(),
            to_sha256: req.expected_sha256.clone(),
            target_bin: target_bin.clone(),
            backup_bin: backup_bin.clone(),
            install_mode: self.install_target.mode_str().to_string(),
            health_url: self.local_health_url.clone(),
            health_verify_timeout_secs: req.health_verify_timeout_secs,
            started_at: Utc::now(),
            attempts: 0,
            argv: std::env::args().collect(),
        };
        if let Err(e) = commit_update_marker(&pending_file, &pending_state) {
            self.fail_update(&e);
            return;
        }

        // 5. Trigger graceful shutdown + in-place `execve` restart (with rollback watchdog).
        self.set_state(
            PeerUpdateStateKind::Restarting,
            Some(format!(
                "restarting into v{}@{} ({})",
                req.version,
                req.git_sha,
                short_sha_prefix(&req.expected_sha256)
            )),
        );
        if self.disable_exec_restart {
            // Test mode: record verified swap without tearing down the test process.
            if let Some(ref dd) = self.data_dir {
                let _ = save_last_outcome(
                    dd,
                    &LastUpdateOutcome {
                        state: PeerUpdateStateKind::Succeeded,
                        target_sha256: Some(req.expected_sha256.clone()),
                        detail: "binary swapped and verified (test mode: exec skipped)".to_string(),
                        updated_at: Utc::now(),
                    },
                );
            }
            let _ = std::fs::remove_file(&pending_file);
            drop(drain_guard);
            self.set_state(
                PeerUpdateStateKind::Succeeded,
                Some("binary swapped and verified (test mode)".to_string()),
            );
            return;
        }

        // Keep draining active across imminent `execve` restart.
        drain_guard.disarm();

        // Brief pause so the leader/caller sees the `Restarting` status cleanly before socket close.
        tokio::time::sleep(Duration::from_millis(250)).await;
        *self.pending_restart.lock().unwrap_or_else(|e| e.into_inner()) = Some(PendingRestartAction {
            target_bin,
            backup_bin,
            pending_state_file: pending_file,
            health_url: self.local_health_url.clone(),
            health_verify_timeout_secs: req.health_verify_timeout_secs,
        });
        self.restart_notify.notify_waiters();
    }

    async fn execute_rollback_pipeline(
        &self,
        target_bin: PathBuf,
        backup_bin: PathBuf,
        req: PeerUpdateRollbackRequest,
    ) {
        let Ok((rb_sha, _)) = hash_file_sha256(&backup_bin) else {
            self.fail_update("cannot read .prev backup binary for rollback");
            return;
        };
        if !self.skip_version_probe
            && let Err(e) = probe_binary_version(&backup_bin).await
        {
            self.fail_update(&format!(".prev backup failed --version probe: {e}"));
            return;
        }
        let mut drain_guard = match self
            .drain_active_builders(req.drain_timeout_secs, req.force)
            .await
        {
            Ok(guard) => guard,
            Err(e) => {
                let mut st = self.local_status();
                st.state = PeerUpdateStateKind::Idle;
                st.detail = Some(e);
                self.set_local_status(st);
                return;
            }
        };

        self.set_state(
            PeerUpdateStateKind::Swapping,
            Some("restoring .prev binary".to_string()),
        );
        if let Err(e) = restore_backup_atomically(&backup_bin, &target_bin) {
            self.fail_update(&e);
            return;
        }
        let updates_dir = self.updates_dir();
        let _ = std::fs::create_dir_all(&updates_dir);
        if matches!(self.install_target, InstallTarget::DataDirTrampoline { .. }) {
            let _ = write_active_trampoline(
                &updates_dir,
                &ActiveTrampolineRecord {
                    target_bin: target_bin.clone(),
                    expected_sha256: rb_sha.clone(),
                    updated_at: Utc::now(),
                },
            );
        }
        if let Some(ref dd) = self.data_dir {
            let _ = save_last_outcome(
                dd,
                &LastUpdateOutcome {
                    state: PeerUpdateStateKind::RolledBack,
                    target_sha256: Some(rb_sha.clone()),
                    detail: format!(
                        "rolled back to .prev ({})",
                        short_sha_prefix(&rb_sha)
                    ),
                    updated_at: Utc::now(),
                },
            );
        }

        self.set_state(
            PeerUpdateStateKind::Restarting,
            Some("restarting into rolled-back .prev binary".to_string()),
        );
        if self.disable_exec_restart {
            drop(drain_guard);
            self.set_state(
                PeerUpdateStateKind::RolledBack,
                Some("restored .prev binary (test mode)".to_string()),
            );
            return;
        }

        drain_guard.disarm();

        tokio::time::sleep(Duration::from_millis(250)).await;
        let pending_file = updates_dir.join("pending-verify.json");
        let _ = std::fs::remove_file(&pending_file);
        *self.pending_restart.lock().unwrap_or_else(|e| e.into_inner()) = Some(PendingRestartAction {
            target_bin,
            backup_bin,
            pending_state_file: pending_file,
            health_url: self.local_health_url.clone(),
            health_verify_timeout_secs: req.health_verify_timeout_secs,
        });
        self.restart_notify.notify_waiters();
    }

    async fn download_and_verify_sha256(
        &self,
        url: &str,
        dst: &Path,
        expected_sha256: &str,
    ) -> Result<(), String> {
        let mut req = self.http.get(url).timeout(Duration::from_secs(300));
        if let Some(ref t) = self.cluster_token {
            req = req.header(CLUSTER_TOKEN_HEADER, t);
        }
        let mut resp = req
            .send()
            .await
            .map_err(|e| format!("download artifact from {url}: {e}"))?;
        if resp.status().is_redirection() {
            return Err(format!(
                "download artifact from {url} rejected unexpected HTTP redirect ({})",
                resp.status()
            ));
        }
        if !resp.status().is_success() {
            return Err(format!(
                "download artifact from {url} failed with HTTP {}",
                resp.status()
            ));
        }
        if let Some(declared_len) = resp.content_length()
            && declared_len > MAX_PEER_UPDATE_BINARY_BYTES
        {
            return Err(format!(
                "artifact declared size ({declared_len} bytes) exceeds maximum allowed ({MAX_PEER_UPDATE_BINARY_BYTES} bytes)"
            ));
        }

        let mut file = tokio::fs::File::create(dst)
            .await
            .map_err(|e| format!("create staging file {}: {e}", dst.display()))?;
        let mut hasher = Sha256::new();
        let mut total_bytes: u64 = 0;
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| format!("read artifact stream: {e}"))?
        {
            total_bytes = total_bytes.saturating_add(chunk.len() as u64);
            if total_bytes > MAX_PEER_UPDATE_BINARY_BYTES {
                drop(file);
                let _ = tokio::fs::remove_file(dst).await;
                return Err(format!(
                    "downloaded artifact exceeds maximum allowed size ({MAX_PEER_UPDATE_BINARY_BYTES} bytes)"
                ));
            }
            hasher.update(&chunk);
            file.write_all(&chunk)
                .await
                .map_err(|e| format!("write staging file: {e}"))?;
        }
        file.flush()
            .await
            .map_err(|e| format!("flush staging file: {e}"))?;
        file.sync_all()
            .await
            .map_err(|e| format!("sync staging file: {e}"))?;
        drop(file);

        if total_bytes == 0 {
            return Err("downloaded artifact is empty (0 bytes)".to_string());
        }
        let actual = hex_lower(&hasher.finalize());
        if !actual.eq_ignore_ascii_case(expected_sha256) {
            return Err(format!(
                "SHA-256 mismatch: expected {expected_sha256}, downloaded {actual}"
            ));
        }
        Ok(())
    }

    async fn drain_active_builders(
        &self,
        timeout_secs: u64,
        force: bool,
    ) -> Result<PeerDrainGuard, String> {
        let drain_guard =
            PeerDrainGuard::arm(Arc::clone(&self.draining), &self.runtime.workers());
        // M11: Clamp timeout and use checked arithmetic so huge/u64::MAX values never panic.
        let clamped_secs = timeout_secs.clamp(1, MAX_PEER_DRAIN_TIMEOUT_SECS);
        let deadline = Instant::now()
            .checked_add(Duration::from_secs(clamped_secs))
            .unwrap_or_else(Instant::now);
        loop {
            let live_snaps = self.runtime.workers().list_local_active_snapshots().await;
            let active_builders = live_snaps.iter().filter(|s| s.is_busy).count();
            let in_flight_workloads = self
                .runtime
                .workers()
                .in_flight_local_workloads()
                .max(self.runtime.ops_runner().active_count());
            let active_total = active_builders + in_flight_workloads;
            let mut st = self.local_status();
            st.state = PeerUpdateStateKind::Draining;
            st.active_builders = active_total;
            st.detail = Some(if active_total == 0 {
                "all local builders and admitted workloads idle; proceeding to atomic swap"
                    .to_string()
            } else {
                format!(
                    "draining: waiting for {active_builders} active builder(s) and {in_flight_workloads} admitted workload(s) to finish"
                )
            });
            self.set_local_status(st);

            if active_total == 0 {
                return Ok(drain_guard);
            }
            // Only the leader can coordinate validated checkpoints and cooperative
            // interruption. A peer-local forced update cannot bypass that protocol.
            if force || Instant::now() >= deadline {
                return Err(format!(
                    "deferred: {active_builders} active builder(s) and {in_flight_workloads} admitted workload(s) still running after {clamped_secs}s drain timeout"
                ));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    fn updates_dir(&self) -> PathBuf {
        self.data_dir
            .as_ref()
            .map(|d| d.join("updates"))
            .unwrap_or_else(|| std::env::temp_dir().join("anvil-agentd-updates"))
    }

    fn set_state(&self, state: PeerUpdateStateKind, detail: Option<String>) {
        let mut st = self.local_status();
        st.state = state;
        st.detail = detail;
        self.set_local_status(st);
    }

    fn fail_update(&self, err: &str) {
        warn!("peer self-update failed: {err}");
        if let Some(ref dd) = self.data_dir {
            let _ = save_last_outcome(
                dd,
                &LastUpdateOutcome {
                    state: PeerUpdateStateKind::Failed,
                    target_sha256: self
                        .local_status
                        .read()
                        .ok()
                        .and_then(|s| s.target_sha256.clone()),
                    detail: err.to_string(),
                    updated_at: Utc::now(),
                },
            );
        }
        let mut st = self.local_status();
        st.state = PeerUpdateStateKind::Failed;
        st.last_error = Some(err.to_string());
        st.detail = Some(err.to_string());
        self.set_local_status(st);
    }
}

// -----------------------------------------------------------------------------
// Startup Guard, Trampoline Re-exec, Post-Boot Verification, & Watchdog Helpers
// -----------------------------------------------------------------------------

/// Decision produced by [`evaluate_startup_update_guard`] (`H14`).
#[derive(Debug)]
pub enum StartupUpdateAction {
    Continue,
    ExecTrampoline {
        target_bin: PathBuf,
    },
    RollbackAndReexec {
        pending_file: PathBuf,
        pending: PendingVerifyState,
        reason: String,
    },
}

/// Pure, testable decision logic for [`startup_update_guard`] (`H14`).
///
/// Order matters:
/// 1. Check `active-trampoline.json` FIRST BEFORE incrementing `pending-verify.json` `attempts`.
///    Otherwise, a read-only base binary handing off to `<data_dir>/bin/anvil-agentd` increments
///    `attempts` to 1, then the trampoline binary immediately increments it to 2 and triggers a
///    false crash-loop rollback on the very first boot!
/// 2. Only once already running the target binary (or when no trampoline handoff applies),
///    increment `pending.attempts` and trigger rollback if `attempts >= 2`.
pub fn evaluate_startup_update_guard(
    data_dir: &Path,
    current_exe: Option<&Path>,
) -> StartupUpdateAction {
    let updates_dir = data_dir.join("updates");

    // 1. Trampoline handoff FIRST (without incrementing `pending-verify.json` attempts).
    let tramp_file = updates_dir.join("active-trampoline.json");
    if tramp_file.is_file()
        && let Ok(bytes) = std::fs::read(&tramp_file)
        && let Ok(tramp) = serde_json::from_slice::<ActiveTrampolineRecord>(&bytes)
        && tramp.target_bin.is_file()
        && let Some(cur_exe) = current_exe
    {
        let cur_canon = std::fs::canonicalize(cur_exe).unwrap_or_else(|_| cur_exe.to_path_buf());
        let target_canon =
            std::fs::canonicalize(&tramp.target_bin).unwrap_or_else(|_| tramp.target_bin.clone());
        if cur_canon != target_canon
            && let Ok((actual_sha, _)) = hash_file_sha256(&tramp.target_bin)
            && actual_sha.eq_ignore_ascii_case(&tramp.expected_sha256)
        {
            return StartupUpdateAction::ExecTrampoline {
                target_bin: tramp.target_bin,
            };
        }
    }

    // 2. Crash-loop guard for the actual running target binary.
    let pending_file = updates_dir.join("pending-verify.json");
    if pending_file.is_file()
        && let Ok(bytes) = std::fs::read(&pending_file)
        && let Ok(mut pending) = serde_json::from_slice::<PendingVerifyState>(&bytes)
    {
        pending.attempts = pending.attempts.saturating_add(1);
        let _ = write_pending_verify(&pending_file, &pending);

        if pending.attempts >= 2 {
            return StartupUpdateAction::RollbackAndReexec {
                pending_file,
                pending,
                reason: "crash loop during post-update startup".to_string(),
            };
        }
    }

    StartupUpdateAction::Continue
}

/// Run at the very start of `anvil-agentd run` BEFORE binding ports or opening SQLite DBs:
/// 1. If running from a read-only base binary and a newer `<data_dir>/bin/anvil-agentd`
///    trampoline binary is active, transparently `execve` into it BEFORE touching `attempts`.
/// 2. Otherwise, if a `pending-verify.json` marker shows a crash loop (`attempts >= 2`), restore
///    `.prev` and immediately re-exec the proven backup binary.
pub fn startup_update_guard(data_dir: Option<&Path>) {
    let Some(dd) = data_dir else {
        return;
    };
    let cur_exe = std::env::current_exe().ok();
    match evaluate_startup_update_guard(dd, cur_exe.as_deref()) {
        StartupUpdateAction::Continue => {}
        StartupUpdateAction::ExecTrampoline { target_bin } => {
            let args: Vec<String> = std::env::args().skip(1).collect();
            let _ = exec_replace_process(&target_bin, &args);
        }
        StartupUpdateAction::RollbackAndReexec {
            pending_file,
            pending,
            reason,
        } => {
            eprintln!(
                "anvil-agentd: detected startup crash loop (attempt {}) during update to {}; rolling back to {}",
                pending.attempts,
                pending.to_sha256,
                pending.backup_bin.display()
            );
            rollback_and_reexec(dd, &pending_file, &pending, &reason);
        }
    }
}

/// Called right after `DaemonServer::start` succeeds: confirms the new binary booted cleanly,
/// clears `pending-verify.json`, and records `Succeeded` so the watchdog exits happily.
pub fn mark_update_verified_on_boot(data_dir: Option<&Path>, running_build: &NodeBuildInfo) {
    let Some(dd) = data_dir else {
        return;
    };
    let pending_file = dd.join("updates").join("pending-verify.json");
    if !pending_file.is_file() {
        return;
    }
    let Ok(bytes) = std::fs::read(&pending_file) else {
        return;
    };
    let Ok(pending) = serde_json::from_slice::<PendingVerifyState>(&bytes) else {
        let _ = std::fs::remove_file(&pending_file);
        return;
    };
    if running_build
        .binary_sha256
        .eq_ignore_ascii_case(&pending.to_sha256)
    {
        let _ = save_last_outcome(
            dd,
            &LastUpdateOutcome {
                state: PeerUpdateStateKind::Succeeded,
                target_sha256: Some(running_build.binary_sha256.clone()),
                detail: format!("verified healthy on {}", running_build.short_label()),
                updated_at: Utc::now(),
            },
        );
        let _ = std::fs::remove_file(&pending_file);
    }
}

/// Called if `DaemonServer::start` returns an `Err` while `pending-verify.json` exists:
/// atomically restores `.prev` and re-execs the proven backup binary!
pub fn rollback_on_startup_error(data_dir: Option<&Path>, err_msg: &str) {
    let Some(dd) = data_dir else {
        return;
    };
    let pending_file = dd.join("updates").join("pending-verify.json");
    if !pending_file.is_file() {
        return;
    }
    let Ok(bytes) = std::fs::read(&pending_file) else {
        return;
    };
    let Ok(pending) = serde_json::from_slice::<PendingVerifyState>(&bytes) else {
        return;
    };
    rollback_and_reexec(
        dd,
        &pending_file,
        &pending,
        &format!("startup failed: {err_msg}"),
    );
}

fn rollback_and_reexec(
    data_dir: &Path,
    pending_file: &Path,
    pending: &PendingVerifyState,
    reason: &str,
) {
    if pending.backup_bin.is_file() {
        if let Err(e) = restore_backup_atomically(&pending.backup_bin, &pending.target_bin) {
            eprintln!("anvil-agentd: rollback restore failed: {e}");
            return;
        }
        if pending.install_mode == "data_dir_trampoline"
            && let Ok((rb_sha, _)) = hash_file_sha256(&pending.target_bin)
        {
            let _ = write_active_trampoline(
                &data_dir.join("updates"),
                &ActiveTrampolineRecord {
                    target_bin: pending.target_bin.clone(),
                    expected_sha256: rb_sha,
                    updated_at: Utc::now(),
                },
            );
        }
        let _ = save_last_outcome(
            data_dir,
            &LastUpdateOutcome {
                state: PeerUpdateStateKind::RolledBack,
                target_sha256: Some(pending.from_sha256.clone()),
                detail: format!("automatic rollback to .prev ({reason})"),
                updated_at: Utc::now(),
            },
        );
        let _ = std::fs::remove_file(pending_file);
        let args: Vec<String> = if pending.argv.len() > 1 {
            pending.argv[1..].to_vec()
        } else {
            std::env::args().skip(1).collect()
        };
        let _ = exec_replace_process(&pending.target_bin, &args);
    }
}

/// Spawn the detached proven-binary rollback watchdog and `execve` into the newly installed binary.
pub fn spawn_watchdog_and_reexec(action: &PendingRestartAction, data_dir: Option<&Path>) -> Result<(), String> {
    let my_pid = std::process::id();
    if action.pending_state_file.is_file() && action.backup_bin.is_file() {
        let mut wd = std::process::Command::new(&action.backup_bin);
        wd.args([
            "internal-update-watchdog",
            "--pid",
            &my_pid.to_string(),
            "--state-file",
            &action.pending_state_file.display().to_string(),
            "--timeout",
            &action.health_verify_timeout_secs.to_string(),
        ]);
        if let Some(dd) = data_dir {
            wd.args(["--data-dir", &dd.display().to_string()]);
        }
        wd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let _ = wd.spawn();
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(err) = exec_replace_process(&action.target_bin, &args) {
        // If execve of the new binary itself fails, immediately restore `.prev` and re-exec backup!
        if let Some(dd) = data_dir {
            rollback_on_startup_error(Some(dd), &err);
        }
        return Err(err);
    }
    Ok(())
}

/// Proven-binary post-swap rollback watchdog (`anvil-agentd internal-update-watchdog ...`).
pub async fn run_internal_update_watchdog(
    pid: u32,
    state_file: PathBuf,
    data_dir: Option<PathBuf>,
    timeout_secs: u64,
) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(timeout_secs.clamp(5, 300));
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());

    let pending: PendingVerifyState = match std::fs::read(&state_file)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
    {
        Some(p) => p,
        None => return Ok(()),
    };

    // Give the re-exec'd process a moment to initialize before probing.
    tokio::time::sleep(Duration::from_millis(800)).await;

    let reason = loop {
        // New binary already verified itself and removed the marker!
        if !state_file.is_file() {
            return Ok(());
        }

        if let Some(ref health_url) = pending.health_url
            && let Ok(resp) = client.get(health_url).send().await
            && resp.status().is_success()
            && let Ok(val) = resp.json::<serde_json::Value>().await
        {
            let ok = val.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
            let sha = val
                .get("build")
                .and_then(|b| b.get("binary_sha256"))
                .and_then(|s| s.as_str())
                .unwrap_or("");
            if ok && (sha.is_empty() || sha.eq_ignore_ascii_case(&pending.to_sha256)) {
                if let Some(ref dd) = data_dir {
                    let _ = save_last_outcome(
                        dd,
                        &LastUpdateOutcome {
                            state: PeerUpdateStateKind::Succeeded,
                            target_sha256: Some(pending.to_sha256.clone()),
                            detail: "watchdog verified healthy after restart".to_string(),
                            updated_at: Utc::now(),
                        },
                    );
                }
                let _ = std::fs::remove_file(&state_file);
                return Ok(());
            }
        }

        if !process_is_alive(pid) {
            if !state_file.is_file() {
                return Ok(());
            }
            break format!("updated daemon pid {pid} exited before passing health check");
        }

        if Instant::now() >= deadline {
            break format!("updated daemon failed to become healthy within {timeout_secs}s");
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    };

    // Roll back to `.prev`!
    if pending.backup_bin.is_file() {
        let _ = restore_backup_atomically(&pending.backup_bin, &pending.target_bin);
        if pending.install_mode == "data_dir_trampoline"
            && let Some(ref dd) = data_dir
            && let Ok((rb_sha, _)) = hash_file_sha256(&pending.target_bin)
        {
            let _ = write_active_trampoline(
                &dd.join("updates"),
                &ActiveTrampolineRecord {
                    target_bin: pending.target_bin.clone(),
                    expected_sha256: rb_sha,
                    updated_at: Utc::now(),
                },
            );
        }
    }
    if let Some(ref dd) = data_dir {
        let _ = save_last_outcome(
            dd,
            &LastUpdateOutcome {
                state: PeerUpdateStateKind::RolledBack,
                target_sha256: Some(pending.from_sha256.clone()),
                detail: format!("watchdog automatic rollback to .prev: {reason}"),
                updated_at: Utc::now(),
            },
        );
    }
    let _ = std::fs::remove_file(&state_file);

    if process_is_alive(pid) {
        terminate_process(pid);
        tokio::time::sleep(Duration::from_secs(2)).await;
    }

    // If NOT managed by systemd (where `Restart=always` immediately revives the restored binary),
    // relaunch the restored `.prev` binary directly so standalone daemons auto-recover too!
    let under_systemd = std::env::var_os("INVOCATION_ID").is_some();
    if !under_systemd && pending.target_bin.is_file() && pending.argv.len() > 1 {
        let _ = std::process::Command::new(&pending.target_bin)
            .args(&pending.argv[1..])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
    Ok(())
}

// -----------------------------------------------------------------------------
// Low-level Atomic File, Process, and Persistence Primitives
// -----------------------------------------------------------------------------

fn sanitize_target_triple(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 80
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(format!("invalid target triple '{raw}'"));
    }
    Ok(trimmed.to_string())
}

fn set_executable_perms(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(path, perms)
            .map_err(|e| format!("chmod 0755 {}: {e}", path.display()))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

async fn probe_binary_version(staged_path: &Path) -> Result<String, String> {
    let output = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::process::Command::new(staged_path)
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .output(),
    )
    .await
    .map_err(|_| "timed out running --version probe (5s)".to_string())?
    .map_err(|e| format!("spawn staged binary: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "--version exited with {}: {}",
            output.status,
            stderr.trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !stdout.starts_with("anvil-agentd") {
        return Err(format!("unexpected --version output: '{stdout}'"));
    }
    Ok(stdout)
}

/// Atomically copy `current_src` → `backup_bin` (`.prev`) and `staged_src` → `target_bin`.
pub fn atomic_backup_and_swap(
    current_src: &Path,
    staged_src: &Path,
    target_bin: &Path,
    backup_bin: &Path,
) -> Result<(), String> {
    let parent = target_bin
        .parent()
        .ok_or_else(|| format!("target binary has no parent dir: {}", target_bin.display()))?;
    std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;

    let backup_parent = backup_bin
        .parent()
        .ok_or_else(|| format!("backup binary has no parent dir: {}", backup_bin.display()))?;
    std::fs::create_dir_all(backup_parent)
        .map_err(|e| format!("create {}: {e}", backup_parent.display()))?;

    // 1. Atomic `.prev` backup (prefer O(1) hard-link on same filesystem, fallback to copy).
    let prev_tmp = backup_parent.join(format!(
        ".anvil-prev.tmp.{}.{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    let linked = std::fs::hard_link(current_src, &prev_tmp).is_ok();
    if !linked {
        std::fs::copy(current_src, &prev_tmp).map_err(|e| {
            format!(
                "backup {} -> {}: {e}",
                current_src.display(),
                prev_tmp.display()
            )
        })?;
    }
    if let Err(e) = set_executable_perms(&prev_tmp) {
        #[cfg(unix)]
        let already_exec = {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(&prev_tmp)
                .map(|m| m.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
        };
        #[cfg(not(unix))]
        let already_exec = true;
        if !already_exec {
            let _ = std::fs::remove_file(&prev_tmp);
            if linked {
                std::fs::copy(current_src, &prev_tmp).map_err(|ce| {
                    format!(
                        "backup {} -> {}: {ce}",
                        current_src.display(),
                        prev_tmp.display()
                    )
                })?;
                set_executable_perms(&prev_tmp)?;
            } else {
                return Err(e);
            }
        }
    }
    std::fs::rename(&prev_tmp, backup_bin)
        .map_err(|e| format!("rename backup -> {}: {e}", backup_bin.display()))?;

    // 2. Atomic target binary swap (prefer O(1) rename on same filesystem, fallback to copy+rename).
    let new_tmp = parent.join(format!(
        ".anvil-new.tmp.{}.{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    if std::fs::rename(staged_src, &new_tmp).is_err() {
        if let Err(e) = std::fs::copy(staged_src, &new_tmp) {
            let _ = std::fs::remove_file(&new_tmp);
            return Err(format!("copy staged -> {}: {e}", new_tmp.display()));
        }
    }
    if let Err(e) = set_executable_perms(&new_tmp) {
        let _ = std::fs::remove_file(&new_tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&new_tmp, target_bin) {
        let _ = std::fs::remove_file(&new_tmp);
        return Err(format!("atomic rename -> {}: {e}", target_bin.display()));
    }
    Ok(())
}

/// Atomically copy `backup_bin` (`.prev`) back into `target_bin`.
pub fn restore_backup_atomically(backup_bin: &Path, target_bin: &Path) -> Result<(), String> {
    if !backup_bin.is_file() {
        return Err(format!("backup binary missing: {}", backup_bin.display()));
    }
    let parent = target_bin
        .parent()
        .ok_or_else(|| format!("target binary has no parent dir: {}", target_bin.display()))?;
    let tmp = parent.join(format!(
        ".anvil-rollback.tmp.{}.{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::copy(backup_bin, &tmp)
        .map_err(|e| format!("copy rollback backup: {e}"))?;
    set_executable_perms(&tmp)?;
    std::fs::rename(&tmp, target_bin)
        .map_err(|e| format!("rename rollback -> {}: {e}", target_bin.display()))?;
    Ok(())
}

fn inspect_rollback_backup(target: &InstallTarget) -> (bool, Option<String>) {
    let Some((_, backup_bin)) = target.paths() else {
        return (false, None);
    };
    if !backup_bin.is_file() {
        return (false, None);
    }
    let sha = hash_file_sha256(backup_bin).ok().map(|(h, _)| h);
    (true, sha)
}

fn exec_replace_process(bin: &Path, args: &[String]) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = std::process::Command::new(bin).args(args).exec();
        Err(format!("execve {} failed: {err}", bin.display()))
    }
    #[cfg(not(unix))]
    {
        std::process::Command::new(bin)
            .args(args)
            .spawn()
            .map_err(|e| format!("spawn {} failed: {e}", bin.display()))?;
        std::process::exit(0);
    }
}

fn process_is_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        std::path::Path::new(&format!("/proc/{pid}")).exists()
            || std::process::Command::new("kill")
                .args(["-0", &pid.to_string()])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

fn terminate_process(pid: u32) {
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
    }
}

fn load_policy(data_dir: &Path) -> Result<ClusterUpdatePolicy, String> {
    let path = data_dir.join("update-policy.json");
    let bytes = std::fs::read(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("parse {}: {e}", path.display()))
}

fn save_policy(data_dir: &Path, policy: &ClusterUpdatePolicy) -> Result<(), String> {
    let path = data_dir.join("update-policy.json");
    let bytes = serde_json::to_vec_pretty(policy).map_err(|e| format!("serialize policy: {e}"))?;
    anvil_protocol::atomic_write_file(&path, &bytes)
        .map_err(|e| format!("atomic write policy {}: {e}", path.display()))
}

fn commit_update_marker(path: &Path, state: &PendingVerifyState) -> Result<(), String> {
    write_pending_verify(path, state).map_err(|e| {
        let rollback = restore_backup_atomically(&state.backup_bin, &state.target_bin);
        format!("write pending-verify marker: {e}; binary rollback: {rollback:?}")
    })
}

fn write_pending_verify(path: &Path, state: &PendingVerifyState) -> Result<(), String> {
    let bytes =
        serde_json::to_vec_pretty(state).map_err(|e| format!("serialize pending-verify: {e}"))?;
    anvil_protocol::atomic_write_file(path, &bytes)
        .map_err(|e| format!("atomic write pending-verify {}: {e}", path.display()))
}

fn write_active_trampoline(updates_dir: &Path, rec: &ActiveTrampolineRecord) -> Result<(), String> {
    let path = updates_dir.join("active-trampoline.json");
    let bytes = serde_json::to_vec_pretty(rec).map_err(|e| format!("serialize trampoline: {e}"))?;
    anvil_protocol::atomic_write_file(&path, &bytes)
        .map_err(|e| format!("atomic write trampoline {}: {e}", path.display()))
}

fn save_last_outcome(data_dir: &Path, outcome: &LastUpdateOutcome) -> Result<(), String> {
    let path = data_dir.join("updates").join("last-update-result.json");
    let bytes =
        serde_json::to_vec_pretty(outcome).map_err(|e| format!("serialize last outcome: {e}"))?;
    anvil_protocol::atomic_write_file(&path, &bytes)
        .map_err(|e| format!("atomic write last outcome {}: {e}", path.display()))
}

fn load_last_outcome(data_dir: &Path) -> Option<LastUpdateOutcome> {
    let path = data_dir.join("updates").join("last-update-result.json");
    let bytes = std::fs::read(&path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_and_sandbox_heartbeats_retire_scheduled_rollouts_on_convergence() {
        let mut build = current_node_build_info();
        build.git_sha = "c406db6ac99e".into();
        build.binary_sha256 = "4b18bf3f".repeat(8);
        for sandbox in [false, true] {
            let id = NodeId::new("non-voting-peer");
            let attempt = PeerRolloutAttempt {
                pending_git_sha: Some(build.git_sha.clone()),
                target_sha256: build.binary_sha256.clone(),
                attempted_at: Utc::now(),
                last_result: "scheduled: download, verify, drain, and atomic swap scheduled".into(),
                cooldown_until: None,
            };
            let mut leader = LeaderRolloutState {
                policy: Default::default(),
                attempts_by_peer: HashMap::from([(id.clone(), attempt)]),
                active_rollout_peers: HashMap::from([(id.clone(), Instant::now())]),
            };
            let mut ack = PeerHeartbeatResponse {
                term: 1,
                accepted: true,
                follower_id: id.clone(),
                follower_label: "worker".into(),
                last_applied_cursor: Default::default(),
                follower_harnesses: vec![],
                mesh_provider: None,
                follower_platform: anvil_protocol::NodePlatform {
                    sandbox,
                    worker_only: !sandbox,
                    ..Default::default()
                },
                follower_build: Some(build.clone()),
                update_status: Some(PeerUpdateNodeStatus {
                    state: PeerUpdateStateKind::Restarting,
                    target_sha256: Some(build.binary_sha256.clone()),
                    target_git_sha: Some(build.git_sha.clone()),
                    detail: Some("restarting".into()),
                    ..Default::default()
                }),
            };
            ack.follower_build.as_mut().unwrap().binary_sha256.clear();
            leader.reconcile_heartbeat(&mut ack);
            assert!(leader.active_rollout_peers.contains_key(&id));
            ack.follower_build = Some(build.clone());
            ack.follower_build.as_mut().unwrap().git_sha = "other".into();
            leader.reconcile_heartbeat(&mut ack);
            assert!(leader.attempts_by_peer.contains_key(&id));
            assert!(ack.update_status.as_ref().unwrap().state.is_in_progress());
            // A timed-out attempt still needs cleanup on late convergence.
            if sandbox {
                leader.active_rollout_peers.clear();
                ack.update_status = None;
            }
            ack.follower_build = Some(build.clone());
            leader.reconcile_heartbeat(&mut ack);
            assert!(leader.active_rollout_peers.is_empty());
            assert!(leader.attempts_by_peer.is_empty());
            if let Some(status) = ack.update_status {
                assert_eq!(status.state, PeerUpdateStateKind::Idle);
                assert!(status.detail.is_none());
            }
        }
    }

    #[test]
    fn startup_clears_persisted_progress_for_the_running_binary() {
        let dir = std::env::temp_dir().join(format!("anvil-reload-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("updates")).unwrap();
        let mut build = current_node_build_info();
        build.binary_sha256 = "4b18bf3f".repeat(8);
        let outcome = LastUpdateOutcome {
            state: PeerUpdateStateKind::Draining,
            target_sha256: Some(build.binary_sha256.clone()),
            detail: "draining".into(),
            updated_at: Utc::now(),
        };
        save_last_outcome(&dir, &outcome).unwrap();
        let loaded = load_last_outcome(&dir).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        let mut status = PeerUpdateNodeStatus::default();
        restore_update_status(&mut status, Some(loaded), &build);
        assert_eq!(status.state, PeerUpdateStateKind::Idle);
        assert!(status.detail.is_none() && status.target_sha256.is_none());
    }

    #[test]
    fn successful_receipts_only_describe_the_verified_build() {
        let mut build = current_node_build_info();
        build.binary_sha256 = "c89dd228".repeat(8);
        build.git_sha = "39ebe6cc477e".into();
        let mut status = PeerUpdateNodeStatus {
            state: PeerUpdateStateKind::Succeeded,
            target_sha256: Some("b2cf1b93".repeat(8)),
            detail: Some("verified healthy on v0.1.0@ffeb9add880d (b2cf1b93)".into()),
            can_rollback: true,
            ..Default::default()
        };
        let mut failed = status.clone();
        failed.state = PeerUpdateStateKind::Failed;
        reconcile_verified_build(&mut failed, &build);
        assert_eq!(failed.state, PeerUpdateStateKind::Failed);
        assert!(failed.detail.is_some());
        reconcile_verified_build(&mut status, &build);
        assert_eq!(status.state, PeerUpdateStateKind::Idle);
        assert!(status.can_rollback && status.detail.is_none() && status.target_sha256.is_none());
        status.state = PeerUpdateStateKind::Succeeded;
        status.target_git_sha = Some(build.git_sha.clone());
        status.detail = Some("verified".into());
        reconcile_verified_build(&mut status, &build);
        assert_eq!(status.detail.as_deref(), Some("verified"));
        build.git_sha = "other".into();
        reconcile_verified_build(&mut status, &build);
        assert!(status.detail.is_none());
    }

    #[test]
    fn prev_backup_path_preserves_extensions() {
        assert_eq!(
            prev_backup_path(Path::new("/usr/local/bin/anvil-agentd")),
            PathBuf::from("/usr/local/bin/anvil-agentd.prev")
        );
        assert_eq!(
            prev_backup_path(Path::new("/opt/anvil-agentd.exe")),
            PathBuf::from("/opt/anvil-agentd.exe.prev")
        );
    }

    #[test]
    fn atomic_swap_and_rollback_preserves_exact_digests() {
        let dir = std::env::temp_dir().join(format!(
            "anvil-update-swap-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("anvil-agentd");
        let backup = prev_backup_path(&target);
        let staged = dir.join("staged-v2");

        std::fs::write(&target, b"binary-v1-payload").unwrap();
        std::fs::write(&staged, b"binary-v2-payload-newer").unwrap();
        let (v1_sha, _) = hash_file_sha256(&target).unwrap();
        let (v2_sha, _) = hash_file_sha256(&staged).unwrap();
        assert_ne!(v1_sha, v2_sha);

        atomic_backup_and_swap(&target, &staged, &target, &backup).unwrap();
        assert_eq!(hash_file_sha256(&target).unwrap().0, v2_sha);
        assert_eq!(hash_file_sha256(&backup).unwrap().0, v1_sha);

        restore_backup_atomically(&backup, &target).unwrap();
        assert_eq!(hash_file_sha256(&target).unwrap().0, v1_sha);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn node_build_info_monotonicity_prevents_ping_pong() {
        let old = NodeBuildInfo {
            version: "0.1.0".into(),
            git_sha: "aaaa111".into(),
            git_dirty: false,
            built_at_epoch_secs: 1000,
            target_triple: "x86_64-unknown-linux-gnu".into(),
            binary_sha256: "1111".repeat(16),
        };
        let newer = NodeBuildInfo {
            built_at_epoch_secs: 2000,
            binary_sha256: "2222".repeat(16),
            ..old.clone()
        };
        let same_time_diff_hash = NodeBuildInfo {
            built_at_epoch_secs: 1000,
            binary_sha256: "3333".repeat(16),
            ..old.clone()
        };
        let diff_arch = NodeBuildInfo {
            target_triple: "aarch64-unknown-linux-gnu".into(),
            ..newer.clone()
        };

        assert!(newer.is_strictly_newer_than(&old));
        assert!(!old.is_strictly_newer_than(&newer));
        assert!(!newer.is_strictly_newer_than(&newer));
        assert!(!same_time_diff_hash.is_strictly_newer_than(&old));
        assert!(!diff_arch.is_strictly_newer_than(&old));
    }

    #[test]
    fn resolve_install_target_falls_back_to_data_dir_trampoline_when_exe_unwritable() {
        let dir = std::env::temp_dir().join(format!(
            "anvil-tramp-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // Non-existent parent dir mimics an unwritable/read-only exe directory.
        let fake_ro_exe = PathBuf::from("/nonexistent-ro-mount/bin/anvil-agentd");
        let resolved = resolve_install_target(Some(&fake_ro_exe), Some(&dir), false);
        assert_eq!(resolved.mode_str(), "data_dir_trampoline");
        assert_eq!(resolved.paths().unwrap().0, dir.join("bin/anvil-agentd"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn h9_sha256_validator_rejects_non_ascii_and_bad_lengths_without_panicking() {
        assert!(is_valid_sha256_hex(&"a".repeat(64)));
        assert!(is_valid_sha256_hex(&"0123456789abcdefABCDEF0123456789abcdefABCDEF0123456789abcdef0123"));
        // Non-ASCII multi-byte UTF-8 previously panicked at `&expected_sha256[..8]`.
        let multibyte = "🔥".repeat(20);
        assert!(!is_valid_sha256_hex(&multibyte));
        assert_eq!(short_sha_prefix(&multibyte).chars().count(), 8);
        assert!(!is_valid_sha256_hex(""));
        assert!(!is_valid_sha256_hex(&"a".repeat(63)));
        assert!(!is_valid_sha256_hex(&"g".repeat(64)));
        assert!(!is_valid_target_triple("../evil"));
        assert!(!is_valid_target_triple("x86_64/evil"));
        assert!(is_valid_target_triple("x86_64-unknown-linux-gnu"));
    }

    #[test]
    fn h14_trampoline_startup_guard_does_not_double_increment_attempts() {
        let dir = std::env::temp_dir().join(format!(
            "anvil-h14-tramp-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let updates_dir = dir.join("updates");
        let bin_dir = dir.join("bin");
        std::fs::create_dir_all(&updates_dir).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();

        let ro_base = dir.join("base-anvil-agentd");
        let tramp_bin = bin_dir.join("anvil-agentd");
        let backup_bin = bin_dir.join("anvil-agentd.prev");
        std::fs::write(&ro_base, b"base-v1").unwrap();
        std::fs::write(&tramp_bin, b"new-v2-binary").unwrap();
        std::fs::write(&backup_bin, b"prev-v1-binary").unwrap();
        let (tramp_sha, _) = hash_file_sha256(&tramp_bin).unwrap();

        write_active_trampoline(
            &updates_dir,
            &ActiveTrampolineRecord {
                target_bin: tramp_bin.clone(),
                expected_sha256: tramp_sha.clone(),
                updated_at: Utc::now(),
            },
        )
        .unwrap();

        let pending_file = updates_dir.join("pending-verify.json");
        write_pending_verify(
            &pending_file,
            &PendingVerifyState {
                from_sha256: "1111".repeat(16),
                to_sha256: tramp_sha.clone(),
                target_bin: tramp_bin.clone(),
                backup_bin: backup_bin.clone(),
                install_mode: "data_dir_trampoline".into(),
                health_url: None,
                health_verify_timeout_secs: 30,
                started_at: Utc::now(),
                attempts: 0,
                argv: vec!["anvil-agentd".into()],
            },
        )
        .unwrap();

        let marker: PendingVerifyState =
            serde_json::from_slice(&std::fs::read(&pending_file).unwrap()).unwrap();
        assert!(commit_update_marker(&updates_dir, &marker).is_err());
        assert_eq!(std::fs::read(&tramp_bin).unwrap(), b"prev-v1-binary");
        std::fs::write(&tramp_bin, b"new-v2-binary").unwrap();
        std::fs::write(&backup_bin, b"prev-v1-binary").unwrap();

        // Boot #1 from read-only base binary -> MUST hand off to trampoline WITHOUT incrementing attempts!
        match evaluate_startup_update_guard(&dir, Some(&ro_base)) {
            StartupUpdateAction::ExecTrampoline { target_bin } => {
                assert_eq!(target_bin, tramp_bin);
            }
            other => panic!("expected ExecTrampoline on base boot, got {other:?}"),
        }
        let after_base: PendingVerifyState =
            serde_json::from_slice(&std::fs::read(&pending_file).unwrap()).unwrap();
        assert_eq!(
            after_base.attempts, 0,
            "H14: trampoline handoff must NOT increment pending.attempts"
        );

        // Boot #1 of trampoline target binary -> increments attempts 0 -> 1 and CONTINUES (no false rollback!).
        match evaluate_startup_update_guard(&dir, Some(&tramp_bin)) {
            StartupUpdateAction::Continue => {}
            other => panic!("expected Continue on first target boot, got {other:?}"),
        }
        let after_first: PendingVerifyState =
            serde_json::from_slice(&std::fs::read(&pending_file).unwrap()).unwrap();
        assert_eq!(after_first.attempts, 1);

        // Boot #2 of trampoline target binary without clearing pending-verify (real crash loop) -> rollback!
        match evaluate_startup_update_guard(&dir, Some(&tramp_bin)) {
            StartupUpdateAction::RollbackAndReexec { pending, .. } => {
                assert_eq!(pending.attempts, 2);
            }
            other => panic!("expected RollbackAndReexec on second failed boot, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn m11_drain_timeout_u64_max_does_not_panic_and_drop_guard_clears_draining() {
        let rt = AnvilRuntime::start(anvil_runtime::AnvilRuntimeConfig {
            enable_live_llm: false,
            ..Default::default()
        })
        .await
        .unwrap();
        let mgr = PeerUpdateManager::new_with_overrides(
            rt.clone(),
            None,
            None,
            None,
            false,
            PeerUpdateOverrides {
                disable_exec_restart: true,
                skip_version_probe: true,
                ..Default::default()
            },
        );
        // Previously `Instant::now() + Duration::from_secs(u64::MAX)` panicked.
        let guard = mgr
            .drain_active_builders(u64::MAX, false)
            .await
            .expect("idle drain with u64::MAX must clamp and succeed without panicking");
        assert!(mgr.is_draining());
        assert!(rt.workers().is_draining_for_update());
        drop(guard);
        assert!(!mgr.is_draining());
        assert!(!rt.workers().is_draining_for_update());
        rt.shutdown().await;
    }
}
