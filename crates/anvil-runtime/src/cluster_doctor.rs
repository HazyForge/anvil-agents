use std::time::Duration;

use anvil_protocol::{
    ClusterDoctorReport, ClusterStatus, DoctorCheckDto, DoctorOverallStatus, DoctorSeverity,
    GlobalGoalStatus, GoalDispatchStatus, NodeResourceSnapshot, OperationalProjectDigest,
    OperationalStateSummaryDto, PeerBrowserRpcRequest, PeerBrowserRpcResponse,
    PeerTelemetryRequest, is_loopback_http_url,
};
use chrono::Utc;
use futures_util::future::join_all;

use super::AnvilRuntime;
use DoctorSeverity::{Fail, Pass, Warn};

const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
// Ignore small gaps caused by the heartbeat and replication loops sampling at different times.
const REPLICATION_LAG_WARN_EVENTS: u64 = 100;
// The veto loop runs every five seconds. Allow time for dispatch and the next tick.
const OVERDUE_VETO_GRACE_SECS: i64 = 30;

impl AnvilRuntime {
    /// Build a read-only diagnostic report on the elected leader.
    pub async fn build_cluster_doctor_report(&self) -> ClusterDoctorReport {
        let cluster = self.cluster_status().await;
        let active_profile_id = self.active_profile_info().0;
        let state_epoch = self.state_epoch();
        let (parity, operational_consistency, resources, browser, build_readiness, goals, quotas) = tokio::join!(
            self.doctor_profile_parity(&cluster, &active_profile_id, state_epoch),
            self.doctor_operational_state_consistency(&cluster),
            tokio::time::timeout(PROBE_TIMEOUT, self.inspect_node_resources(None)),
            self.doctor_browser_readiness(&cluster),
            self.doctor_build_readiness(&cluster),
            self.doctor_goal_director(),
            tokio::time::timeout(PROBE_TIMEOUT, self.inspect_subscription_quotas(false)),
        );

        let mut checks = vec![leadership_check(&cluster), parity, operational_consistency];
        let resource_check = match resources {
            Ok(snapshot) => {
                let mut severity = Pass;
                let mut details = Vec::new();
                for (id, label) in
                    std::iter::once((&cluster.self_node.node_id, &cluster.self_node.label)).chain(
                        cluster
                            .peers
                            .iter()
                            .filter(|peer| peer.online)
                            .map(|peer| (&peer.node_id, &peer.label)),
                    )
                {
                    let (level, summary) = snapshot
                        .nodes
                        .iter()
                        .find(|node| node.node_id == id.as_str() && node.online)
                        .map(resource_health)
                        .unwrap_or_else(|| (Warn, "resource telemetry unavailable".into()));
                    severity = worst_severity(severity, level);
                    details.push(format!("{label}: {} — {summary}", level.as_str()));
                }
                (severity, details.join("; "))
            }
            Err(_) => (Warn, "Resource telemetry probe timed out".into()),
        };
        checks.push(check(
            "disk_and_memory", "Disk and memory", resource_check.0, resource_check.1,
            "Free disk space or reduce memory pressure on affected nodes. Verify telemetry if unavailable.",
        ));
        checks.extend([browser, build_readiness, goals]);

        let llm = self.llm_status();
        let mut severity = Pass;
        let mut details = Vec::new();
        if llm.configured {
            details.push(format!("LLM configured ({}, {})", llm.provider, llm.model));
        } else {
            severity = Fail;
            details.push("LLM is unconfigured".into());
        }
        match quotas {
            Ok(snapshot) => {
                let mut windows = 0;
                for subscription in &snapshot.subscriptions {
                    if subscription.status == "error" {
                        severity = worst_severity(severity, Warn);
                        details.push(format!(
                            "{} quota probe failed on {}",
                            subscription.display_name, subscription.source_node
                        ));
                    }
                    for window in &subscription.windows {
                        windows += 1;
                        if quota_severity(window.remaining_percent) == Warn {
                            severity = worst_severity(severity, Warn);
                            details.push(format!(
                                "{} {} on {} has {:.1}% remaining",
                                subscription.display_name,
                                window.label,
                                subscription.source_node,
                                window.remaining_percent
                            ));
                        }
                    }
                }
                details.push(format!("{windows} quota windows sampled"));
            }
            Err(_) => {
                severity = worst_severity(severity, Warn);
                details.push("Quota probe timed out".into());
            }
        }
        checks.push(check(
            "llm_and_quotas", "LLM and quotas", severity, details.join("; "),
            "Verify the daemon LLM configuration and subscription access. Wait for low quota windows to reset.",
        ));

        let (overall_status, passed, warnings, failures) =
            classify(checks.iter().map(|c| c.severity));
        ClusterDoctorReport {
            overall_status,
            passed,
            warnings,
            failures,
            active_profile_id,
            state_epoch,
            generated_at: Utc::now(),
            checks,
        }
    }

    async fn doctor_profile_parity(
        &self,
        cluster: &ClusterStatus,
        profile_id: &str,
        epoch: u64,
    ) -> DoctorCheckDto {
        let ops = self.peer_ops();
        let observations = join_all(
            cluster
                .peers
                .iter()
                .filter(|peer| peer.online && !peer.platform.is_non_voting())
                .map(|peer| {
            let ops = ops.as_deref();
            async move {
                let Some(ops) = ops else { return (peer, None) };
                // Brief convergence retry (up to 3 attempts × 350ms) so an immediate doctor call
                // right after `profile switch` doesn't race follower epoch replication.
                let mut latest: Option<(String, u64)> = None;
                for attempt in 0..3 {
                    let response = tokio::time::timeout(
                        PROBE_TIMEOUT,
                        ops.inspect_peer_telemetry(
                            peer.node_id.as_str(),
                            &peer.label,
                            PeerTelemetryRequest {
                                include_resources: false,
                                include_quotas: false,
                                refresh_quotas: false,
                                include_operational_state: false,
                            },
                        ),
                    )
                    .await
                    .ok()
                    .filter(|response| response.ok);
                    latest = response.and_then(|r| r.active_profile_id.zip(r.state_epoch));
                    if let Some((ref id, peer_epoch)) = latest
                        && id == profile_id
                        && peer_epoch == epoch
                    {
                        break;
                    }
                    if attempt < 2 {
                        tokio::time::sleep(Duration::from_millis(350)).await;
                    }
                }
                (peer, latest)
            }
        }))
        .await;
        let mut severity = Pass;
        let mut details = vec![format!("Leader profile {profile_id}, epoch {epoch}")];
        let mut affected = Vec::new();
        for (peer, observed) in observations {
            match observed {
                Some((id, peer_epoch)) if id == profile_id && peer_epoch == epoch => {
                    details.push(format!("{} matches", peer.label));
                }
                Some((id, peer_epoch)) => {
                    severity = Fail;
                    affected.push(&peer.label);
                    details.push(format!(
                        "{} has profile {id}, epoch {peer_epoch}",
                        peer.label
                    ));
                }
                None => {
                    severity = worst_severity(severity, Warn);
                    affected.push(&peer.label);
                    details.push(format!(
                        "{} did not report its profile and epoch",
                        peer.label
                    ));
                }
            }
        }
        let mut result = check(
            "profile_epoch_parity",
            "Profile and epoch parity",
            severity,
            details.join("; "),
            "Check follower replication and profile synchronization on affected peers.",
        );
        if let [label] = affected.as_slice() {
            result.node = Some((*label).clone());
        }
        result
    }

    /// AA-006: Compare materialized operational state (projects, queues/work items, threads,
    /// execution leases, and workspace replicas) between the leader and every online peer,
    /// detecting persistent divergence even when event replication lag is zero.
    async fn doctor_operational_state_consistency(&self, cluster: &ClusterStatus) -> DoctorCheckDto {
        let online_peers: Vec<_> = cluster
            .peers
            .iter()
            .filter(|p| p.online && !p.platform.is_non_voting())
            .collect();
        if online_peers.is_empty() {
            return check(
                "operational_state_consistency",
                "Operational state consistency",
                Pass,
                "Single active node; no online peers to compare".into(),
                "",
            );
        }

        let Some(ops) = self.peer_ops() else {
            return check(
                "operational_state_consistency",
                "Operational state consistency",
                Warn,
                "Peer mesh bridge unavailable for operational state verification".into(),
                "Verify peer mesh connectivity and re-run `anvil-agentd doctor`.",
            );
        };

        let leader_before = self.build_operational_state_summary().await;
        let probes = join_all(online_peers.iter().map(|peer| {
            let ops = ops.clone();
            async move {
                let resp = tokio::time::timeout(
                    PROBE_TIMEOUT,
                    ops.inspect_peer_telemetry(
                        peer.node_id.as_str(),
                        &peer.label,
                        PeerTelemetryRequest {
                            include_resources: false,
                            include_quotas: false,
                            refresh_quotas: false,
                            include_operational_state: true,
                        },
                    ),
                )
                .await
                .ok()
                .filter(|r| r.ok);
                (*peer, resp.and_then(|r| r.operational_state))
            }
        }))
        .await;

        let mut severity = Pass;
        let mut details = vec![format!(
            "Leader {} at {} ({} projects)",
            leader_before.node_label,
            leader_before.head_cursor,
            leader_before.projects.len()
        )];
        let mut affected_nodes = Vec::new();

        for (peer, maybe_peer_state) in probes {
            let Some(peer_state_1) = maybe_peer_state else {
                severity = worst_severity(severity, Warn);
                affected_nodes.push(peer.label.clone());
                details.push(format!(
                    "{}: operational state digest unavailable",
                    peer.label
                ));
                continue;
            };

            let diffs_1 = diff_operational_summaries(&leader_before, &peer_state_1);
            if diffs_1.is_empty() {
                details.push(format!(
                    "{}: consistent at {} (lag=0)",
                    peer.label, peer_state_1.head_cursor
                ));
                continue;
            }

            // Distinguish temporary replication lag from persistent divergence:
            // If cursor positions differed during initial sample, pause briefly and re-probe once.
            let lag_1 = leader_before
                .head_cursor
                .seq
                .abs_diff(peer_state_1.head_cursor.seq);
            let (final_leader, final_peer, final_diffs) = if lag_1 > 0
                || leader_before.head_cursor.term != peer_state_1.head_cursor.term
            {
                tokio::time::sleep(Duration::from_millis(650)).await;
                let leader_after = self.build_operational_state_summary().await;
                let peer_after = tokio::time::timeout(
                    PROBE_TIMEOUT,
                    ops.inspect_peer_telemetry(
                        peer.node_id.as_str(),
                        &peer.label,
                        PeerTelemetryRequest {
                            include_resources: false,
                            include_quotas: false,
                            refresh_quotas: false,
                            include_operational_state: true,
                        },
                    ),
                )
                .await
                .ok()
                .filter(|r| r.ok)
                .and_then(|r| r.operational_state);
                match peer_after {
                    Some(p2) => {
                        let diffs_2 = diff_operational_summaries(&leader_after, &p2);
                        (leader_after, p2, diffs_2)
                    }
                    None => (leader_before.clone(), peer_state_1.clone(), diffs_1),
                }
            } else {
                (leader_before.clone(), peer_state_1.clone(), diffs_1)
            };

            if final_diffs.is_empty() {
                details.push(format!(
                    "{}: converged after brief replication lag ({})",
                    peer.label, final_peer.head_cursor
                ));
                continue;
            }

            affected_nodes.push(peer.label.clone());
            let final_lag = final_leader
                .head_cursor
                .seq
                .saturating_sub(final_peer.head_cursor.seq);
            let still_advancing = final_peer.head_cursor.seq > peer_state_1.head_cursor.seq
                && final_peer.head_cursor.seq < final_leader.head_cursor.seq;

            let sample_diffs = final_diffs.iter().take(6).cloned().collect::<Vec<_>>();
            let extra = final_diffs.len().saturating_sub(sample_diffs.len());
            let suffix = if extra > 0 {
                format!(" (+{extra} more)")
            } else {
                String::new()
            };

            if still_advancing {
                severity = worst_severity(severity, Warn);
                details.push(format!(
                    "{}: temporary replication lag ({} behind leader {}; advancing {} -> {}); transient diffs: {}{}",
                    peer.label,
                    final_lag,
                    final_leader.head_cursor,
                    peer_state_1.head_cursor,
                    final_peer.head_cursor,
                    sample_diffs.join(", "),
                    suffix
                ));
            } else {
                severity = Fail;
                details.push(format!(
                    "{}: PERSISTENT DIVERGENCE at lag={} (leader={}, peer={}) — {}{}",
                    peer.label,
                    final_lag,
                    final_leader.head_cursor,
                    final_peer.head_cursor,
                    sample_diffs.join(", "),
                    suffix
                ));
            }
        }

        let mut result = check(
            "operational_state_consistency",
            "Operational state consistency",
            severity,
            details.join("; "),
            "On diverged follower(s), run `anvil-agentd cluster reconcile --strategy backup` (BackupAndAdoptLeader) to back up local DB state and cleanly adopt a full authoritative leader snapshot without modifying workspace files.",
        );
        if let [label] = affected_nodes.as_slice() {
            result.node = Some(label.clone());
        }
        result
    }

    async fn doctor_browser_readiness(&self, cluster: &ClusterStatus) -> DoctorCheckDto {
        let nodes = std::iter::once((
            &cluster.self_node.node_id,
            &cluster.self_node.label,
            &cluster.self_platform,
            &cluster.self_harnesses,
            true,
        ))
        .chain(cluster.peers.iter().map(|peer| {
            (
                &peer.node_id,
                &peer.label,
                &peer.platform,
                &peer.harnesses,
                peer.online,
            )
        }));
        let observations = join_all(nodes.map(|(id, label, platform, harnesses, online)| async move {
            if !online {
                return (Warn, format!("{label}: offline; readiness unavailable"));
            }
            let browser = tokio::time::timeout(PROBE_TIMEOUT, self.call_browser_rpc_on_node(
                Some(id.as_str()), PeerBrowserRpcRequest::InspectStatus,
            )).await;
            let mut missing = Vec::new();
            let harnesses = if harnesses.is_empty() {
                missing.push("no advertised harnesses");
                "none".into()
            } else {
                harnesses.join(", ")
            };
            let mut summary = format!("{label}: harnesses {harnesses}");
            if let Ok(Ok((_, _, PeerBrowserRpcResponse::Status(status)))) = browser {
                let browser_binary = status.browser_version.as_deref();
                if browser_binary.is_none() && !status.browseros_available {
                    missing.push("browser");
                }
                if browser_binary.is_none() {
                    missing.push("Chromium-compatible executable");
                }
                if platform.os.eq_ignore_ascii_case("linux") && status.xvfb_path.is_none() {
                    missing.push("Xvfb");
                }
                if status.cua_driver_version.is_none() {
                    missing.push("cua-driver");
                }
                let browser = browser_binary.unwrap_or("unavailable");
                let browseros = if status.browseros_available { "available" } else { "unavailable" };
                let display = match (&status.xvfb_path, platform.os.as_str()) {
                    (Some(_), _) => "available",
                    (None, "linux") => "unavailable",
                    _ => "not required",
                };
                let driver = status.cua_driver_version.as_deref().unwrap_or("unavailable");
                summary.push_str(&format!(
                    ", Chromium-compatible browser {browser}, BrowserOS {browseros}, Xvfb {display}, cua-driver {driver}"
                ));
            } else {
                missing.push("browser status probe unavailable");
            }
            if missing.is_empty() {
                (Pass, summary)
            } else {
                (Warn, format!("{summary}; check {}", missing.join(", ")))
            }
        })).await;
        let severity = observations
            .iter()
            .fold(Pass, |level, (next, _)| worst_severity(level, *next));
        let details = observations
            .into_iter()
            .map(|(_, summary)| summary)
            .collect::<Vec<_>>();
        check(
            "harnesses_and_browser",
            "Harnesses and browser",
            severity,
            details.join("; "),
            "Check node connectivity and harness configuration. Install or repair Chromium, Xvfb on Linux, and cua-driver as needed.",
        )
    }

    /// AA-014: Report discovered build toolchains & versions across nodes and inspect bound local
    /// workspaces for missing required tools or yanked Cargo.lock dependencies.
    async fn doctor_build_readiness(&self, cluster: &ClusterStatus) -> DoctorCheckDto {
        let mut severity = Pass;
        let mut details = Vec::new();
        let mut remediations = Vec::new();

        for (label, platform, online) in std::iter::once((
            &cluster.self_node.label,
            &cluster.self_platform,
            true,
        ))
        .chain(
            cluster
                .peers
                .iter()
                .map(|p| (&p.label, &p.platform, p.online)),
        ) {
            if !online {
                continue;
            }
            let tc_summary = if platform.toolchains.is_empty() {
                let caps: Vec<&str> = platform
                    .capabilities
                    .iter()
                    .filter(|c| matches!(c.as_str(), "rust" | "python" | "node" | "go" | "swift" | "docker"))
                    .map(String::as_str)
                    .collect();
                if caps.is_empty() {
                    "none probed".to_string()
                } else {
                    caps.join(", ")
                }
            } else {
                platform
                    .toolchains
                    .iter()
                    .map(|t| match &t.version {
                        Some(v) => format!("{} ({})", t.name, v),
                        None => t.name.clone(),
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            details.push(format!("{label}: [{tc_summary}]"));
        }

        // Inspect bound local projects for missing toolchains or yanked Cargo.lock dependencies
        if let Ok(projects) = self.registry().list_projects().await {
            for p in projects {
                let Some(binding) = p.properties.git_repo.as_acquired() else {
                    continue;
                };
                let is_self = binding.worker_id.is_local()
                    || binding
                        .worker_id
                        .as_str()
                        .eq_ignore_ascii_case(cluster.self_node.node_id.as_str())
                    || binding
                        .worker_id
                        .as_str()
                        .eq_ignore_ascii_case(&cluster.self_node.label);
                if !is_self {
                    continue;
                }
                let path = std::path::Path::new(&binding.path);
                if !path.is_dir() {
                    continue;
                }
                let rep = crate::readiness::inspect_workspace_readiness(
                    path,
                    &cluster.self_platform,
                    None,
                    false,
                );
                if !rep.yanked_crates.is_empty() || !rep.missing_toolchains.is_empty() {
                    severity = worst_severity(severity, Warn);
                    if !rep.missing_toolchains.is_empty() {
                        details.push(format!(
                            "project {} missing toolchains: {}",
                            p.id,
                            rep.missing_toolchains.join(", ")
                        ));
                    }
                    if !rep.yanked_crates.is_empty() {
                        details.push(format!(
                            "project {} has yanked crate(s): {}",
                            p.id,
                            rep.yanked_crates.join(", ")
                        ));
                    }
                    remediations.extend(rep.remediations);
                }
            }
        }

        let rem = if remediations.is_empty() {
            "Install required toolchains or route builds to nodes advertising matching capabilities.".to_string()
        } else {
            remediations.join(" ")
        };
        check(
            "build_readiness",
            "Build toolchains and dependencies",
            severity,
            details.join("; "),
            &rem,
        )
    }

    async fn doctor_goal_director(&self) -> DoctorCheckDto {
        let (severity, summary) = match (
            self.list_global_goals(),
            self.daemon_store.active_or_pending_goal_dispatches(),
        ) {
            (Ok(goals), Ok(dispatches)) => {
                let now = Utc::now();
                let handoffs = self.browser.list_handoffs().await;
                let active = goals
                    .iter()
                    .filter(|goal| goal.status == GlobalGoalStatus::Active)
                    .count();
                let mut pending = 0;
                let mut in_flight = 0;
                let mut approval = 0;
                let mut issues = Vec::new();
                for dispatch in &dispatches {
                    match dispatch.status {
                        GoalDispatchStatus::PendingVeto => {
                            pending += 1;
                            if dispatch.execute_at.is_none_or(|at| {
                                (now - at).num_seconds() >= OVERDUE_VETO_GRACE_SECS
                            }) {
                                issues.push(format!(
                                    "{} has an overdue or missing veto deadline",
                                    dispatch.id
                                ));
                            }
                        }
                        GoalDispatchStatus::Dispatched => {
                            in_flight += 1;
                            if let Some((_, _, reason)) = self
                                .goal_dispatch_resolution(dispatch, now, &handoffs)
                                .await
                            {
                                issues.push(format!(
                                    "{} needs reconciliation: {reason}",
                                    dispatch.id
                                ));
                            }
                        }
                        GoalDispatchStatus::AwaitingApproval => approval += 1,
                        _ => {}
                    }
                }
                let mut summary = format!(
                    "{active} active goals, {pending} pending vetoes, {approval} awaiting approval, {in_flight} dispatched, {} stale or stuck",
                    issues.len()
                );
                if issues.is_empty() {
                    (Pass, summary)
                } else {
                    summary.push_str(&format!(" ({})", issues.join("; ")));
                    (Warn, summary)
                }
            }
            _ => (Warn, "Could not read Goal Director state".into()),
        };
        check(
            "goal_director_health",
            "Goal Director health",
            severity,
            summary,
            "Inspect the Goal Director queue, dispatch scheduler, and target project builders.",
        )
    }
}

fn leadership_check(cluster: &ClusterStatus) -> DoctorCheckDto {
    let mut severity = Pass;
    let leader = match &cluster.leader_id {
        Some(id) => id.to_string(),
        None => {
            severity = Fail;
            "none elected".into()
        }
    };
    let online = cluster.peers.iter().filter(|peer| peer.online).count();
    let mesh = if cluster.mesh.online {
        "online"
    } else {
        severity = worst_severity(severity, Warn);
        "offline"
    };
    let mut details = vec![format!(
        "Leader {leader}, term {}, mesh {mesh}, {online}/{} peers online",
        cluster.term,
        cluster.peers.len()
    )];
    for peer in &cluster.peers {
        if peer.platform.is_sandbox() {
            if peer.online {
                details.push(format!("{} (sandbox, online)", peer.label));
            } else {
                details.push(format!("{} (sandbox, offline)", peer.label));
            }
        } else if peer.platform.is_worker_only() {
            if peer.online {
                details.push(format!("{} (worker, online)", peer.label));
            } else {
                severity = worst_severity(severity, Warn);
                details.push(format!("{} (worker, offline)", peer.label));
            }
        } else if peer.online {
            let lag = cluster
                .head_cursor
                .seq
                .saturating_sub(peer.last_applied_seq);
            if lag >= REPLICATION_LAG_WARN_EVENTS {
                severity = worst_severity(severity, Warn);
            }
            details.push(format!("{} replication lag {lag} events", peer.label));
        } else {
            severity = worst_severity(severity, Warn);
            details.push(format!("{} offline", peer.label));
        }
    }
    let leader_advertise = cluster
        .self_advertise_addr
        .as_deref()
        .or(cluster.leader_addr.as_deref());
    if leader_advertise.is_some_and(is_loopback_http_url) {
        let remote_peers: Vec<&str> = cluster
            .peers
            .iter()
            .filter(|peer| peer.online && !is_loopback_http_url(&peer.advertise_addr))
            .map(|peer| peer.label.as_str())
            .collect();
        if !remote_peers.is_empty() {
            severity = worst_severity(severity, Warn);
            details.push(format!(
                "leader advertises loopback '{}' while remote peer(s) [{}] are online; remote peers cannot download updates/artifacts until leader uses a reachable --advertise URL",
                leader_advertise.unwrap_or_default(),
                remote_peers.join(", ")
            ));
        }
    }
    check(
        "cluster_leadership",
        "Cluster leadership",
        severity,
        details.join("; "),
        "Check daemon and mesh connectivity, leader election, and follower replication.",
    )
}

fn diff_operational_summaries(
    leader: &OperationalStateSummaryDto,
    peer: &OperationalStateSummaryDto,
) -> Vec<String> {
    let mut diffs = Vec::new();
    for (pid, lproj) in &leader.projects {
        match peer.projects.get(pid) {
            None => diffs.push(format!("project {pid}: missing on peer")),
            Some(pproj) => diff_project_digests(pid, lproj, pproj, &mut diffs),
        }
    }
    for pid in peer.projects.keys() {
        if !leader.projects.contains_key(pid) {
            diffs.push(format!("project {pid}: extra project on peer"));
        }
    }
    if leader.open_conflict_ids != peer.open_conflict_ids {
        diffs.push(format!(
            "open workspace sync conflicts mismatch (leader={:?}, peer={:?})",
            leader.open_conflict_ids, peer.open_conflict_ids
        ));
    }
    diffs
}

fn diff_project_digests(
    pid: &str,
    leader: &OperationalProjectDigest,
    peer: &OperationalProjectDigest,
    diffs: &mut Vec<String>,
) {
    if leader.primary_worker_id != peer.primary_worker_id
        || leader.primary_path != peer.primary_path
    {
        diffs.push(format!(
            "{pid}: primary workspace mismatch (leader={:?}:{:?}, peer={:?}:{:?})",
            leader.primary_worker_id, leader.primary_path, peer.primary_worker_id, peer.primary_path
        ));
    }
    if leader.builder_paused != peer.builder_paused {
        diffs.push(format!(
            "{pid}: builder_paused mismatch (leader={}, peer={})",
            leader.builder_paused, peer.builder_paused
        ));
    }
    if leader.preferred_harness != peer.preferred_harness {
        diffs.push(format!(
            "{pid}: preferred_harness mismatch (leader={}, peer={})",
            leader.preferred_harness, peer.preferred_harness
        ));
    }
    if leader.execution_spans_count != peer.execution_spans_count {
        diffs.push(format!(
            "{pid}: execution_spans count mismatch (leader={}, peer={})",
            leader.execution_spans_count, peer.execution_spans_count
        ));
    }
    diff_named_map(pid, "work_item", &leader.work_items, &peer.work_items, diffs);
    diff_named_map(pid, "thread", &leader.threads, &peer.threads, diffs);
    diff_named_map(pid, "lease", &leader.leases, &peer.leases, diffs);
    diff_named_map(pid, "replica", &leader.replicas, &peer.replicas, diffs);
    diff_named_map(pid, "checkpoint", &leader.checkpoints, &peer.checkpoints, diffs);
}

fn diff_named_map(
    pid: &str,
    kind: &str,
    leader: &std::collections::BTreeMap<String, String>,
    peer: &std::collections::BTreeMap<String, String>,
    diffs: &mut Vec<String>,
) {
    for (k, lv) in leader {
        match peer.get(k) {
            None => diffs.push(format!("{pid}: missing {kind} {k}")),
            Some(pv) if pv != lv => {
                diffs.push(format!("{pid}: {kind} {k} mismatch (leader=[{lv}], peer=[{pv}])"));
            }
            Some(_) => {}
        }
    }
    for k in peer.keys() {
        if !leader.contains_key(k) {
            diffs.push(format!("{pid}: extra {kind} {k} on peer"));
        }
    }
}

fn resource_health(node: &NodeResourceSnapshot) -> (DoctorSeverity, String) {
    // ANV-34: Evaluate thresholds against EXACT unrounded available % and GiB BEFORE display rounding!
    let disk_free_exact = node.canonical_disk_available_percent_exact();
    let disk_free_gib_exact = node.canonical_disk_available_gib_exact();
    let disk_free_display = node.canonical_disk_available_percent();
    let ram_used_percent = (node.mem_total_mib > 0).then_some(node.mem_used_percent);
    let mut severity = match (disk_free_exact, disk_free_gib_exact) {
        (Some(free_pct), Some(free_gib)) => disk_severity(free_pct, free_gib),
        _ => Warn,
    };
    severity = worst_severity(severity, ram_used_percent.map_or(Warn, memory_severity));
    let disk = disk_free_display.map_or_else(
        || "disk telemetry unavailable".into(),
        |free| {
            let reserved = node.canonical_disk_reserved_gib();
            let used_note = node
                .canonical_disk_actual_used_percent()
                .map(|u| format!(", {u:.1}% used"))
                .unwrap_or_default();
            if reserved >= 0.5 {
                format!(
                    "disk {:.1}/{:.1} GiB avail ({free:.1}% free{used_note}, {reserved:.1} GiB fs-reserved)",
                    node.disk_available_gib, node.disk_total_gib
                )
            } else {
                format!(
                    "disk {:.1}/{:.1} GiB avail ({free:.1}% free{used_note})",
                    node.disk_available_gib, node.disk_total_gib
                )
            }
        },
    );
    let ram = ram_used_percent.map_or_else(
        || "RAM telemetry unavailable".into(),
        |used| format!("RAM {used:.1}% used"),
    );
    // ANV-30: Distinguish absent builder telemetry from measured 0!
    let builders = match node.canonical_active_builders() {
        None => {
            severity = worst_severity(severity, Warn);
            "builders=unavailable".to_string()
        }
        Some(n) if node.active_harnesses.is_empty() => format!("builders={n}"),
        Some(n) => format!("builders={n} ({})", node.active_harnesses.join(",")),
    };
    let mut summary = format!("{disk}, {ram}, {builders}");
    if let Some(error) = &node.error {
        severity = worst_severity(severity, Warn);
        summary.push_str(&format!("; {error}"));
    }
    (severity, summary)
}

fn disk_severity(free_percent: f64, free_gib: f64) -> DoctorSeverity {
    if free_percent < 3.0 {
        Fail
    } else if free_percent < 10.0 || free_gib < 10.0 {
        Warn
    } else {
        Pass
    }
}

fn memory_severity(used_percent: f64) -> DoctorSeverity {
    if used_percent > 90.0 { Warn } else { Pass }
}

fn quota_severity(remaining_percent: f64) -> DoctorSeverity {
    if remaining_percent < 10.0 { Warn } else { Pass }
}

fn check(
    id: &str,
    title: &str,
    severity: DoctorSeverity,
    summary: String,
    remediation: &str,
) -> DoctorCheckDto {
    DoctorCheckDto {
        id: id.into(),
        title: title.into(),
        severity,
        summary,
        node: None,
        remediation: (severity != Pass).then(|| remediation.into()),
    }
}

fn worst_severity(left: DoctorSeverity, right: DoctorSeverity) -> DoctorSeverity {
    match (left, right) {
        (Fail, _) | (_, Fail) => Fail,
        (Warn, _) | (_, Warn) => Warn,
        _ => Pass,
    }
}

fn classify(
    severities: impl IntoIterator<Item = DoctorSeverity>,
) -> (DoctorOverallStatus, usize, usize, usize) {
    let (mut passed, mut warnings, mut failures) = (0, 0, 0);
    for severity in severities {
        match severity {
            Pass => passed += 1,
            Warn => warnings += 1,
            Fail => failures += 1,
        }
    }
    let status = if failures > 0 {
        DoctorOverallStatus::Critical
    } else if warnings > 0 {
        DoctorOverallStatus::Degraded
    } else {
        DoctorOverallStatus::Healthy
    };
    (status, passed, warnings, failures)
}

#[cfg(test)]
mod tests {
    use super::*;
    use anvil_protocol::ClientRequest;

    #[test]
    fn thresholds_are_strict() {
        assert_eq!(disk_severity(2.99, 99.0), Fail);
        assert_eq!(disk_severity(3.0, 99.0), Warn);
        assert_eq!(disk_severity(9.99, 99.0), Warn);
        assert_eq!(disk_severity(10.0, 9.99), Warn);
        assert_eq!(disk_severity(10.0, 10.0), Pass);
        assert_eq!(memory_severity(90.0), Pass);
        assert_eq!(memory_severity(90.01), Warn);
        assert_eq!(quota_severity(9.99), Warn);
        assert_eq!(quota_severity(10.0), Pass);
    }

    #[test]
    fn classifies_and_counts_checks_by_severity() {
        use DoctorOverallStatus::{Critical, Degraded, Healthy};
        assert_eq!(classify([Pass]), (Healthy, 1, 0, 0));
        assert_eq!(classify([Pass, Warn]), (Degraded, 1, 1, 0));
        assert_eq!(classify([Pass, Warn, Fail, Fail]), (Critical, 1, 1, 2));
    }

    #[test]
    fn doctor_requires_leader() {
        assert!(super::super::request_requires_leader(
            &ClientRequest::GetClusterDoctor
        ));
    }

    fn test_peer(label: &str, addr: &str, online: bool) -> anvil_protocol::PeerInfo {
        anvil_protocol::PeerInfo {
            node_id: anvil_protocol::NodeId::new(format!("node-{label}")),
            label: label.to_string(),
            advertise_addr: addr.to_string(),
            role: "sandbox".to_string(),
            term: 1,
            online,
            last_seen_at: Utc::now(),
            last_applied_seq: 0,
            harnesses: Vec::new(),
            mesh_provider: Some(anvil_protocol::MeshProviderKind::Static),
            platform: anvil_protocol::NodePlatform {
                sandbox: true,
                ..Default::default()
            },
            build: None,
            update_status: None,
        }
    }

    fn test_cluster(leader_adv: &str, peers: Vec<anvil_protocol::PeerInfo>) -> ClusterStatus {
        ClusterStatus {
            self_node: anvil_protocol::NodeIdentity {
                node_id: anvil_protocol::NodeId::new("node-leader"),
                label: "leader".to_string(),
                created_at: Utc::now(),
            },
            role: anvil_protocol::NodeRole::Leader {
                term: 1,
                elected_at: Utc::now(),
            },
            term: 1,
            failover_policy: anvil_protocol::FailoverPolicy::Auto,
            leader_id: Some(anvil_protocol::NodeId::new("node-leader")),
            leader_addr: Some(leader_adv.to_string()),
            self_advertise_addr: Some(leader_adv.to_string()),
            head_cursor: anvil_protocol::EventCursor { term: 1, seq: 1 },
            mesh: anvil_protocol::MeshLocalEndpoint::default(),
            self_platform: anvil_protocol::NodePlatform::default(),
            self_build: None,
            self_harnesses: Vec::new(),
            peers,
            cluster_health: anvil_protocol::ClusterHealthState::Healthy,
            quorum_size: 1,
            reachable_voting_nodes: 1,
            total_voting_nodes: 1,
            has_quorum: true,
            writable: true,
            lease_valid_until: None,
            degraded_reason: None,
            pending_reconciliation: None,
        }
    }

    #[test]
    fn leadership_check_warns_when_loopback_leader_has_online_remote_peer() {
        let report = leadership_check(&test_cluster(
            "http://127.0.0.1:4180",
            vec![test_peer("remote-sandbox", "http://198.51.100.10:4182", true)],
        ));
        assert_eq!(report.severity, Warn);
        assert!(report.summary.contains("cannot download updates/artifacts"));

        let routable = leadership_check(&test_cluster(
            "http://198.51.100.2:4180",
            vec![test_peer("remote-sandbox", "http://198.51.100.10:4182", true)],
        ));
        assert_eq!(routable.severity, Pass);

        let local_only = leadership_check(&test_cluster(
            "http://127.0.0.1:4180",
            vec![test_peer("local-peer", "http://127.0.0.1:4181", true)],
        ));
        assert_eq!(local_only.severity, Pass);
    }
}
