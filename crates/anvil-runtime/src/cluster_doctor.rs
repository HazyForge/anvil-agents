use std::time::Duration;

use anvil_protocol::{
    ClusterDoctorReport, ClusterStatus, DoctorCheckDto, DoctorOverallStatus, DoctorSeverity,
    GlobalGoalStatus, GoalDispatchStatus, NodeResourceSnapshot, PeerBrowserRpcRequest,
    PeerBrowserRpcResponse, PeerTelemetryRequest,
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
        let (parity, resources, browser, goals, quotas) = tokio::join!(
            self.doctor_profile_parity(&cluster, &active_profile_id, state_epoch),
            tokio::time::timeout(PROBE_TIMEOUT, self.inspect_node_resources(None)),
            self.doctor_browser_readiness(&cluster),
            self.doctor_goal_director(),
            tokio::time::timeout(PROBE_TIMEOUT, self.inspect_subscription_quotas(false)),
        );

        let mut checks = vec![leadership_check(&cluster), parity];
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
        checks.extend([browser, goals]);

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
        let observations = join_all(cluster.peers.iter().filter(|peer| peer.online).map(|peer| {
            let ops = ops.as_deref();
            async move {
                let Some(ops) = ops else { return (peer, None) };
                let response = tokio::time::timeout(
                    PROBE_TIMEOUT,
                    ops.inspect_peer_telemetry(
                        peer.node_id.as_str(),
                        &peer.label,
                        PeerTelemetryRequest {
                            include_resources: false,
                            include_quotas: false,
                            refresh_quotas: false,
                        },
                    ),
                )
                .await
                .ok()
                .filter(|response| response.ok);
                (
                    peer,
                    response.and_then(|r| r.active_profile_id.zip(r.state_epoch)),
                )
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
        if peer.online {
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
    check(
        "cluster_leadership",
        "Cluster leadership",
        severity,
        details.join("; "),
        "Check daemon and mesh connectivity, leader election, and follower replication.",
    )
}

fn resource_health(node: &NodeResourceSnapshot) -> (DoctorSeverity, String) {
    let disk_free_percent =
        (node.disk_total_gib > 0.0).then(|| 100.0 * node.disk_available_gib / node.disk_total_gib);
    let ram_used_percent = (node.mem_total_mib > 0).then_some(node.mem_used_percent);
    let mut severity =
        disk_free_percent.map_or(Warn, |free| disk_severity(free, node.disk_available_gib));
    severity = worst_severity(severity, ram_used_percent.map_or(Warn, memory_severity));
    let disk = disk_free_percent.map_or_else(
        || "disk telemetry unavailable".into(),
        |free| format!("disk {:.1} GiB free ({free:.1}%)", node.disk_available_gib),
    );
    let ram = ram_used_percent.map_or_else(
        || "RAM telemetry unavailable".into(),
        |used| format!("RAM {used:.1}% used"),
    );
    let mut summary = format!("{disk}, {ram}");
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
}
