use serde::{Deserialize, Serialize};

use crate::grid::IsoCoord;
use crate::sop::IsoPalette;

/// Rich hover/click inspector metadata attached to any isometric object (keeps canvas text-free!).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InspectInfo {
    pub title: String,
    pub badge: String,
    pub accent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<(String, String)>,
}

/// Interactive click action attached directly to an isometric primitive (e.g. fold folder or open visual diff).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IsoInteraction {
    /// `"fs_toggle_folder"` or `"fs_open_diff"`.
    pub action: String,
    pub project_id: String,
    pub path: String,
}

/// Cardinal isometric travel/facing direction on the `(x, y)` floor plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsoDir {
    PosX,
    NegX,
    PosY,
    NegY,
}

/// Non-color visual rail pattern distinguishing branch belts even in monochrome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BeltRailStyle {
    Solid,
    Dotted,
    Dashed,
    Chute,
}

/// Non-color directional chevron motif stamped along a belt surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BeltChevronStyle {
    Single,
    Double,
    Bracketed,
}

/// Distinct 3D silhouette for routed clause blocks & burst bundles so type is legible without color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParcelShape {
    /// Stacked multi-message burst bundle strapped with a crimson cutoff band (`burst_in`: History Stack -> Categorizer).
    Bundle,
    /// Outgoing assistant chat reply box delivered exclusively from the Outbound Chat Bus (`outbound_chat`: Outbound Bus -> History Stack).
    Reply,
    /// Stepped work-ticket crate with raised header lip (`project` / `new_project`).
    Ticket,
    /// Bevelled pill/tile with double-ring corner notch (`general` / Q AI).
    Pill,
    /// Notched diamond-top parcel with corner brackets (`unsure` / ? Lookback AI).
    Parcel,
    /// Flattened thin wafer with strike slash (`fluff`).
    Chip,
    /// Loupe-notched slab (`discovery`).
    Loupe,
}

/// Typed mechanical exit port mounted on a deterministic [`RenderPrimitive::SplitterHub`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SplitterExit {
    pub id: String,
    pub facing: IsoDir,
    pub stencil: String,
    pub route_key: String,
    pub palette: IsoPalette,
    pub offset_x: f64,
    pub offset_y: f64,
}

/// Hint telling the 60fps custom viewport how to animate newly spawned or active primitives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnimHint {
    Static,
    DropIn,
    CutoffSlice,
    BeltFlow,
    PulseActive,
    ArcBin,
}

/// Top-level procedural isometric primitive emitted in world iso cell coordinates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RenderPrimitive {
    /// Solid 3-face shaded isometric prism (`x, y, z, w, d, h` in exact iso cells).
    Box {
        id: String,
        node_id: String,
        x: f64,
        y: f64,
        z: f64,
        w: f64,
        d: f64,
        h: f64,
        palette: IsoPalette,
        opacity: f64,
        dashed: bool,
        struck: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        face_label: Option<String>,
        anim: AnimHint,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inspect: Option<InspectInfo>,
    },
    /// Animated conveyor belt along `+x` with moving directional chevrons.
    Belt {
        id: String,
        node_id: String,
        x: f64,
        y: f64,
        z: f64,
        length: f64,
        width: f64,
        palette: IsoPalette,
        active_flow: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inspect: Option<InspectInfo>,
    },
    /// Translucent crimson isometric slicing plane rendered right at a burst cutoff seam.
    CutoffPlane {
        id: String,
        node_id: String,
        x: f64,
        y: f64,
        z: f64,
        w: f64,
        d: f64,
        badge: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inspect: Option<InspectInfo>,
    },
    /// World-space iso arrow connecting two draggable nodes or steering onto an agent.
    Connector {
        id: String,
        from: IsoCoord,
        to: IsoCoord,
        color: String,
        dashed: bool,
        animated: bool,
        /// Source draggable node ID (`"global"`, `"project:0"`, `"scheduler"`, `"agent_hall"`,
        /// `"cluster_mesh"`, `"fs:<proj>@<node>"`, etc.) for hover-triggered line reveal.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_node_id: Option<String>,
        /// Destination draggable node ID for hover-triggered line reveal.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to_node_id: Option<String>,
        /// Optional sub-entity focus ID (e.g. a specialist profile ID, schedule task ID, or
        /// cluster node bay index) so hovering one bay/card reveals only its own lines.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        focus_id: Option<String>,
        /// Visibility tier: `"always"` (bare-minimum local structural lines), `"active_or_hover"`
        /// (live work conduits visible only while firing or hovered), or `"hover"` (reference/context
        /// wiring hidden at rest and revealed cleanly on hover/pin).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        visibility: Option<String>,
    },
    /// Elevated architectural conduit wire showing where an application-level Composable Context
    /// (`Law`, `Guardrail`, `Guidance`, `Capability`) on `contexts_hub` is actively applied.
    ContextWire {
        id: String,
        context_id: String,
        context_label: String,
        /// `"guardrail"`, `"law"`, `"guidance"`, or `"capability"`.
        context_kind: String,
        /// Source draggable node (`"contexts_hub"`) so dragging either end updates the wire live.
        from_node_id: String,
        /// Destination draggable node (`"project:0"`, `"agent_hall"`, `"lane_ops"`).
        to_node_id: String,
        /// `"project_manager"`, `"builder"`, `"specialist"`, or `"system_ops"`.
        target_role: String,
        /// Short readable target chip (e.g. `"PM · hazy-trade"`, `"PI · hazy-trade"`, `"SYSTEM OPS"`).
        target_label: String,
        from: IsoCoord,
        to: IsoCoord,
        color: String,
        /// Higher arch & luminous accent for high-priority Guardrails or explicitly highlighted wires.
        elevated: bool,
        dashed: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inspect: Option<InspectInfo>,
    },
    /// Off-grid external cable emerging from beyond the factory horizon and plugging into the
    /// Leader Intake Port (clients like STUDIO/CLI/MOBILE/TUI and remote NetBird/Tailscale peers).
    ExternalCable {
        id: String,
        node_id: String,
        /// Far off-grid origin point (fades smoothly into the outer isometric grid).
        from: IsoCoord,
        /// First orthogonal isometric elbow turning from the outer lane toward the port face.
        elbow_outer: IsoCoord,
        /// Second orthogonal isometric elbow aligning with the exact plug socket on the Leader Port.
        elbow_inner: IsoCoord,
        /// Exact socket plug-in coordinate on the Leader Intake Port.
        to: IsoCoord,
        /// Primary inline cable badge label (e.g., `"STUDIO"`, `"CLI"`, `"MOBILE"`, `"PEER · laptop"`).
        label: String,
        /// Optional compact transport/count detail (e.g., `"ws · 2m"`, `"uds · 1m"`, `"netbird"`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        /// Accent hex color for the cable trace, socket LED, pulse beads, and pill border.
        color: String,
        /// Animated flow direction: `"inbound"`, `"outbound"`, or `"idle"`.
        flow: String,
        /// Highlights the cable with brighter trace + soft halo when active.
        active: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inspect: Option<InspectInfo>,
    },
    /// Minimalist floor title stamped along a node's front edge (e.g. `INGRESS`, `HISTORY STACK`).
    FloorCaption {
        id: String,
        node_id: String,
        at: IsoCoord,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        metric: Option<String>,
        color: String,
    },
    /// Crisp readable model label anchored above a building's distinct green LLM model box.
    ModelTag {
        id: String,
        node_id: String,
        at: IsoCoord,
        /// Real model ID for the active/last call (or explicit `"unknown"` when unavailable).
        model_label: String,
        /// Lifecycle state of this LLM call site (`idle`, `calling`, `completed`, `failed`).
        status: String,
        /// Optional compact call metric (e.g., `"calling…"`, `"142 out"`, `"1c"`, `"idle"`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inspect: Option<InspectInfo>,
    },
    /// Radial burst countdown clock mounted on the Burst Crate wing attached to the History Stack.
    TimerDial {
        id: String,
        node_id: String,
        at: IsoCoord,
        is_open: bool,
        buffered_count: usize,
        max_messages: usize,
        quiet_ratio: f64,
        max_ratio: f64,
        quiet_remaining_ms: u64,
        max_remaining_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inspect: Option<InspectInfo>,
    },
    /// Interactive 3D isometric folder prism or file slab inside a project's Node Platform Island.
    FsNode {
        id: String,
        node_id: String,
        project_id: String,
        /// Canonical cluster node/worker ID hosting this filesystem island (e.g. `node-...` or `"local"`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worker_id: Option<String>,
        /// Canonical path of the staged worktree this file/folder belongs to (if known).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree_path: Option<String>,
        /// Relative POSIX path from workspace root (`""` for the root folder).
        path: String,
        /// Short display name (e.g. `"src"`, `"main.rs"`, `"pulsecheck/"`).
        name: String,
        is_dir: bool,
        folded: bool,
        /// `"clean"`, `"modified"`, `"added"`, `"deleted"`, or `"renamed"`.
        status: String,
        /// Number of modified/added/deleted descendant files (used for folded notification badges!).
        changed_descendants: usize,
        added_lines: u32,
        removed_lines: u32,
        /// Monotonic event seq of the latest harness edit touching this file (or a hidden descendant when folded).
        last_edit_seq: u64,
        x: f64,
        y: f64,
        z: f64,
        w: f64,
        d: f64,
        h: f64,
        palette: IsoPalette,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inspect: Option<InspectInfo>,
    },
    /// Interactive 3D isometric worktree slab mounted on a project's Node Platform Worktrees Board.
    WorktreeNode {
        id: String,
        node_id: String,
        project_id: String,
        /// Canonical cluster node/worker ID hosting this worktree checkout.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worker_id: Option<String>,
        /// Canonical filesystem path of this git worktree checkout.
        path: String,
        /// Short display label stamped on the 3D slab (e.g. `"master"`, `"feat/auth"`).
        label: String,
        /// Checked-out branch name (`None` when detached HEAD).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
        /// Short commit hash at HEAD.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        head_commit: Option<String>,
        /// Zero-based index inside the project's full worktrees list.
        index: usize,
        /// Total number of worktrees in the project's list.
        total_count: usize,
        is_main: bool,
        is_detached: bool,
        is_locked: bool,
        is_prunable: bool,
        dirty_count: usize,
        #[serde(default)]
        ahead_count: usize,
        #[serde(default)]
        behind_count: usize,
        #[serde(default)]
        touched_areas: Vec<String>,
        #[serde(default)]
        desired_worktree_limit: u8,
        /// `true` when this worktree is currently staged/displayed on the FS Tree Stage beside the board.
        is_staged: bool,
        /// `true` when this worktree is currently checked out as the project's active bound workspace (`git ws`).
        is_active_workspace: bool,
        x: f64,
        y: f64,
        z: f64,
        w: f64,
        d: f64,
        h: f64,
        palette: IsoPalette,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inspect: Option<InspectInfo>,
    },
    /// Clickable UI button chip mounted directly on an isometric node (e.g. `Unfold All` / `Fold All`).
    IsoActionChip {
        id: String,
        node_id: String,
        at: IsoCoord,
        label: String,
        action: String,
        project_id: String,
        /// Optional cluster node/worker ID when this chip targets a specific per-node island.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worker_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_path: Option<String>,
        accent: String,
        #[serde(default)]
        disabled: bool,
    },
    /// Floating notification / delta badge anchored to an isometric folder or file prism.
    IsoBadge {
        id: String,
        node_id: String,
        at: IsoCoord,
        text: String,
        bg: String,
        fg: String,
        #[serde(default)]
        pulse: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inspect: Option<InspectInfo>,
    },
    /// Animated 3D energy beam + ripple ring from a Builder Station directly to a modified file or folded ancestor folder.
    FileEditBeam {
        id: String,
        project_id: String,
        from_node_id: String,
        to_node_id: String,
        from: IsoCoord,
        to: IsoCoord,
        color: String,
        label: String,
        path: String,
        status: String,
        event_seq: u64,
    },
    /// Standing 3D isometric roadside billboard / advert banner sign mounted on twin steel posts,
    /// reusable across any platform (`agent_hall`, `project:*`, `scheduler`, `global`, etc.).
    RoadsideBanner {
        id: String,
        node_id: String,
        x: f64,
        y: f64,
        z: f64,
        /// Signboard width along the billboard axis (`+x` when `facing=PosY`, `+y` when `facing=PosX`).
        w: f64,
        /// Signboard depth / thickness perpendicular to the billboard face.
        d: f64,
        /// Elevated signboard panel height along `+z`.
        h: f64,
        /// Support post height from curb base `z` up to the bottom of the signboard.
        post_h: f64,
        /// Billboard front-face orientation (`PosY` = south-facing along `+x` road; `PosX` = east-facing along `+y` road).
        facing: IsoDir,
        /// Bold uppercase headline painted onto the perspective-sheared billboard face.
        headline: String,
        /// Optional smaller tagline painted below the headline.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subtitle: Option<String>,
        /// Signature top-ribbon & tagline accent color (CSS hex).
        accent: String,
        palette: IsoPalette,
        /// Render twin miniature roadside floodlights along the top billboard rim.
        #[serde(default)]
        lamps: bool,
        anim: AnimHint,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inspect: Option<InspectInfo>,
    },
    /// Reusable orthogonal multi-segment conveyor belt with non-color rail/chevron cues.
    BeltRun {
        id: String,
        node_id: String,
        route_key: String,
        waypoints: Vec<IsoCoord>,
        width: f64,
        palette: IsoPalette,
        rail_style: BeltRailStyle,
        chevron_style: BeltChevronStyle,
        active_flow: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inspect: Option<InspectInfo>,
    },
    /// Reusable architectural output or input dock bay mounted onto a factory building.
    PortDock {
        id: String,
        node_id: String,
        /// `"output"` or `"input"`.
        role: String,
        x: f64,
        y: f64,
        z: f64,
        w: f64,
        d: f64,
        facing: IsoDir,
        stencil: String,
        palette: IsoPalette,
        active: bool,
        queued_count: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inspect: Option<InspectInfo>,
    },
    /// Deterministic mechanical diverter/splitter hub (code-driven; never an LLM building).
    SplitterHub {
        id: String,
        node_id: String,
        x: f64,
        y: f64,
        z: f64,
        w: f64,
        d: f64,
        in_facing: IsoDir,
        exits: Vec<SplitterExit>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        active_exit_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inspect: Option<InspectInfo>,
    },
    /// Routed clause block traveling along the Categorizer trunk, through the Splitter Hub,
    /// down its typed branch belt, onto the destination input dock, and into the factory housing.
    ConveyorParcel {
        id: String,
        route_id: String,
        burst_id: String,
        clause_index: usize,
        route_seq: u64,
        batch_slot: usize,
        batch_size: usize,
        lane: String,
        target_node_id: String,
        exit_id: String,
        shape: ParcelShape,
        glyph: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sub_glyph: Option<String>,
        palette: IsoPalette,
        /// Waypoints from Categorizer output dock -> trunk -> splitter -> branch -> destination `in` dock.
        path: Vec<IsoCoord>,
        /// Index inside `path` corresponding to the splitter hub center (drives diverter vane swing).
        splitter_waypoint_index: usize,
        /// Interior factory intake threshold where the parcel slides after landing at the `in` dock.
        entry_target: IsoCoord,
        /// Whether the destination factory already claimed/settled this clause (e.g., `ResponderStarted` fired).
        factory_claimed: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inspect: Option<InspectInfo>,
    },
}

/// Axis-aligned 3D bounding box in isometric grid cells (`x`, `y`, `z`).
/// Captures the true aggregate footprint of a grouped object (base pad + docks + tool boards + stacks).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct IsoBounds {
    pub min_x: f64,
    pub min_y: f64,
    pub min_z: f64,
    pub max_x: f64,
    pub max_y: f64,
    pub max_z: f64,
}

impl IsoBounds {
    pub const fn new(
        min_x: f64,
        min_y: f64,
        min_z: f64,
        max_x: f64,
        max_y: f64,
        max_z: f64,
    ) -> Self {
        Self {
            min_x,
            min_y,
            min_z,
            max_x,
            max_y,
            max_z,
        }
    }

    pub fn from_box(x: f64, y: f64, z: f64, w: f64, d: f64, h: f64) -> Self {
        Self {
            min_x: x,
            min_y: y,
            min_z: z,
            max_x: x + w.max(0.0),
            max_y: y + d.max(0.0),
            max_z: z + h.max(0.0),
        }
    }

    pub fn width(&self) -> f64 {
        (self.max_x - self.min_x).max(0.0)
    }

    pub fn depth(&self) -> f64 {
        (self.max_y - self.min_y).max(0.0)
    }

    pub fn height(&self) -> f64 {
        (self.max_z - self.min_z).max(0.0)
    }

    pub fn union(&self, other: Self) -> Self {
        Self {
            min_x: self.min_x.min(other.min_x),
            min_y: self.min_y.min(other.min_y),
            min_z: self.min_z.min(other.min_z),
            max_x: self.max_x.max(other.max_x),
            max_y: self.max_y.max(other.max_y),
            max_z: self.max_z.max(other.max_z),
        }
    }

    pub fn translated(&self, dx: f64, dy: f64, dz: f64) -> Self {
        Self {
            min_x: self.min_x + dx,
            min_y: self.min_y + dy,
            min_z: self.min_z + dz,
            max_x: self.max_x + dx,
            max_y: self.max_y + dy,
            max_z: self.max_z + dz,
        }
    }

    /// Translate local group bounds (relative to the group's anchor) into world grid coordinates.
    pub fn at_anchor(&self, anchor: IsoCoord) -> Self {
        self.translated(anchor.x, anchor.y, anchor.z)
    }

    /// True if two bounds overlap in the XY floor plane (including a required clearance `gap`).
    pub fn intersects_xy(&self, other: &Self, gap: f64) -> bool {
        let eps = 1e-4;
        self.min_x < other.max_x + gap - eps
            && self.max_x + gap - eps > other.min_x
            && self.min_y < other.max_y + gap - eps
            && self.max_y + gap - eps > other.min_y
    }
}

/// Draggable node footprint metadata used for hit-testing, ghost-cell snap previews,
/// conveyor obstacle avoidance, and non-overlapping placement of newly spawned objects.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DraggableNodeInfo {
    pub node_id: String,
    pub label: String,
    pub anchor: IsoCoord,
    pub width: f64,
    pub depth: f64,
    /// True aggregate 3D bounding box across all structural primitives belonging to this group.
    pub bounds: IsoBounds,
    pub accent: String,
}

fn default_from_node() -> String {
    "belt".to_string()
}

fn default_flow_kind() -> String {
    "route".to_string()
}

/// First-class interactive routing choice or outgoing LLM answer flow emitted by `IsoSceneEngine`.
/// Drives animated 3D isometric arcs, destination spotlight halos, and the interactive Route Inspector.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RouteDecisionViz {
    pub id: String,
    pub burst_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burst_seq: Option<u64>,
    pub clause_index: usize,
    pub lane: String,
    pub intent: String,
    #[serde(default = "default_flow_kind")]
    pub flow_kind: String,
    #[serde(default = "default_from_node")]
    pub from_node_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub priority: i32,
    pub title: String,
    pub directive: String,
    pub reasoning: String,
    pub action_summary: String,
    pub target_node_id: String,
    pub target_label: String,
    /// Primitive IDs on the isometric canvas (clause trays, queued/active work slabs, Q/? cards, out ports)
    /// that link directly to this decision/flow when hovered or clicked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked_prim_ids: Vec<String>,
    /// Start point in isometric grid space (clause tray or LLM building `out` port).
    pub from: IsoCoord,
    /// Landing point in isometric grid space (building `in` dock, Project floor, Fluff Bin, or History/Chat).
    pub to: IsoCoord,
    pub palette: IsoPalette,
    pub color: String,
    pub short_badge: String,
}

fn default_true() -> bool {
    true
}

/// Live or recent animated Courier Bot delivery mission across the isometric floor
/// (e.g. Global Scheduler -> Project Docking Pad, or Shared Read-Only Agent Hall -> Project Docking Pad).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CourierMissionViz {
    pub id: String,
    pub project_id: String,
    /// `"scheduler"`, `"agent"`, `"timer"`, or `"listener"`.
    pub source_kind: String,
    pub source_id: String,
    pub label: String,
    pub trigger_reason: String,
    /// Floor world departure coordinate (Global Scheduler or Shared Agent Hall bay).
    pub origin: IsoCoord,
    /// Floor world stand coordinate beside the target project's Docking Pad (`DOCK`).
    pub dock_stand: IsoCoord,
    /// Exact Docking Pad drop target coordinate (for the handoff transfer arc & ring).
    pub dock_target: IsoCoord,
    /// Monotonic event tick when this delivery fired (`event_count` at arrival).
    pub event_tick: u64,
    /// Current `IsoSceneEngine::event_count` for deterministic scrubbing & live playback.
    pub current_tick: u64,
    /// `"handoff"`, `"returning"`, or `"idle"`.
    pub phase: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_model: Option<String>,
}

/// Interactive model/harness switcher metadata attached to an AI building on the isometric map
/// (linked by `linked_prim_ids` so clicking the building housing, green LLM cube, or floating
/// `ModelTag` pill opens its game menu with instant 1-click model & harness switching).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildingModelTarget {
    /// Stable UI key (`"builder:<project_id>"`, `"agent_profile:<profile_id>"`, `"categorizer"`,
    /// `"outbound_composer"`, `"lane_q"`, `"lane_unsure"`, `"system_ops"`, `"project_manager:<id>"`).
    pub id: String,
    /// `"builder"`, `"agent_profile"`, or `"llm_building"`.
    pub kind: String,
    /// Human-readable building title displayed in the game menu header.
    pub label: String,
    /// Target identifier sent to the backend (`project_id`, `profile_id`, or control-plane slot key).
    pub target_id: String,
    /// Optional builder harness (`"pi"`, `"codex"`, `"claude"`, `"agy"`) for `"builder"` targets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    /// Current effective model ID rendered on this building.
    pub current_model: String,
    /// Default/fallback model ID (used for Reset to Default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    /// True if an explicit per-building model override is currently active.
    #[serde(default)]
    pub is_override: bool,
    /// Isometric primitive IDs (housing, plinth, green model cube, floating `ModelTag`) that open
    /// this building's model switcher in the game menu.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked_prim_ids: Vec<String>,
}

/// Compact summary of one tracked project on the Iso floor for visual mat show/hide & solo-focus controls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectVisibilitySummary {
    pub id: String,
    pub name: String,
    /// Primary node key on the Iso floor (`project:<slot>`), matching `DraggableNodeInfo.node_id`.
    pub node_id: String,
    pub accent: String,
    pub active: bool,
    pub queued_count: usize,
    pub hidden: bool,
}

/// Complete scene frame emitted by `IsoSceneEngine::render_scene()` for our custom 60fps viewport.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RenderScene {
    pub show_grid: bool,
    #[serde(default = "default_true")]
    pub show_fs_tree: bool,
    pub snap_step: f64,
    pub nodes: Vec<DraggableNodeInfo>,
    pub primitives: Vec<RenderPrimitive>,
    #[serde(default)]
    pub routes: Vec<RouteDecisionViz>,
    /// Chronologically active route ID for the current event step (`None` grays out all past arcs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_route_id: Option<String>,
    /// Active & parked Packet Courier Bot delivery missions driven directly by live scheduler/hook/agent events.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub courier_missions: Vec<CourierMissionViz>,
    /// Interactive model/harness controls for every AI building on the isometric floor.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub building_models: Vec<BuildingModelTarget>,
    /// Project IDs currently hidden visually from the isometric floor (state remains tracked live).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden_projects: Vec<String>,
    /// All tracked projects (both visible and visually hidden) for Iso Studio focus/visibility controls.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub all_projects: Vec<ProjectVisibilitySummary>,
}
