use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use anvil_messages::{HistoryStore, MessageBurst, StoredMessage};
use anvil_projects::{
    GlobalProjectContext, NewWorkItem, Project, ProjectId, ProjectRegistry, WorkItemId,
};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::discovery::{ProjectDiscoverer, ProjectDiscoveryCandidate, ProjectDiscoveryRequest};
use crate::error::Result;
use crate::goal_director::{GoalDirectorAgent, GoalDirectorRequest};
use crate::human_trier::{HumanTrierAgent, HumanTrierRequest};
use crate::quota_strategist::{QuotaStrategistAgent, QuotaStrategistRequest};
use crate::model_factory::{SLOT_LANE_Q, SLOT_LANE_UNSURE, project_manager_slot};
use crate::outbound::{
    ChatWidget, OutboundBatchConfig, OutboundChatBus, OutboundDestination, OutboundFacts,
    OutboundItem, PmQuestionProvenance, QuestionOptionWidget, QuestionPromptWidget,
    ReceiptActionKind, StackReceiptHint, StackReceiptVerifier, StructuredQuestionWidget,
};
use crate::ports::{BurstCategorizer, ClusterContextProvider, ResponseSpeaker, WorkspaceAdopter};
use crate::project_organizer::{ProjectOrganizeRequest, ProjectStackOrganizer};
use crate::responder::parse_clarification_response;
use crate::system_ops::{SystemOpsAgent, SystemOpsRequest};
use crate::types::{
    AssistantReply, CategorizerEvent, ClauseConfidence, ClauseIntent, ClauseSubject, CutBurst,
    CutClause, ProcessedBurst, RouteAction, is_placeholder_project_name,
};

/// Deterministic provenance for an open asking question sent by a specific project's Project
/// Manager (via `publish_update(kind="question", requires_reply=true)` or scheduled
/// `ScheduleTarget::AskProjectQuestion`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenPmQuestion {
    pub project_id: String,
    pub source_message_id: Option<String>,
    pub question_id: Option<String>,
    pub question: Option<String>,
    pub context_summary: Option<String>,
    pub choices: Vec<String>,
    /// True when the incoming burst explicitly referenced `reply_to_project_id` or
    /// `reply_to_message_id` metadata pointing at this PM question.
    pub explicit_reply: bool,
}

struct ProjectDelegationTail {
    turn_lock: Arc<tokio::sync::Mutex<()>>,
    done_rx: oneshot::Receiver<()>,
}

/// Pre-reserved FIFO ticket for one project's `DelegatedToProjectAgent` track in a burst.
/// Combines synchronously-chained arrival-order `oneshot` notifications with a per-project
/// `tokio::sync::Mutex` so:
/// - concurrent bursts targeting the SAME project strictly preserve FIFO arrival order and mutual
///   exclusion even if an intermediate burst is dropped or aborted while waiting, and
/// - dropping an unused or aborted ticket automatically wakes the next waiter (deadlock-free).
struct ProjectDelegationTicket {
    project_id: ProjectId,
    turn_lock: Arc<tokio::sync::Mutex<()>>,
    prev_done: Option<oneshot::Receiver<()>>,
    done_tx: Option<oneshot::Sender<()>>,
    tails: Arc<std::sync::Mutex<HashMap<ProjectId, ProjectDelegationTail>>>,
}

impl std::fmt::Debug for ProjectDelegationTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProjectDelegationTicket")
            .field("project_id", &self.project_id)
            .finish()
    }
}

struct ProjectDelegationGuard {
    // Declared FIRST so `_mutex_guard` drops and unlocks the mutex BEFORE `_ticket` drops and
    // signals the next queued burst on this project.
    _mutex_guard: tokio::sync::OwnedMutexGuard<()>,
    _ticket: ProjectDelegationTicket,
}

impl ProjectDelegationTicket {
    async fn acquire(mut self) -> ProjectDelegationGuard {
        if let Some(prev) = self.prev_done.take() {
            let _ = prev.await;
        }
        let mutex_guard = self.turn_lock.clone().lock_owned().await;
        ProjectDelegationGuard {
            _mutex_guard: mutex_guard,
            _ticket: self,
        }
    }
}

impl Drop for ProjectDelegationTicket {
    fn drop(&mut self) {
        // Wake the next burst waiting on this project first.
        let _ = self.done_tx.take();
        // Clean up the tail slot once no other live ticket/guard references this chain's mutex.
        if let Ok(mut map) = self.tails.lock()
            && map.get(&self.project_id).is_some_and(|t| {
                Arc::ptr_eq(&t.turn_lock, &self.turn_lock)
                    && Arc::strong_count(&t.turn_lock) <= 2
            })
        {
            map.remove(&self.project_id);
        }
    }
}

/// Output of Stage 1 ([`BurstPipeline::categorize_and_route`]): a categorized and deterministically
/// routed burst carrying pre-reserved per-project FIFO tickets so Stage 2
/// ([`BurstPipeline::execute_routed_burst`]) can execute concurrently across bursts without
/// head-of-line blocking independent projects or read-only questions.
#[derive(Debug)]
pub struct RoutedBurst {
    pub burst_id: anvil_messages::BurstId,
    pub destination: OutboundDestination,
    pub message_ids: Vec<String>,
    pub cut_burst: CutBurst,
    pub actions: Vec<RouteAction>,
    history_tail: Vec<StoredMessage>,
    global_context_mid: GlobalProjectContext,
    delegation_tickets: HashMap<ProjectId, ProjectDelegationTicket>,
}

impl RoutedBurst {
    /// Returns `true` when every routed clause is silent (e.g. `DroppedFluff`) and will not
    /// publish any outbound message.
    pub fn is_silent(&self) -> bool {
        self.actions
            .iter()
            .all(|a| matches!(a, RouteAction::DroppedFluff { .. }))
    }

    /// Concise status summary describing the active work of this routed burst for chat activity UI.
    pub fn activity_summary(&self) -> String {
        for action in &self.actions {
            match action {
                RouteAction::DelegatedToProjectAgent { project_id, .. } => {
                    return format!("Coordinating {project_id}");
                }
                RouteAction::RoutedProjectQuestion { project_id, .. } => {
                    return format!("Answering question ({project_id})");
                }
                RouteAction::HandledSystemOps { topic, .. } => {
                    return format!("System Ops ({topic})");
                }
                RouteAction::HandledGoalDirector { topic, .. } => {
                    return format!("Goal Director ({topic})");
                }
                RouteAction::HandledQuotaStrategist { topic, .. } => {
                    return format!("Quota Strategist ({topic})");
                }
                RouteAction::HandledHumanTrier { topic, .. } => {
                    return format!("Human Trier ({topic})");
                }
                RouteAction::RoutedGeneral { .. } => {
                    return "Answering question".to_string();
                }
                RouteAction::RoutedUnsure { .. } => {
                    return "Drafting clarification".to_string();
                }
                _ => {}
            }
        }
        "Responding".to_string()
    }
}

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
    quota_strategist_agent: Option<Arc<dyn QuotaStrategistAgent>>,
    human_trier_agent: Option<Arc<dyn HumanTrierAgent>>,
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
    /// Per-project FIFO serialization chain for `DelegatedToProjectAgent` across concurrent bursts.
    project_delegation_tails: Arc<std::sync::Mutex<HashMap<ProjectId, ProjectDelegationTail>>>,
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
                compose_timeout_ms: 20_000,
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
            quota_strategist_agent: None,
            human_trier_agent: None,
            cluster_context_provider: None,
            outbound_bus,
            flush_bus_per_burst: true,
            history,
            registry,
            events,
            history_tail_limit: 12,
            project_delegation_tails: Arc::new(std::sync::Mutex::new(HashMap::new())),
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

    /// Attach the Goal Director primitive agent gate (`goal_director`) for cross-project Global Goals.
    pub fn with_goal_director_agent(mut self, agent: Arc<dyn GoalDirectorAgent>) -> Self {
        self.goal_director_agent = Some(agent);
        self
    }

    /// Attach the dedicated Quota Strategist primitive agent gate (`quota_strategist`) for weekly
    /// quota pacing curves, project absorption tiers, soft priority shares, and QA/research/review
    /// dispatch & veto management.
    pub fn with_quota_strategist_agent(mut self, agent: Arc<dyn QuotaStrategistAgent>) -> Self {
        self.quota_strategist_agent = Some(agent);
        self
    }

    /// Attach the Human Trier QA harness (`human_trier`) for black-box human-like exploratory
    /// software testing that deploys rich Feedback Packets back to the target Project Manager.
    pub fn with_human_trier_agent(mut self, agent: Arc<dyn HumanTrierAgent>) -> Self {
        self.human_trier_agent = Some(agent);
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
    ///
    /// Runs Stage 1 (`categorize_and_route`) sequentially in arrival order so project creation,
    /// deterministic routing, and per-project FIFO tickets stay ordered, then spawns Stage 2
    /// (`execute_routed_burst`) concurrently so long-running PM turns never head-of-line block
    /// unrelated projects or read-only questions.
    pub fn spawn_consumer(
        &self,
        mut burst_rx: mpsc::UnboundedReceiver<MessageBurst>,
    ) -> JoinHandle<()> {
        let pipeline = self.clone();
        tokio::spawn(async move {
            let mut in_flight = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    maybe_burst = burst_rx.recv() => {
                        let Some(burst) = maybe_burst else {
                            break;
                        };
                        if let Ok(routed) = pipeline.categorize_and_route(&burst).await {
                            let pipe = pipeline.clone();
                            in_flight.spawn(async move {
                                let _ = pipe.execute_routed_burst(routed).await;
                            });
                        }
                    }
                    Some(_) = in_flight.join_next(), if !in_flight.is_empty() => {}
                }
            }
            while in_flight.join_next().await.is_some() {}
        })
    }

    fn reserve_project_delegation_ticket(
        &self,
        project_id: &ProjectId,
    ) -> ProjectDelegationTicket {
        let (done_tx, done_rx) = oneshot::channel();
        let mut map = self
            .project_delegation_tails
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (turn_lock, prev_done) = match map.remove(project_id) {
            Some(existing) => (existing.turn_lock, Some(existing.done_rx)),
            None => (Arc::new(tokio::sync::Mutex::new(())), None),
        };
        map.insert(
            project_id.clone(),
            ProjectDelegationTail {
                turn_lock: Arc::clone(&turn_lock),
                done_rx,
            },
        );
        ProjectDelegationTicket {
            project_id: project_id.clone(),
            turn_lock,
            prev_done,
            done_tx: Some(done_tx),
            tails: Arc::clone(&self.project_delegation_tails),
        }
    }

    /// Run Stage 1 of burst processing: categorize the [`MessageBurst`] via the LLM Categorizer
    /// (or deterministic PM reply fast-path), deterministically route every clause onto
    /// `ProjectRegistry`, and reserve per-project FIFO tickets for any `DelegatedToProjectAgent`
    /// clauses.
    ///
    /// Callers can invoke this sequentially per burst arrival and then spawn
    /// [`BurstPipeline::execute_routed_burst`] concurrently so unrelated projects and read-only
    /// questions never block behind an in-flight Project Manager turn.
    pub async fn categorize_and_route(&self, burst: &MessageBurst) -> Result<RoutedBurst> {
        let categorizer_model = self.categorizer.resolved_model_name();
        let active_dest = burst
            .messages
            .last()
            .map(|m| OutboundDestination::from_key(m.destination()))
            .unwrap_or(OutboundDestination::LocalChat);
        let active_dest_key = active_dest.key();
        let burst_message_ids: Vec<String> =
            burst.messages.iter().map(|m| m.id.to_string()).collect();

        let _ = self.events.send(CategorizerEvent::CategorizationStarted {
            burst_id: burst.id.clone(),
            model: categorizer_model.clone(),
            message_count: burst.len(),
            preview: burst.coalesced_text(),
            destination: Some(active_dest_key.clone()),
            message_ids: burst_message_ids.clone(),
        });

        let history_tail = self
            .history
            .recent_for_destination(&active_dest_key, self.history_tail_limit)
            .await?;
        let mut global_context = self.registry.global_context().await?;
        if let Some(ref provider) = self.cluster_context_provider {
            global_context.nodes = provider.cluster_nodes().await;
            global_context.quota_summary = provider.quota_summary().await;
        }

        // Deterministic PM asking-question re-routing FIRST:
        // 1. If EVERY message in the burst carries explicit reply metadata (`reply_to_message_id` /
        //    `reply_to_project_id` / `reply_context`), build deterministic per-target clause(s) so
        //    even rapid back-to-back answers to DIFFERENT project queries in the same burst route
        //    100% deterministically to their exact asking projects without cross-contamination.
        // 2. Otherwise, if a single project's PM explicitly sent the immediately preceding open
        //    asking question, route deterministically straight back to that project's PM without
        //    waiting for LLM guesswork.
        let explicit_multi =
            build_explicit_multi_reply_cut_burst(burst, &history_tail, &global_context);
        let open_pm_question = if explicit_multi.is_some() {
            None
        } else {
            detect_open_pm_question(burst, &history_tail, &global_context)
        };
        let mut cut_burst = if let Some(cb) = explicit_multi {
            cb
        } else if let Some(ref open_q) = open_pm_question
            && should_fast_path_deterministic_pm_reply(burst, open_q, &global_context)
        {
            build_deterministic_pm_reply_cut_burst(burst, open_q)
        } else {
            match self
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
                        destination: Some(active_dest_key.clone()),
                        message_ids: burst_message_ids.clone(),
                    });
                    return Err(err);
                }
            }
        };

        // Post-categorizer deterministic provenance assist:
        // If we fell back to LLM deduction while an unambiguous single-project PM question was
        // open, promote any `Unsure`/`Ambiguous`/`Fluff` clause that isn't targeting another
        // project or non-project gate back to the asking PM, and attach original question context
        // onto clauses targeting that PM.
        if let Some(ref open_q) = open_pm_question
            && cut_burst.model != "deterministic-pm-question-router"
        {
            apply_pm_question_provenance_to_cut_burst(&mut cut_burst, open_q, &global_context);
        }

        // Guard against duplicate Human Trier dispatches in the same burst: if a burst already
        // routes a `NewProject` or `Project` clause for project `P` that mentions Human Trier / QA
        // review, drop any redundant parallel `HumanTrier` clause targeting `P` so the PM owns
        // stack queueing + `dispatch_human_trier` cleanly without running two parallel QA sessions.
        dedup_redundant_human_trier_clauses(&mut cut_burst);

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
            global_context_mid.quota_summary = provider.quota_summary().await;
        }

        // Reserve per-project FIFO tickets synchronously before Stage 2 is spawned so concurrent
        // bursts targeting the SAME project never overtake each other while distinct projects and
        // read-only questions run fully in parallel.
        let mut delegation_tickets = HashMap::new();
        for action in &actions {
            if let RouteAction::DelegatedToProjectAgent { project_id, .. } = action
                && !delegation_tickets.contains_key(project_id)
            {
                let ticket = self.reserve_project_delegation_ticket(project_id);
                delegation_tickets.insert(project_id.clone(), ticket);
            }
        }

        Ok(RoutedBurst {
            burst_id: burst.id.clone(),
            destination: active_dest,
            message_ids: burst_message_ids,
            cut_burst,
            actions,
            history_tail,
            global_context_mid,
            delegation_tickets,
        })
    }

    /// Run Stage 2 of burst processing: execute all routed responder / PM / ops / Q&A lanes for
    /// a [`RoutedBurst`] and publish outbound updates onto `OutboundChatBus`.
    pub async fn execute_routed_burst(&self, routed: RoutedBurst) -> Result<ProcessedBurst> {
        let RoutedBurst {
            burst_id,
            destination,
            message_ids,
            cut_burst,
            actions,
            history_tail,
            global_context_mid,
            delegation_tickets,
        } = routed;

        // Build real outbound assistant replies / invoke tool-calling Project Organizer & System Ops Agents,
        // and publish onto OutboundChatBus (or persist verbatim to `HistoryStore`).
        let replies = self
            .emit_outbound_replies(
                &burst_id,
                &destination,
                &message_ids,
                &actions,
                &history_tail,
                &global_context_mid,
                delegation_tickets,
            )
            .await?;

        let mut global_context_after = self.registry.global_context().await?;
        if let Some(ref provider) = self.cluster_context_provider {
            global_context_after.nodes = provider.cluster_nodes().await;
            global_context_after.quota_summary = provider.quota_summary().await;
        }

        Ok(ProcessedBurst {
            cut_burst,
            actions,
            replies,
            global_context_after,
        })
    }

    /// Run one [`MessageBurst`] through the real LLM Categorizer, then deterministically route
    /// every extracted clause onto `ProjectRegistry` (building project stacks / todo queues).
    pub async fn process_burst(&self, burst: &MessageBurst) -> Result<ProcessedBurst> {
        let routed = self.categorize_and_route(burst).await?;
        self.execute_routed_burst(routed).await
    }

    async fn publish_outbound_item(
        &self,
        destination: &OutboundDestination,
        message_ids: &[String],
        item: OutboundItem,
    ) -> Result<()> {
        let item = if item.source_message_ids.is_empty() && !message_ids.is_empty() {
            item.with_source_message_ids(message_ids.to_vec())
        } else {
            item
        };
        self.outbound_bus
            .publish(item.with_destination(destination.clone()))
            .await?;
        Ok(())
    }

    async fn emit_outbound_replies(
        &self,
        burst_id: &anvil_messages::BurstId,
        destination: &OutboundDestination,
        message_ids: &[String],
        actions: &[RouteAction],
        history_tail: &[StoredMessage],
        global_context: &GlobalProjectContext,
        mut delegation_tickets: HashMap<ProjectId, ProjectDelegationTicket>,
    ) -> Result<Vec<AssistantReply>> {
        // Group `DelegatedToProjectAgent` actions per project so same-project mutations stay
        // strictly FIFO-serialized (both within a burst and across concurrent bursts via
        // `ProjectDelegationTicket`), while distinct projects and ALL read-only / non-mutating
        // tracks (`RoutedProjectQuestion`, `RoutedGeneral`, `HandledSystemOps`, etc.) execute
        // in parallel and stream onto `OutboundChatBus` as soon as each track finishes.
        let mut delegated_by_project: BTreeMap<ProjectId, Vec<usize>> = BTreeMap::new();
        let mut independent_indices: Vec<usize> = Vec::new();
        for (action_idx, action) in actions.iter().enumerate() {
            if let RouteAction::DelegatedToProjectAgent { project_id, .. } = action {
                delegated_by_project
                    .entry(project_id.clone())
                    .or_default()
                    .push(action_idx);
            } else {
                independent_indices.push(action_idx);
            }
        }

        let total_tracks = delegated_by_project.len() + independent_indices.len();
        if total_tracks == 0 {
            return Ok(Vec::new());
        }

        let mut collected: Vec<(usize, OutboundItem)> = Vec::new();

        if total_tracks == 1 {
            if let Some((project_id, indices)) = delegated_by_project.into_iter().next() {
                let _guard = match delegation_tickets.remove(&project_id) {
                    Some(ticket) => Some(ticket.acquire().await),
                    None => None,
                };
                for action_idx in indices {
                    if let Some(item) = self
                        .execute_action_item(
                            action_idx,
                            &actions[action_idx],
                            burst_id,
                            destination,
                            message_ids,
                            history_tail,
                            global_context,
                        )
                        .await
                    {
                        if !self.flush_bus_per_burst {
                            self.publish_outbound_item(destination, message_ids, item)
                                .await?;
                        } else {
                            collected.push((action_idx, item));
                        }
                    }
                }
            } else if let Some(action_idx) = independent_indices.into_iter().next() {
                if let Some(item) = self
                    .execute_action_item(
                        action_idx,
                        &actions[action_idx],
                        burst_id,
                        destination,
                        message_ids,
                        history_tail,
                        global_context,
                    )
                    .await
                {
                    if !self.flush_bus_per_burst {
                        self.publish_outbound_item(destination, message_ids, item)
                            .await?;
                    } else {
                        collected.push((action_idx, item));
                    }
                }
            }
        } else {
            let mut join_set: tokio::task::JoinSet<Result<Vec<(usize, OutboundItem)>>> =
                tokio::task::JoinSet::new();

            for (project_id, indices) in delegated_by_project {
                let pipe = self.clone();
                let ticket = delegation_tickets.remove(&project_id);
                let burst_id_c = burst_id.clone();
                let dest_c = destination.clone();
                let msg_ids = message_ids.to_vec();
                let hist = history_tail.to_vec();
                let global_c = global_context.clone();
                let slice: Vec<(usize, RouteAction)> = indices
                    .into_iter()
                    .map(|idx| (idx, actions[idx].clone()))
                    .collect();
                join_set.spawn(async move {
                    let _guard = match ticket {
                        Some(t) => Some(t.acquire().await),
                        None => None,
                    };
                    let mut out = Vec::new();
                    for (action_idx, action) in slice {
                        if let Some(item) = pipe
                            .execute_action_item(
                                action_idx,
                                &action,
                                &burst_id_c,
                                &dest_c,
                                &msg_ids,
                                &hist,
                                &global_c,
                            )
                            .await
                        {
                            if !pipe.flush_bus_per_burst {
                                pipe.publish_outbound_item(&dest_c, &msg_ids, item).await?;
                            } else {
                                out.push((action_idx, item));
                            }
                        }
                    }
                    Ok(out)
                });
            }

            for action_idx in independent_indices {
                let pipe = self.clone();
                let action = actions[action_idx].clone();
                let burst_id_c = burst_id.clone();
                let dest_c = destination.clone();
                let msg_ids = message_ids.to_vec();
                let hist = history_tail.to_vec();
                let global_c = global_context.clone();
                join_set.spawn(async move {
                    let mut out = Vec::new();
                    if let Some(item) = pipe
                        .execute_action_item(
                            action_idx,
                            &action,
                            &burst_id_c,
                            &dest_c,
                            &msg_ids,
                            &hist,
                            &global_c,
                        )
                        .await
                    {
                        if !pipe.flush_bus_per_burst {
                            pipe.publish_outbound_item(&dest_c, &msg_ids, item).await?;
                        } else {
                            out.push((action_idx, item));
                        }
                    }
                    Ok(out)
                });
            }

            while let Some(joined) = join_set.join_next().await {
                if let Ok(track_res) = joined {
                    let entries = track_res?;
                    collected.extend(entries);
                }
            }
        }

        if !self.flush_bus_per_burst {
            return Ok(Vec::new());
        }

        if collected.is_empty() {
            return Ok(Vec::new());
        }

        collected.sort_by_key(|(idx, _)| *idx);
        for (_, item) in collected {
            self.publish_outbound_item(destination, message_ids, item)
                .await?;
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

    #[allow(clippy::too_many_arguments)]
    async fn execute_action_item(
        &self,
        action_idx: usize,
        action: &RouteAction,
        burst_id: &anvil_messages::BurstId,
        destination: &OutboundDestination,
        message_ids: &[String],
        history_tail: &[StoredMessage],
        global_context: &GlobalProjectContext,
    ) -> Option<OutboundItem> {
        let mut outbound_items: Vec<OutboundItem> = Vec::with_capacity(1);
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
                    let mut discovery_item = OutboundItem::question("discovery_ai", content)
                        .with_lane("discovery")
                        .with_burst(burst_id.to_string())
                        .with_requires_reply(true)
                        .with_title(format!("Project discovery: {query}"));
                    if !candidates.is_empty() {
                        let prompt_id = format!(
                            "qprompt-{}",
                            &uuid::Uuid::new_v4().simple().to_string()[..12]
                        );
                        let mut options: Vec<QuestionOptionWidget> = candidates
                            .iter()
                            .enumerate()
                            .take(6)
                            .map(|(idx, c)| {
                                let git_tag = if c.is_git_repo {
                                    match c.branch.as_deref() {
                                        Some(b) if !b.is_empty() => format!("git:{b}"),
                                        _ => "git".to_string(),
                                    }
                                } else {
                                    "folder".to_string()
                                };
                                QuestionOptionWidget {
                                    label: c.name.clone(),
                                    description: Some(format!("{} ({git_tag})", c.path)),
                                    recommended: idx == 0 && candidates.len() == 1,
                                }
                            })
                            .collect();
                        options.push(QuestionOptionWidget {
                            label: "Don't adopt any of these".to_string(),
                            description: Some("Leave project list unchanged".to_string()),
                            recommended: false,
                        });
                        let flat_choices: Vec<String> =
                            options.iter().map(|o| o.label.clone()).collect();
                        facts = facts
                            .with_question_id(prompt_id.clone())
                            .with_choices(flat_choices);
                        let widget = QuestionPromptWidget {
                            prompt_id,
                            source: "anvil_agent".to_string(),
                            title: format!("Adopt folder for \"{query}\"?"),
                            summary: Some(format!("Found {} matching candidate(s) in {source}.", candidates.len())),
                            project_id: None,
                            harness: None,
                            worker_id: None,
                            thread_id: None,
                            destination: Some(destination.key()),
                            topic_key: Some(format!(
                                "discovery:{}",
                                query
                                    .trim()
                                    .to_ascii_lowercase()
                                    .chars()
                                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                                    .collect::<String>()
                                    .trim_matches('-')
                            )),
                            fingerprint: None,
                            superseded_by: None,
                            questions: vec![StructuredQuestionWidget {
                                id: "adopt_candidate".to_string(),
                                header: Some("Folder".to_string()),
                                question: if candidates.len() == 1 {
                                    "Which folder should I adopt?".to_string()
                                } else {
                                    "Choose a candidate folder to adopt (or type another path):".to_string()
                                },
                                options,
                                multi_select: false,
                                allow_other: true,
                                is_secret: false,
                            }],
                            status: "pending".to_string(),
                            answers: Vec::new(),
                            resolved_by: None,
                            created_at: chrono::Utc::now(),
                            resolved_at: None,
                            product_spec_change: None,
                        };
                        discovery_item = discovery_item.with_widget(ChatWidget::QuestionPrompt(widget));
                    }
                    outbound_items.push(discovery_item.with_facts(facts));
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
                        live_global.quota_summary = provider.quota_summary().await;
                    } else {
                        if live_global.nodes.is_empty() {
                            live_global.nodes = global_context.nodes.clone();
                        }
                        if live_global.quota_summary.is_none() {
                            live_global.quota_summary = global_context.quota_summary.clone();
                        }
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
                                let _ = self.events.send(CategorizerEvent::ContextMeasured {
                                    call_id: call_id.clone(),
                                    lane: "project".to_string(),
                                    project_id: Some(project_id.to_string()),
                                    cached_input_tokens: out.cached_input_tokens,
                                    uncached_input_tokens: out.uncached_input_tokens,
                                    context_report_json: out.context_report_json,
                                    latency_json: None,
                                });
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
                                    destination: Some(destination.key()),
                                    message_ids: message_ids.to_vec(),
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
                    let deep_out = if let Some(provider) = &self.cluster_context_provider {
                        let _ = self.events.send(CategorizerEvent::ResponderStarted {
                            call_id: call_id.clone(),
                            burst_id: burst_id.clone(),
                            lane: "project".to_string(),
                            project_id: Some(project_id.to_string()),
                            model: self
                                .responder
                                .as_ref()
                                .and_then(|s| s.resolved_model_name(&project_manager_slot(project_id.as_str()))),
                            uses_global_context: false,
                            input_preview: question.clone(),
                            context_preview: format!(
                                "Deep read-only DB & live diagnostics investigation for `{project_id}`"
                            ),
                        });
                        provider
                            .investigate_project_question(project_id.as_str(), question, history_tail)
                            .await
                    } else {
                        None
                    };
                    let answer = if let Some(out) = deep_out {
                        let cached = out.cached_input_tokens.min(out.input_tokens);
                        let _ = self.events.send(CategorizerEvent::ContextMeasured {
                            call_id: call_id.clone(),
                            lane: "project".to_string(),
                            project_id: Some(project_id.to_string()),
                            cached_input_tokens: cached,
                            uncached_input_tokens: out.input_tokens.saturating_sub(cached),
                            context_report_json: None,
                            latency_json: None,
                        });
                        let _ = self.events.send(CategorizerEvent::ResponderCompleted {
                            call_id: call_id.clone(),
                            burst_id: burst_id.clone(),
                            lane: "project".to_string(),
                            project_id: Some(project_id.to_string()),
                            model: out.model,
                            input_tokens: out.input_tokens,
                            output_tokens: out.output_tokens,
                            output_preview: out.content.clone(),
                        });
                        out.content
                    } else if let Some(speaker) = &self.responder {
                        let mut plinth_text = match self.registry.project_plinth(project_id, 1500, 3).await {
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
                        if let Some(provider) = &self.cluster_context_provider
                            && let Some(live_diag) = provider.project_live_diagnostics(project_id.as_str()).await
                            && !live_diag.trim().is_empty()
                        {
                            plinth_text.push_str("\n\n");
                            plinth_text.push_str(live_diag.trim());
                        }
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
                                let cached = out.cached_input_tokens.min(out.input_tokens);
                                let _ = self.events.send(CategorizerEvent::ContextMeasured {
                                    call_id: call_id.clone(),
                                    lane: "project".to_string(),
                                    project_id: Some(project_id.to_string()),
                                    cached_input_tokens: cached,
                                    uncached_input_tokens: out.input_tokens.saturating_sub(cached),
                                    context_report_json: None,
                                    latency_json: None,
                                });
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
                                    destination: Some(destination.key()),
                                    message_ids: message_ids.to_vec(),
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
                            project_id: None,
                            topic: topic.clone(),
                            directive: directive.clone(),
                            history_tail: history_tail.to_vec(),
                            global_context: global_context.clone(),
                        };
                        match ops_agent.handle(req, Some(&self.events)).await {
                            Ok(out) => {
                                let cached = out.cached_input_tokens.min(out.input_tokens);
                                let _ = self.events.send(CategorizerEvent::ContextMeasured {
                                    call_id: call_id.clone(),
                                    lane: "system_ops".to_string(),
                                    project_id: None,
                                    cached_input_tokens: cached,
                                    uncached_input_tokens: out.input_tokens.saturating_sub(cached),
                                    context_report_json: None,
                                    latency_json: None,
                                });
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
                                    destination: Some(destination.key()),
                                    message_ids: message_ids.to_vec(),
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
                                let cached = out.cached_input_tokens.min(out.input_tokens);
                                let _ = self.events.send(CategorizerEvent::ContextMeasured {
                                    call_id: call_id.clone(),
                                    lane: "goal_director".to_string(),
                                    project_id: None,
                                    cached_input_tokens: cached,
                                    uncached_input_tokens: out.input_tokens.saturating_sub(cached),
                                    context_report_json: None,
                                    latency_json: None,
                                });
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
                                    destination: Some(destination.key()),
                                    message_ids: message_ids.to_vec(),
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
                RouteAction::HandledQuotaStrategist { topic, directive } => {
                    let ctx_dump = global_context.render_for_prompt();
                    let answer = if let Some(qs_agent) = &self.quota_strategist_agent {
                        let configured_model = qs_agent.resolved_model_name();
                        let _ = self.events.send(CategorizerEvent::ResponderStarted {
                            call_id: call_id.clone(),
                            burst_id: burst_id.clone(),
                            lane: "quota_strategist".to_string(),
                            project_id: None,
                            model: configured_model.clone(),
                            uses_global_context: true,
                            input_preview: format!("[{topic}] {directive}"),
                            context_preview: ctx_dump,
                        });
                        let req = QuotaStrategistRequest {
                            call_id: call_id.clone(),
                            burst_id: burst_id.clone(),
                            topic: topic.clone(),
                            directive: directive.clone(),
                            history_tail: history_tail.to_vec(),
                            global_context: global_context.clone(),
                        };
                        match qs_agent.handle(req, Some(&self.events)).await {
                            Ok(out) => {
                                let cached = out.cached_input_tokens.min(out.input_tokens);
                                let _ = self.events.send(CategorizerEvent::ContextMeasured {
                                    call_id: call_id.clone(),
                                    lane: "quota_strategist".to_string(),
                                    project_id: None,
                                    cached_input_tokens: cached,
                                    uncached_input_tokens: out.input_tokens.saturating_sub(cached),
                                    context_report_json: None,
                                    latency_json: None,
                                });
                                let _ = self.events.send(CategorizerEvent::ResponderCompleted {
                                    call_id: call_id.clone(),
                                    burst_id: burst_id.clone(),
                                    lane: "quota_strategist".to_string(),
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
                                    lane: "quota_strategist".to_string(),
                                    project_id: None,
                                    model: configured_model,
                                    error: e.to_string(),
                                    destination: Some(destination.key()),
                                    message_ids: message_ids.to_vec(),
                                });
                                format!("Quota Strategist failed while handling `{topic}`: {e}")
                            }
                        }
                    } else {
                        format!(
                            "Quota Strategist (`{topic}`) is not configured on this runtime yet — received: {directive}"
                        )
                    };
                    let facts = OutboundFacts::default()
                        .with_subject(format!("Quota Strategist ({topic})"))
                        .with_fact(answer.clone());
                    outbound_items.push(
                        OutboundItem::result("quota_strategist", answer)
                            .with_lane("quota_strategist")
                            .with_burst(burst_id.to_string())
                            .with_facts(facts)
                            .with_title(format!("Quota Strategist ({topic})")),
                    );
                }
                RouteAction::HandledHumanTrier {
                    project_id,
                    topic,
                    directive,
                } => {
                    let pid_str = project_id.as_ref().map(ToString::to_string);
                    let answer = if let Some(trier_agent) = &self.human_trier_agent {
                        let req = HumanTrierRequest {
                            call_id: call_id.clone(),
                            burst_id: burst_id.clone(),
                            reply_context: Some((destination.key(), message_ids.to_vec())),
                            project_id: pid_str.clone(),
                            topic: topic.clone(),
                            directive: directive.clone(),
                            target_url: extract_first_http_url(directive),
                            launch_hint: None,
                            target_node: None,
                            focus_areas: Vec::new(),
                            question: None,
                            work_ids: Vec::new(),
                            harness_override: None,
                            model_override: None,
                            profile_id: Some(anvil_projects::BUILTIN_HUMAN_TRIER_PROFILE_ID.to_string()),
                            persona_name: None,
                            persona_instructions: None,
                            origin: None,
                            auto_deploy_feedback_packet: true,
                            history_tail: history_tail.to_vec(),
                            global_context: global_context.clone(),
                        };
                        match trier_agent.handle(req, Some(&self.events)).await {
                            Ok(out) => out.content,
                            Err(e) => format!("Human Trier failed while testing `{topic}`: {e}"),
                        }
                    } else {
                        format!(
                            "Human Trier (`{topic}`) is not configured on this runtime yet — received: {directive}"
                        )
                    };
                    let facts = OutboundFacts::default()
                        .with_subject(format!("Human Trier ({topic})"))
                        .with_fact(answer.clone());
                    let mut ob = OutboundItem::result("human_trier", answer)
                        .with_lane("human_trier")
                        .with_burst(burst_id.to_string())
                        .with_facts(facts)
                        .with_title(format!("Human Trier ({topic})"));
                    if let Some(pid) = pid_str {
                        ob = ob.with_project(pid);
                    }
                    outbound_items.push(ob);
                }
                RouteAction::RoutedGeneral { question } => {
                    let ctx_dump = global_context.render_for_prompt();
                    let deep_general = if looks_like_deep_runtime_question(question)
                        && let Some(provider) = &self.cluster_context_provider
                    {
                        let _ = self.events.send(CategorizerEvent::ResponderStarted {
                            call_id: call_id.clone(),
                            burst_id: burst_id.clone(),
                            lane: "general".to_string(),
                            project_id: None,
                            model: self
                                .responder
                                .as_ref()
                                .and_then(|s| s.resolved_model_name(SLOT_LANE_Q)),
                            uses_global_context: true,
                            input_preview: question.clone(),
                            context_preview: "Deep read-only DB & live cluster investigation".to_string(),
                        });
                        provider
                            .investigate_general_question(question, history_tail)
                            .await
                    } else {
                        None
                    };
                    let answer = if let Some(out) = deep_general {
                        let cached = out.cached_input_tokens.min(out.input_tokens);
                        let _ = self.events.send(CategorizerEvent::ContextMeasured {
                            call_id: call_id.clone(),
                            lane: "general".to_string(),
                            project_id: None,
                            cached_input_tokens: cached,
                            uncached_input_tokens: out.input_tokens.saturating_sub(cached),
                            context_report_json: None,
                            latency_json: None,
                        });
                        let _ = self.events.send(CategorizerEvent::ResponderCompleted {
                            call_id: call_id.clone(),
                            burst_id: burst_id.clone(),
                            lane: "general".to_string(),
                            project_id: None,
                            model: out.model,
                            input_tokens: out.input_tokens,
                            output_tokens: out.output_tokens,
                            output_preview: out.content.clone(),
                        });
                        out.content
                    } else if let Some(speaker) = &self.responder {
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
                                let cached = out.cached_input_tokens.min(out.input_tokens);
                                let _ = self.events.send(CategorizerEvent::ContextMeasured {
                                    call_id: call_id.clone(),
                                    lane: "general".to_string(),
                                    project_id: None,
                                    cached_input_tokens: cached,
                                    uncached_input_tokens: out.input_tokens.saturating_sub(cached),
                                    context_report_json: None,
                                    latency_json: None,
                                });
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
                                    destination: Some(destination.key()),
                                    message_ids: message_ids.to_vec(),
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
                                let cached = out.cached_input_tokens.min(out.input_tokens);
                                let _ = self.events.send(CategorizerEvent::ContextMeasured {
                                    call_id: call_id.clone(),
                                    lane: "unsure".to_string(),
                                    project_id: None,
                                    cached_input_tokens: cached,
                                    uncached_input_tokens: out.input_tokens.saturating_sub(cached),
                                    context_report_json: None,
                                    latency_json: None,
                                });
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
                                    destination: Some(destination.key()),
                                    message_ids: message_ids.to_vec(),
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
                    let (prompt_msg, structured_questions) =
                        parse_clarification_response(&prompt_msg);
                    let mut facts = OutboundFacts::default()
                        .with_subject(directive.clone())
                        .with_fact("Nothing has been queued yet.")
                        .with_question(prompt_msg.clone());
                    let mut clarify_item = OutboundItem::question("lookback_ai", prompt_msg.clone())
                        .with_lane("unsure")
                        .with_burst(burst_id.to_string())
                        .with_requires_reply(true)
                        .with_title("Clarification Question");
                    if !structured_questions.is_empty() {
                        let prompt_id = format!(
                            "qprompt-{}",
                            &uuid::Uuid::new_v4().simple().to_string()[..12]
                        );
                        if let Some(first_q) = structured_questions.first() {
                            facts = facts
                                .with_question_id(prompt_id.clone())
                                .with_choices(
                                    first_q.options.iter().map(|o| o.label.clone()).collect::<Vec<_>>(),
                                );
                        }
                        let card_title = structured_questions
                            .first()
                            .and_then(|q| q.header.clone())
                            .unwrap_or_else(|| "Clarification Needed".to_string());
                        let widget = QuestionPromptWidget {
                            prompt_id,
                            source: "anvil_agent".to_string(),
                            title: card_title.clone(),
                            summary: Some(prompt_msg),
                            project_id: None,
                            harness: None,
                            worker_id: None,
                            thread_id: None,
                            destination: Some(destination.key()),
                            topic_key: Some(format!(
                                "lookback:{}",
                                card_title
                                    .trim()
                                    .to_ascii_lowercase()
                                    .chars()
                                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                                    .collect::<String>()
                                    .trim_matches('-')
                            )),
                            fingerprint: None,
                            superseded_by: None,
                            questions: structured_questions,
                            status: "pending".to_string(),
                            answers: Vec::new(),
                            resolved_by: None,
                            created_at: chrono::Utc::now(),
                            resolved_at: None,
                            product_spec_change: None,
                        };
                        clarify_item = clarify_item.with_widget(ChatWidget::QuestionPrompt(widget));
                    }
                    outbound_items.push(clarify_item.with_facts(facts));
                }
                RouteAction::DroppedFluff { .. } => {
                    // Pure conversational filler stays quiet rather than spamming the chat.
                }
        }
        outbound_items.pop()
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

            ClauseSubject::QuotaStrategist { topic } => Ok(vec![(
                RouteAction::HandledQuotaStrategist {
                    topic: topic.clone(),
                    directive: clause.directive.clone(),
                },
                false,
            )]),

            ClauseSubject::HumanTrier { project_ref, topic } => {
                let resolved_pid = project_ref
                    .as_deref()
                    .and_then(|r| find_project_in_context(global_context, r))
                    .map(|p| p.project.id.clone());
                Ok(vec![(
                    RouteAction::HandledHumanTrier {
                        project_id: resolved_pid,
                        topic: topic.clone(),
                        directive: clause.directive.clone(),
                    },
                    false,
                )])
            }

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
                        let _ = self.events.send(CategorizerEvent::ContextMeasured {
                            call_id: call_id.clone(),
                            lane: "discovery".to_string(),
                            project_id: None,
                            cached_input_tokens: result.cached_input_tokens,
                            uncached_input_tokens: result
                                .input_tokens
                                .saturating_sub(result.cached_input_tokens),
                            context_report_json: None,
                            latency_json: None,
                        });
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
                            destination: None,
                            message_ids: Vec::new(),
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
                                    .with_source_messages(clause.source_message_ids.clone())
                                    .with_original_request(clause.directive.clone())
                                    .with_creation_reason("Routed new_work clause from categorizer"),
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
                                        .with_source_messages(clause.source_message_ids.clone())
                                        .with_original_request(clause.directive.clone())
                                        .with_creation_reason(
                                            "Routed steer clause onto idle project stack",
                                        ),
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
                                        .with_source_messages(clause.source_message_ids.clone())
                                        .with_original_request(clause.directive.clone())
                                        .with_creation_reason(
                                            "Routed amend clause onto idle project stack",
                                        ),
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
                            // Resolve once. The registry checks ownership in the cancellation transaction.
                            let target = target_id.as_ref().or_else(|| stack.top().map(|w| &w.id));
                            let cancelled = match self
                                .registry
                                .cancel(&project.id, target, &clause.directive)
                                .await
                            {
                                Ok(item) => item,
                                Err(anvil_projects::ProjectError::InvalidTransition(reason)) => {
                                    return Ok(vec![(RouteAction::RoutedUnsure {
                                        reason,
                                        directive: clause.directive.clone(),
                                        clarification_question: Some("Cancellation blocked. Check the work item and stop its builder before retrying.".into()),
                                    }, false)]);
                                }
                                Err(err) => return Err(err.into()),
                            };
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
                        let live_diag = if let Some(provider) = &self.cluster_context_provider {
                            provider.project_live_diagnostics(project.id.as_str()).await
                        } else {
                            None
                        };
                        let has_limbo_alert = live_diag
                            .as_deref()
                            .is_some_and(|d| d.contains("[ALERT]") || d.contains("LIMBO / ANOMALY"));
                        let investigative = is_investigative_status_question(&clause.directive)
                            || is_investigative_status_question(&clause.title);
                        if (investigative || has_limbo_alert)
                            && self.cluster_context_provider.is_some()
                        {
                            Ok(vec![(
                                RouteAction::RoutedProjectQuestion {
                                    project_id: project.id,
                                    question: clause.directive.clone(),
                                },
                                false,
                            )])
                        } else {
                            let snap = self.registry.project_snapshot(&project.id).await?;
                            let mut summary = snap
                                .map(|s| s.render_compact())
                                .unwrap_or_else(|| format!("project '{}' idle", project.id));
                            if let Some(diag) = live_diag
                                && !diag.trim().is_empty()
                            {
                                summary.push_str("\n\n");
                                summary.push_str(diag.trim());
                            }
                            Ok(vec![(
                                RouteAction::StatusAnswered {
                                    project_id: project.id,
                                    summary,
                                },
                                false,
                            )])
                        }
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

/// Returns `true` when a `StatusCheck` clause is really asking *why* something is slow, stuck,
/// aborted, or not running — so we route it through the deep read-only database & live-process
/// investigator instead of a shallow stack-summary dump.
pub(crate) fn is_investigative_status_question(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .collect();
    if words.iter().any(|w| {
        matches!(
            *w,
            "why"
                | "stuck"
                | "stalled"
                | "frozen"
                | "limbo"
                | "aborted"
                | "crashed"
                | "investigate"
                | "diagnose"
                | "debug"
                | "database"
                | "postgres"
                | "sqlite"
                | "logs"
                | "events"
                | "lease"
                | "leases"
        )
    }) {
        return true;
    }
    let normalized = words.join(" ");
    [
        "taking so long",
        "taking long",
        "so slow",
        "not working",
        "not running",
        "not started",
        "hasn't started",
        "has not started",
        "hasn't been working",
        "not been working",
        "already been working",
        "what happened",
        "what is going on",
        "what's going on",
        "whats going on",
        "why did it",
        "why isn't",
        "why is it",
        "why has",
        "why hasn't",
        "why haven't",
        "stopped working",
        "went silent",
        "no progress",
    ]
    .iter()
    .any(|phrase| normalized.contains(phrase))
}

/// Returns `true` when a general `Q` question in main chat asks about live Anvil runtime,
/// project progress, cluster health, builders, quotas, or database state so the deep read-only
/// DB + cluster investigator runs instead of a tool-less prompt.
pub(crate) fn looks_like_deep_runtime_question(text: &str) -> bool {
    if is_investigative_status_question(text) {
        return true;
    }
    let lower = text.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
        .filter(|w| !w.is_empty())
        .collect();
    words.iter().any(|w| {
        matches!(
            *w,
            "builder"
                | "builders"
                | "queue"
                | "queued"
                | "quota"
                | "quotas"
                | "cluster"
                | "daemon"
                | "spans"
                | "span"
                | "checkpoint"
                | "checkpoints"
                | "watchdog"
                | "project"
                | "projects"
                | "inbox"
                | "worktree"
                | "worktrees"
                | "strategist"
                | "status"
                | "progress"
                | "running"
                | "idle"
        )
    })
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
    let extract_target_worker = |msg: &anvil_messages::StoredMessage| -> Option<String> {
        msg.metadata
            .get("target_worker")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
            .map(ToString::to_string)
    };

    // 1. Explicit Chat/CLI target_worker metadata scoped strictly to the source messages that
    //    produced this clause (so concurrent multi-node requests in one burst never cross-contaminate).
    if !clause.source_message_ids.is_empty() {
        let mut matched_targets: Vec<String> = Vec::new();
        for msg in burst.messages.iter().rev() {
            if clause
                .source_message_ids
                .iter()
                .any(|sid| sid == msg.id.as_str())
                && let Some(raw) = extract_target_worker(msg)
            {
                if !matched_targets
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(&raw))
                {
                    matched_targets.push(raw);
                }
            }
        }
        if matched_targets.len() == 1 {
            return matched_targets.into_iter().next();
        }
    }

    // 2. Check whether the categorizer directive or summary explicitly names a known cluster node.
    if !nodes.is_empty() {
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
    }

    // 3. Fallback to burst-wide target_worker metadata ONLY when all messages in the burst that
    //    specify a non-auto target agree on a single host (never bleed another message's node pin).
    let mut distinct_burst_targets: Vec<String> = Vec::new();
    for msg in burst.messages.iter().rev() {
        if let Some(raw) = extract_target_worker(msg)
            && !distinct_burst_targets
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&raw))
        {
            distinct_burst_targets.push(raw);
        }
    }
    if distinct_burst_targets.len() == 1 {
        return distinct_burst_targets.into_iter().next();
    }

    None
}

/// Detect whether the incoming [`MessageBurst`] has authoritative deterministic provenance
/// pointing back to an open asking question sent by a specific project's Project Manager.
///
/// Priority order:
/// 1. Explicit `reply_to_project_id` or `reply_to_message_id` metadata on any message in `burst`.
/// 2. Immediately preceding unanswered `Sender::Assistant` message in `history_tail` stamped by
///    `OutboundChatBus` with `requires_reply == true` and an unambiguous single `asking_project_id`.
///
/// Drop redundant direct `HumanTrier` clauses when the same burst already routes a `Project` or
/// `NewProject` clause for the same target project that covers Human Trier / QA review (or adopts
/// the project first), preventing parallel duplicate Human Trier executions.
fn dedup_redundant_human_trier_clauses(cut_burst: &mut CutBurst) {
    let mut pm_owned_trier_targets: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    let mut newly_adopted_projects: std::collections::HashSet<String> =
        std::collections::HashSet::new();

    for c in &cut_burst.clauses {
        match &c.subject {
            ClauseSubject::NewProject { suggested_name, .. } => {
                newly_adopted_projects.insert(suggested_name.trim().to_ascii_lowercase());
                let lower = format!("{} {}", c.title, c.directive).to_ascii_lowercase();
                if lower.contains("human trier")
                    || lower.contains("trier")
                    || lower.contains("qa review")
                {
                    pm_owned_trier_targets.insert(suggested_name.trim().to_ascii_lowercase());
                }
            }
            ClauseSubject::Project { label } => {
                let lower = format!("{} {}", c.title, c.directive).to_ascii_lowercase();
                if lower.contains("human trier")
                    || lower.contains("trier")
                    || lower.contains("qa review")
                {
                    pm_owned_trier_targets.insert(label.trim().to_ascii_lowercase());
                }
            }
            _ => {}
        }
    }

    if pm_owned_trier_targets.is_empty() && newly_adopted_projects.is_empty() {
        return;
    }

    let total_clauses = cut_burst.clauses.len();
    cut_burst.clauses.retain(|c| match &c.subject {
        ClauseSubject::HumanTrier { project_ref, .. } => {
            if let Some(pref) = project_ref
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase())
            {
                if pm_owned_trier_targets.contains(&pref)
                    || newly_adopted_projects.contains(&pref)
                {
                    return false;
                }
            } else if !pm_owned_trier_targets.is_empty() && total_clauses > 1 {
                return false;
            }
            true
        }
        _ => true,
    });
}

/// Resolve explicit reply metadata on one incoming message (`reply_to_message_id`,
/// `reply_to_project_id`, or `reply_context`) into a deterministic [`OpenPmQuestion`].
fn resolve_explicit_reply_for_message(
    msg: &StoredMessage,
    history_tail: &[StoredMessage],
    global_context: &GlobalProjectContext,
) -> Option<OpenPmQuestion> {
    let rc_obj = msg.metadata.get("reply_context").and_then(|v| v.as_object());
    let get_str = |rc_key: &str, flat_key: &str| -> Option<String> {
        rc_obj
            .and_then(|obj| obj.get(rc_key))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                msg.metadata
                    .get(flat_key)
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .map(ToString::to_string)
    };

    let reply_mid = get_str("reply_to_message_id", "reply_to_message_id");
    let reply_pid = get_str("project_id", "reply_to_project_id");
    let prompt_id = get_str("prompt_id", "answered_prompt_id");
    let question_title = get_str("question_title", "reply_to_question_title");
    let question_preview = get_str("question_preview", "reply_to_question_preview");

    let merge_meta = |mut found: OpenPmQuestion| -> OpenPmQuestion {
        if found.question_id.is_none() {
            found.question_id = prompt_id.clone();
        }
        if found.question.is_none() {
            found.question = question_preview.clone().or_else(|| question_title.clone());
        }
        if found.context_summary.is_none()
            && let Some(ref title) = question_title
            && found
                .question
                .as_deref()
                .is_none_or(|q| !q.eq_ignore_ascii_case(title))
        {
            found.context_summary = Some(title.clone());
        }
        if found.source_message_id.is_none() {
            found.source_message_id = reply_mid.clone();
        }
        found
    };

    if let Some(ref mid) = reply_mid
        && let Some(target_msg) = history_tail.iter().rev().find(|m| m.id.as_str() == mid)
        && let Some(found) = extract_open_pm_question_from_msg(target_msg, global_context, true)
    {
        return Some(merge_meta(found));
    }

    if let Some(ref pid_raw) = reply_pid
        && let Some(proj) = find_project_in_context(global_context, pid_raw)
    {
        let matching_msg = reply_mid
            .as_deref()
            .and_then(|mid| history_tail.iter().rev().find(|m| m.id.as_str() == mid))
            .or_else(|| {
                history_tail.iter().rev().find(|m| {
                    matches!(m.sender, anvil_messages::Sender::Assistant)
                        && m.metadata
                            .get("asking_project_id")
                            .and_then(|v| v.as_str())
                            .is_some_and(|p| p.eq_ignore_ascii_case(proj.project.id.as_str()))
                })
            });
        let prov = matching_msg
            .and_then(|m| parse_pm_question_for_project(m, proj.project.id.as_str()));
        let found = OpenPmQuestion {
            project_id: proj.project.id.to_string(),
            source_message_id: matching_msg
                .map(|m| m.id.to_string())
                .or_else(|| reply_mid.clone()),
            question_id: prov
                .as_ref()
                .and_then(|p| p.question_id.clone())
                .or_else(|| prompt_id.clone()),
            question: prov
                .as_ref()
                .map(|p| p.question.clone())
                .or_else(|| question_preview.clone())
                .or_else(|| question_title.clone()),
            context_summary: prov
                .as_ref()
                .and_then(|p| p.context_summary.clone())
                .or_else(|| {
                    question_title.clone().filter(|t| {
                        question_preview
                            .as_deref()
                            .is_none_or(|p| !p.eq_ignore_ascii_case(t))
                    })
                }),
            choices: prov.map(|p| p.choices).unwrap_or_default(),
            explicit_reply: true,
        };
        return Some(found);
    }

    None
}

/// When every message in `burst` carries explicit project reply provenance (even when clicking
/// answers for multiple distinct project queries inside the same burst window), emit one
/// deterministic `CutClause` per distinct `(project_id, source_message_id, question_id)` target.
fn build_explicit_multi_reply_cut_burst(
    burst: &MessageBurst,
    history_tail: &[StoredMessage],
    global_context: &GlobalProjectContext,
) -> Option<CutBurst> {
    if burst.messages.is_empty() {
        return None;
    }
    let mut resolved: Vec<(&StoredMessage, OpenPmQuestion)> =
        Vec::with_capacity(burst.messages.len());
    for msg in &burst.messages {
        let target = resolve_explicit_reply_for_message(msg, history_tail, global_context)?;
        resolved.push((msg, target));
    }

    // Group consecutive or matching replies to the exact same (project, source_message_id, question_id)
    // while keeping replies to distinct questions/projects cleanly separated.
    let mut grouped: Vec<(OpenPmQuestion, Vec<&StoredMessage>)> = Vec::new();
    for (msg, target) in resolved {
        if let Some((_, msgs)) = grouped.iter_mut().find(|(existing, _)| {
            existing.project_id.eq_ignore_ascii_case(&target.project_id)
                && existing.source_message_id == target.source_message_id
                && existing.question_id == target.question_id
        }) {
            msgs.push(msg);
        } else {
            grouped.push((target, vec![msg]));
        }
    }

    let clauses: Vec<CutClause> = grouped
        .into_iter()
        .enumerate()
        .map(|(idx, (open_q, msgs))| {
            let user_reply = msgs
                .iter()
                .map(|m| m.content.trim())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            let source_message_ids: Vec<String> = msgs.iter().map(|m| m.id.to_string()).collect();
            let directive = format_deterministic_pm_reply_directive(&open_q, &user_reply);
            let title = open_q
                .context_summary
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|t| format!("Answer {}: {t}", open_q.project_id))
                .unwrap_or_else(|| format!("Answer {} PM question", open_q.project_id));
            CutClause {
                index: idx,
                subject: ClauseSubject::Project {
                    label: open_q.project_id.clone(),
                },
                intent: ClauseIntent::Steer,
                confidence: ClauseConfidence::Clear,
                title,
                directive,
                priority: 10,
                target_work_id: None,
                source_message_ids,
                reasoning: format!(
                    "Deterministic PM asking-question re-route via explicit reply metadata to `{}`.",
                    open_q.project_id
                ),
                clarification_question: None,
            }
        })
        .collect();

    Some(CutBurst {
        burst_id: burst.id.clone(),
        model: "deterministic-pm-question-router".to_string(),
        clauses,
        input_tokens: 0,
        output_tokens: 0,
        cached_input_tokens: 0,
    })
}

/// Returns `None` whenever no PM question provenance applies (or multiple projects asked in the
/// same turn without an explicit reply pointer), signaling the pipeline to fall back to Categorizer
/// LLM deduction.
pub fn detect_open_pm_question(
    burst: &MessageBurst,
    history_tail: &[StoredMessage],
    global_context: &GlobalProjectContext,
) -> Option<OpenPmQuestion> {
    // 1. Explicit reply pointer metadata attached by a client surface (Studio/Desktop/Mobile/CLI).
    // If multiple distinct projects are explicitly targeted inside one mixed burst, let the
    // Categorizer split clauses using each message's `reply_to(...)` provenance tags rather than
    // collapsing the whole burst onto a single project.
    let explicit_targets: Vec<OpenPmQuestion> = burst
        .messages
        .iter()
        .filter_map(|msg| resolve_explicit_reply_for_message(msg, history_tail, global_context))
        .collect();
    if !explicit_targets.is_empty() {
        let first_pid = &explicit_targets[0].project_id;
        let all_same_project = explicit_targets
            .iter()
            .all(|t| t.project_id.eq_ignore_ascii_case(first_pid));
        if all_same_project {
            return explicit_targets.into_iter().last();
        }
        return None;
    }

    // 2. Immediately preceding unanswered assistant message with single-project PM provenance.
    let burst_ids: std::collections::HashSet<&str> =
        burst.messages.iter().map(|m| m.id.as_str()).collect();
    for m in history_tail.iter().rev() {
        if burst_ids.contains(m.id.as_str()) {
            continue;
        }
        match m.sender {
            anvil_messages::Sender::User | anvil_messages::Sender::External(_) => {
                // Another user turn already followed any older assistant question; do not hijack.
                return None;
            }
            anvil_messages::Sender::Assistant => {
                return extract_open_pm_question_from_msg(m, global_context, false);
            }
            anvil_messages::Sender::System => continue,
        }
    }
    None
}

fn extract_open_pm_question_from_msg(
    msg: &StoredMessage,
    global_context: &GlobalProjectContext,
    explicit_reply: bool,
) -> Option<OpenPmQuestion> {
    if !matches!(msg.sender, anvil_messages::Sender::Assistant) {
        return None;
    }
    let requires_reply = msg
        .metadata
        .get("requires_reply")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !requires_reply && !explicit_reply {
        return None;
    }
    let raw_pid = msg
        .metadata
        .get("asking_project_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let proj = find_project_in_context(global_context, raw_pid)?;
    let prov = parse_pm_question_for_project(msg, proj.project.id.as_str());
    Some(OpenPmQuestion {
        project_id: proj.project.id.to_string(),
        source_message_id: Some(msg.id.to_string()),
        question_id: prov.as_ref().and_then(|p| p.question_id.clone()),
        question: prov
            .as_ref()
            .map(|p| p.question.clone())
            .or_else(|| {
                let c = msg.content.trim();
                (!c.is_empty()).then(|| c.chars().take(400).collect())
            }),
        context_summary: prov.as_ref().and_then(|p| p.context_summary.clone()),
        choices: prov.map(|p| p.choices).unwrap_or_default(),
        explicit_reply,
    })
}

fn parse_pm_question_for_project(
    msg: &StoredMessage,
    project_id: &str,
) -> Option<PmQuestionProvenance> {
    let val = msg.metadata.get("pm_questions")?;
    let items: Vec<PmQuestionProvenance> = serde_json::from_value(val.clone()).ok()?;
    items
        .into_iter()
        .find(|p| p.project_id.eq_ignore_ascii_case(project_id))
}

fn contains_word_boundary_ci(haystack_lower: &str, needle: &str) -> bool {
    let n = needle.trim().to_ascii_lowercase();
    if n.len() < 3 {
        return false;
    }
    let mut from = 0usize;
    while let Some(rel) = haystack_lower[from..].find(&n) {
        let start = from + rel;
        let end = start + n.len();
        let left_ok = start == 0
            || !haystack_lower[..start]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric());
        let right_ok = end == haystack_lower.len()
            || !haystack_lower[end..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric());
        if left_ok && right_ok {
            return true;
        }
        from = end;
    }
    false
}

fn find_project_in_context<'a>(
    global_context: &'a GlobalProjectContext,
    raw: &str,
) -> Option<&'a anvil_projects::ProjectSnapshot> {
    let q = raw.trim();
    if q.is_empty() {
        return None;
    }
    global_context.projects.iter().find(|snap| {
        snap.project.id.as_str().eq_ignore_ascii_case(q)
            || snap.project.name.eq_ignore_ascii_case(q)
            || snap
                .project
                .aliases
                .iter()
                .any(|a| a.eq_ignore_ascii_case(q))
    })
}

fn mentions_other_tracked_project(
    text: &str,
    asking_project_id: &str,
    global_context: &GlobalProjectContext,
) -> bool {
    let lower = text.to_ascii_lowercase();
    for snap in &global_context.projects {
        if snap
            .project
            .id
            .as_str()
            .eq_ignore_ascii_case(asking_project_id)
        {
            continue;
        }
        if contains_word_boundary_ci(&lower, snap.project.id.as_str())
            || contains_word_boundary_ci(&lower, &snap.project.name)
        {
            return true;
        }
        for alias in &snap.project.aliases {
            if contains_word_boundary_ci(&lower, alias) {
                return true;
            }
        }
    }
    false
}

fn looks_like_explicit_non_project_gate(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    const GATE_MARKERS: &[&str] = &[
        "new project",
        "create a project",
        "create project",
        "adopt /",
        "adopt ~/",
        "discover project",
        "find my repo",
        "locate my repo",
        "global goal",
        "goal director",
        "system ops",
        "anvil-agentd",
        "cluster node",
        "connect peer",
        "burst window",
        "human trier",
        "run trier",
    ];
    GATE_MARKERS.iter().any(|m| lower.contains(m))
}

fn should_fast_path_deterministic_pm_reply(
    burst: &MessageBurst,
    open_q: &OpenPmQuestion,
    global_context: &GlobalProjectContext,
) -> bool {
    if open_q.explicit_reply {
        return true;
    }
    let text = burst.coalesced_text();
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    if mentions_other_tracked_project(trimmed, &open_q.project_id, global_context) {
        return false;
    }
    if looks_like_explicit_non_project_gate(trimmed) {
        return false;
    }
    true
}

fn format_deterministic_pm_reply_directive(open_q: &OpenPmQuestion, user_reply: &str) -> String {
    let mut out = format!(
        "[Deterministic Reply to PM Asking Question (project=`{}`{})]\n",
        open_q.project_id,
        open_q
            .question_id
            .as_deref()
            .map(|id| format!(" | question_id=`{id}`"))
            .unwrap_or_default()
    );
    if let Some(ref q) = open_q.question
        && !q.trim().is_empty()
    {
        out.push_str(&format!("Original PM Question: {}\n", q.trim()));
    }
    if let Some(ref ctx) = open_q.context_summary
        && !ctx.trim().is_empty()
    {
        out.push_str(&format!("Original Question Context: {}\n", ctx.trim()));
    }
    if !open_q.choices.is_empty() {
        out.push_str(&format!("Presented Choices: {}\n", open_q.choices.join(" | ")));
    }
    out.push_str(&format!("User Answer: {}", user_reply.trim()));
    out
}

fn build_deterministic_pm_reply_cut_burst(
    burst: &MessageBurst,
    open_q: &OpenPmQuestion,
) -> CutBurst {
    let user_reply = burst.coalesced_text();
    let source_message_ids: Vec<String> = burst.messages.iter().map(|m| m.id.to_string()).collect();
    let directive = format_deterministic_pm_reply_directive(open_q, &user_reply);
    let reasoning = if open_q.explicit_reply {
        format!(
            "Deterministic PM asking-question re-route via explicit reply metadata to `{}`.",
            open_q.project_id
        )
    } else {
        format!(
            "Deterministic PM asking-question re-route: `{}`'s PM sent the open question ({}).",
            open_q.project_id,
            open_q.source_message_id.as_deref().unwrap_or("preceding")
        )
    };
    CutBurst {
        burst_id: burst.id.clone(),
        model: "deterministic-pm-question-router".to_string(),
        clauses: vec![CutClause {
            index: 0,
            subject: ClauseSubject::Project {
                label: open_q.project_id.clone(),
            },
            intent: ClauseIntent::Steer,
            confidence: ClauseConfidence::Clear,
            title: format!("Answer {} PM question", open_q.project_id),
            directive,
            priority: 10,
            target_work_id: None,
            source_message_ids,
            reasoning,
            clarification_question: None,
        }],
        input_tokens: 0,
        output_tokens: 0,
        cached_input_tokens: 0,
    }
}

fn apply_pm_question_provenance_to_cut_burst(
    cut_burst: &mut CutBurst,
    open_q: &OpenPmQuestion,
    global_context: &GlobalProjectContext,
) {
    for clause in &mut cut_burst.clauses {
        match &clause.subject {
            ClauseSubject::Project { label }
                if find_project_in_context(global_context, label)
                    .is_some_and(|p| p.project.id.as_str().eq_ignore_ascii_case(&open_q.project_id)) =>
            {
                if !clause.directive.contains("Original PM Question:") {
                    clause.directive =
                        format_deterministic_pm_reply_directive(open_q, &clause.directive);
                }
            }
            ClauseSubject::Unsure { .. }
                if !mentions_other_tracked_project(&clause.directive, &open_q.project_id, global_context)
                    && !looks_like_explicit_non_project_gate(&clause.directive) =>
            {
                clause.subject = ClauseSubject::Project {
                    label: open_q.project_id.clone(),
                };
                clause.intent = ClauseIntent::Steer;
                clause.confidence = ClauseConfidence::Clear;
                clause.clarification_question = None;
                clause.directive =
                    format_deterministic_pm_reply_directive(open_q, &clause.directive);
                clause.reasoning = format!(
                    "Promoted deterministically to `{}` because that project's PM sent the open question.",
                    open_q.project_id
                );
            }
            _ if (clause.confidence == ClauseConfidence::Ambiguous
                || clause.intent == ClauseIntent::Fluff)
                && !mentions_other_tracked_project(&clause.directive, &open_q.project_id, global_context)
                && !looks_like_explicit_non_project_gate(&clause.directive) =>
            {
                clause.subject = ClauseSubject::Project {
                    label: open_q.project_id.clone(),
                };
                clause.intent = ClauseIntent::Steer;
                clause.confidence = ClauseConfidence::Clear;
                clause.clarification_question = None;
                clause.directive =
                    format_deterministic_pm_reply_directive(open_q, &clause.directive);
                clause.reasoning = format!(
                    "Promoted deterministically to `{}` because that project's PM sent the open question.",
                    open_q.project_id
                );
            }
            _ => {}
        }
    }
}

fn extract_first_http_url(text: &str) -> Option<String> {
    for token in text.split_whitespace() {
        let cleaned = token.trim_matches(|c: char| {
            matches!(c, '(' | ')' | '[' | ']' | '<' | '>' | '"' | '\'' | '`' | ',' | ';')
        });
        let trimmed = cleaned.trim_end_matches('.');
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            return Some(trimmed.to_string());
        }
    }
    None
}

#[cfg(test)]
mod placement_isolation_tests {
    use super::*;
    use anvil_messages::{BurstId, FlushReason, MessageId, Sender, StoredMessage};
    use std::collections::BTreeMap;

    #[test]
    fn multi_message_burst_isolates_explicit_target_worker_per_clause_source_message() {
        let now = chrono::Utc::now();
        let mut m1_meta = BTreeMap::new();
        m1_meta.insert("target_worker".into(), serde_json::json!("ubuntu-wsl"));
        let m1 = StoredMessage {
            seq: 1,
            id: MessageId::new("msg-ubuntu"),
            sender: Sender::User,
            content: "Create pulse-ledger on ubuntu-wsl".into(),
            created_at: now,
            metadata: m1_meta,
        };

        let mut m2_meta = BTreeMap::new();
        m2_meta.insert("target_worker".into(), serde_json::json!("archlinux"));
        let m2 = StoredMessage {
            seq: 2,
            id: MessageId::new("msg-arch"),
            sender: Sender::User,
            content: "Create chronicle-queue on archlinux".into(),
            created_at: now,
            metadata: m2_meta,
        };

        let burst = MessageBurst {
            id: BurstId::generate(),
            flush_reason: FlushReason::QuietWindow,
            messages: vec![m1, m2],
            started_at: now,
            flushed_at: now,
        };

        let c_ubuntu = CutClause {
            index: 0,
            subject: ClauseSubject::NewProject {
                suggested_name: "pulse-ledger".into(),
                summary: "Personal finance app".into(),
                repo_path: None,
            },
            intent: ClauseIntent::NewWork,
            confidence: ClauseConfidence::Clear,
            title: "Create pulse-ledger".into(),
            directive: "Create pulse-ledger".into(),
            priority: 0,
            target_work_id: None,
            source_message_ids: vec!["msg-ubuntu".into()],
            reasoning: "m1".into(),
            clarification_question: None,
        };

        let c_arch = CutClause {
            index: 1,
            subject: ClauseSubject::NewProject {
                suggested_name: "chronicle-queue".into(),
                summary: "Rust DAG queue".into(),
                repo_path: None,
            },
            intent: ClauseIntent::NewWork,
            confidence: ClauseConfidence::Clear,
            title: "Create chronicle-queue".into(),
            directive: "Create chronicle-queue".into(),
            priority: 0,
            target_work_id: None,
            source_message_ids: vec!["msg-arch".into()],
            reasoning: "m2".into(),
            clarification_question: None,
        };

        assert_eq!(
            resolve_explicit_new_project_target(&burst, &c_ubuntu, "Personal finance app", &[]),
            Some("ubuntu-wsl".to_string())
        );
        assert_eq!(
            resolve_explicit_new_project_target(&burst, &c_arch, "Rust DAG queue", &[]),
            Some("archlinux".to_string())
        );
    }

    #[test]
    fn explicit_multi_reply_burst_routes_each_project_separately_even_without_history_tail() {
        use anvil_projects::{Project, ProjectSnapshot, ProjectStack};
        let now = chrono::Utc::now();
        let make_snap = |id: &str, name: &str| ProjectSnapshot {
            project: Project::new(id, name),
            stack: ProjectStack::default(),
        };
        let global_ctx = GlobalProjectContext {
            projects: vec![
                make_snap("hazy-trade", "Hazy Trade"),
                make_snap("anvil-agents", "Anvil Agents"),
            ],
            nodes: vec![],
            quota_summary: None,
        };

        let mut meta_a = BTreeMap::new();
        meta_a.insert("reply_to_message_id".into(), serde_json::json!("msg-q-trade"));
        meta_a.insert("reply_to_project_id".into(), serde_json::json!("hazy-trade"));
        meta_a.insert("reply_to_question_title".into(), serde_json::json!("Deploy Target"));
        meta_a.insert(
            "reply_to_question_preview".into(),
            serde_json::json!("Deploy to staging or production?"),
        );
        let msg_a = StoredMessage {
            seq: 20,
            id: MessageId::new("msg-ans-a"),
            sender: Sender::User,
            content: "Staging".into(),
            created_at: now,
            metadata: meta_a,
        };

        let mut meta_b = BTreeMap::new();
        meta_b.insert("reply_to_message_id".into(), serde_json::json!("msg-q-anvil"));
        meta_b.insert("reply_to_project_id".into(), serde_json::json!("anvil-agents"));
        meta_b.insert("reply_to_question_title".into(), serde_json::json!("Storage Backend"));
        meta_b.insert(
            "reply_to_question_preview".into(),
            serde_json::json!("Use SQLite or Postgres for local state?"),
        );
        let msg_b = StoredMessage {
            seq: 21,
            id: MessageId::new("msg-ans-b"),
            sender: Sender::User,
            content: "SQLite".into(),
            created_at: now,
            metadata: meta_b,
        };

        let burst = MessageBurst {
            id: BurstId::generate(),
            flush_reason: FlushReason::QuietWindow,
            messages: vec![msg_a.clone(), msg_b.clone()],
            started_at: now,
            flushed_at: now,
        };

        // Empty history_tail simulates older pending questions scrolled past the recent tail!
        let cut = build_explicit_multi_reply_cut_burst(&burst, &[], &global_ctx)
            .expect("must produce deterministic multi-clause CutBurst");
        assert_eq!(cut.model, "deterministic-pm-question-router");
        assert_eq!(cut.clauses.len(), 2);

        assert!(matches!(
            &cut.clauses[0].subject,
            ClauseSubject::Project { label } if label == "hazy-trade"
        ));
        assert_eq!(cut.clauses[0].source_message_ids, vec!["msg-ans-a"]);
        assert!(cut.clauses[0].directive.contains("Deploy to staging or production?"));
        assert!(cut.clauses[0].directive.contains("User Answer: Staging"));
        assert!(!cut.clauses[0].directive.contains("SQLite"));

        assert!(matches!(
            &cut.clauses[1].subject,
            ClauseSubject::Project { label } if label == "anvil-agents"
        ));
        assert_eq!(cut.clauses[1].source_message_ids, vec!["msg-ans-b"]);
        assert!(cut.clauses[1].directive.contains("Use SQLite or Postgres for local state?"));
        assert!(cut.clauses[1].directive.contains("User Answer: SQLite"));
        assert!(!cut.clauses[1].directive.contains("Staging"));

        // Verify Categorizer LLM prompt also surfaces reply_to(...) provenance tags clearly.
        let prompt_str = crate::prompt::build_categorizer_user_prompt(&burst, &[msg_a], &global_ctx);
        assert!(prompt_str.contains("reply_to(project=hazy-trade"));
        assert!(prompt_str.contains("reply_to(project=anvil-agents"));
        assert!(prompt_str.contains("Deploy Target"));
        assert!(prompt_str.contains("Storage Backend"));
    }

    #[tokio::test]
    async fn status_check_routes_investigative_or_limbo_questions_to_deep_investigator() {
        use crate::SpeakerOutput;
        use anvil_messages::InMemoryHistoryStore;
        use anvil_projects::{
            InMemoryKnowledgeBase, InMemoryProjectStore, LocalGitLogReader, Project,
            ProjectRegistry,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct FixedCategorizer(Vec<CutClause>);
        #[async_trait::async_trait]
        impl BurstCategorizer for FixedCategorizer {
            async fn categorize(
                &self,
                burst: &MessageBurst,
                _history_tail: &[StoredMessage],
                _global_context: &GlobalProjectContext,
            ) -> crate::error::Result<CutBurst> {
                Ok(CutBurst {
                    burst_id: burst.id.clone(),
                    clauses: self.0.clone(),
                    model: "test-cat".into(),
                    input_tokens: 1,
                    output_tokens: 1,
                    cached_input_tokens: 0,
                })
            }
        }

        struct FakeDiagProvider {
            diag_text: String,
            proj_inv_calls: Arc<AtomicUsize>,
            gen_inv_calls: Arc<AtomicUsize>,
        }
        #[async_trait::async_trait]
        impl ClusterContextProvider for FakeDiagProvider {
            async fn cluster_nodes(&self) -> Vec<anvil_projects::ClusterNodeSummary> {
                Vec::new()
            }
            async fn project_live_diagnostics(&self, _project_id: &str) -> Option<String> {
                Some(self.diag_text.clone())
            }
            async fn investigate_project_question(
                &self,
                project_id: &str,
                question: &str,
                _history_tail: &[StoredMessage],
            ) -> Option<SpeakerOutput> {
                self.proj_inv_calls.fetch_add(1, Ordering::SeqCst);
                Some(SpeakerOutput {
                    content: format!("DEEP_PROJ_DIAG({project_id}): {question}"),
                    model: Some("test-inv".into()),
                    input_tokens: 10,
                    output_tokens: 5,
                    cached_input_tokens: 0,
                })
            }
            async fn investigate_general_question(
                &self,
                question: &str,
                _history_tail: &[StoredMessage],
            ) -> Option<SpeakerOutput> {
                self.gen_inv_calls.fetch_add(1, Ordering::SeqCst);
                Some(SpeakerOutput {
                    content: format!("DEEP_GENERAL_DIAG: {question}"),
                    model: Some("test-inv".into()),
                    input_tokens: 10,
                    output_tokens: 5,
                    cached_input_tokens: 0,
                })
            }
        }

        let store = Arc::new(InMemoryProjectStore::new());
        let kb = Arc::new(InMemoryKnowledgeBase::new());
        let registry = ProjectRegistry::new(store, kb, Arc::new(LocalGitLogReader));
        registry
            .register_project(Project::new("world-economy", "World Economy"))
            .await
            .unwrap();
        let history = Arc::new(InMemoryHistoryStore::new());

        let make_burst = |text: &str| {
            let now = chrono::Utc::now();
            MessageBurst {
                id: BurstId::generate(),
                flush_reason: FlushReason::QuietWindow,
                messages: vec![StoredMessage {
                    seq: 1,
                    id: MessageId::new("m-1"),
                    sender: Sender::User,
                    content: text.to_string(),
                    created_at: now,
                    metadata: BTreeMap::new(),
                }],
                started_at: now,
                flushed_at: now,
            }
        };

        // Case 1: Investigative StatusCheck ("why has this not been working on?") routes to deep investigator!
        let proj_calls = Arc::new(AtomicUsize::new(0));
        let gen_calls = Arc::new(AtomicUsize::new(0));
        let provider = Arc::new(FakeDiagProvider {
            diag_text: "- **Live running builder processes:** 1 (healthy)".to_string(),
            proj_inv_calls: Arc::clone(&proj_calls),
            gen_inv_calls: Arc::clone(&gen_calls),
        });
        let clause_why = CutClause {
            index: 0,
            subject: ClauseSubject::Project {
                label: "world-economy".into(),
            },
            intent: ClauseIntent::StatusCheck,
            confidence: ClauseConfidence::Clear,
            title: "Check why world-economy has not started".into(),
            directive: "Explain why world-economy has not been working on".into(),
            priority: 0,
            target_work_id: None,
            source_message_ids: vec!["m-1".into()],
            reasoning: "test".into(),
            clarification_question: None,
        };
        let pipe = BurstPipeline::new(
            Arc::new(FixedCategorizer(vec![clause_why])),
            Arc::clone(&history) as Arc<dyn anvil_messages::HistoryStore>,
            registry.clone(),
        )
        .with_cluster_context_provider(provider);
        let outcome = pipe
            .process_burst(&make_burst("why has this not been working on?"))
            .await
            .unwrap();
        assert_eq!(proj_calls.load(Ordering::SeqCst), 1);
        assert!(matches!(
            &outcome.actions[0],
            RouteAction::RoutedProjectQuestion { project_id, .. } if project_id.as_str() == "world-economy"
        ));

        // Case 2: Routine StatusCheck ("How is world-economy coming along?") WITH a limbo [ALERT]
        // ALSO escalates automatically to deep investigator!
        let proj_calls_2 = Arc::new(AtomicUsize::new(0));
        let provider_alert = Arc::new(FakeDiagProvider {
            diag_text: "**LIMBO / ANOMALY ALERTS:**\n- [ALERT] ORPHANED_ACTIVE_LEASE".to_string(),
            proj_inv_calls: Arc::clone(&proj_calls_2),
            gen_inv_calls: Arc::new(AtomicUsize::new(0)),
        });
        let clause_how = CutClause {
            index: 0,
            subject: ClauseSubject::Project {
                label: "world-economy".into(),
            },
            intent: ClauseIntent::StatusCheck,
            confidence: ClauseConfidence::Clear,
            title: "World-economy status".into(),
            directive: "Provide a progress update on world-economy".into(),
            priority: 0,
            target_work_id: None,
            source_message_ids: vec!["m-1".into()],
            reasoning: "test".into(),
            clarification_question: None,
        };
        let pipe_alert = BurstPipeline::new(
            Arc::new(FixedCategorizer(vec![clause_how.clone()])),
            Arc::clone(&history) as Arc<dyn anvil_messages::HistoryStore>,
            registry.clone(),
        )
        .with_cluster_context_provider(provider_alert);
        let outcome_alert = pipe_alert
            .process_burst(&make_burst("How is world-economy coming along?"))
            .await
            .unwrap();
        assert_eq!(proj_calls_2.load(Ordering::SeqCst), 1);
        assert!(matches!(
            &outcome_alert.actions[0],
            RouteAction::RoutedProjectQuestion { .. }
        ));

        // Case 3: Routine healthy StatusCheck enriches StatusAnswered with live diagnostics!
        let proj_calls_3 = Arc::new(AtomicUsize::new(0));
        let provider_ok = Arc::new(FakeDiagProvider {
            diag_text: "Live running builder processes: 1 (codex busy)".to_string(),
            proj_inv_calls: Arc::clone(&proj_calls_3),
            gen_inv_calls: Arc::new(AtomicUsize::new(0)),
        });
        let pipe_ok = BurstPipeline::new(
            Arc::new(FixedCategorizer(vec![clause_how])),
            Arc::clone(&history) as Arc<dyn anvil_messages::HistoryStore>,
            registry.clone(),
        )
        .with_cluster_context_provider(provider_ok);
        let outcome_ok = pipe_ok
            .process_burst(&make_burst("How is world-economy coming along?"))
            .await
            .unwrap();
        assert_eq!(proj_calls_3.load(Ordering::SeqCst), 0);
        match &outcome_ok.actions[0] {
            RouteAction::StatusAnswered { summary, .. } => {
                assert!(summary.contains("Live running builder processes: 1"));
            }
            other => panic!("expected StatusAnswered, got {other:?}"),
        }

        // Case 4: General operational question routes to deep general investigator!
        let gen_calls_4 = Arc::new(AtomicUsize::new(0));
        let provider_gen = Arc::new(FakeDiagProvider {
            diag_text: String::new(),
            proj_inv_calls: Arc::new(AtomicUsize::new(0)),
            gen_inv_calls: Arc::clone(&gen_calls_4),
        });
        let clause_gen = CutClause {
            index: 0,
            subject: ClauseSubject::General,
            intent: ClauseIntent::Question,
            confidence: ClauseConfidence::Clear,
            title: "Check stuck builders".into(),
            directive: "Why are builders stuck in the database?".into(),
            priority: 0,
            target_work_id: None,
            source_message_ids: vec!["m-1".into()],
            reasoning: "test".into(),
            clarification_question: None,
        };
        let pipe_gen = BurstPipeline::new(
            Arc::new(FixedCategorizer(vec![clause_gen])),
            history as Arc<dyn anvil_messages::HistoryStore>,
            registry,
        )
        .with_cluster_context_provider(provider_gen);
        let _ = pipe_gen
            .process_burst(&make_burst("Why are builders stuck in the database?"))
            .await
            .unwrap();
        assert_eq!(gen_calls_4.load(Ordering::SeqCst), 1);
    }
}
