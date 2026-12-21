use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use anvil_categorizer::OutboundBatchConfig;
use anvil_messages::BurstConfig;
use anvil_protocol::{FailoverPolicy, MeshProviderKind, OpsCodeLanguage, OpsCodeMode};
use anvil_runtime::{AnvilRuntimeConfig, OpsCodePolicy};

/// Default HTTP/WS port for `anvil-agentd` (distinct from `anvil-viz-server`'s 4177).
pub const DEFAULT_HTTP_PORT: u16 = 4180;

/// Client HTTP/WS authentication posture for `anvil-agentd`.
///
/// - `Paired` (default): requires admin or paired-device bearer tokens for non-loopback HTTP/WS
///   calls (loopback remains frictionless when `allow_unauthenticated_loopback` is true).
/// - `Local`: frictionless local/LAN/mesh experimentation mode — allows unauthenticated HTTP/WS
///   requests from loopback and private/RFC1918/overlay networks (e.g. `10.0.0.x`, `100.64.x.x`,
///   `192.168.x.x`) so `/mobile`, Studio, and remote CLIs connect without pairing while still
///   rejecting explicit invalid/revoked bearer tokens and non-private public IPs.
/// - `Strict`: requires a valid bearer/OIDC token on every HTTP/WS call including loopback
///   (target posture once ZITADEL OIDC is attached).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DaemonAuthMode {
    #[default]
    Paired,
    Local,
    Strict,
}

impl DaemonAuthMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Paired => "paired",
            Self::Local => "local",
            Self::Strict => "strict",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "paired" | "default" | "token" => Some(Self::Paired),
            "local" | "dev" | "open" | "insecure" | "none" => Some(Self::Local),
            "strict" | "oidc" | "zitadel" => Some(Self::Strict),
            _ => None,
        }
    }
}

/// Full configuration for launching an `anvil-agentd` server instance.
#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub data_dir: Option<PathBuf>,
    pub database_url: Option<String>,
    pub socket_path: Option<PathBuf>,
    pub http_bind: Option<SocketAddr>,
    pub advertise_addr: Option<String>,
    pub bind_mesh_ip: bool,
    pub node_id: Option<String>,
    pub node_label: Option<String>,
    pub mesh_provider: MeshProviderKind,
    pub mesh_tag_or_group: Option<String>,
    pub peers: Vec<String>,
    pub extra_capabilities: Vec<String>,
    pub failover_policy: FailoverPolicy,
    pub cluster_token: Option<String>,
    pub admin_token: Option<String>,
    pub auth_mode: DaemonAuthMode,
    pub allow_unauthenticated_loopback: bool,
    pub heartbeat_interval: Duration,
    pub election_timeout: Duration,
    pub replication_interval: Duration,
    pub mesh_discovery_interval: Duration,
    /// Grace window on Leader startup before releasing open leases belonging to remote/dynamic
    /// worker peers (allows returning `--worker-only` peers to announce or be probed first, `C8`).
    pub remote_lease_startup_grace: Duration,
    pub burst_config: BurstConfig,
    pub outbound_batch_config: OutboundBatchConfig,
    pub checkpoint_interval_secs: u64,
    pub ops_code_policy: OpsCodePolicy,
    pub sandbox: bool,
    pub sandbox_root: Option<PathBuf>,
    pub worker_only: bool,
    pub enable_live_llm: bool,
    pub disable_self_update: bool,
    pub update_overrides: Option<crate::peer_update::PeerUpdateOverrides>,
}

impl Default for DaemonConfig {
    /// Returns a hermetic, side-effect-free default daemon configuration suitable for tests and
    /// programmatic embedding.
    ///
    /// Host environment variables (`ANVIL_DATABASE_URL`, `ANVIL_AGENTD_DATA_DIR`,
    /// `ANVIL_AGENTD_SOCKET`, `ANVIL_CLUSTER_TOKEN`, `ANVIL_ADMIN_TOKEN`, `ANVIL_AUTH_MODE`,
    /// `ANVIL_OPS_*`, `ANVIL_SANDBOX`, `ANVIL_SANDBOX_ROOT`, `ANVIL_WORKER_ONLY`,
    /// `ANVIL_DISABLE_SELF_UPDATE`) are deliberately NOT read here so tests using
    /// `..DaemonConfig::default()` can never inherit live production database URLs, data
    /// directories, or cluster secrets. Production daemon startup loads host environment
    /// variables explicitly via [`DaemonConfig::from_env`].
    fn default() -> Self {
        Self {
            data_dir: None,
            database_url: None,
            socket_path: None,
            http_bind: Some(SocketAddr::from(([127, 0, 0, 1], DEFAULT_HTTP_PORT))),
            advertise_addr: None,
            bind_mesh_ip: false,
            node_id: None,
            node_label: None,
            mesh_provider: MeshProviderKind::Auto,
            mesh_tag_or_group: None,
            peers: Vec::new(),
            extra_capabilities: Vec::new(),
            failover_policy: FailoverPolicy::Auto,
            cluster_token: None,
            admin_token: None,
            auth_mode: DaemonAuthMode::Paired,
            allow_unauthenticated_loopback: true,
            heartbeat_interval: Duration::from_millis(1500),
            election_timeout: Duration::from_millis(5000),
            replication_interval: Duration::from_millis(500),
            mesh_discovery_interval: Duration::from_secs(30),
            remote_lease_startup_grace: Duration::from_secs(15),
            burst_config: BurstConfig {
                quiet_window: Duration::from_millis(1800),
                max_window: Duration::from_millis(6000),
                max_messages: 4,
            },
            outbound_batch_config: OutboundBatchConfig {
                quiet_window_ms: 1500,
                max_window_ms: 4000,
                max_items: 16,
                compose_timeout_ms: 20_000,
            },
            checkpoint_interval_secs: 90,
            ops_code_policy: OpsCodePolicy::default(),
            sandbox: false,
            sandbox_root: None,
            worker_only: false,
            enable_live_llm: true,
            disable_self_update: false,
            update_overrides: None,
        }
    }
}

fn env_bool_flag(name: &str) -> bool {
    std::env::var(name).ok().is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

fn default_ops_code_policy_from_env() -> OpsCodePolicy {
    let mut policy = OpsCodePolicy::default();
    if let Ok(raw) = std::env::var("ANVIL_OPS_CODE_MODE")
        && let Some(mode) = OpsCodeMode::parse_loose(&raw)
    {
        policy.mode = mode;
    }
    if let Ok(raw) = std::env::var("ANVIL_OPS_REQUIRE_CLUSTER_TOKEN") {
        let low = raw.trim().to_ascii_lowercase();
        policy.require_cluster_token_for_remote = matches!(low.as_str(), "1" | "true" | "yes" | "on");
    }
    if let Ok(raw) = std::env::var("ANVIL_OPS_LANGUAGES") {
        let langs: Vec<OpsCodeLanguage> = raw
            .split(',')
            .filter_map(OpsCodeLanguage::parse_loose)
            .collect();
        if !langs.is_empty() {
            policy.allowed_languages = langs;
        }
    }
    if let Ok(raw) = std::env::var("ANVIL_OPS_MAX_TIMEOUT_SECS")
        && let Ok(secs) = raw.trim().parse::<u64>()
        && secs > 0
    {
        policy.max_timeout_secs = secs;
    }
    policy
}

impl DaemonConfig {
    /// Construct a production daemon configuration initialized from host default paths and
    /// `ANVIL_*` environment variables (`ANVIL_DATABASE_URL`, `ANVIL_AGENTD_DATA_DIR`,
    /// `ANVIL_AGENTD_SOCKET`, `ANVIL_CLUSTER_TOKEN`, `ANVIL_ADMIN_TOKEN`, `ANVIL_AUTH_MODE`,
    /// `ANVIL_OPS_*`, `ANVIL_SANDBOX`, `ANVIL_SANDBOX_ROOT`, `ANVIL_WORKER_ONLY`,
    /// `ANVIL_DISABLE_SELF_UPDATE`).
    pub fn from_env() -> Self {
        let data_dir = default_data_dir();
        let socket_path = default_socket_path(Some(&data_dir));
        Self {
            data_dir: Some(data_dir),
            database_url: std::env::var("ANVIL_DATABASE_URL")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            socket_path: Some(socket_path),
            cluster_token: std::env::var("ANVIL_CLUSTER_TOKEN")
                .ok()
                .filter(|s| !s.trim().is_empty()),
            admin_token: std::env::var("ANVIL_ADMIN_TOKEN")
                .ok()
                .filter(|s| !s.trim().is_empty()),
            auth_mode: std::env::var("ANVIL_AUTH_MODE")
                .ok()
                .and_then(|raw| DaemonAuthMode::parse_loose(&raw))
                .unwrap_or(DaemonAuthMode::Paired),
            ops_code_policy: default_ops_code_policy_from_env(),
            sandbox: env_bool_flag("ANVIL_SANDBOX"),
            sandbox_root: std::env::var("ANVIL_SANDBOX_ROOT")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from),
            worker_only: env_bool_flag("ANVIL_WORKER_ONLY"),
            disable_self_update: env_bool_flag("ANVIL_DISABLE_SELF_UPDATE"),
            remote_lease_startup_grace: std::env::var("ANVIL_REMOTE_LEASE_STARTUP_GRACE_MS")
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok())
                .map(Duration::from_millis)
                .unwrap_or_else(|| Duration::from_secs(15)),
            ..Self::default()
        }
    }

    pub fn to_runtime_config(&self, resolved_advertise: Option<String>) -> AnvilRuntimeConfig {
        AnvilRuntimeConfig {
            data_dir: self.data_dir.clone(),
            database_url: self.database_url.clone(),
            node_id: self.node_id.clone(),
            node_label: self.node_label.clone(),
            advertise_addr: resolved_advertise,
            default_peer_port: self
                .http_bind
                .map(|a| a.port())
                .unwrap_or(DEFAULT_HTTP_PORT),
            burst_config: self.burst_config.clone(),
            outbound_batch_config: self.outbound_batch_config,
            checkpoint_interval_secs: self.checkpoint_interval_secs,
            failover_policy: self.failover_policy,
            mesh_provider: self.mesh_provider,
            mesh_tag_or_group: self.mesh_tag_or_group.clone(),
            static_peers: self.peers.clone(),
            extra_capabilities: self.extra_capabilities.clone(),
            ops_code_policy: self.ops_code_policy.clone(),
            sandbox: self.sandbox || self.sandbox_root.is_some(),
            sandbox_root: self.sandbox_root.clone(),
            worker_only: self.worker_only,
            enable_live_llm: self.enable_live_llm,
        }
    }

    pub fn pid_file_path(&self) -> Option<PathBuf> {
        self.data_dir.as_ref().map(|d| d.join("anvil-agentd.pid"))
    }
}

pub fn default_data_dir() -> PathBuf {
    if let Ok(raw) = std::env::var("ANVIL_AGENTD_DATA_DIR")
        && !raw.trim().is_empty()
    {
        return PathBuf::from(raw.trim());
    }
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
        && !xdg.trim().is_empty()
    {
        return PathBuf::from(xdg.trim()).join("anvil-agentd");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home.trim())
            .join(".local")
            .join("share")
            .join("anvil-agentd");
    }
    std::env::temp_dir().join("anvil-agentd")
}

pub fn default_socket_path(data_dir: Option<&PathBuf>) -> PathBuf {
    if let Ok(raw) = std::env::var("ANVIL_AGENTD_SOCKET")
        && !raw.trim().is_empty()
    {
        return PathBuf::from(raw.trim());
    }
    let data_sock = data_dir
        .cloned()
        .unwrap_or_else(default_data_dir)
        .join("daemon.sock");
    let xdg_sock = std::env::var("XDG_RUNTIME_DIR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(|s| PathBuf::from(s).join("anvil-agentd").join("daemon.sock"));

    // Prefer whichever socket already exists on disk (e.g. systemd prod installs bind
    // `~/.local/share/anvil-agentd/daemon.sock`, while ad-hoc shells set `XDG_RUNTIME_DIR`).
    if let Some(ref rt_sock) = xdg_sock
        && rt_sock.exists()
    {
        return rt_sock.clone();
    }
    if data_sock.exists() {
        return data_sock;
    }
    if let Some(rt_sock) = xdg_sock {
        return rt_sock;
    }
    if let Some(dir) = data_dir {
        return dir.join("daemon.sock");
    }
    std::env::temp_dir().join("anvil-agentd.sock")
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::sync::OnceLock;

    use super::*;
    use crate::cli::parse_daemon_config;
    use crate::server::DaemonServer;

    fn env_lock() -> &'static tokio::sync::Mutex<()> {
        static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
    }

    struct ScopedEnvVars {
        saved: Vec<(&'static str, Option<OsString>)>,
    }

    impl ScopedEnvVars {
        fn set(vars: &[(&'static str, Option<&str>)]) -> Self {
            let mut saved = Vec::with_capacity(vars.len());
            for &(key, val) in vars {
                saved.push((key, std::env::var_os(key)));
                // SAFETY: all env-mutating unit tests in this crate serialize via `env_lock()`.
                unsafe {
                    match val {
                        Some(v) => std::env::set_var(key, v),
                        None => std::env::remove_var(key),
                    }
                }
            }
            Self { saved }
        }
    }

    impl Drop for ScopedEnvVars {
        fn drop(&mut self) {
            for (key, prev) in self.saved.drain(..).rev() {
                // SAFETY: caller holds `env_lock()` for the entire lifetime of `ScopedEnvVars`.
                unsafe {
                    match prev {
                        Some(v) => std::env::set_var(key, v),
                        None => std::env::remove_var(key),
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn daemon_config_default_is_hermetic_while_from_env_and_cli_honor_anvil_database_url() {
        let _guard = env_lock().lock().await;
        let sentinel_pg = "postgres://anvil-test-guard:invalid@127.0.0.1:1/never_connect";
        let _env = ScopedEnvVars::set(&[
            ("ANVIL_DATABASE_URL", Some(sentinel_pg)),
            ("ANVIL_AGENTD_DATA_DIR", Some("/tmp/anvil-env-sentinel-data")),
            ("ANVIL_AGENTD_SOCKET", Some("/tmp/anvil-env-sentinel.sock")),
            ("ANVIL_CLUSTER_TOKEN", Some("prod-cluster-secret")),
            ("ANVIL_ADMIN_TOKEN", Some("prod-admin-secret")),
            ("ANVIL_AUTH_MODE", Some("strict")),
            ("ANVIL_SANDBOX", Some("1")),
            ("ANVIL_SANDBOX_ROOT", Some("/tmp/anvil-env-sentinel-jail")),
            ("ANVIL_WORKER_ONLY", Some("true")),
            ("ANVIL_DISABLE_SELF_UPDATE", Some("1")),
            ("ANVIL_OPS_CODE_MODE", Some("disabled")),
            ("ANVIL_OPS_REQUIRE_CLUSTER_TOKEN", Some("1")),
            ("ANVIL_OPS_LANGUAGES", Some("python")),
            ("ANVIL_OPS_MAX_TIMEOUT_SECS", Some("42")),
        ]);

        // 1. `DaemonConfig::default()` MUST stay completely isolated from live host env vars.
        let hermetic = DaemonConfig::default();
        assert_eq!(hermetic.data_dir, None);
        assert_eq!(hermetic.database_url, None);
        assert_eq!(hermetic.socket_path, None);
        assert_eq!(hermetic.cluster_token, None);
        assert_eq!(hermetic.admin_token, None);
        assert_eq!(hermetic.auth_mode, DaemonAuthMode::Paired);
        assert!(!hermetic.sandbox);
        assert_eq!(hermetic.sandbox_root, None);
        assert!(!hermetic.worker_only);
        assert!(!hermetic.disable_self_update);
        assert_eq!(hermetic.ops_code_policy, OpsCodePolicy::default());

        // 2. `DaemonConfig::from_env()` and CLI prod startup MUST still honor every env var.
        let from_env = DaemonConfig::from_env();
        assert_eq!(from_env.database_url.as_deref(), Some(sentinel_pg));
        assert_eq!(
            from_env.data_dir.as_deref(),
            Some(std::path::Path::new("/tmp/anvil-env-sentinel-data"))
        );
        assert_eq!(
            from_env.socket_path.as_deref(),
            Some(std::path::Path::new("/tmp/anvil-env-sentinel.sock"))
        );
        assert_eq!(from_env.cluster_token.as_deref(), Some("prod-cluster-secret"));
        assert_eq!(from_env.admin_token.as_deref(), Some("prod-admin-secret"));
        assert_eq!(from_env.auth_mode, DaemonAuthMode::Strict);
        assert!(from_env.sandbox);
        assert_eq!(
            from_env.sandbox_root.as_deref(),
            Some(std::path::Path::new("/tmp/anvil-env-sentinel-jail"))
        );
        assert!(from_env.worker_only);
        assert!(from_env.disable_self_update);
        assert_eq!(from_env.ops_code_policy.mode, OpsCodeMode::Disabled);
        assert!(from_env.ops_code_policy.require_cluster_token_for_remote);
        assert_eq!(
            from_env.ops_code_policy.allowed_languages,
            vec![OpsCodeLanguage::Python]
        );
        assert_eq!(from_env.ops_code_policy.max_timeout_secs, 42);

        let cli_default = parse_daemon_config(&[]).expect("parse empty cli args");
        assert_eq!(cli_default.database_url.as_deref(), Some(sentinel_pg));
        assert_eq!(cli_default.cluster_token.as_deref(), Some("prod-cluster-secret"));
        assert_eq!(cli_default.admin_token.as_deref(), Some("prod-admin-secret"));

        // 3. Explicit CLI `--database-url` overrides (both `none` and an explicit URL).
        let cli_none = parse_daemon_config(&["--database-url".into(), "none".into()])
            .expect("parse --database-url none");
        assert_eq!(cli_none.database_url, None);

        let cli_explicit = parse_daemon_config(&[
            "--database-url".into(),
            "postgres://explicit-cli@127.0.0.1:5432/anvil".into(),
        ])
        .expect("parse explicit --database-url");
        assert_eq!(
            cli_explicit.database_url.as_deref(),
            Some("postgres://explicit-cli@127.0.0.1:5432/anvil")
        );
    }

    #[tokio::test]
    async fn test_daemon_server_using_default_ignores_host_anvil_database_url() {
        // Hold the lock across the config construction and boot so no concurrent unit test can
        // observe the temporary sentinel value.
        let _guard = env_lock().lock().await;
        let sentinel_pg = "postgres://anvil-test-guard:invalid@127.0.0.1:1/never_connect";
        let _env = ScopedEnvVars::set(&[
            ("ANVIL_DATABASE_URL", Some(sentinel_pg)),
            ("ANVIL_WORKER_ONLY", Some("1")),
            ("ANVIL_SANDBOX", Some("1")),
        ]);

        let dir = std::env::temp_dir().join(format!(
            "anvil-config-hermetic-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let sock = dir.join("daemon.sock");

        let cfg = DaemonConfig {
            data_dir: Some(dir.clone()),
            socket_path: Some(sock),
            http_bind: None,
            node_id: Some("hermetic-test-node".into()),
            node_label: Some("hermetic-test".into()),
            mesh_provider: MeshProviderKind::Static,
            checkpoint_interval_secs: 0,
            enable_live_llm: false,
            ..DaemonConfig::default()
        };
        assert_eq!(cfg.database_url, None);

        // If `DaemonConfig::default()` leaked `ANVIL_DATABASE_URL`, `DaemonServer::start` would
        // attempt to connect to 127.0.0.1:1 and fail instead of booting local SQLite.
        let daemon = DaemonServer::start(cfg)
            .await
            .expect("hermetic test daemon must boot SQLite even when ANVIL_DATABASE_URL is set");
        assert!(
            !daemon.runtime.is_postgres(),
            "test daemon must stay on SQLite and never connect to host ANVIL_DATABASE_URL"
        );
        assert!(daemon.runtime.leadership().is_writable_leader());
        assert!(!daemon.runtime.is_sandbox());
        assert!(!daemon.runtime.is_worker_only());

        daemon.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
