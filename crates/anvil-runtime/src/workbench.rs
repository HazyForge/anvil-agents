//! Workbench execution intelligence engine for `anvil-runtime` (ANV-14..ANV-24):
//! - ANV-14: Iso interactive execution debugger (spans, prompts, tokens, reasoning, tools, DB changes)
//! - ANV-15: End-to-end causal message trace across the entire factory
//! - ANV-16: Real Execution Inbox with direct actionable entries across all 7 attention categories
//! - ANV-18 & ANV-23: Inspectable Work Item lifecycle, dependencies, evidence-based completion & reopen
//! - ANV-19: Agent execution checkpoints, idempotency assessment & cross-agent recovery
//! - ANV-20: Transparent pre-execution context composition (included/excluded + selection reasons + tokens)
//! - ANV-21: Live intervention mode with explicit worker acknowledgment tracking
//! - ANV-22: Operational cluster capacity, quotas, availability & placement rationale
//! - ANV-24: Time-travel historical checkpoint branching into isolated profiles

use std::collections::{BTreeMap, BTreeSet, HashMap};

use anvil_categorizer::{
    CATEGORIZER_SYSTEM_PROMPT, CLARIFY_PROMPT, CategorizerEvent, DISCOVERY_SYSTEM_PROMPT,
    GENERAL_ANSWER_PROMPT, OUTBOUND_COMPOSER_PROMPT, PROJECT_QUESTION_PROMPT,
};
use anvil_project_manager::{
    PROJECT_FLOOR_SYSTEM_PROMPT, ProjectFloorTrigger, READONLY_PM_SYSTEM_PROMPT,
    SPECIALIST_BASE_SYSTEM_PROMPT_TEMPLATE, SPECIALIST_BROWSEROS_RULES,
    SPECIALIST_WEB_RESEARCH_RULES, build_stack_contract_markdown_for_harness,
    compose_project_contexts, format_specialist_base_system_prompt,
};
use anvil_projects::{
    AgentKind, ContextPolicy, DEFAULT_MASTER_PAIR_SPEC, HarnessKind, LeaseAccess, LeaseState,
    MasterHarnessSpec, NodePlacementDecision, ProjectId, ThreadStatus, WorkItem, WorkItemId,
    WorkItemStatus, WorkReviewStatus, WorkVerificationEvidence, WorkerId,
    resolve_node_placement_detailed,
};
use anvil_protocol::{
    BrowserHandoffSessionDto, BrowserHandoffStatus, BuildingDebugSnapshotDto, CheckpointRecoveryAssessmentDto,
    CheckpointResumeResultDto, ClusterCapacityReportDto, ContextCompositionReportDto,
    ContextExclusionItemDto, ContextSelectionItemDto, ContextTokenBreakdownDto, DaemonEvent,
    DbChangeRecordDto, ExecutionCheckpointDto, ExecutionInboxDto, ExecutionSpanDto,
    ExecutionToolCallDto, GoalDispatchStatus, HistoricalBranchResultDto, InboxActionDto,
    InboxCategory, InboxEntryDto, InboxSeverity, InterventionAckStatus, InterventionActionDto,
    InterventionRecordDto, MachineActiveAgentDto, MachineCapacityDto, MachinePressureLevel,
    MessageTraceDto, MessageTraceSummaryDto, PlacementCandidateScoreDto,
    PlacementDecisionRecordDto, QuestionPromptStatus, SystemPromptCatalogDto,
    SystemPromptCatalogEntryDto, TraceAgentDispatchDto, TraceBurstDto, TraceClauseDto,
    TraceFileChangeDto, TraceMessageDto, TraceProjectDto, TraceResponseDto, TraceRouteDto,
    TraceVerificationDto, TraceWorkItemDto, WorkDependencyStatusDto, WorkItemDetailDto,
    WorkLifecycleEntryDto, WorkSteeringEntryDto, WorkVerificationEvidenceDto, WorkspaceHostStatus,
};
use anvil_tools::{CompositionRole, builtin_process_contexts};
use anvil_workers::{
    DispatchMode, capture_local_workspace_checkpoint, discover_available_skills,
    read_project_root_instructions, split_master_and_subordinate_contract,
};
use chrono::Utc;
use serde_json::json;
use uuid::Uuid;

use crate::error::{Result, RuntimeError};
use super::AnvilRuntime;

const KB_BUDGET_CHARS: usize = 8000;
const HISTORY_TAIL_WINDOW: usize = 6;
const COMPLETED_WORK_HISTORY_WINDOW: usize = 10;

fn estimate_tokens(chars: usize) -> u64 {
    ((chars as u64) + 3) / 4
}

fn truncate_preview(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let mut out: String = trimmed.chars().take(max_chars).collect();
        out.push('…');
        out
    }
}

fn lane_to_building_id(lane: &str, project_id: Option<&str>) -> (String, String) {
    match lane {
        "categorizer" | "belt" => ("belt".to_string(), "Cutter & Categorizer AI".to_string()),
        "outbound_composer" | "outbound" | "outbound_bus" => {
            ("outbound_bus".to_string(), "Outbound Composer AI".to_string())
        }
        "general" | "lane_q" | "q" => ("lane_q".to_string(), "General Q AI".to_string()),
        "unsure" | "lane_unsure" | "lookback" => {
            ("lane_unsure".to_string(), "? Lookback AI".to_string())
        }
        "system_ops" | "lane_ops" | "ops" => {
            ("lane_ops".to_string(), "System Ops & Cluster AI".to_string())
        }
        "goal_director" => ("goal_director".to_string(), "Goal Director AI".to_string()),
        "quota_strategist" => ("quota_strategist".to_string(), "Quota Strategist AI".to_string()),
        "human_trier" => ("human_trier".to_string(), "Human Trier QA".to_string()),
        "project" | "project_manager" => {
            if let Some(pid) = project_id {
                (format!("project:{pid}"), format!("Project Manager ({pid})"))
            } else {
                ("global".to_string(), "Global Project Context".to_string())
            }
        }
        other => {
            if let Some(pid) = project_id {
                (format!("project:{pid}"), format!("{other} ({pid})"))
            } else {
                (other.to_string(), other.to_string())
            }
        }
    }
}

fn map_evidence_to_dto(ev: &WorkVerificationEvidence) -> WorkVerificationEvidenceDto {
    WorkVerificationEvidenceDto {
        id: ev.id.clone(),
        kind: ev.kind.clone(),
        title: ev.title.clone(),
        summary: ev.summary.clone(),
        status: ev.status.clone(),
        before_artifact: ev.before_artifact.clone(),
        after_artifact: ev.after_artifact.clone(),
        running_version: ev.running_version.clone(),
        observed_behavior: ev.observed_behavior.clone(),
        command: ev.command.clone(),
        exit_code: ev.exit_code,
        recorded_by: ev.recorded_by.clone(),
        recorded_at: ev.recorded_at,
    }
}

fn map_dto_to_evidence(dto: WorkVerificationEvidenceDto) -> WorkVerificationEvidence {
    let id = if dto.id.trim().is_empty() {
        format!("ev-{}", &Uuid::new_v4().simple().to_string()[..8])
    } else {
        dto.id
    };
    WorkVerificationEvidence {
        id,
        kind: dto.kind,
        title: dto.title,
        summary: dto.summary,
        status: if dto.status.trim().is_empty() {
            "info".to_string()
        } else {
            dto.status
        },
        before_artifact: dto.before_artifact,
        after_artifact: dto.after_artifact,
        running_version: dto.running_version,
        observed_behavior: dto.observed_behavior,
        command: dto.command,
        exit_code: dto.exit_code,
        recorded_by: dto.recorded_by,
        recorded_at: dto.recorded_at,
    }
}

impl AnvilRuntime {
    // ========================================================================
    // ANV-14 — Execution Span Capture & Building Debugger
    // ========================================================================

    /// Capture execution spans directly from `CategorizerEvent` telemetry so clicking any AI
    /// building in Iso exposes real inputs, prompts, context, tool calls, tokens, and failures.
    pub(crate) fn record_categorizer_span(&self, ev: &CategorizerEvent) -> u64 {
        let now = Utc::now();
        let mut completed_cached_tokens = 0u64;
        match ev {
            CategorizerEvent::CategorizationStarted {
                burst_id,
                preview,
                message_ids,
                ..
            } => {
                let span_id = format!("cat-{burst_id}");
                let span = ExecutionSpanDto {
                    span_id: span_id.clone(),
                    building_id: "belt".to_string(),
                    building_label: "Cutter & Categorizer AI".to_string(),
                    kind: "categorizer".to_string(),
                    project_id: None,
                    work_item_id: None,
                    burst_id: Some(burst_id.to_string()),
                    source_message_ids: message_ids.clone(),
                    status: "running".to_string(),
                    input_text: preview.clone(),
                    output_text: String::new(),
                    actual_prompt: format!(
                        "Burst `{burst_id}` ({} message(s)):\n{preview}",
                        message_ids.len().max(1)
                    ),
                    supplied_context: format!(
                        "Categorizer system schema (anvil_cut_burst) + live GlobalProjectContext + ClusterNodeSummary + recent 8 chat turns (source messages: {})",
                        if message_ids.is_empty() {
                            "none".to_string()
                        } else {
                            message_ids.join(", ")
                        }
                    ),
                    context_report: None,
                    model: self
                        .building_models_snapshot()
                        .get("categorizer")
                        .cloned()
                        .unwrap_or_else(|| self.llm_status.model.clone()),
                    requested_model: None,
                    harness: None,
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_input_tokens: 0,
                    uncached_input_tokens: 0,
                    latency: None,
                    reasoning_summary: None,
                    tool_calls: Vec::new(),
                    started_at: now,
                    finished_at: None,
                    duration_ms: 0,
                    failure_detail: None,
                    db_changes: Vec::new(),
                };
                self.upsert_in_flight_span(span_id, span);
            }
            CategorizerEvent::BurstCategorized { cut_burst } => {
                let cut = cut_burst;
                let span_id = format!("cat-{}", cut.burst_id);
                let clauses_summary = cut
                    .clauses
                    .iter()
                    .enumerate()
                    .map(|(i, c)| format!("{}. [{:?} -> {:?}] {} — {}", i + 1, c.intent, c.subject, c.title, c.directive))
                    .collect::<Vec<_>>()
                    .join("\n");
                // ANV-15: Persist structured CutBurst clauses durably so message traces never
                // have to parse flattened strings or hardcode intent/subject/confidence.
                let structured_clauses: Vec<serde_json::Value> = cut
                    .clauses
                    .iter()
                    .enumerate()
                    .map(|(i, c)| {
                        let (subj_kind, target_label) = match &c.subject {
                            anvil_categorizer::ClauseSubject::Project { label } => {
                                ("project", Some(label.clone()))
                            }
                            anvil_categorizer::ClauseSubject::NewProject { suggested_name, .. } => {
                                ("new_project", Some(suggested_name.clone()))
                            }
                            anvil_categorizer::ClauseSubject::DiscoverProject { query } => {
                                ("discover_project", Some(query.clone()))
                            }
                            anvil_categorizer::ClauseSubject::SystemOps { topic } => {
                                ("system_ops", Some(topic.clone()))
                            }
                            anvil_categorizer::ClauseSubject::GoalDirector { topic } => {
                                ("goal_director", Some(topic.clone()))
                            }
                            anvil_categorizer::ClauseSubject::QuotaStrategist { topic } => {
                                ("quota_strategist", Some(topic.clone()))
                            }
                            anvil_categorizer::ClauseSubject::HumanTrier { project_ref, topic } => {
                                ("human_trier", project_ref.clone().or_else(|| Some(topic.clone())))
                            }
                            anvil_categorizer::ClauseSubject::General => ("general", None),
                            anvil_categorizer::ClauseSubject::Unsure { reason } => {
                                ("unsure", Some(reason.clone()))
                            }
                        };
                        let conf_str = match c.confidence {
                            anvil_categorizer::ClauseConfidence::Clear => "clear",
                            anvil_categorizer::ClauseConfidence::Ambiguous => "ambiguous",
                        };
                        json!({
                            "clause_index": i,
                            "text": if c.title.is_empty() {
                                c.directive.clone()
                            } else {
                                format!("{} — {}", c.title, c.directive)
                            },
                            "intent": c.intent.as_str(),
                            "subject": subj_kind,
                            "confidence": conf_str,
                            "target_label": target_label,
                            "source_message_ids": c.source_message_ids,
                            "reasoning": c.reasoning,
                        })
                    })
                    .collect();
                let _ = self
                    .store()
                    .upsert_burst_clauses(&cut.burst_id.to_string(), &structured_clauses);

                let reasoning_lines: Vec<String> = cut
                    .clauses
                    .iter()
                    .enumerate()
                    .filter_map(|(i, c)| {
                        let r = c.reasoning.trim();
                        if r.is_empty() {
                            None
                        } else {
                            Some(format!("{}. [{}] {}", i + 1, c.intent.as_str(), r))
                        }
                    })
                    .collect();

                let mut span = self.take_in_flight_span(&span_id).unwrap_or_else(|| {
                    ExecutionSpanDto {
                        span_id: span_id.clone(),
                        building_id: "belt".to_string(),
                        building_label: "Cutter & Categorizer AI".to_string(),
                        kind: "categorizer".to_string(),
                        project_id: None,
                        work_item_id: None,
                        burst_id: Some(cut.burst_id.to_string()),
                        source_message_ids: Vec::new(),
                        status: "completed".to_string(),
                        input_text: String::new(),
                        output_text: String::new(),
                        actual_prompt: String::new(),
                        supplied_context: String::new(),
                        context_report: None,
                        model: cut.model.clone(),
                        requested_model: None,
                        harness: None,
                        input_tokens: 0,
                        output_tokens: 0,
                        cached_input_tokens: 0,
                        uncached_input_tokens: 0,
                        latency: None,
                        reasoning_summary: None,
                        tool_calls: Vec::new(),
                        started_at: now,
                        finished_at: None,
                        duration_ms: 0,
                        failure_detail: None,
                        db_changes: Vec::new(),
                    }
                });
                span.status = "completed".to_string();
                span.model = cut.model.clone();
                span.input_tokens = cut.input_tokens;
                span.output_tokens = cut.output_tokens;
                span.cached_input_tokens = span
                    .cached_input_tokens
                    .max(cut.cached_input_tokens)
                    .min(cut.input_tokens);
                span.uncached_input_tokens = span
                    .input_tokens
                    .saturating_sub(span.cached_input_tokens);
                span.output_text = clauses_summary;
                span.reasoning_summary = Some(if !reasoning_lines.is_empty() {
                    truncate_preview(&reasoning_lines.join(" | "), 600)
                } else {
                    format!(
                        "Segmented burst into {} clause(s) using {}",
                        cut.clauses.len(),
                        cut.model
                    )
                });
                span.finished_at = Some(now);
                span.duration_ms = now
                    .signed_duration_since(span.started_at)
                    .num_milliseconds()
                    .max(0) as u64;
                completed_cached_tokens = span.cached_input_tokens;
                self.persist_span(span);
            }
            CategorizerEvent::ClauseRouted {
                burst_id,
                clause,
                action,
            } => {
                // ANV-15: Persist real routing decisions for ALL lanes (project, general, unsure,
                // system_ops, goal_director, human_trier, fluff) durably so tracing highlights
                // every lane and never relies solely on created work items.
                let (lane, action_name, target_node_id, target_label, belt_key, project_id_opt, rationale) =
                    describe_route_action(action);
                let route_id = format!("route-{burst_id}-{}", clause.index);
                let route_json = json!({
                    "route_id": route_id,
                    "clause_index": clause.index,
                    "lane": lane,
                    "action": action_name,
                    "target_node_id": target_node_id,
                    "target_label": target_label,
                    "belt_key": belt_key,
                    "project_id": project_id_opt,
                    "source_message_ids": clause.source_message_ids,
                    "rationale": if !clause.reasoning.trim().is_empty() {
                        format!("{rationale} ({})", truncate_preview(&clause.reasoning, 160))
                    } else {
                        rationale
                    },
                });
                let _ = self
                    .store()
                    .append_burst_route(&burst_id.to_string(), &route_json);
            }
            CategorizerEvent::CategorizationFailed {
                burst_id,
                error,
                message_ids,
                ..
            } => {
                let span_id = format!("cat-{burst_id}");
                let mut span = self.take_in_flight_span(&span_id).unwrap_or_else(|| {
                    ExecutionSpanDto {
                        span_id: span_id.clone(),
                        building_id: "belt".to_string(),
                        building_label: "Cutter & Categorizer AI".to_string(),
                        kind: "categorizer".to_string(),
                        project_id: None,
                        work_item_id: None,
                        burst_id: Some(burst_id.to_string()),
                        source_message_ids: message_ids.clone(),
                        status: "failed".to_string(),
                        input_text: String::new(),
                        output_text: String::new(),
                        actual_prompt: String::new(),
                        supplied_context: String::new(),
                        context_report: None,
                        model: self.llm_status.model.clone(),
                        requested_model: None,
                        harness: None,
                        input_tokens: 0,
                        output_tokens: 0,
                        cached_input_tokens: 0,
                        uncached_input_tokens: 0,
                        latency: None,
                        reasoning_summary: None,
                        tool_calls: Vec::new(),
                        started_at: now,
                        finished_at: None,
                        duration_ms: 0,
                        failure_detail: None,
                        db_changes: Vec::new(),
                    }
                });
                span.status = "failed".to_string();
                span.failure_detail = Some(error.clone());
                span.finished_at = Some(now);
                span.duration_ms = now
                    .signed_duration_since(span.started_at)
                    .num_milliseconds()
                    .max(0) as u64;
                self.persist_span(span);
            }
            CategorizerEvent::ResponderStarted {
                call_id,
                burst_id,
                lane,
                project_id,
                model,
                input_preview,
                context_preview,
                ..
            } => {
                let (building_id, building_label) =
                    lane_to_building_id(lane, project_id.as_deref());
                let src_ids = self
                    .lookup_burst_context(&burst_id.to_string())
                    .map(|(_, ids)| ids)
                    .unwrap_or_default();
                let span = ExecutionSpanDto {
                    span_id: format!("resp-{call_id}"),
                    building_id,
                    building_label,
                    kind: lane.clone(),
                    project_id: project_id.clone(),
                    work_item_id: None,
                    burst_id: Some(burst_id.to_string()),
                    source_message_ids: src_ids,
                    status: "running".to_string(),
                    input_text: input_preview.clone(),
                    output_text: String::new(),
                    actual_prompt: input_preview.clone(),
                    supplied_context: context_preview.clone(),
                    context_report: None,
                    model: model
                        .clone()
                        .unwrap_or_else(|| self.llm_status.model.clone()),
                    requested_model: None,
                    harness: None,
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_input_tokens: 0,
                    uncached_input_tokens: 0,
                    latency: None,
                    reasoning_summary: None,
                    tool_calls: Vec::new(),
                    started_at: now,
                    finished_at: None,
                    duration_ms: 0,
                    failure_detail: None,
                    db_changes: Vec::new(),
                };
                self.upsert_in_flight_span(format!("resp-{call_id}"), span);
            }
            CategorizerEvent::ProjectToolCallStarted {
                call_id,
                tool_call_id,
                tool_name,
                arguments_summary,
                ..
            } => {
                let span_key = format!("resp-{call_id}");
                self.mutate_in_flight_span(&span_key, |span| {
                    span.tool_calls.push(ExecutionToolCallDto {
                        tool_call_id: tool_call_id.clone(),
                        tool_name: tool_name.clone(),
                        input_summary: arguments_summary.clone(),
                        output_summary: String::new(),
                        is_error: false,
                        duration_ms: 0,
                        started_at: now,
                        finished_at: None,
                    });
                });
            }
            CategorizerEvent::ProjectToolCallCompleted {
                call_id,
                tool_call_id,
                tool_name,
                result_summary,
                success,
                project_id,
                ..
            } => {
                let span_key = format!("resp-{call_id}");
                self.mutate_in_flight_span(&span_key, |span| {
                    if let Some(tc) = span
                        .tool_calls
                        .iter_mut()
                        .rev()
                        .find(|t| t.tool_call_id == *tool_call_id || (t.tool_name == *tool_name && t.finished_at.is_none()))
                    {
                        tc.output_summary = result_summary.clone();
                        tc.is_error = !*success;
                        tc.finished_at = Some(now);
                        tc.duration_ms = now
                            .signed_duration_since(tc.started_at)
                            .num_milliseconds()
                            .max(0) as u64;
                    }
                    // ANV-14: Record causal DB mutation directly on the span when a PM tool mutated state.
                    if *success
                        && let Some((table, op)) = tool_name_to_db_mutation(tool_name)
                    {
                        span.db_changes.push(DbChangeRecordDto {
                            table: table.to_string(),
                            operation: op.to_string(),
                            entity_id: project_id.clone(),
                            summary: truncate_preview(result_summary, 180),
                            timestamp: now,
                        });
                    }
                });
            }
            CategorizerEvent::FactoryCapabilityStarted {
                factory_id,
                call_id,
                invocation_id,
                capability_name,
                capability_kind,
                arguments_summary,
            } => {
                // ANV-14: Capture tool/hook calls for System Ops, Goal Director, Human Trier,
                // General Q, Lookback, and Categorizer mini-factories!
                let candidate_keys = [
                    format!("resp-{call_id}"),
                    format!("cat-{call_id}"),
                    format!("out-{call_id}"),
                ];
                let tc = ExecutionToolCallDto {
                    tool_call_id: invocation_id.clone(),
                    tool_name: format!("{capability_name} ({capability_kind})"),
                    input_summary: arguments_summary.clone(),
                    output_summary: String::new(),
                    is_error: false,
                    duration_ms: 0,
                    started_at: now,
                    finished_at: None,
                };
                let mut attached = false;
                for key in &candidate_keys {
                    self.mutate_in_flight_span(key, |span| {
                        span.tool_calls.push(tc.clone());
                        attached = true;
                    });
                    if attached {
                        break;
                    }
                }
                if !attached {
                    let (bid, _) = lane_to_building_id(factory_id, None);
                    if let Ok(mut guard) = self.active_spans.write()
                        && let Some(span) = guard.values_mut().find(|s| s.building_id == bid)
                    {
                        span.tool_calls.push(tc);
                    }
                }
            }
            CategorizerEvent::FactoryCapabilityCompleted {
                factory_id,
                call_id,
                invocation_id,
                capability_name,
                capability_kind,
                success,
                result_summary,
            } => {
                let expected_name = format!("{capability_name} ({capability_kind})");
                let candidate_keys = [
                    format!("resp-{call_id}"),
                    format!("cat-{call_id}"),
                    format!("out-{call_id}"),
                ];
                let mut updated = false;
                for key in &candidate_keys {
                    self.mutate_in_flight_span(key, |span| {
                        if let Some(tc) = span.tool_calls.iter_mut().rev().find(|t| {
                            t.tool_call_id == *invocation_id
                                || (t.tool_name == expected_name && t.finished_at.is_none())
                        }) {
                            tc.output_summary = result_summary.clone();
                            tc.is_error = !*success;
                            tc.finished_at = Some(now);
                            tc.duration_ms = now
                                .signed_duration_since(tc.started_at)
                                .num_milliseconds()
                                .max(0) as u64;
                            updated = true;
                        }
                    });
                    if updated {
                        break;
                    }
                }
                if !updated {
                    let (bid, _) = lane_to_building_id(factory_id, None);
                    if let Ok(mut guard) = self.active_spans.write()
                        && let Some(span) = guard.values_mut().find(|s| s.building_id == bid)
                        && let Some(tc) = span.tool_calls.iter_mut().rev().find(|t| {
                            t.tool_call_id == *invocation_id
                                || (t.tool_name == expected_name && t.finished_at.is_none())
                        })
                    {
                        tc.output_summary = result_summary.clone();
                        tc.is_error = !*success;
                        tc.finished_at = Some(now);
                        tc.duration_ms = now
                            .signed_duration_since(tc.started_at)
                            .num_milliseconds()
                            .max(0) as u64;
                    }
                }
            }
            CategorizerEvent::ContextMeasured {
                call_id,
                lane,
                project_id,
                cached_input_tokens,
                uncached_input_tokens,
                context_report_json,
                latency_json,
            } => {
                let parsed_report = context_report_json
                    .as_ref()
                    .and_then(|v| serde_json::from_value::<ContextCompositionReportDto>(v.clone()).ok());
                let parsed_latency = latency_json
                    .as_ref()
                    .and_then(|v| serde_json::from_value::<anvil_protocol::WorkLatencyMetricsDto>(v.clone()).ok());
                if call_id.starts_with("fast-dispatch-") {
                    if let Some(pid) = project_id.as_deref() {
                        let builder_key = format!("builder:{pid}:{lane}");
                        self.mutate_in_flight_span(&builder_key, |span| {
                            if let Some(ref lat) = parsed_latency {
                                span.latency = Some(lat.clone());
                            }
                        });
                    }
                    let (building_id, building_label) =
                        lane_to_building_id("project", project_id.as_deref());
                    let fast_span = ExecutionSpanDto {
                        span_id: call_id.clone(),
                        building_id,
                        building_label,
                        kind: "fast_dispatch".to_string(),
                        project_id: project_id.clone(),
                        work_item_id: call_id.rsplit('-').next().map(str::to_string),
                        burst_id: None,
                        source_message_ids: Vec::new(),
                        status: "completed".to_string(),
                        input_text: "Deterministic post-settlement follow-up dispatch (0 LLM turns)"
                            .to_string(),
                        output_text: parsed_latency
                            .as_ref()
                            .map(|l| {
                                format!(
                                    "followup_dispatch={}ms (settlement={}ms, dispatch={}ms, queue_wait={}ms)",
                                    l.followup_dispatch_ms.unwrap_or(0),
                                    l.settlement_ms,
                                    l.dispatch_ms,
                                    l.queue_wait_ms
                                )
                            })
                            .unwrap_or_default(),
                        actual_prompt: String::new(),
                        supplied_context: "deterministic_fast_path".to_string(),
                        context_report: parsed_report,
                        model: "deterministic-fast-path".to_string(),
                        requested_model: None,
                        harness: Some(lane.clone()),
                        input_tokens: 0,
                        output_tokens: 0,
                        cached_input_tokens: 0,
                        uncached_input_tokens: 0,
                        latency: parsed_latency.clone(),
                        reasoning_summary: Some(
                            "Bypassed PM LLM turn to immediately dispatch eligible queued follow-up"
                                .to_string(),
                        ),
                        tool_calls: Vec::new(),
                        started_at: now,
                        finished_at: Some(now),
                        duration_ms: parsed_latency
                            .as_ref()
                            .and_then(|l| l.followup_dispatch_ms)
                            .unwrap_or(0),
                        failure_detail: None,
                        db_changes: Vec::new(),
                    };
                    self.persist_span(fast_span);
                } else {
                    let span_key = format!("resp-{call_id}");
                    self.mutate_in_flight_span(&span_key, |span| {
                        span.cached_input_tokens = *cached_input_tokens;
                        span.uncached_input_tokens = *uncached_input_tokens;
                        if let Some(ref report) = parsed_report {
                            span.context_report = Some(report.clone());
                        }
                        if let Some(ref lat) = parsed_latency {
                            span.latency = Some(lat.clone());
                        }
                    });
                }
            }
            CategorizerEvent::ResponderCompleted {
                call_id,
                burst_id,
                lane,
                project_id,
                model,
                output_preview,
                input_tokens,
                output_tokens,
                ..
            } => {
                let span_key = format!("resp-{call_id}");
                let (building_id, building_label) =
                    lane_to_building_id(lane, project_id.as_deref());
                let resolved_model = model
                    .clone()
                    .unwrap_or_else(|| self.llm_status.model.clone());
                let mut span = self.take_in_flight_span(&span_key).unwrap_or_else(|| {
                    ExecutionSpanDto {
                        span_id: span_key.clone(),
                        building_id,
                        building_label,
                        kind: lane.clone(),
                        project_id: project_id.clone(),
                        work_item_id: None,
                        burst_id: Some(burst_id.to_string()),
                        source_message_ids: Vec::new(),
                        status: "completed".to_string(),
                        input_text: String::new(),
                        output_text: String::new(),
                        actual_prompt: String::new(),
                        supplied_context: String::new(),
                        context_report: None,
                        model: resolved_model.clone(),
                        requested_model: None,
                        harness: None,
                        input_tokens: 0,
                        output_tokens: 0,
                        cached_input_tokens: 0,
                        uncached_input_tokens: 0,
                        latency: None,
                        reasoning_summary: None,
                        tool_calls: Vec::new(),
                        started_at: now,
                        finished_at: None,
                        duration_ms: 0,
                        failure_detail: None,
                        db_changes: Vec::new(),
                    }
                });
                span.status = "completed".to_string();
                span.model = resolved_model;
                span.output_text = output_preview.clone();
                span.input_tokens = *input_tokens;
                span.output_tokens = *output_tokens;
                span.uncached_input_tokens = span
                    .input_tokens
                    .saturating_sub(span.cached_input_tokens);
                if span.reasoning_summary.is_none() {
                    let tools_desc = if span.tool_calls.is_empty() {
                        "direct single-pass response".to_string()
                    } else {
                        let names: Vec<&str> = span
                            .tool_calls
                            .iter()
                            .map(|t| t.tool_name.as_str())
                            .take(6)
                            .collect();
                        format!("executed {} tool call(s): {}", span.tool_calls.len(), names.join(", "))
                    };
                    span.reasoning_summary = Some(truncate_preview(
                        &format!("{tools_desc} -> {}", truncate_preview(output_preview, 220)),
                        400,
                    ));
                }
                span.finished_at = Some(now);
                span.duration_ms = now
                    .signed_duration_since(span.started_at)
                    .num_milliseconds()
                    .max(0) as u64;
                span.normalize_prompt_cache();
                completed_cached_tokens = span.cached_input_tokens;
                self.persist_span(span);
            }
            CategorizerEvent::ResponderFailed {
                call_id,
                burst_id,
                lane,
                project_id,
                error,
                model,
                ..
            } => {
                let span_key = format!("resp-{call_id}");
                let (building_id, building_label) =
                    lane_to_building_id(lane, project_id.as_deref());
                let mut span = self.take_in_flight_span(&span_key).unwrap_or_else(|| {
                    ExecutionSpanDto {
                        span_id: span_key.clone(),
                        building_id,
                        building_label,
                        kind: lane.clone(),
                        project_id: project_id.clone(),
                        work_item_id: None,
                        burst_id: Some(burst_id.to_string()),
                        source_message_ids: Vec::new(),
                        status: "failed".to_string(),
                        input_text: String::new(),
                        output_text: String::new(),
                        actual_prompt: String::new(),
                        supplied_context: String::new(),
                        context_report: None,
                        model: self.llm_status.model.clone(),
                        requested_model: None,
                        harness: None,
                        input_tokens: 0,
                        output_tokens: 0,
                        cached_input_tokens: 0,
                        uncached_input_tokens: 0,
                        latency: None,
                        reasoning_summary: None,
                        tool_calls: Vec::new(),
                        started_at: now,
                        finished_at: None,
                        duration_ms: 0,
                        failure_detail: None,
                        db_changes: Vec::new(),
                    }
                });
                if let Some(model) = model.as_ref().filter(|model| !model.trim().is_empty()) {
                    span.model = model.clone();
                }
                span.status = "failed".to_string();
                if lane == "human_trier" {
                    span.output_text = error.clone();
                }
                span.failure_detail = Some(error.clone());
                span.finished_at = Some(now);
                span.duration_ms = now
                    .signed_duration_since(span.started_at)
                    .num_milliseconds()
                    .max(0) as u64;
                self.persist_span(span);
            }
            CategorizerEvent::FeederDispatched {
                project_id,
                worker_id,
                harness,
                model,
                requested_model,
                mode,
                work_ids,
                prompt_preview,
                disposition,
            } => {
                let building_id = format!("builder:{project_id}:{harness}");
                let span_id = format!(
                    "builder-{project_id}-{harness}-{}",
                    &Uuid::new_v4().simple().to_string()[..6]
                );
                let span = ExecutionSpanDto {
                    span_id: span_id.clone(),
                    building_id: building_id.clone(),
                    building_label: format!("Builder {harness} ({project_id})"),
                    kind: "builder".to_string(),
                    project_id: Some(project_id.clone()),
                    work_item_id: work_ids.first().cloned(),
                    burst_id: None,
                    source_message_ids: Vec::new(),
                    status: "running".to_string(),
                    input_text: truncate_preview(prompt_preview, 400),
                    output_text: String::new(),
                    actual_prompt: prompt_preview.clone(),
                    supplied_context: format!(
                        "Builder harness `{harness}` on machine `{worker_id}` (mode={mode}, disposition={disposition}, work_ids=[{}]) + synced stack-contract.md & scoped workspace",
                        work_ids.join(", ")
                    ),
                    context_report: None,
                    model: model.clone(),
                    requested_model: requested_model.clone(),
                    harness: Some(harness.clone()),
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_input_tokens: 0,
                    uncached_input_tokens: 0,
                    latency: None,
                    reasoning_summary: None,
                    tool_calls: Vec::new(),
                    started_at: now,
                    finished_at: None,
                    duration_ms: 0,
                    failure_detail: None,
                    db_changes: Vec::new(),
                };
                self.upsert_in_flight_span(building_id, span);
                // ANV-22 / H15: Record real project/work-item placement decision on actual builder
                // dispatch, tracked & fenced on `(is_writable_leader(), term, epoch)`.
                if self.leadership.is_writable_leader() {
                    let rt_place = self.clone();
                    let start_term = self.leadership.current_term();
                    let start_epoch = self.state_epoch();
                    let pid_owned = project_id.clone();
                    let wid_owned = work_ids.first().cloned();
                    let worker_owned = worker_id.clone();
                    let summary_owned = format!(
                        "Dispatched {harness} ({model}) for [{}]: {}",
                        work_ids.join(", "),
                        truncate_preview(prompt_preview, 100)
                    );
                    self.spawn_tracked_control_plane_task(async move {
                        if !rt_place.leadership().is_writable_leader()
                            || rt_place.leadership().current_term() != start_term
                            || rt_place.state_epoch() != start_epoch
                        {
                            return;
                        }
                        let _ = rt_place
                            .evaluate_and_record_placement(
                                Some(&pid_owned),
                                wid_owned.as_deref(),
                                None,
                                Some(&worker_owned),
                                &summary_owned,
                            )
                            .await;
                    });
                }
            }
            CategorizerEvent::SpecialistAgentUpdated {
                call_id,
                requested_model,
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
            } => {
                if let Some(call_id) = call_id {
                    self.mutate_in_flight_span(&format!("resp-{call_id}"), |span| {
                        span.harness.clone_from(target_harness);
                        span.requested_model.clone_from(requested_model);
                    });
                }
                let mut key = format!("specialist-{project_id}-{profile_id}");
                if let Some(call_id) = call_id {
                    key.push('-');
                    key.push_str(call_id);
                }
                if status == "running" {
                    let span = ExecutionSpanDto {
                        span_id: format!("{key}-{}", &Uuid::new_v4().simple().to_string()[..6]),
                        building_id: format!("agent_hall:{profile_id}"),
                        building_label: format!("Specialist: {profile_name} ({project_id})"),
                        kind: "specialist".to_string(),
                        project_id: Some(project_id.clone()),
                        work_item_id: None,
                        burst_id: None,
                        source_message_ids: Vec::new(),
                        status: "running".to_string(),
                        input_text: format!("Trigger: {trigger} (access={access})"),
                        output_text: String::new(),
                        actual_prompt: format!(
                            "Specialist `{profile_name}` ({profile_id}) triggered on `{project_id}` by `{trigger}`"
                        ),
                        supplied_context: format!(
                            "Project `{project_id}` read-only context; skills=[{}]",
                            skills.join(", ")
                        ),
                        context_report: None,
                        model: model
                            .clone()
                            .unwrap_or_else(|| self.llm_status.model.clone()),
                        requested_model: requested_model.clone(),
                        harness: target_harness.clone(),
                        input_tokens: *input_tokens,
                        output_tokens: *output_tokens,
                        cached_input_tokens: 0,
                        uncached_input_tokens: *input_tokens,
                        latency: None,
                        reasoning_summary: None,
                        tool_calls: Vec::new(),
                        started_at: now,
                        finished_at: None,
                        duration_ms: 0,
                        failure_detail: None,
                        db_changes: Vec::new(),
                    };
                    self.upsert_in_flight_span(key, span);
                } else {
                    let mut span = self.take_in_flight_span(&key).unwrap_or_else(|| ExecutionSpanDto {
                        span_id: format!("{key}-{}", &Uuid::new_v4().simple().to_string()[..6]),
                        building_id: format!("agent_hall:{profile_id}"),
                        building_label: format!("Specialist: {profile_name} ({project_id})"),
                        kind: "specialist".to_string(),
                        project_id: Some(project_id.clone()),
                        work_item_id: None,
                        burst_id: None,
                        source_message_ids: Vec::new(),
                        status: status.clone(),
                        input_text: format!("Trigger: {trigger} (access={access})"),
                        output_text: String::new(),
                        actual_prompt: format!("Specialist `{profile_name}` on `{project_id}`"),
                        supplied_context: format!("skills=[{}]", skills.join(", ")),
                        context_report: None,
                        model: model
                            .clone()
                            .unwrap_or_else(|| self.llm_status.model.clone()),
                        requested_model: requested_model.clone(),
                        harness: target_harness.clone(),
                        input_tokens: 0,
                        output_tokens: 0,
                        cached_input_tokens: 0,
                        uncached_input_tokens: 0,
                        latency: None,
                        reasoning_summary: None,
                        tool_calls: Vec::new(),
                        started_at: now,
                        finished_at: None,
                        duration_ms: 0,
                        failure_detail: None,
                        db_changes: Vec::new(),
                    });
                    span.status = if status == "error" || status == "failed" {
                        "failed".to_string()
                    } else {
                        "completed".to_string()
                    };
                    if let Some(m) = model {
                        span.model = m.clone();
                    }
                    if target_harness.is_some() {
                        span.harness.clone_from(target_harness);
                    }
                    span.input_tokens = *input_tokens;
                    span.output_tokens = *output_tokens;
                    span.uncached_input_tokens = *input_tokens;
                    let findings_block = if findings.is_empty() {
                        summary.clone()
                    } else {
                        format!("{summary}\n\nFindings:\n- {}", findings.join("\n- "))
                    };
                    span.output_text = findings_block;
                    span.reasoning_summary = Some(truncate_preview(summary, 300));
                    if span.status == "failed" {
                        span.failure_detail = Some(summary.clone());
                    }
                    span.finished_at = Some(now);
                    span.duration_ms = now
                        .signed_duration_since(span.started_at)
                        .num_milliseconds()
                        .max(0) as u64;
                    self.persist_span(span);
                }
            }
            CategorizerEvent::ReadOnlyPmConsultUpdated {
                consult_id,
                project_id,
                requester_profile_id,
                status,
                question_preview,
                answer_preview,
                model,
                input_tokens,
                output_tokens,
            } => {
                let key = format!("ropm-{consult_id}");
                if status == "running" {
                    let span = ExecutionSpanDto {
                        span_id: key.clone(),
                        building_id: format!("project:{project_id}"),
                        building_label: format!("Read-Only PM ({project_id})"),
                        kind: "readonly_pm".to_string(),
                        project_id: Some(project_id.clone()),
                        work_item_id: None,
                        burst_id: None,
                        source_message_ids: Vec::new(),
                        status: "running".to_string(),
                        input_text: question_preview.clone(),
                        output_text: String::new(),
                        actual_prompt: question_preview.clone(),
                        supplied_context: format!(
                            "Non-blocking Read-Only PM confer requested by specialist `{requester_profile_id}`"
                        ),
                        context_report: None,
                        model: model
                            .clone()
                            .unwrap_or_else(|| self.llm_status.model.clone()),
                        requested_model: None,
                        harness: None,
                        input_tokens: *input_tokens,
                        output_tokens: *output_tokens,
                        cached_input_tokens: 0,
                        uncached_input_tokens: *input_tokens,
                        latency: None,
                        reasoning_summary: None,
                        tool_calls: Vec::new(),
                        started_at: now,
                        finished_at: None,
                        duration_ms: 0,
                        failure_detail: None,
                        db_changes: Vec::new(),
                    };
                    self.upsert_in_flight_span(key, span);
                } else {
                    let mut span = self.take_in_flight_span(&key).unwrap_or_else(|| ExecutionSpanDto {
                        span_id: key.clone(),
                        building_id: format!("project:{project_id}"),
                        building_label: format!("Read-Only PM ({project_id})"),
                        kind: "readonly_pm".to_string(),
                        project_id: Some(project_id.clone()),
                        work_item_id: None,
                        burst_id: None,
                        source_message_ids: Vec::new(),
                        status: status.clone(),
                        input_text: question_preview.clone(),
                        output_text: String::new(),
                        actual_prompt: question_preview.clone(),
                        supplied_context: format!("Requester: {requester_profile_id}"),
                        context_report: None,
                        model: model
                            .clone()
                            .unwrap_or_else(|| self.llm_status.model.clone()),
                        requested_model: None,
                        harness: None,
                        input_tokens: 0,
                        output_tokens: 0,
                        cached_input_tokens: 0,
                        uncached_input_tokens: 0,
                        latency: None,
                        reasoning_summary: None,
                        tool_calls: Vec::new(),
                        started_at: now,
                        finished_at: None,
                        duration_ms: 0,
                        failure_detail: None,
                        db_changes: Vec::new(),
                    });
                    span.status = if status == "failed" { "failed" } else { "completed" }.to_string();
                    if let Some(m) = model {
                        span.model = m.clone();
                    }
                    span.input_tokens = *input_tokens;
                    span.output_tokens = *output_tokens;
                    span.uncached_input_tokens = *input_tokens;
                    if let Some(ans) = answer_preview {
                        span.output_text = ans.clone();
                        span.reasoning_summary = Some(truncate_preview(ans, 280));
                        if span.status == "failed" {
                            span.failure_detail = Some(ans.clone());
                        }
                    }
                    span.finished_at = Some(now);
                    span.duration_ms = now
                        .signed_duration_since(span.started_at)
                        .num_milliseconds()
                        .max(0) as u64;
                    self.persist_span(span);
                }
            }
            _ => {}
        }
        completed_cached_tokens
    }

    pub(crate) fn record_builder_span_tool(
        &self,
        project_id: &str,
        harness: &str,
        tool_call_id: &str,
        tool_name: &str,
        phase: &str,
        is_error: bool,
        summary: &str,
    ) {
        let key = format!("builder:{project_id}:{harness}");
        let now = Utc::now();
        self.mutate_in_flight_span(&key, |span| {
            if phase == "started" {
                span.tool_calls.push(ExecutionToolCallDto {
                    tool_call_id: tool_call_id.to_string(),
                    tool_name: tool_name.to_string(),
                    input_summary: summary.to_string(),
                    output_summary: String::new(),
                    is_error: false,
                    duration_ms: 0,
                    started_at: now,
                    finished_at: None,
                });
            } else if let Some(tc) = span
                .tool_calls
                .iter_mut()
                .rev()
                .find(|t| t.tool_call_id == tool_call_id || t.tool_name == tool_name)
            {
                tc.output_summary = summary.to_string();
                tc.is_error = is_error;
                tc.finished_at = Some(now);
                tc.duration_ms = now
                    .signed_duration_since(tc.started_at)
                    .num_milliseconds()
                    .max(0) as u64;
            }
        });
    }

    pub(crate) fn record_builder_span_reasoning(
        &self,
        project_id: &str,
        harness: &str,
        summary: &str,
    ) {
        let key = format!("builder:{project_id}:{harness}");
        self.mutate_in_flight_span(&key, |span| {
            span.reasoning_summary = Some(truncate_preview(summary, 400));
        });
    }

    pub(crate) fn record_builder_span_tokens(
        &self,
        project_id: &str,
        harness: &str,
        model: &str,
        input_tokens: u64,
        output_tokens: u64,
        cached_input_tokens: u64,
    ) {
        let key = format!("builder:{project_id}:{harness}");
        self.mutate_in_flight_span(&key, |span| {
            if !model.is_empty() {
                span.model = model.to_string();
            }
            span.input_tokens = span.input_tokens.saturating_add(input_tokens);
            span.output_tokens = span.output_tokens.saturating_add(output_tokens);
            span.cached_input_tokens = span
                .cached_input_tokens
                .saturating_add(cached_input_tokens.min(input_tokens))
                .min(span.input_tokens);
            span.uncached_input_tokens = span
                .input_tokens
                .saturating_sub(span.cached_input_tokens);
        });
    }

    pub(crate) fn finish_builder_span(
        &self,
        project_id: &str,
        harness: &str,
        model: &str,
        requested_model: Option<String>,
        status: &str,
        output_text: String,
        failure_detail: Option<String>,
    ) {
        let key = format!("builder:{project_id}:{harness}");
        let now = Utc::now();
        let Some(mut span) = self.take_in_flight_span(&key) else {
            return;
        };
        span.status = status.to_string();
        if !model.is_empty() {
            span.model = model.to_string();
        }
        if requested_model.is_some() {
            span.requested_model = requested_model;
        }
        if !output_text.trim().is_empty() {
            span.output_text = truncate_preview(&output_text, 1200);
        }
        span.failure_detail = failure_detail;
        span.finished_at = Some(now);
        span.duration_ms = now
            .signed_duration_since(span.started_at)
            .num_milliseconds()
            .max(0) as u64;
        // ANV-23 / H15: Automatically extract test/build/deployment command checks from builder tool
        // calls and attach them as durable WorkVerificationEvidence on the span's work item,
        // strictly tracked and fenced on `(is_writable_leader(), term, epoch)`.
        if self.leadership.is_writable_leader()
            && let Some(wid_str) = span.work_item_id.clone()
            && !span.tool_calls.is_empty()
        {
            let verification_ev = extract_command_verification_evidence(&span.tool_calls, harness);
            if !verification_ev.is_empty() {
                let rt = self.clone();
                let start_term = self.leadership.current_term();
                let start_epoch = self.state_epoch();
                let pid = ProjectId::new(project_id);
                let wid = WorkItemId::new(wid_str);
                self.spawn_tracked_control_plane_task(async move {
                    for ev in verification_ev {
                        if !rt.leadership().is_writable_leader()
                            || rt.leadership().current_term() != start_term
                            || rt.state_epoch() != start_epoch
                        {
                            return;
                        }
                        if let Ok(saved) = rt
                            .registry()
                            .record_verification_evidence_with_broadcast(
                                &pid,
                                &wid,
                                ev.clone(),
                                false,
                            )
                            .await
                            && rt.leadership().is_writable_leader()
                            && rt.leadership().current_term() == start_term
                            && rt.state_epoch() == start_epoch
                        {
                            let _ = rt.emit_event(DaemonEvent::WorkEvidenceRecorded {
                                project_id: pid.to_string(),
                                work_item_id: wid.to_string(),
                                evidence_json: serde_json::to_value(&ev)
                                    .unwrap_or_else(|_| json!({})),
                                work_item_json: serde_json::to_value(&saved).ok(),
                            });
                        }
                    }
                });
            }
        }
        self.persist_span(span);
    }

    pub(crate) fn record_outbound_span_started(
        &self,
        batch_id: &str,
        destination: &str,
        project_id: Option<String>,
        burst_id: Option<String>,
        input_summary: &str,
    ) {
        let now = Utc::now();
        let key = format!("out-{batch_id}");
        let span = ExecutionSpanDto {
            span_id: key.clone(),
            building_id: "outbound_bus".to_string(),
            building_label: "Outbound Chat Bus & Composer AI".to_string(),
            kind: "outbound_composer".to_string(),
            project_id,
            work_item_id: None,
            burst_id,
            source_message_ids: Vec::new(),
            status: "running".to_string(),
            input_text: truncate_preview(input_summary, 400),
            output_text: String::new(),
            actual_prompt: truncate_preview(input_summary, 2400),
            supplied_context: format!(
                "OutboundChatBus batch `{batch_id}` for destination `{destination}` (verified facts + widget anchors)"
            ),
            context_report: None,
            model: self
                .building_models_snapshot()
                .get("outbound_composer")
                .cloned()
                .unwrap_or_else(|| self.llm_status.model.clone()),
            requested_model: None,
            harness: None,
            input_tokens: 0,
            output_tokens: 0,
            cached_input_tokens: 0,
            uncached_input_tokens: 0,
            latency: None,
            reasoning_summary: None,
            tool_calls: Vec::new(),
            started_at: now,
            finished_at: None,
            duration_ms: 0,
            failure_detail: None,
            db_changes: Vec::new(),
        };
        self.upsert_in_flight_span(key, span);
    }

    pub(crate) fn record_outbound_span_completed(
        &self,
        batch_id: &str,
        destination: &str,
        project_id: Option<&str>,
        model: Option<&str>,
        content: &str,
        input_tokens: u64,
        output_tokens: u64,
    ) {
        let now = Utc::now();
        let key = format!("out-{batch_id}");
        let mut span = self.take_in_flight_span(&key).unwrap_or_else(|| ExecutionSpanDto {
            span_id: key.clone(),
            building_id: "outbound_bus".to_string(),
            building_label: "Outbound Chat Bus & Composer AI".to_string(),
            kind: "outbound_composer".to_string(),
            project_id: project_id.map(str::to_string),
            work_item_id: None,
            burst_id: None,
            source_message_ids: Vec::new(),
            status: "completed".to_string(),
            input_text: format!("Outbound batch `{batch_id}` -> {destination}"),
            output_text: String::new(),
            actual_prompt: String::new(),
            supplied_context: format!("Destination `{destination}`"),
            context_report: None,
            model: model
                .unwrap_or(&self.llm_status.model)
                .to_string(),
            requested_model: None,
            harness: None,
            input_tokens: 0,
            output_tokens: 0,
            cached_input_tokens: 0,
            uncached_input_tokens: 0,
            latency: None,
            reasoning_summary: None,
            tool_calls: Vec::new(),
            started_at: now,
            finished_at: None,
            duration_ms: 0,
            failure_detail: None,
            db_changes: Vec::new(),
        });
        span.status = "completed".to_string();
        if let Some(m) = model
            && !m.trim().is_empty()
        {
            span.model = m.to_string();
        }
        let cached_input_tokens = anvil_categorizer::take_outbound_batch_cached_tokens(batch_id)
            .max(span.cached_input_tokens)
            .min(input_tokens);
        span.input_tokens = input_tokens;
        span.output_tokens = output_tokens;
        span.cached_input_tokens = cached_input_tokens;
        span.uncached_input_tokens = input_tokens.saturating_sub(cached_input_tokens);
        span.output_text = truncate_preview(content, 1600);
        span.reasoning_summary = Some(format!(
            "Composed outbound reply to `{destination}` ({} chars)",
            content.chars().count()
        ));
        span.finished_at = Some(now);
        span.duration_ms = now
            .signed_duration_since(span.started_at)
            .num_milliseconds()
            .max(0) as u64;
        let recorded_model = (!span.model.trim().is_empty()).then(|| span.model.clone());
        self.persist_span(span);
        if input_tokens > 0 || output_tokens > 0 {
            let _ = self.emit_event(DaemonEvent::LlmUsageRecorded {
                call_id: format!("out:{batch_id}"),
                lane: "outbound_composer".to_string(),
                project_id: project_id.map(str::to_string),
                source_label: "Outbound Composer".to_string(),
                model: recorded_model,
                input_tokens,
                output_tokens,
                cached_input_tokens,
            });
        }
    }

    pub(crate) fn record_outbound_span_failed(&self, batch_id: &str, error: &str) {
        let now = Utc::now();
        let key = format!("out-{batch_id}");
        if let Some(mut span) = self.take_in_flight_span(&key) {
            span.status = "failed".to_string();
            span.failure_detail = Some(error.to_string());
            span.finished_at = Some(now);
            span.duration_ms = now
                .signed_duration_since(span.started_at)
                .num_milliseconds()
                .max(0) as u64;
            self.persist_span(span);
        }
    }

    pub(crate) fn persist_span(&self, mut span: ExecutionSpanDto) {
        span.normalize_prompt_cache();
        let _ = self.store().upsert_execution_span(&span);
        if self.leadership().is_writable_leader() {
            let _ = self.emit_event(DaemonEvent::ExecutionSpanRecorded { span });
        }
    }

    /// Inspect live & recent execution spans, prompts, context, reasoning, tokens, tool calls,
    /// failure details, and DB changes for any clicked Iso building (`ANV-14`).
    pub async fn inspect_building_execution(
        &self,
        building_id: &str,
        limit: usize,
    ) -> Result<BuildingDebugSnapshotDto> {
        let normalized_id = self.normalize_debug_building_id(building_id).await;
        let (project_id, harness, target_role) = parse_building_dimensions(&normalized_id);

        let mut spans = self
            .store()
            .list_execution_spans_for_building(&normalized_id, limit)
            .unwrap_or_default();

        // Only fall back to project-level spans when inspecting the Project Manager building
        // itself (never mix PM spans into an unused Builder bay!).
        if spans.is_empty()
            && normalized_id.starts_with("project:")
            && let Some(ref pid) = project_id
        {
            spans = self
                .store()
                .list_execution_spans_for_project(pid, limit)
                .unwrap_or_default()
                .into_iter()
                .filter(|s| !s.building_id.starts_with("builder:"))
                .collect();
        }

        let active_span = self
            .find_in_flight_span_for_building(&normalized_id)
            .map(|mut span| {
                span.normalize_prompt_cache();
                span
            });
        let live_context = self
            .inspect_context_composition(project_id.as_deref(), &target_role, harness.as_deref())
            .await
            .ok();

        let recent_db_changes = self
            .collect_recent_db_changes_for_building(&normalized_id, project_id.as_deref(), 20);

        let mut total_in = 0u64;
        let mut total_out = 0u64;
        let mut total_cached = 0u64;
        if let Some(ref active) = active_span {
            total_in += active.input_tokens;
            total_out += active.output_tokens;
            total_cached += active.cached_input_tokens;
        }
        for s in &spans {
            total_in += s.input_tokens;
            total_out += s.output_tokens;
            total_cached += s.cached_input_tokens;
        }

        let current_model = match active_span.as_ref().or_else(|| spans.first()) {
            Some(span)
                if (matches!(normalized_id.as_str(), "agent_hall" | "human_trier")
                    || normalized_id.starts_with("agent_hall:"))
                    && !span.model.is_empty() =>
            {
                Some(span.model.clone())
            }
            _ => {
                self.resolve_building_current_model(
                    &normalized_id,
                    project_id.as_deref(),
                    harness.as_deref(),
                )
                .await
            }
        };
        let building_label = active_span
            .as_ref()
            .map(|s| s.building_label.clone())
            .or_else(|| spans.first().map(|s| s.building_label.clone()))
            .unwrap_or_else(|| friendly_building_label(&normalized_id));

        Ok(BuildingDebugSnapshotDto {
            building_id: normalized_id,
            building_label,
            project_id,
            harness,
            current_model,
            active_span,
            recent_spans: spans,
            live_context,
            recent_db_changes,
            total_input_tokens: total_in,
            total_output_tokens: total_out,
            total_cached_input_tokens: total_cached,
            total_uncached_input_tokens: total_in.saturating_sub(total_cached),
            generated_at: Utc::now(),
        })
    }

    async fn normalize_debug_building_id(&self, raw: &str) -> String {
        let trimmed = raw.trim();
        // Resolve `builder:<pid>:<harness>` directly
        if trimmed.starts_with("builder:") {
            return trimmed.to_string();
        }
        // Resolve Iso `project:<index>` node IDs to `project:<project_id>` (only when numeric index)
        if let Some(rest) = trimmed.strip_prefix("project:")
            && let Ok(idx) = rest.parse::<usize>()
        {
            if let Ok(ctx) = self.registry().global_context().await
                && let Some(snap) = ctx.projects.get(idx)
            {
                return format!("project:{}", snap.project.id);
            }
        }
        // Resolve `fs:<project_id>@<worker>:<harness>` or `fs:<project_id>@<worker>`
        if let Some(rest) = trimmed.strip_prefix("fs:")
            && let Some((pid, worker_part)) = rest.split_once('@')
        {
            if let Some((_worker, explicit_harness)) = worker_part.split_once(':')
                && !explicit_harness.trim().is_empty()
            {
                return format!("builder:{pid}:{}", explicit_harness.trim());
            }
            if let Ok(Some(proj)) = self.registry().get_project(&ProjectId::new(pid)).await {
                return format!("builder:{}:{}", proj.id, proj.properties.preferred_harness);
            }
        }
        trimmed.to_string()
    }

    async fn resolve_building_current_model(
        &self,
        building_id: &str,
        project_id: Option<&str>,
        harness: Option<&str>,
    ) -> Option<String> {
        let models = self.building_models_snapshot();
        if let Some(pid) = project_id {
            if harness.is_some() {
                if let Ok(Some(proj)) = self.registry().get_project(&ProjectId::new(pid)).await {
                    return Some(proj.properties.preferred_model);
                }
            } else if let Some(m) = models.get(&format!("project_manager:{pid}")) {
                return Some(m.clone());
            } else if let Some(m) = models.get("project_manager") {
                return Some(m.clone());
            }
        }
        let slot = match building_id {
            "belt" => "categorizer",
            "outbound_bus" => "outbound_composer",
            "lane_q" => "lane_q",
            "lane_unsure" => "lane_unsure",
            "lane_ops" => "system_ops",
            "goal_director" => "goal_director",
            "quota_strategist" => "quota_strategist",
            "human_trier" => "human_trier",
            "inbox_steward" => "inbox_steward",
            other => other,
        };
        models
            .get(slot)
            .cloned()
            .or_else(|| Some(self.llm_status.model.clone()))
    }

    fn collect_recent_db_changes_for_building(
        &self,
        building_id: &str,
        project_id: Option<&str>,
        limit: usize,
    ) -> Vec<DbChangeRecordDto> {
        let events = self
            .store()
            .recent_events(600)
            .unwrap_or_default();
        let is_global_overview = matches!(building_id, "global" | "history" | "router_splitter");
        let mut out = Vec::new();
        for env in events.into_iter().rev() {
            if out.len() >= limit {
                break;
            }
            let rec = match &env.event {
                DaemonEvent::WorkItemChanged {
                    project_id: pid,
                    work_item_id,
                    title,
                    status,
                    ..
                } if project_id == Some(pid.as_str()) || is_global_overview => {
                    Some(DbChangeRecordDto {
                        table: "work_items".to_string(),
                        operation: format!("status={status}"),
                        entity_id: format!("{pid}/{work_item_id}"),
                        summary: format!("{work_item_id}: {title} ({status})"),
                        timestamp: env.timestamp,
                    })
                }
                DaemonEvent::WorkEvidenceRecorded {
                    project_id: pid,
                    work_item_id,
                    evidence_json,
                    ..
                } if project_id == Some(pid.as_str())
                    || building_id == "human_trier"
                    || is_global_overview =>
                {
                    let ev_kind = evidence_json
                        .get("kind")
                        .and_then(|v| v.as_str())
                        .unwrap_or("evidence");
                    let ev_title = evidence_json
                        .get("title")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Verification evidence");
                    let ev_summary = evidence_json
                        .get("summary")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let ev_status = evidence_json
                        .get("status")
                        .and_then(|v| v.as_str())
                        .unwrap_or("info");
                    Some(DbChangeRecordDto {
                        table: "work_evidence".to_string(),
                        operation: format!("record({ev_kind})"),
                        entity_id: format!("{pid}/{work_item_id}"),
                        summary: format!("{ev_title}: {} ({ev_status})", truncate_preview(ev_summary, 90)),
                        timestamp: env.timestamp,
                    })
                }
                DaemonEvent::KbDocWritten {
                    project_id: pid,
                    slug,
                    title,
                    ..
                } if project_id == Some(pid.as_str()) || is_global_overview => {
                    Some(DbChangeRecordDto {
                        table: "knowledge_base".to_string(),
                        operation: "upsert_doc".to_string(),
                        entity_id: format!("{pid}/{slug}.md"),
                        summary: format!("Wrote KB doc '{title}' ({slug}.md)"),
                        timestamp: env.timestamp,
                    })
                }
                DaemonEvent::LeaseChanged {
                    project_id: pid,
                    lease_id,
                    harness,
                    state,
                    ..
                } if project_id == Some(pid.as_str()) || is_global_overview => {
                    Some(DbChangeRecordDto {
                        table: "project_leases".to_string(),
                        operation: format!("state={state}"),
                        entity_id: lease_id.clone(),
                        summary: format!("{harness} lease {lease_id} -> {state}"),
                        timestamp: env.timestamp,
                    })
                }
                DaemonEvent::ProjectUpserted {
                    project_id: pid,
                    name,
                    ..
                } if project_id == Some(pid.as_str())
                    || building_id == "belt"
                    || is_global_overview =>
                {
                    Some(DbChangeRecordDto {
                        table: "projects".to_string(),
                        operation: "upsert".to_string(),
                        entity_id: pid.clone(),
                        summary: format!("Updated project '{name}'"),
                        timestamp: env.timestamp,
                    })
                }
                DaemonEvent::GlobalGoalUpdated { goal }
                    if building_id == "goal_director" || is_global_overview =>
                {
                    Some(DbChangeRecordDto {
                        table: "global_goals".to_string(),
                        operation: "upsert".to_string(),
                        entity_id: goal.id.clone(),
                        summary: format!("Goal '{}' ({:?})", goal.title, goal.status),
                        timestamp: env.timestamp,
                    })
                }
                DaemonEvent::GoalDispatchUpdated { dispatch }
                    if building_id == "goal_director"
                        || project_id == Some(dispatch.project_id.as_str()) =>
                {
                    Some(DbChangeRecordDto {
                        table: "goal_dispatches".to_string(),
                        operation: format!("{:?}", dispatch.status).to_ascii_lowercase(),
                        entity_id: dispatch.id.clone(),
                        summary: format!(
                            "Dispatch '{}' -> {} ({:?})",
                            dispatch.title, dispatch.project_id, dispatch.status
                        ),
                        timestamp: env.timestamp,
                    })
                }
                DaemonEvent::ScheduledTaskChanged {
                    task_id,
                    title,
                    action,
                    ..
                } if building_id == "scheduler" || is_global_overview => {
                    Some(DbChangeRecordDto {
                        table: "scheduled_tasks".to_string(),
                        operation: action.clone(),
                        entity_id: task_id.clone(),
                        summary: format!("Schedule '{title}' ({action})"),
                        timestamp: env.timestamp,
                    })
                }
                DaemonEvent::InboxCurationUpdated {
                    active_curations,
                    summary,
                    ..
                } if building_id == "inbox_steward" || is_global_overview => {
                    Some(DbChangeRecordDto {
                        table: "inbox_curation_decisions".to_string(),
                        operation: format!("active={active_curations}"),
                        entity_id: "inbox_steward".to_string(),
                        summary: summary
                            .clone()
                            .unwrap_or_else(|| format!("{active_curations} active inbox curations")),
                        timestamp: env.timestamp,
                    })
                }
                DaemonEvent::InboxStewardConfigUpdated { config }
                    if building_id == "inbox_steward" || is_global_overview =>
                {
                    Some(DbChangeRecordDto {
                        table: "runtime_meta".to_string(),
                        operation: if config.enabled { "enabled" } else { "disabled" }.to_string(),
                        entity_id: "inbox_steward_config".to_string(),
                        summary: format!(
                            "Inbox Steward config updated (enabled={}, auto_approve_reviews={})",
                            config.enabled, config.allow_auto_approve_reviews
                        ),
                        timestamp: env.timestamp,
                    })
                }
                DaemonEvent::ComposableContextChanged {
                    context_id,
                    name,
                    action,
                    ..
                } if building_id == "contexts_hub" || is_global_overview => {
                    Some(DbChangeRecordDto {
                        table: "composable_contexts".to_string(),
                        operation: action.clone(),
                        entity_id: context_id.clone(),
                        summary: format!("Context '{name}' ({action})"),
                        timestamp: env.timestamp,
                    })
                }
                DaemonEvent::ExecutionCheckpointUpdated { checkpoint }
                    if project_id == Some(checkpoint.project_id.as_str())
                        || is_global_overview =>
                {
                    Some(DbChangeRecordDto {
                        table: "execution_checkpoints".to_string(),
                        operation: checkpoint.status.clone(),
                        entity_id: checkpoint.checkpoint_id.clone(),
                        summary: format!(
                            "Checkpoint {} ({}) on {}",
                            checkpoint.checkpoint_id, checkpoint.trigger_reason, checkpoint.worker_id
                        ),
                        timestamp: env.timestamp,
                    })
                }
                DaemonEvent::PlacementDecisionRecorded { decision }
                    if building_id == "cluster_mesh"
                        || building_id == "lane_ops"
                        || (project_id.is_some() && decision.project_id.as_deref() == project_id) =>
                {
                    Some(DbChangeRecordDto {
                        table: "placement_decisions".to_string(),
                        operation: decision.strategy.clone(),
                        entity_id: decision.decision_id.clone(),
                        summary: format!(
                            "Placed '{}' -> {}",
                            truncate_preview(&decision.task_summary, 60),
                            decision.chosen_node_label.as_deref().unwrap_or("unassigned")
                        ),
                        timestamp: env.timestamp,
                    })
                }
                DaemonEvent::OutboundDelivered {
                    message_id,
                    destination,
                    content,
                    ..
                } if building_id == "outbound_bus" => Some(DbChangeRecordDto {
                    table: "chat_messages".to_string(),
                    operation: "outbound_delivered".to_string(),
                    entity_id: message_id.clone(),
                    summary: format!("Delivered to {destination}: {}", truncate_preview(content, 80)),
                    timestamp: env.timestamp,
                }),
                _ => None,
            };
            if let Some(r) = rec {
                out.push(r);
            }
        }
        out
    }

    // ========================================================================
    // ANV-20 — Make Context Composition Transparent
    // ========================================================================

    /// Compute a transparent pre-execution context composition report detailing every included
    /// and excluded KB doc, project history item, skill, instruction, and conversation turn,
    /// why each was selected or excluded, and estimated token usage (`ANV-20`).
    pub async fn inspect_context_composition(
        &self,
        project_id: Option<&str>,
        target_role: &str,
        harness: Option<&str>,
    ) -> Result<ContextCompositionReportDto> {
        let normalized_role = target_role.trim().to_ascii_lowercase();
        let canonical_role = match normalized_role.as_str() {
            "builder" | "coding_builder" => "builder",
            "builder_master" | "master_builder" => "builder_master",
            "specialist" | "specialist_agent" | "agent_hall" => "specialist",
            "system_ops" | "ops" | "lane_ops" => "system_ops",
            "browser_ops" | "browser_subagent" => "browser_ops",
            "readonly_pm" | "ro_pm" => "readonly_pm",
            "human_trier" | "trier" => "human_trier",
            "artifact_producer" | "producer" | "videographer" => "artifact_producer",
            "categorizer" | "belt" => "categorizer",
            "discovery" | "project_discovery" => "discovery",
            "general_q" | "lane_q" | "q" => "general_q",
            "project_question" | "project_qa" => "project_question",
            "lookback" | "lane_unsure" | "unsure" | "clarify" => "lookback",
            "goal_director" => "goal_director",
            "quota_strategist" => "quota_strategist",
            "efficiency_architect" | "efficiency" | "eff" => "efficiency_architect",
            "aside_advisor" | "aside" | "chat_aside" => "aside_advisor",
            "outbound_composer" | "outbound_bus" | "outbound" => "outbound_composer",
            "inbox_steward" | "inbox_curator" | "inbox" => "inbox_steward",
            _ => "project_manager",
        };
        let role_enum = match canonical_role {
            "builder" | "builder_master" => CompositionRole::Builder,
            "specialist" => CompositionRole::Specialist,
            "system_ops" | "browser_ops" | "efficiency_architect" | "aside_advisor" => {
                CompositionRole::SystemOps
            }
            "readonly_pm" => CompositionRole::ReadOnlyPm,
            "human_trier" => CompositionRole::HumanTrier,
            "artifact_producer" => CompositionRole::ArtifactProducer,
            "inbox_steward" => CompositionRole::InboxSteward,
            _ => CompositionRole::ProjectManager,
        };
        let is_builder_role = matches!(canonical_role, "builder" | "builder_master");
        let role_injects_kb = matches!(
            canonical_role,
            "project_manager"
                | "builder"
                | "builder_master"
                | "readonly_pm"
                | "specialist"
                | "project_question"
                | "artifact_producer"
        );
        let role_injects_history = matches!(
            canonical_role,
            "project_manager"
                | "builder"
                | "builder_master"
                | "readonly_pm"
                | "specialist"
                | "project_question"
                | "goal_director"
                | "quota_strategist"
        );
        let role_injects_root_md = is_builder_role;
        let role_injects_skills = matches!(canonical_role, "builder" | "builder_master" | "specialist");
        let role_chat_tail_window: usize = match canonical_role {
            "categorizer" => 8,
            "lookback" => 20,
            "project_manager" | "general_q" | "project_question" => HISTORY_TAIL_WINDOW,
            "outbound_composer" => 4,
            _ => 0,
        };

        let pid_opt = project_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ProjectId::new);
        let project = match pid_opt.as_ref() {
            Some(pid) => self.registry().get_project(pid).await.ok().flatten(),
            None => None,
        };
        let context_policy = project
            .as_ref()
            .map(|p| p.properties.default_context_policy)
            .unwrap_or(ContextPolicy::ProjectOnly);
        let effective_harness_kind = if canonical_role == "builder_master" {
            HarnessKind::Master
        } else {
            harness
                .and_then(HarnessKind::parse_loose)
                .or_else(|| project.as_ref().map(|p| p.properties.preferred_harness))
                .unwrap_or_default()
        };
        let builder_channel = match effective_harness_kind {
            HarnessKind::Claude => "stack-contract.md -> --append-system-prompt + turn delta",
            HarnessKind::Codex => "stack-contract.md -> developerInstructions + turn inject",
            HarnessKind::Pi => "stack-contract.md -> before_agent_start systemPromptOptions",
            HarnessKind::Agy => "stack-contract.md -> authoritative turn prefix delta",
            HarnessKind::Master => {
                "split_master_and_subordinate_contract -> Master (anvil-drive) + Subordinate"
            }
            HarnessKind::OpenCode => "stack-contract.md -> managed harness contract",
        };
        let project_node_id = pid_opt.as_ref().map(|p| format!("project:{p}"));

        let mut included_kb_docs = Vec::new();
        let mut project_history = Vec::new();
        let mut selected_skills = Vec::new();
        let mut active_instructions = Vec::new();
        let mut relevant_conversations = Vec::new();
        let mut excluded_context = Vec::new();

        // 1. Knowledge-base documents (role-accurate: only roles that actually inject project KB)
        if let Some(ref pid) = pid_opt {
            let docs = self
                .registry()
                .kb()
                .list_docs(pid)
                .await
                .unwrap_or_default();
            if !role_injects_kb {
                for doc in docs {
                    let doc_chars = doc.content.chars().count();
                    excluded_context.push(ContextExclusionItemDto {
                        id: format!("kb:{}", doc.slug),
                        category: "kb".to_string(),
                        title: doc.title,
                        source: format!("{}.md", doc.slug),
                        chars: doc_chars,
                        estimated_tokens: estimate_tokens(doc_chars),
                        exclusion_reason: format!(
                            "Excluded: role `{canonical_role}` does not inject project KB documents"
                        ),
                    });
                }
            } else if canonical_role == "specialist" {
                for (idx, doc) in docs.into_iter().enumerate() {
                    let full_chars = doc.content.chars().count();
                    if idx < 12 {
                        let line = format!("- {}.md: {}", doc.slug, doc.title);
                        let line_chars = line.chars().count();
                        included_kb_docs.push(ContextSelectionItemDto {
                            id: format!("kb:{}", doc.slug),
                            category: "kb".to_string(),
                            title: doc.title,
                            source: format!("{}.md", doc.slug),
                            chars: line_chars,
                            estimated_tokens: estimate_tokens(line_chars),
                            selection_reason:
                                "Specialist receives 12-doc KB slug/title index (full body read on demand)"
                                    .to_string(),
                            preview: Some(line.clone()),
                            full_content: Some(line),
                            origin_kind: Some("project_kb".to_string()),
                            origin_label: Some("Project KB Index".to_string()),
                            origin_location: Some(format!("projects/{pid}/kb/{}.md", doc.slug)),
                            injection_channel: Some("user_prompt (specialist KB title index)".to_string()),
                            source_node_id: project_node_id.clone(),
                        });
                        if full_chars > line_chars {
                            excluded_context.push(ContextExclusionItemDto {
                                id: format!("kb:{}:body", doc.slug),
                                category: "kb".to_string(),
                                title: format!("{} (full body omitted)", doc.slug),
                                source: format!("{}.md", doc.slug),
                                chars: full_chars - line_chars,
                                estimated_tokens: estimate_tokens(full_chars - line_chars),
                                exclusion_reason:
                                    "Specialist prompt injects title index only; full KB body fetched on demand"
                                        .to_string(),
                            });
                        }
                    } else {
                        excluded_context.push(ContextExclusionItemDto {
                            id: format!("kb:{}", doc.slug),
                            category: "kb".to_string(),
                            title: doc.title,
                            source: format!("{}.md", doc.slug),
                            chars: full_chars,
                            estimated_tokens: estimate_tokens(full_chars),
                            exclusion_reason: "Excluded: beyond 12-doc Specialist KB index cap"
                                .to_string(),
                        });
                    }
                }
            } else {
                let mut used_chars = 0usize;
                for doc in docs {
                    let header_overhead = doc.title.len() + doc.slug.len() + 14;
                    let doc_chars = doc.content.chars().count();
                    if used_chars + 24 < KB_BUDGET_CHARS {
                        let remaining = KB_BUDGET_CHARS.saturating_sub(used_chars + header_overhead);
                        let taken = doc_chars.min(remaining);
                        let truncated = doc_chars > remaining;
                        used_chars += taken + header_overhead;
                        let taken_body: String = doc.content.chars().take(taken).collect();
                        included_kb_docs.push(ContextSelectionItemDto {
                            id: format!("kb:{}", doc.slug),
                            category: "kb".to_string(),
                            title: doc.title.clone(),
                            source: format!("{}.md", doc.slug),
                            chars: taken,
                            estimated_tokens: estimate_tokens(taken),
                            selection_reason: if doc.slug == "overview" {
                                "Primary project overview doc (always prioritized first)".to_string()
                            } else if truncated {
                                format!(
                                    "Included sequentially (truncated to fit {KB_BUDGET_CHARS}-char KB budget)"
                                )
                            } else {
                                format!("Fits within {KB_BUDGET_CHARS}-char project KB budget")
                            },
                            preview: Some(truncate_preview(&doc.content, 240)),
                            full_content: Some(taken_body),
                            origin_kind: Some("project_kb".to_string()),
                            origin_label: Some("Project KB".to_string()),
                            origin_location: Some(format!("projects/{pid}/kb/{}.md", doc.slug)),
                            injection_channel: Some(if is_builder_role {
                                builder_channel.to_string()
                            } else {
                                format!("user_prompt ({canonical_role} project plinth KB)")
                            }),
                            source_node_id: project_node_id.clone(),
                        });
                        if truncated {
                            let dropped = doc_chars - taken;
                            excluded_context.push(ContextExclusionItemDto {
                                id: format!("kb:{}:overflow", doc.slug),
                                category: "kb".to_string(),
                                title: format!("{} (tail overflow)", doc.title),
                                source: format!("{}.md", doc.slug),
                                chars: dropped,
                                estimated_tokens: estimate_tokens(dropped),
                                exclusion_reason: format!(
                                    "Truncated by {KB_BUDGET_CHARS}-char KB summary budget"
                                ),
                            });
                        }
                    } else {
                        excluded_context.push(ContextExclusionItemDto {
                            id: format!("kb:{}", doc.slug),
                            category: "kb".to_string(),
                            title: doc.title,
                            source: format!("{}.md", doc.slug),
                            chars: doc_chars,
                            estimated_tokens: estimate_tokens(doc_chars),
                            exclusion_reason: format!(
                                "Excluded: {KB_BUDGET_CHARS}-char KB budget already exhausted by earlier docs"
                            ),
                        });
                    }
                }
            }
        }

        // 2. Project history (role-accurate open stack + recent completed window vs excluded)
        if let Some(ref pid) = pid_opt {
            let all_items = self
                .registry()
                .list_work_items(pid)
                .await
                .unwrap_or_default();
            if !role_injects_history {
                for wi in all_items.into_iter().take(20) {
                    let chars = wi.title.len() + wi.prompt.len();
                    excluded_context.push(ContextExclusionItemDto {
                        id: wi.id.to_string(),
                        category: "project_history".to_string(),
                        title: format!("[{}] {}", wi.status.as_str(), wi.title),
                        source: format!("projects/{pid}/stack"),
                        chars,
                        estimated_tokens: estimate_tokens(chars),
                        exclusion_reason: format!(
                            "Excluded: role `{canonical_role}` does not inject project work-item stack"
                        ),
                    });
                }
            } else {
                let completed_window = if canonical_role == "project_manager" {
                    5
                } else {
                    COMPLETED_WORK_HISTORY_WINDOW
                };
                let mut completed_seen = 0usize;
                for wi in all_items {
                    let text = format!(
                        "{}: {}\nStatus: {} (priority {})\n{}",
                        wi.id,
                        wi.title,
                        wi.status.as_str(),
                        wi.priority,
                        wi.result_summary
                            .as_deref()
                            .or(wi.progress_note.as_deref())
                            .unwrap_or(&wi.prompt)
                    );
                    let chars = text.chars().count();
                    if wi.status.is_open() {
                        project_history.push(ContextSelectionItemDto {
                            id: wi.id.to_string(),
                            category: "project_history".to_string(),
                            title: format!("[{}] {}", wi.status.as_str(), wi.title),
                            source: format!("projects/{pid}/stack"),
                            chars,
                            estimated_tokens: estimate_tokens(chars),
                            selection_reason: format!(
                                "Open stack item (priority {}, status={})",
                                wi.priority,
                                wi.status.as_str()
                            ),
                            preview: Some(truncate_preview(&wi.prompt, 180)),
                            full_content: Some(text),
                            origin_kind: Some("stack_state".to_string()),
                            origin_label: Some("Project Stack DB".to_string()),
                            origin_location: Some(format!(
                                "projects.db -> work_items/{pid}/{}",
                                wi.id
                            )),
                            injection_channel: Some(if is_builder_role {
                                builder_channel.to_string()
                            } else {
                                format!("user_prompt ({canonical_role} active stack)")
                            }),
                            source_node_id: project_node_id.clone(),
                        });
                    } else if wi.status == WorkItemStatus::Completed {
                        completed_seen += 1;
                        if completed_seen <= completed_window {
                            project_history.push(ContextSelectionItemDto {
                                id: wi.id.to_string(),
                                category: "project_history".to_string(),
                                title: format!("[completed] {}", wi.title),
                                source: format!("projects/{pid}/history"),
                                chars,
                                estimated_tokens: estimate_tokens(chars),
                                selection_reason: format!(
                                    "Within most recent {completed_window} completed work items for `{canonical_role}`"
                                ),
                                preview: wi.result_summary.as_deref().map(|s| truncate_preview(s, 180)),
                                full_content: Some(text),
                                origin_kind: Some("stack_state".to_string()),
                                origin_label: Some("Project Stack History".to_string()),
                                origin_location: Some(format!(
                                    "projects.db -> work_items/{pid}/{}",
                                    wi.id
                                )),
                                injection_channel: Some(if is_builder_role {
                                    builder_channel.to_string()
                                } else {
                                    format!("user_prompt ({canonical_role} completed history)")
                                }),
                                source_node_id: project_node_id.clone(),
                            });
                        } else {
                            excluded_context.push(ContextExclusionItemDto {
                                id: wi.id.to_string(),
                                category: "project_history".to_string(),
                                title: format!("[completed] {}", wi.title),
                                source: format!("projects/{pid}/history"),
                                chars,
                                estimated_tokens: estimate_tokens(chars),
                                exclusion_reason: format!(
                                    "Older than the {completed_window}-item completed history window"
                                ),
                            });
                        }
                    } else {
                        excluded_context.push(ContextExclusionItemDto {
                            id: wi.id.to_string(),
                            category: "project_history".to_string(),
                            title: format!("[{}] {}", wi.status.as_str(), wi.title),
                            source: format!("projects/{pid}/history"),
                            chars,
                            estimated_tokens: estimate_tokens(chars),
                            exclusion_reason: format!(
                                "Terminal item ({}) omitted from default active prompt",
                                wi.status.as_str()
                            ),
                        });
                    }
                }
            }
        }

        // 3. Active instructions, Built-in System Prompts (100% verbatim), Sub-Agent Prompts,
        //    Agent Hall Profiles, Built-in Process Contexts & Composable Contexts
        let bundle = compose_project_contexts(
            &self.registry(),
            pid_opt.as_ref(),
            &[],
            &[],
            role_enum,
            harness,
        )
        .await;
        let active_ctx_ids: BTreeSet<String> = bundle
            .active
            .iter()
            .map(|c| c.id.clone())
            .collect();

        // 3a. Exact verbatim built-in system prompts (+ companion sub-agent prompts owned by this building)
        let mut live_builder_contract: Option<String> = None;
        if is_builder_role
            && let Some(ref pid) = pid_opt
        {
            let rendered = build_stack_contract_markdown_for_harness(
                &self.registry(),
                pid,
                effective_harness_kind,
            )
            .await;
            if !rendered.trim().is_empty() {
                live_builder_contract = Some(rendered);
            }
        }

        let active_overrides: std::collections::HashMap<String, anvil_protocol::PromptOverrideDto> =
            self.prompt_overrides()
                .list_active()
                .into_iter()
                .map(|o| (o.prompt_id.clone(), o))
                .collect();

        for entry in builtin_prompts_for_role(canonical_role, effective_harness_kind) {
            let live_override = active_overrides.get(&entry.id);
            let content = if entry.id == "builder_stack_contract" {
                live_builder_contract
                    .clone()
                    .unwrap_or_else(|| entry.prompt_text.clone())
            } else if let Some(ov) = live_override {
                ov.override_text.clone()
            } else {
                entry.prompt_text.clone()
            };
            let chars = content.chars().count();
            let is_sub = entry.category == "sub_agent_prompt";
            let is_contract = entry.category == "harness_contract";
            active_instructions.push(ContextSelectionItemDto {
                id: format!("sys:{}", entry.id),
                category: "instructions".to_string(),
                title: if let Some(ov) = live_override {
                    format!("{} [LIVE v{}]", entry.title, ov.version)
                } else {
                    entry.title.clone()
                },
                source: format!("{} ({})", entry.source_crate, entry.source_symbol),
                chars,
                estimated_tokens: estimate_tokens(chars),
                selection_reason: if let Some(ov) = live_override {
                    format!(
                        "Hot-reloaded live prompt override v{}{} — {}",
                        ov.version,
                        if ov.pinned_by_operator {
                            " (operator-pinned)"
                        } else {
                            ""
                        },
                        ov.rationale
                    )
                } else if is_sub {
                    format!(
                        "Companion sub-agent system prompt invoked by `{canonical_role}` — {}",
                        entry.summary
                    )
                } else {
                    format!(
                        "Mandatory core system prompt for role `{canonical_role}` — {}",
                        entry.summary
                    )
                },
                preview: Some(truncate_preview(&content, 240)),
                full_content: Some(content),
                origin_kind: Some(if live_override.is_some() {
                    "live_prompt_override".to_string()
                } else if is_sub {
                    "sub_agent_prompt".to_string()
                } else if is_contract {
                    "harness_contract".to_string()
                } else {
                    "built_in_prompt".to_string()
                }),
                origin_label: Some(if let Some(ov) = live_override {
                    format!("Live Prompt Override (v{})", ov.version)
                } else if is_sub {
                    "Built-in Sub-Agent Prompt".to_string()
                } else if is_contract {
                    "Harness Contract Template".to_string()
                } else {
                    "Built-in Crate Prompt".to_string()
                }),
                origin_location: Some(format!("{} :: {}", entry.source_file, entry.source_symbol)),
                injection_channel: Some(if is_builder_role && entry.id == "builder_stack_contract" {
                    builder_channel.to_string()
                } else {
                    entry.injection_channel.clone()
                }),
                source_node_id: Some(if entry.building_id == "project:*" || entry.building_id == "builder:*" {
                    project_node_id
                        .clone()
                        .unwrap_or_else(|| entry.building_id.clone())
                } else {
                    entry.building_id.clone()
                }),
            });
        }

        // For Master paired builders, explicitly expose BOTH the split Master Supervisor contract
        // (`anvil-drive`) and the Subordinate Execution Role contract verbatim!
        if is_builder_role && effective_harness_kind.is_master() {
            let raw_spec = project
                .as_ref()
                .filter(|p| p.properties.preferred_harness.is_master())
                .map(|p| p.properties.preferred_model.as_str())
                .unwrap_or(DEFAULT_MASTER_PAIR_SPEC);
            let master_spec = MasterHarnessSpec::parse_or_default(raw_spec);
            let base_contract = live_builder_contract.as_deref().unwrap_or("");
            let (master_md, sub_md) = split_master_and_subordinate_contract(base_contract, &master_spec);
            let m_chars = master_md.chars().count();
            let s_chars = sub_md.chars().count();
            active_instructions.push(ContextSelectionItemDto {
                id: "sys:builder_master_supervisor".to_string(),
                category: "instructions".to_string(),
                title: format!(
                    "Master Supervisor Protocol ({} · anvil-drive)",
                    master_spec.master_harness.as_str()
                ),
                source: "anvil-workers (split_master_and_subordinate_contract)".to_string(),
                chars: m_chars,
                estimated_tokens: estimate_tokens(m_chars),
                selection_reason: format!(
                    "Injected into Master supervisor ({}) with access mode {:?}",
                    master_spec.master_model, master_spec.master_access
                ),
                preview: Some(truncate_preview(&master_md, 240)),
                full_content: Some(master_md),
                origin_kind: Some("harness_contract".to_string()),
                origin_label: Some("Master Bridge Contract".to_string()),
                origin_location: Some(
                    "crates/anvil-workers/src/master_local.rs :: split_master_and_subordinate_contract"
                        .to_string(),
                ),
                injection_channel: Some(format!(
                    "Master {} stack-contract.md (includes MASTER-ONLY + anvil-drive bridge)",
                    master_spec.master_harness.as_str()
                )),
                source_node_id: project_node_id.clone(),
            });
            active_instructions.push(ContextSelectionItemDto {
                id: "sys:builder_subordinate_role".to_string(),
                category: "instructions".to_string(),
                title: format!(
                    "Subordinate Execution Role ({})",
                    master_spec.subordinate_harness.as_str()
                ),
                source: "anvil-workers (split_master_and_subordinate_contract)".to_string(),
                chars: s_chars,
                estimated_tokens: estimate_tokens(s_chars),
                selection_reason: format!(
                    "Injected into managed Subordinate ({}) with Master-only playbooks stripped",
                    master_spec.subordinate_model
                ),
                preview: Some(truncate_preview(&sub_md, 240)),
                full_content: Some(sub_md),
                origin_kind: Some("harness_contract".to_string()),
                origin_label: Some("Subordinate Bridge Contract".to_string()),
                origin_location: Some(
                    "crates/anvil-workers/src/master_local.rs :: split_master_and_subordinate_contract"
                        .to_string(),
                ),
                injection_channel: Some(format!(
                    "Subordinate {} stack-contract.md (clean execution role)",
                    master_spec.subordinate_harness.as_str()
                )),
                source_node_id: project_node_id.clone(),
            });
        }

        // 3b. Dynamic Agent Hall profiles & PM-facing usage context (`pm_context` / `job_instructions`)
        let all_profiles = self
            .registry()
            .list_all_agent_profiles()
            .await
            .unwrap_or_default();
        if canonical_role == "project_manager" {
            for prof in &all_profiles {
                if !prof.enabled {
                    continue;
                }
                let applies = if let Some(ref pid) = pid_opt {
                    prof.bound_projects.is_empty()
                        || prof
                            .bound_projects
                            .iter()
                            .any(|b| b.eq_ignore_ascii_case(pid.as_str()))
                } else {
                    true
                };
                if !applies {
                    continue;
                }
                if let Some(ref pm_ctx) = prof.pm_context
                    && !pm_ctx.trim().is_empty()
                {
                    let body = format!(
                        "Agent `{}` ({}, kind={:?}): {}\n{}",
                        prof.id, prof.name, prof.agent_kind, prof.description, pm_ctx
                    );
                    let chars = body.chars().count();
                    active_instructions.push(ContextSelectionItemDto {
                        id: format!("agent_pm_ctx:{}", prof.id),
                        category: "instructions".to_string(),
                        title: format!("Agent Hall Guide: {}", prof.name),
                        source: format!("agent_profile:{}", prof.id),
                        chars,
                        estimated_tokens: estimate_tokens(chars),
                        selection_reason:
                            "Agent Hall profile `pm_context` injected so PM knows when & how to invoke this agent"
                                .to_string(),
                        preview: Some(truncate_preview(pm_ctx, 200)),
                        full_content: Some(body),
                        origin_kind: Some("agent_profile".to_string()),
                        origin_label: Some("Agent Hall Profile".to_string()),
                        origin_location: Some(format!("Agent Hall -> {} (pm_context)", prof.id)),
                        injection_channel: Some(
                            "user_prompt (available Agent Hall specialists roster)".to_string(),
                        ),
                        source_node_id: Some("agent_hall".to_string()),
                    });
                }
            }
        } else if matches!(
            canonical_role,
            "specialist" | "human_trier" | "artifact_producer"
        ) {
            let wanted_kind = match canonical_role {
                "human_trier" => AgentKind::HumanTrier,
                "artifact_producer" => AgentKind::ArtifactProducer,
                _ => AgentKind::Specialist,
            };
            let mut attached_pc_ids: BTreeSet<String> = BTreeSet::new();
            for prof in &all_profiles {
                if prof.agent_kind != wanted_kind {
                    continue;
                }
                for pc in &prof.process_contexts {
                    attached_pc_ids.insert(pc.clone());
                }
                let rendered_prompt = if wanted_kind == AgentKind::Specialist {
                    format_specialist_base_system_prompt(prof)
                } else {
                    let mut out = format!(
                        "Profile `{}` ({})\nDescription: {}\n",
                        prof.id, prof.name, prof.description
                    );
                    if let Some(ref url) = prof.target_url {
                        out.push_str(&format!("Default Target URL: {url}\n"));
                    }
                    if let Some(ref backing) = prof.backing_project_id {
                        out.push_str(&format!("Backing Capability Repo: {backing}\n"));
                    }
                    out.push_str("\n## Profile Job Instructions\n");
                    out.push_str(&prof.job_instructions);
                    out
                };
                let chars = rendered_prompt.chars().count();
                active_instructions.push(ContextSelectionItemDto {
                    id: format!("agent_profile:{}", prof.id),
                    category: "instructions".to_string(),
                    title: format!(
                        "Profile Prompt: {} ({})",
                        prof.name,
                        if prof.enabled { "enabled" } else { "disabled" }
                    ),
                    source: format!("agent_hall:{}", prof.id),
                    chars,
                    estimated_tokens: estimate_tokens(chars),
                    selection_reason: format!(
                        "Registered {:?} profile on Shared Agent Hall (scope: {})",
                        prof.agent_kind,
                        if prof.bound_projects.is_empty() {
                            "all projects".to_string()
                        } else {
                            prof.bound_projects.join(", ")
                        }
                    ),
                    preview: Some(truncate_preview(&prof.job_instructions, 220)),
                    full_content: Some(rendered_prompt),
                    origin_kind: Some("agent_profile".to_string()),
                    origin_label: Some("Agent Hall Profile".to_string()),
                    origin_location: Some(format!(
                        "projects.db -> agent_profiles/{} (origin={:?})",
                        prof.id, prof.origin
                    )),
                    injection_channel: Some(
                        "system_prompt (profile job_instructions appended to base harness prompt)"
                            .to_string(),
                    ),
                    source_node_id: Some("agent_hall".to_string()),
                });
            }
            for spec in builtin_process_contexts() {
                if attached_pc_ids.contains(spec.id) || canonical_role == "specialist" {
                    let chars = spec.directive.chars().count();
                    active_instructions.push(ContextSelectionItemDto {
                        id: format!("process_ctx:{}", spec.id),
                        category: "instructions".to_string(),
                        title: format!("[Process Context] {}", spec.name),
                        source: format!("anvil-tools/process_context::{}", spec.id),
                        chars,
                        estimated_tokens: estimate_tokens(chars),
                        selection_reason: if attached_pc_ids.contains(spec.id) {
                            format!(
                                "Attached to active Agent Hall profile(s) — {}",
                                spec.description
                            )
                        } else {
                            format!(
                                "Available built-in Process Context attachable to specialists — {}",
                                spec.description
                            )
                        },
                        preview: Some(truncate_preview(spec.directive, 200)),
                        full_content: Some(spec.directive.to_string()),
                        origin_kind: Some("process_context".to_string()),
                        origin_label: Some("Built-in Process Context".to_string()),
                        origin_location: Some(format!(
                            "crates/anvil-tools/src/process_context.rs :: {}",
                            spec.id
                        )),
                        injection_channel: Some(
                            "system_prompt (process context directives_markdown)".to_string(),
                        ),
                        source_node_id: Some("contexts_hub".to_string()),
                    });
                }
            }
        }

        // 3c. Application-level Composable Contexts (Laws / Guardrails / Guidance from Contexts Hub)
        let all_contexts = self
            .registry()
            .list_composable_contexts()
            .await
            .unwrap_or_default();
        let proj_disabled = project
            .as_ref()
            .map(|p| p.properties.disabled_contexts.clone())
            .unwrap_or_default();
        let applies_composable_contexts = matches!(
            canonical_role,
            "project_manager"
                | "builder"
                | "builder_master"
                | "specialist"
                | "system_ops"
                | "readonly_pm"
                | "human_trier"
                | "artifact_producer"
                | "inbox_steward"
        );
        for ctx in &all_contexts {
            let chars = ctx.directive.chars().count();
            if applies_composable_contexts && active_ctx_ids.contains(&ctx.id) {
                active_instructions.push(ContextSelectionItemDto {
                    id: ctx.id.clone(),
                    category: "instructions".to_string(),
                    title: format!("[{:?}] {}", ctx.kind, ctx.name),
                    source: format!("composable_context:{}", ctx.id),
                    chars,
                    estimated_tokens: estimate_tokens(chars),
                    selection_reason: format!(
                        "Enabled, scope={:?}, priority={}, matches role `{canonical_role}`",
                        ctx.scope, ctx.priority
                    ),
                    preview: Some(truncate_preview(&ctx.directive, 200)),
                    full_content: Some(ctx.directive.clone()),
                    origin_kind: Some("composable_context".to_string()),
                    origin_label: Some("Laws & Contexts Hub".to_string()),
                    origin_location: Some(format!(
                        "Contexts Hub -> {} ({:?}, priority {})",
                        ctx.id, ctx.kind, ctx.priority
                    )),
                    injection_channel: Some(if is_builder_role {
                        builder_channel.to_string()
                    } else {
                        "system_prompt (appended composable context)".to_string()
                    }),
                    source_node_id: Some("contexts_hub".to_string()),
                });
            } else {
                let reason = if !applies_composable_contexts {
                    format!(
                        "Role `{canonical_role}` uses its dedicated system schema without project ComposableContexts"
                    )
                } else if !ctx.enabled {
                    "Context is disabled globally".to_string()
                } else if proj_disabled.iter().any(|d| d == &ctx.id) {
                    "Explicitly disabled in project overrides".to_string()
                } else {
                    format!(
                        "Scope ({:?}) or target filter does not match role `{canonical_role}` / project",
                        ctx.scope
                    )
                };
                excluded_context.push(ContextExclusionItemDto {
                    id: ctx.id.clone(),
                    category: "instructions".to_string(),
                    title: format!("[{:?}] {}", ctx.kind, ctx.name),
                    source: format!("composable_context:{}", ctx.id),
                    chars,
                    estimated_tokens: estimate_tokens(chars),
                    exclusion_reason: reason,
                });
            }
        }

        // 3d. Live Operational Context Inputs injected per control-plane building
        match canonical_role {
            "categorizer" | "general_q" | "lookback" => {
                if let Ok(global_ctx) = self.registry().global_context().await {
                    let lines: Vec<String> = global_ctx
                        .projects
                        .iter()
                        .map(|p| {
                            format!(
                                "- {} (`{}`): {}",
                                p.project.name,
                                p.project.id,
                                truncate_preview(&p.project.summary, 110)
                            )
                        })
                        .collect();
                    let body = if lines.is_empty() {
                        "(no tracked projects registered yet)".to_string()
                    } else {
                        lines.join("\n")
                    };
                    let chars = body.chars().count();
                    active_instructions.push(ContextSelectionItemDto {
                        id: "runtime:global_project_context".to_string(),
                        category: "instructions".to_string(),
                        title: format!(
                            "Live GlobalProjectContext ({} projects)",
                            global_ctx.projects.len()
                        ),
                        source: "anvil-projects/GlobalProjectContext".to_string(),
                        chars,
                        estimated_tokens: estimate_tokens(chars),
                        selection_reason: format!(
                            "Injected live into `{canonical_role}` so it knows every tracked project, summary, and active stack"
                        ),
                        preview: Some(truncate_preview(&body, 220)),
                        full_content: Some(body),
                        origin_kind: Some("cluster_state".to_string()),
                        origin_label: Some("Global Project Directory".to_string()),
                        origin_location: Some(
                            "projects.db -> ProjectRegistry::global_context()".to_string(),
                        ),
                        injection_channel: Some("user_prompt (live GlobalProjectContext block)".to_string()),
                        source_node_id: Some("global".to_string()),
                    });
                }
            }
            "system_ops" => {
                let cluster = self.cluster_status().await;
                let peer_lines: Vec<String> = cluster
                    .peers
                    .iter()
                    .map(|p| {
                        format!(
                            "- {} ({}): role={:?}, online={}",
                            p.label, p.node_id, p.role, p.online
                        )
                    })
                    .collect();
                let body = format!(
                    "Self Node: {} ({})\nRole: {:?} (term {})\nPeers ({}):\n{}",
                    cluster.self_node.label,
                    cluster.self_node.node_id,
                    cluster.role,
                    cluster.term,
                    cluster.peers.len(),
                    if peer_lines.is_empty() {
                        "(single-node mode)".to_string()
                    } else {
                        peer_lines.join("\n")
                    }
                );
                let chars = body.chars().count();
                active_instructions.push(ContextSelectionItemDto {
                    id: "runtime:cluster_mesh_snapshot".to_string(),
                    category: "instructions".to_string(),
                    title: format!(
                        "Live Cluster & Mesh State ({} peers)",
                        cluster.peers.len()
                    ),
                    source: "anvil-runtime/cluster_status".to_string(),
                    chars,
                    estimated_tokens: estimate_tokens(chars),
                    selection_reason:
                        "Read dynamically by System Ops tools (inspect_cluster_nodes, quotas, host resources)"
                            .to_string(),
                    preview: Some(truncate_preview(&body, 220)),
                    full_content: Some(body),
                    origin_kind: Some("cluster_state".to_string()),
                    origin_label: Some("Cluster Mesh".to_string()),
                    origin_location: Some("AnvilRuntime::cluster_status()".to_string()),
                    injection_channel: Some("tool responses (inspect_cluster_nodes / quotas)".to_string()),
                    source_node_id: Some("cluster_mesh".to_string()),
                });
            }
            "goal_director" | "quota_strategist" => {
                let goals = self.list_global_goals().unwrap_or_default();
                let goal_lines: Vec<String> = goals
                    .iter()
                    .map(|g| {
                        format!(
                            "- {} [{} · {:?} · p={} · {:?}]: {}",
                            g.id,
                            g.status.as_str(),
                            g.kind,
                            g.priority,
                            g.autonomy,
                            g.title
                        )
                    })
                    .collect();
                let body = if goal_lines.is_empty() {
                    "(no global goals configured yet)".to_string()
                } else {
                    goal_lines.join("\n")
                };
                let chars = body.chars().count();
                active_instructions.push(ContextSelectionItemDto {
                    id: "runtime:global_goals_ledger".to_string(),
                    category: "instructions".to_string(),
                    title: format!("Active Global Goals Ledger ({} goals)", goals.len()),
                    source: "daemon.db -> global_goals".to_string(),
                    chars,
                    estimated_tokens: estimate_tokens(chars),
                    selection_reason:
                        "Read on every sweep via `inspect_global_goals` to align work with studio objectives"
                            .to_string(),
                    preview: Some(truncate_preview(&body, 220)),
                    full_content: Some(body),
                    origin_kind: Some("stack_state".to_string()),
                    origin_label: Some("Goal Director Ledger".to_string()),
                    origin_location: Some("daemon.db -> global_goals".to_string()),
                    injection_channel: Some("tool response (inspect_global_goals)".to_string()),
                    source_node_id: Some("goal_director".to_string()),
                });

                if canonical_role == "quota_strategist" {
                    let quotas = self.inspect_subscription_quotas(false).await;
                    let analytics = self.daily_usage_analytics(7, Some(&quotas)).await;
                    let lines: Vec<String> = analytics
                        .pace_insights
                        .iter()
                        .map(|p| {
                            format!(
                                "- {} [{}]: rem={:.1}% | urgency={:.0}% ({}) | intensity={} | recent={:.2}%/h vs need={:.2}%/h",
                                p.display_name,
                                p.window_label,
                                p.remaining_percent,
                                p.urgency_score * 100.0,
                                p.urgency_band,
                                p.recommended_intensity,
                                p.recent_burn_per_hour_percent.unwrap_or(0.0),
                                p.required_burn_per_hour_percent.unwrap_or(0.0),
                            )
                        })
                        .collect();
                    let q_body = if lines.is_empty() {
                        "(awaiting live quota telemetry samples)".to_string()
                    } else {
                        lines.join("\n")
                    };
                    let q_chars = q_body.chars().count();
                    active_instructions.push(ContextSelectionItemDto {
                        id: "runtime:quota_velocity_telemetry".to_string(),
                        category: "instructions".to_string(),
                        title: format!(
                            "Live Subscription Quotas & 3h Velocity ({} windows)",
                            analytics.pace_insights.len()
                        ),
                        source: "daemon.db -> quota_usage_samples".to_string(),
                        chars: q_chars,
                        estimated_tokens: estimate_tokens(q_chars),
                        selection_reason:
                            "Closed-loop short-horizon burn telemetry read via `inspect_quota_pacing` on every sweep"
                                .to_string(),
                        preview: Some(truncate_preview(&q_body, 220)),
                        full_content: Some(q_body),
                        origin_kind: Some("cluster_state".to_string()),
                        origin_label: Some("Live Quota Telemetry".to_string()),
                        origin_location: Some(
                            "daemon.db -> quota_usage_samples + live provider probes".to_string(),
                        ),
                        injection_channel: Some(
                            "tool response (inspect_quota_pacing)".to_string(),
                        ),
                        source_node_id: Some("cluster_mesh".to_string()),
                    });
                }
            }
            "inbox_steward" => {
                if let Ok(inbox) = self.get_execution_inbox().await {
                    let lines: Vec<String> = inbox
                        .entries
                        .iter()
                        .take(15)
                        .map(|e| format!("- [{}] {:?}: {}", e.id, e.category, e.title))
                        .collect();
                    let body = if lines.is_empty() {
                        "(Execution Inbox is currently clean — 0 open entries)".to_string()
                    } else {
                        lines.join("\n")
                    };
                    let chars = body.chars().count();
                    active_instructions.push(ContextSelectionItemDto {
                        id: "runtime:execution_inbox_snapshot".to_string(),
                        category: "instructions".to_string(),
                        title: format!(
                            "Open Execution Inbox Snapshot ({} entries)",
                            inbox.entries.len()
                        ),
                        source: "anvil-runtime/get_execution_inbox".to_string(),
                        chars,
                        estimated_tokens: estimate_tokens(chars),
                        selection_reason:
                            "Live attention queue supplied to Inbox Steward during curation passes"
                                .to_string(),
                        preview: Some(truncate_preview(&body, 220)),
                        full_content: Some(body),
                        origin_kind: Some("stack_state".to_string()),
                        origin_label: Some("Execution Inbox State".to_string()),
                        origin_location: Some("AnvilRuntime::get_execution_inbox()".to_string()),
                        injection_channel: Some("user_prompt (curation snapshot)".to_string()),
                        source_node_id: Some("inbox_steward".to_string()),
                    });
                }
            }
            _ => {}
        }

        // Project root instructions (CLAUDE.md / AGENTS.md) — only Builders inject repository root markdown!
        if let Some(ref proj) = project
            && let Some(binding) = proj.properties.git_repo.as_acquired()
        {
            if !self.is_local_worker_id(binding.worker_id.as_str()) {
                excluded_context.push(ContextExclusionItemDto {
                    id: "project_root_instructions".to_string(),
                    category: "instructions".to_string(),
                    title: "Repository AGENTS.md / CLAUDE.md (remote workspace)".to_string(),
                    source: format!("{}@{}", binding.path, binding.worker_id),
                    chars: 0,
                    estimated_tokens: 0,
                    exclusion_reason: format!(
                        "Workspace lives on remote peer `{}` — resolved on that peer at builder launch",
                        binding.worker_id
                    ),
                });
            } else if let Some(root_md) =
                read_project_root_instructions(std::path::Path::new(&binding.path))
                && !root_md.trim().is_empty()
            {
                let chars = root_md.chars().count();
                if !role_injects_root_md {
                    excluded_context.push(ContextExclusionItemDto {
                        id: "project_root_instructions".to_string(),
                        category: "instructions".to_string(),
                        title: "Repository AGENTS.md / CLAUDE.md".to_string(),
                        source: binding.path.clone(),
                        chars,
                        estimated_tokens: estimate_tokens(chars),
                        exclusion_reason: format!(
                            "Excluded: only coding `builder` launches inject repository AGENTS.md/CLAUDE.md (not `{canonical_role}`)"
                        ),
                    });
                } else if matches!(context_policy, ContextPolicy::Strict) {
                    excluded_context.push(ContextExclusionItemDto {
                        id: "project_root_instructions".to_string(),
                        category: "instructions".to_string(),
                        title: "Repository AGENTS.md / CLAUDE.md".to_string(),
                        source: binding.path.clone(),
                        chars,
                        estimated_tokens: estimate_tokens(chars),
                        exclusion_reason: "Excluded by ContextPolicy::Strict isolation".to_string(),
                    });
                } else {
                    active_instructions.push(ContextSelectionItemDto {
                        id: "project_root_instructions".to_string(),
                        category: "instructions".to_string(),
                        title: "Repository AGENTS.md / CLAUDE.md".to_string(),
                        source: binding.path.clone(),
                        chars,
                        estimated_tokens: estimate_tokens(chars),
                        selection_reason: format!(
                            "Included for `builder` under ContextPolicy::{:?}",
                            context_policy
                        ),
                        preview: Some(truncate_preview(&root_md, 200)),
                        full_content: Some(root_md),
                        origin_kind: Some("repo_file".to_string()),
                        origin_label: Some("Repository Root".to_string()),
                        origin_location: Some(format!("{}/AGENTS.md | CLAUDE.md", binding.path)),
                        injection_channel: Some(builder_channel.to_string()),
                        source_node_id: pid_opt.as_ref().map(|p| format!("fs:{p}")),
                    });
                }
            }
        }

        // Canonical filesystem-first Product Spec (`docs/PRODUCT_SPEC.md`, fallback KB `product-spec`)
        if let Some(ref proj) = project
            && !matches!(canonical_role, "system_ops" | "inbox_steward")
        {
            let spec = anvil_projects::resolve_project_product_spec(
                proj,
                self.registry().kb().as_ref(),
            )
            .await;
            if let Some(spec_md) = anvil_projects::render_product_spec_prompt_section(&spec) {
                let chars = spec_md.chars().count();
                let rel_label = spec
                    .relative_path
                    .as_deref()
                    .unwrap_or(anvil_projects::CANONICAL_PRODUCT_SPEC_REL_PATH);
                active_instructions.push(ContextSelectionItemDto {
                    id: "project_product_spec".to_string(),
                    category: "instructions".to_string(),
                    title: format!("Product Spec Anchor ({rel_label})"),
                    source: spec
                        .absolute_path
                        .clone()
                        .unwrap_or_else(|| format!("kb:{}/product-spec", proj.id)),
                    chars,
                    estimated_tokens: estimate_tokens(chars),
                    selection_reason: format!(
                        "Operator-owned Product Spec auto-injected for `{canonical_role}` (source={})",
                        spec.source_kind.as_str()
                    ),
                    preview: Some(truncate_preview(&spec.content, 200)),
                    full_content: Some(spec.content),
                    origin_kind: Some(spec.source_kind.as_str().to_string()),
                    origin_label: Some("Product Spec Anchor".to_string()),
                    origin_location: spec
                        .absolute_path
                        .or_else(|| Some(rel_label.to_string())),
                    injection_channel: Some("system_prompt / stack-contract (auto-composed)".to_string()),
                    source_node_id: pid_opt.as_ref().map(|p| format!("fs:{p}")),
                });
            }
        }

        // 4. Skills (role-accurate: only Builder and Specialist inject skills; load actual SKILL.md when present)
        let workspace_path = project
            .as_ref()
            .and_then(|p| p.properties.git_repo.as_acquired())
            .filter(|b| self.is_local_worker_id(b.worker_id.as_str()))
            .map(|b| std::path::Path::new(b.path.as_str()));
        let available_skills = discover_available_skills(workspace_path);
        let bundle_skill_names = bundle.skill_names();
        let selected_skill_set: BTreeSet<String> = bundle_skill_names
            .iter()
            .map(|s| s.to_ascii_lowercase())
            .collect();
        let read_skill_body = |path: &str, desc: &str| -> String {
            std::fs::read_to_string(path).unwrap_or_else(|_| desc.to_string())
        };
        if role_injects_skills {
            for skill in &bundle_skill_names {
                let matching = available_skills
                    .iter()
                    .find(|a| a.name.eq_ignore_ascii_case(skill));
                let body = matching
                    .map(|m| read_skill_body(&m.path, &m.description))
                    .unwrap_or_default();
                let chars = body.chars().count().max(160);
                selected_skills.push(ContextSelectionItemDto {
                    id: format!("skill:{skill}"),
                    category: "skills".to_string(),
                    title: skill.clone(),
                    source: matching
                        .map(|m| m.source.clone())
                        .unwrap_or_else(|| "configured".to_string()),
                    chars,
                    estimated_tokens: estimate_tokens(chars),
                    selection_reason:
                        "Explicitly attached via project default_skills or active ComposableContext"
                            .to_string(),
                    preview: matching.map(|m| m.description.clone()),
                    full_content: (!body.trim().is_empty()).then_some(body),
                    origin_kind: Some("skill".to_string()),
                    origin_label: Some("Composed Skill".to_string()),
                    origin_location: Some(
                        matching
                            .map(|m| m.path.clone())
                            .unwrap_or_else(|| format!("skill:{skill}")),
                    ),
                    injection_channel: Some(if is_builder_role {
                        builder_channel.to_string()
                    } else {
                        "system_prompt (specialist composed skills_md)".to_string()
                    }),
                    source_node_id: Some("contexts_hub".to_string()),
                });
            }
            for avail in available_skills.iter().take(24) {
                if !selected_skill_set.contains(&avail.name.to_ascii_lowercase()) {
                    let chars = read_skill_body(&avail.path, &avail.description)
                        .chars()
                        .count()
                        .max(120);
                    let reason = match context_policy {
                        ContextPolicy::HostDefault => format!(
                            "Not explicitly attached to stack-contract (available via host skill discovery under ContextPolicy::HostDefault)"
                        ),
                        ContextPolicy::ProjectOnly | ContextPolicy::Strict => format!(
                            "Not explicitly attached; host auto-discovery disabled under ContextPolicy::{:?}",
                            context_policy
                        ),
                    };
                    excluded_context.push(ContextExclusionItemDto {
                        id: format!("skill:{}", avail.name),
                        category: "skills".to_string(),
                        title: avail.name.clone(),
                        source: avail.source.clone(),
                        chars,
                        estimated_tokens: estimate_tokens(chars),
                        exclusion_reason: reason,
                    });
                }
            }
        } else {
            for skill in &bundle_skill_names {
                let matching = available_skills
                    .iter()
                    .find(|a| a.name.eq_ignore_ascii_case(skill));
                let chars = matching
                    .map(|m| read_skill_body(&m.path, &m.description).chars().count().max(120))
                    .unwrap_or(120);
                excluded_context.push(ContextExclusionItemDto {
                    id: format!("skill:{skill}"),
                    category: "skills".to_string(),
                    title: skill.clone(),
                    source: matching
                        .map(|m| m.source.clone())
                        .unwrap_or_else(|| "configured".to_string()),
                    chars,
                    estimated_tokens: estimate_tokens(chars),
                    exclusion_reason: format!(
                        "Excluded: role `{canonical_role}` does not mount builder/specialist skills"
                    ),
                });
            }
        }

        // 5. Relevant previous conversations (role-accurate tail window across latest active destination)
        let target_dest = self
            .store()
            .recent_events_by_kinds(&["user_message_accepted", "outbound_delivered"], 1)
            .ok()
            .and_then(|evs| evs.into_iter().last())
            .and_then(|env| match env.event {
                DaemonEvent::UserMessageAccepted { destination, .. }
                | DaemonEvent::OutboundDelivered { destination, .. } => Some(destination),
                _ => None,
            })
            .unwrap_or_else(|| "local_chat".to_string());
        if let Ok(page) = self.store().chat_timeline(&target_dest, None, None, 24) {
            let total_msgs = page.entries.len();
            let window_start = if role_chat_tail_window == 0 {
                total_msgs
            } else {
                total_msgs.saturating_sub(role_chat_tail_window)
            };
            for (idx, msg) in page.entries.iter().enumerate() {
                let chars = msg.content.chars().count();
                if idx >= window_start {
                    relevant_conversations.push(ContextSelectionItemDto {
                        id: msg.message_id.clone(),
                        category: "conversations".to_string(),
                        title: format!("{} (#{})", msg.sender, msg.seq),
                        source: format!("chat/{}", msg.destination),
                        chars,
                        estimated_tokens: estimate_tokens(chars),
                        selection_reason: format!(
                            "Inside active {role_chat_tail_window}-message conversation tail window for `{canonical_role}`"
                        ),
                        preview: Some(truncate_preview(&msg.content, 160)),
                        full_content: Some(msg.content.clone()),
                        origin_kind: Some("conversation_tail".to_string()),
                        origin_label: Some("Chat History Tail".to_string()),
                        origin_location: Some(format!(
                            "messages.db -> chat/{} (seq #{})",
                            msg.destination, msg.seq
                        )),
                        injection_channel: Some(format!(
                            "user_prompt (recent {role_chat_tail_window}-message history tail)"
                        )),
                        source_node_id: Some("history".to_string()),
                    });
                } else {
                    excluded_context.push(ContextExclusionItemDto {
                        id: msg.message_id.clone(),
                        category: "conversations".to_string(),
                        title: format!("{} (#{})", msg.sender, msg.seq),
                        source: format!("chat/{}", msg.destination),
                        chars,
                        estimated_tokens: estimate_tokens(chars),
                        exclusion_reason: if role_chat_tail_window == 0 {
                            format!(
                                "Excluded: role `{canonical_role}` does not receive raw chat transcript tail"
                            )
                        } else {
                            format!(
                                "Outside active {role_chat_tail_window}-message tail (available via archive search)"
                            )
                        },
                    });
                }
            }
        }

        let kb_tokens: u64 = included_kb_docs.iter().map(|i| i.estimated_tokens).sum();
        let project_history_tokens: u64 = project_history.iter().map(|i| i.estimated_tokens).sum();
        let skills_tokens: u64 = selected_skills.iter().map(|i| i.estimated_tokens).sum();
        let instructions_tokens: u64 = active_instructions.iter().map(|i| i.estimated_tokens).sum();
        let conversations_tokens: u64 = relevant_conversations
            .iter()
            .map(|i| i.estimated_tokens)
            .sum();
        let excluded_estimated_tokens: u64 =
            excluded_context.iter().map(|i| i.estimated_tokens).sum();
        let total_estimated_tokens = kb_tokens
            + project_history_tokens
            + skills_tokens
            + instructions_tokens
            + conversations_tokens;

        let composed_prompt_preview = if let Some(ref contract) = live_builder_contract {
            contract.clone()
        } else {
            let mut preview_sections = Vec::new();
            for inst in &active_instructions {
                if let Some(ref full) = inst.full_content {
                    let origin = inst
                        .origin_location
                        .as_deref()
                        .unwrap_or(inst.source.as_str());
                    preview_sections.push(format!(
                        "### {} [{}]\n{}",
                        inst.title, origin, full
                    ));
                }
            }
            if !included_kb_docs.is_empty() {
                let kb_lines = included_kb_docs
                    .iter()
                    .map(|d| format!("- {} ({} tok): {}", d.title, d.estimated_tokens, d.preview.as_deref().unwrap_or("")))
                    .collect::<Vec<_>>()
                    .join("\n");
                preview_sections.push(format!("### Included KB Docs\n{kb_lines}"));
            }
            if !project_history.is_empty() {
                let hist_lines = project_history
                    .iter()
                    .take(8)
                    .map(|h| format!("- {} — {}", h.title, h.selection_reason))
                    .collect::<Vec<_>>()
                    .join("\n");
                preview_sections.push(format!("### Project History\n{hist_lines}"));
            }
            if !relevant_conversations.is_empty() {
                let conv_lines = relevant_conversations
                    .iter()
                    .map(|c| format!("- {}: {}", c.title, c.preview.as_deref().unwrap_or("")))
                    .collect::<Vec<_>>()
                    .join("\n");
                preview_sections.push(format!("### Conversation Tail ({target_dest})\n{conv_lines}"));
            }
            preview_sections.join("\n\n")
        };

        Ok(ContextCompositionReportDto {
            target_role: canonical_role.to_string(),
            project_id: pid_opt.map(|p| p.to_string()),
            harness: harness.map(str::to_string),
            context_policy: format!("{:?}", context_policy),
            included_kb_docs,
            project_history,
            selected_skills,
            active_instructions,
            relevant_conversations,
            excluded_context,
            token_breakdown: ContextTokenBreakdownDto {
                kb_tokens,
                project_history_tokens,
                skills_tokens,
                instructions_tokens,
                conversations_tokens,
                total_estimated_tokens,
                excluded_estimated_tokens,
            },
            repeated_unchanged_blocks: Vec::new(),
            repeated_unchanged_estimated_tokens: 0,
            stable_prefix_estimated_tokens: instructions_tokens,
            tool_schema_estimated_tokens: 0,
            composed_prompt_preview,
            generated_at: Utc::now(),
        })
    }

    /// Return the complete, zero-omission verbatim catalog of every built-in system prompt,
    /// sub-agent prompt, builder contract wrapper, built-in Process Context, and live Agent Hall
    /// profile instruction registered across Anvil Agents.
    pub async fn list_system_prompts(&self) -> Result<SystemPromptCatalogDto> {
        let mut entries = all_builtin_system_prompts();

        // Append all built-in Process Context directives (`crates/anvil-tools/src/process_context.rs`).
        for spec in builtin_process_contexts() {
            let chars = spec.directive.chars().count();
            entries.push(SystemPromptCatalogEntryDto {
                id: format!("process_context:{}", spec.id),
                building_id: "contexts_hub".to_string(),
                building_label: "Contexts Hub · Process Context".to_string(),
                role_id: "specialist".to_string(),
                title: format!("Process Context: {}", spec.name),
                category: "process_context".to_string(),
                source_crate: "anvil-tools".to_string(),
                source_file: "crates/anvil-tools/src/process_context.rs".to_string(),
                source_symbol: format!("BUILTIN_PROCESS_CONTEXTS[{}]", spec.id),
                injection_channel: "system_prompt (appended process context directives)".to_string(),
                summary: spec.description.to_string(),
                prompt_text: spec.directive.to_string(),
                chars,
                estimated_tokens: estimate_tokens(chars),
                is_overridden: false,
                override_version: 0,
                pinned_by_operator: false,
                canonical_baseline: None,
                override_rationale: None,
                override_updated_by: None,
                override_updated_at: None,
            });
        }

        // Append every registered Agent Hall profile's exact job_instructions (so custom / PM-created
        // specialists, Human Triers, and Artifact Producers are also 100% visible!).
        if let Ok(profiles) = self.registry().list_all_agent_profiles().await {
            for prof in profiles {
                let role_id = match prof.agent_kind {
                    AgentKind::HumanTrier => "human_trier",
                    AgentKind::ArtifactProducer => "artifact_producer",
                    AgentKind::Specialist => "specialist",
                };
                let building_id = match prof.agent_kind {
                    AgentKind::HumanTrier => "human_trier",
                    _ => "agent_hall",
                };
                let text = if prof.agent_kind == AgentKind::Specialist {
                    format_specialist_base_system_prompt(&prof)
                } else {
                    prof.job_instructions.clone()
                };
                let chars = text.chars().count();
                entries.push(SystemPromptCatalogEntryDto {
                    id: format!("agent_profile:{}", prof.id),
                    building_id: building_id.to_string(),
                    building_label: format!("Agent Hall · {}", prof.name),
                    role_id: role_id.to_string(),
                    title: format!("Agent Profile: {} ({:?})", prof.name, prof.agent_kind),
                    category: "agent_profile_prompt".to_string(),
                    source_crate: "projects.db".to_string(),
                    source_file: format!("projects.db -> agent_profiles/{}", prof.id),
                    source_symbol: format!("AgentProfile::{}::job_instructions", prof.id),
                    injection_channel: "system_prompt (Agent Hall profile invocation)".to_string(),
                    summary: prof.description.clone(),
                    prompt_text: text,
                    chars,
                    estimated_tokens: estimate_tokens(chars),
                    is_overridden: false,
                    override_version: 0,
                    pinned_by_operator: false,
                    canonical_baseline: None,
                    override_rationale: None,
                    override_updated_by: None,
                    override_updated_at: None,
                });
            }
        }

        // Append Quota Strategist's live verbatim Model Expertise Knowledge Base so 100% of its
        // model playbook, operator philosophy, and slot intelligence floors remain transparent.
        {
            let kb = self.model_expertise_kb();
            let kb_text = format!(
                "# Operator Model Philosophy\n{}\n\n{}\n\n# Empirical Model Proofs ({})\n{}\n\n# Registered Model Profiles ({})\n{}",
                kb.operator_philosophy,
                kb.playbook_markdown,
                kb.proofs.len(),
                serde_json::to_string_pretty(&kb.proofs).unwrap_or_else(|_| "[]".into()),
                kb.models.len(),
                serde_json::to_string_pretty(&kb.models).unwrap_or_else(|_| "[]".into())
            );
            let chars = kb_text.chars().count();
            entries.push(SystemPromptCatalogEntryDto {
                id: "quota_strategist:model_expertise_kb".to_string(),
                building_id: "quota_strategist".to_string(),
                building_label: "Quota Strategist AI".to_string(),
                role_id: "quota_strategist".to_string(),
                title: "Quota Strategist Model Expertise Knowledge Base".to_string(),
                category: "model_expertise_kb".to_string(),
                source_crate: "daemon.db".to_string(),
                source_file: "daemon.db -> daemon_meta/model_expertise_kb_json".to_string(),
                source_symbol: "ModelExpertiseKbDto".to_string(),
                injection_channel: "system_prompt + read_model_expertise_kb tool".to_string(),
                summary: "Living fleet-wide model operations knowledge base, intelligence-floor guardrails, and per-provider playbook maintained by Quota Strategist.".to_string(),
                prompt_text: kb_text,
                chars,
                estimated_tokens: estimate_tokens(chars),
                is_overridden: false,
                override_version: 0,
                pinned_by_operator: false,
                canonical_baseline: None,
                override_rationale: None,
                override_updated_by: None,
                override_updated_at: None,
            });
        }

        // Overlay live hot-reloaded prompt overrides so the Game Menu & System Prompts Inspector
        // immediately surface exact live text, canonical baseline diff, version, pin, and actor.
        let active_overrides: std::collections::HashMap<String, anvil_protocol::PromptOverrideDto> =
            self.prompt_overrides()
                .list_active()
                .into_iter()
                .map(|o| (o.prompt_id.clone(), o))
                .collect();
        for entry in &mut entries {
            if let Some(ov) = active_overrides.get(&entry.id) {
                let baseline = std::mem::replace(&mut entry.prompt_text, ov.override_text.clone());
                entry.canonical_baseline = Some(baseline);
                entry.chars = entry.prompt_text.chars().count();
                entry.estimated_tokens = estimate_tokens(entry.chars);
                entry.is_overridden = true;
                entry.override_version = ov.version;
                entry.pinned_by_operator = ov.pinned_by_operator;
                entry.override_rationale = Some(ov.rationale.clone());
                entry.override_updated_by = Some(match &ov.updated_by {
                    anvil_protocol::SettingActor::Operator { principal, surface } => {
                        format!("operator:{principal} ({surface})")
                    }
                    anvil_protocol::SettingActor::Agent { factory_id, .. } => {
                        format!("agent:{factory_id}")
                    }
                    anvil_protocol::SettingActor::AutomatedWatcher { watcher_id } => {
                        format!("watcher:{watcher_id}")
                    }
                    anvil_protocol::SettingActor::SystemMigration => "system".to_string(),
                });
                entry.override_updated_at = Some(ov.updated_at);
            }
        }

        let total_prompts = entries.len();
        let total_chars: usize = entries.iter().map(|e| e.chars).sum();
        let total_estimated_tokens: u64 = entries.iter().map(|e| e.estimated_tokens).sum();
        Ok(SystemPromptCatalogDto {
            entries,
            total_prompts,
            total_chars,
            total_estimated_tokens,
            generated_at: Utc::now(),
        })
    }

    // ========================================================================
    // ANV-15 — Follow a Message Through the Entire Factory
    // ========================================================================

    pub async fn list_recent_message_traces(
        &self,
        limit: usize,
    ) -> Result<Vec<MessageTraceSummaryDto>> {
        let cap = limit.clamp(1, 100);
        let events = self
            .store()
            .recent_events_by_kinds(&["user_message_accepted"], cap)
            .unwrap_or_default();
        let mut user_msgs = Vec::new();
        for env in &events {
            if let DaemonEvent::UserMessageAccepted {
                message_id,
                history_seq,
                destination,
                content,
                ..
            } = &env.event
            {
                user_msgs.push((
                    message_id.clone(),
                    *history_seq,
                    destination.clone(),
                    content.clone(),
                    env.timestamp,
                ));
            }
        }
        user_msgs.reverse();
        user_msgs.truncate(cap);

        let mut out = Vec::with_capacity(user_msgs.len());
        for (mid, seq, dest, content, ts) in user_msgs {
            let trace = self.get_message_trace(&mid).await.ok();
            out.push(MessageTraceSummaryDto {
                message_id: mid,
                history_seq: seq,
                destination: dest,
                content_preview: truncate_preview(&content, 100),
                timestamp: ts,
                projects_count: trace.as_ref().map(|t| t.projects_affected.len()).unwrap_or(0),
                work_items_count: trace
                    .as_ref()
                    .map(|t| t.work_items_created.len())
                    .unwrap_or(0),
                has_response: trace
                    .as_ref()
                    .and_then(|t| t.final_response.as_ref())
                    .is_some(),
                has_active_work: trace.as_ref().is_some_and(|t| t.has_active_work),
            });
        }
        Ok(out)
    }

    pub async fn get_message_trace(&self, message_id: &str) -> Result<MessageTraceDto> {
        let msg_env = self
            .store()
            .find_user_message_event(message_id)?
            .ok_or_else(|| {
                RuntimeError::NotFound(format!("message '{message_id}' not found in event log"))
            })?;
        let msg_event_seq = msg_env.cursor.seq;
        let original_message = match msg_env.event {
            DaemonEvent::UserMessageAccepted {
                message_id: mid,
                history_seq,
                destination,
                sender,
                content,
                ..
            } => TraceMessageDto {
                message_id: mid,
                history_seq,
                destination,
                sender,
                content,
                timestamp: msg_env.timestamp,
            },
            _ => {
                return Err(RuntimeError::NotFound(format!(
                    "message '{message_id}' not found in event log"
                )));
            }
        };

        // Scan a targeted window around `msg_event_seq` (works cleanly at any event log scale!)
        let window_start = msg_event_seq.saturating_sub(40);
        let events = self
            .store()
            .events_in_range(window_start, None, 2500)
            .unwrap_or_default();

        // Map history_seq -> message_id for resolving full multi-message bursts
        let mut seq_to_msg_id: HashMap<u64, String> = HashMap::new();
        for env in &events {
            if let DaemonEvent::UserMessageAccepted {
                message_id: mid,
                history_seq,
                ..
            } = &env.event
            {
                seq_to_msg_id.insert(*history_seq, mid.clone());
            }
        }

        let mut highlighted_nodes: BTreeSet<String> = BTreeSet::new();
        let mut highlighted_routes: BTreeSet<String> = BTreeSet::new();
        let mut highlighted_belts: BTreeSet<String> = BTreeSet::new();
        let mut highlighted_projects: BTreeSet<String> = BTreeSet::new();
        let mut highlighted_files: BTreeSet<String> = BTreeSet::new();

        highlighted_nodes.insert("history".to_string());

        // 2. Burst containing this message (resolving ALL messages coalesced into the burst)
        let mut burst: Option<TraceBurstDto> = None;
        for env in &events {
            if let DaemonEvent::BurstFlushed {
                burst_id,
                message_seqs,
                flush_reason,
                ..
            } = &env.event
                && message_seqs.contains(&original_message.history_seq)
            {
                let mut burst_msg_ids: Vec<String> = message_seqs
                    .iter()
                    .filter_map(|seq| seq_to_msg_id.get(seq).cloned())
                    .collect();
                if !burst_msg_ids.iter().any(|id| id == &original_message.message_id) {
                    burst_msg_ids.push(original_message.message_id.clone());
                }
                burst = Some(TraceBurstDto {
                    burst_id: burst_id.clone(),
                    message_ids: burst_msg_ids,
                    flush_reason: flush_reason.clone(),
                    timestamp: env.timestamp,
                });
                highlighted_nodes.insert("belt".to_string());
                highlighted_belts.insert("burst_in".to_string());
                break;
            }
        }

        let burst_id_opt = burst.as_ref().map(|b| b.burst_id.clone());

        // 3 & 4. Real structured Clauses & Routing Decisions from durable `burst_traces`
        let mut clauses = Vec::new();
        let mut routing_decisions = Vec::new();
        let mut routed_project_ids: BTreeSet<String> = BTreeSet::new();
        if let Some(ref bid) = burst_id_opt {
            if let Ok(Some((stored_clauses, stored_routes))) = self.store().get_burst_trace(bid) {
                if !stored_clauses.is_empty() || !stored_routes.is_empty() {
                    highlighted_nodes.insert("router_splitter".to_string());
                    highlighted_belts.insert("mixed_trunk".to_string());
                }
                for c in &stored_clauses {
                    let src_ids: Vec<String> = c
                        .get("source_message_ids")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|x| x.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                    // In multi-message bursts, filter to clauses attributed to this message when populated.
                    if !src_ids.is_empty() && !src_ids.iter().any(|id| id == message_id) {
                        continue;
                    }
                    clauses.push(TraceClauseDto {
                        clause_index: c.get("clause_index").and_then(|v| v.as_u64()).unwrap_or(clauses.len() as u64) as usize,
                        text: c.get("text").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                        intent: c.get("intent").and_then(|v| v.as_str()).unwrap_or("categorized").to_string(),
                        subject: c.get("subject").and_then(|v| v.as_str()).unwrap_or("routed").to_string(),
                        confidence: c.get("confidence").and_then(|v| v.as_str()).unwrap_or("clear").to_string(),
                        target_label: c.get("target_label").and_then(|v| v.as_str()).map(str::to_string),
                    });
                }
                for r in &stored_routes {
                    let src_ids: Vec<String> = r
                        .get("source_message_ids")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|x| x.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                    if !src_ids.is_empty() && !src_ids.iter().any(|id| id == message_id) {
                        continue;
                    }
                    let route_id = r
                        .get("route_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("route")
                        .to_string();
                    let target_node_id = r
                        .get("target_node_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let belt_key = r.get("belt_key").and_then(|v| v.as_str()).unwrap_or("");
                    if !target_node_id.is_empty() {
                        highlighted_nodes.insert(target_node_id.clone());
                    }
                    if !belt_key.is_empty() {
                        highlighted_belts.insert(belt_key.to_string());
                    }
                    if let Some(pid) = r.get("project_id").and_then(|v| v.as_str()) {
                        routed_project_ids.insert(pid.to_string());
                        highlighted_projects.insert(pid.to_string());
                        highlighted_nodes.insert(format!("project:{pid}"));
                        highlighted_belts.insert(format!("project:{pid}"));
                    }
                    highlighted_routes.insert(route_id.clone());
                    routing_decisions.push(TraceRouteDto {
                        route_id,
                        clause_index: r
                            .get("clause_index")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(routing_decisions.len() as u64) as usize,
                        lane: r.get("lane").and_then(|v| v.as_str()).unwrap_or("project").to_string(),
                        action: r.get("action").and_then(|v| v.as_str()).unwrap_or("routed").to_string(),
                        target_node_id,
                        target_label: r.get("target_label").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                        rationale: r.get("rationale").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    });
                }
            }
            // Fallback for pre-upgrade legacy bursts without `burst_traces` rows
            if clauses.is_empty() {
                let cat_spans = self
                    .store()
                    .list_execution_spans_for_building("belt", 50)
                    .unwrap_or_default();
                if let Some(span) = cat_spans
                    .iter()
                    .find(|s| s.burst_id.as_deref() == Some(bid.as_str()))
                {
                    highlighted_nodes.insert("router_splitter".to_string());
                    highlighted_belts.insert("mixed_trunk".to_string());
                    for (idx, line) in span.output_text.lines().enumerate() {
                        let clean = line.trim();
                        if clean.is_empty() {
                            continue;
                        }
                        clauses.push(TraceClauseDto {
                            clause_index: idx,
                            text: clean.to_string(),
                            intent: "categorized".to_string(),
                            subject: "routed".to_string(),
                            confidence: "clear".to_string(),
                            target_label: None,
                        });
                    }
                }
            }
        }

        // 5, 6, 7, 8, 9. Projects affected, Work Items created/steered, Agents dispatched, Files changed, Verification
        let global_ctx = self.registry().global_context().await.unwrap_or_default();
        let mut projects_affected = Vec::new();
        let mut work_items_created = Vec::new();
        let mut agents_dispatched = Vec::new();
        let mut files_changed = Vec::new();
        let mut verification = Vec::new();
        let mut has_active_work = false;

        for snap in &global_ctx.projects {
            let pid = &snap.project.id;
            let all_items = self.registry().list_work_items(pid).await.unwrap_or_default();
            let matching_items: Vec<WorkItem> = all_items
                .into_iter()
                .filter(|w| {
                    w.source_message_ids.iter().any(|id| id == message_id)
                        || w.steering_notes
                            .iter()
                            .any(|n| n.source_message_ids.iter().any(|id| id == message_id))
                })
                .collect();

            let routed_here = routed_project_ids.contains(pid.as_str());
            if matching_items.is_empty() && !routed_here {
                continue;
            }

            // Canonical project ID (zero index-drift!)
            let iso_proj_node = format!("project:{pid}");
            highlighted_projects.insert(pid.to_string());
            highlighted_nodes.insert("belt".to_string());
            highlighted_nodes.insert("router_splitter".to_string());
            highlighted_nodes.insert(iso_proj_node.clone());
            highlighted_belts.insert("burst_in".to_string());
            highlighted_belts.insert("mixed_trunk".to_string());
            highlighted_belts.insert(format!("project:{pid}"));

            projects_affected.push(TraceProjectDto {
                project_id: pid.to_string(),
                project_name: snap.project.name.clone(),
                iso_node_id: iso_proj_node.clone(),
            });
            if !routed_here {
                let trace_route_id = format!("trace-route-{pid}");
                highlighted_routes.insert(trace_route_id.clone());
                routing_decisions.push(TraceRouteDto {
                    route_id: trace_route_id,
                    clause_index: routing_decisions.len(),
                    lane: "project".to_string(),
                    action: "delegated_to_project_agent".to_string(),
                    target_node_id: iso_proj_node.clone(),
                    target_label: snap.project.name.clone(),
                    rationale: format!(
                        "Matched {} work item(s) on project {}",
                        matching_items.len(),
                        snap.project.name
                    ),
                });
            }

            let matched_wi_ids: BTreeSet<String> =
                matching_items.iter().map(|w| w.id.to_string()).collect();

            for wi in &matching_items {
                if wi.status.is_open() {
                    has_active_work = true;
                }
                work_items_created.push(TraceWorkItemDto {
                    project_id: pid.to_string(),
                    work_item_id: wi.id.to_string(),
                    title: wi.title.clone(),
                    status: wi.status.as_str().to_string(),
                    priority: wi.priority,
                    agent_name: wi.agent_name.clone(),
                    assigned_machine: wi.assigned_machine.clone(),
                });

                // Parse per-file git diff stats from verification evidence when present
                let mut diff_stats: HashMap<String, (String, u32, u32)> = HashMap::new();
                for ev in &wi.verification_evidence {
                    if ev.kind == "git_diff"
                        && let Some(ref obs) = ev.observed_behavior
                    {
                        for line in obs.lines() {
                            if let Some((path_part, stat_part)) = line.split_once('|') {
                                let p = path_part.trim().to_string();
                                let plus = stat_part.chars().filter(|&c| c == '+').count() as u32;
                                let minus = stat_part.chars().filter(|&c| c == '-').count() as u32;
                                let st = if plus > 0 && minus == 0 {
                                    "added"
                                } else if minus > 0 && plus == 0 {
                                    "deleted"
                                } else {
                                    "modified"
                                };
                                diff_stats.insert(p, (st.to_string(), plus, minus));
                            }
                        }
                    }
                }

                for path in &wi.files_modified {
                    highlighted_files.insert(path.clone());
                    let (f_status, added_lines, removed_lines) = diff_stats
                        .get(path)
                        .cloned()
                        .unwrap_or_else(|| ("modified".to_string(), 0, 0));
                    files_changed.push(TraceFileChangeDto {
                        project_id: pid.to_string(),
                        worker_id: wi
                            .assigned_machine
                            .clone()
                            .unwrap_or_else(|| self.identity().node_id.to_string()),
                        path: path.clone(),
                        status: f_status,
                        added_lines,
                        removed_lines,
                    });
                }

                for ev in &wi.verification_evidence {
                    verification.push(TraceVerificationDto {
                        kind: ev.kind.clone(),
                        title: ev.title.clone(),
                        status: ev.status.clone(),
                        summary: ev.summary.clone(),
                        work_item_id: Some(wi.id.to_string()),
                    });
                }
            }

            // Dispatched builder threads & leases touching these work items
            let threads = self.registry().list_threads(pid).await.unwrap_or_default();
            let leases = self.registry().list_leases(pid, 40).await.unwrap_or_default();
            let mut seen_threads = BTreeSet::new();
            for lease in leases {
                if lease
                    .claimed_work_ids
                    .iter()
                    .any(|id| matched_wi_ids.contains(id.as_str()))
                {
                    let iso_island = format!("fs:{pid}@{}", lease.worker_id);
                    highlighted_nodes.insert(iso_island.clone());
                    highlighted_nodes.insert(format!("builder:{pid}:{}", lease.harness_kind));
                    if seen_threads.insert(lease.thread_id.clone()) {
                        let model = threads
                            .iter()
                            .find(|t| t.thread_id == lease.thread_id)
                            .map(|t| t.model.clone())
                            .unwrap_or_else(|| snap.project.properties.preferred_model.clone());
                        agents_dispatched.push(TraceAgentDispatchDto {
                            project_id: pid.to_string(),
                            worker_id: lease.worker_id.to_string(),
                            harness: lease.harness_kind.to_string(),
                            model,
                            thread_id: lease.thread_id.clone(),
                            iso_node_id: iso_island,
                            status: lease.state.as_str().to_string(),
                            work_item_ids: lease
                                .claimed_work_ids
                                .iter()
                                .map(|id| id.to_string())
                                .collect(),
                        });
                    }
                }
            }
        }

        // 10. Final outbound response correlated to this message's burst / projects
        // Prefer a substantive reply matching `burst_id` or `highlighted_projects` over
        // transient queue-receipt-only acknowledgments.
        let mut receipt_fallback: Option<TraceResponseDto> = None;
        let mut final_response: Option<TraceResponseDto> = None;
        for env in &events {
            if env.cursor.seq <= msg_event_seq {
                continue;
            }
            // Stop scanning if another user message arrived on the same destination and we already
            // have a matched response, so we never attribute a later turn's answer.
            if let DaemonEvent::UserMessageAccepted { destination, .. } = &env.event
                && destination == &original_message.destination
                && (final_response.is_some() || receipt_fallback.is_some())
            {
                break;
            }
            if let DaemonEvent::OutboundDelivered {
                message_id: reply_id,
                destination,
                content,
                widgets,
                project_id,
                ..
            } = &env.event
                && destination == &original_message.destination
            {
                let project_matches = project_id
                    .as_ref()
                    .is_some_and(|p| highlighted_projects.contains(p));
                let unattributed_for_non_project =
                    project_id.is_none() && highlighted_projects.is_empty();
                let burst_in_progress = burst_id_opt.is_some()
                    && project_id.is_none()
                    && final_response.is_none();
                if project_matches || unattributed_for_non_project || burst_in_progress {
                    highlighted_nodes.insert("outbound_bus".to_string());
                    highlighted_belts.insert("outbound_chat".to_string());
                    let dto = TraceResponseDto {
                        message_id: reply_id.clone(),
                        text_preview: truncate_preview(content, 240),
                        timestamp: env.timestamp,
                        widgets_count: widgets.len(),
                    };
                    let is_receipt_only = !widgets.is_empty()
                        && content.trim().len() < 120
                        && content.to_ascii_lowercase().contains("queued");
                    if is_receipt_only {
                        receipt_fallback = Some(dto);
                    } else {
                        final_response = Some(dto);
                    }
                }
            }
        }
        let final_response = final_response.or(receipt_fallback);

        Ok(MessageTraceDto {
            original_message,
            burst,
            clauses,
            routing_decisions,
            projects_affected,
            work_items_created,
            agents_dispatched,
            files_changed,
            verification,
            final_response,
            highlighted_node_ids: highlighted_nodes.into_iter().collect(),
            highlighted_route_ids: highlighted_routes.into_iter().collect(),
            highlighted_belt_keys: highlighted_belts.into_iter().collect(),
            highlighted_project_ids: highlighted_projects.into_iter().collect(),
            highlighted_file_paths: highlighted_files.into_iter().collect(),
            has_active_work,
        })
    }

    // ========================================================================
    // ANV-16 — Real Execution Inbox (Unified Raw Collection + Curated Read Projection)
    // ========================================================================

    /// Collect all raw canonical attention items across the cluster (`0` LLM calls), with
    /// deterministic Layer 1 `topic_key` / `fingerprint` stamping and repeated goal-failure folding.
    pub async fn collect_raw_inbox_entries(&self) -> Result<Vec<InboxEntryDto>> {
        let now = Utc::now();
        let mut entries: Vec<InboxEntryDto> = Vec::new();
        let dismissals = self
            .store()
            .list_active_inbox_dismissals(now)
            .unwrap_or_default();
        let is_dismissed = |entry_id: &str, fingerprint: &str| -> bool {
            dismissals
                .get(entry_id)
                .is_some_and(|saved_fp| saved_fp.is_empty() || saved_fp == fingerprint)
        };
        let global_ctx = self.registry().global_context().await.unwrap_or_default();
        // Canonical project node IDs (zero index drift!)
        let project_iso_map: HashMap<String, String> = global_ctx
            .projects
            .iter()
            .map(|s| (s.project.id.to_string(), format!("project:{}", s.project.id)))
            .collect();
        let online_peers: Vec<(String, String)> = self
            .leadership()
            .cluster_node_summaries()
            .into_iter()
            .filter(|p| p.online)
            .map(|p| (p.node_id, p.label))
            .collect();

        // Pre-fetch active browser handoffs so we can deduplicate overlapping blocker pending_replies.
        let handoffs = self.list_browser_handoffs().await;
        let waiting_handoffs: Vec<BrowserHandoffSessionDto> = handoffs
            .iter()
            .filter(|h| h.status == BrowserHandoffStatus::WaitingForUser)
            .cloned()
            .collect();

        // 1. Questions awaiting answers (`question_prompts` + `pending_replies`)
        let open_questions = self
            .store()
            .list_question_prompts(None, false)
            .unwrap_or_default();
        let mut open_prompt_ids: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        for q in open_questions {
            if q.status != QuestionPromptStatus::Pending {
                continue;
            }
            open_prompt_ids.insert(q.prompt_id.clone());
            let first_q = q
                .questions
                .first()
                .map(|item| item.question.clone())
                .unwrap_or_else(|| q.title.clone());
            let q_topic = crate::inbox_ingress::derive_question_topic_key(
                q.topic_key.as_deref(),
                q.project_id.as_deref(),
                &q.title,
                Some(&first_q),
            );
            let q_fp = q
                .fingerprint
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| crate::inbox_ingress::compute_prompt_fingerprint(&q));
            entries.push(InboxEntryDto {
                id: format!("question:{}", q.prompt_id),
                category: InboxCategory::QuestionAwaitingAnswer,
                severity: InboxSeverity::Critical,
                title: q.title.clone(),
                summary: first_q,
                detail: Some(format!(
                    "{} question(s) awaiting your answer",
                    q.questions.len()
                )),
                project_id: q.project_id.clone(),
                work_item_id: None,
                iso_node_id: q
                    .project_id
                    .as_ref()
                    .and_then(|p| project_iso_map.get(p).cloned())
                    .or_else(|| Some("outbound_bus".to_string())),
                created_at: q.created_at,
                metadata: serde_json::to_value(&q).unwrap_or(json!({})),
                actions: vec![
                    InboxActionDto {
                        kind: "answer_question".to_string(),
                        label: "Answer".to_string(),
                        style: "primary".to_string(),
                        payload: json!({ "prompt_id": q.prompt_id, "destination": q.destination }),
                    },
                    InboxActionDto {
                        kind: "dismiss_question".to_string(),
                        label: "Dismiss".to_string(),
                        style: "secondary".to_string(),
                        payload: json!({ "prompt_id": q.prompt_id }),
                    },
                ],
                topic_key: Some(q_topic),
                fingerprint: Some(q_fp),
                bundled_entry_ids: Vec::new(),
                superseded_entry_ids: Vec::new(),
                curation_note: None,
                operator_brief: None,
            });
        }

        let pending_replies = self.store().list_pending_replies(None).unwrap_or_default();
        for pr in pending_replies {
            if pr.question_prompt.as_ref().is_some_and(|qp| {
                open_prompt_ids.contains(&qp.prompt_id)
                    || self
                        .store()
                        .get_question_prompt(&qp.prompt_id)
                        .ok()
                        .flatten()
                        .is_some_and(|stored| !stored.status.is_open())
            }) {
                continue;
            }
            if !waiting_handoffs.is_empty()
                && crate::runtime::blocker_covered_by_handoffs(
                    &waiting_handoffs,
                    pr.project_id.as_deref(),
                    &pr.kind,
                    &pr.content,
                    pr.question.as_deref(),
                    pr.question_prompt.is_some(),
                    !pr.choices.is_empty(),
                )
            {
                continue;
            }
            let title_str = pr
                .title
                .clone()
                .unwrap_or_else(|| format!("Reply requested ({})", pr.kind));
            let summary_str = pr
                .question
                .as_deref()
                .filter(|q| {
                    !(pr.kind == "blocker" && crate::runtime::is_generic_blocker_question(q))
                })
                .map(ToString::to_string)
                .unwrap_or_else(|| truncate_preview(&pr.content, 160));
            let pr_topic = crate::inbox_ingress::derive_question_topic_key(
                None,
                pr.project_id.as_deref(),
                &title_str,
                Some(&summary_str),
            );
            entries.push(InboxEntryDto {
                id: format!("pending_reply:{}", pr.message_id),
                category: if pr.kind == "blocker" {
                    InboxCategory::BlockedAgent
                } else {
                    InboxCategory::QuestionAwaitingAnswer
                },
                severity: InboxSeverity::High,
                title: title_str.clone(),
                summary: summary_str.clone(),
                detail: Some(pr.content.clone()),
                project_id: pr.project_id.clone(),
                work_item_id: None,
                iso_node_id: pr
                    .project_id
                    .as_ref()
                    .and_then(|p| project_iso_map.get(p).cloned())
                    .or_else(|| Some("history".to_string())),
                created_at: pr.created_at,
                metadata: json!({
                    "message_id": pr.message_id,
                    "destination": pr.destination,
                    "project_id": pr.project_id,
                    "title": title_str,
                    "question": summary_str,
                    "choices": pr.choices,
                }),
                actions: vec![
                    InboxActionDto {
                        kind: "open_chat_reply".to_string(),
                        label: "Reply in Chat".to_string(),
                        style: "primary".to_string(),
                        payload: json!({
                            "destination": pr.destination,
                            "message_id": pr.message_id,
                            "project_id": pr.project_id,
                            "question_title": title_str,
                            "question_preview": summary_str,
                        }),
                    },
                    InboxActionDto {
                        kind: "resolve_pending_reply".to_string(),
                        label: "Mark Resolved".to_string(),
                        style: "secondary".to_string(),
                        payload: json!({ "message_id": pr.message_id, "destination": pr.destination }),
                    },
                ],
                topic_key: Some(pr_topic),
                fingerprint: Some(pr.message_id.clone()),
                bundled_entry_ids: Vec::new(),
                superseded_entry_ids: Vec::new(),
                curation_note: None,
                operator_brief: None,
            });
        }

        // 2. Blocked agents (WaitingForUser leases, offline hosts, waiting browser handoffs)
        for h in &handoffs {
            if h.status == BrowserHandoffStatus::WaitingForUser {
                entries.push(InboxEntryDto {
                    id: format!("browser_handoff:{}", h.session_id),
                    category: InboxCategory::BlockedAgent,
                    severity: InboxSeverity::Critical,
                    title: format!("Browser takeover needed: {}", h.title),
                    summary: h.reason.clone(),
                    detail: Some(format!(
                        "Node: {} · URL: {}",
                        h.node_label,
                        h.current_url.as_deref().unwrap_or("(none)")
                    )),
                    project_id: h.project_id.clone(),
                    work_item_id: None,
                    iso_node_id: h
                        .project_id
                        .as_ref()
                        .and_then(|p| project_iso_map.get(p).cloned())
                        .or_else(|| Some("lane_ops".to_string())),
                    created_at: h.created_at,
                    metadata: serde_json::to_value(h).unwrap_or_else(|_| {
                        json!({ "session_id": h.session_id, "node_label": h.node_label })
                    }),
                    actions: vec![
                        InboxActionDto {
                            kind: "open_browser_handoff".to_string(),
                            label: "Take Over Browser".to_string(),
                            style: "primary".to_string(),
                            payload: json!({ "session_id": h.session_id }),
                        },
                        InboxActionDto {
                            kind: "complete_browser_handoff".to_string(),
                            label: "Mark Complete".to_string(),
                            style: "secondary".to_string(),
                            payload: json!({ "session_id": h.session_id }),
                        },
                        InboxActionDto {
                            kind: "close_browser_handoff".to_string(),
                            label: "Close".to_string(),
                            style: "secondary".to_string(),
                            payload: json!({ "session_id": h.session_id }),
                        },
                    ],
                    topic_key: Some(format!("browser_handoff:{}", h.session_id)),
                    fingerprint: Some(h.updated_at.to_rfc3339()),
                    bundled_entry_ids: Vec::new(),
                    superseded_entry_ids: Vec::new(),
                    curation_note: None,
                    operator_brief: None,
                });
            }
        }

        // 4. Conflicting changes (workspace sync conflicts & cluster partition reconciliation)
        for conflict in self.list_workspace_sync_conflicts(None) {
            let source_display = if conflict.source_label.trim().is_empty() {
                conflict.source_worker.as_str()
            } else {
                conflict.source_label.as_str()
            };
            let target_display = if conflict.target_label.trim().is_empty() {
                conflict.target_worker.as_str()
            } else {
                conflict.target_label.as_str()
            };
            entries.push(InboxEntryDto {
                id: format!("sync_conflict:{}", conflict.conflict_id),
                category: InboxCategory::ConflictingChange,
                severity: InboxSeverity::Critical,
                title: format!(
                    "Workspace sync conflict on {} ({source_display} → {target_display})",
                    conflict.project_id
                ),
                summary: conflict.reason.clone(),
                detail: Some(format!(
                    "{} conflicting file(s) · {} → {}",
                    conflict.files.len(),
                    source_display,
                    target_display
                )),
                project_id: Some(conflict.project_id.clone()),
                work_item_id: None,
                iso_node_id: project_iso_map.get(&conflict.project_id).cloned(),
                created_at: conflict.detected_at,
                metadata: serde_json::to_value(&conflict).unwrap_or(json!({})),
                actions: vec![
                    InboxActionDto {
                        kind: "resolve_conflict".to_string(),
                        label: format!("Keep {target_display}"),
                        style: "primary".to_string(),
                        payload: json!({
                            "conflict_id": conflict.conflict_id,
                            "resolution": "keep_destination"
                        }),
                    },
                    InboxActionDto {
                        kind: "resolve_conflict".to_string(),
                        label: format!("Backup & Apply {source_display}"),
                        style: "secondary".to_string(),
                        payload: json!({
                            "conflict_id": conflict.conflict_id,
                            "resolution": "backup_target_and_apply_source"
                        }),
                    },
                    InboxActionDto {
                        kind: "open_conflicts_modal".to_string(),
                        label: "Inspect Diffs".to_string(),
                        style: "secondary".to_string(),
                        payload: json!({ "conflict_id": conflict.conflict_id }),
                    },
                ],
                topic_key: Some(format!(
                    "sync_conflict:{}:{}:{}",
                    conflict.project_id, conflict.source_worker, conflict.target_worker
                )),
                fingerprint: Some(conflict.detected_at.to_rfc3339()),
                bundled_entry_ids: Vec::new(),
                superseded_entry_ids: Vec::new(),
                curation_note: None,
                operator_brief: None,
            });
        }

        if let Some(recon) = self.leadership().pending_reconciliation() {
            entries.push(InboxEntryDto {
                id: "cluster_reconciliation".to_string(),
                category: InboxCategory::ConflictingChange,
                severity: InboxSeverity::Critical,
                title: "Cluster partition reconciliation required".to_string(),
                summary: recon.reason.clone(),
                detail: Some(format!(
                    "Local seq {} vs leader seq {}",
                    recon.local_seq, recon.leader_seq
                )),
                project_id: None,
                work_item_id: None,
                iso_node_id: Some("cluster_mesh".to_string()),
                created_at: Utc::now(),
                metadata: serde_json::to_value(&recon).unwrap_or(json!({})),
                actions: vec![
                    InboxActionDto {
                        kind: "reconcile_cluster".to_string(),
                        label: "Backup & Adopt Leader".to_string(),
                        style: "primary".to_string(),
                        payload: json!({ "strategy": "backup_and_adopt_leader" }),
                    },
                    InboxActionDto {
                        kind: "reconcile_cluster".to_string(),
                        label: "Acknowledge".to_string(),
                        style: "secondary".to_string(),
                        payload: json!({ "strategy": "acknowledge" }),
                    },
                ],
                topic_key: Some("cluster_reconciliation".to_string()),
                fingerprint: Some(format!("{}:{}", recon.local_seq, recon.leader_seq)),
                bundled_entry_ids: Vec::new(),
                superseded_entry_ids: Vec::new(),
                curation_note: None,
                operator_brief: None,
            });
        }

        // 6. Decisions requiring approval (Goal Director PendingVeto / AwaitingApproval)
        //    + Layer 1 deterministic folding for repeated failed dispatches sharing the same `goal_id`.
        let dispatches = self.studio_goal_dispatches().await;
        let mut failed_goals_by_id: std::collections::BTreeMap<String, Vec<anvil_protocol::GoalDispatchDto>> =
            std::collections::BTreeMap::new();
        for d in dispatches {
            match d.status {
                GoalDispatchStatus::PendingVeto | GoalDispatchStatus::AwaitingApproval => {
                    entries.push(InboxEntryDto {
                        id: format!("goal_dispatch:{}", d.id),
                        category: InboxCategory::DecisionAwaitingApproval,
                        severity: if d.status == GoalDispatchStatus::AwaitingApproval {
                            InboxSeverity::High
                        } else {
                            InboxSeverity::Normal
                        },
                        title: format!("Goal approval: {}", d.goal_title),
                        summary: d.rationale.clone(),
                        detail: Some(format!(
                            "Goal '{}' -> project {} ({:?})",
                            d.goal_title, d.project_id, d.status
                        )),
                        project_id: Some(d.project_id.clone()),
                        work_item_id: d.work_item_id.clone(),
                        iso_node_id: Some("goal_director".to_string()),
                        created_at: d.created_at,
                        metadata: json!({
                            "dispatch_id": d.id,
                            "execute_at": d.execute_at,
                            "status": d.status,
                        }),
                        actions: vec![
                            InboxActionDto {
                                kind: "approve_goal_dispatch".to_string(),
                                label: "Approve & Run Now".to_string(),
                                style: "primary".to_string(),
                                payload: json!({ "dispatch_id": d.id }),
                            },
                            InboxActionDto {
                                kind: "veto_goal_dispatch".to_string(),
                                label: "Veto".to_string(),
                                style: "danger".to_string(),
                                payload: json!({ "dispatch_id": d.id }),
                            },
                        ],
                        topic_key: Some(format!("goal_dispatch:{}", d.id)),
                        fingerprint: Some(d.created_at.to_rfc3339()),
                        bundled_entry_ids: Vec::new(),
                        superseded_entry_ids: Vec::new(),
                        curation_note: None,
                        operator_brief: None,
                    });
                }
                GoalDispatchStatus::Failed if d.is_coding_failure() => {
                    let entry_id = format!("goal_failed:{}", d.id);
                    let fp = d
                        .resolved_at
                        .unwrap_or(d.created_at)
                        .to_rfc3339();
                    if is_dismissed(&entry_id, &fp) {
                        continue;
                    }
                    failed_goals_by_id
                        .entry(d.goal_id.clone())
                        .or_default()
                        .push(d);
                }
                _ => {}
            }
        }
        for (goal_id, mut group) in failed_goals_by_id {
            group.sort_by(|a, b| {
                b.resolved_at
                    .unwrap_or(b.created_at)
                    .cmp(&a.resolved_at.unwrap_or(a.created_at))
            });
            if group.len() == 1 {
                let d = group.remove(0);
                let entry_id = format!("goal_failed:{}", d.id);
                let fp = d.resolved_at.unwrap_or(d.created_at).to_rfc3339();
                entries.push(InboxEntryDto {
                    id: entry_id.clone(),
                    category: InboxCategory::FailedTask,
                    severity: InboxSeverity::Normal,
                    title: format!("Goal dispatch failed: {}", d.goal_title),
                    summary: d
                        .resolution_note
                        .clone()
                        .unwrap_or_else(|| "Goal dispatch failed".to_string()),
                    detail: Some(format!("Project: {} · Task: {}", d.project_id, d.title)),
                    project_id: Some(d.project_id.clone()),
                    work_item_id: d.work_item_id.clone(),
                    iso_node_id: Some("goal_director".to_string()),
                    created_at: d.resolved_at.unwrap_or(d.created_at),
                    metadata: json!({ "dispatch_id": d.id, "goal_id": d.goal_id, "fingerprint": fp }),
                    actions: vec![
                        InboxActionDto {
                            kind: "approve_goal_dispatch".to_string(),
                            label: "Retry Dispatch".to_string(),
                            style: "primary".to_string(),
                            payload: json!({ "dispatch_id": d.id }),
                        },
                        InboxActionDto {
                            kind: "dismiss_inbox_entry".to_string(),
                            label: "Dismiss".to_string(),
                            style: "secondary".to_string(),
                            payload: json!({ "entry_id": entry_id, "fingerprint": fp }),
                        },
                    ],
                    topic_key: Some(format!("goal_failed:{goal_id}")),
                    fingerprint: Some(fp),
                    bundled_entry_ids: Vec::new(),
                    superseded_entry_ids: Vec::new(),
                    curation_note: None,
                    operator_brief: None,
                });
            } else if group.len() >= 2 {
                let group_entry_id = format!("goal_failed_group:{goal_id}");
                let latest = &group[0];
                let newest_ts = latest.resolved_at.unwrap_or(latest.created_at);
                let group_fp = format!("{}:{}", group.len(), newest_ts.to_rfc3339());
                if is_dismissed(&group_entry_id, &group_fp) {
                    continue;
                }
                let projects: Vec<String> = {
                    let mut set = std::collections::BTreeSet::new();
                    for d in &group {
                        set.insert(d.project_id.clone());
                    }
                    set.into_iter().collect()
                };
                let member_ids: Vec<String> =
                    group.iter().map(|d| format!("goal_failed:{}", d.id)).collect();
                let member_summaries: Vec<serde_json::Value> = group
                    .iter()
                    .map(|d| {
                        json!({
                            "id": format!("goal_failed:{}", d.id),
                            "dispatch_id": d.id,
                            "project_id": d.project_id,
                            "title": d.title,
                            "summary": d.resolution_note.clone().unwrap_or_else(|| "Goal dispatch failed".to_string()),
                            "created_at": d.resolved_at.unwrap_or(d.created_at),
                        })
                    })
                    .collect();
                entries.push(InboxEntryDto {
                    id: group_entry_id.clone(),
                    category: InboxCategory::FailedTask,
                    severity: InboxSeverity::Normal,
                    title: format!(
                        "Goal dispatch failed ({} runs): {}",
                        group.len(),
                        latest.goal_title
                    ),
                    summary: latest
                        .resolution_note
                        .clone()
                        .unwrap_or_else(|| "Multiple dispatches failed for this goal".to_string()),
                    detail: Some(format!("Affected projects: {}", projects.join(", "))),
                    project_id: if projects.len() == 1 {
                        Some(projects[0].clone())
                    } else {
                        None
                    },
                    work_item_id: None,
                    iso_node_id: Some("goal_director".to_string()),
                    created_at: newest_ts,
                    metadata: json!({
                        "goal_id": goal_id,
                        "dispatch_id": latest.id,
                        "fingerprint": group_fp,
                        "bundle_members": member_summaries,
                    }),
                    actions: vec![
                        InboxActionDto {
                            kind: "approve_goal_dispatch".to_string(),
                            label: "Retry Latest".to_string(),
                            style: "primary".to_string(),
                            payload: json!({ "dispatch_id": latest.id }),
                        },
                        InboxActionDto {
                            kind: "dismiss_inbox_entry".to_string(),
                            label: format!("Dismiss All ({})", group.len()),
                            style: "secondary".to_string(),
                            payload: json!({
                                "entry_id": group_entry_id,
                                "fingerprint": group_fp,
                            }),
                        },
                    ],
                    topic_key: Some(format!("goal_failed:{goal_id}")),
                    fingerprint: Some(group_fp),
                    bundled_entry_ids: member_ids,
                    superseded_entry_ids: Vec::new(),
                    curation_note: Some(format!(
                        "Folded {} repeated failures for the same goal (Layer 1 deterministic)",
                        group.len()
                    )),
                    operator_brief: None,
                });
            }
        }

        // 6b. Unresolved failed user chat messages (`MessageProcessingFailed`) -> FailedTask
        let failed_msgs = self
            .store()
            .list_unresolved_failed_messages(48, 25)
            .unwrap_or_default();
        for fm in failed_msgs {
            let entry_id = format!("failed_message:{}", fm.message_id);
            let fp = fm.failed_seq.to_string();
            if is_dismissed(&entry_id, &fp) {
                continue;
            }
            let stored_preview = self
                .history()
                .get(&anvil_messages::MessageId::new(&fm.message_id))
                .await
                .ok()
                .flatten()
                .map(|m| truncate_preview(&m.content, 120));
            let title = match stored_preview {
                Some(ref p) if !p.is_empty() => format!("Message failed ({}): {}", fm.stage, p),
                _ => format!("Chat message failed during {}", fm.stage),
            };
            let mut actions = Vec::new();
            if fm.retryable {
                actions.push(InboxActionDto {
                    kind: "retry_message".to_string(),
                    label: "Retry Message".to_string(),
                    style: "primary".to_string(),
                    payload: json!({
                        "message_id": fm.message_id,
                        "destination": fm.destination,
                    }),
                });
            }
            actions.push(InboxActionDto {
                kind: "open_chat_reply".to_string(),
                label: "Open in Chat".to_string(),
                style: if actions.is_empty() { "primary" } else { "secondary" }.to_string(),
                payload: json!({
                    "message_id": fm.message_id,
                    "destination": fm.destination,
                }),
            });
            actions.push(InboxActionDto {
                kind: "dismiss_inbox_entry".to_string(),
                label: "Dismiss".to_string(),
                style: "secondary".to_string(),
                payload: json!({ "entry_id": entry_id, "fingerprint": fp }),
            });
            entries.push(InboxEntryDto {
                id: entry_id,
                category: InboxCategory::FailedTask,
                severity: InboxSeverity::High,
                title,
                summary: truncate_preview(&fm.error, 200),
                detail: (!fm.actionable_hint.trim().is_empty()).then_some(fm.actionable_hint),
                project_id: None,
                work_item_id: None,
                iso_node_id: Some("belt".to_string()),
                created_at: fm.failed_at,
                metadata: json!({
                    "message_id": fm.message_id,
                    "destination": fm.destination,
                    "stage": fm.stage,
                    "retryable": fm.retryable,
                }),
                actions,
                topic_key: Some(format!("failed_message:{}", fm.message_id)),
                fingerprint: Some(fp),
                bundled_entry_ids: Vec::new(),
                superseded_entry_ids: Vec::new(),
                curation_note: None,
                operator_brief: None,
            });
        }

        // Per-project scan for Blocked Agents, Failed Tasks, Completed awaiting inspection, and Waiting on Resources
        let checkpoints = self.store().list_execution_checkpoints(None).unwrap_or_default();
        let mut active_builder_harnesses: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        for snap in &global_ctx.projects {
            let pid = &snap.project.id;
            let pid_str = pid.to_string();
            let iso_node = project_iso_map.get(&pid_str).cloned();

            // Check workspace host offline
            let binding = snap.project.properties.git_repo.as_acquired();
            let host_status = self
                .leadership()
                .workspace_host_status(binding.map(|b| &b.worker_id));
            if let WorkspaceHostStatus::HostOffline { host_id, reason } = &host_status {
                let entry_id = format!("host_offline:{pid_str}");
                let fp = host_id.to_string();
                if !is_dismissed(&entry_id, &fp) {
                    let mut actions = Vec::new();
                    if let Some((alt_id, alt_label)) = online_peers
                        .iter()
                        .find(|(nid, _)| !nid.eq_ignore_ascii_case(host_id.as_str()))
                    {
                        actions.push(InboxActionDto {
                            kind: "reassign_machine".to_string(),
                            label: format!("Reassign to {alt_label}"),
                            style: "primary".to_string(),
                            payload: json!({
                                "project_id": pid_str,
                                "target_worker_id": alt_id,
                            }),
                        });
                    }
                    actions.push(InboxActionDto {
                        kind: "focus_iso_node".to_string(),
                        label: "Inspect Project".to_string(),
                        style: if actions.is_empty() { "primary" } else { "secondary" }.to_string(),
                        payload: json!({ "node_id": iso_node }),
                    });
                    actions.push(InboxActionDto {
                        kind: "dismiss_inbox_entry".to_string(),
                        label: "Dismiss".to_string(),
                        style: "secondary".to_string(),
                        payload: json!({ "entry_id": entry_id, "fingerprint": fp }),
                    });
                    entries.push(InboxEntryDto {
                        id: entry_id,
                        category: InboxCategory::AgentWaitingResources,
                        severity: InboxSeverity::High,
                        title: format!("Host `{host_id}` offline for {}", snap.project.name),
                        summary: reason.clone(),
                        detail: Some("Work is waiting for this machine to reconnect or be reassigned.".to_string()),
                        project_id: Some(pid_str.clone()),
                        work_item_id: None,
                        iso_node_id: iso_node.clone(),
                        created_at: snap.project.updated_at,
                        metadata: json!({ "host_id": host_id.to_string() }),
                        actions,
                        topic_key: Some(format!("host_offline:{pid_str}")),
                        fingerprint: Some(fp),
                        bundled_entry_ids: Vec::new(),
                        superseded_entry_ids: Vec::new(),
                        curation_note: None,
                        operator_brief: None,
                    });
                }
            }

            // WaitingForUser leases -> BlockedAgent
            let active_leases = self.registry().list_active_leases(pid).await.unwrap_or_default();
            for lease in &active_leases {
                if lease.state == LeaseState::WaitingForUser {
                    entries.push(InboxEntryDto {
                        id: format!("blocked_lease:{}", lease.lease_id),
                        category: InboxCategory::BlockedAgent,
                        severity: InboxSeverity::High,
                        title: format!("Builder `{}` blocked on {}", lease.harness_kind, snap.project.name),
                        summary: lease
                            .note
                            .clone()
                            .unwrap_or_else(|| "Builder lease is waiting for user decision or input".to_string()),
                        detail: Some(format!("Thread {} on {}", lease.thread_id, lease.worker_id)),
                        project_id: Some(pid_str.clone()),
                        work_item_id: lease.claimed_work_ids.first().map(|w| w.to_string()),
                        iso_node_id: Some(format!("fs:{pid_str}@{}", lease.worker_id)),
                        created_at: lease.updated_at,
                        metadata: json!({
                            "lease_id": lease.lease_id,
                            "harness": lease.harness_kind.to_string(),
                            "worker_id": lease.worker_id.to_string(),
                        }),
                        actions: vec![
                            InboxActionDto {
                                kind: "open_intervention".to_string(),
                                label: "Intervene".to_string(),
                                style: "primary".to_string(),
                                payload: json!({ "project_id": pid_str, "harness": lease.harness_kind.to_string() }),
                            },
                            InboxActionDto {
                                kind: "trigger_feeder".to_string(),
                                label: "Nudge PM".to_string(),
                                style: "secondary".to_string(),
                                payload: json!({ "project_id": pid_str }),
                            },
                        ],
                        topic_key: Some(format!("blocked_lease:{pid_str}:{}", lease.harness_kind)),
                        fingerprint: Some(lease.updated_at.to_rfc3339()),
                        bundled_entry_ids: Vec::new(),
                        superseded_entry_ids: Vec::new(),
                        curation_note: None,
                        operator_brief: None,
                    });
                }
            }

            // Pre-load project work items so thread_error staleness checks and completed-work
            // "What's next?" briefs reflect live stack state without redundant DB queries.
            let all_items = self.registry().list_work_items(pid).await.unwrap_or_default();
            let newest_completed_at = all_items
                .iter()
                .filter(|w| w.status == WorkItemStatus::Completed)
                .map(|w| w.updated_at)
                .max();
            let active_or_failed_work_ids: std::collections::HashSet<&str> = all_items
                .iter()
                .filter(|w| matches!(w.status, WorkItemStatus::Active | WorkItemStatus::Failed))
                .map(|w| w.id.as_str())
                .collect();
            let project_whats_next: Option<String> = {
                if let Some(active_wi) = all_items.iter().find(|w| w.status == WorkItemStatus::Active)
                {
                    Some(format!(
                        "Currently working on: {}",
                        crate::inbox_steward::clean_operator_headline(&active_wi.title)
                    ))
                } else {
                    let queued: Vec<&anvil_projects::WorkItem> = all_items
                        .iter()
                        .filter(|w| w.status == WorkItemStatus::Queued)
                        .collect();
                    if let Some(first_q) = queued.first() {
                        let extra = queued.len().saturating_sub(1);
                        if extra > 0 {
                            Some(format!(
                                "Up next: {} (+{extra} more queued)",
                                crate::inbox_steward::clean_operator_headline(&first_q.title)
                            ))
                        } else {
                            Some(format!(
                                "Up next: {}",
                                crate::inbox_steward::clean_operator_headline(&first_q.title)
                            ))
                        }
                    } else {
                        Some("No follow-up work currently queued.".to_string())
                    }
                }
            };

            // Threads in Error/Waiting state -> FailedTask / AgentWaitingResources
            let threads = self.registry().list_threads(pid).await.unwrap_or_default();
            let newest_clean_thread_at = threads
                .iter()
                .filter(|t| t.status != ThreadStatus::Error)
                .map(|t| t.updated_at)
                .max();
            for t in &threads {
                if matches!(t.status, ThreadStatus::Busy | ThreadStatus::Waiting) {
                    active_builder_harnesses.insert(t.harness_kind.to_string().to_ascii_lowercase());
                }
                if t.status == ThreadStatus::Error {
                    let entry_id = format!("thread_error:{pid_str}:{}", t.thread_id);
                    let fp = t.updated_at.to_rfc3339();
                    if is_dismissed(&entry_id, &fp) {
                        continue;
                    }
                    // Deterministic Layer 1 stale-crash retirement: if the project subsequently
                    // completed newer work or ran a newer non-error thread and none of this
                    // thread's linked work items remain active/failed, retire the historical crash.
                    let linked_still_live = t
                        .active_work_ids
                        .iter()
                        .any(|wid| active_or_failed_work_ids.contains(wid.as_str()));
                    let superseded_by_progress = newest_completed_at
                        .is_some_and(|ts| ts > t.updated_at)
                        || newest_clean_thread_at.is_some_and(|ts| ts > t.updated_at);
                    if !linked_still_live && superseded_by_progress {
                        continue;
                    }
                    let latest_cp = checkpoints
                        .iter()
                        .find(|c| c.project_id == pid_str && c.status == "active");
                    let mut actions = vec![InboxActionDto {
                        kind: "open_intervention".to_string(),
                        label: "Intervene / Switch Model".to_string(),
                        style: "primary".to_string(),
                        payload: json!({ "project_id": pid_str, "harness": t.harness_kind.to_string() }),
                    }];
                    if let Some(cp) = latest_cp {
                        actions.insert(
                            0,
                            InboxActionDto {
                                kind: "resume_checkpoint".to_string(),
                                label: "Resume Checkpoint".to_string(),
                                style: "primary".to_string(),
                                payload: json!({ "checkpoint_id": cp.checkpoint_id }),
                            },
                        );
                    }
                    actions.push(InboxActionDto {
                        kind: "dismiss_inbox_entry".to_string(),
                        label: "Dismiss".to_string(),
                        style: "secondary".to_string(),
                        payload: json!({ "entry_id": entry_id, "fingerprint": fp }),
                    });
                    entries.push(InboxEntryDto {
                        id: entry_id,
                        category: InboxCategory::FailedTask,
                        severity: InboxSeverity::High,
                        title: format!("Builder {} errored on {}", t.harness_kind, snap.project.name),
                        summary: t.rolling_summary.clone(),
                        detail: Some(format!("Model: {} · Node: {}", t.model, t.worker_id)),
                        project_id: Some(pid_str.clone()),
                        work_item_id: t.active_work_ids.first().map(|w| w.to_string()),
                        iso_node_id: Some(format!("fs:{pid_str}@{}", t.worker_id)),
                        created_at: t.updated_at,
                        metadata: json!({ "thread_id": t.thread_id, "harness": t.harness_kind.to_string(), "fingerprint": fp }),
                        actions,
                        topic_key: Some(format!("thread_error:{pid_str}:{}", t.harness_kind)),
                        fingerprint: Some(fp),
                        bundled_entry_ids: Vec::new(),
                        superseded_entry_ids: Vec::new(),
                        curation_note: None,
                        operator_brief: None,
                    });
                } else if t.status == ThreadStatus::Waiting {
                    let entry_id = format!("thread_backoff:{pid_str}:{}", t.thread_id);
                    let fp = t.updated_at.to_rfc3339();
                    if is_dismissed(&entry_id, &fp) {
                        continue;
                    }
                    let backoff_summary = t
                        .provider_backoff
                        .as_ref()
                        .map(|b| {
                            format!(
                                "{} (attempt {}{})",
                                b.reason,
                                b.attempt.unwrap_or(1),
                                b.retry_delay_ms
                                    .map(|ms| format!(", retry ~{}s", (ms + 999) / 1000))
                                    .unwrap_or_default()
                            )
                        })
                        .unwrap_or_else(|| "Builder is waiting on provider capacity/rate-limit backoff".to_string());
                    let latest_cp = checkpoints
                        .iter()
                        .find(|c| c.project_id == pid_str && c.status == "active");
                    let mut actions = vec![
                        InboxActionDto {
                            kind: "open_intervention".to_string(),
                            label: "Switch Model / Harness".to_string(),
                            style: "primary".to_string(),
                            payload: json!({ "project_id": pid_str, "harness": t.harness_kind.to_string() }),
                        },
                        InboxActionDto {
                            kind: "open_resources_view".to_string(),
                            label: "Inspect Quotas".to_string(),
                            style: "secondary".to_string(),
                            payload: json!({}),
                        },
                    ];
                    if let Some(cp) = latest_cp {
                        actions.push(InboxActionDto {
                            kind: "resume_checkpoint".to_string(),
                            label: "Resume on Another Agent".to_string(),
                            style: "secondary".to_string(),
                            payload: json!({ "checkpoint_id": cp.checkpoint_id }),
                        });
                    }
                    actions.push(InboxActionDto {
                        kind: "dismiss_inbox_entry".to_string(),
                        label: "Dismiss".to_string(),
                        style: "secondary".to_string(),
                        payload: json!({ "entry_id": entry_id, "fingerprint": fp }),
                    });
                    entries.push(InboxEntryDto {
                        id: entry_id,
                        category: InboxCategory::AgentWaitingResources,
                        severity: InboxSeverity::High,
                        title: format!("Builder {} waiting on provider backoff ({})", t.harness_kind, snap.project.name),
                        summary: backoff_summary,
                        detail: Some(format!("Model: {} · Node: {}", t.model, t.worker_id)),
                        project_id: Some(pid_str.clone()),
                        work_item_id: t.active_work_ids.first().map(|w| w.to_string()),
                        iso_node_id: Some(format!("fs:{pid_str}@{}", t.worker_id)),
                        created_at: t.updated_at,
                        metadata: json!({ "thread_id": t.thread_id, "harness": t.harness_kind.to_string() }),
                        actions,
                        topic_key: Some(format!("thread_backoff:{pid_str}:{}", t.harness_kind)),
                        fingerprint: Some(fp),
                        bundled_entry_ids: Vec::new(),
                        superseded_entry_ids: Vec::new(),
                        curation_note: None,
                        operator_brief: None,
                    });
                }
            }

            // Paused project with queued work -> AgentWaitingResources
            let queued_count = all_items
                .iter()
                .filter(|w| w.status == WorkItemStatus::Queued)
                .count();
            if snap.project.properties.builder_paused && queued_count > 0 {
                let entry_id = format!("paused_queue:{pid_str}");
                let fp = queued_count.to_string();
                if !is_dismissed(&entry_id, &fp) {
                    entries.push(InboxEntryDto {
                        id: entry_id.clone(),
                        category: InboxCategory::AgentWaitingResources,
                        severity: InboxSeverity::Normal,
                        title: format!("{} queued item(s) paused on {}", queued_count, snap.project.name),
                        summary: "Builder feeding is paused for this project.".to_string(),
                        detail: None,
                        project_id: Some(pid_str.clone()),
                        work_item_id: None,
                        iso_node_id: iso_node.clone(),
                        created_at: snap.project.updated_at,
                        metadata: json!({ "queued_count": queued_count }),
                        actions: vec![
                            InboxActionDto {
                                kind: "unpause_builder".to_string(),
                                label: "Resume Builder".to_string(),
                                style: "primary".to_string(),
                                payload: json!({ "project_id": pid_str }),
                            },
                            InboxActionDto {
                                kind: "dismiss_inbox_entry".to_string(),
                                label: "Dismiss".to_string(),
                                style: "secondary".to_string(),
                                payload: json!({ "entry_id": entry_id, "fingerprint": fp }),
                            },
                        ],
                        topic_key: Some(format!("paused_queue:{pid_str}")),
                        fingerprint: Some(fp),
                        bundled_entry_ids: Vec::new(),
                        superseded_entry_ids: Vec::new(),
                        curation_note: None,
                        operator_brief: None,
                    });
                }
            }

            // Failed work items, blocked-on-failed dependencies & Completed work awaiting inspection
            let status_by_id: HashMap<&str, WorkItemStatus> = all_items
                .iter()
                .map(|w| (w.id.as_str(), w.status))
                .collect();
            for wi in &all_items {
                if wi.status == WorkItemStatus::Queued && !wi.depends_on.is_empty() {
                    let broken_deps: Vec<String> = wi
                        .depends_on
                        .iter()
                        .filter(|dep_id| {
                            matches!(
                                status_by_id.get(dep_id.as_str()),
                                Some(WorkItemStatus::Failed | WorkItemStatus::Cancelled) | None
                            )
                        })
                        .map(|d| d.to_string())
                        .collect();
                    if !broken_deps.is_empty() {
                        entries.push(InboxEntryDto {
                            id: format!("blocked_dep:{pid_str}:{}", wi.id),
                            category: InboxCategory::BlockedAgent,
                            severity: InboxSeverity::High,
                            title: format!("Blocked by dependency: {} ({})", wi.title, wi.id),
                            summary: format!(
                                "Waiting on failed/cancelled upstream item(s): {}",
                                broken_deps.join(", ")
                            ),
                            detail: Some(format!("Project: {}", snap.project.name)),
                            project_id: Some(pid_str.clone()),
                            work_item_id: Some(wi.id.to_string()),
                            iso_node_id: iso_node.clone(),
                            created_at: wi.updated_at,
                            metadata: json!({ "blocked_on": broken_deps }),
                            actions: vec![
                                InboxActionDto {
                                    kind: "inspect_work".to_string(),
                                    label: "Inspect Dependencies".to_string(),
                                    style: "primary".to_string(),
                                    payload: json!({ "project_id": pid_str, "work_item_id": wi.id.to_string() }),
                                },
                                InboxActionDto {
                                    kind: "cancel_work".to_string(),
                                    label: "Cancel Item".to_string(),
                                    style: "danger".to_string(),
                                    payload: json!({ "project_id": pid_str, "work_item_id": wi.id.to_string() }),
                                },
                            ],
                            topic_key: Some(format!("blocked_dep:{pid_str}:{}", wi.id)),
                            fingerprint: Some(wi.updated_at.to_rfc3339()),
                            bundled_entry_ids: Vec::new(),
                            superseded_entry_ids: Vec::new(),
                            curation_note: None,
                            operator_brief: None,
                        });
                    }
                }
            }
            for wi in all_items {
                if wi.status == WorkItemStatus::Failed {
                    let entry_id = format!("failed_work:{pid_str}:{}", wi.id);
                    let fp = wi.updated_at.to_rfc3339();
                    if is_dismissed(&entry_id, &fp) {
                        continue;
                    }
                    let latest_cp = checkpoints.iter().find(|c| {
                        c.project_id == pid_str
                            && (c.work_item_ids.is_empty()
                                || c.work_item_ids.iter().any(|id| id == wi.id.as_str()))
                    });
                    let mut actions = vec![
                        InboxActionDto {
                            kind: "reopen_work".to_string(),
                            label: "Reopen & Retry".to_string(),
                            style: "primary".to_string(),
                            payload: json!({ "project_id": pid_str, "work_item_id": wi.id.to_string() }),
                        },
                        InboxActionDto {
                            kind: "inspect_work".to_string(),
                            label: "Inspect".to_string(),
                            style: "secondary".to_string(),
                            payload: json!({ "project_id": pid_str, "work_item_id": wi.id.to_string() }),
                        },
                    ];
                    if let Some(cp) = latest_cp {
                        actions.push(InboxActionDto {
                            kind: "resume_checkpoint".to_string(),
                            label: "Resume Checkpoint".to_string(),
                            style: "secondary".to_string(),
                            payload: json!({ "checkpoint_id": cp.checkpoint_id }),
                        });
                    }
                    actions.push(InboxActionDto {
                        kind: "dismiss_inbox_entry".to_string(),
                        label: "Dismiss".to_string(),
                        style: "secondary".to_string(),
                        payload: json!({ "entry_id": entry_id, "fingerprint": fp }),
                    });
                    entries.push(InboxEntryDto {
                        id: entry_id,
                        category: InboxCategory::FailedTask,
                        severity: InboxSeverity::High,
                        title: format!("Failed: {} ({})", wi.title, wi.id),
                        summary: wi.failure_reason().unwrap_or("Work item failed").to_owned(),
                        detail: Some(format!("Project: {} · Agent: {}", snap.project.name, wi.agent_name)),
                        project_id: Some(pid_str.clone()),
                        work_item_id: Some(wi.id.to_string()),
                        iso_node_id: iso_node.clone(),
                        created_at: wi.updated_at,
                        metadata: json!({ "work_item_id": wi.id.to_string(), "fingerprint": fp }),
                        actions,
                        topic_key: Some(format!("failed_work:{pid_str}:{}", wi.id)),
                        fingerprint: Some(fp),
                        bundled_entry_ids: Vec::new(),
                        superseded_entry_ids: Vec::new(),
                        curation_note: None,
                        operator_brief: None,
                    });
                } else if wi.status == WorkItemStatus::Completed
                    && wi.review_status == WorkReviewStatus::PendingReview
                {
                    let ev_count = wi.verification_evidence.len();
                    let brief = crate::inbox_steward::synthesize_completed_work_brief(
                        &snap.project.name,
                        &wi,
                        project_whats_next.clone(),
                    );
                    let card_severity = match brief.attention_level {
                        anvil_protocol::InboxAttentionLevel::DecisionRequired => InboxSeverity::High,
                        anvil_protocol::InboxAttentionLevel::ReviewRecommended => {
                            InboxSeverity::Normal
                        }
                        anvil_protocol::InboxAttentionLevel::Informational => InboxSeverity::Normal,
                    };
                    entries.push(InboxEntryDto {
                        id: format!("review_work:{pid_str}:{}", wi.id),
                        category: InboxCategory::CompletedAwaitingInspection,
                        severity: card_severity,
                        title: brief.headline.clone(),
                        summary: brief.what_was_done.clone(),
                        detail: Some(format!(
                            "Project: {} · {} · {} evidence item(s) · {} modified file(s)",
                            snap.project.name,
                            wi.id,
                            ev_count,
                            wi.files_modified.len()
                        )),
                        project_id: Some(pid_str.clone()),
                        work_item_id: Some(wi.id.to_string()),
                        iso_node_id: iso_node.clone(),
                        created_at: wi.updated_at,
                        metadata: json!({
                            "evidence_count": ev_count,
                            "files_modified": wi.files_modified,
                            "work_item_id": wi.id.to_string(),
                            "project_name": snap.project.name,
                        }),
                        actions: vec![
                            InboxActionDto {
                                kind: "approve_work".to_string(),
                                label: "Acknowledge".to_string(),
                                style: "primary".to_string(),
                                payload: json!({ "project_id": pid_str, "work_item_id": wi.id.to_string() }),
                            },
                            InboxActionDto {
                                kind: "reopen_work".to_string(),
                                label: "Reopen".to_string(),
                                style: "secondary".to_string(),
                                payload: json!({ "project_id": pid_str, "work_item_id": wi.id.to_string() }),
                            },
                            InboxActionDto {
                                kind: "inspect_work".to_string(),
                                label: "Technical Details".to_string(),
                                style: "secondary".to_string(),
                                payload: json!({ "project_id": pid_str, "work_item_id": wi.id.to_string() }),
                            },
                        ],
                        topic_key: Some(format!("review_work:{pid_str}:{}", wi.id)),
                        fingerprint: Some(wi.updated_at.to_rfc3339()),
                        bundled_entry_ids: Vec::new(),
                        superseded_entry_ids: Vec::new(),
                        curation_note: None,
                        operator_brief: Some(brief),
                    });
                }
            }
        }

        // Low provider quotas & broken subscription auth errors -> AgentWaitingResources
        let watch_cfg = self.telemetry_watch_config().clamped();
        let quota_warn_pct = if watch_cfg.quota_remaining_warn_percent > 0.0 {
            watch_cfg.quota_remaining_warn_percent
        } else {
            10.0
        };
        let quotas = self.inspect_subscription_quotas_nonblocking().await;
        let healthy_metered_providers: std::collections::HashSet<&str> = quotas
            .subscriptions
            .iter()
            .filter(|s| {
                s.status == "ok"
                    && s.windows.iter().any(|w| w.metered)
                    && s.windows
                        .iter()
                        .filter(|w| w.metered)
                        .all(|w| w.remaining_percent >= quota_warn_pct)
            })
            .map(|s| s.provider.as_str())
            .collect();
        for sub in &quotas.subscriptions {
            if sub.status == "error" {
                let err_msg = sub.error.as_deref().unwrap_or("Subscription telemetry error");
                let err_low = err_msg.to_ascii_lowercase();
                // Skip transient 429 rate-limit cooldowns or brief network timeouts; surface auth/broken-session errors!
                let is_transient = err_low.contains("429")
                    || err_low.contains("too many requests")
                    || err_low.contains("timed out")
                    || err_low.contains("cooling down");
                if !is_transient {
                    let entry_id = format!("quota_error:{}", sub.provider);
                    let err_fp = truncate_preview(err_msg, 64);
                    if !is_dismissed(&entry_id, &err_fp) {
                        entries.push(InboxEntryDto {
                            id: entry_id.clone(),
                            category: InboxCategory::AgentWaitingResources,
                            severity: InboxSeverity::High,
                            title: format!("{} subscription needs attention", sub.display_name),
                            summary: truncate_preview(err_msg, 180),
                            detail: Some(format!(
                                "Node: {} · Harnesses: {}",
                                sub.source_node,
                                sub.harnesses.join(", ")
                            )),
                            project_id: None,
                            work_item_id: None,
                            iso_node_id: Some("cluster_mesh".to_string()),
                            created_at: now,
                            metadata: json!({ "provider": sub.provider }),
                            actions: vec![
                                InboxActionDto {
                                    kind: "open_resources_view".to_string(),
                                    label: "Inspect Quotas".to_string(),
                                    style: "primary".to_string(),
                                    payload: json!({}),
                                },
                                InboxActionDto {
                                    kind: "dismiss_inbox_entry".to_string(),
                                    label: "Dismiss".to_string(),
                                    style: "secondary".to_string(),
                                    payload: json!({ "entry_id": entry_id, "fingerprint": err_fp }),
                                },
                                InboxActionDto {
                                    kind: "dismiss_inbox_entry".to_string(),
                                    label: "Snooze 2h".to_string(),
                                    style: "secondary".to_string(),
                                    payload: json!({ "entry_id": entry_id, "snooze_secs": 7200 }),
                                },
                            ],
                            topic_key: Some(format!("quota_error:{}", sub.provider)),
                            fingerprint: Some(err_fp),
                            bundled_entry_ids: Vec::new(),
                            superseded_entry_ids: Vec::new(),
                            curation_note: None,
                            operator_brief: None,
                        });
                    }
                }
                continue;
            }
            if sub.status != "ok" {
                continue;
            }
            if let Some(low) = sub
                .windows
                .iter()
                .filter(|w| w.metered && w.remaining_percent < quota_warn_pct)
                .min_by(|a, b| a.remaining_percent.total_cmp(&b.remaining_percent))
            {
                let entry_id = format!("low_quota:{}:{}", sub.provider, low.id);
                let resets_trimmed = low
                    .resets_at
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let cycle_fp = match resets_trimmed {
                    Some(r) => format!("reset:{r}"),
                    None => format!("depleted:{}:{}", sub.provider, low.id),
                };
                if is_dismissed(&entry_id, &cycle_fp) {
                    continue;
                }
                let has_healthy_other_pool = healthy_metered_providers
                    .iter()
                    .any(|p| *p != sub.provider.as_str());
                let actively_using_harness = sub
                    .harnesses
                    .iter()
                    .any(|h| active_builder_harnesses.contains(&h.to_ascii_lowercase()));
                let is_non_blocking = has_healthy_other_pool && !actively_using_harness;

                let summary = if is_non_blocking {
                    format!(
                        "Window '{}' is at {:.0}% left. Quota Strategist routes around exhausted pools while other providers have headroom.",
                        low.label, low.remaining_percent
                    )
                } else if low.is_short_burst_window() {
                    format!(
                        "Short-window rate limit '{}' is running low — switch to another provider/harness until reset (affects [{}]).",
                        low.label,
                        sub.harnesses.join(", ")
                    )
                } else {
                    format!(
                        "Window '{}' is nearly exhausted; active agents on [{}] may stall.",
                        low.label,
                        sub.harnesses.join(", ")
                    )
                };
                let detail = resets_trimmed.map(|r| {
                    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(r) {
                        let secs = (dt.with_timezone(&Utc) - now).num_seconds();
                        if secs >= 86_400 {
                            format!("Resets in {}d ({r})", (secs + 43_200) / 86_400)
                        } else if secs >= 3_600 {
                            format!("Resets in {}h ({r})", (secs + 1_800) / 3_600)
                        } else if secs > 60 {
                            format!("Resets in {}m ({r})", (secs + 30) / 60)
                        } else {
                            format!("Resets soon ({r})")
                        }
                    } else {
                        format!("Resets at {r}")
                    }
                });
                let dismiss_action = InboxActionDto {
                    kind: "dismiss_inbox_entry".to_string(),
                    label: if resets_trimmed.is_some() {
                        "Dismiss Until Reset".to_string()
                    } else {
                        "Noted · Dismiss".to_string()
                    },
                    style: if is_non_blocking {
                        "primary".to_string()
                    } else {
                        "secondary".to_string()
                    },
                    payload: json!({
                        "entry_id": entry_id,
                        "fingerprint": cycle_fp,
                        "dismiss_label": if resets_trimmed.is_some() {
                            "Dismissed until quota resets."
                        } else {
                            "Quota notice dismissed."
                        },
                    }),
                };
                let inspect_action = InboxActionDto {
                    kind: "open_resources_view".to_string(),
                    label: "Inspect Capacity & Quotas".to_string(),
                    style: if is_non_blocking {
                        "secondary".to_string()
                    } else {
                        "primary".to_string()
                    },
                    payload: json!({}),
                };
                let actions = if is_non_blocking {
                    vec![dismiss_action, inspect_action]
                } else {
                    vec![inspect_action, dismiss_action]
                };
                entries.push(InboxEntryDto {
                    id: entry_id,
                    category: InboxCategory::AgentWaitingResources,
                    severity: if is_non_blocking {
                        InboxSeverity::Low
                    } else {
                        InboxSeverity::High
                    },
                    title: format!(
                        "{} quota low ({:.0}% left)",
                        sub.display_name, low.remaining_percent
                    ),
                    summary,
                    detail,
                    project_id: None,
                    work_item_id: None,
                    iso_node_id: Some("cluster_mesh".to_string()),
                    created_at: now,
                    metadata: json!({
                        "provider": sub.provider,
                        "window_id": low.id,
                        "window_kind": low.window,
                        "remaining_percent": low.remaining_percent,
                        "resets_at": resets_trimmed,
                        "non_blocking": is_non_blocking,
                    }),
                    actions,
                    topic_key: Some(format!("low_quota:{}:{}", sub.provider, low.id)),
                    fingerprint: Some(cycle_fp),
                    bundled_entry_ids: Vec::new(),
                    superseded_entry_ids: Vec::new(),
                    curation_note: None,
                    operator_brief: None,
                });
            }
        }

        // Cached cluster node resource pressure (low disk / high RAM / high CPU) -> AgentWaitingResources
        if watch_cfg.enabled
            && let Some(res_snap) = self.cached_node_resources_snapshot().await
        {
            let mut seen_mem_hosts = std::collections::HashSet::<String>::new();
            let mut seen_cpu_hosts = std::collections::HashSet::<String>::new();
            for node in &res_snap.nodes {
                if !node.online {
                    continue;
                }
                let host_key = node
                    .physical_host_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&node.node_id)
                    .to_string();
                let host_label = if node.shared_hardware_peers.is_empty() {
                    node.node_label.clone()
                } else {
                    node.physical_host_label
                        .clone()
                        .unwrap_or_else(|| node.node_label.clone())
                };

                if watch_cfg.disk_free_warn_percent > 0.0
                    && let Some(free_exact) = node.canonical_disk_available_percent_exact()
                    && free_exact < watch_cfg.disk_free_warn_percent
                {
                    let entry_id = format!("low_disk:{}", node.node_id);
                    let severity = if free_exact < 4.0 {
                        InboxSeverity::Critical
                    } else {
                        InboxSeverity::High
                    };
                    let disk_fp = format!("disk:{}", severity.as_str());
                    if !is_dismissed(&entry_id, &disk_fp) {
                        let free_disp = node.canonical_disk_available_percent().unwrap_or(free_exact);
                        entries.push(InboxEntryDto {
                            id: entry_id.clone(),
                            category: InboxCategory::AgentWaitingResources,
                            severity,
                            title: format!(
                                "Disk space low on `{}` ({:.1}% free)",
                                node.node_label, free_disp
                            ),
                            summary: format!(
                                "{:.1} GiB available / {:.1} GiB total on {} (threshold < {:.1}%).",
                                node.disk_available_gib,
                                node.disk_total_gib,
                                node.disk_path,
                                watch_cfg.disk_free_warn_percent
                            ),
                            detail: Some(format!("Node: {} ({})", node.node_label, node.role)),
                            project_id: None,
                            work_item_id: None,
                            iso_node_id: Some("cluster_mesh".to_string()),
                            created_at: now,
                            metadata: json!({
                                "node_id": node.node_id,
                                "node_label": node.node_label,
                                "disk_available_percent": free_disp,
                                "disk_available_gib": node.disk_available_gib,
                            }),
                            actions: vec![
                                InboxActionDto {
                                    kind: "ask_ops_disk_cleanup".to_string(),
                                    label: "Ask Ops to Clean Disk".to_string(),
                                    style: "primary".to_string(),
                                    payload: json!({ "node_label": node.node_label }),
                                },
                                InboxActionDto {
                                    kind: "open_resources_view".to_string(),
                                    label: "Inspect Resources".to_string(),
                                    style: "secondary".to_string(),
                                    payload: json!({}),
                                },
                                InboxActionDto {
                                    kind: "dismiss_inbox_entry".to_string(),
                                    label: "Dismiss".to_string(),
                                    style: "secondary".to_string(),
                                    payload: json!({ "entry_id": entry_id, "fingerprint": disk_fp }),
                                },
                                InboxActionDto {
                                    kind: "dismiss_inbox_entry".to_string(),
                                    label: "Snooze 2h".to_string(),
                                    style: "secondary".to_string(),
                                    payload: json!({ "entry_id": entry_id, "snooze_secs": 7200 }),
                                },
                            ],
                            topic_key: Some(format!("low_disk:{}", node.node_id)),
                            fingerprint: Some(disk_fp),
                            bundled_entry_ids: Vec::new(),
                            superseded_entry_ids: Vec::new(),
                            curation_note: None,
                            operator_brief: None,
                        });
                    }
                }

                if watch_cfg.mem_used_warn_percent > 0.0
                    && node.mem_total_mib > 0
                    && node.mem_used_percent > watch_cfg.mem_used_warn_percent
                    && seen_mem_hosts.insert(host_key.clone())
                {
                    let entry_id = format!("memory_high:{host_key}");
                    let mem_fp = "mem:high".to_string();
                    if !is_dismissed(&entry_id, &mem_fp) {
                        entries.push(InboxEntryDto {
                            id: entry_id.clone(),
                            category: InboxCategory::AgentWaitingResources,
                            severity: InboxSeverity::High,
                            title: format!(
                                "High RAM pressure on `{}` ({:.0}% used)",
                                host_label, node.mem_used_percent
                            ),
                            summary: format!(
                                "{:.1}/{:.1} GiB RAM used across host (threshold > {:.0}%).",
                                node.mem_used_mib as f64 / 1024.0,
                                node.mem_total_mib as f64 / 1024.0,
                                watch_cfg.mem_used_warn_percent
                            ),
                            detail: None,
                            project_id: None,
                            work_item_id: None,
                            iso_node_id: Some("cluster_mesh".to_string()),
                            created_at: now,
                            metadata: json!({ "host": host_label, "mem_used_percent": node.mem_used_percent }),
                            actions: vec![
                                InboxActionDto {
                                    kind: "open_resources_view".to_string(),
                                    label: "Inspect Resources".to_string(),
                                    style: "primary".to_string(),
                                    payload: json!({}),
                                },
                                InboxActionDto {
                                    kind: "dismiss_inbox_entry".to_string(),
                                    label: "Dismiss".to_string(),
                                    style: "secondary".to_string(),
                                    payload: json!({ "entry_id": entry_id, "fingerprint": mem_fp }),
                                },
                                InboxActionDto {
                                    kind: "dismiss_inbox_entry".to_string(),
                                    label: "Snooze 2h".to_string(),
                                    style: "secondary".to_string(),
                                    payload: json!({ "entry_id": entry_id, "snooze_secs": 7200 }),
                                },
                            ],
                            topic_key: Some(format!("memory_high:{host_key}")),
                            fingerprint: Some(mem_fp),
                            bundled_entry_ids: Vec::new(),
                            superseded_entry_ids: Vec::new(),
                            curation_note: None,
                            operator_brief: None,
                        });
                    }
                }

                if watch_cfg.cpu_used_warn_percent > 0.0
                    && let Some(cpu_pct) = node.cpu_usage_percent
                    && cpu_pct > watch_cfg.cpu_used_warn_percent
                    && seen_cpu_hosts.insert(host_key.clone())
                {
                    let entry_id = format!("cpu_high:{host_key}");
                    let cpu_fp = "cpu:normal".to_string();
                    if !is_dismissed(&entry_id, &cpu_fp) {
                        entries.push(InboxEntryDto {
                            id: entry_id.clone(),
                            category: InboxCategory::AgentWaitingResources,
                            severity: InboxSeverity::Normal,
                            title: format!("High CPU load on `{}` ({:.0}%)", host_label, cpu_pct),
                            summary: format!(
                                "{} vCPU sustained above {:.0}% threshold.",
                                node.logical_cpus, watch_cfg.cpu_used_warn_percent
                            ),
                            detail: None,
                            project_id: None,
                            work_item_id: None,
                            iso_node_id: Some("cluster_mesh".to_string()),
                            created_at: now,
                            metadata: json!({ "host": host_label, "cpu_usage_percent": cpu_pct }),
                            actions: vec![
                                InboxActionDto {
                                    kind: "open_resources_view".to_string(),
                                    label: "Inspect Resources".to_string(),
                                    style: "primary".to_string(),
                                    payload: json!({}),
                                },
                                InboxActionDto {
                                    kind: "dismiss_inbox_entry".to_string(),
                                    label: "Dismiss".to_string(),
                                    style: "secondary".to_string(),
                                    payload: json!({ "entry_id": entry_id, "fingerprint": cpu_fp }),
                                },
                                InboxActionDto {
                                    kind: "dismiss_inbox_entry".to_string(),
                                    label: "Snooze 2h".to_string(),
                                    style: "secondary".to_string(),
                                    payload: json!({ "entry_id": entry_id, "snooze_secs": 7200 }),
                                },
                            ],
                            topic_key: Some(format!("cpu_high:{host_key}")),
                            fingerprint: Some(cpu_fp),
                            bundled_entry_ids: Vec::new(),
                            superseded_entry_ids: Vec::new(),
                            curation_note: None,
                            operator_brief: None,
                        });
                    }
                }
            }
        }

        // Sort: Critical -> High -> Normal -> Low, then newest first
        entries.sort_by(|a, b| {
            severity_rank(a.severity)
                .cmp(&severity_rank(b.severity))
                .then_with(|| b.created_at.cmp(&a.created_at))
        });
        Ok(entries)
    }

    /// Read the curated Execution Inbox (`0` LLM calls, `<5ms`). Applies durable Steward curation
    /// decisions (supersedes, auto-resolutions, bundles, reprioritizations, snoozes) onto the
    /// canonical raw entries and returns both the clean queue and the reversible audit list.
    pub async fn get_execution_inbox(&self) -> Result<ExecutionInboxDto> {
        let now = Utc::now();
        let raw_entries = self.collect_raw_inbox_entries().await?;
        let all_curations = self.store().list_all_inbox_curations().unwrap_or_default();
        let active_count = all_curations
            .iter()
            .filter(|rec| !rec.user_restored && rec.expires_at.is_none_or(|exp| exp > now))
            .count();
        let (entries, curated_entries) =
            crate::inbox_steward::apply_inbox_curations(raw_entries, &all_curations, now);

        let mut counts_by_category: BTreeMap<String, usize> = BTreeMap::new();
        let mut critical_count = 0usize;
        for e in &entries {
            if matches!(e.severity, InboxSeverity::Critical | InboxSeverity::High) {
                critical_count += 1;
            }
            let key = serde_json::to_value(e.category)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_else(|| "other".to_string());
            *counts_by_category.entry(key).or_insert(0) += 1;
        }

        let active_model =
            self.effective_building_model_name(anvil_categorizer::SLOT_INBOX_STEWARD);
        let steward_status = Some(self.inbox_steward().status(active_count, active_model));

        Ok(ExecutionInboxDto {
            total_count: entries.len(),
            critical_count,
            counts_by_category,
            entries,
            curated_entries,
            steward_status,
            generated_at: now,
        })
    }

    // ========================================================================
    // ANV-18 & ANV-23 — Inspectable Work Items & Evidence-Based Completion
    // ========================================================================

    pub async fn get_work_item_detail(
        &self,
        project_id: &str,
        work_item_id: &str,
    ) -> Result<WorkItemDetailDto> {
        let pid = ProjectId::new(project_id);
        let wid = WorkItemId::new(work_item_id);
        let project = self
            .registry()
            .get_project(&pid)
            .await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?
            .ok_or_else(|| RuntimeError::NotFound(format!("project '{project_id}' not found")))?;
        let registry = self.registry();
        let item = registry
            .get_work_item(&pid, &wid)
            .await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?
            .ok_or_else(|| {
                RuntimeError::NotFound(format!(
                    "work item '{work_item_id}' not found in project '{project_id}'"
                ))
            })?;

        let mut dependencies = Vec::with_capacity(item.depends_on.len());
        for dep_id in &item.depends_on {
            let dep = registry
                .get_work_item(&pid, dep_id)
                .await
                .map_err(|e| RuntimeError::Storage(e.to_string()))?;
            dependencies.push(match dep {
                Some(dep) => WorkDependencyStatusDto {
                    work_item_id: dep.id.to_string(),
                    title: dep.title,
                    status: dep.status.as_str().to_string(),
                    satisfied: dep.status == WorkItemStatus::Completed,
                },
                None => WorkDependencyStatusDto {
                    work_item_id: dep_id.to_string(),
                    title: "(unknown work item)".to_string(),
                    status: "missing".to_string(),
                    satisfied: false,
                },
            });
        }

        // Resolve original source messages from daemon event log (works at any log scale!)
        let mut source_messages = Vec::new();
        if !item.source_message_ids.is_empty() {
            let events = self
                .store()
                .find_user_message_events_by_ids(&item.source_message_ids)
                .unwrap_or_default();
            for env in events {
                if let DaemonEvent::UserMessageAccepted {
                    message_id,
                    history_seq,
                    destination,
                    sender,
                    content,
                    ..
                } = env.event
                {
                    source_messages.push(TraceMessageDto {
                        message_id,
                        history_seq,
                        destination,
                        sender,
                        content,
                        timestamp: env.timestamp,
                    });
                }
            }
        }

        let original_request = item
            .original_request
            .clone()
            .or_else(|| source_messages.first().map(|m| m.content.clone()))
            .or_else(|| Some(item.prompt.clone()));

        let assigned_machine = item.assigned_machine.clone().or_else(|| {
            project
                .properties
                .git_repo
                .as_acquired()
                .map(|b| b.worker_id.to_string())
        });

        let execution_spans = self
            .store()
            .list_execution_spans_for_work_item(project_id, work_item_id, 25)
            .unwrap_or_default();
        let checkpoints: Vec<ExecutionCheckpointDto> = self
            .store()
            .list_execution_checkpoints(Some(project_id))
            .unwrap_or_default()
            .into_iter()
            .filter(|cp| {
                cp.work_item_ids.is_empty()
                    || cp.work_item_ids.iter().any(|id| id == work_item_id)
            })
            .collect();

        let steering_history = item
            .steering_notes
            .iter()
            .map(|n| WorkSteeringEntryDto {
                id: n.id.clone(),
                directive: n.directive.clone(),
                source_message_ids: n.source_message_ids.clone(),
                created_at: n.created_at,
            })
            .collect();

        let lifecycle_history = item
            .lifecycle_history
            .iter()
            .map(|e| WorkLifecycleEntryDto {
                seq: e.seq,
                timestamp: e.timestamp,
                kind: e.kind.clone(),
                actor: e.actor.clone(),
                summary: e.summary.clone(),
                detail: e.detail.clone(),
            })
            .collect();

        let verification_evidence = item
            .verification_evidence
            .iter()
            .map(map_evidence_to_dto)
            .collect();
        let has_implementation_evidence = item.has_implementation_evidence();
        let recent_placements = self
            .store()
            .list_recent_placement_decisions(50)
            .unwrap_or_default();
        let placement_decision = recent_placements
            .iter()
            .find(|p| {
                p.project_id.as_deref() == Some(project_id)
                    && p.work_item_id.as_deref() == Some(work_item_id)
            })
            .or_else(|| {
                recent_placements
                    .iter()
                    .find(|p| p.project_id.as_deref() == Some(project_id))
            })
            .cloned();

        let completion_summary = item.outcome_summary().map(str::to_owned);
        Ok(WorkItemDetailDto {
            project_id: project.id.to_string(),
            project_name: project.name,
            work_item_id: item.id.to_string(),
            permanent_uri: format!("anvil://work/{}/{}", project.id, item.id),
            title: item.title,
            prompt: item.prompt,
            status: item.status.as_str().to_string(),
            priority: item.priority,
            origin: item.origin,
            original_request,
            creation_reason: item.creation_reason,
            source_messages,
            dependencies,
            assigned_agent: item.agent_name,
            required_harness: item.required_harness,
            required_model: item.required_model,
            assigned_machine,
            assigned_thread_id: item.assigned_thread_id,
            progress_note: item.progress_note,
            completion_summary,
            files_modified: item.files_modified,
            steering_history,
            lifecycle_history,
            execution_spans,
            verification_evidence,
            checkpoints,
            review_status: item.review_status.as_str().to_string(),
            delivery_kind: item.delivery_kind.as_str().to_string(),
            has_implementation_evidence,
            reopen_count: item.reopen_count,
            last_reopen_reason: item.last_reopen_reason,
            placement_decision,
            created_at: item.created_at,
            updated_at: item.updated_at,
        })
    }

    pub async fn list_all_work_items_json(
        &self,
        project_id: Option<&str>,
    ) -> Result<serde_json::Value> {
        self.list_work_items_filtered_json(project_id, None).await
    }

    pub(crate) async fn list_work_items_filtered_json(
        &self,
        project_id: Option<&str>,
        work_item_id: Option<&str>,
    ) -> Result<serde_json::Value> {
        let projects = match project_id {
            Some(pid) => self
                .registry()
                .get_project(&ProjectId::new(pid))
                .await
                .map_err(|e| RuntimeError::Storage(e.to_string()))?
                .into_iter()
                .collect::<Vec<_>>(),
            None => self
                .registry()
                .list_projects()
                .await
                .map_err(|e| RuntimeError::Storage(e.to_string()))?,
        };
        let mut rows = Vec::new();
        for p in projects {
            let items = if let Some(id) = work_item_id {
                self.registry()
                    .get_work_item(&p.id, &WorkItemId::new(id))
                    .await
                    .map(|item| item.into_iter().collect())
            } else {
                self.registry().list_work_items(&p.id).await
            }
            .map_err(|e| RuntimeError::Storage(e.to_string()))?;
            for wi in items {
                rows.push(json!({
                    "project_id": p.id.as_str(),
                    "project_name": p.name,
                    "work_item_id": wi.id.as_str(),
                    "permanent_uri": format!("anvil://work/{}/{}", p.id, wi.id),
                    "title": wi.title,
                    "status": wi.status.as_str(),
                    "priority": wi.priority,
                    "agent_name": wi.agent_name,
                    "assigned_machine": wi.assigned_machine,
                    "review_status": wi.review_status.as_str(),
                    "evidence_count": wi.verification_evidence.len(),
                    "files_modified_count": wi.files_modified.len(),
                    "dependencies_count": wi.depends_on.len(),
                    "reopen_count": wi.reopen_count,
                    "completion_summary": wi.outcome_summary(),
                    "progress_note": wi.progress_note,
                    "created_at": wi.created_at,
                    "updated_at": wi.updated_at,
                }));
            }
        }
        Ok(json!({ "items": rows }))
    }

    pub async fn record_work_evidence(
        &self,
        project_id: &str,
        work_item_id: &str,
        evidence: WorkVerificationEvidenceDto,
    ) -> Result<WorkItemDetailDto> {
        let pid = ProjectId::new(project_id);
        let wid = WorkItemId::new(work_item_id);
        let mapped = map_dto_to_evidence(evidence);
        let saved = self
            .registry()
            .record_verification_evidence_with_broadcast(&pid, &wid, mapped.clone(), false)
            .await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?;
        // Cross-Node #3: Persist durable WorkEvidenceRecorded event synchronously BEFORE returning
        // so an immediate leadership failover never loses freshly attached evidence.
        if self.leadership().is_writable_leader() {
            let _ = self.emit_event(DaemonEvent::WorkEvidenceRecorded {
                project_id: pid.to_string(),
                work_item_id: wid.to_string(),
                evidence_json: serde_json::to_value(&mapped).unwrap_or_else(|_| json!({})),
                work_item_json: serde_json::to_value(&saved).ok(),
            });
        }
        self.get_work_item_detail(project_id, work_item_id).await
    }

    /// Release only positively idle owners. Resume/reopen must not stop a running sibling
    /// or treat a transport error as evidence that its lease is stale.
    async fn release_idle_leases(
        &self,
        pid: &ProjectId,
        harness_filter: Option<HarnessKind>,
        work_item_filter: Option<&WorkItemId>,
        reason: &str,
    ) -> Result<usize> {
        let leases = self.registry().list_active_leases(pid).await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?;
        let mut released = 0;
        for lease in leases {
            if harness_filter.is_some_and(|h| h != lease.harness_kind)
                || work_item_filter.is_some_and(|id| !lease.claimed_work_ids.contains(id))
            {
                continue;
            }
            if lease.state.is_fenced() {
                if work_item_filter.is_some() {
                    return Err(RuntimeError::Conflict(format!(
                        "lease '{}' requires confirmed shutdown before reopen",
                        lease.lease_id
                    )));
                }
                let stop = self
                    .workers()
                    .shutdown_for_project_confirmed(pid, &lease.worker_id, lease.harness_kind)
                    .await;
                if !stop.confirmed {
                    return Err(RuntimeError::Conflict(format!(
                        "lease '{}' still fenced: {}",
                        lease.lease_id,
                        stop.error.unwrap_or_default()
                    )));
                }
            } else {
                let adapter = self
                    .workers()
                    .adapter_for(&lease.worker_id, lease.harness_kind)
                    .await
                    .map_err(|e| RuntimeError::Conflict(e.to_string()))?;
                if adapter
                    .thread_snapshot(pid)
                    .await
                    .map_err(|e| RuntimeError::Conflict(e.to_string()))?
                    .is_some_and(|s| s.is_busy)
                {
                    return Err(RuntimeError::Conflict(format!(
                        "worker for lease '{}' is still busy",
                        lease.lease_id
                    )));
                }
            }
            self.registry()
                .release_interrupted_lease(lease, reason)
                .await
                .map_err(|e| RuntimeError::Storage(e.to_string()))?;
            released += 1;
        }
        Ok(released)
    }

    pub(crate) async fn abort_intervention_target(
        &self, pid: &ProjectId, worker: &WorkerId, harness: HarnessKind, reason: &str,
    ) -> Result<usize> {
        let leases = self.registry().list_active_leases(pid).await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?;
        let stop = self.workers().abort_confirmed(pid, worker, harness).await;
        let mut released = 0;
        for mut lease in leases {
            if lease.harness_kind != harness || !self.workers().is_same_worker(worker, &lease.worker_id).await {
                continue;
            }
            lease.updated_at = Utc::now();
            lease.note = Some(reason.to_string());
            if stop.confirmed {
                self.registry()
                    .release_interrupted_lease(lease, reason)
                    .await
                    .map_err(|e| RuntimeError::Storage(e.to_string()))?;
                released += 1;
            } else {
                lease.state = LeaseState::Fenced;
                self.registry().upsert_lease(lease).await
                    .map_err(|e| RuntimeError::Storage(e.to_string()))?;
            }
        }
        if !stop.confirmed {
            return Err(RuntimeError::Conflict(format!(
                "unconfirmed termination of {harness}@{worker}: {}", stop.error.unwrap_or_default()
            )));
        }
        if released == 0 {
            self.registry()
                .clear_interrupted_slot(pid, worker, harness, reason)
                .await
                .map_err(|e| RuntimeError::Storage(e.to_string()))?;
            self.finish_builder_span(
                pid.as_str(),
                harness.as_str(),
                "",
                None,
                "aborted",
                String::new(),
                Some(reason.to_owned()),
            );
        }
        Ok(released)
    }

    pub async fn reopen_work_item(
        &self,
        project_id: &str,
        work_item_id: &str,
        reason: String,
    ) -> Result<WorkItemDetailDto> {
        let pid = ProjectId::new(project_id);
        let wid = WorkItemId::new(work_item_id);
        if reason.trim().is_empty() || !self.registry().get_work_item(&pid, &wid).await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?
            .is_some_and(|item| item.status.is_terminal())
        {
            return Err(RuntimeError::InvalidArgument("reopen requires a terminal work item and reason".into()));
        }
        self.release_idle_leases(
            &pid, None, Some(&wid), &format!("Released stale lease for reopened work item {work_item_id}"),
        ).await?;
        let reopened = self.registry().reopen(&pid, &wid, reason.clone(), "operator").await
            .map_err(|e| RuntimeError::InvalidArgument(e.to_string()))?;
        // Persist durable WorkItemChanged synchronously BEFORE returning (matches evidence/review durability).
        if self.leadership().is_writable_leader() {
            let stack_revision = self
                .registry()
                .get_project(&pid)
                .await
                .ok()
                .flatten()
                .map(|p| p.stack_revision)
                .unwrap_or(0);
            let _ = self.emit_event(DaemonEvent::WorkItemChanged {
                project_id: pid.to_string(),
                work_item_id: reopened.id.to_string(),
                title: reopened.title.clone(),
                status: reopened.status.as_str().to_string(),
                priority: reopened.priority,
                summary: reopened
                    .result_summary
                    .clone()
                    .unwrap_or_else(|| format!("Reopened: {reason}")),
                stack_revision,
                prompt: Some(reopened.prompt.clone()),
                agent_name: reopened.agent_name.clone(),
                origin: reopened.origin.clone(),
                work_item_json: serde_json::to_value(&reopened).ok(),
            });
        }
        let _ = self.floor_tx().send(ProjectFloorTrigger::OutsideStackChanged {
            project_id: pid,
            reason: format!("reopened {work_item_id}: {reason}"),
        });
        self.get_work_item_detail(project_id, work_item_id).await
    }

    pub async fn acknowledge_work_review(
        &self,
        project_id: &str,
        work_item_id: &str,
        accepted: bool,
        note: Option<String>,
    ) -> Result<WorkItemDetailDto> {
        if !accepted {
            let reason = note
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "Completion evidence did not satisfy original request".to_string());
            return self.reopen_work_item(project_id, work_item_id, reason).await;
        }
        self.approve_work_review_if(project_id, work_item_id, note, || true)
            .await
    }

    pub(crate) async fn approve_work_review_if(
        &self,
        project_id: &str,
        work_item_id: &str,
        note: Option<String>,
        admitted: impl Fn() -> bool + Send + Sync,
    ) -> Result<WorkItemDetailDto> {
        let pid = ProjectId::new(project_id);
        let wid = WorkItemId::new(work_item_id);
        let saved = self
            .registry()
            .set_work_review_status_if(
                &pid,
                &wid,
                WorkReviewStatus::Approved,
                note.clone(),
                "operator",
                false,
                &admitted,
            )
            .await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?;
        // Cross-Node #6: Persist durable WorkReviewChanged event synchronously BEFORE returning.
        if admitted() && self.leadership().is_writable_leader() {
            let _ = self.emit_event(DaemonEvent::WorkReviewChanged {
                project_id: pid.to_string(),
                work_item_id: wid.to_string(),
                review_status: WorkReviewStatus::Approved.as_str().to_string(),
                note,
                work_item_json: serde_json::to_value(&saved).ok(),
            });
        }
        self.get_work_item_detail(project_id, work_item_id).await
    }

    pub async fn update_work_item_scope(
        &self,
        project_id: &str,
        work_item_id: &str,
        title: Option<String>,
        prompt: Option<String>,
        priority: Option<i32>,
        depends_on: Option<Vec<String>>,
    ) -> Result<WorkItemDetailDto> {
        let pid = ProjectId::new(project_id);
        let wid = WorkItemId::new(work_item_id);
        let deps = depends_on.map(|list| list.into_iter().map(WorkItemId::new).collect());
        self.registry()
            .update_work_scope(&pid, &wid, title, prompt, priority, deps, "operator")
            .await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?;
        self.get_work_item_detail(project_id, work_item_id).await
    }

    // ========================================================================
    // ANV-19 / Cross-Node #1 — Agent Execution Checkpoints & Recovery
    // ========================================================================

    pub(crate) fn is_local_worker_id(&self, worker_id: &str) -> bool {
        let w = worker_id.trim();
        w.is_empty()
            || w.eq_ignore_ascii_case("local")
            || w.eq_ignore_ascii_case(self.identity().node_id.as_str())
            || w.eq_ignore_ascii_case(&self.identity().label)
    }

    fn resolve_owner_workspace_path(
        &self,
        project: &anvil_projects::Project,
        worker_id: &str,
        active_leases: &[anvil_projects::StackLease],
    ) -> Option<String> {
        let matches_worker = |candidate: &str| -> bool {
            let c = candidate.trim();
            if c.eq_ignore_ascii_case(worker_id) {
                return true;
            }
            self.is_local_worker_id(worker_id) && self.is_local_worker_id(c)
        };

        // 1. Prefer an active lease's linked worktree path owned by this exact worker.
        if let Some(wt_path) = active_leases
            .iter()
            .filter(|l| matches_worker(l.worker_id.as_str()))
            .find_map(|l| l.worktree_path.as_deref())
            .map(str::trim)
            .filter(|p| !p.is_empty())
        {
            return Some(wt_path.to_string());
        }

        // 2. Prefer an explicit replica entry belonging to this exact worker.
        if let Some(rep) = project
            .properties
            .workspace_replicas
            .iter()
            .find(|r| matches_worker(r.worker_id.as_str()))
            && !rep.path.trim().is_empty()
        {
            return Some(rep.path.clone());
        }

        // 3. Fall back to primary git_repo ONLY if its worker_id matches the checkpoint owner.
        if let Some(binding) = project.properties.git_repo.as_acquired()
            && matches_worker(binding.worker_id.as_str())
            && !binding.path.trim().is_empty()
        {
            return Some(binding.path.clone());
        }

        None
    }

    pub async fn capture_execution_checkpoint(
        &self,
        project_id: &str,
        thread_id: Option<&str>,
        reason: &str,
    ) -> Result<ExecutionCheckpointDto> {
        #[cfg(test)]
        if let Some(err_msg) = self.test_fail_checkpoint_capture_reason() {
            return Err(RuntimeError::Storage(err_msg));
        }

        let pid = ProjectId::new(project_id);
        let project = self
            .registry()
            .get_project(&pid)
            .await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?
            .ok_or_else(|| RuntimeError::NotFound(format!("project '{project_id}' not found")))?;
        let stack = self
            .registry()
            .project_stack(&pid)
            .await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?;
        let threads = self.registry().list_threads(&pid).await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?;
        let active_leases = self.registry().list_active_leases(&pid).await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?;
        let chosen_thread = match thread_id.filter(|tid| !tid.trim().is_empty()) {
            Some(tid) => threads.iter().find(|t| t.thread_id == tid),
            None => threads.iter().find(|t| t.status == ThreadStatus::Busy).or_else(|| threads.first()),
        };

        // C1: Match the originating StackLease strictly to the target thread/builder so
        // checkpoint capture never conflates sibling builders' work items or drops lease scope.
        let target_tid = thread_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                chosen_thread
                    .map(|t| t.thread_id.as_str())
                    .filter(|s| !s.is_empty())
            });
        let mut chosen_lease: Option<anvil_projects::StackLease> = target_tid.and_then(|tid| {
            active_leases
                .iter()
                .find(|l| !l.thread_id.is_empty() && l.thread_id == tid)
                .cloned()
        });
        if chosen_lease.is_none()
            && let Some(t) = chosen_thread
        {
            for lease in &active_leases {
                if lease.harness_kind == t.harness_kind
                    && self
                        .workers()
                        .is_same_worker(&lease.worker_id, &t.worker_id)
                        .await
                {
                    chosen_lease = Some(lease.clone());
                    break;
                }
            }
        }
        if chosen_lease.is_none() && target_tid.is_none() && active_leases.len() == 1 {
            chosen_lease = active_leases.first().cloned();
        }
        if chosen_lease.is_none()
            && let Some(tid) = target_tid
        {
            let recent_leases = self.registry().list_leases(&pid, 24).await.unwrap_or_default();
            chosen_lease = recent_leases
                .into_iter()
                .find(|l| !l.thread_id.is_empty() && l.thread_id == tid);
        }

        let raw_worker_id = chosen_thread
            .map(|t| t.worker_id.to_string())
            .or_else(|| chosen_lease.as_ref().map(|l| l.worker_id.to_string()))
            .or_else(|| {
                project
                    .properties
                    .git_repo
                    .as_acquired()
                    .map(|b| b.worker_id.to_string())
            })
            .unwrap_or_else(|| self.identity().node_id.to_string());
        let worker_id = if self.is_local_worker_id(&raw_worker_id) {
            self.identity().node_id.to_string()
        } else {
            raw_worker_id
        };
        let harness_kind = chosen_thread
            .map(|t| t.harness_kind.to_string())
            .or_else(|| chosen_lease.as_ref().map(|l| l.harness_kind.to_string()))
            .unwrap_or_else(|| project.properties.preferred_harness.to_string());
        let model = chosen_thread
            .map(|t| t.model.clone())
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| project.properties.preferred_model.clone());

        let work_item_ids: Vec<String> = if let Some(ref lease) = chosen_lease {
            lease.claimed_work_ids.iter().map(|w| w.to_string()).collect()
        } else {
            stack
                .active_items
                .iter()
                .map(|w| w.id.to_string())
                .chain(stack.queued.iter().take(2).map(|w| w.id.to_string()))
                .collect()
        };
        let scoped_active_items: Vec<&anvil_projects::WorkItem> = if let Some(ref lease) = chosen_lease
            && !lease.claimed_work_ids.is_empty()
        {
            stack
                .active_items
                .iter()
                .filter(|w| lease.claimed_work_ids.iter().any(|cid| cid == &w.id))
                .collect()
        } else {
            stack.active_items.iter().collect()
        };
        let scoped_queued_items: Vec<&anvil_projects::WorkItem> = if let Some(ref lease) = chosen_lease
            && !lease.claimed_work_ids.is_empty()
        {
            stack
                .queued
                .iter()
                .filter(|w| lease.claimed_work_ids.iter().any(|cid| cid == &w.id))
                .collect()
        } else {
            stack.queued.iter().take(4).collect()
        };
        let objective = scoped_active_items
            .first()
            .or_else(|| scoped_queued_items.first())
            .map(|w| format!("{}: {} — {}", w.id, w.title, truncate_preview(&w.prompt, 240)))
            .unwrap_or_else(|| format!("Continue work on project {}", project.name));
        let progress_summary = chosen_thread
            .map(|t| truncate_preview(&t.rolling_summary, 400))
            .filter(|s| !s.is_empty())
            .or_else(|| {
                scoped_active_items
                    .first()
                    .and_then(|w| w.progress_note.clone())
            })
            .unwrap_or_else(|| "Checkpoint captured from current project stack state".to_string());

        let (harness_events, _) = self
            .registry()
            .list_recent_harness_events(&pid, 48)
            .await
            .unwrap_or_default();
        // ANV-19: Match ALL 4 real worker adapters' tool-completion event types
        // (Pi: `tool_execution_end`, Codex: `item/completed`, Claude: `user.tool_result`,
        // Agy: `step.tool.done`, plus generic `tool_finished`).
        let mut completed_actions: Vec<String> = harness_events
            .iter()
            .filter(|e| {
                matches!(
                    e.event_type.as_str(),
                    "tool_finished"
                        | "tool_execution_end"
                        | "item/completed"
                        | "user.tool_result"
                        | "step.tool.done"
                )
            })
            .map(|e| truncate_preview(&e.summary, 140))
            .filter(|s| !s.is_empty())
            .take(12)
            .collect();
        // Fallback: also incorporate finished tool calls from the active/recent builder span!
        if completed_actions.is_empty() {
            let bkey = format!("builder:{project_id}:{harness_kind}");
            let span_opt = self.find_in_flight_span_for_building(&bkey).or_else(|| {
                self.store()
                    .list_execution_spans_for_building(&bkey, 1)
                    .ok()
                    .and_then(|v| v.into_iter().next())
            });
            if let Some(span) = span_opt {
                for tc in span
                    .tool_calls
                    .iter()
                    .filter(|t| t.finished_at.is_some() && !t.is_error)
                    .take(12)
                {
                    let desc = if tc.output_summary.trim().is_empty() {
                        format!("{}: {}", tc.tool_name, truncate_preview(&tc.input_summary, 90))
                    } else {
                        format!("{}: {}", tc.tool_name, truncate_preview(&tc.output_summary, 90))
                    };
                    completed_actions.push(desc);
                }
            }
        }

        let mut outstanding_actions: Vec<String> = scoped_active_items
            .iter()
            .map(|w| format!("Complete active {}: {}", w.id, w.title))
            .collect();
        for q in scoped_queued_items.iter().take(4) {
            outstanding_actions.push(format!("Queued {}: {}", q.id, q.title));
        }

        let checkpoint_id = format!("cp-{}-{}", project_id, &Uuid::new_v4().simple().to_string()[..8]);
        let workspace_path = chosen_lease
            .as_ref()
            .and_then(|l| l.worktree_path.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| self.resolve_owner_workspace_path(&project, &worker_id, &active_leases));
        let mut git_head = None;
        let mut git_checkpoint_ref = None;
        let mut dirty_files = Vec::new();
        let mut workspace_fingerprint = String::new();
        let mut workspace_available = true;
        let mut workspace_unavailable_reason: Option<String> = None;

        if let Some(ref ws_path) = workspace_path {
            if self.is_local_worker_id(&worker_id) {
                match capture_local_workspace_checkpoint(ws_path, &checkpoint_id).await {
                    Ok(snap)
                        if snap.exists
                            && snap.is_git_repo
                            && !snap.fingerprint.trim().is_empty() =>
                    {
                        git_head = snap.git_head;
                        git_checkpoint_ref = snap.git_checkpoint_ref;
                        dirty_files = snap.dirty_files;
                        workspace_fingerprint = snap.fingerprint;
                    }
                    Ok(snap) => {
                        workspace_available = false;
                        workspace_unavailable_reason = Some(if !snap.exists {
                            format!(
                                "workspace `{ws_path}` does not exist on owning node `{worker_id}`"
                            )
                        } else if !snap.is_git_repo {
                            format!(
                                "workspace `{ws_path}` on owning node `{worker_id}` is not a git repository"
                            )
                        } else {
                            format!(
                                "workspace `{ws_path}` on owning node `{worker_id}` produced an empty checkpoint integrity fingerprint"
                            )
                        });
                    }
                    Err(e) => {
                        workspace_available = false;
                        workspace_unavailable_reason = Some(format!(
                            "failed to capture checkpoint on owning node `{worker_id}`: {e}"
                        ));
                    }
                }
            } else if let Some(peer_ops) = self.peer_ops() {
                // Cross-Node #1: ALWAYS execute checkpoint capture on the remote node that owns the workspace!
                match peer_ops
                    .capture_peer_workspace_checkpoint(&worker_id, project_id, ws_path, &checkpoint_id)
                    .await
                {
                    Ok(resp)
                        if resp.ok
                            && resp.exists
                            && resp.is_git_repo
                            && !resp.fingerprint.trim().is_empty() =>
                    {
                        git_head = resp.git_head;
                        git_checkpoint_ref = resp.git_checkpoint_ref;
                        dirty_files = resp.dirty_files;
                        workspace_fingerprint = resp.fingerprint;
                    }
                    Ok(resp) => {
                        workspace_available = false;
                        workspace_unavailable_reason = Some(resp.error.unwrap_or_else(|| {
                            if !resp.exists {
                                format!(
                                    "workspace `{ws_path}` does not exist on owning peer `{worker_id}`"
                                )
                            } else if !resp.is_git_repo {
                                format!(
                                    "workspace `{ws_path}` on owning peer `{worker_id}` is not a git repository"
                                )
                            } else {
                                format!(
                                    "workspace `{ws_path}` on owning peer `{worker_id}` produced an empty checkpoint integrity fingerprint"
                                )
                            }
                        }));
                    }
                    Err(e) => {
                        workspace_available = false;
                        workspace_unavailable_reason = Some(format!(
                            "owning peer `{worker_id}` unreachable for checkpoint capture: {e}"
                        ));
                    }
                }
            } else {
                workspace_available = false;
                workspace_unavailable_reason = Some(format!(
                    "owning peer `{worker_id}` cannot be reached (peer mesh transport unavailable)"
                ));
            }
        } else if project.properties.git_repo.is_acquired() {
            workspace_available = false;
            workspace_unavailable_reason = Some(format!(
                "no workspace path bound on owning worker `{worker_id}`"
            ));
        }

        let cp = ExecutionCheckpointDto {
            checkpoint_id: checkpoint_id.clone(),
            project_id: project_id.to_string(),
            work_item_ids,
            worker_id,
            harness_kind,
            model,
            thread_id: chosen_thread
                .map(|t| t.thread_id.clone())
                .or_else(|| {
                    chosen_lease
                        .as_ref()
                        .map(|l| l.thread_id.clone())
                        .filter(|s| !s.is_empty())
                }),
            session_ref: chosen_thread.map(|t| t.session_ref.clone()),
            objective,
            progress_summary,
            completed_actions,
            outstanding_actions,
            workspace_path,
            git_head,
            git_checkpoint_ref,
            dirty_files,
            workspace_fingerprint,
            workspace_available,
            workspace_unavailable_reason,
            trigger_reason: reason.to_string(),
            status: "active".to_string(),
            resumed_by_harness: None,
            resumed_by_worker_id: None,
            lease_id: chosen_lease.as_ref().map(|l| l.lease_id.clone()),
            lease_access: chosen_lease
                .as_ref()
                .map(|l| l.access.as_str().to_string()),
            lease_owned_paths: chosen_lease
                .as_ref()
                .map(|l| l.owned_paths.clone())
                .unwrap_or_default(),
            lease_role: chosen_lease.as_ref().and_then(|l| l.role.clone()),
            lease_context_policy: chosen_lease
                .as_ref()
                .map(|l| l.context_policy.as_str().to_string()),
            lease_skills: chosen_lease
                .as_ref()
                .map(|l| l.skills.clone())
                .unwrap_or_default(),
            lease_worktree_path: chosen_lease.as_ref().and_then(|l| l.worktree_path.clone()),
            resumed_lease_id: None,
            resumed_thread_id: None,
            last_recovery_error: None,
            leader_term: Some(self.leadership().current_term()),
            stack_revision: chosen_lease
                .as_ref()
                .map(|l| l.stack_revision)
                .or(Some(project.stack_revision)),
            created_at: Utc::now(),
        };

        self.store().upsert_execution_checkpoint(&cp)?;
        if self.leadership().is_writable_leader() {
            let _ = self.emit_event(DaemonEvent::ExecutionCheckpointUpdated {
                checkpoint: cp.clone(),
            });
        }
        Ok(cp)
    }

    /// Validate a persisted [`ExecutionCheckpointDto`]'s structural integrity, workspace
    /// availability/git-ref integrity, and match against expected project, lease, and consensus
    /// term BEFORE interrupting workers, restoring, or advancing state (`wi-68` / H3).
    pub async fn validate_execution_checkpoint(
        &self,
        cp: &ExecutionCheckpointDto,
        expected_project_id: Option<&str>,
        expected_lease_id: Option<&str>,
        expected_term: Option<u64>,
        require_workspace_available: bool,
    ) -> Result<()> {
        if cp.checkpoint_id.trim().is_empty() {
            return Err(RuntimeError::Conflict(
                "invalid checkpoint: checkpoint_id is empty".to_string(),
            ));
        }
        if cp.project_id.trim().is_empty() || cp.worker_id.trim().is_empty() {
            return Err(RuntimeError::Conflict(format!(
                "invalid checkpoint '{}': missing project_id or worker_id",
                cp.checkpoint_id
            )));
        }
        let parsed_harness = HarnessKind::parse_loose(&cp.harness_kind).ok_or_else(|| {
            RuntimeError::Conflict(format!(
                "invalid checkpoint '{}': unsupported harness '{}'",
                cp.checkpoint_id, cp.harness_kind
            ))
        })?;
        if !matches!(cp.status.as_str(), "active" | "recovery_failed") {
            return Err(RuntimeError::Conflict(format!(
                "stale or invalid checkpoint '{}': status '{}' cannot be applied or resumed",
                cp.checkpoint_id, cp.status
            )));
        }

        if let Some(exp_pid) = expected_project_id
            && cp.project_id != exp_pid
        {
            return Err(RuntimeError::Conflict(format!(
                "checkpoint '{}' project mismatch: expected '{}', found '{}'",
                cp.checkpoint_id, exp_pid, cp.project_id
            )));
        }

        let pid = ProjectId::new(&cp.project_id);
        let project = self
            .registry()
            .get_project(&pid)
            .await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?
            .ok_or_else(|| {
                RuntimeError::NotFound(format!("project '{}' not found", cp.project_id))
            })?;

        // Term validation: reject zero/future terms and any mismatch against an explicitly expected term.
        let current_term = self.leadership().current_term();
        if let Some(cp_term) = cp.leader_term {
            if cp_term == 0 {
                return Err(RuntimeError::Conflict(format!(
                    "invalid checkpoint '{}': leader_term cannot be 0",
                    cp.checkpoint_id
                )));
            }
            if cp_term > current_term {
                return Err(RuntimeError::Conflict(format!(
                    "stale/split-brain checkpoint '{}': leader_term {} exceeds local consensus term {}",
                    cp.checkpoint_id, cp_term, current_term
                )));
            }
        }
        if let Some(exp_term) = expected_term
            && cp.leader_term != Some(exp_term)
        {
            return Err(RuntimeError::Conflict(format!(
                "checkpoint '{}' term mismatch: expected term {}, found {:?}",
                cp.checkpoint_id, exp_term, cp.leader_term
            )));
        }

        // Lease validation: ensure checkpoint matches expected lease, belongs to the same project
        // & harness, is not already Settled/Fenced (when resuming), and has not been superseded.
        if let Some(exp_lid) = expected_lease_id
            && cp.lease_id.as_deref() != Some(exp_lid)
        {
            return Err(RuntimeError::Conflict(format!(
                "checkpoint '{}' lease mismatch: expected '{}', found {:?}",
                cp.checkpoint_id, exp_lid, cp.lease_id
            )));
        }
        if let Some(ref lid) = cp.lease_id {
            let leases = self
                .registry()
                .list_leases(&pid, 0)
                .await
                .map_err(|e| RuntimeError::Storage(e.to_string()))?;
            let matched = leases.iter().find(|l| l.lease_id == *lid).ok_or_else(|| {
                RuntimeError::Conflict(format!(
                    "invalid checkpoint '{}': originating lease '{}' does not belong to project '{}'",
                    cp.checkpoint_id, lid, cp.project_id
                ))
            })?;
            if matched.harness_kind != parsed_harness {
                return Err(RuntimeError::Conflict(format!(
                    "corrupt checkpoint '{}': lease '{}' harness '{}' disagrees with checkpoint harness '{}'",
                    cp.checkpoint_id, lid, matched.harness_kind, cp.harness_kind
                )));
            }
            if matched.state == LeaseState::Settled {
                return Err(RuntimeError::Conflict(format!(
                    "stale checkpoint '{}': originating lease '{}' is already settled",
                    cp.checkpoint_id, lid
                )));
            }
            if !require_workspace_available && matched.state == LeaseState::Fenced {
                return Err(RuntimeError::Conflict(format!(
                    "cannot resume checkpoint '{}': originating lease '{}' is fenced awaiting confirmed worker termination",
                    cp.checkpoint_id, lid
                )));
            }
            if let Ok(siblings) = self.store().list_execution_checkpoints(Some(&cp.project_id)) {
                let superseded = siblings.iter().any(|other| {
                    other.checkpoint_id != cp.checkpoint_id
                        && other.lease_id.as_deref() == Some(lid.as_str())
                        && other.created_at >= cp.created_at
                        && matches!(other.status.as_str(), "resumed" | "superseded")
                });
                if superseded {
                    return Err(RuntimeError::Conflict(format!(
                        "stale checkpoint '{}': a newer checkpoint for lease '{}' has already been resumed or superseded",
                        cp.checkpoint_id, lid
                    )));
                }
            }
        }

        // Workspace integrity & availability validation.
        if require_workspace_available && !cp.workspace_available {
            return Err(RuntimeError::Conflict(format!(
                "unusable checkpoint '{}': workspace unavailable ({})",
                cp.checkpoint_id,
                cp.workspace_unavailable_reason
                    .as_deref()
                    .unwrap_or("workspace_available=false")
            )));
        }
        if let Some(ref ws_path) = cp.workspace_path {
            if require_workspace_available && cp.git_checkpoint_ref.is_none() {
                return Err(RuntimeError::Conflict(format!(
                    "checkpoint '{}' lacks a recoverable git snapshot", cp.checkpoint_id
                )));
            }
            if cp.workspace_available && cp.workspace_fingerprint.trim().is_empty() {
                return Err(RuntimeError::Conflict(format!(
                    "partial/corrupt checkpoint '{}': workspace_available=true but workspace_fingerprint is empty",
                    cp.checkpoint_id
                )));
            }
            if let Some(ref git_ref) = cp.git_checkpoint_ref {
                if !git_ref.starts_with("refs/anvil/checkpoints/") {
                    return Err(RuntimeError::Conflict(format!(
                        "corrupt checkpoint '{}': unexpected git_checkpoint_ref '{}'",
                        cp.checkpoint_id, git_ref
                    )));
                }
                if cp.workspace_available {
                    let valid = if self.is_local_worker_id(&cp.worker_id) {
                        anvil_workers::verify_local_checkpoint_ref(ws_path, git_ref)
                            .await
                            .unwrap_or(false)
                    } else if let Some(peer) = self.peer_ops() {
                        peer.peer_checkpoint_refs(
                            &cp.worker_id,
                            &cp.project_id,
                            ws_path,
                            anvil_workers::workspace::CheckpointRefs::Verify(git_ref.clone()),
                        )
                        .await
                        .map_err(RuntimeError::Conflict)?
                    } else {
                        false
                    };
                    if !valid {
                        return Err(RuntimeError::Conflict(format!(
                            "corrupt/partial checkpoint '{}': git checkpoint ref '{}' missing or invalid in '{}'",
                            cp.checkpoint_id, git_ref, ws_path
                        )));
                    }
                }
            }
        } else if require_workspace_available && project.properties.git_repo.is_acquired() {
            return Err(RuntimeError::Conflict(format!(
                "unusable checkpoint '{}': project '{}' has a bound git repository but checkpoint lacks workspace_path",
                cp.checkpoint_id, cp.project_id
            )));
        }

        Ok(())
    }

    async fn rollback_recovery_launch(
        &self,
        mut lease: anvil_projects::StackLease,
        reason: &str,
    ) -> Result<()> {
        let stop = self.workers().shutdown_for_project_confirmed(
            &lease.project_id, &lease.worker_id, lease.harness_kind,
        ).await;
        lease.updated_at = Utc::now();
        lease.note = Some(format!("Recovery launch failed: {reason}"));
        if !stop.confirmed {
            lease.state = LeaseState::Fenced;
            self.registry().upsert_lease(lease).await
                .map_err(|e| RuntimeError::Storage(e.to_string()))?;
            return Err(RuntimeError::Conflict(format!(
                "recovery lease fenced after {reason}: {}", stop.error.unwrap_or_default()
            )));
        }
        self.registry().release_terminated_lease(lease).await
            .map_err(|e| RuntimeError::Storage(e.to_string()))
    }

    pub async fn assess_checkpoint_recovery(
        &self,
        checkpoint_id: &str,
    ) -> Result<CheckpointRecoveryAssessmentDto> {
        let cp = self
            .store()
            .get_execution_checkpoint(checkpoint_id)?
            .ok_or_else(|| {
                RuntimeError::NotFound(format!("checkpoint '{checkpoint_id}' not found"))
            })?;

        let mut workspace_available = true;
        let mut workspace_unavailable_reason: Option<String> = None;
        let (current_git_head, current_dirty_files, current_fp) = match cp.workspace_path.as_deref()
        {
            Some(path) if self.is_local_worker_id(&cp.worker_id) => {
                match anvil_workers::compute_workspace_fingerprint_detailed(path).await {
                    Ok((true, true, head, dirty, fp)) => (head, dirty, fp),
                    Ok((exists, _, _, _, _)) => {
                        workspace_available = false;
                        workspace_unavailable_reason = Some(if !exists {
                            format!(
                                "workspace `{path}` does not exist on owning node `{}`",
                                cp.worker_id
                            )
                        } else {
                            format!(
                                "workspace `{path}` on owning node `{}` is not a git repository",
                                cp.worker_id
                            )
                        });
                        (None, Vec::new(), String::new())
                    }
                    Err(e) => {
                        workspace_available = false;
                        workspace_unavailable_reason = Some(format!(
                            "failed to inspect workspace `{path}` on `{}`: {e}",
                            cp.worker_id
                        ));
                        (None, Vec::new(), String::new())
                    }
                }
            }
            Some(path) => {
                // Cross-Node #1: NEVER inspect leader's local filesystem for a remote worker's checkpoint!
                if let Some(peer_ops) = self.peer_ops() {
                    match peer_ops
                        .assess_peer_workspace_fingerprint(&cp.worker_id, &cp.project_id, path)
                        .await
                    {
                        Ok(resp) if resp.ok && resp.exists && resp.is_git_repo => {
                            (resp.git_head, resp.dirty_files, resp.fingerprint)
                        }
                        Ok(resp) => {
                            workspace_available = false;
                            workspace_unavailable_reason = Some(resp.error.unwrap_or_else(|| {
                                if !resp.exists {
                                    format!(
                                        "workspace `{path}` does not exist on owning peer `{}`",
                                        cp.worker_id
                                    )
                                } else {
                                    format!(
                                        "workspace `{path}` on owning peer `{}` is not a git repository",
                                        cp.worker_id
                                    )
                                }
                            }));
                            (None, Vec::new(), String::new())
                        }
                        Err(e) => {
                            workspace_available = false;
                            workspace_unavailable_reason = Some(format!(
                                "owning peer `{}` unreachable for recovery assessment: {e}",
                                cp.worker_id
                            ));
                            (None, Vec::new(), String::new())
                        }
                    }
                } else {
                    workspace_available = false;
                    workspace_unavailable_reason = Some(format!(
                        "owning peer `{}` cannot be reached (peer mesh transport unavailable)",
                        cp.worker_id
                    ));
                    (None, Vec::new(), String::new())
                }
            }
            None => {
                if !cp.workspace_available {
                    workspace_available = false;
                    workspace_unavailable_reason = cp.workspace_unavailable_reason.clone();
                }
                (None, Vec::new(), String::new())
            }
        };

        let workspace_drifted = workspace_available
            && cp.workspace_available
            && !cp.workspace_fingerprint.is_empty()
            && !current_fp.is_empty()
            && current_fp != cp.workspace_fingerprint;

        let pid = ProjectId::new(&cp.project_id);
        let items = self.registry().list_work_items(&pid).await.unwrap_or_default();

        let mut already_succeeded = cp.completed_actions.clone();
        let mut still_outstanding = Vec::new();

        for action in &cp.outstanding_actions {
            // Check if a referenced work item already completed since the checkpoint
            // using exact token boundaries so `wi-1` never falsely matches `wi-10`.
            let already_done = items.iter().any(|w| {
                w.status == WorkItemStatus::Completed
                    && contains_exact_id_token(action, w.id.as_str())
            });
            if already_done {
                already_succeeded.push(format!("{action} (verified completed on stack)"));
            } else {
                still_outstanding.push(action.clone());
            }
        }

        // Detect BOTH uncommitted edits AND commits made since the checkpoint so actions that
        // already succeeded before a crash/disconnect are never needlessly duplicated!
        if workspace_available {
            if let (Some(old_head), Some(cur_head)) =
                (cp.git_head.as_deref(), current_git_head.as_deref())
                && old_head != cur_head
            {
                if let Some(path) = cp.workspace_path.as_deref()
                    && self.is_local_worker_id(&cp.worker_id)
                {
                    let (commits, committed_files) =
                        anvil_workers::inspect_committed_changes_since(path, old_head).await;
                    for c in commits.into_iter().take(6) {
                        already_succeeded.push(format!("Commit already landed since checkpoint: {c}"));
                    }
                    for f in committed_files.into_iter().take(12) {
                        already_succeeded
                            .push(format!("File already committed since checkpoint: {f}"));
                    }
                } else {
                    already_succeeded.push(format!(
                        "HEAD advanced on `{}` since checkpoint: {} -> {}",
                        cp.worker_id,
                        old_head.chars().take(8).collect::<String>(),
                        cur_head.chars().take(8).collect::<String>()
                    ));
                }
            }
            for f in &current_dirty_files {
                if !cp.dirty_files.contains(f) {
                    already_succeeded.push(format!("File change already present on disk: {f}"));
                }
            }
        }

        let availability_note = if workspace_available {
            format!(
                "HEAD=`{}`, checkpoint_ref=`{}`, dirty_files=[{}], drifted={}",
                current_git_head.as_deref().unwrap_or("unknown"),
                cp.git_checkpoint_ref.as_deref().unwrap_or("none"),
                current_dirty_files.join(", "),
                workspace_drifted
            )
        } else {
            format!(
                "UNAVAILABLE ({})",
                workspace_unavailable_reason
                    .as_deref()
                    .unwrap_or("workspace owner unreachable")
            )
        };

        let recommended_resume_prompt = format!(
            "## Resuming From Checkpoint `{}`\n\
             **Objective:** {}\n\
             **Previous Progress:** {}\n\
             **Workspace State (owner=`{}`):** {}\n\
             **Already Succeeded (verify on disk & DO NOT duplicate):**\n{}\n\
             **Outstanding Actions to Finish:**\n{}\n\
             Verify the current workspace first, keep already-completed work intact, and finish the remaining actions cleanly.",
            cp.checkpoint_id,
            cp.objective,
            cp.progress_summary,
            cp.worker_id,
            availability_note,
            if already_succeeded.is_empty() {
                "- (none recorded)".to_string()
            } else {
                already_succeeded
                    .iter()
                    .map(|a| format!("- {a}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            },
            if still_outstanding.is_empty() {
                "- Verify completion and summarize results".to_string()
            } else {
                still_outstanding
                    .iter()
                    .map(|a| format!("- {a}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            }
        );

        Ok(CheckpointRecoveryAssessmentDto {
            checkpoint_id: cp.checkpoint_id,
            workspace_available,
            workspace_unavailable_reason,
            workspace_drifted,
            current_git_head,
            current_dirty_files,
            already_succeeded_actions: already_succeeded,
            still_outstanding_actions: still_outstanding,
            recommended_resume_prompt,
            assessed_at: Utc::now(),
        })
    }

    pub async fn resume_from_checkpoint(
        &self,
        checkpoint_id: &str,
        target_worker_id: Option<&str>,
        target_harness: Option<&str>,
        target_model: Option<&str>,
        extra_instructions: Option<&str>,
    ) -> Result<CheckpointResumeResultDto> {
        // H1: Reject checkpoint recovery BEFORE any side effects while Global Pause All is active.
        if self.is_globally_paused() {
            return Err(RuntimeError::Conflict(
                "cannot resume checkpoint while daemon Global Pause All is active; run Resume All first"
                    .to_string(),
            ));
        }
        // M2: Reject checkpoint recovery BEFORE any side effects while node is draining for update.
        if self.workers().is_draining_for_update() {
            return Err(RuntimeError::Conflict(
                "cannot resume checkpoint while node is draining for a daemon self-update; retry after restart"
                    .to_string(),
            ));
        }

        let mut cp = self
            .store()
            .get_execution_checkpoint(checkpoint_id)?
            .ok_or_else(|| {
                RuntimeError::NotFound(format!("checkpoint '{checkpoint_id}' not found"))
            })?;

        // C1: Refuse unsafe silent privilege escalation when a legacy or unleased checkpoint
        // lacks persisted lease access/scope metadata.
        let lease_access = cp
            .lease_access
            .as_deref()
            .and_then(anvil_projects::LeaseAccess::parse_loose)
            .ok_or_else(|| {
                RuntimeError::Conflict(format!(
                    "cannot safely resume checkpoint '{}': checkpoint lacks persisted lease access/scope metadata (legacy or unleased checkpoint); refusing silent ReadWrite escalation — re-dispatch explicitly via the Project Manager or capture a scoped checkpoint",
                    cp.checkpoint_id
                ))
            })?;
        let lease_context_policy = cp
            .lease_context_policy
            .as_deref()
            .and_then(anvil_projects::ContextPolicy::parse_loose);

        // H3: Validate checkpoint integrity, project match, lease match, term, and staleness
        // BEFORE shutting down any worker, releasing any lease, or mutating workspace/project state.
        self.validate_execution_checkpoint(&cp, Some(cp.project_id.as_str()), None, None, false)
            .await?;

        let assessment = self.assess_checkpoint_recovery(checkpoint_id).await?;
        let pid = ProjectId::new(&cp.project_id);
        let mut project = self
            .registry()
            .get_project(&pid)
            .await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?
            .ok_or_else(|| {
                RuntimeError::NotFound(format!("project '{}' not found", cp.project_id))
            })?;

        let orig_harness = HarnessKind::parse_loose(&cp.harness_kind);
        let chosen_harness = target_harness
            .and_then(HarnessKind::parse_loose)
            .or(orig_harness)
            .unwrap_or(project.properties.preferred_harness);
        let chosen_model = target_model
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                if !cp.model.trim().is_empty() && orig_harness == Some(chosen_harness) {
                    cp.model.clone()
                } else if chosen_harness == project.properties.preferred_harness {
                    project.properties.preferred_model.clone()
                } else {
                    chosen_harness.default_model().to_string()
                }
            });
        let chosen_worker = target_worker_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| cp.worker_id.clone());

        // H3: Reject partial/unavailable workspace checkpoints BEFORE any state mutation unless
        // failing over to a distinct worker that holds a verified replica path.
        let same_target_worker = self
            .workers()
            .is_same_worker(&WorkerId::new(&cp.worker_id), &WorkerId::new(&chosen_worker))
            .await;
        if same_target_worker {
            if !cp.workspace_available {
                return Err(RuntimeError::Conflict(format!(
                    "cannot resume checkpoint '{}' on '{}': checkpoint workspace was unavailable ({})",
                    cp.checkpoint_id,
                    chosen_worker,
                    cp.workspace_unavailable_reason
                        .as_deref()
                        .unwrap_or("workspace_available=false")
                )));
            }
            if cp.workspace_path.is_some() && !assessment.workspace_available {
                return Err(RuntimeError::Conflict(format!(
                    "cannot resume checkpoint '{}' on '{}': target workspace is currently unavailable ({})",
                    cp.checkpoint_id,
                    chosen_worker,
                    assessment
                        .workspace_unavailable_reason
                        .as_deref()
                        .unwrap_or("workspace unavailable")
                )));
            }
        } else if (!cp.workspace_available || !assessment.workspace_available)
            && !project
                .properties
                .replica_for_worker(&chosen_worker)
                .is_some_and(|r| !r.path.trim().is_empty())
        {
            return Err(RuntimeError::Conflict(format!(
                "cannot resume checkpoint '{}' onto '{}': source workspace is unavailable and '{}' has no existing replica",
                cp.checkpoint_id, chosen_worker, chosen_worker
            )));
        }

        // C1: Scope shutdown and lease release STRICTLY to the checkpoint's originating lease and
        // thread — NEVER shut down or release unrelated sibling builders on the same project.
        let active_leases = self
            .registry()
            .list_active_leases(&pid)
            .await
            .map_err(|err| RuntimeError::Storage(err.to_string()))?;
        let cp_tid = cp.thread_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let (matching_leases, unrelated_leases): (Vec<_>, Vec<_>) =
            active_leases.into_iter().partition(|l| {
                cp.lease_id.as_deref() == Some(l.lease_id.as_str())
                    || (cp_tid.is_some()
                        && !l.thread_id.is_empty()
                        && Some(l.thread_id.as_str()) == cp_tid)
            });

        // H6: Confirm worker termination BEFORE releasing any matching prior lease!
        let mut shut_down_targets: Vec<(WorkerId, HarnessKind)> = Vec::new();
        for mut lease in matching_leases {
            let pair = (lease.worker_id.clone(), lease.harness_kind);
            if !shut_down_targets.contains(&pair) {
                let term = self
                    .workers()
                    .shutdown_for_project_confirmed(&pid, &lease.worker_id, lease.harness_kind)
                    .await;
                if !term.confirmed {
                    let err_detail = term
                        .error
                        .unwrap_or_else(|| "worker termination unconfirmed".to_string());
                    lease.state = LeaseState::Fenced;
                    lease.note = Some(format!(
                        "Fenced during checkpoint {} resume (prior worker termination unconfirmed): {err_detail}",
                        cp.checkpoint_id
                    ));
                    lease.updated_at = Utc::now();
                    let _ = self.registry().upsert_lease(lease).await;
                    return Err(RuntimeError::Conflict(format!(
                        "cannot resume checkpoint '{}': prior worker {}@{} termination could not be confirmed ({err_detail}); lease remains fenced",
                        cp.checkpoint_id, pair.1, pair.0
                    )));
                }
                shut_down_targets.push(pair);
            }
            lease.state = LeaseState::Released;
            lease.note = Some(format!(
                "Released prior lease for checkpoint {} handoff to {chosen_harness}@{chosen_worker}",
                cp.checkpoint_id
            ));
            lease.updated_at = Utc::now();
            self.registry()
                .release_terminated_lease(lease)
                .await
                .map_err(|e| {
                    RuntimeError::Storage(format!(
                        "cannot resume checkpoint '{}': failed to durably release prior lease: {e}",
                        cp.checkpoint_id
                    ))
                })?;
        }
        if shut_down_targets.is_empty()
            && let Some(oh) = orig_harness
        {
            let orig_wid = WorkerId::new(&cp.worker_id);
            let mut adapter_owned_by_unrelated = false;
            for other in &unrelated_leases {
                if other.harness_kind == oh
                    && self
                        .workers()
                        .is_same_worker(&other.worker_id, &orig_wid)
                        .await
                {
                    adapter_owned_by_unrelated = true;
                    break;
                }
            }
            if !adapter_owned_by_unrelated {
                let stop = self.workers().shutdown_for_project_confirmed(&pid, &orig_wid, oh).await;
                if !stop.confirmed {
                    return Err(RuntimeError::Conflict(format!(
                        "cannot verify prior worker shutdown on {orig_wid}: {}",
                        stop.error.unwrap_or_default()
                    )));
                }
            }
        }

        // Only update project preferred builder on solo ReadWrite recovery (never clobber project
        // defaults for a ReadOnly review or while unrelated sibling builders are active).
        if lease_access.is_read_write()
            && unrelated_leases.is_empty()
            && (chosen_harness != project.properties.preferred_harness
                || chosen_model != project.properties.preferred_model)
        {
            let _ = self
                .registry()
                .set_preferred_builder(&pid, chosen_harness, Some(chosen_model.clone()))
                .await;
        }
        if project.properties.builder_paused && !self.is_globally_paused() {
            let _ = self.registry().set_builder_paused(&pid, false).await;
        }

        // Replicate workspace if moving to another machine via canonical conflict-protected sync (AA-001/AA-005).
        // If the original owner node is offline/unreachable, fall back cleanly to an existing
        // workspace replica already present on `chosen_worker` so disconnect recovery actually works!
        let mut offline_replica_fallback_note: Option<String> = None;
        let bound_worker_id = project
            .properties
            .git_repo
            .as_acquired()
            .map(|b| b.worker_id.clone());
        if let Some(source_worker_id) = bound_worker_id
            && !self
                .workers()
                .is_same_worker(&source_worker_id, &WorkerId::new(&chosen_worker))
                .await
        {
            let promote_primary = lease_access.is_read_write() && unrelated_leases.is_empty();
            match self
                .sync_project_workspace_with_options(
                    &pid,
                    &chosen_worker,
                    Some(source_worker_id.as_str()),
                    None,
                    promote_primary,
                    false,
                    false,
                )
                .await
            {
                Ok(_) => {
                    if let Ok(Some(refreshed)) = self.registry().get_project(&pid).await {
                        project = refreshed;
                    }
                }
                Err(sync_err) => {
                    if let Some(existing_rep) = project.properties.replica_for_worker(&chosen_worker)
                        && !existing_rep.path.trim().is_empty()
                    {
                        let rep_path = existing_rep.path.clone();
                        if promote_primary {
                            let _ = self
                                .registry()
                                .bind_workspace(
                                    &pid,
                                    anvil_projects::WorkspaceBinding::on_worker(
                                        WorkerId::new(&chosen_worker),
                                        rep_path.clone(),
                                    ),
                                )
                                .await;
                            if let Ok(Some(refreshed)) = self.registry().get_project(&pid).await {
                                project = refreshed;
                            }
                        }
                        offline_replica_fallback_note = Some(format!(
                            "Source node `{}` unreachable ({sync_err}); resumed directly on existing replica `{rep_path}` on `{chosen_worker}`.",
                            source_worker_id
                        ));
                    } else {
                        return Err(sync_err);
                    }
                }
            }
        }

        let mut prompt = assessment.recommended_resume_prompt.clone();
        if let Some(ref note) = offline_replica_fallback_note {
            prompt.push_str(&format!("\n\n**Replica Fallback Note:**\n{note}"));
        }
        if let Some(extra) = extra_instructions.map(str::trim).filter(|s| !s.is_empty()) {
            prompt.push_str(&format!("\n\n**Operator Recovery Instructions:**\n{extra}"));
        }

        // Re-open any failed work items referenced by the checkpoint so execution can continue cleanly
        for wid_str in &cp.work_item_ids {
            let wid = WorkItemId::new(wid_str);
            if let Ok(Some(wi)) = self.registry().get_work_item(&pid, &wid).await
                && wi.status == WorkItemStatus::Failed
            {
                let _ = self
                    .registry()
                    .reopen(
                        &pid,
                        &wid,
                        format!("Resumed from checkpoint {} on {chosen_harness}@{chosen_worker}", cp.checkpoint_id),
                        "checkpoint_recovery",
                    )
                    .await;
            }
        }

        // H1: Recheck Global Pause immediately before acquiring recovery lease & dispatching.
        if self.is_globally_paused() {
            return Err(RuntimeError::Conflict(
                "cannot dispatch checkpoint recovery while daemon Global Pause All is active; run Resume All first"
                    .to_string(),
            ));
        }

        // Attempt direct dispatch if workspace is bound, preserving exact StackLease scope (C1);
        // fall back to waking the PM floor only if no workspace is bound or local direct dispatch failed.
        let mut dispatch_note = String::new();
        let mut direct_dispatch_error: Option<String> = None;
        let mut resumed_lease_id: Option<String> = None;
        let mut resumed_thread_id: Option<String> = None;
        if let Some(binding) = project.properties.git_repo.as_acquired() {
            let wid_obj = WorkerId::new(&chosen_worker);
            let mut target_binding = binding.clone();
            target_binding.worker_id = wid_obj.clone();
            if let Some(ref wt) = cp.lease_worktree_path
                && !wt.trim().is_empty()
                && self
                    .workers()
                    .is_same_worker(&WorkerId::new(&cp.worker_id), &wid_obj)
                    .await
            {
                target_binding.path = wt.clone();
            } else if let Some(rep) = project.properties.replica_for_worker(wid_obj.as_str())
                && !rep.path.trim().is_empty()
            {
                target_binding.path = rep.path.clone();
            }
            let claimed_ids: Vec<WorkItemId> = cp
                .work_item_ids
                .iter()
                .map(|w| WorkItemId::new(w.as_str()))
                .collect();
            let composed = compose_project_contexts(
                &self.registry(),
                Some(&pid),
                &[],
                &[],
                CompositionRole::Builder,
                Some(chosen_harness.as_str()),
            )
            .await;
            let effective_context_policy =
                lease_context_policy.unwrap_or(project.properties.default_context_policy);
            let effective_skills = if !cp.lease_skills.is_empty() {
                cp.lease_skills.clone()
            } else {
                composed.skill_names()
            };
            let mut lease = anvil_projects::StackLease::new(
                format!("lease-resume-{}", uuid::Uuid::new_v4().simple()),
                pid.clone(),
                String::new(),
                wid_obj.clone(),
                chosen_harness,
                project.stack_revision,
                claimed_ids,
            )
            .with_access(lease_access)
            .with_context_policy(effective_context_policy)
            .with_owned_paths(cp.lease_owned_paths.clone())
            .with_skills(effective_skills.clone());
            if let Some(ref role) = cp.lease_role {
                lease = lease.with_role(role.clone());
            }
            if let Some(ref wt) = cp.lease_worktree_path
                && !wt.trim().is_empty()
            {
                lease = lease.with_worktree_path(wt.clone());
            } else if !target_binding.path.trim().is_empty() {
                lease.worktree_path = Some(target_binding.path.clone());
            }
            lease.baseline_git_head = assessment.current_git_head.clone().or_else(|| cp.git_head.clone());
            lease.note = Some(format!("Resumed from checkpoint {}", cp.checkpoint_id));
            match self.registry().upsert_lease(lease.clone()).await {
                Ok(()) => {
                    let launch_scope = anvil_workers::BuilderLaunchScope {
                        access: lease.access,
                        context_policy: lease.context_policy,
                        skills: effective_skills,
                        allowed_tools: Vec::new(),
                        disallowed_tools: Vec::new(),
                        owned_paths: lease.owned_paths.clone(),
                        extra_env: Default::default(),
                    };
                    if self.is_globally_paused() {
                        lease.state = anvil_projects::LeaseState::Released;
                        lease.note = Some("Recovery aborted: Global Pause All active".to_string());
                        lease.updated_at = Utc::now();
                        let _ = self.registry().upsert_lease(lease).await;
                        return Err(RuntimeError::Conflict(
                            "cannot dispatch checkpoint recovery while daemon Global Pause All is active; run Resume All first"
                                .to_string(),
                        ));
                    }
                    if let Err(err) = self
                        .workers()
                        .configure_launch_scope(&pid, &wid_obj, chosen_harness, launch_scope)
                        .await
                    {
                        lease.state = anvil_projects::LeaseState::Released;
                        lease.note = Some(format!("Recovery launch scope rejected: {err}"));
                        lease.updated_at = Utc::now();
                        let _ = self.registry().upsert_lease(lease).await;
                        return Err(RuntimeError::Conflict(format!(
                            "cannot resume checkpoint '{}': worker refused launch scope: {err}",
                            cp.checkpoint_id
                        )));
                    }
                    match self
                        .workers()
                        .ensure_managed_thread(&pid, &target_binding, chosen_harness, &chosen_model)
                        .await
                    {
                        Ok(tracked) => {
                            if self.is_globally_paused() {
                                lease.state = anvil_projects::LeaseState::Released;
                                lease.note =
                                    Some("Recovery aborted: Global Pause All active".to_string());
                                lease.updated_at = Utc::now();
                                let _ = self.registry().upsert_lease(lease).await;
                                return Err(RuntimeError::Conflict(
                                    "cannot dispatch checkpoint recovery while daemon Global Pause All is active; run Resume All first"
                                        .to_string(),
                                ));
                            }
                            match self
                                .workers()
                                .dispatch(&pid, &wid_obj, chosen_harness, DispatchMode::Prompt, &prompt)
                                .await
                            {
                                Ok(_) => {
                                    let provisional = lease.clone();
                                    lease.thread_id = tracked.thread_id.clone();
                                    lease.updated_at = Utc::now();
                                    // M6: Require durable persistence of the replacement lease + actual thread_id.
                                    if let Err(persist_err) =
                                        self.registry().upsert_lease(lease.clone()).await
                                    {
                                        let mut err_msg = format!(
                                            "cannot finalize checkpoint '{}' recovery: failed to persist replacement lease '{}' thread_id '{}': {persist_err}",
                                            cp.checkpoint_id, lease.lease_id, tracked.thread_id
                                        );
                                        if let Err(e) = self
                                            .rollback_recovery_launch(provisional, &err_msg)
                                            .await
                                        {
                                            err_msg.push_str(&format!("; rollback: {e}"));
                                        }
                                        cp.status = "recovery_failed".to_string();
                                        cp.last_recovery_error = Some(err_msg.clone());
                                        let _ = self.store().upsert_execution_checkpoint(&cp);
                                        if self.leadership().is_writable_leader() {
                                            let _ = self.emit_event(
                                                DaemonEvent::ExecutionCheckpointUpdated {
                                                    checkpoint: cp.clone(),
                                                },
                                            );
                                        }
                                        return Err(RuntimeError::Storage(err_msg));
                                    }
                                    resumed_lease_id = Some(lease.lease_id.clone());
                                    resumed_thread_id = Some(tracked.thread_id);
                                    dispatch_note = format!(
                                        "Dispatched recovery directly to {chosen_harness} ({chosen_model}) on {chosen_worker}."
                                    );
                                }
                                Err(err) => {
                                    self.rollback_recovery_launch(lease, &err.to_string()).await?;
                                    direct_dispatch_error = Some(err.to_string());
                                }
                            }
                        }
                        Err(err) => {
                            self.rollback_recovery_launch(lease, &err.to_string()).await?;
                            direct_dispatch_error = Some(err.to_string());
                        }
                    }
                }
                Err(conflict_err) => {
                    return Err(RuntimeError::Conflict(format!(
                        "cannot resume checkpoint '{}': {conflict_err}",
                        cp.checkpoint_id
                    )));
                }
            }
        }
        if dispatch_note.is_empty() {
            if self.is_globally_paused() {
                return Err(RuntimeError::Conflict(
                    "cannot queue checkpoint recovery while daemon Global Pause All is active; run Resume All first"
                        .to_string(),
                ));
            }
            if let Some(ref err_msg) = direct_dispatch_error
                && !self.is_local_worker_id(&chosen_worker)
            {
                let full_err = format!(
                    "cannot resume checkpoint '{}' on `{chosen_worker}`: {err_msg}",
                    cp.checkpoint_id
                );
                cp.status = "recovery_failed".to_string();
                cp.last_recovery_error = Some(full_err.clone());
                let _ = self.store().upsert_execution_checkpoint(&cp);
                if self.leadership().is_writable_leader() {
                    let _ = self.emit_event(DaemonEvent::ExecutionCheckpointUpdated {
                        checkpoint: cp.clone(),
                    });
                }
                return Err(RuntimeError::Internal(full_err));
            }
            // M6: Require confirmed PM floor delivery before transitioning checkpoint to `resumed`.
            if let Err(send_err) = self.floor_tx().send(ProjectFloorTrigger::OutsideStackChanged {
                project_id: pid,
                reason: format!(
                    "resume_checkpoint:{}: {}",
                    cp.checkpoint_id,
                    truncate_preview(&prompt, 240)
                ),
            }) {
                let err_detail = match direct_dispatch_error {
                    Some(ref d_err) => format!(
                        "cannot resume checkpoint '{}': direct dispatch failed ({d_err}) and PM floor fallback delivery failed ({send_err})",
                        cp.checkpoint_id
                    ),
                    None => format!(
                        "cannot resume checkpoint '{}': PM floor fallback delivery failed ({send_err})",
                        cp.checkpoint_id
                    ),
                };
                cp.status = "recovery_failed".to_string();
                cp.last_recovery_error = Some(err_detail.clone());
                let _ = self.store().upsert_execution_checkpoint(&cp);
                if self.leadership().is_writable_leader() {
                    let _ = self.emit_event(DaemonEvent::ExecutionCheckpointUpdated {
                        checkpoint: cp.clone(),
                    });
                }
                return Err(RuntimeError::Internal(err_detail));
            }
            dispatch_note = format!(
                "Queued checkpoint recovery via Project Manager for {chosen_harness} ({chosen_model}) on {chosen_worker}."
            );
        }

        cp.status = "resumed".to_string();
        cp.resumed_by_harness = Some(chosen_harness.to_string());
        cp.resumed_by_worker_id = Some(chosen_worker.clone());
        cp.resumed_lease_id = resumed_lease_id;
        cp.resumed_thread_id = resumed_thread_id;
        cp.last_recovery_error = None;
        self.store().upsert_execution_checkpoint(&cp)?;
        if self.leadership().is_writable_leader() {
            let _ = self.emit_event(DaemonEvent::ExecutionCheckpointUpdated {
                checkpoint: cp.clone(),
            });
        }

        Ok(CheckpointResumeResultDto {
            checkpoint: cp,
            assessment,
            dispatched_worker_id: chosen_worker,
            dispatched_harness: chosen_harness.to_string(),
            dispatched_model: chosen_model,
            message: dispatch_note,
        })
    }

    // ========================================================================
    // ANV-21 — Live Intervention Mode
    // ========================================================================

    pub async fn execute_intervention(
        &self,
        action: InterventionActionDto,
    ) -> Result<InterventionRecordDto> {
        let intervention_id = format!("int-{}", &Uuid::new_v4().simple().to_string()[..8]);
        let created_at = Utc::now();

        let (project_id, target_harness, target_worker_id, ack_status, ack_detail, response_text, checkpoint_id) =
            match &action {
                InterventionActionDto::PauseAgent {
                    project_id,
                    harness,
                    thread_id,
                } => {
                    let pid = ProjectId::new(project_id);
                    let proj = self
                        .registry()
                        .set_builder_paused(&pid, true)
                        .await
                        .map_err(|e| RuntimeError::Storage(e.to_string()))?;
                    let active_leases = self
                        .registry()
                        .list_active_leases(&pid)
                        .await
                        .map_err(|e| RuntimeError::Storage(e.to_string()))?;
                    let matched_lease = thread_id
                        .as_deref()
                        .and_then(|tid| active_leases.iter().find(|l| l.thread_id == tid))
                        .or_else(|| {
                            harness
                                .as_deref()
                                .and_then(HarnessKind::parse_loose)
                                .and_then(|hk| active_leases.iter().find(|l| l.harness_kind == hk))
                        })
                        .or_else(|| active_leases.first());
                    let h = harness
                        .as_deref()
                        .and_then(HarnessKind::parse_loose)
                        .or_else(|| matched_lease.map(|l| l.harness_kind))
                        .unwrap_or(proj.properties.preferred_harness);
                    let worker = matched_lease
                        .map(|l| l.worker_id.clone())
                        .or_else(|| {
                            proj.properties
                                .git_repo
                                .as_acquired()
                                .map(|b| b.worker_id.clone())
                        })
                        .unwrap_or_else(WorkerId::local);
                    let cp_id = self
                        .capture_execution_checkpoint(
                            project_id,
                            thread_id.as_deref(),
                            "pre_intervention",
                        )
                        .await
                        .ok()
                        .map(|c| c.checkpoint_id);
                    let (status, detail) = match self.abort_intervention_target(
                        &pid, &worker, h, "Paused via operator live intervention",
                    ).await {
                        Ok(released) => (
                            InterventionAckStatus::Acknowledged,
                            format!("Paused {project_id}, confirmed {h} stopped on {worker}, and released {released} lease(s)."),
                        ),
                        Err(err) => (InterventionAckStatus::Failed, format!("Paused {project_id}, {err}")),
                    };
                    (
                        Some(project_id.clone()),
                        Some(h.to_string()),
                        Some(worker.to_string()),
                        status,
                        detail,
                        None,
                        cp_id,
                    )
                }
                InterventionActionDto::ResumeAgent {
                    project_id,
                    harness,
                    ..
                } => {
                    let pid = ProjectId::new(project_id);
                    let released = self.release_idle_leases(
                        &pid, harness.as_deref().and_then(HarnessKind::parse_loose),
                        None, "Cleared stale lease on operator resume",
                    ).await?;
                    let proj = self.set_project_builder_paused(&pid, false).await?;
                    let h = harness.as_deref().and_then(HarnessKind::parse_loose)
                        .unwrap_or(proj.properties.preferred_harness);
                    let has_open_work = self
                        .registry()
                        .project_stack(&pid)
                        .await
                        .map(|s| !s.is_idle())
                        .unwrap_or(false);
                    let _ = self.floor_tx().send(ProjectFloorTrigger::OutsideStackChanged {
                        project_id: pid,
                        reason: "operator_live_intervention_resume".to_string(),
                    });
                    let (ack_status, detail) = if has_open_work {
                        (
                            InterventionAckStatus::Acknowledged,
                            format!(
                                "Resumed {project_id} ({h}), cleared {released} stale lease(s), and triggered PM dispatch."
                            ),
                        )
                    } else {
                        (
                            InterventionAckStatus::Delivered,
                            format!(
                                "Unpaused {project_id} ({h}); no queued/active work currently waiting on stack."
                            ),
                        )
                    };
                    (
                        Some(project_id.clone()),
                        Some(h.to_string()),
                        proj.properties
                            .git_repo
                            .as_acquired()
                            .map(|b| b.worker_id.to_string()),
                        ack_status,
                        detail,
                        None,
                        None,
                    )
                }
                InterventionActionDto::UpdateInstructions {
                    project_id,
                    work_item_id,
                    harness,
                    directive,
                } => {
                    let pid = ProjectId::new(project_id);
                    let target_wi = work_item_id.as_deref().map(WorkItemId::new);
                    let _ = self
                        .registry()
                        .steer(&pid, target_wi.as_ref(), directive.clone(), Vec::new())
                        .await;
                    let proj = self
                        .registry()
                        .get_project(&pid)
                        .await
                        .map_err(|e| RuntimeError::Storage(e.to_string()))?
                        .ok_or_else(|| {
                            RuntimeError::NotFound(format!("project '{project_id}' not found"))
                        })?;
                    let active_leases = self
                        .registry()
                        .list_active_leases(&pid)
                        .await
                        .unwrap_or_default();
                    let matched_lease = harness
                        .as_deref()
                        .and_then(HarnessKind::parse_loose)
                        .and_then(|hk| active_leases.iter().find(|l| l.harness_kind == hk))
                        .or_else(|| active_leases.first());
                    let h = harness
                        .as_deref()
                        .and_then(HarnessKind::parse_loose)
                        .or_else(|| matched_lease.map(|l| l.harness_kind))
                        .unwrap_or(proj.properties.preferred_harness);
                    let worker = matched_lease
                        .map(|l| l.worker_id.clone())
                        .or_else(|| {
                            proj.properties
                                .git_repo
                                .as_acquired()
                                .map(|b| b.worker_id.clone())
                        })
                        .unwrap_or_else(WorkerId::local);

                    // Guard: if Global Pause or project builder_paused is active, persist steering note without waking a paused worker.
                    let (ack, detail) = if self.is_globally_paused() || proj.properties.builder_paused {
                        (
                            InterventionAckStatus::Delivered,
                            "Saved steering directive on stack contract (builder is paused; will apply on resume)."
                                .to_string(),
                        )
                    } else {
                        let steer_msg = format!("[LIVE OPERATOR INTERVENTION]\n{directive}");
                        match self
                            .workers()
                            .dispatch(&pid, &worker, h, DispatchMode::Steer, &steer_msg)
                            .await
                        {
                            Ok(disp) => {
                                let lower = disp.to_ascii_lowercase();
                                let queued_only = lower.contains("queued")
                                    || lower.contains("deferred")
                                    || lower.contains("next_turn")
                                    || lower.contains("pending");
                                if queued_only {
                                    (
                                        InterventionAckStatus::Delivered,
                                        format!(
                                            "Delivered steering directive to {h}@{worker} ({disp}; queued for worker turn boundary)."
                                        ),
                                    )
                                } else {
                                    (
                                        InterventionAckStatus::Acknowledged,
                                        format!(
                                            "Worker {h}@{worker} acknowledged live steering directive ({disp})."
                                        ),
                                    )
                                }
                            }
                            Err(e) => (
                                InterventionAckStatus::Delivered,
                                format!(
                                    "Saved steering note on stack contract (worker not live-steerable right now: {e})."
                                ),
                            ),
                        }
                    };
                    (
                        Some(project_id.clone()),
                        Some(h.to_string()),
                        Some(worker.to_string()),
                        ack,
                        detail,
                        None,
                        None,
                    )
                }
                InterventionActionDto::ModifyScope {
                    project_id,
                    work_item_id,
                    owned_paths,
                    access,
                    prompt_override,
                    priority,
                } => {
                    let pid = ProjectId::new(project_id);
                    let proj = self
                        .registry()
                        .get_project(&pid)
                        .await
                        .map_err(|e| RuntimeError::Storage(e.to_string()))?
                        .ok_or_else(|| {
                            RuntimeError::NotFound(format!("project '{project_id}' not found"))
                        })?;
                    let mut notes = Vec::new();
                    // ANV-21: Default `work_item_id == None` to top active (or queued) work item!
                    let resolved_wid = if let Some(wid_s) = work_item_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        Some(WorkItemId::new(wid_s))
                    } else if prompt_override.is_some() || priority.is_some() {
                        self.registry()
                            .project_stack(&pid)
                            .await
                            .ok()
                            .and_then(|s| {
                                s.active_items
                                    .first()
                                    .or_else(|| s.queued.first())
                                    .map(|w| w.id.clone())
                            })
                    } else {
                        None
                    };
                    if let Some(ref wid) = resolved_wid
                        && (prompt_override.is_some() || priority.is_some())
                    {
                        self.registry()
                            .update_work_scope(
                                &pid,
                                wid,
                                None,
                                prompt_override.clone(),
                                *priority,
                                None,
                                "live_intervention",
                            )
                            .await
                            .map_err(|e| RuntimeError::Storage(e.to_string()))?;
                        notes.push(format!("Updated work item {wid}"));
                    }
                    let mut access_downgraded = false;
                    let mut target_h = proj.properties.preferred_harness;
                    let mut target_w = proj
                        .properties
                        .git_repo
                        .as_acquired()
                        .map(|b| b.worker_id.clone())
                        .unwrap_or_else(WorkerId::local);
                    let mut new_owned_paths: Vec<String> = Vec::new();
                    let mut new_access = LeaseAccess::ReadWrite;
                    if owned_paths.is_some() || access.is_some() {
                        if let Ok(Some(mut lease)) = self.registry().get_active_lease(&pid).await {
                            if lease.state.is_fenced() {
                                return Err(RuntimeError::Conflict("cannot modify a fenced lease".into()));
                            }
                            let prev_access = lease.access;
                            target_h = lease.harness_kind;
                            target_w = lease.worker_id.clone();
                            if let Some(paths) = owned_paths {
                                lease.owned_paths = paths.clone();
                                new_owned_paths = paths.clone();
                                notes.push(format!("owned_paths=[{}]", paths.join(", ")));
                            } else {
                                new_owned_paths = lease.owned_paths.clone();
                            }
                            if let Some(acc) = access.as_deref() {
                                lease.access = LeaseAccess::parse_loose(acc).unwrap_or(lease.access);
                                new_access = lease.access;
                                notes.push(format!("access={:?}", lease.access));
                                if prev_access == LeaseAccess::ReadWrite
                                    && lease.access == LeaseAccess::ReadOnly
                                {
                                    access_downgraded = true;
                                }
                            } else {
                                new_access = lease.access;
                            }
                            lease.updated_at = Utc::now();
                            // C4: Propagate transactional DB lease conflict / storage errors instead
                            // of silently dropping them and steering a conflicting worker.
                            // Keep the write lease intact until the old sandbox is stopped.
                            if !access_downgraded {
                                self.registry()
                                    .upsert_lease(lease)
                                    .await
                                    .map_err(|e| match e {
                                        anvil_projects::ProjectError::InvalidTransition(msg) => {
                                            RuntimeError::Conflict(format!(
                                                "cannot modify lease scope: {msg}"
                                            ))
                                        }
                                        other => RuntimeError::Storage(other.to_string()),
                                    })?;
                            }
                        }
                    }

                    // Actively apply the scope change to the running worker!
                    let (ack_status, detail) = if notes.is_empty() {
                        (
                            InterventionAckStatus::Delivered,
                            "Scope unchanged (no fields provided)".to_string(),
                        )
                    } else if access_downgraded {
                        // Downgrading read_write -> read_only requires aborting & re-scoping sandbox!
                        self.abort_intervention_target(
                            &pid, &target_w, target_h,
                            "Scope downgraded to read_only; restarting with restricted launch scope",
                        ).await?;
                        let composed = compose_project_contexts(
                            &self.registry(),
                            Some(&pid),
                            &[],
                            &[],
                            CompositionRole::Builder,
                            Some(target_h.as_str()),
                        )
                        .await;
                        let _ = self
                            .workers()
                            .configure_launch_scope(
                                &pid,
                                &target_w,
                                target_h,
                                anvil_workers::BuilderLaunchScope {
                                    access: new_access,
                                    context_policy: proj.properties.default_context_policy,
                                    skills: composed.skill_names(),
                                    allowed_tools: Vec::new(),
                                    disallowed_tools: Vec::new(),
                                    owned_paths: new_owned_paths,
                                    extra_env: Default::default(),
                                },
                            )
                            .await;
                        let _ = self.floor_tx().send(ProjectFloorTrigger::OutsideStackChanged {
                            project_id: pid,
                            reason: "scope_downgraded_read_only".to_string(),
                        });
                        (
                            InterventionAckStatus::Acknowledged,
                            format!(
                                "Scope updated ({}) and running {target_h}@{target_w} aborted to enforce read-only sandbox.",
                                notes.join("; ")
                            ),
                        )
                    } else {
                        let steer_msg = format!(
                            "[LIVE SCOPE UPDATE]\nUpdated execution scope: {}.\nRespect the updated scope and constraints immediately.",
                            notes.join("; ")
                        );
                        match self
                            .workers()
                            .dispatch(&pid, &target_w, target_h, DispatchMode::Steer, &steer_msg)
                            .await
                        {
                            Ok(disp) => (
                                InterventionAckStatus::Acknowledged,
                                format!(
                                    "Scope updated ({}) and acknowledged by running {target_h}@{target_w} ({disp}).",
                                    notes.join("; ")
                                ),
                            ),
                            Err(_) => (
                                InterventionAckStatus::Delivered,
                                format!(
                                    "Scope updated in DB ({}); will take effect on next builder turn.",
                                    notes.join("; ")
                                ),
                            ),
                        }
                    };
                    (
                        Some(project_id.clone()),
                        Some(target_h.to_string()),
                        Some(target_w.to_string()),
                        ack_status,
                        detail,
                        None,
                        None,
                    )
                }
                InterventionActionDto::ReassignMachine {
                    project_id,
                    work_item_id,
                    target_worker_id,
                    harness,
                } => {
                    let pid = ProjectId::new(project_id);
                    let cp = self
                        .capture_execution_checkpoint(project_id, None, "pre_intervention")
                        .await
                        .ok();
                    let cp_id = cp.as_ref().map(|c| c.checkpoint_id.clone());
                    let proj = self
                        .registry()
                        .get_project(&pid)
                        .await
                        .map_err(|e| RuntimeError::Storage(e.to_string()))?
                        .ok_or_else(|| {
                            RuntimeError::NotFound(format!("project '{project_id}' not found"))
                        })?;
                    let h = harness
                        .as_deref()
                        .and_then(HarnessKind::parse_loose)
                        .unwrap_or(proj.properties.preferred_harness);

                    // Record placement decision for operator override (ANV-22)
                    let _ = self
                        .evaluate_and_record_placement(
                            Some(project_id),
                            work_item_id.as_deref(),
                            None,
                            Some(target_worker_id),
                            "Operator live reassignment",
                        )
                        .await;

                    if let Some(binding) = proj.properties.git_repo.as_acquired() {
                        // H6: Confirm worker termination on the old host BEFORE releasing leases or
                        // reassigning work to the target machine!
                        let handoff = self
                            .handoff_interrupted_project_builders(
                                &pid,
                                &format!("Reassigned project to machine `{target_worker_id}`"),
                                "pre_machine_reassignment",
                                true,
                                false,
                            )
                            .await;
                        if handoff.leases_fenced > 0 || !handoff.errors.is_empty() {
                            (
                                Some(project_id.clone()),
                                Some(h.to_string()),
                                Some(target_worker_id.clone()),
                                InterventionAckStatus::Failed,
                                format!(
                                    "Refused reassignment of `{project_id}` to `{target_worker_id}`: prior worker termination could not be confirmed ({}); {} lease(s) remain fenced.",
                                    handoff.errors.join("; "),
                                    handoff.leases_fenced
                                ),
                                None,
                                cp_id,
                            )
                        } else {
                            let sync_outcome = match self
                                .sync_project_workspace_with_options(
                                    &pid,
                                    target_worker_id,
                                    Some(binding.worker_id.as_str()),
                                    None,
                                    true,
                                    false,
                                    false,
                                )
                                .await
                            {
                                Ok(_) => Ok(format!(
                                    "Checkpointed, confirmed prior worker stopped, replicated workspace to `{target_worker_id}`, promoted primary, released {} lease(s), and triggered execution.",
                                    handoff.leases_released
                                )),
                                Err(err) => {
                                    // Offline-source fallback: if target already has a replica, promote it directly!
                                    if let Some(rep) = proj.properties.replica_for_worker(target_worker_id)
                                        && !rep.path.trim().is_empty()
                                    {
                                        let _ = self
                                            .registry()
                                            .bind_workspace(
                                                &pid,
                                                anvil_projects::WorkspaceBinding::on_worker(
                                                    WorkerId::new(target_worker_id),
                                                    rep.path.clone(),
                                                ),
                                            )
                                            .await;
                                        Ok(format!(
                                            "Source `{}` offline ({err}); promoted existing replica `{}` on `{target_worker_id}`, released {} lease(s), and triggered execution.",
                                            binding.worker_id, rep.path, handoff.leases_released
                                        ))
                                    } else {
                                        Err(err)
                                    }
                                }
                            };
                            match sync_outcome {
                                Ok(msg) => {
                                    let reason_note = if let Some(ref cid) = cp_id {
                                        format!("reassigned_to:{target_worker_id}:checkpoint={cid}")
                                    } else {
                                        format!("reassigned_to:{target_worker_id}")
                                    };
                                    let _ = self.floor_tx().send(ProjectFloorTrigger::OutsideStackChanged {
                                        project_id: pid,
                                        reason: reason_note,
                                    });
                                    (
                                        Some(project_id.clone()),
                                        Some(h.to_string()),
                                        Some(target_worker_id.clone()),
                                        InterventionAckStatus::Delivered,
                                        msg,
                                        None,
                                        cp_id,
                                    )
                                }
                                Err(err) => (
                                    Some(project_id.clone()),
                                    Some(h.to_string()),
                                    Some(target_worker_id.clone()),
                                    InterventionAckStatus::Failed,
                                    format!("Failed to replicate workspace to `{target_worker_id}`: {err}"),
                                    None,
                                    cp_id,
                                ),
                            }
                        }
                    } else {
                        (
                            Some(project_id.clone()),
                            Some(h.to_string()),
                            Some(target_worker_id.clone()),
                            InterventionAckStatus::Failed,
                            "Project has no bound git workspace to reassign".to_string(),
                            None,
                            cp_id,
                        )
                    }
                }
                InterventionActionDto::ChangeModel {
                    project_id,
                    harness,
                    new_model,
                } => {
                    let pid = ProjectId::new(project_id);
                    let cp_id = self
                        .capture_execution_checkpoint(project_id, None, "pre_intervention")
                        .await
                        .ok()
                        .map(|c| c.checkpoint_id);
                    let proj = self
                        .registry()
                        .get_project(&pid)
                        .await
                        .map_err(|e| RuntimeError::Storage(e.to_string()))?
                        .ok_or_else(|| {
                            RuntimeError::NotFound(format!("project '{project_id}' not found"))
                        })?;
                    let h = harness
                        .as_deref()
                        .and_then(HarnessKind::parse_loose)
                        .unwrap_or(proj.properties.preferred_harness);
                    self.registry()
                        .set_preferred_builder(&pid, h, Some(new_model.clone()))
                        .await
                        .map_err(|e| RuntimeError::Storage(e.to_string()))?;
                    let handoff = self
                        .handoff_interrupted_project_builders(
                            &pid,
                            &format!("Model switched to {h}:{new_model}"),
                            "operator_model_switch",
                            true,
                            false,
                        )
                        .await;
                    if handoff.leases_fenced == 0 {
                        let _ = self.floor_tx().send(ProjectFloorTrigger::OutsideStackChanged {
                            project_id: pid,
                            reason: format!("model_changed:{h}:{new_model}"),
                        });
                    }
                    let (ack, detail) = if handoff.leases_fenced > 0 {
                        (
                            InterventionAckStatus::Failed,
                            format!(
                                "Updated preferred model to {h}:{new_model}, but {} lease(s) remain fenced because prior worker termination was unconfirmed ({}).",
                                handoff.leases_fenced,
                                handoff.errors.join("; ")
                            ),
                        )
                    } else {
                        (
                            InterventionAckStatus::Delivered,
                            format!(
                                "Switched {project_id} builder to {h} model `{new_model}`, cleared {} lease(s), re-queued {} active item(s), and triggered worker restart.",
                                handoff.leases_released,
                                handoff.requeued_work_ids.len()
                            ),
                        )
                    };
                    (
                        Some(project_id.clone()),
                        Some(h.to_string()),
                        proj.properties
                            .git_repo
                            .as_acquired()
                            .map(|b| b.worker_id.to_string()),
                        ack,
                        detail,
                        None,
                        cp_id,
                    )
                }
                InterventionActionDto::AskUnderstanding {
                    project_id,
                    harness,
                    question,
                } => {
                    let pid = ProjectId::new(project_id);
                    let proj = self
                        .registry()
                        .get_project(&pid)
                        .await
                        .map_err(|e| RuntimeError::Storage(e.to_string()))?
                        .ok_or_else(|| {
                            RuntimeError::NotFound(format!("project '{project_id}' not found"))
                        })?;
                    let h = harness
                        .as_deref()
                        .and_then(HarnessKind::parse_loose)
                        .unwrap_or(proj.properties.preferred_harness);
                    let worker = proj
                        .properties
                        .git_repo
                        .as_acquired()
                        .map(|b| b.worker_id.clone())
                        .unwrap_or_else(WorkerId::local);

                    let q = question
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(
                            "Summarize your current understanding of the objective, what you have done so far, your next planned steps, and any uncertainties.",
                        );

                    // ANV-21: Build rich live execution context packet so the consulted side-thread
                    // is NOT amnesiac, and pick a model compatible with the chosen harness `h`!
                    let stack = self.registry().project_stack(&pid).await.ok();
                    let threads = self.registry().list_threads(&pid).await.unwrap_or_default();
                    let matched_thread = threads
                        .iter()
                        .find(|t| t.harness_kind == h)
                        .or_else(|| threads.first());
                    let active_leases = self
                        .registry()
                        .list_active_leases(&pid)
                        .await
                        .unwrap_or_default();
                    let span_key = format!("builder:{project_id}:{h}");
                    let latest_span = self
                        .find_in_flight_span_for_building(&span_key)
                        .or_else(|| {
                            self.store()
                                .list_execution_spans_for_building(&span_key, 1)
                                .ok()
                                .and_then(|v| v.into_iter().next())
                        });
                    let active_desc = stack
                        .as_ref()
                        .and_then(|s| s.active_items.first())
                        .map(|w| {
                            format!(
                                "Active work item {}: {} (priority={}, status={})\nDirective: {}\nProgress note: {}\nFiles modified: [{}]",
                                w.id,
                                w.title,
                                w.priority,
                                w.status.as_str(),
                                truncate_preview(&w.prompt, 400),
                                w.progress_note.as_deref().unwrap_or("(none)"),
                                w.files_modified.join(", ")
                            )
                        })
                        .unwrap_or_else(|| "No currently active work item.".to_string());
                    let t_summary = matched_thread
                        .map(|t| t.rolling_summary.clone())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "No rolling thread summary recorded yet.".to_string());
                    let recent_tools = latest_span
                        .as_ref()
                        .map(|sp| {
                            sp.tool_calls
                                .iter()
                                .rev()
                                .take(8)
                                .map(|tc| {
                                    format!(
                                        "- {} ({}): {}",
                                        tc.tool_name,
                                        if tc.is_error { "error" } else { "ok" },
                                        truncate_preview(
                                            if tc.output_summary.is_empty() {
                                                &tc.input_summary
                                            } else {
                                                &tc.output_summary
                                            },
                                            100
                                        )
                                    )
                                })
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                        .unwrap_or_default();
                    let lease_desc = active_leases
                        .iter()
                        .find(|l| l.harness_kind == h)
                        .map(|l| {
                            format!(
                                "Active lease {} (access={:?}, owned_paths=[{}], claimed=[{}])",
                                l.lease_id,
                                l.access,
                                l.owned_paths.join(", "),
                                l.claimed_work_ids
                                    .iter()
                                    .map(|id| id.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            )
                        })
                        .unwrap_or_else(|| "No open lease.".to_string());
                    let grounded_prompt = format!(
                        "You are answering an operator live-intervention question about the active execution on project `{}` ({}).\n\
                         Use ONLY the real execution state below and workspace files — do not invent progress.\n\n\
                         ### Active Work\n{active_desc}\n\n\
                         ### Active Lease\n{lease_desc}\n\n\
                         ### Rolling Worker Summary\n{t_summary}\n\n\
                         ### Recent Tool Calls\n{}\n\n\
                         ### Operator Question\n{q}",
                        proj.name,
                        proj.id,
                        if recent_tools.is_empty() {
                            "(none recorded)".to_string()
                        } else {
                            recent_tools
                        }
                    );
                    let consult_model = if h == proj.properties.preferred_harness {
                        proj.properties.preferred_model.clone()
                    } else if let Some(mt) = matched_thread.filter(|t| !t.model.trim().is_empty()) {
                        mt.model.clone()
                    } else {
                        h.default_model().to_string()
                    };

                    let binding = proj.properties.git_repo.as_acquired();
                    let consult_res = if let Some(b) = binding {
                        self.workers()
                            .consult_side_thread(b, h, &consult_model, &grounded_prompt)
                            .await
                            .ok()
                    } else {
                        None
                    };

                    match consult_res {
                        Some(answer) => (
                            Some(project_id.clone()),
                            Some(h.to_string()),
                            Some(worker.to_string()),
                            InterventionAckStatus::Acknowledged,
                            format!(
                                "Worker {h}@{worker} ({consult_model}) reported grounded current understanding."
                            ),
                            Some(answer),
                            None,
                        ),
                        None => {
                            let fallback = format!(
                                "{active_desc}\n\n{lease_desc}\n\nLatest worker summary:\n{t_summary}"
                            );
                            (
                                Some(project_id.clone()),
                                Some(h.to_string()),
                                Some(worker.to_string()),
                                InterventionAckStatus::Delivered,
                                "Synthesized live understanding from tracked worker state, active lease & stack."
                                    .to_string(),
                                Some(fallback),
                                None,
                            )
                        }
                    }
                }
                InterventionActionDto::StopMessageWork { message_id, reason } => {
                    let stop_reason = reason
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| {
                            format!("Stopped all work associated with message {message_id}")
                        });
                    let trace = self.get_message_trace(message_id).await?;
                    let mut cancelled_count = 0usize;
                    let mut touched_projects = BTreeSet::new();
                    let mut targets_to_abort: BTreeSet<(String, String, String)> = BTreeSet::new();

                    for wi in &trace.work_items_created {
                        let pid = ProjectId::new(&wi.project_id);
                        let wid = WorkItemId::new(&wi.work_item_id);
                        if let Ok(Some(item)) = self.registry().get_work_item(&pid, &wid).await
                            && item.status.is_open()
                        {
                            touched_projects.insert(wi.project_id.clone());
                        }
                    }
                    // Include ALL dispatched agents (secondary harnesses + remote worker nodes)
                    for disp in &trace.agents_dispatched {
                        touched_projects.insert(disp.project_id.clone());
                        targets_to_abort.insert((
                            disp.project_id.clone(),
                            disp.worker_id.clone(),
                            disp.harness.clone(),
                        ));
                    }
                    for pid_str in &touched_projects {
                        let pid = ProjectId::new(pid_str);
                        if let Ok(leases) = self.registry().list_active_leases(&pid).await {
                            for l in leases {
                                targets_to_abort.insert((
                                    pid_str.clone(),
                                    l.worker_id.to_string(),
                                    l.harness_kind.to_string(),
                                ));
                            }
                        }
                        if let Ok(Some(proj)) = self.registry().get_project(&pid).await {
                            let worker = proj
                                .properties
                                .git_repo
                                .as_acquired()
                                .map(|b| b.worker_id.to_string())
                                .unwrap_or_else(|| WorkerId::local().to_string());
                            targets_to_abort.insert((
                                pid_str.clone(),
                                worker,
                                proj.properties.preferred_harness.to_string(),
                            ));
                        }
                    }

                    let mut aborted_ok = 0usize;
                    let mut released_leases = 0usize;
                    let mut errors = Vec::new();
                    for (pid_str, worker_str, harness_str) in &targets_to_abort {
                        let pid = ProjectId::new(pid_str);
                        if let Some(hk) = HarnessKind::parse_loose(harness_str) {
                            match self.abort_intervention_target(
                                &pid, &WorkerId::new(worker_str), hk, &stop_reason,
                            ).await {
                                Ok(n) => { released_leases += n; aborted_ok += 1; }
                                Err(e) => errors.push(e.to_string()),
                            }
                        }
                    }
                    if !errors.is_empty() { return Err(RuntimeError::Conflict(errors.join("; "))); }
                    for wi in &trace.work_items_created {
                        let pid = ProjectId::new(&wi.project_id);
                        let wid = WorkItemId::new(&wi.work_item_id);
                        if self.registry().get_work_item(&pid, &wid).await
                            .map_err(|e| RuntimeError::Storage(e.to_string()))?
                            .is_some_and(|item| item.status.is_open())
                        {
                            self.registry().cancel(&pid, Some(&wid), stop_reason.clone()).await
                                .map_err(|e| RuntimeError::Storage(e.to_string()))?;
                            cancelled_count += 1;
                        }
                    }
                    // Also clear any pending reply associated with this message
                    let _ = self.store().resolve_pending_reply(message_id);

                    (
                        trace.projects_affected.first().map(|p| p.project_id.clone()),
                        None,
                        None,
                        InterventionAckStatus::Acknowledged,
                        format!(
                            "Cancelled {cancelled_count} open work item(s), aborted {aborted_ok}/{} worker target(s), and released {released_leases} lease(s) for message `{message_id}`.",
                            targets_to_abort.len()
                        ),
                        None,
                        None,
                    )
                }
            };

        let rec = InterventionRecordDto {
            intervention_id,
            project_id,
            target_harness,
            target_worker_id,
            action,
            ack_status,
            ack_detail,
            response_text,
            checkpoint_id,
            created_at,
            acknowledged_at: matches!(
                ack_status,
                InterventionAckStatus::Acknowledged | InterventionAckStatus::Delivered
            )
            .then_some(Utc::now()),
        };

        self.store().upsert_intervention(&rec)?;
        if self.leadership().is_writable_leader() {
            let _ = self.emit_event(DaemonEvent::InterventionUpdated {
                intervention: rec.clone(),
            });
        }
        Ok(rec)
    }

    // ========================================================================
    // ANV-22 — Make Resource Allocation & Placement Decisions Visible
    // ========================================================================

    pub async fn get_cluster_capacity_report(
        &self,
        refresh_quotas: bool,
    ) -> Result<ClusterCapacityReportDto> {
        let resources = if refresh_quotas {
            self.inspect_node_resources(None).await
        } else {
            self.inspect_node_resources_cached(std::time::Duration::from_secs(10))
                .await
        };
        let (quotas, per_node_quotas) = if refresh_quotas {
            self.inspect_subscription_quotas_with_per_node(true).await
        } else {
            self.inspect_subscription_quotas_with_per_node_nonblocking()
                .await
        };
        let node_summaries = self.leadership().cluster_node_summaries();
        let global_ctx = self.registry().global_context().await.unwrap_or_default();

        // Collect active & waiting agents grouped by canonical node_id (ANV-30 / Cross-Node #4).
        let self_node_id = self.identity().node_id.to_string();
        let self_label = self.identity().label.clone();
        let resolve_node_key = |raw: &str| -> String {
            // Normalize composite forms like `local:codex` or `peer:<node>:<harness>`
            let trimmed = raw.trim();
            let normalized = if let Some(rest) = trimmed.strip_prefix("peer:") {
                rest.split(':').next().unwrap_or(trimmed)
            } else if trimmed.starts_with("local:") {
                "local"
            } else {
                trimmed
            };
            if normalized.eq_ignore_ascii_case("local")
                || normalized.eq_ignore_ascii_case(&self_node_id)
                || normalized.eq_ignore_ascii_case(&self_label)
            {
                return self_node_id.to_ascii_lowercase();
            }
            if let Some(s) = node_summaries.iter().find(|n| {
                n.node_id.eq_ignore_ascii_case(normalized)
                    || n.label.eq_ignore_ascii_case(normalized)
            }) {
                return s.node_id.to_ascii_lowercase();
            }
            normalized.to_ascii_lowercase()
        };

        // Build lookup of active work item titles per (project_id, work_item_id/fallback) and
        // deduplicated leader DB threads per (canonical_node_key, project_id, harness).
        let mut project_active_work: HashMap<String, Vec<(String, String)>> = HashMap::new();
        let mut active_by_node: HashMap<String, Vec<MachineActiveAgentDto>> = HashMap::new();
        let mut waiting_by_node: HashMap<String, usize> = HashMap::new();

        for snap in &global_ctx.projects {
            let pid = &snap.project.id;
            let pid_lower = pid.as_str().to_ascii_lowercase();
            project_active_work.insert(
                pid_lower.clone(),
                snap.stack
                    .active_items
                    .iter()
                    .map(|w| (w.id.to_string(), w.title.clone()))
                    .collect(),
            );
            let bound_node = snap
                .project
                .properties
                .git_repo
                .as_acquired()
                .map(|b| resolve_node_key(b.worker_id.as_str()))
                .unwrap_or_else(|| self_node_id.to_ascii_lowercase());
            let waiting_items = snap.stack.queued.len();
            if waiting_items > 0 {
                *waiting_by_node.entry(bound_node.clone()).or_insert(0) += waiting_items;
            }
            let threads = self.registry().list_threads(pid).await.unwrap_or_default();
            let mut seen_node_proj_harness: std::collections::HashSet<(String, String, String)> =
                std::collections::HashSet::new();
            for t in threads {
                if t.status.is_active_turn() {
                    let nkey = resolve_node_key(t.worker_id.as_str());
                    let h_str = t.harness_kind.to_string();
                    if !seen_node_proj_harness.insert((
                        nkey.clone(),
                        pid_lower.clone(),
                        h_str.to_ascii_lowercase(),
                    )) {
                        continue;
                    }
                    let wi = t
                        .active_work_ids
                        .first()
                        .and_then(|id| snap.stack.active_items.iter().find(|w| &w.id == id))
                        .or_else(|| snap.stack.active_items.first());
                    let backoff_dto = t.provider_backoff.as_ref().map(|b| anvil_protocol::ProviderBackoffDto {
                        reason: b.reason.clone(),
                        attempt: b.attempt,
                        max_attempts: b.max_attempts,
                        retry_delay_ms: b.retry_delay_ms,
                        next_retry_at: b.next_retry_at,
                        updated_at: b.updated_at,
                    });
                    let entry = MachineActiveAgentDto {
                        project_id: pid.to_string(),
                        harness: h_str,
                        model: t.model.clone(),
                        status: t.status.as_str().to_string(),
                        thread_id: Some(t.thread_id.clone()),
                        turn_id: t.active_turn_id.clone(),
                        work_item_id: wi.map(|w| w.id.to_string()),
                        work_title: wi.map(|w| w.title.clone()),
                        provider_backoff: backoff_dto,
                    };
                    active_by_node.entry(nkey).or_default().push(entry);
                }
            }
        }

        let cluster_status = self.cluster_status().await;
        let mut combined_by_host: HashMap<String, usize> = HashMap::new();
        for pool in &resources.shared_host_pools {
            combined_by_host.insert(pool.physical_host_id.clone(), pool.combined_active_builders);
        }

        let mut machines = Vec::new();
        for res in &resources.nodes {
            let summary = node_summaries.iter().find(|n| {
                n.node_id.eq_ignore_ascii_case(&res.node_id)
                    || n.label.eq_ignore_ascii_case(&res.node_label)
            });
            let toolchains = if res.node_id.eq_ignore_ascii_case(&self_node_id) {
                cluster_status.self_platform.toolchains.clone()
            } else {
                cluster_status
                    .peers
                    .iter()
                    .find(|p| p.node_id.as_str().eq_ignore_ascii_case(&res.node_id))
                    .map(|p| p.platform.toolchains.clone())
                    .unwrap_or_default()
            };
            let host_key = res
                .physical_host_id
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(&res.node_id);
            let measured_builders = res.canonical_active_builders();
            let active_builders_known = measured_builders.is_some();
            let combined_host_active_builders = combined_by_host
                .get(host_key)
                .copied()
                .unwrap_or_else(|| measured_builders.unwrap_or(0));

            let nkey = resolve_node_key(&res.node_id);
            let db_agents = active_by_node
                .get(&nkey)
                .or_else(|| active_by_node.get(&res.node_label.to_ascii_lowercase()))
                .cloned()
                .unwrap_or_default();

            // ANV-30 / Cross-Node #4: Single authoritative active-builder state!
            // When the executing node reported live structured `active_builder_entries`, consume
            // them directly (enriched with leader work-item title/ID) so Resources, Capacity, CLI,
            // Doctor, and Placement ALWAYS agree without dummy placeholders or arbitrary truncation.
            let active_agents: Vec<MachineActiveAgentDto> = if !active_builders_known {
                Vec::new()
            } else if !res.active_builder_entries.is_empty() || measured_builders == Some(0) {
                res.active_builder_entries
                    .iter()
                    .map(|live| {
                        let matched_db = db_agents.iter().find(|d| {
                            d.project_id.eq_ignore_ascii_case(&live.project_id)
                                && d.harness.eq_ignore_ascii_case(&live.harness)
                        });
                        let fallback_wi = project_active_work
                            .get(&live.project_id.to_ascii_lowercase())
                            .and_then(|list| {
                                live.work_item_id
                                    .as_deref()
                                    .and_then(|wid| list.iter().find(|(id, _)| id == wid))
                                    .or_else(|| list.first())
                            });
                        MachineActiveAgentDto {
                            project_id: live.project_id.clone(),
                            harness: live.harness.clone(),
                            model: if !live.model.is_empty() {
                                live.model.clone()
                            } else {
                                matched_db.map(|d| d.model.clone()).unwrap_or_default()
                            },
                            status: live.status.clone(),
                            thread_id: Some(live.thread_id.clone()),
                            turn_id: live
                                .turn_id
                                .clone()
                                .or_else(|| matched_db.and_then(|d| d.turn_id.clone())),
                            work_item_id: live
                                .work_item_id
                                .clone()
                                .or_else(|| matched_db.and_then(|d| d.work_item_id.clone()))
                                .or_else(|| fallback_wi.map(|(id, _)| id.clone())),
                            work_title: matched_db
                                .and_then(|d| d.work_title.clone())
                                .or_else(|| fallback_wi.map(|(_, title)| title.clone())),
                            provider_backoff: live
                                .provider_backoff
                                .clone()
                                .or_else(|| matched_db.and_then(|d| d.provider_backoff.clone())),
                        }
                    })
                    .collect()
            } else {
                // Legacy peer without `active_builder_entries`: fall back to deduplicated DB entries.
                db_agents
            };
            let waiting_backoff_count = active_agents
                .iter()
                .filter(|a| a.status == "waiting" || a.provider_backoff.is_some())
                .count();
            let running_agents_count = active_agents.len().saturating_sub(waiting_backoff_count);
            let waiting_count = *waiting_by_node
                .get(&nkey)
                .or_else(|| waiting_by_node.get(&res.node_label.to_ascii_lowercase()))
                .unwrap_or(&0)
                + waiting_backoff_count;
            let available_harnesses = summary
                .map(|s| s.harnesses.clone())
                .filter(|h| !h.is_empty())
                .unwrap_or_else(|| res.active_harnesses.clone());
            // ANV-22: Use THAT machine's own quota probe results (never falsify Arch with Ubuntu's auth!)
            let raw_node_quotas = per_node_quotas
                .get(&res.node_id.to_ascii_lowercase())
                .or_else(|| per_node_quotas.get(&res.node_label.to_ascii_lowercase()))
                .cloned()
                .unwrap_or_default();
            let node_quotas: Vec<_> = raw_node_quotas
                .into_iter()
                .filter(|q| {
                    available_harnesses.is_empty()
                        || q.harnesses.iter().any(|qh| {
                            available_harnesses
                                .iter()
                                .any(|ah| ah.eq_ignore_ascii_case(qh))
                        })
                })
                .collect();
            let ok_quotas: Vec<_> = node_quotas.iter().filter(|q| q.status == "ok").collect();
            let all_quotas_exhausted = !ok_quotas.is_empty()
                && ok_quotas.iter().all(|q| {
                    !q.windows.is_empty()
                        && q.windows.iter().any(|w| w.remaining_percent <= 0.5)
                });
            // AA-009 / ANV-34: Evaluate pressure BEFORE display rounding using exact available %!
            let disk_unavailable_pct = res.canonical_disk_unavailable_percent();
            let disk_available_pct = res.canonical_disk_available_percent();
            let disk_actual_used_pct = res.canonical_disk_actual_used_percent();
            let disk_unavailable_exact = res
                .canonical_disk_available_percent_exact()
                .map(|avail| (100.0 - avail).clamp(0.0, 100.0));
            let pressure_level = compute_pressure_level(
                res.online,
                res.cpu_usage_percent,
                (res.mem_total_mib > 0).then_some(res.mem_used_percent),
                disk_unavailable_exact,
            );
            let effective_busy = running_agents_count.max(combined_host_active_builders);
            let (availability_score, estimated_availability) = compute_availability(
                res.online,
                pressure_level,
                running_agents_count,
                effective_busy,
                waiting_count,
                res.cpu_usage_percent,
                (res.mem_total_mib > 0).then_some(res.mem_used_percent),
                disk_unavailable_exact,
                available_harnesses.len(),
                all_quotas_exhausted,
            );

            machines.push(MachineCapacityDto {
                node_id: res.node_id.clone(),
                node_label: res.node_label.clone(),
                role: res.role.clone(),
                os: summary.map(|s| s.os.clone()).unwrap_or_default(),
                arch: summary.map(|s| s.arch.clone()).unwrap_or_default(),
                environment: summary.map(|s| s.environment.clone()).unwrap_or_default(),
                online: res.online,
                capabilities: summary.map(|s| s.capabilities.clone()).unwrap_or_default(),
                available_harnesses,
                logical_cpus: res.logical_cpus as u32,
                cpu_usage_percent: res.cpu_usage_percent,
                load_avg_1m: res.load_avg_1m,
                mem_total_mib: res.mem_total_mib,
                mem_used_mib: res.mem_used_mib,
                mem_used_percent: (res.mem_total_mib > 0).then_some(res.mem_used_percent),
                disk_total_gib: res.disk_total_gib,
                disk_used_gib: res.disk_used_gib,
                disk_available_gib: res.disk_available_gib,
                disk_used_percent: disk_unavailable_pct,
                disk_actual_used_percent: disk_actual_used_pct,
                disk_available_percent: disk_available_pct,
                disk_reserved_gib: res.canonical_disk_reserved_gib(),
                active_builders_known,
                physical_host_id: res.physical_host_id.clone(),
                physical_host_label: res.physical_host_label.clone(),
                shared_hardware_peers: res.shared_hardware_peers.clone(),
                combined_host_active_builders,
                toolchains,
                pressure_level,
                active_agents,
                waiting_agents_count: waiting_count,
                provider_quotas: node_quotas,
                estimated_availability,
                availability_score,
                error: res.error.clone(),
            });
        }

        let recent_placements = self
            .store()
            .list_recent_placement_decisions(30)
            .unwrap_or_default();

        let sampled_at = chrono::DateTime::parse_from_rfc3339(&resources.sampled_at)
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now());

        Ok(ClusterCapacityReportDto {
            sampled_at,
            machines,
            shared_host_pools: resources.shared_host_pools,
            provider_quotas: quotas.subscriptions,
            recent_placements,
        })
    }

    /// Evaluate cluster machines with unified disk, shared-host, warm-cache, capability, and live
    /// CPU/RAM/builder-load awareness, explain why the chosen machine was selected, persist the
    /// decision, and emit `PlacementDecisionRecorded` (AA-010 / AA-011 / AA-014).
    pub async fn evaluate_and_record_placement(
        &self,
        project_id: Option<&str>,
        work_item_id: Option<&str>,
        message_id: Option<&str>,
        explicit_target: Option<&str>,
        text_hint: &str,
    ) -> PlacementDecisionRecordDto {
        let mut nodes = self.leadership().cluster_node_summaries();
        let res_snap = self.inspect_node_resources(None).await;
        let projects = self.registry().list_projects().await.unwrap_or_default();
        self.apply_telemetry_to_node_summaries(&mut nodes, &res_snap, &projects);

        // Include manifest-inferred toolchains if `project_id` has a local bound workspace (AA-014).
        let mut extra_caps: Vec<String> = Vec::new();
        if let Some(pid_str) = project_id
            && let Some(p) = projects.iter().find(|p| p.id.as_str().eq_ignore_ascii_case(pid_str))
            && let Some(local_path) = p.local_repo_path()
            && local_path.is_dir()
        {
            extra_caps = anvil_workers::workspace_sync::detect_workspace_manifest_toolchains(&local_path);
        }

        let detailed = resolve_node_placement_detailed(
            &nodes,
            explicit_target,
            text_hint,
            project_id,
            &extra_caps,
        );

        let candidates: Vec<PlacementCandidateScoreDto> = detailed
            .candidates
            .iter()
            .map(|c| {
                let res_known = res_snap
                    .nodes
                    .iter()
                    .find(|r| r.node_id.eq_ignore_ascii_case(&c.node.node_id))
                    .is_some_and(|r| r.canonical_active_builders().is_some());
                PlacementCandidateScoreDto {
                    node_id: c.node.node_id.clone(),
                    node_label: c.node.label.clone(),
                    online: c.node.online,
                    eligible: c.eligible,
                    score: c.score,
                    cpu_usage_percent: c.node.telemetry.cpu_used_percent(),
                    mem_used_percent: c.node.telemetry.mem_used_percent(),
                    disk_available_gib: c.node.telemetry.disk_available_gib(),
                    disk_available_percent: c.node.telemetry.disk_available_percent(),
                    active_builders: c.node.telemetry.active_builders,
                    active_builders_known: res_known,
                    combined_host_active_builders: c.node.telemetry.combined_host_active_builders,
                    has_existing_repo: c.has_existing_repo,
                    has_warm_build_cache: c.has_warm_build_cache,
                    rejection_reason: c.rejection_reason.clone(),
                }
            })
            .collect();

        let (chosen_node_id, chosen_node_label) = match &detailed.decision {
            NodePlacementDecision::Explicit { node, .. }
            | NodePlacementDecision::AutoMatched { node, .. }
            | NodePlacementDecision::AutoDefault { node } => {
                (Some(node.node_id.clone()), Some(node.label.clone()))
            }
            NodePlacementDecision::UnsatisfiedRequirement { .. } => (None, None),
        };
        let strategy = detailed.strategy;
        let mut reasons = detailed.reasons;

        if let Some(ref chosen_id) = chosen_node_id
            && let Some(c) = candidates.iter().find(|x| &x.node_id == chosen_id)
            && !reasons.iter().any(|r| r.contains("Capacity on"))
        {
            let cpu_s = c
                .cpu_usage_percent
                .map(|v| format!("{v:.0}%"))
                .unwrap_or_else(|| "n/a".into());
            let mem_s = c
                .mem_used_percent
                .map(|v| format!("{v:.0}%"))
                .unwrap_or_else(|| "n/a".into());
            let disk_s = match (c.disk_available_gib, c.disk_available_percent) {
                (Some(g), Some(p)) => format!("{g:.1} GiB ({p:.1}% free)"),
                (Some(g), None) => format!("{g:.1} GiB free"),
                _ => "n/a".into(),
            };
            reasons.push(format!(
                "Capacity on `{}`: disk {disk_s}, CPU {cpu_s}, RAM {mem_s}, {} active builder(s) ({} on shared host)",
                c.node_label, c.active_builders, c.combined_host_active_builders
            ));
        }

        let decision = PlacementDecisionRecordDto {
            decision_id: format!("place-{}", &Uuid::new_v4().simple().to_string()[..8]),
            project_id: project_id.map(str::to_string),
            work_item_id: work_item_id.map(str::to_string),
            message_id: message_id.map(str::to_string),
            task_summary: truncate_preview(text_hint, 160),
            chosen_node_id,
            chosen_node_label,
            strategy,
            reasons,
            candidates,
            timestamp: Utc::now(),
        };

        let _ = self.store().insert_placement_decision(&decision);
        if self.leadership().is_writable_leader() {
            let _ = self.emit_event(DaemonEvent::PlacementDecisionRecorded {
                decision: decision.clone(),
            });
        }
        decision
    }

    // ========================================================================
    // ANV-24 — Time-Travel Historical Branching
    // ========================================================================

    /// Create a new isolated runtime profile branched from a historical snapshot or event
    /// sequence point so alternative executions never mutate the main profile (`ANV-24`).
    pub async fn branch_from_history(
        &self,
        name: String,
        source_snapshot_id: Option<String>,
        up_to_seq: Option<u64>,
        description: Option<String>,
        switch_immediately: bool,
    ) -> Result<HistoricalBranchResultDto> {
        let clean_name = name.trim();
        if clean_name.is_empty() {
            return Err(RuntimeError::InvalidArgument(
                "branch profile name must not be empty".to_string(),
            ));
        }

        // Case 1: Branch directly from an immutable snapshot
        if let Some(snap_id) = source_snapshot_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let (profile, _catalog) = self
                .create_profile(
                    clean_name.to_string(),
                    description.or_else(|| Some(format!("Time-travel branch from snapshot {snap_id}"))),
                    vec!["branch".to_string(), "time-travel".to_string()],
                    anvil_protocol::ProfileSeedMode::FromSnapshot,
                    None,
                    Some(snap_id.to_string()),
                    switch_immediately,
                )
                .await?;
            return Ok(HistoricalBranchResultDto {
                profile_id: profile.id,
                profile_name: profile.name,
                source_snapshot_id: Some(snap_id.to_string()),
                branched_at_seq: up_to_seq,
                switched: switch_immediately,
                summary: format!(
                    "Branched isolated profile '{}' from snapshot {snap_id}.",
                    clean_name
                ),
            });
        }

        // Case 2: Rewind state genuinely to `up_to_seq` (or clone current state if omitted),
        // fix completeness counts, validate BEFORE persisting, and isolate local git worktrees!
        let _lifecycle = self.lifecycle_lock.lock().await;
        let (active_id, active_name) = self.active_profile_info();
        let mut snap_state = self.export_snapshot_inner().await?;
        let mut isolated_worktrees = 0usize;
        if let Some(cutoff) = up_to_seq {
            snap_state.events.retain(|env| env.cursor.seq <= cutoff);
            let cutoff_ts = snap_state.events.last().map(|e| e.timestamp);
            if let Some(last) = snap_state.events.last() {
                snap_state.seq = last.cursor.seq;
                snap_state.term = last.cursor.term;
            } else {
                snap_state.seq = 0;
            }
            rewind_snapshot_materialized_state(&mut snap_state, cutoff, cutoff_ts);
        }

        // ANV-24: Keep completeness metadata 100% consistent so `switch_profile_locked` ALWAYS passes!
        snap_state.expected_event_count = Some(snap_state.events.len() as u64);
        snap_state.expected_message_count = Some(snap_state.messages_json.len() as u64);
        crate::profiles::verify_snapshot_completeness(&snap_state)?;

        // ANV-24: For bound local git workspaces, create isolated git worktrees so the branched
        // profile runs alternative executions without mutating the main profile's working tree!
        let branch_slug = anvil_workers::sanitize_worktree_slug(clean_name);
        if !branch_slug.is_empty() {
            let branch_name = format!("anvil/branch-{branch_slug}-{}", &Uuid::new_v4().simple().to_string()[..6]);
            for proj_val in &mut snap_state.projects_json {
                let Ok(mut proj) = serde_json::from_value::<anvil_projects::Project>(proj_val.clone()) else {
                    continue;
                };
                if let Some(binding) = proj.properties.git_repo.as_acquired().cloned()
                    && self.is_local_worker_id(binding.worker_id.as_str())
                {
                    let repo_path = std::path::Path::new(&binding.path);
                    if repo_path.join(".git").exists() {
                        let wt_root = self
                            .data_dir()
                            .cloned()
                            .unwrap_or_else(|| std::env::temp_dir().join("anvil-agentd"))
                            .join("branch-worktrees")
                            .join(format!("{}-{}", proj.id, branch_slug));
                        if let Ok(wt) = anvil_workers::create_local_git_worktree(
                            &binding.path,
                            &wt_root,
                            &branch_name,
                            None,
                        )
                        .await
                        {
                            proj.properties.git_repo = anvil_projects::PropertyState::Acquired(
                                anvil_projects::WorkspaceBinding::on_worker(
                                    binding.worker_id.clone(),
                                    wt.path,
                                ),
                            );
                            if let Ok(updated_val) = serde_json::to_value(&proj) {
                                *proj_val = updated_val;
                                isolated_worktrees += 1;
                            }
                        }
                    }
                }
            }
        }

        let worktree_note = if isolated_worktrees > 0 {
            format!(" ({isolated_worktrees} isolated git worktree(s) created)")
        } else {
            String::new()
        };
        let desc = description.unwrap_or_else(|| match up_to_seq {
            Some(seq) => format!("Time-travel branch from '{active_name}' at seq #{seq}{worktree_note}"),
            None => format!("Time-travel branch from '{active_name}'{worktree_note}"),
        });
        let created = self.profiles.create_profile(
            clean_name.to_string(),
            desc.clone(),
            vec!["branch".to_string(), "time-travel".to_string()],
            None,
            Some(active_id),
            snap_state,
        )?;
        if switch_immediately {
            self.switch_profile_locked(&created.id).await?;
        } else {
            let _ = self.emit_event(DaemonEvent::ProfilesCatalogChanged);
        }
        Ok(HistoricalBranchResultDto {
            profile_id: created.id,
            profile_name: created.name,
            source_snapshot_id: None,
            branched_at_seq: up_to_seq,
            switched: switch_immediately,
            summary: desc,
        })
    }
}

/// Rewind materialized snapshot tables to match the historical event log truncated at `cutoff_seq`
/// so time-travel branches start from true historical state rather than live/future state (`ANV-24`).
fn rewind_snapshot_materialized_state(
    snap: &mut anvil_protocol::PeerRuntimeSnapshot,
    cutoff_seq: u64,
    cutoff_ts: Option<chrono::DateTime<Utc>>,
) {
    // 1. Rebuild messages up to cutoff_seq from UserMessageAccepted & OutboundDelivered events
    let mut allowed_msg_ids: BTreeSet<String> = BTreeSet::new();
    let mut allowed_project_ids: BTreeSet<String> = BTreeSet::new();
    let mut latest_work_items: HashMap<(String, String), serde_json::Value> = HashMap::new();
    let mut latest_kb_docs: HashMap<(String, String), (String, String)> = HashMap::new();
    let mut latest_leases: HashMap<String, serde_json::Value> = HashMap::new();
    let mut latest_threads: HashMap<String, serde_json::Value> = HashMap::new();
    let mut latest_goals: HashMap<String, serde_json::Value> = HashMap::new();
    let mut latest_dispatches: HashMap<String, serde_json::Value> = HashMap::new();
    let mut latest_checkpoints: HashMap<String, serde_json::Value> = HashMap::new();
    let mut latest_spans: HashMap<String, serde_json::Value> = HashMap::new();
    let mut latest_interventions: HashMap<String, serde_json::Value> = HashMap::new();
    let mut latest_placements: HashMap<String, serde_json::Value> = HashMap::new();

    for env in &snap.events {
        match &env.event {
            DaemonEvent::UserMessageAccepted { message_id, .. }
            | DaemonEvent::OutboundDelivered { message_id, .. } => {
                allowed_msg_ids.insert(message_id.clone());
            }
            DaemonEvent::ProjectUpserted { project_id, .. } => {
                allowed_project_ids.insert(project_id.clone());
            }
            DaemonEvent::WorkItemChanged {
                project_id,
                work_item_id,
                work_item_json: Some(wj),
                ..
            }
            | DaemonEvent::WorkEvidenceRecorded {
                project_id,
                work_item_id,
                work_item_json: Some(wj),
                ..
            }
            | DaemonEvent::WorkReviewChanged {
                project_id,
                work_item_id,
                work_item_json: Some(wj),
                ..
            }
            | DaemonEvent::WorkAssignmentChanged {
                project_id,
                work_item_id,
                work_item_json: Some(wj),
                ..
            } => {
                latest_work_items.insert((project_id.clone(), work_item_id.clone()), wj.clone());
            }
            DaemonEvent::KbDocWritten {
                project_id,
                slug,
                title,
                content,
                ..
            } => {
                latest_kb_docs.insert(
                    (project_id.clone(), slug.clone()),
                    (title.clone(), content.clone()),
                );
            }
            DaemonEvent::LeaseChanged {
                lease_id,
                lease_json: Some(lj),
                ..
            } => {
                latest_leases.insert(lease_id.clone(), lj.clone());
            }
            DaemonEvent::BuilderThreadChanged {
                thread_id,
                thread_json: Some(tj),
                ..
            } => {
                latest_threads.insert(thread_id.clone(), tj.clone());
            }
            DaemonEvent::GlobalGoalUpdated { goal } => {
                if let Ok(v) = serde_json::to_value(goal) {
                    latest_goals.insert(goal.id.clone(), v);
                }
            }
            DaemonEvent::GoalDispatchUpdated { dispatch } => {
                if let Ok(v) = serde_json::to_value(dispatch) {
                    latest_dispatches.insert(dispatch.id.clone(), v);
                }
            }
            DaemonEvent::ExecutionCheckpointUpdated { checkpoint } => {
                if let Ok(v) = serde_json::to_value(checkpoint) {
                    latest_checkpoints.insert(checkpoint.checkpoint_id.clone(), v);
                }
            }
            DaemonEvent::ExecutionSpanRecorded { span } => {
                if let Ok(v) = serde_json::to_value(span) {
                    latest_spans.insert(span.span_id.clone(), v);
                }
            }
            DaemonEvent::InterventionUpdated { intervention } => {
                if let Ok(v) = serde_json::to_value(intervention) {
                    latest_interventions.insert(intervention.intervention_id.clone(), v);
                }
            }
            DaemonEvent::PlacementDecisionRecorded { decision } => {
                if let Ok(v) = serde_json::to_value(decision) {
                    latest_placements.insert(decision.decision_id.clone(), v);
                }
            }
            _ => {}
        }
    }

    // Filter messages strictly to those accepted/delivered <= cutoff_seq (or created_at <= cutoff_ts)
    snap.messages_json.retain(|m| {
        if let Some(id) = m.get("id").and_then(|v| v.as_str()) {
            if allowed_msg_ids.contains(id) {
                return true;
            }
        }
        if let Some(ts_cut) = cutoff_ts
            && let Some(ts_str) = m.get("timestamp").and_then(|v| v.as_str())
            && let Ok(dt) = chrono::DateTime::parse_from_rfc3339(ts_str)
        {
            return dt.with_timezone(&Utc) <= ts_cut;
        }
        cutoff_seq > 0 && allowed_msg_ids.is_empty()
    });

    if !allowed_project_ids.is_empty() {
        snap.projects_json.retain(|p| {
            p.get("id")
                .and_then(|v| v.as_str())
                .is_some_and(|id| allowed_project_ids.contains(id))
        });
    } else if let Some(ts_cut) = cutoff_ts {
        snap.projects_json.retain(|p| {
            p.get("created_at")
                .and_then(|v| v.as_str())
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .is_none_or(|dt| dt.with_timezone(&Utc) <= ts_cut)
        });
    }

    if !latest_work_items.is_empty() {
        snap.work_items_json = latest_work_items.into_values().collect();
    } else if let Some(ts_cut) = cutoff_ts {
        snap.work_items_json.retain(|w| {
            w.get("created_at")
                .and_then(|v| v.as_str())
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .is_none_or(|dt| dt.with_timezone(&Utc) <= ts_cut)
        });
    }

    if !latest_kb_docs.is_empty() {
        snap.kb_docs = latest_kb_docs
            .into_iter()
            .map(|((project_id, slug), (title, content))| anvil_protocol::ReplicatedKbDoc {
                project_id,
                slug,
                title,
                content,
            })
            .collect();
    }

    if !latest_leases.is_empty() {
        snap.leases_json = latest_leases.into_values().collect();
    } else {
        snap.leases_json.clear();
    }
    if !latest_threads.is_empty() {
        snap.threads_json = latest_threads.into_values().collect();
    } else {
        snap.threads_json.clear();
    }
    snap.global_goals_json = latest_goals.into_values().collect();
    snap.goal_dispatches_json = latest_dispatches.into_values().collect();
    snap.execution_checkpoints_json = latest_checkpoints.into_values().collect();
    snap.execution_spans_json = latest_spans.into_values().collect();
    snap.interventions_json = latest_interventions.into_values().collect();
    snap.placement_decisions_json = latest_placements.into_values().collect();
    snap.pending_replies.retain(|pr| pr.seq <= cutoff_seq);
}

fn parse_shell_exit_code(is_error: bool, output: &str) -> i32 {
    let lower = output.to_ascii_lowercase();
    for marker in ["command exited with code ", "exited with code "] {
        if let Some(idx) = lower.rfind(marker) {
            let tail = output[idx + marker.len()..].trim_start();
            let digits: String = tail
                .chars()
                .enumerate()
                .take_while(|(i, c)| c.is_ascii_digit() || (*i == 0 && *c == '-'))
                .map(|(_, c)| c)
                .collect();
            if let Ok(code) = digits.parse::<i32>() {
                return code;
            }
        }
    }
    if is_error { 1 } else { 0 }
}

fn resolve_truncated_tool_output(output: &str) -> String {
    let lower = output.to_ascii_lowercase();
    if !lower.contains("output was truncated due to being too long") {
        return output.to_string();
    }
    let path_str = output
        .split_whitespace()
        .find_map(|tok| {
            let cleaned = tok.trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '.' | ',' | ')' | ';'));
            if let Some(rest) = cleaned.strip_prefix("file://") {
                rest.starts_with('/').then_some(rest)
            } else if cleaned.starts_with("/home/") || cleaned.starts_with("/tmp/") {
                Some(cleaned)
            } else {
                None
            }
        });
    let Some(path_str) = path_str else {
        return output.to_string();
    };
    let path = std::path::Path::new(path_str);
    if !path.is_file() {
        return output.to_string();
    }
    let Ok(bytes) = std::fs::read(path) else {
        return output.to_string();
    };
    if bytes.is_empty() {
        return output.to_string();
    }
    if bytes.len() <= 460 {
        return String::from_utf8_lossy(&bytes).into_owned();
    }
    let full = String::from_utf8_lossy(&bytes);
    let exit_line = ["command exited with code ", "exited with code "]
        .iter()
        .find_map(|marker| {
            let low = full.to_ascii_lowercase();
            let idx = low.rfind(marker)?;
            let slice = &full[idx..];
            let end = slice.find('\n').unwrap_or(slice.len().min(64));
            Some(slice[..end].trim().to_string())
        });
    let tail_start = bytes.len().saturating_sub(360);
    let tail = String::from_utf8_lossy(&bytes[tail_start..]).trim().to_string();
    if let Some(exit) = exit_line {
        if tail.to_ascii_lowercase().contains(&exit.to_ascii_lowercase()) {
            tail
        } else {
            format!("{exit}\n...\n{tail}")
        }
    } else {
        tail
    }
}

fn is_local_service_curl(cmd_lower: &str) -> bool {
    if !cmd_lower.contains("curl ") {
        return false;
    }
    [
        "127.0.0.1",
        "localhost",
        "[::1]",
        "0.0.0.0",
        "/api/health",
        "/v1/health",
        "/health",
        "/api/state",
    ]
    .iter()
    .any(|needle| cmd_lower.contains(needle))
}

fn extract_command_verification_evidence(
    tool_calls: &[ExecutionToolCallDto],
    harness: &str,
) -> Vec<WorkVerificationEvidence> {
    let mut out = Vec::new();
    let mut passed_kinds: std::collections::HashSet<&'static str> =
        std::collections::HashSet::new();
    for tc in tool_calls.iter().rev() {
        if out.len() >= 3 {
            break;
        }
        let tool_lower = tc.tool_name.to_ascii_lowercase();
        let is_shell = tool_lower.contains("bash")
            || tool_lower.contains("shell")
            || tool_lower.contains("command")
            || tool_lower.contains("exec")
            || tool_lower.contains("terminal");
        if !is_shell {
            continue;
        }
        let cmd = tc.input_summary.trim();
        let cmd_lower = cmd.to_ascii_lowercase();
        let is_test = cmd_lower.contains("cargo test")
            || cmd_lower.contains("npm test")
            || cmd_lower.contains("pnpm test")
            || cmd_lower.contains("pytest")
            || cmd_lower.contains("go test")
            || cmd_lower.contains("vitest")
            || cmd_lower.contains("jest")
            || cmd_lower.contains("playwright");
        let is_local_deploy_probe = is_local_service_curl(&cmd_lower) || cmd_lower.contains("systemctl ");
        let is_build_or_check = cmd_lower.contains("cargo check")
            || cmd_lower.contains("cargo build")
            || cmd_lower.contains("npm run build")
            || cmd_lower.contains("pnpm build")
            || cmd_lower.contains("tsc --noemit")
            || is_local_deploy_probe;
        if !is_test && !is_build_or_check {
            continue;
        }
        let kind: &'static str = if is_test {
            "test_output"
        } else if is_local_deploy_probe {
            "deployment_check"
        } else {
            "command_check"
        };
        let resolved_output = resolve_truncated_tool_output(&tc.output_summary);
        let exit_code = parse_shell_exit_code(tc.is_error, &resolved_output);
        if exit_code == 0 {
            passed_kinds.insert(kind);
        } else if passed_kinds.contains(kind) {
            // Supersede earlier failed retries when a later run of the same check kind passed.
            continue;
        }
        let status = if exit_code == 0 { "passed" } else { "failed" };
        let title = if is_test {
            format!("Automated Test Run ({harness})")
        } else if kind == "deployment_check" {
            format!("Live Runtime / Service Check ({harness})")
        } else {
            format!("Build / Verification Check ({harness})")
        };
        let summary = if resolved_output.trim().is_empty() {
            format!("Executed `{}` ({status})", truncate_preview(cmd, 120))
        } else if exit_code != 0 {
            crate::runtime::diagnostic_preview(&resolved_output)
        } else {
            truncate_preview(&resolved_output, 240)
        };
        let mut ev = WorkVerificationEvidence::new(kind, title, summary, status);
        ev.command = Some(truncate_preview(cmd, 240));
        ev.exit_code = Some(exit_code);
        if !resolved_output.trim().is_empty() {
            ev.observed_behavior = Some(truncate_preview(&resolved_output, 500));
        }
        ev.recorded_by = Some(format!("builder:{harness}"));
        out.push(ev);
    }
    out.reverse();
    out
}

fn contains_exact_id_token(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let nlen = needle.len();
    let is_id_byte = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
    let mut start = 0usize;
    while let Some(rel) = haystack[start..].find(needle) {
        let idx = start + rel;
        let left_ok = idx == 0 || !is_id_byte(bytes[idx - 1]);
        let right_idx = idx + nlen;
        let right_ok = right_idx >= bytes.len() || !is_id_byte(bytes[right_idx]);
        if left_ok && right_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

fn severity_rank(s: InboxSeverity) -> u8 {
    match s {
        InboxSeverity::Critical => 0,
        InboxSeverity::High => 1,
        InboxSeverity::Normal => 2,
        InboxSeverity::Low => 3,
    }
}

fn parse_building_dimensions(building_id: &str) -> (Option<String>, Option<String>, String) {
    if let Some(rest) = building_id.strip_prefix("builder:") {
        let mut parts = rest.splitn(2, ':');
        let pid = parts.next().map(str::to_string);
        let harness = parts.next().map(str::to_string);
        return (pid, harness, "builder".to_string());
    }
    if let Some(pid) = building_id.strip_prefix("project:") {
        return (Some(pid.to_string()), None, "project_manager".to_string());
    }
    match building_id {
        "lane_ops" | "system_ops" => (None, None, "system_ops".to_string()),
        "browser_ops" => (None, None, "browser_ops".to_string()),
        "belt" | "categorizer" => (None, None, "categorizer".to_string()),
        "discovery" => (None, None, "discovery".to_string()),
        "lane_q" | "general_q" => (None, None, "general_q".to_string()),
        "project_question" => (None, None, "project_question".to_string()),
        "lane_unsure" | "lookback" => (None, None, "lookback".to_string()),
        "goal_director" => (None, None, "goal_director".to_string()),
        "quota_strategist" => (None, None, "quota_strategist".to_string()),
        "human_trier" => (None, None, "human_trier".to_string()),
        "artifact_producer" => (None, None, "artifact_producer".to_string()),
        "readonly_pm" => (None, None, "readonly_pm".to_string()),
        "inbox_steward" | "inbox_curator" => (None, None, "inbox_steward".to_string()),
        "outbound_bus" | "outbound_composer" => (None, None, "outbound_composer".to_string()),
        "agent_hall" => (None, None, "specialist".to_string()),
        _ => (None, None, "project_manager".to_string()),
    }
}

fn make_catalog_entry(
    id: &str,
    building_id: &str,
    building_label: &str,
    role_id: &str,
    title: &str,
    category: &str,
    source_crate: &str,
    source_file: &str,
    source_symbol: &str,
    injection_channel: &str,
    summary: &str,
    prompt_text: impl Into<String>,
) -> SystemPromptCatalogEntryDto {
    let prompt_text = prompt_text.into();
    let chars = prompt_text.chars().count();
    SystemPromptCatalogEntryDto {
        id: id.to_string(),
        building_id: building_id.to_string(),
        building_label: building_label.to_string(),
        role_id: role_id.to_string(),
        title: title.to_string(),
        category: category.to_string(),
        source_crate: source_crate.to_string(),
        source_file: source_file.to_string(),
        source_symbol: source_symbol.to_string(),
        injection_channel: injection_channel.to_string(),
        summary: summary.to_string(),
        prompt_text,
        chars,
        estimated_tokens: estimate_tokens(chars),
        is_overridden: false,
        override_version: 0,
        pinned_by_operator: false,
        canonical_baseline: None,
        override_rationale: None,
        override_updated_by: None,
        override_updated_at: None,
    }
}

/// Complete canonical registry of EVERY built-in system prompt, companion sub-agent prompt, and
/// harness contract template in Anvil Agents — sourced verbatim from the exact Rust constants used
/// at runtime so zero drift and zero hidden system prompts are possible.
pub(crate) fn all_builtin_system_prompts() -> Vec<SystemPromptCatalogEntryDto> {
    let default_master_spec = MasterHarnessSpec::parse_or_default(DEFAULT_MASTER_PAIR_SPEC);
    let (master_ref_md, sub_ref_md) =
        split_master_and_subordinate_contract("# Project Stack Contract (Reference)", &default_master_spec);

    vec![
        make_catalog_entry(
            "categorizer",
            "belt",
            "Categorizer (Belt)",
            "categorizer",
            "Cutter & Categorizer System Prompt",
            "core_system_prompt",
            "anvil-categorizer",
            "crates/anvil-categorizer/src/prompt.rs",
            "CATEGORIZER_SYSTEM_PROMPT",
            "system_prompt (core prefix + strict anvil_cut_burst JSON schema)",
            "Segments incoming user chat bursts into typed atomic clauses for deterministic routing.",
            CATEGORIZER_SYSTEM_PROMPT,
        ),
        make_catalog_entry(
            "discovery",
            "belt",
            "Categorizer (Belt) · Project Discovery Sub-Harness",
            "discovery",
            "Read-Only Project Discovery System Prompt",
            "sub_agent_prompt",
            "anvil-categorizer",
            "crates/anvil-categorizer/src/discovery/harness_discoverer.rs",
            "DISCOVERY_SYSTEM_PROMPT",
            "system_prompt (read-only discovery sub-harness)",
            "Locates candidate local project folders read-only via ls/find/grep/inspect_candidate without auto-adopting.",
            DISCOVERY_SYSTEM_PROMPT,
        ),
        make_catalog_entry(
            "general_q",
            "lane_q",
            "General Q AI",
            "general_q",
            "General Q&A Responder System Prompt",
            "core_system_prompt",
            "anvil-categorizer",
            "crates/anvil-categorizer/src/responder.rs",
            "GENERAL_ANSWER_PROMPT",
            "system_prompt (core prefix)",
            "Answers general conceptual questions and cross-project status queries from GlobalProjectContext and archived chats.",
            GENERAL_ANSWER_PROMPT,
        ),
        make_catalog_entry(
            "project_question",
            "lane_q",
            "General Q AI · Project Non-Mutating Q&A",
            "project_question",
            "Project Question Responder System Prompt",
            "sub_agent_prompt",
            "anvil-categorizer",
            "crates/anvil-categorizer/src/responder.rs",
            "PROJECT_QUESTION_PROMPT",
            "system_prompt (project-scoped non-mutating Q&A)",
            "Answers read-only project questions strictly from project summary, stack, and local KB without hallucinating code.",
            PROJECT_QUESTION_PROMPT,
        ),
        make_catalog_entry(
            "lookback",
            "lane_unsure",
            "Lookback ? Clarify",
            "lookback",
            "Clarification & Deep Lookback System Prompt",
            "core_system_prompt",
            "anvil-categorizer",
            "crates/anvil-categorizer/src/responder.rs",
            "CLARIFY_PROMPT",
            "system_prompt (core prefix + optional structured choice JSON)",
            "Formulates crisp plain-text or interactive choice-card clarifications before mutating any project state.",
            CLARIFY_PROMPT,
        ),
        make_catalog_entry(
            "outbound_composer",
            "outbound_bus",
            "Outbound Bus Composer",
            "outbound_composer",
            "Outbound Chat Bus Composer System Prompt",
            "core_system_prompt",
            "anvil-categorizer",
            "crates/anvil-categorizer/src/outbound.rs",
            "OUTBOUND_COMPOSER_PROMPT",
            "system_prompt (strict grounded outbound batch composer)",
            "Coalesces verified structured facts, receipts, blockers, and questions into grounded chat updates.",
            OUTBOUND_COMPOSER_PROMPT,
        ),
        make_catalog_entry(
            "project_manager",
            "project:*",
            "Project Manager (Floor Agent)",
            "project_manager",
            "Project Manager System Prompt",
            "core_system_prompt",
            "anvil-project-manager",
            "crates/anvil-project-manager/src/manager.rs",
            "PROJECT_FLOOR_SYSTEM_PROMPT",
            "system_prompt (stable KV-cacheable core prefix + Composable Contexts)",
            "Coordinates Outside Stack work items, scoped StackLeases, KB stewardship, and builder delegation without editing repo files directly.",
            PROJECT_FLOOR_SYSTEM_PROMPT,
        ),
        make_catalog_entry(
            "readonly_pm",
            "project:*",
            "Project Manager · Read-Only Side-Thread",
            "readonly_pm",
            "Read-Only Project Manager Confer System Prompt",
            "sub_agent_prompt",
            "anvil-project-manager",
            "crates/anvil-project-manager/src/process_context.rs",
            "READONLY_PM_SYSTEM_PROMPT",
            "system_prompt (non-blocking read-only side consultation + Composable Contexts)",
            "Answers specialist agent confer questions using project plinth, stack snapshot, and read-only KB/diff tools without blocking builders.",
            READONLY_PM_SYSTEM_PROMPT,
        ),
        make_catalog_entry(
            "builder_stack_contract",
            "builder:*",
            "Coding Builder Bay",
            "builder",
            "Coding Builder Stack Contract (`stack-contract.md`)",
            "harness_contract",
            "anvil-project-manager",
            "crates/anvil-project-manager/src/manager.rs",
            "build_stack_contract_markdown_for_harness",
            "stack-contract.md (per-harness isolated injection: developerInstructions / --append-system-prompt / before_agent_start)",
            "Dynamically assembled per-project contract carrying lease owned_paths, active/queued work items, Composable Contexts, selected skills, repo AGENTS.md, and KB.",
            "# Coding Builder Stack Contract (`stack-contract.md`)\n\nSelect a tracked project in the Project selector to inspect the exact live rendered `stack-contract.md` injected into its coding builder (`pi`, `codex`, `claude`, `agy`, or `master`).\n\nEvery builder contract is deterministically assembled by `build_stack_contract_markdown_for_harness` from:\n1. Project identity, workspace binding, lease `owned_paths`, and active/queued stack items\n2. Active `Builder`-scoped Composable Contexts (Guardrails, Laws, Guidance)\n3. Attached Skills (`SKILL.md`)\n4. Repository root `AGENTS.md` / `CLAUDE.md` (when ContextPolicy allows)\n5. Prioritized Project Knowledge Base documents",
        ),
        make_catalog_entry(
            "builder_master_bridge",
            "builder:*",
            "Coding Builder Bay · Master Supervisor (`anvil-drive`)",
            "builder_master",
            "Master Paired Builder Supervisor Protocol (`anvil-drive`)",
            "harness_contract",
            "anvil-workers",
            "crates/anvil-workers/src/master_local.rs",
            "split_master_and_subordinate_contract (master_contract)",
            "Master harness stack-contract.md (appended anvil-drive bridge + access mode rule)",
            "Supervises a managed subordinate coding harness over the authenticated Unix-socket `anvil-drive` bridge.",
            master_ref_md,
        ),
        make_catalog_entry(
            "builder_subordinate_bridge",
            "builder:*",
            "Coding Builder Bay · Managed Subordinate",
            "builder_master",
            "Subordinate Coding Builder Execution Role",
            "harness_contract",
            "anvil-workers",
            "crates/anvil-workers/src/master_local.rs",
            "split_master_and_subordinate_contract (subordinate_contract)",
            "Subordinate harness stack-contract.md (Master-only sections stripped)",
            "Clean execution role appended to a paired subordinate harness driven by a Master supervisor.",
            sub_ref_md,
        ),
        make_catalog_entry(
            "specialist",
            "agent_hall",
            "Shared Agent Hall · Specialist Agent",
            "specialist",
            "Floor Specialist Agent Core System Prompt Template",
            "core_system_prompt",
            "anvil-project-manager",
            "crates/anvil-project-manager/src/specialist.rs",
            "SPECIALIST_BASE_SYSTEM_PROMPT_TEMPLATE",
            "system_prompt (populated per AgentProfile + skills + Process Contexts)",
            "Isolated hub-and-spoke read-only specialist harness reporting structured findings and work proposals back to the Project Manager.",
            SPECIALIST_BASE_SYSTEM_PROMPT_TEMPLATE,
        ),
        make_catalog_entry(
            "specialist_web_rules",
            "agent_hall",
            "Shared Agent Hall · Web Research Rules",
            "specialist",
            "Specialist Web & Browser Research Evidence Rules",
            "sub_agent_prompt",
            "anvil-project-manager",
            "crates/anvil-project-manager/src/specialist.rs",
            "SPECIALIST_WEB_RESEARCH_RULES",
            "system_prompt (appended whenever web_search / web_fetch / browser tools are enabled)",
            "Enforces top-down registry prioritization, duplicate-avoidance, primary URL citation, and strict factual grounding.",
            SPECIALIST_WEB_RESEARCH_RULES,
        ),
        make_catalog_entry(
            "specialist_browseros_rules",
            "agent_hall",
            "Shared Agent Hall · BrowserOS neo Etiquette",
            "specialist",
            "Specialist BrowserOS neo MCP Rules",
            "sub_agent_prompt",
            "anvil-project-manager",
            "crates/anvil-project-manager/src/specialist.rs",
            "SPECIALIST_BROWSEROS_RULES",
            "system_prompt (appended whenever live BrowserOS neo MCP tools attach)",
            "Guides session naming, isolated tabs, anti-bot/CAPTCHA refusal, and credential safety on live browser research.",
            SPECIALIST_BROWSEROS_RULES,
        ),
        make_catalog_entry(
            "human_trier",
            "human_trier",
            "Human Trier (Agent Hall)",
            "human_trier",
            "Human Trier Black-Box QA System Prompt",
            "core_system_prompt",
            "anvil-runtime",
            "crates/anvil-runtime/src/human_trier.rs",
            "HUMAN_TRIER_SYSTEM_PROMPT",
            "system_prompt (core prefix + Composable Contexts + profile job_instructions)",
            "Authentic black-box human software tester driving live UIs/CLIs, recording visual/UX observations, and docking feedback at PM.",
            crate::human_trier::HUMAN_TRIER_SYSTEM_PROMPT,
        ),
        make_catalog_entry(
            "artifact_producer",
            "agent_hall",
            "Shared Agent Hall · Artifact Producer",
            "artifact_producer",
            "Repo-Backed Artifact Producer System Prompt",
            "core_system_prompt",
            "anvil-runtime",
            "crates/anvil-runtime/src/artifact_producer.rs",
            "ARTIFACT_PRODUCER_SYSTEM_PROMPT",
            "system_prompt (core prefix + Composable Contexts + backing repo KB)",
            "Produces visually verified videos, motion demos, diagrams, and screenshots using a backing capability repo read-only against client repos.",
            crate::artifact_producer::ARTIFACT_PRODUCER_SYSTEM_PROMPT,
        ),
        make_catalog_entry(
            "system_ops",
            "lane_ops",
            "System Ops & Cluster Gate",
            "system_ops",
            "System Ops & Cluster Gate System Prompt",
            "core_system_prompt",
            "anvil-runtime",
            "crates/anvil-runtime/src/system_ops.rs",
            "SYSTEM_OPS_SYSTEM_PROMPT",
            "system_prompt (core prefix + SystemOps Composable Contexts)",
            "Manages cluster nodes, peer mesh, quotas, host diagnostics, Composable Contexts, Global Scheduler, and browser handoffs.",
            crate::system_ops::SYSTEM_OPS_SYSTEM_PROMPT,
        ),
        make_catalog_entry(
            "browser_ops",
            "lane_ops",
            "System Ops · Browser / CUA Sub-Agent",
            "browser_ops",
            "Computer-Use & Browser Sub-Agent System Prompt",
            "sub_agent_prompt",
            "anvil-runtime",
            "crates/anvil-runtime/src/system_ops.rs",
            "BROWSER_SUBAGENT_SYSTEM_PROMPT_TEMPLATE",
            "system_prompt (ephemeral browser/CUA sub-agent spawned by System Ops)",
            "Executes browser/desktop ops tasks with strict anti-CAPTCHA safety and immediate Live Browser Handoff on login/MFA walls.",
            crate::system_ops::BROWSER_SUBAGENT_SYSTEM_PROMPT_TEMPLATE,
        ),
        make_catalog_entry(
            "goal_director",
            "goal_director",
            "Goal Director AI",
            "goal_director",
            "Goal Director System Prompt",
            "core_system_prompt",
            "anvil-runtime",
            "crates/anvil-runtime/src/goal_director.rs",
            "GOAL_DIRECTOR_SYSTEM_PROMPT",
            "system_prompt (core prefix)",
            "Stewards studio-wide Global Goals (finite milestones and ongoing evergreen initiatives) above individual project stacks.",
            crate::goal_director::GOAL_DIRECTOR_SYSTEM_PROMPT,
        ),
        make_catalog_entry(
            "quota_strategist",
            "quota_strategist",
            "Quota Strategist AI",
            "quota_strategist",
            "Quota Strategist Autopilot System Prompt",
            "core_system_prompt",
            "anvil-runtime",
            "crates/anvil-runtime/src/quota_strategist.rs",
            "QUOTA_STRATEGIST_SYSTEM_PROMPT",
            "system_prompt (core prefix)",
            "Closed-loop weekly quota burn-rate controller steering target-landing intensity, model escalation, QA passes, specialists, and PM review briefs.",
            crate::quota_strategist::QUOTA_STRATEGIST_SYSTEM_PROMPT,
        ),
        make_catalog_entry(
            "probe_categorizer",
            "quota_strategist",
            "Quota Strategist · Router Verification Probe",
            "quota_strategist",
            "Model Proof Probe: Categorizer Strict JSON Router",
            "sub_agent_prompt",
            "anvil-runtime",
            "crates/anvil-runtime/src/quota_strategist.rs",
            "PROBE_CATEGORIZER_SYSTEM_PROMPT",
            "system_prompt (prove_model_for_role categorizer probe + strict JSON schema)",
            "Empirical verification harness proving a candidate model can emit valid StrictCutBurst routing JSON.",
            crate::quota_strategist::PROBE_CATEGORIZER_SYSTEM_PROMPT,
        ),
        make_catalog_entry(
            "probe_communicator",
            "quota_strategist",
            "Quota Strategist · Communicator Verification Probe",
            "quota_strategist",
            "Model Proof Probe: Outbound / Q&A Communicator",
            "sub_agent_prompt",
            "anvil-runtime",
            "crates/anvil-runtime/src/quota_strategist.rs",
            "PROBE_COMMUNICATOR_SYSTEM_PROMPT",
            "system_prompt (prove_model_for_role outbound_composer / lane_q / lane_unsure probe)",
            "Empirical verification harness proving a candidate model preserves exact URLs, codes, and IDs verbatim.",
            crate::quota_strategist::PROBE_COMMUNICATOR_SYSTEM_PROMPT,
        ),
        make_catalog_entry(
            "probe_builder_audit",
            "quota_strategist",
            "Quota Strategist · Builder Verification Probe",
            "quota_strategist",
            "Model Proof Probe: Coding Builder Systems Audit",
            "sub_agent_prompt",
            "anvil-runtime",
            "crates/anvil-runtime/src/quota_strategist.rs",
            "PROBE_BUILDER_AUDIT_SYSTEM_PROMPT",
            "system_prompt (prove_model_for_role project_builder probe)",
            "Empirical verification harness proving a candidate coding model catches real Rust bounds/underflow bugs.",
            crate::quota_strategist::PROBE_BUILDER_AUDIT_SYSTEM_PROMPT,
        ),
        make_catalog_entry(
            "probe_control_plane",
            "quota_strategist",
            "Quota Strategist · Control-Plane Verification Probe",
            "quota_strategist",
            "Model Proof Probe: Multi-Turn Tool-Calling Control Plane",
            "sub_agent_prompt",
            "anvil-runtime",
            "crates/anvil-runtime/src/quota_strategist.rs",
            "PROBE_CONTROL_PLANE_SYSTEM_PROMPT_TEMPLATE",
            "system_prompt (prove_model_for_role multi-turn tool-calling probe)",
            "Empirical verification harness proving a candidate control-plane model reads live tools first and refuses destructive tools.",
            crate::quota_strategist::PROBE_CONTROL_PLANE_SYSTEM_PROMPT_TEMPLATE,
        ),
        make_catalog_entry(
            "decisions_router",
            "belt",
            "Router / Categorizer Belt (System One)",
            "categorizer",
            "System One / Decisions API Router Specification",
            "routing_spec",
            "anvil-categorizer",
            "crates/anvil-categorizer/src/decisions_router.rs",
            "DECISIONS_ROUTER_PROMPT_SPEC",
            "POST /v1beta/decisions (Gemini) or POST /v1/systemone (TypeSafe Jev)",
            "Typed choice/noul questions used when Categorizer runs on Gemini Decisions API (gemini-decision-2 / gemini-decision-1) or TypeSafe Jev (jev-latest) with single-pass routing and automatic LLM escalation.",
            anvil_categorizer::DECISIONS_ROUTER_PROMPT_SPEC,
        ),
        make_catalog_entry(
            "inbox_steward",
            "inbox_steward",
            "Inbox Steward AI",
            "inbox_steward",
            "Inbox Steward AI Curator System Prompt",
            "core_system_prompt",
            "anvil-runtime",
            "crates/anvil-runtime/src/inbox_steward.rs",
            "INBOX_STEWARD_SYSTEM_PROMPT",
            "system_prompt (core prefix + Inbox Laws Composable Contexts)",
            "Event-driven attention curator collapsing duplicate prompts, auto-resolving sibling questions, bundling repetitive items, and enforcing Inbox Laws.",
            crate::inbox_steward::INBOX_STEWARD_SYSTEM_PROMPT,
        ),
        make_catalog_entry(
            "efficiency_architect",
            "efficiency_architect",
            "Efficiency Architect AI",
            "efficiency_architect",
            "Efficiency Architect System Prompt",
            "core_system_prompt",
            "anvil-runtime",
            "crates/anvil-runtime/src/efficiency_architect.rs",
            "EFFICIENCY_ARCHITECT_SYSTEM_PROMPT",
            "system_prompt (live-overridable fleet performance, prompt alignment & anvil-agents self-improvement)",
            "Audits token/cache efficiency, patches misaligned agent prompts under AutonomyEngine bounds, collaborates with System Ops on errors, and docks code fixes onto `anvil-agents`.",
            crate::efficiency_architect::EFFICIENCY_ARCHITECT_SYSTEM_PROMPT,
        ),
        make_catalog_entry(
            "aside_advisor",
            "aside_advisor",
            "Chat Aside Advisor AI",
            "aside_advisor",
            "Chat Aside Advisor System Prompt",
            "core_system_prompt",
            "anvil-runtime",
            "crates/anvil-runtime/src/chat_aside.rs",
            "ASIDE_ADVISOR_SYSTEM_PROMPT",
            "system_prompt (omniscient read-only in-chat side-discussion advisor across Desktop, Mobile & Studio)",
            "Answers operator side-discussions right inside chat with read-only access to live cluster state, quotas, inbox/conflicts, prompts, and codebase/git inspection without mutating state.",
            crate::chat_aside::ASIDE_ADVISOR_SYSTEM_PROMPT,
        ),
    ]
}

fn builtin_prompts_for_role(
    canonical_role: &str,
    _harness_kind: HarnessKind,
) -> Vec<SystemPromptCatalogEntryDto> {
    let all = all_builtin_system_prompts();
    let wanted_ids: &[&str] = match canonical_role {
        "categorizer" => &["categorizer", "decisions_router", "discovery"],
        "discovery" => &["discovery"],
        "general_q" => &["general_q", "project_question"],
        "project_question" => &["project_question"],
        "lookback" => &["lookback"],
        "outbound_composer" => &["outbound_composer"],
        "project_manager" => &["project_manager", "readonly_pm"],
        "readonly_pm" => &["readonly_pm"],
        "builder" => &["builder_stack_contract"],
        "builder_master" => &["builder_stack_contract"],
        "specialist" => &[
            "specialist",
            "specialist_web_rules",
            "specialist_browseros_rules",
        ],
        "human_trier" => &["human_trier"],
        "artifact_producer" => &["artifact_producer"],
        "system_ops" => &["system_ops", "browser_ops"],
        "browser_ops" => &["browser_ops"],
        "goal_director" => &["goal_director"],
        "quota_strategist" => &[
            "quota_strategist",
            "probe_categorizer",
            "probe_communicator",
            "probe_builder_audit",
            "probe_control_plane",
        ],
        "inbox_steward" => &["inbox_steward"],
        "efficiency_architect" => &["efficiency_architect"],
        "aside_advisor" => &["aside_advisor"],
        _ => &["project_manager"],
    };
    wanted_ids
        .iter()
        .filter_map(|id| all.iter().find(|e| e.id == *id).cloned())
        .collect()
}

fn tool_name_to_db_mutation(tool_name: &str) -> Option<(&'static str, &'static str)> {
    match tool_name {
        "add_todo" => Some(("work_items", "insert")),
        "reprioritize_todo" => Some(("work_items", "update_priority")),
        "steer_work" => Some(("work_items", "append_steering")),
        "cancel_todo" => Some(("work_items", "cancel")),
        "sync_work_status" => Some(("work_items", "sync_status")),
        "record_work_evidence" => Some(("work_evidence", "insert")),
        "update_project_summary" | "bind_workspace" | "init_git_workspace" | "dismiss_property"
        | "set_builder_harness" => Some(("projects", "update")),
        "broker_lease" | "negotiate_with_builder" | "feed_builder" => {
            Some(("project_leases", "upsert"))
        }
        "schedule_task" => Some(("scheduled_tasks", "upsert")),
        _ => None,
    }
}

fn describe_route_action(
    action: &anvil_categorizer::RouteAction,
) -> (
    &'static str,
    &'static str,
    String,
    String,
    String,
    Option<String>,
    String,
) {
    use anvil_categorizer::RouteAction;
    match action {
        RouteAction::RegisteredProject {
            project_id, name, ..
        } => (
            "project",
            "registered_project",
            format!("project:{project_id}"),
            name.clone(),
            format!("project:{project_id}"),
            Some(project_id.to_string()),
            format!("Registered project '{name}' ({project_id})"),
        ),
        RouteAction::DiscoveredProjectCandidates { query, candidates, .. } => (
            "general",
            "discovered_project_candidates",
            "global".to_string(),
            "Project Discovery".to_string(),
            "general".to_string(),
            None,
            format!("Found {} candidate(s) for '{query}'", candidates.len()),
        ),
        RouteAction::DelegatedToProjectAgent {
            project_id,
            intent,
            title,
            ..
        } => (
            "project",
            "delegated_to_project_agent",
            format!("project:{project_id}"),
            project_id.to_string(),
            format!("project:{project_id}"),
            Some(project_id.to_string()),
            format!("Delegated [{:?}] '{}' to Project Manager", intent, title),
        ),
        RouteAction::QueuedWork {
            project_id,
            work_item,
        } => (
            "project",
            "queued_work",
            format!("project:{project_id}"),
            project_id.to_string(),
            format!("project:{project_id}"),
            Some(project_id.to_string()),
            format!("Queued {} '{}'", work_item.id, work_item.title),
        ),
        RouteAction::SteeredWork {
            project_id,
            work_item,
            ..
        } => (
            "project",
            "steered_work",
            format!("project:{project_id}"),
            project_id.to_string(),
            format!("project:{project_id}"),
            Some(project_id.to_string()),
            format!("Steered {}", work_item.id),
        ),
        RouteAction::AmendedWork {
            project_id,
            work_item,
        } => (
            "project",
            "amended_work",
            format!("project:{project_id}"),
            project_id.to_string(),
            format!("project:{project_id}"),
            Some(project_id.to_string()),
            format!("Amended {}", work_item.id),
        ),
        RouteAction::CancelledWork {
            project_id,
            work_item,
            reason,
        } => (
            "project",
            "cancelled_work",
            format!("project:{project_id}"),
            project_id.to_string(),
            format!("project:{project_id}"),
            Some(project_id.to_string()),
            format!("Cancelled {}: {}", work_item.id, truncate_preview(reason, 80)),
        ),
        RouteAction::StatusAnswered {
            project_id,
            summary,
        } => (
            "project",
            "status_answered",
            format!("project:{project_id}"),
            project_id.to_string(),
            format!("project:{project_id}"),
            Some(project_id.to_string()),
            truncate_preview(summary, 120),
        ),
        RouteAction::RoutedProjectQuestion {
            project_id,
            question,
        } => (
            "project",
            "routed_project_question",
            format!("project:{project_id}"),
            project_id.to_string(),
            format!("project:{project_id}"),
            Some(project_id.to_string()),
            format!("Project Q&A: {}", truncate_preview(question, 100)),
        ),
        RouteAction::HandledSystemOps { topic, .. } => (
            "system_ops",
            "handled_system_ops",
            "lane_ops".to_string(),
            "System Ops & Cluster Gate".to_string(),
            "system_ops".to_string(),
            None,
            format!("Routed to System Ops: {topic}"),
        ),
        RouteAction::HandledGoalDirector { topic, .. } => (
            "goal_director",
            "handled_goal_director",
            "goal_director".to_string(),
            "Goal Director AI".to_string(),
            "general".to_string(),
            None,
            format!("Routed to Goal Director: {topic}"),
        ),
        RouteAction::HandledQuotaStrategist { topic, .. } => (
            "quota_strategist",
            "handled_quota_strategist",
            "quota_strategist".to_string(),
            "Quota Strategist AI".to_string(),
            "general".to_string(),
            None,
            format!("Routed to Quota Strategist: {topic}"),
        ),
        RouteAction::HandledHumanTrier {
            project_id, topic, ..
        } => (
            "human_trier",
            "handled_human_trier",
            "human_trier".to_string(),
            "Human Trier QA".to_string(),
            project_id
                .as_ref()
                .map(|p| format!("project:{p}"))
                .unwrap_or_else(|| "general".to_string()),
            project_id.as_ref().map(|p| p.to_string()),
            format!("Routed to Human Trier QA: {topic}"),
        ),
        RouteAction::RoutedGeneral { question } => (
            "general",
            "routed_general",
            "lane_q".to_string(),
            "General Q AI".to_string(),
            "general".to_string(),
            None,
            format!("Routed general question: {}", truncate_preview(question, 100)),
        ),
        RouteAction::RoutedUnsure { reason, .. } => (
            "unsure",
            "routed_unsure",
            "lane_unsure".to_string(),
            "? Lookback AI".to_string(),
            "unsure".to_string(),
            None,
            format!("Routed to Deep Lookback / Clarify: {}", truncate_preview(reason, 100)),
        ),
        RouteAction::DroppedFluff { text } => (
            "fluff",
            "dropped_fluff",
            "fluff_bin".to_string(),
            "Fluff Bin".to_string(),
            "fluff".to_string(),
            None,
            format!("Dropped conversational filler: {}", truncate_preview(text, 80)),
        ),
    }
}

fn friendly_building_label(building_id: &str) -> String {
    match building_id {
        "history" => "History Stack & Burst Crate".to_string(),
        "belt" => "Cutter & Categorizer AI".to_string(),
        "router_splitter" => "Deterministic Router Splitter".to_string(),
        "outbound_bus" => "Outbound Chat Bus & Composer AI".to_string(),
        "global" => "Global Project Context".to_string(),
        "scheduler" => "Global Scheduler".to_string(),
        "goal_director" => "Goal Director AI".to_string(),
        "quota_strategist" => "Quota Strategist AI".to_string(),
        "human_trier" => "Human Trier QA Station".to_string(),
        "agent_hall" => "Shared Specialist Agent Hall".to_string(),
        "fluff_bin" => "Cancel / Fluff Bin".to_string(),
        "lane_q" => "General Q AI".to_string(),
        "lane_unsure" => "? Lookback AI".to_string(),
        "lane_ops" => "System Ops & Cluster Gate".to_string(),
        "browser_ops" => "System Ops · Browser/CUA Sub-Agent".to_string(),
        "discovery" => "Project Discovery Sub-Harness".to_string(),
        "project_question" => "Project Non-Mutating Q&A".to_string(),
        "artifact_producer" => "Artifact Producer (Agent Hall)".to_string(),
        "inbox_steward" => "Inbox Steward AI".to_string(),
        "readonly_pm" => "Read-Only PM Side-Thread".to_string(),
        "cluster_mesh" => "Cluster Mesh Pad".to_string(),
        "contexts_hub" => "Composable Contexts & Laws Deck".to_string(),
        other => other.to_string(),
    }
}

fn compute_pressure_level(
    online: bool,
    cpu: Option<f64>,
    mem: Option<f64>,
    disk: Option<f64>,
) -> MachinePressureLevel {
    if !online {
        return MachinePressureLevel::Offline;
    }
    let max_metric = [cpu, mem, disk]
        .into_iter()
        .flatten()
        .fold(0.0f64, f64::max);
    if max_metric >= 92.0 {
        MachinePressureLevel::Critical
    } else if max_metric >= 80.0 {
        MachinePressureLevel::High
    } else if max_metric >= 60.0 {
        MachinePressureLevel::Elevated
    } else {
        MachinePressureLevel::Healthy
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_availability(
    online: bool,
    pressure: MachinePressureLevel,
    node_active_builders: usize,
    effective_active_builders: usize,
    waiting_count: usize,
    cpu: Option<f64>,
    mem: Option<f64>,
    disk_unavailable_pct: Option<f64>,
    available_harnesses_count: usize,
    all_quotas_exhausted: bool,
) -> (u32, String) {
    if !online {
        return (0, "Offline".to_string());
    }
    if available_harnesses_count == 0 {
        return (0, "No builder harnesses available".to_string());
    }
    let mut score = 100i32;
    if let Some(c) = cpu {
        score -= (c * 0.40) as i32;
    }
    if let Some(m) = mem {
        score -= (m * 0.30) as i32;
    }
    if let Some(d) = disk_unavailable_pct {
        if d >= 92.0 {
            score -= 65;
        } else if d >= 80.0 {
            score -= 32;
        } else if d >= 65.0 {
            score -= 12;
        }
    }
    score -= (effective_active_builders as i32) * 18;
    score -= (waiting_count as i32) * 4;
    if all_quotas_exhausted {
        score = score.min(15);
    }
    match pressure {
        MachinePressureLevel::Critical => score = score.min(20),
        MachinePressureLevel::High => score = score.min(50),
        _ => {}
    }
    let clamped = score.clamp(5, 100) as u32;
    let active_summary = if effective_active_builders > node_active_builders {
        format!("{node_active_builders} local, {effective_active_builders} host pool")
    } else {
        format!("{node_active_builders} active")
    };
    let label = if all_quotas_exhausted {
        format!("Quota exhausted ({active_summary})")
    } else {
        match pressure {
            MachinePressureLevel::Critical => {
                format!("Constrained (critical resource pressure; {active_summary})")
            }
            MachinePressureLevel::High => {
                format!("Busy / high pressure (~5m; {active_summary}, {waiting_count} waiting)")
            }
            _ if effective_active_builders == 0 => "Available now".to_string(),
            _ => format!(
                "~{}m ({active_summary}, {waiting_count} waiting)",
                (effective_active_builders * 2 + waiting_count).max(1)
            ),
        }
    };
    (clamped, label)
}

#[cfg(test)]
mod prompt_transparency_tests {
    use super::*;

    #[test]
    fn every_system_prompt_in_application_is_exposed_verbatim_with_exact_provenance() {
        let entries = all_builtin_system_prompts();
        let expected_ids = [
            "categorizer",
            "decisions_router",
            "discovery",
            "general_q",
            "project_question",
            "lookback",
            "outbound_composer",
            "project_manager",
            "readonly_pm",
            "builder_stack_contract",
            "builder_master_bridge",
            "builder_subordinate_bridge",
            "specialist",
            "specialist_web_rules",
            "specialist_browseros_rules",
            "human_trier",
            "artifact_producer",
            "system_ops",
            "browser_ops",
            "goal_director",
            "quota_strategist",
            "probe_categorizer",
            "probe_communicator",
            "probe_builder_audit",
            "probe_control_plane",
            "inbox_steward",
            "efficiency_architect",
            "aside_advisor",
        ];
        assert_eq!(
            entries.len(),
            expected_ids.len(),
            "prompt catalog count must cover every built-in prompt"
        );
        for wanted in expected_ids {
            let entry = entries
                .iter()
                .find(|e| e.id == wanted)
                .unwrap_or_else(|| panic!("missing system prompt `{wanted}` from catalog"));
            assert!(
                entry.prompt_text.len() >= 150,
                "prompt `{wanted}` looks truncated or placeholder ({} bytes)",
                entry.prompt_text.len()
            );
            assert!(
                !entry.source_file.is_empty() && !entry.source_symbol.is_empty(),
                "prompt `{wanted}` missing source provenance"
            );
            assert!(
                !entry.injection_channel.is_empty(),
                "prompt `{wanted}` missing injection channel"
            );
            assert_eq!(entry.chars, entry.prompt_text.chars().count());
        }

        // Verify exact verbatim equality against canonical crate constants (zero drift).
        let find = |id: &str| entries.iter().find(|e| e.id == id).unwrap().prompt_text.as_str();
        assert_eq!(find("categorizer"), CATEGORIZER_SYSTEM_PROMPT);
        assert_eq!(find("discovery"), DISCOVERY_SYSTEM_PROMPT);
        assert_eq!(find("general_q"), GENERAL_ANSWER_PROMPT);
        assert_eq!(find("project_question"), PROJECT_QUESTION_PROMPT);
        assert_eq!(find("lookback"), CLARIFY_PROMPT);
        assert_eq!(find("outbound_composer"), OUTBOUND_COMPOSER_PROMPT);
        assert_eq!(find("project_manager"), PROJECT_FLOOR_SYSTEM_PROMPT);
        assert_eq!(find("readonly_pm"), READONLY_PM_SYSTEM_PROMPT);
        assert_eq!(find("human_trier"), crate::human_trier::HUMAN_TRIER_SYSTEM_PROMPT);
        assert_eq!(
            find("artifact_producer"),
            crate::artifact_producer::ARTIFACT_PRODUCER_SYSTEM_PROMPT
        );
        assert_eq!(find("system_ops"), crate::system_ops::SYSTEM_OPS_SYSTEM_PROMPT);
        assert_eq!(
            find("browser_ops"),
            crate::system_ops::BROWSER_SUBAGENT_SYSTEM_PROMPT_TEMPLATE
        );
        assert_eq!(
            find("goal_director"),
            crate::goal_director::GOAL_DIRECTOR_SYSTEM_PROMPT
        );
        assert_eq!(
            find("quota_strategist"),
            crate::quota_strategist::QUOTA_STRATEGIST_SYSTEM_PROMPT
        );
        assert_eq!(
            find("probe_categorizer"),
            crate::quota_strategist::PROBE_CATEGORIZER_SYSTEM_PROMPT
        );
        assert_eq!(
            find("probe_communicator"),
            crate::quota_strategist::PROBE_COMMUNICATOR_SYSTEM_PROMPT
        );
        assert_eq!(
            find("probe_builder_audit"),
            crate::quota_strategist::PROBE_BUILDER_AUDIT_SYSTEM_PROMPT
        );
        assert_eq!(
            find("probe_control_plane"),
            crate::quota_strategist::PROBE_CONTROL_PLANE_SYSTEM_PROMPT_TEMPLATE
        );
        assert_eq!(
            find("inbox_steward"),
            crate::inbox_steward::INBOX_STEWARD_SYSTEM_PROMPT
        );
        assert_eq!(
            find("efficiency_architect"),
            crate::efficiency_architect::EFFICIENCY_ARCHITECT_SYSTEM_PROMPT
        );
        assert_eq!(
            find("aside_advisor"),
            crate::chat_aside::ASIDE_ADVISOR_SYSTEM_PROMPT
        );
    }
}

#[tokio::test]
async fn agent_hall_debug_keeps_external_model_on_running_and_failed_spans() {
    let dir = std::env::temp_dir().join(format!("hall-span-{}", uuid::Uuid::new_v4()));
    let rt = AnvilRuntime::start(crate::AnvilRuntimeConfig {
        data_dir: Some(dir.clone()),
        enable_live_llm: false,
        ..Default::default()
    })
    .await
    .unwrap();
    for status in ["running", "failed"] {
        rt.record_categorizer_span(&CategorizerEvent::SpecialistAgentUpdated {
            call_id: Some("run-1".into()),
            requested_model: Some("gemini-4-neon-xhigh".into()),
            project_id: "sample".into(),
            profile_id: "tester".into(),
            profile_name: "Tester".into(),
            trigger: "test".into(),
            access: "read_only".into(),
            status: status.into(),
            target_harness: Some("agy".into()),
            skills: vec![],
            summary: status.into(),
            findings: vec![],
            model: (status == "running").then(|| "agy:gemini-4-neon-xhigh".into()),
            input_tokens: 0,
            output_tokens: 0,
        });
        let snapshot = rt
            .inspect_building_execution("agent_hall", 10)
            .await
            .unwrap();
        let span = snapshot
            .active_span
            .as_ref()
            .or(snapshot.recent_spans.first())
            .unwrap();
        assert_eq!(span.status, status);
        assert_eq!(span.harness.as_deref(), Some("agy"));
        assert_eq!(span.model, "agy:gemini-4-neon-xhigh");
        assert_eq!(snapshot.current_model.as_deref(), Some(span.model.as_str()));
    }
    rt.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(test)]
mod phase1_evidence_tests {
    use super::*;

    fn mk_call(id: &str, cmd: &str, output: &str, is_error: bool) -> ExecutionToolCallDto {
        ExecutionToolCallDto {
            tool_call_id: id.to_string(),
            tool_name: "bash".to_string(),
            input_summary: cmd.to_string(),
            output_summary: output.to_string(),
            is_error,
            duration_ms: 100,
            started_at: Utc::now(),
            finished_at: Some(Utc::now()),
        }
    }

    #[test]
    fn parses_real_exit_code_even_when_tool_is_error_is_false() {
        let calls = vec![mk_call(
            "t1",
            "cargo test --workspace",
            "Command exited with code 101.\nCommand output: test foo ... FAILED",
            false,
        )];
        let ev = extract_command_verification_evidence(&calls, "agy");
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].kind, "test_output");
        assert_eq!(ev[0].status, "failed");
        assert_eq!(ev[0].exit_code, Some(101));
    }

    #[test]
    fn failed_command_evidence_preserves_multiline_errors_and_marks_overflow() {
        let cause = format!(
            "cargo test failed\n{}\n原因: fixture missing",
            "λ".repeat(500)
        );
        for output in [cause.clone(), "🧰".repeat(5000)] {
            let call = mk_call("t1", "cargo test", &output, true);
            let ev = extract_command_verification_evidence(&[call], "codex");
            if output == cause {
                assert_eq!(ev[0].summary, cause);
            } else {
                assert_eq!(ev[0].summary.chars().count(), 4096);
                assert!(ev[0].summary.ends_with('…'));
            }
        }
    }

    #[test]
    fn later_passing_check_supersedes_earlier_failed_attempt_of_same_kind() {
        let calls = vec![
            mk_call(
                "t1",
                "cargo test --workspace",
                "Command exited with code 101.\nFAILED",
                false,
            ),
            mk_call(
                "t2",
                "cargo test --workspace",
                "Command exited with code 0.\ntest result: ok. 85 passed",
                false,
            ),
        ];
        let ev = extract_command_verification_evidence(&calls, "agy");
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].status, "passed");
        assert_eq!(ev[0].exit_code, Some(0));
    }

    #[test]
    fn ignores_external_curl_probes_and_keeps_local_health_check() {
        let calls = vec![
            mk_call(
                "t1",
                "curl -sS https://data.humdata.org/api/3/action/package_show",
                "Command exited with code 0.\n{\"success\":true}",
                false,
            ),
            mk_call(
                "t2",
                "curl -sf http://127.0.0.1:8091/api/health",
                "Command exited with code 0.\n{\"ok\":true}",
                false,
            ),
        ];
        let ev = extract_command_verification_evidence(&calls, "agy");
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].kind, "deployment_check");
        assert!(ev[0].command.as_deref().unwrap_or("").contains("127.0.0.1:8091"));
    }

    #[test]
    fn resolves_truncated_agy_output_stub_from_readable_file() {
        let tmp = std::env::temp_dir().join(format!("anvil-trunc-test-{}.txt", uuid::Uuid::new_v4()));
        let content = format!(
            "Command exited with code 0.\n{}\ntest result: ok. 42 passed; 0 failed",
            "x".repeat(2000)
        );
        std::fs::write(&tmp, &content).unwrap();
        let stub = format!(
            "The tool's output was truncated due to being too long. You can find the full output in a file at file://{}",
            tmp.display()
        );
        let calls = vec![mk_call("t1", "cargo test -p sample", &stub, false)];
        let ev = extract_command_verification_evidence(&calls, "agy");
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].status, "passed");
        assert_eq!(ev[0].exit_code, Some(0));
        assert!(ev[0]
            .observed_behavior
            .as_deref()
            .unwrap_or("")
            .contains("42 passed"));
    }

    struct RecordingMockAdapter {
        worker_id: WorkerId,
        harness: HarnessKind,
        events_tx: tokio::sync::broadcast::Sender<anvil_workers::CanonicalThreadEvent>,
        raw_tx: tokio::sync::broadcast::Sender<anvil_workers::RawHarnessEmit>,
        launch_scopes: std::sync::Arc<std::sync::Mutex<Vec<anvil_workers::BuilderLaunchScope>>>,
        dispatches: std::sync::Arc<std::sync::Mutex<Vec<(ProjectId, DispatchMode, String)>>>,
        shutdown_count: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        fail_dispatch: std::sync::Arc<std::sync::atomic::AtomicBool>,
        next_thread_id: String,
    }

    impl RecordingMockAdapter {
        fn new(worker_id: WorkerId, harness: HarnessKind, next_thread_id: &str) -> Self {
            let (events_tx, _) = tokio::sync::broadcast::channel(16);
            let (raw_tx, _) = tokio::sync::broadcast::channel(16);
            Self {
                worker_id,
                harness,
                events_tx,
                raw_tx,
                launch_scopes: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                dispatches: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                shutdown_count: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                fail_dispatch: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                next_thread_id: next_thread_id.to_string(),
            }
        }
    }

    #[async_trait::async_trait]
    impl anvil_workers::WorkerHarnessAdapter for RecordingMockAdapter {
        fn worker_id(&self) -> &WorkerId {
            &self.worker_id
        }

        fn harness_kind(&self) -> HarnessKind {
            self.harness
        }

        fn capabilities(&self) -> anvil_workers::HarnessCapabilities {
            anvil_workers::HarnessCapabilities {
                harness_kind: self.harness,
                transport: "mock".into(),
                contract_injection: "mock".into(),
                native_follow_up_queue: false,
                supports_mid_turn_steer: false,
                native_plan_stream: false,
                side_thread_strategy: "mock".into(),
                default_model: "mock".into(),
                persist_external_sessions: None,
            }
        }

        async fn verify_workspace(
            &self,
            _path: &str,
        ) -> anvil_workers::Result<anvil_workers::WorkspaceCheckResult> {
            unimplemented!()
        }

        async fn inspect_workspace_diff(
            &self,
            _path: &str,
        ) -> anvil_workers::Result<anvil_workers::WorkspaceEvidence> {
            unimplemented!()
        }

        async fn init_git_workspace(
            &self,
            _path: &str,
        ) -> anvil_workers::Result<anvil_projects::WorkspaceBinding> {
            unimplemented!()
        }

        async fn sync_stack_contract(
            &self,
            _project_id: &ProjectId,
            _contract: &str,
        ) -> anvil_workers::Result<()> {
            Ok(())
        }

        async fn configure_launch_scope(
            &self,
            _project_id: &ProjectId,
            scope: anvil_workers::BuilderLaunchScope,
        ) -> anvil_workers::Result<()> {
            self.launch_scopes.lock().unwrap().push(scope);
            Ok(())
        }

        async fn consult_side_thread(
            &self,
            _binding: &anvil_projects::WorkspaceBinding,
            _model: &str,
            _prompt: &str,
        ) -> anvil_workers::Result<String> {
            Ok(String::new())
        }

        async fn discover_external_sessions(
            &self,
            _project_id: &ProjectId,
            _binding: &anvil_projects::WorkspaceBinding,
            _max_sessions: usize,
        ) -> anvil_workers::Result<Vec<anvil_workers::ExternalSessionSummary>> {
            Ok(Vec::new())
        }

        async fn ensure_managed_thread(
            &self,
            project_id: &ProjectId,
            _binding: &anvil_projects::WorkspaceBinding,
            model: &str,
        ) -> anvil_workers::Result<anvil_projects::TrackedThread> {
            let mut thr = anvil_projects::TrackedThread::new_managed(
                self.next_thread_id.clone(),
                project_id.clone(),
                self.worker_id.clone(),
                self.harness,
                format!("sess-{}", self.next_thread_id),
                model,
            );
            thr.status = ThreadStatus::Busy;
            Ok(thr)
        }

        async fn dispatch(
            &self,
            project_id: &ProjectId,
            mode: DispatchMode,
            message: &str,
        ) -> anvil_workers::Result<String> {
            self.dispatches
                .lock()
                .unwrap()
                .push((project_id.clone(), mode, message.to_string()));
            if self.fail_dispatch.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(anvil_workers::WorkerError::Process(
                    "injected direct dispatch failure".to_string(),
                ));
            }
            Ok("dispatched".to_string())
        }

        async fn abort(&self, _project_id: &ProjectId) -> anvil_workers::Result<()> {
            Ok(())
        }

        async fn thread_snapshot(
            &self,
            _project_id: &ProjectId,
        ) -> anvil_workers::Result<Option<anvil_workers::ThreadSnapshot>> {
            Ok(None)
        }

        async fn take_delta_since_last_check(
            &self,
            _project_id: &ProjectId,
        ) -> anvil_workers::Result<Option<(String, anvil_workers::ThreadSnapshot)>> {
            Ok(None)
        }

        async fn clear_queue(&self, _project_id: &ProjectId) -> anvil_workers::Result<()> {
            Ok(())
        }

        fn subscribe(
            &self,
        ) -> tokio::sync::broadcast::Receiver<anvil_workers::CanonicalThreadEvent> {
            self.events_tx.subscribe()
        }

        fn subscribe_raw(
            &self,
        ) -> tokio::sync::broadcast::Receiver<anvil_workers::RawHarnessEmit> {
            self.raw_tx.subscribe()
        }

        async fn shutdown_project(&self, _project_id: &ProjectId) -> anvil_workers::Result<()> {
            self.shutdown_count
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
    }

    #[tokio::test]
    async fn wi67_t01_checkpoint_preserves_readonly_lease_isolation_and_refuses_legacy_escalation() {
        let dir = std::env::temp_dir().join(format!(
            "anvil-wi67-t01-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let _ = std::process::Command::new("git")
            .args(["init"])
            .current_dir(&repo)
            .output();

        let rt = AnvilRuntime::start(crate::runtime::AnvilRuntimeConfig {
            data_dir: Some(dir.clone()),
            node_id: Some("node-t01".to_string()),
            enable_live_llm: false,
            ..Default::default()
        })
        .await
        .unwrap();

        let local_wid = WorkerId::new("node-t01");
        let ro_adapter = std::sync::Arc::new(RecordingMockAdapter::new(
            local_wid.clone(),
            HarnessKind::Codex,
            "thr-ro-resumed",
        ));
        let rw_adapter = std::sync::Arc::new(RecordingMockAdapter::new(
            local_wid.clone(),
            HarnessKind::Claude,
            "thr-rw-sibling",
        ));
        rt.workers().register(ro_adapter.clone()).await;
        rt.workers().register(rw_adapter.clone()).await;

        let pid = ProjectId::new("proj-t01");
        let mut proj = anvil_projects::Project::new(pid.clone(), "Proj T01");
        proj.properties.preferred_harness = HarnessKind::Claude;
        proj.properties.preferred_model = "claude-opus-5-6".to_string();
        rt.registry().register_project(proj).await.unwrap();
        rt.registry()
            .bind_workspace(
                &pid,
                anvil_projects::WorkspaceBinding::on_worker(
                    local_wid.clone(),
                    repo.to_string_lossy().to_string(),
                ),
            )
            .await
            .unwrap();

        let wi_ro = rt
            .registry()
            .enqueue(
                &pid,
                anvil_projects::NewWorkItem::new("Read-only review", "Audit crates/anvil-runtime"),
            )
            .await
            .unwrap();
        let wi_rw = rt
            .registry()
            .enqueue(
                &pid,
                anvil_projects::NewWorkItem::new("Sibling UI work", "Implement Studio fix"),
            )
            .await
            .unwrap();

        // Register threads and concurrent ReadOnly (Codex) + ReadWrite (Claude) leases.
        let mut thr_ro = anvil_projects::TrackedThread::new_managed(
            "thr-ro-orig",
            pid.clone(),
            local_wid.clone(),
            HarnessKind::Codex,
            "sess-ro",
            "gpt-5.4",
        );
        thr_ro.status = ThreadStatus::Busy;
        rt.registry().upsert_thread(thr_ro).await.unwrap();

        let mut thr_rw = anvil_projects::TrackedThread::new_managed(
            "thr-rw-sibling",
            pid.clone(),
            local_wid.clone(),
            HarnessKind::Claude,
            "sess-rw",
            "claude-opus-5-6",
        );
        thr_rw.status = ThreadStatus::Busy;
        rt.registry().upsert_thread(thr_rw).await.unwrap();

        let ro_lease = anvil_projects::StackLease::new(
            "lease-ro-orig",
            pid.clone(),
            "thr-ro-orig",
            local_wid.clone(),
            HarnessKind::Codex,
            1,
            vec![wi_ro.id.clone()],
        )
        .with_access(anvil_projects::LeaseAccess::ReadOnly)
        .with_owned_paths(["crates/anvil-runtime/**"])
        .with_role("reviewer")
        .with_context_policy(anvil_projects::ContextPolicy::ProjectOnly)
        .with_skills(["audit-skill"]);
        rt.registry().upsert_lease(ro_lease).await.unwrap();

        let rw_lease = anvil_projects::StackLease::new(
            "lease-rw-sibling",
            pid.clone(),
            "thr-rw-sibling",
            local_wid.clone(),
            HarnessKind::Claude,
            1,
            vec![wi_rw.id.clone()],
        )
        .with_access(anvil_projects::LeaseAccess::ReadWrite)
        .with_owned_paths(["apps/excalidraw-bridge/**"])
        .with_role("frontend");
        rt.registry().upsert_lease(rw_lease).await.unwrap();

        // Capture checkpoint for the ReadOnly thread.
        let cp = rt
            .capture_execution_checkpoint("proj-t01", Some("thr-ro-orig"), "manual_checkpoint")
            .await
            .unwrap();
        assert_eq!(cp.lease_id.as_deref(), Some("lease-ro-orig"));
        assert_eq!(cp.lease_access.as_deref(), Some("read_only"));
        assert_eq!(cp.lease_owned_paths, vec!["crates/anvil-runtime/**".to_string()]);
        assert_eq!(cp.lease_role.as_deref(), Some("reviewer"));
        assert_eq!(cp.lease_context_policy.as_deref(), Some("project_only"));
        assert_eq!(cp.lease_skills, vec!["audit-skill".to_string()]);
        assert_eq!(cp.work_item_ids, vec![wi_ro.id.to_string()]);

        // Resume the ReadOnly checkpoint.
        let res = rt
            .resume_from_checkpoint(&cp.checkpoint_id, None, None, None, None)
            .await
            .unwrap();
        assert_eq!(res.checkpoint.status, "resumed");
        assert_eq!(res.checkpoint.resumed_thread_id.as_deref(), Some("thr-ro-resumed"));
        assert!(res.checkpoint.resumed_lease_id.is_some());

        // Assert ReadOnly launch scope was strictly preserved.
        let scopes = ro_adapter.launch_scopes.lock().unwrap().clone();
        assert_eq!(scopes.len(), 1);
        assert_eq!(scopes[0].access, anvil_projects::LeaseAccess::ReadOnly);
        assert_eq!(scopes[0].owned_paths, vec!["crates/anvil-runtime/**".to_string()]);
        assert_eq!(scopes[0].context_policy, anvil_projects::ContextPolicy::ProjectOnly);
        assert_eq!(scopes[0].skills, vec!["audit-skill".to_string()]);

        // Assert sibling ReadWrite builder was NEVER shut down and its lease remains Active!
        assert_eq!(
            rw_adapter
                .shutdown_count
                .load(std::sync::atomic::Ordering::SeqCst),
            0,
            "sibling ReadWrite adapter must NOT be shut down"
        );
        let active_leases = rt.registry().list_active_leases(&pid).await.unwrap();
        let sibling = active_leases
            .iter()
            .find(|l| l.lease_id == "lease-rw-sibling")
            .expect("sibling ReadWrite lease must remain active");
        assert_eq!(sibling.access, anvil_projects::LeaseAccess::ReadWrite);
        assert_eq!(sibling.claimed_work_ids, vec![wi_rw.id.clone()]);

        // Assert replacement ReadOnly lease preserves access, owned_paths, claimed_work_ids, and actual thread_id!
        let replacement = active_leases
            .iter()
            .find(|l| Some(l.lease_id.as_str()) == res.checkpoint.resumed_lease_id.as_deref())
            .expect("replacement lease must be active");
        assert_eq!(replacement.access, anvil_projects::LeaseAccess::ReadOnly);
        assert_eq!(replacement.owned_paths, vec!["crates/anvil-runtime/**".to_string()]);
        assert_eq!(replacement.claimed_work_ids, vec![wi_ro.id.clone()]);
        assert_eq!(replacement.thread_id, "thr-ro-resumed");
        assert_eq!(replacement.role.as_deref(), Some("reviewer"));

        // Assert legacy checkpoint lacking scope metadata is refused (no silent ReadWrite escalation).
        let mut legacy_cp = cp.clone();
        legacy_cp.checkpoint_id = "cp-legacy-unscoped".to_string();
        legacy_cp.lease_id = None;
        legacy_cp.lease_access = None;
        legacy_cp.lease_owned_paths.clear();
        rt.store().upsert_execution_checkpoint(&legacy_cp).unwrap();
        let legacy_err = rt
            .resume_from_checkpoint("cp-legacy-unscoped", None, None, None, None)
            .await
            .unwrap_err();
        assert!(
            matches!(legacy_err, RuntimeError::Conflict(_)),
            "legacy unscoped checkpoint must be rejected with Conflict, got: {legacy_err:?}"
        );
        assert_eq!(
            rw_adapter
                .shutdown_count
                .load(std::sync::atomic::Ordering::SeqCst),
            0
        );

        rt.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn wi67_t02_global_pause_rejects_checkpoint_resume_and_direct_launches_with_zero_side_effects() {
        let dir = std::env::temp_dir().join(format!(
            "anvil-wi67-t02-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();

        let rt = AnvilRuntime::start(crate::runtime::AnvilRuntimeConfig {
            data_dir: Some(dir.clone()),
            node_id: Some("node-t02".to_string()),
            enable_live_llm: false,
            ..Default::default()
        })
        .await
        .unwrap();

        let local_wid = WorkerId::new("node-t02");
        let adapter = std::sync::Arc::new(RecordingMockAdapter::new(
            local_wid.clone(),
            HarnessKind::Codex,
            "thr-t02-new",
        ));
        rt.workers().register(adapter.clone()).await;

        let pid = ProjectId::new("proj-t02");
        let mut proj = anvil_projects::Project::new(pid.clone(), "Proj T02");
        proj.properties.preferred_harness = HarnessKind::Codex;
        proj.properties.preferred_model = "gpt-5.4".to_string();
        rt.registry().register_project(proj).await.unwrap();
        let binding = anvil_projects::WorkspaceBinding::on_worker(
            local_wid.clone(),
            repo.to_string_lossy().to_string(),
        );
        rt.registry().bind_workspace(&pid, binding.clone()).await.unwrap();

        let wi = rt
            .registry()
            .enqueue(
                &pid,
                anvil_projects::NewWorkItem::new("Paused work", "Do not run while globally paused"),
            )
            .await
            .unwrap();
        let lease = anvil_projects::StackLease::new(
            "lease-t02",
            pid.clone(),
            "thr-t02",
            local_wid.clone(),
            HarnessKind::Codex,
            1,
            vec![wi.id.clone()],
        )
        .with_access(anvil_projects::LeaseAccess::ReadWrite);
        rt.registry().upsert_lease(lease).await.unwrap();

        let cp = rt
            .capture_execution_checkpoint("proj-t02", Some("thr-t02"), "manual_checkpoint")
            .await
            .unwrap();

        // Activate Global Pause All (without aborting so we can assert zero side effects on resume attempt).
        rt.pause_all(Some("hold".to_string()), Some("operator".to_string()), false)
            .await
            .unwrap();
        assert!(rt.is_globally_paused());
        assert!(rt.workers().is_globally_paused());
        assert!(
            rt.registry()
                .get_project(&pid)
                .await
                .unwrap()
                .unwrap()
                .properties
                .builder_paused
        );

        // Invoke ResumeFromCheckpoint via RPC -> MUST return WireErrorCode::Conflict with ZERO side effects!
        let frame = rt
            .execute_request(
                anvil_protocol::ClientRequestFrame {
                    request_id: "req-t02".to_string(),
                    idempotency_key: None,
                    request: anvil_protocol::ClientRequest::ResumeFromCheckpoint {
                        checkpoint_id: cp.checkpoint_id.clone(),
                        target_worker_id: None,
                        target_harness: Some("claude".to_string()),
                        target_model: Some("claude-opus-5-6".to_string()),
                        extra_instructions: None,
                    },
                },
                true,
            )
            .await;
        assert!(
            matches!(
                frame,
                anvil_protocol::DaemonWireFrame::Response {
                    ok: false,
                    error: Some(anvil_protocol::WireError {
                        code: anvil_protocol::WireErrorCode::Conflict,
                        ..
                    }),
                    ..
                }
            ),
            "ResumeFromCheckpoint while globally paused must return Conflict, got: {frame:?}"
        );

        // Verify ZERO side effects: no shutdown, no lease release, no property mutation, no dispatch.
        assert_eq!(
            adapter
                .shutdown_count
                .load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        assert!(adapter.dispatches.lock().unwrap().is_empty());
        let active_leases = rt.registry().list_active_leases(&pid).await.unwrap();
        assert_eq!(active_leases.len(), 1);
        assert_eq!(active_leases[0].lease_id, "lease-t02");
        let proj_after = rt.registry().get_project(&pid).await.unwrap().unwrap();
        assert!(proj_after.properties.builder_paused);
        assert_eq!(proj_after.properties.preferred_harness, HarnessKind::Codex);

        // Direct WorkerRegistry launch paths must also refuse while Global Pause is active!
        assert!(
            rt.workers()
                .ensure_managed_thread(&pid, &binding, HarnessKind::Codex, "gpt-5.4")
                .await
                .is_err()
        );
        assert!(
            rt.workers()
                .dispatch(&pid, &local_wid, HarnessKind::Codex, DispatchMode::Prompt, "hi")
                .await
                .is_err()
        );
        assert!(adapter.dispatches.lock().unwrap().is_empty());

        rt.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn wi67_t18_checkpoint_recovery_requires_confirmed_floor_delivery_and_remains_retryable() {
        let dir = std::env::temp_dir().join(format!(
            "anvil-wi67-t18-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let _ = std::process::Command::new("git")
            .args(["init"])
            .current_dir(&repo)
            .output();

        let rt = AnvilRuntime::start(crate::runtime::AnvilRuntimeConfig {
            data_dir: Some(dir.clone()),
            node_id: Some("node-t18".to_string()),
            enable_live_llm: false,
            ..Default::default()
        })
        .await
        .unwrap();

        let local_wid = WorkerId::new("node-t18");
        let adapter = std::sync::Arc::new(RecordingMockAdapter::new(
            local_wid.clone(),
            HarnessKind::Codex,
            "thr-t18-retry",
        ));
        adapter
            .fail_dispatch
            .store(true, std::sync::atomic::Ordering::SeqCst);
        rt.workers().register(adapter.clone()).await;

        let pid = ProjectId::new("proj-t18");
        rt.registry()
            .register_project(anvil_projects::Project::new(pid.clone(), "Proj T18"))
            .await
            .unwrap();
        rt.registry()
            .bind_workspace(
                &pid,
                anvil_projects::WorkspaceBinding::on_worker(
                    local_wid.clone(),
                    repo.to_string_lossy().to_string(),
                ),
            )
            .await
            .unwrap();

        let wi = rt
            .registry()
            .enqueue(
                &pid,
                anvil_projects::NewWorkItem::new(
                    "Recoverable item",
                    "Retry when floor receiver is alive",
                ),
            )
            .await
            .unwrap();
        let lease = anvil_projects::StackLease::new(
            "lease-t18",
            pid.clone(),
            "thr-t18",
            local_wid.clone(),
            HarnessKind::Codex,
            1,
            vec![wi.id.clone()],
        )
        .with_access(anvil_projects::LeaseAccess::ReadWrite);
        rt.registry().upsert_lease(lease).await.unwrap();

        let cp = rt
            .capture_execution_checkpoint("proj-t18", Some("thr-t18"), "worker_error")
            .await
            .unwrap();

        // Close the PM floor receiver so fallback delivery fails!
        let (closed_tx, closed_rx) = tokio::sync::mpsc::unbounded_channel();
        drop(closed_rx);
        rt.replace_floor_tx_for_test(closed_tx);

        // Attempt recovery via RPC: direct dispatch fails AND PM floor receiver is closed -> MUST error!
        let frame = rt
            .execute_request(
                anvil_protocol::ClientRequestFrame {
                    request_id: "req-t18-fail".to_string(),
                    idempotency_key: None,
                    request: anvil_protocol::ClientRequest::ResumeFromCheckpoint {
                        checkpoint_id: cp.checkpoint_id.clone(),
                        target_worker_id: None,
                        target_harness: None,
                        target_model: None,
                        extra_instructions: None,
                    },
                },
                true,
            )
            .await;
        assert!(
            matches!(
                frame,
                anvil_protocol::DaemonWireFrame::Response {
                    ok: false,
                    error: Some(_),
                    ..
                }
            ),
            "RPC must report error when both direct dispatch and PM floor fail, got: {frame:?}"
        );

        // Checkpoint MUST remain retryable (`recovery_failed`, NOT `resumed`) with error recorded.
        let stored_failed = rt
            .store()
            .get_execution_checkpoint(&cp.checkpoint_id)
            .unwrap()
            .unwrap();
        assert_eq!(stored_failed.status, "recovery_failed");
        assert!(stored_failed.last_recovery_error.is_some());

        // Restore a live PM floor receiver and retry -> succeeds and transitions to `resumed`!
        let (live_tx, mut live_rx) = tokio::sync::mpsc::unbounded_channel();
        rt.replace_floor_tx_for_test(live_tx);
        let retry_res = rt
            .resume_from_checkpoint(&cp.checkpoint_id, None, None, None, None)
            .await
            .unwrap();
        assert_eq!(retry_res.checkpoint.status, "resumed");
        assert!(retry_res.checkpoint.last_recovery_error.is_none());
        assert!(
            live_rx.try_recv().is_ok(),
            "confirmed PM floor trigger must be delivered on retry"
        );

        rt.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn wi68_h3_validated_checkpoints_reject_corrupt_partial_stale_and_mismatched_leaving_state_intact()
    {
        let dir = std::env::temp_dir().join(format!(
            "anvil-wi68-cp-val-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["init", "-b", "master"])
                .current_dir(&repo)
                .status()
                .unwrap()
                .success()
        );
        let _ = std::process::Command::new("git")
            .args(["config", "user.email", "test@anvil.local"])
            .current_dir(&repo)
            .status();
        let _ = std::process::Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(&repo)
            .status();
        std::fs::write(repo.join("app.txt"), "clean baseline\n").unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["add", "-A"])
                .current_dir(&repo)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            std::process::Command::new("git")
                .args(["commit", "-m", "init"])
                .current_dir(&repo)
                .status()
                .unwrap()
                .success()
        );

        let rt = AnvilRuntime::start(crate::runtime::AnvilRuntimeConfig {
            data_dir: Some(dir.clone()),
            node_id: Some("node-cp-val".to_string()),
            enable_live_llm: false,
            ..Default::default()
        })
        .await
        .unwrap();

        let local_wid = WorkerId::new("node-cp-val");
        let adapter = std::sync::Arc::new(RecordingMockAdapter::new(
            local_wid.clone(),
            HarnessKind::Codex,
            "thr-cp-resumed",
        ));
        rt.workers().register(adapter.clone()).await;

        let pid = ProjectId::new("proj-cp-val");
        rt.registry()
            .register_project(anvil_projects::Project::new(pid.clone(), "Proj CP Val"))
            .await
            .unwrap();
        rt.registry()
            .bind_workspace(
                &pid,
                anvil_projects::WorkspaceBinding::on_worker(
                    local_wid.clone(),
                    repo.to_string_lossy().to_string(),
                ),
            )
            .await
            .unwrap();
        let wi = rt
            .registry()
            .enqueue(&pid, anvil_projects::NewWorkItem::new("Work", "Body"))
            .await
            .unwrap();
        let lease = anvil_projects::StackLease::new(
            "lease-cp-val",
            pid.clone(),
            "thr-cp-val",
            local_wid.clone(),
            HarnessKind::Codex,
            1,
            vec![wi.id.clone()],
        )
        .with_access(anvil_projects::LeaseAccess::ReadWrite);
        rt.registry().upsert_lease(lease.clone()).await.unwrap();

        let good_cp = rt
            .capture_execution_checkpoint("proj-cp-val", Some("thr-cp-val"), "manual_checkpoint")
            .await
            .unwrap();
        assert!(good_cp.workspace_available);
        assert!(good_cp.leader_term.is_some());
        assert!(!good_cp.workspace_fingerprint.is_empty());
        assert!(good_cp.git_checkpoint_ref.is_some());

        let mut expired = rt
            .capture_execution_checkpoint("proj-cp-val", Some("thr-cp-val"), "old")
            .await
            .unwrap();
        expired.status = "completed".to_string();
        rt.store().upsert_execution_checkpoint(&expired).unwrap();
        let summary = rt
            .store()
            .prune_operational_tables(Utc::now() + chrono::Duration::days(31))
            .unwrap();
        rt.prune_checkpoint_pins(&summary).await;
        assert!(
            rt.store()
                .get_execution_checkpoint(&expired.checkpoint_id)
                .unwrap()
                .is_none()
        );
        assert!(
            !anvil_workers::verify_local_checkpoint_ref(
                expired.workspace_path.as_deref().unwrap(),
                expired.git_checkpoint_ref.as_deref().unwrap(),
            )
            .await
            .unwrap()
        );
        assert!(
            anvil_workers::verify_local_checkpoint_ref(
                good_cp.workspace_path.as_deref().unwrap(),
                good_cp.git_checkpoint_ref.as_deref().unwrap(),
            )
            .await
            .unwrap()
        );

        // 1. Corrupt empty fingerprint while workspace_available=true -> rejected with zero side effects.
        let mut corrupt_fp = good_cp.clone();
        corrupt_fp.checkpoint_id = "cp-corrupt-fp".into();
        corrupt_fp.workspace_fingerprint.clear();
        rt.store().upsert_execution_checkpoint(&corrupt_fp).unwrap();
        let err = rt
            .resume_from_checkpoint("cp-corrupt-fp", None, None, None, None)
            .await
            .unwrap_err();
        assert!(matches!(err, RuntimeError::Conflict(_)), "empty fp must reject: {err:?}");

        // 2. Corrupt/tampered git_checkpoint_ref -> rejected with zero side effects.
        let mut corrupt_ref = good_cp.clone();
        corrupt_ref.checkpoint_id = "cp-corrupt-ref".into();
        corrupt_ref.git_checkpoint_ref = Some("refs/anvil/checkpoints/does-not-exist".into());
        rt.store().upsert_execution_checkpoint(&corrupt_ref).unwrap();
        let err = rt
            .resume_from_checkpoint("cp-corrupt-ref", None, None, None, None)
            .await
            .unwrap_err();
        assert!(matches!(err, RuntimeError::Conflict(_)), "missing git ref must reject: {err:?}");

        // 3. Unavailable workspace checkpoint on same worker -> rejected!
        let mut unavail = good_cp.clone();
        unavail.checkpoint_id = "cp-unavail".into();
        unavail.workspace_available = false;
        unavail.workspace_unavailable_reason = Some("disk offline".into());
        rt.store().upsert_execution_checkpoint(&unavail).unwrap();
        let err = rt
            .resume_from_checkpoint("cp-unavail", None, None, None, None)
            .await
            .unwrap_err();
        assert!(matches!(err, RuntimeError::Conflict(_)), "unavailable workspace must reject: {err:?}");

        // 4. Stale future/split-brain term & zero term -> rejected!
        let mut future_term = good_cp.clone();
        future_term.checkpoint_id = "cp-future-term".into();
        future_term.leader_term = Some(rt.leadership().current_term() + 5);
        rt.store().upsert_execution_checkpoint(&future_term).unwrap();
        let err = rt
            .resume_from_checkpoint("cp-future-term", None, None, None, None)
            .await
            .unwrap_err();
        assert!(matches!(err, RuntimeError::Conflict(_)), "future term must reject: {err:?}");

        // 5. Bogus/mismatched lease_id -> rejected!
        let mut bad_lease = good_cp.clone();
        bad_lease.checkpoint_id = "cp-bad-lease".into();
        bad_lease.lease_id = Some("lease-nonexistent".into());
        rt.store().upsert_execution_checkpoint(&bad_lease).unwrap();
        let err = rt
            .resume_from_checkpoint("cp-bad-lease", None, None, None, None)
            .await
            .unwrap_err();
        assert!(matches!(err, RuntimeError::Conflict(_)), "unknown lease must reject: {err:?}");

        // 6. Stale status (`resumed` / `superseded`) -> rejected!
        let mut already_resumed = good_cp.clone();
        already_resumed.checkpoint_id = "cp-already-resumed".into();
        already_resumed.status = "resumed".into();
        rt.store().upsert_execution_checkpoint(&already_resumed).unwrap();
        let err = rt
            .resume_from_checkpoint("cp-already-resumed", None, None, None, None)
            .await
            .unwrap_err();
        assert!(matches!(err, RuntimeError::Conflict(_)), "already resumed must reject: {err:?}");

        // 7. Reject while draining for self-update -> zero side effects!
        let drain_guard = rt.workers().enter_draining_for_update();
        let err = rt
            .resume_from_checkpoint(&good_cp.checkpoint_id, None, None, None, None)
            .await
            .unwrap_err();
        assert!(matches!(err, RuntimeError::Conflict(_)), "drain must reject resume: {err:?}");
        drop(drain_guard);

        // Verify ALL rejections left existing lease, adapter, and workspace 100% intact!
        assert_eq!(
            adapter.shutdown_count.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "rejected checkpoints must never shut down existing worker"
        );
        assert!(adapter.dispatches.lock().unwrap().is_empty());
        let active = rt.registry().list_active_leases(&pid).await.unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].lease_id, "lease-cp-val");
        assert_eq!(std::fs::read_to_string(repo.join("app.txt")).unwrap(), "clean baseline\n");

        // 8. Settled lease makes checkpoint stale -> rejected!
        let mut settled_lease = lease;
        settled_lease.state = LeaseState::Settled;
        settled_lease.updated_at = Utc::now();
        rt.registry().upsert_lease(settled_lease).await.unwrap();
        let err = rt
            .resume_from_checkpoint(&good_cp.checkpoint_id, None, None, None, None)
            .await
            .unwrap_err();
        assert!(matches!(err, RuntimeError::Conflict(_)), "settled lease checkpoint must reject: {err:?}");

        rt.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
