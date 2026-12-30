//! Clean client attachment from `anvil-viz-server` (Iso Studio) to a persistent background
//! `anvil-agentd` daemon via Unix Domain Socket (`ANVIL_DAEMON_SOCKET`) or HTTP/WS (`ANVIL_DAEMON_URL`).
//!
//! When attached, Iso Studio visualizes and controls the always-on background daemon natively —
//! including workspace seeding, BurstConfig updates, clean-slate runtime resets (preserving node
//! identity, paired devices, notification hooks, and cluster topology), and all live scenarios.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use anvil_agentd::DaemonClient;
use anvil_categorizer::{CategorizerEvent, OutboundBusEvent};
use anvil_iso::{
    ArtifactGalleryItemViz, ArtifactGalleryViz, BurstFlushReason, ChatWidgetViz,
    GoalDispatchNoticeViz, OutboundItemViz, PmInboxItemViz, ProjectQueueReceiptViz,
    QuestionAnswerViz, QuestionOptionViz, QuestionPromptViz, QueueReceiptItemViz,
    StructuredQuestionViz, VizEvent,
};
use anvil_projects::GlobalProjectContext;
use anvil_protocol::{
    BrowserHandoffSessionDto, ChatProcessingStage, ChatWidgetDto, ClientRequest,
    ClientResponsePayload, ClientSurface, DaemonEvent, DaemonEventEnvelope, DaemonWireFrame,
    EventCursor, SubscriptionTopic, WorkspaceHostStatus,
};

use serde::{Deserialize, Serialize};

use crate::bridge::{map_categorizer_event, map_outbound_event};

/// Live Ops code execution stream event relayed from `anvil-agentd` into `anvil-viz-server`
/// so Studio browsers observe real-time stdout/stderr chunks from any cluster node.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OpsCodeStreamEventDto {
    Started {
        exec_id: String,
        node_id: String,
        node_label: String,
        language: String,
        caller: String,
        code_preview: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        timestamp_ms: i64,
    },
    Chunk {
        exec_id: String,
        node_id: String,
        node_label: String,
        stream: String,
        seq: u64,
        data: String,
    },
    Finished {
        exec_id: String,
        node_id: String,
        node_label: String,
        language: String,
        ok: bool,
        exit_code: i32,
        timed_out: bool,
        cancelled: bool,
        truncated: bool,
        duration_ms: u64,
        output_excerpt: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        timestamp_ms: i64,
    },
}

/// Environment-driven attachment config for `anvil-viz-server`.
#[derive(Debug, Clone)]
pub enum DaemonAttachConfig {
    UnixSocket(PathBuf),
    Remote {
        url: String,
        token: Option<String>,
    },
}

impl DaemonAttachConfig {
    pub fn from_env() -> Option<Self> {
        if let Ok(sock) = std::env::var("ANVIL_DAEMON_SOCKET")
            && !sock.trim().is_empty()
        {
            return Some(Self::UnixSocket(PathBuf::from(sock.trim())));
        }
        if let Ok(url) = std::env::var("ANVIL_DAEMON_URL")
            && !url.trim().is_empty()
        {
            let token = std::env::var("ANVIL_DAEMON_TOKEN")
                .or_else(|_| std::env::var("ANVIL_AGENTD_TOKEN"))
                .ok()
                .filter(|s| !s.trim().is_empty());
            return Some(Self::Remote {
                url: url.trim().to_string(),
                token,
            });
        }
        None
    }

    pub fn into_client(self) -> DaemonClient {
        match self {
            Self::UnixSocket(p) => DaemonClient::unix(p),
            Self::Remote { url, token } => DaemonClient::remote(url, token),
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Self::UnixSocket(p) => format!("unix://{}", p.display()),
            Self::Remote { url, .. } => url.clone(),
        }
    }
}

/// Fetch the authoritative `GlobalProjectContext` from the attached `anvil-agentd` daemon.
pub async fn fetch_daemon_global_context(
    client: &DaemonClient,
) -> (GlobalProjectContext, String) {
    if let Ok(DaemonWireFrame::Response {
        ok: true,
        payload:
            Some(ClientResponsePayload::GlobalContext {
                global_context,
                global_context_prompt,
            }),
        ..
    }) = client.call(ClientRequest::GetGlobalContext, None).await
        && let Ok(parsed) = serde_json::from_value::<GlobalProjectContext>(global_context)
    {
        return (parsed, global_context_prompt);
    }
    let empty = GlobalProjectContext::default();
    let prompt = empty.render_for_prompt();
    (empty, prompt)
}

/// Translate one canonical [`DaemonEventEnvelope`] into zero or more [`VizEvent`]s for Iso Studio.
pub fn map_daemon_event_to_viz(env: &DaemonEventEnvelope) -> Vec<VizEvent> {
    let origin_nid = env.origin_node.to_string();
    let resolve_wid = |raw: &str| -> String {
        let t = raw.trim();
        if t.is_empty() || t.eq_ignore_ascii_case("local") {
            origin_nid.clone()
        } else {
            t.to_string()
        }
    };
    match &env.event {
        DaemonEvent::UserMessageAccepted {
            message_id,
            history_seq,
            sender,
            destination,
            content,
            source_surface,
            bypasses_burst_crate,
            reply_context,
            ..
        } => {
            let surface_str = source_surface.as_ref().map(|s| s.as_label().to_string());
            let reply_viz = reply_context.as_ref().map(|rc| anvil_iso::ReplyContextViz {
                reply_to_message_id: rc.reply_to_message_id.clone(),
                prompt_id: rc.prompt_id.clone(),
                project_id: rc.project_id.clone(),
                question_title: rc.question_title.clone(),
                question_preview: rc.question_preview.clone(),
            });
            vec![VizEvent::MessageStored {
                seq: *history_seq,
                id: message_id.clone(),
                sender: sender.clone(),
                content: content.clone(),
                source_surface: surface_str,
                origin_node: Some(env.origin_node.to_string()),
                destination: Some(destination.clone()),
                bypasses_burst_crate: *bypasses_burst_crate,
                already_flushed: false,
                reply_context: reply_viz,
            }]
        }
        DaemonEvent::BurstFlushed {
            burst_id,
            first_seq,
            last_seq,
            message_seqs,
            flush_reason,
            coalesced_preview,
        } => {
            let reason = match flush_reason.as_str() {
                "maxwindow" | "max_window" => BurstFlushReason::MaxWindow,
                "maxmessages" | "max_messages" => BurstFlushReason::MaxMessages,
                "manualflush" | "manual_flush" => BurstFlushReason::ManualFlush,
                "shutdown" => BurstFlushReason::Shutdown,
                _ => BurstFlushReason::QuietWindow,
            };
            vec![VizEvent::BurstFlushed {
                burst_id: burst_id.clone(),
                burst_seq: env.cursor.seq,
                first_seq: *first_seq,
                last_seq: *last_seq,
                message_seqs: message_seqs.clone(),
                flush_reason: reason,
                coalesced_preview: coalesced_preview.clone(),
            }]
        }
        DaemonEvent::OutboundDelivered {
            delivery_id,
            message_id,
            history_seq,
            destination,
            project_id,
            lane,
            content,
            widgets,
            items,
            composed,
            fallback_used,
            model,
            input_tokens,
            output_tokens,
            ..
        } => {
            let viz_items = items
                .iter()
                .enumerate()
                .map(|(idx, i)| OutboundItemViz {
                    id: if i.id.is_empty() {
                        format!("{delivery_id}-{idx}")
                    } else {
                        i.id.clone()
                    },
                    source_component: i.source.clone(),
                    lane: i.lane.clone(),
                    project_id: i.project_id.clone(),
                    burst_id: None,
                    work_id: None,
                    kind: i.kind.clone(),
                    title: i.title.clone(),
                    content: i.question.clone().unwrap_or_else(|| content.clone()),
                    requires_reply: i.requires_reply,
                })
                .collect();
            let viz_widgets = widgets
                .iter()
                .map(|w| match w {
                    ChatWidgetDto::QueueReceipt(r) => {
                        ChatWidgetViz::ProjectQueueReceipt(ProjectQueueReceiptViz {
                            version: 1,
                            receipt_key: r.receipt_key.clone(),
                            supersedes_key: r.supersedes_key.clone(),
                            project_id: r.project_id.clone(),
                            project_name: r.project_name.clone(),
                            status: r.status.clone(),
                            goal: r.goal.clone(),
                            understood: r.understood.clone(),
                            next_step: r.next_step.clone().unwrap_or_default(),
                            stack_revision: r.stack_revision,
                            items: r
                                .items
                                .iter()
                                .map(|it| QueueReceiptItemViz {
                                    title: it.title.clone(),
                                    status: it.status.clone(),
                                })
                                .collect(),
                            work_item_ids: r.work_item_ids.clone(),
                            active_work_item_id: r.active_work_item_id.clone(),
                            executing_node: r.executing_node.clone(),
                            project_remaining_active: r.project_remaining_active,
                            project_remaining_queued: r.project_remaining_queued,
                            cluster_remaining_active: r.cluster_remaining_active,
                            cluster_remaining_queued: r.cluster_remaining_queued,
                            cluster_active_projects: r.cluster_active_projects.clone(),
                            warnings: r.warnings.clone(),
                            dependency_issues: r.dependency_issues.clone(),
                            technical_caveats: r.technical_caveats.clone(),
                            files_modified: r.files_modified.clone(),
                            verification_evidence: r.verification_evidence.clone(),
                            artifact_paths: r.artifact_paths.clone(),
                        })
                    }
                    ChatWidgetDto::GoalDispatchNotice(n) => {
                        ChatWidgetViz::GoalDispatchNotice(GoalDispatchNoticeViz {
                            dispatch_id: n.dispatch_id.clone(),
                            goal_id: n.goal_id.clone(),
                            goal_title: n.goal_title.clone(),
                            project_id: n.project_id.clone(),
                            title: n.title.clone(),
                            provider: n.provider.clone(),
                            required_harness: n.required_harness.clone(),
                            required_model: n.required_model.clone(),
                            rationale: n.rationale.clone(),
                            status: n.status.as_str().to_string(),
                            execute_at: n.execute_at.map(|t| t.to_rfc3339()),
                            remaining_percent_label: n.remaining_percent_label.clone(),
                            reset_countdown_label: n.reset_countdown_label.clone(),
                        })
                    }
                    ChatWidgetDto::QuestionPrompt(p) => {
                        ChatWidgetViz::QuestionPrompt(question_prompt_dto_to_viz(p))
                    }
                    ChatWidgetDto::ArtifactGallery(g) => {
                        ChatWidgetViz::ArtifactGallery(ArtifactGalleryViz {
                            project_id: g.project_id.clone(),
                            title: g.title.clone(),
                            summary: g.summary.clone(),
                            artifacts: g
                                .artifacts
                                .iter()
                                .map(|a| ArtifactGalleryItemViz {
                                    artifact_id: a.artifact_id.clone(),
                                    project_id: a.project_id.clone(),
                                    title: a.title.clone(),
                                    caption: a.caption.clone(),
                                    artifact_kind: a.artifact_kind.clone(),
                                    mime_type: a.mime_type.clone(),
                                    url: a.url.clone(),
                                    size_bytes: a.size_bytes,
                                    source_kind: a.source_kind.clone(),
                                    retention: a.retention.clone(),
                                    expires_at: a.expires_at.clone(),
                                    duration_ms: a.duration_ms,
                                    viewed_at: a.viewed_at.clone(),
                                    view_count: a.view_count,
                                })
                                .collect(),
                        })
                    }
                })
                .collect();
            vec![VizEvent::OutboundDelivered {
                batch_id: delivery_id.clone(),
                mode: if *composed {
                    "composed".to_string()
                } else {
                    "fallback_originals".to_string()
                },
                items: viz_items,
                composed: *composed,
                fallback_used: *fallback_used,
                fallback_error: None,
                model: model.clone(),
                input_tokens: *input_tokens,
                output_tokens: *output_tokens,
                message_id: message_id.clone(),
                seq: *history_seq,
                lane: lane.clone(),
                project_id: project_id.clone(),
                burst_id: None,
                content: content.clone(),
                widgets: viz_widgets,
                telemetry: None,
                destination: Some(destination.clone()),
            }]
        }
        DaemonEvent::ProjectUpserted {
            project_id,
            name,
            summary,
            workspace_host,
            workspace_path,
            host_status,
            preferred_harness,
            preferred_model,
            builder_paused,
            ..
        } => {
            let mut out = vec![VizEvent::ProjectUpserted {
                project_id: project_id.clone(),
                name: name.clone(),
                summary: summary.clone(),
                default_agent: preferred_harness.clone(),
            }];
            let git_repo_state = match host_status {
                WorkspaceHostStatus::Unbound => "missing".to_string(),
                WorkspaceHostStatus::Online { .. } => "acquired".to_string(),
                WorkspaceHostStatus::HostOffline { .. } => "host_offline".to_string(),
            };
            out.push(VizEvent::ProjectPropertiesUpdated {
                project_id: project_id.clone(),
                git_repo_state,
                worker_id: workspace_host
                    .as_ref()
                    .map(|h| resolve_wid(h.as_str()))
                    .unwrap_or_else(|| "local".to_string()),
                workspace_path: workspace_path.clone(),
                verified_git: workspace_path.is_some(),
                preferred_harness: preferred_harness.clone(),
                preferred_model: preferred_model.clone(),
                builder_paused: *builder_paused || host_status.is_offline(),
                desired_worktree_limit: anvil_projects::DEFAULT_DESIRED_WORKTREE_LIMIT,
            });
            out
        }
        DaemonEvent::WorkItemChanged {
            project_id,
            work_item_id,
            title,
            status,
            priority,
            prompt,
            agent_name,
            summary,
            ..
        } => {
            let resolved_agent = if agent_name.trim().is_empty() {
                "default".to_string()
            } else {
                agent_name.clone()
            };
            match status.as_str() {
                "active" if prompt.is_none() && !summary.trim().is_empty() => {
                    vec![VizEvent::WorkProgressUpdated {
                        project_id: project_id.clone(),
                        work_id: work_item_id.clone(),
                        progress: summary.clone(),
                    }]
                }
                "active" => vec![VizEvent::WorkActivated {
                    project_id: project_id.clone(),
                    work_id: work_item_id.clone(),
                    title: title.clone(),
                    agent_name: resolved_agent,
                }],
                "completed"
                    if summary.starts_with("Evidence [") || summary.starts_with("Review: ") =>
                {
                    // Cross-Node #3/#6: Never overwrite a work item's completion summary in Studio/Iso
                    // with an evidence or review status note!
                    vec![VizEvent::WorkProgressUpdated {
                        project_id: project_id.clone(),
                        work_id: work_item_id.clone(),
                        progress: summary.clone(),
                    }]
                }
                "completed" => vec![VizEvent::WorkCompleted {
                    project_id: project_id.clone(),
                    work_id: work_item_id.clone(),
                    title: title.clone(),
                    result_summary: summary.clone(),
                }],
                "cancelled" => vec![VizEvent::WorkCancelled {
                    project_id: project_id.clone(),
                    work_id: work_item_id.clone(),
                    title: title.clone(),
                    reason: summary.clone(),
                }],
                "failed" => vec![VizEvent::WorkFailed {
                    project_id: project_id.clone(),
                    work_id: work_item_id.clone(),
                    title: title.clone(),
                    error: summary.clone(),
                }],
                _ => vec![VizEvent::WorkQueued {
                    project_id: project_id.clone(),
                    work_id: work_item_id.clone(),
                    title: title.clone(),
                    priority: *priority,
                    agent_name: resolved_agent,
                }],
            }
        }
        DaemonEvent::WorkEvidenceRecorded {
            project_id,
            work_item_id,
            evidence_json,
            ..
        } => {
            let status = evidence_json
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("recorded");
            let title = evidence_json
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("verification evidence");
            vec![VizEvent::WorkProgressUpdated {
                project_id: project_id.clone(),
                work_id: work_item_id.clone(),
                progress: format!("Evidence [{status}]: {title}"),
            }]
        }
        DaemonEvent::WorkReviewChanged {
            project_id,
            work_item_id,
            review_status,
            note,
            ..
        } => vec![VizEvent::WorkProgressUpdated {
            project_id: project_id.clone(),
            work_id: work_item_id.clone(),
            progress: match note.as_deref().filter(|s| !s.trim().is_empty()) {
                Some(n) => format!("Review: {review_status} ({n})"),
                None => format!("Review: {review_status}"),
            },
        }],
        DaemonEvent::WorkAssignmentChanged {
            project_id,
            work_item_id,
            assigned_machine,
            agent_name,
            files_modified,
            ..
        } => {
            let mut out = vec![VizEvent::WorkProgressUpdated {
                project_id: project_id.clone(),
                work_id: work_item_id.clone(),
                progress: format!(
                    "Assigned: {} ({} file(s) modified)",
                    assigned_machine.as_deref().unwrap_or("unassigned"),
                    files_modified.len()
                ),
            }];
            // ANV-24: Emit durable WorkspaceFileEdited events from persisted WorkAssignmentChanged
            // so time-travel workspace changes survive restarts and appear in saved recordings!
            if !files_modified.is_empty() {
                let wid = resolve_wid(assigned_machine.as_deref().unwrap_or("local"));
                let harness = agent_name.clone().unwrap_or_else(|| "builder".to_string());
                out.push(VizEvent::WorkspaceFileEdited {
                    project_id: project_id.clone(),
                    worker_id: Some(wid),
                    harness,
                    tool_name: "git_settlement".to_string(),
                    paths: files_modified.clone(),
                    statuses: vec!["modified".to_string(); files_modified.len()],
                    added_lines: 0,
                    removed_lines: 0,
                    diff_previews: Vec::new(),
                });
            }
            out
        }
        DaemonEvent::LeaseChanged {
            project_id,
            lease_id,
            harness,
            worker_id,
            thread_id,
            stack_revision,
            claimed_work_ids,
            state,
            negotiation_round,
            role,
            owned_paths,
            worktree_path,
            access,
            skills,
            context_policy,
            summary,
            ..
        } => vec![VizEvent::LeaseUpdated {
            project_id: project_id.clone(),
            lease_id: lease_id.clone(),
            harness: harness.clone(),
            worker_id: resolve_wid(worker_id),
            thread_id: thread_id.clone(),
            stack_revision: *stack_revision,
            claimed_work_ids: claimed_work_ids.clone(),
            state: state.clone(),
            negotiation_round: *negotiation_round,
            role: role.clone(),
            owned_paths: owned_paths.clone(),
            worktree_path: worktree_path.clone(),
            access: access.clone(),
            skills: skills.clone(),
            context_policy: context_policy.clone(),
            note: if summary.is_empty() {
                None
            } else {
                Some(summary.clone())
            },
        }],
        DaemonEvent::SpecialistAgentUpdated {
            project_id,
            profile_id,
            profile_name,
            trigger,
            access,
            status,
            target_harness,
            skills,
            summary,
            findings,
            model,
            input_tokens,
            output_tokens,
        } => vec![VizEvent::SpecialistAgentUpdated {
            project_id: project_id.clone(),
            profile_id: profile_id.clone(),
            profile_name: profile_name.clone(),
            trigger: trigger.clone(),
            access: access.clone(),
            status: status.clone(),
            target_harness: target_harness.clone(),
            skills: skills.clone(),
            summary: summary.clone(),
            findings: findings.clone(),
            model: model.clone(),
            input_tokens: *input_tokens,
            output_tokens: *output_tokens,
        }],
        DaemonEvent::ProjectSignalEmitted {
            signal_id,
            project_id,
            source_kind,
            source_id,
            source_label,
            trigger_reason,
            summary,
            completed_work_ids,
            proposed_work_titles,
        } => vec![VizEvent::ProjectSignalEmitted {
            signal_id: signal_id.clone(),
            project_id: project_id.clone(),
            source_kind: source_kind.clone(),
            source_id: source_id.clone(),
            source_label: source_label.clone(),
            trigger_reason: trigger_reason.clone(),
            summary: summary.clone(),
            completed_work_ids: completed_work_ids.clone(),
            proposed_work_titles: proposed_work_titles.clone(),
        }],
        DaemonEvent::AgentProfileChanged {
            project_id,
            profile_id,
            profile_name,
            enabled,
            action,
            has_stack_drained_listener,
            has_agent_settled_listener,
            timer_interval_secs,
            description,
            access,
            skills,
            process_contexts,
            allowed_tools,
            model,
            agent_kind,
            origin,
            backing_project_id,
            profile_json,
        } => {
            let resolved_kind = if !agent_kind.is_empty() {
                agent_kind.clone()
            } else {
                profile_json
                    .as_ref()
                    .and_then(|v| v.get("agent_kind").and_then(|s| s.as_str()))
                    .unwrap_or("specialist")
                    .to_string()
            };
            let resolved_origin = if !origin.is_empty() {
                origin.clone()
            } else {
                profile_json
                    .as_ref()
                    .and_then(|v| v.get("origin").and_then(|s| s.as_str()))
                    .unwrap_or("operator")
                    .to_string()
            };
            let resolved_backing = backing_project_id.clone().or_else(|| {
                profile_json
                    .as_ref()
                    .and_then(|v| v.get("backing_project_id").and_then(|s| s.as_str()))
                    .map(ToString::to_string)
            });
            vec![VizEvent::AgentProfileChanged {
                project_id: project_id.clone(),
                profile_id: profile_id.clone(),
                profile_name: profile_name.clone(),
                enabled: *enabled,
                action: action.clone(),
                has_stack_drained_listener: *has_stack_drained_listener,
                has_agent_settled_listener: *has_agent_settled_listener,
                timer_interval_secs: *timer_interval_secs,
                description: description.clone(),
                access: access.clone(),
                skills: skills.clone(),
                process_contexts: process_contexts.clone(),
                allowed_tools: allowed_tools.clone(),
                model: model.clone(),
                agent_kind: resolved_kind,
                origin: resolved_origin,
                backing_project_id: resolved_backing,
            }]
        }
        DaemonEvent::ScheduledTaskChanged {
            task_id,
            project_id,
            title,
            prompt,
            schedule_kind,
            interval_secs,
            next_run_at,
            target_kind,
            target_agent_id,
            required_harness,
            required_model,
            enabled,
            fire_count,
            action,
            ..
        } => vec![VizEvent::ScheduledTaskChanged {
            task_id: task_id.clone(),
            project_id: project_id.clone(),
            title: title.clone(),
            prompt: prompt.clone(),
            schedule_kind: schedule_kind.clone(),
            interval_secs: *interval_secs,
            next_run_at: next_run_at.clone(),
            target_kind: target_kind.clone(),
            target_agent_id: target_agent_id.clone(),
            required_harness: required_harness.clone(),
            required_model: required_model.clone(),
            enabled: *enabled,
            fire_count: *fire_count,
            action: action.clone(),
        }],
        DaemonEvent::SchedulerPingedAgent {
            wake_id,
            source_kind,
            source_id,
            source_label,
            project_id,
            profile_id,
            trigger_reason,
            summary,
            required_harness,
            required_model,
        } => vec![VizEvent::SchedulerPingedAgent {
            wake_id: wake_id.clone(),
            source_kind: source_kind.clone(),
            source_id: source_id.clone(),
            source_label: source_label.clone(),
            project_id: project_id.clone(),
            profile_id: profile_id.clone(),
            trigger_reason: trigger_reason.clone(),
            summary: summary.clone(),
            required_harness: required_harness.clone(),
            required_model: required_model.clone(),
        }],
        DaemonEvent::PmInboxUpdated {
            project_id,
            active,
            queued,
        } => vec![VizEvent::PmInboxUpdated {
            project_id: project_id.clone(),
            active: active.as_ref().map(|item| PmInboxItemViz {
                id: item.id.clone(),
                source_kind: item.source_kind.clone(),
                label: item.label.clone(),
                active: item.active,
            }),
            queued: queued
                .iter()
                .map(|item| PmInboxItemViz {
                    id: item.id.clone(),
                    source_kind: item.source_kind.clone(),
                    label: item.label.clone(),
                    active: item.active,
                })
                .collect(),
        }],
        DaemonEvent::ReadOnlyPmConsultUpdated {
            consult_id,
            project_id,
            requester_profile_id,
            status,
            question_preview,
            answer_preview,
            model,
            input_tokens,
            output_tokens,
        } => vec![VizEvent::ReadOnlyPmConsultUpdated {
            consult_id: consult_id.clone(),
            project_id: project_id.clone(),
            requester_profile_id: requester_profile_id.clone(),
            status: status.clone(),
            question_preview: question_preview.clone(),
            answer_preview: answer_preview.clone(),
            model: model.clone(),
            input_tokens: *input_tokens,
            output_tokens: *output_tokens,
        }],
        DaemonEvent::KbDocWritten {
            project_id,
            slug,
            title,
            content,
        } => vec![VizEvent::KbUpdated {
            project_id: project_id.clone(),
            slug: slug.clone(),
            title: title.clone(),
            content: content.clone(),
        }],
        DaemonEvent::BuilderReasoningUpdated {
            project_id,
            thread_id,
            worker_id,
            harness,
            summary,
            is_final,
        } => vec![VizEvent::BuilderReasoningUpdated {
            project_id: project_id.clone(),
            thread_id: thread_id.clone(),
            worker_id: resolve_wid(worker_id),
            harness: harness.clone(),
            summary: summary.clone(),
            is_final: *is_final,
        }],
        DaemonEvent::ComposableContextChanged {
            context_id,
            name,
            kind,
            scope,
            enabled,
            action,
            context_json,
        } => {
            let directive_preview = context_json
                .as_ref()
                .and_then(|v| v.get("directive").and_then(|d| d.as_str()))
                .map(|s| s.chars().take(220).collect::<String>())
                .unwrap_or_default();
            vec![VizEvent::ComposableContextUpdated {
                context_id: context_id.clone(),
                name: name.clone(),
                kind: kind.clone(),
                scope: scope.clone(),
                enabled: *enabled && action != "deleted",
                action: action.clone(),
                directive_preview,
            }]
        }
        DaemonEvent::PlacementDecisionRecorded { decision } => {
            vec![VizEvent::PlacementDecisionRecorded {
                project_id: decision.project_id.clone(),
                chosen_node_id: decision.chosen_node_id.clone(),
                chosen_node_label: decision.chosen_node_label.clone(),
                strategy: decision.strategy.clone(),
                reasons: decision.reasons.clone(),
            }]
        }
        DaemonEvent::BuilderThreadChanged {
            project_id,
            thread_id,
            worker_id,
            harness,
            model,
            requested_model,
            effective_access,
            effective_sandbox,
            status,
            active_tool,
            active_turn_id,
            provider_backoff,
            rolling_summary,
            thread_json,
            ..
        } => {
            let paired_state = thread_json
                .as_ref()
                .and_then(|v| v.get("paired_state"))
                .and_then(|ps| serde_json::from_value::<anvil_iso::PairedHarnessViz>(ps.clone()).ok());
            vec![VizEvent::BuilderThreadUpdated {
                project_id: project_id.clone(),
                thread_id: thread_id.clone(),
                worker_id: resolve_wid(worker_id),
                harness: harness.clone(),
                model: model.clone(),
                requested_model: requested_model.clone(),
                effective_access: effective_access.clone(),
                effective_sandbox: effective_sandbox.clone(),
                ownership: "managed".to_string(),
                status: status.clone(),
                active_tool: active_tool.clone(),
                active_turn_id: active_turn_id.clone(),
                backoff_reason: provider_backoff.as_ref().map(|b| b.reason.clone()),
                backoff_attempt: provider_backoff.as_ref().and_then(|b| b.attempt),
                backoff_max_attempts: provider_backoff.as_ref().and_then(|b| b.max_attempts),
                backoff_next_retry_at: provider_backoff
                    .as_ref()
                    .and_then(|b| b.next_retry_at.map(|ts| ts.to_rfc3339())),
                paired_state,
                rolling_summary: rolling_summary.clone(),
            }]
        }
        DaemonEvent::BuilderToolActivity {
            project_id,
            thread_id,
            tool_call_id,
            tool_name,
            phase,
            is_error,
            summary,
        } => vec![VizEvent::BuilderToolActivity {
            project_id: project_id.clone(),
            thread_id: thread_id.clone(),
            tool_call_id: tool_call_id.clone(),
            tool_name: tool_name.clone(),
            phase: phase.clone(),
            is_error: *is_error,
            summary: summary.clone(),
        }],
        DaemonEvent::BuilderPlanUpdated {
            project_id,
            thread_id,
            items,
        } => vec![VizEvent::BuilderToolActivity {
            project_id: project_id.clone(),
            thread_id: thread_id.clone(),
            tool_call_id: format!("plan-{}", items.len()),
            tool_name: "plan".to_string(),
            phase: "finished".to_string(),
            is_error: false,
            summary: items.join(" | "),
        }],
        DaemonEvent::BuilderTokenUsage {
            project_id,
            thread_id,
            worker_id,
            harness,
            model,
            input_tokens,
            output_tokens,
            cached_input_tokens,
        } => vec![VizEvent::BuilderTokenUsage {
            project_id: project_id.clone(),
            thread_id: thread_id.clone(),
            worker_id: resolve_wid(worker_id),
            harness: harness.clone(),
            model: model.clone(),
            input_tokens: *input_tokens,
            output_tokens: *output_tokens,
            cached_input_tokens: *cached_input_tokens,
        }],
        DaemonEvent::LlmUsageRecorded {
            call_id,
            lane,
            project_id,
            source_label,
            model,
            input_tokens,
            output_tokens,
            cached_input_tokens,
        } => vec![VizEvent::LlmUsageRecorded {
            call_id: call_id.clone(),
            lane: lane.clone(),
            project_id: project_id.clone(),
            source_label: source_label.clone(),
            model: model.clone(),
            input_tokens: *input_tokens,
            output_tokens: *output_tokens,
            cached_input_tokens: *cached_input_tokens,
        }],
        DaemonEvent::WorkspaceReplicated {
            project_id,
            source_worker,
            target_worker,
            target_path,
            branch,
            head_commit,
            sync_generation,
            has_dirty_snapshot,
            bytes_transferred,
            ..
        } => vec![VizEvent::WorkspaceReplicated {
            project_id: project_id.clone(),
            source_worker_id: resolve_wid(source_worker.as_str()),
            target_worker_id: resolve_wid(target_worker.as_str()),
            target_path: target_path.clone(),
            branch: branch.clone(),
            commit_sha: head_commit.clone(),
            dirty_snapshot: *has_dirty_snapshot,
            bytes_transferred: *bytes_transferred as u64,
            sync_generation: if *sync_generation > 0 {
                *sync_generation
            } else {
                env.cursor.seq
            },
        }],
        DaemonEvent::GlobalGoalUpdated { goal } => vec![VizEvent::GoalDirectorStatus {
            enabled: None,
            active_goals: None,
            pending_vetos: None,
            goal_id: Some(goal.id.clone()),
            goal_status: Some(goal.status.as_str().to_string()),
            dispatch_id: None,
            dispatch_status: None,
            status: "goal_updated".to_string(),
            summary: format!("{} ({})", goal.title, goal.status.as_str()),
            model: None,
            input_tokens: 0,
            output_tokens: 0,
        }],
        DaemonEvent::GlobalGoalDeleted { goal_id } => vec![VizEvent::GoalDirectorStatus {
            enabled: None,
            active_goals: None,
            pending_vetos: None,
            goal_id: Some(goal_id.clone()),
            goal_status: Some("deleted".to_string()),
            dispatch_id: None,
            dispatch_status: None,
            status: "goal_deleted".to_string(),
            summary: format!("Removed Global Goal {goal_id}"),
            model: None,
            input_tokens: 0,
            output_tokens: 0,
        }],
        DaemonEvent::GoalDirectorConfigUpdated { config } => vec![VizEvent::GoalDirectorStatus {
            enabled: Some(config.enabled),
            active_goals: None,
            pending_vetos: None,
            goal_id: None,
            goal_status: None,
            dispatch_id: None,
            dispatch_status: None,
            status: "policy_updated".to_string(),
            summary: config.last_decision_summary.clone().unwrap_or_else(|| {
                format!(
                    "Autopilot {} · veto {}s · reserve {:.0}%",
                    if config.enabled { "ON" } else { "PAUSED" },
                    config.veto_window_secs,
                    config.reserve_floor_percent
                )
            }),
            model: None,
            input_tokens: 0,
            output_tokens: 0,
        }],
        DaemonEvent::GoalDispatchUpdated { dispatch } => vec![VizEvent::GoalDirectorStatus {
            enabled: None,
            active_goals: None,
            pending_vetos: None,
            goal_id: None,
            goal_status: None,
            dispatch_id: Some(dispatch.id.clone()),
            dispatch_status: Some(dispatch.status.as_str().to_string()),
            status: dispatch.status.as_str().to_string(),
            summary: format!(
                "{} → {} ({})",
                dispatch.title, dispatch.project_id, dispatch.required_harness
            ),
            model: dispatch.required_model.clone(),
            input_tokens: 0,
            output_tokens: 0,
        }],
        DaemonEvent::QuotaDrainUpdated { drain } => vec![VizEvent::GoalDirectorStatus {
            enabled: None,
            active_goals: None,
            pending_vetos: None,
            goal_id: None,
            goal_status: None,
            dispatch_id: None,
            dispatch_status: None,
            status: format!("drain_{}", drain.status.as_str()),
            summary: format!(
                "Drain {} ({} · {} · resets {})",
                drain.title,
                drain.provider,
                drain.status.as_str(),
                drain.reset_at.format("%b %d %H:%M UTC")
            ),
            model: None,
            input_tokens: 0,
            output_tokens: 0,
        }],
        DaemonEvent::QuotaDrainDeleted { drain_id } => vec![VizEvent::GoalDirectorStatus {
            enabled: None,
            active_goals: None,
            pending_vetos: None,
            goal_id: None,
            goal_status: None,
            dispatch_id: None,
            dispatch_status: None,
            status: "drain_deleted".to_string(),
            summary: format!("Removed Quota Drain {drain_id}"),
            model: None,
            input_tokens: 0,
            output_tokens: 0,
        }],
        DaemonEvent::GoalDirectorRunStatus {
            status,
            summary,
            model,
            input_tokens,
            output_tokens,
            ..
        } => vec![VizEvent::GoalDirectorStatus {
            enabled: None,
            active_goals: None,
            pending_vetos: None,
            goal_id: None,
            goal_status: None,
            dispatch_id: None,
            dispatch_status: None,
            status: status.clone(),
            summary: summary.clone(),
            model: model.clone(),
            input_tokens: *input_tokens,
            output_tokens: *output_tokens,
        }],
        DaemonEvent::QuestionPromptUpdated {
            destination,
            prompt,
        } => vec![VizEvent::QuestionPromptUpdated {
            destination: destination.clone(),
            prompt: question_prompt_dto_to_viz(prompt),
        }],
        DaemonEvent::ExecutionSpanRecorded { span } => {
            let is_categorizer = span.building_id == "belt" || span.kind == "categorizer";
            if is_categorizer
                && let Some(burst_id) = span
                    .burst_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                match span.status.as_str() {
                    "completed" => vec![VizEvent::BurstCategorized {
                        burst_id: burst_id.to_string(),
                        model: span.model.clone(),
                        clause_count: count_clauses_in_span_output(&span.output_text),
                        input_tokens: span.input_tokens,
                        output_tokens: span.output_tokens,
                    }],
                    "failed" => vec![VizEvent::CategorizationFailed {
                        burst_id: burst_id.to_string(),
                        model: (!span.model.trim().is_empty()).then(|| span.model.clone()),
                        error: span
                            .failure_detail
                            .clone()
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| "categorization failed".to_string()),
                    }],
                    _ => Vec::new(),
                }
            } else {
                Vec::new()
            }
        }
        DaemonEvent::MessageProcessingFailed {
            burst_id: Some(burst_id),
            stage: ChatProcessingStage::Categorization,
            error,
            ..
        } if !burst_id.trim().is_empty() => vec![VizEvent::CategorizationFailed {
            burst_id: burst_id.clone(),
            model: None,
            error: error.clone(),
        }],
        DaemonEvent::VizTelemetry { kind, payload } => match kind.as_str() {
            "categorizer_event" => serde_json::from_value::<CategorizerEvent>(payload.clone())
                .ok()
                .and_then(map_categorizer_event)
                .map(|ev| vec![ev])
                .unwrap_or_default(),
            "categorization_failed" => payload
                .get("burst_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|burst_id| {
                    let error = payload
                        .get("error")
                        .and_then(|v| v.as_str())
                        .unwrap_or("categorization failed")
                        .to_string();
                    vec![VizEvent::CategorizationFailed {
                        burst_id: burst_id.to_string(),
                        model: None,
                        error,
                    }]
                })
                .unwrap_or_default(),
            "outbound_bus_event" => serde_json::from_value::<OutboundBusEvent>(payload.clone())
                .ok()
                .map(|ev| vec![map_outbound_event(ev)])
                .unwrap_or_default(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

fn count_clauses_in_span_output(output_text: &str) -> usize {
    let numbered = output_text
        .lines()
        .filter(|line| {
            let trimmed = line.trim_start();
            let digits = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
            digits > 0 && trimmed[digits..].starts_with(". [")
        })
        .count();
    if numbered > 0 {
        numbered
    } else if !output_text.trim().is_empty() {
        1
    } else {
        0
    }
}

/// Filter out redundant `BurstCategorized` / `CategorizationFailed` events for the same
/// `(burst_id, failed)` outcome when durable (`ExecutionSpanRecorded` / `MessageProcessingFailed`)
/// and live ephemeral (`VizTelemetry`) streams both arrive on the Leader.
fn dedup_categorizer_outcomes(
    seen: &mut HashSet<(String, bool)>,
    events: Vec<VizEvent>,
) -> Vec<VizEvent> {
    events
        .into_iter()
        .filter(|ev| match ev {
            VizEvent::BurstCategorized { burst_id, .. } if !burst_id.trim().is_empty() => {
                seen.insert((burst_id.clone(), false))
            }
            VizEvent::CategorizationFailed { burst_id, .. } if !burst_id.trim().is_empty() => {
                seen.insert((burst_id.clone(), true))
            }
            _ => true,
        })
        .collect()
}

pub fn question_prompt_dto_to_viz(p: &anvil_protocol::QuestionPromptDto) -> QuestionPromptViz {
    QuestionPromptViz {
        prompt_id: p.prompt_id.clone(),
        source: match p.source {
            anvil_protocol::QuestionPromptSource::AnvilAgent => "anvil_agent".to_string(),
            anvil_protocol::QuestionPromptSource::BuilderHarness => "builder_harness".to_string(),
        },
        title: p.title.clone(),
        summary: p.summary.clone(),
        project_id: p.project_id.clone(),
        harness: p.harness.clone(),
        worker_id: p.worker_id.clone(),
        thread_id: p.thread_id.clone(),
        destination: p.destination.clone(),
        questions: p
            .questions
            .iter()
            .map(|q| StructuredQuestionViz {
                id: q.id.clone(),
                header: q.header.clone(),
                question: q.question.clone(),
                options: q
                    .options
                    .iter()
                    .map(|o| QuestionOptionViz {
                        label: o.label.clone(),
                        description: o.description.clone(),
                        recommended: o.recommended,
                    })
                    .collect(),
                multi_select: q.multi_select,
                allow_other: q.allow_other,
                is_secret: q.is_secret,
            })
            .collect(),
        status: p.status.as_str().to_string(),
        answers: p
            .answers
            .iter()
            .map(|a| QuestionAnswerViz {
                question_id: a.question_id.clone(),
                selected: a.selected.clone(),
                other_text: a.other_text.clone(),
            })
            .collect(),
        resolved_by: p.resolved_by.clone(),
        created_at: p.created_at.to_rfc3339(),
        resolved_at: p.resolved_at.map(|t| t.to_rfc3339()),
    }
}

/// Ordered updates streamed from an attached `anvil-agentd` daemon into `LiveBridge`.
#[derive(Debug, Clone)]
pub enum DaemonPumpUpdate {
    Viz {
        event: VizEvent,
        daemon_seq: Option<u64>,
    },
    OpsCode(OpsCodeStreamEventDto),
    BrowserHandoff(BrowserHandoffSessionDto),
    /// Emitted once initial/reconnect event replay finishes so `LiveBridge` reconciles live
    /// in-memory browser handoffs from the daemon instead of resurrecting stale log records.
    BrowserHandoffsResync,
    RuntimeReset,
    StateReloaded {
        baseline_events: Vec<VizEvent>,
        events: Vec<(VizEvent, Option<u64>)>,
        ops_events: Vec<OpsCodeStreamEventDto>,
        base_cutoff_seq: u64,
        archive_state: Option<crate::archives::ProfileArchiveStateDto>,
        is_initial: bool,
    },
    ProfilesCatalogChanged,
    ClusterChanged,
    ContextsChanged,
    GoalsChanged,
    WorkbenchChanged,
    WorkspaceSyncConflictsChanged,
    MessageProcessingFailed {
        message_ids: Vec<String>,
        destination: String,
        stage: String,
        error: String,
        actionable_hint: Option<String>,
        retryable: bool,
    },
    MessageProcessingRetrying {
        message_ids: Vec<String>,
        destination: String,
    },
    BuildingModelsChanged {
        models: std::collections::BTreeMap<String, String>,
    },
    GlobalPauseChanged {
        state: anvil_protocol::GlobalPauseStateDto,
    },
    BurstConfigUpdated {
        quiet_window_ms: u64,
        max_window_ms: u64,
        max_messages: usize,
        checkpoint_interval_secs: u64,
    },
}

// Backfill can start after WorkActivated. A progress-only event cannot move
// a queued item in Iso, so recover the first missing activation from the
// authoritative item snapshot without replaying it on every progress tick.
fn project_daemon_event(
    active: &mut HashSet<(String, String)>,
    env: &DaemonEventEnvelope,
) -> Vec<VizEvent> {
    let mut mapped = map_daemon_event_to_viz(env);
    if let DaemonEvent::WorkItemChanged {
        project_id,
        work_item_id,
        title,
        status,
        agent_name,
        work_item_json,
        ..
    } = &env.event
    {
        let key = (project_id.clone(), work_item_id.clone());
        if status != "active" {
            active.remove(&key);
        } else if matches!(mapped.first(), Some(VizEvent::WorkActivated { .. })) {
            active.insert(key);
        } else if work_item_json
            .as_ref()
            .is_some_and(|item| item["status"] == "active")
            && active.insert(key)
        {
            mapped.insert(
                0,
                VizEvent::WorkActivated {
                    project_id: project_id.clone(),
                    work_id: work_item_id.clone(),
                    title: title.clone(),
                    agent_name: agent_name.clone(),
                },
            );
        }
    }
    mapped
}

/// Continuously tail all events from the attached `anvil-agentd` daemon with automatic cursor
/// resume across reconnects/failovers, batched initial hydration, and persisted Event Archive
/// watermark skipping so restarts never replay tens of thousands of archived historical events.
pub fn spawn_daemon_event_pump<F, Fut>(
    client: DaemonClient,
    archives: crate::archives::EventArchiveStore,
    initial_profile: (String, u64, u64),
    reload_notify: std::sync::Arc<tokio::sync::Notify>,
    latest_pump_seq: std::sync::Arc<std::sync::atomic::AtomicU64>,
    mut on_update: F,
) -> tokio::task::JoinHandle<()>
where
    F: FnMut(DaemonPumpUpdate) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send,
{
    tokio::spawn(async move {
        let mut cursor = EventCursor::ZERO;
        let (mut active_profile_id, mut active_state_epoch, init_head_seq) = initial_profile;
        let mut known_head_seq: Option<u64> = Some(init_head_seq);
        // Batch-hydrate initial connect just like `RuntimeStateLoaded` so startup never fires
        // thousands of per-event RPCs, FS scans, or WS broadcasts during historical replay.
        let mut state_reload_pending = true;
        let mut is_initial_connect = true;
        let mut reload_baseline: Vec<VizEvent> = Vec::new();
        let mut reload_base_cutoff_seq: u64 = 0;
        let mut reload_archive_state: Option<crate::archives::ProfileArchiveStateDto> = None;
        let mut reload_events: Vec<(VizEvent, Option<u64>)> = Vec::new();
        let mut reload_ops_events: Vec<OpsCodeStreamEventDto> = Vec::new();
        let mut active_work = HashSet::new();
        let mut seen_categorizer_outcomes: HashSet<(String, bool)> = HashSet::new();
        loop {
            let mut immediate_reconnect = false;
            if state_reload_pending {
                cursor = EventCursor::ZERO;
                active_work.clear();
                reload_baseline.clear();
                reload_base_cutoff_seq = 0;
                reload_archive_state = None;
                reload_events.clear();
                reload_ops_events.clear();
                seen_categorizer_outcomes.clear();

                // Load persisted Event Archive checkpoint for the active profile WITHOUT calling
                // `client.health().await` (which invokes slow mesh CLI probes like Tailscale/NetBird).
                if !active_profile_id.is_empty() {
                    if let Some((st, baseline)) = archives.load_profile_checkpoint(&active_profile_id)
                    {
                        let head_ok = known_head_seq.is_none_or(|h| st.cutoff_seq <= h);
                        if st.state_epoch == active_state_epoch && st.cutoff_seq > 0 && head_ok {
                            cursor = EventCursor::new(0, st.cutoff_seq);
                            latest_pump_seq.store(
                                st.cutoff_seq,
                                std::sync::atomic::Ordering::SeqCst,
                            );
                            reload_base_cutoff_seq = st.cutoff_seq;
                            reload_baseline = baseline;
                            reload_archive_state = Some(st);
                        } else {
                            let _ = archives.clear_profile_checkpoint(&active_profile_id);
                        }
                    } else if archives.load_profile_state(&active_profile_id).is_some() {
                        let _ = archives.clear_profile_checkpoint(&active_profile_id);
                    }
                }
            }
            if let Ok(mut stream) = client
                .subscribe(
                    SubscriptionTopic::all(),
                    Some(cursor),
                    None,
                    ClientSurface::Studio,
                )
                .await
            {
                let mut replay_complete = false;
                loop {
                    let frame = tokio::select! {
                        biased;
                        _ = reload_notify.notified() => {
                            if let Ok(cat) = client.list_profiles().await {
                                let pid = cat.active_profile_id.trim();
                                if !pid.is_empty() {
                                    active_profile_id = pid.to_string();
                                }
                                active_state_epoch = cat.state_epoch;
                            }
                            known_head_seq = None;
                            state_reload_pending = true;
                            immediate_reconnect = true;
                            break;
                        }
                        maybe_frame = stream.recv() => {
                            match maybe_frame {
                                Some(f) => f,
                                None => break,
                            }
                        }
                    };
                    match frame {
                        DaemonWireFrame::ReplayProgress { .. } => {}
                        DaemonWireFrame::ReplayComplete {
                            head_cursor,
                            last_replayed_seq,
                            complete,
                            ..
                        } => {
                            latest_pump_seq.fetch_max(
                                head_cursor.seq,
                                std::sync::atomic::Ordering::SeqCst,
                            );
                            // If a persisted archive watermark somehow outlived a daemon event log
                            // truncation without an epoch bump, clear it and do a clean full reload.
                            if state_reload_pending && reload_base_cutoff_seq > head_cursor.seq {
                                let _ = archives.clear_profile_checkpoint(&active_profile_id);
                                known_head_seq = Some(head_cursor.seq);
                                immediate_reconnect = true;
                                break;
                            }
                            // ANV-08: If replay reported incomplete or left a sequence gap,
                            // recover all remaining pages via FetchEventsPage before marking complete.
                            if !complete || last_replayed_seq > cursor.seq {
                                let mut page_after = cursor.seq;
                                loop {
                                    match client
                                        .fetch_events_page(
                                            page_after,
                                            500,
                                            SubscriptionTopic::all(),
                                            None,
                                        )
                                        .await
                                    {
                                        Ok(val) => {
                                            let envelopes: Vec<DaemonEventEnvelope> =
                                                serde_json::from_value(val["events"].clone())
                                                    .unwrap_or_default();
                                            let has_more =
                                                val["has_more"].as_bool().unwrap_or(false);
                                            let next_after = val["next_after_seq"]
                                                .as_u64()
                                                .unwrap_or(page_after);
                                            if envelopes.is_empty() {
                                                break;
                                            }
                                            for env in envelopes {
                                                let seq_opt = env
                                                    .event
                                                    .is_durable()
                                                    .then_some(env.cursor.seq);
                                                if env.event.is_durable()
                                                    && env.cursor.seq > cursor.seq
                                                {
                                                    cursor = env.cursor;
                                                    latest_pump_seq.fetch_max(
                                                        env.cursor.seq,
                                                        std::sync::atomic::Ordering::SeqCst,
                                                    );
                                                }
                                                let mapped = dedup_categorizer_outcomes(
                                                    &mut seen_categorizer_outcomes,
                                                    project_daemon_event(&mut active_work, &env),
                                                );
                                                if state_reload_pending {
                                                    reload_events.extend(
                                                        mapped.into_iter().map(|v| (v, seq_opt)),
                                                    );
                                                } else {
                                                    for viz in mapped {
                                                        on_update(DaemonPumpUpdate::Viz {
                                                            event: viz,
                                                            daemon_seq: seq_opt,
                                                        })
                                                        .await;
                                                    }
                                                }
                                            }
                                            if next_after <= page_after || !has_more {
                                                break;
                                            }
                                            page_after = next_after;
                                        }
                                        Err(_) => break,
                                    }
                                }
                            }
                            replay_complete = true;
                            if state_reload_pending {
                                state_reload_pending = false;
                                let is_init = is_initial_connect;
                                is_initial_connect = false;
                                let baseline_events = std::mem::take(&mut reload_baseline);
                                let events = std::mem::take(&mut reload_events);
                                let ops_events = std::mem::take(&mut reload_ops_events);
                                let base_cutoff_seq = reload_base_cutoff_seq;
                                let archive_state = reload_archive_state.take();
                                on_update(DaemonPumpUpdate::StateReloaded {
                                    baseline_events,
                                    events,
                                    ops_events,
                                    base_cutoff_seq,
                                    archive_state,
                                    is_initial: is_init,
                                })
                                .await;
                            } else {
                                on_update(DaemonPumpUpdate::BrowserHandoffsResync).await;
                            }
                        }
                        DaemonWireFrame::Event { envelope } => {
                            if let DaemonEvent::RuntimeStateLoaded {
                                active_profile_id: loaded_pid,
                                state_epoch: loaded_epoch,
                                ..
                            } = &envelope.event
                            {
                                let pid = loaded_pid.trim();
                                if !pid.is_empty() {
                                    active_profile_id = pid.to_string();
                                }
                                active_state_epoch = *loaded_epoch;
                                known_head_seq = None;
                                latest_pump_seq.store(0, std::sync::atomic::Ordering::SeqCst);
                                state_reload_pending = true;
                                immediate_reconnect = true;
                                break;
                            }
                            let seq_opt = envelope
                                .event
                                .is_durable()
                                .then_some(envelope.cursor.seq);
                            if state_reload_pending {
                                if envelope.event.is_durable() && envelope.cursor.seq > cursor.seq {
                                    cursor = envelope.cursor;
                                    latest_pump_seq.fetch_max(
                                        envelope.cursor.seq,
                                        std::sync::atomic::Ordering::SeqCst,
                                    );
                                }
                                match &envelope.event {
                                    DaemonEvent::OpsCodeStarted {
                                        exec_id,
                                        target_node_id,
                                        target_node_label,
                                        language,
                                        caller,
                                        code_preview,
                                        code,
                                        cwd,
                                    } => {
                                        reload_ops_events.push(OpsCodeStreamEventDto::Started {
                                            exec_id: exec_id.clone(),
                                            node_id: target_node_id.to_string(),
                                            node_label: target_node_label.clone(),
                                            language: language.as_str().to_string(),
                                            caller: caller.clone(),
                                            code_preview: code_preview.clone(),
                                            code: code.clone(),
                                            cwd: cwd.clone(),
                                            timestamp_ms: envelope.timestamp.timestamp_millis(),
                                        });
                                    }
                                    DaemonEvent::OpsCodeFinished {
                                        exec_id,
                                        target_node_id,
                                        target_node_label,
                                        language,
                                        ok,
                                        exit_code,
                                        timed_out,
                                        cancelled,
                                        truncated,
                                        duration_ms,
                                        output_excerpt,
                                        error,
                                    } => {
                                        reload_ops_events.push(OpsCodeStreamEventDto::Finished {
                                            exec_id: exec_id.clone(),
                                            node_id: target_node_id.to_string(),
                                            node_label: target_node_label.clone(),
                                            language: language.as_str().to_string(),
                                            ok: *ok,
                                            exit_code: *exit_code,
                                            timed_out: *timed_out,
                                            cancelled: *cancelled,
                                            truncated: *truncated,
                                            duration_ms: *duration_ms,
                                            output_excerpt: output_excerpt.clone(),
                                            error: error.clone(),
                                            timestamp_ms: envelope.timestamp.timestamp_millis(),
                                        });
                                    }
                                    _ => {
                                        reload_events.extend(
                                            dedup_categorizer_outcomes(
                                                &mut seen_categorizer_outcomes,
                                                project_daemon_event(&mut active_work, &envelope),
                                            )
                                            .into_iter()
                                            .map(|v| (v, seq_opt)),
                                        );
                                    }
                                }
                                continue;
                            }
                            match &envelope.event {
                                DaemonEvent::RuntimeReset => {
                                    cursor = EventCursor::ZERO;
                                    latest_pump_seq.store(0, std::sync::atomic::Ordering::SeqCst);
                                    seen_categorizer_outcomes.clear();
                                    if !active_profile_id.is_empty() {
                                        let _ = archives.clear_profile_checkpoint(&active_profile_id);
                                    }
                                    on_update(DaemonPumpUpdate::RuntimeReset).await;
                                }
                                DaemonEvent::ProfilesCatalogChanged => {
                                    on_update(DaemonPumpUpdate::ProfilesCatalogChanged).await;
                                }
                                DaemonEvent::BurstConfigUpdated {
                                    quiet_window_ms,
                                    max_window_ms,
                                    max_messages,
                                    checkpoint_interval_secs,
                                } => {
                                    on_update(DaemonPumpUpdate::BurstConfigUpdated {
                                        quiet_window_ms: *quiet_window_ms,
                                        max_window_ms: *max_window_ms,
                                        max_messages: *max_messages,
                                        checkpoint_interval_secs: *checkpoint_interval_secs,
                                    })
                                    .await;
                                }
                                DaemonEvent::PeerStatusChanged { .. }
                                | DaemonEvent::LeadershipChanged { .. }
                                | DaemonEvent::ClusterQuorumChanged { .. } => {
                                    if envelope.event.is_durable() && envelope.cursor.seq > cursor.seq {
                                        cursor = envelope.cursor;
                                        latest_pump_seq.fetch_max(
                                            envelope.cursor.seq,
                                            std::sync::atomic::Ordering::SeqCst,
                                        );
                                    }
                                    on_update(DaemonPumpUpdate::ClusterChanged).await;
                                }
                                DaemonEvent::WorkspaceSyncConflictDetected { .. }
                                | DaemonEvent::WorkspaceSyncConflictResolved { .. } => {
                                    if envelope.event.is_durable() && envelope.cursor.seq > cursor.seq {
                                        cursor = envelope.cursor;
                                        latest_pump_seq.fetch_max(
                                            envelope.cursor.seq,
                                            std::sync::atomic::Ordering::SeqCst,
                                        );
                                    }
                                    on_update(DaemonPumpUpdate::WorkspaceSyncConflictsChanged).await;
                                }
                                DaemonEvent::MessageProcessingFailed {
                                    message_ids,
                                    destination,
                                    stage,
                                    error,
                                    actionable_hint,
                                    retryable,
                                    ..
                                } => {
                                    if envelope.event.is_durable() && envelope.cursor.seq > cursor.seq {
                                        cursor = envelope.cursor;
                                        latest_pump_seq.fetch_max(
                                            envelope.cursor.seq,
                                            std::sync::atomic::Ordering::SeqCst,
                                        );
                                    }
                                    for viz in dedup_categorizer_outcomes(
                                        &mut seen_categorizer_outcomes,
                                        project_daemon_event(&mut active_work, &envelope),
                                    ) {
                                        on_update(DaemonPumpUpdate::Viz {
                                            event: viz,
                                            daemon_seq: seq_opt,
                                        })
                                        .await;
                                    }
                                    on_update(DaemonPumpUpdate::MessageProcessingFailed {
                                        message_ids: message_ids.clone(),
                                        destination: destination.clone(),
                                        stage: stage.as_str().to_string(),
                                        error: error.clone(),
                                        actionable_hint: if actionable_hint.trim().is_empty() {
                                            None
                                        } else {
                                            Some(actionable_hint.clone())
                                        },
                                        retryable: *retryable,
                                    })
                                    .await;
                                }
                                DaemonEvent::MessageProcessingRetrying {
                                    message_id,
                                    destination,
                                    ..
                                } => {
                                    if envelope.event.is_durable() && envelope.cursor.seq > cursor.seq {
                                        cursor = envelope.cursor;
                                        latest_pump_seq.fetch_max(
                                            envelope.cursor.seq,
                                            std::sync::atomic::Ordering::SeqCst,
                                        );
                                    }
                                    on_update(DaemonPumpUpdate::MessageProcessingRetrying {
                                        message_ids: vec![message_id.clone()],
                                        destination: destination.clone(),
                                    })
                                    .await;
                                }
                                DaemonEvent::ComposableContextChanged { .. } => {
                                    if envelope.event.is_durable() && envelope.cursor.seq > cursor.seq {
                                        cursor = envelope.cursor;
                                        latest_pump_seq.fetch_max(
                                            envelope.cursor.seq,
                                            std::sync::atomic::Ordering::SeqCst,
                                        );
                                    }
                                    for viz in project_daemon_event(&mut active_work, &envelope) {
                                        on_update(DaemonPumpUpdate::Viz {
                                            event: viz,
                                            daemon_seq: seq_opt,
                                        })
                                        .await;
                                    }
                                    on_update(DaemonPumpUpdate::ContextsChanged).await;
                                }
                                DaemonEvent::GlobalGoalUpdated { .. }
                                | DaemonEvent::GlobalGoalDeleted { .. }
                                | DaemonEvent::GoalDirectorConfigUpdated { .. }
                                | DaemonEvent::GoalDispatchUpdated { .. }
                                | DaemonEvent::QuotaDrainUpdated { .. }
                                | DaemonEvent::QuotaDrainDeleted { .. }
                                | DaemonEvent::GoalDirectorRunStatus { .. } => {
                                    if envelope.event.is_durable() && envelope.cursor.seq > cursor.seq {
                                        cursor = envelope.cursor;
                                        latest_pump_seq.fetch_max(
                                            envelope.cursor.seq,
                                            std::sync::atomic::Ordering::SeqCst,
                                        );
                                    }
                                    for viz in project_daemon_event(&mut active_work, &envelope) {
                                        on_update(DaemonPumpUpdate::Viz {
                                            event: viz,
                                            daemon_seq: seq_opt,
                                        })
                                        .await;
                                    }
                                    on_update(DaemonPumpUpdate::GoalsChanged).await;
                                }
                                DaemonEvent::ExecutionSpanRecorded { .. }
                                | DaemonEvent::ExecutionCheckpointUpdated { .. }
                                | DaemonEvent::InterventionUpdated { .. }
                                | DaemonEvent::PlacementDecisionRecorded { .. }
                                | DaemonEvent::InboxEntryDismissed { .. }
                                | DaemonEvent::InboxCurationUpdated { .. }
                                | DaemonEvent::InboxStewardConfigUpdated { .. }
                                | DaemonEvent::PendingReplyResolved { .. }
                                | DaemonEvent::QuestionPromptUpdated { .. }
                                | DaemonEvent::WorkReviewChanged { .. } => {
                                    if envelope.event.is_durable() && envelope.cursor.seq > cursor.seq {
                                        cursor = envelope.cursor;
                                        latest_pump_seq.fetch_max(
                                            envelope.cursor.seq,
                                            std::sync::atomic::Ordering::SeqCst,
                                        );
                                    }
                                    for viz in dedup_categorizer_outcomes(
                                        &mut seen_categorizer_outcomes,
                                        project_daemon_event(&mut active_work, &envelope),
                                    ) {
                                        on_update(DaemonPumpUpdate::Viz {
                                            event: viz,
                                            daemon_seq: seq_opt,
                                        })
                                        .await;
                                    }
                                    on_update(DaemonPumpUpdate::WorkbenchChanged).await;
                                }
                                DaemonEvent::BuildingModelsUpdated { models } => {
                                    on_update(DaemonPumpUpdate::BuildingModelsChanged {
                                        models: models.clone(),
                                    })
                                    .await;
                                }
                                DaemonEvent::GlobalPauseChanged { state } => {
                                    if envelope.event.is_durable() && envelope.cursor.seq > cursor.seq {
                                        cursor = envelope.cursor;
                                        latest_pump_seq.fetch_max(
                                            envelope.cursor.seq,
                                            std::sync::atomic::Ordering::SeqCst,
                                        );
                                    }
                                    on_update(DaemonPumpUpdate::GlobalPauseChanged {
                                        state: state.clone(),
                                    })
                                    .await;
                                }
                                DaemonEvent::OpsCodeStarted {
                                    exec_id,
                                    target_node_id,
                                    target_node_label,
                                    language,
                                    caller,
                                    code_preview,
                                    code,
                                    cwd,
                                } => {
                                    if envelope.event.is_durable() && envelope.cursor.seq > cursor.seq {
                                        cursor = envelope.cursor;
                                        latest_pump_seq.fetch_max(
                                            envelope.cursor.seq,
                                            std::sync::atomic::Ordering::SeqCst,
                                        );
                                    }
                                    on_update(DaemonPumpUpdate::OpsCode(
                                        OpsCodeStreamEventDto::Started {
                                            exec_id: exec_id.clone(),
                                            node_id: target_node_id.to_string(),
                                            node_label: target_node_label.clone(),
                                            language: language.as_str().to_string(),
                                            caller: caller.clone(),
                                            code_preview: code_preview.clone(),
                                            code: code.clone(),
                                            cwd: cwd.clone(),
                                            timestamp_ms: envelope.timestamp.timestamp_millis(),
                                        },
                                    ))
                                    .await;
                                }
                                DaemonEvent::OpsCodeChunk {
                                    exec_id,
                                    target_node_id,
                                    target_node_label,
                                    stream,
                                    seq,
                                    data,
                                } => {
                                    on_update(DaemonPumpUpdate::OpsCode(
                                        OpsCodeStreamEventDto::Chunk {
                                            exec_id: exec_id.clone(),
                                            node_id: target_node_id.to_string(),
                                            node_label: target_node_label.clone(),
                                            stream: stream.as_str().to_string(),
                                            seq: *seq,
                                            data: data.clone(),
                                        },
                                    ))
                                    .await;
                                }
                                DaemonEvent::OpsCodeFinished {
                                    exec_id,
                                    target_node_id,
                                    target_node_label,
                                    language,
                                    ok,
                                    exit_code,
                                    timed_out,
                                    cancelled,
                                    truncated,
                                    duration_ms,
                                    output_excerpt,
                                    error,
                                } => {
                                    if envelope.event.is_durable() && envelope.cursor.seq > cursor.seq {
                                        cursor = envelope.cursor;
                                        latest_pump_seq.fetch_max(
                                            envelope.cursor.seq,
                                            std::sync::atomic::Ordering::SeqCst,
                                        );
                                    }
                                    on_update(DaemonPumpUpdate::OpsCode(
                                        OpsCodeStreamEventDto::Finished {
                                            exec_id: exec_id.clone(),
                                            node_id: target_node_id.to_string(),
                                            node_label: target_node_label.clone(),
                                            language: language.as_str().to_string(),
                                            ok: *ok,
                                            exit_code: *exit_code,
                                            timed_out: *timed_out,
                                            cancelled: *cancelled,
                                            truncated: *truncated,
                                            duration_ms: *duration_ms,
                                            output_excerpt: output_excerpt.clone(),
                                            error: error.clone(),
                                            timestamp_ms: envelope.timestamp.timestamp_millis(),
                                        },
                                    ))
                                    .await;
                                }
                                DaemonEvent::BrowserHandoffUpdated { session } => {
                                    if envelope.event.is_durable() && envelope.cursor.seq > cursor.seq {
                                        cursor = envelope.cursor;
                                        latest_pump_seq.fetch_max(
                                            envelope.cursor.seq,
                                            std::sync::atomic::Ordering::SeqCst,
                                        );
                                    }
                                    // Live browser handoffs live strictly in daemon memory and do
                                    // not survive daemon restarts. Ignore historical replay items
                                    // and hydrate authoritatively via `ListBrowserHandoffs` on
                                    // `ReplayComplete` / `StateReloaded`.
                                    if replay_complete {
                                        on_update(DaemonPumpUpdate::BrowserHandoff(session.clone()))
                                            .await;
                                    }
                                }
                                DaemonEvent::WorkspaceReplicated { .. } => {
                                    if envelope.event.is_durable() && envelope.cursor.seq > cursor.seq {
                                        cursor = envelope.cursor;
                                        latest_pump_seq.fetch_max(
                                            envelope.cursor.seq,
                                            std::sync::atomic::Ordering::SeqCst,
                                        );
                                    }
                                    for viz in project_daemon_event(&mut active_work, &envelope) {
                                        on_update(DaemonPumpUpdate::Viz {
                                            event: viz,
                                            daemon_seq: seq_opt,
                                        })
                                        .await;
                                    }
                                    on_update(DaemonPumpUpdate::ClusterChanged).await;
                                }
                                _ => {
                                    if envelope.event.is_durable() && envelope.cursor.seq > cursor.seq {
                                        cursor = envelope.cursor;
                                        latest_pump_seq.fetch_max(
                                            envelope.cursor.seq,
                                            std::sync::atomic::Ordering::SeqCst,
                                        );
                                    }
                                    for viz in dedup_categorizer_outcomes(
                                        &mut seen_categorizer_outcomes,
                                        project_daemon_event(&mut active_work, &envelope),
                                    ) {
                                        on_update(DaemonPumpUpdate::Viz {
                                            event: viz,
                                            daemon_seq: seq_opt,
                                        })
                                        .await;
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            if !immediate_reconnect {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use anvil_protocol::{ExecutionSpanDto, NodeId};
    use chrono::Utc;

    fn wrap_event(seq: u64, event: DaemonEvent) -> DaemonEventEnvelope {
        DaemonEventEnvelope {
            cursor: EventCursor::new(1, seq),
            timestamp: Utc::now(),
            origin_node: NodeId::new("node-leader"),
            topic: event.topic(),
            destination: event.destination().map(ToString::to_string),
            event,
        }
    }

    #[test]
    fn active_human_trier_progress_recovers_missing_activation_once() {
        let mut active = HashSet::new();
        let mut scene = anvil_iso::IsoSceneEngine::new();
        let change = |status: &str| {
            wrap_event(
                42,
                DaemonEvent::WorkItemChanged {
                    project_id: "demo".into(),
                    work_item_id: "wi-72".into(),
                    title: "Verify drawers".into(),
                    status: status.into(),
                    priority: 4,
                    summary: "dispatched to human_trier".into(),
                    stack_revision: 2,
                    prompt: None,
                    agent_name: "human_trier".into(),
                    origin: "user".into(),
                    work_item_json: Some(serde_json::json!({"status": status})),
                },
            )
        };
        for status in ["queued", "active", "active"] {
            for event in project_daemon_event(&mut active, &change(status)) {
                scene.apply(event);
            }
        }
        let state = scene.inspect_state_at_cursor(4, 4);
        assert_eq!(state.projects[0].active_count, 1);
        assert_eq!(state.projects[0].queued_count, 0);
        assert!(matches!(
            project_daemon_event(&mut active, &change("active")).as_slice(),
            [VizEvent::WorkProgressUpdated { .. }]
        ));
    }

    fn make_belt_span(burst_id: &str, status: &str, output_text: &str) -> ExecutionSpanDto {
        ExecutionSpanDto {
            span_id: format!("cat-{burst_id}"),
            building_id: "belt".to_string(),
            building_label: "Cutter & Categorizer AI".to_string(),
            kind: "categorizer".to_string(),
            project_id: None,
            work_item_id: None,
            burst_id: Some(burst_id.to_string()),
            source_message_ids: vec!["msg-1".to_string()],
            status: status.to_string(),
            input_text: "hello".to_string(),
            output_text: output_text.to_string(),
            actual_prompt: String::new(),
            supplied_context: String::new(),
            context_report: None,
            model: "gpt-6.3-astra".to_string(),
            requested_model: None,
            harness: None,
            input_tokens: 7204,
            output_tokens: 929,
            cached_input_tokens: 0,
            uncached_input_tokens: 7204,
            latency: None,
            reasoning_summary: None,
            tool_calls: Vec::new(),
            started_at: Utc::now(),
            finished_at: Some(Utc::now()),
            duration_ms: 450,
            failure_detail: (status == "failed").then(|| "rate limited".to_string()),
            db_changes: Vec::new(),
        }
    }

    #[test]
    fn maps_durable_categorizer_spans_and_deduplicates_outcomes() {
        let span_env = wrap_event(
            4517,
            DaemonEvent::ExecutionSpanRecorded {
                span: make_belt_span(
                    "burst-abc",
                    "completed",
                    "1. [NewWork -> Project { label: \"world-economy\" }] First clause — line 1\ncontinued directive\n2. [Steer -> Project { label: \"world-economy\" }] Second clause — go",
                ),
            },
        );
        let mapped = map_daemon_event_to_viz(&span_env);
        assert_eq!(mapped.len(), 1);
        match &mapped[0] {
            VizEvent::BurstCategorized {
                burst_id,
                model,
                clause_count,
                input_tokens,
                output_tokens,
            } => {
                assert_eq!(burst_id, "burst-abc");
                assert_eq!(model, "gpt-6.3-astra");
                assert_eq!(*clause_count, 2);
                assert_eq!(*input_tokens, 7204);
                assert_eq!(*output_tokens, 929);
            }
            other => panic!("expected BurstCategorized, got {other:?}"),
        }

        // Deduplication suppresses redundant BurstCategorized (e.g. live VizTelemetry right after span).
        let mut seen = HashSet::new();
        let first = dedup_categorizer_outcomes(&mut seen, mapped.clone());
        let second = dedup_categorizer_outcomes(&mut seen, mapped);
        assert_eq!(first.len(), 1);
        assert!(second.is_empty());

        // Failed categorizer span and Categorization MessageProcessingFailed deduplicate cleanly.
        let failed_span_env = wrap_event(
            4600,
            DaemonEvent::ExecutionSpanRecorded {
                span: make_belt_span("burst-err", "failed", ""),
            },
        );
        let failed_msg_env = wrap_event(
            4601,
            DaemonEvent::MessageProcessingFailed {
                message_ids: vec!["msg-2".into()],
                burst_id: Some("burst-err".into()),
                destination: "local_chat".into(),
                stage: ChatProcessingStage::Categorization,
                error: "rate limited".into(),
                actionable_hint: String::new(),
                retryable: true,
                failed_at: Utc::now(),
            },
        );
        let f1 = dedup_categorizer_outcomes(&mut seen, map_daemon_event_to_viz(&failed_span_env));
        let f2 = dedup_categorizer_outcomes(&mut seen, map_daemon_event_to_viz(&failed_msg_env));
        assert!(matches!(
            f1.as_slice(),
            [VizEvent::CategorizationFailed { burst_id, .. }] if burst_id == "burst-err"
        ));
        assert!(f2.is_empty());

        // Non-categorizer execution spans must not emit BurstCategorized.
        let mut pm_span = make_belt_span("burst-pm", "completed", "1. [Steer -> Project] ok");
        pm_span.building_id = "project:world-economy".to_string();
        pm_span.kind = "project_pm".to_string();
        let pm_env = wrap_event(4602, DaemonEvent::ExecutionSpanRecorded { span: pm_span });
        assert!(map_daemon_event_to_viz(&pm_env).is_empty());
    }

    #[test]
    fn maps_bypasses_burst_crate_on_user_message_accepted() {
        let env = wrap_event(
            1347,
            DaemonEvent::UserMessageAccepted {
                message_id: "msg-44".into(),
                history_seq: 44,
                sender: "user".into(),
                destination: "local_chat".into(),
                content: "Approve PATH change".into(),
                idempotency_key: None,
                source_surface: None,
                bypasses_burst_crate: true,
                reply_context: None,
            },
        );
        let mapped = map_daemon_event_to_viz(&env);
        assert!(matches!(
            mapped.as_slice(),
            [VizEvent::MessageStored {
                seq: 44,
                bypasses_burst_crate: true,
                reply_context: None,
                ..
            }]
        ));

        let env_with_reply = wrap_event(
            1348,
            DaemonEvent::UserMessageAccepted {
                message_id: "msg-45".into(),
                history_seq: 45,
                sender: "user".into(),
                destination: "local_chat".into(),
                content: "Staging".into(),
                idempotency_key: None,
                source_surface: Some(anvil_protocol::ClientSurface::Desktop),
                bypasses_burst_crate: false,
                reply_context: Some(anvil_protocol::ReplyContextDto {
                    reply_to_message_id: Some("msg-40".into()),
                    prompt_id: Some("qprompt-abc".into()),
                    project_id: Some("hazy-trade".into()),
                    question_title: Some("Deploy Target".into()),
                    question_preview: Some("Staging or prod?".into()),
                }),
            },
        );
        let mapped_reply = map_daemon_event_to_viz(&env_with_reply);
        assert!(matches!(
            mapped_reply.as_slice(),
            [VizEvent::MessageStored {
                seq: 45,
                reply_context: Some(anvil_iso::ReplyContextViz {
                    project_id: Some(pid),
                    question_title: Some(title),
                    ..
                }),
                ..
            }] if pid == "hazy-trade" && title == "Deploy Target"
        ));
    }
}
