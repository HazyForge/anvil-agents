//! Symmetric peer leadership & failover controller (`SingleNode` and multi-host `PeerCluster`).
//!
//! Single-node daemons immediately act as `Leader { term: 1 }` with zero external services.
//! Multi-node clusters elect one Leader via term/log-freshness voting + heartbeat leases,
//! supporting both:
//! - `Availability` failover (default for 1–2 node personal setups so a surviving host promotes
//!   itself when its peer goes down and keeps running with what it has left), and
//! - `Quorum` failover (default for 3+ node clusters).

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use anvil_projects::{ClusterNodeSummary, WorkerId};
use anvil_protocol::{
    ClusterHealthState, ClusterStatus, EventCursor, FailoverPolicy, MeshLocalEndpoint,
    MeshProviderKind, NodeBuildInfo, NodeId, NodeIdentity, NodePlatform, NodeRole,
    PeerAnnounceRequest, PeerAnnounceResponse, PeerHeartbeatRequest, PeerHeartbeatResponse,
    PeerInfo, PeerUpdateNodeStatus, PeerVoteRequest, PeerVoteResponse, ReconciliationSummaryDto,
    WorkspaceHostStatus,
};
use chrono::{DateTime, Utc};

use crate::event_log::DaemonStore;

const DEFAULT_LEADER_LEASE_DURATION: Duration = Duration::from_secs(4);

#[derive(Debug)]
struct LeadershipState {
    role: NodeRole,
    term: u64,
    voted_for: Option<NodeId>,
    last_leader_contact: Instant,
    lease_valid_until: Option<Instant>,
    lease_valid_until_utc: Option<DateTime<Utc>>,
    missed_quorum_rounds: u32,
    cluster_health: ClusterHealthState,
    degraded_reason: Option<String>,
    pending_reconciliation: Option<ReconciliationSummaryDto>,
    /// True after winning an election until takeover lease/worker ownership reconciliation finishes (ANV-27).
    reconciling_takeover: bool,
    /// True once graceful daemon shutdown begins so no new mutations/elections start while
    /// teardown events finish committing and replicate to online followers.
    draining_shutdown: bool,
    peers_by_id: HashMap<NodeId, PeerInfo>,
    peers_by_addr: HashMap<String, NodeId>,
    configured_peer_addrs: Vec<String>,
    self_harnesses: Vec<String>,
    self_platform: NodePlatform,
    self_build: Option<NodeBuildInfo>,
    self_update_status: Option<PeerUpdateNodeStatus>,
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
        let is_non_voting = self_platform.is_non_voting();
        let single_node = configured_peer_addrs.is_empty() && !is_non_voting;
        let persisted_reconciliation = if single_node || is_non_voting {
            let _ = store.save_pending_reconciliation(None);
            None
        } else {
            store.load_pending_reconciliation().ok().flatten()
        };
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

        let initial_voted_for = if single_node {
            Some(self_node.node_id.clone())
        } else {
            persisted_vote
        };
        let (initial_health, initial_degraded_reason) = match persisted_reconciliation.as_ref() {
            Some(rec) => (ClusterHealthState::Reconciling, Some(rec.reason.clone())),
            None => (ClusterHealthState::Healthy, None),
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
                lease_valid_until: None,
                lease_valid_until_utc: None,
                missed_quorum_rounds: 0,
                cluster_health: initial_health,
                degraded_reason: initial_degraded_reason,
                pending_reconciliation: persisted_reconciliation,
                reconciling_takeover: false,
                draining_shutdown: false,
                peers_by_id: HashMap::new(),
                peers_by_addr: HashMap::new(),
                configured_peer_addrs,
                self_harnesses,
                self_platform,
                self_build: None,
                self_update_status: None,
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
        let guard = self.state.read().expect("leadership lock");
        !guard.self_platform.is_non_voting() && guard.role.is_leader()
    }

    /// True when this daemon runs in isolated Sandbox Node mode (non-voting observer,
    /// explicit-only placement, never eligible for leadership).
    pub fn is_sandbox(&self) -> bool {
        self.state
            .read()
            .expect("leadership lock")
            .self_platform
            .is_sandbox()
    }

    /// True when this daemon runs as a permanent non-voting worker peer (`--worker-only`).
    pub fn is_worker_only(&self) -> bool {
        self.state
            .read()
            .expect("leadership lock")
            .self_platform
            .is_worker_only()
    }

    /// True when this daemon never votes in elections, never becomes Leader, and never replicates
    /// the Leader's control-plane SQLite DBs (`--sandbox` or `--worker-only`).
    pub fn is_non_voting(&self) -> bool {
        self.state
            .read()
            .expect("leadership lock")
            .self_platform
            .is_non_voting()
    }

    /// Elapsed duration since this node last received a Leader heartbeat or election vote update.
    pub fn last_leader_contact_elapsed(&self) -> Duration {
        self.state
            .read()
            .expect("leadership lock")
            .last_leader_contact
            .elapsed()
    }

    /// True if this node is a 3+ voting-node cluster or explicitly configured for `FailoverPolicy::Quorum`,
    /// meaning strict continuing majority quorum is mandatory to elect or remain a writable leader (`ANV-07`).
    /// Non-voting Sandbox nodes are excluded from voting quorum counts so adding/rebooting a sandbox
    /// never disrupts Main cluster availability or leadership.
    pub fn requires_quorum(&self) -> bool {
        let total = self.total_voting_nodes();
        if total <= 1 {
            return false;
        }
        if total >= 3 {
            return true;
        }
        matches!(self.failover_policy, FailoverPolicy::Quorum)
    }

    /// Minimum voting nodes (including self) required for valid leadership authority.
    pub fn quorum_size(&self) -> usize {
        let total = self.total_voting_nodes();
        if total <= 1 {
            1
        } else if self.requires_quorum() {
            (total / 2) + 1
        } else {
            1
        }
    }

    /// Count of voting nodes currently considered online (excluding non-voting worker/Sandbox nodes).
    pub fn reachable_voting_nodes(&self) -> usize {
        let guard = self.state.read().expect("leadership lock");
        let self_vote = usize::from(!guard.self_platform.is_non_voting());
        self_vote
            + guard
                .peers_by_id
                .values()
                .filter(|p| {
                    p.online
                        && p.node_id != self.self_node.node_id
                        && !p.platform.is_non_voting()
                })
                .count()
    }

    /// True ONLY when this node is Leader AND holds valid continuing quorum authority (and has no
    /// unresolved split-brain reconciliation pending). All mutating RPCs and autonomous execution
    /// loops MUST gate on this rather than raw `is_leader()` (`ANV-07`).
    pub fn is_writable_leader(&self) -> bool {
        let requires_quorum = self.requires_quorum();
        let guard = self.state.read().expect("leadership lock");
        if !guard.role.is_leader() {
            return false;
        }
        if guard.pending_reconciliation.is_some()
            || guard.reconciling_takeover
            || guard.draining_shutdown
        {
            return false;
        }
        if matches!(
            guard.cluster_health,
            ClusterHealthState::PartitionedSuspended
                | ClusterHealthState::DegradedNoQuorum
                | ClusterHealthState::Reconciling
        ) {
            return false;
        }
        if requires_quorum {
            match guard.lease_valid_until {
                Some(until) => Instant::now() <= until,
                None => false,
            }
        } else {
            true
        }
    }

    /// True when this node holds leadership (even during the brief pre-dispatch takeover
    /// reconciliation phase before `is_writable_leader()` opens to normal writes).
    pub fn is_leader_for_takeover_reconciliation(&self) -> bool {
        let guard = self.state.read().expect("leadership lock");
        guard.role.is_leader() && guard.pending_reconciliation.is_none()
    }

    /// Block autonomous execution & mutating writes while takeover ownership reconciliation runs (ANV-27).
    pub fn set_takeover_reconciliation(&self, active: bool) {
        let mut guard = self.state.write().expect("leadership lock");
        guard.reconciling_takeover = active;
    }

    pub fn is_reconciling_takeover(&self) -> bool {
        self.state
            .read()
            .expect("leadership lock")
            .reconciling_takeover
    }

    /// Enter graceful shutdown drain mode: rejects new mutating RPCs and elections while keeping
    /// existing leadership intact long enough for teardown events to replicate to online followers.
    pub fn set_draining_shutdown(&self, draining: bool) {
        let mut guard = self.state.write().expect("leadership lock");
        guard.draining_shutdown = draining;
    }

    pub fn is_draining_shutdown(&self) -> bool {
        self.state
            .read()
            .expect("leadership lock")
            .draining_shutdown
    }

    /// Return advertise addresses of online voting peers whose `last_applied_seq < target_seq`.
    pub fn lagging_online_voting_peer_addrs(&self, target_seq: u64) -> Vec<String> {
        let guard = self.state.read().expect("leadership lock");
        guard
            .peers_by_id
            .values()
            .filter(|p| {
                p.online
                    && p.node_id != self.self_node.node_id
                    && !p.platform.is_non_voting()
                    && p.last_applied_seq < target_seq
                    && !p.advertise_addr.trim().is_empty()
            })
            .map(|p| p.advertise_addr.clone())
            .collect()
    }

    /// Lowest `last_applied_seq` among currently online voting peers (used to protect
    /// unreplicated tail events from periodic event-log retention pruning).
    pub fn min_online_voting_peer_seq(&self) -> Option<u64> {
        let guard = self.state.read().expect("leadership lock");
        guard
            .peers_by_id
            .values()
            .filter(|p| {
                p.online
                    && p.node_id != self.self_node.node_id
                    && !p.platform.is_non_voting()
                    && p.last_applied_seq > 0
            })
            .map(|p| p.last_applied_seq)
            .min()
    }

    /// Current cluster health state (`Healthy`, `DegradedNoQuorum`, `PartitionedSuspended`, `Reconciling`).
    pub fn cluster_health(&self) -> ClusterHealthState {
        let requires_quorum = self.requires_quorum();
        let guard = self.state.read().expect("leadership lock");
        if guard.pending_reconciliation.is_some() {
            return ClusterHealthState::Reconciling;
        }
        if requires_quorum
            && guard.role.is_leader()
            && guard.lease_valid_until.is_none_or(|until| Instant::now() > until)
        {
            return ClusterHealthState::PartitionedSuspended;
        }
        guard.cluster_health
    }

    /// Check if this leader's continuing quorum lease has expired and step down immediately if so.
    /// Returns `true` when this call stepped down from `Leader`.
    pub fn enforce_leader_lease(&self) -> bool {
        if !self.requires_quorum() {
            return false;
        }
        let total = self.total_voting_nodes();
        let quorum = self.quorum_size();
        let mut guard = self.state.write().expect("leadership lock");
        if !guard.role.is_leader() {
            return false;
        }
        let expired = guard
            .lease_valid_until
            .is_none_or(|until| Instant::now() > until);
        if !expired {
            return false;
        }
        let reachable = usize::from(!guard.self_platform.is_non_voting())
            + guard
                .peers_by_id
                .values()
                .filter(|p| {
                    p.online
                        && p.node_id != self.self_node.node_id
                        && !p.platform.is_non_voting()
                })
                .count();
        guard.role = NodeRole::Electing { term: guard.term };
        guard.lease_valid_until = None;
        guard.lease_valid_until_utc = None;
        guard.cluster_health = ClusterHealthState::PartitionedSuspended;
        guard.degraded_reason = Some(format!(
            "Leader lease expired without quorum ({reachable}/{total} voting nodes reachable, need {quorum}); writes and conflicting execution suspended"
        ));
        true
    }

    /// Record the outcome of one Leader heartbeat round to enforce continuing quorum authority (`ANV-07`).
    ///
    /// `acks_including_self` is `1 + number of peers that accepted the heartbeat in our current term`.
    /// Returns `(stepped_down, health_changed)`.
    pub fn record_leader_heartbeat_round(
        &self,
        acks_including_self: usize,
        lease_duration: Duration,
    ) -> (bool, bool) {
        let total = self.total_voting_nodes();
        let quorum = self.quorum_size();
        let requires_quorum = self.requires_quorum();
        let lease_dur = lease_duration.max(Duration::from_millis(400));

        let mut guard = self.state.write().expect("leadership lock");
        if !guard.role.is_leader() {
            return (false, false);
        }

        let prev_health = guard.cluster_health;
        if !requires_quorum || acks_including_self >= quorum {
            guard.missed_quorum_rounds = 0;
            guard.lease_valid_until = Some(Instant::now() + lease_dur);
            guard.lease_valid_until_utc =
                chrono::Duration::from_std(lease_dur).ok().map(|d| Utc::now() + d);
            if guard.pending_reconciliation.is_none() {
                guard.cluster_health = ClusterHealthState::Healthy;
                guard.degraded_reason = None;
            }
            return (false, guard.cluster_health != prev_health);
        }

        // Quorum was NOT reached in this heartbeat round!
        guard.missed_quorum_rounds = guard.missed_quorum_rounds.saturating_add(1);
        let lease_expired = guard
            .lease_valid_until
            .is_none_or(|until| Instant::now() > until);
        if lease_expired || guard.missed_quorum_rounds >= 2 {
            guard.role = NodeRole::Electing { term: guard.term };
            guard.lease_valid_until = None;
            guard.lease_valid_until_utc = None;
            guard.cluster_health = ClusterHealthState::PartitionedSuspended;
            guard.degraded_reason = Some(format!(
                "Lost continuing quorum authority ({acks_including_self}/{total} reachable, need {quorum}); stepped down and suspended writes"
            ));
            return (true, true);
        }

        // First missed round before lease expires: warn degraded but don't renew lease.
        guard.degraded_reason = Some(format!(
            "Quorum heartbeat degraded ({acks_including_self}/{total} reachable, need {quorum}); lease expiring"
        ));
        (false, false)
    }

    /// Record pending split-brain / partition divergence requiring explicit operator reconciliation (`ANV-07`).
    pub fn set_pending_reconciliation(&self, summary: ReconciliationSummaryDto) {
        let mut guard = self.state.write().expect("leadership lock");
        guard.cluster_health = ClusterHealthState::Reconciling;
        guard.degraded_reason = Some(summary.reason.clone());
        let _ = self.store.save_pending_reconciliation(Some(&summary));
        guard.pending_reconciliation = Some(summary);
    }

    /// Atomically record pending split-brain divergence ONLY if this node is still a non-leader
    /// whose term has not moved past `summary.leader_term` and no reconciliation is already pending.
    /// Prevents slow follower divergence checks from racing with a newer Leader election and freezing
    /// the newly elected Leader (`ANV-07`).
    pub fn try_set_pending_reconciliation_if_follower(
        &self,
        summary: ReconciliationSummaryDto,
    ) -> bool {
        let mut guard = self.state.write().expect("leadership lock");
        if guard.role.is_leader()
            || guard.term > summary.leader_term
            || guard.pending_reconciliation.is_some()
        {
            return false;
        }
        guard.cluster_health = ClusterHealthState::Reconciling;
        guard.degraded_reason = Some(summary.reason.clone());
        let _ = self.store.save_pending_reconciliation(Some(&summary));
        guard.pending_reconciliation = Some(summary);
        true
    }

    /// Attach a captured recovery backup snapshot ID to an already-armed pending reconciliation
    /// summary, verifying that the pending divergence still matches `(local_term, local_seq, leader_id)`.
    pub fn attach_reconciliation_backup_snapshot(
        &self,
        local_term: u64,
        local_seq: u64,
        leader_id: &NodeId,
        snapshot_id: String,
    ) -> bool {
        let mut guard = self.state.write().expect("leadership lock");
        if let Some(ref mut pending) = guard.pending_reconciliation
            && pending.local_term == local_term
            && pending.local_seq == local_seq
            && &pending.leader_id == leader_id
            && pending.recovery_snapshot_id.is_none()
        {
            pending.recovery_snapshot_id = Some(snapshot_id);
            let _ = self.store.save_pending_reconciliation(Some(pending));
            return true;
        }
        false
    }

    pub fn pending_reconciliation(&self) -> Option<ReconciliationSummaryDto> {
        self.state
            .read()
            .expect("leadership lock")
            .pending_reconciliation
            .clone()
    }

    pub fn clear_pending_reconciliation(&self) {
        let mut guard = self.state.write().expect("leadership lock");
        guard.pending_reconciliation = None;
        let _ = self.store.save_pending_reconciliation(None);
        if guard.cluster_health == ClusterHealthState::Reconciling
            || guard.role.is_leader()
            || matches!(guard.role, NodeRole::Follower { .. })
        {
            guard.cluster_health = ClusterHealthState::Healthy;
            guard.degraded_reason = None;
        }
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
            sandbox: guard.self_platform.is_sandbox(),
            sandbox_root: guard.self_platform.sandbox_root.clone(),
            telemetry: anvil_projects::NodePlacementTelemetry {
                physical_host_id: guard.self_platform.physical_host_id.clone(),
                ready_harnesses: guard.self_platform.ready_harnesses.clone(),
                ..Default::default()
            },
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
                sandbox: p.platform.is_sandbox(),
                sandbox_root: p.platform.sandbox_root.clone(),
                telemetry: anvil_projects::NodePlacementTelemetry {
                    physical_host_id: p.platform.physical_host_id.clone(),
                    ready_harnesses: p.platform.ready_harnesses.clone(),
                    ..Default::default()
                },
            });
        }
        out
    }

    pub fn total_known_nodes(&self) -> usize {
        let guard = self.state.read().expect("leadership lock");
        let peer_count = guard.configured_peer_addrs.len().max(guard.peers_by_id.len());
        1 + peer_count
    }

    /// Total voting nodes participating in Raft elections & quorum (excludes non-voting worker/Sandbox nodes).
    pub fn total_voting_nodes(&self) -> usize {
        let guard = self.state.read().expect("leadership lock");
        let self_vote = usize::from(!guard.self_platform.is_non_voting());
        let known_voting_peers = guard
            .peers_by_id
            .values()
            .filter(|p| p.node_id != self.self_node.node_id && !p.platform.is_non_voting())
            .count();
        let uncontacted_configured_peers = guard
            .configured_peer_addrs
            .iter()
            .filter(|addr| {
                let norm = normalize_addr(addr);
                !guard.peers_by_addr.contains_key(&norm)
            })
            .count();
        self_vote + known_voting_peers + uncontacted_configured_peers
    }

    /// Record that a peer responding to an election vote request is non-voting (`--worker-only` or
    /// `--sandbox`) so `total_voting_nodes()` excludes it immediately even before `/v1/peer/announce`.
    pub fn mark_peer_non_voting(&self, node_id: NodeId, label: String, addr: &str) {
        if node_id == self.self_node.node_id {
            return;
        }
        let mut guard = self.state.write().expect("leadership lock");
        let current_term = guard.term;
        let norm = normalize_addr(addr);
        if !norm.is_empty() {
            guard.peers_by_addr.insert(norm.clone(), node_id.clone());
        }
        guard
            .peers_by_id
            .entry(node_id.clone())
            .and_modify(|p| {
                if !p.platform.is_non_voting() {
                    p.platform.worker_only = true;
                }
                p.online = true;
                p.last_seen_at = Utc::now();
                if !norm.is_empty() {
                    p.advertise_addr = norm.clone();
                }
            })
            .or_insert_with(|| {
                let mut platform = NodePlatform::default();
                platform.worker_only = true;
                PeerInfo {
                    node_id,
                    label,
                    advertise_addr: norm,
                    role: "worker".to_string(),
                    term: current_term,
                    online: true,
                    last_seen_at: Utc::now(),
                    last_applied_seq: 0,
                    harnesses: Vec::new(),
                    mesh_provider: None,
                    platform,
                    build: None,
                    update_status: None,
                }
            });
    }

    pub fn effective_failover_policy(&self) -> FailoverPolicy {
        match self.failover_policy {
            FailoverPolicy::Auto => {
                if self.total_voting_nodes() <= 2 {
                    FailoverPolicy::Availability
                } else {
                    FailoverPolicy::Quorum
                }
            }
            explicit => explicit,
        }
    }

    /// True if enough time elapsed without hearing from the current leader to start an election.
    /// Non-voting nodes (`--sandbox`/`--worker-only`) and nodes with unresolved partition
    /// divergence (`pending_reconciliation`) NEVER start elections.
    pub fn election_timeout_elapsed(&self, timeout: Duration) -> bool {
        let guard = self.state.read().expect("leadership lock");
        if guard.self_platform.is_non_voting()
            || guard.role.is_leader()
            || guard.pending_reconciliation.is_some()
        {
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
        self.complete_election_with_lease(
            election_term,
            votes_granted,
            reachable_peers,
            highest_seen_term,
            DEFAULT_LEADER_LEASE_DURATION,
        )
    }

    /// Evaluate votes collected during `election_term` and grant an initial quorum-backed lease.
    pub fn complete_election_with_lease(
        &self,
        election_term: u64,
        votes_granted: usize,
        reachable_peers: usize,
        highest_seen_term: u64,
        lease_duration: Duration,
    ) -> Option<u64> {
        let policy = self.effective_failover_policy();
        let total_nodes = self.total_voting_nodes();
        let requires_quorum = self.requires_quorum();
        let quorum = self.quorum_size();
        let mut guard = self.state.write().expect("leadership lock");
        if guard.self_platform.is_non_voting()
            || guard.draining_shutdown
            || guard.pending_reconciliation.is_some()
        {
            return None;
        }

        if highest_seen_term > guard.term {
            guard.term = highest_seen_term;
            guard.voted_for = None;
            guard.role = NodeRole::Electing {
                term: highest_seen_term,
            };
            guard.lease_valid_until = None;
            guard.lease_valid_until_utc = None;
            let _ = self.store.save_election_state(guard.term, None);
            return None;
        }
        if guard.term != election_term || !matches!(guard.role, NodeRole::Electing { .. }) {
            return None;
        }

        // ANV-07: In any 3+ node cluster (or explicit Quorum policy), strict majority quorum is
        // unconditionally required so partitioned minorities can NEVER promote a second leader.
        let won = if requires_quorum || matches!(policy, FailoverPolicy::Quorum) {
            votes_granted >= quorum && votes_granted * 2 > total_nodes
        } else {
            // 1–2 node personal Availability/Auto mode: surviving peer may promote itself.
            votes_granted * 2 > total_nodes
                || reachable_peers == 0
                || votes_granted * 2 > (reachable_peers + 1)
        };

        if won {
            let lease_dur = lease_duration.max(Duration::from_millis(400));
            guard.role = NodeRole::Leader {
                term: election_term,
                elected_at: Utc::now(),
            };
            guard.last_leader_contact = Instant::now();
            guard.missed_quorum_rounds = 0;
            guard.lease_valid_until = Some(Instant::now() + lease_dur);
            guard.lease_valid_until_utc =
                chrono::Duration::from_std(lease_dur).ok().map(|d| Utc::now() + d);
            if guard.pending_reconciliation.is_none() {
                guard.cluster_health = ClusterHealthState::Healthy;
                guard.degraded_reason = None;
            }
            Some(election_term)
        } else {
            guard.lease_valid_until = None;
            guard.lease_valid_until_utc = None;
            if requires_quorum && guard.pending_reconciliation.is_none() {
                guard.cluster_health = ClusterHealthState::DegradedNoQuorum;
                guard.degraded_reason = Some(format!(
                    "No majority quorum ({votes_granted}/{total_nodes} votes, need {quorum}); cluster suspended in read-only degraded mode"
                ));
            }
            None
        }
    }

    /// Handle an incoming `PeerVoteRequest` from another peer.
    pub fn handle_vote_request(
        &self,
        req: PeerVoteRequest,
        my_cursor: EventCursor,
    ) -> PeerVoteResponse {
        self.handle_vote_request_with_stepdown(req, my_cursor).0
    }

    /// Handle an incoming `PeerVoteRequest`, also reporting whether this node just stepped down from Leader.
    pub fn handle_vote_request_with_stepdown(
        &self,
        req: PeerVoteRequest,
        my_cursor: EventCursor,
    ) -> (PeerVoteResponse, bool) {
        let mut guard = self.state.write().expect("leadership lock");
        let was_leader = guard.role.is_leader();

        // Non-voting nodes (`--sandbox` / `--worker-only`) NEVER grant election votes or disturb voting quorum.
        if guard.self_platform.is_non_voting() {
            let (cur_id, cur_addr) = match &guard.role {
                NodeRole::Follower {
                    leader_id,
                    leader_addr,
                    ..
                } => (Some(leader_id.clone()), leader_addr.clone()),
                _ => (None, None),
            };
            return (
                PeerVoteResponse {
                    term: guard.term,
                    vote_granted: false,
                    voter_id: self.self_node.node_id.clone(),
                    voter_label: self.self_node.label.clone(),
                    current_leader_id: cur_id,
                    current_leader_addr: cur_addr,
                    voter_non_voting: true,
                },
                false,
            );
        }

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
            return (
                PeerVoteResponse {
                    term: guard.term,
                    vote_granted: false,
                    voter_id: self.self_node.node_id.clone(),
                    voter_label: self.self_node.label.clone(),
                    current_leader_id: cur_id,
                    current_leader_addr: cur_addr,
                    voter_non_voting: false,
                },
                false,
            );
        }

        let mut stepped_down = false;
        if req.term > guard.term {
            guard.term = req.term;
            guard.voted_for = None;
            guard.role = NodeRole::Electing { term: req.term };
            guard.lease_valid_until = None;
            guard.lease_valid_until_utc = None;
            stepped_down = was_leader;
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
                    build: None,
                    update_status: None,
                });
        }

        (
            PeerVoteResponse {
                term: guard.term,
                vote_granted,
                voter_id: self.self_node.node_id.clone(),
                voter_label: self.self_node.label.clone(),
                current_leader_id: None,
                current_leader_addr: None,
                voter_non_voting: false,
            },
            stepped_down,
        )
    }

    /// Handle an incoming Leader heartbeat. Returns `(response, leadership_changed)`.
    pub fn handle_heartbeat(
        &self,
        req: PeerHeartbeatRequest,
        my_applied_cursor: EventCursor,
        my_mesh_provider: Option<MeshProviderKind>,
    ) -> (PeerHeartbeatResponse, bool) {
        let requires_quorum = self.requires_quorum();
        let mut guard = self.state.write().expect("leadership lock");

        // AA-003 / AA-007: In 2-node Availability/Auto mode, prevent a partitioned node with a
        // strictly stale log that self-promoted at `term + 1` from deposing the surviving leader
        // that actually completed work. Bump our term above the stale caller so it steps down
        // and reconciles from us!
        let stale_two_node_takeover = !requires_quorum
            && guard.role.is_leader()
            && req.leader_id != self.self_node.node_id
            && req.term >= guard.term
            && my_applied_cursor.seq > req.head_cursor.seq;

        let accepted = guard.self_platform.is_non_voting()
            || (req.term >= guard.term && !stale_two_node_takeover);
        let mut role_changed = false;

        if stale_two_node_takeover && !guard.self_platform.is_non_voting() {
            let new_term = req.term.saturating_add(1);
            guard.term = new_term;
            guard.voted_for = Some(self.self_node.node_id.clone());
            guard.role = NodeRole::Leader {
                term: new_term,
                elected_at: Utc::now(),
            };
            let _ = self
                .store
                .save_election_state(guard.term, guard.voted_for.as_ref());
            role_changed = true;
        } else if accepted {
            let prev_leader = match &guard.role {
                NodeRole::Follower { leader_id, .. } => Some(leader_id.clone()),
                NodeRole::Leader { .. } => Some(self.self_node.node_id.clone()),
                NodeRole::Electing { .. } => None,
            };
            let prev_term = guard.term;
            if req.term != guard.term && (req.term > guard.term || guard.self_platform.is_non_voting()) {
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
            guard.lease_valid_until = None;
            guard.lease_valid_until_utc = None;
            guard.missed_quorum_rounds = 0;
            if guard.pending_reconciliation.is_none() {
                guard.cluster_health = ClusterHealthState::Healthy;
                guard.degraded_reason = None;
            }
            role_changed = prev_leader.as_ref() != Some(&req.leader_id) || prev_term != req.term;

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
                    build: req.leader_build,
                    update_status: None,
                },
            );

            // Merge transitive peer list from leader.
            for p in req.known_peers {
                if p.node_id == self.self_node.node_id || p.node_id == req.leader_id {
                    continue;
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
            follower_build: guard.self_build.clone(),
            update_status: guard.self_update_status.clone(),
        };
        (resp, role_changed)
    }

    /// Register this daemon's compile-time & binary SHA-256 build identity.
    pub fn set_self_build(&self, build: NodeBuildInfo) {
        self.state.write().expect("leadership lock").self_build = Some(build);
    }

    /// Return this daemon's registered build identity (if initialized by `anvil-agentd`).
    pub fn self_build(&self) -> Option<NodeBuildInfo> {
        self.state.read().expect("leadership lock").self_build.clone()
    }

    /// Update this daemon's live peer self-update status advertised in heartbeat responses.
    pub fn set_self_update_status(&self, status: PeerUpdateNodeStatus) {
        self.state
            .write()
            .expect("leadership lock")
            .self_update_status = Some(status);
    }

    /// Return this daemon's current self-update status snapshot.
    pub fn self_update_status(&self) -> Option<PeerUpdateNodeStatus> {
        self.state
            .read()
            .expect("leadership lock")
            .self_update_status
            .clone()
    }

    /// Build a heartbeat request when this node is currently `Leader`.
    pub fn build_heartbeat_request(
        &self,
        head_cursor: EventCursor,
        mesh_provider: Option<MeshProviderKind>,
        state_epoch: u64,
    ) -> Option<PeerHeartbeatRequest> {
        let quorum_size = self.quorum_size();
        let guard = self.state.read().expect("leadership lock");
        if !guard.role.is_leader() {
            return None;
        }
        let lease_duration_ms = guard
            .lease_valid_until
            .map(|until| until.saturating_duration_since(Instant::now()).as_millis() as u64)
            .unwrap_or(DEFAULT_LEADER_LEASE_DURATION.as_millis() as u64);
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
            quorum_size,
            lease_duration_ms,
            leader_build: guard.self_build.clone(),
            staged_releases: Vec::new(),
            auto_update_enabled: None,
        })
    }

    /// Record a successful heartbeat acknowledgment from a follower peer.
    /// Returns `(changed_peer, stepped_down_to_higher_term)`.
    pub fn record_peer_heartbeat_ack(
        &self,
        peer_addr: &str,
        ack: PeerHeartbeatResponse,
    ) -> (Option<PeerInfo>, bool) {
        self.record_peer_heartbeat_ack_with_head(peer_addr, ack, 0)
    }

    /// Record a heartbeat acknowledgment, protecting a 2-node Availability leader with a strictly
    /// fresher log from stepping down to a stale higher-term partitioned peer (AA-003 / AA-007).
    pub fn record_peer_heartbeat_ack_with_head(
        &self,
        peer_addr: &str,
        ack: PeerHeartbeatResponse,
        my_head_seq: u64,
    ) -> (Option<PeerInfo>, bool) {
        let requires_quorum = self.requires_quorum();
        let mut guard = self.state.write().expect("leadership lock");
        let addr = normalize_addr(peer_addr);
        let mut stepped_down = false;

        if ack.term > guard.term && !ack.follower_platform.is_non_voting() {
            let stale_two_node_peer = !requires_quorum
                && guard.role.is_leader()
                && my_head_seq > ack.last_applied_cursor.seq;
            if stale_two_node_peer {
                let new_term = ack.term.saturating_add(1);
                guard.term = new_term;
                guard.voted_for = Some(self.self_node.node_id.clone());
                guard.role = NodeRole::Leader {
                    term: new_term,
                    elected_at: Utc::now(),
                };
                let _ = self
                    .store
                    .save_election_state(guard.term, guard.voted_for.as_ref());
            } else {
                guard.term = ack.term;
                guard.voted_for = None;
                guard.role = NodeRole::Electing { term: ack.term };
                guard.last_leader_contact = Instant::now();
                guard.lease_valid_until = None;
                guard.lease_valid_until_utc = None;
                let _ = self.store.save_election_state(guard.term, None);
                stepped_down = true;
            }
        }

        let was_online = guard
            .peers_by_id
            .get(&ack.follower_id)
            .is_some_and(|p| p.online);
        guard
            .peers_by_addr
            .insert(addr.clone(), ack.follower_id.clone());

        let info = PeerInfo {
            node_id: ack.follower_id.clone(),
            label: ack.follower_label,
            advertise_addr: addr,
            role: if ack.follower_platform.is_sandbox() {
                "sandbox".to_string()
            } else if ack.follower_platform.is_worker_only() {
                "worker".to_string()
            } else if ack.accepted {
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
            build: ack.follower_build,
            update_status: ack.update_status,
        };
        guard
            .peers_by_id
            .insert(ack.follower_id.clone(), info.clone());
        let changed = if !was_online { Some(info) } else { None };
        (changed, stepped_down)
    }

    /// Register a non-disruptive peer announcement (e.g. a non-voting Sandbox node joining an
    /// active cluster) without touching election term, leadership role, or voting quorum.
    pub fn record_peer_announce(&self, req: PeerAnnounceRequest) -> (PeerAnnounceResponse, PeerInfo) {
        let mut guard = self.state.write().expect("leadership lock");
        let addr = normalize_addr(&req.advertise_addr);
        if !addr.is_empty()
            && self
                .self_advertise_addr
                .as_deref()
                .map(normalize_addr)
                .as_deref()
                != Some(addr.as_str())
        {
            if !guard
                .configured_peer_addrs
                .iter()
                .any(|a| normalize_addr(a) == addr)
            {
                guard.configured_peer_addrs.push(addr.clone());
            }
            guard.peers_by_addr.insert(addr.clone(), req.node_id.clone());
        }
        let role_str = if req.platform.is_sandbox() {
            "sandbox".to_string()
        } else if req.platform.is_worker_only() {
            "worker".to_string()
        } else {
            "follower".to_string()
        };
        let info = PeerInfo {
            node_id: req.node_id.clone(),
            label: req.label,
            advertise_addr: addr,
            role: role_str,
            term: guard.term,
            online: true,
            last_seen_at: Utc::now(),
            last_applied_seq: 0,
            harnesses: req.harnesses,
            mesh_provider: req.mesh_provider,
            platform: req.platform,
            build: req.build,
            update_status: None,
        };
        guard.peers_by_id.insert(req.node_id, info.clone());

        let (leader_id, leader_label, leader_addr) = match &guard.role {
            NodeRole::Leader { .. } => (
                Some(self.self_node.node_id.clone()),
                Some(self.self_node.label.clone()),
                self.self_advertise_addr.clone(),
            ),
            NodeRole::Follower {
                leader_id,
                leader_label,
                leader_addr,
                ..
            } => (
                Some(leader_id.clone()),
                Some(leader_label.clone()),
                leader_addr.clone(),
            ),
            NodeRole::Electing { .. } => (None, None, None),
        };
        let resp = PeerAnnounceResponse {
            accepted: true,
            term: guard.term,
            responder_id: self.self_node.node_id.clone(),
            responder_label: self.self_node.label.clone(),
            leader_id,
            leader_label,
            leader_addr,
        };
        (resp, info)
    }

    /// Mark a peer address unreachable/offline. Returns `Some(PeerInfo)` if it transitioned from online -> offline.
    pub fn mark_peer_addr_offline(&self, peer_addr: &str) -> Option<PeerInfo> {
        let mut guard = self.state.write().expect("leadership lock");
        let norm = normalize_addr(peer_addr);
        let node_id = guard.peers_by_addr.get(&norm).cloned()?;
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
        let matched = guard
            .peers_by_id
            .values()
            .find(|p| {
                p.node_id.as_str() == wid.as_str() || p.label.eq_ignore_ascii_case(wid.as_str())
            });
        let resolved_node = matched
            .map(|p| p.node_id.clone())
            .unwrap_or_else(|| NodeId::new(wid.as_str()));
        let is_online = resolved_node == self.self_node.node_id
            || matched.is_some_and(|p| p.online)
            || guard
                .peers_by_id
                .get(&resolved_node)
                .is_some_and(|p| p.online);
        if is_online {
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

    /// Fast zero-IO snapshot of known cluster peers from in-memory leadership state.
    pub fn peers_snapshot(&self) -> Vec<PeerInfo> {
        let guard = self.state.read().expect("leadership lock");
        let mut peers: Vec<PeerInfo> = guard.peers_by_id.values().cloned().collect();
        peers.sort_by(|a, b| a.node_id.cmp(&b.node_id));
        peers
    }

    /// Snapshot full [`ClusterStatus`] for `GET /v1/cluster` and `GetClusterStatus`.
    pub fn cluster_status(
        &self,
        head_cursor: EventCursor,
        mesh: MeshLocalEndpoint,
    ) -> ClusterStatus {
        let total_voting_nodes = self.total_voting_nodes();
        let quorum_size = self.quorum_size();
        let requires_quorum = self.requires_quorum();
        let writable = self.is_writable_leader();
        let cluster_health = self.cluster_health();
        let guard = self.state.read().expect("leadership lock");
        let mut peers: Vec<PeerInfo> = guard.peers_by_id.values().cloned().collect();
        peers.sort_by(|a, b| a.node_id.cmp(&b.node_id));
        let reachable_voting_nodes = usize::from(!guard.self_platform.is_non_voting())
            + peers
                .iter()
                .filter(|p| {
                    p.online
                        && p.node_id != self.self_node.node_id
                        && !p.platform.is_non_voting()
                })
                .count();
        let has_quorum = if !requires_quorum {
            true
        } else if guard.role.is_leader() {
            writable
        } else {
            reachable_voting_nodes >= quorum_size
        };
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
        let effective_writable = match &guard.role {
            NodeRole::Leader { .. } => writable,
            NodeRole::Follower { .. } => {
                guard.pending_reconciliation.is_none()
                    && !cluster_health.is_degraded()
                    && has_quorum
            }
            NodeRole::Electing { .. } => false,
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
            self_build: guard.self_build.clone(),
            self_harnesses: guard.self_harnesses.clone(),
            peers,
            cluster_health,
            quorum_size,
            reachable_voting_nodes,
            total_voting_nodes,
            has_quorum,
            writable: effective_writable,
            lease_valid_until: guard.lease_valid_until_utc,
            degraded_reason: guard.degraded_reason.clone(),
            pending_reconciliation: guard.pending_reconciliation.clone(),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn test_identity(id: &str, label: &str) -> NodeIdentity {
        NodeIdentity {
            node_id: NodeId::new(id),
            label: label.to_string(),
            created_at: Utc::now(),
        }
    }

    fn test_mesh() -> MeshLocalEndpoint {
        MeshLocalEndpoint {
            provider: MeshProviderKind::Static,
            online: true,
            ip: Some("127.0.0.1".into()),
            dns_name: None,
            interface: None,
            detail: None,
        }
    }

    #[test]
    fn sandbox_observer_never_votes_leads_or_changes_cluster_quorum() {
        let store_a = Arc::new(DaemonStore::open_in_memory().expect("leader store"));
        let store_sbx = Arc::new(DaemonStore::open_in_memory().expect("sandbox store"));

        // 1. Two-node voting cluster (Leader + 1 voting peer): stays in 2-node availability mode.
        let leader = LeadershipController::new(
            test_identity("node-a", "ubuntu-wsl"),
            Some("http://127.0.0.1:4180".into()),
            FailoverPolicy::Auto,
            vec!["http://127.0.0.1:4181".into()],
            vec!["codex".into()],
            NodePlatform::default(),
            store_a,
        );
        // Simulate Leader winning term 1 with 1 voting peer (2 votes total: self + peer).
        let vote_req = leader.begin_election(EventCursor::new(0, 0));
        let term = vote_req.term;
        assert_eq!(leader.total_voting_nodes(), 2);
        assert!(!leader.requires_quorum());
        assert_eq!(leader.quorum_size(), 1);
        assert_eq!(leader.complete_election(term, 2, 1, term), Some(term));
        assert!(leader.is_leader());

        // 2. Sandbox node announces itself via PeerAnnounceRequest.
        let mut sbx_plat = NodePlatform::default();
        sbx_plat.os = "linux".into();
        sbx_plat.environment = "linux".into();
        sbx_plat.arch = "x86_64".into();
        sbx_plat.sandbox = true;
        sbx_plat.sandbox_root = Some("/srv/anvil-sandbox".into());
        sbx_plat.capabilities = vec!["linux".into(), "sandbox".into()];

        let (resp, info) = leader.record_peer_announce(PeerAnnounceRequest {
            node_id: NodeId::new("node-sbx"),
            label: "lab-sandbox".into(),
            advertise_addr: "http://127.0.0.1:4199".into(),
            harnesses: vec!["codex".into()],
            mesh_provider: None,
            platform: sbx_plat.clone(),
            build: None,
        });
        assert!(resp.accepted);
        assert_eq!(resp.term, term);
        assert_eq!(info.role, "sandbox");
        assert!(info.platform.is_sandbox());

        // Leader term, role, and 2-node voting quorum MUST be completely undisturbed!
        assert!(leader.is_leader());
        assert_eq!(leader.role().term(), term);
        assert_eq!(leader.total_voting_nodes(), 2);
        assert!(!leader.requires_quorum());
        assert_eq!(leader.quorum_size(), 1);

        let summaries = leader.cluster_node_summaries();
        let sbx_summary = summaries
            .iter()
            .find(|n| n.node_id == "node-sbx")
            .expect("sandbox node in cluster summaries");
        assert!(sbx_summary.is_sandbox());
        assert_eq!(sbx_summary.role, "sandbox");
        assert_eq!(
            sbx_summary.sandbox_root.as_deref(),
            Some("/srv/anvil-sandbox")
        );

        let status = leader.cluster_status(EventCursor::new(0, 0), test_mesh());
        assert_eq!(status.total_voting_nodes, 2);
        assert_eq!(status.quorum_size, 1);

        // 3. Sandbox controller itself NEVER becomes Leader, NEVER times out into election,
        //    and ALWAYS denies election votes while accepting Leader heartbeats.
        let sbx = LeadershipController::new(
            test_identity("node-sbx", "lab-sandbox"),
            Some("http://127.0.0.1:4199".into()),
            FailoverPolicy::Auto,
            vec!["http://127.0.0.1:4180".into()],
            vec!["codex".into()],
            sbx_plat,
            store_sbx,
        );
        assert!(sbx.is_sandbox());
        assert!(!sbx.is_leader());
        assert!(!sbx.election_timeout_elapsed(Duration::ZERO));
        assert_eq!(sbx.complete_election(1, 5, 5, 1), None);

        let vote = sbx.handle_vote_request(
            PeerVoteRequest {
                term: 5,
                candidate_id: NodeId::new("node-a"),
                candidate_label: "ubuntu-wsl".into(),
                candidate_addr: "http://127.0.0.1:4180".into(),
                last_cursor: EventCursor::new(0, 0),
                priority: 0,
            },
            EventCursor::new(0, 0),
        );
        assert!(!vote.vote_granted);

        let (hb, _) = sbx.handle_heartbeat(
            PeerHeartbeatRequest {
                term: 5,
                leader_id: NodeId::new("node-a"),
                leader_label: "ubuntu-wsl".into(),
                leader_addr: "http://127.0.0.1:4180".into(),
                head_cursor: EventCursor::new(0, 0),
                known_peers: Vec::new(),
                leader_harnesses: vec!["codex".into()],
                mesh_provider: None,
                leader_platform: NodePlatform::default(),
                state_epoch: 0,
                quorum_size: 1,
                lease_duration_ms: 4000,
                leader_build: None,
                staged_releases: Vec::new(),
                auto_update_enabled: None,
            },
            EventCursor::new(0, 0),
            None,
        );
        assert!(hb.accepted);
        assert!(hb.follower_platform.is_sandbox());
        assert_eq!(sbx.leader_addr().as_deref(), Some("http://127.0.0.1:4180"));
        assert!(!sbx.is_leader());
    }

    #[test]
    fn worker_only_peer_is_non_voting_full_citizen_distinct_from_sandbox() {
        let store_leader = Arc::new(DaemonStore::open_in_memory().unwrap());
        let store_worker = Arc::new(DaemonStore::open_in_memory().unwrap());

        // Single-node Leader (no static voting peers).
        let leader = LeadershipController::new(
            test_identity("node-a", "ubuntu-wsl"),
            Some("http://127.0.0.1:4180".into()),
            FailoverPolicy::Auto,
            Vec::new(),
            vec!["codex".into()],
            NodePlatform::default(),
            store_leader,
        );
        assert!(leader.is_leader());
        let initial_term = leader.role().term();
        assert_eq!(leader.total_voting_nodes(), 1);
        assert_eq!(leader.quorum_size(), 1);

        // Persistent worker-only peer (NOT sandbox, no path jail).
        let mut worker_plat = NodePlatform::default();
        worker_plat.os = "linux".into();
        worker_plat.environment = "wsl".into();
        worker_plat.arch = "x86_64".into();
        worker_plat.worker_only = true;
        worker_plat.capabilities = vec!["linux".into(), "wsl".into()];

        let (resp, info) = leader.record_peer_announce(PeerAnnounceRequest {
            node_id: NodeId::new("node-arch"),
            label: "archlinux".into(),
            advertise_addr: "http://127.0.0.1:4181".into(),
            harnesses: vec!["codex".into()],
            mesh_provider: None,
            platform: worker_plat.clone(),
            build: None,
        });
        assert!(resp.accepted);
        assert_eq!(resp.term, initial_term);
        assert_eq!(info.role, "worker");
        assert!(info.platform.is_worker_only());
        assert!(info.platform.is_non_voting());
        assert!(!info.platform.is_sandbox());

        // Leader term, leadership, and 1-node voting quorum are untouched.
        assert!(leader.is_leader());
        assert_eq!(leader.role().term(), initial_term);
        assert_eq!(leader.total_voting_nodes(), 1);
        assert_eq!(leader.quorum_size(), 1);

        let summaries = leader.cluster_node_summaries();
        let worker_summary = summaries
            .iter()
            .find(|n| n.node_id == "node-arch")
            .expect("worker node in cluster summaries");
        assert_eq!(worker_summary.role, "worker");
        assert!(!worker_summary.is_sandbox());

        // Worker controller never elects itself, flags voter_non_voting=true, and accepts heartbeats.
        let worker = LeadershipController::new(
            test_identity("node-arch", "archlinux"),
            Some("http://127.0.0.1:4181".into()),
            FailoverPolicy::Auto,
            vec!["http://127.0.0.1:4180".into()],
            vec!["codex".into()],
            worker_plat,
            store_worker,
        );
        assert!(worker.is_worker_only());
        assert!(worker.is_non_voting());
        assert!(!worker.is_sandbox());
        assert!(!worker.is_leader());
        assert!(!worker.election_timeout_elapsed(Duration::ZERO));
        assert_eq!(worker.complete_election(1, 5, 5, 1), None);

        let vote = worker.handle_vote_request(
            PeerVoteRequest {
                term: 5,
                candidate_id: NodeId::new("node-a"),
                candidate_label: "ubuntu-wsl".into(),
                candidate_addr: "http://127.0.0.1:4180".into(),
                last_cursor: EventCursor::new(0, 0),
                priority: 0,
            },
            EventCursor::new(0, 0),
        );
        assert!(!vote.vote_granted);
        assert!(vote.voter_non_voting);

        let (hb, _) = worker.handle_heartbeat(
            PeerHeartbeatRequest {
                term: initial_term,
                leader_id: NodeId::new("node-a"),
                leader_label: "ubuntu-wsl".into(),
                leader_addr: "http://127.0.0.1:4180".into(),
                head_cursor: EventCursor::new(initial_term, 10),
                known_peers: Vec::new(),
                leader_harnesses: vec!["codex".into()],
                mesh_provider: None,
                leader_platform: NodePlatform::default(),
                state_epoch: 0,
                quorum_size: 1,
                lease_duration_ms: 4000,
                leader_build: None,
                staged_releases: Vec::new(),
                auto_update_enabled: None,
            },
            EventCursor::new(0, 0),
            None,
        );
        assert!(hb.accepted);
        assert!(hb.follower_platform.is_worker_only());
        assert!(!hb.follower_platform.is_sandbox());
        assert_eq!(worker.leader_addr().as_deref(), Some("http://127.0.0.1:4180"));
        assert!(!worker.is_leader());
    }

    #[test]
    fn persisted_pending_reconciliation_survives_restart_and_blocks_elections() {
        let store = Arc::new(DaemonStore::open_in_memory().unwrap());
        let follower = LeadershipController::new(
            test_identity("node-b", "archlinux"),
            Some("http://127.0.0.1:4181".into()),
            FailoverPolicy::Auto,
            vec!["http://127.0.0.1:4180".into()],
            vec!["codex".into()],
            NodePlatform::default(),
            Arc::clone(&store),
        );
        let summary = anvil_protocol::ReconciliationSummaryDto {
            detected_at: Utc::now(),
            local_term: 2,
            local_seq: 55,
            leader_id: NodeId::new("node-a"),
            leader_term: 3,
            leader_seq: 50,
            reason: "durable divergence detected".into(),
            recovery_snapshot_id: None,
        };
        follower.set_pending_reconciliation(summary.clone());
        assert_eq!(follower.cluster_health(), ClusterHealthState::Reconciling);
        assert!(!follower.election_timeout_elapsed(Duration::ZERO));
        assert_eq!(follower.complete_election(4, 2, 1, 4), None);
        drop(follower);

        // Restart against the same DaemonStore: reconciliation banner must persist and still block elections.
        let restarted = LeadershipController::new(
            test_identity("node-b", "archlinux"),
            Some("http://127.0.0.1:4181".into()),
            FailoverPolicy::Auto,
            vec!["http://127.0.0.1:4180".into()],
            vec!["codex".into()],
            NodePlatform::default(),
            Arc::clone(&store),
        );
        let loaded = restarted
            .pending_reconciliation()
            .expect("pending reconciliation must survive restart");
        assert_eq!(loaded.local_seq, 55);
        assert_eq!(restarted.cluster_health(), ClusterHealthState::Reconciling);
        assert!(!restarted.election_timeout_elapsed(Duration::ZERO));
        assert_eq!(restarted.complete_election(5, 2, 1, 5), None);

        restarted.clear_pending_reconciliation();
        assert!(restarted.pending_reconciliation().is_none());
        assert_eq!(restarted.cluster_health(), ClusterHealthState::Healthy);
        assert_eq!(store.load_pending_reconciliation().unwrap(), None);
    }
}
