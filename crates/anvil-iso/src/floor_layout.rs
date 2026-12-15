//! Group Bounding Box Aggregation & Non-Overlapping Floor Placement Engine.
//!
//! Every grouped station/building on the isometric floor is composed of multiple primitives sharing
//! a `node_id` (base pad, protruding `PortDock`s, attached `ftool_deck_*` / `ptool_deck_*` boards,
//! stacked blocks, dynamically unfolding `fs:*` rows).
//!
//! This module provides two single-source-of-truth capabilities:
//! 1. [`sync_node_group_bounds`]: computes each [`DraggableNodeInfo`]'s exact aggregate 3D
//!    [`IsoBounds`] from its emitted structural primitives so `BeltRouter`, drag previews,
//!    camera fit, and future placements all respect the true outer footprint.
//! 2. [`FloorPlacer`]: places newly spawned grouped objects (`project:*`, `fs:*`, or any future
//!    dynamic node) onto the closest snapped floor anchor that does not overlap any existing
//!    grouped object's bounds (including user-dragged buildings and expanded FS trees).

use std::collections::{BTreeSet, HashMap};

use crate::grid::IsoCoord;
use crate::render_ir::{DraggableNodeInfo, IsoBounds, RenderPrimitive};
use crate::scene::{
    ProjectNodeWorkspaceViz, ProjectVizState, ancestor_dirs, effective_node_worktrees,
    effective_worktrees,
};

/// Maximum number of worktree rows displayed simultaneously inside the 3D Worktrees Board window.
pub const MAX_VISIBLE_WORKTREES: usize = 5;
/// Isometric width (along `+x`) of the 3D Worktrees Board attached to the west edge of a Node Island.
pub const WT_BOARD_W: f64 = 10.8;
/// Bridge channel width between the 3D Worktrees Board and the staged FS Tree plinth.
pub const WT_BOARD_GAP: f64 = 3.4;
/// Vertical row pitch (along `+y`) between consecutive rows in the staged isometric FS Tree.
pub const FS_TREE_ROW_PITCH: f64 = 1.68;
/// Header rail height (along `+y`) at the north edge of every Per-Node Platform Island.
pub const NODE_ISLAND_HEADER_H: f64 = 2.85;
/// Gap between the Node Platform header and the mounted Worker / Builder Bay strip.
pub const NODE_ISLAND_WORKER_GAP: f64 = 2.4;
/// Depth (along `+y`) of an active Builder Bay row mounted on a Node Platform Island.
pub const NODE_ISLAND_ACTIVE_WORKER_D: f64 = 5.15;
/// Depth (along `+y`) of a slim standby worker pad when a node has no active builder slots yet.
pub const NODE_ISLAND_STANDBY_WORKER_D: f64 = 2.25;
/// Isometric width (along `+x`) of each Builder Bay when 2+ builders share a Node Platform Island.
pub const MULTI_BUILDER_BAY_W: f64 = 10.2;
/// Aisle gap (along `+x`) between sibling Builder Bays mounted on the same Node Platform Island.
pub const MULTI_BUILDER_BAY_GAP: f64 = 4.2;
/// Gap between the mounted Worker strip and the Worktrees + Filesystem Tree wing below it.
pub const NODE_ISLAND_FS_GAP: f64 = 2.8;
/// Horizontal outer deck trim padding on left & right of a Node Platform Island.
pub const NODE_ISLAND_PAD_X: f64 = 1.6;
/// South edge outer deck trim padding of a Node Platform Island.
pub const NODE_ISLAND_PAD_BOTTOM: f64 = 1.6;
/// Isometric width (along `+x`) of one Shared Agent Mini LLM Factory bay on `agent_hall`.
pub const AGENT_BAY_W: f64 = 10.6;
/// Generous aisle gap between side-by-side Shared Agent Mini LLM Factory bays.
pub const AGENT_BAY_GAP: f64 = 7.5;
/// Total depth (along `+y`) of the Shared Agent Hall (includes front nameplate marquee apron).
pub const AGENT_FLOOR_D: f64 = 14.8;
/// Isometric width (along `+x`) of one Cluster Mesh machine bay (`ubuntu-wsl`, `archlinux`, etc.).
pub const CLUSTER_NODE_BAY_W: f64 = 11.6;
/// Generous gap between side-by-side machine bays on the Cluster Mesh floor pad so host tags & badges breathe.
pub const CLUSTER_NODE_BAY_GAP: f64 = 9.0;
/// Total depth (along `+y`) of the Cluster Mesh floor pad (including north roadside banner + harness apron).
pub const CLUSTER_MESH_D: f64 = 13.0;
/// Isometric width (along `+x`) of one Composable Context slab on `contexts_hub`.
pub const CONTEXT_SLAB_W: f64 = 4.6;
/// Gap between side-by-side Composable Context slabs on `contexts_hub`.
pub const CONTEXT_SLAB_GAP: f64 = 2.6;
/// Total depth (along `+y`) of the Composable Contexts Deck (`contexts_hub`).
pub const CONTEXTS_HUB_D: f64 = 6.4;

/// Canonical origin `(x, y)` of the Project Factory campus (distinct open district south-east
/// of the Core Control Plane, designed to grow across a pannable factory floor).
pub const PROJECT_ZONE_ORIGIN_X: f64 = 76.0;
pub const PROJECT_ZONE_ORIGIN_Y: f64 = 30.0;
/// Bridge corridor width between a Leader Project mat's east edge and its first Node Platform Island.
pub const PROJECT_TO_ISLAND_GAP: f64 = 14.0;
/// Sync-conduit aisle width between sibling Node Platform Islands belonging to the same project.
pub const SIBLING_ISLAND_GAP: f64 = 16.0;
/// Vertical offset (along `+y`) of a project's Node Platform Islands relative to its parent project anchor.
pub const NODE_ISLAND_OFFSET_Y: f64 = 2.0;
/// Avenue width (along `+x`) between adjacent project compounds sharing a horizontal row.
pub const COMPOUND_COL_GAP: f64 = 28.0;
/// Boulevard height (along `+y`) between consecutive rows of project compounds.
pub const COMPOUND_ROW_GAP: f64 = 28.0;
/// Minimum clearance (in iso cells) preserved by [`FloorPlacer`] around obstacles and dragged nodes.
pub const FLOOR_COLLISION_GAP: f64 = 12.0;
/// Minimum clearance (in iso cells) when dynamic north-deck stations widen eastward toward neighbor stations.
pub const CORE_OVERFLOW_GAP: f64 = 18.0;

/// Single-source-of-truth default floor anchor for every core static station.
pub fn default_core_anchor(node_id: &str) -> IsoCoord {
    match node_id {
        "history" => IsoCoord::new(-34.0, 0.0, 0.0),
        "belt" => IsoCoord::new(8.0, 0.0, 0.0),
        "router_splitter" => IsoCoord::new(38.0, 6.0, 0.0),
        "outbound_bus" => IsoCoord::new(0.0, -44.0, 0.0),
        "cluster_mesh" => IsoCoord::new(44.0, -86.0, 0.0),
        "contexts_hub" => IsoCoord::new(64.0, -52.0, 0.0),
        "global" => IsoCoord::new(64.0, -24.0, 0.0),
        "scheduler" => IsoCoord::new(100.0, -24.0, 0.0),
        "agent_hall" => IsoCoord::new(132.0, -26.0, 0.0),
        "goal_director" => IsoCoord::new(132.0, -68.0, 0.0),
        "quota_strategist" => IsoCoord::new(160.0, -68.0, 0.0),
        "fluff_bin" => IsoCoord::new(-28.0, 26.0, 0.0),
        "lane_unsure" => IsoCoord::new(-28.0, 54.0, 0.0),
        "lane_q" => IsoCoord::new(2.0, 36.0, 0.0),
        "lane_ops" => IsoCoord::new(40.0, 38.0, 0.0),
        _ => IsoCoord::new(0.0, 0.0, 0.0),
    }
}

/// Choose how many project compounds share each horizontal row so the isometric diamond stays
/// balanced and spatially stable without collapsing into a narrow vertical column.
pub const fn compound_columns_for_count(visible_count: usize) -> usize {
    if visible_count <= 1 {
        1
    } else if visible_count <= 6 {
        2
    } else {
        3
    }
}

/// Compute the 3D bounding box of a single structural primitive, returning `(node_id, bounds)`.
/// Cross-node edges (`Connector`, `BeltRun`, `ConveyorParcel`, `FileEditBeam`) and floating HUD
/// overlays (`FloorCaption`, `ModelTag`, `IsoActionChip`, `IsoBadge`) are excluded from group
/// floor footprint bounds.
pub fn structural_primitive_bounds(prim: &RenderPrimitive) -> Option<(&str, IsoBounds)> {
    match prim {
        RenderPrimitive::Box {
            node_id,
            x,
            y,
            z,
            w,
            d,
            h,
            ..
        }
        | RenderPrimitive::FsNode {
            node_id,
            x,
            y,
            z,
            w,
            d,
            h,
            ..
        }
        | RenderPrimitive::WorktreeNode {
            node_id,
            x,
            y,
            z,
            w,
            d,
            h,
            ..
        } => Some((node_id.as_str(), IsoBounds::from_box(*x, *y, *z, *w, *d, *h))),
        RenderPrimitive::Belt {
            node_id,
            x,
            y,
            z,
            length,
            width,
            ..
        } => Some((
            node_id.as_str(),
            IsoBounds::from_box(*x, *y, *z, *length, *width, 0.72),
        )),
        RenderPrimitive::CutoffPlane {
            node_id,
            x,
            y,
            z,
            w,
            d,
            ..
        } => Some((
            node_id.as_str(),
            IsoBounds::from_box(*x, *y, *z, *w, *d, 2.2),
        )),
        RenderPrimitive::PortDock {
            id,
            node_id,
            x,
            y,
            z,
            w,
            d,
            ..
        } => {
            // Standalone remote manifold/pending stubs positioned far from `router_splitter`
            // are not part of the splitter's own local physical footprint.
            if node_id == "router_splitter"
                && (id == "proj_manifold_stub" || id.starts_with("p_in_dock_"))
            {
                return None;
            }
            Some((
                node_id.as_str(),
                IsoBounds::from_box(*x, *y, *z, *w, *d, 0.72),
            ))
        }
        RenderPrimitive::SplitterHub {
            node_id,
            x,
            y,
            z,
            w,
            d,
            ..
        } => Some((
            node_id.as_str(),
            IsoBounds::from_box(*x, *y, *z, *w, *d, 1.85),
        )),
        RenderPrimitive::RoadsideBanner {
            node_id,
            x,
            y,
            z,
            w,
            d,
            h,
            post_h,
            facing,
            ..
        } => {
            let (bw, bd) = match facing {
                crate::render_ir::IsoDir::PosX | crate::render_ir::IsoDir::NegX => (*d, *w),
                crate::render_ir::IsoDir::PosY | crate::render_ir::IsoDir::NegY => (*w, *d),
            };
            Some((
                node_id.as_str(),
                IsoBounds::from_box(*x, *y, *z, bw, bd, *post_h + *h + 0.25),
            ))
        }
        RenderPrimitive::Connector { .. }
        | RenderPrimitive::ContextWire { .. }
        | RenderPrimitive::ExternalCable { .. }
        | RenderPrimitive::BeltRun { .. }
        | RenderPrimitive::ConveyorParcel { .. }
        | RenderPrimitive::FloorCaption { .. }
        | RenderPrimitive::ModelTag { .. }
        | RenderPrimitive::TimerDial { .. }
        | RenderPrimitive::IsoActionChip { .. }
        | RenderPrimitive::IsoBadge { .. }
        | RenderPrimitive::FileEditBeam { .. } => None,
    }
}

/// Recompute every [`DraggableNodeInfo::bounds`] as the exact 3D union of its nominal pad and all
/// structural primitives grouped under its `node_id`.
pub fn sync_node_group_bounds(nodes: &mut [DraggableNodeInfo], primitives: &[RenderPrimitive]) {
    let mut index_by_id: HashMap<String, usize> = HashMap::with_capacity(nodes.len());
    for (idx, node) in nodes.iter_mut().enumerate() {
        node.bounds = IsoBounds::from_box(
            node.anchor.x,
            node.anchor.y,
            node.anchor.z,
            node.width,
            node.depth,
            0.5,
        );
        index_by_id.insert(node.node_id.clone(), idx);
    }

    for prim in primitives {
        if let Some((nid, b)) = structural_primitive_bounds(prim)
            && let Some(&idx) = index_by_id.get(nid)
        {
            nodes[idx].bounds = nodes[idx].bounds.union(b);
        }
    }
}

/// Known aggregate local bounds (relative to each group's anchor) for core always-present stations,
/// matching their base floor + protruding docks + attached mini-factory tool boards.
pub fn core_group_local_bounds(node_id: &str) -> IsoBounds {
    match node_id {
        // Categorizer base (10.6 x 7.6) + west `cat_in_dock` (-1.8) + east `cat_out_dock` (+1.6 -> 12.2) + `ftool_deck_categorizer` (y=7.9..10.3)
        "belt" => IsoBounds::new(-1.8, 0.0, 0.0, 12.2, 10.3, 5.2),
        "router_splitter" => IsoBounds::new(0.0, 0.0, 0.0, 4.4, 4.4, 1.85),
        // Coupled History Stack + attached west Burst Crate wing (18.8 x 8.0) + north `history_chat_in_dock` (-1.8) + east `history_out_dock` (+1.8 -> 20.6)
        "history" => IsoBounds::new(0.0, -1.8, 0.0, 20.6, 8.0, 5.0),
        // Outbound Bus (14.5 x 11.2) + south `outbound_bus_out_dock` (y=8.0..9.8) + `ftool_deck_outbound` (y=8.6..11.4)
        "outbound_bus" => IsoBounds::new(0.0, 0.0, 0.0, 14.5, 11.4, 4.6),
        "global" => IsoBounds::new(0.0, -0.9, 0.0, 16.0, 8.9, 3.8),
        "fluff_bin" => IsoBounds::new(0.0, 0.0, 0.0, 9.0, 7.0, 3.5),
        // General Q AI (13.8 x 11.2) + north `lane_q_port_in` (-0.3) + `ftool_deck_general_q` (y=8.4..11.2)
        "lane_q" => IsoBounds::new(0.0, -0.3, 0.0, 13.8, 11.4, 4.6),
        // ? Lookback AI (13.8 x 11.2) + north `lane_unsure_port_in` (-0.3) + `ftool_deck_lookback`
        "lane_unsure" => IsoBounds::new(0.0, -0.3, 0.0, 13.8, 11.4, 4.6),
        // System Ops & Cluster Gate (13.8 x 15.2) + north `lane_ops_port_in` (-0.3) + 3-row 9-tool `ftool_deck_system_ops`
        "lane_ops" => IsoBounds::new(0.0, -0.3, 0.0, 13.8, 15.2, 4.6),
        // Global Scheduler station (13.0 x 10.6 + north roadside banner)
        "scheduler" => IsoBounds::new(0.0, -0.9, 0.0, 13.0, 11.5, 4.2),
        // Goal Director station (13.8 x 13.8 + Tool Board)
        "goal_director" => IsoBounds::new(0.0, -0.9, 0.0, 13.8, 13.8, 4.6),
        // Dedicated Quota Strategist station (13.8 x 13.8 + 6-tool Tool Board)
        "quota_strategist" => IsoBounds::new(0.0, -0.9, 0.0, 13.8, 13.8, 4.6),
        // Shared Agent Hall (Specialists, Human Triers & Artifact Producers; grows dynamically)
        "agent_hall" => IsoBounds::new(0.0, 0.0, 0.0, 30.7, AGENT_FLOOR_D, 5.4),
        // Live Cluster Mesh floor pad (Leader + connected peer machines like archlinux)
        "cluster_mesh" => IsoBounds::new(0.0, -1.2, 0.0, 34.2, CLUSTER_MESH_D, 5.4),
        // Composable Contexts & Standing Laws Deck (connects via overhead ContextWires to harnesses)
        "contexts_hub" => IsoBounds::new(0.0, -0.9, 0.0, 15.0, CONTEXTS_HUB_D, 4.4),
        _ => IsoBounds::new(0.0, 0.0, 0.0, 12.0, 10.0, 3.0),
    }
}

/// True aggregate local bounds (relative to `project:{idx}` anchor) for a single-slot project,
/// including the protruding west conveyor input dock (`p_in_dock_*` at `x = -2.1`), north Courier
/// Docking Pad (`y = -2.6`), project pad, tool deck, and Leader 3-Party Protocol Bridge.
pub const fn project_group_local_bounds() -> IsoBounds {
    IsoBounds::new(-2.1, -2.6, 0.0, 16.0, 27.0, 5.5)
}

/// True aggregate local bounds (relative to `project:{idx}` anchor) accounting for multi-builder
/// Protocol Bridge manifold expansion westward (`min_x = min(-2.1, 15.6 - bridge_total_w)`).
pub fn project_group_local_bounds_for(builder_slot_count: usize) -> IsoBounds {
    let min_x = if builder_slot_count <= 1 {
        -2.1
    } else {
        let bay_w = 8.8;
        let gap = 1.6;
        let total_w =
            (builder_slot_count as f64) * bay_w + ((builder_slot_count - 1) as f64) * gap;
        (-2.1_f64).min(15.6 - total_w)
    };
    IsoBounds::new(min_x, -2.6, 0.0, 16.0, 27.0, 5.5)
}

/// Preferred default slot coordinate for project index `pidx` before dynamic compound reflow / collision resolution.
pub fn preferred_project_slot(pidx: usize) -> IsoCoord {
    let col = (pidx % 2) as f64;
    let row = (pidx / 2) as f64;
    IsoCoord::new(
        PROJECT_ZONE_ORIGIN_X + col * 68.0,
        PROJECT_ZONE_ORIGIN_Y + row * 64.0,
        0.0,
    )
}

/// Dimensions `(worker_w, worker_d)` of the Worker / Builder Bay strip on a Node Platform Island.
pub fn node_worker_strip_dimensions(worker_slot_count: usize) -> (f64, f64) {
    if worker_slot_count == 0 {
        (14.4, NODE_ISLAND_STANDBY_WORKER_D)
    } else if worker_slot_count == 1 {
        (14.4, NODE_ISLAND_ACTIVE_WORKER_D)
    } else {
        let total_w = (worker_slot_count as f64) * MULTI_BUILDER_BAY_W
            + ((worker_slot_count - 1) as f64) * MULTI_BUILDER_BAY_GAP;
        (total_w, NODE_ISLAND_ACTIVE_WORKER_D)
    }
}

/// Dimensions `(board_w, board_d)` of the 3D Worktrees Board for one node workspace.
pub fn worktree_board_dimensions_for(
    project_id: &str,
    node_ws: &ProjectNodeWorkspaceViz,
) -> (f64, f64) {
    let list = effective_node_worktrees(project_id, node_ws);
    if list.is_empty() {
        return (0.0, 0.0);
    }
    let visible_rows = list.len().clamp(1, MAX_VISIBLE_WORKTREES);
    let slot_pitch = 2.08;
    let board_d = (4.05 + (visible_rows as f64) * slot_pitch).max(9.0);
    (WT_BOARD_W, board_d)
}

/// Dimensions `(tree_w, tree_d)` of the staged Filesystem Tree plinth for one node workspace.
pub fn fs_tree_plinth_dimensions_for(
    node_ws: &ProjectNodeWorkspaceViz,
    folded_set: &BTreeSet<String>,
) -> (f64, f64) {
    const MAX_VISIBLE_ROWS: usize = 36;
    let root_folded = folded_set.contains("");
    let mut visible_count = 1usize; // root directory row
    let mut max_depth = 0usize;

    if !root_folded {
        for e in &node_ws.fs_entries {
            let ancs = ancestor_dirs(&e.path);
            if ancs.iter().any(|a| folded_set.contains(a)) {
                continue;
            }
            if visible_count >= MAX_VISIBLE_ROWS {
                continue;
            }
            let depth = ancs.len() + 1;
            max_depth = max_depth.max(depth);
            visible_count += 1;
        }
    }

    let clamped_depth = max_depth.clamp(1, 5);
    let plinth_w = (11.8 + (clamped_depth as f64) * 1.45).clamp(14.5, 20.5);
    let plinth_d = (3.6 + (visible_count as f64) * FS_TREE_ROW_PITCH).max(6.4);
    (plinth_w, plinth_d)
}

/// Aggregate `(total_w, total_d, fs_origin_y)` for one Per-Node Platform Island
/// (Machine Header + Mounted Workers + optional Worktrees Board & Staged FS Tree).
pub fn node_island_dimensions(
    project_id: &str,
    node_ws: &ProjectNodeWorkspaceViz,
    worker_slot_count: usize,
    folded_set: &BTreeSet<String>,
    show_fs_tree: bool,
) -> (f64, f64, f64) {
    let (worker_w, worker_d) = node_worker_strip_dimensions(worker_slot_count);
    let worker_end_y = NODE_ISLAND_HEADER_H + NODE_ISLAND_WORKER_GAP + worker_d;
    if !show_fs_tree {
        let inner_w = worker_w.max(14.8);
        return (
            inner_w + 2.0 * NODE_ISLAND_PAD_X,
            worker_end_y + NODE_ISLAND_PAD_BOTTOM,
            worker_end_y,
        );
    }
    let (wt_w, wt_d) = worktree_board_dimensions_for(project_id, node_ws);
    let (tree_w, tree_d) = fs_tree_plinth_dimensions_for(node_ws, folded_set);
    let fs_w = if wt_w > 0.0 {
        wt_w + WT_BOARD_GAP + tree_w
    } else {
        tree_w
    };
    let fs_d = if wt_w > 0.0 {
        wt_d.max(tree_d)
    } else {
        tree_d
    };
    let inner_w = worker_w.max(fs_w);
    let fs_origin_y = worker_end_y + NODE_ISLAND_FS_GAP;
    let total_w = inner_w + 2.0 * NODE_ISLAND_PAD_X;
    let total_d = fs_origin_y + fs_d + NODE_ISLAND_PAD_BOTTOM;
    (total_w, total_d, fs_origin_y)
}

/// Local bounds of one Per-Node Platform Island relative to its anchor (`min_x = 0, min_y = 0`).
pub fn node_island_local_bounds(
    project_id: &str,
    node_ws: &ProjectNodeWorkspaceViz,
    worker_slot_count: usize,
    folded_set: &BTreeSet<String>,
    show_fs_tree: bool,
) -> IsoBounds {
    let (w, d, fs_origin_y) =
        node_island_dimensions(project_id, node_ws, worker_slot_count, folded_set, show_fs_tree);
    let eff_d = if show_fs_tree && node_ws.fs_entries.is_empty() {
        d.max(fs_origin_y + 11.0)
    } else {
        d
    };
    IsoBounds::new(0.0, 0.0, 0.0, w, eff_d, 4.6)
}

/// Dimensions `(board_w, board_d)` of the 3D Worktrees Board attached to a project's FS Island.
/// Returns `(0.0, 0.0)` only when no workspace/worktrees exist.
pub fn worktree_board_dimensions(proj: &ProjectVizState) -> (f64, f64) {
    let list = effective_worktrees(proj);
    if list.is_empty() {
        return (0.0, 0.0);
    }
    let visible_rows = list.len().clamp(1, MAX_VISIBLE_WORKTREES);
    let slot_pitch = 2.08;
    let board_d = (4.05 + (visible_rows as f64) * slot_pitch).max(9.0);
    (WT_BOARD_W, board_d)
}

/// Dimensions `(tree_w, tree_d)` of the staged Filesystem Tree plinth itself (excluding the Worktrees Board).
pub fn fs_tree_plinth_dimensions(
    proj: &ProjectVizState,
    folded_set: &BTreeSet<String>,
) -> (f64, f64) {
    const MAX_VISIBLE_ROWS: usize = 36;
    let root_folded = folded_set.contains("");
    let mut visible_count = 1usize; // root directory row
    let mut max_depth = 0usize;

    if !root_folded {
        for e in &proj.fs_entries {
            let ancs = ancestor_dirs(&e.path);
            if ancs.iter().any(|a| folded_set.contains(a)) {
                continue;
            }
            if visible_count >= MAX_VISIBLE_ROWS {
                continue;
            }
            let depth = ancs.len() + 1;
            max_depth = max_depth.max(depth);
            visible_count += 1;
        }
    }

    let clamped_depth = max_depth.clamp(1, 5);
    let plinth_w = (11.8 + (clamped_depth as f64) * 1.45).clamp(14.5, 20.5);
    let plinth_d = (3.6 + (visible_count as f64) * FS_TREE_ROW_PITCH).max(6.4);
    (plinth_w, plinth_d)
}

/// Single-source-of-truth aggregate `(total_w, total_d)` calculation for a project's Filesystem Island
/// (Worktrees Board + bridge channel + staged FS Tree plinth), shared identically between
/// `FloorPlacer` and `emit_project_fs_island`.
pub fn fs_island_dimensions(
    proj: &ProjectVizState,
    folded_set: &BTreeSet<String>,
) -> (f64, f64) {
    let (wt_w, wt_d) = worktree_board_dimensions(proj);
    let (tree_w, tree_d) = fs_tree_plinth_dimensions(proj, folded_set);
    if wt_w > 0.0 {
        (wt_w + WT_BOARD_GAP + tree_w, wt_d.max(tree_d))
    } else {
        (tree_w, tree_d)
    }
}

/// Single-source-of-truth `(total_w, total_d)` dimensions of the Shared Agent Hall (`agent_hall`)
/// for `agent_count` reusable Agent Hall bays (Specialists, Human Triers, Artifact Producers; clamped to `1..=8`).
pub fn agent_hall_dimensions(agent_count: usize) -> (f64, f64) {
    let n = agent_count.min(8);
    if n == 0 {
        return (0.0, 0.0);
    }
    let w = 2.0 + (n as f64) * AGENT_BAY_W + ((n.saturating_sub(1)) as f64) * AGENT_BAY_GAP;
    (w, AGENT_FLOOR_D)
}

/// Single-source-of-truth `(total_w, total_d)` dimensions of the live Cluster Mesh pad (`cluster_mesh`)
/// holding the local host (Leader/Follower) plus connected cluster peer machines side-by-side.
pub fn cluster_mesh_dimensions(node_count: usize) -> (f64, f64) {
    let n = node_count.clamp(1, 6);
    let w = 2.0 + (n as f64) * CLUSTER_NODE_BAY_W + ((n.saturating_sub(1)) as f64) * CLUSTER_NODE_BAY_GAP;
    (w, CLUSTER_MESH_D)
}

/// Single-source-of-truth `(total_w, total_d)` dimensions of the Composable Contexts & Laws Deck
/// (`contexts_hub`) holding application-level Guardrails, Laws, and Guidance slabs side-by-side.
pub fn contexts_hub_dimensions(context_count: usize) -> (f64, f64) {
    let n = context_count.min(8);
    if n == 0 {
        return (0.0, 0.0);
    }
    let w = (2.0 + (n as f64) * CONTEXT_SLAB_W + ((n.saturating_sub(1)) as f64) * CONTEXT_SLAB_GAP)
        .max(15.0);
    (w, CONTEXTS_HUB_D)
}

/// Local bounds of an FS Island relative to its anchor (`min_x = 0, min_y = 0`).
pub fn fs_island_local_bounds(
    proj: &ProjectVizState,
    folded_set: &BTreeSet<String>,
) -> IsoBounds {
    let (w, d) = fs_island_dimensions(proj, folded_set);
    // Reserve a sensible minimum height (`12.0`) when the workspace was just bound and the first
    // `WorkspaceTreeSnapshot` hasn't landed yet, so neighbors don't crowd the island right away.
    let eff_d = if proj.fs_entries.is_empty() {
        d.max(12.0)
    } else {
        d
    };
    IsoBounds::new(0.0, 0.0, 0.0, w, eff_d, 3.0)
}

/// Occupied group entry registered in [`FloorPlacer`].
#[derive(Debug, Clone)]
pub struct OccupiedGroup {
    pub node_id: String,
    pub bounds: IsoBounds,
    /// Optional custom clearance override when checking against a specific node (e.g. an FS island
    /// attached tightly beside its own parent project).
    pub gap_override: Option<f64>,
}

/// Directional growth preference when resolving a placement collision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlacementBias {
    /// Prefer expanding east (`+x`) and south (`+y`) — natural factory growth direction for projects.
    EastSouth,
    /// Prefer staying tight around the preferred anchor (e.g. FS islands attached near their parent).
    NearestRadial,
}

/// Deterministic bounds-aware floor placer that finds the closest snapped, non-overlapping anchor
/// for any newly spawned grouped object.
#[derive(Debug, Default)]
pub struct FloorPlacer {
    occupied: Vec<OccupiedGroup>,
}

impl FloorPlacer {
    pub fn new() -> Self {
        Self {
            occupied: Vec::new(),
        }
    }

    pub fn add_occupied(&mut self, node_id: impl Into<String>, bounds: IsoBounds) {
        self.occupied.push(OccupiedGroup {
            node_id: node_id.into(),
            bounds,
            gap_override: None,
        });
    }

    pub fn add_occupied_with_gap(
        &mut self,
        node_id: impl Into<String>,
        bounds: IsoBounds,
        gap_override: f64,
    ) {
        self.occupied.push(OccupiedGroup {
            node_id: node_id.into(),
            bounds,
            gap_override: Some(gap_override),
        });
    }

    /// Returns `true` if placing `local_bounds` at `candidate` clears every occupied group by at
    /// least `default_gap` (or that group's `gap_override`).
    pub fn is_free(
        &self,
        candidate: IsoCoord,
        local_bounds: IsoBounds,
        default_gap: f64,
    ) -> bool {
        let world = local_bounds.at_anchor(candidate);
        for occ in &self.occupied {
            let gap = occ.gap_override.unwrap_or(default_gap);
            if world.intersects_xy(&occ.bounds, gap) {
                return false;
            }
        }
        true
    }

    /// Find the closest grid-snapped anchor to `preferred` where `local_bounds` does not overlap
    /// any registered occupied group (respecting `default_gap` aisle clearance).
    ///
    /// Always checks `preferred` verbatim first so clean, uncollided default layouts stay exact.
    pub fn place(
        &self,
        preferred: IsoCoord,
        local_bounds: IsoBounds,
        default_gap: f64,
        snap_step: f64,
        bias: PlacementBias,
    ) -> IsoCoord {
        if self.is_free(preferred, local_bounds, default_gap) {
            return preferred;
        }

        let step = snap_step.max(1.0);
        // Coarse lattice search stride keeps search fast even across sprawling multi-project floors.
        let stride = (step * 2.0).max(2.0);
        let base_x = (preferred.x / step).round() * step;
        let base_y = (preferred.y / step).round() * step;

        let mut best: Option<(f64, IsoCoord)> = None;

        // 1. Check exact boundary-hugging candidates just outside every blocking obstacle first!
        //    This finds tight, clean aisle-aligned slots immediately without overshooting by a ring.
        let mut boundary_xs: Vec<f64> = vec![base_x];
        let mut boundary_ys: Vec<f64> = vec![base_y];
        for occ in &self.occupied {
            let gap = occ.gap_override.unwrap_or(default_gap);
            let east_x = ((occ.bounds.max_x + gap - local_bounds.min_x) / step).ceil() * step;
            let west_x = ((occ.bounds.min_x - gap - local_bounds.max_x) / step).floor() * step;
            let south_y = ((occ.bounds.max_y + gap - local_bounds.min_y) / step).ceil() * step;
            let north_y = ((occ.bounds.min_y - gap - local_bounds.max_y) / step).floor() * step;
            boundary_xs.push(east_x);
            boundary_xs.push(west_x);
            boundary_ys.push(south_y);
            boundary_ys.push(north_y);
        }

        let score_candidate = |cand: IsoCoord| -> f64 {
            let dx = cand.x - preferred.x;
            let dy = cand.y - preferred.y;
            let dist = dx.hypot(dy);
            match bias {
                PlacementBias::EastSouth => {
                    // Strongly prefer sliding east/south into open factory expansion space rather
                    // than crowding west back toward the splitter/core bus or north into the control deck.
                    let west_pen = if dx < -0.5 { (-dx) * 1.5 } else { 0.0 };
                    let north_pen = if dy < -0.5 { (-dy) * 1.0 } else { 0.0 };
                    dist + west_pen + north_pen
                }
                PlacementBias::NearestRadial => {
                    // Slight preference for staying on the same side (east/south) of parent project
                    let west_pen = if dx < -0.5 { (-dx) * 0.15 } else { 0.0 };
                    dist + west_pen
                }
            }
        };

        for &cx in &boundary_xs {
            for &cy in &boundary_ys {
                let cand = IsoCoord::new(cx, cy, preferred.z);
                if self.is_free(cand, local_bounds, default_gap) {
                    let s = score_candidate(cand);
                    if best.is_none_or(|(bs, _)| s < bs - 1e-6) {
                        best = Some((s, cand));
                    }
                }
            }
        }

        // 2. Also sweep expanding lattice rings around `preferred` in case an intermediate clear
        //    pocket sits between obstacles not aligned to a single obstacle edge.
        let max_ring = 28i32;
        for ring in 1..=max_ring {
            let min_ring_dist = ((ring - 1) as f64) * stride;
            if let Some((best_score, _)) = best
                && min_ring_dist > best_score
            {
                break;
            }
            for ix in -ring..=ring {
                for iy in -ring..=ring {
                    if ix.abs() != ring && iy.abs() != ring {
                        continue;
                    }
                    let cand = IsoCoord::new(
                        base_x + (ix as f64) * stride,
                        base_y + (iy as f64) * stride,
                        preferred.z,
                    );
                    if self.is_free(cand, local_bounds, default_gap) {
                        let s = score_candidate(cand);
                        if best.is_none_or(|(bs, _)| s < bs - 1e-6) {
                            best = Some((s, cand));
                        }
                    }
                }
            }
        }

        best.map(|(_, c)| c).unwrap_or_else(|| {
            // Ultimate fallback far east of all occupied bounds (always guaranteed non-overlapping)
            let far_x = self
                .occupied
                .iter()
                .map(|o| o.bounds.max_x)
                .fold(preferred.x, f64::max);
            let safe_x = ((far_x + default_gap - local_bounds.min_x) / step).ceil() * step;
            IsoCoord::new(safe_x, base_y, preferred.z)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render_ir::{AnimHint, IsoDir};
    use crate::sop::IsoPalette;

    #[test]
    fn sync_node_group_bounds_unions_protruding_docks_and_tool_boards() {
        let mut nodes = vec![DraggableNodeInfo {
            node_id: "project:0".into(),
            label: "PULSECHECK".into(),
            anchor: IsoCoord::new(48.0, 2.0, 0.0),
            width: 16.0,
            depth: 30.6,
            bounds: IsoBounds::from_box(48.0, 2.0, 0.0, 16.0, 30.6, 0.5),
            accent: "#862e9c".into(),
        }];

        let primitives = vec![
            RenderPrimitive::PortDock {
                id: "p_in_dock_pulsecheck".into(),
                node_id: "project:0".into(),
                role: "input".into(),
                x: 45.9,
                y: 6.9,
                z: 0.0,
                w: 2.1,
                d: 2.6,
                facing: IsoDir::NegX,
                stencil: "IN·A".into(),
                palette: IsoPalette::Purple,
                active: false,
                queued_count: 0,
                inspect: None,
            },
            RenderPrimitive::Box {
                id: "pwork_high".into(),
                node_id: "project:0".into(),
                x: 55.8,
                y: 4.0,
                z: 4.0,
                w: 3.4,
                d: 3.2,
                h: 2.5,
                palette: IsoPalette::Yellow,
                opacity: 1.0,
                dashed: false,
                struck: false,
                face_label: None,
                anim: AnimHint::Static,
                inspect: None,
            },
        ];

        sync_node_group_bounds(&mut nodes, &primitives);
        let b = nodes[0].bounds;
        assert!((b.min_x - 45.9).abs() < 1e-6, "must include west protruding dock");
        assert!((b.max_x - 64.0).abs() < 1e-6);
        assert!((b.min_y - 2.0).abs() < 1e-6);
        assert!((b.max_y - 32.6).abs() < 1e-6);
        assert!((b.max_z - 6.5).abs() < 1e-6, "must include tall stack height");
    }

    #[test]
    fn floor_placer_slides_new_group_cleanly_past_overlapping_obstacle() {
        let mut placer = FloorPlacer::new();
        // Existing large FS island occupying x = 66..85, y = 17..45
        placer.add_occupied(
            "fs:pulsecheck",
            IsoBounds::new(66.0, 17.0, 0.0, 85.0, 45.0, 3.0),
        );

        let proj_local = project_group_local_bounds(); // min_x = -2.1, max_x = 16.0, min_y = 0, max_y = 30.6
        let preferred = IsoCoord::new(84.0, 2.0, 0.0); // would start at x = 81.9, overlapping fs:pulsecheck!
        let placed = placer.place(preferred, proj_local, 4.0, 2.0, PlacementBias::EastSouth);

        let world = proj_local.at_anchor(placed);
        assert!(
            !world.intersects_xy(&IsoBounds::new(66.0, 17.0, 0.0, 85.0, 45.0, 3.0), 4.0),
            "placed bounds {world:?} must clear existing FS island by >= 4.0 cells"
        );
        // Should slide cleanly east to x = 92.0 (min_x = 89.9 >= 85.0 + 4.0 = 89.0) keeping y = 2.0!
        assert!(placed.x >= 91.0, "expected east shift past FS island, got {placed:?}");
        assert!((placed.y - 2.0).abs() < 1e-6, "should keep preferred row y=2.0, got {placed:?}");
    }
}
