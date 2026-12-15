//! Canonical event-stream compaction for Anvil Iso Studio Event Archives.
//!
//! Compacts an arbitrarily long slice of historical [`VizEvent`]s (tens of thousands of tool
//! micro-events, thread ticks, and token heartbeats) into a minimal, causally consistent baseline
//! of state-bearing events that reconstructs the exact live factory floor in [`IsoSceneEngine`]
//! while keeping refresh payloads tiny.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::events::{ChatWidgetViz, VizEvent};

/// Tuning knobs for [`compact_viz_events_baseline`].
#[derive(Debug, Clone, Copy)]
pub struct BaselineCompactOptions {
    /// Maximum recent chat messages retained per chat destination (`"local_chat"`, `"chat:<id>"`)
    /// so Studio Chat stays readable immediately after archiving. Defaults to `60`.
    pub max_chat_messages_per_destination: usize,
    /// Maximum recent terminal (`completed` / `cancelled` / `failed`) work items retained per
    /// project (matches `IsoSceneEngine::recent_terminal`). Defaults to `4`.
    pub max_recent_terminal_per_project: usize,
}

impl Default for BaselineCompactOptions {
    fn default() -> Self {
        Self {
            max_chat_messages_per_destination: 60,
            max_recent_terminal_per_project: 4,
        }
    }
}

fn norm_key(raw: &str) -> String {
    let t = raw.trim().to_ascii_lowercase();
    if t.is_empty() {
        "local".to_string()
    } else {
        t
    }
}

fn norm_harness(raw: &str) -> String {
    let t = raw.trim().to_ascii_lowercase();
    if t.is_empty() {
        "builder".to_string()
    } else {
        t
    }
}

#[derive(Debug, Clone)]
struct CompactWorkState {
    project_id: String,
    work_id: String,
    title: String,
    priority: i32,
    agent_name: String,
    /// `"queued"`, `"active"`, `"completed"`, `"cancelled"`, or `"failed"`.
    status: String,
    progress_note: Option<String>,
    steering_notes: Vec<String>,
    terminal_summary: String,
    last_idx: usize,
}

#[derive(Debug, Clone)]
struct IndexedEvent {
    idx: usize,
    event: VizEvent,
}

/// Compact a chronological prefix of [`VizEvent`]s into a minimal baseline vector that restores
/// all live projects (in original slot order), workspaces/replicas, FS trees, git worktrees,
/// active/queued/recent-terminal work items, KB documents, latest builder/lease states,
/// Agent Hall profiles, schedules, global goals, composable contexts, pending question prompts,
/// and recent chat turns — while dropping transient micro-event churn (`BuilderToolActivity`,
/// `BurstWindowTick`, intermediate thread/token ticks, etc.).
pub fn compact_viz_events_baseline(
    events: &[VizEvent],
    opts: &BaselineCompactOptions,
) -> Vec<VizEvent> {
    if events.is_empty() {
        return Vec::new();
    }

    // 1. Preserve exact project discovery order so floor slot anchors never shift on archive!
    let mut project_order: Vec<String> = Vec::new();
    let mut seen_projects: HashSet<String> = HashSet::new();
    let mut register_project_id = |pid: &str| {
        let trimmed = pid.trim();
        if !trimmed.is_empty() && seen_projects.insert(trimmed.to_string()) {
            project_order.push(trimmed.to_string());
        }
    };

    // Project metadata & summaries
    let mut project_upserts: HashMap<String, (String, String, String)> = HashMap::new();
    // Latest ProjectPropertiesUpdated per (project_id, normalized_worker_id), retaining last index
    let mut project_props: HashMap<(String, String), IndexedEvent> = HashMap::new();
    // Work item state machine per (project_id, work_id)
    let mut work_items: HashMap<(String, String), CompactWorkState> = HashMap::new();
    // Latest KB doc per (project_id, slug)
    let mut kb_docs: BTreeMap<(String, String), VizEvent> = BTreeMap::new();
    // Latest managed BuilderThreadUpdated per (project_id, normalized_harness)
    let mut managed_threads: HashMap<(String, String), IndexedEvent> = HashMap::new();
    // External builder threads per (project_id, thread_id)
    let mut external_threads: HashMap<(String, String), IndexedEvent> = HashMap::new();
    // Latest LeaseUpdated per (project_id, normalized_harness)
    let mut leases: HashMap<(String, String), IndexedEvent> = HashMap::new();
    // Latest BuilderReasoningUpdated per (project_id, normalized_harness)
    let mut reasonings: HashMap<(String, String), IndexedEvent> = HashMap::new();
    // Latest AgentProfileChanged per (project_id, profile_id) -> None if deleted
    let mut agent_profiles: BTreeMap<(String, String), Option<VizEvent>> = BTreeMap::new();
    // Latest SpecialistAgentUpdated per (project_id, profile_id)
    let mut specialists: BTreeMap<(String, String), VizEvent> = BTreeMap::new();
    // Latest ScheduledTaskChanged per task_id -> None if deleted
    let mut scheduled_tasks: BTreeMap<String, Option<VizEvent>> = BTreeMap::new();
    // Latest ComposableContextUpdated per context_id -> None if deleted
    let mut contexts: BTreeMap<String, Option<VizEvent>> = BTreeMap::new();
    // Latest PmInboxUpdated per project_id
    let mut pm_inboxes: BTreeMap<String, VizEvent> = BTreeMap::new();
    // Running ReadOnlyPmConsultUpdated per consult_id
    let mut running_consults: BTreeMap<String, VizEvent> = BTreeMap::new();
    // Latest WorkspaceTreeSnapshot per (project_id, worker_key, workspace_path)
    let mut fs_trees: HashMap<(String, String, String), IndexedEvent> = HashMap::new();
    // Latest WorkspaceWorktreesSnapshot per (project_id, worker_key)
    let mut worktrees: HashMap<(String, String), IndexedEvent> = HashMap::new();
    // Latest WorkspaceReplicated per (project_id, target_worker_key)
    let mut replications: HashMap<(String, String), IndexedEvent> = HashMap::new();
    // Goal Director state
    let mut latest_goal_policy: Option<VizEvent> = None;
    let mut goal_statuses: BTreeMap<String, Option<VizEvent>> = BTreeMap::new();
    let mut goal_dispatches: BTreeMap<String, IndexedEvent> = BTreeMap::new();
    // Latest QuestionPromptUpdated per prompt_id
    let mut question_prompts: BTreeMap<String, IndexedEvent> = BTreeMap::new();
    // Chat turns & burst flush tracking
    let mut chat_events_by_dest: BTreeMap<String, Vec<IndexedEvent>> = BTreeMap::new();
    let mut flushed_seqs: HashSet<u64> = HashSet::new();
    let mut max_flushed_seq: u64 = 0;

    for (idx, ev) in events.iter().enumerate() {
        match ev {
            VizEvent::ProjectUpserted {
                project_id,
                name,
                summary,
                default_agent,
            } => {
                register_project_id(project_id);
                project_upserts.insert(
                    project_id.clone(),
                    (name.clone(), summary.clone(), default_agent.clone()),
                );
            }
            VizEvent::ProjectSummaryUpdated {
                project_id,
                summary,
            } => {
                register_project_id(project_id);
                project_upserts
                    .entry(project_id.clone())
                    .and_modify(|entry| entry.1 = summary.clone())
                    .or_insert_with(|| (project_id.clone(), summary.clone(), "codex".to_string()));
            }
            VizEvent::ProjectPropertiesUpdated {
                project_id,
                worker_id,
                ..
            } => {
                register_project_id(project_id);
                project_props.insert(
                    (project_id.clone(), norm_key(worker_id)),
                    IndexedEvent {
                        idx,
                        event: ev.clone(),
                    },
                );
            }
            VizEvent::WorkQueued {
                project_id,
                work_id,
                title,
                priority,
                agent_name,
            } => {
                register_project_id(project_id);
                work_items.insert(
                    (project_id.clone(), work_id.clone()),
                    CompactWorkState {
                        project_id: project_id.clone(),
                        work_id: work_id.clone(),
                        title: title.clone(),
                        priority: *priority,
                        agent_name: agent_name.clone(),
                        status: "queued".to_string(),
                        progress_note: None,
                        steering_notes: Vec::new(),
                        terminal_summary: String::new(),
                        last_idx: idx,
                    },
                );
            }
            VizEvent::WorkActivated {
                project_id,
                work_id,
                title,
                agent_name,
            } => {
                register_project_id(project_id);
                let entry = work_items
                    .entry((project_id.clone(), work_id.clone()))
                    .or_insert_with(|| CompactWorkState {
                        project_id: project_id.clone(),
                        work_id: work_id.clone(),
                        title: title.clone(),
                        priority: 0,
                        agent_name: agent_name.clone(),
                        status: "active".to_string(),
                        progress_note: None,
                        steering_notes: Vec::new(),
                        terminal_summary: String::new(),
                        last_idx: idx,
                    });
                entry.status = "active".to_string();
                entry.title = title.clone();
                entry.agent_name = agent_name.clone();
                entry.last_idx = idx;
            }
            VizEvent::WorkProgressUpdated {
                project_id,
                work_id,
                progress,
            } => {
                register_project_id(project_id);
                if let Some(entry) = work_items.get_mut(&(project_id.clone(), work_id.clone())) {
                    entry.progress_note = Some(progress.clone());
                }
            }
            VizEvent::WorkSteered {
                project_id,
                work_id,
                directive,
            } => {
                register_project_id(project_id);
                if let Some(entry) = work_items.get_mut(&(project_id.clone(), work_id.clone())) {
                    entry.steering_notes.push(directive.clone());
                    if entry.steering_notes.len() > 4 {
                        let excess = entry.steering_notes.len() - 4;
                        entry.steering_notes.drain(0..excess);
                    }
                }
            }
            VizEvent::WorkAmended {
                project_id,
                work_id,
                title,
                priority,
            } => {
                register_project_id(project_id);
                if let Some(entry) = work_items.get_mut(&(project_id.clone(), work_id.clone())) {
                    entry.title = title.clone();
                    if let Some(p) = priority {
                        entry.priority = *p;
                    }
                }
            }
            VizEvent::WorkCompleted {
                project_id,
                work_id,
                title,
                result_summary,
            } => {
                register_project_id(project_id);
                let entry = work_items
                    .entry((project_id.clone(), work_id.clone()))
                    .or_insert_with(|| CompactWorkState {
                        project_id: project_id.clone(),
                        work_id: work_id.clone(),
                        title: title.clone(),
                        priority: 0,
                        agent_name: "default".to_string(),
                        status: "completed".to_string(),
                        progress_note: None,
                        steering_notes: Vec::new(),
                        terminal_summary: result_summary.clone(),
                        last_idx: idx,
                    });
                entry.status = "completed".to_string();
                if !title.trim().is_empty() {
                    entry.title = title.clone();
                }
                entry.terminal_summary = result_summary.clone();
                entry.last_idx = idx;
            }
            VizEvent::WorkCancelled {
                project_id,
                work_id,
                title,
                reason,
            } => {
                register_project_id(project_id);
                let entry = work_items
                    .entry((project_id.clone(), work_id.clone()))
                    .or_insert_with(|| CompactWorkState {
                        project_id: project_id.clone(),
                        work_id: work_id.clone(),
                        title: title.clone(),
                        priority: 0,
                        agent_name: "default".to_string(),
                        status: "cancelled".to_string(),
                        progress_note: None,
                        steering_notes: Vec::new(),
                        terminal_summary: reason.clone(),
                        last_idx: idx,
                    });
                entry.status = "cancelled".to_string();
                if !title.trim().is_empty() {
                    entry.title = title.clone();
                }
                entry.terminal_summary = reason.clone();
                entry.last_idx = idx;
            }
            VizEvent::WorkFailed {
                project_id,
                work_id,
                title,
                error,
            } => {
                register_project_id(project_id);
                let entry = work_items
                    .entry((project_id.clone(), work_id.clone()))
                    .or_insert_with(|| CompactWorkState {
                        project_id: project_id.clone(),
                        work_id: work_id.clone(),
                        title: title.clone(),
                        priority: 0,
                        agent_name: "default".to_string(),
                        status: "failed".to_string(),
                        progress_note: None,
                        steering_notes: Vec::new(),
                        terminal_summary: error.clone(),
                        last_idx: idx,
                    });
                entry.status = "failed".to_string();
                if !title.trim().is_empty() {
                    entry.title = title.clone();
                }
                entry.terminal_summary = error.clone();
                entry.last_idx = idx;
            }
            VizEvent::KbUpdated {
                project_id, slug, ..
            } => {
                register_project_id(project_id);
                kb_docs.insert((project_id.clone(), slug.clone()), ev.clone());
            }
            VizEvent::BuilderThreadUpdated {
                project_id,
                thread_id,
                harness,
                ownership,
                ..
            } => {
                register_project_id(project_id);
                if ownership == "external" {
                    external_threads.insert(
                        (project_id.clone(), thread_id.clone()),
                        IndexedEvent {
                            idx,
                            event: ev.clone(),
                        },
                    );
                } else {
                    managed_threads.insert(
                        (project_id.clone(), norm_harness(harness)),
                        IndexedEvent {
                            idx,
                            event: ev.clone(),
                        },
                    );
                }
            }
            VizEvent::LeaseUpdated {
                project_id,
                harness,
                ..
            } => {
                register_project_id(project_id);
                leases.insert(
                    (project_id.clone(), norm_harness(harness)),
                    IndexedEvent {
                        idx,
                        event: ev.clone(),
                    },
                );
            }
            VizEvent::BuilderReasoningUpdated {
                project_id,
                harness,
                ..
            } => {
                register_project_id(project_id);
                reasonings.insert(
                    (project_id.clone(), norm_harness(harness)),
                    IndexedEvent {
                        idx,
                        event: ev.clone(),
                    },
                );
            }
            VizEvent::AgentProfileChanged {
                project_id,
                profile_id,
                action,
                ..
            } => {
                if project_id != "*" && !project_id.trim().is_empty() {
                    register_project_id(project_id);
                }
                let key = (project_id.clone(), profile_id.clone());
                if action == "deleted" {
                    agent_profiles.insert(key, None);
                } else {
                    agent_profiles.insert(key, Some(ev.clone()));
                }
            }
            VizEvent::SpecialistAgentUpdated {
                project_id,
                profile_id,
                ..
            } => {
                if project_id != "*" && !project_id.trim().is_empty() {
                    register_project_id(project_id);
                }
                let mut clean = ev.clone();
                if let VizEvent::SpecialistAgentUpdated {
                    input_tokens,
                    output_tokens,
                    ..
                } = &mut clean
                {
                    *input_tokens = 0;
                    *output_tokens = 0;
                }
                specialists.insert((project_id.clone(), profile_id.clone()), clean);
            }
            VizEvent::ScheduledTaskChanged {
                task_id, action, ..
            } => {
                if action == "deleted" {
                    scheduled_tasks.insert(task_id.clone(), None);
                } else {
                    scheduled_tasks.insert(task_id.clone(), Some(ev.clone()));
                }
            }
            VizEvent::ComposableContextUpdated {
                context_id, action, ..
            } => {
                if action == "deleted" {
                    contexts.insert(context_id.clone(), None);
                } else {
                    contexts.insert(context_id.clone(), Some(ev.clone()));
                }
            }
            VizEvent::PmInboxUpdated {
                project_id,
                active,
                queued,
            } => {
                register_project_id(project_id);
                if active.is_some() || !queued.is_empty() {
                    pm_inboxes.insert(project_id.clone(), ev.clone());
                } else {
                    pm_inboxes.remove(project_id);
                }
            }
            VizEvent::ReadOnlyPmConsultUpdated {
                consult_id,
                project_id,
                status,
                ..
            } => {
                register_project_id(project_id);
                if status == "running" {
                    let mut clean = ev.clone();
                    if let VizEvent::ReadOnlyPmConsultUpdated {
                        input_tokens,
                        output_tokens,
                        ..
                    } = &mut clean
                    {
                        *input_tokens = 0;
                        *output_tokens = 0;
                    }
                    running_consults.insert(consult_id.clone(), clean);
                } else {
                    running_consults.remove(consult_id);
                }
            }
            VizEvent::WorkspaceTreeSnapshot {
                project_id,
                worker_id,
                workspace_path,
                ..
            } => {
                register_project_id(project_id);
                let wkey = worker_id.as_deref().map(norm_key).unwrap_or_else(|| "local".to_string());
                fs_trees.insert(
                    (project_id.clone(), wkey, workspace_path.trim().to_string()),
                    IndexedEvent {
                        idx,
                        event: ev.clone(),
                    },
                );
            }
            VizEvent::WorkspaceWorktreesSnapshot {
                project_id,
                worker_id,
                ..
            } => {
                register_project_id(project_id);
                let wkey = worker_id.as_deref().map(norm_key).unwrap_or_else(|| "local".to_string());
                worktrees.insert(
                    (project_id.clone(), wkey),
                    IndexedEvent {
                        idx,
                        event: ev.clone(),
                    },
                );
            }
            VizEvent::WorkspaceReplicated {
                project_id,
                target_worker_id,
                ..
            } => {
                register_project_id(project_id);
                replications.insert(
                    (project_id.clone(), norm_key(target_worker_id)),
                    IndexedEvent {
                        idx,
                        event: ev.clone(),
                    },
                );
            }
            VizEvent::GoalDirectorStatus {
                enabled,
                goal_id,
                goal_status,
                dispatch_id,
                dispatch_status,
                status,
                ..
            } => {
                let mut clean = ev.clone();
                if let VizEvent::GoalDirectorStatus {
                    input_tokens,
                    output_tokens,
                    ..
                } = &mut clean
                {
                    *input_tokens = 0;
                    *output_tokens = 0;
                }
                if enabled.is_some() || status == "policy_updated" {
                    latest_goal_policy = Some(clean.clone());
                }
                if let Some(gid) = goal_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    if goal_status.as_deref() == Some("deleted") || status == "goal_deleted" {
                        goal_statuses.insert(gid.to_string(), None);
                    } else {
                        goal_statuses.insert(gid.to_string(), Some(clean.clone()));
                    }
                }
                if let Some(did) = dispatch_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    let st = dispatch_status
                        .as_deref()
                        .unwrap_or(status.as_str())
                        .to_ascii_lowercase();
                    if matches!(st.as_str(), "completed" | "vetoed" | "expired" | "failed" | "cancelled") {
                        goal_dispatches.remove(did);
                    } else {
                        goal_dispatches.insert(
                            did.to_string(),
                            IndexedEvent { idx, event: clean },
                        );
                    }
                }
            }
            VizEvent::QuestionPromptUpdated { prompt, .. } => {
                question_prompts.insert(
                    prompt.prompt_id.clone(),
                    IndexedEvent {
                        idx,
                        event: ev.clone(),
                    },
                );
            }
            VizEvent::BurstFlushed {
                first_seq,
                last_seq,
                message_seqs,
                ..
            } => {
                max_flushed_seq = max_flushed_seq.max(*last_seq);
                for s in message_seqs {
                    flushed_seqs.insert(*s);
                    max_flushed_seq = max_flushed_seq.max(*s);
                }
                if *first_seq > 0 && *last_seq >= *first_seq && (*last_seq - *first_seq) <= 512 {
                    for s in *first_seq..=*last_seq {
                        flushed_seqs.insert(s);
                    }
                }
            }
            VizEvent::MessageStored { destination, .. } => {
                let dest = destination
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("local_chat")
                    .to_string();
                chat_events_by_dest.entry(dest).or_default().push(IndexedEvent {
                    idx,
                    event: ev.clone(),
                });
            }
            VizEvent::OutboundDelivered { destination, .. } => {
                let dest = destination
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("local_chat")
                    .to_string();
                let mut clean = ev.clone();
                if let VizEvent::OutboundDelivered {
                    input_tokens,
                    output_tokens,
                    ..
                } = &mut clean
                {
                    *input_tokens = 0;
                    *output_tokens = 0;
                }
                chat_events_by_dest.entry(dest).or_default().push(IndexedEvent {
                    idx,
                    event: clean,
                });
            }
            VizEvent::AssistantReplied { .. } | VizEvent::HistoryMessageSeeded { .. } => {
                chat_events_by_dest
                    .entry("local_chat".to_string())
                    .or_default()
                    .push(IndexedEvent {
                        idx,
                        event: ev.clone(),
                    });
            }
            // Drop transient / high-frequency micro-events:
            VizEvent::BurstWindowTick { .. }
            | VizEvent::CategorizationStarted { .. }
            | VizEvent::BurstCategorized { .. }
            | VizEvent::CategorizationFailed { .. }
            | VizEvent::ClauseRouted { .. }
            | VizEvent::ResponderStarted { .. }
            | VizEvent::ResponderCompleted { .. }
            | VizEvent::ResponderFailed { .. }
            | VizEvent::ProjectToolCallStarted { .. }
            | VizEvent::ProjectToolCallCompleted { .. }
            | VizEvent::FactoryCapabilityStarted { .. }
            | VizEvent::FactoryCapabilityCompleted { .. }
            | VizEvent::OutboundQueued { .. }
            | VizEvent::OutboundComposeStarted { .. }
            | VizEvent::OutboundComposeCompleted { .. }
            | VizEvent::OutboundComposeFailed { .. }
            | VizEvent::BuilderToolActivity { .. }
            | VizEvent::FeederDispatched { .. }
            | VizEvent::BuilderCheckpointReceived { .. }
            | VizEvent::ProjectSignalEmitted { .. }
            | VizEvent::SchedulerPingedAgent { .. }
            | VizEvent::WorkspaceFileEdited { .. }
            | VizEvent::LlmUsageRecorded { .. }
            | VizEvent::BuilderTokenUsage { .. }
            | VizEvent::PlacementDecisionRecorded { .. } => {}
        }
    }

    let mut out: Vec<VizEvent> = Vec::new();

    // 2. Projects in original discovery order + per-node properties (primary emitted last)
    for pid in &project_order {
        let (name, summary, default_agent) = project_upserts
            .get(pid)
            .cloned()
            .unwrap_or_else(|| (pid.clone(), String::new(), "codex".to_string()));
        out.push(VizEvent::ProjectUpserted {
            project_id: pid.clone(),
            name,
            summary,
            default_agent,
        });

        let mut props_for_proj: Vec<&IndexedEvent> = project_props
            .iter()
            .filter(|((p, _), _)| p == pid)
            .map(|(_, v)| v)
            .collect();
        props_for_proj.sort_by_key(|v| v.idx);
        for p in props_for_proj {
            out.push(p.event.clone());
        }
    }

    // 3. Replications, Worktrees, and FS Trees (ordered chronologically so active workspace & staged
    //    worktrees line up cleanly with ProjectPropertiesUpdated)
    let mut workspace_evs: Vec<IndexedEvent> = Vec::new();
    workspace_evs.extend(replications.into_values());
    workspace_evs.extend(worktrees.into_values());
    workspace_evs.extend(fs_trees.into_values());
    workspace_evs.sort_by_key(|e| e.idx);
    out.extend(workspace_evs.into_iter().map(|e| e.event));

    // 4. Work items per project (recent terminal first oldest->newest, then queued, then active)
    let mut by_project: BTreeMap<String, Vec<CompactWorkState>> = BTreeMap::new();
    for wi in work_items.into_values() {
        by_project.entry(wi.project_id.clone()).or_default().push(wi);
    }
    for pid in &project_order {
        let Some(items) = by_project.remove(pid) else {
            continue;
        };
        let mut terminals: Vec<CompactWorkState> = Vec::new();
        let mut queued: Vec<CompactWorkState> = Vec::new();
        let mut active: Vec<CompactWorkState> = Vec::new();
        for wi in items {
            match wi.status.as_str() {
                "active" => active.push(wi),
                "queued" => queued.push(wi),
                _ => terminals.push(wi),
            }
        }
        terminals.sort_by_key(|w| w.last_idx);
        let term_keep = opts.max_recent_terminal_per_project;
        if terminals.len() > term_keep {
            let drop_n = terminals.len() - term_keep;
            terminals.drain(0..drop_n);
        }
        for wi in terminals {
            match wi.status.as_str() {
                "completed" => out.push(VizEvent::WorkCompleted {
                    project_id: wi.project_id,
                    work_id: wi.work_id,
                    title: wi.title,
                    result_summary: wi.terminal_summary,
                }),
                "cancelled" => out.push(VizEvent::WorkCancelled {
                    project_id: wi.project_id,
                    work_id: wi.work_id,
                    title: wi.title,
                    reason: wi.terminal_summary,
                }),
                _ => out.push(VizEvent::WorkFailed {
                    project_id: wi.project_id,
                    work_id: wi.work_id,
                    title: wi.title,
                    error: wi.terminal_summary,
                }),
            }
        }
        queued.sort_by(|a, b| b.priority.cmp(&a.priority).then_with(|| a.work_id.cmp(&b.work_id)));
        for wi in queued {
            let pid_c = wi.project_id.clone();
            let wid_c = wi.work_id.clone();
            out.push(VizEvent::WorkQueued {
                project_id: wi.project_id,
                work_id: wi.work_id,
                title: wi.title,
                priority: wi.priority,
                agent_name: wi.agent_name,
            });
            for dir in wi.steering_notes {
                out.push(VizEvent::WorkSteered {
                    project_id: pid_c.clone(),
                    work_id: wid_c.clone(),
                    directive: dir,
                });
            }
        }
        active.sort_by_key(|w| w.last_idx);
        for wi in active {
            let pid_c = wi.project_id.clone();
            let wid_c = wi.work_id.clone();
            out.push(VizEvent::WorkActivated {
                project_id: wi.project_id,
                work_id: wi.work_id,
                title: wi.title,
                agent_name: wi.agent_name,
            });
            if let Some(note) = wi.progress_note {
                out.push(VizEvent::WorkProgressUpdated {
                    project_id: pid_c.clone(),
                    work_id: wid_c.clone(),
                    progress: note,
                });
            }
            for dir in wi.steering_notes {
                out.push(VizEvent::WorkSteered {
                    project_id: pid_c.clone(),
                    work_id: wid_c.clone(),
                    directive: dir,
                });
            }
        }
    }

    // 5. KB documents
    out.extend(kb_docs.into_values());

    // 6. Builder threads, leases, and reasoning in exact relative last-seen order
    let mut builder_evs: Vec<IndexedEvent> = Vec::new();
    builder_evs.extend(managed_threads.into_values());
    builder_evs.extend(external_threads.into_values());
    builder_evs.extend(leases.into_values());
    builder_evs.extend(reasonings.into_values());
    builder_evs.sort_by_key(|e| e.idx);
    out.extend(builder_evs.into_iter().map(|e| e.event));

    // 7. Agent profiles, specialists, schedules, contexts, PM inboxes, active consults, goals
    for ev in agent_profiles.into_values().flatten() {
        out.push(ev);
    }
    out.extend(specialists.into_values());
    for ev in scheduled_tasks.into_values().flatten() {
        out.push(ev);
    }
    for ev in contexts.into_values().flatten() {
        out.push(ev);
    }
    out.extend(pm_inboxes.into_values());
    out.extend(running_consults.into_values());
    if let Some(policy) = latest_goal_policy {
        out.push(policy);
    }
    for ev in goal_statuses.into_values().flatten() {
        out.push(ev);
    }
    let mut dispatch_evs: Vec<IndexedEvent> = goal_dispatches.into_values().collect();
    dispatch_evs.sort_by_key(|e| e.idx);
    if dispatch_evs.len() > 8 {
        let drop_n = dispatch_evs.len() - 8;
        dispatch_evs.drain(0..drop_n);
    }
    out.extend(dispatch_evs.into_iter().map(|e| e.event));

    // 8. Retained recent chat turns per destination (with already_flushed set on sealed user turns)
    let mut retained_chat: Vec<IndexedEvent> = Vec::new();
    let max_per_dest = opts.max_chat_messages_per_destination;
    for (_dest, mut turns) in chat_events_by_dest {
        if max_per_dest == 0 {
            continue;
        }
        if turns.len() > max_per_dest {
            let drop_n = turns.len() - max_per_dest;
            turns.drain(0..drop_n);
        }
        retained_chat.extend(turns);
    }
    retained_chat.sort_by_key(|e| e.idx);

    let mut referenced_prompt_ids: BTreeSet<String> = BTreeSet::new();
    for item in &mut retained_chat {
        match &mut item.event {
            VizEvent::MessageStored {
                seq,
                bypasses_burst_crate,
                already_flushed,
                ..
            } => {
                if !*bypasses_burst_crate
                    && (*seq <= max_flushed_seq || flushed_seqs.contains(seq))
                {
                    *already_flushed = true;
                }
            }
            VizEvent::OutboundDelivered { widgets, .. } => {
                for w in widgets.iter() {
                    if let ChatWidgetViz::QuestionPrompt(qp) = w {
                        referenced_prompt_ids.insert(qp.prompt_id.clone());
                    }
                }
            }
            _ => {}
        }
    }
    out.extend(retained_chat.into_iter().map(|e| e.event));

    // 9. Open QuestionPrompts + resolved prompts referenced by retained chat widgets
    let mut prompt_evs: Vec<IndexedEvent> = question_prompts
        .into_values()
        .filter(|item| match &item.event {
            VizEvent::QuestionPromptUpdated { prompt, .. } => {
                prompt.status == "pending" || referenced_prompt_ids.contains(&prompt.prompt_id)
            }
            _ => false,
        })
        .collect();
    prompt_evs.sort_by_key(|e| e.idx);
    out.extend(prompt_evs.into_iter().map(|e| e.event));

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{BurstFlushReason, FsTreeEntryViz};
    use crate::{DEFAULT_LIBRARY_JSON, IsoSceneEngine};

    #[test]
    fn compacts_massive_noisy_stream_while_preserving_live_floor_state() {
        let mut raw: Vec<VizEvent> = Vec::new();
        raw.push(VizEvent::ProjectUpserted {
            project_id: "alpha".into(),
            name: "Alpha".into(),
            summary: "Old summary".into(),
            default_agent: "codex".into(),
        });
        raw.push(VizEvent::ProjectUpserted {
            project_id: "beta".into(),
            name: "Beta".into(),
            summary: "Beta proj".into(),
            default_agent: "claude".into(),
        });
        raw.push(VizEvent::ProjectSummaryUpdated {
            project_id: "alpha".into(),
            summary: "Updated alpha summary".into(),
        });
        raw.push(VizEvent::ProjectPropertiesUpdated {
            project_id: "alpha".into(),
            git_repo_state: "acquired".into(),
            worker_id: "local".into(),
            workspace_path: Some("/repo/alpha".into()),
            verified_git: true,
            preferred_harness: "codex".into(),
            preferred_model: "gpt-6.3".into(),
            builder_paused: false,
            desired_worktree_limit: 3,
        });
        raw.push(VizEvent::WorkspaceTreeSnapshot {
            project_id: "alpha".into(),
            worker_id: Some("local".into()),
            workspace_path: "/repo/alpha".into(),
            entries: vec![FsTreeEntryViz {
                path: "src/main.rs".into(),
                is_dir: false,
                status: "modified".into(),
                added_lines: 5,
                removed_lines: 1,
            }],
        });

        // Add sealed user message + reply
        raw.push(VizEvent::MessageStored {
            seq: 1,
            id: "m1".into(),
            sender: "user".into(),
            content: "Build alpha".into(),
            source_surface: Some("studio".into()),
            origin_node: None,
            destination: Some("local_chat".into()),
            bypasses_burst_crate: false,
            already_flushed: false,
            reply_context: None,
        });
        raw.push(VizEvent::BurstFlushed {
            burst_id: "b1".into(),
            burst_seq: 1,
            first_seq: 1,
            last_seq: 1,
            message_seqs: vec![1],
            flush_reason: BurstFlushReason::QuietWindow,
            coalesced_preview: "Build alpha".into(),
        });

        // Add 500 noisy builder tool ticks + 100 intermediate thread updates + 50 token ticks
        for i in 0..500u64 {
            raw.push(VizEvent::BuilderToolActivity {
                project_id: "alpha".into(),
                thread_id: "codex-1".into(),
                tool_call_id: format!("tc-{i}"),
                tool_name: "read".into(),
                phase: if i % 2 == 0 { "started" } else { "completed" }.into(),
                is_error: false,
                summary: format!("read file {i}"),
            });
            if i % 5 == 0 {
                raw.push(VizEvent::BuilderThreadUpdated {
                    project_id: "alpha".into(),
                    thread_id: "codex-1".into(),
                    worker_id: "local".into(),
                    harness: "codex".into(),
                    model: "gpt-6.3".into(),
                    requested_model: None,
                    effective_access: None,
                    effective_sandbox: None,
                    ownership: "managed".into(),
                    status: if i == 495 { "idle" } else { "busy" }.into(),
                    active_tool: None,
                    active_turn_id: None,
                    backoff_reason: None,
                    backoff_attempt: None,
                    backoff_max_attempts: None,
                    backoff_next_retry_at: None,
                    paired_state: None,
                    rolling_summary: format!("step {i}"),
                });
            }
            if i % 10 == 0 {
                raw.push(VizEvent::BuilderTokenUsage {
                    project_id: "alpha".into(),
                    thread_id: "codex-1".into(),
                    worker_id: "local".into(),
                    harness: "codex".into(),
                    model: "gpt-6.3".into(),
                    input_tokens: 100,
                    output_tokens: 50,
                    cached_input_tokens: 0,
                });
            }
        }

        // Work items: 6 completed (keep last 4), 1 active, 1 queued
        for i in 1..=6 {
            raw.push(VizEvent::WorkQueued {
                project_id: "alpha".into(),
                work_id: format!("wi-{i}"),
                title: format!("Task {i}"),
                priority: 0,
                agent_name: "codex".into(),
            });
            raw.push(VizEvent::WorkCompleted {
                project_id: "alpha".into(),
                work_id: format!("wi-{i}"),
                title: format!("Task {i}"),
                result_summary: format!("Done {i}"),
            });
        }
        raw.push(VizEvent::WorkQueued {
            project_id: "alpha".into(),
            work_id: "wi-7".into(),
            title: "Active task".into(),
            priority: 2,
            agent_name: "codex".into(),
        });
        raw.push(VizEvent::WorkActivated {
            project_id: "alpha".into(),
            work_id: "wi-7".into(),
            title: "Active task".into(),
            agent_name: "codex".into(),
        });
        raw.push(VizEvent::WorkProgressUpdated {
            project_id: "alpha".into(),
            work_id: "wi-7".into(),
            progress: "Halfway there".into(),
        });
        raw.push(VizEvent::WorkQueued {
            project_id: "alpha".into(),
            work_id: "wi-8".into(),
            title: "Queued next".into(),
            priority: 1,
            agent_name: "codex".into(),
        });

        let baseline = compact_viz_events_baseline(&raw, &BaselineCompactOptions::default());
        assert!(
            baseline.len() < 20,
            "expected massive compaction from {} events, got {}",
            raw.len(),
            baseline.len()
        );

        let mut full_engine = IsoSceneEngine::new(DEFAULT_LIBRARY_JSON, None).unwrap();
        for ev in &raw {
            full_engine.apply(ev.clone());
        }
        let mut compact_engine = IsoSceneEngine::new(DEFAULT_LIBRARY_JSON, None).unwrap();
        for ev in &baseline {
            compact_engine.apply(ev.clone());
        }

        // Exact project order preserved
        let full_ids: Vec<&str> = full_engine.projects.iter().map(|p| p.id.as_str()).collect();
        let compact_ids: Vec<&str> = compact_engine
            .projects
            .iter()
            .map(|p| p.id.as_str())
            .collect();
        assert_eq!(full_ids, compact_ids);

        // Alpha state matches live floor
        let fa = &full_engine.projects[0];
        let ca = &compact_engine.projects[0];
        assert_eq!(ca.summary, "Updated alpha summary");
        assert_eq!(ca.workspace_path, fa.workspace_path);
        assert_eq!(ca.fs_entries, fa.fs_entries);
        assert_eq!(ca.builder_status, "idle");
        assert_eq!(ca.builder_summary, "step 495");
        assert_eq!(ca.active.as_ref().map(|w| w.id.as_str()), Some("wi-7"));
        assert_eq!(
            ca.active.as_ref().and_then(|w| w.progress_note.as_deref()),
            Some("Halfway there")
        );
        assert_eq!(ca.queued.len(), 1);
        assert_eq!(ca.queued[0].id, "wi-8");
        assert_eq!(ca.recent_terminal.len(), 4);
        assert_eq!(ca.recent_terminal[0].id, "wi-6");

        // Sealed user message must NOT re-open the burst crate!
        assert_eq!(compact_engine.open_crate_seqs.len(), 0);
        assert_eq!(compact_engine.history_messages.len(), 1);
        assert!(compact_engine.history_messages[0].burst_seq.is_some());
    }
}
