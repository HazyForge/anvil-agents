//! Symmetric peer leadership & failover controller (`SingleNode` and multi-host `PeerCluster`).
//!
//! Single-node daemons immediately act as `Leader { term: 1 }` with zero external services.
//! Multi-node clusters elect one Leader via term/log-freshness voting + heartbeat leases,
//! supporting both:
//! - `Availability` failover (default for 1–2 node personal setups so a surviving host promotes
//!   itself when its peer goes down and keeps running with what it has left), and
//! - `Quorum` failover (default for 3+ node clusters).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use anvil_projects::{ClusterNodeSummary, WorkerId};
use anvil_protocol::{
    ClusterStatus, EventCursor, FailoverPolicy, MeshLocalEndpoint, MeshProviderKind, NodeId,
    NodeIdentity, NodePlatform, NodeRole, PeerHeartbeatRequest, PeerHeartbeatResponse, PeerInfo,
    PeerVoteRequest, PeerVoteResponse, WorkspaceHostStatus,
};
use chrono::Utc;

use crate::event_log::DaemonStore;

#[derive(Debug)]
struct LeadershipState {
    role: NodeRole,
    term: u64,
    voted_for: Option<NodeId>,
    last_leader_contact: Instant,
    peers_by_id: HashMap<NodeId, PeerInfo>,
    peers_by_addr: HashMap<String, NodeId>,
    online_nodes: HashSet<NodeId>,
    configured_peer_addrs: Vec<String>,
    self_harnesses: Vec<String>,
    self_platform: NodePlatform,
}

/// Thread-safe cluster role, peer directory, and host-availability oracle.
#[derive(Clone)]
pub struct LeadershipController {
    self_node: NodeIdentity,
    self_advertise_addr: Option<String>,
    failover_policy: FailoverPolicy,
    store: Arc<DaemonStore>,
    state: Arc<RwLock<LeadershipState>>,
}

impl LeadershipController {
    /// Construct a controller. When `configured_peer_addrs` is empty and `allow_dynamic_peers` is
    /// false, starts immediately as `Leader` (1-node cluster). When peers are configured, starts
    /// in `Electing` / waiting for leader discovery so the peer loop cleanly elects one leader.
    pub fn new(
        self_node: NodeIdentity,
        self_advertise_addr: Option<String>,
        failover_policy: FailoverPolicy,
        configured_peer_addrs: Vec<String>,
        self_harnesses: Vec<String>,
        self_platform: NodePlatform,
        store: Arc<DaemonStore>,
    ) -> Self {
        let (persisted_term, persisted_vote) = store.load_election_state().unwrap_or((0, None));
        let single_node = configured_peer_addrs.is_empty();
        let initial_term = persisted_term.max(1);
        let role = if single_node {
            let _ = store.save_election_state(initial_term, Some(&self_node.node_id));
            NodeRole::Leader {
                term: initial_term,
                elected_at: Utc::now(),
            }
        } else {
            NodeRole::Electing {
                term: persisted_term,
            }
        };

        let mut online_nodes = HashSet::new();
        online_nodes.insert(self_node.node_id.clone());

        let initial_voted_for = if single_node {
            Some(self_node.node_id.clone())
        } else {
            persisted_vote
        };

        Self {
            self_node,
            self_advertise_addr,
            failover_policy,
            store,
            state: Arc::new(RwLock::new(LeadershipState {
                role,
                term: if single_node { initial_term } else { persisted_term },
                voted_for: initial_voted_for,
                last_leader_contact: Instant::now(),
                peers_by_id: HashMap::new(),
                peers_by_addr: HashMap::new(),
                online_nodes,
                configured_peer_addrs,
                self_harnesses,
                self_platform,
            })),
        }
    }

    pub fn self_node(&self) -> &NodeIdentity {
        &self.self_node
    }

    pub fn self_advertise_addr(&self) -> Option<&str> {
        self.self_advertise_addr.as_deref()
    }

    pub fn self_platform(&self) -> NodePlatform {
        self.state
            .read()
            .expect("leadership lock")
            .self_platform
            .clone()
    }

    pub fn set_self_platform(&self, platform: NodePlatform) {
        self.state
            .write()
            .expect("leadership lock")
            .self_platform = platform;
    }

    pub fn self_harnesses(&self) -> Vec<String> {
        self.state
            .read()
            .expect("leadership lock")
            .self_harnesses
            .clone()
    }

    pub fn role(&self) -> NodeRole {
        self.state
            .read()
            .expect("leadership lock")
            .role
            .clone()
    }

    pub fn is_leader(&self) -> bool {
        self.state.read().expect("leadership lock").role.is_leader()
    }

    pub fn current_term(&self) -> u64 {
        self.state.read().expect("leadership lock").term
    }

    pub fn leader_addr(&self) -> Option<String> {
        let guard = self.state.read().expect("leadership lock");
        match &guard.role {
            NodeRole::Leader { .. } => self.self_advertise_addr.clone(),
            NodeRole::Follower { leader_addr, .. } => leader_addr.clone(),
            NodeRole::Electing { .. } => None,
        }
    }

    pub fn leader_id(&self) -> Option<NodeId> {
        let guard = self.state.read().expect("leadership lock");
        match &guard.role {
            NodeRole::Leader { .. } => Some(self.self_node.node_id.clone()),
            NodeRole::Follower { leader_id, .. } => Some(leader_id.clone()),
            NodeRole::Electing { .. } => None,
        }
    }

    pub fn configured_peer_addrs(&self) -> Vec<String> {
        self.state
            .read()
            .expect("leadership lock")
            .configured_peer_addrs
            .clone()
    }

    pub fn merge_discovered_peer_addrs(&self, addrs: Vec<String>) {
        let mut guard = self.state.write().expect("leadership lock");
        let self_norm = self
            .self_advertise_addr
            .as_deref()
            .map(normalize_addr);
        for addr in addrs {
            let norm = normalize_addr(&addr);
            if norm.is_empty() || self_norm.as_deref() == Some(norm.as_str()) {
                continue;
            }
            if !guard.configured_peer_addrs.iter().any(|a| normalize_addr(a) == norm) {
                guard.configured_peer_addrs.push(norm);
            }
        }
    }

    /// Remove a configured peer by URL, node ID, or label. Returns the removed peer summary if found.
    pub fn remove_peer(&self, addr_or_node: &str) -> Option<String> {
        let needle = normalize_addr(addr_or_node);
        if needle.is_empty() {
            return None;
        }
        let mut guard = self.state.write().expect("leadership lock");
        let matched_node = guard
            .peers_by_id
            .values()
            .find(|p| {
                p.node_id.as_str().eq_ignore_ascii_case(&needle)
                    || p.label.eq_ignore_ascii_case(&needle)
                    || normalize_addr(&p.advertise_addr) == needle
            })
            .cloned();

        let mut removed_any = false;
        let before_len = guard.configured_peer_addrs.len();
        guard.configured_peer_addrs.retain(|a| {
            let norm = normalize_addr(a);
            let matches_raw = norm == needle;
            let matches_peer = matched_node
                .as_ref()
                .is_some_and(|p| normalize_addr(&p.advertise_addr) == norm);
            !(matches_raw || matches_peer)
        });
        if guard.configured_peer_addrs.len() != before_len {
            removed_any = true;
        }

        if let Some(peer) = matched_node {
            guard.peers_by_id.remove(&peer.node_id);
            guard.online_nodes.remove(&peer.node_id);
            let norm = normalize_addr(&peer.advertise_addr);
            guard.peers_by_addr.remove(&norm);
            return Some(format!("{} ({})", peer.label, peer.advertise_addr));
        }
        if removed_any {
            guard.peers_by_addr.remove(&needle);
            return Some(needle);
        }
        None
    }

    /// Snapshot all known cluster nodes (self first, then peers sorted online-first by label)
    /// as compact [`ClusterNodeSummary`] records for Categorizer, System Ops, and PM context.
    pub fn cluster_node_summaries(&self) -> Vec<ClusterNodeSummary> {
        let guard = self.state.read().expect("leadership lock");
        let mut out = Vec::with_capacity(1 + guard.peers_by_id.len());
        out.push(ClusterNodeSummary {
            node_id: self.self_node.node_id.to_string(),
            label: self.self_node.label.clone(),
            role: guard.role.as_str().to_string(),
            online: true,
            is_local: true,
            os: guard.self_platform.os.clone(),
            environment: guard.self_platform.environment.clone(),
            arch: guard.self_platform.arch.clone(),
            capabilities: guard.self_platform.capabilities.clone(),
            harnesses: guard.self_harnesses.clone(),
            advertise_addr: self.self_advertise_addr.clone(),
        });
        let mut peers: Vec<&PeerInfo> = guard.peers_by_id.values().collect();
        peers.sort_by(|a, b| {
            b.online
                .cmp(&a.online)
                .then_with(|| a.label.cmp(&b.label))
                .then_with(|| a.node_id.cmp(&b.node_id))
        });
        for p in peers {
            if p.node_id == self.self_node.node_id {
                continue;
            }
            out.push(ClusterNodeSummary {
                node_id: p.node_id.to_string(),
                label: p.label.clone(),
                role: p.role.clone(),
                online: p.online,
                is_local: false,
                os: p.platform.os.clone(),
                environment: p.platform.environment.clone(),
                arch: p.platform.arch.clone(),
                capabilities: p.platform.capabilities.clone(),
                harnesses: p.harnesses.clone(),
                advertise_addr: (!p.advertise_addr.is_empty()).then(|| p.advertise_addr.clone()),
            });
        }
        out
    }

    pub fn total_known_nodes(&self) -> usize {
        let guard = self.state.read().expect("leadership lock");
        let peer_count = guard.configured_peer_addrs.len().max(guard.peers_by_id.len());
        1 + peer_count
    }

    pub fn effective_failover_policy(&self) -> FailoverPolicy {
        match self.failover_policy {
            FailoverPolicy::Auto => {
                if self.total_known_nodes() <= 2 {
                    FailoverPolicy::Availability
                } else {
                    FailoverPolicy::Quorum
                }
            }
            explicit => explicit,
        }
    }

    /// True if enough time elapsed without hearing from the current leader to start an election.
    pub fn election_timeout_elapsed(&self, timeout: Duration) -> bool {
        let guard = self.state.read().expect("leadership lock");
        if guard.role.is_leader() {
            return false;
        }
        guard.last_leader_contact.elapsed() >= timeout
    }

    /// Build a `PeerVoteRequest` for a new election term (`term + 1`), voting for self.
    pub fn begin_election(&self, my_cursor: EventCursor) -> PeerVoteRequest {
        let mut guard = self.state.write().expect("leadership lock");
        guard.term += 1;
        let term = guard.term;
        guard.voted_for = Some(self.self_node.node_id.clone());
        guard.role = NodeRole::Electing { term };
        guard.last_leader_contact = Instant::now();
        let _ = self
            .store
            .save_election_state(term, Some(&self.self_node.node_id));

        PeerVoteRequest {
            term,
            candidate_id: self.self_node.node_id.clone(),
            candidate_label: self.self_node.label.clone(),
            candidate_addr: self.self_advertise_addr.clone().unwrap_or_default(),
            last_cursor: my_cursor,
            priority: deterministic_priority(&self.self_node.node_id),
        }
    }

    /// Evaluate votes collected during `election_term` and promote to `Leader` if allowed by policy.
    /// Returns `Some(term)` when this node freshly transitions into `Leader`.
    pub fn complete_election(
        &self,
        election_term: u64,
        votes_granted: usize,
        reachable_peers: usize,
        highest_seen_term: u64,
    ) -> Option<u64> {
        let policy = self.effective_failover_policy();
        let total_nodes = self.total_known_nodes();
        let mut guard = self.state.write().expect("leadership lock");

        if highest_seen_term > guard.term {
            guard.term = highest_seen_term;
            guard.voted_for = None;
            guard.role = NodeRole::Electing {
                term: highest_seen_term,
            };
            let _ = self.store.save_election_state(guard.term, None);
            return None;
        }
        if guard.term != election_term || !matches!(guard.role, NodeRole::Electing { .. }) {
            return None;
        }

        let won = match policy {
            FailoverPolicy::Quorum => votes_granted * 2 > total_nodes,
            FailoverPolicy::Availability | FailoverPolicy::Auto => {
                // Win if we hold global majority OR all other peers are unreachable/down
                // OR we hold majority of currently reachable nodes (survivor failover!).
                votes_granted * 2 > total_nodes
                    || reachable_peers == 0
                    || votes_granted * 2 > (reachable_peers + 1)
            }
        };

        if won {
            guard.role = NodeRole::Leader {
                term: election_term,
                elected_at: Utc::now(),
            };
            guard.last_leader_contact = Instant::now();
            Some(election_term)
        } else {
            None
        }
    }

    /// Handle an incoming `PeerVoteRequest` from another peer.
    pub fn handle_vote_request(
        &self,
        req: PeerVoteRequest,
        my_cursor: EventCursor,
    ) -> PeerVoteResponse {
        let mut guard = self.state.write().expect("leadership lock");

        if req.term < guard.term {
            let (cur_id, cur_addr) = match &guard.role {
                NodeRole::Leader { .. } => (
                    Some(self.self_node.node_id.clone()),
                    self.self_advertise_addr.clone(),
                ),
                NodeRole::Follower {
                    leader_id,
                    leader_addr,
                    ..
                } => (Some(leader_id.clone()), leader_addr.clone()),
                NodeRole::Electing { .. } => (None, None),
            };
            return PeerVoteResponse {
                term: guard.term,
                vote_granted: false,
                voter_id: self.self_node.node_id.clone(),
                voter_label: self.self_node.label.clone(),
                current_leader_id: cur_id,
                current_leader_addr: cur_addr,
            };
        }

        if req.term > guard.term {
            guard.term = req.term;
            guard.voted_for = None;
            guard.role = NodeRole::Electing { term: req.term };
        }

        let can_vote = !guard.role.is_leader()
            && guard
                .voted_for
                .as_ref()
                .is_none_or(|v| v == &req.candidate_id);
        let candidate_up_to_date =
            req.last_cursor.seq > my_cursor.seq
                || (req.last_cursor.seq == my_cursor.seq
                    && req.last_cursor.term >= my_cursor.term);

        let vote_granted = can_vote && candidate_up_to_date;
        if vote_granted {
            guard.voted_for = Some(req.candidate_id.clone());
            guard.last_leader_contact = Instant::now();
            let _ = self
                .store
                .save_election_state(guard.term, guard.voted_for.as_ref());
        } else {
            let _ = self
                .store
                .save_election_state(guard.term, guard.voted_for.as_ref());
        }

        if !req.candidate_addr.is_empty() {
            let addr = normalize_addr(&req.candidate_addr);
            guard
                .peers_by_addr
                .insert(addr.clone(), req.candidate_id.clone());
            guard.online_nodes.insert(req.candidate_id.clone());
            guard
                .peers_by_id
                .entry(req.candidate_id.clone())
                .and_modify(|p| {
                    p.online = true;
                    p.last_seen_at = Utc::now();
                    p.advertise_addr = addr.clone();
                })
                .or_insert_with(|| PeerInfo {
                    node_id: req.candidate_id.clone(),
                    label: req.candidate_label.clone(),
                    advertise_addr: addr,
                    role: "electing".to_string(),
                    term: req.term,
                    online: true,
                    last_seen_at: Utc::now(),
                    last_applied_seq: req.last_cursor.seq,
                    harnesses: Vec::new(),
                    mesh_provider: None,
                    platform: NodePlatform::default(),
                });
        }

        PeerVoteResponse {
            term: guard.term,
            vote_granted,
            voter_id: self.self_node.node_id.clone(),
            voter_label: self.self_node.label.clone(),
            current_leader_id: None,
            current_leader_addr: None,
        }
    }

    /// Handle an incoming Leader heartbeat. Returns `(response, leadership_changed)`.
    pub fn handle_heartbeat(
        &self,
        req: PeerHeartbeatRequest,
        my_applied_cursor: EventCursor,
        my_mesh_provider: Option<MeshProviderKind>,
    ) -> (PeerHeartbeatResponse, bool) {
        let mut guard = self.state.write().expect("leadership lock");
        let accepted = req.term >= guard.term;
        let mut role_changed = false;

        if accepted {
            let prev_leader = match &guard.role {
                NodeRole::Follower { leader_id, .. } => Some(leader_id.clone()),
                NodeRole::Leader { .. } => Some(self.self_node.node_id.clone()),
                NodeRole::Electing { .. } => None,
            };
            let prev_term = guard.term;
            if req.term > guard.term {
                guard.term = req.term;
                guard.voted_for = None;
                let _ = self.store.save_election_state(guard.term, None);
            }
            let leader_addr = if req.leader_addr.trim().is_empty() {
                None
            } else {
                Some(normalize_addr(&req.leader_addr))
            };
            guard.role = NodeRole::Follower {
                term: req.term,
                leader_id: req.leader_id.clone(),
                leader_label: req.leader_label.clone(),
                leader_addr: leader_addr.clone(),
            };
            guard.last_leader_contact = Instant::now();
            role_changed = prev_leader.as_ref() != Some(&req.leader_id) || prev_term != req.term;

            guard.online_nodes.insert(req.leader_id.clone());
            if let Some(addr) = leader_addr.clone() {
                guard
                    .peers_by_addr
                    .insert(addr.clone(), req.leader_id.clone());
                if !guard
                    .configured_peer_addrs
                    .iter()
                    .any(|a| normalize_addr(a) == addr)
                    && self
                        .self_advertise_addr
                        .as_deref()
                        .map(normalize_addr)
                        .as_deref()
                        != Some(addr.as_str())
                {
                    guard.configured_peer_addrs.push(addr.clone());
                }
            }
            guard.peers_by_id.insert(
                req.leader_id.clone(),
                PeerInfo {
                    node_id: req.leader_id.clone(),
                    label: req.leader_label,
                    advertise_addr: leader_addr.unwrap_or_default(),
                    role: "leader".to_string(),
                    term: req.term,
                    online: true,
                    last_seen_at: Utc::now(),
                    last_applied_seq: req.head_cursor.seq,
                    harnesses: req.leader_harnesses,
                    mesh_provider: req.mesh_provider,
                    platform: req.leader_platform,
                },
            );

            // Merge transitive peer list from leader.
            for p in req.known_peers {
                if p.node_id == self.self_node.node_id || p.node_id == req.leader_id {
                    continue;
                }
                if p.online {
                    guard.online_nodes.insert(p.node_id.clone());
                } else {
                    guard.online_nodes.remove(&p.node_id);
                }
                if !p.advertise_addr.is_empty() {
                    let norm = normalize_addr(&p.advertise_addr);
                    guard.peers_by_addr.insert(norm, p.node_id.clone());
                }
                guard.peers_by_id.insert(p.node_id.clone(), p);
            }
        }

        let resp = PeerHeartbeatResponse {
            term: guard.term,
            accepted,
            follower_id: self.self_node.node_id.clone(),
            follower_label: self.self_node.label.clone(),
            last_applied_cursor: my_applied_cursor,
            follower_harnesses: guard.self_harnesses.clone(),
            mesh_provider: my_mesh_provider,
            follower_platform: guard.self_platform.clone(),
        };
        (resp, role_changed)
    }

    /// Build a heartbeat request when this node is currently `Leader`.
    pub fn build_heartbeat_request(
        &self,
        head_cursor: EventCursor,
        mesh_provider: Option<MeshProviderKind>,
        state_epoch: u64,
    ) -> Option<PeerHeartbeatRequest> {
        let guard = self.state.read().expect("leadership lock");
        if !guard.role.is_leader() {
            return None;
        }
        Some(PeerHeartbeatRequest {
            term: guard.term,
            leader_id: self.self_node.node_id.clone(),
            leader_label: self.self_node.label.clone(),
            leader_addr: self.self_advertise_addr.clone().unwrap_or_default(),
            head_cursor,
            known_peers: guard.peers_by_id.values().cloned().collect(),
            leader_harnesses: guard.self_harnesses.clone(),
            mesh_provider,
            leader_platform: guard.self_platform.clone(),
            state_epoch,
        })
    }

    /// Record a successful heartbeat acknowledgment from a follower peer.
    /// Returns `(changed_peer, stepped_down_to_higher_term)`.
    pub fn record_peer_heartbeat_ack(
        &self,
        peer_addr: &str,
        ack: PeerHeartbeatResponse,
    ) -> (Option<PeerInfo>, bool) {
        let mut guard = self.state.write().expect("leadership lock");
        let addr = normalize_addr(peer_addr);
        let mut stepped_down = false;

        if ack.term > guard.term {
            guard.term = ack.term;
            guard.voted_for = None;
            guard.role = NodeRole::Electing { term: ack.term };
            guard.last_leader_contact = Instant::now();
            let _ = self.store.save_election_state(guard.term, None);
            stepped_down = true;
        }

        let was_online = guard
            .peers_by_id
            .get(&ack.follower_id)
            .is_some_and(|p| p.online);
        guard.online_nodes.insert(ack.follower_id.clone());
        guard
            .peers_by_addr
            .insert(addr.clone(), ack.follower_id.clone());

        let info = PeerInfo {
            node_id: ack.follower_id.clone(),
            label: ack.follower_label,
            advertise_addr: addr,
            role: if ack.accepted {
                "follower".to_string()
            } else {
                "peer".to_string()
            },
            term: ack.term,
            online: true,
            last_seen_at: Utc::now(),
            last_applied_seq: ack.last_applied_cursor.seq,
            harnesses: ack.follower_harnesses,
            mesh_provider: ack.mesh_provider,
            platform: ack.follower_platform,
        };
        guard
            .peers_by_id
            .insert(ack.follower_id.clone(), info.clone());
        let changed = if !was_online { Some(info) } else { None };
        (changed, stepped_down)
    }

    /// Mark a peer address unreachable/offline. Returns `Some(PeerInfo)` if it transitioned from online -> offline.
    pub fn mark_peer_addr_offline(&self, peer_addr: &str) -> Option<PeerInfo> {
        let mut guard = self.state.write().expect("leadership lock");
        let norm = normalize_addr(peer_addr);
        let node_id = guard.peers_by_addr.get(&norm).cloned()?;
        guard.online_nodes.remove(&node_id);
        let entry = guard.peers_by_id.get_mut(&node_id)?;
        if entry.online {
            entry.online = false;
            return Some(entry.clone());
        }
        None
    }

    /// Mark a specific node ID offline (e.g. when a leader dies and a follower promotes itself).
    pub fn mark_node_offline(&self, node_id: &NodeId) -> Option<PeerInfo> {
        if node_id == &self.self_node.node_id {
            return None;
        }
        let mut guard = self.state.write().expect("leadership lock");
        guard.online_nodes.remove(node_id);
        let entry = guard.peers_by_id.get_mut(node_id)?;
        if entry.online {
            entry.online = false;
            return Some(entry.clone());
        }
        None
    }

    /// Resolve a user-supplied worker identifier (either a peer's `NodeId` OR human `label` like
    /// `"archlinux-wsl"`, or `"local"`) into its canonical `WorkerId`.
    pub fn resolve_worker_id(&self, raw: Option<&str>) -> WorkerId {
        let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return WorkerId::new(self.self_node.node_id.as_str());
        };
        if trimmed.eq_ignore_ascii_case("local")
            || trimmed == self.self_node.node_id.as_str()
            || trimmed.eq_ignore_ascii_case(&self.self_node.label)
        {
            return WorkerId::new(self.self_node.node_id.as_str());
        }
        let guard = self.state.read().expect("leadership lock");
        if let Some(peer) = guard
            .peers_by_id
            .values()
            .find(|p| p.node_id.as_str() == trimmed || p.label.eq_ignore_ascii_case(trimmed))
        {
            return WorkerId::new(peer.node_id.as_str());
        }
        WorkerId::new(trimmed)
    }

    /// Compute the live availability status for a project's bound workspace host.
    pub fn workspace_host_status(&self, worker_id: Option<&WorkerId>) -> WorkspaceHostStatus {
        let Some(wid) = worker_id else {
            return WorkspaceHostStatus::Unbound;
        };
        if wid.is_local()
            || wid.as_str() == self.self_node.node_id.as_str()
            || wid.as_str().eq_ignore_ascii_case(&self.self_node.label)
        {
            return WorkspaceHostStatus::Online {
                host_id: self.self_node.node_id.clone(),
            };
        }
        let guard = self.state.read().expect("leadership lock");
        let resolved_node = guard
            .peers_by_id
            .values()
            .find(|p| {
                p.node_id.as_str() == wid.as_str() || p.label.eq_ignore_ascii_case(wid.as_str())
            })
            .map(|p| p.node_id.clone())
            .unwrap_or_else(|| NodeId::new(wid.as_str()));
        if guard.online_nodes.contains(&resolved_node) {
            WorkspaceHostStatus::Online {
                host_id: resolved_node,
            }
        } else {
            WorkspaceHostStatus::HostOffline {
                host_id: resolved_node,
                reason: "workspace host peer is offline or unreachable".to_string(),
            }
        }
    }

    /// True if `worker_id` resolves to *this* daemon host (either `"local"` alias or matching `self_node`).
    pub fn is_self_worker(&self, worker_id: &WorkerId) -> bool {
        worker_id.is_local() || worker_id.as_str() == self.self_node.node_id.as_str()
    }

    /// Snapshot full [`ClusterStatus`] for `GET /v1/cluster` and `GetClusterStatus`.
    pub fn cluster_status(
        &self,
        head_cursor: EventCursor,
        mesh: MeshLocalEndpoint,
    ) -> ClusterStatus {
        let guard = self.state.read().expect("leadership lock");
        let mut peers: Vec<PeerInfo> = guard.peers_by_id.values().cloned().collect();
        peers.sort_by(|a, b| a.node_id.cmp(&b.node_id));
        let (leader_id, leader_addr) = match &guard.role {
            NodeRole::Leader { .. } => (
                Some(self.self_node.node_id.clone()),
                self.self_advertise_addr.clone(),
            ),
            NodeRole::Follower {
                leader_id,
                leader_addr,
                ..
            } => (Some(leader_id.clone()), leader_addr.clone()),
            NodeRole::Electing { .. } => (None, None),
        };
        ClusterStatus {
            self_node: self.self_node.clone(),
            role: guard.role.clone(),
            term: guard.term,
            failover_policy: self.failover_policy,
            leader_id,
            leader_addr,
            self_advertise_addr: self.self_advertise_addr.clone(),
            head_cursor,
            mesh,
            self_platform: guard.self_platform.clone(),
            self_harnesses: guard.self_harnesses.clone(),
            peers,
        }
    }
}

fn normalize_addr(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_string()
}

fn deterministic_priority(node_id: &NodeId) -> u32 {
    let mut hash: u32 = 2166136261;
    for b in node_id.as_str().as_bytes() {
        hash ^= *b as u32;
        hash = hash.wrapping_mul(16777619);
    }
    hash
}
