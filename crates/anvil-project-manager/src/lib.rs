//! Unified Project Manager AI Factory for Anvil Agents.
//!
//! Implements [`anvil_categorizer::ProjectStackOrganizer`] via [`HarnessProjectOrganizer`],
//! keeping `anvil-categorizer` (`BurstPipeline`) completely decoupled from `anvil-workers`
//! and `anvil-tools` with zero circular dependencies.

pub mod loop_guard;
pub mod manager;
pub mod process_context;
pub mod specialist;

pub use anvil_categorizer::{
    ProjectFloorTrigger, ProjectOrganizeRequest, ProjectOrganizerOutput, ProjectStackOrganizer,
    WakeOutcome,
};
pub use loop_guard::{
    AutoDispatchLoopGuard, LoopGuardConfig, LoopGuardDecision, LoopGuardTrip,
    is_agent_settled_reason, is_external_wave_signal,
};
pub use manager::{
    AgentQuestionAdmission, FastDispatchOutcome, HarnessProjectOrganizer,
    PROJECT_FLOOR_SYSTEM_PROMPT, PROJECT_FLOOR_SYSTEM_PROMPT_CHARS, PmToolScope,
    ProjectArtifactFeedbackRequest, ProjectArtifactIngestRequest, ProjectArtifactPort,
    ProjectArtifactProducerPort, ProjectArtifactProducerReport, ProjectArtifactProducerRequest,
    ProjectAttachedToolsPort, ProjectBuilderQuestionAction, ProjectBuilderQuestionAnswer,
    ProjectBuilderQuestionPort, ProjectHumanTrierPort, ProjectHumanTrierReport,
    ProjectHumanTrierRequest, ProjectSystemOpsPort, ProjectSystemOpsReport,
    ProjectSystemOpsRequest, ResolvedAttachedTool, build_stack_contract_markdown,
    build_stack_contract_markdown_for_harness, capture_settlement_workspace_evidence,
    capture_settlement_workspace_evidence_with_baseline,
    has_settlement_failure_or_question_signal, render_scoped_cluster_context,
    should_wake_pm_for_periodic_delta, sync_all_projects_stack_contracts,
    try_fast_dispatch_next_queued_item,
};
pub use process_context::{
    READONLY_PM_SYSTEM_PROMPT, ReadOnlyPmConsultOutput, RenderedProcessContexts,
    compose_project_contexts, compose_project_contexts_for_agent,
    compose_project_contexts_with_model, render_full_project_stacks_markdown,
    resolve_and_render_process_contexts, run_readonly_pm_consult,
};
pub use specialist::{
    SPECIALIST_BASE_SYSTEM_PROMPT_TEMPLATE, SPECIALIST_BROWSEROS_RULES,
    SPECIALIST_WEB_RESEARCH_RULES, SpecialistBrowserMcpPort, SpecialistBrowserMcpSession,
    SpecialistHarnessOverride, SpecialistRuntimeDeps, format_specialist_base_system_prompt,
    run_specialist_agent,
};
