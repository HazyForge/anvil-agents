//! Declarative Rust macros, Houdini-style procedural isometric geometry SOPs,
//! Excalidraw library bridge, and WASM-compilable live scene mutator for Anvil Agents.
//!
//! - [`iso_part_catalog!`] binds all 82 parts from `anvil-agents-parts.excalidrawlib` to [`IsoPart`].
//! - [`iso_graph!`] declares draggable isometric factory nodes on exact `(x, y, z)` cell coordinates.
//! - [`iso_behaviors!`] maps runtime events (`VizEventKind`) to isometric scene mutations (`BehaviorRule`).
//! - [`iso_emit!`] feeds live [`VizEvent`]s from Rust code into [`IsoSceneEngine`].
//! - With `--features wasm`, [`WasmIsoBridge`] compiles directly to WebAssembly for the browser!

pub mod belt_router;
pub mod compact;
pub mod events;
pub mod floor_layout;
pub mod grid;
pub mod library;
pub mod macros;
pub mod parts;
pub mod render_ir;
pub(crate) mod render_node_island;
pub mod render_scene;
pub mod rules;
pub mod scene;
pub mod sop;
#[cfg(feature = "wasm")]
pub mod wasm;

/// Embedded copy of the user's 82-part isometric Excalidraw library.
pub const DEFAULT_LIBRARY_JSON: &str =
    include_str!("../../../assets/excalidraw/anvil-agents-parts.excalidrawlib");

/// Embedded copy of the user's `anvil-agents-iso-redraw.excalidraw` canvas.
pub const DEFAULT_REDRAW_JSON: &str =
    include_str!("../../../assets/excalidraw/anvil-agents-iso-redraw.excalidraw");

pub use belt_router::{
    BELT_SURFACE_Z_OFFSET, BRIDGE_LIFT_Z, BeltNetwork, BeltRouter, BeltSpec, BeltTerminal,
    ObstacleRect, RoutedBelt,
};
pub use compact::{BaselineCompactOptions, compact_viz_events_baseline};
pub use events::{
    ArtifactGalleryItemViz, ArtifactGalleryViz, BurstFlushReason, ChatWidgetViz,
    FileDiffPreviewViz, FsTreeEntryViz, GoalDispatchNoticeViz, OutboundDeliveryTelemetryViz,
    OutboundItemViz, PairedHarnessViz, PmInboxItemViz, ProjectQueueReceiptViz, QuestionAnswerViz,
    QuestionOptionViz, QuestionPromptViz, QueueReceiptItemViz, ReplyContextViz,
    StructuredQuestionViz, VizEvent, VizEventKind, WorktreeViz,
};
pub use floor_layout::{
    AGENT_BAY_GAP, AGENT_BAY_W, AGENT_FLOOR_D, COMPOUND_COL_GAP, COMPOUND_ROW_GAP,
    CONTEXT_SLAB_GAP, CONTEXT_SLAB_W, CONTEXTS_HUB_D, FLOOR_COLLISION_GAP, FS_TREE_ROW_PITCH,
    FloorPlacer, MULTI_BUILDER_BAY_GAP, MULTI_BUILDER_BAY_W, OccupiedGroup, PROJECT_TO_ISLAND_GAP,
    PROJECT_ZONE_ORIGIN_X, PROJECT_ZONE_ORIGIN_Y, PlacementBias, SIBLING_ISLAND_GAP, WT_BOARD_GAP,
    WT_BOARD_W, agent_hall_dimensions, compound_columns_for_count, contexts_hub_dimensions,
    core_group_local_bounds, default_core_anchor, fs_island_dimensions, fs_island_local_bounds,
    fs_tree_plinth_dimensions, preferred_project_slot, project_group_local_bounds,
    structural_primitive_bounds, sync_node_group_bounds, worktree_board_dimensions,
};
pub use grid::{IsoCoord, ScreenPoint};
pub use library::{IsoError, IsoLibrary, Result};
pub use parts::{IsoPart, PartCatalogEntry};
pub use render_ir::{
    AnimHint, BeltChevronStyle, BeltRailStyle, BuildingModelTarget, CourierMissionViz,
    DraggableNodeInfo, InspectInfo, IsoBounds, IsoDir, IsoInteraction, ParcelShape,
    ProjectVisibilitySummary, RenderPrimitive, RenderScene, RouteDecisionViz, SplitterExit,
};
pub use rules::{BehaviorOp, BehaviorRule, BehaviorRuleSet, IsoZone, default_behavior_rules};
pub use scene::{
    BuilderSlotViz, BuildingModelsStateViz, ComposableContextsStateViz, ConfiguredTriggerViz,
    DaemonPeerViz, DaemonTopologyViz, GlobalAgentViz, IsoSceneEngine, ProjectContextOverrideViz,
    ProjectSignalViz, ReadOnlyPmConsultViz, RunTokenBreakdown, SceneMode, SceneTelemetry,
    ScheduledTaskViz, SpecialistAgentViz, TokenUsageTotals, WORLD_ORIGIN,
    compute_run_tokens_from_events, default_node_anchors,
};
pub use sop::{IsoPalette, IsoSopBuilder, NodeTag};
#[cfg(feature = "wasm")]
pub use wasm::WasmIsoBridge;
