//! Pluggable overlay / mesh network adapters (`NetBird`, `Tailscale`, `Static`, `Auto`).
//!
//! Keeps mesh overlay discovery & peer IP classification cleanly behind [`MeshNetworkAdapter`]
//! so Anvil Agents works identically over NetBird, Tailscale, WireGuard/LAN, or localhost tests
//! while always pairing transport with cryptographic bearer/cluster tokens.

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;

use anvil_protocol::{DiscoveredMeshPeer, MeshLocalEndpoint, MeshPeerTrust, MeshProviderKind};
use async_trait::async_trait;
use serde_json::Value;
use tokio::process::Command;

/// Swappable overlay network adapter for peer endpoint discovery and origin inspection.
#[async_trait]
pub trait MeshNetworkAdapter: Send + Sync {
    fn provider_kind(&self) -> MeshProviderKind;

    /// Inspect this host's local overlay endpoint (IP, FQDN/MagicDNS, interface, online status).
    async fn inspect_self(&self) -> MeshLocalEndpoint;

    /// Discover peer endpoints reachable on this mesh network (using `default_port` for peers
    /// without an explicit URL port).
    async fn discover_peers(&self, default_port: u16) -> Vec<DiscoveredMeshPeer>;

    /// Classify an incoming connection IP (informational; never replaces token authentication).
    async fn classify_peer_ip(&self, ip: IpAddr) -> MeshPeerTrust;
}

/// Static / LAN / direct-URL adapter (also used for deterministic local multi-node tests).
#[derive(Debug, Clone)]
pub struct StaticMeshAdapter {
    advertise_ip: Option<String>,
    static_peers: Vec<String>,
}

impl StaticMeshAdapter {
    pub fn new(advertise_ip: Option<String>, static_peers: Vec<String>) -> Self {
        Self {
            advertise_ip,
            static_peers,
        }
    }
}

#[async_trait]
impl MeshNetworkAdapter for StaticMeshAdapter {
    fn provider_kind(&self) -> MeshProviderKind {
        MeshProviderKind::Static
    }

    async fn inspect_self(&self) -> MeshLocalEndpoint {
        MeshLocalEndpoint {
            provider: MeshProviderKind::Static,
            online: true,
            ip: self
                .advertise_ip
                .clone()
                .or_else(|| Some("127.0.0.1".to_string())),
            dns_name: None,
            interface: None,
            detail: Some("static/direct peer configuration".to_string()),
        }
    }

    async fn discover_peers(&self, default_port: u16) -> Vec<DiscoveredMeshPeer> {
        self.static_peers
            .iter()
            .filter_map(|raw| normalize_static_peer(raw, default_port))
            .collect()
    }

    async fn classify_peer_ip(&self, ip: IpAddr) -> MeshPeerTrust {
        if ip.is_loopback() {
            MeshPeerTrust::Loopback
        } else {
            MeshPeerTrust::LanOrStatic
        }
    }
}

/// NetBird overlay adapter querying `netbird status --json` (preferred mesh adapter).
#[derive(Debug, Clone)]
pub struct NetBirdMeshAdapter {
    binary: String,
    required_group: Option<String>,
}

impl Default for NetBirdMeshAdapter {
    fn default() -> Self {
        Self::new("netbird", None)
    }
}

impl NetBirdMeshAdapter {
    pub fn new(binary: impl Into<String>, required_group: Option<String>) -> Self {
        Self {
            binary: binary.into(),
            required_group,
        }
    }

    async fn query_status_json(&self) -> Option<String> {
        let mut cmd = Command::new(&self.binary);
        cmd.args(["status", "--json"]);
        let output = crate::process_util::run_bounded_command_capture(
            &mut cmd,
            &format!("{} status --json", self.binary),
            std::time::Duration::from_secs(2),
            1024 * 1024,
            None,
        )
        .await
        .ok()?;
        if !output.success || output.stdout_truncated {
            return None;
        }
        Some(output.stdout)
    }
}

#[async_trait]
impl MeshNetworkAdapter for NetBirdMeshAdapter {
    fn provider_kind(&self) -> MeshProviderKind {
        MeshProviderKind::NetBird
    }

    async fn inspect_self(&self) -> MeshLocalEndpoint {
        match self.query_status_json().await {
            Some(raw) => {
                let (endpoint, _) = parse_netbird_status_json(&raw, 4180, self.required_group.as_deref());
                endpoint
            }
            None => MeshLocalEndpoint {
                provider: MeshProviderKind::NetBird,
                online: false,
                ip: None,
                dns_name: None,
                interface: Some("wt0".to_string()),
                detail: Some(format!("`{} status --json` unavailable", self.binary)),
            },
        }
    }

    async fn discover_peers(&self, default_port: u16) -> Vec<DiscoveredMeshPeer> {
        match self.query_status_json().await {
            Some(raw) => {
                parse_netbird_status_json(&raw, default_port, self.required_group.as_deref()).1
            }
            None => Vec::new(),
        }
    }

    async fn classify_peer_ip(&self, ip: IpAddr) -> MeshPeerTrust {
        if ip.is_loopback() {
            return MeshPeerTrust::Loopback;
        }
        if is_cgnat_v4(ip) {
            return MeshPeerTrust::NetBird;
        }
        MeshPeerTrust::Unknown
    }
}

/// Tailscale overlay adapter querying `tailscale status --json`.
#[derive(Debug, Clone)]
pub struct TailscaleMeshAdapter {
    binary: String,
    required_tag: Option<String>,
}

impl Default for TailscaleMeshAdapter {
    fn default() -> Self {
        Self::new("tailscale", None)
    }
}

impl TailscaleMeshAdapter {
    pub fn new(binary: impl Into<String>, required_tag: Option<String>) -> Self {
        Self {
            binary: binary.into(),
            required_tag,
        }
    }

    async fn query_status_json(&self) -> Option<String> {
        let mut cmd = Command::new(&self.binary);
        cmd.args(["status", "--json"]);
        let output = crate::process_util::run_bounded_command_capture(
            &mut cmd,
            &format!("{} status --json", self.binary),
            std::time::Duration::from_secs(2),
            1024 * 1024,
            None,
        )
        .await
        .ok()?;
        if !output.success || output.stdout_truncated {
            return None;
        }
        Some(output.stdout)
    }
}

#[async_trait]
impl MeshNetworkAdapter for TailscaleMeshAdapter {
    fn provider_kind(&self) -> MeshProviderKind {
        MeshProviderKind::Tailscale
    }

    async fn inspect_self(&self) -> MeshLocalEndpoint {
        match self.query_status_json().await {
            Some(raw) => {
                let (endpoint, _) = parse_tailscale_status_json(&raw, 4180, self.required_tag.as_deref());
                endpoint
            }
            None => MeshLocalEndpoint {
                provider: MeshProviderKind::Tailscale,
                online: false,
                ip: None,
                dns_name: None,
                interface: Some("tailscale0".to_string()),
                detail: Some(format!("`{} status --json` unavailable", self.binary)),
            },
        }
    }

    async fn discover_peers(&self, default_port: u16) -> Vec<DiscoveredMeshPeer> {
        match self.query_status_json().await {
            Some(raw) => {
                parse_tailscale_status_json(&raw, default_port, self.required_tag.as_deref()).1
            }
            None => Vec::new(),
        }
    }

    async fn classify_peer_ip(&self, ip: IpAddr) -> MeshPeerTrust {
        if ip.is_loopback() {
            return MeshPeerTrust::Loopback;
        }
        if is_cgnat_v4(ip) {
            return MeshPeerTrust::Tailscale;
        }
        MeshPeerTrust::Unknown
    }
}

/// Composite adapter probing **NetBird first**, then **Tailscale**, then falling back to **Static**,
/// while always merging explicitly configured static peers without duplicates.
pub struct AutoMeshAdapter {
    netbird: NetBirdMeshAdapter,
    tailscale: TailscaleMeshAdapter,
    static_adapter: StaticMeshAdapter,
}

impl AutoMeshAdapter {
    pub fn new(
        advertise_ip: Option<String>,
        static_peers: Vec<String>,
        required_tag_or_group: Option<String>,
    ) -> Self {
        Self {
            netbird: NetBirdMeshAdapter::new("netbird", required_tag_or_group.clone()),
            tailscale: TailscaleMeshAdapter::new("tailscale", required_tag_or_group),
            static_adapter: StaticMeshAdapter::new(advertise_ip, static_peers),
        }
    }
}

#[async_trait]
impl MeshNetworkAdapter for AutoMeshAdapter {
    fn provider_kind(&self) -> MeshProviderKind {
        MeshProviderKind::Auto
    }

    async fn inspect_self(&self) -> MeshLocalEndpoint {
        let nb = self.netbird.inspect_self().await;
        if nb.online && nb.ip.is_some() {
            return nb;
        }
        let ts = self.tailscale.inspect_self().await;
        if ts.online && ts.ip.is_some() {
            return ts;
        }
        self.static_adapter.inspect_self().await
    }

    async fn discover_peers(&self, default_port: u16) -> Vec<DiscoveredMeshPeer> {
        let mut out = self.static_adapter.discover_peers(default_port).await;
        let nb = self.netbird.inspect_self().await;
        let overlay = if nb.online && nb.ip.is_some() {
            self.netbird.discover_peers(default_port).await
        } else {
            let ts = self.tailscale.inspect_self().await;
            if ts.online && ts.ip.is_some() {
                self.tailscale.discover_peers(default_port).await
            } else {
                Vec::new()
            }
        };
        for peer in overlay {
            if !out.iter().any(|p| p.endpoint_url == peer.endpoint_url) {
                out.push(peer);
            }
        }
        out
    }

    async fn classify_peer_ip(&self, ip: IpAddr) -> MeshPeerTrust {
        if ip.is_loopback() {
            return MeshPeerTrust::Loopback;
        }
        let nb = self.netbird.inspect_self().await;
        if nb.online && nb.ip.is_some() && is_cgnat_v4(ip) {
            return MeshPeerTrust::NetBird;
        }
        let ts = self.tailscale.inspect_self().await;
        if ts.online && ts.ip.is_some() && is_cgnat_v4(ip) {
            return MeshPeerTrust::Tailscale;
        }
        MeshPeerTrust::LanOrStatic
    }
}

/// Construct the configured [`MeshNetworkAdapter`] instance.
pub fn build_mesh_adapter(
    provider: MeshProviderKind,
    advertise_ip: Option<String>,
    static_peers: Vec<String>,
    tag_or_group: Option<String>,
) -> Arc<dyn MeshNetworkAdapter> {
    match provider {
        MeshProviderKind::Static => Arc::new(StaticMeshAdapter::new(advertise_ip, static_peers)),
        MeshProviderKind::NetBird => {
            if static_peers.is_empty() {
                Arc::new(NetBirdMeshAdapter::new("netbird", tag_or_group))
            } else {
                Arc::new(CompositeExplicitMeshAdapter {
                    primary: Arc::new(NetBirdMeshAdapter::new("netbird", tag_or_group)),
                    static_adapter: StaticMeshAdapter::new(advertise_ip, static_peers),
                })
            }
        }
        MeshProviderKind::Tailscale => {
            if static_peers.is_empty() {
                Arc::new(TailscaleMeshAdapter::new("tailscale", tag_or_group))
            } else {
                Arc::new(CompositeExplicitMeshAdapter {
                    primary: Arc::new(TailscaleMeshAdapter::new("tailscale", tag_or_group)),
                    static_adapter: StaticMeshAdapter::new(advertise_ip, static_peers),
                })
            }
        }
        MeshProviderKind::Auto => {
            Arc::new(AutoMeshAdapter::new(advertise_ip, static_peers, tag_or_group))
        }
    }
}

struct CompositeExplicitMeshAdapter {
    primary: Arc<dyn MeshNetworkAdapter>,
    static_adapter: StaticMeshAdapter,
}

#[async_trait]
impl MeshNetworkAdapter for CompositeExplicitMeshAdapter {
    fn provider_kind(&self) -> MeshProviderKind {
        self.primary.provider_kind()
    }

    async fn inspect_self(&self) -> MeshLocalEndpoint {
        self.primary.inspect_self().await
    }

    async fn discover_peers(&self, default_port: u16) -> Vec<DiscoveredMeshPeer> {
        let mut out = self.static_adapter.discover_peers(default_port).await;
        for p in self.primary.discover_peers(default_port).await {
            if !out.iter().any(|x| x.endpoint_url == p.endpoint_url) {
                out.push(p);
            }
        }
        out
    }

    async fn classify_peer_ip(&self, ip: IpAddr) -> MeshPeerTrust {
        self.primary.classify_peer_ip(ip).await
    }
}

/// Pure parser for `netbird status --json` output (unit-testable without NetBird installed).
pub fn parse_netbird_status_json(
    raw: &str,
    default_port: u16,
    required_group: Option<&str>,
) -> (MeshLocalEndpoint, Vec<DiscoveredMeshPeer>) {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return (
            MeshLocalEndpoint {
                provider: MeshProviderKind::NetBird,
                online: false,
                ip: None,
                dns_name: None,
                interface: Some("wt0".to_string()),
                detail: Some("failed to parse netbird status JSON".to_string()),
            },
            Vec::new(),
        );
    };

    let self_ip = val
        .get("netbirdIp")
        .or_else(|| val.get("ip"))
        .and_then(|v| v.as_str())
        .map(strip_cidr)
        .filter(|s| !s.is_empty());
    let self_fqdn = val
        .get("fqdn")
        .and_then(|v| v.as_str())
        .map(|s| s.trim_end_matches('.').to_string())
        .filter(|s| !s.is_empty());
    let mgmt_connected = val
        .get("management")
        .and_then(|m| m.get("connected"))
        .and_then(|b| b.as_bool())
        .unwrap_or_else(|| self_ip.is_some());

    let local = MeshLocalEndpoint {
        provider: MeshProviderKind::NetBird,
        online: mgmt_connected && self_ip.is_some(),
        ip: self_ip.clone(),
        dns_name: self_fqdn,
        interface: Some("wt0".to_string()),
        detail: val
            .get("management")
            .and_then(|m| m.get("url"))
            .and_then(|u| u.as_str())
            .map(|u| format!("management={u}")),
    };

    let mut peers = Vec::new();
    let details = val
        .get("peers")
        .and_then(|p| p.get("details"))
        .and_then(|d| d.as_array());
    if let Some(arr) = details {
        for item in arr {
            let Some(raw_ip) = item
                .get("netbirdIp")
                .or_else(|| item.get("ip"))
                .and_then(|v| v.as_str())
            else {
                continue;
            };
            let ip = strip_cidr(raw_ip);
            if ip.is_empty() || self_ip.as_deref() == Some(ip.as_str()) {
                continue;
            }
            let fqdn = item
                .get("fqdn")
                .and_then(|v| v.as_str())
                .map(|s| s.trim_end_matches('.').to_string())
                .filter(|s| !s.is_empty());
            let label = item
                .get("hostname")
                .and_then(|v| v.as_str())
                .map(ToString::to_string)
                .or_else(|| {
                    fqdn.as_deref()
                        .and_then(|f| f.split('.').next())
                        .map(ToString::to_string)
                })
                .unwrap_or_else(|| ip.clone());
            let online = item
                .get("status")
                .and_then(|v| v.as_str())
                .map(|s| s.eq_ignore_ascii_case("connected"))
                .unwrap_or(false);
            let tags: Vec<String> = item
                .get("groups")
                .and_then(|g| g.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|v| {
                            v.as_str()
                                .map(ToString::to_string)
                                .or_else(|| v.get("name").and_then(|n| n.as_str()).map(ToString::to_string))
                        })
                        .collect()
                })
                .unwrap_or_default();
            if let Some(req) = required_group
                && !tags.iter().any(|t| t.eq_ignore_ascii_case(req))
            {
                continue;
            }
            peers.push(DiscoveredMeshPeer {
                provider: MeshProviderKind::NetBird,
                label,
                endpoint_url: format!("http://{ip}:{default_port}"),
                ip,
                dns_name: fqdn,
                online,
                tags,
            });
        }
    }

    (local, peers)
}

/// Pure parser for `tailscale status --json` output (unit-testable without Tailscale installed).
pub fn parse_tailscale_status_json(
    raw: &str,
    default_port: u16,
    required_tag: Option<&str>,
) -> (MeshLocalEndpoint, Vec<DiscoveredMeshPeer>) {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return (
            MeshLocalEndpoint {
                provider: MeshProviderKind::Tailscale,
                online: false,
                ip: None,
                dns_name: None,
                interface: Some("tailscale0".to_string()),
                detail: Some("failed to parse tailscale status JSON".to_string()),
            },
            Vec::new(),
        );
    };

    let backend_state = val
        .get("BackendState")
        .and_then(|v| v.as_str())
        .unwrap_or("Unknown");
    let self_obj = val.get("Self");
    let self_ip = self_obj
        .and_then(|s| s.get("TailscaleIPs"))
        .and_then(|ips| ips.as_array())
        .and_then(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .find(|ip| ip.contains('.'))
                .or_else(|| arr.first().and_then(|v| v.as_str()))
        })
        .map(ToString::to_string);
    let self_dns = self_obj
        .and_then(|s| s.get("DNSName"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim_end_matches('.').to_string())
        .filter(|s| !s.is_empty());

    let local = MeshLocalEndpoint {
        provider: MeshProviderKind::Tailscale,
        online: backend_state.eq_ignore_ascii_case("Running") && self_ip.is_some(),
        ip: self_ip.clone(),
        dns_name: self_dns,
        interface: Some("tailscale0".to_string()),
        detail: Some(format!("backend_state={backend_state}")),
    };

    let mut peers = Vec::new();
    if let Some(peer_map) = val.get("Peer").and_then(|p| p.as_object()) {
        for (_key, item) in peer_map {
            let Some(ip) = item
                .get("TailscaleIPs")
                .and_then(|ips| ips.as_array())
                .and_then(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str())
                        .find(|ip| ip.contains('.'))
                        .or_else(|| arr.first().and_then(|v| v.as_str()))
                })
                .map(ToString::to_string)
            else {
                continue;
            };
            if self_ip.as_deref() == Some(ip.as_str()) {
                continue;
            }
            let dns_name = item
                .get("DNSName")
                .and_then(|v| v.as_str())
                .map(|s| s.trim_end_matches('.').to_string())
                .filter(|s| !s.is_empty());
            let label = item
                .get("HostName")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| ip.clone());
            let online = item
                .get("Online")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let tags: Vec<String> = item
                .get("Tags")
                .and_then(|t| t.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(ToString::to_string))
                        .collect()
                })
                .unwrap_or_default();
            if let Some(req) = required_tag
                && !tags
                    .iter()
                    .any(|t| t.eq_ignore_ascii_case(req) || t.trim_start_matches("tag:").eq_ignore_ascii_case(req))
            {
                continue;
            }
            peers.push(DiscoveredMeshPeer {
                provider: MeshProviderKind::Tailscale,
                label,
                endpoint_url: format!("http://{ip}:{default_port}"),
                ip,
                dns_name,
                online,
                tags,
            });
        }
    }

    (local, peers)
}

fn normalize_static_peer(raw: &str, default_port: u16) -> Option<DiscoveredMeshPeer> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let endpoint_url = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else if trimmed.contains(':') {
        format!("http://{trimmed}")
    } else {
        format!("http://{trimmed}:{default_port}")
    };
    let host_port = endpoint_url
        .trim_start_matches("http://")
        .trim_start_matches("https://")
        .split('/')
        .next()
        .unwrap_or(trimmed);
    let ip = host_port
        .split(':')
        .next()
        .unwrap_or(host_port)
        .to_string();
    Some(DiscoveredMeshPeer {
        provider: MeshProviderKind::Static,
        label: host_port.to_string(),
        ip,
        dns_name: None,
        online: true,
        endpoint_url,
        tags: Vec::new(),
    })
}

fn strip_cidr(raw: &str) -> String {
    raw.trim()
        .split('/')
        .next()
        .unwrap_or("")
        .trim()
        .to_string()
}

/// RFC 6598 Carrier-Grade NAT (`100.64.0.0/10`) range used by both NetBird and Tailscale.
fn is_cgnat_v4(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            a == 100 && (64..=127).contains(&b) && v4 != Ipv4Addr::UNSPECIFIED
        }
        IpAddr::V6(_) => false,
    }
}
