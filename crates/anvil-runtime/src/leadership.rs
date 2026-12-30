//! Symmetric peer leadership & failover controller (`SingleNode` and multi-host `PeerCluster`).
//!
//! Single-node daemons immediately act as `Leader { term: 1 }` with zero external services.
//! Multi-node clusters elect one Leader via term/log-freshness voting + heartbeat leases,
//! supporting both:
//! - `Availability` failover (default for 1–2 node personal setups so a surviving host promotes
//!   itself when its peer goes down and keeps running with what it has left), and
//! - `Quorum` failover (default for 3+ node clusters).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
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
    /// Non-empty when durable Global Pause metadata failed to load or parse on startup (`wi-67` / H7).
    /// Blocks writable leader authority and leader promotion until recovered cleanly via
    /// authoritative replication, snapshot hydration, or explicit metadata repair.
    unresolved_global_pause_error: Option<String>,
    /// Refcount > 0 after winning an election until takeover lease/worker ownership reconciliation
    /// finishes (ANV-27 / H2). Managed via [`TakeoverReconciliationGuard`] RAII drop guards.
    reconciling_takeover_count: usize,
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

/// Refcounted RAII guard that holds the takeover reconciliation write barrier open until dropped
/// (even across early returns, task cancellations, or panics) (`H2`).
pub struct TakeoverReconciliationGuard {
    state: Arc<RwLock<LeadershipState>>,
    active: bool,
}

impl Drop for TakeoverReconciliationGuard {
    fn drop(&mut self) {
        if self.active {
            self.active = false;
            let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
            guard.reconciling_takeover_count =
                guard.reconciling_takeover_count.saturating_sub(1);
        }
    }
}

/// Thread-safe cluster role, peer directory, and host-availability oracle.
#[derive(Clone)]
pub struct LeadershipController {
    self_node: NodeIdentity,
    self_advertise_addr: Option<String>,
    failover_policy: FailoverPolicy,
    was_previously_leader_at_boot: bool,
    store: Arc<DaemonStore>,
    /// Serializes durable election-state (`term`, `voted_for`, `last_role`) DB persistence outside
    /// `self.state` so readers (`is_leader`, `current_term`, `is_writable_leader`, etc.) NEVER
    /// stall behind SQLite/Postgres I/O (`H16`). Lock order: `election_io_lock` -> `state`.
    election_io_lock: Arc<Mutex<()>>,
    state: Arc<RwLock<LeadershipState>>,
}

impl LeadershipController {
    /// Construct a controller. When `configured_peer_addrs` is empty and `self_platform` is voting,
    /// starts immediately as `Leader` (1-node cluster). When peers are configured, starts in
    /// `Electing` / waiting for leader discovery so the peer loop cleanly elects one leader.
    ///
    /// Propagates storage/parse errors on persisted `(term, voted_for)` and pending reconciliation
    /// so corrupt election state can never silently reset to term 0 (`M6`).
    pub fn new(
        self_node: NodeIdentity,
        self_advertise_addr: Option<String>,
        failover_policy: FailoverPolicy,
        configured_peer_addrs: Vec<String>,
        self_harnesses: Vec<String>,
        self_platform: NodePlatform,
        store: Arc<DaemonStore>,
    ) -> crate::error::Result<Self> {
        let (persisted_term, persisted_vote) = store.load_election_state()?;
        let was_previously_leader_at_boot = store
            .get_meta("last_role")?
            .as_deref()
            == Some("leader");
        let is_non_voting = self_platform.is_non_voting();
        let single_node = configured_peer_addrs.is_empty() && !is_non_voting;
        let persisted_reconciliation = if single_node || is_non_voting {
            store.save_pending_reconciliation(None)?;
            None
        } else {
            store.load_pending_reconciliation()?
        };
        let initial_term = persisted_term.max(1);
        let role = if single_node {
            store.save_election_state(initial_term, Some(&self_node.node_id))?;
            store.set_meta("last_role", "leader")?;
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

        Ok(Self {
            self_node,
            self_advertise_addr,
            failover_policy,
            was_previously_leader_at_boot,
            store,
            election_io_lock: Arc::new(Mutex::new(())),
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
                unresolved_global_pause_error: None,
                reconciling_takeover_count: 0,
                draining_shutdown: false,
                peers_by_id: HashMap::new(),
                peers_by_addr: HashMap::new(),
                configured_peer_addrs,
                self_harnesses,
                self_platform,
                self_build: None,
                self_update_status: None,
            })),
        })
    }

    pub fn self_node(&self) -> &NodeIdentity {
        &self.self_node
    }

    /// Persist `(term, voted_for)` and/or `last_role` AFTER `self.state` has been released (`H16`),
    /// serialized by `election_io_lock` and guarded against overwriting a newer in-memory term.
    fn persist_election_and_role_unlocked(
        &self,
        election_state: Option<(u64, Option<NodeId>)>,
        last_role: Option<&str>,
    ) -> crate::error::Result<()> {
        if election_state.is_none() && last_role.is_none() {
            return Ok(());
        }
        let _io_guard = self
            .election_io_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((term, voted_for)) = election_state {
            let latest_term = self
                .state
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .term;
            if latest_term <= term {
                self.store.save_election_state(term, voted_for.as_ref())?;
            }
        }
        if let Some(role_val) = last_role {
            let _ = self.store.set_meta("last_role", role_val);
        }
        Ok(())
    }

    pub fn self_advertise_addr(&self) -> Option<&str> {
        self.self_advertise_addr.as_deref()
    }

    /// True if persisted election metadata before this boot indicated this node itself held
    /// leadership/self-vote (distinguishes Leader restarts from cold single-node Follower takeovers).
    pub fn was_previously_leader_at_boot(&self) -> bool {
        self.was_previously_leader_at_boot
    }

    pub fn self_platform(&self) -> NodePlatform {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .self_platform
            .clone()
    }

    pub fn set_self_platform(&self, platform: NodePlatform) {
        self.state
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .self_platform = platform;
    }

    pub fn self_harnesses(&self) -> Vec<String> {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .self_harnesses
            .clone()
    }

    pub fn role(&self) -> NodeRole {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .role
            .clone()
    }

    pub fn is_leader(&self) -> bool {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        !guard.self_platform.is_non_voting() && guard.role.is_leader()
    }

    /// True when this daemon runs in isolated Sandbox Node mode (non-voting observer,
    /// explicit-only placement, never eligible for leadership).
    pub fn is_sandbox(&self) -> bool {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .self_platform
            .is_sandbox()
    }

    /// True when this daemon runs as a permanent non-voting worker peer (`--worker-only`).
    pub fn is_worker_only(&self) -> bool {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .self_platform
            .is_worker_only()
    }

    /// True when this daemon never votes in elections, never becomes Leader, and never replicates
    /// the Leader's control-plane SQLite DBs (`--sandbox` or `--worker-only`).
    pub fn is_non_voting(&self) -> bool {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .self_platform
            .is_non_voting()
    }

    /// Elapsed duration since this node last received a Leader heartbeat or election vote update.
    pub fn last_leader_contact_elapsed(&self) -> Duration {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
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
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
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
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        if !guard.role.is_leader() {
            return false;
        }
        if guard.pending_reconciliation.is_some()
            || guard.unresolved_global_pause_error.is_some()
            || guard.reconciling_takeover_count > 0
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

    /// True when this node holds valid leadership (even during the brief pre-dispatch takeover
    /// reconciliation phase before `is_writable_leader()` opens to normal writes).
    /// Also enforces `!draining_shutdown` and continuing quorum lease authority (`H12`).
    pub fn is_leader_for_takeover_reconciliation(&self) -> bool {
        let requires_quorum = self.requires_quorum();
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        if !guard.role.is_leader()
            || guard.self_platform.is_non_voting()
            || guard.pending_reconciliation.is_some()
            || guard.unresolved_global_pause_error.is_some()
            || guard.draining_shutdown
            || matches!(
                guard.cluster_health,
                ClusterHealthState::PartitionedSuspended
                    | ClusterHealthState::DegradedNoQuorum
                    | ClusterHealthState::Reconciling
            )
        {
            return false;
        }
        if requires_quorum {
            guard
                .lease_valid_until
                .is_some_and(|until| Instant::now() <= until)
        } else {
            true
        }
    }

    /// Enter takeover reconciliation barrier, returning a refcounted RAII guard that releases on
    /// `Drop` so panics, cancellations, and overlapping reconcilers never leak or prematurely
    /// lift the write barrier (`H2`).
    pub fn enter_takeover_reconciliation(&self) -> TakeoverReconciliationGuard {
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        guard.reconciling_takeover_count = guard.reconciling_takeover_count.saturating_add(1);
        TakeoverReconciliationGuard {
            state: Arc::clone(&self.state),
            active: true,
        }
    }

    /// Refcounted manual toggle for takeover reconciliation barrier (prefer
    /// [`Self::enter_takeover_reconciliation`] for RAII safety).
    pub fn set_takeover_reconciliation(&self, active: bool) {
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        if active {
            guard.reconciling_takeover_count = guard.reconciling_takeover_count.saturating_add(1);
        } else {
            guard.reconciling_takeover_count = guard.reconciling_takeover_count.saturating_sub(1);
        }
    }

    pub fn is_reconciling_takeover(&self) -> bool {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .reconciling_takeover_count
            > 0
    }

    /// Enter graceful shutdown drain mode: rejects new mutating RPCs and elections while keeping
    /// existing leadership intact long enough for teardown events to replicate to online followers.
    pub fn set_draining_shutdown(&self, draining: bool) {
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        guard.draining_shutdown = draining;
    }

    pub fn is_draining_shutdown(&self) -> bool {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .draining_shutdown
    }

    /// Return advertise addresses of online voting peers whose `last_applied_seq < target_seq`.
    pub fn lagging_online_voting_peer_addrs(&self, target_seq: u64) -> Vec<String> {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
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
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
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
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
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
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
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

        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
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
    pub fn set_pending_reconciliation(
        &self,
        summary: ReconciliationSummaryDto,
    ) -> crate::error::Result<()> {
        let _io_guard = self
            .election_io_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        {
            let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
            guard.cluster_health = ClusterHealthState::Reconciling;
            guard.degraded_reason = Some(summary.reason.clone());
            guard.pending_reconciliation = Some(summary.clone());
        }

        self.store.save_pending_reconciliation(Some(&summary))
    }

    /// Atomically record pending split-brain divergence ONLY if this node is still a non-leader
    /// whose term has not moved past `summary.leader_term` and no reconciliation is already pending.
    /// Prevents slow follower divergence checks from racing with a newer Leader election and freezing
    /// the newly elected Leader (`ANV-07`).
    pub fn try_set_pending_reconciliation_if_follower(
        &self,
        summary: ReconciliationSummaryDto,
    ) -> crate::error::Result<bool> {
        let _io_guard = self
            .election_io_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        {
            let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
            if guard.role.is_leader()
                || guard.term > summary.leader_term
                || guard.pending_reconciliation.is_some()
            {
                return Ok(false);
            }
            guard.cluster_health = ClusterHealthState::Reconciling;
            guard.degraded_reason = Some(summary.reason.clone());
            guard.pending_reconciliation = Some(summary.clone());
        }

        self.store.save_pending_reconciliation(Some(&summary))?;
        Ok(true)
    }

    /// Attach a captured recovery backup snapshot ID to an already-armed pending reconciliation
    /// summary, verifying that the pending divergence still matches `(local_term, local_seq, leader_id)`.
    pub fn attach_reconciliation_backup_snapshot(
        &self,
        local_term: u64,
        local_seq: u64,
        leader_id: &NodeId,
        snapshot_id: String,
    ) -> crate::error::Result<bool> {
        let _io_guard = self
            .election_io_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let updated = {
            let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
            if let Some(ref mut pending) = guard.pending_reconciliation
                && pending.local_term == local_term
                && pending.local_seq == local_seq
                && &pending.leader_id == leader_id
                && pending.recovery_snapshot_id.is_none()
            {
                pending.recovery_snapshot_id = Some(snapshot_id);
                Some(pending.clone())
            } else {
                None
            }
        };
        if let Some(pending) = updated {
            self.store.save_pending_reconciliation(Some(&pending))?;
            return Ok(true);
        }
        Ok(false)
    }

    pub fn pending_reconciliation(&self) -> Option<ReconciliationSummaryDto> {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .pending_reconciliation
            .clone()
    }

    pub fn clear_pending_reconciliation(&self) -> crate::error::Result<()> {
        let _io_guard = self
            .election_io_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.store.save_pending_reconciliation(None)?;
        {
            let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
            guard.pending_reconciliation = None;
            if guard.unresolved_global_pause_error.is_none()
                && (guard.cluster_health == ClusterHealthState::Reconciling
                    || guard.role.is_leader()
                    || matches!(guard.role, NodeRole::Follower { .. }))
            {
                guard.cluster_health = ClusterHealthState::Healthy;
                guard.degraded_reason = None;
            }
        }
        Ok(())
    }

    /// Record or clear an unresolved Global Pause metadata error (`wi-67` / H7).
    /// While set, writable leadership and leader promotion are refused until recovered.
    pub fn set_unresolved_global_pause_error(&self, err: Option<String>) {
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        guard.unresolved_global_pause_error = err.clone();
        if let Some(reason) = err {
            guard.cluster_health = ClusterHealthState::Reconciling;
            guard.degraded_reason = Some(reason);
        } else if guard.pending_reconciliation.is_none()
            && guard.cluster_health == ClusterHealthState::Reconciling
        {
            guard.cluster_health = ClusterHealthState::Healthy;
            guard.degraded_reason = None;
        }
    }

    /// Return any unresolved Global Pause metadata error blocking writable leadership (`wi-67` / H7).
    pub fn unresolved_global_pause_error(&self) -> Option<String> {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .unresolved_global_pause_error
            .clone()
    }

    pub fn current_term(&self) -> u64 {
        self.state.read().unwrap_or_else(|e| e.into_inner()).term
    }

    /// Timestamp when this node was elected into its current `Leader` role (`C5`).
    pub fn elected_at(&self) -> Option<DateTime<Utc>> {
        match self.state.read().unwrap_or_else(|e| e.into_inner()).role {
            NodeRole::Leader { elected_at, .. } => Some(elected_at),
            _ => None,
        }
    }

    pub fn leader_addr(&self) -> Option<String> {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        match &guard.role {
            NodeRole::Leader { .. } => self.self_advertise_addr.clone(),
            NodeRole::Follower { leader_addr, .. } => leader_addr.clone(),
            NodeRole::Electing { .. } => None,
        }
    }

    pub fn leader_id(&self) -> Option<NodeId> {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        match &guard.role {
            NodeRole::Leader { .. } => Some(self.self_node.node_id.clone()),
            NodeRole::Follower { leader_id, .. } => Some(leader_id.clone()),
            NodeRole::Electing { .. } => None,
        }
    }

    pub fn configured_peer_addrs(&self) -> Vec<String> {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        let self_norm = self.self_advertise_addr.as_deref().map(normalize_addr);
        let mut seen_addrs = std::collections::HashSet::new();
        let mut seen_nodes = std::collections::HashSet::new();
        let mut out = Vec::with_capacity(guard.configured_peer_addrs.len());
        for addr in &guard.configured_peer_addrs {
            let norm = normalize_addr(addr);
            if norm.is_empty() || self_norm.as_deref() == Some(norm.as_str()) {
                continue;
            }
            if !seen_addrs.insert(norm.clone()) {
                continue;
            }
            if let Some(nid) = guard.peers_by_addr.get(&norm) {
                if nid == &self.self_node.node_id || !seen_nodes.insert(nid.clone()) {
                    continue;
                }
            }
            out.push(norm);
        }
        out
    }

    /// Return configured peer URLs that have not yet been bound to a resolved `NodeId`.
    pub fn unmapped_configured_peer_addrs(&self) -> Vec<String> {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        let self_norm = self.self_advertise_addr.as_deref().map(normalize_addr);
        let mut seen = std::collections::HashSet::new();
        guard
            .configured_peer_addrs
            .iter()
            .filter_map(|addr| {
                let norm = normalize_addr(addr);
                if norm.is_empty()
                    || self_norm.as_deref() == Some(norm.as_str())
                    || guard.peers_by_addr.contains_key(&norm)
                    || !seen.insert(norm.clone())
                {
                    None
                } else {
                    Some(norm)
                }
            })
            .collect()
    }

    /// Bind a dialed/configured peer URL alias (and optional advertised URL) to its resolved
    /// `NodeId` and deduplicate `configured_peer_addrs` by `NodeId` (`H7`), ensuring mismatched
    /// `--peer` vs `advertise_addr` endpoints never double-count `total_voting_nodes()`.
    pub fn bind_peer_addr_alias(
        &self,
        dialed_addr: &str,
        node_id: NodeId,
        advertise_addr: Option<&str>,
    ) {
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        let dialed_norm = normalize_addr(dialed_addr);
        let adv_norm = advertise_addr.map(normalize_addr).filter(|s| !s.is_empty());

        if !dialed_norm.is_empty() {
            guard
                .peers_by_addr
                .insert(dialed_norm.clone(), node_id.clone());
        }
        if let Some(ref adv) = adv_norm {
            guard.peers_by_addr.insert(adv.clone(), node_id.clone());
        }
        if node_id != self.self_node.node_id
            && let Some(peer) = guard.peers_by_id.get_mut(&node_id)
            && peer.advertise_addr.is_empty()
        {
            peer.advertise_addr = adv_norm.unwrap_or(dialed_norm);
        }
        dedup_configured_peer_addrs_for_state(
            &mut guard,
            self.self_advertise_addr.as_deref(),
            &self.self_node.node_id,
        );
    }

    /// Record leader identity/term returned in a `/v1/peer/announce` response for non-voting
    /// (`--worker-only` / `--sandbox`) peers so fail-closed leader fencing recognizes the active
    /// leader immediately even before the first periodic heartbeat arrives (`C7`).
    pub fn record_non_voting_leader_discovery(&self, resp: &PeerAnnounceResponse) -> bool {
        if !resp.accepted || resp.term == 0 {
            return false;
        }
        let Some(ref leader_id) = resp.leader_id else {
            return false;
        };
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        if !guard.self_platform.is_non_voting() || resp.term < guard.term {
            return false;
        }
        let prev_term = guard.term;
        let prev_leader = match &guard.role {
            NodeRole::Follower { leader_id, .. } => Some(leader_id.clone()),
            _ => None,
        };
        let leader_addr = resp
            .leader_addr
            .as_deref()
            .map(normalize_addr)
            .filter(|s| !s.is_empty());
        let mut persist_term: Option<u64> = None;
        if resp.term != guard.term {
            guard.term = resp.term;
            guard.voted_for = None;
            persist_term = Some(guard.term);
        }
        guard.role = NodeRole::Follower {
            term: resp.term,
            leader_id: leader_id.clone(),
            leader_label: resp
                .leader_label
                .clone()
                .unwrap_or_else(|| leader_id.to_string()),
            leader_addr: leader_addr.clone(),
        };
        guard.last_leader_contact = Instant::now();
        if let Some(addr) = leader_addr {
            guard.peers_by_addr.insert(addr.clone(), leader_id.clone());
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
                guard.configured_peer_addrs.push(addr);
            }
            dedup_configured_peer_addrs_for_state(
                &mut guard,
                self.self_advertise_addr.as_deref(),
                &self.self_node.node_id,
            );
        }
        let changed = prev_leader.as_ref() != Some(leader_id) || prev_term != resp.term;
        drop(guard);
        if let Some(t) = persist_term {
            let _ = self.persist_election_and_role_unlocked(Some((t, None)), None);
        }
        changed
    }

    pub fn merge_discovered_peer_addrs(&self, addrs: Vec<String>) {
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        let self_norm = self
            .self_advertise_addr
            .as_deref()
            .map(normalize_addr);
        for addr in addrs {
            let norm = normalize_addr(&addr);
            if norm.is_empty() || self_norm.as_deref() == Some(norm.as_str()) {
                continue;
            }
            if let Some(existing_nid) = guard.peers_by_addr.get(&norm) {
                if existing_nid == &self.self_node.node_id {
                    continue;
                }
                let node_already_configured = guard.configured_peer_addrs.iter().any(|a| {
                    guard.peers_by_addr.get(&normalize_addr(a)) == Some(existing_nid)
                });
                if node_already_configured {
                    continue;
                }
            }
            if !guard.configured_peer_addrs.iter().any(|a| normalize_addr(a) == norm) {
                guard.configured_peer_addrs.push(norm);
            }
        }
        dedup_configured_peer_addrs_for_state(
            &mut guard,
            self.self_advertise_addr.as_deref(),
            &self.self_node.node_id,
        );
    }

    /// Remove a configured peer by URL, node ID, or label. Returns the removed peer summary if found.
    pub fn remove_peer(&self, addr_or_node: &str) -> Option<String> {
        let needle = normalize_addr(addr_or_node);
        if needle.is_empty() {
            return None;
        }
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        let matched_node = guard
            .peers_by_id
            .values()
            .find(|p| {
                p.node_id.as_str().eq_ignore_ascii_case(&needle)
                    || p.label.eq_ignore_ascii_case(&needle)
                    || normalize_addr(&p.advertise_addr) == needle
            })
            .cloned()
            .or_else(|| {
                guard
                    .peers_by_addr
                    .get(&needle)
                    .and_then(|nid| guard.peers_by_id.get(nid))
                    .cloned()
            });

        let mut removed_any = false;
        let before_len = guard.configured_peer_addrs.len();
        let matched_id = matched_node.as_ref().map(|p| p.node_id.clone());
        let peer_addr_map = guard.peers_by_addr.clone();
        guard.configured_peer_addrs.retain(|a| {
            let norm = normalize_addr(a);
            let matches_raw = norm == needle;
            let matches_peer = matched_node
                .as_ref()
                .is_some_and(|p| normalize_addr(&p.advertise_addr) == norm)
                || matched_id
                    .as_ref()
                    .is_some_and(|id| peer_addr_map.get(&norm) == Some(id));
            !(matches_raw || matches_peer)
        });
        if guard.configured_peer_addrs.len() != before_len {
            removed_any = true;
        }

        if let Some(peer) = matched_node {
            guard.peers_by_id.remove(&peer.node_id);
            guard.peers_by_addr.retain(|_, nid| nid != &peer.node_id);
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
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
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
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        let mut known_ids: std::collections::HashSet<&NodeId> = guard
            .peers_by_id
            .keys()
            .filter(|id| *id != &self.self_node.node_id)
            .collect();
        let self_norm = self.self_advertise_addr.as_deref().map(normalize_addr);
        let mut uncontacted = std::collections::HashSet::new();
        for addr in &guard.configured_peer_addrs {
            let norm = normalize_addr(addr);
            if norm.is_empty() || self_norm.as_deref() == Some(norm.as_str()) {
                continue;
            }
            if let Some(nid) = guard.peers_by_addr.get(&norm) {
                if nid != &self.self_node.node_id {
                    known_ids.insert(nid);
                }
            } else {
                uncontacted.insert(norm);
            }
        }
        1 + known_ids.len() + uncontacted.len()
    }

    /// Total voting nodes participating in Raft elections & quorum (excludes non-voting worker/Sandbox nodes).
    pub fn total_voting_nodes(&self) -> usize {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        let self_vote = usize::from(!guard.self_platform.is_non_voting());
        let mut voting_peer_ids: std::collections::HashSet<&NodeId> = guard
            .peers_by_id
            .values()
            .filter(|p| p.node_id != self.self_node.node_id && !p.platform.is_non_voting())
            .map(|p| &p.node_id)
            .collect();
        let self_norm = self.self_advertise_addr.as_deref().map(normalize_addr);
        let mut uncontacted_configured_peers = std::collections::HashSet::new();
        for addr in &guard.configured_peer_addrs {
            let norm = normalize_addr(addr);
            if norm.is_empty() || self_norm.as_deref() == Some(norm.as_str()) {
                continue;
            }
            if let Some(nid) = guard.peers_by_addr.get(&norm) {
                if nid != &self.self_node.node_id
                    && !guard
                        .peers_by_id
                        .get(nid)
                        .is_some_and(|p| p.platform.is_non_voting())
                {
                    // Mapped by alias/health probe before full PeerInfo arrived: still counts
                    // once (deduplicated by NodeId!) as a voting peer so total_voting_nodes()
                    // never under-counts a 2-node cluster as 1.
                    voting_peer_ids.insert(nid);
                }
            } else {
                uncontacted_configured_peers.insert(norm);
            }
        }
        self_vote + voting_peer_ids.len() + uncontacted_configured_peers.len()
    }

    /// Record that a peer responding to an election vote request is non-voting (`--worker-only` or
    /// `--sandbox`) so `total_voting_nodes()` excludes it immediately even before `/v1/peer/announce`.
    pub fn mark_peer_non_voting(&self, node_id: NodeId, label: String, addr: &str) {
        if node_id == self.self_node.node_id {
            return;
        }
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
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
        dedup_configured_peer_addrs_for_state(
            &mut guard,
            self.self_advertise_addr.as_deref(),
            &self.self_node.node_id,
        );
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
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        if guard.self_platform.is_non_voting()
            || guard.role.is_leader()
            || guard.pending_reconciliation.is_some()
            || guard.unresolved_global_pause_error.is_some()
        {
            return false;
        }
        guard.last_leader_contact.elapsed() >= timeout
    }

    /// Build a `PeerVoteRequest` for a new election term (`term + 1`), voting for self.
    pub fn begin_election(&self, my_cursor: EventCursor) -> crate::error::Result<PeerVoteRequest> {
        let _io_guard = self
            .election_io_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let term = {
            let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
            guard.term += 1;
            let term = guard.term;
            guard.voted_for = Some(self.self_node.node_id.clone());
            guard.role = NodeRole::Electing { term };
            guard.last_leader_contact = Instant::now();
            term
        };
        self
            .store
            .save_election_state(term, Some(&self.self_node.node_id))?;

        Ok(PeerVoteRequest {
            term,
            candidate_id: self.self_node.node_id.clone(),
            candidate_label: self.self_node.label.clone(),
            candidate_addr: self.self_advertise_addr.clone().unwrap_or_default(),
            last_cursor: my_cursor,
            priority: deterministic_priority(&self.self_node.node_id),
        })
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
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        if guard.self_platform.is_non_voting()
            || guard.draining_shutdown
            || guard.pending_reconciliation.is_some()
            || guard.unresolved_global_pause_error.is_some()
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
            drop(guard);
            let _ = self.persist_election_and_role_unlocked(Some((highest_seen_term, None)), None);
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
            drop(guard);
            let _ = self.persist_election_and_role_unlocked(None, Some("leader"));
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
        // H16: Serialize vote persistence with `election_io_lock` and release `self.state.write()`
        // BEFORE synchronous `save_election_state` DB I/O so readers never block on storage I/O
        // while preserving C5 fail-closed vote durability.
        let _io_guard = self
            .election_io_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (
            stepped_down,
            prev_voted_for,
            mut vote_granted,
            persist_term,
            persist_voted_for,
        ) = {
            let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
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
            let prev_voted_for = guard.voted_for.clone();
            if req.term > guard.term {
                guard.term = req.term;
                guard.voted_for = None;
                guard.role = NodeRole::Electing { term: req.term };
                guard.lease_valid_until = None;
                guard.lease_valid_until_utc = None;
                stepped_down = was_leader;
            }

            // C5 (Raft §5.4.1): Compare candidate log term BEFORE sequence number so a candidate
            // with an older term can never win over a voter with newer-term committed entries.
            let can_vote = !guard.role.is_leader()
                && guard
                    .voted_for
                    .as_ref()
                    .is_none_or(|v| v == &req.candidate_id);
            let candidate_up_to_date = cursor_is_at_least_as_fresh(req.last_cursor, my_cursor);

            let vote_granted = can_vote && candidate_up_to_date;
            if vote_granted {
                guard.voted_for = Some(req.candidate_id.clone());
            }
            (
                stepped_down,
                prev_voted_for,
                vote_granted,
                guard.term,
                guard.voted_for.clone(),
            )
        };

        // C5: Persist (term, voted_for) durably OUTSIDE `self.state` BEFORE granting the vote;
        // fail closed on storage error.
        let save_res = self
            .store
            .save_election_state(persist_term, persist_voted_for.as_ref());

        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        if vote_granted {
            if let Err(err) = save_res {
                tracing::error!(
                    term = persist_term,
                    candidate = %req.candidate_id,
                    error = %err,
                    "refusing vote grant: failed to persist election state durably"
                );
                if guard.term == persist_term {
                    guard.voted_for = if stepped_down { None } else { prev_voted_for };
                }
                vote_granted = false;
            } else {
                guard.last_leader_contact = Instant::now();
            }
        } else if let Err(err) = save_res {
            tracing::warn!(
                term = persist_term,
                error = %err,
                "failed persisting updated election term state"
            );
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
            dedup_configured_peer_addrs_for_state(
                &mut guard,
                self.self_advertise_addr.as_deref(),
                &self.self_node.node_id,
            );
        }

        let (cur_leader_id, cur_leader_addr) = if vote_granted {
            (None, None)
        } else {
            match &guard.role {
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
            }
        };

        (
            PeerVoteResponse {
                term: guard.term,
                vote_granted,
                voter_id: self.self_node.node_id.clone(),
                voter_label: self.self_node.label.clone(),
                current_leader_id: cur_leader_id,
                current_leader_addr: cur_leader_addr,
                voter_non_voting: false,
            },
            stepped_down,
        )
    }

    /// Immediately adopt an already-active cluster Leader reported by a rejected `PeerVoteResponse`
    /// (`term >= guard.term`) so a newly joining peer transitions out of `Electing` to `Follower`
    /// without waiting an extra heartbeat round before accepting fail-closed C7 fenced RPCs.
    pub fn adopt_discovered_leader_from_vote(
        &self,
        resp: &PeerVoteResponse,
        responder_addr: &str,
    ) -> bool {
        if resp.vote_granted || resp.term == 0 {
            return false;
        }
        let Some(ref leader_id) = resp.current_leader_id else {
            return false;
        };
        if leader_id == &self.self_node.node_id {
            return false;
        }
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        if guard.role.is_leader()
            || guard.pending_reconciliation.is_some()
            || resp.term < guard.term
        {
            return false;
        }
        let prev_term = guard.term;
        let prev_leader = match &guard.role {
            NodeRole::Follower { leader_id, .. } => Some(leader_id.clone()),
            _ => None,
        };
        let mut persist_term: Option<u64> = None;
        if resp.term > guard.term {
            guard.term = resp.term;
            guard.voted_for = None;
            persist_term = Some(guard.term);
        }
        let effective_addr = resp
            .current_leader_addr
            .as_deref()
            .map(normalize_addr)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let norm = normalize_addr(responder_addr);
                (!norm.is_empty()).then_some(norm)
            });
        let leader_label = if leader_id == &resp.voter_id && !resp.voter_label.trim().is_empty() {
            resp.voter_label.clone()
        } else {
            leader_id.to_string()
        };
        guard.role = NodeRole::Follower {
            term: resp.term,
            leader_id: leader_id.clone(),
            leader_label,
            leader_addr: effective_addr.clone(),
        };
        guard.last_leader_contact = Instant::now();
        guard.lease_valid_until = None;
        guard.lease_valid_until_utc = None;
        guard.missed_quorum_rounds = 0;
        if guard.pending_reconciliation.is_none() {
            guard.cluster_health = ClusterHealthState::Healthy;
            guard.degraded_reason = None;
        }
        if let Some(addr) = effective_addr {
            guard.peers_by_addr.insert(addr.clone(), leader_id.clone());
            let norm_resp = normalize_addr(responder_addr);
            if !norm_resp.is_empty() && leader_id == &resp.voter_id {
                guard.peers_by_addr.insert(norm_resp, leader_id.clone());
            }
            dedup_configured_peer_addrs_for_state(
                &mut guard,
                self.self_advertise_addr.as_deref(),
                &self.self_node.node_id,
            );
        }
        let changed = prev_leader.as_ref() != Some(leader_id) || prev_term != resp.term;
        drop(guard);
        let _ = self.persist_election_and_role_unlocked(
            persist_term.map(|t| (t, None)),
            Some("follower"),
        );
        changed
    }

    /// Handle an incoming Leader heartbeat. Returns `(response, leadership_changed)`.
    pub fn handle_heartbeat(
        &self,
        req: PeerHeartbeatRequest,
        my_applied_cursor: EventCursor,
        my_mesh_provider: Option<MeshProviderKind>,
    ) -> (PeerHeartbeatResponse, bool) {
        let requires_quorum = self.requires_quorum();
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());

        // M3: Deterministic same-term dual-leader collision tie-break so two simultaneous Leaders
        // at the exact same term never mutually depose each other into an oscillation loop.
        // Prefer strictly fresher `(term, seq)` log cursor, breaking exact cursor ties by a strict
        // total order on `(deterministic_priority(node_id), node_id)`.
        // Exception: a standalone node with no configured peers that was NOT previously Leader at
        // boot yields on an exact cursor tie to an inviting/existing cluster Leader at the same
        // term (covers both `connect_peer_node` onto a fresh node and an isolated former Follower
        // re-receiving heartbeats from its Leader), while still winning if it has a strictly
        // fresher log cursor.
        let is_unpaired_non_prior_leader = guard.configured_peer_addrs.is_empty()
            && guard.peers_by_id.is_empty()
            && !self.was_previously_leader_at_boot;
        let same_term_dual_leader_self_wins = !guard.self_platform.is_non_voting()
            && guard.role.is_leader()
            && req.leader_id != self.self_node.node_id
            && req.term == guard.term
            && (cursor_is_strictly_fresher(my_applied_cursor, req.head_cursor)
                || (!is_unpaired_non_prior_leader
                    && my_applied_cursor == req.head_cursor
                    && self_wins_same_term_tiebreak(&self.self_node.node_id, &req.leader_id)));

        // AA-003 / AA-007: In 2-node Availability/Auto mode, prevent a partitioned node with a
        // strictly stale log that self-promoted at `term + 1` from deposing the surviving leader
        // that actually completed work. Bump our term above the stale caller so it steps down
        // and reconciles from us!
        let stale_two_node_takeover = !requires_quorum
            && !guard.self_platform.is_non_voting()
            && guard.role.is_leader()
            && req.leader_id != self.self_node.node_id
            && req.term > guard.term
            && cursor_is_strictly_fresher(my_applied_cursor, req.head_cursor);

        let keep_self_leader_and_bump = (same_term_dual_leader_self_wins
            || stale_two_node_takeover)
            && guard.unresolved_global_pause_error.is_none();

        // C1: Non-voting (`--worker-only` / `--sandbox`) peers MUST enforce monotonic term
        // (`req.term > 0 && req.term >= guard.term`, matching `record_non_voting_leader_discovery`)
        // so stale leaders can NEVER downgrade `guard.term` and defeat `authorize_leader_fencing()`.
        let accepted = if guard.self_platform.is_non_voting() {
            req.term > 0 && req.term >= guard.term
        } else {
            req.term >= guard.term && !keep_self_leader_and_bump
        };
        let mut role_changed = false;
        let mut persist_election: Option<(u64, Option<NodeId>)> = None;
        let mut persist_last_role: Option<&'static str> = None;

        if keep_self_leader_and_bump {
            let new_term = req.term.saturating_add(1);
            guard.term = new_term;
            guard.voted_for = Some(self.self_node.node_id.clone());
            guard.role = NodeRole::Leader {
                term: new_term,
                elected_at: Utc::now(),
            };
            guard.last_leader_contact = Instant::now();
            // Record the deposed peer's address so our very next bumped-term heartbeat converges it
            // cleanly into Follower instead of leaving it stranded in Electing.
            let peer_addr = normalize_addr(&req.leader_addr);
            if !peer_addr.is_empty()
                && self
                    .self_advertise_addr
                    .as_deref()
                    .map(normalize_addr)
                    .as_deref()
                    != Some(peer_addr.as_str())
            {
                guard
                    .peers_by_addr
                    .insert(peer_addr.clone(), req.leader_id.clone());
                let already_cfg = guard.configured_peer_addrs.iter().any(|a| {
                    let n = normalize_addr(a);
                    n == peer_addr || guard.peers_by_addr.get(&n) == Some(&req.leader_id)
                });
                if !already_cfg {
                    guard.configured_peer_addrs.push(peer_addr);
                }
                dedup_configured_peer_addrs_for_state(
                    &mut guard,
                    self.self_advertise_addr.as_deref(),
                    &self.self_node.node_id,
                );
            }
            persist_election = Some((guard.term, guard.voted_for.clone()));
            role_changed = true;
        } else if accepted {
            let prev_leader = match &guard.role {
                NodeRole::Follower { leader_id, .. } => Some(leader_id.clone()),
                NodeRole::Leader { .. } => Some(self.self_node.node_id.clone()),
                NodeRole::Electing { .. } => None,
            };
            let prev_term = guard.term;
            if req.term > guard.term {
                guard.term = req.term;
                guard.voted_for = None;
                persist_election = Some((guard.term, None));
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
            if prev_leader.as_ref() != Some(&req.leader_id) || prev_term != req.term {
                persist_last_role = Some("follower");
            }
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
                let leader_already_configured = guard.configured_peer_addrs.iter().any(|a| {
                    let norm = normalize_addr(a);
                    norm == addr || guard.peers_by_addr.get(&norm) == Some(&req.leader_id)
                });
                if !leader_already_configured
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

            // Accepted heartbeats carry the leader's complete membership, including offline peers.
            let removed: std::collections::HashSet<_> = guard
                .peers_by_id
                .keys()
                .filter(|id| {
                    **id != req.leader_id && !req.known_peers.iter().any(|p| &p.node_id == *id)
                })
                .cloned()
                .collect();
            let stale: std::collections::HashSet<_> = guard
                .peers_by_addr
                .iter()
                .filter(|(_, id)| removed.contains(*id))
                .map(|(addr, _)| addr.clone())
                .collect();
            guard
                .configured_peer_addrs
                .retain(|a| !stale.contains(&normalize_addr(a)));
            guard.peers_by_id.retain(|id, _| !removed.contains(id));
            guard.peers_by_addr.retain(|_, id| !removed.contains(id));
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
            dedup_configured_peer_addrs_for_state(
                &mut guard,
                self.self_advertise_addr.as_deref(),
                &self.self_node.node_id,
            );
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
        drop(guard);
        if let Err(err) =
            self.persist_election_and_role_unlocked(persist_election, persist_last_role)
        {
            tracing::warn!(
                term = resp.term,
                error = %err,
                "failed persisting heartbeat election state"
            );
        }
        (resp, role_changed)
    }

    /// Register this daemon's compile-time & binary SHA-256 build identity.
    pub fn set_self_build(&self, build: NodeBuildInfo) {
        self.state.write().unwrap_or_else(|e| e.into_inner()).self_build = Some(build);
    }

    /// Return this daemon's registered build identity (if initialized by `anvil-agentd`).
    pub fn self_build(&self) -> Option<NodeBuildInfo> {
        self.state.read().unwrap_or_else(|e| e.into_inner()).self_build.clone()
    }

    /// Update this daemon's live peer self-update status advertised in heartbeat responses.
    pub fn set_self_update_status(&self, status: PeerUpdateNodeStatus) {
        self.state
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .self_update_status = Some(status);
    }

    /// Return this daemon's current self-update status snapshot.
    pub fn self_update_status(&self) -> Option<PeerUpdateNodeStatus> {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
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
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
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
        let term = self.current_term();
        self.record_peer_heartbeat_ack_with_cursor(
            peer_addr,
            ack,
            EventCursor::new(term, my_head_seq),
        )
    }

    /// Record a heartbeat acknowledgment comparing full `(term, seq)` log freshness (`C5`/`M3`).
    pub fn record_peer_heartbeat_ack_with_cursor(
        &self,
        peer_addr: &str,
        ack: PeerHeartbeatResponse,
        my_head_cursor: EventCursor,
    ) -> (Option<PeerInfo>, bool) {
        let requires_quorum = self.requires_quorum();
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        let addr = normalize_addr(peer_addr);
        let mut stepped_down = false;
        let mut persist_election: Option<(u64, Option<NodeId>)> = None;

        if ack.term > guard.term && !ack.follower_platform.is_non_voting() {
            let stale_two_node_peer = !requires_quorum
                && guard.role.is_leader()
                && guard.unresolved_global_pause_error.is_none()
                && cursor_is_strictly_fresher(my_head_cursor, ack.last_applied_cursor);
            if stale_two_node_peer {
                let new_term = ack.term.saturating_add(1);
                guard.term = new_term;
                guard.voted_for = Some(self.self_node.node_id.clone());
                guard.role = NodeRole::Leader {
                    term: new_term,
                    elected_at: Utc::now(),
                };
                guard.last_leader_contact = Instant::now();
                persist_election = Some((guard.term, guard.voted_for.clone()));
            } else {
                guard.term = ack.term;
                guard.voted_for = None;
                guard.role = NodeRole::Electing { term: ack.term };
                guard.last_leader_contact = Instant::now();
                guard.lease_valid_until = None;
                guard.lease_valid_until_utc = None;
                persist_election = Some((guard.term, None));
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
        dedup_configured_peer_addrs_for_state(
            &mut guard,
            self.self_advertise_addr.as_deref(),
            &self.self_node.node_id,
        );
        let changed = if !was_online { Some(info) } else { None };
        drop(guard);
        if persist_election.is_some() {
            let _ = self.persist_election_and_role_unlocked(persist_election, None);
        }
        (changed, stepped_down)
    }

    /// Register a non-disruptive peer announcement (e.g. a non-voting Sandbox node joining an
    /// active cluster) without touching election term, leadership role, or voting quorum.
    pub fn record_peer_announce(&self, req: PeerAnnounceRequest) -> (PeerAnnounceResponse, PeerInfo) {
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        let addr = normalize_addr(&req.advertise_addr);
        if !addr.is_empty()
            && self
                .self_advertise_addr
                .as_deref()
                .map(normalize_addr)
                .as_deref()
                != Some(addr.as_str())
        {
            guard.peers_by_addr.insert(addr.clone(), req.node_id.clone());
            let peer_already_configured = guard.configured_peer_addrs.iter().any(|a| {
                let norm = normalize_addr(a);
                norm == addr || guard.peers_by_addr.get(&norm) == Some(&req.node_id)
            });
            if !peer_already_configured {
                guard.configured_peer_addrs.push(addr.clone());
            }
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
        dedup_configured_peer_addrs_for_state(
            &mut guard,
            self.self_advertise_addr.as_deref(),
            &self.self_node.node_id,
        );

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
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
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
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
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
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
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
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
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
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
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
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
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

/// Raft §5.4.1 log freshness predicate: compares `term` strictly before `seq`.
fn cursor_is_at_least_as_fresh(candidate: EventCursor, local: EventCursor) -> bool {
    candidate.term > local.term
        || (candidate.term == local.term && candidate.seq >= local.seq)
}

/// Strict Raft log freshness order: `a` has strictly fresher `(term, seq)` than `b`.
fn cursor_is_strictly_fresher(a: EventCursor, b: EventCursor) -> bool {
    a.term > b.term || (a.term == b.term && a.seq > b.seq)
}

/// Deterministic strict total order for breaking exact same-term, equal-cursor dual-leader ties.
fn self_wins_same_term_tiebreak(self_id: &NodeId, other_id: &NodeId) -> bool {
    (deterministic_priority(self_id), self_id.as_str())
        > (deterministic_priority(other_id), other_id.as_str())
}

/// Deduplicate `configured_peer_addrs` by normalized address and resolved `NodeId`,
/// excluding empty strings and `self_advertise_addr` / `self_node_id` aliases (`H7`).
fn dedup_configured_peer_addrs_for_state(
    guard: &mut LeadershipState,
    self_advertise_addr: Option<&str>,
    self_node_id: &NodeId,
) {
    let self_norm = self_advertise_addr.map(normalize_addr);
    let mut seen_addrs = std::collections::HashSet::new();
    let mut seen_nodes = std::collections::HashSet::new();
    let mut deduped = Vec::with_capacity(guard.configured_peer_addrs.len());
    for raw in &guard.configured_peer_addrs {
        let norm = normalize_addr(raw);
        let norm = guard
            .peers_by_addr
            .get(&norm)
            .and_then(|id| guard.peers_by_id.get(id))
            .map(|p| normalize_addr(&p.advertise_addr))
            .filter(|s| !s.is_empty())
            .unwrap_or(norm);
        if norm.is_empty() || self_norm.as_deref() == Some(norm.as_str()) {
            continue;
        }
        if !seen_addrs.insert(norm.clone()) {
            continue;
        }
        if let Some(nid) = guard.peers_by_addr.get(&norm) {
            if nid == self_node_id || !seen_nodes.insert(nid.clone()) {
                continue;
            }
        }
        deduped.push(norm);
    }
    guard.configured_peer_addrs = deduped;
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
        )
        .unwrap();
        // Simulate Leader winning term 1 with 1 voting peer (2 votes total: self + peer).
        let vote_req = leader.begin_election(EventCursor::new(0, 0)).unwrap();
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
        )
        .unwrap();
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
        )
        .unwrap();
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
        )
        .unwrap();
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
        )
        .unwrap();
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
        follower
            .set_pending_reconciliation(summary.clone())
            .unwrap();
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
        )
        .unwrap();
        let loaded = restarted
            .pending_reconciliation()
            .expect("pending reconciliation must survive restart");
        assert_eq!(loaded.local_seq, 55);
        assert_eq!(restarted.cluster_health(), ClusterHealthState::Reconciling);
        assert!(!restarted.election_timeout_elapsed(Duration::ZERO));
        assert_eq!(restarted.complete_election(5, 2, 1, 5), None);

        restarted.clear_pending_reconciliation().unwrap();
        assert!(restarted.pending_reconciliation().is_none());
        assert_eq!(restarted.cluster_health(), ClusterHealthState::Healthy);
        assert_eq!(store.load_pending_reconciliation().unwrap(), None);
    }

    #[test]
    fn c5_raft_vote_log_freshness_compares_term_before_seq_and_persists_vote_across_restart() {
        let store = Arc::new(DaemonStore::open_in_memory().unwrap());
        let voter = LeadershipController::new(
            test_identity("node-voter", "voter"),
            Some("http://127.0.0.1:4181".into()),
            FailoverPolicy::Auto,
            vec!["http://127.0.0.1:4180".into()],
            vec!["codex".into()],
            NodePlatform::default(),
            Arc::clone(&store),
        )
        .unwrap();

        let mk_vote = |term: u64, cid: &str, cursor: EventCursor| PeerVoteRequest {
            term,
            candidate_id: NodeId::new(cid),
            candidate_label: cid.to_string(),
            candidate_addr: format!("http://127.0.0.1:419{}", cid.len()),
            last_cursor: cursor,
            priority: 0,
        };

        // 1. Candidate has LOWER term (2) but HIGHER seq (500) vs voter's (term=3, seq=10): MUST DENY!
        let r1 = voter.handle_vote_request(
            mk_vote(4, "cand-stale-term", EventCursor::new(2, 500)),
            EventCursor::new(3, 10),
        );
        assert!(
            !r1.vote_granted,
            "C5: candidate with older log term must NEVER win vote even with higher seq"
        );
        assert_eq!(r1.term, 4);

        // 2. Candidate has HIGHER term (4) but LOWER seq (1) vs voter's (term=3, seq=500): MUST GRANT!
        let r2 = voter.handle_vote_request(
            mk_vote(4, "cand-newer-term", EventCursor::new(4, 1)),
            EventCursor::new(3, 500),
        );
        assert!(
            r2.vote_granted,
            "C5: candidate with higher log term must win vote even with lower seq"
        );

        // 3. Restart voter against the same DaemonStore: persisted (term=4, voted_for=cand-newer-term)
        //    must reject a different candidate in term 4, while remaining idempotent for cand-newer-term.
        drop(voter);
        let restarted = LeadershipController::new(
            test_identity("node-voter", "voter"),
            Some("http://127.0.0.1:4181".into()),
            FailoverPolicy::Auto,
            vec!["http://127.0.0.1:4180".into()],
            vec!["codex".into()],
            NodePlatform::default(),
            Arc::clone(&store),
        )
        .unwrap();
        let r_dup = restarted.handle_vote_request(
            mk_vote(4, "cand-other", EventCursor::new(4, 999)),
            EventCursor::new(3, 1),
        );
        assert!(
            !r_dup.vote_granted,
            "C5: restarted voter must not double-vote for a second candidate in term 4"
        );
        let r_same = restarted.handle_vote_request(
            mk_vote(4, "cand-newer-term", EventCursor::new(4, 1)),
            EventCursor::new(3, 500),
        );
        assert!(
            r_same.vote_granted,
            "C5: restarted voter may idempotently re-confirm vote for same candidate in term 4"
        );

        // 4. Equal term: lower seq denies, higher/equal seq grants in new term 5.
        let r_eq_low = restarted.handle_vote_request(
            mk_vote(5, "cand-eq-low", EventCursor::new(4, 9)),
            EventCursor::new(4, 10),
        );
        assert!(!r_eq_low.vote_granted);
        let r_eq_hi = restarted.handle_vote_request(
            mk_vote(5, "cand-eq-hi", EventCursor::new(4, 10)),
            EventCursor::new(4, 10),
        );
        assert!(r_eq_hi.vote_granted);
    }

    #[test]
    fn h7_aliased_peer_addresses_deduplicate_total_voting_nodes_and_preserve_two_node_availability() {
        let store = Arc::new(DaemonStore::open_in_memory().unwrap());
        let node_a = LeadershipController::new(
            test_identity("node-a", "ubuntu-wsl"),
            Some("http://100.64.0.1:4180".into()),
            FailoverPolicy::Auto,
            vec!["http://10.0.0.2:4181".into()], // dialed LAN alias
            vec!["codex".into()],
            NodePlatform::default(),
            store,
        )
        .unwrap();
        assert_eq!(node_a.total_voting_nodes(), 2);
        assert!(!node_a.requires_quorum());

        // Node B sends a heartbeat advertising its Tailscale/NetBird overlay address instead of LAN alias.
        let (hb, _) = node_a.handle_heartbeat(
            PeerHeartbeatRequest {
                term: 2,
                leader_id: NodeId::new("node-b"),
                leader_label: "archlinux".into(),
                leader_addr: "http://100.64.0.2:4181".into(),
                head_cursor: EventCursor::new(2, 1),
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

        // Once the dialed alias URL resolves to `node-b`, total_voting_nodes MUST collapse back to 2
        // (never inflated to 3!) and Auto policy MUST remain 2-node Availability (requires_quorum=false).
        node_a.bind_peer_addr_alias(
            "http://10.0.0.2:4181",
            NodeId::new("node-b"),
            Some("http://100.64.0.2:4181"),
        );
        assert_eq!(node_a.total_voting_nodes(), 2);
        assert_eq!(node_a.total_known_nodes(), 2);
        assert!(!node_a.requires_quorum());
        assert_eq!(node_a.quorum_size(), 1);
        assert_eq!(node_a.configured_peer_addrs().len(), 1);
        assert!(node_a.unmapped_configured_peer_addrs().is_empty());

        // Removing the peer by either alias cleans both addresses cleanly.
        assert!(node_a.remove_peer("http://10.0.0.2:4181").is_some());
        assert_eq!(node_a.total_voting_nodes(), 1);
        assert!(node_a.configured_peer_addrs().is_empty());
    }

    #[test]
    fn m3_same_term_dual_leader_tiebreak_is_deterministic_and_avoids_mutual_stepdown() {
        let store_a = Arc::new(DaemonStore::open_in_memory().unwrap());
        let store_b = Arc::new(DaemonStore::open_in_memory().unwrap());

        // Both nodes promote independently at term 2 (symmetric 2-node Availability partition).
        let a = LeadershipController::new(
            test_identity("node-alpha", "alpha"),
            Some("http://127.0.0.1:4180".into()),
            FailoverPolicy::Availability,
            vec!["http://127.0.0.1:4181".into()],
            vec!["codex".into()],
            NodePlatform::default(),
            store_a,
        )
        .unwrap();
        let b = LeadershipController::new(
            test_identity("node-beta", "beta"),
            Some("http://127.0.0.1:4181".into()),
            FailoverPolicy::Availability,
            vec!["http://127.0.0.1:4180".into()],
            vec!["codex".into()],
            NodePlatform::default(),
            store_b,
        )
        .unwrap();
        let ta = a.begin_election(EventCursor::new(1, 5)).unwrap().term;
        let tb = b.begin_election(EventCursor::new(1, 5)).unwrap().term;
        assert_eq!(ta, tb);
        assert_eq!(a.complete_election(ta, 1, 0, ta), Some(ta));
        assert_eq!(b.complete_election(tb, 1, 0, tb), Some(tb));
        assert!(a.is_leader() && b.is_leader());

        let hb_from_a = a
            .build_heartbeat_request(EventCursor::new(1, 5), None, 0)
            .unwrap();
        let hb_from_b = b
            .build_heartbeat_request(EventCursor::new(1, 5), None, 0)
            .unwrap();

        // Exact cursor tie at same term: strictly ONE stays Leader (and bumps term) while the OTHER steps down!
        let (resp_a, _) = a.handle_heartbeat(hb_from_b, EventCursor::new(1, 5), None);
        let (resp_b, _) = b.handle_heartbeat(hb_from_a, EventCursor::new(1, 5), None);
        assert_ne!(
            resp_a.accepted, resp_b.accepted,
            "M3: exactly one leader must win same-term equal-cursor tie-break"
        );
        assert_ne!(
            a.is_leader(),
            b.is_leader(),
            "M3: leaders must not both stay Leader or both step down"
        );
        let winner_term = if a.is_leader() {
            a.current_term()
        } else {
            b.current_term()
        };
        assert_eq!(winner_term, ta + 1);
    }

    #[test]
    fn c7_non_voting_announce_discovery_sets_follower_role_immediately() {
        let store = Arc::new(DaemonStore::open_in_memory().unwrap());
        let mut plat = NodePlatform::default();
        plat.worker_only = true;
        let worker = LeadershipController::new(
            test_identity("node-worker", "archlinux"),
            Some("http://127.0.0.1:4181".into()),
            FailoverPolicy::Auto,
            vec!["http://127.0.0.1:4180".into()],
            vec!["codex".into()],
            plat,
            store,
        )
        .unwrap();
        assert!(matches!(worker.role(), NodeRole::Electing { .. }));

        let changed = worker.record_non_voting_leader_discovery(&PeerAnnounceResponse {
            accepted: true,
            term: 7,
            responder_id: NodeId::new("node-leader"),
            responder_label: "ubuntu-wsl".into(),
            leader_id: Some(NodeId::new("node-leader")),
            leader_label: Some("ubuntu-wsl".into()),
            leader_addr: Some("http://127.0.0.1:4180".into()),
        });
        assert!(changed);
        assert!(matches!(
            worker.role(),
            NodeRole::Follower {
                term: 7,
                ref leader_id,
                ..
            } if leader_id.as_str() == "node-leader"
        ));
    }

    #[test]
    fn phase_b_c1_non_voting_heartbeat_enforces_monotonic_term() {
        let store = Arc::new(DaemonStore::open_in_memory().unwrap());
        let mut plat = NodePlatform::default();
        plat.worker_only = true;
        let worker = LeadershipController::new(
            test_identity("node-worker", "archlinux"),
            Some("http://127.0.0.1:4181".into()),
            FailoverPolicy::Auto,
            vec!["http://127.0.0.1:4180".into()],
            vec!["codex".into()],
            plat,
            store,
        )
        .unwrap();

        let mk_hb = |term: u64, lid: &str, addr: &str| PeerHeartbeatRequest {
            term,
            leader_id: NodeId::new(lid),
            leader_label: lid.into(),
            leader_addr: addr.into(),
            head_cursor: EventCursor::new(term, 10),
            known_peers: Vec::new(),
            leader_harnesses: vec!["codex".into()],
            mesh_provider: None,
            leader_platform: NodePlatform::default(),
            state_epoch: 0,
            quorum_size: 1,
            lease_duration_ms: 4_000,
            leader_build: None,
            staged_releases: Vec::new(),
            auto_update_enabled: None,
        };

        // Term 0 heartbeat rejected even on fresh non-voting worker.
        let (r0, changed0) = worker.handle_heartbeat(
            mk_hb(0, "node-zero", "http://127.0.0.1:4190"),
            EventCursor::new(0, 0),
            None,
        );
        assert!(!r0.accepted && !changed0);

        // Term 7 heartbeat accepted -> establishes authoritative leader & term 7.
        let (r7, changed7) = worker.handle_heartbeat(
            mk_hb(7, "node-leader-new", "http://127.0.0.1:4180"),
            EventCursor::new(0, 0),
            None,
        );
        assert!(r7.accepted && changed7);
        assert_eq!(worker.current_term(), 7);
        assert_eq!(worker.leader_id(), Some(NodeId::new("node-leader-new")));

        // C1: Stale lower-term heartbeat (term 5) MUST be rejected and NEVER downgrade guard.term or leader_id!
        let (r5, changed5) = worker.handle_heartbeat(
            mk_hb(5, "node-leader-stale", "http://127.0.0.1:4189"),
            EventCursor::new(0, 0),
            None,
        );
        assert!(!r5.accepted && !changed5);
        assert_eq!(r5.term, 7);
        assert_eq!(worker.current_term(), 7);
        assert_eq!(
            worker.leader_id(),
            Some(NodeId::new("node-leader-new")),
            "C1: stale leader heartbeat must not overwrite non-voting follower's active leader"
        );

        // Higher term 8 heartbeat accepted cleanly.
        let (r8, changed8) = worker.handle_heartbeat(
            mk_hb(8, "node-leader-v8", "http://127.0.0.1:4182"),
            EventCursor::new(0, 0),
            None,
        );
        assert!(r8.accepted && changed8);
        assert_eq!(worker.current_term(), 8);
        assert_eq!(worker.leader_id(), Some(NodeId::new("node-leader-v8")));
    }

    #[test]
    fn phase_b_h2_and_h12_refcounted_takeover_guard_and_draining_quorum_fencing() {
        let store = Arc::new(DaemonStore::open_in_memory().unwrap());
        let leader = LeadershipController::new(
            test_identity("node-a", "ubuntu-wsl"),
            Some("http://127.0.0.1:4180".into()),
            FailoverPolicy::Quorum,
            vec![
                "http://127.0.0.1:4181".into(),
                "http://127.0.0.1:4182".into(),
            ],
            vec!["codex".into()],
            NodePlatform::default(),
            store,
        )
        .unwrap();
        let term = leader.begin_election(EventCursor::new(0, 0)).unwrap().term;
        assert_eq!(
            leader.complete_election_with_lease(term, 2, 2, term, Duration::from_secs(5)),
            Some(term)
        );
        assert!(leader.is_writable_leader());
        assert!(leader.is_leader_for_takeover_reconciliation());

        // H2: Refcounted RAII guards keep barrier active until ALL guards drop (even across panic).
        let g1 = leader.enter_takeover_reconciliation();
        assert!(leader.is_reconciling_takeover());
        assert!(!leader.is_writable_leader());
        assert!(leader.is_leader_for_takeover_reconciliation());
        let panic_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g2 = leader.enter_takeover_reconciliation();
            panic!("simulated panic during nested takeover reconciliation");
        }));
        assert!(panic_res.is_err());
        assert!(
            leader.is_reconciling_takeover(),
            "H2: outer guard must remain active after inner guard unwinds"
        );
        drop(g1);
        assert!(
            !leader.is_reconciling_takeover(),
            "H2: barrier must release once final guard drops"
        );
        assert!(leader.is_writable_leader());

        // H12: Draining shutdown must block `is_leader_for_takeover_reconciliation()`.
        leader.set_draining_shutdown(true);
        assert!(!leader.is_leader_for_takeover_reconciliation());
        assert!(!leader.is_writable_leader());
        leader.set_draining_shutdown(false);
        assert!(leader.is_leader_for_takeover_reconciliation());
    }

    #[test]
    fn phase_b_m6_corrupt_persisted_term_fails_closed() {
        let store = Arc::new(DaemonStore::open_in_memory().unwrap());
        store
            .save_election_state(9, Some(&NodeId::new("node-cand")))
            .unwrap();
        let (term, voted) = store.load_election_state().unwrap();
        assert_eq!(term, 9);
        assert_eq!(voted, Some(NodeId::new("node-cand")));

        // Corrupt persisted 'term' -> MUST fail closed instead of resetting to 0!
        store.set_meta("term", "corrupt-term-xyz").unwrap();
        assert!(
            store.load_election_state().is_err(),
            "M6: load_election_state must fail closed on unparseable non-empty term"
        );
        let err = LeadershipController::new(
            test_identity("node-a", "ubuntu-wsl"),
            Some("http://127.0.0.1:4180".into()),
            FailoverPolicy::Auto,
            Vec::new(),
            vec!["codex".into()],
            NodePlatform::default(),
            Arc::clone(&store),
        );
        assert!(
            err.is_err(),
            "M6: LeadershipController::new must propagate corrupt term storage error"
        );
    }
}
