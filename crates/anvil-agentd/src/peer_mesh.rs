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

use anvil_projects::{HarnessKind, WorkerId};
use anvil_protocol::{
    ClientRequestFrame, DaemonEvent, DaemonWireFrame, PeerEventsResponse, PeerForwardRequest,
    PeerForwardResponse, PeerHeartbeatResponse, PeerRuntimeSnapshot, PeerVoteResponse, WireError,
    WireErrorCode,
};
use anvil_runtime::AnvilRuntime;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::remote_worker::{PeerWorkerEventRelay, RemotePeerWorkerAdapter};

/// Header carrying the shared cluster secret on `/v1/peer/*` RPCs.
pub const CLUSTER_TOKEN_HEADER: &str = "x-anvil-cluster-token";

#[derive(Clone)]
pub struct PeerMeshManager {
    runtime: AnvilRuntime,
    http: reqwest::Client,
    cluster_token: Option<String>,
    heartbeat_interval: Duration,
    election_timeout: Duration,
    replication_interval: Duration,
    mesh_discovery_interval: Duration,
    snapshot_synced: Arc<AtomicBool>,
    missed_heartbeats: Arc<Mutex<HashMap<String, u32>>>,
    remote_worker_relays: Arc<Mutex<HashMap<String, Arc<PeerWorkerEventRelay>>>>,
}

impl PeerMeshManager {
    pub fn new(
        runtime: AnvilRuntime,
        cluster_token: Option<String>,
        heartbeat_interval: Duration,
        election_timeout: Duration,
        replication_interval: Duration,
        mesh_discovery_interval: Duration,
    ) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            runtime,
            http,
            cluster_token,
            heartbeat_interval,
            election_timeout,
            replication_interval,
            mesh_discovery_interval,
            snapshot_synced: Arc::new(AtomicBool::new(false)),
            missed_heartbeats: Arc::new(Mutex::new(HashMap::new())),
            remote_worker_relays: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn runtime(&self) -> &AnvilRuntime {
        &self.runtime
    }

    pub fn cluster_token(&self) -> Option<&str> {
        self.cluster_token.as_deref()
    }

    /// Execute a [`ClientRequestFrame`] locally if allowed, or transparently forward mutations
    /// from a Follower to the current elected Leader!
    pub async fn execute_or_forward(
        &self,
        frame: ClientRequestFrame,
        trusted_local: bool,
    ) -> DaemonWireFrame {
        let resp = self
            .runtime
            .execute_request(frame.clone(), trusted_local)
            .await;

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
            match self.forward_to_leader(leader_addr, frame.clone()).await {
                Ok(forwarded) => {
                    // Immediately replicate fresh events from the leader so subsequent reads on
                    // this follower observe the mutation right away!
                    let _ = self.replicate_once_from_leader(leader_addr).await;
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

    async fn forward_to_leader(
        &self,
        leader_addr: &str,
        frame: ClientRequestFrame,
    ) -> Result<DaemonWireFrame, String> {
        let url = format!("{}/v1/peer/forward", leader_addr.trim_end_matches('/'));
        let payload = PeerForwardRequest {
            origin_peer: self.runtime.identity().node_id.clone(),
            frame,
        };
        let mut req = self.http.post(&url).json(&payload);
        if let Some(tok) = &self.cluster_token {
            req = req.header(CLUSTER_TOKEN_HEADER, tok);
        }
        let resp = req.send().await.map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status()));
        }
        let parsed: PeerForwardResponse = resp.json().await.map_err(|e| e.to_string())?;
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
                let mut last_hb_sent = std::time::Instant::now()
                    .checked_sub(mgr.heartbeat_interval)
                    .unwrap_or_else(std::time::Instant::now);
                let max_jitter_ms = (mgr.election_timeout.as_millis() as u64).max(100);
                let mut current_jitter_ms = random_election_jitter_ms(max_jitter_ms);

                loop {
                    interval.tick().await;
                    let peers = mgr.runtime.leadership().configured_peer_addrs();
                    if peers.is_empty() {
                        continue;
                    }

                    if mgr.runtime.leadership().is_leader() {
                        if last_hb_sent.elapsed() >= mgr.heartbeat_interval {
                            last_hb_sent = std::time::Instant::now();
                            mgr.broadcast_heartbeats(&peers).await;
                        }
                    } else {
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
                    if mgr.runtime.leadership().is_leader() {
                        continue;
                    }
                    if let Some(leader_addr) = mgr.runtime.leadership().leader_addr() {
                        let _ = mgr.replicate_once_from_leader(&leader_addr).await;
                    }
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

    async fn broadcast_heartbeats(&self, peers: &[String]) {
        let head = self.runtime.head_cursor();
        let mesh_provider = Some(self.runtime.mesh().provider_kind());
        let Some(hb_req) = self
            .runtime
            .leadership()
            .build_heartbeat_request(head, mesh_provider)
        else {
            return;
        };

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
                    .timeout(Duration::from_secs(2))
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
        for f in futs {
            let Ok((addr, res)) = f.await else {
                continue;
            };
            match res {
                Some(ack) => {
                    self.missed_heartbeats.lock().await.remove(&addr);
                    let peer_id_str = ack.follower_id.to_string();
                    let peer_label = ack.follower_label.clone();
                    let peer_harnesses = ack.follower_harnesses.clone();
                    let (changed, stepped_down) = self
                        .runtime
                        .leadership()
                        .record_peer_heartbeat_ack(&addr, ack);
                    self.ensure_remote_peer_workers_registered(
                        &peer_id_str,
                        &peer_label,
                        &addr,
                        &peer_harnesses,
                    )
                    .await;
                    if let Some(peer) = changed {
                        let _ = self
                            .runtime
                            .emit_event(DaemonEvent::PeerStatusChanged { peer });
                        any_peer_status_changed = true;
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
                        let _ = self
                            .runtime
                            .emit_event(DaemonEvent::PeerStatusChanged { peer: offline_peer });
                        any_peer_status_changed = true;
                    }
                }
            }
        }

        if any_stepped_down {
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
            ];
        }

        let mut registered_any = false;
        for kind in harnesses {
            if workers.has_adapter(&wid, kind).await {
                continue;
            }
            let relay_if_primary = {
                let mut relays = self.remote_worker_relays.lock().await;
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
            let adapter = Arc::new(RemotePeerWorkerAdapter::new(
                wid.clone(),
                kind,
                peer_addr.to_string(),
                self.cluster_token.clone(),
                relay_if_primary,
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
        workers
            .register_worker_host(wid.clone(), display_label, false)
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
            && let Some(offline) = self.runtime.leadership().mark_node_offline(&prev_leader)
        {
            let _ = self
                .runtime
                .emit_event(DaemonEvent::PeerStatusChanged { peer: offline });
        }

        let vote_req = self
            .runtime
            .leadership()
            .begin_election(self.runtime.head_cursor());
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
                    Ok(r) if r.status().is_success() => r.json::<PeerVoteResponse>().await.ok(),
                    _ => None,
                }
            }));
        }

        let mut votes_granted: usize = 1; // self vote
        let mut reachable_peers: usize = 0;
        let mut highest_seen_term = election_term;

        for f in futs {
            if let Ok(Some(vresp)) = f.await {
                reachable_peers += 1;
                if vresp.term > highest_seen_term {
                    highest_seen_term = vresp.term;
                }
                if vresp.vote_granted && vresp.term == election_term {
                    votes_granted += 1;
                }
            }
        }

        if let Some(won_term) = self.runtime.leadership().complete_election(
            election_term,
            votes_granted,
            reachable_peers,
            highest_seen_term,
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
            self.broadcast_heartbeats(peers).await;
        }
    }

    pub async fn replicate_once_from_leader(&self, leader_addr: &str) -> Result<usize, String> {
        let base = leader_addr.trim_end_matches('/');
        let head = self.runtime.head_cursor();

        // First join or empty local log: pull a full portable snapshot to hydrate projects, KB, messages, and events.
        if !self.snapshot_synced.load(Ordering::SeqCst) || head.seq == 0 {
            let snap_url = format!("{base}/v1/peer/snapshot");
            let mut req = self.http.get(&snap_url).timeout(Duration::from_secs(5));
            if let Some(tok) = &self.cluster_token {
                req = req.header(CLUSTER_TOKEN_HEADER, tok);
            }
            match req.send().await {
                Ok(r) if r.status().is_success() => {
                    let snap: PeerRuntimeSnapshot = r.json().await.map_err(|e| e.to_string())?;
                    let count = snap.events.len();
                    self.runtime
                        .apply_snapshot(snap)
                        .await
                        .map_err(|e| e.to_string())?;
                    self.snapshot_synced.store(true, Ordering::SeqCst);
                    return Ok(count);
                }
                Ok(r) => {
                    warn!(status = %r.status(), "leader snapshot pull failed");
                }
                Err(err) => return Err(err.to_string()),
            }
        }

        // Incremental `(term, seq)` tail replication.
        let events_url = format!("{base}/v1/peer/events?after_seq={}&limit=500", head.seq);
        let mut req = self.http.get(&events_url).timeout(Duration::from_secs(5));
        if let Some(tok) = &self.cluster_token {
            req = req.header(CLUSTER_TOKEN_HEADER, tok);
        }
        let resp = req.send().await.map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status()));
        }
        let batch: PeerEventsResponse = resp.json().await.map_err(|e| e.to_string())?;
        if batch.snapshot_required {
            self.snapshot_synced.store(false, Ordering::SeqCst);
            return Ok(0);
        }
        let mut applied = 0usize;
        for env in batch.events {
            if self
                .runtime
                .apply_replicated_event(env)
                .await
                .unwrap_or(false)
            {
                applied += 1;
            }
        }
        self.runtime
            .apply_replicated_chat_activities(batch.chat_activities);
        Ok(applied)
    }
}

fn random_election_jitter_ms(max_jitter_ms: u64) -> u64 {
    let bytes = uuid::Uuid::new_v4().into_bytes();
    let raw = u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]);
    raw % max_jitter_ms.max(1)
}
