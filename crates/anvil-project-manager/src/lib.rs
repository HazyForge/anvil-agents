//! Unified Project Manager AI Factory for Anvil Agents.
//!
//! Implements [`anvil_categorizer::ProjectStackOrganizer`] via [`HarnessProjectOrganizer`],
//! keeping `anvil-categorizer` (`BurstPipeline`) completely decoupled from `anvil-workers`
//! and `anvil-tools` with zero circular dependencies.

pub mod manager;
pub mod specialist;

pub use anvil_categorizer::{
    ProjectFloorTrigger, ProjectOrganizeRequest, ProjectOrganizerOutput, ProjectStackOrganizer,
};
pub use manager::{
    HarnessProjectOrganizer, build_stack_contract_markdown,
    build_stack_contract_markdown_for_harness,
};
pub use specialist::run_specialist_agent;
