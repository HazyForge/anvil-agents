//! Unified Project Manager AI Factory for Anvil Agents.
//!
//! Implements [`anvil_categorizer::ProjectStackOrganizer`] via [`HarnessProjectOrganizer`],
//! keeping `anvil-categorizer` (`BurstPipeline`) completely decoupled from `anvil-workers`
//! and `anvil-tools` with zero circular dependencies.

pub mod manager;
pub mod process_context;
pub mod specialist;

pub use anvil_categorizer::{
    ProjectFloorTrigger, ProjectOrganizeRequest, ProjectOrganizerOutput, ProjectStackOrganizer,
};
pub use manager::{
    HarnessProjectOrganizer, ProjectBuilderQuestionAction, ProjectBuilderQuestionAnswer,
    ProjectBuilderQuestionPort, ProjectHumanTrierPort, ProjectHumanTrierReport,
    ProjectHumanTrierRequest, ProjectSystemOpsPort, ProjectSystemOpsReport,
    ProjectSystemOpsRequest, build_stack_contract_markdown,
    build_stack_contract_markdown_for_harness, sync_all_projects_stack_contracts,
};
pub use process_context::{
    ReadOnlyPmConsultOutput, RenderedProcessContexts, compose_project_contexts,
    render_full_project_stacks_markdown, resolve_and_render_process_contexts,
    run_readonly_pm_consult,
};
pub use specialist::{SpecialistRuntimeDeps, run_specialist_agent};
