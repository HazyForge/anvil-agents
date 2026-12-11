use std::sync::Arc;

use anvil_messages::{HistoryStore, MessageBurst, StoredMessage};
use anvil_projects::{GlobalProjectContext, NewWorkItem, Project, ProjectRegistry, WorkItemId};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;

use crate::discovery::{ProjectDiscoverer, ProjectDiscoveryCandidate, ProjectDiscoveryRequest};
use crate::error::Result;
use crate::goal_director::{GoalDirectorAgent, GoalDirectorRequest};
use crate::model_factory::{SLOT_LANE_Q, SLOT_LANE_UNSURE, project_manager_slot};
use crate::outbound::{
    OutboundBatchConfig, OutboundChatBus, OutboundDestination, OutboundFacts, OutboundItem,
    ReceiptActionKind, StackReceiptHint, StackReceiptVerifier,
};
use crate::ports::{BurstCategorizer, ClusterContextProvider, ResponseSpeaker, WorkspaceAdopter};
use crate::project_organizer::{ProjectOrganizeRequest, ProjectStackOrganizer};
use crate::system_ops::{SystemOpsAgent, SystemOpsRequest};
use crate::types::{
    AssistantReply, CategorizerEvent, ClauseConfidence, ClauseIntent, ClauseSubject, CutClause,
    ProcessedBurst, RouteAction, is_placeholder_project_name,
};

/// End-to-end deterministic Router & ProjectStack Builder wrapping a real [`BurstCategorizer`].
///
/// Connects `anvil-messages` (`MessageBurst` + `HistoryStore`) directly to `anvil-projects`
/// (`ProjectRegistry` / `ProjectStack`), building each project's todo list and queued tasks
/// from real LLM-categorized clauses while keeping `Q`, `?`, and Fluff cleanly separated.
#[derive(Clone)]
pub struct BurstPipeline {
    categorizer: Arc<dyn BurstCategorizer>,
    responder: Option<Arc<dyn ResponseSpeaker>>,
    project_organizer: Option<Arc<dyn ProjectStackOrganizer>>,
    workspace_adopter: Option<Arc<dyn WorkspaceAdopter>>,
    project_discoverer: Option<Arc<dyn ProjectDiscoverer>>,
    system_ops_agent: Option<Arc<dyn SystemOpsAgent>>,
    goal_director_agent: Option<Arc<dyn GoalDirectorAgent>>,
    cluster_context_provider: Option<Arc<dyn ClusterContextProvider>>,
    /// Mandatory single outbound delivery path — `BurstPipeline` never writes `Sender::Assistant` directly.
    outbound_bus: OutboundChatBus,
    /// When using the pipeline's internal default bus (unit tests), flush per burst to populate `ProcessedBurst.replies`.
    flush_bus_per_burst: bool,
    /// Read-only reference used strictly for `history.recent(...)` context reads.
    history: Arc<dyn HistoryStore>,
    registry: ProjectRegistry,
    events: broadcast::Sender<CategorizerEvent>,
    history_tail_limit: usize,
}

impl BurstPipeline {
    pub fn new(
        categorizer: Arc<dyn BurstCategorizer>,
        history: Arc<dyn HistoryStore>,
        registry: ProjectRegistry,
    ) -> Self {
        let (events, _) = broadcast::channel(256);
        let verifier: Arc<dyn StackReceiptVerifier> = Arc::new(registry.clone());
        let outbound_bus = OutboundChatBus::spawn_with_verifier(
            Arc::clone(&history),
            None,
            Some(verifier),
            OutboundBatchConfig {
                quiet_window_ms: 5000,
                max_window_ms: 5000,
                max_items: 16,
                compose_timeout_ms: 6000,
            },
        )
        .expect("spawn internal outbound chat bus");
        Self {
            categorizer,
            responder: None,
            project_organizer: None,
            workspace_adopter: None,
            project_discoverer: None,
            system_ops_agent: None,
            goal_director_agent: None,
            cluster_context_provider: None,
            outbound_bus,
            flush_bus_per_burst: true,
            history,
            registry,
            events,
            history_tail_limit: 12,
        }
    }

    /// Attach a real LLM [`ResponseSpeaker`] so `Q`, project questions, and `?` clarifications
    /// generate real assistant replies persisted to `HistoryStore` for multi-turn follow-ups.
    pub fn with_responder(mut self, responder: Arc<dyn ResponseSpeaker>) -> Self {
        self.responder = Some(responder);
        self
    }

    /// Attach a real tool-calling [`ProjectStackOrganizer`] so categorized project clauses route
    /// to the project's AI Agent building, which calls stack tools via `harness::Hook` to
    /// purposefully reorganize or leave the project stack unchanged.
    pub fn with_project_organizer(mut self, organizer: Arc<dyn ProjectStackOrganizer>) -> Self {
        self.project_organizer = Some(organizer);
        self
    }

    /// Attach a local [`WorkspaceAdopter`] so `new_project` clauses carrying an existing local `repo_path`
    /// verify the folder/git repo read-only, register the project, and immediately bind its workspace!
    pub fn with_workspace_adopter(mut self, adopter: Arc<dyn WorkspaceAdopter>) -> Self {
        self.workspace_adopter = Some(adopter);
        self
    }

    /// Attach a dedicated read-only [`ProjectDiscoverer`] invoked ONLY when the Categorizer
    /// explicitly emits a [`ClauseSubject::DiscoverProject`] clause. Never auto-adopts projects.
    pub fn with_project_discoverer(mut self, discoverer: Arc<dyn ProjectDiscoverer>) -> Self {
        self.project_discoverer = Some(discoverer);
        self
    }

    /// Attach the System Ops & Cluster primitive agent gate (`lane_ops`) for internal daemon
    /// configuration, debugging, and connecting/diagnosing peer nodes.
    pub fn with_system_ops_agent(mut self, agent: Arc<dyn SystemOpsAgent>) -> Self {
        self.system_ops_agent = Some(agent);
        self
    }

    /// Attach the Goal Director primitive agent gate (`goal_director`) for cross-project Global Goals,
    /// daily quota/model pacing, autonomous sweeps, and pre-flight dispatch vetoes.
    pub fn with_goal_director_agent(mut self, agent: Arc<dyn GoalDirectorAgent>) -> Self {
        self.goal_director_agent = Some(agent);
        self
    }

    /// Attach a live [`ClusterContextProvider`] so `GlobalProjectContext.nodes` is automatically
    /// hydrated with connected cluster nodes & capabilities before Categorizer/Responder/PM turns.
    pub fn with_cluster_context_provider(
        mut self,
        provider: Arc<dyn ClusterContextProvider>,
    ) -> Self {
        self.cluster_context_provider = Some(provider);
        self
    }

    /// Route all pipeline outbound messages through the shared [`OutboundChatBus`] so they share
    /// the bounded batching window and mandatory Output Bus AI composer with background components.
    pub fn with_outbound_bus(mut self, bus: OutboundChatBus) -> Self {
        self.outbound_bus = bus;
        self.flush_bus_per_burst = false;
        self
    }

    pub fn with_history_tail_limit(mut self, limit: usize) -> Self {
        self.history_tail_limit = limit;
        self
    }

    pub fn subscribe(&self) -> broadcast::Receiver<CategorizerEvent> {
        self.events.subscribe()
    }

    /// Spawn a background worker continuously draining `burst_rx` from `MessageIngress::spawn`.
    pub fn spawn_consumer(
        &self,
        mut burst_rx: mpsc::UnboundedReceiver<MessageBurst>,
    ) -> JoinHandle<()> {
        let pipeline = self.clone();
        tokio::spawn(async move {
            while let Some(burst) = burst_rx.recv().await {
                let _ = pipeline.process_burst(&burst).await;
            }
        })
    }

    /// Run one [`MessageBurst`] through the real LLM Categorizer, then deterministically route
    /// every extracted clause onto `ProjectRegistry` (building project stacks / todo queues).
    pub async fn process_burst(&self, burst: &MessageBurst) -> Result<ProcessedBurst> {
        let categorizer_model = self.categorizer.resolved_model_name();
        let _ = self.events.send(CategorizerEvent::CategorizationStarted {
            burst_id: burst.id.clone(),
            model: categorizer_model.clone(),
            message_count: burst.len(),
            preview: burst.coalesced_text(),
        });

        let active_dest = burst
            .messages
            .last()
            .map(|m| OutboundDestination::from_key(m.destination()))
            .unwrap_or(OutboundDestination::LocalChat);
        let active_dest_key = active_dest.key();
        let history_tail = self
            .history
            .recent_for_destination(&active_dest_key, self.history_tail_limit)
            .await?;
        let mut global_context = self.registry.global_context().await?;
        if let Some(ref provider) = self.cluster_context_provider {
            global_context.nodes = provider.cluster_nodes().await;
        }

        let cut_burst = match self
            .categorizer
            .categorize_with_events(burst, &history_tail, &global_context, Some(&self.events))
            .await
        {
            Ok(cb) => cb,
            Err(err) => {
                let _ = self.events.send(CategorizerEvent::CategorizationFailed {
                    burst_id: burst.id.clone(),
                    model: categorizer_model,
                    error: err.to_string(),
                });
                return Err(err);
            }
        };

        let _ = self.events.send(CategorizerEvent::BurstCategorized {
            cut_burst: cut_burst.clone(),
        });

        let mut actions = Vec::with_capacity(cut_burst.clauses.len());
        for clause in &cut_burst.clauses {
            let clause_actions = self.route_clause(burst, clause, &global_context).await?;
            for (action, already_emitted) in clause_actions {
                if !already_emitted {
                    let _ = self.events.send(CategorizerEvent::ClauseRouted {
                        burst_id: burst.id.clone(),
                        clause: Box::new(clause.clone()),
                        action: Box::new(action.clone()),
                    });
                }
                actions.push(action);
            }
        }

        let mut global_context_mid = self.registry.global_context().await?;
        if let Some(ref provider) = self.cluster_context_provider {
            global_context_mid.nodes = provider.cluster_nodes().await;
        }

        // Build real outbound assistant replies / invoke tool-calling Project Organizer & System Ops Agents,
        // and publish onto OutboundChatBus (or persist verbatim to `HistoryStore`).
        let replies = self
            .emit_outbound_replies(
                &burst.id,
                &active_dest,
                &actions,
                &history_tail,
                &global_context_mid,
            )
            .await?;

        let mut global_context_after = self.registry.global_context().await?;
        if let Some(ref provider) = self.cluster_context_provider {
            global_context_after.nodes = provider.cluster_nodes().await;
        }

        Ok(ProcessedBurst {
            cut_burst,
            actions,
            replies,
            global_context_after,
        })
    }

    async fn emit_outbound_replies(
        &self,
        burst_id: &anvil_messages::BurstId,
        destination: &OutboundDestination,
        actions: &[RouteAction],
        history_tail: &[StoredMessage],
        global_context: &GlobalProjectContext,
    ) -> Result<Vec<AssistantReply>> {
        let mut outbound_items: Vec<OutboundItem> = Vec::new();

        for (action_idx, action) in actions.iter().enumerate() {
            let call_id = format!("call-{burst_id}-{action_idx}");
            match action {
                RouteAction::RegisteredProject {
                    project_id,
                    name,
                    summary,
                    adopted_repo_path,
                    verified_git,
                    branch,
                    initialized_host_label,
                    initialized_workspace_path,
                    host_init_warning,
                } => {
                    let clean_summary = summary.trim().trim_end_matches('.');
                    let brief = if clean_summary.is_empty() {
                        String::new()
                    } else {
                        format!(" — {clean_summary}")
                    };
                    let (content, facts, title) = if let Some(path) = adopted_repo_path {
                        let git_note = if *verified_git {
                            match branch.as_deref() {
                                Some(b) if !b.is_empty() => format!(" (git repo · branch `{b}`)"),
                                _ => " (verified git repo)".to_string(),
                            }
                        } else {
                            " (local folder, no `.git` yet)".to_string()
                        };
                        let git_fact = if *verified_git {
                            match branch.as_deref() {
                                Some(b) if !b.is_empty() => format!("git repo on branch `{b}`"),
                                _ => "verified git repo".to_string(),
                            }
                        } else {
                            "local folder without .git yet".to_string()
                        };
                        let msg = format!(
                            "Adopted existing local repo at `{path}`{git_note} as project \"{name}\" ({project_id}){brief}."
                        );
                        let facts = OutboundFacts::default()
                            .with_subject(format!("Adopted existing local repo as {name}"))
                            .with_fact(format!(
                                "Adopted existing local repo at `{path}` ({git_fact}) as project \"{name}\"{brief}."
                            ))
                            .with_scope_completed(true);
                        (msg, facts, format!("Adopted local repo {project_id}"))
                    } else if let Some(host) = initialized_host_label {
                        let path_note = initialized_workspace_path
                            .as_deref()
                            .map(|p| format!(" at `{p}`"))
                            .unwrap_or_default();
                        let msg = format!(
                            "Created project \"{name}\" ({project_id}) with an initialized git workspace on `{host}`{path_note}. It remains cluster-portable and can JIT-sync to other nodes anytime{brief}."
                        );
                        let facts = OutboundFacts::default()
                            .with_subject(format!("Created project {name} on {host}"))
                            .with_fact(format!(
                                "Created project \"{name}\" ({project_id}) with an initialized git workspace on `{host}`{path_note} (cluster-portable across nodes)."
                            ))
                            .with_scope_completed(true);
                        (msg, facts, format!("Created project {project_id} on {host}"))
                    } else if let Some(warn) = host_init_warning {
                        let msg = format!(
                            "Created cluster project \"{name}\" ({project_id}) without a host workspace yet because initializing on the requested node failed: {warn}. It stays unbound in the cluster until that node reconnects or you run work on another node."
                        );
                        let facts = OutboundFacts::default()
                            .with_subject(format!("Created cluster project {name} (unbound)"))
                            .with_fact(format!(
                                "Registered cluster project \"{name}\" ({project_id}), currently unbound (no workspace on disk yet): {warn}."
                            ))
                            .with_scope_completed(true);
                        (msg, facts, format!("Registered unbound project {project_id}"))
                    } else {
                        let msg = format!(
                            "Created cluster project \"{name}\" ({project_id}){brief}. No host checkout yet — it will materialize automatically on whichever node runs your first task."
                        );
                        let facts = OutboundFacts::default()
                            .with_subject(format!("Created cluster project {name}"))
                            .with_fact(format!(
                                "Created machine-independent cluster project \"{name}\" ({project_id}){brief}; no host checkout exists yet until first work runs."
                            ))
                            .with_scope_completed(true);
                        (msg, facts, format!("Registered project {project_id}"))
                    };
                    outbound_items.push(
                        OutboundItem::result(format!("project:{project_id}"), content)
                            .with_lane("new_project")
                            .with_project(project_id.to_string())
                            .with_burst(burst_id.to_string())
                            .with_facts(facts)
                            .with_title(title),
                    );
                }
                RouteAction::DiscoveredProjectCandidates {
                    query,
                    source,
                    candidates,
                    summary,
                } => {
                    let content = format_discovery_confirmation_message(
                        query, source, candidates, summary,
                    );
                    let mut facts = OutboundFacts::default()
                        .with_subject(format!("Project discovery for `{query}` in `{source}`"));
                    if candidates.is_empty() {
                        facts = facts
                            .with_fact(format!("No matching folders found for `{query}` in `{source}`."))
                            .with_question("Nothing was adopted automatically — share an exact local folder path if you'd like to adopt one.");
                    } else {
                        for (idx, c) in candidates.iter().enumerate() {
                            let git_tag = if c.is_git_repo {
                                match c.branch.as_deref() {
                                    Some(b) if !b.is_empty() => format!("git:{b}"),
                                    _ => "git".to_string(),
                                }
                            } else {
                                "folder".to_string()
                            };
                            facts = facts.with_fact(format!(
                                "{}. `{}` — `{}` ({git_tag})",
                                idx + 1,
                                c.name,
                                c.path
                            ));
                        }
                        facts = facts.with_question(if candidates.len() == 1 {
                            "Nothing was adopted automatically — confirm if you want me to adopt this folder."
                        } else {
                            "Nothing was adopted automatically — reply with which candidate (if any) you want me to adopt."
                        });
                    }
                    outbound_items.push(
                        OutboundItem::question("discovery_ai", content)
                            .with_lane("discovery")
                            .with_burst(burst_id.to_string())
                            .with_requires_reply(true)
                            .with_facts(facts)
                            .with_title(format!("Project discovery: {query}")),
                    );
                }
                RouteAction::DelegatedToProjectAgent {
                    project_id,
                    intent,
                    title,
                    directive,
                    priority,
                    source_message_ids,
                    target_work_id,
                } => {
                    let mut live_global = self
                        .registry
                        .global_context()
                        .await
                        .unwrap_or_else(|_| global_context.clone());
                    if let Some(ref provider) = self.cluster_context_provider {
                        live_global.nodes = provider.cluster_nodes().await;
                    } else if live_global.nodes.is_empty() {
                        live_global.nodes = global_context.nodes.clone();
                    }
                    let project_context = match self.registry.project_plinth(project_id, 1500, 3).await {
                        Ok(plinth) => {
                            let mut s = plinth.snapshot.render_compact();
                            if !plinth.kb_summary.trim().is_empty() {
                                s.push_str("\nKB:\n");
                                s.push_str(plinth.kb_summary.trim());
                            }
                            s
                        }
                        Err(_) => format!("Project `{project_id}`"),
                    };

                    let mut already_published = false;
                    let mut accepted_receipt_hint = None;
                    let summary_text = if let Some(organizer) = &self.project_organizer {
                        let configured_model = organizer.resolved_model_name(project_id);
                        let _ = self.events.send(CategorizerEvent::ResponderStarted {
                            call_id: call_id.clone(),
                            burst_id: burst_id.clone(),
                            lane: "project".to_string(),
                            project_id: Some(project_id.to_string()),
                            model: configured_model.clone(),
                            uses_global_context: true,
                            input_preview: format!("[{}] {title}: {directive}", intent.as_str()),
                            context_preview: project_context.clone(),
                        });

                        let req = ProjectOrganizeRequest {
                            call_id: call_id.clone(),
                            burst_id: burst_id.clone(),
                            project_id: project_id.clone(),
                            intent: *intent,
                            title: title.clone(),
                            directive: directive.clone(),
                            priority: *priority,
                            source_message_ids: source_message_ids.clone(),
                            target_work_id: target_work_id.clone(),
                            history_tail: history_tail.to_vec(),
                            global_context: live_global,
                            project_context,
                        };

                        match organizer.organize(req, &self.registry, &self.events).await {
                            Ok(out) => {
                                already_published = out.published_to_outbound;
                                accepted_receipt_hint = out.accepted_receipt_hint;
                                let _ = self.events.send(CategorizerEvent::ResponderCompleted {
                                    call_id: call_id.clone(),
                                    burst_id: burst_id.clone(),
                                    lane: "project".to_string(),
                                    project_id: Some(project_id.to_string()),
                                    model: out.model.or(configured_model),
                                    input_tokens: out.input_tokens,
                                    output_tokens: out.output_tokens,
                                    output_preview: out.summary.clone(),
                                });
                                out.summary
                            }
                            Err(e) => {
                                let _ = self.events.send(CategorizerEvent::ResponderFailed {
                                    call_id: call_id.clone(),
                                    burst_id: burst_id.clone(),
                                    lane: "project".to_string(),
                                    project_id: Some(project_id.to_string()),
                                    model: configured_model,
                                    error: e.to_string(),
                                });
                                format!("Project agent for `{project_id}` failed to update stack: {e}")
                            }
                        }
                    } else {
                        format!("Delegated {title} to `{project_id}` agent.")
                    };

                    if !already_published {
                        let facts = OutboundFacts::default()
                            .with_subject(title.clone())
                            .with_fact(directive.clone());
                        let mut item = OutboundItem::progress_report(
                            format!("project:{project_id}"),
                            summary_text,
                        )
                        .with_lane("project")
                        .with_project(project_id.to_string())
                        .with_burst(burst_id.to_string())
                        .with_facts(facts)
                        .with_title(format!("Project Agent ({project_id})"));
                        if let Some(hint) = accepted_receipt_hint {
                            item = item.with_receipt_hint(hint);
                        }
                        outbound_items.push(item);
                    }
                }
                RouteAction::QueuedWork {
                    project_id,
                    work_item,
                } => {
                    let prio = if work_item.priority > 0 {
                        format!(" (p={})", work_item.priority)
                    } else {
                        String::new()
                    };
                    let facts = OutboundFacts::default()
                        .with_subject(work_item.title.clone())
                        .with_fact(format!("Queued goal: {}", work_item.title));
                    outbound_items.push(
                        OutboundItem::progress_report(
                            format!("project:{project_id}"),
                            format!(
                                "Queued {}{prio} on {project_id}: {}",
                                work_item.id, work_item.title
                            ),
                        )
                        .with_lane("project")
                        .with_project(project_id.to_string())
                        .with_work(work_item.id.to_string())
                        .with_burst(burst_id.to_string())
                        .with_facts(facts)
                        .with_title(format!("Queued {}", work_item.id))
                        .with_receipt_hint(StackReceiptHint {
                            project_id: project_id.to_string(),
                            work_ids: vec![work_item.id.to_string()],
                            action: ReceiptActionKind::Enqueued,
                        }),
                    );
                }
                RouteAction::SteeredWork {
                    project_id,
                    work_item,
                    directive,
                } => {
                    let facts = OutboundFacts::default()
                        .with_subject(work_item.title.clone())
                        .with_fact(format!("Updated direction: {directive}"));
                    outbound_items.push(
                        OutboundItem::progress_report(
                            format!("project:{project_id}"),
                            format!(
                                "Steered {} on {project_id}: {directive}",
                                work_item.id
                            ),
                        )
                        .with_lane("project")
                        .with_project(project_id.to_string())
                        .with_work(work_item.id.to_string())
                        .with_burst(burst_id.to_string())
                        .with_facts(facts)
                        .with_title(format!("Steered {}", work_item.id))
                        .with_receipt_hint(StackReceiptHint {
                            project_id: project_id.to_string(),
                            work_ids: vec![work_item.id.to_string()],
                            action: ReceiptActionKind::Updated,
                        }),
                    );
                }
                RouteAction::AmendedWork {
                    project_id,
                    work_item,
                } => {
                    let facts = OutboundFacts::default()
                        .with_subject(work_item.title.clone())
                        .with_fact(format!("Updated queued goal: {}", work_item.title));
                    outbound_items.push(
                        OutboundItem::progress_report(
                            format!("project:{project_id}"),
                            format!(
                                "Updated queued {} on {project_id}: {}",
                                work_item.id, work_item.title
                            ),
                        )
                        .with_lane("project")
                        .with_project(project_id.to_string())
                        .with_work(work_item.id.to_string())
                        .with_burst(burst_id.to_string())
                        .with_facts(facts)
                        .with_title(format!("Updated {}", work_item.id))
                        .with_receipt_hint(StackReceiptHint {
                            project_id: project_id.to_string(),
                            work_ids: vec![work_item.id.to_string()],
                            action: ReceiptActionKind::Updated,
                        }),
                    );
                }
                RouteAction::CancelledWork {
                    project_id,
                    work_item,
                    reason,
                } => {
                    let facts = OutboundFacts::default()
                        .with_subject(work_item.title.clone())
                        .with_fact(format!("Cancelled task ({reason})."))
                        .with_scope_completed(true);
                    outbound_items.push(
                        OutboundItem::result(
                            format!("project:{project_id}"),
                            format!(
                                "Cancelled {} on {project_id} ({reason}).",
                                work_item.id
                            ),
                        )
                        .with_lane("project")
                        .with_project(project_id.to_string())
                        .with_work(work_item.id.to_string())
                        .with_burst(burst_id.to_string())
                        .with_facts(facts)
                        .with_title(format!("Cancelled {}", work_item.id)),
                    );
                }
                RouteAction::StatusAnswered {
                    project_id,
                    summary,
                } => {
                    let facts = OutboundFacts::default()
                        .with_subject("Live project status")
                        .with_fact(summary.trim().to_string());
                    outbound_items.push(
                        OutboundItem::result(
                            format!("project:{project_id}"),
                            format!("Live status for {project_id}:\n{}", summary.trim()),
                        )
                        .with_lane("project")
                        .with_project(project_id.to_string())
                        .with_burst(burst_id.to_string())
                        .with_facts(facts)
                        .with_title(format!("Status for {project_id}")),
                    );
                }
                RouteAction::RoutedProjectQuestion {
                    project_id,
                    question,
                } => {
                    let answer = if let Some(speaker) = &self.responder {
                        let plinth_text = match self.registry.project_plinth(project_id, 1500, 3).await {
                            Ok(plinth) => {
                                let mut s = plinth.snapshot.render_compact();
                                if !plinth.kb_summary.trim().is_empty() {
                                    s.push_str("\nKB:\n");
                                    s.push_str(plinth.kb_summary.trim());
                                }
                                s
                            }
                            Err(_) => format!("Project `{project_id}` (no KB loaded)"),
                        };
                        let configured_model =
                            speaker.resolved_model_name(&project_manager_slot(project_id.as_str()));
                        let _ = self.events.send(CategorizerEvent::ResponderStarted {
                            call_id: call_id.clone(),
                            burst_id: burst_id.clone(),
                            lane: "project".to_string(),
                            project_id: Some(project_id.to_string()),
                            model: configured_model.clone(),
                            uses_global_context: false,
                            input_preview: question.clone(),
                            context_preview: plinth_text.clone(),
                        });
                        match speaker
                            .answer_project_question(
                                project_id.as_str(),
                                &plinth_text,
                                question,
                                history_tail,
                            )
                            .await
                        {
                            Ok(out) => {
                                let _ = self.events.send(CategorizerEvent::ResponderCompleted {
                                    call_id: call_id.clone(),
                                    burst_id: burst_id.clone(),
                                    lane: "project".to_string(),
                                    project_id: Some(project_id.to_string()),
                                    model: out.model.or(configured_model),
                                    input_tokens: out.input_tokens,
                                    output_tokens: out.output_tokens,
                                    output_preview: out.content.clone(),
                                });
                                out.content
                            }
                            Err(e) => {
                                let _ = self.events.send(CategorizerEvent::ResponderFailed {
                                    call_id: call_id.clone(),
                                    burst_id: burst_id.clone(),
                                    lane: "project".to_string(),
                                    project_id: Some(project_id.to_string()),
                                    model: configured_model,
                                    error: e.to_string(),
                                });
                                format!("Couldn't answer question for `{project_id}`: {e}")
                            }
                        }
                    } else {
                        format!(
                            "Received project question for `{project_id}`: {question}"
                        )
                    };
                    let facts = OutboundFacts::default()
                        .with_subject(question.clone())
                        .with_fact(answer.clone());
                    outbound_items.push(
                        OutboundItem::result(format!("project:{project_id}"), answer)
                            .with_lane("project")
                            .with_project(project_id.to_string())
                            .with_burst(burst_id.to_string())
                            .with_facts(facts)
                            .with_title(format!("Project Q&A ({project_id})")),
                    );
                }
                RouteAction::HandledSystemOps { topic, directive } => {
                    let ctx_dump = global_context.render_for_prompt();
                    let answer = if let Some(ops_agent) = &self.system_ops_agent {
                        let configured_model = ops_agent.resolved_model_name();
                        let _ = self.events.send(CategorizerEvent::ResponderStarted {
                            call_id: call_id.clone(),
                            burst_id: burst_id.clone(),
                            lane: "system_ops".to_string(),
                            project_id: None,
                            model: configured_model.clone(),
                            uses_global_context: true,
                            input_preview: format!("[{topic}] {directive}"),
                            context_preview: ctx_dump,
                        });
                        let req = SystemOpsRequest {
                            call_id: call_id.clone(),
                            burst_id: burst_id.clone(),
                            topic: topic.clone(),
                            directive: directive.clone(),
                            history_tail: history_tail.to_vec(),
                            global_context: global_context.clone(),
                        };
                        match ops_agent.handle(req, Some(&self.events)).await {
                            Ok(out) => {
                                let _ = self.events.send(CategorizerEvent::ResponderCompleted {
                                    call_id: call_id.clone(),
                                    burst_id: burst_id.clone(),
                                    lane: "system_ops".to_string(),
                                    project_id: None,
                                    model: out.model.or(configured_model),
                                    input_tokens: out.input_tokens,
                                    output_tokens: out.output_tokens,
                                    output_preview: out.content.clone(),
                                });
                                out.content
                            }
                            Err(e) => {
                                let _ = self.events.send(CategorizerEvent::ResponderFailed {
                                    call_id: call_id.clone(),
                                    burst_id: burst_id.clone(),
                                    lane: "system_ops".to_string(),
                                    project_id: None,
                                    model: configured_model,
                                    error: e.to_string(),
                                });
                                format!("System Ops gate failed while handling `{topic}`: {e}")
                            }
                        }
                    } else {
                        format!(
                            "System Ops gate (`{topic}`) is not configured on this runtime yet — received: {directive}"
                        )
                    };
                    let facts = OutboundFacts::default()
                        .with_subject(format!("System Ops ({topic})"))
                        .with_fact(answer.clone());
                    outbound_items.push(
                        OutboundItem::result("system_ops", answer)
                            .with_lane("system_ops")
                            .with_burst(burst_id.to_string())
                            .with_facts(facts)
                            .with_title(format!("System Ops ({topic})")),
                    );
                }
                RouteAction::HandledGoalDirector { topic, directive } => {
                    let ctx_dump = global_context.render_for_prompt();
                    let answer = if let Some(gd_agent) = &self.goal_director_agent {
                        let configured_model = gd_agent.resolved_model_name();
                        let _ = self.events.send(CategorizerEvent::ResponderStarted {
                            call_id: call_id.clone(),
                            burst_id: burst_id.clone(),
                            lane: "goal_director".to_string(),
                            project_id: None,
                            model: configured_model.clone(),
                            uses_global_context: true,
                            input_preview: format!("[{topic}] {directive}"),
                            context_preview: ctx_dump,
                        });
                        let req = GoalDirectorRequest {
                            call_id: call_id.clone(),
                            burst_id: burst_id.clone(),
                            topic: topic.clone(),
                            directive: directive.clone(),
                            history_tail: history_tail.to_vec(),
                            global_context: global_context.clone(),
                        };
                        match gd_agent.handle(req, Some(&self.events)).await {
                            Ok(out) => {
                                let _ = self.events.send(CategorizerEvent::ResponderCompleted {
                                    call_id: call_id.clone(),
                                    burst_id: burst_id.clone(),
                                    lane: "goal_director".to_string(),
                                    project_id: None,
                                    model: out.model.or(configured_model),
                                    input_tokens: out.input_tokens,
                                    output_tokens: out.output_tokens,
                                    output_preview: out.content.clone(),
                                });
                                out.content
                            }
                            Err(e) => {
                                let _ = self.events.send(CategorizerEvent::ResponderFailed {
                                    call_id: call_id.clone(),
                                    burst_id: burst_id.clone(),
                                    lane: "goal_director".to_string(),
                                    project_id: None,
                                    model: configured_model,
                                    error: e.to_string(),
                                });
                                format!("Goal Director failed while handling `{topic}`: {e}")
                            }
                        }
                    } else {
                        format!(
                            "Goal Director (`{topic}`) is not configured on this runtime yet — received: {directive}"
                        )
                    };
                    let facts = OutboundFacts::default()
                        .with_subject(format!("Goal Director ({topic})"))
                        .with_fact(answer.clone());
                    outbound_items.push(
                        OutboundItem::result("goal_director", answer)
                            .with_lane("goal_director")
                            .with_burst(burst_id.to_string())
                            .with_facts(facts)
                            .with_title(format!("Goal Director ({topic})")),
                    );
                }
                RouteAction::RoutedGeneral { question } => {
                    let ctx_dump = global_context.render_for_prompt();
                    let answer = if let Some(speaker) = &self.responder {
                        let configured_model = speaker.resolved_model_name(SLOT_LANE_Q);
                        let _ = self.events.send(CategorizerEvent::ResponderStarted {
                            call_id: call_id.clone(),
                            burst_id: burst_id.clone(),
                            lane: "general".to_string(),
                            project_id: None,
                            model: configured_model.clone(),
                            uses_global_context: true,
                            input_preview: question.clone(),
                            context_preview: ctx_dump,
                        });
                        match speaker
                            .answer_general_with_events(
                                question,
                                global_context,
                                history_tail,
                                &call_id,
                                Some(&self.events),
                            )
                            .await
                        {
                            Ok(out) => {
                                let _ = self.events.send(CategorizerEvent::ResponderCompleted {
                                    call_id: call_id.clone(),
                                    burst_id: burst_id.clone(),
                                    lane: "general".to_string(),
                                    project_id: None,
                                    model: out.model.or(configured_model),
                                    input_tokens: out.input_tokens,
                                    output_tokens: out.output_tokens,
                                    output_preview: out.content.clone(),
                                });
                                out.content
                            }
                            Err(e) => {
                                let _ = self.events.send(CategorizerEvent::ResponderFailed {
                                    call_id: call_id.clone(),
                                    burst_id: burst_id.clone(),
                                    lane: "general".to_string(),
                                    project_id: None,
                                    model: configured_model,
                                    error: e.to_string(),
                                });
                                format!("Couldn't answer general question: {e}")
                            }
                        }
                    } else {
                        format!("General question routed to Q lane: {question}")
                    };
                    let facts = OutboundFacts::default()
                        .with_subject(question.clone())
                        .with_fact(answer.clone());
                    outbound_items.push(
                        OutboundItem::result("general_q", answer)
                            .with_lane("general")
                            .with_burst(burst_id.to_string())
                            .with_facts(facts)
                            .with_title("General Q Answer"),
                    );
                }
                RouteAction::RoutedUnsure {
                    reason,
                    directive,
                    clarification_question,
                } => {
                    let categorizer_draft = clarification_question
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let prompt_msg = if let Some(speaker) = &self.responder {
                        let configured_model = speaker.resolved_model_name(SLOT_LANE_UNSURE);
                        let enriched_reason = match categorizer_draft {
                            Some(draft) => format!("{reason} (categorizer draft hint: {draft})"),
                            None => reason.clone(),
                        };
                        let _ = self.events.send(CategorizerEvent::ResponderStarted {
                            call_id: call_id.clone(),
                            burst_id: burst_id.clone(),
                            lane: "unsure".to_string(),
                            project_id: None,
                            model: configured_model.clone(),
                            uses_global_context: true,
                            input_preview: directive.clone(),
                            context_preview: global_context.render_for_prompt(),
                        });
                        match speaker
                            .draft_clarification_with_events(
                                &enriched_reason,
                                directive,
                                global_context,
                                history_tail,
                                &call_id,
                                Some(&self.events),
                            )
                            .await
                        {
                            Ok(out) => {
                                let _ = self.events.send(CategorizerEvent::ResponderCompleted {
                                    call_id: call_id.clone(),
                                    burst_id: burst_id.clone(),
                                    lane: "unsure".to_string(),
                                    project_id: None,
                                    model: out.model.or(configured_model),
                                    input_tokens: out.input_tokens,
                                    output_tokens: out.output_tokens,
                                    output_preview: out.content.clone(),
                                });
                                out.content
                            }
                            Err(e) => {
                                let _ = self.events.send(CategorizerEvent::ResponderFailed {
                                    call_id: call_id.clone(),
                                    burst_id: burst_id.clone(),
                                    lane: "unsure".to_string(),
                                    project_id: None,
                                    model: configured_model,
                                    error: e.to_string(),
                                });
                                categorizer_draft
                                    .map(str::to_string)
                                    .unwrap_or_else(|| {
                                        format!("Could you clarify before I make changes? ({reason})")
                                    })
                            }
                        }
                    } else {
                        categorizer_draft
                            .map(str::to_string)
                            .unwrap_or_else(|| {
                                format!("Could you clarify before I proceed? ({reason})")
                            })
                    };
                    let facts = OutboundFacts::default()
                        .with_subject(directive.clone())
                        .with_fact("Nothing has been queued yet.")
                        .with_question(prompt_msg.clone());
                    outbound_items.push(
                        OutboundItem::question("lookback_ai", prompt_msg)
                            .with_lane("unsure")
                            .with_burst(burst_id.to_string())
                            .with_requires_reply(true)
                            .with_facts(facts)
                            .with_title("Clarification Question"),
                    );
                }
                RouteAction::DroppedFluff { .. } => {
                    // Pure conversational filler stays quiet rather than spamming the chat.
                }
            }
        }

        if outbound_items.is_empty() {
            return Ok(Vec::new());
        }

        // SINGLE ENFORCED DELIVERY PATH: every outbound update goes exclusively onto `OutboundChatBus`.
        // `BurstPipeline` has zero direct write access to assistant Chat history.
        for item in outbound_items {
            self.outbound_bus
                .publish(item.with_destination(destination.clone()))
                .await?;
        }

        if !self.flush_bus_per_burst {
            return Ok(Vec::new());
        }

        // Standalone unit-test mode (internal bus with 0ms quiet window): flush through the bus and
        // surface bus deliveries as `AssistantReply` records.
        let deliveries = self.outbound_bus.flush_now().await;
        let mut replies = Vec::with_capacity(deliveries.len());
        for d in deliveries {
            let reply = AssistantReply {
                message_id: d.message_id.clone(),
                seq: d.seq,
                lane: d.lane.clone(),
                project_id: d.project_id.clone(),
                content: d.content.clone(),
            };
            let _ = self.events.send(CategorizerEvent::AssistantReplied {
                burst_id: burst_id.clone(),
                message_id: reply.message_id.clone(),
                seq: reply.seq,
                lane: reply.lane.clone(),
                project_id: reply.project_id.clone(),
                content: reply.content.clone(),
            });
            replies.push(reply);
        }

        Ok(replies)
    }

    /// Route a single clause deterministically.
    ///
    /// Returns `(action, already_emitted)` pairs. For `NewProject`, `ClauseRouted` is emitted
    /// strictly BEFORE `ProjectRegistry::register_project` so `ProjectUpserted` can never
    /// precede `BurstCategorized` / `ClauseRouted` on downstream event streams.
    async fn route_clause(
        &self,
        burst: &MessageBurst,
        clause: &CutClause,
        global_context: &GlobalProjectContext,
    ) -> Result<Vec<(RouteAction, bool)>> {
        let burst_id = &burst.id;
        // 1. Ambiguous clauses NEVER guess or mutate a project stack — send straight to `?`
        //    and ask a clarifying question in chat!
        if clause.confidence == ClauseConfidence::Ambiguous {
            return Ok(vec![(
                RouteAction::RoutedUnsure {
                    reason: if clause.reasoning.is_empty() {
                        "ambiguous target".to_string()
                    } else {
                        clause.reasoning.clone()
                    },
                    directive: clause.directive.clone(),
                    clarification_question: clause.clarification_question.clone(),
                },
                false,
            )]);
        }

        // 2. Pure fluff drops cleanly into the fluff bin.
        if clause.intent == ClauseIntent::Fluff {
            return Ok(vec![(
                RouteAction::DroppedFluff {
                    text: clause.directive.clone(),
                },
                false,
            )]);
        }

        match &clause.subject {
            ClauseSubject::SystemOps { topic } => Ok(vec![(
                RouteAction::HandledSystemOps {
                    topic: topic.clone(),
                    directive: clause.directive.clone(),
                },
                false,
            )]),

            ClauseSubject::GoalDirector { topic } => Ok(vec![(
                RouteAction::HandledGoalDirector {
                    topic: topic.clone(),
                    directive: clause.directive.clone(),
                },
                false,
            )]),

            ClauseSubject::General => Ok(vec![(
                RouteAction::RoutedGeneral {
                    question: clause.directive.clone(),
                },
                false,
            )]),

            ClauseSubject::Unsure { reason } => Ok(vec![(
                RouteAction::RoutedUnsure {
                    reason: reason.clone(),
                    directive: clause.directive.clone(),
                    clarification_question: clause.clarification_question.clone(),
                },
                false,
            )]),

            ClauseSubject::DiscoverProject { query } => {
                // STRICT INVARIANT: Discovery is 100% read-only and NEVER auto-adopts or mutates
                // `ProjectRegistry`. It only delegates to `ProjectDiscoverer` and returns minimal
                // candidate metadata for explicit user confirmation.
                let Some(discoverer) = self.project_discoverer.as_ref() else {
                    return Ok(vec![(
                        RouteAction::RoutedUnsure {
                            reason: format!(
                                "No read-only ProjectDiscoverer is configured to search for '{query}'."
                            ),
                            directive: clause.directive.clone(),
                            clarification_question: Some(format!(
                                "I don't have local project discovery enabled on this runtime — could you share the exact local folder path for `{query}` so I can adopt it?"
                            )),
                        },
                        false,
                    )]);
                };

                let (tracked_project_ids, tracked_repo_paths) = match self.registry.list_projects().await {
                    Ok(projects) => {
                        let ids = projects.iter().map(|p| p.id.to_string()).collect();
                        let paths = projects
                            .iter()
                            .filter_map(|p| {
                                p.properties
                                    .git_repo
                                    .as_acquired()
                                    .map(|b| b.path.clone())
                                    .or_else(|| {
                                        p.repo_path
                                            .as_ref()
                                            .map(|rp| rp.to_string_lossy().to_string())
                                    })
                            })
                            .collect();
                        (ids, paths)
                    }
                    Err(_) => (Vec::new(), Vec::new()),
                };

                let req = ProjectDiscoveryRequest {
                    query: query.clone(),
                    directive: clause.directive.clone(),
                    tracked_project_ids,
                    tracked_repo_paths,
                };
                let call_id = format!("disc-{burst_id}-{}", clause.index);
                let configured_model = discoverer.model_name().map(str::to_string);
                let _ = self.events.send(CategorizerEvent::ResponderStarted {
                    call_id: call_id.clone(),
                    burst_id: burst_id.clone(),
                    lane: "discovery".to_string(),
                    project_id: None,
                    model: configured_model.clone(),
                    uses_global_context: false,
                    input_preview: format!("discover '{query}'"),
                    context_preview: clause.directive.clone(),
                });

                match discoverer.discover(&req, Some(&self.events)).await {
                    Ok(result) => {
                        let _ = self.events.send(CategorizerEvent::ResponderCompleted {
                            call_id,
                            burst_id: burst_id.clone(),
                            lane: "discovery".to_string(),
                            project_id: None,
                            model: result.model.clone().or(configured_model),
                            input_tokens: result.input_tokens,
                            output_tokens: result.output_tokens,
                            output_preview: format!(
                                "Found {} candidate(s) for '{}' in {}",
                                result.candidates.len(),
                                result.query,
                                result.source
                            ),
                        });
                        Ok(vec![(
                            RouteAction::DiscoveredProjectCandidates {
                                query: result.query,
                                source: result.source,
                                candidates: result.candidates,
                                summary: result.summary,
                            },
                            false,
                        )])
                    }
                    Err(err) => {
                        let _ = self.events.send(CategorizerEvent::ResponderFailed {
                            call_id,
                            burst_id: burst_id.clone(),
                            lane: "discovery".to_string(),
                            project_id: None,
                            model: configured_model,
                            error: err.to_string(),
                        });
                        Ok(vec![(
                            RouteAction::RoutedUnsure {
                                reason: format!("Project discovery failed for '{query}': {err}"),
                                directive: clause.directive.clone(),
                                clarification_question: Some(format!(
                                    "I couldn't complete read-only discovery for `{query}` ({err}). Could you share the exact local folder path you'd like to adopt?"
                                )),
                            },
                            false,
                        )])
                    }
                }
            }

            ClauseSubject::NewProject {
                suggested_name,
                summary,
                repo_path,
            } => {
                // Hard safety guard: never blindly register placeholder project names!
                if is_placeholder_project_name(suggested_name) {
                    return Ok(vec![(
                        RouteAction::RoutedUnsure {
                            reason: "User asked to create a new project without providing a name."
                                .to_string(),
                            directive: clause.directive.clone(),
                            clarification_question: clause.clarification_question.clone().or_else(
                                || {
                                    Some(
                                        "Sure — what would you like to name the new project, and what will it be about?"
                                            .to_string(),
                                    )
                                },
                            ),
                        },
                        false,
                    )]);
                }

                // If an existing local repo/folder path was provided on the Burst Belt, verify & adopt it read-only!
                if let Some(raw_repo) = repo_path.as_deref().map(str::trim).filter(|s| !s.is_empty())
                {
                    let Some(adopter) = self.workspace_adopter.as_ref() else {
                        return Ok(vec![(
                            RouteAction::RoutedUnsure {
                                reason: format!(
                                    "No local WorkspaceAdopter is configured to verify '{raw_repo}'."
                                ),
                                directive: clause.directive.clone(),
                                clarification_question: Some(format!(
                                    "I see you want to adopt `{raw_repo}`, but local filesystem adoption isn't enabled on this runtime yet."
                                )),
                            },
                            false,
                        )]);
                    };

                    let report = match adopter.adopt_existing_repo(raw_repo).await {
                        Ok(r) => r,
                        Err(err) => {
                            return Ok(vec![(
                                RouteAction::RoutedUnsure {
                                    reason: format!("Failed to adopt local folder '{raw_repo}': {err}"),
                                    directive: clause.directive.clone(),
                                    clarification_question: Some(format!(
                                        "I couldn't adopt `{raw_repo}` ({err}). Could you double-check the folder path?"
                                    )),
                                },
                                false,
                            )]);
                        }
                    };

                    // Enrich summary with detected stack / README blurb if the user didn't give a rich description
                    let mut final_summary = summary.trim().to_string();
                    if final_summary.is_empty()
                        || final_summary.to_ascii_lowercase().starts_with("adopt ")
                        || final_summary.to_ascii_lowercase().starts_with("track ")
                    {
                        let parts: Vec<String> = [
                            report.detected_stack.clone(),
                            report.readme_summary.clone(),
                        ]
                        .into_iter()
                        .flatten()
                        .collect();
                        if !parts.is_empty() {
                            final_summary = parts.join(" · ");
                        }
                    }

                    let mut proj = Project::new(suggested_name.as_str(), suggested_name.as_str())
                        .with_summary(final_summary.as_str())
                        .with_repo_path(report.canonical_path.clone());
                    // Add the folder basename as an alias when the user picked a custom alias name
                    if let Some(base) = crate::types::schema::derive_project_name_from_path(&report.canonical_path)
                        && !base.eq_ignore_ascii_case(suggested_name)
                    {
                        proj = proj.with_aliases([base]);
                    }
                    let action = RouteAction::RegisteredProject {
                        project_id: proj.id.clone(),
                        name: proj.name.clone(),
                        summary: proj.summary.clone(),
                        adopted_repo_path: Some(report.canonical_path),
                        verified_git: report.verified_git,
                        branch: report.branch,
                        initialized_host_label: None,
                        initialized_workspace_path: None,
                        host_init_warning: None,
                    };
                    // Emit `ClauseRouted` BEFORE mutating `ProjectRegistry` so downstream logs
                    // always record `BurstCategorized` -> `ClauseRouted(new_project)` -> `ProjectUpserted`.
                    let _ = self.events.send(CategorizerEvent::ClauseRouted {
                        burst_id: burst_id.clone(),
                        clause: Box::new(clause.clone()),
                        action: Box::new(action.clone()),
                    });
                    let registered = self.registry.register_project(proj).await?;
                    self.registry
                        .bind_workspace(&registered.id, report.binding)
                        .await?;
                    return Ok(vec![(action, true)]);
                }

                let proj = Project::new(suggested_name.as_str(), suggested_name.as_str())
                    .with_summary(summary.as_str());
                let mut action = RouteAction::RegisteredProject {
                    project_id: proj.id.clone(),
                    name: proj.name.clone(),
                    summary: proj.summary.clone(),
                    adopted_repo_path: None,
                    verified_git: false,
                    branch: None,
                    initialized_host_label: None,
                    initialized_workspace_path: None,
                    host_init_warning: None,
                };
                // Emit `ClauseRouted` BEFORE mutating `ProjectRegistry` so downstream logs
                // always record `BurstCategorized` -> `ClauseRouted(new_project)` -> `ProjectUpserted`.
                let _ = self.events.send(CategorizerEvent::ClauseRouted {
                    burst_id: burst_id.clone(),
                    clause: Box::new(clause.clone()),
                    action: Box::new(action.clone()),
                });
                let registered = self.registry.register_project(proj).await?;

                // If the user explicitly requested a target cluster node on creation (via the Chat
                // Node picker or by naming a node such as "on archlinux"), initialize a real scratch
                // git workspace on that host immediately while keeping the project cluster-portable!
                if let Some(target_host) = resolve_explicit_new_project_target(
                    burst,
                    clause,
                    summary,
                    &global_context.nodes,
                ) && let Some(adopter) = self.workspace_adopter.as_ref()
                {
                    match adopter
                        .init_scratch_on_worker(registered.id.as_str(), &target_host)
                        .await
                    {
                        Ok(init) => {
                            if let RouteAction::RegisteredProject {
                                verified_git,
                                branch,
                                initialized_host_label,
                                initialized_workspace_path,
                                ..
                            } = &mut action
                            {
                                *verified_git = init.verified_git;
                                *branch = init.branch;
                                *initialized_host_label = Some(init.worker_label);
                                *initialized_workspace_path = Some(init.workspace_path);
                            }
                        }
                        Err(err) => {
                            if let RouteAction::RegisteredProject {
                                host_init_warning, ..
                            } = &mut action
                            {
                                *host_init_warning = Some(err);
                            }
                        }
                    }
                }

                Ok(vec![(action, true)])
            }

            ClauseSubject::Project { label } => {
                let Some(project) = self.registry.resolve_by_label(label).await? else {
                    return Ok(vec![(
                        RouteAction::RoutedUnsure {
                            reason: format!(
                                "categorizer referenced unknown project '{label}' not present in ProjectRegistry"
                            ),
                            directive: clause.directive.clone(),
                            clarification_question: clause.clarification_question.clone().or_else(
                                || {
                                    Some(format!(
                                        "I don't see a tracked project named `{label}` yet — should I create it as a new project, or did you mean an existing one?"
                                    ))
                                },
                            ),
                        },
                        false,
                    )]);
                };

                let target_id = clause.target_work_id.as_deref().map(WorkItemId::new);

                if self.project_organizer.is_some()
                    && matches!(
                        clause.intent,
                        ClauseIntent::NewWork
                            | ClauseIntent::Steer
                            | ClauseIntent::Amend
                            | ClauseIntent::Cancel
                    )
                {
                    return Ok(vec![(
                        RouteAction::DelegatedToProjectAgent {
                            project_id: project.id,
                            intent: clause.intent,
                            title: clause.title.clone(),
                            directive: clause.directive.clone(),
                            priority: clause.priority,
                            source_message_ids: clause.source_message_ids.clone(),
                            target_work_id: clause.target_work_id.clone(),
                        },
                        false,
                    )]);
                }

                match clause.intent {
                    ClauseIntent::NewWork => {
                        let item = self
                            .registry
                            .enqueue(
                                &project.id,
                                NewWorkItem::new(&clause.title, &clause.directive)
                                    .with_priority(clause.priority)
                                    .with_source_messages(clause.source_message_ids.clone()),
                            )
                            .await?;
                        Ok(vec![(
                            RouteAction::QueuedWork {
                                project_id: project.id,
                                work_item: item,
                            },
                            false,
                        )])
                    }

                    ClauseIntent::Steer => {
                        let stack = self.registry.project_stack(&project.id).await?;
                        if stack.is_idle() {
                            // No open work to steer yet -> queue as a new work item so direction is preserved!
                            let item = self
                                .registry
                                .enqueue(
                                    &project.id,
                                    NewWorkItem::new(&clause.title, &clause.directive)
                                        .with_priority(clause.priority)
                                        .with_source_messages(clause.source_message_ids.clone()),
                                )
                                .await?;
                            Ok(vec![(
                                RouteAction::QueuedWork {
                                    project_id: project.id,
                                    work_item: item,
                                },
                                false,
                            )])
                        } else {
                            let steered = self
                                .registry
                                .steer(
                                    &project.id,
                                    target_id.as_ref(),
                                    &clause.directive,
                                    clause.source_message_ids.clone(),
                                )
                                .await?;
                            Ok(vec![(
                                RouteAction::SteeredWork {
                                    project_id: project.id,
                                    work_item: steered,
                                    directive: clause.directive.clone(),
                                },
                                false,
                            )])
                        }
                    }

                    ClauseIntent::Amend => {
                        let stack = self.registry.project_stack(&project.id).await?;
                        let queued_target = target_id
                            .filter(|tid| stack.queued.iter().any(|w| &w.id == tid))
                            .or_else(|| stack.queued.first().map(|w| w.id.clone()));

                        if let Some(qid) = queued_target {
                            let amended = self
                                .registry
                                .amend_queued(
                                    &project.id,
                                    &qid,
                                    &clause.directive,
                                    Some(clause.title.clone()),
                                )
                                .await?;
                            Ok(vec![(
                                RouteAction::AmendedWork {
                                    project_id: project.id,
                                    work_item: amended,
                                },
                                false,
                            )])
                        } else if stack.active.is_some() {
                            let steered = self
                                .registry
                                .steer(
                                    &project.id,
                                    None,
                                    &clause.directive,
                                    clause.source_message_ids.clone(),
                                )
                                .await?;
                            Ok(vec![(
                                RouteAction::SteeredWork {
                                    project_id: project.id,
                                    work_item: steered,
                                    directive: clause.directive.clone(),
                                },
                                false,
                            )])
                        } else {
                            let item = self
                                .registry
                                .enqueue(
                                    &project.id,
                                    NewWorkItem::new(&clause.title, &clause.directive)
                                        .with_priority(clause.priority)
                                        .with_source_messages(clause.source_message_ids.clone()),
                                )
                                .await?;
                            Ok(vec![(
                                RouteAction::QueuedWork {
                                    project_id: project.id,
                                    work_item: item,
                                },
                                false,
                            )])
                        }
                    }

                    ClauseIntent::Cancel => {
                        let stack = self.registry.project_stack(&project.id).await?;
                        if stack.is_idle() {
                            Ok(vec![(
                                RouteAction::RoutedUnsure {
                                    reason: format!(
                                        "project '{}' has no active or queued work item to cancel",
                                        project.id
                                    ),
                                    directive: clause.directive.clone(),
                                    clarification_question: Some(format!(
                                        "`{}` currently has no active or queued tasks to cancel — did you mean a different project?",
                                        project.id
                                    )),
                                },
                                false,
                            )])
                        } else {
                            let cancelled = self
                                .registry
                                .cancel(&project.id, target_id.as_ref(), &clause.directive)
                                .await?;
                            Ok(vec![(
                                RouteAction::CancelledWork {
                                    project_id: project.id,
                                    work_item: cancelled,
                                    reason: clause.directive.clone(),
                                },
                                false,
                            )])
                        }
                    }

                    ClauseIntent::StatusCheck => {
                        let snap = self.registry.project_snapshot(&project.id).await?;
                        let summary = snap
                            .map(|s| s.render_compact())
                            .unwrap_or_else(|| format!("project '{}' idle", project.id));
                        Ok(vec![(
                            RouteAction::StatusAnswered {
                                project_id: project.id,
                                summary,
                            },
                            false,
                        )])
                    }

                    ClauseIntent::Question => Ok(vec![(
                        RouteAction::RoutedProjectQuestion {
                            project_id: project.id,
                            question: clause.directive.clone(),
                        },
                        false,
                    )]),

                    ClauseIntent::Fluff => Ok(vec![(
                        RouteAction::DroppedFluff {
                            text: clause.directive.clone(),
                        },
                        false,
                    )]),
                }
            }
        }
    }
}

fn format_discovery_confirmation_message(
    query: &str,
    source: &str,
    candidates: &[ProjectDiscoveryCandidate],
    summary: &str,
) -> String {
    if candidates.is_empty() {
        let note = summary.trim();
        if note.is_empty() {
            return format!(
                "Searched `{source}` for `{query}` and found no matching project folders. Nothing was adopted automatically — share an exact local path if you'd like to adopt one."
            );
        }
        return format!(
            "Searched `{source}` for `{query}`: {note}\n\nNothing was adopted automatically — share an exact local path if you'd like to adopt one."
        );
    }

    let mut lines = Vec::with_capacity(candidates.len() + 3);
    if candidates.len() == 1 {
        lines.push(format!(
            "Found 1 project candidate for `{query}` (source: `{source}`):"
        ));
    } else {
        lines.push(format!(
            "Found {} matching project candidates for `{query}` (source: `{source}`):",
            candidates.len()
        ));
    }
    for (idx, c) in candidates.iter().enumerate() {
        let git_tag = if c.is_git_repo {
            match c.branch.as_deref() {
                Some(b) if !b.is_empty() => format!("git:{b}"),
                _ => "git".to_string(),
            }
        } else {
            "folder".to_string()
        };
        let stack_tag = c
            .stack_hint
            .as_deref()
            .map(|s| format!(" · {s}"))
            .unwrap_or_default();
        lines.push(format!(
            "{}. `{}` — `{}` ({git_tag}{stack_tag})",
            idx + 1,
            c.name,
            c.path
        ));
    }
    if candidates.len() == 1 {
        lines.push(
            "Nothing was adopted automatically — confirm if you want me to adopt this folder."
                .to_string(),
        );
    } else {
        lines.push(
            "Nothing was adopted automatically — reply with which candidate (if any) you want me to adopt."
                .to_string(),
        );
    }
    lines.join("\n")
}

/// Resolve an explicit cluster node target requested during `NewProject` creation:
/// 1. Explicit `target_worker` metadata attached by the Chat Node picker (`!= "auto"`),
/// 2. Explicit mention of a known cluster node label/ID in `clause.directive` or `summary`
///    (e.g. `"on archlinux"`, `"arch linux"`, `"on ubuntu-wsl"`).
/// Returns `None` for normal machine-independent (`Auto`) project creation.
fn resolve_explicit_new_project_target(
    burst: &MessageBurst,
    clause: &CutClause,
    summary: &str,
    nodes: &[anvil_projects::ClusterNodeSummary],
) -> Option<String> {
    // 1. Explicit Chat composer target_worker metadata takes highest priority.
    for msg in burst.messages.iter().rev() {
        if let Some(raw) = msg
            .metadata
            .get("target_worker")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
        {
            return Some(raw.to_string());
        }
    }

    if nodes.is_empty() {
        return None;
    }

    // 2. Check whether the categorizer directive or summary explicitly names a known cluster node.
    let hay = format!("{} {}", clause.directive, summary).to_ascii_lowercase();
    let contains_token = |needle: &str| -> bool {
        let n = needle.trim().to_ascii_lowercase();
        if n.len() < 3 {
            return false;
        }
        let mut search_from = 0usize;
        while let Some(rel) = hay[search_from..].find(&n) {
            let start = search_from + rel;
            let end = start + n.len();
            let left_ok = start == 0
                || !hay[..start]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_ascii_alphanumeric());
            let right_ok = end == hay.len()
                || !hay[end..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric());
            if left_ok && right_ok {
                return true;
            }
            search_from = end;
        }
        false
    };

    for node in nodes {
        let lbl = node.label.trim();
        let nid = node.node_id.trim();
        if !lbl.is_empty() && contains_token(lbl) {
            return Some(lbl.to_string());
        }
        if !nid.is_empty() && contains_token(nid) {
            return Some(if lbl.is_empty() { nid } else { lbl }.to_string());
        }
        // Handle natural spaced phrasing such as "arch linux" -> "archlinux" or "ubuntu wsl" -> "ubuntu-wsl"
        if !lbl.is_empty() {
            let spaced = lbl.replace('-', " ");
            if spaced != lbl && contains_token(&spaced) {
                return Some(lbl.to_string());
            }
            if lbl.eq_ignore_ascii_case("archlinux") && contains_token("arch linux") {
                return Some(lbl.to_string());
            }
        }
    }

    None
}
