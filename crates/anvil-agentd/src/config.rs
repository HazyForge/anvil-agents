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
    fn default() -> Self {
        let data_dir = default_data_dir();
        let socket_path = default_socket_path(Some(&data_dir));
        Self {
            data_dir: Some(data_dir),
            database_url: std::env::var("ANVIL_DATABASE_URL")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            socket_path: Some(socket_path),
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
            allow_unauthenticated_loopback: true,
            heartbeat_interval: Duration::from_millis(1500),
            election_timeout: Duration::from_millis(5000),
            replication_interval: Duration::from_millis(500),
            mesh_discovery_interval: Duration::from_secs(30),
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
            ops_code_policy: default_ops_code_policy_from_env(),
            sandbox: std::env::var("ANVIL_SANDBOX")
                .ok()
                .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")),
            sandbox_root: std::env::var("ANVIL_SANDBOX_ROOT")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from),
            worker_only: std::env::var("ANVIL_WORKER_ONLY")
                .ok()
                .is_some_and(|v| {
                    matches!(
                        v.trim().to_ascii_lowercase().as_str(),
                        "1" | "true" | "yes" | "on"
                    )
                }),
            enable_live_llm: true,
            disable_self_update: std::env::var("ANVIL_DISABLE_SELF_UPDATE")
                .ok()
                .is_some_and(|v| {
                    matches!(
                        v.trim().to_ascii_lowercase().as_str(),
                        "1" | "true" | "yes" | "on"
                    )
                }),
            update_overrides: None,
        }
    }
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
