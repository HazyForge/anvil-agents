//! Symmetric peer mesh manager:
//! - Periodic Leader heartbeats & offline peer detection
//! - Election loop with deterministic/jittered backoff and `Availability` / `Quorum` failover
//! - Follower incremental `(term, seq)` replication + initial snapshot bootstrap
//! - Transparent Follower -> Leader client request forwarding (`/v1/peer/forward`)
//! - Optional NetBird / Tailscale mesh peer discovery

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anvil_projects::{HarnessKind, ProjectId, WorkerId};
use anvil_protocol::{
    ClientRequest, ClientRequestFrame, DaemonEvent, DaemonHealthDto, DaemonWireFrame, NodeId,
    NodePlatform, OpsCodeExecRequest, OpsCodeNodeResult, PeerAnnounceRequest, PeerAnnounceResponse,
    PeerBrowserRpcRequest, PeerBrowserRpcResponse, PeerEventsResponse, PeerForwardRequest,
    PeerForwardResponse, PeerFsApplyRequest, PeerFsApplyResponse, PeerFsDiffRequest,
    PeerFsDiffResponse, PeerFsExportRequest, PeerFsExportResponse, PeerFsTreeRequest,
    PeerFsTreeResponse, PeerHeartbeatResponse, PeerOpsWsServerFrame, PeerRepoBundleApplyRequest,
    PeerRepoBundleApplyResponse, PeerRepoBundleExportRequest, PeerRepoBundleExportResponse,
    PeerRepoStateRequest, PeerRepoStateResponse, PeerRuntimeSnapshot, PeerTelemetryRequest,
    PeerTelemetryResponse, PeerVoteResponse, WireError, WireErrorCode,
};
use anvil_runtime::{
    AnvilRuntime, MeshDiscoveryProbe, PeerConnectResult, PeerOpsPort, PeerProbeReport,
};
use anvil_workers::{
    ApplyRepoBundleOptions, DEFAULT_MAX_PATH_ARCHIVE_BYTES, PathSyncReport, WorkerError,
    WorkspaceReplicationOptions, WorkspaceReplicationPort, WorkspaceReplicationReport,
    apply_local_path_archive, apply_local_repo_bundle_with_options, decode_bundle_base64,
    export_local_path_archive, export_local_repo_bundle, inspect_local_repo_state,
};
use async_trait::async_trait;
use tokio::sync::{Mutex, mpsc, watch};
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::peer_update::PeerUpdateManager;
use crate::remote_ops::{run_follower_ops_event_relay, stream_ops_code_over_peer_ws};
use crate::remote_worker::{PeerWorkerEventRelay, RemotePeerWorkerAdapter};

/// Header carrying the shared cluster secret on `/v1/peer/*` RPCs.
pub const CLUSTER_TOKEN_HEADER: &str = "x-anvil-cluster-token";
/// Fencing token headers carrying the active leader's election term and node ID (AA-003).
pub const LEADER_TERM_HEADER: &str = "x-anvil-leader-term";
pub const LEADER_ID_HEADER: &str = "x-anvil-leader-id";

#[derive(Clone)]
pub struct PeerMeshManager {
    runtime: AnvilRuntime,
    http: reqwest::Client,
    long_http: reqwest::Client,
    cluster_token: Option<String>,
    heartbeat_interval: Duration,
    election_timeout: Duration,
    replication_interval: Duration,
    mesh_discovery_interval: Duration,
    snapshot_synced: Arc<AtomicBool>,
    force_full_snapshot_replace: Arc<AtomicBool>,
    /// Serializes follower snapshot & incremental event pulls so concurrent callers can never
    /// interleave out of order or race on `force_full_snapshot_replace` (`C3`).
    replication_lock: Arc<Mutex<()>>,
    missed_heartbeats: Arc<Mutex<HashMap<String, u32>>>,
    remote_worker_relays: Arc<Mutex<HashMap<String, Arc<PeerWorkerEventRelay>>>>,
    /// Verified reachable HTTP base URLs keyed by peer `node_id` (e.g. from `--peer` or live
    /// heartbeats/votes), used as a resilient fallback when a peer's advertised hostname does not
    /// resolve in this node's network environment (such as a private LAN DNS name inside WSL).
    reachable_peer_addrs: Arc<Mutex<HashMap<String, String>>>,
    updater: PeerUpdateManager,
}

impl PeerMeshManager {
    pub fn new(
        runtime: AnvilRuntime,
        updater: PeerUpdateManager,
        cluster_token: Option<String>,
        heartbeat_interval: Duration,
        election_timeout: Duration,
        replication_interval: Duration,
        mesh_discovery_interval: Duration,
    ) -> Self {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let long_http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(90))
            .connect_timeout(Duration::from_secs(5))
            .build()
            .unwrap_or_else(|_| http.clone());
        Self {
            runtime,
            http,
            long_http,
            cluster_token,
            heartbeat_interval,
            election_timeout,
            replication_interval,
            mesh_discovery_interval,
            snapshot_synced: Arc::new(AtomicBool::new(false)),
            force_full_snapshot_replace: Arc::new(AtomicBool::new(false)),
            replication_lock: Arc::new(Mutex::new(())),
            missed_heartbeats: Arc::new(Mutex::new(HashMap::new())),
            remote_worker_relays: Arc::new(Mutex::new(HashMap::new())),
            reachable_peer_addrs: Arc::new(Mutex::new(HashMap::new())),
            updater,
        }
    }

    pub fn updater(&self) -> &PeerUpdateManager {
        &self.updater
    }

    /// Record a verified directly reachable base URL for `node_id`.
    pub async fn remember_reachable_peer_addr(&self, node_id: &str, addr: &str) {
        let clean_id = node_id.trim();
        let clean_addr = addr.trim().trim_end_matches('/');
        if clean_id.is_empty() || clean_addr.is_empty() {
            return;
        }
        self.reachable_peer_addrs
            .lock()
            .await
            .insert(clean_id.to_string(), clean_addr.to_string());
    }

    /// Return our cached directly-reachable base URL for `target_node_id` when available,
    /// falling back to `advertised_addr`.
    pub async fn resolve_reachable_peer_addr(
        &self,
        target_node_id: Option<&str>,
        advertised_addr: &str,
    ) -> String {
        if let Some(nid) = target_node_id.map(str::trim).filter(|s| !s.is_empty())
            && let Some(cached) = self.reachable_peer_addrs.lock().await.get(nid).cloned()
            && !cached.is_empty()
        {
            return cached;
        }
        advertised_addr.trim().trim_end_matches('/').to_string()
    }

    /// Probe configured `--peer` endpoints via `/v1/health` to discover a working base URL for
    /// `target_node_id` (or the current leader) whenever the advertised URL fails to resolve or connect.
    async fn discover_fallback_peer_addr(
        &self,
        target_node_id: Option<&str>,
        failed_addr: &str,
    ) -> Option<String> {
        let failed_norm = failed_addr.trim().trim_end_matches('/');
        let candidates = self.runtime.leadership().configured_peer_addrs();
        for cand in candidates {
            let base = cand.trim().trim_end_matches('/').to_string();
            if base.is_empty() || base == failed_norm {
                continue;
            }
            let url = format!("{base}/v1/health");
            let mut req = self.http.get(&url).timeout(Duration::from_secs(2));
            if let Some(ref tok) = self.cluster_token {
                req = req.header(CLUSTER_TOKEN_HEADER, tok);
            }
            let Ok(resp) = req.send().await else {
                continue;
            };
            if !resp.status().is_success() {
                continue;
            }
            let Ok(health) = resp.json::<DaemonHealthDto>().await else {
                continue;
            };
            let matched = match target_node_id.map(str::trim).filter(|s| !s.is_empty()) {
                Some(expected) => health.node.node_id.as_str() == expected,
                None => health.role.is_leader(),
            };
            if matched {
                self.remember_reachable_peer_addr(health.node.node_id.as_str(), &base)
                    .await;
                self.runtime.leadership().bind_peer_addr_alias(
                    &base,
                    health.node.node_id.clone(),
                    None,
                );
                return Some(base);
            }
        }
        None
    }

    /// Resolve any unmapped `--peer` endpoints via `/v1/health` so aliased peer URLs (where a
    /// dialed `--peer` address differs from the peer's `advertise_addr`) are bound to their
    /// canonical `NodeId` and deduplicated before `total_voting_nodes()` counts quorum (`H7`).
    async fn resolve_unmapped_configured_peers(&self) {
        let unmapped = self.runtime.leadership().unmapped_configured_peer_addrs();
        if unmapped.is_empty() {
            return;
        }
        let mut futs = Vec::with_capacity(unmapped.len());
        for base in unmapped {
            let http = self.http.clone();
            let cluster_token = self.cluster_token.clone();
            futs.push(tokio::spawn(async move {
                let url = format!("{}/v1/health", base.trim_end_matches('/'));
                let mut req = http.get(&url).timeout(Duration::from_millis(1500));
                if let Some(ref tok) = cluster_token {
                    req = req.header(CLUSTER_TOKEN_HEADER, tok);
                }
                let resp = req.send().await.ok()?;
                if !resp.status().is_success() {
                    return None;
                }
                let health = resp.json::<DaemonHealthDto>().await.ok()?;
                Some((base, health))
            }));
        }
        for f in futs {
            let Ok(Some((base, health))) = f.await else {
                continue;
            };
            if health.service != "anvil-agentd" {
                continue;
            }
            if health.node.node_id == self.runtime.identity().node_id {
                self.runtime
                    .leadership()
                    .bind_peer_addr_alias(&base, health.node.node_id, None);
                continue;
            }
            self.remember_reachable_peer_addr(health.node.node_id.as_str(), &base)
                .await;
            if health.platform.is_non_voting() {
                self.runtime.leadership().mark_peer_non_voting(
                    health.node.node_id.clone(),
                    health.node.label.clone(),
                    &base,
                );
            }
            self.runtime
                .leadership()
                .bind_peer_addr_alias(&base, health.node.node_id, None);
        }
    }

    /// Resolve a peer's effective reachable base URL (using cached working endpoints first,
    /// verifying `advertised_addr` only if needed, and falling back to configured `--peer` URLs).
    pub async fn resolve_effective_peer_addr(&self, node_id: &str, advertised_addr: &str) -> String {
        let clean_id = node_id.trim();
        let adv = advertised_addr.trim().trim_end_matches('/');
        if !clean_id.is_empty()
            && let Some(cached) = self.reachable_peer_addrs.lock().await.get(clean_id).cloned()
            && cached == adv && !cached.is_empty()
        {
            return cached;
        }
        if !adv.is_empty() {
            let health_url = format!("{adv}/v1/health");
            if let Ok(resp) = self
                .http
                .get(&health_url)
                .timeout(Duration::from_secs(2))
                .send()
                .await
                && resp.status().is_success()
            {
                self.remember_reachable_peer_addr(clean_id, adv).await;
                return adv.to_string();
            }
        }
        if let Some(fallback) = self
            .discover_fallback_peer_addr(
                (!clean_id.is_empty()).then_some(clean_id),
                adv,
            )
            .await
        {
            return fallback;
        }
        adv.to_string()
    }

    pub fn runtime(&self) -> &AnvilRuntime {
        &self.runtime
    }

    pub fn cluster_token(&self) -> Option<&str> {
        self.cluster_token.as_deref()
    }

    /// Seed `reachable_peer_addrs` from persisted `cluster_meta` peer endpoints (`C8`).
    pub async fn seed_persisted_peer_endpoints(&self) {
        let persisted = self.runtime.persisted_peer_endpoints();
        for ep in persisted.values() {
            self.remember_reachable_peer_addr(&ep.node_id, &ep.advertise_addr)
                .await;
        }
    }

    /// Spawn the bounded startup remote-owner lease reconciliation grace loop (`C8`).
    ///
    /// Runs ONLY when `AnvilRuntime::start_with_overrides` deferred one or more open remote-owner
    /// leases (e.g. a live `--worker-only` peer like `archlinux` across Leader restart). Actively
    /// probes any persisted peer endpoints for those owners and awaits incoming `/v1/peer/announce`
    /// up to `grace`, then runs full `reconcile_workers_on_leadership_takeover()` so live remote
    /// builders are adopted cleanly with zero release or double-dispatch while genuinely dead
    /// remote peers are released once the grace window elapses.
    pub fn spawn_startup_remote_lease_reconciliation(
        &self,
        grace: Duration,
    ) -> Option<JoinHandle<()>> {
        let mgr = self.clone();
        Some(tokio::spawn(async move {
            let deferred_owners = mgr.runtime.deferred_startup_remote_owners().await;
            if deferred_owners.is_empty() {
                return;
            }
            let persisted = mgr.runtime.persisted_peer_endpoints();
            let deadline = std::time::Instant::now() + grace;
            let mut last_probe = std::time::Instant::now()
                .checked_sub(Duration::from_secs(10))
                .unwrap_or_else(std::time::Instant::now);

            loop {
                // Check whether every deferred remote owner has come online (announced or probed).
                let online_ids: std::collections::HashSet<String> = mgr
                    .runtime
                    .leadership()
                    .peers_snapshot()
                    .into_iter()
                    .filter(|p| p.online)
                    .map(|p| p.node_id.to_string())
                    .collect();
                let missing: Vec<&String> = deferred_owners
                    .iter()
                    .filter(|oid| !online_ids.contains(oid.as_str()))
                    .collect();
                if missing.is_empty() {
                    break;
                }

                // Actively probe persisted endpoints for any still-missing deferred remote owners.
                if last_probe.elapsed() >= Duration::from_millis(400) {
                    last_probe = std::time::Instant::now();
                    for oid in &missing {
                        let Some(ep) = persisted.get(oid.as_str()) else {
                            continue;
                        };
                        if mgr.runtime.leadership().is_leader()
                            && let Ok(mut ack) = mgr.send_single_heartbeat(&ep.advertise_addr).await
                        {
                            mgr.updater.reconcile_heartbeat(&mut ack);
                            let peer_id_str = ack.follower_id.to_string();
                            mgr.remember_reachable_peer_addr(&peer_id_str, &ep.advertise_addr)
                                .await;
                            let peer_label = ack.follower_label.clone();
                            let peer_harnesses = ack.follower_harnesses.clone();
                            let peer_platform = ack.follower_platform.clone();
                            let my_head_cursor = mgr.runtime.head_cursor();
                            let (changed, stepped_down) = mgr
                                .runtime
                                .leadership()
                                .record_peer_heartbeat_ack_with_cursor(
                                    &ep.advertise_addr,
                                    ack,
                                    my_head_cursor,
                                );
                            mgr.ensure_remote_peer_workers_registered(
                                &peer_id_str,
                                &peer_label,
                                &ep.advertise_addr,
                                &peer_harnesses,
                                Some(&peer_platform),
                            )
                            .await;
                            if let Some(peer) = changed {
                                let _ = mgr
                                    .runtime
                                    .emit_event(DaemonEvent::PeerStatusChanged { peer });
                            }
                            if stepped_down {
                                mgr.runtime.suspend_conflicting_execution().await;
                                mgr.runtime.notify_leadership_changed().await;
                                mgr.runtime.clear_deferred_startup_remote_owners().await;
                                return;
                            }
                        }
                    }
                }

                if std::time::Instant::now() >= deadline {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }

            if mgr.runtime.leadership().is_leader_for_takeover_reconciliation() {
                let takeover_guard = mgr.runtime.leadership().enter_takeover_reconciliation();
                mgr.runtime
                    .reconcile_workers_on_leadership_takeover_with_options(false)
                    .await;
                drop(takeover_guard);
                mgr.runtime.refresh_workspace_host_statuses().await;
                mgr.runtime.run_post_takeover_recovery().await;
            } else {
                mgr.runtime.clear_deferred_startup_remote_owners().await;
            }
        }))
    }

    pub async fn forget_remote(&self, id: &str, addr: &str) -> Result<(), String> {
        let mut relays = self.remote_worker_relays.lock().await;
        if let Some(relay) = relays.remove(id) {
            relay.abort();
        }
        self.runtime
            .workers()
            .unregister_remote_host(&WorkerId::new(id))
            .await;
        self.reachable_peer_addrs.lock().await.remove(id);
        self.clear_missed_heartbeats(addr).await;
        self.runtime
            .forget_peer_endpoint(id, addr)
            .map_err(|e| e.to_string())
    }

    /// Abort and clear all active remote peer worker WebSocket event relays on daemon shutdown.
    pub async fn shutdown_remote_relays(&self) {
        let relays: Vec<Arc<PeerWorkerEventRelay>> = self
            .remote_worker_relays
            .lock()
            .await
            .drain()
            .map(|(_, r)| r)
            .collect();
        for relay in relays {
            relay.abort();
        }
    }

    /// Execute a [`ClientRequestFrame`] locally if allowed, or transparently forward mutations
    /// from a Follower to the current elected Leader!
    pub async fn execute_or_forward(
        &self,
        frame: ClientRequestFrame,
        trusted_local: bool,
    ) -> DaemonWireFrame {
        let scopes = if trusted_local {
            anvil_protocol::AuthScope::full_admin()
        } else {
            anvil_protocol::AuthScope::default_paired()
        };
        self.execute_or_forward_with_scopes(frame, &scopes, None)
            .await
    }

    /// Execute or forward a [`ClientRequestFrame`] carrying fine-grained [`AuthScope`] permissions (`ANV-04`).
    pub async fn execute_or_forward_with_scopes(
        &self,
        frame: ClientRequestFrame,
        caller_scopes: &[anvil_protocol::AuthScope],
        caller_device_id: Option<&str>,
    ) -> DaemonWireFrame {
        self.execute_or_forward_with_scopes_and_caller(frame, caller_scopes, caller_device_id, None)
            .await
    }

    /// Execute or forward a [`ClientRequestFrame`] with fine-grained scopes and per-caller
    /// rate-limit bucketing (`M2`, e.g. `"ip:<addr>"` or `"uds"`).
    pub async fn execute_or_forward_with_scopes_and_caller(
        &self,
        frame: ClientRequestFrame,
        caller_scopes: &[anvil_protocol::AuthScope],
        caller_device_id: Option<&str>,
        caller_rate_limit_key: Option<&str>,
    ) -> DaemonWireFrame {
        if let Some(handled) = self
            .try_handle_cluster_update_frame(&frame, caller_scopes, caller_device_id, true)
            .await
        {
            return handled;
        }
        // Non-voting workers (`--worker-only` / `--sandbox`, which do not replicate control-plane
        // SQLite DBs) and reconciling Followers (whose local DB is frozen due to divergence) must
        // transparently forward cluster-state reads to the authoritative Leader rather than serving
        // empty or stale local tables.
        let leadership = self.runtime.leadership();
        let must_forward_cluster_reads = !leadership.is_leader()
            && (leadership.is_non_voting() || leadership.pending_reconciliation().is_some())
            && !is_node_local_request(&frame.request);
        if must_forward_cluster_reads {
            return match leadership.leader_addr() {
                Some(leader_addr) => match self
                    .forward_to_leader(&leader_addr, frame.clone(), caller_scopes, caller_device_id)
                    .await
                {
                    Ok(forwarded) => forwarded,
                    Err(err) => DaemonWireFrame::err(
                        frame.request_id,
                        WireError::not_leader(
                            Some(leader_addr.clone()),
                            format!("failed forwarding request to leader {leader_addr}: {err}"),
                        ),
                    ),
                },
                None => DaemonWireFrame::err(
                    frame.request_id,
                    WireError::not_leader(
                        None,
                        "no active leader reachable to serve cluster state from non-voting or reconciling node",
                    ),
                ),
            };
        }

        let mut resp = self
            .runtime
            .execute_request_with_scopes_and_caller(
                frame.clone(),
                caller_scopes,
                caller_device_id,
                caller_rate_limit_key,
            )
            .await;
        self.enrich_leader_response(&mut resp);

        if let DaemonWireFrame::Response {
            ok: false,
            error:
                Some(WireError {
                    code: WireErrorCode::NotLeader,
                    leader_addr: Some(leader_addr),
                    ..
                }),
            ..
        } = &resp
        {
            match self
                .forward_to_leader(leader_addr, frame.clone(), caller_scopes, caller_device_id)
                .await
            {
                Ok(forwarded) => {
                    let is_read_only = anvil_runtime::required_scope_for_request(&frame.request)
                        == anvil_protocol::AuthScope::View;
                    if !is_read_only
                        && !self.runtime.leadership().is_non_voting()
                        && self.runtime.leadership().pending_reconciliation().is_none()
                    {
                        if let Err(err) = self.replicate_once_from_leader(leader_addr).await {
                            warn!(%err,"post-forward catch-up failed");
                        }
                    }
                    return forwarded;
                }
                Err(err) => {
                    return DaemonWireFrame::err(
                        frame.request_id,
                        WireError::not_leader(
                            Some(leader_addr.clone()),
                            format!("failed forwarding request to leader {leader_addr}: {err}"),
                        ),
                    );
                }
            }
        }

        resp
    }

    /// Execute a request forwarded from a Follower via `/v1/peer/forward` without re-forwarding.
    pub async fn execute_forwarded_request_with_scopes(
        &self,
        frame: ClientRequestFrame,
        caller_scopes: &[anvil_protocol::AuthScope],
        caller_device_id: Option<&str>,
    ) -> DaemonWireFrame {
        if let Some(handled) = self
            .try_handle_cluster_update_frame(&frame, caller_scopes, caller_device_id, false)
            .await
        {
            return handled;
        }
        let mut resp = self
            .runtime
            .execute_request_with_scopes(frame, caller_scopes, caller_device_id)
            .await;
        self.enrich_leader_response(&mut resp);
        resp
    }

    /// Attach PeerMesh-owned cluster policy metadata (such as `ClusterUpdatePolicy`) onto
    /// Leader-computed read responses before returning them to local or forwarded callers.
    fn enrich_leader_response(&self, resp: &mut DaemonWireFrame) {
        if let DaemonWireFrame::Response {
            ok: true,
            payload: Some(anvil_protocol::ClientResponsePayload::RuntimePolicies(dto)),
            ..
        } = resp
            && self.runtime.leadership().is_leader()
        {
            dto.cluster_update_policy = Some(self.updater.policy());
        }
    }

    async fn try_handle_cluster_update_frame(
        &self,
        frame: &ClientRequestFrame,
        caller_scopes: &[anvil_protocol::AuthScope],
        caller_device_id: Option<&str>,
        allow_forward: bool,
    ) -> Option<DaemonWireFrame> {
        let required_scope = match &frame.request {
            ClientRequest::GetClusterUpdateStatus => anvil_protocol::AuthScope::View,
            ClientRequest::UpdateClusterUpdatePolicy { .. }
            | ClientRequest::TriggerClusterUpdateRollout { .. }
            | ClientRequest::RollbackPeerUpdate { .. } => anvil_protocol::AuthScope::Admin,
            _ => return None,
        };
        let authorized = caller_scopes.contains(&anvil_protocol::AuthScope::Admin)
            || caller_scopes.contains(&required_scope);
        if !authorized {
            return Some(DaemonWireFrame::err(
                frame.request_id.clone(),
                WireError::new(
                    WireErrorCode::Unauthorized,
                    format!(
                        "missing required scope `{}` for cluster update operation",
                        required_scope.as_str()
                    ),
                ),
            ));
        }

        if !self.runtime.leadership().is_leader() {
            let leader_addr = self.runtime.leadership().leader_addr();
            if allow_forward
                && let Some(ref addr) = leader_addr
            {
                return Some(
                    match self
                        .forward_to_leader(addr, frame.clone(), caller_scopes, caller_device_id)
                        .await
                    {
                        Ok(forwarded) => forwarded,
                        Err(err) => DaemonWireFrame::err(
                            frame.request_id.clone(),
                            WireError::not_leader(
                                Some(addr.clone()),
                                format!("failed forwarding cluster update request to leader {addr}: {err}"),
                            ),
                        ),
                    },
                );
            }
            return Some(DaemonWireFrame::err(
                frame.request_id.clone(),
                WireError::not_leader(leader_addr, "no elected leader available for cluster update"),
            ));
        }

        let resp = match &frame.request {
            ClientRequest::GetClusterUpdateStatus => DaemonWireFrame::ok(
                frame.request_id.clone(),
                anvil_protocol::ClientResponsePayload::ClusterUpdateStatus(
                    self.updater.cluster_update_status().await,
                ),
            ),
            ClientRequest::UpdateClusterUpdatePolicy { patch } => {
                match self.updater.update_policy(patch.clone()) {
                    Ok(policy) => DaemonWireFrame::ok(
                        frame.request_id.clone(),
                        anvil_protocol::ClientResponsePayload::ClusterUpdatePolicy(policy),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        frame.request_id.clone(),
                        classify_cluster_update_error(err),
                    ),
                }
            }
            ClientRequest::TriggerClusterUpdateRollout { request } => {
                match self.updater.trigger_rollout(request.clone()).await {
                    Ok(res) => DaemonWireFrame::ok(
                        frame.request_id.clone(),
                        anvil_protocol::ClientResponsePayload::ClusterUpdateRollout(res),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        frame.request_id.clone(),
                        classify_cluster_update_error(err),
                    ),
                }
            }
            ClientRequest::RollbackPeerUpdate { request } => {
                match self.updater.trigger_peer_rollback(request.clone()).await {
                    Ok(res) => DaemonWireFrame::ok(
                        frame.request_id.clone(),
                        anvil_protocol::ClientResponsePayload::ClusterUpdateRollback(res),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        frame.request_id.clone(),
                        classify_cluster_update_error(err),
                    ),
                }
            }
            _ => return None,
        };
        Some(resp)
    }

    async fn forward_to_leader(
        &self,
        leader_addr: &str,
        frame: ClientRequestFrame,
        caller_scopes: &[anvil_protocol::AuthScope],
        caller_device_id: Option<&str>,
    ) -> Result<DaemonWireFrame, String> {
        const DEFAULT_FORWARD_TIMEOUT: Duration = Duration::from_secs(25);
        let leader_id = self
            .runtime
            .leadership()
            .leader_id()
            .map(|id| id.to_string());
        let primary_base = self
            .resolve_reachable_peer_addr(leader_id.as_deref(), leader_addr)
            .await;
        let effective_timeout = crate::client::request_http_timeout(&frame.request)
            .unwrap_or(DEFAULT_FORWARD_TIMEOUT);
        let payload = PeerForwardRequest {
            origin_peer: self.runtime.identity().node_id.clone(),
            frame,
            caller_scopes: caller_scopes.to_vec(),
            caller_device_id: caller_device_id.map(ToString::to_string),
        };
        let try_send = |base: &str| {
            let url = format!("{}/v1/peer/forward", base.trim_end_matches('/'));
            let mut req = self
                .long_http
                .post(&url)
                .json(&payload)
                .timeout(effective_timeout);
            if let Some(tok) = &self.cluster_token {
                req = req.header(CLUSTER_TOKEN_HEADER, tok);
            }
            req.send()
        };

        let resp = match try_send(&primary_base).await {
            Ok(r) => r,
            Err(primary_err) => {
                // Only fall back to alternate peer addresses on connect/DNS failures — never
                // re-send a request that already reached the leader and timed out mid-execution.
                if primary_err.is_connect()
                    && let Some(fallback_base) = self
                        .discover_fallback_peer_addr(leader_id.as_deref(), &primary_base)
                        .await
                {
                    try_send(&fallback_base).await.map_err(|e| {
                        crate::client::format_http_error(&e, Some(effective_timeout))
                    })?
                } else {
                    return Err(crate::client::format_http_error(
                        &primary_err,
                        Some(effective_timeout),
                    ));
                }
            }
        };
        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status()));
        }
        let parsed: PeerForwardResponse = resp
            .json()
            .await
            .map_err(|e| crate::client::format_http_error(&e, Some(effective_timeout)))?;
        Ok(parsed.response)
    }

    /// Spawn background peer cluster loops (heartbeats, follower replication, election timer,
    /// and mesh peer discovery).
    ///
    /// Always runs the lightweight heartbeat/replication watcher so remote peers (e.g. an Arch
    /// Linux workstation joining a running WSL Leader) can connect dynamically via `/v1/peer/vote`
    /// without requiring two-way static `--peer` configuration on startup.
    pub fn spawn_background_loops(&self) -> Vec<JoinHandle<()>> {
        let mut tasks = Vec::new();

        let dynamic_mesh = !matches!(
            self.runtime.mesh().provider_kind(),
            anvil_protocol::MeshProviderKind::Static
        );

        // 1. Periodic mesh peer discovery (NetBird / Tailscale).
        if dynamic_mesh {
            let mgr = self.clone();
            tasks.push(tokio::spawn(async move {
                let mut interval = tokio::time::interval(mgr.mesh_discovery_interval);
                loop {
                    interval.tick().await;
                    mgr.run_mesh_discovery_once().await;
                }
            }));
        }

        // 2. Leader heartbeat + Election watcher loop.
        {
            let mgr = self.clone();
            tasks.push(tokio::spawn(async move {
                let tick = mgr.heartbeat_interval.min(Duration::from_millis(100));
                let mut interval = tokio::time::interval(tick);
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                let mut last_hb_sent = std::time::Instant::now()
                    .checked_sub(mgr.heartbeat_interval * 2)
                    .unwrap_or_else(std::time::Instant::now);
                let alias_probe_interval = mgr.election_timeout.max(Duration::from_secs(1));
                let mut last_alias_probe = std::time::Instant::now()
                    .checked_sub(alias_probe_interval)
                    .unwrap_or_else(std::time::Instant::now);
                let alias_probe_in_flight = Arc::new(AtomicBool::new(false));
                let max_jitter_ms = (mgr.election_timeout.as_millis() as u64).max(100);
                let mut current_jitter_ms = random_election_jitter_ms(max_jitter_ms);

                loop {
                    interval.tick().await;
                    let peers = mgr.runtime.leadership().configured_peer_addrs();
                    if peers.is_empty() {
                        continue;
                    }
                    if last_alias_probe.elapsed() >= alias_probe_interval
                        && !mgr
                            .runtime
                            .leadership()
                            .unmapped_configured_peer_addrs()
                            .is_empty()
                        && alias_probe_in_flight
                            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                            .is_ok()
                    {
                        last_alias_probe = std::time::Instant::now();
                        let probe_mgr = mgr.clone();
                        let probe_flag = Arc::clone(&alias_probe_in_flight);
                        tokio::spawn(async move {
                            struct ResetFlag(Arc<AtomicBool>);
                            impl Drop for ResetFlag {
                                fn drop(&mut self) {
                                    self.0.store(false, Ordering::Release);
                                }
                            }
                            let _guard = ResetFlag(probe_flag);
                            probe_mgr.resolve_unmapped_configured_peers().await;
                        });
                    }

                    if mgr.runtime.leadership().is_non_voting() {
                        // Non-voting nodes (`--worker-only` and `--sandbox`) NEVER run leader
                        // elections or disturb the Leader's term/quorum. Instead, announce cleanly
                        // to configured peers on startup and whenever no live Leader heartbeat has
                        // arrived recently so the Leader registers (or re-registers after a Leader
                        // restart) this node immediately.
                        let announce_interval =
                            (mgr.heartbeat_interval * 2).max(Duration::from_millis(250));
                        let heartbeat_stale = mgr.runtime.leadership().last_leader_contact_elapsed()
                            >= (mgr.heartbeat_interval * 3).max(Duration::from_millis(600));
                        let needs_announce = mgr.runtime.leadership().leader_addr().is_none()
                            || heartbeat_stale
                            || last_hb_sent.elapsed() >= (mgr.election_timeout * 2).max(Duration::from_secs(6));
                        if needs_announce && last_hb_sent.elapsed() >= announce_interval {
                            last_hb_sent = std::time::Instant::now();
                            mgr.announce_non_voting_to_peers(&peers).await;
                        }
                    } else if mgr.runtime.leadership().is_leader() {
                        // ANV-07: Immediately fence writes and step down if continuing quorum lease expired.
                        if mgr.runtime.leadership().enforce_leader_lease() {
                            mgr.runtime.suspend_conflicting_execution().await;
                            mgr.runtime.notify_leadership_changed().await;
                            continue;
                        }
                        if last_hb_sent.elapsed() >= mgr.heartbeat_interval {
                            last_hb_sent = std::time::Instant::now();
                            mgr.broadcast_heartbeats(&peers).await;
                        }
                    } else if !mgr.runtime.leadership().is_draining_shutdown() {
                        let effective_timeout =
                            mgr.election_timeout + Duration::from_millis(current_jitter_ms);
                        if mgr
                            .runtime
                            .leadership()
                            .election_timeout_elapsed(effective_timeout)
                        {
                            mgr.run_election_round(&peers).await;
                            // Re-roll randomized Raft election jitter after each round so
                            // split votes resolve deterministically on the next timeout.
                            current_jitter_ms = random_election_jitter_ms(max_jitter_ms);
                        }
                    }
                }
            }));
        }

        // 3. Follower incremental replication & initial snapshot bootstrap loop.
        {
            let mgr = self.clone();
            tasks.push(tokio::spawn(async move {
                let mut interval = tokio::time::interval(mgr.replication_interval);
                loop {
                    interval.tick().await;
                    // Non-voting nodes (`--worker-only` and `--sandbox`) never replicate the
                    // Leader's control-plane SQLite DBs (messages, projects, KB, events); all
                    // cluster reads and writes are transparently forwarded to the Leader.
                    if mgr.runtime.leadership().is_leader()
                        || mgr.runtime.leadership().is_non_voting()
                    {
                        continue;
                    }
                    if let Some(leader_addr) = mgr.runtime.leadership().leader_addr() {
                        if let Err(err) = mgr.replicate_once_from_leader(&leader_addr).await {
                            warn!(%err,"replication failed; retrying next tick");
                        }
                    }
                }
            }));
        }

        // 4. Follower live ops chunk stream relay so clients connected to any Follower receive
        // real-time `OpsCodeChunk` output from scripts running on the Leader or any peer.
        {
            let mgr = self.clone();
            tasks.push(tokio::spawn(async move {
                run_follower_ops_event_relay(mgr).await;
            }));
        }

        // 5. Leader drain-safe automatic peer rollout loop (rolls strictly newer staged builds
        //    one peer at a time whenever `auto_update_enabled` is true).
        {
            let mgr = self.clone();
            tasks.push(tokio::spawn(async move {
                // Initial brief grace period so peers finish initial heartbeat exchange first.
                tokio::time::sleep(Duration::from_secs(5)).await;
                let mut interval = tokio::time::interval(Duration::from_secs(8));
                loop {
                    interval.tick().await;
                    mgr.updater.auto_rollout_tick().await;
                }
            }));
        }

        tasks
    }

    async fn run_mesh_discovery_once(&self) {
        let candidates = self.runtime.discover_mesh_peers().await;
        let mut live_anvil_peers = Vec::new();
        for peer in candidates {
            if !peer.online {
                continue;
            }
            let health_url = format!("{}/v1/health", peer.endpoint_url.trim_end_matches('/'));
            if let Ok(resp) = self
                .http
                .get(&health_url)
                .timeout(Duration::from_secs(2))
                .send()
                .await
                && resp.status().is_success()
                && let Ok(val) = resp.json::<serde_json::Value>().await
                && val.get("service").and_then(|s| s.as_str()) == Some("anvil-agentd")
            {
                live_anvil_peers.push(peer.endpoint_url);
            }
        }
        if !live_anvil_peers.is_empty() {
            self.runtime
                .leadership()
                .merge_discovered_peer_addrs(live_anvil_peers);
        }
    }

    async fn announce_non_voting_to_peers(&self, peers: &[String]) {
        let leadership = self.runtime.leadership();
        let req_body = PeerAnnounceRequest {
            node_id: self.runtime.identity().node_id.clone(),
            label: self.runtime.identity().label.clone(),
            advertise_addr: leadership
                .self_advertise_addr()
                .unwrap_or_default()
                .to_string(),
            harnesses: leadership.self_harnesses(),
            mesh_provider: Some(self.runtime.mesh().provider_kind()),
            platform: leadership.self_platform(),
            build: Some(self.updater.self_build()),
        };
        let mut discovered_leaders = Vec::new();
        for addr in peers {
            let url = format!("{}/v1/peer/announce", addr.trim_end_matches('/'));
            let mut req = self
                .http
                .post(&url)
                .timeout(Duration::from_secs(3))
                .json(&req_body);
            if let Some(ref t) = self.cluster_token {
                req = req.header(CLUSTER_TOKEN_HEADER, t);
            }
            if let Ok(resp) = req.send().await
                && resp.status().is_success()
                && let Ok(parsed) = resp.json::<PeerAnnounceResponse>().await
            {
                self.remember_reachable_peer_addr(parsed.responder_id.as_str(), addr)
                    .await;
                leadership.bind_peer_addr_alias(addr, parsed.responder_id.clone(), None);
                if let Some(ref lid) = parsed.leader_id
                    && let Some(ref laddr) = parsed.leader_addr
                    && !laddr.trim().is_empty()
                {
                    if lid == &parsed.responder_id {
                        leadership.bind_peer_addr_alias(addr, lid.clone(), Some(laddr));
                    }
                    discovered_leaders.push(laddr.clone());
                } else if let Some(ref laddr) = parsed.leader_addr
                    && !laddr.trim().is_empty()
                {
                    discovered_leaders.push(laddr.clone());
                }
                if leadership.record_non_voting_leader_discovery(&parsed) {
                    self.runtime.notify_leadership_changed().await;
                }
            }
        }
        if !discovered_leaders.is_empty() {
            leadership.merge_discovered_peer_addrs(discovered_leaders);
        }
    }

    async fn broadcast_heartbeats(&self, peers: &[String]) {
        let head = self.runtime.head_cursor();
        let mesh_provider = Some(self.runtime.mesh().provider_kind());
        let state_epoch = self.runtime.state_epoch();
        let Some(mut hb_req) = self
            .runtime
            .leadership()
            .build_heartbeat_request(head, mesh_provider, state_epoch)
        else {
            return;
        };
        hb_req.staged_releases = self
            .updater
            .staged_releases_with_paths()
            .into_iter()
            .map(|(d, _)| d)
            .collect();
        hb_req.auto_update_enabled = Some(self.updater.policy().auto_update_enabled);

        let hb_timeout = (self.heartbeat_interval * 2)
            .clamp(Duration::from_millis(400), Duration::from_secs(2));
        let mut futs = Vec::with_capacity(peers.len());
        for addr in peers {
            let http = self.http.clone();
            let tok = self.cluster_token.clone();
            let req_body = hb_req.clone();
            let addr_owned = addr.clone();
            futs.push(tokio::spawn(async move {
                let url = format!("{}/v1/peer/heartbeat", addr_owned.trim_end_matches('/'));
                let mut req = http
                    .post(&url)
                    .timeout(hb_timeout)
                    .json(&req_body);
                if let Some(t) = tok {
                    req = req.header(CLUSTER_TOKEN_HEADER, t);
                }
                let res = match req.send().await {
                    Ok(r) if r.status().is_success() => {
                        r.json::<PeerHeartbeatResponse>().await.ok()
                    }
                    _ => None,
                };
                (addr_owned, res)
            }));
        }

        let mut any_stepped_down = false;
        let mut any_peer_status_changed = false;
        let current_term = hb_req.term;
        let mut acks_in_term: usize = 1; // self
        for f in futs {
            let Ok((addr, res)) = f.await else {
                continue;
            };
            match res {
                Some(mut ack) => {
                    self.updater.reconcile_heartbeat(&mut ack);
                    self.missed_heartbeats.lock().await.remove(&addr);
                    if ack.accepted
                        && ack.term == current_term
                        && !ack.follower_platform.is_non_voting()
                    {
                        acks_in_term += 1;
                    }
                    let peer_id_str = ack.follower_id.to_string();
                    self.remember_reachable_peer_addr(&peer_id_str, &addr).await;
                    self.runtime.record_persisted_peer_endpoint(
                        &peer_id_str,
                        &ack.follower_label,
                        &addr,
                        ack.follower_platform.is_worker_only(),
                        ack.follower_platform.is_sandbox(),
                    );
                    let peer_label = ack.follower_label.clone();
                    let peer_harnesses = ack.follower_harnesses.clone();
                    let peer_platform = ack.follower_platform.clone();
                    let my_head_cursor = self.runtime.head_cursor();
                    let (changed, stepped_down) = self
                        .runtime
                        .leadership()
                        .record_peer_heartbeat_ack_with_cursor(&addr, ack, my_head_cursor);
                    self.ensure_remote_peer_workers_registered(
                        &peer_id_str,
                        &peer_label,
                        &addr,
                        &peer_harnesses,
                        Some(&peer_platform),
                    )
                    .await;
                    if let Some(peer) = changed {
                        let reconnected_online = peer.online;
                        let reconnected_id = peer.node_id.to_string();
                        let _ = self
                            .runtime
                            .emit_event(DaemonEvent::PeerStatusChanged { peer });
                        any_peer_status_changed = true;
                        if reconnected_online {
                            let rt_clone = self.runtime.clone();
                            tokio::spawn(async move {
                                rt_clone
                                    .check_reconnected_peer_workspace_conflicts(&reconnected_id)
                                    .await;
                            });
                        }
                    }
                    if stepped_down {
                        any_stepped_down = true;
                    }
                }
                None => {
                    let missed = {
                        let mut map = self.missed_heartbeats.lock().await;
                        let count = map.entry(addr.clone()).or_insert(0);
                        *count += 1;
                        *count
                    };
                    if missed >= 2
                        && let Some(offline_peer) =
                            self.runtime.leadership().mark_peer_addr_offline(&addr)
                    {
                        self.runtime
                            .workers()
                            .set_worker_host_online(
                                &WorkerId::new(offline_peer.node_id.as_str()),
                                false,
                            )
                            .await;
                        let _ = self
                            .runtime
                            .emit_event(DaemonEvent::PeerStatusChanged { peer: offline_peer });
                        any_peer_status_changed = true;
                    }
                }
            }
        }

        // ANV-07: Enforce continuing quorum lease authority based on heartbeat acks in current term.
        let lease_duration = (self.heartbeat_interval * 4)
            .max(self.election_timeout)
            .max(Duration::from_millis(800));
        let (quorum_stepped_down, health_changed) = self
            .runtime
            .leadership()
            .record_leader_heartbeat_round(acks_in_term, lease_duration);
        if quorum_stepped_down {
            any_stepped_down = true;
        } else if health_changed && !any_stepped_down {
            self.runtime.emit_cluster_quorum_changed();
        }

        if any_stepped_down {
            // AA-003: Always suspend conflicting execution on EVERY step-down path (higher term OR quorum loss).
            self.runtime.suspend_conflicting_execution().await;
            self.runtime.notify_leadership_changed().await;
        } else if any_peer_status_changed {
            self.runtime.refresh_workspace_host_statuses().await;
        }
    }

    /// Idempotently register [`RemotePeerWorkerAdapter`] proxies in our local `WorkerRegistry`
    /// for every harness advertised by an online peer host, backed by one shared reconnecting
    /// `/v1/peer/worker/ws` event relay so remote tool calls and `agent_settled` checkpoints
    /// flow straight into our Project Manager AI & Studio UI.
    pub async fn ensure_remote_peer_workers_registered(
        &self,
        peer_node_id: &str,
        peer_label: &str,
        peer_addr: &str,
        advertised_harnesses: &[String],
        platform: Option<&NodePlatform>,
    ) {
        if peer_node_id.trim().is_empty()
            || peer_node_id == self.runtime.identity().node_id.as_str()
        {
            return;
        }
        let wid = WorkerId::new(peer_node_id);
        let workers = self.runtime.workers();

        let mut harnesses: Vec<HarnessKind> = advertised_harnesses
            .iter()
            .filter_map(|h| HarnessKind::parse_loose(h))
            .collect();
        if harnesses.is_empty() {
            harnesses = vec![
                HarnessKind::Pi,
                HarnessKind::Codex,
                HarnessKind::Claude,
                HarnessKind::Agy,
                HarnessKind::Master,
            ];
        } else if !harnesses.contains(&HarnessKind::Master) {
            harnesses.push(HarnessKind::Master);
        }

        let mut relays = self.remote_worker_relays.lock().await;
        if relays
            .get(peer_node_id)
            .is_some_and(|relay| relay.peer_addr != peer_addr)
        {
            if let Some(old) = relays.remove(peer_node_id) {
                old.abort();
            }
            workers.unregister_remote_host(&wid).await;
        }
        let mut registered_any = false;
        for kind in harnesses {
            if workers.has_adapter(&wid, kind).await {
                continue;
            }
            let relay_if_primary = {
                if relays.contains_key(peer_node_id) {
                    None
                } else {
                    let relay = PeerWorkerEventRelay::spawn(
                        wid.clone(),
                        peer_addr.to_string(),
                        self.cluster_token.clone(),
                    );
                    relays.insert(peer_node_id.to_string(), Arc::clone(&relay));
                    Some(relay)
                }
            };
            let adapter = Arc::new(RemotePeerWorkerAdapter::new_with_fencing(
                wid.clone(),
                kind,
                peer_addr.to_string(),
                self.cluster_token.clone(),
                relay_if_primary,
                Some(self.runtime.leadership().clone()),
                Some(self.runtime.identity().node_id.to_string()),
            ));
            workers.register_remote(adapter).await;
            registered_any = true;
        }

        let clean_label = peer_label.trim();
        let display_label = if !clean_label.is_empty() && !clean_label.eq_ignore_ascii_case("local")
        {
            clean_label.to_string()
        } else {
            peer_node_id.to_string()
        };
        let (os, environment, arch, capabilities) = match platform {
            Some(p) => {
                let mut caps = p.capabilities.clone();
                if p.is_sandbox() && !caps.iter().any(|c| c.eq_ignore_ascii_case("sandbox")) {
                    caps.push("sandbox".to_string());
                }
                (
                    p.os.clone(),
                    p.environment.clone(),
                    p.arch.clone(),
                    caps,
                )
            }
            None => (String::new(), String::new(), String::new(), Vec::new()),
        };
        workers
            .register_worker_host_with_platform(
                wid.clone(),
                display_label,
                false,
                true,
                os,
                environment,
                arch,
                capabilities,
            )
            .await;
        if registered_any
            && !clean_label.is_empty()
            && !clean_label.eq_ignore_ascii_case("local")
            && clean_label != peer_node_id
        {
            workers.alias_worker(&wid, &WorkerId::new(clean_label)).await;
        }
    }

    async fn run_election_round(&self, peers: &[String]) {
        // If we previously followed a leader that stopped heartbeating, mark that node offline now.
        if let Some(prev_leader) = self.runtime.leadership().leader_id()
            && prev_leader != self.runtime.identity().node_id
        {
            self.runtime
                .workers()
                .set_worker_host_online(&WorkerId::new(prev_leader.as_str()), false)
                .await;
            if let Some(offline) = self.runtime.leadership().mark_node_offline(&prev_leader) {
            let _ = self
                .runtime
                .emit_event(DaemonEvent::PeerStatusChanged { peer: offline });
            }
        }

        let vote_req = self
            .runtime
            .leadership()
            .begin_election(self.runtime.head_cursor());
        let vote_req = match vote_req {
            Ok(req) => req,
            Err(err) => {
                warn!(%err,"failed to persist election");
                return;
            }
        };
        let election_term = vote_req.term;
        debug!(
            node = %self.runtime.identity().node_id,
            term = election_term,
            "starting peer leader election"
        );

        let mut futs = Vec::with_capacity(peers.len());
        for addr in peers {
            let http = self.http.clone();
            let tok = self.cluster_token.clone();
            let req_body = vote_req.clone();
            let addr_owned = addr.clone();
            futs.push(tokio::spawn(async move {
                let url = format!("{}/v1/peer/vote", addr_owned.trim_end_matches('/'));
                let mut req = http
                    .post(&url)
                    .timeout(Duration::from_secs(2))
                    .json(&req_body);
                if let Some(t) = tok {
                    req = req.header(CLUSTER_TOKEN_HEADER, t);
                }
                match req.send().await {
                    Ok(r) if r.status().is_success() => {
                        r.json::<PeerVoteResponse>().await.ok().map(|v| (addr_owned, v))
                    }
                    _ => None,
                }
            }));
        }

        let mut votes_granted: usize = 1; // self vote
        let mut reachable_peers: usize = 0;
        let mut highest_seen_term = election_term;
        let mut discovered_active_leader: Option<(String, PeerVoteResponse)> = None;

        for f in futs {
            if let Ok(Some((addr_used, vresp))) = f.await {
                self.remember_reachable_peer_addr(vresp.voter_id.as_str(), &addr_used)
                    .await;
                self.runtime.leadership().bind_peer_addr_alias(
                    &addr_used,
                    vresp.voter_id.clone(),
                    None,
                );
                if vresp.voter_non_voting {
                    self.runtime.leadership().mark_peer_non_voting(
                        vresp.voter_id,
                        vresp.voter_label,
                        &addr_used,
                    );
                    continue;
                }
                reachable_peers += 1;
                if vresp.term > highest_seen_term {
                    highest_seen_term = vresp.term;
                }
                if vresp.vote_granted && vresp.term == election_term {
                    votes_granted += 1;
                } else if !vresp.vote_granted
                    && vresp.term >= election_term
                    && vresp.current_leader_id.is_some()
                    && discovered_active_leader
                        .as_ref()
                        .is_none_or(|(_, prev)| vresp.term >= prev.term)
                {
                    discovered_active_leader = Some((addr_used, vresp));
                }
            }
        }

        let lease_duration = (self.heartbeat_interval * 4)
            .max(self.election_timeout)
            .max(Duration::from_millis(800));
        // ANV-27 / H2: Arm refcounted RAII takeover reconciliation barrier BEFORE flipping role to
        // Leader so zero autonomous dispatches or mutating client writes can slip in before lease
        // ownership is reconciled across surviving peers (automatically released on Drop/panic).
        let takeover_guard = self.runtime.leadership().enter_takeover_reconciliation();
        if let Some(won_term) = self.runtime.leadership().complete_election_with_lease(
            election_term,
            votes_granted,
            reachable_peers,
            highest_seen_term,
            lease_duration,
        ) {
            debug!(
                node = %self.runtime.identity().node_id,
                term = won_term,
                votes = votes_granted,
                reachable = reachable_peers,
                "elected cluster leader"
            );
            self.snapshot_synced.store(true, Ordering::SeqCst);
            self.runtime.notify_leadership_changed().await;
            drop(takeover_guard);
            self.runtime.emit_cluster_quorum_changed();
            self.broadcast_heartbeats(peers).await;
            self.runtime.run_post_takeover_recovery().await;
        } else {
            drop(takeover_guard);
            if let Some((addr_used, vresp)) = discovered_active_leader
                && self
                    .runtime
                    .leadership()
                    .adopt_discovered_leader_from_vote(&vresp, &addr_used)
            {
                self.runtime.notify_leadership_changed().await;
            }
            self.runtime.emit_cluster_quorum_changed();
        }
    }

    /// Before shutting down a Leader daemon, give online voting followers a bounded window
    /// (up to `max_wait`) to replicate any final teardown events up to `head_cursor.seq` so
    /// graceful restarts and rolling refreshes never strand un-replicated tail events.
    pub async fn flush_followers_before_shutdown(&self, max_wait: Duration) {
        if !self.runtime.leadership().is_leader() || max_wait.is_zero() {
            return;
        }
        let target_seq = self.runtime.head_cursor().seq;
        if target_seq == 0 {
            return;
        }
        let all_peers = self.runtime.leadership().configured_peer_addrs();
        if all_peers.is_empty() {
            return;
        }
        if self
            .runtime
            .leadership()
            .lagging_online_voting_peer_addrs(target_seq)
            .is_empty()
        {
            return;
        }

        let deadline = std::time::Instant::now() + max_wait;
        let mut last_hb = std::time::Instant::now()
            .checked_sub(Duration::from_secs(1))
            .unwrap_or_else(std::time::Instant::now);

        while std::time::Instant::now() < deadline {
            let lagging = self
                .runtime
                .leadership()
                .lagging_online_voting_peer_addrs(target_seq);
            if lagging.is_empty() {
                debug!(
                    seq = target_seq,
                    "all online followers caught up before leader shutdown"
                );
                return;
            }
            if last_hb.elapsed() >= Duration::from_millis(250) {
                last_hb = std::time::Instant::now();
                self.broadcast_heartbeats(&lagging).await;
                if self
                    .runtime
                    .leadership()
                    .lagging_online_voting_peer_addrs(target_seq)
                    .is_empty()
                {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    pub async fn replicate_once_from_leader(&self, leader_addr: &str) -> Result<usize, String> {
        self.replicate_inner(leader_addr, false).await
    }

    async fn replicate_inner(&self, leader_addr: &str, adopt: bool) -> Result<usize, String> {
        // C3: Serialize all snapshot and incremental replication runs so concurrent callers
        // (periodic loop, ReconcileCluster, post-forward catch-up) cannot interleave out of order
        // or race on `force_full_snapshot_replace`.
        let _rep_guard = self.replication_lock.lock().await;
        if adopt {
            if self.runtime.leadership().is_leader()
                || self.runtime.leadership().leader_addr().as_deref() != Some(leader_addr)
            {
                return Err("leadership changed during reconciliation".into());
            }
        } else if self.runtime.leadership().is_leader()
            || self.runtime.leadership().pending_reconciliation().is_some()
        {
            return Ok(0);
        }
        let leader_id = self
            .runtime
            .leadership()
            .leader_id()
            .map(|id| id.to_string());
        let mut base = self
            .resolve_reachable_peer_addr(leader_id.as_deref(), leader_addr)
            .await;
        let head = self.runtime.head_cursor();
        let local_epoch = self.runtime.state_epoch();
        let force_replace = adopt || self.force_full_snapshot_replace.load(Ordering::SeqCst);

        // AA-007: Even on restart (`!snapshot_synced`) when local log is non-empty (`head.seq > 0`)
        // and no explicit reconciliation was forced, check term divergence first so diverged
        // durable user/domain mutations are NEVER silently merged or discarded.
        // If the ONLY diverged tail events on the returning node are ephemeral operational/lifecycle
        // events (e.g. `LeadershipChanged`, `ClusterQuorumChanged`, `WorkspaceHostStatusChanged`),
        // cleanly force-adopt the new Leader's authoritative snapshot instead of false-freezing!
        if !self.snapshot_synced.load(Ordering::SeqCst) && head.seq > 0 && !force_replace {
            let probe = |url: String| async move {
                let mut req = self.http.get(format!("{url}/v1/peer/events?after_seq={}&after_seq_term={}&limit=1&state_epoch={}",head.seq,head.term,local_epoch)).timeout(Duration::from_secs(5));
                if let Some(tok) = &self.cluster_token {
                    req = req.header(CLUSTER_TOKEN_HEADER, tok);
                }
                req.send()
                    .await?
                    .error_for_status()?
                    .json::<PeerEventsResponse>()
                    .await
            };
            let batch = match probe(base.clone()).await {
                Ok(batch) => batch,
                Err(e) => {
                    base = self
                        .discover_fallback_peer_addr(leader_id.as_deref(), &base)
                        .await
                        .ok_or_else(|| format!("divergence probe: {e}"))?;
                    probe(base.clone())
                        .await
                        .map_err(|e| format!("fallback divergence probe: {e}"))?
                }
            };
            if batch.term < self.runtime.leadership().current_term() || batch.term < head.term {
                return Err("stale divergence probe".into());
            }
            if batch.state_epoch == local_epoch
                && batch.term >= self.runtime.leadership().current_term()
                && batch.term >= head.term
                && (batch.term_diverged || head.seq > batch.head_cursor.seq)
            {
                let safe_ephemeral_only = self
                    .can_safely_auto_adopt_ephemeral_tail(&base, head, local_epoch, &batch)
                    .await;
                if safe_ephemeral_only {
                    self.force_full_snapshot_replace.store(true, Ordering::SeqCst);
                } else {
                    if batch.leader_id == self.runtime.identity().node_id
                        || self.runtime.leadership().is_leader()
                    {
                        return Ok(0);
                    }
                    let reason = if batch.term_diverged {
                        format!(
                            "Log term diverged on reconnect at seq {} (local term {}, leader '{}' term {}); explicit reconciliation required",
                            head.seq,
                            head.term,
                            batch.leader_id,
                            batch.term_at_after_seq.unwrap_or(batch.term)
                        )
                    } else {
                        format!(
                            "Local log on reconnect (seq {}, term {}) is ahead of leader '{}' (seq {}, term {}) in epoch {}; explicit reconciliation required",
                            head.seq, head.term, batch.leader_id, batch.head_cursor.seq, batch.term, local_epoch
                        )
                    };
                    self.runtime
                        .flag_partition_divergence(
                            head.term,
                            head.seq,
                            batch.leader_id,
                            batch.term,
                            batch.head_cursor.seq,
                            reason,
                        )
                        .await
                        .map_err(|e| e.to_string())?;
                    return Ok(0);
                }
            }
        }

        // First join or empty local log: pull a full portable snapshot to hydrate projects, KB, messages, and events.
        if adopt || !self.snapshot_synced.load(Ordering::SeqCst) || head.seq == 0 {
            let fetch_snap = |target_base: &str| {
                let snap_url = format!("{target_base}/v1/peer/snapshot");
                let mut req = self
                    .http
                    .get(&snap_url)
                    .header(reqwest::header::ACCEPT_ENCODING, "gzip")
                    .timeout(Duration::from_secs(120));
                if let Some(tok) = &self.cluster_token {
                    req = req.header(CLUSTER_TOKEN_HEADER, tok);
                }
                req.send()
            };
            let snap_res = match fetch_snap(&base).await {
                Ok(r) => Ok(r),
                Err(err) => {
                    if let Some(fallback) = self
                        .discover_fallback_peer_addr(leader_id.as_deref(), &base)
                        .await
                    {
                        base = fallback;
                        fetch_snap(&base).await
                    } else {
                        Err(err)
                    }
                }
            };
            match snap_res {
                Ok(r) if r.status().is_success() => {
                    let is_gzip = r
                        .headers()
                        .get(reqwest::header::CONTENT_ENCODING)
                        .and_then(|v| v.to_str().ok())
                        .is_some_and(|v| v.to_ascii_lowercase().contains("gzip"));
                    let raw_bytes = r.bytes().await.map_err(|e| e.to_string())?;
                    let snap: PeerRuntimeSnapshot = tokio::task::spawn_blocking(move || {
                        if is_gzip && raw_bytes.starts_with(&[0x1f, 0x8b]) {
                            let dec = flate2::read::GzDecoder::new(raw_bytes.as_ref());
                            serde_json::from_reader(std::io::BufReader::with_capacity(
                                128 * 1024,
                                dec,
                            ))
                            .map_err(|e| format!("decode gzip snapshot: {e}"))
                        } else {
                            serde_json::from_slice(&raw_bytes)
                                .map_err(|e| format!("decode snapshot: {e}"))
                        }
                    })
                    .await
                    .map_err(|e| format!("snapshot decode task failed: {e}"))??;
                    let count = snap.events.len();
                    // C3: Re-check leadership & term BEFORE consuming `force_full_snapshot_replace`
                    // or applying snapshot so an in-flight pull can never overwrite a newly elected
                    // Leader's commits.
                    if self.runtime.leadership().is_leader()
                        || leader_id
                            .as_deref()
                            .is_some_and(|id| snap.origin_node.as_str() != id)
                        || snap.term < self.runtime.leadership().current_term()
                    {
                        return Err("leadership changed before snapshot adoption".into());
                    }
                    let do_force = self
                        .force_full_snapshot_replace
                        .swap(false, Ordering::SeqCst)
                        || adopt;
                    if let Err(err) = self
                        .runtime
                        .apply_snapshot_with_options(snap, do_force)
                        .await
                    {
                        if do_force && !adopt && !self.runtime.leadership().is_leader() {
                            self.force_full_snapshot_replace
                                .store(true, Ordering::SeqCst);
                        }
                        return Err(err.to_string());
                    }
                    self.snapshot_synced.store(true, Ordering::SeqCst);
                    return Ok(count);
                }
                Ok(r) => {
                    return Err(format!("leader snapshot pull failed: {}", r.status()));
                }
                Err(err) => return Err(err.to_string()),
            }
        }

        // Incremental `(term, seq)` tail replication with split-brain term-divergence detection (`ANV-07`)
        // and multi-page catch-up draining (`AA-007`).
        let mut total_applied = 0usize;
        for _page in 0..64 {
            let cur_head = self.runtime.head_cursor();
            let cur_epoch = self.runtime.state_epoch();
            let fetch_events = |target_base: &str| {
                let events_url = format!(
                    "{target_base}/v1/peer/events?after_seq={}&after_seq_term={}&limit=500&state_epoch={}",
                    cur_head.seq, cur_head.term, cur_epoch
                );
                let mut req = self.http.get(&events_url).timeout(Duration::from_secs(5));
                if let Some(tok) = &self.cluster_token {
                    req = req.header(CLUSTER_TOKEN_HEADER, tok);
                }
                req.send()
            };
            let resp = match fetch_events(&base).await {
                Ok(r) => r,
                Err(err) => {
                    if let Some(fallback) = self
                        .discover_fallback_peer_addr(leader_id.as_deref(), &base)
                        .await
                    {
                        base = fallback;
                        fetch_events(&base).await.map_err(|e| e.to_string())?
                    } else {
                        return Err(err.to_string());
                    }
                }
            };
            if !resp.status().is_success() {
                return Err(format!("HTTP {}", resp.status()));
            }
            let batch: PeerEventsResponse = resp.json().await.map_err(|e| e.to_string())?;

            // M3: Ignore stale responses from an older-term leader instead of false-freezing!
            let local_term = self.runtime.leadership().current_term();
            if batch.term < local_term || batch.term < cur_head.term {
                return Ok(total_applied);
            }

            // ANV-07: Detect split-brain divergence (either same-epoch term mismatch at `head.seq`, OR
            // local log ahead of leader in same epoch) and surface explicit reconciliation instead of
            // silently discarding or corrupting local history!
            let diverged_same_epoch = batch.state_epoch == cur_epoch
                && cur_head.seq > 0
                && (batch.term_diverged || cur_head.seq > batch.head_cursor.seq);
            if diverged_same_epoch {
                if batch.leader_id == self.runtime.identity().node_id
                    || self.runtime.leadership().is_leader()
                {
                    return Ok(total_applied);
                }
                // M3: Before freezing a running follower in `Reconciling`, verify whether the
                // diverged local tail contains strictly ephemeral non-mutating events from an
                // older term — if proven safe, auto-adopt the new Leader's authoritative snapshot.
                if self
                    .can_safely_auto_adopt_ephemeral_tail(&base, cur_head, cur_epoch, &batch)
                    .await
                {
                    self.force_full_snapshot_replace.store(true, Ordering::SeqCst);
                    self.snapshot_synced.store(false, Ordering::SeqCst);
                    return Ok(total_applied);
                }
                let reason = if batch.term_diverged {
                    format!(
                        "Log term diverged at seq {} (local term {}, leader '{}' term {}); explicit reconciliation required",
                        cur_head.seq,
                        cur_head.term,
                        batch.leader_id,
                        batch.term_at_after_seq.unwrap_or(batch.term)
                    )
                } else {
                    format!(
                        "Local log (seq {}, term {}) is ahead of leader '{}' (seq {}, term {}) in epoch {}; explicit reconciliation required",
                        cur_head.seq, cur_head.term, batch.leader_id, batch.head_cursor.seq, batch.term, cur_epoch
                    )
                };
                self.runtime
                    .flag_partition_divergence(
                        cur_head.term,
                        cur_head.seq,
                        batch.leader_id,
                        batch.term,
                        batch.head_cursor.seq,
                        reason,
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                return Ok(total_applied);
            }

            if batch.snapshot_required || batch.state_epoch != cur_epoch {
                self.snapshot_synced.store(false, Ordering::SeqCst);
                return Ok(total_applied);
            }
            let has_more = batch.has_more;
            let mut page_applied = 0usize;
            for env in batch.events {
                if self.runtime.leadership().is_leader()
                    || batch.term < self.runtime.leadership().current_term()
                {
                    return Ok(total_applied);
                }
                match self.runtime.apply_replicated_event(env).await {
                    Ok(true) => page_applied += 1,
                    Ok(false) => {}
                    Err(_) if self.runtime.leadership().is_leader() => {
                        return Ok(total_applied);
                    }
                    Err(err) => return Err(err.to_string()),
                }
            }
            total_applied += page_applied;
            self.runtime
                .apply_replicated_chat_activities(batch.chat_activities);
            if !has_more || page_applied == 0 {
                break;
            }
        }
        Ok(total_applied)
    }

    pub fn invalidate_snapshot_sync(&self) {
        self.snapshot_synced.store(false, Ordering::SeqCst);
    }

    pub async fn clear_missed_heartbeats(&self, peer_addr: &str) {
        let norm = peer_addr.trim().trim_end_matches('/').to_string();
        let mut map = self.missed_heartbeats.lock().await;
        map.remove(peer_addr);
        map.remove(&norm);
    }

    /// Fail-closed check proving whether a diverged local tail on reconnect contains strictly
    /// ephemeral operational events (zero durable state mutations) in a single older term whose
    /// immediately preceding sequence matches the Leader's exact `(seq, term)` prefix.
    ///
    /// Returns `true` ONLY when every check succeeds unambiguously; any SQLite error, network
    /// failure, pruned anchor, multi-term divergence, or durable mutation returns `false` so
    /// explicit reconciliation is surfaced instead of silently overwriting local history.
    async fn can_safely_auto_adopt_ephemeral_tail(
        &self,
        leader_base: &str,
        head: anvil_protocol::EventCursor,
        local_epoch: u64,
        batch: &PeerEventsResponse,
    ) -> bool {
        if head.term >= batch.term || head.seq == 0 {
            return false;
        }
        let store = self.runtime.store();
        let Ok(Some(term_start)) = store.min_seq_for_term(head.term) else {
            return false;
        };
        let check_start_seq = term_start.min(batch.head_cursor.seq.saturating_add(1)).max(1);
        let anchor_seq = check_start_seq.saturating_sub(1);

        // If there is a non-empty prefix before `check_start_seq`, prove the Leader agrees on the
        // exact `(anchor_seq, anchor_term)` so multi-term divergence is NEVER silently wiped.
        if anchor_seq > 0 {
            let Ok(Some(anchor_term)) = store.event_term_at_seq(anchor_seq) else {
                return false;
            };
            let anchor_url = format!(
                "{leader_base}/v1/peer/events?after_seq={anchor_seq}&after_seq_term={anchor_term}&limit=1&state_epoch={local_epoch}"
            );
            let mut req = self.http.get(&anchor_url).timeout(Duration::from_secs(5));
            if let Some(tok) = &self.cluster_token {
                req = req.header(CLUSTER_TOKEN_HEADER, tok);
            }
            let Ok(resp) = req.send().await else {
                return false;
            };
            if !resp.status().is_success() {
                return false;
            }
            let Ok(anchor_batch) = resp.json::<PeerEventsResponse>().await else {
                return false;
            };
            if anchor_batch.state_epoch != local_epoch
                || anchor_batch.term_diverged
                || anchor_batch.term_at_after_seq != Some(anchor_term)
                || anchor_seq > anchor_batch.head_cursor.seq
            {
                return false;
            }
        }

        // Unbounded fail-closed scan of EVERY local event from `check_start_seq` through `head.seq`.
        match store.has_durable_state_mutation_from_seq(check_start_seq) {
            Ok(false) => true,
            Ok(true) | Err(_) => false,
        }
    }

    async fn send_single_heartbeat(&self, addr: &str) -> Result<PeerHeartbeatResponse, String> {
        let head = self.runtime.head_cursor();
        let mesh_provider = Some(self.runtime.mesh().provider_kind());
        let state_epoch = self.runtime.state_epoch();
        let hb_req = self
            .runtime
            .leadership()
            .build_heartbeat_request(head, mesh_provider, state_epoch)
            .ok_or_else(|| "this node is not currently the cluster leader".to_string())?;
        let url = format!("{}/v1/peer/heartbeat", addr.trim_end_matches('/'));
        let mut req = self
            .http
            .post(&url)
            .timeout(Duration::from_secs(3))
            .json(&hb_req);
        if let Some(ref tok) = self.cluster_token {
            req = req.header(CLUSTER_TOKEN_HEADER, tok);
        }
        let resp = req.send().await.map_err(|e| e.to_string())?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Err("401 Unauthorized — cluster token mismatch with peer".to_string());
        }
        if !resp.status().is_success() {
            return Err(format!("peer heartbeat returned HTTP {}", resp.status()));
        }
        resp.json::<PeerHeartbeatResponse>()
            .await
            .map_err(|e| format!("invalid peer heartbeat response: {e}"))
    }
}

#[async_trait]
impl PeerOpsPort for PeerMeshManager {
    async fn adopt_leader_snapshot(&self) -> Result<(), String> {
        let addr = self
            .runtime
            .leadership()
            .leader_addr()
            .ok_or("no leader address")?;
        self.replicate_inner(&addr, true).await.map(|_| ())
    }

    async fn probe_peer(&self, target: &str) -> PeerProbeReport {
        let cluster = self.runtime.cluster_status().await;
        let matched = cluster.peers.iter().find(|p| {
            p.label.eq_ignore_ascii_case(target)
                || p.node_id.as_str().eq_ignore_ascii_case(target)
                || p.advertise_addr.trim_end_matches('/') == target.trim().trim_end_matches('/')
        });
        let resolved_url = matched
            .map(|p| p.advertise_addr.clone())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                normalize_peer_endpoint(target, self.runtime.default_peer_port())
            });

        let Some(url) = resolved_url.clone() else {
            return PeerProbeReport {
                target: target.to_string(),
                resolved_url: None,
                reachable: false,
                is_anvil_daemon: false,
                latency_ms: None,
                remote_node_id: None,
                remote_label: None,
                remote_role: None,
                remote_platform: None,
                cluster_auth_ok: None,
                in_cluster_peers: false,
                cluster_peer_online: false,
                remote_worker_registered: false,
                detail: format!("could not resolve '{target}' to a peer URL or known node"),
            };
        };

        let is_registered_peer = matched.is_some();
        let probe_http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .build()
            .unwrap_or_else(|_| self.http.clone());

        let start = std::time::Instant::now();
        let health_url = format!("{}/v1/health", url.trim_end_matches('/'));
        let mut health_req = probe_http
            .get(&health_url)
            .timeout(Duration::from_secs(3));
        // C3: Attach cluster token ONLY for already-registered cluster peers.
        if is_registered_peer
            && let Some(ref tok) = self.cluster_token
        {
            health_req = health_req.header(CLUSTER_TOKEN_HEADER, tok);
        }
        let health_res = health_req.send().await;

        let (reachable, latency_ms, health_dto, is_minimal_anvil, health_err) = match health_res {
            Ok(resp) if resp.status().is_success() => {
                let lat = start.elapsed().as_millis() as u64;
                match resp.json::<serde_json::Value>().await {
                    Ok(val) => {
                        let service_matches =
                            val.get("service").and_then(|s| s.as_str()) == Some("anvil-agentd");
                        match serde_json::from_value::<DaemonHealthDto>(val) {
                            Ok(dto) => (true, Some(lat), Some(dto), service_matches, None),
                            Err(_) if service_matches => (true, Some(lat), None, true, None),
                            Err(e) => (
                                true,
                                Some(lat),
                                None,
                                false,
                                Some(format!(
                                    "responded HTTP 200 but not valid anvil-agentd health JSON: {e}"
                                )),
                            ),
                        }
                    }
                    Err(e) => (
                        true,
                        Some(lat),
                        None,
                        false,
                        Some(format!(
                            "responded HTTP 200 but not valid anvil-agentd health JSON: {e}"
                        )),
                    ),
                }
            }
            Ok(resp) => (
                true,
                Some(start.elapsed().as_millis() as u64),
                None,
                false,
                Some(format!("HTTP {} from {health_url}", resp.status())),
            ),
            Err(err) => (false, None, None, false, Some(err.to_string())),
        };

        let is_anvil = is_minimal_anvil
            || health_dto
                .as_ref()
                .is_some_and(|h| h.service == "anvil-agentd");

        // C3: NEVER send `x-anvil-cluster-token` to unregistered/untrusted endpoints!
        // Only probe authenticated peer RPC on already-registered cluster peers (with redirects disabled).
        let cluster_auth_ok = if is_anvil && is_registered_peer {
            let auth_url = format!("{}/v1/peer/events?after_seq=0&limit=0", url.trim_end_matches('/'));
            let mut req = probe_http.get(&auth_url).timeout(Duration::from_secs(2));
            if let Some(ref tok) = self.cluster_token {
                req = req.header(CLUSTER_TOKEN_HEADER, tok);
            }
            match req.send().await {
                Ok(r) if r.status().is_success() => Some(true),
                Ok(r) if r.status() == reqwest::StatusCode::UNAUTHORIZED => Some(false),
                _ => None,
            }
        } else {
            None
        };

        let remote_node_id = health_dto
            .as_ref()
            .map(|h| h.node.node_id.to_string())
            .or_else(|| matched.map(|p| p.node_id.to_string()));
        let remote_worker_registered = if let Some(ref nid) = remote_node_id {
            self.runtime
                .workers()
                .list_worker_hosts()
                .await
                .iter()
                .any(|w| w.worker_id.as_str() == nid.as_str())
        } else {
            false
        };

        let detail = if !reachable {
            format!(
                "Unreachable at {health_url}: {}",
                health_err.unwrap_or_else(|| "connection failed".into())
            )
        } else if !is_anvil {
            health_err.unwrap_or_else(|| format!("Endpoint at {url} is not running anvil-agentd"))
        } else if cluster_auth_ok == Some(false) {
            format!(
                "Reached anvil-agentd at {url}, but peer RPC returned 401 Unauthorized — check that ANVIL_CLUSTER_TOKEN matches on both hosts."
            )
        } else {
            let lbl = health_dto
                .as_ref()
                .map(|h| h.node.label.as_str())
                .unwrap_or("peer");
            format!(
                "Healthy anvil-agentd '{lbl}' at {url} ({}ms, cluster_auth_ok={:?}, in_cluster={}, worker_registered={remote_worker_registered}).",
                latency_ms.unwrap_or(0),
                cluster_auth_ok,
                matched.is_some()
            )
        };

        PeerProbeReport {
            target: target.to_string(),
            resolved_url: Some(url),
            reachable,
            is_anvil_daemon: is_anvil,
            latency_ms,
            remote_node_id,
            remote_label: health_dto
                .as_ref()
                .map(|h| h.node.label.clone())
                .or_else(|| matched.map(|p| p.label.clone())),
            remote_role: health_dto
                .as_ref()
                .map(|h| h.role.as_str().to_string())
                .or_else(|| matched.map(|p| p.role.clone())),
            remote_platform: health_dto
                .as_ref()
                .map(|h| h.platform.clone())
                .or_else(|| matched.map(|p| p.platform.clone())),
            cluster_auth_ok,
            in_cluster_peers: matched.is_some(),
            cluster_peer_online: matched.is_some_and(|p| p.online),
            remote_worker_registered,
            detail,
        }
    }

    async fn discover_and_probe_mesh(&self) -> Vec<MeshDiscoveryProbe> {
        let cluster = self.runtime.cluster_status().await;
        let candidates = self.runtime.discover_mesh_peers().await;
        let mut futs = Vec::with_capacity(candidates.len());
        for peer in candidates {
            let http = self.http.clone();
            let already_connected = cluster.peers.iter().any(|cp| {
                cp.advertise_addr.trim_end_matches('/')
                    == peer.endpoint_url.trim_end_matches('/')
            });
            let cluster_token = if already_connected {
                self.cluster_token.clone()
            } else {
                None
            };
            futs.push(tokio::spawn(async move {
                let mut anvil_reachable = false;
                let mut remote_node_id = None;
                let mut remote_label = None;
                let mut remote_platform = None;
                if peer.online {
                    let health_url =
                        format!("{}/v1/health", peer.endpoint_url.trim_end_matches('/'));
                    let mut req = http.get(&health_url).timeout(Duration::from_secs(2));
                    if let Some(ref tok) = cluster_token {
                        req = req.header(CLUSTER_TOKEN_HEADER, tok);
                    }
                    if let Ok(resp) = req.send().await
                        && resp.status().is_success()
                        && let Ok(val) = resp.json::<serde_json::Value>().await
                        && val.get("service").and_then(|s| s.as_str()) == Some("anvil-agentd")
                    {
                        anvil_reachable = true;
                        if let Ok(dto) = serde_json::from_value::<DaemonHealthDto>(val) {
                            remote_node_id = Some(dto.node.node_id.to_string());
                            remote_label = Some(dto.node.label);
                            remote_platform = Some(dto.platform);
                        }
                    }
                }
                MeshDiscoveryProbe {
                    provider: peer.provider.to_string(),
                    label: peer.label,
                    ip: peer.ip,
                    dns_name: peer.dns_name,
                    mesh_online: peer.online,
                    endpoint_url: peer.endpoint_url,
                    anvil_reachable,
                    remote_node_id,
                    remote_label,
                    remote_platform,
                    already_connected,
                }
            }));
        }
        let mut out = Vec::new();
        for f in futs {
            if let Ok(item) = f.await {
                out.push(item);
            }
        }
        out
    }

    async fn connect_peer(&self, addr: &str) -> PeerConnectResult {
        let Some(normalized) = normalize_peer_endpoint(addr, self.runtime.default_peer_port())
        else {
            return PeerConnectResult {
                normalized_url: String::new(),
                added_to_cluster: false,
                persisted: false,
                reachable: false,
                heartbeat_ok: false,
                remote_worker_registered: false,
                peer_node_id: None,
                peer_label: None,
                peer_platform: None,
                detail: "invalid empty peer address".to_string(),
            };
        };

        let probe = self.probe_peer(&normalized).await;
        self.runtime
            .leadership()
            .merge_discovered_peer_addrs(vec![normalized.clone()]);
        let persisted = self.runtime.persist_connected_peer(&normalized);

        let mut heartbeat_ok = false;
        let mut remote_worker_registered = probe.remote_worker_registered;
        let mut peer_node_id = probe.remote_node_id.clone();
        let mut peer_label = probe.remote_label.clone();
        let mut peer_platform = probe.remote_platform.clone();
        let mut hb_err: Option<String> = None;

        if self.runtime.leadership().is_leader() && probe.is_anvil_daemon {
            match self.send_single_heartbeat(&normalized).await {
                Ok(mut ack) => {
                    self.updater.reconcile_heartbeat(&mut ack);
                    heartbeat_ok = true;
                    let pid_str = ack.follower_id.to_string();
                    self.remember_reachable_peer_addr(&pid_str, &normalized)
                        .await;
                    self.runtime.record_persisted_peer_endpoint(
                        &pid_str,
                        &ack.follower_label,
                        &normalized,
                        ack.follower_platform.is_worker_only(),
                        ack.follower_platform.is_sandbox(),
                    );
                    let plabel = ack.follower_label.clone();
                    let pharnesses = ack.follower_harnesses.clone();
                    let pplat = ack.follower_platform.clone();
                    peer_node_id = Some(pid_str.clone());
                    peer_label = Some(plabel.clone());
                    peer_platform = Some(pplat.clone());
                    let my_head_cursor = self.runtime.head_cursor();
                    let (changed, stepped_down) = self
                        .runtime
                        .leadership()
                        .record_peer_heartbeat_ack_with_cursor(&normalized, ack, my_head_cursor);
                    self.ensure_remote_peer_workers_registered(
                        &pid_str,
                        &plabel,
                        &normalized,
                        &pharnesses,
                        Some(&pplat),
                    )
                    .await;
                    remote_worker_registered = true;
                    if let Some(peer) = changed {
                        let _ = self
                            .runtime
                            .emit_event(DaemonEvent::PeerStatusChanged { peer });
                    }
                    if stepped_down {
                        // H15: Always suspend conflicting execution on `connect_peer` step-down!
                        self.runtime.suspend_conflicting_execution().await;
                        self.runtime.notify_leadership_changed().await;
                    } else {
                        self.runtime.refresh_workspace_host_statuses().await;
                    }
                }
                Err(err) => {
                    hb_err = Some(err);
                }
            }
        }

        let detail = if heartbeat_ok {
            format!(
                "Connected peer '{}' ({normalized}) and registered its remote worker adapters — now visible in Chat.",
                peer_label.as_deref().unwrap_or("peer")
            )
        } else if let Some(err) = hb_err {
            format!(
                "Added peer '{normalized}' to cluster, but immediate heartbeat failed: {err}"
            )
        } else if !probe.reachable {
            format!(
                "Added peer '{normalized}' to cluster (persisted={persisted}), but it is currently unreachable ({}). It will auto-connect as soon as anvil-agentd starts there.",
                probe.detail
            )
        } else {
            format!(
                "Added peer '{normalized}' to cluster (persisted={persisted}). {}",
                probe.detail
            )
        };

        PeerConnectResult {
            normalized_url: normalized,
            added_to_cluster: true,
            persisted,
            reachable: probe.reachable,
            heartbeat_ok,
            remote_worker_registered,
            peer_node_id,
            peer_label,
            peer_platform,
            detail,
        }
    }

    async fn remove_peer(&self, addr_or_node: &str) -> Result<String, String> {
        let cluster = self.runtime.cluster_status().await;
        let matched = cluster.peers.iter().find(|p| {
            p.label.eq_ignore_ascii_case(addr_or_node)
                || p.node_id.as_str().eq_ignore_ascii_case(addr_or_node)
                || p.advertise_addr.trim_end_matches('/')
                    == addr_or_node.trim().trim_end_matches('/')
        });
        let removed = self
            .runtime
            .leadership()
            .remove_peer(addr_or_node)
            .ok_or_else(|| format!("peer '{addr_or_node}' not found in cluster configuration"))?;
        if let Some(peer) = matched {
            self.forget_remote(peer.node_id.as_str(), &peer.advertise_addr)
                .await?;
            let mut offline_peer = peer.clone();
            offline_peer.online = false;
            let _ = self
                .runtime
                .emit_event(DaemonEvent::PeerStatusChanged { peer: offline_peer });
        }
        self.runtime.refresh_workspace_host_statuses().await;
        Ok(removed)
    }

    fn has_cluster_token(&self) -> bool {
        self.cluster_token.is_some()
    }

    async fn stream_ops_code_on_peer(
        &self,
        target_node_id: &str,
        target_node_label: &str,
        request: OpsCodeExecRequest,
        frame_tx: mpsc::UnboundedSender<PeerOpsWsServerFrame>,
        cancel_rx: watch::Receiver<bool>,
    ) -> OpsCodeNodeResult {
        let cluster = self.runtime.cluster_status().await;
        let peer_info = cluster.peers.iter().find(|p| {
            p.node_id.as_str().eq_ignore_ascii_case(target_node_id)
                || p.label.eq_ignore_ascii_case(target_node_label)
        });
        let advertised = peer_info
            .map(|p| p.advertise_addr.clone())
            .unwrap_or_default();
        let mut peer_base = self
            .resolve_reachable_peer_addr(Some(target_node_id), &advertised)
            .await;
        if peer_base.is_empty()
            && let Some(fallback) = self
                .discover_fallback_peer_addr(Some(target_node_id), &advertised)
                .await
        {
            peer_base = fallback;
        }
        if peer_base.is_empty() {
            let res = OpsCodeNodeResult {
                exec_id: request.exec_id,
                node_id: NodeId::new(target_node_id),
                node_label: target_node_label.to_string(),
                language: request.language,
                ok: false,
                exit_code: -1,
                timed_out: false,
                cancelled: false,
                truncated: false,
                duration_ms: 0,
                stdout: String::new(),
                stderr: String::new(),
                error: Some(format!(
                    "no reachable HTTP/WS endpoint resolved for peer '{target_node_label}' ({target_node_id})"
                )),
            };
            let _ = frame_tx.send(PeerOpsWsServerFrame::Finished {
                result: res.clone(),
            });
            return res;
        }

        stream_ops_code_over_peer_ws(
            &peer_base,
            self.cluster_token.as_deref(),
            self.runtime.leadership().current_term(),
            self.runtime.identity().node_id.as_str(),
            target_node_id,
            target_node_label,
            request,
            frame_tx,
            cancel_rx,
        )
        .await
    }

    async fn call_peer_browser_rpc(
        &self,
        target_node_id: &str,
        target_node_label: &str,
        request: PeerBrowserRpcRequest,
    ) -> PeerBrowserRpcResponse {
        let cluster = self.runtime.cluster_status().await;
        let peer_info = cluster.peers.iter().find(|p| {
            p.node_id.as_str().eq_ignore_ascii_case(target_node_id)
                || p.label.eq_ignore_ascii_case(target_node_label)
        });
        let advertised = peer_info
            .map(|p| p.advertise_addr.clone())
            .unwrap_or_default();
        let mut peer_base = self
            .resolve_reachable_peer_addr(Some(target_node_id), &advertised)
            .await;
        if peer_base.is_empty()
            && let Some(fallback) = self
                .discover_fallback_peer_addr(Some(target_node_id), &advertised)
                .await
        {
            peer_base = fallback;
        }
        if peer_base.is_empty() {
            return PeerBrowserRpcResponse::Error {
                message: format!(
                    "no reachable HTTP endpoint resolved for peer '{target_node_label}' ({target_node_id})"
                ),
            };
        }

        let url = format!("{}/v1/peer/browser/rpc", peer_base.trim_end_matches('/'));
        let req = self
            .with_cluster_token(
                self.http
                    .post(&url)
                    .timeout(Duration::from_secs(60))
                    .json(&request),
            )
            .header(
                LEADER_TERM_HEADER,
                self.runtime.leadership().current_term().to_string(),
            )
            .header(LEADER_ID_HEADER, self.runtime.identity().node_id.as_str());
        match req.send().await {
            Ok(resp) => {
                if !resp.status().is_success() {
                    return PeerBrowserRpcResponse::Error {
                        message: format!(
                            "peer '{target_node_label}' returned HTTP {} for /v1/peer/browser/rpc",
                            resp.status()
                        ),
                    };
                }
                match resp.json::<PeerBrowserRpcResponse>().await {
                    Ok(parsed) => parsed,
                    Err(err) => PeerBrowserRpcResponse::Error {
                        message: format!(
                            "invalid JSON from peer '{target_node_label}' /v1/peer/browser/rpc: {err}"
                        ),
                    },
                }
            }
            Err(err) => PeerBrowserRpcResponse::Error {
                message: format!(
                    "failed calling peer '{target_node_label}' /v1/peer/browser/rpc: {err}"
                ),
            },
        }
    }

    async fn inspect_peer_fs_tree(
        &self,
        target_node_id: &str,
        target_node_label: &str,
        request: PeerFsTreeRequest,
    ) -> PeerFsTreeResponse {
        let cluster = self.runtime.cluster_status().await;
        let peer_info = cluster.peers.iter().find(|p| {
            p.node_id.as_str().eq_ignore_ascii_case(target_node_id)
                || p.label.eq_ignore_ascii_case(target_node_label)
        });
        let advertised = peer_info
            .map(|p| p.advertise_addr.clone())
            .unwrap_or_default();
        let mut peer_base = self
            .resolve_reachable_peer_addr(Some(target_node_id), &advertised)
            .await;
        if peer_base.is_empty()
            && let Some(fallback) = self
                .discover_fallback_peer_addr(Some(target_node_id), &advertised)
                .await
        {
            peer_base = fallback;
        }
        if peer_base.is_empty() {
            return PeerFsTreeResponse {
                ok: false,
                resolved_path: request.path.clone(),
                active_workspace_path: request.path,
                entries: Vec::new(),
                worktrees: Vec::new(),
                fingerprint: std::collections::BTreeMap::new(),
                error: Some(format!(
                    "no reachable HTTP endpoint resolved for peer '{target_node_label}' ({target_node_id})"
                )),
            };
        }

        let url = format!("{}/v1/peer/fs/tree", peer_base.trim_end_matches('/'));
        let mut req = self
            .http
            .post(&url)
            .timeout(Duration::from_secs(20))
            .json(&request);
        if let Some(tok) = &self.cluster_token {
            req = req.header(CLUSTER_TOKEN_HEADER, tok);
        }
        match req.send().await {
            Ok(resp) if resp.status().is_success() => match resp.json::<PeerFsTreeResponse>().await {
                Ok(parsed) => parsed,
                Err(err) => PeerFsTreeResponse {
                    ok: false,
                    resolved_path: request.path.clone(),
                    active_workspace_path: request.path,
                    entries: Vec::new(),
                    worktrees: Vec::new(),
                    fingerprint: std::collections::BTreeMap::new(),
                    error: Some(format!(
                        "invalid JSON from peer '{target_node_label}' /v1/peer/fs/tree: {err}"
                    )),
                },
            },
            Ok(resp) => PeerFsTreeResponse {
                ok: false,
                resolved_path: request.path.clone(),
                active_workspace_path: request.path,
                entries: Vec::new(),
                worktrees: Vec::new(),
                fingerprint: std::collections::BTreeMap::new(),
                error: Some(format!(
                    "peer '{target_node_label}' returned HTTP {} for /v1/peer/fs/tree",
                    resp.status()
                )),
            },
            Err(err) => PeerFsTreeResponse {
                ok: false,
                resolved_path: request.path.clone(),
                active_workspace_path: request.path,
                entries: Vec::new(),
                worktrees: Vec::new(),
                fingerprint: std::collections::BTreeMap::new(),
                error: Some(format!("POST {url} failed: {err}")),
            },
        }
    }

    async fn inspect_peer_fs_diff(
        &self,
        target_node_id: &str,
        target_node_label: &str,
        request: PeerFsDiffRequest,
    ) -> PeerFsDiffResponse {
        let cluster = self.runtime.cluster_status().await;
        let peer_info = cluster.peers.iter().find(|p| {
            p.node_id.as_str().eq_ignore_ascii_case(target_node_id)
                || p.label.eq_ignore_ascii_case(target_node_label)
        });
        let advertised = peer_info
            .map(|p| p.advertise_addr.clone())
            .unwrap_or_default();
        let mut peer_base = self
            .resolve_reachable_peer_addr(Some(target_node_id), &advertised)
            .await;
        if peer_base.is_empty()
            && let Some(fallback) = self
                .discover_fallback_peer_addr(Some(target_node_id), &advertised)
                .await
        {
            peer_base = fallback;
        }
        if peer_base.is_empty() {
            return PeerFsDiffResponse {
                ok: false,
                diff: None,
                error: Some(format!(
                    "no reachable HTTP endpoint resolved for peer '{target_node_label}' ({target_node_id})"
                )),
            };
        }

        let url = format!("{}/v1/peer/fs/diff", peer_base.trim_end_matches('/'));
        let mut req = self
            .http
            .post(&url)
            .timeout(Duration::from_secs(20))
            .json(&request);
        if let Some(tok) = &self.cluster_token {
            req = req.header(CLUSTER_TOKEN_HEADER, tok);
        }
        match req.send().await {
            Ok(resp) if resp.status().is_success() => match resp.json::<PeerFsDiffResponse>().await {
                Ok(parsed) => parsed,
                Err(err) => PeerFsDiffResponse {
                    ok: false,
                    diff: None,
                    error: Some(format!(
                        "invalid JSON from peer '{target_node_label}' /v1/peer/fs/diff: {err}"
                    )),
                },
            },
            Ok(resp) => PeerFsDiffResponse {
                ok: false,
                diff: None,
                error: Some(format!(
                    "peer '{target_node_label}' returned HTTP {} for /v1/peer/fs/diff",
                    resp.status()
                )),
            },
            Err(err) => PeerFsDiffResponse {
                ok: false,
                diff: None,
                error: Some(format!("POST {url} failed: {err}")),
            },
        }
    }

    async fn inspect_peer_telemetry(
        &self,
        target_node_id: &str,
        target_node_label: &str,
        request: PeerTelemetryRequest,
    ) -> PeerTelemetryResponse {
        let cluster = self.runtime.cluster_status().await;
        let peer_info = cluster.peers.iter().find(|p| {
            p.node_id.as_str().eq_ignore_ascii_case(target_node_id)
                || p.label.eq_ignore_ascii_case(target_node_label)
        });
        let advertised = peer_info
            .map(|p| p.advertise_addr.clone())
            .unwrap_or_default();
        let mut peer_base = self
            .resolve_reachable_peer_addr(Some(target_node_id), &advertised)
            .await;
        if peer_base.is_empty()
            && let Some(fallback) = self
                .discover_fallback_peer_addr(Some(target_node_id), &advertised)
                .await
        {
            peer_base = fallback;
        }
        if peer_base.is_empty() {
            return PeerTelemetryResponse {
                ok: false,
                active_profile_id: None,
                state_epoch: None,
                resources: None,
                subscriptions: Vec::new(),
                operational_state: None,
                error: Some(format!(
                    "no reachable HTTP endpoint resolved for peer '{target_node_label}' ({target_node_id})"
                )),
            };
        }

        let url = format!("{}/v1/peer/telemetry", peer_base.trim_end_matches('/'));
        let mut req = self
            .http
            .post(&url)
            .timeout(Duration::from_secs(10))
            .json(&request);
        if let Some(tok) = &self.cluster_token {
            req = req.header(CLUSTER_TOKEN_HEADER, tok);
        }
        match req.send().await {
            Ok(resp) if resp.status().is_success() => {
                match resp.json::<PeerTelemetryResponse>().await {
                    Ok(parsed) => parsed,
                    Err(err) => PeerTelemetryResponse {
                        ok: false,
                        active_profile_id: None,
                        state_epoch: None,
                        resources: None,
                        subscriptions: Vec::new(),
                        operational_state: None,
                        error: Some(format!(
                            "invalid JSON from peer '{target_node_label}' /v1/peer/telemetry: {err}"
                        )),
                    },
                }
            }
            Ok(resp) => PeerTelemetryResponse {
                ok: false,
                active_profile_id: None,
                state_epoch: None,
                resources: None,
                subscriptions: Vec::new(),
                operational_state: None,
                error: Some(format!(
                    "peer '{target_node_label}' returned HTTP {} for /v1/peer/telemetry",
                    resp.status()
                )),
            },
            Err(err) => PeerTelemetryResponse {
                ok: false,
                active_profile_id: None,
                state_epoch: None,
                resources: None,
                subscriptions: Vec::new(),
                operational_state: None,
                error: Some(format!("POST {url} failed: {err}")),
            },
        }
    }

    async fn list_peer_running_processes(
        &self,
        target_node_id: &str,
    ) -> std::result::Result<Vec<anvil_workers::ThreadSnapshot>, String> {
        let (_, _, peer_addr) = self
            .resolve_peer_for_worker(&WorkerId::new(target_node_id))
            .await
            .map_err(|e| e.to_string())?;
        let url = format!("{}/v1/peer/worker/rpc", peer_addr.trim_end_matches('/'));
        let mut req = self
            .http
            .post(&url)
            .timeout(Duration::from_secs(6))
            .json(&crate::remote_worker::PeerWorkerRpcRequest::ListRunningProcesses);
        if let Some(ref tok) = self.cluster_token {
            req = req.header(CLUSTER_TOKEN_HEADER, tok);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("POST {url} failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("POST {url} returned HTTP {}", resp.status()));
        }
        let parsed: crate::remote_worker::PeerWorkerRpcResponse =
            resp.json().await.map_err(|e| e.to_string())?;
        if !parsed.ok {
            return Err(parsed
                .error
                .unwrap_or_else(|| "list_running_processes failed".to_string()));
        }
        serde_json::from_value(parsed.payload).map_err(|e| e.to_string())
    }

    async fn fetch_peer_repo_state(
        &self,
        target_node_id: &str,
        project_id: &str,
        path: Option<&str>,
    ) -> std::result::Result<PeerRepoStateResponse, String> {
        let (_, _, peer_addr) = self
            .resolve_peer_for_worker(&WorkerId::new(target_node_id))
            .await
            .map_err(|e| e.to_string())?;
        self.fetch_remote_repo_state(
            &peer_addr,
            &PeerRepoStateRequest {
                project_id: project_id.to_string(),
                path: path.map(ToString::to_string),
            },
        )
        .await
        .map_err(|e| e.to_string())
    }

    async fn peer_checkpoint_refs(
        &self,
        target_node_id: &str,
        project_id: &str,
        path: &str,
        op: anvil_workers::workspace::CheckpointRefs,
    ) -> std::result::Result<bool, String> {
        let (_, _, peer_addr) = self
            .resolve_peer_for_worker(&WorkerId::new(target_node_id))
            .await
            .map_err(|e| e.to_string())?;
        let url = format!(
            "{}/v1/peer/workspace/checkpoint-refs",
            peer_addr.trim_end_matches('/')
        );
        let req_body = (project_id, path, op);
        let resp = self
            .with_cluster_token(self.http.post(&url).json(&req_body))
            .header(
                LEADER_TERM_HEADER,
                self.runtime.leadership().current_term().to_string(),
            )
            .header(LEADER_ID_HEADER, self.runtime.identity().node_id.as_str())
            .timeout(std::time::Duration::from_secs(15))
            .send()
            .await
            .map_err(|e| format!("checkpoint RPC to `{target_node_id}` ({url}) failed: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!(
                "checkpoint RPC to `{target_node_id}` returned HTTP {status}: {text}"
            ));
        }
        resp.json::<bool>().await.map_err(|e| e.to_string())
    }

    async fn capture_peer_workspace_checkpoint(
        &self,
        target_node_id: &str,
        project_id: &str,
        path: &str,
        checkpoint_id: &str,
    ) -> std::result::Result<anvil_protocol::PeerWorkspaceCheckpointResponse, String> {
        let (_, _, peer_addr) = self
            .resolve_peer_for_worker(&WorkerId::new(target_node_id))
            .await
            .map_err(|e| e.to_string())?;
        let url = format!("{}/v1/peer/workspace/checkpoint", peer_addr.trim_end_matches('/'));
        let req_body = anvil_protocol::PeerWorkspaceCheckpointRequest {
            project_id: project_id.to_string(),
            path: path.to_string(),
            checkpoint_id: checkpoint_id.to_string(),
        };
        let resp = self
            .with_cluster_token(self.http.post(&url).json(&req_body))
            .header(
                LEADER_TERM_HEADER,
                self.runtime.leadership().current_term().to_string(),
            )
            .header(LEADER_ID_HEADER, self.runtime.identity().node_id.as_str())
            .timeout(std::time::Duration::from_secs(15))
            .send()
            .await
            .map_err(|e| format!("checkpoint RPC to `{target_node_id}` ({url}) failed: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!(
                "checkpoint RPC to `{target_node_id}` returned HTTP {status}: {text}"
            ));
        }
        resp.json::<anvil_protocol::PeerWorkspaceCheckpointResponse>()
            .await
            .map_err(|e| format!("invalid checkpoint RPC response from `{target_node_id}`: {e}"))
    }

    async fn assess_peer_workspace_fingerprint(
        &self,
        target_node_id: &str,
        project_id: &str,
        path: &str,
    ) -> std::result::Result<anvil_protocol::PeerWorkspaceFingerprintResponse, String> {
        let (_, _, peer_addr) = self
            .resolve_peer_for_worker(&WorkerId::new(target_node_id))
            .await
            .map_err(|e| e.to_string())?;
        let url = format!(
            "{}/v1/peer/workspace/fingerprint",
            peer_addr.trim_end_matches('/')
        );
        let req_body = anvil_protocol::PeerWorkspaceFingerprintRequest {
            project_id: project_id.to_string(),
            path: path.to_string(),
        };
        let resp = self
            .with_cluster_token(self.http.post(&url).json(&req_body))
            .header(
                LEADER_TERM_HEADER,
                self.runtime.leadership().current_term().to_string(),
            )
            .header(LEADER_ID_HEADER, self.runtime.identity().node_id.as_str())
            .timeout(std::time::Duration::from_secs(15))
            .send()
            .await
            .map_err(|e| format!("fingerprint RPC to `{target_node_id}` ({url}) failed: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!(
                "fingerprint RPC to `{target_node_id}` returned HTTP {status}: {text}"
            ));
        }
        resp.json::<anvil_protocol::PeerWorkspaceFingerprintResponse>()
            .await
            .map_err(|e| format!("invalid fingerprint RPC response from `{target_node_id}`: {e}"))
    }
}

impl PeerMeshManager {
    async fn resolve_peer_for_worker(
        &self,
        worker: &WorkerId,
    ) -> std::result::Result<(WorkerId, String, String), WorkerError> {
        let cluster = self.runtime.cluster_status().await;
        let query = worker.as_str().trim();
        let peer = cluster
            .peers
            .iter()
            .find(|p| {
                p.node_id.as_str().eq_ignore_ascii_case(query)
                    || p.label.eq_ignore_ascii_case(query)
            })
            .ok_or_else(|| {
                WorkerError::Process(format!(
                    "target worker `{query}` is not a known peer in the cluster"
                ))
            })?;
        if !peer.online {
            return Err(WorkerError::Process(format!(
                "peer `{}` ({}) is currently offline — cannot sync workspace",
                peer.label, peer.node_id
            )));
        }
        let addr = self
            .resolve_effective_peer_addr(peer.node_id.as_str(), &peer.advertise_addr)
            .await;
        if addr.is_empty() {
            return Err(WorkerError::Process(format!(
                "peer `{}` has no reachable address for git bundle sync",
                peer.label
            )));
        }
        Ok((WorkerId::new(peer.node_id.as_str()), peer.label.clone(), addr))
    }

    fn with_cluster_token(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if let Some(ref tok) = self.cluster_token {
            req.header(CLUSTER_TOKEN_HEADER, tok)
        } else {
            req
        }
    }

    async fn post_peer_json<Req: serde::Serialize, Resp: serde::de::DeserializeOwned>(
        &self,
        peer_addr: &str,
        path: &str,
        req: &Req,
        leader_fenced: bool,
    ) -> std::result::Result<Resp, WorkerError> {
        let url = format!("{}{path}", peer_addr.trim_end_matches('/'));
        let mut builder = self.with_cluster_token(self.long_http.post(&url).json(req));
        if leader_fenced {
            builder = builder
                .header(
                    LEADER_TERM_HEADER,
                    self.runtime.leadership().current_term().to_string(),
                )
                .header(LEADER_ID_HEADER, self.runtime.identity().node_id.as_str());
        }
        let resp = builder
            .send()
            .await
            .map_err(|e| WorkerError::Process(format!("POST {url} failed: {e}")))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(WorkerError::Process(format!(
                "POST {url} returned HTTP {status}: {text}"
            )));
        }
        resp.json::<Resp>()
            .await
            .map_err(|e| WorkerError::Process(format!("decode {url} response failed: {e}")))
    }

    async fn fetch_remote_repo_state(
        &self,
        peer_addr: &str,
        req: &PeerRepoStateRequest,
    ) -> std::result::Result<PeerRepoStateResponse, WorkerError> {
        self.post_peer_json(peer_addr, "/v1/peer/repo/state", req, false)
            .await
    }

    async fn fetch_remote_repo_export(
        &self,
        peer_addr: &str,
        req: &PeerRepoBundleExportRequest,
    ) -> std::result::Result<PeerRepoBundleExportResponse, WorkerError> {
        let body: PeerRepoBundleExportResponse = self
            .post_peer_json(peer_addr, "/v1/peer/repo/export", req, false)
            .await?;
        if !body.ok {
            return Err(WorkerError::Process(
                body.error
                    .unwrap_or_else(|| "remote git bundle export failed".into()),
            ));
        }
        Ok(body)
    }

    async fn post_remote_repo_apply(
        &self,
        peer_addr: &str,
        req: &PeerRepoBundleApplyRequest,
    ) -> std::result::Result<PeerRepoBundleApplyResponse, WorkerError> {
        let body: PeerRepoBundleApplyResponse = self
            .post_peer_json(peer_addr, "/v1/peer/repo/apply", req, true)
            .await?;
        if !body.ok {
            return Err(WorkerError::Process(
                body.error
                    .unwrap_or_else(|| "remote git bundle apply failed".into()),
            ));
        }
        Ok(body)
    }

    async fn fetch_remote_fs_export(
        &self,
        peer_addr: &str,
        req: &PeerFsExportRequest,
    ) -> std::result::Result<PeerFsExportResponse, WorkerError> {
        let body: PeerFsExportResponse = self
            .post_peer_json(peer_addr, "/v1/peer/fs/export", req, false)
            .await?;
        if !body.ok {
            return Err(WorkerError::Process(
                body.error
                    .unwrap_or_else(|| "remote path archive export failed".into()),
            ));
        }
        Ok(body)
    }

    async fn post_remote_fs_apply(
        &self,
        peer_addr: &str,
        req: &PeerFsApplyRequest,
    ) -> std::result::Result<PeerFsApplyResponse, WorkerError> {
        let body: PeerFsApplyResponse = self
            .post_peer_json(peer_addr, "/v1/peer/fs/apply", req, true)
            .await?;
        if !body.ok {
            return Err(WorkerError::Process(
                body.error
                    .unwrap_or_else(|| "remote path archive apply failed".into()),
            ));
        }
        Ok(body)
    }
}

impl PeerMeshManager {
    async fn transfer_workspace(
        &self,
        project_id: &ProjectId,
        source_worker: &WorkerId,
        source_path: &str,
        target_worker: &WorkerId,
        target_path: Option<&str>,
        options: WorkspaceReplicationOptions,
        track_conflict: bool,
    ) -> anvil_workers::Result<WorkspaceReplicationReport> {
        let workers = self.runtime.workers();
        let source_is_local = workers.is_local_worker(source_worker).await;
        let target_is_local = workers.is_local_worker(target_worker).await;
        let self_id = WorkerId::new(self.runtime.identity().node_id.as_str());
        let self_label = self.runtime.identity().label.clone();

        if workers.is_same_worker(source_worker, target_worker).await {
            let resolved_local = source_path.trim().to_string();
            let canonical_wid = if source_is_local {
                self_id.clone()
            } else {
                source_worker.clone()
            };
            let label = if target_is_local {
                self_label
            } else {
                workers.worker_label_for(target_worker).await
            };
            // Inspect actual repo state so same-worker sync never wipes branch/commit/tree metadata (AA-005).
            let probed = if source_is_local {
                inspect_local_repo_state(&resolved_local).await.ok().map(|s| {
                    (
                        s.resolved_path,
                        s.branch,
                        s.head_commit,
                        s.sync_commit,
                        s.working_tree_oid,
                        s.is_dirty,
                        s.changed_files_count,
                    )
                })
            } else if let Ok((_, _, addr)) = self.resolve_peer_for_worker(source_worker).await {
                self.fetch_remote_repo_state(
                    &addr,
                    &PeerRepoStateRequest {
                        project_id: project_id.to_string(),
                        path: Some(resolved_local.clone()),
                    },
                )
                .await
                .ok()
                .map(|s| {
                    (
                        s.resolved_path,
                        s.branch,
                        s.head_commit,
                        s.sync_commit,
                        s.working_tree_oid,
                        s.is_dirty,
                        s.changed_files_count,
                    )
                })
            } else {
                None
            };
            let (final_path, branch, head_commit, sync_commit, working_tree_oid, is_dirty, dirty_cnt) =
                probed.unwrap_or((resolved_local, None, None, None, None, false, 0));
            return Ok(WorkspaceReplicationReport {
                project_id: project_id.to_string(),
                source_worker: canonical_wid.clone(),
                source_path: final_path.clone(),
                target_worker: canonical_wid,
                target_label: label,
                target_path: final_path,
                branch,
                head_commit,
                sync_commit,
                working_tree_oid,
                has_dirty_snapshot: is_dirty,
                bytes_transferred: 0,
                incremental: true,
                skipped_up_to_date: true,
                restored_files_count: dirty_cnt,
                skipped_no_op: true,
                backup_ref: None,
                conflict: None,
            });
        }

        // Resolve canonical endpoints for remote source / target peers.
        let (canonical_src, src_label, src_addr_opt) = if source_is_local {
            (self_id.clone(), self_label.clone(), None)
        } else {
            let (wid, label, addr) = self.resolve_peer_for_worker(source_worker).await?;
            (wid, label, Some(addr))
        };
        let (canonical_dst, dst_label, dst_addr_opt) = if target_is_local {
            (self_id.clone(), self_label.clone(), None)
        } else {
            let (wid, label, addr) = self.resolve_peer_for_worker(target_worker).await?;
            (wid, label, Some(addr))
        };

        // 1. Inspect target node's existing git OIDs so we can negotiate an incremental delta bundle.
        let (resolved_target_path_hint, known_oids) = if let Some(ref dst_addr) = dst_addr_opt {
            let st = self
                .fetch_remote_repo_state(
                    dst_addr,
                    &PeerRepoStateRequest {
                        project_id: project_id.to_string(),
                        path: target_path.map(ToString::to_string),
                    },
                )
                .await?;
            (Some(st.resolved_path), st.known_oids)
        } else {
            let local_dst = target_path
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| workers.scratch_workspace_path(project_id));
            let st = inspect_local_repo_state(&local_dst).await?;
            (Some(st.resolved_path), st.known_oids)
        };

        // 2. Export bundle + dirty working-tree snapshot from source node.
        let exported = if let Some(ref src_addr) = src_addr_opt {
            self.fetch_remote_repo_export(
                src_addr,
                &PeerRepoBundleExportRequest {
                    project_id: project_id.to_string(),
                    path: Some(source_path.to_string()),
                    source_node_id: canonical_src.to_string(),
                    exclude_oids: known_oids,
                    include_dirty: true,
                },
            )
            .await?
        } else {
            let local_exp = export_local_repo_bundle(
                source_path,
                canonical_src.as_str(),
                &known_oids,
                true,
            )
            .await?;
            let bundle_base64 = local_exp.bundle_base64();
            let bundle_bytes_len = local_exp.bundle_bytes.len();
            PeerRepoBundleExportResponse {
                ok: true,
                resolved_path: local_exp.resolved_path,
                branch: local_exp.branch,
                head_commit: local_exp.head_commit,
                sync_ref: local_exp.sync_ref,
                sync_commit: local_exp.sync_commit,
                working_tree_oid: local_exp.working_tree_oid,
                has_dirty_snapshot: local_exp.has_dirty_snapshot,
                empty_repo: local_exp.empty_repo,
                incremental: local_exp.incremental,
                skipped_up_to_date: local_exp.skipped_up_to_date,
                bundle_bytes_len,
                bundle_base64,
                changed_files: local_exp.changed_files,
                source_branch_refs: local_exp.source_branch_refs,
                source_tag_refs: local_exp.source_tag_refs,
                error: None,
            }
        };

        // 3. Apply bundle + restore branch/dirty tree onto target node (with conflict protection).
        let mut applied = if let Some(ref dst_addr) = dst_addr_opt {
            self.post_remote_repo_apply(
                dst_addr,
                &PeerRepoBundleApplyRequest {
                    project_id: project_id.to_string(),
                    target_path: resolved_target_path_hint.clone(),
                    source_node_id: canonical_src.to_string(),
                    branch: exported.branch.clone(),
                    head_commit: exported.head_commit.clone(),
                    sync_ref: exported.sync_ref.clone(),
                    sync_commit: exported.sync_commit.clone(),
                    working_tree_oid: exported.working_tree_oid.clone(),
                    has_dirty_snapshot: exported.has_dirty_snapshot,
                    empty_repo: exported.empty_repo,
                    bundle_base64: exported.bundle_base64.clone(),
                    source_tree_oid: exported.working_tree_oid.clone(),
                    baseline_head: options.baseline_head.clone(),
                    baseline_tree_oid: options.baseline_tree_oid.clone(),
                    force_overwrite: options.force_overwrite,
                    create_backup_ref: options.create_backup_ref,
                    skipped_up_to_date: exported.skipped_up_to_date,
                    source_label: Some(src_label.clone()),
                    source_path: Some(exported.resolved_path.clone()),
                    source_changed_files: exported.changed_files.clone(),
                    source_branch_refs: exported.source_branch_refs.clone(),
                    source_tag_refs: exported.source_tag_refs.clone(),
                },
            )
            .await?
        } else {
            let local_dst = resolved_target_path_hint
                .unwrap_or_else(|| workers.scratch_workspace_path(project_id));
            let raw_bytes = decode_bundle_base64(&exported.bundle_base64)?;
            let apply_opts = ApplyRepoBundleOptions {
                project_id: Some(project_id.to_string()),
                source_worker: Some(canonical_src.to_string()),
                source_label: Some(src_label.clone()),
                source_path: Some(exported.resolved_path.clone()),
                target_worker: Some(canonical_dst.to_string()),
                target_label: Some(dst_label.clone()),
                source_tree_oid: exported.working_tree_oid.clone(),
                source_changed_files: exported.changed_files.clone(),
                baseline_head: options.baseline_head.clone(),
                baseline_tree_oid: options.baseline_tree_oid.clone(),
                force_overwrite: options.force_overwrite,
                create_backup_ref: options.create_backup_ref,
                skipped_up_to_date: exported.skipped_up_to_date,
                source_branch_refs: exported.source_branch_refs.clone(),
                source_tag_refs: exported.source_tag_refs.clone(),
            };
            let res = apply_local_repo_bundle_with_options(
                &local_dst,
                exported.branch.as_deref(),
                exported.head_commit.as_deref(),
                exported.sync_ref.as_deref(),
                exported.sync_commit.as_deref(),
                exported.has_dirty_snapshot,
                exported.empty_repo,
                &raw_bytes,
                apply_opts,
            )
            .await?;
            PeerRepoBundleApplyResponse {
                ok: true,
                resolved_path: res.resolved_path,
                branch: res.branch,
                head_commit: res.head_commit,
                sync_commit: res.sync_commit,
                working_tree_oid: res.working_tree_oid,
                dirty_restored: res.dirty_restored,
                restored_files_count: res.restored_files_count,
                skipped_no_op: res.skipped_no_op,
                backup_ref: res.backup_ref,
                conflict: res.conflict,
                error: None,
            }
        };

        if let Some(ref mut c) = applied.conflict {
            if c.project_id.is_empty() {
                c.project_id = project_id.to_string();
            }
            if c.source_worker.is_empty() {
                c.source_worker = canonical_src.to_string();
            }
            if c.source_label.is_empty() {
                c.source_label = src_label.clone();
            }
            if c.source_path.is_empty() {
                c.source_path = exported.resolved_path.clone();
            }
            if c.target_worker.is_empty() {
                c.target_worker = canonical_dst.to_string();
            }
            if c.target_label.is_empty() {
                c.target_label = dst_label.clone();
            }
            if track_conflict {
                self.runtime.record_workspace_sync_conflict(c.clone());
            }
        }

        Ok(WorkspaceReplicationReport {
            project_id: project_id.to_string(),
            source_worker: canonical_src,
            source_path: exported.resolved_path,
            target_worker: canonical_dst,
            target_label: dst_label,
            target_path: applied.resolved_path,
            branch: applied.branch.or(exported.branch),
            head_commit: applied.head_commit.or(exported.head_commit),
            sync_commit: applied.sync_commit.or(exported.sync_commit),
            working_tree_oid: applied.working_tree_oid.or(exported.working_tree_oid),
            has_dirty_snapshot: exported.has_dirty_snapshot && applied.dirty_restored,
            bytes_transferred: exported.bundle_bytes_len,
            incremental: exported.incremental,
            skipped_up_to_date: exported.skipped_up_to_date,
            restored_files_count: applied.restored_files_count,
            skipped_no_op: applied.skipped_no_op,
            backup_ref: applied.backup_ref,
            conflict: applied.conflict,
        })
    }

}

#[async_trait]
impl WorkspaceReplicationPort for PeerMeshManager {
    async fn replicate_workspace_with_options(
        &self,
        project_id: &ProjectId,
        source_worker: &WorkerId,
        source_path: &str,
        target_worker: &WorkerId,
        target_path: Option<&str>,
        options: WorkspaceReplicationOptions,
    ) -> anvil_workers::Result<WorkspaceReplicationReport> {
        self.transfer_workspace(
            project_id,
            source_worker,
            source_path,
            target_worker,
            target_path,
            options,
            true,
        )
        .await
    }

    async fn sync_path_between_nodes(
        &self,
        source_worker: &WorkerId,
        source_path: &str,
        target_worker: &WorkerId,
        target_path: &str,
        exclude_build_artifacts: bool,
    ) -> anvil_workers::Result<PathSyncReport> {
        let src_trimmed = source_path.trim();
        let dst_trimmed = target_path.trim();
        if src_trimmed.is_empty() || dst_trimmed.is_empty() {
            return Err(WorkerError::InvalidArgument(
                "both source_path and target_path must be non-empty".into(),
            ));
        }

        let workers = self.runtime.workers();
        let resolved_src = workers.resolve_worker_id(source_worker.as_str()).await;
        let resolved_dst = workers.resolve_worker_id(target_worker.as_str()).await;
        let source_is_local = workers.is_local_worker(&resolved_src).await;
        let target_is_local = workers.is_local_worker(&resolved_dst).await;
        let self_id = WorkerId::new(self.runtime.identity().node_id.as_str());
        let self_label = self.runtime.identity().label.clone();

        let (canonical_src, src_label, src_addr_opt) = if source_is_local {
            (self_id.clone(), self_label.clone(), None)
        } else {
            let (wid, label, addr) = self.resolve_peer_for_worker(&resolved_src).await?;
            (wid, label, Some(addr))
        };
        let (canonical_dst, dst_label, dst_addr_opt) = if target_is_local {
            (self_id.clone(), self_label.clone(), None)
        } else {
            let (wid, label, addr) = self.resolve_peer_for_worker(&resolved_dst).await?;
            (wid, label, Some(addr))
        };

        // 1. Check whether the source path is a Git repository. If so (and copying across nodes),
        //    automatically use Anvil's canonical incremental Git bundle + dirty snapshot transfer!
        let src_git_state = if let Some(ref src_addr) = src_addr_opt {
            self.fetch_remote_repo_state(
                src_addr,
                &PeerRepoStateRequest {
                    project_id: "path-sync".to_string(),
                    path: Some(src_trimmed.to_string()),
                },
            )
            .await?
        } else {
            inspect_local_repo_state(src_trimmed)
                .await
                .map(|s| PeerRepoStateResponse {
                    resolved_path: s.resolved_path,
                    exists: s.exists,
                    is_git_repo: s.is_git_repo,
                    branch: s.branch,
                    head_commit: s.head_commit,
                    sync_commit: s.sync_commit,
                    working_tree_oid: s.working_tree_oid,
                    is_dirty: s.is_dirty,
                    changed_files_count: s.changed_files_count,
                    dirty_files: s.dirty_files,
                    known_oids: s.known_oids,
                    has_staged_changes: s.has_staged_changes,
                    integrity_issues: s.integrity_issues,
                    detected_toolchains: s.detected_toolchains,
                })?
        };

        if src_git_state.exists && src_git_state.is_git_repo
            && canonical_src != canonical_dst
        {
            let synthetic_pid = ProjectId::new(format!("path-sync-{}",uuid::Uuid::new_v4()));
            let rep = self
                .transfer_workspace(
                    &synthetic_pid,
                    &canonical_src,
                    src_trimmed,
                    &canonical_dst,
                    Some(dst_trimmed),
                    WorkspaceReplicationOptions::default(),
                    false,
                )
                .await?;
            if let Some(conflict) = rep.conflict {
                return Err(WorkerError::Process(format!(
                    "workspace sync conflict on `{}:{}`: {}",
                    conflict.target_label, conflict.target_path, conflict.reason
                )));
            }
            return Ok(PathSyncReport {
                mode: "git_bundle".to_string(),
                source_worker: canonical_src,
                source_label: src_label,
                source_path: rep.source_path,
                target_worker: canonical_dst,
                target_label: rep.target_label,
                target_path: rep.target_path,
                entry_kind: "git_repo".to_string(),
                files_transferred: rep.restored_files_count,
                bytes_transferred: rep.bytes_transferred,
                incremental: rep.incremental,
                skipped_up_to_date: rep.skipped_up_to_date,
                branch: rep.branch,
                head_commit: rep.head_commit,
            });
        }

        // 2. Otherwise (non-git directory, single file, or same-node copy): transfer via pure-Rust
        //    gzip-compressed tar archive over Anvil's authenticated mesh (`/v1/peer/fs/{export,apply}`).
        let exported = if let Some(ref src_addr) = src_addr_opt {
            self.fetch_remote_fs_export(
                src_addr,
                &PeerFsExportRequest {
                    path: src_trimmed.to_string(),
                    exclude_build_artifacts,
                },
            )
            .await?
        } else {
            let exp = export_local_path_archive(
                src_trimmed,
                exclude_build_artifacts,
                DEFAULT_MAX_PATH_ARCHIVE_BYTES,
            )
            .await?;
            let archive_base64 = exp.archive_base64();
            let archive_bytes_len = exp.archive_bytes.len();
            let sha256 = Some(anvil_runtime::sha256_hex(&exp.archive_bytes));
            PeerFsExportResponse {
                ok: true,
                resolved_path: exp.resolved_path,
                entry_kind: exp.entry_kind,
                files_count: exp.files_count,
                uncompressed_bytes: exp.uncompressed_bytes,
                archive_bytes_len,
                archive_base64,
                sha256,
                error: None,
            }
        };

        let applied = if let Some(ref dst_addr) = dst_addr_opt {
            self.post_remote_fs_apply(
                dst_addr,
                &PeerFsApplyRequest {
                    target_path: dst_trimmed.to_string(),
                    entry_kind: exported.entry_kind.clone(),
                    archive_base64: exported.archive_base64.clone(),
                    expected_sha256: exported.sha256.clone(),
                },
            )
            .await?
        } else {
            let raw = decode_bundle_base64(&exported.archive_base64)?;
            if let Some(ref expected) = exported.sha256 {
                let actual = anvil_runtime::sha256_hex(&raw);
                if !actual.eq_ignore_ascii_case(expected.trim()) {
                    return Err(WorkerError::Process(format!(
                        "local archive SHA-256 mismatch: expected {}, got {actual}",
                        expected.trim()
                    )));
                }
            }
            let app = apply_local_path_archive(dst_trimmed, &exported.entry_kind, &raw).await?;
            PeerFsApplyResponse {
                ok: true,
                resolved_path: app.resolved_path,
                entry_kind: app.entry_kind,
                files_extracted: app.files_extracted,
                bytes_extracted: app.bytes_extracted,
                error: None,
            }
        };

        Ok(PathSyncReport {
            mode: if canonical_src == canonical_dst {
                "local_copy".to_string()
            } else {
                "tar_gz".to_string()
            },
            source_worker: canonical_src,
            source_label: src_label,
            source_path: exported.resolved_path,
            target_worker: canonical_dst,
            target_label: dst_label,
            target_path: applied.resolved_path,
            entry_kind: applied.entry_kind,
            files_transferred: applied.files_extracted,
            bytes_transferred: exported.archive_bytes_len,
            incremental: false,
            skipped_up_to_date: false,
            branch: None,
            head_commit: None,
        })
    }
}

fn normalize_peer_endpoint(raw: &str, default_port: u16) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        Some(trimmed.to_string())
    } else if trimmed.contains(':') {
        Some(format!("http://{trimmed}"))
    } else {
        Some(format!("http://{trimmed}:{default_port}"))
    }
}

fn classify_cluster_update_error(err: String) -> WireError {
    let lower = err.to_ascii_lowercase();
    let code = if lower.contains("not found") {
        WireErrorCode::NotFound
    } else if lower.contains("currently offline")
        || lower.contains("unreachable")
        || lower.contains("connection refused")
    {
        WireErrorCode::HostOffline
    } else if lower.contains("only the elected leader") || lower.contains("not leader") {
        WireErrorCode::NotLeader
    } else if lower.contains("conflict") || lower.contains("already in progress") {
        WireErrorCode::Conflict
    } else if lower.contains("invalid")
        || lower.contains("must not be empty")
        || lower.contains("no advertise_addr")
    {
        WireErrorCode::InvalidRequest
    } else {
        WireErrorCode::Internal
    };
    WireError::new(code, err)
}

fn is_node_local_request(req: &ClientRequest) -> bool {
    matches!(
        req,
        ClientRequest::Hello { .. }
            | ClientRequest::Ping
            | ClientRequest::GetHealth
            | ClientRequest::GetClusterStatus
            | ClientRequest::GetReconciliationStatus
            | ClientRequest::ReconcileCluster { .. }
            | ClientRequest::DiscoverMeshPeers
            | ClientRequest::ProbePeer { .. }
            | ClientRequest::GetOpsPolicy
            | ClientRequest::Subscribe { .. }
            | ClientRequest::Unsubscribe
            | ClientRequest::FetchEventsPage { .. }
            | ClientRequest::ClaimPairingCode { .. }
            | ClientRequest::CreatePairingCode { .. }
            | ClientRequest::ListDevices
            | ClientRequest::ListActiveSessions
            | ClientRequest::DisconnectSession { .. }
    )
}

fn random_election_jitter_ms(max_jitter_ms: u64) -> u64 {
    let bytes = uuid::Uuid::new_v4().into_bytes();
    let raw = u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]);
    raw % max_jitter_ms.max(1)
}

#[cfg(test)]
mod wi90_tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    #[tokio::test]
    async fn wi90_forward_response_reset_does_not_probe_or_replay() {
        let primary = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fallback = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = format!("http://{}", primary.local_addr().unwrap());
        let rt = AnvilRuntime::start(anvil_runtime::AnvilRuntimeConfig {
            static_peers: vec![format!("http://{}", fallback.local_addr().unwrap())],
            enable_live_llm: false,
            ..Default::default()
        })
        .await
        .unwrap();
        let d = Duration::from_secs(1);
        let manager = PeerMeshManager::new(
            rt.clone(),
            PeerUpdateManager::new(rt.clone(), None, None, None, true),
            None,
            d,
            d,
            d,
            d,
        );
        let server = tokio::spawn(async move {
            let (mut socket, _) = primary.accept().await.unwrap();
            let mut buf = [0; 4096];
            let n = socket.read(&mut buf).await.unwrap();
            assert!(String::from_utf8_lossy(&buf[..n]).contains("/v1/peer/forward"));
            // The server received the mutation. Drop the connection without a response.
        });
        let request = ClientRequestFrame {
            request_id: "r".into(),
            idempotency_key: None,
            request: ClientRequest::EnqueueWork {
                project_id: "p".into(),
                title: "title".into(),
                prompt: "prompt".into(),
                priority: 1,
            },
        };
        assert!(
            manager
                .forward_to_leader(&addr, request, &[], None)
                .await
                .is_err()
        );
        server.await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(100), fallback.accept())
                .await
                .is_err()
        );
        rt.shutdown().await;
    }
}
