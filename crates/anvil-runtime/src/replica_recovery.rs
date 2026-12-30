//! Canonical safe execution recovery from an available workspace replica when a project's primary
//! host goes offline (AA-008).
//!
//! Enforces five non-negotiable safety gates before promoting a replica to primary:
//! 1. **Availability & Freshness:** Candidate host must be online and at least as current as the
//!    primary's last recorded `sync_generation`, `head_commit`, and `working_tree_oid`.
//! 2. **Conflict Guard:** Zero unresolved `workspace_sync_conflicts` on the project and zero
//!    on-disk divergence from the replica's recorded baseline.
//! 3. **Workspace Integrity:** On-disk directory exists, is a valid git repository, and reports
//!    zero `integrity_issues` (no corrupt git metadata, lockfiles, or half-finished merge/rebase).
//! 4. **Ownership Safety:** No unreconciled open `ReadWrite` lease still pinned to the offline
//!    primary host.
//! 5. **Toolchain & Harness Readiness:** Replacement host advertises every toolchain required by
//!    workspace manifests (`Cargo.toml`, `package.json`, `pyproject.toml`, etc.) and project/work
//!    item hints, plus the required builder harness.

use std::collections::BTreeSet;

use anvil_projects::{
    Project, ProjectId, WorkerId, WorkspaceReplica, infer_required_capabilities,
};
use anvil_protocol::{
    DaemonEvent, NodeId, ReplicaRecoveryAssessmentDto, ReplicaRecoveryCandidateDto,
    WorkspaceHostStatus,
};
use chrono::Utc;

use crate::error::{Result, RuntimeError};
use crate::runtime::AnvilRuntime;

impl AnvilRuntime {
    /// Evaluate whether `project_id` can safely recover execution on an available online replica
    /// when its primary workspace host is offline, returning structured per-replica eligibility
    /// and exact human-readable blockers whenever recovery is unavailable (AA-008).
    pub async fn assess_replica_recovery(
        &self,
        project_id: &ProjectId,
    ) -> Result<ReplicaRecoveryAssessmentDto> {
        let proj = self
            .registry()
            .get_project(project_id)
            .await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?
            .ok_or_else(|| RuntimeError::NotFound(format!("project '{project_id}' not found")))?;

        self.assess_replica_recovery_for_project(&proj).await
    }

    pub(crate) async fn assess_replica_recovery_for_project(
        &self,
        proj: &Project,
    ) -> Result<ReplicaRecoveryAssessmentDto> {
        let pid = &proj.id;
        let binding = proj.properties.git_repo.as_acquired();
        let primary_wid = binding.map(|b| {
            if b.worker_id.is_local() {
                self.identity().node_id.to_string()
            } else {
                b.worker_id.to_string()
            }
        });
        let host_status = self
            .leadership()
            .workspace_host_status(binding.map(|b| &b.worker_id));
        let primary_offline = host_status.is_offline();

        let cluster = self.cluster_status().await;
        let self_id = self.identity().node_id.as_str();
        let self_label = self.identity().label.as_str();

        // Canonicalize primary replica baseline if tracked in `workspace_replicas`.
        let canonical_worker = |wid: &WorkerId| -> String {
            if wid.is_local() || wid.as_str().eq_ignore_ascii_case(self_label) {
                self_id.to_string()
            } else {
                wid.as_str().to_string()
            }
        };

        let primary_replica = primary_wid.as_deref().and_then(|pwid| {
            proj.properties
                .workspace_replicas
                .iter()
                .find(|r| canonical_worker(&r.worker_id).eq_ignore_ascii_case(pwid))
        });

        let primary_sync_generation = proj
            .properties
            .workspace_replicas
            .iter()
            .map(|r| r.sync_generation)
            .max()
            .unwrap_or(0);

        let project_conflicts = self.list_workspace_sync_conflicts(Some(pid.as_str()));
        let active_leases = self
            .registry()
            .store()
            .list_active_leases(pid)
            .await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?;
        let offline_primary_open_leases: Vec<String> = active_leases
            .iter()
            .filter(|l| {
                !l.access.is_read_only()
                    && primary_wid.as_deref().is_some_and(|pwid| {
                        canonical_worker(&l.worker_id).eq_ignore_ascii_case(pwid)
                    })
            })
            .map(|l| l.lease_id.clone())
            .collect();

        // Collect project-level inferred toolchain/capability requirements and required harnesses.
        let mut hint_parts = vec![proj.name.clone(), proj.summary.clone()];
        let mut required_harnesses = BTreeSet::<String>::new();
        required_harnesses.insert(proj.properties.preferred_harness.as_str().to_string());
        {
            let stack = self
                .registry()
                .project_stack(pid)
                .await
                .map_err(|e| RuntimeError::Storage(e.to_string()))?;
            for wi in stack.all_active().into_iter().chain(stack.queued.iter()) {
                hint_parts.push(wi.title.clone());
                hint_parts.push(wi.prompt.clone());
                if let Some(ref h) = wi.required_harness {
                    required_harnesses.insert(h.to_ascii_lowercase());
                }
            }
        }
        let text_hint = hint_parts.join("\n");
        let base_required_caps: BTreeSet<String> = infer_required_capabilities(&text_hint)
            .into_iter()
            .map(normalize_toolchain_tag)
            .collect();

        let peer_ops = self.peer_ops();
        let mut candidates = Vec::new();

        for rep in &proj.properties.workspace_replicas {
            let rep_wid = canonical_worker(&rep.worker_id);
            if primary_wid
                .as_deref()
                .is_some_and(|pwid| rep_wid.eq_ignore_ascii_case(pwid))
            {
                continue;
            }

            let is_self = rep_wid.eq_ignore_ascii_case(self_id)
                || rep.worker_label.eq_ignore_ascii_case(self_label);
            let peer_info = (!is_self).then(|| {
                cluster.peers.iter().find(|p| {
                    p.node_id.as_str().eq_ignore_ascii_case(&rep_wid)
                        || (!rep.worker_label.is_empty()
                            && p.label.eq_ignore_ascii_case(&rep.worker_label))
                })
            }).flatten();

            let online = is_self || peer_info.is_some_and(|p| p.online);
            let label = if is_self {
                self_label.to_string()
            } else if let Some(p) = peer_info {
                p.label.clone()
            } else if !rep.worker_label.is_empty() {
                rep.worker_label.clone()
            } else {
                rep_wid.clone()
            };

            let mut blockers = Vec::new();
            let mut integrity_issues = Vec::new();
            let mut required_toolchains = base_required_caps.clone();
            let mut missing_toolchains = Vec::new();

            // Gate 1: Availability
            if !online {
                blockers.push(format!("replica host '{label}' is offline"));
            }

            // Gate 2: Freshness vs primary sync generation / commit / tree OID
            if rep.sync_generation == 0 {
                blockers.push("replica has unverified sync generation (gen #0)".to_string());
            } else if rep.sync_generation < primary_sync_generation {
                blockers.push(format!(
                    "replica is stale (gen #{} < latest primary gen #{primary_sync_generation})",
                    rep.sync_generation
                ));
            }
            if let Some(prim) = primary_replica
                && rep.sync_generation <= prim.sync_generation
            {
                if prim.head_commit.is_some() && rep.head_commit != prim.head_commit {
                    blockers.push(format!(
                        "replica HEAD commit ({}) is behind primary ({})",
                        short_oid(rep.head_commit.as_deref()),
                        short_oid(prim.head_commit.as_deref())
                    ));
                }
                if prim.working_tree_oid.is_some()
                    && rep.working_tree_oid != prim.working_tree_oid
                {
                    blockers.push(format!(
                        "replica working tree ({}) differs from primary ({})",
                        short_oid(rep.working_tree_oid.as_deref()),
                        short_oid(prim.working_tree_oid.as_deref())
                    ));
                }
            }

            // Gate 3: Unresolved workspace sync conflicts
            if !project_conflicts.is_empty() {
                blockers.push(format!(
                    "{} unresolved workspace sync conflict(s) on project '{pid}' — resolve conflicts before promoting",
                    project_conflicts.len()
                ));
            }

            // Gate 4: Offline-primary unreconciled open write leases
            if !offline_primary_open_leases.is_empty() {
                blockers.push(format!(
                    "offline primary still has {} unreconciled active write lease(s) ({})",
                    offline_primary_open_leases.len(),
                    offline_primary_open_leases.join(", ")
                ));
            }

            // Gate 5: Live on-disk workspace integrity & drift check
            if online {
                let repo_probe = if is_self {
                    anvil_workers::inspect_local_repo_state(&rep.path)
                        .await
                        .map(|s| anvil_protocol::PeerRepoStateResponse {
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
                        })
                        .map_err(|e| e.to_string())
                } else if let Some(ref ops) = peer_ops {
                    ops.fetch_peer_repo_state(&rep_wid, pid.as_str(), Some(&rep.path))
                        .await
                } else {
                    Err("peer mesh bridge unavailable for workspace integrity probe".to_string())
                };

                match repo_probe {
                    Ok(state) => {
                        for tc in &state.detected_toolchains {
                            required_toolchains.insert(normalize_toolchain_tag(tc));
                        }
                        if !state.exists {
                            let msg = format!(
                                "replica path '{}' does not exist on '{label}'",
                                rep.path
                            );
                            integrity_issues.push(msg.clone());
                            blockers.push(msg);
                        } else if !state.is_git_repo {
                            let msg = format!(
                                "replica path '{}' on '{label}' is not a valid git repository",
                                rep.path
                            );
                            integrity_issues.push(msg.clone());
                            blockers.push(msg);
                        }
                        if !state.integrity_issues.is_empty() {
                            for issue in &state.integrity_issues {
                                integrity_issues.push(issue.clone());
                            }
                            blockers.push(format!(
                                "workspace integrity check failed on '{label}': {}",
                                state.integrity_issues.join("; ")
                            ));
                        }
                        // Detect conflicting / unrecorded local drift on the replica relative to
                        // the last synchronized baseline (fail-closed if expected commit/tree is
                        // missing on disk).
                        if state.exists && state.is_git_repo {
                            if let Some(expected_head) = rep.head_commit.as_deref()
                                && state.head_commit.as_deref() != Some(expected_head)
                            {
                                blockers.push(format!(
                                    "replica on '{label}' has diverged or missing local HEAD commit (on-disk HEAD {} != synced baseline {})",
                                    short_oid(state.head_commit.as_deref()),
                                    short_oid(Some(expected_head))
                                ));
                            }
                            if let Some(expected_tree) = rep.working_tree_oid.as_deref()
                                && state.working_tree_oid.as_deref() != Some(expected_tree)
                            {
                                blockers.push(format!(
                                    "replica working tree on '{label}' drifted from synced baseline ({} != {}) — resolve conflicting local edits before promotion",
                                    short_oid(state.working_tree_oid.as_deref()),
                                    short_oid(Some(expected_tree))
                                ));
                            } else if !rep.has_dirty_snapshot
                                && (state.is_dirty || state.has_staged_changes)
                            {
                                blockers.push(format!(
                                    "replica on '{label}' has unexpected uncommitted or staged local edits not present at last sync"
                                ));
                            }
                        }
                    }
                    Err(err) => {
                        let msg = format!("workspace integrity probe on '{label}' failed: {err}");
                        integrity_issues.push(msg.clone());
                        blockers.push(msg);
                    }
                }

                // Gate 6: Toolchain & harness support on candidate host
                let (host_caps, host_harnesses): (BTreeSet<String>, BTreeSet<String>) = if is_self {
                    (
                        cluster
                            .self_platform
                            .capabilities
                            .iter()
                            .map(|c| normalize_toolchain_tag(c))
                            .collect(),
                        cluster
                            .self_harnesses
                            .iter()
                            .map(|h| h.to_ascii_lowercase())
                            .collect(),
                    )
                } else if let Some(p) = peer_info {
                    (
                        p.platform
                            .capabilities
                            .iter()
                            .map(|c| normalize_toolchain_tag(c))
                            .collect(),
                        p.harnesses
                            .iter()
                            .map(|h| h.to_ascii_lowercase())
                            .collect(),
                    )
                } else {
                    (BTreeSet::new(), BTreeSet::new())
                };

                for req_tc in &required_toolchains {
                    if !host_caps.contains(req_tc) {
                        missing_toolchains.push(req_tc.clone());
                    }
                }
                if !missing_toolchains.is_empty() {
                    blockers.push(format!(
                        "host '{label}' lacks required toolchain(s): {}",
                        missing_toolchains.join(", ")
                    ));
                }

                if !host_harnesses.is_empty() {
                    let missing_harnesses: Vec<String> = required_harnesses
                        .iter()
                        .filter(|h| !host_harnesses.contains(&h.to_ascii_lowercase()))
                        .cloned()
                        .collect();
                    if !missing_harnesses.is_empty() {
                        blockers.push(format!(
                            "host '{label}' does not advertise required harness(es): {}",
                            missing_harnesses.join(", ")
                        ));
                    }
                }
            }

            candidates.push(ReplicaRecoveryCandidateDto {
                worker_id: rep_wid,
                worker_label: label,
                path: rep.path.clone(),
                eligible: blockers.is_empty(),
                online,
                sync_generation: rep.sync_generation,
                primary_sync_generation,
                required_toolchains: required_toolchains.into_iter().collect(),
                missing_toolchains,
                integrity_issues,
                blockers,
            });
        }

        // Rank eligible candidates: highest sync_generation, then prefer local leader.
        let best = candidates
            .iter()
            .filter(|c| c.eligible)
            .max_by_key(|c| {
                let is_self_rank = u8::from(c.worker_id.eq_ignore_ascii_case(self_id));
                (c.sync_generation, is_self_rank)
            })
            .cloned();

        let (recoverable, recommended_worker_id, recommended_worker_label, summary) =
            if let Some(ref b) = best {
                (
                    true,
                    Some(b.worker_id.clone()),
                    Some(b.worker_label.clone()),
                    format!(
                        "Safe replica recovery available on '{}' (gen #{}, path '{}'; integrity & toolchains verified).",
                        b.worker_label, b.sync_generation, b.path
                    ),
                )
            } else if candidates.is_empty() {
                (
                    false,
                    None,
                    None,
                    format!(
                        "Recovery unavailable for '{pid}': primary workspace host '{}' is offline and no workspace replicas exist on any surviving node.",
                        primary_wid.as_deref().unwrap_or("unknown")
                    ),
                )
            } else {
                let reasons: Vec<String> = candidates
                    .iter()
                    .map(|c| format!("{} ({})", c.worker_label, c.blockers.join("; ")))
                    .collect();
                (
                    false,
                    None,
                    None,
                    format!(
                        "Recovery unavailable for '{pid}': no online replica passed safety checks — {}",
                        reasons.join(" | ")
                    ),
                )
            };

        if !primary_offline {
            let eligible_count = candidates.iter().filter(|c| c.eligible).count();
            let summary = if candidates.is_empty() {
                "Primary workspace host is online; replica recovery is not needed (0 secondary replicas registered).".to_string()
            } else {
                let blocked_notes: Vec<String> = candidates
                    .iter()
                    .filter(|c| !c.eligible)
                    .map(|c| format!("{} ({})", c.worker_label, c.blockers.join("; ")))
                    .collect();
                if blocked_notes.is_empty() {
                    format!(
                        "Primary workspace host is online; replica recovery is not needed ({eligible_count}/{} replica(s) ready for failover).",
                        candidates.len()
                    )
                } else {
                    format!(
                        "Primary workspace host is online; replica recovery is not needed ({eligible_count}/{} replica(s) ready for failover; warnings: {}).",
                        candidates.len(),
                        blocked_notes.join(" | ")
                    )
                }
            };
            return Ok(ReplicaRecoveryAssessmentDto {
                project_id: pid.to_string(),
                primary_worker_id: primary_wid,
                primary_offline: false,
                recoverable: false,
                recommended_worker_id: None,
                recommended_worker_label: None,
                summary,
                candidates,
            });
        }

        Ok(ReplicaRecoveryAssessmentDto {
            project_id: pid.to_string(),
            primary_worker_id: primary_wid,
            primary_offline: true,
            recoverable,
            recommended_worker_id,
            recommended_worker_label,
            summary,
            candidates,
        })
    }

    /// Safely promote an eligible online replica to primary for `project_id` (AA-008).
    ///
    /// Refuses stale, conflicting, corrupt, offline, or missing-toolchain replicas unless `force`
    /// is explicitly requested (and even with `force`, never promotes an offline, missing, or
    /// corrupt repository).
    pub async fn promote_replica_for_recovery(
        &self,
        project_id: &ProjectId,
        target_worker: Option<&str>,
        force: bool,
    ) -> Result<(WorkspaceReplica, ReplicaRecoveryAssessmentDto)> {
        if !self.leadership().is_writable_leader() {
            return Err(RuntimeError::NotLeader(
                "cannot promote workspace replica: this node is not the writable cluster leader"
                    .to_string(),
            ));
        }
        let assessment = self.assess_replica_recovery(project_id).await?;
        if !assessment.primary_offline && !force {
            return Err(RuntimeError::InvalidArgument(format!(
                "primary workspace host for '{project_id}' is already online; use `sync_project_workspace` with promote_primary instead"
            )));
        }

        let selected = if let Some(raw_target) = target_worker.map(str::trim).filter(|s| !s.is_empty()) {
            assessment
                .candidates
                .iter()
                .find(|c| {
                    c.worker_id.eq_ignore_ascii_case(raw_target)
                        || c.worker_label.eq_ignore_ascii_case(raw_target)
                })
                .cloned()
                .ok_or_else(|| {
                    RuntimeError::NotFound(format!(
                        "no replica found on '{raw_target}' for project '{project_id}'. {}",
                        assessment.summary
                    ))
                })?
        } else if let Some(ref rec_id) = assessment.recommended_worker_id {
            assessment
                .candidates
                .iter()
                .find(|c| &c.worker_id == rec_id)
                .cloned()
                .ok_or_else(|| RuntimeError::InvalidArgument(assessment.summary.clone()))?
        } else {
            return Err(RuntimeError::InvalidArgument(assessment.summary.clone()));
        };

        if !selected.online {
            return Err(RuntimeError::InvalidArgument(format!(
                "cannot promote replica on '{}': host is offline",
                selected.worker_label
            )));
        }
        if !selected.integrity_issues.is_empty() {
            return Err(RuntimeError::InvalidArgument(format!(
                "cannot promote replica on '{}': workspace integrity check failed ({})",
                selected.worker_label,
                selected.integrity_issues.join("; ")
            )));
        }
        if !selected.eligible && !force {
            return Err(RuntimeError::InvalidArgument(format!(
                "refused to promote replica on '{}' for '{project_id}': {}",
                selected.worker_label,
                selected.blockers.join("; ")
            )));
        }

        let proj = self
            .registry()
            .get_project(project_id)
            .await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?
            .ok_or_else(|| RuntimeError::NotFound(format!("project '{project_id}' not found")))?;

        let mut promoted = proj
            .properties
            .workspace_replicas
            .iter()
            .find(|r| {
                let rwid = if r.worker_id.is_local() {
                    self.identity().node_id.as_str()
                } else {
                    r.worker_id.as_str()
                };
                rwid.eq_ignore_ascii_case(&selected.worker_id)
                    || (!r.worker_label.is_empty()
                        && r.worker_label.eq_ignore_ascii_case(&selected.worker_label))
            })
            .cloned()
            .ok_or_else(|| {
                RuntimeError::NotFound(format!(
                    "replica metadata missing for '{}'",
                    selected.worker_label
                ))
            })?;

        // Zero requests a fresh generation from the registry's latest project row.
        if force {
            promoted.sync_generation = 0;
        }
        promoted.worker_id = WorkerId::new(selected.worker_id.clone());
        promoted.worker_label = selected.worker_label.clone();
        promoted.last_synced_at = Utc::now();

        let updated = self
            .registry()
            .record_workspace_replica(project_id, promoted.clone(), true)
            .await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?;

        promoted = updated
            .properties
            .replica_for_worker(promoted.worker_id.as_str())
            .cloned()
            .ok_or_else(|| RuntimeError::Storage("promoted replica missing after update".into()))?;
        let _ = self.emit_event(DaemonEvent::WorkspaceHostStatusChanged {
            project_id: project_id.to_string(),
            host_id: NodeId::new(selected.worker_id.clone()),
            status: WorkspaceHostStatus::Online {
                host_id: NodeId::new(selected.worker_id.clone()),
            },
        });
        self.refresh_workspace_host_statuses().await;

        tracing::info!(
            project_id = %project_id,
            promoted_worker = %selected.worker_label,
            sync_generation = promoted.sync_generation,
            force = force,
            "AA-008: safely promoted verified workspace replica to primary"
        );

        Ok((promoted, assessment))
    }

    /// Attempt automatic safe promotion of a verified replica when `project_id`'s primary host is
    /// offline. Returns `Ok(Some(replica))` if safely promoted, or `Err(explanation)` if no
    /// replica met all AA-008 safety gates.
    pub async fn try_auto_promote_safe_replica(
        &self,
        project_id: &ProjectId,
    ) -> std::result::Result<Option<WorkspaceReplica>, String> {
        if let Ok(Some(proj)) = self.registry().get_project(project_id).await
            && proj.properties.machine_locked
        {
            return Err(format!(
                "project '{}' is machine-locked to its primary host; unlock dual-node mode or promote a replica manually to fail over",
                proj.id
            ));
        }
        let assessment = self
            .assess_replica_recovery(project_id)
            .await
            .map_err(|e| e.to_string())?;
        if !assessment.primary_offline {
            return Ok(None);
        }
        if !assessment.recoverable {
            return Err(assessment.summary);
        }
        let target = assessment.recommended_worker_id.clone();
        let (promoted, _) = self
            .promote_replica_for_recovery(project_id, target.as_deref(), false)
            .await
            .map_err(|e| e.to_string())?;
        Ok(Some(promoted))
    }
}

fn normalize_toolchain_tag(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "python3" | "py" | "pip" | "pytest" => "python".to_string(),
        "cargo" | "rustc" => "rust".to_string(),
        "nodejs" | "npm" | "pnpm" | "yarn" => "node".to_string(),
        "golang" => "go".to_string(),
        other => other.to_string(),
    }
}

fn short_oid(oid: Option<&str>) -> String {
    match oid {
        Some(s) if s.len() >= 8 => s[..8].to_string(),
        Some(s) => s.to_string(),
        None => "none".to_string(),
    }
}
