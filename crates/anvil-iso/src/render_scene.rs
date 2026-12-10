use std::collections::{BTreeMap, BTreeSet, HashMap};

use anvil_tools::{
    CapabilityKind, ComposableContext, CompositionRole, ContextKind, HarnessFactoryId,
    ProjectManagerTool, ToolGroup, ToolTarget, compose_contexts_for_target,
};

use crate::belt_router::{BeltRouter, BeltSpec, BeltTerminal, ObstacleRect};
use crate::events::VizEventKind;
use crate::floor_layout::{
    AGENT_BAY_GAP, AGENT_BAY_W, AGENT_FLOOR_D, CLUSTER_NODE_BAY_GAP, CLUSTER_NODE_BAY_W,
    CONTEXT_SLAB_GAP, CONTEXT_SLAB_W, MAX_VISIBLE_WORKTREES, WT_BOARD_GAP, agent_hall_dimensions,
    cluster_mesh_dimensions, contexts_hub_dimensions, fs_island_dimensions,
    fs_tree_plinth_dimensions, preferred_project_slot, sync_node_group_bounds,
    worktree_board_dimensions,
};
use crate::grid::IsoCoord;
use crate::parts::IsoPart;
use crate::render_ir::{
    AnimHint, BeltChevronStyle, BeltRailStyle, BuildingModelTarget, CourierMissionViz,
    DraggableNodeInfo, InspectInfo, IsoBounds, IsoDir, ParcelShape, RenderPrimitive, RenderScene,
    RouteDecisionViz, SplitterExit,
};
use crate::rules::BehaviorOp;
use crate::scene::{
    BuilderSlotViz, BurstBeltStatus, DaemonTopologyViz, FactoryCapabilityCallViz, IsoSceneEngine,
    LlmCallSiteState, ProjectVizState, ancestor_dirs, default_model_for_harness,
    effective_builder_slots, effective_staged_worktree_index, effective_worktrees,
    keep_worktree_in_view, palette_for_part, project_palette, render_template,
};
use crate::sop::IsoPalette;

fn palette_for_tool_group(group: ToolGroup) -> IsoPalette {
    match group {
        ToolGroup::Stack | ToolGroup::Schema | ToolGroup::Routing => IsoPalette::Purple,
        ToolGroup::Inspect | ToolGroup::Steward | ToolGroup::Context | ToolGroup::Cluster => {
            IsoPalette::Cyan
        }
        ToolGroup::Lease | ToolGroup::Builder | ToolGroup::Hook | ToolGroup::Config => {
            IsoPalette::Blue
        }
        ToolGroup::Control | ToolGroup::Terminal => IsoPalette::Green,
        ToolGroup::Browser => IsoPalette::Purple,
    }
}

const MAX_RENDERED_PROJECTS: usize = 8;

fn project_fallback(pidx: usize) -> IsoCoord {
    preferred_project_slot(pidx)
}

fn harness_bay_palette(harness: &str) -> IsoPalette {
    match harness.trim().to_ascii_lowercase().as_str() {
        "codex" => IsoPalette::Blue,
        "claude" => IsoPalette::Purple,
        "agy" => IsoPalette::Cyan,
        "pi" => IsoPalette::Green,
        _ => IsoPalette::Cyan,
    }
}

fn harness_accent_hex(harness: &str) -> &'static str {
    match harness.trim().to_ascii_lowercase().as_str() {
        "codex" => "#1d4ed8",
        "claude" => "#7e22ce",
        "agy" => "#0891b2",
        "pi" => "#15803d",
        _ => "#0e7490",
    }
}

fn cluster_platform_badge(os: &str, environment: &str, capabilities: &[String]) -> String {
    if capabilities.iter().any(|c| c.eq_ignore_ascii_case("ios")) || os.eq_ignore_ascii_case("macos") {
        if capabilities.iter().any(|c| c.eq_ignore_ascii_case("ios")) {
            return "mac · ios".to_string();
        }
        return "macos".to_string();
    }
    if environment.eq_ignore_ascii_case("archlinux")
        || capabilities.iter().any(|c| c.eq_ignore_ascii_case("archlinux"))
    {
        return "arch · linux".to_string();
    }
    if environment.eq_ignore_ascii_case("wsl")
        || capabilities.iter().any(|c| c.eq_ignore_ascii_case("wsl"))
    {
        return "wsl · linux".to_string();
    }
    let os_clean = os.trim();
    if !os_clean.is_empty() {
        return os_clean.to_ascii_lowercase();
    }
    "mesh node".to_string()
}

fn format_compact_bytes(bytes: u64) -> String {
    if bytes == 0 {
        "0 B".to_string()
    } else if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn contract_channel_label(harness: &str) -> &'static str {
    match harness.trim().to_ascii_lowercase().as_str() {
        "codex" => "developerInstructions + thread/inject_items",
        "claude" => "--append-system-prompt + turn contract delta",
        "agy" => "stream-json turn-prefix contract delta",
        _ => "anvil-stack-section.ts (before_agent_start)",
    }
}

fn short_scope_label(slot: &BuilderSlotViz) -> String {
    if let Some(first) = slot.owned_paths.first() {
        let trimmed = first.trim().trim_end_matches("/**");
        let base = if trimmed.is_empty() {
            first.trim()
        } else {
            trimmed
        };
        let shortened = shorten_wt_label(base, 11);
        if slot.owned_paths.len() > 1 {
            format!("{shortened} +{}", slot.owned_paths.len() - 1)
        } else {
            shortened
        }
    } else if let Some(role) = slot.role.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
        shorten_wt_label(&role.to_ascii_uppercase(), 12)
    } else {
        format!("contract r{}", slot.stack_revision)
    }
}

fn resolve_display_worker_label(worker_id: &str, topo: Option<&DaemonTopologyViz>) -> String {
    let trimmed = worker_id.trim();
    if trimmed.is_empty() || trimmed == "local" {
        return topo
            .map(|t| t.node_label.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("local")
            .to_string();
    }
    if let Some(t) = topo {
        if t.node_id == trimmed || t.node_label == trimmed {
            if !t.node_label.trim().is_empty() {
                return t.node_label.clone();
            }
            return "local".to_string();
        }
        if let Some(peer) = t
            .peers
            .iter()
            .find(|p| p.node_id == trimmed || p.label == trimmed)
            && !peer.label.trim().is_empty()
        {
            return peer.label.clone();
        }
    }
    if trimmed.starts_with("node-") && trimmed.len() > 13 {
        return format!("{}…", &trimmed[..10]);
    }
    trimmed.to_string()
}

fn is_remote_worker_id(worker_id: &str, topo: Option<&DaemonTopologyViz>) -> bool {
    let trimmed = worker_id.trim();
    !trimmed.is_empty()
        && trimmed != "local"
        && topo
            .map(|t| t.node_id != trimmed && t.node_label != trimmed)
            .unwrap_or(true)
}

/// Computes `(bay_x, bay_w)` for builder slot `idx` out of `slot_count` bays.
/// Anchors the rightmost edge at `pcell.x + 15.6` when multi-bay so bays never overlap the
/// adjacent Worktrees Board / Filesystem Island at `pcell.x + 18.0`.
fn builder_bay_layout(pcell: IsoCoord, slot_count: usize, idx: usize) -> (f64, f64) {
    if slot_count <= 1 {
        return (pcell.x + 0.8, 14.4);
    }
    let bay_w = 8.8;
    let gap = 1.6;
    let total_w = (slot_count as f64) * bay_w + ((slot_count - 1) as f64) * gap;
    let start_x = (pcell.x + 15.6) - total_w;
    (start_x + (idx as f64) * (bay_w + gap), bay_w)
}

fn find_slot_index(slots: &[BuilderSlotViz], harness_hint: Option<&str>) -> usize {
    if let Some(h) = harness_hint.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(pos) = slots.iter().position(|s| s.harness.eq_ignore_ascii_case(h)) {
            return pos;
        }
    }
    0
}

fn builder_bay_reactor_center(
    pcell: IsoCoord,
    slots: &[BuilderSlotViz],
    harness_hint: Option<&str>,
) -> IsoCoord {
    let idx = find_slot_index(slots, harness_hint);
    let (bay_x, _) = builder_bay_layout(pcell, slots.len(), idx);
    IsoCoord::new(bay_x + 2.25, pcell.y + 27.5, 2.75)
}

fn builder_bay_lease_center(
    pcell: IsoCoord,
    slots: &[BuilderSlotViz],
    harness_hint: Option<&str>,
) -> IsoCoord {
    let idx = find_slot_index(slots, harness_hint);
    let (bay_x, _) = builder_bay_layout(pcell, slots.len(), idx);
    let offset_x = if slots.len() <= 1 { 3.3 } else { 2.4 };
    IsoCoord::new(bay_x + offset_x, pcell.y + 22.25, 1.55)
}

fn extract_harness_hint_from_text(text: &str) -> Option<&'static str> {
    let lower = text.to_ascii_lowercase();
    for h in ["claude", "codex", "agy", "pi"] {
        if lower.contains(&format!("\"{h}\""))
            || lower.contains(&format!("harness={h}"))
            || lower.contains(&format!("harness: {h}"))
            || lower.contains(&format!("harness:{h}"))
            || lower.contains(&format!("→ {h}"))
            || lower.contains(&format!("to {h}"))
        {
            return Some(h);
        }
    }
    None
}

fn intent_sub_glyph(intent: &str) -> Option<&'static str> {
    match intent {
        "new_work" => Some("+"),
        "steer" => Some("↻"),
        "amend" => Some("✎"),
        "cancel" => Some("×"),
        "question" => Some("?"),
        "status_check" => Some("◎"),
        _ => None,
    }
}

fn project_tool_slot_origin(pcell: IsoCoord, row: usize, col: usize) -> (f64, f64) {
    (
        pcell.x + 0.85 + (col as f64) * 2.38,
        pcell.y + 10.85 + (row as f64) * 1.56,
    )
}

fn project_tool_center(pcell: IsoCoord, tool_name: &str) -> IsoCoord {
    if let Some(tool) = ProjectManagerTool::from_name(tool_name) {
        let (x, y) = project_tool_slot_origin(pcell, tool.row(), tool.col());
        IsoCoord::new(x + 1.01, y + 0.66, 1.55)
    } else {
        pcell.add(2.95, 6.1, 4.0)
    }
}

impl IsoSceneEngine {
    /// Emit the clean, minimalist Houdini-style [`RenderScene`] IR for our custom 60fps
    /// isometric viewport. Keeps the canvas crisp and sculptural while attaching rich
    /// [`InspectInfo`] metadata to every interactive slab, cutoff plane, agent, and plinth.
    pub fn render_scene(&self) -> RenderScene {
        let mut nodes: Vec<DraggableNodeInfo> = Vec::new();
        let mut primitives: Vec<RenderPrimitive> = Vec::new();
        let mut courier_missions: Vec<CourierMissionViz> = Vec::new();
        let mut building_models: Vec<BuildingModelTarget> = Vec::new();

        let history_cell = self.anchor("history", IsoCoord::new(-13.0, 0.0, 0.0));
        let belt_cell = self.anchor("belt", IsoCoord::new(19.0, 0.0, 0.0));
        let splitter_cell = self.anchor("router_splitter", IsoCoord::new(35.0, 6.0, 0.0));
        let outbound_bus_cell = self.anchor("outbound_bus", IsoCoord::new(18.0, -24.0, 0.0));
        let global_cell = self.anchor("global", IsoCoord::new(48.0, -17.0, 0.0));
        let scheduler_cell = self.anchor("scheduler", IsoCoord::new(68.0, -17.0, 0.0));
        let agent_hall_cell = self.anchor("agent_hall", IsoCoord::new(85.0, -19.0, 0.0));
        let bin_cell = self.anchor("fluff_bin", IsoCoord::new(-6.0, 16.0, 0.0));
        let lane_q_cell = self.anchor("lane_q", IsoCoord::new(10.0, 23.0, 0.0));
        let lane_unsure_cell = self.anchor("lane_unsure", IsoCoord::new(-6.0, 33.0, 0.0));
        let lane_ops_cell = self.anchor("lane_ops", IsoCoord::new(28.0, 24.0, 0.0));
        let cluster_mesh_cell = self.anchor("cluster_mesh", IsoCoord::new(36.0, -42.0, 0.0));
        let contexts_hub_cell = self.anchor("contexts_hub", IsoCoord::new(48.0, -28.0, 0.0));

        // Stable sorted bay ordering for the Shared Read-Only Agent Hall (`agent_hall`).
        let mut agent_hall_ids: Vec<String> = self.global_agents.keys().cloned().collect();
        agent_hall_ids.sort();
        agent_hall_ids.truncate(4);

        let on_belt_bursts: Vec<_> = self
            .flushed_bursts
            .iter()
            .filter(|b| b.is_on_belt())
            .collect();
        let processed_bursts = self.flushed_bursts.len().saturating_sub(on_belt_bursts.len());

        // -------------------------------------------------------------------
        // Dynamic world connectors that follow dragged/snapped nodes
        // -------------------------------------------------------------------
        primitives.push(RenderPrimitive::Connector {
            id: "conn_global_cutter".into(),
            from: global_cell.add(4.0, 8.0, 0.8),
            to: belt_cell.add(6.6, 1.4, 2.2),
            color: "#3b5bdb".into(),
            dashed: true,
            animated: false,
        });

        // -------------------------------------------------------------------
        // NODE 1: COUPLED HISTORY STACK + ATTACHED BURST CRATE + OUTPUT DOCK
        // Messages persist durably to the History Stack while buffering inside the attached
        // orange Burst Crate. When the cutoff timer slices the stack, the chopped-together
        // burst bundle leaves `history_out_dock` onto the procedural `belt_history_to_cat`!
        // -------------------------------------------------------------------
        let history_out_center = history_cell.add(19.7, 4.0, 0.56);
        let history_out_edge = history_cell.add(20.6, 4.0, 0.0);
        let history_chat_in_center = history_cell.add(14.3, -0.9, 0.56);
        let history_chat_in_edge = history_cell.add(14.3, -1.8, 0.0);

        nodes.push(DraggableNodeInfo {
            node_id: "history".into(),
            label: "HISTORY + BURST CRATE".into(),
            anchor: history_cell,
            width: 18.8,
            depth: 8.0,
            bounds: IsoBounds::from_box(
                history_cell.x,
                history_cell.y,
                history_cell.z,
                18.8,
                8.0,
                0.5,
            ),
            accent: "#1971c2".into(),
        });

        // 1a. Attached West Wing: Orange Burst Crate Intake Pad + Hollow 4-Wall Crate
        primitives.push(RenderPrimitive::Box {
            id: "ingress_floor".into(),
            node_id: "history".into(),
            x: history_cell.x,
            y: history_cell.y + 0.4,
            z: 0.0,
            w: 8.4,
            d: 7.2,
            h: 0.50,
            palette: IsoPalette::Orange,
            opacity: 0.96,
            dashed: false,
            struck: false,
            face_label: None,
            anim: AnimHint::Static,
            inspect: Some(InspectInfo {
                title: "Message Ingress Burst Crate (Attached to History Stack)".into(),
                badge: format!("{} buffered", self.open_crate_seqs.len()),
                accent: "#e8590c".into(),
                subtitle: Some("anvil_messages::MessageIngress + BurstHandle".into()),
                body: Some(
                    "Physically coupled to the History Stack: rapid incoming messages persist immediately to HistoryStore while coalescing here until quiet_window, max_window, max_messages, or manual flush chops them into a bundle.".into(),
                ),
                fields: vec![
                    ("Node Cell".into(), format!("({:.0}, {:.0})", history_cell.x, history_cell.y)),
                    ("Buffered Now".into(), self.open_crate_seqs.len().to_string()),
                    ("Bursts Sealed".into(), self.flushed_bursts.len().to_string()),
                ],
            }),
        });

        // Hollow crate BACK walls (drawn before messages inside)
        push_hollow_crate_back(
            &mut primitives,
            "history",
            "crate",
            history_cell.add(0.7, 1.0, 0.50),
            7.0,
            5.2,
            2.6,
            IsoPalette::Orange,
        );

        // Open messages sitting INSIDE the hollow crate
        if let Some(crate_rule) = self
            .rules
            .find(VizEventKind::MessageStored, BehaviorOp::FillCrate)
        {
            let pal = palette_for_part(crate_rule.part, IsoPalette::Blue);
            for (i, seq) in self.open_crate_seqs.iter().enumerate() {
                let col = (i % 2) as f64;
                let layer = (i / 2) as f64;
                let pos = history_cell.add(1.40 + col * 2.85, 1.90, 0.96 + layer * 0.96);
                let msg_opt = self.history_messages.iter().find(|m| m.seq == *seq);
                let label = render_template(&crate_rule.label_template, &[("seq", &seq.to_string())]);
                primitives.push(RenderPrimitive::Box {
                    id: format!("crate_msg_{seq}"),
                    node_id: "history".into(),
                    x: pos.x,
                    y: pos.y,
                    z: pos.z,
                    w: 2.45,
                    d: 3.2,
                    h: 0.80,
                    palette: pal,
                    opacity: 1.0,
                    dashed: false,
                    struck: false,
                    face_label: Some(label),
                    anim: AnimHint::DropIn,
                    inspect: msg_opt.map(|m| InspectInfo {
                        title: format!("Message m{} (In Active Crate)", m.seq),
                        badge: "OPEN CRATE".into(),
                        accent: "#e8590c".into(),
                        subtitle: Some(format!("id={} · sender={}", m.id, m.sender)),
                        body: Some(m.content.clone()),
                        fields: vec![
                            ("Status".into(), "Persisted to History Stack & awaiting burst cutoff".into()),
                            ("Slot".into(), format!("#{} in current crate", i + 1)),
                        ],
                    }),
                });
            }
        }

        // Hollow crate FRONT lip walls (drawn over messages!)
        push_hollow_crate_front(
            &mut primitives,
            "history",
            "crate",
            history_cell.add(0.7, 1.0, 0.50),
            7.0,
            5.2,
            2.6,
            IsoPalette::Orange,
        );

        // Machined nameplate bezel on the Burst Crate front rim
        primitives.push(RenderPrimitive::Box {
            id: "crate_header_rail".into(),
            node_id: "history".into(),
            x: history_cell.x + 0.7,
            y: history_cell.y + 6.35,
            z: 0.50,
            w: 7.0,
            d: 1.0,
            h: 0.22,
            palette: IsoPalette::Dark,
            opacity: 0.94,
            dashed: false,
            struck: false,
            face_label: Some("CRATE".into()),
            anim: AnimHint::Static,
            inspect: None,
        });

        // Radial countdown clock mounted on the Burst Crate wing
        if self
            .rules
            .find(VizEventKind::BurstWindowTick, BehaviorOp::PulseCountdown)
            .is_some()
        {
            let (is_open, buffered, max_m, q_rem, q_win, m_rem, m_win) =
                if let Some(t) = &self.active_timer {
                    (
                        true,
                        t.buffered_count,
                        t.max_messages,
                        t.quiet_remaining_ms,
                        t.quiet_window_ms.max(1),
                        t.max_remaining_ms,
                        t.max_window_ms.max(1),
                    )
                } else {
                    (
                        !self.open_crate_seqs.is_empty(),
                        self.open_crate_seqs.len(),
                        4,
                        0,
                        1,
                        0,
                        1,
                    )
                };
            let last_reason = self
                .flushed_bursts
                .last()
                .map(|b| b.flush_reason.as_str().to_string());
            primitives.push(RenderPrimitive::TimerDial {
                id: "ingress_timer_dial".into(),
                node_id: "history".into(),
                at: history_cell.add(0.4, 2.2, 3.4),
                is_open,
                buffered_count: buffered,
                max_messages: max_m,
                quiet_ratio: if is_open { q_rem as f64 / q_win as f64 } else { 0.0 },
                max_ratio: if is_open { m_rem as f64 / m_win as f64 } else { 0.0 },
                quiet_remaining_ms: q_rem,
                max_remaining_ms: m_rem,
                last_reason: last_reason.clone(),
                inspect: Some(InspectInfo {
                    title: "Burst Cutoff Timer".into(),
                    badge: if is_open {
                        format!("{buffered}/{max_m} OPEN")
                    } else {
                        "IDLE".into()
                    },
                    accent: if is_open { "#e8590c".into() } else { "#2b8a3e".into() },
                    subtitle: Some("Dual-deadline coalescer (quiet_window & max_window)".into()),
                    body: None,
                    fields: vec![
                        ("Quiet Remaining".into(), format!("{q_rem} ms")),
                        ("Max Window Remaining".into(), format!("{m_rem} ms")),
                        ("Last Cutoff Reason".into(), last_reason.unwrap_or_else(|| "none".into())),
                    ],
                }),
            });
        }

        // 1b. Physical Coupler Bridge bolting Burst Crate directly onto the History Stack
        let crate_active = !self.open_crate_seqs.is_empty();
        primitives.push(RenderPrimitive::Box {
            id: "history_crate_bridge".into(),
            node_id: "history".into(),
            x: history_cell.x + 8.3,
            y: history_cell.y + 1.2,
            z: 0.0,
            w: 1.6,
            d: 5.6,
            h: 0.38,
            palette: IsoPalette::Dark,
            opacity: 0.90,
            dashed: false,
            struck: false,
            face_label: None,
            anim: AnimHint::Static,
            inspect: Some(InspectInfo {
                title: "Store-Before-Burst Coupler".into(),
                badge: if crate_active {
                    "BUFFERING".into()
                } else {
                    "COUPLED".into()
                },
                accent: if crate_active { "#e8590c".into() } else { "#1971c2".into() },
                subtitle: Some("Invariant #1: persist to HistoryStore before entering BurstHandle".into()),
                body: Some(
                    "Locks the Burst Crate directly onto the History Stack so raw messages are durably stored first and sliced into coalesced bundles at cutoff.".into(),
                ),
                fields: vec![],
            }),
        });
        primitives.push(RenderPrimitive::Box {
            id: "history_crate_gate".into(),
            node_id: "history".into(),
            x: history_cell.x + 8.55,
            y: history_cell.y + 2.8,
            z: 0.38,
            w: 1.1,
            d: 2.4,
            h: 0.26,
            palette: if crate_active {
                IsoPalette::Orange
            } else {
                IsoPalette::Blue
            },
            opacity: if crate_active { 1.0 } else { 0.82 },
            dashed: false,
            struck: false,
            face_label: Some("⇄".into()),
            anim: if crate_active {
                AnimHint::PulseActive
            } else {
                AnimHint::Static
            },
            inspect: None,
        });

        // 1c. North Chat Reply Input Dock (`history_chat_in_dock`) receiving ONLY from Outbound Chat Bus!
        // Mounted exclusively on the History Stack (never into the Burst Crate — enforces no-feedback invariant).
        primitives.push(RenderPrimitive::PortDock {
            id: "history_chat_in_dock".into(),
            node_id: "history".into(),
            role: "input".into(),
            x: history_cell.x + 13.1,
            y: history_cell.y - 1.8,
            z: 0.0,
            w: 2.4,
            d: 1.8,
            facing: IsoDir::NegY,
            stencil: "CHAT".into(),
            palette: IsoPalette::Green,
            active: !self.outbound_deliveries.is_empty()
                || !self.outbound_pending.is_empty()
                || self.outbound_composer_call.is_calling(),
            queued_count: self.outbound_deliveries.len(),
            inspect: Some(InspectInfo {
                title: "History Stack Chat Reply Intake (in)".into(),
                badge: format!("{} delivered", self.outbound_deliveries.len()),
                accent: "#15803d".into(),
                subtitle: Some("Single mandatory intake from Shared Outbound Chat Bus -> HistoryStore".into()),
                body: Some(
                    "All outgoing assistant messages enter the History Stack strictly through this conveyor dock from the Outbound Chat Bus (never feeding back into the Burst Crate).".into(),
                ),
                fields: vec![
                    ("Direct Passthroughs".into(), self.outbound_total_passthrough.to_string()),
                    ("Composed Batches".into(), self.outbound_total_composed.to_string()),
                ],
            }),
        });

        // 1d. Durable History Stack Plinth + Machined Cradle + Vertical Slabs + Crimson Cutoff Planes
        primitives.push(RenderPrimitive::Box {
            id: "history_floor".into(),
            node_id: "history".into(),
            x: history_cell.x + 9.8,
            y: history_cell.y,
            z: 0.0,
            w: 9.0,
            d: 8.0,
            h: 0.55,
            palette: IsoPalette::Blue,
            opacity: 0.94,
            dashed: false,
            struck: false,
            face_label: None,
            anim: AnimHint::Static,
            inspect: Some(InspectInfo {
                title: "Durable History Stack".into(),
                badge: format!("{} msgs", self.history_messages.len()),
                accent: "#1971c2".into(),
                subtitle: Some("anvil_messages::HistoryStore (store-before-burst)".into()),
                body: Some(
                    "Every message is written verbatim here BEFORE entering the attached burst crate. Crimson cutoff planes mark where rapid messages were chopped together and sent out onto the Categorizer belt.".into(),
                ),
                fields: vec![
                    ("Node Cell".into(), format!("({:.0}, {:.0})", history_cell.x, history_cell.y)),
                    ("Total Stored".into(), self.history_messages.len().to_string()),
                    ("Bursts Cut".into(), self.flushed_bursts.len().to_string()),
                ],
            }),
        });

        primitives.push(RenderPrimitive::Box {
            id: "history_cradle".into(),
            node_id: "history".into(),
            x: history_cell.x + 10.5,
            y: history_cell.y + 0.65,
            z: 0.55,
            w: 7.6,
            d: 5.7,
            h: 0.16,
            palette: IsoPalette::Dark,
            opacity: 0.90,
            dashed: false,
            struck: false,
            face_label: None,
            anim: AnimHint::Static,
            inspect: None,
        });

        let stack_rule = self
            .rules
            .find(VizEventKind::MessageStored, BehaviorOp::StackZ);
        let cutoff_rule = self
            .rules
            .find(VizEventKind::BurstFlushed, BehaviorOp::MarkCutoff);

        let visible_start = self.history_messages.len().saturating_sub(12);
        let mut z = 0.74;
        for msg in &self.history_messages[visible_start..] {
            let is_assistant = msg.sender == "assistant";
            let is_open = !is_assistant && msg.burst_seq.is_none();
            if let Some(rule) = stack_rule {
                let pal = if is_assistant {
                    IsoPalette::Green
                } else if is_open {
                    IsoPalette::Orange
                } else {
                    palette_for_part(rule.part, IsoPalette::Blue)
                };
                let surface_tag = msg
                    .source_surface
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let label = if is_assistant {
                    format!("a{}", msg.seq)
                } else {
                    render_template(&rule.label_template, &[("seq", &msg.seq.to_string())])
                };
                let mut fields = vec![
                    ("Sequence".into(), format!("seq = {}", msg.seq)),
                    (
                        "Cutoff After".into(),
                        msg.cutoff_after
                            .map(|r| r.as_str().to_string())
                            .unwrap_or_else(|| {
                                if is_assistant {
                                    "outbound reply (context for follow-ups)".into()
                                } else {
                                    "none (grouped with next)".into()
                                }
                            }),
                    ),
                ];
                if let Some(surf) = surface_tag {
                    fields.push(("Client Surface".into(), surf.to_ascii_uppercase()));
                }
                if let Some(node) = msg.origin_node.as_deref().filter(|s| !s.is_empty()) {
                    fields.push(("Origin Daemon Node".into(), node.to_string()));
                }
                primitives.push(RenderPrimitive::Box {
                    id: format!("hist_msg_{}", msg.seq),
                    node_id: "history".into(),
                    x: history_cell.x + 11.3,
                    y: history_cell.y + 1.25,
                    z,
                    w: 6.0,
                    d: 4.5,
                    h: 0.88,
                    palette: pal,
                    opacity: if is_open || is_assistant { 0.96 } else { 0.88 },
                    dashed: false,
                    struck: false,
                    face_label: Some(label),
                    anim: AnimHint::DropIn,
                    inspect: Some(InspectInfo {
                        title: if is_assistant {
                            format!("Assistant Reply a{}", msg.seq)
                        } else {
                            format!("Message m{}", msg.seq)
                        },
                        badge: if is_assistant {
                            "ASSISTANT OUT".into()
                        } else if let Some(surf) = surface_tag {
                            format!("IN · {}", surf.to_ascii_uppercase())
                        } else {
                            msg.burst_seq
                                .map(|b| format!("Burst B{b}"))
                                .unwrap_or_else(|| "OPEN IN CRATE".into())
                        },
                        accent: if is_assistant {
                            "#15803d".into()
                        } else if is_open {
                            "#e8590c".into()
                        } else {
                            "#1971c2".into()
                        },
                        subtitle: Some(match surface_tag {
                            Some(surf) => format!("id={} · sender={} · client={surf}", msg.id, msg.sender),
                            None => format!("id={} · sender={}", msg.id, msg.sender),
                        }),
                        body: Some(msg.content.clone()),
                        fields,
                    }),
                });
            }
            z += 1.10;

            if let Some(reason) = msg.cutoff_after
                && cutoff_rule.is_some()
            {
                let bnum = msg.burst_seq.unwrap_or(0);
                let burst_count = self
                    .flushed_bursts
                    .iter()
                    .find(|b| b.burst_seq == bnum)
                    .map(|b| b.count)
                    .unwrap_or(1);
                let badge = if burst_count > 1 {
                    format!("✂ B{bnum} ×{burst_count}")
                } else {
                    format!("✂ B{bnum}")
                };
                primitives.push(RenderPrimitive::CutoffPlane {
                    id: format!("hist_cutoff_{}", msg.seq),
                    node_id: "history".into(),
                    x: history_cell.x + 10.7,
                    y: history_cell.y + 0.75,
                    z: z + 0.06,
                    w: 7.2,
                    d: 5.5,
                    badge,
                    inspect: Some(InspectInfo {
                        title: format!("Burst B{bnum} Cutoff Seam"),
                        badge: reason.as_str().to_string(),
                        accent: "#e03131".into(),
                        subtitle: Some(format!(
                            "Sliced after m{} ({burst_count} message{} chopped together)",
                            msg.seq,
                            if burst_count == 1 { "" } else { "s" }
                        )),
                        body: Some(
                            "Messages below this crimson plane were bundled together and dispatched out of the History Stack onto the Categorizer belt.".into(),
                        ),
                        fields: vec![
                            ("Last Message".into(), format!("m{}", msg.seq)),
                            ("Bundled Messages".into(), burst_count.to_string()),
                            ("Flush Reason".into(), reason.as_str().into()),
                        ],
                    }),
                });
                z += 0.68;
            }
        }

        // 1c-ext. Leader Intake Port + Off-Grid External Connections (Clients & Mesh Peers)
        // Visualizes outside clients (STUDIO, CLI, MOBILE, TUI, DESKTOP) and NetBird/Tailscale peers
        // plugging into our Leader daemon from beyond the factory horizon instead of stacking cubes on History.
        {
            struct ExtConnEntry {
                key: String,
                label: String,
                detail: Option<String>,
                color: String,
                is_peer: bool,
                peer_is_leader: bool,
                peer_online: bool,
                count: usize,
                last_seq: Option<u64>,
                origin_node: Option<String>,
            }

            let surface_meta = |surf: &str| -> (&'static str, &'static str) {
                match surf {
                    "studio" => ("#0891b2", "ws"),
                    "cli" => ("#7c3aed", "uds"),
                    "mobile" => ("#db2777", "ws"),
                    "tui" => ("#d97706", "uds"),
                    "desktop" => ("#2563eb", "ws"),
                    _ => ("#475569", "ext"),
                }
            };

            let mut entries: Vec<ExtConnEntry> = Vec::new();
            let mut key_to_idx: HashMap<String, usize> = HashMap::new();

            if let Some(topo) = self.daemon_topology.as_ref().filter(|t| t.attached) {
                // Studio is always attached as an external client when connected to anvil-agentd.
                let (color, transport) = surface_meta("studio");
                key_to_idx.insert("studio".into(), entries.len());
                entries.push(ExtConnEntry {
                    key: "studio".into(),
                    label: "STUDIO".into(),
                    detail: Some(transport.into()),
                    color: color.into(),
                    is_peer: false,
                    peer_is_leader: false,
                    peer_online: true,
                    count: 0,
                    last_seq: None,
                    origin_node: Some(topo.node_id.clone()),
                });
            }

            let mut latest_surface_key: Option<String> = None;
            let mut latest_origin_node: Option<String> = None;
            for msg in &self.history_messages {
                if msg.sender == "assistant" {
                    continue;
                }
                let Some(raw_surf) = msg.source_surface.as_deref().filter(|s| !s.trim().is_empty())
                else {
                    continue;
                };
                let key = raw_surf.trim().to_ascii_lowercase();
                latest_surface_key = Some(key.clone());
                latest_origin_node = msg.origin_node.clone();
                let (color, transport) = surface_meta(&key);
                if let Some(&idx) = key_to_idx.get(&key) {
                    let e = &mut entries[idx];
                    e.count += 1;
                    e.last_seq = Some(msg.seq);
                    if msg.origin_node.is_some() {
                        e.origin_node = msg.origin_node.clone();
                    }
                    e.detail = Some(format!("{transport} · {}m", e.count));
                } else {
                    key_to_idx.insert(key.clone(), entries.len());
                    entries.push(ExtConnEntry {
                        key: key.clone(),
                        label: key.to_ascii_uppercase(),
                        detail: Some(format!("{transport} · 1m")),
                        color: color.into(),
                        is_peer: false,
                        peer_is_leader: false,
                        peer_online: true,
                        count: 1,
                        last_seq: Some(msg.seq),
                        origin_node: msg.origin_node.clone(),
                    });
                }
            }

            if let Some(topo) = self.daemon_topology.as_ref().filter(|t| t.attached) {
                for peer in &topo.peers {
                    let key = format!("peer_{}", peer.node_id);
                    let mesh_lbl = if peer.mesh_provider.is_empty() || peer.mesh_provider == "static"
                    {
                        "mesh".to_string()
                    } else {
                        peer.mesh_provider.clone()
                    };
                    let plat_tag = if peer.capabilities.iter().any(|c| c.eq_ignore_ascii_case("ios"))
                        || peer.os.eq_ignore_ascii_case("macos")
                    {
                        if peer.capabilities.iter().any(|c| c.eq_ignore_ascii_case("ios")) {
                            " · mac/ios"
                        } else {
                            " · mac"
                        }
                    } else if peer.environment.eq_ignore_ascii_case("archlinux") {
                        " · arch"
                    } else if peer.environment.eq_ignore_ascii_case("wsl") {
                        " · wsl"
                    } else if !peer.os.is_empty() {
                        " · linux"
                    } else {
                        ""
                    };
                    let status_lbl = if peer.online {
                        if peer.role.eq_ignore_ascii_case("leader") {
                            format!("{mesh_lbl} · leader{plat_tag}")
                        } else {
                            format!("{mesh_lbl} · peer{plat_tag}")
                        }
                    } else {
                        format!("{mesh_lbl} · offline{plat_tag}")
                    };
                    entries.push(ExtConnEntry {
                        key,
                        label: format!("PEER · {}", peer.label.to_ascii_uppercase()),
                        detail: Some(status_lbl),
                        color: if peer.online {
                            "#0d9488".into()
                        } else {
                            "#94a3b8".into()
                        },
                        is_peer: true,
                        peer_is_leader: peer.role.eq_ignore_ascii_case("leader"),
                        peer_online: peer.online,
                        count: 0,
                        last_seq: None,
                        origin_node: Some(peer.node_id.clone()),
                    });
                }
            }

            if !entries.is_empty() {
                let topo = self.daemon_topology.as_ref().filter(|t| t.attached);
                let is_follower = topo
                    .map(|t| t.role.eq_ignore_ascii_case("follower"))
                    .unwrap_or(false);
                let is_leader = topo
                    .map(|t| t.role.eq_ignore_ascii_case("leader"))
                    .unwrap_or(false);
                let is_outbound_fanout =
                    self.last_event_kind == Some(VizEventKind::OutboundDelivered);
                let is_inbound_active = !self.open_crate_seqs.is_empty()
                    || matches!(
                        self.last_event_kind,
                        Some(VizEventKind::MessageStored | VizEventKind::BurstFlushed)
                    );

                let port_y = history_cell.y - 1.05;
                let cap_pal = if is_follower {
                    IsoPalette::Yellow
                } else if is_leader {
                    IsoPalette::Cyan
                } else {
                    IsoPalette::Blue
                };
                let host_suffix = topo
                    .map(|t| t.node_label.trim())
                    .filter(|s| !s.is_empty())
                    .map(|lbl| format!(" · {}", lbl.to_ascii_uppercase()))
                    .unwrap_or_default();
                let gate_title = if is_follower {
                    format!("FOLLOWER GATE{host_suffix}")
                } else if is_leader {
                    format!("LEADER GATE{host_suffix}")
                } else {
                    "CLIENT GATE".to_string()
                };
                let gate_metric = match topo {
                    Some(t) if t.mesh_provider != "static" && !t.mesh_provider.is_empty() => {
                        format!(
                            "t{} · {} · {}p · {} ext",
                            t.term,
                            t.mesh_provider,
                            t.peers.iter().filter(|p| p.online).count(),
                            entries.len()
                        )
                    }
                    Some(t) if !t.peers.is_empty() => format!(
                        "t{} · {}/{} peers · {} ext",
                        t.term,
                        t.peers.iter().filter(|p| p.online).count(),
                        t.peers.len(),
                        entries.len()
                    ),
                    Some(t) => format!("t{} · {} ext", t.term, entries.len()),
                    None => format!("{} ext", entries.len()),
                };

                // Sleek north-edge Leader Intake Port flush against the Burst Crate, opening into
                // the wide-open north (`-y`) horizon so external cables stay clear of the Decision Card.
                primitives.push(RenderPrimitive::Box {
                    id: "daemon_leader_port".into(),
                    node_id: "history".into(),
                    x: history_cell.x + 1.0,
                    y: port_y,
                    z: 0.0,
                    w: 6.4,
                    d: 1.25,
                    h: 0.72,
                    palette: IsoPalette::Dark,
                    opacity: 0.96,
                    dashed: false,
                    struck: false,
                    face_label: Some(if is_follower {
                        "FWD".into()
                    } else if is_leader {
                        "LEAD".into()
                    } else {
                        "GATE".into()
                    }),
                    anim: AnimHint::Static,
                    inspect: Some(InspectInfo {
                        title: format!("{gate_title} · External Ingress Manifold"),
                        badge: gate_metric.clone(),
                        accent: if is_follower {
                            "#d97706".into()
                        } else {
                            "#0891b2".into()
                        },
                        subtitle: topo.map(|t| {
                            format!(
                                "anvil-agentd {} ({}) · role={} · mesh={}",
                                t.node_label, t.node_id, t.role, t.mesh_provider
                            )
                        }),
                        body: Some(
                            "Receives external connections from detached clients (Studio, CLI, Mobile, TUI, Desktop) and mesh peer daemons outside the factory perimeter, feeding inbound messages straight into the Burst Crate and fanning replies back out.".into(),
                        ),
                        fields: vec![
                            ("External Connections".into(), entries.len().to_string()),
                            (
                                "Mode".into(),
                                if is_follower {
                                    "Follower (forwarding to leader)".into()
                                } else if is_leader {
                                    "Elected Leader (accepting external connections)".into()
                                } else {
                                    "Local Bridge".into()
                                },
                            ),
                        ],
                    }),
                });
                primitives.push(RenderPrimitive::Box {
                    id: "daemon_leader_port_cap".into(),
                    node_id: "history".into(),
                    x: history_cell.x + 1.2,
                    y: port_y + 0.16,
                    z: 0.72,
                    w: 6.0,
                    d: 0.92,
                    h: 0.14,
                    palette: cap_pal,
                    opacity: 0.96,
                    dashed: false,
                    struck: false,
                    face_label: None,
                    anim: if is_inbound_active || is_outbound_fanout {
                        AnimHint::PulseActive
                    } else {
                        AnimHint::Static
                    },
                    inspect: None,
                });
                primitives.push(RenderPrimitive::FloorCaption {
                    id: "daemon_leader_port_caption".into(),
                    node_id: "history".into(),
                    at: IsoCoord::new(history_cell.x - 5.4, port_y - 5.6, 0.0),
                    title: gate_title,
                    metric: Some(gate_metric),
                    color: if is_follower {
                        "#b45309".into()
                    } else {
                        "#0e7490".into()
                    },
                });

                let count = entries.len();
                for (i, entry) in entries.into_iter().enumerate() {
                    let port_x = if count == 1 {
                        history_cell.x + 4.2
                    } else {
                        history_cell.x + 1.6 + (i as f64 / (count - 1) as f64) * 5.2
                    };
                    let offset_from_center = i as f64 - (count as f64 - 1.0) / 2.0;
                    let lane_x = (history_cell.x + 3.8) + offset_from_center * 4.4;
                    let elbow_dy = 2.4 + offset_from_center.abs() * 1.35;

                    let (flow, active) = if entry.is_peer {
                        if is_follower && entry.peer_is_leader && entry.peer_online {
                            ("outbound", true)
                        } else if is_inbound_active
                            && entry.peer_online
                            && entry.origin_node.is_some()
                            && entry.origin_node == latest_origin_node
                        {
                            ("inbound", true)
                        } else {
                            ("idle", false)
                        }
                    } else if is_outbound_fanout {
                        ("outbound", true)
                    } else if is_inbound_active
                        && latest_surface_key.as_deref() == Some(entry.key.as_str())
                    {
                        ("inbound", true)
                    } else {
                        ("idle", false)
                    };

                    let mut fields = vec![
                        (
                            "Connection".into(),
                            if entry.is_peer {
                                "Mesh Peer Node".into()
                            } else {
                                "External Client Surface".into()
                            },
                        ),
                        ("Flow State".into(), flow.to_ascii_uppercase()),
                    ];
                    if !entry.is_peer {
                        fields.push(("Messages Sent".into(), entry.count.to_string()));
                    }
                    if let Some(seq) = entry.last_seq {
                        fields.push(("Latest Message".into(), format!("m{seq}")));
                    }
                    if let Some(ref node) = entry.origin_node {
                        fields.push(("Node ID".into(), node.clone()));
                    }

                    primitives.push(RenderPrimitive::ExternalCable {
                        id: format!("ext_cable_{}", entry.key),
                        node_id: "history".into(),
                        from: IsoCoord::new(lane_x, port_y - 24.0, 0.42),
                        elbow_outer: IsoCoord::new(lane_x, port_y - elbow_dy, 0.42),
                        elbow_inner: IsoCoord::new(port_x, port_y - elbow_dy, 0.42),
                        to: IsoCoord::new(port_x, port_y, 0.42),
                        label: entry.label.clone(),
                        detail: entry.detail.clone(),
                        color: entry.color.clone(),
                        flow: flow.into(),
                        active,
                        inspect: Some(InspectInfo {
                            title: format!("External Connection · {}", entry.label),
                            badge: match flow {
                                "inbound" => "INBOUND → LEADER".into(),
                                "outbound" => "REPLY FAN-OUT ←".into(),
                                _ => "CONNECTED".into(),
                            },
                            accent: entry.color,
                            subtitle: entry
                                .detail
                                .map(|d| format!("transport: {d}")),
                            body: Some(if entry.is_peer {
                                "Peer anvil-agentd host connected across the overlay mesh to coordinate leader election, replication, and request forwarding.".into()
                            } else {
                                format!(
                                    "Detached {} client plugged into the Leader Gate from outside the runtime floor. Inputs enter the Burst Crate; composed replies fan back out along this line.",
                                    entry.label
                                )
                            }),
                            fields,
                        }),
                    });
                }
            }
        }

        // Front nameplate bezel on the History Stack plinth
        primitives.push(RenderPrimitive::Box {
            id: "history_header_rail".into(),
            node_id: "history".into(),
            x: history_cell.x + 10.5,
            y: history_cell.y + 6.65,
            z: 0.55,
            w: 7.6,
            d: 1.0,
            h: 0.22,
            palette: IsoPalette::Dark,
            opacity: 0.94,
            dashed: false,
            struck: false,
            face_label: Some("HISTORY".into()),
            anim: AnimHint::Static,
            inspect: None,
        });

        // 1d. History Stack Output Port Dock (`history_out_dock`) -> feeds procedural Burst Belt!
        primitives.push(RenderPrimitive::PortDock {
            id: "history_out_dock".into(),
            node_id: "history".into(),
            role: "output".into(),
            x: history_cell.x + 18.8,
            y: history_cell.y + 2.8,
            z: 0.0,
            w: 1.8,
            d: 2.4,
            facing: IsoDir::PosX,
            stencil: "OUT".into(),
            palette: IsoPalette::Orange,
            active: !on_belt_bursts.is_empty() || self.categorizer_inflight.is_some(),
            queued_count: on_belt_bursts.len(),
            inspect: Some(InspectInfo {
                title: "History Stack Burst Output Dock (out)".into(),
                badge: format!("{} sealed", self.flushed_bursts.len()),
                accent: "#c2410c".into(),
                subtitle: Some("Ejects chopped/cut-together MessageBursts onto the procedural Categorizer belt".into()),
                body: Some(
                    "Each sealed burst bundle leaves here with its cutoff strap and rides the procedural conveyor into the Categorizer input dock.".into(),
                ),
                fields: vec![
                    ("In Flight".into(), on_belt_bursts.len().to_string()),
                    ("Consumed".into(), processed_bursts.to_string()),
                ],
            }),
        });

        let history_metric = if !self.open_crate_seqs.is_empty() {
            format!(
                "{} msgs · {} open",
                self.history_messages.len(),
                self.open_crate_seqs.len()
            )
        } else if !self.flushed_bursts.is_empty() {
            format!(
                "{} msgs · {} cut",
                self.history_messages.len(),
                self.flushed_bursts.len()
            )
        } else {
            format!("{} msgs", self.history_messages.len())
        };
        primitives.push(RenderPrimitive::FloorCaption {
            id: "cap_history".into(),
            node_id: "history".into(),
            at: history_cell.add(0.4, 8.6, 0.0),
            title: "HISTORY + BURST CRATE".into(),
            metric: Some(history_metric),
            color: "#1971c2".into(),
        });

        // -------------------------------------------------------------------
        // NODE 2: CUTTER / CATEGORIZER AI BUILDING (with procedural IN & OUT PortDocks)
        // Receives sealed burst bundles via `belt_history_to_cat` (`cat_in_dock`) and emits
        // typed cut clauses via `belt_cat_out` (`cat_out_dock`) -> Router Splitter.
        // -------------------------------------------------------------------
        let cat_in_edge = belt_cell.add(-1.8, 4.0, 0.0);
        let cat_in_center = belt_cell.add(-0.9, 4.0, 0.56);
        let cat_out_center = belt_cell.add(11.4, 4.0, 0.56);
        let cat_out_edge = belt_cell.add(12.2, 4.0, 0.0);

        nodes.push(DraggableNodeInfo {
            node_id: "belt".into(),
            label: "CATEGORIZER".into(),
            anchor: belt_cell,
            width: 10.6,
            depth: 10.3,
            bounds: IsoBounds::from_box(belt_cell.x, belt_cell.y, belt_cell.z, 10.6, 10.3, 0.5),
            accent: "#343a40".into(),
        });

        // Categorizer Input Port Dock (`cat_in_dock`): receives burst bundles off `belt_history_to_cat`
        primitives.push(RenderPrimitive::PortDock {
            id: "cat_in_dock".into(),
            node_id: "belt".into(),
            role: "input".into(),
            x: belt_cell.x - 1.8,
            y: belt_cell.y + 2.8,
            z: 0.0,
            w: 1.8,
            d: 2.4,
            facing: IsoDir::NegX,
            stencil: "IN".into(),
            palette: IsoPalette::Orange,
            active: !on_belt_bursts.is_empty() || self.categorizer_inflight.is_some(),
            queued_count: on_belt_bursts.len(),
            inspect: Some(InspectInfo {
                title: "Categorizer Input Dock (in)".into(),
                badge: format!(
                    "{} incoming · {} cut",
                    on_belt_bursts.len(),
                    processed_bursts
                ),
                accent: "#c2410c".into(),
                subtitle: Some("Receives chopped/bundled MessageBursts from the History Stack conveyor".into()),
                body: Some(
                    "Bundled bursts ride the procedural orange conveyor from the History Stack into this dock, then enter the Cutter & Categorizer AI.".into(),
                ),
                fields: vec![
                    ("Waiting / Cutting".into(), on_belt_bursts.len().to_string()),
                    ("Consumed".into(), processed_bursts.to_string()),
                ],
            }),
        });

        // Categorizer Base Floor Plinth
        primitives.push(RenderPrimitive::Box {
            id: "categorizer_floor".into(),
            node_id: "belt".into(),
            x: belt_cell.x,
            y: belt_cell.y,
            z: 0.0,
            w: 10.6,
            d: 7.6,
            h: 0.55,
            palette: IsoPalette::Grey,
            opacity: 0.94,
            dashed: false,
            struck: false,
            face_label: None,
            anim: AnimHint::Static,
            inspect: Some(InspectInfo {
                title: "Cutter & Categorizer Factory".into(),
                badge: if self.categorizer_inflight.is_some() {
                    "CUTTING…".into()
                } else {
                    format!("{} clauses", self.routed_clauses.len())
                },
                accent: "#334155".into(),
                subtitle: Some("anvil-categorizer: cuts coalesced bursts into typed clauses".into()),
                body: Some(
                    "Receives sealed multi-message burst bundles via its west input dock, slices them with strict JSON schema guidance, and emits typed clause blocks out its east dock into the deterministic Router Splitter.".into(),
                ),
                fields: vec![
                    ("Node Cell".into(), format!("({:.0}, {:.0})", belt_cell.x, belt_cell.y)),
                    ("Bursts Consumed".into(), processed_bursts.to_string()),
                    ("Clauses Emitted".into(), self.routed_clauses.len().to_string()),
                ],
            }),
        });

        // Cutter machine mounted right behind `cat_in_dock`
        primitives.push(RenderPrimitive::Box {
            id: "machine_cutter".into(),
            node_id: "belt".into(),
            x: belt_cell.x + 0.5,
            y: belt_cell.y + 1.7,
            z: 0.55,
            w: 2.3,
            d: 4.6,
            h: 2.45,
            palette: IsoPalette::Orange,
            opacity: 0.96,
            dashed: false,
            struck: false,
            face_label: Some("cut".into()),
            anim: if self.categorizer_inflight.is_some() {
                AnimHint::PulseActive
            } else {
                AnimHint::Static
            },
            inspect: Some(InspectInfo {
                title: "Cutter (anvil-categorizer)".into(),
                badge: if self.categorizer_inflight.is_some() {
                    "CUTTING…".into()
                } else {
                    format!("{} clauses", self.routed_clauses.len())
                },
                accent: "#e8590c".into(),
                subtitle: Some("Splits multi-intent MessageBursts via schemars strict JSON".into()),
                body: None,
                fields: vec![],
            }),
        });

        // Internal feed bridge from Cutter into Categorizer AI housing
        primitives.push(RenderPrimitive::Box {
            id: "cat_cutter_feed".into(),
            node_id: "belt".into(),
            x: belt_cell.x + 2.8,
            y: belt_cell.y + 3.1,
            z: 0.55,
            w: 1.0,
            d: 1.8,
            h: 0.62,
            palette: if self.categorizer_inflight.is_some() {
                IsoPalette::Yellow
            } else {
                IsoPalette::Dark
            },
            opacity: 0.96,
            dashed: false,
            struck: false,
            face_label: None,
            anim: if self.categorizer_inflight.is_some() {
                AnimHint::PulseActive
            } else {
                AnimHint::Static
            },
            inspect: None,
        });

        // Dedicated Categorizer AI Building (architectural housing + dark pedestal + distinct green Model Box + ModelTag)
        let cat_detail = match self.categorizer_call.status.as_str() {
            "calling" => Some("calling…".to_string()),
            "failed" => Some("failed".to_string()),
            "completed" => self
                .last_categorizer
                .as_ref()
                .map(|c| format!("{}c · {} out", c.clause_count, c.output_tokens)),
            _ => Some("idle".to_string()),
        };
        let (cat_call_eff, cat_is_override) =
            self.effective_llm_call_state("categorizer", &self.categorizer_call);
        emit_llm_building(
            &mut primitives,
            LlmBuildingSpec {
                prefix: "machine_categorizer",
                node_id: "belt",
                origin: belt_cell.add(3.8, 1.4, 0.55),
                w: 5.6,
                d: 5.2,
                housing_h: 2.0,
                building_title: "Categorizer AI Building (Cutter & Router)",
                building_subtitle: "Reads GlobalProjectContext + History tail -> strict JSON clauses",
                accent: "#15803d",
                state: &cat_call_eff,
                detail_override: cat_detail,
                context_fallback: "Reads GlobalProjectContext + recent History Stack",
            },
        );
        building_models.push(BuildingModelTarget {
            id: "categorizer".into(),
            kind: "llm_building".into(),
            label: "Categorizer AI Building".into(),
            target_id: "categorizer".into(),
            harness: None,
            current_model: cat_call_eff.model_label().to_string(),
            default_model: self.default_llm_model.clone(),
            is_override: cat_is_override,
            linked_prim_ids: llm_building_prim_ids("machine_categorizer"),
        });
        emit_mini_factory_tool_board(
            &mut primitives,
            MiniFactoryToolBoardSpec {
                factory: HarnessFactoryId::Categorizer,
                node_id: "belt",
                deck_origin: belt_cell.add(0.27, 7.9, 0.0),
                llm_anchor: belt_cell.add(6.6, 4.0, 4.4),
                accent: "#15803d",
                llm_state: &self.categorizer_call,
                history: &self.factory_capability_calls,
            },
        );

        // Categorizer Output Dock (`out`): physical egress port feeding the mixed-stream trunk belt.
        primitives.push(RenderPrimitive::PortDock {
            id: "cat_out_dock".into(),
            node_id: "belt".into(),
            role: "output".into(),
            x: belt_cell.x + 10.6,
            y: belt_cell.y + 2.8,
            z: 0.0,
            w: 1.6,
            d: 2.4,
            facing: IsoDir::PosX,
            stencil: "OUT".into(),
            palette: IsoPalette::Dark,
            active: !self.routed_clauses.is_empty() || self.categorizer_inflight.is_some(),
            queued_count: self.routed_clauses.len(),
            inspect: Some(InspectInfo {
                title: "Categorizer Output Dock (out)".into(),
                badge: format!("{} emitted", self.routed_clauses.len()),
                accent: "#334155".into(),
                subtitle: Some("Emits mixed stream of small resolved batch blocks onto the trunk conveyor".into()),
                body: Some(
                    "Each cut clause leaves here as a typed block and rides the trunk conveyor to the deterministic Router Splitter.".into(),
                ),
                fields: vec![],
            }),
        });

        let belt_metric = if self.categorizer_inflight.is_some() {
            "CUTTING…".to_string()
        } else if !on_belt_bursts.is_empty() {
            format!("{} incoming · {} cut", on_belt_bursts.len(), processed_bursts)
        } else if processed_bursts > 0 {
            format!("{processed_bursts} cut · {}c", self.routed_clauses.len())
        } else {
            "idle".to_string()
        };
        primitives.push(RenderPrimitive::FloorCaption {
            id: "cap_belt".into(),
            node_id: "belt".into(),
            at: belt_cell.add(0.4, 10.5, 0.0),
            title: "CATEGORIZER".into(),
            metric: Some(belt_metric),
            color: "#334155".into(),
        });

        // On-Iso action button mounted cleanly to the east-north shoulder of Categorizer (clear of green LLM box!)
        primitives.push(RenderPrimitive::IsoActionChip {
            id: "belt_btn_adopt_repo".into(),
            node_id: "belt".into(),
            at: belt_cell.add(10.8, -0.6, 0.85),
            label: "+ Adopt Repo".into(),
            action: "belt_adopt_repo".into(),
            project_id: String::new(),
            target_path: None,
            accent: "#0f766e".into(),
            disabled: false,
        });

        // -------------------------------------------------------------------
        // NODE 4: BLUE GLOBAL PROJECT CONTEXT PLATFORM (most-recently-active first)
        // -------------------------------------------------------------------
        // -------------------------------------------------------------------
        // NODE 3b: SHARED OUTBOUND CHAT BUS + OUTBOUND COMPOSER AI BUILDING
        // Single mandatory path for outgoing chat messages -> green conveyor belt into History Stack!
        // -------------------------------------------------------------------
        let outbound_composing = self.outbound_composer_call.is_calling();
        let latest_delivery = self.outbound_deliveries.last();
        let outbound_out_center = outbound_bus_cell.add(12.35, 8.9, 0.56);
        let outbound_out_edge = outbound_bus_cell.add(12.35, 9.8, 0.0);

        nodes.push(DraggableNodeInfo {
            node_id: "outbound_bus".into(),
            label: "OUTBOUND CHAT BUS".into(),
            anchor: outbound_bus_cell,
            width: 14.5,
            depth: 11.2,
            bounds: IsoBounds::from_box(
                outbound_bus_cell.x,
                outbound_bus_cell.y,
                outbound_bus_cell.z,
                14.5,
                11.2,
                0.5,
            ),
            accent: "#15803d".into(),
        });

        let bus_metric = if outbound_composing {
            format!("COMPOSING · {}", self.outbound_composer_call.model_label())
        } else if !self.outbound_pending.is_empty() {
            format!("{} queued in window", self.outbound_pending.len())
        } else if self.outbound_total_composed > 0 || self.outbound_total_passthrough > 0 {
            format!(
                "{} direct · {} composed",
                self.outbound_total_passthrough, self.outbound_total_composed
            )
        } else {
            "idle · local chat".to_string()
        };

        primitives.push(RenderPrimitive::Box {
            id: "outbound_bus_floor".into(),
            node_id: "outbound_bus".into(),
            x: outbound_bus_cell.x,
            y: outbound_bus_cell.y,
            z: 0.0,
            w: 14.5,
            d: 8.0,
            h: 0.55,
            palette: IsoPalette::Green,
            opacity: 0.90,
            dashed: false,
            struck: false,
            face_label: None,
            anim: AnimHint::Static,
            inspect: Some(InspectInfo {
                title: "Shared Outbound Chat Bus".into(),
                badge: if outbound_composing {
                    format!("COMPOSING · {}", self.outbound_composer_call.model_label())
                } else if !self.outbound_pending.is_empty() {
                    format!("{} QUEUED", self.outbound_pending.len())
                } else {
                    "LOCAL CHAT".into()
                },
                accent: "#15803d".into(),
                subtitle: Some(
                    "Any component publishes progress, blockers, questions, or results -> 1 item passthrough / 2+ composed".into(),
                ),
                body: Some(
                    "Bounded batching window: single items bypass the Composer with zero extra LLM calls; 2+ compatible items group into one LLM composition call and fall back to originals on error. Never feeds back into input ingress.".into(),
                ),
                fields: vec![
                    ("Pending in Window".into(), self.outbound_pending.len().to_string()),
                    ("Direct Passthroughs".into(), self.outbound_total_passthrough.to_string()),
                    ("Composed Batches".into(), self.outbound_total_composed.to_string()),
                    ("Fallback Originals".into(), self.outbound_total_fallback.to_string()),
                    (
                        "Composer Model".into(),
                        self.outbound_composer_call.model_label().to_string(),
                    ),
                ],
            }),
        });

        primitives.push(RenderPrimitive::FloorCaption {
            id: "cap_outbound_bus".into(),
            node_id: "outbound_bus".into(),
            at: outbound_bus_cell.add(0.4, 11.5, 0.0),
            title: "OUTBOUND CHAT BUS".into(),
            metric: Some(bus_metric),
            color: "#15803d".into(),
        });

        // Shared Bus Inbox Dock (`in`) — receives typed items from all components!
        let active_bus_items: Vec<_> = if !self.outbound_pending.is_empty() {
            self.outbound_pending.iter().collect()
        } else if !self.outbound_composing_items.is_empty() {
            self.outbound_composing_items.iter().collect()
        } else {
            latest_delivery
                .map(|d| d.items.iter().collect())
                .unwrap_or_default()
        };
        let bus_items_live = !self.outbound_pending.is_empty() || !self.outbound_composing_items.is_empty();

        primitives.push(RenderPrimitive::Box {
            id: "outbound_bus_in_dock".into(),
            node_id: "outbound_bus".into(),
            x: outbound_bus_cell.x + 0.9,
            y: outbound_bus_cell.y + 1.5,
            z: 0.58,
            w: 3.6,
            d: 5.0,
            h: 0.42,
            palette: IsoPalette::Grey,
            opacity: 0.80,
            dashed: active_bus_items.is_empty(),
            struck: false,
            face_label: if active_bus_items.is_empty() {
                Some("bus in".into())
            } else {
                None
            },
            anim: AnimHint::Static,
            inspect: Some(InspectInfo {
                title: "Shared Bus Inbox (Bounded Window)".into(),
                badge: if !self.outbound_pending.is_empty() {
                    format!("{} WAITING", self.outbound_pending.len())
                } else if !self.outbound_composing_items.is_empty() {
                    format!("{} COMPOSING", self.outbound_composing_items.len())
                } else {
                    "READY".into()
                },
                accent: "#0f766e".into(),
                subtitle: Some("Typed items arriving from Q, ?, project floors, and background workers".into()),
                body: None,
                fields: vec![],
            }),
        });

        for (iidx, item) in active_bus_items.iter().take(4).enumerate() {
            let (ipal, tag) = outbound_kind_visual(&item.kind);
            let iz = 1.04 + (iidx as f64) * 0.86;
            primitives.push(RenderPrimitive::Box {
                id: format!("outbound_item_{}", item.id),
                node_id: "outbound_bus".into(),
                x: outbound_bus_cell.x + 1.15,
                y: outbound_bus_cell.y + 2.0,
                z: iz,
                w: 3.1,
                d: 3.9,
                h: 0.72,
                palette: ipal,
                opacity: if bus_items_live { 1.0 } else { 0.82 },
                dashed: false,
                struck: false,
                face_label: Some(tag.to_string()),
                anim: if bus_items_live {
                    AnimHint::DropIn
                } else {
                    AnimHint::Static
                },
                inspect: Some(InspectInfo {
                    title: format!("{} ({})", item.title.as_deref().unwrap_or(tag), item.source_component),
                    badge: item.kind.to_uppercase(),
                    accent: ipal.colors().stroke.into(),
                    subtitle: Some(
                        item.project_id
                            .as_ref()
                            .map(|p| format!("Project `{p}` · source={}", item.source_component))
                            .unwrap_or_else(|| format!("Source: {}", item.source_component)),
                    ),
                    body: Some(item.content.clone()),
                    fields: vec![
                        ("Item ID".into(), item.id.clone()),
                        (
                            "Requires Reply".into(),
                            if item.requires_reply { "yes" } else { "no" }.into(),
                        ),
                    ],
                }),
            });
        }

        // Active pulse slab feeding `in -> composer` while composing 2+ items
        if outbound_composing {
            primitives.push(RenderPrimitive::Box {
                id: "outbound_bus_in_pulse".into(),
                node_id: "outbound_bus".into(),
                x: outbound_bus_cell.x + 4.55,
                y: outbound_bus_cell.y + 3.4,
                z: 1.05,
                w: 0.8,
                d: 1.2,
                h: 0.55,
                palette: IsoPalette::Green,
                opacity: 1.0,
                dashed: false,
                struck: false,
                face_label: None,
                anim: AnimHint::PulseActive,
                inspect: None,
            });
        }

        // Dedicated Outbound Composer AI Building (reuses emit_llm_building — stone housing + dark plinth + distinct green LLM Model Box + readable ModelTag!)
        let composer_detail = match self.outbound_composer_call.status.as_str() {
            "calling" => Some(format!("{}→1…", self.outbound_last_batch_count.max(2))),
            "failed" => Some("fallback".to_string()),
            "completed" => Some(format!(
                "{}→1 · {} out",
                self.outbound_last_batch_count.max(2),
                self.outbound_composer_call.output_tokens
            )),
            _ => Some("idle (2+ only)".to_string()),
        };
        let (comp_call_eff, comp_is_override) =
            self.effective_llm_call_state("outbound_composer", &self.outbound_composer_call);
        emit_llm_building(
            &mut primitives,
            LlmBuildingSpec {
                prefix: "outbound_composer",
                node_id: "outbound_bus",
                origin: outbound_bus_cell.add(5.3, 1.3, 0.58),
                w: 4.9,
                d: 4.9,
                housing_h: 1.65,
                building_title: "Outbound Bus Composer AI Building",
                building_subtitle: "Single LLM call ONLY when 2+ compatible outbound items arrive together",
                accent: "#15803d",
                state: &comp_call_eff,
                detail_override: composer_detail,
                context_fallback: "Idle for single-item passthrough (zero extra LLM calls). Activates on 2+ compatible items and falls back to originals on failure.",
            },
        );
        building_models.push(BuildingModelTarget {
            id: "outbound_composer".into(),
            kind: "llm_building".into(),
            label: "Outbound Bus Composer AI".into(),
            target_id: "outbound_composer".into(),
            harness: None,
            current_model: comp_call_eff.model_label().to_string(),
            default_model: self.default_llm_model.clone(),
            is_override: comp_is_override,
            linked_prim_ids: llm_building_prim_ids("outbound_composer"),
        });
        emit_mini_factory_tool_board(
            &mut primitives,
            MiniFactoryToolBoardSpec {
                factory: HarnessFactoryId::OutboundComposer,
                node_id: "outbound_bus",
                deck_origin: outbound_bus_cell.add(1.8, 8.6, 0.0),
                llm_anchor: outbound_bus_cell.add(7.75, 3.75, 4.1),
                accent: "#15803d",
                llm_state: &self.outbound_composer_call,
                history: &self.factory_capability_calls,
            },
        );

        // Front Direct Bypass Strip (`direct`) — highlights when single-item passthrough skips Composer!
        let latest_was_direct = latest_delivery.is_some_and(|d| d.mode == "passthrough");
        let latest_was_fallback = latest_delivery.is_some_and(|d| d.fallback_used);
        primitives.push(RenderPrimitive::Box {
            id: "outbound_bus_bypass_lane".into(),
            node_id: "outbound_bus".into(),
            x: outbound_bus_cell.x + 5.6,
            y: outbound_bus_cell.y + 6.55,
            z: 0.58,
            w: 4.3,
            d: 1.05,
            h: 0.32,
            palette: if latest_was_fallback {
                IsoPalette::Yellow
            } else if latest_was_direct {
                IsoPalette::Cyan
            } else {
                IsoPalette::Grey
            },
            opacity: if latest_was_direct || latest_was_fallback { 0.96 } else { 0.65 },
            dashed: !latest_was_direct && !latest_was_fallback,
            struck: false,
            face_label: Some(if latest_was_fallback {
                "fallback".into()
            } else {
                "direct".into()
            }),
            anim: AnimHint::Static,
            inspect: Some(InspectInfo {
                title: "Single-Item Passthrough / Fallback Bypass".into(),
                badge: if latest_was_fallback {
                    "FALLBACK".into()
                } else if latest_was_direct {
                    "PASSTHROUGH".into()
                } else {
                    "BYPASS".into()
                },
                accent: if latest_was_fallback { "#b45309".into() } else { "#0e7490".into() },
                subtitle: Some("Delivers single items unchanged without calling the Composer LLM".into()),
                body: None,
                fields: vec![
                    ("Direct Passthroughs".into(), self.outbound_total_passthrough.to_string()),
                    ("Fallback Originals".into(), self.outbound_total_fallback.to_string()),
                ],
            }),
        });

        // South Conveyor Output Dock (`outbound_bus_out_dock`) -> feeds `belt_outbound_to_history`!
        primitives.push(RenderPrimitive::PortDock {
            id: "outbound_bus_out_dock".into(),
            node_id: "outbound_bus".into(),
            role: "output".into(),
            x: outbound_bus_cell.x + 11.15,
            y: outbound_bus_cell.y + 8.0,
            z: 0.0,
            w: 2.4,
            d: 1.8,
            facing: IsoDir::PosY,
            stencil: "OUT".into(),
            palette: IsoPalette::Green,
            active: !self.outbound_deliveries.is_empty() || outbound_composing,
            queued_count: self.outbound_deliveries.len(),
            inspect: Some(InspectInfo {
                title: "Outbound Chat Bus Conveyor Output Dock (out)".into(),
                badge: format!("{} sent", self.outbound_deliveries.len()),
                accent: "#15803d".into(),
                subtitle: Some("Dispatches outgoing chat reply boxes onto the green conveyor into History Stack".into()),
                body: Some(
                    "The single mandatory exit for all outgoing assistant chat messages — feeds directly into the History Stack's green CHAT dock and never back into the Burst Crate.".into(),
                ),
                fields: vec![
                    ("Direct Passthroughs".into(), self.outbound_total_passthrough.to_string()),
                    ("Composed Batches".into(), self.outbound_total_composed.to_string()),
                ],
            }),
        });

        // Right Output Port (`out`) -> Local Chat & History Stack
        primitives.push(RenderPrimitive::Box {
            id: "outbound_bus_out_port".into(),
            node_id: "outbound_bus".into(),
            x: outbound_bus_cell.x + 11.1,
            y: outbound_bus_cell.y + 2.7,
            z: 0.58,
            w: 2.5,
            d: 2.7,
            h: 0.45,
            palette: if latest_delivery.is_some() {
                IsoPalette::Green
            } else {
                IsoPalette::Grey
            },
            opacity: if latest_delivery.is_some() { 0.92 } else { 0.72 },
            dashed: latest_delivery.is_none(),
            struck: false,
            face_label: if latest_delivery.is_none() {
                Some("out".into())
            } else {
                None
            },
            anim: AnimHint::Static,
            inspect: Some(InspectInfo {
                title: "Outbound Bus Chat Output Port".into(),
                badge: latest_delivery
                    .map(|d| format!("a{}", d.seq))
                    .unwrap_or_else(|| "IDLE".into()),
                accent: "#15803d".into(),
                subtitle: Some("Delivers directly to local Chat & HistoryStore (never back into input)".into()),
                body: latest_delivery.map(|d| d.content.clone()),
                fields: vec![],
            }),
        });

        if let Some(deliv) = latest_delivery {
            let out_face = if deliv.composed {
                format!("{}→1", deliv.items.len())
            } else if deliv.fallback_used {
                "orig".to_string()
            } else {
                "direct".to_string()
            };
            let out_pal = if deliv.fallback_used {
                IsoPalette::Yellow
            } else if deliv.composed {
                IsoPalette::Green
            } else {
                IsoPalette::Cyan
            };
            primitives.push(RenderPrimitive::Box {
                id: format!("outbound_bus_out_packet_{}", deliv.batch_id),
                node_id: "outbound_bus".into(),
                x: outbound_bus_cell.x + 11.35,
                y: outbound_bus_cell.y + 2.95,
                z: 1.08,
                w: 2.0,
                d: 2.2,
                h: 0.78,
                palette: out_pal,
                opacity: 1.0,
                dashed: false,
                struck: false,
                face_label: Some(out_face),
                anim: AnimHint::DropIn,
                inspect: Some(InspectInfo {
                    title: format!("Delivered to Chat (a{})", deliv.seq),
                    badge: deliv.mode.to_uppercase(),
                    accent: out_pal.colors().stroke.into(),
                    subtitle: Some(if deliv.composed {
                        format!(
                            "Composed {} items on `{}` ({} in / {} out tokens)",
                            deliv.items.len(),
                            deliv.model.as_deref().unwrap_or("unknown"),
                            deliv.input_tokens,
                            deliv.output_tokens
                        )
                    } else if deliv.fallback_used {
                        format!(
                            "Fallback original delivered unchanged ({})",
                            deliv.fallback_error.as_deref().unwrap_or("compose failed")
                        )
                    } else {
                        "Single-item passthrough — unchanged, zero composer LLM call".into()
                    }),
                    body: Some(deliv.content.clone()),
                    fields: vec![
                        ("Delivery Mode".into(), deliv.mode.clone()),
                        ("Items Grouped".into(), deliv.items.len().to_string()),
                    ],
                }),
            });
        }

        nodes.push(DraggableNodeInfo {
            node_id: "global".into(),
            label: "GLOBAL CONTEXT".into(),
            anchor: global_cell,
            width: 16.0,
            depth: 8.0,
            bounds: IsoBounds::from_box(global_cell.x, global_cell.y, global_cell.z, 16.0, 8.0, 0.5),
            accent: "#1971c2".into(),
        });

        primitives.push(RenderPrimitive::Box {
            id: "global_floor".into(),
            node_id: "global".into(),
            x: global_cell.x,
            y: global_cell.y,
            z: 0.0,
            w: 16.0,
            d: 8.0,
            h: 0.6,
            palette: IsoPalette::Blue,
            opacity: 0.94,
            dashed: false,
            struck: false,
            face_label: None,
            anim: AnimHint::Static,
            inspect: Some(InspectInfo {
                title: "GlobalProjectContext Platform".into(),
                badge: format!("{} projects", self.projects.len()),
                accent: "#1971c2".into(),
                subtitle: Some("Ordered most-recently-active first (fed into Categorizer)".into()),
                body: Some(
                    self.projects
                        .iter()
                        .enumerate()
                        .map(|(i, p)| format!("#{} {} — {}", i + 1, p.id, p.summary))
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
                fields: vec![
                    ("Node Cell".into(), format!("({:.0}, {:.0})", global_cell.x, global_cell.y)),
                ],
            }),
        });

        emit_roadside_banner(
            &mut primitives,
            RoadsideBannerSpec {
                id: "banner_global".into(),
                node_id: "global".into(),
                origin: global_cell.add(2.0, -0.78, 0.0),
                w: 12.0,
                d: 0.50,
                h: 1.95,
                post_h: 1.25,
                facing: IsoDir::PosY,
                headline: "GLOBAL CONTEXT".into(),
                subtitle: Some(format!(
                    "{} TRACKED {}",
                    self.projects.len(),
                    if self.projects.len() == 1 { "PROJECT" } else { "PROJECTS" }
                )),
                accent: "#1971c2".into(),
                palette: IsoPalette::Blue,
                lamps: true,
                anim: AnimHint::Static,
                inspect: Some(InspectInfo {
                    title: "GlobalProjectContext Platform".into(),
                    badge: format!("{} PROJECTS", self.projects.len()),
                    accent: "#1971c2".into(),
                    subtitle: Some("Cross-project registry snapshot fed to Categorizer & PMs".into()),
                    body: None,
                    fields: vec![],
                }),
            },
        );

        primitives.push(RenderPrimitive::FloorCaption {
            id: "cap_global".into(),
            node_id: "global".into(),
            at: global_cell.add(0.4, 8.6, 0.0),
            title: "GLOBAL CONTEXT".into(),
            metric: Some(format!("{} projects", self.projects.len())),
            color: "#1971c2".into(),
        });

        for (idx, proj) in self.projects.iter().take(4).enumerate() {
            let px = global_cell.x + 1.0 + (idx as f64) * 3.7;
            let badge_pal = project_palette(idx);
            let stack_layers = (proj.queued.len() + usize::from(proj.active.is_some())).clamp(1, 5);
            let inspect = Some(InspectInfo {
                title: format!("#{} {} ({})", idx + 1, proj.name, proj.id),
                badge: proj
                    .active
                    .as_ref()
                    .map(|a| format!("ACTIVE {}", a.id))
                    .unwrap_or_else(|| "IDLE".into()),
                accent: badge_pal.colors().stroke.into(),
                subtitle: Some(format!("Default agent: {}", proj.default_agent)),
                body: if proj.summary.is_empty() {
                    None
                } else {
                    Some(proj.summary.clone())
                },
                fields: vec![
                    ("Queued Items".into(), proj.queued.len().to_string()),
                    ("KB Docs".into(), proj.kb_docs.join(", ")),
                ],
            });
            for l in 0..stack_layers {
                let lpal = if l == stack_layers - 1 && proj.active.is_some() {
                    IsoPalette::Orange
                } else {
                    IsoPalette::Grey
                };
                primitives.push(RenderPrimitive::Box {
                    id: format!("global_stack_{}_{l}", proj.id),
                    node_id: "global".into(),
                    x: px,
                    y: global_cell.y + 2.0,
                    z: 0.65 + (l as f64) * 0.68,
                    w: 2.8,
                    d: 3.6,
                    h: 0.55,
                    palette: lpal,
                    opacity: 0.96,
                    dashed: false,
                    struck: false,
                    face_label: None,
                    anim: AnimHint::DropIn,
                    inspect: inspect.clone(),
                });
            }
            let top_z = 0.65 + (stack_layers as f64) * 0.68;
            let letter = ((b'A' + (idx as u8).min(25)) as char).to_string();
            primitives.push(RenderPrimitive::Box {
                id: format!("global_badge_{}", proj.id),
                node_id: "global".into(),
                x: px + 0.65,
                y: global_cell.y + 2.9,
                z: top_z,
                w: 1.5,
                d: 1.6,
                h: 1.3,
                palette: badge_pal,
                opacity: 1.0,
                dashed: false,
                struck: false,
                face_label: Some(letter),
                anim: AnimHint::Static,
                inspect,
            });
        }

        // -------------------------------------------------------------------
        // NODE 5+: PER-PROJECT PURPLE EXECUTION FLOORS (draggable per project!)
        // -------------------------------------------------------------------
        let floor_rule_part = self
            .rules
            .find(VizEventKind::ProjectUpserted, BehaviorOp::PlaceFloor)
            .map(|r| r.part)
            .unwrap_or(IsoPart::FloorPurple);
        let floor_pal = palette_for_part(floor_rule_part, IsoPalette::Purple);
        let work_stack_rule = self
            .rules
            .find(VizEventKind::WorkQueued, BehaviorOp::StackZ);
        let active_agent_rule = self
            .rules
            .find(VizEventKind::WorkActivated, BehaviorOp::ActivateAgent);
        let steer_rule = self
            .rules
            .find(VizEventKind::WorkSteered, BehaviorOp::AttachBadge);
        let kb_rule = self.rules.find(VizEventKind::KbUpdated, BehaviorOp::StackZ);

        for (pidx, proj) in self.projects.iter().take(MAX_RENDERED_PROJECTS).enumerate() {
            let node_key = format!("project:{pidx}");
            let pcell = self.anchor(&node_key, project_fallback(pidx));
            let badge_pal = project_palette(pidx);
            let letter = ((b'A' + (pidx as u8).min(25)) as char).to_string();

            nodes.push(DraggableNodeInfo {
                node_id: node_key.clone(),
                label: proj.id.to_uppercase(),
                anchor: pcell,
                width: 16.0,
                depth: 30.6,
                bounds: IsoBounds::from_box(pcell.x, pcell.y, pcell.z, 16.0, 30.6, 0.5),
                accent: "#862e9c".into(),
            });

            let proj_answering = self
                .responder_state
                .as_ref()
                .is_some_and(|r| r.active && r.lane == "project" && r.project_id.as_deref() == Some(proj.id.as_str()));
            let proj_active_tool = self
                .project_tool_calls
                .iter()
                .rev()
                .find(|t| t.project_id == proj.id && t.status == "calling");
            let proj_latest_tool = self
                .project_tool_calls
                .iter()
                .rev()
                .find(|t| t.project_id == proj.id);

            primitives.push(RenderPrimitive::Connector {
                id: format!("conn_global_proj_{pidx}"),
                from: global_cell.add(8.0, 8.0, 0.8),
                to: pcell.add(6.0, 0.0, 0.8),
                color: badge_pal.colors().stroke.into(),
                dashed: true,
                animated: proj.active.is_some() || proj_answering || proj_active_tool.is_some(),
            });

            // Dedicated Project Input Dock (`in`) mounted on the -X apron feeding straight into Project AI Housing
            let proj_routed_count = self
                .routed_clauses
                .iter()
                .filter(|c| c.project_id.as_deref() == Some(proj.id.as_str()))
                .count();
            primitives.push(RenderPrimitive::PortDock {
                id: format!("p_in_dock_{}", proj.id),
                node_id: node_key.clone(),
                role: "input".into(),
                x: pcell.x - 2.1,
                y: pcell.y + 4.9,
                z: 0.0,
                w: 2.1,
                d: 2.6,
                facing: IsoDir::NegX,
                stencil: format!("IN·{letter}"),
                palette: badge_pal,
                active: proj_routed_count > 0 || proj_answering,
                queued_count: proj_routed_count,
                inspect: Some(InspectInfo {
                    title: format!("{} Input Dock (in)", proj.name),
                    badge: format!("{proj_routed_count} arrived"),
                    accent: badge_pal.colors().stroke.into(),
                    subtitle: Some(format!("Project branch belt delivers `{}` clauses here before entering the factory", proj.id)),
                    body: None,
                    fields: vec![("Project".into(), proj.id.clone())],
                }),
            });

            // -----------------------------------------------------------------
            // SIMULTANEOUS NON-BLOCKING READ-ONLY PM SIDE-THREAD POD (`RO·PM`):
            // Sits on the open north-west west apron (`x = -2.1..-0.15, y = 1.15..3.9`),
            // cleanly north of `p_in_dock` (`y >= 4.9`) and west of `pm_inbox` (`x >= 1.0`).
            // Spins up whenever a Specialist Agent with `"pm-confer"` calls
            // `ask_project_manager`, carrying the PM's live context & KB read-only
            // WITHOUT touching `pm_inbox` or blocking the working PM!
            // -----------------------------------------------------------------
            if let Some(latest_ro) = proj.ro_pm_consults.last() {
                let ro_running = latest_ro.status == "running";
                let ro_failed = latest_ro.status == "failed";
                let ro_fresh = ro_running
                    || self.event_count.saturating_sub(latest_ro.tick) <= 10;
                let ro_count = proj.ro_pm_consults.len();
                let ro_pal = if ro_failed {
                    IsoPalette::Red
                } else {
                    IsoPalette::Cyan
                };
                let ro_accent = if ro_failed {
                    "#dc2626"
                } else if ro_running {
                    "#06b6d4"
                } else {
                    "#0e7490"
                };

                let mut ro_fields = vec![
                    ("Consult ID".into(), latest_ro.consult_id.clone()),
                    (
                        "Requested By".into(),
                        latest_ro.requester_profile_id.clone(),
                    ),
                    (
                        "Concurrency".into(),
                        "Non-blocking read-only side-thread (bypasses PM Inbox Queue)".into(),
                    ),
                    ("Total Consults".into(), ro_count.to_string()),
                    ("Question".into(), latest_ro.question_preview.clone()),
                ];
                if let Some(ref m) = latest_ro.model {
                    ro_fields.push(("Model".into(), m.clone()));
                }
                if latest_ro.input_tokens > 0 || latest_ro.output_tokens > 0 {
                    ro_fields.push((
                        "Tokens".into(),
                        format!(
                            "{} in / {} out",
                            latest_ro.input_tokens, latest_ro.output_tokens
                        ),
                    ));
                }
                if let Some(ref ans) = latest_ro.answer_preview {
                    ro_fields.push(("RO·PM Answer".into(), ans.clone()));
                }

                primitives.push(RenderPrimitive::Box {
                    id: format!("pm_ro_pad_{}", proj.id),
                    node_id: node_key.clone(),
                    x: pcell.x - 2.1,
                    y: pcell.y + 1.15,
                    z: 0.0,
                    w: 1.95,
                    d: 2.75,
                    h: 0.45,
                    palette: ro_pal,
                    opacity: if ro_fresh { 0.88 } else { 0.56 },
                    dashed: !ro_fresh,
                    struck: false,
                    face_label: None,
                    anim: AnimHint::Static,
                    inspect: None,
                });

                primitives.push(RenderPrimitive::Box {
                    id: format!("pm_ro_consult_{}", proj.id),
                    node_id: node_key.clone(),
                    x: pcell.x - 1.92,
                    y: pcell.y + 1.35,
                    z: 0.45,
                    w: 1.60,
                    d: 2.35,
                    h: if ro_running { 1.75 } else { 1.35 },
                    palette: ro_pal,
                    opacity: if ro_fresh { 0.96 } else { 0.78 },
                    dashed: false,
                    struck: ro_failed,
                    face_label: Some("RO·PM".into()),
                    anim: if ro_running {
                        AnimHint::PulseActive
                    } else if ro_fresh {
                        AnimHint::DropIn
                    } else {
                        AnimHint::Static
                    },
                    inspect: Some(InspectInfo {
                        title: format!("Read-Only PM Side-Thread — {}", proj.name),
                        badge: if ro_running {
                            "CONFERRING…".into()
                        } else if ro_failed {
                            "FAILED".into()
                        } else {
                            format!("RO·PM ×{ro_count}")
                        },
                        accent: ro_accent.into(),
                        subtitle: Some(
                            "Simultaneous read-only clone of PM context & KB (zero PM Inbox blocking)".into(),
                        ),
                        body: latest_ro
                            .answer_preview
                            .clone()
                            .or_else(|| Some(latest_ro.question_preview.clone())),
                        fields: ro_fields,
                    }),
                });

                primitives.push(RenderPrimitive::IsoBadge {
                    id: format!("pm_ro_badge_{}", proj.id),
                    node_id: node_key.clone(),
                    at: pcell.add(-1.12, 1.35, if ro_running { 2.65 } else { 2.25 }),
                    text: if ro_running {
                        "RO·PM · LIVE".into()
                    } else if ro_count > 1 {
                        format!("RO·PM ×{ro_count}")
                    } else {
                        "RO·PM ✓".into()
                    },
                    bg: ro_accent.into(),
                    fg: "#ffffff".into(),
                    pulse: ro_running,
                    inspect: None,
                });

                // Wire 1: Direct simultaneous confer link from requesting Agent Hall bay -> RO·PM pod
                let requester_bay_x = agent_hall_ids
                    .iter()
                    .position(|id| id == &latest_ro.requester_profile_id)
                    .map(|bidx| {
                        agent_hall_cell.x
                            + 1.0
                            + (bidx as f64) * (AGENT_BAY_W + AGENT_BAY_GAP)
                            + AGENT_BAY_W * 0.5
                    })
                    .unwrap_or_else(|| agent_hall_cell.x + 1.0 + AGENT_BAY_W * 0.5);
                primitives.push(RenderPrimitive::Connector {
                    id: format!("conn_agent_to_ro_pm_{}", proj.id),
                    from: IsoCoord::new(requester_bay_x, agent_hall_cell.y + AGENT_FLOOR_D, 1.25),
                    to: pcell.add(-1.12, 2.52, 1.45),
                    color: if ro_failed { "#dc2626" } else { "#06b6d4" }.into(),
                    dashed: !ro_running,
                    animated: ro_fresh,
                });

                // Wire 2: Direct read-only context link RO·PM pod -> Project Stack & KB Plinth (bypasses pm_inbox!)
                primitives.push(RenderPrimitive::Connector {
                    id: format!("conn_ro_pm_to_plinth_{}", proj.id),
                    from: pcell.add(-0.32, 2.52, 1.25),
                    to: pcell.add(7.2, 2.3, 1.45),
                    color: "#0891b2".into(),
                    dashed: true,
                    animated: ro_fresh,
                });
            }

            // -----------------------------------------------------------------
            // NORTH COURIER DOCKING PAD (`DOCK`, y = pcell.y - 2.4 .. pcell.y):
            // Faces the open corridor toward the Global Scheduler (`scheduler`)
            // and Shared Read-Only Agent Hall (`agent_hall`). Animated Packet
            // Courier Bots walk from those global stations to drop off scheduled
            // pings, stack-drain alerts, and specialist proposals directly into
            // the Project Manager (bypasses the Chat Splitter).
            // -----------------------------------------------------------------
            let armed_global_hooks: Vec<&crate::scene::GlobalAgentViz> = self
                .global_agents
                .values()
                .filter(|a| {
                    a.enabled && (a.has_stack_drained_listener || a.has_agent_settled_listener)
                })
                .collect();
            let proj_schedules: Vec<&crate::scene::ScheduledTaskViz> = self
                .scheduled_tasks
                .values()
                .filter(|t| t.project_id == proj.id && t.enabled)
                .collect();
            let latest_sig = proj.recent_signals.last();
            let sig_is_fresh = latest_sig
                .is_some_and(|s| self.event_count.saturating_sub(s.tick) <= 6);
            let listener_firing = sig_is_fresh
                && latest_sig.is_some_and(|s| s.source_kind == "listener");
            let sig_count = proj.recent_signals.len();
            let dock_armed = !proj_schedules.is_empty() || !armed_global_hooks.is_empty();

            let dock_pal = if sig_is_fresh {
                IsoPalette::Orange
            } else if latest_sig.is_some_and(|s| s.source_kind == "agent") {
                IsoPalette::Purple
            } else if dock_armed || sig_count > 0 {
                IsoPalette::Cyan
            } else {
                IsoPalette::Grey
            };

            // 1. Ground Landing Apron slab (`pdock_apron_*`)
            primitives.push(RenderPrimitive::Box {
                id: format!("pdock_apron_{}", proj.id),
                node_id: node_key.clone(),
                x: pcell.x + 9.0,
                y: pcell.y - 2.5,
                z: 0.0,
                w: 5.8,
                d: 2.5,
                h: 0.24,
                palette: dock_pal,
                opacity: if sig_is_fresh || dock_armed || sig_count > 0 {
                    0.46
                } else {
                    0.26
                },
                dashed: !sig_is_fresh && !dock_armed && sig_count == 0,
                struck: false,
                face_label: None,
                anim: AnimHint::Static,
                inspect: None,
            });

            // 2. Compact Global Hook Indicator on the west cheek of the Docking Pad (when shared hooks watch this floor)
            if !armed_global_hooks.is_empty() || listener_firing {
                let hook_fields: Vec<(String, String)> = armed_global_hooks
                    .iter()
                    .map(|a| {
                        let mut kinds = Vec::new();
                        if a.has_stack_drained_listener {
                            kinds.push("on_stack_drained");
                        }
                        if a.has_agent_settled_listener {
                            kinds.push("on_agent_settled");
                        }
                        (
                            a.profile_id.clone(),
                            format!("{} [{}]", a.profile_name, kinds.join(", ")),
                        )
                    })
                    .collect();
                primitives.push(RenderPrimitive::Box {
                    id: format!("pdock_hook_{}", proj.id),
                    node_id: node_key.clone(),
                    x: pcell.x + 7.1,
                    y: pcell.y - 1.9,
                    z: 0.0,
                    w: 1.65,
                    d: 1.5,
                    h: if listener_firing { 1.15 } else { 0.62 },
                    palette: if listener_firing {
                        IsoPalette::Orange
                    } else {
                        IsoPalette::Cyan
                    },
                    opacity: 0.94,
                    dashed: false,
                    struck: false,
                    face_label: Some(if listener_firing {
                        "HOOK!".into()
                    } else {
                        format!("HK·{}", armed_global_hooks.len().max(1))
                    }),
                    anim: if listener_firing {
                        AnimHint::PulseActive
                    } else {
                        AnimHint::Static
                    },
                    inspect: Some(InspectInfo {
                        title: format!("Shared Stack Hook Sensor — {}", proj.name),
                        badge: if listener_firing {
                            "TRIGGERED".into()
                        } else {
                            format!("{} SHARED", armed_global_hooks.len())
                        },
                        accent: if listener_firing { "#ea580c" } else { "#0e7490" }.into(),
                        subtitle: Some(
                            "Wakes reusable read-only Specialist Agents in the Shared Agent Hall when this project's stack drains".into(),
                        ),
                        body: latest_sig
                            .filter(|s| s.source_kind == "listener")
                            .map(|s| format!("Last fired ({}): {}", s.trigger_reason, s.summary)),
                        fields: hook_fields,
                    }),
                });
            }

            // 3. Dedicated North Courier Docking Pad Port (`DOCK`)
            let mut dock_fields = vec![
                ("Project".into(), proj.id.clone()),
                ("Courier Deliveries".into(), sig_count.to_string()),
                ("Armed Schedules".into(), proj_schedules.len().to_string()),
                ("Shared Hook Agents".into(), armed_global_hooks.len().to_string()),
            ];
            if let Some(sig) = latest_sig {
                dock_fields.push((
                    "Latest Courier".into(),
                    format!("{} ({})", sig.source_label, sig.source_kind),
                ));
                dock_fields.push(("Trigger".into(), sig.trigger_reason.clone()));
                if !sig.completed_work_ids.is_empty() {
                    dock_fields.push(("Completed Batch".into(), sig.completed_work_ids.join(", ")));
                }
                if !sig.proposed_work_titles.is_empty() {
                    dock_fields.push(("Proposed Work".into(), sig.proposed_work_titles.join(" · ")));
                }
            }
            primitives.push(RenderPrimitive::PortDock {
                id: format!("p_dock_{}", proj.id),
                node_id: node_key.clone(),
                role: "input".into(),
                x: pcell.x + 9.9,
                y: pcell.y - 2.15,
                z: 0.24,
                w: 4.0,
                d: 1.85,
                facing: IsoDir::NegY,
                stencil: "DOCK".into(),
                palette: dock_pal,
                active: sig_is_fresh || sig_count > 0 || dock_armed,
                queued_count: sig_count,
                inspect: Some(InspectInfo {
                    title: format!("{} Courier Docking Pad (DOCK)", proj.name),
                    badge: if sig_is_fresh {
                        "HANDOFF".into()
                    } else if sig_count > 0 {
                        format!("{sig_count} delivered")
                    } else if dock_armed {
                        "READY".into()
                    } else {
                        "STANDBY".into()
                    },
                    accent: if sig_is_fresh { "#ea580c" } else { "#0e7490" }.into(),
                    subtitle: Some(
                        "Packet Courier Bots deliver Global Scheduler pings and read-only Agent Hall findings here before PM triage".into(),
                    ),
                    body: latest_sig.map(|s| s.summary.clone()),
                    fields: dock_fields,
                }),
            });

            // 4. Landed Courier Parcel + PM Handoff Wire + Live CourierMissionViz!
            if let Some(sig) = latest_sig {
                let pkt_label = match sig.source_kind.as_str() {
                    "scheduler" => "SCHED".to_string(),
                    "timer" => "TMR".to_string(),
                    "agent" => "PROP".to_string(),
                    "listener" => "DRAIN".to_string(),
                    "system_ops" => "OPS".to_string(),
                    _ => "MSG".to_string(),
                };
                let pkt_pal = if sig_is_fresh {
                    IsoPalette::Orange
                } else if sig.source_kind == "agent" {
                    IsoPalette::Purple
                } else if matches!(sig.source_kind.as_str(), "scheduler" | "timer") {
                    IsoPalette::Blue
                } else {
                    IsoPalette::Cyan
                };
                primitives.push(RenderPrimitive::Box {
                    id: format!("pdock_pkt_{}", proj.id),
                    node_id: node_key.clone(),
                    x: pcell.x + 11.2,
                    y: pcell.y - 1.75,
                    z: 0.96,
                    w: 1.4,
                    d: 1.1,
                    h: if sig_is_fresh { 1.02 } else { 0.64 },
                    palette: pkt_pal,
                    opacity: if sig_is_fresh { 1.0 } else { 0.86 },
                    dashed: false,
                    struck: false,
                    face_label: Some(pkt_label),
                    anim: if sig_is_fresh {
                        AnimHint::PulseActive
                    } else {
                        AnimHint::DropIn
                    },
                    inspect: Some(InspectInfo {
                        title: format!("Courier Parcel · {}", sig.source_label),
                        badge: sig.source_kind.to_ascii_uppercase(),
                        accent: "#0e7490".into(),
                        subtitle: Some(format!("Delivered via DOCK ({}) → PM AI", sig.trigger_reason)),
                        body: Some(sig.summary.clone()),
                        fields: vec![
                            ("Signal ID".into(), sig.signal_id.clone()),
                            (
                                "Completed History".into(),
                                if sig.completed_work_ids.is_empty() {
                                    "(none)".into()
                                } else {
                                    sig.completed_work_ids.join(", ")
                                },
                            ),
                            (
                                "Proposed Work".into(),
                                if sig.proposed_work_titles.is_empty() {
                                    "(none)".into()
                                } else {
                                    sig.proposed_work_titles.join(" · ")
                                },
                            ),
                        ],
                    }),
                });

                let dock_target = pcell.add(11.9, -1.2, 1.3);
                let dock_stand = pcell.add(11.9, -3.15, 0.0);
                let sig_color = if sig_is_fresh {
                    "#ea580c"
                } else if sig.source_kind == "agent" {
                    "#7e22ce"
                } else if matches!(sig.source_kind.as_str(), "scheduler" | "timer") {
                    "#1d4ed8"
                } else {
                    "#0e7490"
                };

                // Wire from the Docking Pad straight into the Project Manager's serialized Inbox Queue
                primitives.push(RenderPrimitive::Connector {
                    id: format!("conn_dock_to_pm_{}", proj.id),
                    from: dock_target,
                    to: pcell.add(5.6, 3.44, 1.08),
                    color: sig_color.into(),
                    dashed: !sig_is_fresh,
                    animated: sig_is_fresh,
                });

                if sig.source_kind == "agent" {
                    // ONLY Agents on the Shared Agent Hall walk/deliver messages via the animated
                    // Packet Courier Bot to the target Project Manager's Docking Pad (`DOCK`).
                    // The Global Scheduler NEVER spawns a Courier Bot — it only wakes agents!
                    let bay_match = agent_hall_ids
                        .iter()
                        .position(|id| id == &sig.source_id);
                    let origin = if let Some(bidx) = bay_match {
                        let bx = agent_hall_cell.x
                            + 1.0
                            + (bidx as f64) * (AGENT_BAY_W + AGENT_BAY_GAP)
                            + AGENT_BAY_W * 0.5;
                        IsoCoord::new(bx, agent_hall_cell.y + AGENT_FLOOR_D + 0.6, 0.0)
                    } else {
                        IsoCoord::new(
                            agent_hall_cell.x + 1.0 + AGENT_BAY_W * 0.5,
                            agent_hall_cell.y + AGENT_FLOOR_D + 0.6,
                            0.0,
                        )
                    };

                    let age = self.event_count.saturating_sub(sig.tick);
                    let phase = if age <= 2 {
                        "handoff"
                    } else if age <= 5 {
                        "returning"
                    } else {
                        "idle"
                    };
                    let wake_match = self
                        .agent_wake_pings
                        .iter()
                        .rev()
                        .find(|w| w.project_id == proj.id && w.profile_id == sig.source_id);

                    courier_missions.push(CourierMissionViz {
                        id: format!("courier_{}_{}", proj.id, sig.signal_id),
                        project_id: proj.id.clone(),
                        source_kind: sig.source_kind.clone(),
                        source_id: sig.source_id.clone(),
                        label: sig.source_label.clone(),
                        trigger_reason: sig.trigger_reason.clone(),
                        origin,
                        dock_stand,
                        dock_target,
                        event_tick: sig.tick,
                        current_tick: self.event_count,
                        phase: phase.to_string(),
                        required_harness: wake_match.and_then(|w| w.required_harness.clone()),
                        required_model: wake_match.and_then(|w| w.required_model.clone()),
                    });
                } else if matches!(sig.source_kind.as_str(), "scheduler" | "timer") {
                    // Direct `PingProject` (no specialist agent): direct signal wire from Global
                    // Scheduler -> Project Docking Pad (no Courier Bot started from Scheduler).
                    primitives.push(RenderPrimitive::Connector {
                        id: format!("conn_sched_ping_dock_{}", proj.id),
                        from: scheduler_cell.add(6.5, 10.6, 0.95),
                        to: dock_target,
                        color: if sig_is_fresh { "#ea580c" } else { "#1d4ed8" }.into(),
                        dashed: !sig_is_fresh,
                        animated: sig_is_fresh,
                    });
                } else if sig.source_kind == "system_ops" {
                    // Internal return packet from System Ops & Cluster Gate (`lane_ops`) -> Project Docking Pad (`DOCK`)
                    primitives.push(RenderPrimitive::Connector {
                        id: format!("conn_ops_to_dock_{}", proj.id),
                        from: lane_ops_cell.add(12.0, 4.3, 1.9),
                        to: dock_target,
                        color: if sig_is_fresh { "#ea580c" } else { "#0284c7" }.into(),
                        dashed: !sig_is_fresh,
                        animated: sig_is_fresh,
                    });
                }
            }

            // Floor slab
            primitives.push(RenderPrimitive::Box {
                id: format!("pfloor_{}", proj.id),
                node_id: node_key.clone(),
                x: pcell.x,
                y: pcell.y,
                z: 0.0,
                w: 16.0,
                d: 10.0,
                h: 0.6,
                palette: floor_pal,
                opacity: 0.95,
                dashed: false,
                struck: false,
                face_label: None,
                anim: AnimHint::Static,
                inspect: Some(InspectInfo {
                    title: format!("Project Floor: {}", proj.name),
                    badge: proj.id.clone(),
                    accent: "#862e9c".into(),
                    subtitle: Some(format!("AgentProductHandle bound to `{}`", proj.id)),
                    body: Some(proj.summary.clone()),
                    fields: vec![
                        ("Node Cell".into(), format!("({:.0}, {:.0})", pcell.x, pcell.y)),
                        ("Queued".into(), proj.queued.len().to_string()),
                        ("KB Docs".into(), proj.kb_docs.join(", ")),
                    ],
                }),
            });

            let builder_slots = effective_builder_slots(proj);
            let active_metric = if !proj.active_items.is_empty() {
                let ids = proj
                    .active_items
                    .iter()
                    .map(|w| w.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                if builder_slots.len() >= 2 {
                    format!("● {ids} · {} builders", builder_slots.len())
                } else {
                    format!("● {ids}")
                }
            } else if let Some(a) = proj.active.as_ref() {
                if builder_slots.len() >= 2 {
                    format!("● {} · {} builders", a.id, builder_slots.len())
                } else {
                    format!("● {}", a.id)
                }
            } else if builder_slots.len() >= 2 {
                format!("{} queued · {} builders", proj.queued.len(), builder_slots.len())
            } else {
                format!("{} queued", proj.queued.len())
            };

            let proj_bound = proj.git_repo_state == "acquired";
            let proj_host_offline = proj.git_repo_state == "host_offline";
            let proj_has_host = proj_bound || proj_host_offline;
            let proj_host_display =
                resolve_display_worker_label(&proj.worker_id, self.daemon_topology.as_ref());
            let proj_host_is_remote =
                proj_has_host && is_remote_worker_id(&proj.worker_id, self.daemon_topology.as_ref());
            let proj_replica_labels: Vec<String> = {
                let mut seen: Vec<String> = Vec::new();
                for r in &proj.replicas {
                    let lbl = resolve_display_worker_label(r, self.daemon_topology.as_ref());
                    if !lbl.is_empty() && !seen.iter().any(|s| s.eq_ignore_ascii_case(&lbl)) {
                        seen.push(lbl);
                    }
                }
                if proj_has_host
                    && !proj_host_display.is_empty()
                    && !seen
                        .iter()
                        .any(|s| s.eq_ignore_ascii_case(&proj_host_display))
                {
                    seen.push(proj_host_display.clone());
                }
                seen
            };
            let caption_host_suffix = if proj_host_offline {
                format!(" · ○ {proj_host_display} offline")
            } else if proj_bound {
                if proj_replica_labels.len() > 1 {
                    format!(" · @ {proj_host_display} ({}n)", proj_replica_labels.len())
                } else {
                    format!(" · @ {proj_host_display}")
                }
            } else {
                " · cluster (unbound)".to_string()
            };

            primitives.push(RenderPrimitive::FloorCaption {
                id: format!("cap_proj_{pidx}"),
                node_id: node_key.clone(),
                at: pcell.add(0.4, 31.6, 0.0),
                title: proj.id.to_uppercase(),
                metric: Some(format!("{active_metric}{caption_host_suffix}")),
                color: if proj_host_offline {
                    "#dc2626".into()
                } else if proj_host_is_remote {
                    "#0f766e".into()
                } else {
                    "#862e9c".into()
                },
            });

            // Project Floor Roadside Banner (north-west shoulder, clear of IN dock, Hook, and DOCK!)
            let host_banner_prefix = if proj_host_offline {
                format!("○ {} OFF", proj_host_display.to_ascii_uppercase())
            } else if proj_bound {
                let glyph = if proj_host_is_remote { "●" } else { "★" };
                format!("{glyph} {}", proj_host_display.to_ascii_uppercase())
            } else {
                "CLUSTER".to_string()
            };
            let proj_banner_sub = if !proj.active_items.is_empty() {
                format!("{host_banner_prefix} · {} ACTIVE", proj.active_items.len())
            } else if let Some(ref a) = proj.active {
                format!("{host_banner_prefix} · {}", a.id.to_ascii_uppercase())
            } else if !proj_has_host {
                "CLUSTER · UNBOUND".to_string()
            } else if proj_replica_labels.len() > 1 {
                format!("{host_banner_prefix} · {} NODES", proj_replica_labels.len())
            } else {
                format!("{host_banner_prefix} · READY")
            };
            let proj_is_active = proj.active.is_some() || !proj.active_items.is_empty();
            emit_roadside_banner(
                &mut primitives,
                RoadsideBannerSpec {
                    id: format!("banner_project_{}", proj.id),
                    node_id: node_key.clone(),
                    origin: pcell.add(0.45, -1.02, 0.0),
                    w: 6.3,
                    d: 0.46,
                    h: 1.72,
                    post_h: 1.15,
                    facing: IsoDir::PosY,
                    headline: proj.name.to_ascii_uppercase(),
                    subtitle: Some(proj_banner_sub),
                    accent: if proj_is_active {
                        "#ea580c".into()
                    } else if proj_host_offline {
                        "#dc2626".into()
                    } else if proj_host_is_remote {
                        "#0d9488".into()
                    } else {
                        badge_pal.colors().stroke.into()
                    },
                    palette: if proj_is_active {
                        IsoPalette::Orange
                    } else if proj_host_offline {
                        IsoPalette::Red
                    } else if proj_host_is_remote {
                        IsoPalette::Cyan
                    } else {
                        badge_pal
                    },
                    lamps: true,
                    anim: AnimHint::Static,
                    inspect: Some(InspectInfo {
                        title: format!("Project Floor: {}", proj.name),
                        badge: if proj_host_offline {
                            format!("{} OFFLINE", proj_host_display.to_ascii_uppercase())
                        } else if proj_bound {
                            proj_host_display.to_ascii_uppercase()
                        } else {
                            "CLUSTER · UNBOUND".into()
                        },
                        accent: if proj_host_is_remote {
                            "#0d9488".into()
                        } else {
                            badge_pal.colors().stroke.into()
                        },
                        subtitle: Some(proj.summary.clone()),
                        body: None,
                        fields: vec![
                            (
                                "Active Host".into(),
                                if proj_has_host {
                                    proj_host_display.clone()
                                } else {
                                    "Unbound (cluster-wide until first workspace)".into()
                                },
                            ),
                            (
                                "Synced Replicas".into(),
                                if proj_replica_labels.is_empty() {
                                    "(none yet)".into()
                                } else {
                                    proj_replica_labels.join(" ⇄ ")
                                },
                            ),
                            ("Default Harness".into(), proj.default_agent.clone()),
                            ("Queued".into(), proj.queued.len().to_string()),
                        ],
                    }),
                },
            );

            // Crisp Color-Coded Host / Cluster Ownership Pill floating above the Project Banner
            let (host_pill_text, host_pill_bg) = if proj_host_offline {
                (
                    format!("○ {} · OFFLINE", proj_host_display.to_ascii_uppercase()),
                    "#dc2626",
                )
            } else if proj_bound {
                let glyph = if proj_host_is_remote { "●" } else { "★" };
                let rep_suffix = if proj_replica_labels.len() > 1 {
                    format!(" · {}N", proj_replica_labels.len())
                } else {
                    String::new()
                };
                (
                    format!(
                        "{glyph} {}{rep_suffix}",
                        proj_host_display.to_ascii_uppercase()
                    ),
                    if proj_host_is_remote {
                        "#0d9488"
                    } else {
                        "#0891b2"
                    },
                )
            } else {
                ("CLUSTER · UNBOUND".to_string(), "#475569")
            };
            primitives.push(RenderPrimitive::IsoBadge {
                id: format!("phost_badge_{}", proj.id),
                node_id: node_key.clone(),
                at: pcell.add(3.6, -1.02, 3.25),
                text: host_pill_text,
                bg: host_pill_bg.into(),
                fg: "#ffffff".into(),
                pulse: false,
                inspect: Some(InspectInfo {
                    title: format!("Project Host Placement — {}", proj.name),
                    badge: if proj_has_host {
                        proj_host_display.to_ascii_uppercase()
                    } else {
                        "CLUSTER-PORTABLE".into()
                    },
                    accent: host_pill_bg.into(),
                    subtitle: Some(if proj_has_host {
                        format!(
                            "Active workspace on `{proj_host_display}` ({})",
                            proj.workspace_path.as_deref().unwrap_or("bound")
                        )
                    } else {
                        "Machine-independent cluster project (no host checkout yet)".into()
                    }),
                    body: Some(if proj_has_host {
                        "Projects are cluster-portable: work can stay warm on this host or JIT-sync its git tree + dirty edits to any other online cluster node anytime.".into()
                    } else {
                        "Control-plane metadata lives in the cluster. No filesystem checkout exists on any node yet — it will materialize on whichever node runs your first task.".into()
                    }),
                    fields: vec![
                        (
                            "Replicas".into(),
                            if proj_replica_labels.is_empty() {
                                "(none yet)".into()
                            } else {
                                proj_replica_labels.join(" ⇄ ")
                            },
                        ),
                    ],
                }),
            });

            // Project Badge cube
            primitives.push(RenderPrimitive::Box {
                id: format!("pbadge_{}", proj.id),
                node_id: node_key.clone(),
                x: pcell.x + 0.7,
                y: pcell.y + 0.7,
                z: 0.65,
                w: 2.0,
                d: 2.0,
                h: 1.8,
                palette: badge_pal,
                opacity: 1.0,
                dashed: false,
                struck: false,
                face_label: Some(letter),
                anim: AnimHint::Static,
                inspect: None,
            });

            // Property Steward `git_repo` Badge (`missing` -> yellow, `acquired` -> green, `dismissed` -> muted grey)
            let (prop_pal, prop_face, prop_badge, prop_accent) = match proj.git_repo_state.as_str() {
                "acquired" => (
                    IsoPalette::Green,
                    if proj.verified_git { "git✓" } else { "dir✓" },
                    format!("ACQUIRED @ {}", proj.worker_id),
                    "#15803d",
                ),
                "dismissed" => (IsoPalette::Grey, "git—", "DISMISSED (SILENT)".to_string(), "#64748b"),
                _ => (IsoPalette::Yellow, "git?", "MISSING (STEWARD ACTIVE)".to_string(), "#b45309"),
            };
            primitives.push(RenderPrimitive::Box {
                id: format!("pprop_git_{}", proj.id),
                node_id: node_key.clone(),
                x: pcell.x + 3.15,
                y: pcell.y + 0.85,
                z: 0.65,
                w: 3.4,
                d: 1.9,
                h: 1.05,
                palette: prop_pal,
                opacity: if proj.git_repo_state == "dismissed" { 0.68 } else { 0.96 },
                dashed: proj.git_repo_state == "missing",
                struck: proj.git_repo_state == "dismissed",
                face_label: Some(prop_face.into()),
                anim: AnimHint::Static,
                inspect: Some(InspectInfo {
                    title: format!("Property Steward: git_repo ({})", proj.id),
                    badge: prop_badge,
                    accent: prop_accent.into(),
                    subtitle: Some(
                        proj.workspace_path
                            .as_deref()
                            .map(|p| format!("{}:{}", proj.worker_id, p))
                            .unwrap_or_else(|| "Unbound — bind a path, init scratch git repo, or dismiss permanently".into()),
                    ),
                    body: Some(match proj.git_repo_state.as_str() {
                        "acquired" => "Property acquired; Property Steward is permanently turned off for git_repo (0 LLM calls).".into(),
                        "dismissed" => "Dismissed by user; Property Steward stays permanently silent for git_repo.".into(),
                        _ => "git_repo is missing. Anvil never auto-guesses real repos; bind a workspace or initialize a scratch git repo to unlock the builder.".into(),
                    }),
                    fields: vec![
                        (
                            "Worker".into(),
                            resolve_display_worker_label(
                                &proj.worker_id,
                                self.daemon_topology.as_ref(),
                            ),
                        ),
                        ("Verified Git".into(), if proj.verified_git { "yes" } else { "no" }.into()),
                        (
                            "Builder Bays".into(),
                            builder_slots
                                .iter()
                                .map(|s| {
                                    if let Some(ref r) = s.role {
                                        format!("{} [{}] ({})", s.harness, r, s.status)
                                    } else {
                                        format!("{} ({})", s.harness, s.status)
                                    }
                                })
                                .collect::<Vec<_>>()
                                .join(" · "),
                        ),
                    ],
                }),
            });

            // Serialized Per-Project PM Inbox Queue Tray (x=1.0..6.55, y=2.95..3.93 — strictly clear of pbadge, pprop_git, pagent_housing, and pplinth)
            let inbox_queued_len = proj.pm_inbox_queued.len();
            let inbox_has_activity = proj.pm_inbox_active.is_some() || inbox_queued_len > 0;
            let inbox_tray_pal = if inbox_queued_len > 0 {
                IsoPalette::Orange
            } else if proj.pm_inbox_active.is_some() {
                IsoPalette::Cyan
            } else {
                IsoPalette::Grey
            };
            let inbox_badge_label = if inbox_queued_len > 0 && proj.pm_inbox_active.is_some() {
                format!("ACTIVE + {inbox_queued_len} QUEUED")
            } else if inbox_queued_len > 0 {
                format!("{inbox_queued_len} QUEUED")
            } else if proj.pm_inbox_active.is_some() {
                "SERIALIZING 1 TURN".to_string()
            } else {
                "IDLE".to_string()
            };
            let mut inbox_fields: Vec<(String, String)> = Vec::new();
            if let Some(ref act) = proj.pm_inbox_active {
                inbox_fields.push((
                    "Active Turn".into(),
                    format!("[{}] {}", act.source_kind.to_ascii_uppercase(), act.label),
                ));
            }
            for (qidx, qitem) in proj.pm_inbox_queued.iter().enumerate() {
                inbox_fields.push((
                    format!("Queued #{}", qidx + 1),
                    format!("[{}] {}", qitem.source_kind.to_ascii_uppercase(), qitem.label),
                ));
            }
            if inbox_fields.is_empty() {
                inbox_fields.push((
                    "Guarantee".into(),
                    "1 PM LLM turn at a time · FIFO · fresh snapshot post-lock".into(),
                ));
            }
            primitives.push(RenderPrimitive::Box {
                id: format!("pm_inbox_{}", proj.id),
                node_id: node_key.clone(),
                x: pcell.x + 1.0,
                y: pcell.y + 2.95,
                z: 0.65,
                w: 5.55,
                d: 0.98,
                h: 0.34,
                palette: inbox_tray_pal,
                opacity: if inbox_has_activity { 0.96 } else { 0.72 },
                dashed: !inbox_has_activity,
                struck: false,
                face_label: if !inbox_has_activity {
                    Some("inbox".into())
                } else {
                    None
                },
                anim: AnimHint::Static,
                inspect: Some(InspectInfo {
                    title: format!("PM Serialized Inbox Queue — {}", proj.name),
                    badge: inbox_badge_label,
                    accent: if inbox_queued_len > 0 {
                        "#ea580c".into()
                    } else if proj.pm_inbox_active.is_some() {
                        "#0e7490".into()
                    } else {
                        "#475569".into()
                    },
                    subtitle: Some(
                        "Per-project FIFO lock serializing Chat, Global Scheduler, Agent Courier, and Checkpoint envelopes into the PM LLM"
                            .into(),
                    ),
                    body: Some(
                        "Concurrent arrivals stack visibly here instead of racing on stale project snapshots; each turn refreshes live ProjectStack, leases, and schedules only after acquiring the lock."
                            .into(),
                    ),
                    fields: inbox_fields,
                }),
            });

            let pm_source_style = |kind: &str| -> (&'static str, IsoPalette, &'static str) {
                match kind {
                    "chat" => ("CHAT", IsoPalette::Yellow, "#b45309"),
                    "agent" => ("AGENT", IsoPalette::Purple, "#7e22ce"),
                    "scheduler" | "timer" => ("SCHED", IsoPalette::Blue, "#1d4ed8"),
                    "checkpoint" => ("CHK", IsoPalette::Cyan, "#0e7490"),
                    "stack" => ("STK", IsoPalette::Green, "#15803d"),
                    "property" => ("PROP", IsoPalette::Yellow, "#b45309"),
                    _ => ("MSG", IsoPalette::Grey, "#475569"),
                }
            };

            if let Some(ref act) = proj.pm_inbox_active {
                let (tag, _src_pal, accent) = pm_source_style(&act.source_kind);
                primitives.push(RenderPrimitive::Box {
                    id: format!("pm_inbox_active_{}", proj.id),
                    node_id: node_key.clone(),
                    x: pcell.x + 1.14,
                    y: pcell.y + 3.04,
                    z: 1.0,
                    w: 1.32,
                    d: 0.80,
                    h: 0.68,
                    palette: IsoPalette::Orange,
                    opacity: 1.0,
                    dashed: false,
                    struck: false,
                    face_label: Some(tag.into()),
                    anim: AnimHint::PulseActive,
                    inspect: Some(InspectInfo {
                        title: format!("Active PM Turn · {tag}"),
                        badge: "HOLDING LOCK".into(),
                        accent: accent.into(),
                        subtitle: Some(act.label.clone()),
                        body: Some("Currently executing inside the Project Manager LLM; waiting envelopes stay queued FIFO until this turn finishes.".into()),
                        fields: vec![
                            ("Entry ID".into(), act.id.clone()),
                            ("Source".into(), act.source_kind.clone()),
                        ],
                    }),
                });
            }

            for (qidx, qitem) in proj.pm_inbox_queued.iter().take(8).enumerate() {
                let (tag, qpal, accent) = pm_source_style(&qitem.source_kind);
                let col = qidx % 4;
                let layer = qidx / 4;
                primitives.push(RenderPrimitive::Box {
                    id: format!("pm_inbox_q_{}_{}", proj.id, qidx),
                    node_id: node_key.clone(),
                    x: pcell.x + 2.62 + (col as f64) * 0.96,
                    y: pcell.y + 3.05,
                    z: 1.0 + (layer as f64) * 0.66,
                    w: 0.86,
                    d: 0.78,
                    h: 0.58,
                    palette: qpal,
                    opacity: 0.98,
                    dashed: false,
                    struck: false,
                    face_label: Some(tag.into()),
                    anim: AnimHint::DropIn,
                    inspect: Some(InspectInfo {
                        title: format!("Queued PM Envelope #{} · {tag}", qidx + 1),
                        badge: "WAITING FIFO".into(),
                        accent: accent.into(),
                        subtitle: Some(qitem.label.clone()),
                        body: Some("Waiting for the active PM turn to finish so this envelope reads the updated stack cleanly without racing.".into()),
                        fields: vec![
                            ("Entry ID".into(), qitem.id.clone()),
                            ("Source".into(), qitem.source_kind.clone()),
                            ("Queue Position".into(), format!("#{}", qidx + 1)),
                        ],
                    }),
                });
            }

            if inbox_queued_len > 0 {
                primitives.push(RenderPrimitive::IsoBadge {
                    id: format!("pm_inbox_badge_{}", proj.id),
                    node_id: node_key.clone(),
                    at: pcell.add(4.4, 2.95, 2.15),
                    text: format!("Q·{inbox_queued_len}"),
                    bg: "#ea580c".into(),
                    fg: "#ffffff".into(),
                    pulse: true,
                    inspect: Some(InspectInfo {
                        title: format!("PM Inbox Queue Depth ({})", proj.id),
                        badge: format!("{inbox_queued_len} WAITING"),
                        accent: "#ea580c".into(),
                        subtitle: Some("Serialized behind the active PM LLM turn".into()),
                        body: None,
                        fields: vec![],
                    }),
                });
            }

            primitives.push(RenderPrimitive::Connector {
                id: format!("conn_pm_inbox_to_llm_{}", proj.id),
                from: pcell.add(1.85, 3.93, 1.25),
                to: pcell.add(2.95, 4.6, 2.35),
                color: if inbox_has_activity {
                    "#ea580c".into()
                } else {
                    "#94a3b8".into()
                },
                dashed: !inbox_has_activity,
                animated: inbox_has_activity,
            });

            // Dedicated Project Agent / Q&A AI Building (reuses distinct green Model Box + ModelTag when answering!)
            let pm_slot = format!("project_manager:{}", proj.id);
            let raw_proj_call = self.project_calls.get(&proj.id).cloned().unwrap_or_default();
            let (proj_call, proj_is_override) =
                self.effective_llm_call_state(&pm_slot, &raw_proj_call);
            let proj_call_active = proj_call.is_calling();
            let proj_has_call = proj_call.total_calls > 0
                || proj_call_active
                || proj_call.status == "failed"
                || proj_call.model.is_some();

            // Architectural housing + dark compute pedestal + distinct green Model Box
            primitives.push(RenderPrimitive::Box {
                id: format!("pagent_housing_{}", proj.id),
                node_id: node_key.clone(),
                x: pcell.x + 0.9,
                y: pcell.y + 4.1,
                z: 0.65,
                w: 4.1,
                d: 4.0,
                h: 1.05,
                palette: IsoPalette::Grey,
                opacity: 0.96,
                dashed: false,
                struck: false,
                face_label: None,
                anim: AnimHint::Static,
                inspect: Some(InspectInfo {
                    title: format!("Project AI Building — {}", proj.name),
                    badge: if proj_call_active {
                        "CALLING…".into()
                    } else if proj.active.is_some() {
                        "RUNNING".into()
                    } else {
                        "IDLE".into()
                    },
                    accent: "#15803d".into(),
                    subtitle: Some(format!("Scoped to `{}` (stack + KB + coding agent)", proj.id)),
                    body: proj_call
                        .output_preview
                        .clone()
                        .or_else(|| proj.active.as_ref().and_then(|a| a.progress_note.clone()))
                        .or_else(|| Some("Ready to claim queued tasks or answer project questions.".into())),
                    fields: vec![
                        ("Model".into(), proj_call.model_label().to_string()),
                        ("Call State".into(), proj_call.status.clone()),
                        (
                            "Applied Contexts".into(),
                            self.format_applied_contexts_field(
                                Some(&proj.id),
                                &[],
                                CompositionRole::ProjectManager,
                                None,
                            ),
                        ),
                    ],
                }),
            });
            primitives.push(RenderPrimitive::Box {
                id: format!("pagent_base_{}", proj.id),
                node_id: node_key.clone(),
                x: pcell.x + 1.4,
                y: pcell.y + 4.6,
                z: 1.7,
                w: 3.1,
                d: 3.0,
                h: 0.65,
                palette: IsoPalette::Dark,
                opacity: 0.98,
                dashed: false,
                struck: false,
                face_label: None,
                anim: AnimHint::Static,
                inspect: None,
            });
            let proj_model_inspect = build_llm_call_inspect(
                &format!("Project AI Model ({})", proj.id),
                &format!("Scoped LLM call site for `{}`", proj.id),
                "#15803d",
                &proj_call,
                &proj.summary,
            );
            primitives.push(RenderPrimitive::Box {
                id: format!("pagent_cube_{}", proj.id),
                node_id: node_key.clone(),
                x: pcell.x + 1.85,
                y: pcell.y + 5.05,
                z: 2.35,
                w: 2.2,
                d: 2.1,
                h: 1.65,
                palette: IsoPalette::Green,
                opacity: if proj_call_active || proj.active.is_some() || proj_has_call {
                    1.0
                } else {
                    0.82
                },
                dashed: false,
                struck: proj_call.status == "failed",
                face_label: Some(if proj_call_active || proj_has_call {
                    "LLM".into()
                } else {
                    "agent".into()
                }),
                anim: if proj.active.is_some() || proj_call_active {
                    AnimHint::PulseActive
                } else {
                    AnimHint::Static
                },
                inspect: Some(proj_model_inspect.clone()),
            });
            if proj_has_call {
                let p_detail = match proj_call.status.as_str() {
                    "calling" => Some(
                        proj_active_tool
                            .map(|t| format!("{}…", t.tool_name))
                            .unwrap_or_else(|| "calling…".into()),
                    ),
                    "failed" => Some("failed".into()),
                    "completed" => Some(
                        proj_latest_tool
                            .map(|t| format!("{} · {} out", t.tool_name, proj_call.output_tokens))
                            .unwrap_or_else(|| format!("{} out", proj_call.output_tokens)),
                    ),
                    _ => Some("idle".into()),
                };
                primitives.push(RenderPrimitive::ModelTag {
                    id: format!("pagent_model_tag_{}", proj.id),
                    node_id: node_key.clone(),
                    at: pcell.add(2.95, 6.1, 4.15),
                    model_label: proj_call.model_label().to_string(),
                    status: proj_call.status.clone(),
                    detail: p_detail,
                    inspect: Some(proj_model_inspect),
                });
            }
            building_models.push(BuildingModelTarget {
                id: pm_slot.clone(),
                kind: "llm_building".into(),
                label: format!("Project AI Building — {}", proj.name),
                target_id: pm_slot,
                harness: None,
                current_model: proj_call.model_label().to_string(),
                default_model: self.default_llm_model.clone(),
                is_override: proj_is_override,
                linked_prim_ids: vec![
                    format!("pagent_housing_{}", proj.id),
                    format!("pagent_base_{}", proj.id),
                    format!("pagent_cube_{}", proj.id),
                    format!("pagent_model_tag_{}", proj.id),
                ],
            });
            // Active LLM -> Tool Deck conduit (illuminates bright orange when the LLM chooses a tool!)
            primitives.push(RenderPrimitive::Connector {
                id: format!("conn_proj_tooldeck_{}", proj.id),
                from: pcell.add(2.95, 8.1, 1.4),
                to: pcell.add(2.95, 10.6, 0.72),
                color: if proj_active_tool.is_some() {
                    "#ea580c".into()
                } else {
                    "#64748b".into()
                },
                dashed: proj_active_tool.is_none(),
                animated: proj_active_tool.is_some(),
            });
            if let Some(p_ans) = self
                .answer_flows
                .iter()
                .rev()
                .find(|a| a.lane == "project" && a.project_id.as_deref() == Some(proj.id.as_str()))
            {
                primitives.push(RenderPrimitive::Box {
                    id: format!("pagent_out_{}", proj.id),
                    node_id: node_key.clone(),
                    x: pcell.x + 5.1,
                    y: pcell.y + 7.4,
                    z: 0.65,
                    w: 1.6,
                    d: 1.5,
                    h: 0.68,
                    palette: IsoPalette::Green,
                    opacity: 0.96,
                    dashed: false,
                    struck: false,
                    face_label: Some("out".into()),
                    anim: AnimHint::DropIn,
                    inspect: Some(InspectInfo {
                        title: format!("Answer Out ({})", proj.id),
                        badge: p_ans.model.clone(),
                        accent: "#15803d".into(),
                        subtitle: Some(format!("{} in / {} out tokens", p_ans.input_tokens, p_ans.output_tokens)),
                        body: Some(p_ans.output_preview.clone()),
                        fields: vec![],
                    }),
                });
            }
            let multi_builders_plugged = builder_slots.len() >= 2;
            let busy_bay_count = builder_slots.iter().filter(|s| s.status == "busy").count();
            primitives.push(RenderPrimitive::Box {
                id: format!("psocket_{}", proj.id),
                node_id: node_key.clone(),
                x: pcell.x + 5.0,
                y: pcell.y + 5.3,
                z: 0.65,
                w: 1.7,
                d: 1.7,
                h: if multi_builders_plugged { 1.45 } else { 1.15 },
                palette: if busy_bay_count >= 2 {
                    IsoPalette::Purple
                } else if multi_builders_plugged {
                    IsoPalette::Cyan
                } else {
                    IsoPalette::Grey
                },
                opacity: if multi_builders_plugged { 0.96 } else { 0.72 },
                dashed: !multi_builders_plugged,
                struck: false,
                face_label: Some(if multi_builders_plugged {
                    format!("{}×", builder_slots.len())
                } else {
                    "+".into()
                }),
                anim: if busy_bay_count >= 2 {
                    AnimHint::PulseActive
                } else {
                    AnimHint::Static
                },
                inspect: Some(InspectInfo {
                    title: if multi_builders_plugged {
                        format!("Multi-Builder Bay Hub ({} harnesses)", builder_slots.len())
                    } else {
                        "Pluggable Agent Socket".into()
                    },
                    badge: if busy_bay_count >= 2 {
                        "PARALLEL".into()
                    } else if multi_builders_plugged {
                        format!("{} PLUGGED", builder_slots.len())
                    } else {
                        "OPEN".into()
                    },
                    accent: if multi_builders_plugged {
                        "#7e22ce".into()
                    } else {
                        "#495057".into()
                    },
                    subtitle: Some(if multi_builders_plugged {
                        "Concurrent scoped StackLeases keep sibling builders isolated without overwriting each other".into()
                    } else {
                        "Attach additional specialized harnesses or subagents".into()
                    }),
                    body: None,
                    fields: builder_slots
                        .iter()
                        .map(|s| {
                            let role = s
                                .role
                                .as_deref()
                                .map(|r| format!("[{}] ", r.to_ascii_uppercase()))
                                .unwrap_or_default();
                            let scope = if s.owned_paths.is_empty() {
                                "shared ws".to_string()
                            } else {
                                s.owned_paths.join(", ")
                            };
                            (
                                format!("{} bay", s.harness),
                                format!("{role}{} · {scope}", s.status),
                            )
                        })
                        .collect(),
                }),
            });

            // Active work item cube floating on agent + steering block
            if let Some(active) = &proj.active {
                if let Some(arule) = active_agent_rule {
                    let apal = palette_for_part(arule.part, IsoPalette::Orange);
                    let mut fields = vec![
                        ("Priority".into(), format!("p={}", active.priority)),
                        ("Agent".into(), active.agent_name.clone()),
                    ];
                    if let Some(prog) = &active.progress_note {
                        fields.push(("Live Progress".into(), prog.clone()));
                    }
                    if !active.steering_notes.is_empty() {
                        fields.push((
                            "Steering Notes".into(),
                            active.steering_notes.join(" | "),
                        ));
                    }
                    primitives.push(RenderPrimitive::Box {
                        id: format!("pactive_{}_{}", proj.id, active.id),
                        node_id: node_key.clone(),
                        x: pcell.x + 2.0,
                        y: pcell.y + 5.2,
                        z: 4.15,
                        w: 2.0,
                        d: 2.0,
                        h: 1.65,
                        palette: apal,
                        opacity: 1.0,
                        dashed: false,
                        struck: false,
                        face_label: Some(active.id.clone()),
                        anim: AnimHint::PulseActive,
                        inspect: Some(InspectInfo {
                            title: format!("Active {}: {}", active.id, active.title),
                            badge: "IN PROGRESS".into(),
                            accent: "#e8590c".into(),
                            subtitle: Some(format!("Project: {}", proj.id)),
                            body: active.progress_note.clone(),
                            fields,
                        }),
                    });
                }

                if !active.steering_notes.is_empty()
                    && let Some(srule) = steer_rule
                {
                    let spal = palette_for_part(srule.part, IsoPalette::Red);
                    primitives.push(RenderPrimitive::Box {
                        id: format!("psteer_{}_{}", proj.id, active.id),
                        node_id: node_key.clone(),
                        x: pcell.x + 0.6,
                        y: pcell.y + 8.1,
                        z: 0.65,
                        w: 2.5,
                        d: 1.5,
                        h: 0.9,
                        palette: spal,
                        opacity: 1.0,
                        dashed: false,
                        struck: false,
                        face_label: Some("steer".into()),
                        anim: AnimHint::DropIn,
                        inspect: Some(InspectInfo {
                            title: format!("Live Steering on {}", active.id),
                            badge: format!("{} note(s)", active.steering_notes.len()),
                            accent: "#e03131".into(),
                            subtitle: Some("Injected mid-run without cancelling work".into()),
                            body: Some(active.steering_notes.join("\n• ")),
                            fields: vec![],
                        }),
                    });
                    primitives.push(RenderPrimitive::Connector {
                        id: format!("conn_steer_{}", proj.id),
                        from: pcell.add(1.85, 8.1, 1.6),
                        to: pcell.add(2.9, 6.2, 4.8),
                        color: "#e03131".into(),
                        dashed: false,
                        animated: true,
                    });
                }
            }

            // Grey Storage Plinth holding Work Stack, Summary, KB
            primitives.push(RenderPrimitive::Box {
                id: format!("pplinth_{}", proj.id),
                node_id: node_key.clone(),
                x: pcell.x + 7.2,
                y: pcell.y + 1.5,
                z: 0.65,
                w: 7.8,
                d: 7.2,
                h: 1.05,
                palette: IsoPalette::Grey,
                opacity: 0.95,
                dashed: false,
                struck: false,
                face_label: None,
                anim: AnimHint::Static,
                inspect: None,
            });

            // Growing Queued WorkItem Stack rising along `+z`
            if let Some(wrule) = work_stack_rule {
                let wpal = palette_for_part(wrule.part, IsoPalette::Grey);
                for (widx, item) in proj.queued.iter().take(6).enumerate() {
                    let wz = 1.8 + (widx as f64) * 1.1;
                    let pal = if item.priority > 0 {
                        IsoPalette::Yellow
                    } else {
                        wpal
                    };
                    primitives.push(RenderPrimitive::Box {
                        id: format!("pwork_{}_{}", proj.id, item.id),
                        node_id: node_key.clone(),
                        x: pcell.x + 7.8,
                        y: pcell.y + 2.0,
                        z: wz,
                        w: 3.4,
                        d: 3.2,
                        h: 0.85,
                        palette: pal,
                        opacity: 1.0,
                        dashed: false,
                        struck: false,
                        face_label: Some(item.id.clone()),
                        anim: AnimHint::DropIn,
                        inspect: Some(InspectInfo {
                            title: format!("Queued {}: {}", item.id, item.title),
                            badge: format!("p={}", item.priority),
                            accent: pal.colors().stroke.into(),
                            subtitle: Some(format!("Stack rank #{} on {}", widx + 1, proj.id)),
                            body: None,
                            fields: vec![
                                ("Status".into(), item.status.clone()),
                                ("Agent".into(), item.agent_name.clone()),
                            ],
                        }),
                    });
                }
            }

            // Growing Completed Work Stack History (`pdone_*`, Green stacked slabs on Plinth front-left slot x=7.8..11.2, y=5.7..8.3)
            let completed_history: Vec<&crate::scene::WorkItemViz> = proj
                .recent_terminal
                .iter()
                .filter(|w| w.status == "completed")
                .collect();
            if !completed_history.is_empty() {
                let hist_inspect = Some(InspectInfo {
                    title: format!("Completed Work Stack History — {}", proj.name),
                    badge: format!("{} DONE", completed_history.len()),
                    accent: "#15803d".into(),
                    subtitle: Some(
                        "Durable completed stack history automatically fed to Listeners, Specialist Agents, and follow-up builders (e.g. AGY grill-me)".into(),
                    ),
                    body: Some(
                        completed_history
                            .iter()
                            .map(|w| {
                                format!(
                                    "• {} [{}] {} — {}",
                                    w.id,
                                    w.agent_name,
                                    w.title,
                                    w.result_summary.as_deref().unwrap_or("completed")
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("\n"),
                    ),
                    fields: completed_history
                        .iter()
                        .take(6)
                        .map(|w| (w.id.clone(), format!("[{}] {}", w.agent_name, w.title)))
                        .collect(),
                });
                let shown_count = completed_history.len().min(6);
                for (hidx, item) in completed_history.iter().take(shown_count).enumerate() {
                    let hz = 1.75 + (hidx as f64) * 0.56;
                    let is_top = hidx + 1 == shown_count;
                    primitives.push(RenderPrimitive::Box {
                        id: format!("pdone_{}_{}", proj.id, item.id),
                        node_id: node_key.clone(),
                        x: pcell.x + 7.8,
                        y: pcell.y + 5.7,
                        z: hz,
                        w: 3.4,
                        d: 2.55,
                        h: 0.46,
                        palette: IsoPalette::Green,
                        opacity: 0.96,
                        dashed: false,
                        struck: false,
                        face_label: if is_top {
                            Some(format!("✓{}", completed_history.len()))
                        } else {
                            None
                        },
                        anim: AnimHint::DropIn,
                        inspect: hist_inspect.clone(),
                    });
                }
                if listener_firing {
                    primitives.push(RenderPrimitive::Connector {
                        id: format!("conn_history_to_hook_{}", proj.id),
                        from: pcell.add(9.5, 6.95, 1.75 + (shown_count as f64) * 0.56),
                        to: pcell.add(7.92, -1.15, 1.15),
                        color: "#15803d".into(),
                        dashed: true,
                        animated: true,
                    });
                }
            }

            // Green Rolling Summary slab
            primitives.push(RenderPrimitive::Box {
                id: format!("psummary_{}", proj.id),
                node_id: node_key.clone(),
                x: pcell.x + 11.9,
                y: pcell.y + 2.0,
                z: 1.75,
                w: 2.5,
                d: 2.4,
                h: 0.72,
                palette: IsoPalette::Green,
                opacity: 1.0,
                dashed: false,
                struck: false,
                face_label: Some("sum".into()),
                anim: AnimHint::Static,
                inspect: Some(InspectInfo {
                    title: format!("Rolling Summary — {}", proj.name),
                    badge: "GLOBAL".into(),
                    accent: "#2b8a3e".into(),
                    subtitle: Some("Updated by coding agents & surfaced globally".into()),
                    body: Some(if proj.summary.is_empty() {
                        "(empty summary)".into()
                    } else {
                        proj.summary.clone()
                    }),
                    fields: vec![],
                }),
            });

            // Growing Purple/Pink KB book stack
            if let Some(krule) = kb_rule {
                let kpal = palette_for_part(krule.part, IsoPalette::Pink);
                let kb_inspect = Some(InspectInfo {
                    title: format!("Local Markdown KB — {}", proj.id),
                    badge: format!("{} docs", proj.kb_docs.len()),
                    accent: "#ae3ec9".into(),
                    subtitle: Some(format!("projects/{}/kb/*.md", proj.id)),
                    body: Some(proj.kb_docs.iter().map(|d| format!("• {d}.md")).collect::<Vec<_>>().join("\n")),
                    fields: vec![],
                });
                for (kidx, slug) in proj.kb_docs.iter().take(6).enumerate() {
                    let kz = 1.75 + (kidx as f64) * 0.62;
                    let is_top = kidx + 1 == proj.kb_docs.len().min(6);
                    primitives.push(RenderPrimitive::Box {
                        id: format!("pkb_{}_{}", proj.id, slug),
                        node_id: node_key.clone(),
                        x: pcell.x + 11.7,
                        y: pcell.y + 5.4,
                        z: kz,
                        w: 2.7,
                        d: 2.6,
                        h: 0.5,
                        palette: kpal,
                        opacity: 1.0,
                        dashed: false,
                        struck: false,
                        face_label: if is_top { Some("KB".into()) } else { None },
                        anim: AnimHint::DropIn,
                        inspect: kb_inspect.clone(),
                    });
                }
            }

            // Specialist Hook & Timer Agents render on their own dedicated side floor
            // (`agents:{project_id}`) emitted in Zone 5 via `emit_project_agents_floor`, keeping
            // the main Project Floor clean without hovering cubes.

            // -----------------------------------------------------------------
            // EXPANDED AI FACTORY TOOL DECK: All Registered Project Manager Tools!
            // Driven directly from `anvil_tools::ProjectManagerTool::CATALOG` (zero drift!).
            // Dormant tools sit as low muted grey slabs; called tools light up in their
            // group color; the active calling tool pops tall orange with a live wire from LLM!
            // -----------------------------------------------------------------
            let proj_tool_history: Vec<&crate::scene::ProjectToolCallViz> = self
                .project_tool_calls
                .iter()
                .filter(|t| t.project_id == proj.id)
                .collect();
            let called_distinct_count = ProjectManagerTool::CATALOG
                .iter()
                .filter(|def| proj_tool_history.iter().any(|t| t.tool_name == def.name))
                .count();
            primitives.push(RenderPrimitive::Box {
                id: format!("ptool_deck_{}", proj.id),
                node_id: node_key.clone(),
                x: pcell.x + 0.4,
                y: pcell.y + 10.6,
                z: 0.0,
                w: 15.2,
                d: 8.4,
                h: 0.48,
                palette: if proj_active_tool.is_some() {
                    IsoPalette::Orange
                } else {
                    IsoPalette::Dark
                },
                opacity: 0.9,
                dashed: false,
                struck: false,
                face_label: None,
                anim: AnimHint::Static,
                inspect: Some(InspectInfo {
                    title: format!("AI Factory Tool Deck — {}", proj.name),
                    badge: format!(
                        "{called_distinct_count}/{} USED",
                        ProjectManagerTool::CATALOG.len()
                    ),
                    accent: "#ea580c".into(),
                    subtitle: Some(
                        "Single-source-of-truth #[derive(AnvilToolCatalog)] registered on this Project Manager LLM"
                            .into(),
                    ),
                    body: Some(
                        "Row 1 (Purple): Outside Stack · Row 2 (Cyan): 2-Stage Inspect & Steward · Row 3 (Blue): StackLease & Dispatch · Row 4 (Green): Harness & Bus."
                            .into(),
                    ),
                    fields: vec![
                        (
                            "Registered Tools".into(),
                            ProjectManagerTool::CATALOG.len().to_string(),
                        ),
                        ("Total Tool Calls".into(), proj_tool_history.len().to_string()),
                        (
                            "Active Tool".into(),
                            proj_active_tool
                                .map(|t| t.tool_name.clone())
                                .unwrap_or_else(|| "idle".into()),
                        ),
                    ],
                }),
            });

            let latest_completed_tool_name = proj_latest_tool
                .filter(|t| t.status != "calling")
                .map(|t| t.tool_name.as_str());

            for def in ProjectManagerTool::CATALOG {
                let (tx, ty) = project_tool_slot_origin(pcell, def.row, def.col);
                let group_pal = palette_for_tool_group(def.group);
                let matching: Vec<&&crate::scene::ProjectToolCallViz> = proj_tool_history
                    .iter()
                    .filter(|t| t.tool_name == def.name)
                    .collect();
                let call_count = matching.len();
                let latest_for_tool = matching.last().copied().copied();
                let is_calling = latest_for_tool.is_some_and(|t| t.status == "calling");
                let is_failed = latest_for_tool.is_some_and(|t| t.status == "failed");
                let is_just_completed =
                    !is_calling && !is_failed && latest_completed_tool_name == Some(def.name);

                let (t_pal, t_h, t_opacity, t_dashed, t_anim, t_badge, t_accent) = if is_calling {
                    (
                        IsoPalette::Orange,
                        1.48,
                        1.0,
                        false,
                        AnimHint::PulseActive,
                        "AI CALLING…".to_string(),
                        "#ea580c",
                    )
                } else if is_failed {
                    (
                        IsoPalette::Red,
                        0.92,
                        1.0,
                        false,
                        AnimHint::Static,
                        format!("FAILED (×{call_count})"),
                        "#dc2626",
                    )
                } else if is_just_completed {
                    (
                        IsoPalette::Green,
                        0.98,
                        1.0,
                        false,
                        AnimHint::DropIn,
                        format!("LAST CALLED ✓ (×{call_count})"),
                        "#15803d",
                    )
                } else if call_count > 0 {
                    (
                        group_pal,
                        0.74,
                        0.93,
                        false,
                        AnimHint::Static,
                        format!("CALLED ×{call_count} ✓"),
                        group_pal.colors().stroke,
                    )
                } else {
                    (
                        IsoPalette::Grey,
                        0.42,
                        0.60,
                        true,
                        AnimHint::Static,
                        "READY".to_string(),
                        "#64748b",
                    )
                };

                let mut fields = vec![
                    ("Category".into(), def.group.display_name().into()),
                    ("Mutates Stack".into(), if def.mutates_stack { "yes" } else { "read-only" }.into()),
                    ("Times Called".into(), call_count.to_string()),
                ];
                if let Some(last) = latest_for_tool {
                    fields.push(("Latest Status".into(), last.status.clone()));
                    if !last.arguments_summary.trim().is_empty() {
                        fields.push(("Latest Args".into(), last.arguments_summary.clone()));
                    }
                    if let Some(ref res) = last.result_summary
                        && !res.trim().is_empty()
                    {
                        fields.push(("Latest Result".into(), res.clone()));
                    }
                }

                primitives.push(RenderPrimitive::Box {
                    id: format!("ptool_{}_{}", proj.id, def.name),
                    node_id: node_key.clone(),
                    x: tx,
                    y: ty,
                    z: 0.52,
                    w: 2.02,
                    d: 1.32,
                    h: t_h,
                    palette: t_pal,
                    opacity: t_opacity,
                    dashed: t_dashed,
                    struck: is_failed,
                    face_label: Some(def.label.into()),
                    anim: t_anim,
                    inspect: Some(InspectInfo {
                        title: format!("AI Tool: {}", def.name),
                        badge: t_badge,
                        accent: t_accent.into(),
                        subtitle: Some(format!(
                            "{} · chosen by `{}` LLM (observed via harness::Hook)",
                            def.group.display_name(),
                            proj.id
                        )),
                        body: Some(def.description.into()),
                        fields,
                    }),
                });

                if is_calling {
                    primitives.push(RenderPrimitive::Connector {
                        id: format!("conn_llm_to_tool_{}_{}", proj.id, def.name),
                        from: pcell.add(2.95, 6.1, 3.85),
                        to: IsoCoord::new(tx + 1.01, ty + 0.66, 0.52 + t_h),
                        color: "#ea580c".into(),
                        dashed: false,
                        animated: true,
                    });
                }
            }

            // -----------------------------------------------------------------
            // ZONE 2: MULTI-LANE 3-PARTY PROTOCOL BRIDGE (Scoped StackLeases + stack-contract.md)
            // Physically separates the Project Manager (Zone 1) from one or more isolated
            // Builder Bays (Zone 3) with per-harness downward Dispatch & upward Checkpoint conduits,
            // scoped Lease Pods, owned-path Contract Pods, and an explicit Disjoint Scope Barrier.
            // -----------------------------------------------------------------
            let builder_offline =
                proj.git_repo_state == "host_offline" || proj.builder_status == "host_offline";
            let builder_busy = !builder_offline
                && (proj.builder_status == "busy"
                    || builder_slots.iter().any(|s| s.status == "busy"));
            let builder_bound = proj.git_repo_state == "acquired" || builder_offline;
            let leader_host_label = self
                .daemon_topology
                .as_ref()
                .map(|t| t.node_label.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("local-leader");
            let active_is_inspect = proj_active_tool
                .and_then(|t| ProjectManagerTool::from_name(&t.tool_name))
                .is_some_and(|t| t.group() == ToolGroup::Inspect);
            let active_is_dispatch = proj_active_tool
                .and_then(|t| ProjectManagerTool::from_name(&t.tool_name))
                .is_some_and(|t| matches!(t.group(), ToolGroup::Lease | ToolGroup::Builder));

            let slot_count = builder_slots.len().max(1);
            let multi_bay = slot_count >= 2;
            let (first_bay_x, first_bay_w) = builder_bay_layout(pcell, slot_count, 0);
            let (last_bay_x, last_bay_w) = builder_bay_layout(pcell, slot_count, slot_count - 1);
            let bridge_x = first_bay_x.min(pcell.x + 0.8);
            let bridge_right = (last_bay_x + last_bay_w).max(pcell.x + 15.2);
            let bridge_w = (bridge_right - bridge_x).max(first_bay_w);

            let any_lease_state = |target: &str| -> bool {
                builder_slots
                    .iter()
                    .any(|s| s.lease_state.as_deref() == Some(target))
                    || proj.active_lease_state.as_deref() == Some(target)
            };
            let open_lease_count = builder_slots
                .iter()
                .filter(|s| {
                    matches!(
                        s.lease_state.as_deref(),
                        Some("active" | "negotiating" | "waiting_for_user")
                    )
                })
                .count();
            let has_any_lease = builder_slots.iter().any(|s| s.lease_state.is_some())
                || proj.active_lease_state.is_some();

            let bridge_pad_pal = if any_lease_state("negotiating") {
                IsoPalette::Orange
            } else if any_lease_state("waiting_for_user") {
                IsoPalette::Yellow
            } else if any_lease_state("active") {
                IsoPalette::Cyan
            } else if any_lease_state("settled") {
                IsoPalette::Green
            } else {
                IsoPalette::Grey
            };

            let bridge_badge = if open_lease_count >= 2 {
                format!("{open_lease_count}× LEASED")
            } else {
                proj.active_lease_state
                    .as_deref()
                    .or_else(|| {
                        builder_slots
                            .iter()
                            .find_map(|s| s.lease_state.as_deref())
                    })
                    .unwrap_or("OPEN")
                    .to_uppercase()
            };

            // Protocol Bridge Manifold Slab (umbrellas all builder bays cleanly)
            primitives.push(RenderPrimitive::Box {
                id: format!("pbridge_pad_{}", proj.id),
                node_id: node_key.clone(),
                x: bridge_x,
                y: pcell.y + 20.6,
                z: 0.0,
                w: bridge_w,
                d: 3.4,
                h: 0.45,
                palette: bridge_pad_pal,
                opacity: if has_any_lease { 0.94 } else { 0.68 },
                dashed: !has_any_lease,
                struck: false,
                face_label: None,
                anim: AnimHint::Static,
                inspect: Some(InspectInfo {
                    title: format!("3-Party Protocol Bridge — {}", proj.id),
                    badge: bridge_badge,
                    accent: bridge_pad_pal.colors().stroke.into(),
                    subtitle: Some(if multi_bay {
                        format!(
                            "Multi-builder lease manifold · {} isolated harness bays",
                            builder_slots.len()
                        )
                    } else {
                        "Sole handoff boundary between Project Manager and Builder Harness".into()
                    }),
                    body: Some(
                        "Pushes per-harness scoped StackLeases (`owned_paths` / `worktree_path`) + `stack-contract.md` down to each Builder Bay and returns `agent_settled` checkpoints and read-only Stage 1/2 inspection back up to the Project Manager."
                            .into(),
                    ),
                    fields: {
                        let mut f = vec![
                            ("Stack Revision".into(), format!("r{}", proj.stack_revision)),
                            ("Active Leases".into(), open_lease_count.to_string()),
                        ];
                        for slot in &builder_slots {
                            let scope = if slot.owned_paths.is_empty() {
                                slot.worktree_path
                                    .as_deref()
                                    .unwrap_or("workspace root")
                                    .to_string()
                            } else {
                                slot.owned_paths.join(", ")
                            };
                            f.push((
                                format!("{} channel", slot.harness),
                                format!(
                                    "{} · {}",
                                    contract_channel_label(&slot.harness),
                                    scope
                                ),
                            ));
                        }
                        f
                    },
                }),
            });

            // Per-bay Bridge Conduits, Lease Pods, and Scope/Contract Pods
            for (idx, slot) in builder_slots.iter().enumerate() {
                let (bay_x, bay_w) = builder_bay_layout(pcell, slot_count, idx);
                let slot_busy = !builder_offline && slot.status == "busy";
                let slot_accent = harness_accent_hex(&slot.harness);
                let slot_pal = harness_bay_palette(&slot.harness);
                let slot_lease_state = slot.lease_state.as_deref();

                // Tool Deck tap x clamped into Tool Deck span [pcell.x + 1.5 .. pcell.x + 14.5]
                let down_x = bay_x + if multi_bay { 2.3 } else { 2.4 };
                let up_x = bay_x + bay_w - if multi_bay { 2.1 } else { 2.2 };
                let deck_down_x = down_x.clamp(pcell.x + 1.6, pcell.x + 14.4);
                let deck_up_x = up_x.clamp(pcell.x + 1.6, pcell.x + 14.4);

                let down_color = if slot_busy || active_is_dispatch {
                    "#ea580c"
                } else if slot_lease_state == Some("active") {
                    slot_accent
                } else {
                    "#94a3b8"
                };
                primitives.push(RenderPrimitive::Connector {
                    id: if idx == 0 {
                        format!("conn_pm_to_bridge_{}", proj.id)
                    } else {
                        format!("conn_pm_to_bridge_{}_{}", proj.id, slot.harness)
                    },
                    from: IsoCoord::new(deck_down_x, pcell.y + 19.0, 0.72),
                    to: IsoCoord::new(down_x, pcell.y + 20.6, 0.72),
                    color: down_color.into(),
                    dashed: !active_is_dispatch && slot_lease_state.is_none(),
                    animated: active_is_dispatch || slot_busy,
                });
                primitives.push(RenderPrimitive::Connector {
                    id: if idx == 0 {
                        format!("conn_bridge_to_builder_{}", proj.id)
                    } else {
                        format!("conn_bridge_to_builder_{}_{}", proj.id, slot.harness)
                    },
                    from: IsoCoord::new(down_x, pcell.y + 24.0, 0.72),
                    to: IsoCoord::new(down_x, pcell.y + 25.6, 0.72),
                    color: if slot_busy {
                        "#ea580c".into()
                    } else if builder_bound {
                        slot_accent.into()
                    } else {
                        "#94a3b8".into()
                    },
                    dashed: !slot_busy,
                    animated: slot_busy,
                });

                let up_color = if active_is_inspect {
                    "#0891b2"
                } else if slot_lease_state == Some("settled") {
                    "#15803d"
                } else {
                    "#94a3b8"
                };
                primitives.push(RenderPrimitive::Connector {
                    id: if idx == 0 {
                        format!("conn_builder_to_bridge_{}", proj.id)
                    } else {
                        format!("conn_builder_to_bridge_{}_{}", proj.id, slot.harness)
                    },
                    from: IsoCoord::new(up_x, pcell.y + 25.6, 0.72),
                    to: IsoCoord::new(up_x, pcell.y + 24.0, 0.72),
                    color: up_color.into(),
                    dashed: true,
                    animated: active_is_inspect,
                });
                primitives.push(RenderPrimitive::Connector {
                    id: if idx == 0 {
                        format!("conn_bridge_to_pm_{}", proj.id)
                    } else {
                        format!("conn_bridge_to_pm_{}_{}", proj.id, slot.harness)
                    },
                    from: IsoCoord::new(up_x, pcell.y + 20.6, 0.72),
                    to: IsoCoord::new(deck_up_x, pcell.y + 19.0, 0.72),
                    color: up_color.into(),
                    dashed: true,
                    animated: active_is_inspect,
                });

                // Per-bay Lease Pod
                let (lease_pal, lease_badge, lease_face, pulse_lease, lease_dashed) =
                    match slot_lease_state {
                        Some("active") => {
                            let claimed_short = if slot.claimed_work_ids.is_empty() {
                                "L:active".to_string()
                            } else if slot.claimed_work_ids.len() == 1 {
                                format!("L:{}", slot.claimed_work_ids[0])
                            } else {
                                format!("L:{} items", slot.claimed_work_ids.len())
                            };
                            (IsoPalette::Cyan, "LEASE ACTIVE", claimed_short, false, false)
                        }
                        Some("negotiating") => (
                            IsoPalette::Orange,
                            "NEGOTIATING",
                            format!("neg #{}/2", slot.lease_round.max(1)),
                            true,
                            false,
                        ),
                        Some("waiting_for_user") => (
                            IsoPalette::Yellow,
                            "WAITING USER",
                            "wait user".to_string(),
                            true,
                            true,
                        ),
                        Some("settled") => (
                            IsoPalette::Green,
                            "LEASE SETTLED",
                            "settled".to_string(),
                            false,
                            false,
                        ),
                        Some("released") => (
                            IsoPalette::Grey,
                            "LEASE RELEASED",
                            "released".to_string(),
                            false,
                            true,
                        ),
                        _ => (
                            IsoPalette::Grey,
                            "NO LEASE",
                            "no lease".to_string(),
                            false,
                            true,
                        ),
                    };
                let claimed_list = if slot.claimed_work_ids.is_empty() {
                    "(none)".to_string()
                } else {
                    slot.claimed_work_ids.join(", ")
                };
                let owned_list = if slot.owned_paths.is_empty() {
                    "(entire workspace)".to_string()
                } else {
                    slot.owned_paths.join(", ")
                };
                let lease_pod_x = bay_x + if multi_bay { 0.45 } else { 0.8 };
                let lease_pod_w = if multi_bay { 3.85 } else { 5.4 };
                primitives.push(RenderPrimitive::Box {
                    id: if idx == 0 {
                        format!("pbuilder_lease_{}", proj.id)
                    } else {
                        format!("pbuilder_lease_{}_{}", proj.id, slot.harness)
                    },
                    node_id: node_key.clone(),
                    x: lease_pod_x,
                    y: pcell.y + 21.1,
                    z: 0.50,
                    w: lease_pod_w,
                    d: 2.35,
                    h: if slot_lease_state.is_some() { 0.98 } else { 0.55 },
                    palette: lease_pal,
                    opacity: if slot_lease_state.is_none() || slot_lease_state == Some("released") {
                        0.70
                    } else {
                        0.98
                    },
                    dashed: lease_dashed,
                    struck: false,
                    face_label: Some(lease_face),
                    anim: if pulse_lease {
                        AnimHint::PulseActive
                    } else if slot_lease_state.is_some() {
                        AnimHint::DropIn
                    } else {
                        AnimHint::Static
                    },
                    inspect: Some(InspectInfo {
                        title: format!("StackLease ({}) — {}", slot.harness, proj.id),
                        badge: lease_badge.into(),
                        accent: lease_pal.colors().stroke.into(),
                        subtitle: Some(format!(
                            "{} · stack_rev=r{}",
                            slot.lease_id.as_deref().unwrap_or("unclaimed"),
                            slot.stack_revision.max(proj.stack_revision)
                        )),
                        body: slot.lease_note.clone().or_else(|| {
                            Some("Scoped StackLease brokered by the Project Manager (`broker_lease`). Multiple harnesses may hold concurrent leases when their `owned_paths` or git worktrees are disjoint.".into())
                        }),
                        fields: vec![
                            ("Harness".into(), slot.harness.clone()),
                            ("Access".into(), slot.access.clone()),
                            ("Context Policy".into(), slot.context_policy.clone()),
                            (
                                "Composed Skills".into(),
                                if slot.skills.is_empty() {
                                    "(none)".into()
                                } else {
                                    slot.skills.join(", ")
                                },
                            ),
                            (
                                "Role".into(),
                                slot.role.clone().unwrap_or_else(|| "(general)".into()),
                            ),
                            ("Owned Paths".into(), owned_list.clone()),
                            (
                                "Worktree".into(),
                                slot.worktree_path
                                    .clone()
                                    .unwrap_or_else(|| "(project workspace)".into()),
                            ),
                            (
                                "Lease ID".into(),
                                slot.lease_id.clone().unwrap_or_else(|| "none".into()),
                            ),
                            (
                                "State".into(),
                                slot.lease_state.clone().unwrap_or_else(|| "none".into()),
                            ),
                            ("Claimed Items".into(), claimed_list),
                            (
                                "Negotiation Round".into(),
                                format!("{}/2", slot.lease_round),
                            ),
                        ],
                    }),
                });

                // Per-bay Scope / Contract Pod
                let contract_synced = slot_lease_state.is_some() || builder_bound;
                let scope_pod_x = bay_x + if multi_bay { 4.55 } else { 7.4 };
                let scope_pod_w = if multi_bay { 3.8 } else { 5.8 };
                let scope_face = short_scope_label(slot);
                primitives.push(RenderPrimitive::Box {
                    id: if idx == 0 {
                        format!("pbridge_contract_{}", proj.id)
                    } else {
                        format!("pbridge_contract_{}_{}", proj.id, slot.harness)
                    },
                    node_id: node_key.clone(),
                    x: scope_pod_x,
                    y: pcell.y + 21.1,
                    z: 0.50,
                    w: scope_pod_w,
                    d: 2.35,
                    h: if contract_synced { 0.88 } else { 0.52 },
                    palette: if contract_synced {
                        if multi_bay || !slot.owned_paths.is_empty() {
                            slot_pal
                        } else {
                            IsoPalette::Blue
                        }
                    } else {
                        IsoPalette::Grey
                    },
                    opacity: if contract_synced { 0.94 } else { 0.65 },
                    dashed: !contract_synced,
                    struck: false,
                    face_label: Some(scope_face),
                    anim: AnimHint::Static,
                    inspect: Some(InspectInfo {
                        title: format!("stack-contract.md ({}) — {}", slot.harness, proj.id),
                        badge: format!("REV r{}", slot.stack_revision.max(proj.stack_revision)),
                        accent: slot_accent.into(),
                        subtitle: Some(format!(
                            "Injected via {} (KV-cache safe)",
                            contract_channel_label(&slot.harness)
                        )),
                        body: Some(
                            "Gives this Builder Bay its own scoped contract (`YOUR OWNED PATHS`, `PEER ACTIVE BUILDERS — DO NOT OVERWRITE`, `YOUR ACTIVE BROKERED WORK`, and shared KB summary)."
                                .into(),
                        ),
                        fields: vec![
                            ("Harness".into(), slot.harness.clone()),
                            ("Access".into(), slot.access.clone()),
                            ("Context Policy".into(), slot.context_policy.clone()),
                            (
                                "Applied Contexts".into(),
                                self.format_applied_contexts_field(
                                    Some(&proj.id),
                                    &[],
                                    CompositionRole::Builder,
                                    Some(&slot.harness),
                                ),
                            ),
                            (
                                "Composed Skills".into(),
                                if slot.skills.is_empty() {
                                    "(none)".into()
                                } else {
                                    slot.skills.join(", ")
                                },
                            ),
                            ("Owned Paths".into(), owned_list),
                            ("Queued Context".into(), format!("{} item(s)", proj.queued.len())),
                        ],
                    }),
                });

                // Scope Isolation Seam Barrier between adjacent bays when 2+ builders exist
                if multi_bay && idx + 1 < slot_count {
                    let next_slot = &builder_slots[idx + 1];
                    let both_scoped = slot.access == "read_only"
                        || next_slot.access == "read_only"
                        || (!slot.owned_paths.is_empty() && !next_slot.owned_paths.is_empty())
                        || (slot.worktree_path.is_some()
                            && next_slot.worktree_path.is_some()
                            && slot.worktree_path != next_slot.worktree_path);
                    let both_open = matches!(
                        slot.lease_state.as_deref(),
                        Some("active" | "negotiating" | "waiting_for_user")
                    ) && matches!(
                        next_slot.lease_state.as_deref(),
                        Some("active" | "negotiating" | "waiting_for_user")
                    );
                    let seam_x = bay_x + bay_w + 0.25;
                    let seam_pal = if both_scoped && both_open {
                        IsoPalette::Green
                    } else if both_scoped {
                        IsoPalette::Cyan
                    } else {
                        IsoPalette::Dark
                    };
                    primitives.push(RenderPrimitive::Box {
                        id: format!(
                            "pbuilder_seam_{}_{}_{}",
                            proj.id, slot.harness, next_slot.harness
                        ),
                        node_id: node_key.clone(),
                        x: seam_x,
                        y: pcell.y + 21.1,
                        z: 0.50,
                        w: 1.1,
                        d: 2.35,
                        h: 0.88,
                        palette: seam_pal,
                        opacity: 0.96,
                        dashed: !both_scoped,
                        struck: false,
                        face_label: Some(if both_scoped {
                            "LOCK".into()
                        } else {
                            "SEP".into()
                        }),
                        anim: if both_scoped && both_open {
                            AnimHint::PulseActive
                        } else {
                            AnimHint::Static
                        },
                        inspect: Some(InspectInfo {
                            title: format!(
                                "Scope Isolation Barrier ({} ∥ {})",
                                slot.harness, next_slot.harness
                            ),
                            badge: if both_scoped {
                                "DISJOINT ✓".into()
                            } else {
                                "ISOLATED BAYS".into()
                            },
                            accent: if both_scoped { "#15803d" } else { "#0e7490" }.into(),
                            subtitle: Some(
                                "Deterministic lease guard prevents sibling builders from editing overlapping paths"
                                    .into(),
                            ),
                            body: Some(
                                "Both builders receive each other's owned paths in their `stack-contract.md` under `PEER ACTIVE BUILDERS (DO NOT OVERWRITE THEIR FILES!)`."
                                    .into(),
                            ),
                            fields: vec![
                                (
                                    format!("{} scope", slot.harness),
                                    if slot.owned_paths.is_empty() {
                                        slot.worktree_path
                                            .clone()
                                            .unwrap_or_else(|| "(unscoped)".into())
                                    } else {
                                        slot.owned_paths.join(", ")
                                    },
                                ),
                                (
                                    format!("{} scope", next_slot.harness),
                                    if next_slot.owned_paths.is_empty() {
                                        next_slot
                                            .worktree_path
                                            .clone()
                                            .unwrap_or_else(|| "(unscoped)".into())
                                    } else {
                                        next_slot.owned_paths.join(", ")
                                    },
                                ),
                            ],
                        }),
                    });
                }
            }

            // -----------------------------------------------------------------
            // ZONE 3: SCULPTED 3D ARCHITECTURAL BUILDER BAYS (`codex`, `claude`, `agy`, `pi`)
            // Each harness gets its own heavy dark machined chassis deck, illuminated status bezel,
            // 3-tier Harness Reactor Tower (pedestal + core + signature-colored crown + floating
            // claimed ticket), Role/Scope terminal, Git Workspace dock, and clean compact ModelTag.
            // -----------------------------------------------------------------
            let any_remote_bay = builder_slots
                .iter()
                .any(|s| is_remote_worker_id(&s.worker_id, self.daemon_topology.as_ref()));
            if any_remote_bay {
                let primary_remote_slot = builder_slots
                    .iter()
                    .find(|s| is_remote_worker_id(&s.worker_id, self.daemon_topology.as_ref()))
                    .unwrap_or(&builder_slots[0]);
                let remote_worker_display = resolve_display_worker_label(
                    &primary_remote_slot.worker_id,
                    self.daemon_topology.as_ref(),
                );
                let remote_accent = if builder_offline { "#dc2626" } else { "#0d9488" };
                let remote_pal = if builder_offline {
                    IsoPalette::Red
                } else {
                    IsoPalette::Cyan
                };
                let remote_center_x = bridge_x + bridge_w * 0.5;

                // Mesh Relay bar across the y+24.3 seam separating Leader Bridge from Remote Worker
                primitives.push(RenderPrimitive::Box {
                    id: format!("pbuilder_mesh_relay_{}", proj.id),
                    node_id: node_key.clone(),
                    x: bridge_x + 0.6,
                    y: pcell.y + 24.3,
                    z: 0.12,
                    w: (bridge_w - 1.2).max(6.0),
                    d: 0.9,
                    h: 0.56,
                    palette: if builder_offline {
                        IsoPalette::Red
                    } else {
                        IsoPalette::Dark
                    },
                    opacity: 0.95,
                    dashed: builder_offline,
                    struck: builder_offline,
                    face_label: Some(if builder_offline {
                        "OFFLINE".into()
                    } else {
                        "MESH RPC".into()
                    }),
                    anim: if builder_busy || active_is_dispatch || active_is_inspect {
                        AnimHint::PulseActive
                    } else {
                        AnimHint::Static
                    },
                    inspect: Some(InspectInfo {
                        title: format!("Remote Worker Mesh Link — {}", proj.id),
                        badge: if builder_offline {
                            "HOST OFFLINE".into()
                        } else {
                            "MESH ONLINE".into()
                        },
                        accent: remote_accent.into(),
                        subtitle: Some(format!(
                            "Leader ({leader_host_label}) ⇄ Remote Worker ({remote_worker_display})"
                        )),
                        body: Some(if builder_offline {
                            "Remote worker host is offline. Leader keeps chat, Outside Stack, KB, and other projects running while pausing dispatches to this remote builder until the host reconnects.".into()
                        } else {
                            "Execution boundary between Leader coordination (Outside Stack, KB, PM AI, StackLease) and the Remote Machine Worker running the coding harness & local git checkout.".into()
                        }),
                        fields: vec![
                            ("Leader Host".into(), leader_host_label.into()),
                            (
                                "Remote Worker".into(),
                                format!("{remote_worker_display} ({})", primary_remote_slot.worker_id),
                            ),
                            (
                                "Host Status".into(),
                                if builder_offline {
                                    "HOST OFFLINE (builder paused)".into()
                                } else {
                                    "ONLINE".into()
                                },
                            ),
                            (
                                "Leader Owns".into(),
                                "Outside Stack, KB, PM AI, StackLease, Outbound Bus".into(),
                            ),
                            (
                                "Remote Worker Owns".into(),
                                format!(
                                    "{} subprocess, local git ws, Stage 2 diff/consult, JSONL stream",
                                    primary_remote_slot.harness
                                ),
                            ),
                        ],
                    }),
                });

                // Distinct Remote Machine perimeter slab enveloping Zone 3
                primitives.push(RenderPrimitive::Box {
                    id: format!("pbuilder_remote_frame_{}", proj.id),
                    node_id: node_key.clone(),
                    x: bridge_x - 0.5,
                    y: pcell.y + 25.2,
                    z: 0.0,
                    w: bridge_w + 1.0,
                    d: 5.7,
                    h: 0.2,
                    palette: remote_pal,
                    opacity: if builder_offline { 0.45 } else { 0.34 },
                    dashed: true,
                    struck: false,
                    face_label: None,
                    anim: AnimHint::Static,
                    inspect: None,
                });

                primitives.push(RenderPrimitive::FloorCaption {
                    id: format!("pbuilder_remote_caption_{}", proj.id),
                    node_id: node_key.clone(),
                    at: IsoCoord::new(bridge_x, pcell.y + 32.5, 0.0),
                    title: format!(
                        "REMOTE MACHINE · {}",
                        remote_worker_display.to_ascii_uppercase()
                    ),
                    metric: Some(if builder_offline {
                        "HOST OFFLINE · PAUSED".into()
                    } else {
                        format!("mesh · {} · online", primary_remote_slot.harness)
                    }),
                    color: remote_accent.into(),
                });

                let remote_flow = if builder_offline {
                    "idle"
                } else if builder_busy || active_is_dispatch {
                    "outbound"
                } else if active_is_inspect || any_lease_state("settled") {
                    "inbound"
                } else {
                    "idle"
                };
                primitives.push(RenderPrimitive::ExternalCable {
                    id: format!("pbuilder_remote_cable_{}", proj.id),
                    node_id: node_key.clone(),
                    from: IsoCoord::new(remote_center_x, pcell.y + 42.0, 0.42),
                    elbow_outer: IsoCoord::new(remote_center_x, pcell.y + 34.8, 0.42),
                    elbow_inner: IsoCoord::new(remote_center_x, pcell.y + 32.8, 0.42),
                    to: IsoCoord::new(remote_center_x, pcell.y + 30.9, 0.42),
                    label: format!("WORKER · {}", remote_worker_display.to_ascii_uppercase()),
                    detail: Some(if builder_offline {
                        "host_offline · paused".into()
                    } else {
                        format!("remote · {}", primary_remote_slot.harness)
                    }),
                    color: remote_accent.into(),
                    flow: remote_flow.into(),
                    active: !builder_offline && remote_flow != "idle",
                    inspect: Some(InspectInfo {
                        title: format!("Remote Machine Worker · {remote_worker_display}"),
                        badge: if builder_offline {
                            "OFFLINE".into()
                        } else {
                            "CONNECTED".into()
                        },
                        accent: remote_accent.into(),
                        subtitle: Some(format!(
                            "{remote_worker_display}:{}",
                            proj.workspace_path.as_deref().unwrap_or("(unbound)")
                        )),
                        body: Some(
                            "Off-host worker daemon executing the project's coding builder harness directly against its local filesystem/git repo and streaming canonical events back to the Leader.".into(),
                        ),
                        fields: vec![
                            ("Worker ID".into(), primary_remote_slot.worker_id.clone()),
                            ("Harness".into(), primary_remote_slot.harness.clone()),
                            ("Model".into(), primary_remote_slot.model.clone()),
                            (
                                "Flow".into(),
                                match remote_flow {
                                    "outbound" => "LEADER → REMOTE DISPATCH".into(),
                                    "inbound" => "REMOTE → LEADER TELEMETRY".into(),
                                    _ => if builder_offline {
                                        "DISCONNECTED".into()
                                    } else {
                                        "IDLE".into()
                                    },
                                },
                            ),
                        ],
                    }),
                });
            }

            // Render each sculpted Builder Bay side-by-side
            for (idx, slot) in builder_slots.iter().enumerate() {
                let (bay_x, bay_w) = builder_bay_layout(pcell, slot_count, idx);
                let slot_offline = builder_offline || slot.status == "host_offline";
                let slot_err = !slot_offline && slot.status == "error";
                let slot_busy = !slot_offline && slot.status == "busy";
                let slot_settled =
                    !slot_busy && slot.lease_state.as_deref() == Some("settled");
                let sig_pal = harness_bay_palette(&slot.harness);
                let sig_accent = harness_accent_hex(&slot.harness);
                let slot_worker_display = resolve_display_worker_label(
                    &slot.worker_id,
                    self.daemon_topology.as_ref(),
                );

                // A. Heavy Dark Machined Chassis Deck
                let deck_pal = if slot_err || slot_offline {
                    IsoPalette::Red
                } else if builder_bound || slot_busy {
                    IsoPalette::Dark
                } else {
                    IsoPalette::Grey
                };
                let slot_is_ro = slot.access == "read_only";
                let bay_badge = if slot_offline {
                    "OFFLINE".to_string()
                } else if proj.builder_paused {
                    "PAUSED".to_string()
                } else if slot_is_ro {
                    format!("RO · {}", slot.status.to_uppercase())
                } else {
                    slot.status.to_uppercase()
                };
                let role_label = slot
                    .role
                    .as_deref()
                    .map(str::trim)
                    .filter(|r| !r.is_empty())
                    .map(|r| r.to_ascii_uppercase());
                let owned_summary = if slot.owned_paths.is_empty() {
                    "(entire workspace)".to_string()
                } else {
                    slot.owned_paths.join(", ")
                };

                let bay_pad_id = if idx == 0 {
                    format!("pbuilder_pad_{}", proj.id)
                } else {
                    format!("pbuilder_bay_{}_{}_pad", proj.id, slot.harness)
                };
                let bay_inspect = InspectInfo {
                    title: format!(
                        "Builder Bay · {}{}{} — {}",
                        slot.harness.to_ascii_uppercase(),
                        if slot_is_ro { " [RO]" } else { "" },
                        role_label
                            .as_deref()
                            .map(|r| format!(" [{r}]"))
                            .unwrap_or_default(),
                        proj.id
                    ),
                    badge: bay_badge,
                    accent: if slot_err || slot_offline {
                        "#dc2626".into()
                    } else if slot_busy {
                        "#ea580c".into()
                    } else {
                        sig_accent.into()
                    },
                    subtitle: Some(format!(
                        "{} · {} @ {}",
                        slot.harness, slot.model, slot_worker_display
                    )),
                    body: Some(if !slot.rolling_summary.trim().is_empty() {
                        slot.rolling_summary.clone()
                    } else if builder_bound {
                        "Isolated managed coding harness bay; every emitted JSONL record is captured verbatim.".into()
                    } else {
                        "Waiting for git_repo property to be bound before launching coding builder.".into()
                    }),
                    fields: vec![
                        ("Harness".into(), slot.harness.clone()),
                        ("Model".into(), slot.model.clone()),
                        ("Access".into(), slot.access.clone()),
                        ("Context Policy".into(), slot.context_policy.clone()),
                        (
                            "Applied Contexts".into(),
                            self.format_applied_contexts_field(
                                Some(&proj.id),
                                &[],
                                CompositionRole::Builder,
                                Some(&slot.harness),
                            ),
                        ),
                        (
                            "Composed Skills".into(),
                            if slot.skills.is_empty() {
                                "(none)".into()
                            } else {
                                slot.skills.join(", ")
                            },
                        ),
                        (
                            "Role".into(),
                            role_label.clone().unwrap_or_else(|| "(general)".into()),
                        ),
                        ("Owned Paths".into(), owned_summary.clone()),
                        ("Host".into(), slot_worker_display.clone()),
                        (
                            "Workspace".into(),
                            slot.worktree_path
                                .clone()
                                .or_else(|| proj.workspace_path.clone())
                                .unwrap_or_else(|| "(unbound)".into()),
                        ),
                        (
                            "Active Tool".into(),
                            slot.active_tool
                                .clone()
                                .unwrap_or_else(|| "none".into()),
                        ),
                        (
                            "Claimed Items".into(),
                            if slot.claimed_work_ids.is_empty() {
                                "(none)".into()
                            } else {
                                slot.claimed_work_ids.join(", ")
                            },
                        ),
                    ],
                };
                primitives.push(RenderPrimitive::Box {
                    id: bay_pad_id.clone(),
                    node_id: node_key.clone(),
                    x: bay_x,
                    y: pcell.y + 25.6,
                    z: 0.0,
                    w: bay_w,
                    d: 4.95,
                    h: 0.48,
                    palette: deck_pal,
                    opacity: if builder_bound || slot_busy { 0.96 } else { 0.72 },
                    dashed: !builder_bound && !slot_busy,
                    struck: false,
                    face_label: None,
                    anim: AnimHint::Static,
                    inspect: Some(bay_inspect.clone()),
                });

                // B. Front Illuminated Status Bezel Strip along south lip
                let bezel_pal = if slot_err || slot_offline {
                    IsoPalette::Red
                } else if slot_busy {
                    IsoPalette::Orange
                } else if slot_is_ro {
                    IsoPalette::Cyan
                } else if slot_settled {
                    IsoPalette::Green
                } else if proj.builder_paused {
                    IsoPalette::Yellow
                } else if builder_bound {
                    sig_pal
                } else {
                    IsoPalette::Grey
                };
                primitives.push(RenderPrimitive::Box {
                    id: format!("pbuilder_bezel_{}_{}", proj.id, slot.harness),
                    node_id: node_key.clone(),
                    x: bay_x + 0.2,
                    y: pcell.y + 30.05,
                    z: 0.06,
                    w: (bay_w - 0.4).max(2.0),
                    d: 0.46,
                    h: 0.62,
                    palette: bezel_pal,
                    opacity: if builder_bound || slot_busy { 0.98 } else { 0.55 },
                    dashed: slot_offline || slot_is_ro,
                    struck: false,
                    face_label: None,
                    anim: if slot_busy {
                        AnimHint::PulseActive
                    } else {
                        AnimHint::Static
                    },
                    inspect: None,
                });

                // C. 3-Tier Sculpted Harness Reactor Tower (Pedestal Collar + Core Cube + Signature Crown)
                primitives.push(RenderPrimitive::Box {
                    id: if idx == 0 {
                        format!("pbuilder_base_{}", proj.id)
                    } else {
                        format!("pbuilder_bay_{}_{}_base", proj.id, slot.harness)
                    },
                    node_id: node_key.clone(),
                    x: bay_x + 0.65,
                    y: pcell.y + 26.0,
                    z: 0.50,
                    w: 3.2,
                    d: 3.0,
                    h: 0.56,
                    palette: IsoPalette::Grey,
                    opacity: 0.96,
                    dashed: false,
                    struck: false,
                    face_label: None,
                    anim: AnimHint::Static,
                    inspect: None,
                });
                let core_face = if slot_offline {
                    "OFFLINE".to_string()
                } else {
                    slot.active_tool
                        .as_deref()
                        .map(|t| shorten_wt_label(t, 10))
                        .unwrap_or_else(|| slot.harness.clone())
                };
                let core_pal = if slot_err || slot_offline {
                    IsoPalette::Red
                } else if slot_busy {
                    IsoPalette::Orange
                } else if builder_bound {
                    sig_pal
                } else {
                    IsoPalette::Grey
                };
                primitives.push(RenderPrimitive::Box {
                    id: if idx == 0 {
                        format!("pbuilder_cube_{}", proj.id)
                    } else {
                        format!("pbuilder_bay_{}_{}_core", proj.id, slot.harness)
                    },
                    node_id: node_key.clone(),
                    x: bay_x + 0.95,
                    y: pcell.y + 26.3,
                    z: 1.08,
                    w: 2.6,
                    d: 2.4,
                    h: 1.52,
                    palette: core_pal,
                    opacity: if slot_offline {
                        0.78
                    } else if builder_bound || slot_busy {
                        1.0
                    } else {
                        0.72
                    },
                    dashed: !builder_bound || slot_offline,
                    struck: slot_err || slot_offline,
                    face_label: Some(core_face),
                    anim: if slot_busy {
                        AnimHint::PulseActive
                    } else {
                        AnimHint::Static
                    },
                    inspect: None,
                });

                // Tier 3: Signature-Colored Harness Crown Cap (preserves Blue=Codex / Purple=Claude even while core pulses orange!)
                primitives.push(RenderPrimitive::Box {
                    id: format!("pbuilder_crest_{}_{}", proj.id, slot.harness),
                    node_id: node_key.clone(),
                    x: bay_x + 1.3,
                    y: pcell.y + 26.65,
                    z: 2.62,
                    w: 1.9,
                    d: 1.7,
                    h: 0.44,
                    palette: if slot_offline || slot_err {
                        IsoPalette::Red
                    } else {
                        sig_pal
                    },
                    opacity: if builder_bound || slot_busy { 0.98 } else { 0.65 },
                    dashed: false,
                    struck: false,
                    face_label: Some(slot.harness.clone()),
                    anim: AnimHint::Static,
                    inspect: None,
                });

                // Floating Claimed Work Ticket Cube directly atop the Bay Reactor when actively leased
                if !slot.claimed_work_ids.is_empty()
                    && (slot_busy || slot.lease_state.as_deref() == Some("active"))
                {
                    let ticket_label = if slot.claimed_work_ids.len() == 1 {
                        slot.claimed_work_ids[0].clone()
                    } else {
                        format!("{}+{}", slot.claimed_work_ids[0], slot.claimed_work_ids.len() - 1)
                    };
                    primitives.push(RenderPrimitive::Box {
                        id: format!("pbuilder_ticket_{}_{}", proj.id, slot.harness),
                        node_id: node_key.clone(),
                        x: bay_x + 1.55,
                        y: pcell.y + 26.85,
                        z: 3.16,
                        w: 1.4,
                        d: 1.3,
                        h: 0.85,
                        palette: if slot_busy {
                            IsoPalette::Orange
                        } else {
                            IsoPalette::Cyan
                        },
                        opacity: 1.0,
                        dashed: false,
                        struck: false,
                        face_label: Some(ticket_label),
                        anim: if slot_busy {
                            AnimHint::PulseActive
                        } else {
                            AnimHint::DropIn
                        },
                        inspect: None,
                    });
                }

                // D1. Role & Owned-Paths Scope Module beside the Reactor
                let (scope_x, scope_y, scope_w, scope_d) = if multi_bay {
                    (bay_x + 4.35, pcell.y + 26.0, 3.9, 1.7)
                } else {
                    (bay_x + 4.7, pcell.y + 26.15, 4.1, 2.65)
                };
                let role_face = role_label
                    .clone()
                    .unwrap_or_else(|| short_scope_label(slot));
                let has_explicit_scope = role_label.is_some() || !slot.owned_paths.is_empty();
                primitives.push(RenderPrimitive::Box {
                    id: format!("pbuilder_scope_{}_{}", proj.id, slot.harness),
                    node_id: node_key.clone(),
                    x: scope_x,
                    y: scope_y,
                    z: 0.50,
                    w: scope_w,
                    d: scope_d,
                    h: if has_explicit_scope { 0.96 } else { 0.62 },
                    palette: if has_explicit_scope {
                        sig_pal
                    } else {
                        IsoPalette::Grey
                    },
                    opacity: if has_explicit_scope { 0.96 } else { 0.72 },
                    dashed: !has_explicit_scope,
                    struck: false,
                    face_label: Some(shorten_wt_label(&role_face, 12)),
                    anim: AnimHint::Static,
                    inspect: Some(InspectInfo {
                        title: format!("Builder Role & Scope — {}", slot.harness),
                        badge: role_label
                            .clone()
                            .unwrap_or_else(|| "GENERAL".into()),
                        accent: sig_accent.into(),
                        subtitle: Some(owned_summary.clone()),
                        body: Some(
                            "Explicit file-scope ownership enforced by `broker_lease` so concurrent builders never clobber sibling edits."
                                .into(),
                        ),
                        fields: vec![
                            ("Harness".into(), slot.harness.clone()),
                            ("Access".into(), slot.access.clone()),
                            ("Context Policy".into(), slot.context_policy.clone()),
                            (
                                "Composed Skills".into(),
                                if slot.skills.is_empty() {
                                    "(none)".into()
                                } else {
                                    slot.skills.join(", ")
                                },
                            ),
                            ("Owned Paths".into(), owned_summary),
                            (
                                "Worktree".into(),
                                slot.worktree_path
                                    .clone()
                                    .unwrap_or_else(|| "(shared repo, disjoint paths)".into()),
                            ),
                        ],
                    }),
                });

                // D1b. Composed Skills Cartridge stacked cleanly atop Scope Module when explicit skills are mounted
                if !slot.skills.is_empty() {
                    let skill_z = if has_explicit_scope { 1.48 } else { 1.14 };
                    primitives.push(RenderPrimitive::Box {
                        id: format!("pbuilder_skills_{}_{}", proj.id, slot.harness),
                        node_id: node_key.clone(),
                        x: scope_x + 0.35,
                        y: scope_y + 0.22,
                        z: skill_z,
                        w: (scope_w - 0.7).max(1.8),
                        d: (scope_d - 0.44).max(1.0),
                        h: 0.44,
                        palette: IsoPalette::Cyan,
                        opacity: 0.98,
                        dashed: false,
                        struck: false,
                        face_label: Some(format!("{}sk", slot.skills.len())),
                        anim: AnimHint::DropIn,
                        inspect: Some(InspectInfo {
                            title: format!("Composed Skills — {}", slot.harness),
                            badge: format!("{} SKILL(S)", slot.skills.len()),
                            accent: "#0e7490".into(),
                            subtitle: Some(format!("Context policy: {}", slot.context_policy)),
                            body: Some(slot.skills.iter().map(|s| format!("• {s}")).collect::<Vec<_>>().join("\n")),
                            fields: vec![
                                ("Harness".into(), slot.harness.clone()),
                                ("Access".into(), slot.access.clone()),
                                ("Context Policy".into(), slot.context_policy.clone()),
                            ],
                        }),
                    });
                }

                // D2. Git Workspace / Worktree Dock Module
                let (ws_x, ws_y, ws_w, ws_d) = if multi_bay {
                    (bay_x + 4.35, pcell.y + 28.0, 3.9, 1.65)
                } else {
                    (bay_x + 9.4, pcell.y + 26.15, 4.2, 2.65)
                };
                let ws_face = if !builder_bound {
                    "unbound".to_string()
                } else if let Some(ref wt_path) = slot.worktree_path {
                    let leaf = wt_path
                        .trim_end_matches(['/', '\\'])
                        .rsplit(['/', '\\'])
                        .next()
                        .unwrap_or("worktree");
                    shorten_wt_label(leaf, 11)
                } else {
                    "git ws".to_string()
                };
                primitives.push(RenderPrimitive::Box {
                    id: if idx == 0 {
                        format!("pbuilder_ws_{}", proj.id)
                    } else {
                        format!("pbuilder_ws_{}_{}", proj.id, slot.harness)
                    },
                    node_id: node_key.clone(),
                    x: ws_x,
                    y: ws_y,
                    z: 0.50,
                    w: ws_w,
                    d: ws_d,
                    h: if builder_bound { 0.88 } else { 0.52 },
                    palette: if builder_bound {
                        IsoPalette::Green
                    } else {
                        IsoPalette::Grey
                    },
                    opacity: if builder_bound { 0.94 } else { 0.65 },
                    dashed: !builder_bound,
                    struck: false,
                    face_label: Some(ws_face),
                    anim: AnimHint::Static,
                    inspect: Some(InspectInfo {
                        title: format!("Builder Git Workspace ({}) — {}", slot.harness, proj.id),
                        badge: if builder_bound { "BOUND" } else { "UNBOUND" }.into(),
                        accent: if builder_bound { "#15803d" } else { "#64748b" }.into(),
                        subtitle: Some(
                            slot.worktree_path
                                .as_deref()
                                .or(proj.workspace_path.as_deref())
                                .map(|p| format!("{slot_worker_display}:{p}"))
                                .unwrap_or_else(|| "No workspace bound yet".into()),
                        ),
                        body: Some(
                            "Inspected read-only by Stage 2 tools (`inspect_workspace_diff`, `consult_side_thread`) without disturbing the active builder."
                                .into(),
                        ),
                        fields: {
                            let mut ws_fields = vec![(
                                "Verified Git".into(),
                                if proj.verified_git { "yes" } else { "no" }.into(),
                            )];
                            let wts = effective_worktrees(proj);
                            if !wts.is_empty() {
                                ws_fields.push(("Worktrees".into(), wts.len().to_string()));
                                if let Some(active_wt) = wts.iter().find(|w| w.is_active_workspace)
                                    && let Some(ref br) = active_wt.branch
                                {
                                    ws_fields.push(("Active Branch".into(), br.clone()));
                                }
                            }
                            ws_fields
                        },
                    }),
                });

                // E. Clean, Compact, Non-Overlapping ModelTag Pill per Builder Bay
                let short_model = slot
                    .model
                    .rsplit('/')
                    .next()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&slot.model);
                let builder_tag_status = if slot_offline || slot_err {
                    "failed"
                } else if slot_busy {
                    "calling"
                } else if builder_bound {
                    "completed"
                } else {
                    "idle"
                };
                let role_prefix = role_label
                    .as_deref()
                    .map(|r| format!("[{r}] "))
                    .unwrap_or_default();
                let builder_tag_detail = if slot_offline {
                    Some(format!("{role_prefix}OFFLINE @ {slot_worker_display}"))
                } else if !builder_bound {
                    Some(format!("{role_prefix}unbound · cluster"))
                } else if proj.builder_paused {
                    Some(format!("{role_prefix}paused @ {slot_worker_display}"))
                } else if let Some(ref tool) = slot.active_tool {
                    Some(format!(
                        "{role_prefix}{}… @ {slot_worker_display}",
                        shorten_wt_label(tool, 12)
                    ))
                } else {
                    Some(format!(
                        "{role_prefix}{} @ {slot_worker_display}",
                        slot.status
                    ))
                };
                let tag_anchor = if multi_bay {
                    IsoCoord::new(bay_x + bay_w * 0.5, pcell.y + 26.1, 4.15)
                } else {
                    pcell.add(10.8, 27.6, 2.85)
                };
                let builder_tag_id = if idx == 0 {
                    format!("pbuilder_model_tag_{}", proj.id)
                } else {
                    format!("pbuilder_model_tag_{}_{}", proj.id, slot.harness)
                };
                primitives.push(RenderPrimitive::ModelTag {
                    id: builder_tag_id.clone(),
                    node_id: node_key.clone(),
                    at: tag_anchor,
                    model_label: format!("{} · {}", slot.harness, short_model),
                    status: builder_tag_status.to_string(),
                    detail: builder_tag_detail,
                    inspect: Some(bay_inspect),
                });
                let default_h_model = default_model_for_harness(&slot.harness);
                building_models.push(BuildingModelTarget {
                    id: if idx == 0 {
                        format!("builder:{}", proj.id)
                    } else {
                        format!("builder:{}:{}", proj.id, slot.harness)
                    },
                    kind: "builder".into(),
                    label: format!(
                        "Builder Bay · {} — {}",
                        slot.harness.to_ascii_uppercase(),
                        proj.name
                    ),
                    target_id: proj.id.clone(),
                    harness: Some(slot.harness.clone()),
                    current_model: slot.model.clone(),
                    default_model: Some(default_h_model.clone()),
                    is_override: slot.model != default_h_model,
                    linked_prim_ids: vec![bay_pad_id, builder_tag_id],
                });
            }

            // Read-only External Threads badge on the Builder Station when external sessions exist
            if !proj.external_threads.is_empty() {
                primitives.push(RenderPrimitive::Box {
                    id: format!("pbuilder_ext_{}", proj.id),
                    node_id: node_key.clone(),
                    x: bridge_right - 2.9,
                    y: pcell.y + 26.2,
                    z: 1.55,
                    w: 2.7,
                    d: 2.1,
                    h: 0.82,
                    palette: IsoPalette::Purple,
                    opacity: 0.88,
                    dashed: true,
                    struck: false,
                    face_label: Some(format!("{} ext", proj.external_threads.len())),
                    anim: AnimHint::Static,
                    inspect: Some(InspectInfo {
                        title: format!("Read-Only External Sessions ({})", proj.id),
                        badge: format!("{} DISCOVERED", proj.external_threads.len()),
                        accent: "#7e22ce".into(),
                        subtitle: Some("Observed read-only for context; never hijacked by Anvil".into()),
                        body: Some(proj.external_threads.join("\n")),
                        fields: vec![],
                    }),
                });
            }

            // JIT Multi-Node Replication badge on the Project Builder Station when replicated across peers
            let latest_proj_rep = self
                .recent_replications
                .iter()
                .rev()
                .find(|r| r.project_id == proj.id);
            if proj.replicas.len() > 1 || latest_proj_rep.is_some() {
                let replica_labels: Vec<String> = proj
                    .replicas
                    .iter()
                    .map(|r| resolve_display_worker_label(r, self.daemon_topology.as_ref()))
                    .collect();
                let sync_fresh = latest_proj_rep
                    .is_some_and(|r| self.event_count.saturating_sub(r.tick) <= 4);
                let badge_text = if let Some(rep) = latest_proj_rep {
                    let dst_lbl = resolve_display_worker_label(
                        &rep.target_worker_id,
                        self.daemon_topology.as_ref(),
                    );
                    if rep.bytes_transferred == 0 {
                        format!("⇄ SYNCED · {} NODES", proj.replicas.len().max(2))
                    } else {
                        format!(
                            "⚡ JIT → {} ({})",
                            dst_lbl.to_ascii_uppercase(),
                            format_compact_bytes(rep.bytes_transferred)
                        )
                    }
                } else {
                    format!("⇄ {} NODES", proj.replicas.len())
                };
                primitives.push(RenderPrimitive::IsoBadge {
                    id: format!("pbuilder_jit_sync_badge_{}", proj.id),
                    node_id: node_key.clone(),
                    at: IsoCoord::new(bridge_x + bridge_w - 2.2, pcell.y + 23.5, 2.65),
                    text: badge_text,
                    bg: if sync_fresh { "#7c3aed".into() } else { "#0f766e".into() },
                    fg: "#ffffff".into(),
                    pulse: sync_fresh,
                    inspect: Some(InspectInfo {
                        title: format!("JIT Project Replication — {}", proj.id),
                        badge: format!("{} REPLICAS", proj.replicas.len().max(1)),
                        accent: "#0d9488".into(),
                        subtitle: Some(format!("Nodes: {}", replica_labels.join(" ⇄ "))),
                        body: Some(
                            "Direct peer-to-peer git bundle replication with transparent dirty working-tree handoff (zero WIP commits, local build caches preserved).".into(),
                        ),
                        fields: latest_proj_rep
                            .map(|r| {
                                vec![
                                    (
                                        "Last Sync".into(),
                                        format!(
                                            "{} → {}",
                                            resolve_display_worker_label(
                                                &r.source_worker_id,
                                                self.daemon_topology.as_ref()
                                            ),
                                            resolve_display_worker_label(
                                                &r.target_worker_id,
                                                self.daemon_topology.as_ref()
                                            )
                                        ),
                                    ),
                                    ("Transfer".into(), format_compact_bytes(r.bytes_transferred)),
                                    (
                                        "Dirty Tree".into(),
                                        if r.dirty_snapshot { "synced".into() } else { "clean".into() },
                                    ),
                                    ("Generation".into(), format!("g{}", r.sync_generation)),
                                ]
                            })
                            .unwrap_or_default(),
                    }),
                });
            }

            // -----------------------------------------------------------------
            // ZONE 4: LIVE ISOMETRIC FILESYSTEM ISLAND (when folder/git bound & app toggle ON)
            // -----------------------------------------------------------------
            if self.show_fs_tree && builder_bound {
                self.emit_project_fs_island(
                    pidx,
                    proj,
                    pcell,
                    &mut nodes,
                    &mut primitives,
                );
            }

            // Per-project agent side floors have been replaced by the Global Scheduler (`scheduler`)
            // and Shared Read-Only Agent Hall (`agent_hall`) emitted right after the project loop.
        }

        // -------------------------------------------------------------------
        // NODE 5B: GLOBAL SCHEDULER (`scheduler`) — Durable One-Shot & Interval Clock
        // -------------------------------------------------------------------
        self.emit_global_scheduler(
            scheduler_cell,
            &agent_hall_ids,
            agent_hall_cell,
            &mut nodes,
            &mut primitives,
        );

        // -------------------------------------------------------------------
        // NODE 5C: SHARED READ-ONLY AGENT HALL (`agent_hall`) — Reusable Mini LLM Factories
        // -------------------------------------------------------------------
        if !agent_hall_ids.is_empty() {
            self.emit_shared_agent_hall(
                agent_hall_cell,
                &agent_hall_ids,
                &mut nodes,
                &mut primitives,
                &mut courier_missions,
                &mut building_models,
            );
        }

        // -------------------------------------------------------------------
        // NODE 5D: CLUSTER MESH & PEER MACHINES (`cluster_mesh`)
        // Always-visible 3D floor pad showing the Leader (`ubuntu-wsl`) and every
        // connected cluster peer (`archlinux`, `mac-studio`, etc.), their installed
        // harnesses, live online status, JIT git bundle sync pulses, and remote links.
        // -------------------------------------------------------------------
        if let Some(topo) = self.daemon_topology.as_ref().filter(|t| t.attached) {
            self.emit_cluster_mesh(
                cluster_mesh_cell,
                history_cell,
                lane_ops_cell,
                topo,
                &mut nodes,
                &mut primitives,
            );
        }

        // -------------------------------------------------------------------
        // NODE 5E: COMPOSABLE CONTEXTS & STANDING LAWS DECK (`contexts_hub`)
        // Draggable global plinth displaying application-level Guardrails, Laws,
        // and Guidance with overhead visual ContextWires pointing directly to every
        // Project Manager, Builder Bay, Specialist Agent, and System Ops harness
        // where each context is actively composed.
        // -------------------------------------------------------------------
        if !self.composable_contexts.is_empty() {
            self.emit_contexts_hub(
                contexts_hub_cell,
                &agent_hall_ids,
                agent_hall_cell,
                lane_ops_cell,
                &mut nodes,
                &mut primitives,
            );
        }

        // -------------------------------------------------------------------
        // NODE 6: HOLLOW CANCEL / FAIL / FLUFF BIN
        // -------------------------------------------------------------------
        nodes.push(DraggableNodeInfo {
            node_id: "fluff_bin".into(),
            label: "FLUFF / CANCEL BIN".into(),
            anchor: bin_cell,
            width: 9.0,
            depth: 7.0,
            bounds: IsoBounds::from_box(bin_cell.x, bin_cell.y, bin_cell.z, 9.0, 7.0, 0.5),
            accent: "#2b8a3e".into(),
        });

        primitives.push(RenderPrimitive::Box {
            id: "bin_floor".into(),
            node_id: "fluff_bin".into(),
            x: bin_cell.x,
            y: bin_cell.y,
            z: 0.0,
            w: 9.0,
            d: 7.0,
            h: 0.6,
            palette: IsoPalette::Green,
            opacity: 0.92,
            dashed: false,
            struck: false,
            face_label: None,
            anim: AnimHint::Static,
            inspect: Some(InspectInfo {
                title: "Cancel / Fail / Fluff Bin".into(),
                badge: format!("{} items", self.bin_entries.len()),
                accent: "#c92a2a".into(),
                subtitle: Some("Cancelled, failed, or superseded items land here".into()),
                body: None,
                fields: vec![],
            }),
        });
        primitives.push(RenderPrimitive::FloorCaption {
            id: "cap_bin".into(),
            node_id: "fluff_bin".into(),
            at: bin_cell.add(0.4, 7.6, 0.0),
            title: "CANCEL BIN".into(),
            metric: Some(format!("{}", self.bin_entries.len())),
            color: "#2b8a3e".into(),
        });

        push_hollow_crate_back(
            &mut primitives,
            "fluff_bin",
            "bin",
            bin_cell.add(2.0, 1.2, 0.6),
            5.0,
            4.5,
            2.3,
            IsoPalette::Grey,
        );

        for (bidx, entry) in self.bin_entries.iter().rev().take(4).enumerate() {
            let part = if entry.kind == "failed" {
                self.rules
                    .find(VizEventKind::WorkFailed, BehaviorOp::DropToBin)
                    .map(|r| r.part)
                    .unwrap_or(IsoPart::Struck)
            } else {
                self.rules
                    .find(VizEventKind::WorkCancelled, BehaviorOp::DropToBin)
                    .map(|r| r.part)
                    .unwrap_or(IsoPart::Struck)
            };
            let pal = palette_for_part(part, IsoPalette::Red);
            primitives.push(RenderPrimitive::Box {
                id: format!("bin_item_{bidx}_{}", entry.work_id),
                node_id: "fluff_bin".into(),
                x: bin_cell.x + 2.7,
                y: bin_cell.y + 1.9,
                z: 1.05 + (bidx as f64) * 0.88,
                w: 3.5,
                d: 3.0,
                h: 0.72,
                palette: pal,
                opacity: 0.94,
                dashed: false,
                struck: true,
                face_label: Some(entry.work_id.clone()),
                anim: AnimHint::ArcBin,
                inspect: Some(InspectInfo {
                    title: format!("{} ({})", entry.work_id, entry.kind.to_uppercase()),
                    badge: entry.project_id.clone(),
                    accent: "#c92a2a".into(),
                    subtitle: Some(entry.label.clone()),
                    body: None,
                    fields: vec![("Part".into(), part.name().into())],
                }),
            });
        }

        push_hollow_crate_front(
            &mut primitives,
            "fluff_bin",
            "bin",
            bin_cell.add(2.0, 1.2, 0.6),
            5.0,
            4.5,
            2.3,
            IsoPalette::Grey,
        );

        // -------------------------------------------------------------------
        // NODE 7: DEDICATED GENERAL `Q` AI BUILDING & `?` LOOKBACK AI BUILDING
        // -------------------------------------------------------------------
        let general_clauses: Vec<_> = self
            .routed_clauses
            .iter()
            .filter(|c| c.lane == "general")
            .collect();
        let q_thinking = self.q_call.is_calling();
        let latest_q_answer = self
            .answer_flows
            .iter()
            .rev()
            .find(|a| a.lane == "general");

        // Live Global Context -> Q AI Building wire (animates brightly while Q AI is calling!)
        if !self.projects.is_empty() || !general_clauses.is_empty() || q_thinking {
            primitives.push(RenderPrimitive::Connector {
                id: "conn_global_lane_q".into(),
                from: global_cell.add(3.0, 8.0, 0.8),
                to: lane_q_cell.add(8.2, 1.4, 2.2),
                color: if q_thinking { "#15803d".into() } else { "#0e7490".into() },
                dashed: true,
                animated: q_thinking,
            });
        }

        nodes.push(DraggableNodeInfo {
            node_id: "lane_q".into(),
            label: "GENERAL Q AI BUILDING".into(),
            anchor: lane_q_cell,
            width: 13.8,
            depth: 11.2,
            bounds: IsoBounds::from_box(lane_q_cell.x, lane_q_cell.y, lane_q_cell.z, 13.8, 11.2, 0.5),
            accent: "#0e7490".into(),
        });
        primitives.push(RenderPrimitive::Box {
            id: "lane_q_floor".into(),
            node_id: "lane_q".into(),
            x: lane_q_cell.x,
            y: lane_q_cell.y,
            z: 0.0,
            w: 13.8,
            d: 8.0,
            h: 0.55,
            palette: IsoPalette::Cyan,
            opacity: if general_clauses.is_empty() && !q_thinking { 0.84 } else { 0.98 },
            dashed: false,
            struck: false,
            face_label: None,
            anim: AnimHint::Static,
            inspect: Some(InspectInfo {
                title: "General Q AI Building Pad".into(),
                badge: if q_thinking {
                    "CALLING…".into()
                } else {
                    format!("{} calls", self.q_call.total_calls)
                },
                accent: "#0e7490".into(),
                subtitle: Some("Dedicated building for General Q & cross-project workspace Q&A".into()),
                body: Some(
                    "Input arrives at the left `in` dock alongside live GlobalProjectContext; the distinct green model module runs the actual LLM call; answers leave via the right `out` port to Chat & History Stack.".into(),
                ),
                fields: vec![
                    ("Model".into(), self.q_call.model_label().to_string()),
                    ("Projects in Context".into(), self.projects.len().to_string()),
                    (
                        "Node Cell".into(),
                        format!("({:.0}, {:.0})", lane_q_cell.x, lane_q_cell.y),
                    ),
                ],
            }),
        });
        primitives.push(RenderPrimitive::FloorCaption {
            id: "cap_lane_q".into(),
            node_id: "lane_q".into(),
            at: lane_q_cell.add(4.2, 11.5, 0.0),
            title: "Q AI BUILDING".into(),
            metric: Some(if q_thinking {
                format!("CALLING · {}", self.q_call.model_label())
            } else if self.q_call.total_calls > 0 {
                format!("{} · {} ctx", self.q_call.model_label(), self.projects.len())
            } else {
                format!("idle · {} ctx", self.projects.len())
            }),
            color: if q_thinking { "#15803d".into() } else { "#0e7490".into() },
        });

        // North conveyor intake apron (`PortDock`) connecting Q branch belt flush into `lane_q_in_dock`
        primitives.push(RenderPrimitive::PortDock {
            id: "lane_q_port_in".into(),
            node_id: "lane_q".into(),
            role: "input".into(),
            x: lane_q_cell.x + 1.55,
            y: lane_q_cell.y - 0.3,
            z: 0.0,
            w: 2.4,
            d: 2.1,
            facing: IsoDir::NegY,
            stencil: "IN·Q".into(),
            palette: IsoPalette::Cyan,
            active: !general_clauses.is_empty() || q_thinking,
            queued_count: general_clauses.len(),
            inspect: Some(InspectInfo {
                title: "Q AI Conveyor Intake Gate".into(),
                badge: format!("{} arrived", general_clauses.len()),
                accent: "#0e7490".into(),
                subtitle: Some("General Q branch belt lands here before blocks slide into the Q AI Building".into()),
                body: self.q_call.input_preview.clone(),
                fields: vec![],
            }),
        });

        // Left Intake Bay (`in`) where Q questions arrive before entering the building
        primitives.push(RenderPrimitive::Box {
            id: "lane_q_in_dock".into(),
            node_id: "lane_q".into(),
            x: lane_q_cell.x + 0.7,
            y: lane_q_cell.y + 1.8,
            z: 0.6,
            w: 4.1,
            d: 4.1,
            h: 0.35,
            palette: IsoPalette::Grey,
            opacity: 0.85,
            dashed: true,
            struck: false,
            face_label: if general_clauses.is_empty() {
                Some("in".into())
            } else {
                None
            },
            anim: AnimHint::Static,
            inspect: Some(InspectInfo {
                title: "Q AI Input Dock (in)".into(),
                badge: format!("{} arrived", general_clauses.len()),
                accent: "#0e7490".into(),
                subtitle: Some("Incoming general & cross-project questions arrive here".into()),
                body: self.q_call.input_preview.clone(),
                fields: vec![],
            }),
        });
        for (qidx, clause) in general_clauses.iter().rev().take(4).enumerate() {
            let qz = 1.0 + (qidx as f64) * 0.82;
            primitives.push(RenderPrimitive::Box {
                id: format!("lane_q_item_{}_{}", clause.burst_id, clause.clause_index),
                node_id: "lane_q".into(),
                x: lane_q_cell.x + 1.0,
                y: lane_q_cell.y + 2.1,
                z: qz,
                w: 3.5,
                d: 3.4,
                h: 0.68,
                palette: IsoPalette::Cyan,
                opacity: 1.0,
                dashed: false,
                struck: false,
                face_label: Some(format!("Q{}", general_clauses.len() - qidx)),
                anim: AnimHint::DropIn,
                inspect: Some(InspectInfo {
                    title: format!("Input Q{}: {}", general_clauses.len() - qidx, clause.title),
                    badge: "INPUT ARRIVED".into(),
                    accent: "#0e7490".into(),
                    subtitle: Some(clause.action_summary.clone()),
                    body: Some(clause.directive.clone()),
                    fields: vec![("LLM Reasoning".into(), clause.reasoning.clone())],
                }),
            });
        }
        // Internal arrival pulse from `in` dock into the Q AI Building while calling
        if q_thinking {
            primitives.push(RenderPrimitive::Connector {
                id: "conn_lane_q_in_to_model".into(),
                from: lane_q_cell.add(4.6, 3.8, 1.5),
                to: lane_q_cell.add(6.6, 3.8, 3.2),
                color: "#0e7490".into(),
                dashed: true,
                animated: true,
            });
        }

        // Dedicated Q AI Building (Architectural Housing + Dark Pedestal + Distinct Green Model Box + ModelTag)
        let q_context_fallback = if self.projects.is_empty() {
            "(no tracked projects yet)".to_string()
        } else {
            self.projects
                .iter()
                .map(|p| {
                    format!(
                        "• {} ({}): {} [{} queued]",
                        p.name,
                        p.id,
                        if p.summary.is_empty() { "no summary" } else { &p.summary },
                        p.queued.len()
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let (q_call_eff, q_is_override) = self.effective_llm_call_state("lane_q", &self.q_call);
        emit_llm_building(
            &mut primitives,
            LlmBuildingSpec {
                prefix: "lane_q_ai",
                node_id: "lane_q",
                origin: lane_q_cell.add(5.6, 1.5, 0.6),
                w: 4.8,
                d: 4.8,
                housing_h: 1.65,
                building_title: "General Q AI Building",
                building_subtitle: "Answers general & cross-project questions using live GlobalProjectContext",
                accent: "#0e7490",
                state: &q_call_eff,
                detail_override: None,
                context_fallback: &q_context_fallback,
            },
        );
        building_models.push(BuildingModelTarget {
            id: "lane_q".into(),
            kind: "llm_building".into(),
            label: "General Q AI Building".into(),
            target_id: "lane_q".into(),
            harness: None,
            current_model: q_call_eff.model_label().to_string(),
            default_model: self.default_llm_model.clone(),
            is_override: q_is_override,
            linked_prim_ids: llm_building_prim_ids("lane_q_ai"),
        });
        emit_mini_factory_tool_board(
            &mut primitives,
            MiniFactoryToolBoardSpec {
                factory: HarnessFactoryId::GeneralQ,
                node_id: "lane_q",
                deck_origin: lane_q_cell.add(4.2, 8.4, 0.0),
                llm_anchor: lane_q_cell.add(8.0, 3.9, 4.1),
                accent: "#0e7490",
                llm_state: &self.q_call,
                history: &self.factory_capability_calls,
            },
        );

        // Right Output Chute (`out`) where completed Q AI answers leave toward Chat & History Stack
        primitives.push(RenderPrimitive::Box {
            id: "lane_q_out_port".into(),
            node_id: "lane_q".into(),
            x: lane_q_cell.x + 10.9,
            y: lane_q_cell.y + 3.0,
            z: 0.6,
            w: 2.2,
            d: 2.6,
            h: 0.45,
            palette: if latest_q_answer.is_some() {
                IsoPalette::Green
            } else {
                IsoPalette::Grey
            },
            opacity: if latest_q_answer.is_some() { 0.92 } else { 0.72 },
            dashed: latest_q_answer.is_none(),
            struck: false,
            face_label: if latest_q_answer.is_none() {
                Some("out".into())
            } else {
                None
            },
            anim: AnimHint::Static,
            inspect: Some(InspectInfo {
                title: "Q AI Output Port (out)".into(),
                badge: latest_q_answer
                    .map(|a| a.model.clone())
                    .unwrap_or_else(|| "IDLE".into()),
                accent: "#15803d".into(),
                subtitle: Some("Finished answers leave here to Chat Window & History Stack".into()),
                body: latest_q_answer.map(|a| a.output_preview.clone()),
                fields: vec![],
            }),
        });
        if let Some(q_ans) = latest_q_answer {
            primitives.push(RenderPrimitive::Box {
                id: format!("lane_q_out_packet_{}", q_ans.call_id),
                node_id: "lane_q".into(),
                x: lane_q_cell.x + 11.15,
                y: lane_q_cell.y + 3.25,
                z: 1.1,
                w: 1.7,
                d: 2.1,
                h: 0.75,
                palette: IsoPalette::Green,
                opacity: 1.0,
                dashed: false,
                struck: false,
                face_label: Some("out".into()),
                anim: AnimHint::DropIn,
                inspect: Some(InspectInfo {
                    title: format!(
                        "Answer Leaving Q AI{}",
                        q_ans.reply_seq.map(|s| format!(" → a{s}")).unwrap_or_default()
                    ),
                    badge: format!("{} · {} out", q_ans.model, q_ans.output_tokens),
                    accent: "#15803d".into(),
                    subtitle: Some(format!(
                        "Call {} ({} in / {} out tokens)",
                        q_ans.call_id, q_ans.input_tokens, q_ans.output_tokens
                    )),
                    body: Some(q_ans.output_preview.clone()),
                    fields: vec![
                        ("Model".into(), q_ans.model.clone()),
                        ("Input".into(), q_ans.input_preview.clone()),
                    ],
                }),
            });
        }

        // Dedicated `?` Lookback AI Building (always visible from start, matching Q AI Building)
        let unsure_clauses: Vec<_> = self
            .routed_clauses
            .iter()
            .filter(|c| c.lane == "unsure")
            .collect();
        let unsure_thinking = self.unsure_call.is_calling();
        let latest_unsure_answer = self
            .answer_flows
            .iter()
            .rev()
            .find(|a| a.lane == "unsure");
        let has_lookback_caps = self
            .factory_capability_calls
            .iter()
            .any(|c| c.factory_id == HarnessFactoryId::Lookback.as_str());
        if !self.projects.is_empty()
            || !unsure_clauses.is_empty()
            || unsure_thinking
            || has_lookback_caps
        {
            primitives.push(RenderPrimitive::Connector {
                id: "conn_global_lane_unsure".into(),
                from: global_cell.add(1.0, 8.0, 0.8),
                to: lane_unsure_cell.add(8.2, 1.4, 2.2),
                color: "#b45309".into(),
                dashed: true,
                animated: unsure_thinking,
            });
        }
        nodes.push(DraggableNodeInfo {
            node_id: "lane_unsure".into(),
            label: "? LOOKBACK AI BUILDING".into(),
            anchor: lane_unsure_cell,
            width: 13.8,
            depth: 11.2,
            bounds: IsoBounds::from_box(
                lane_unsure_cell.x,
                lane_unsure_cell.y,
                lane_unsure_cell.z,
                13.8,
                11.2,
                0.5,
            ),
            accent: "#b45309".into(),
        });
        primitives.push(RenderPrimitive::Box {
            id: "lane_unsure_floor".into(),
            node_id: "lane_unsure".into(),
            x: lane_unsure_cell.x,
            y: lane_unsure_cell.y,
            z: 0.0,
            w: 13.8,
            d: 8.0,
            h: 0.55,
            palette: IsoPalette::Yellow,
            opacity: if unsure_clauses.is_empty() && !unsure_thinking {
                0.84
            } else {
                0.96
            },
            dashed: false,
            struck: false,
            face_label: None,
            anim: AnimHint::Static,
            inspect: Some(InspectInfo {
                title: "? Deep Lookback AI Building".into(),
                badge: if unsure_thinking {
                    "CALLING…".into()
                } else {
                    format!("{} routed", unsure_clauses.len())
                },
                accent: "#b45309".into(),
                subtitle: Some("Ambiguous clauses requiring deeper lookback or user clarification in Chat".into()),
                body: None,
                fields: vec![
                    ("Model".into(), self.unsure_call.model_label().to_string()),
                    (
                        "Node Cell".into(),
                        format!("({:.0}, {:.0})", lane_unsure_cell.x, lane_unsure_cell.y),
                    ),
                ],
            }),
        });
        primitives.push(RenderPrimitive::FloorCaption {
            id: "cap_lane_unsure".into(),
            node_id: "lane_unsure".into(),
            at: lane_unsure_cell.add(0.4, 11.5, 0.0),
            title: "? LOOKBACK AI".into(),
            metric: Some(if unsure_thinking {
                format!("CALLING · {}", self.unsure_call.model_label())
            } else if self.unsure_call.total_calls > 0 || !unsure_clauses.is_empty() {
                format!("{}", unsure_clauses.len())
            } else {
                "idle".into()
            }),
            color: "#b45309".into(),
        });
        // North conveyor intake apron (`PortDock`) connecting ? Lookback branch belt flush into `lane_unsure_in_dock`
        primitives.push(RenderPrimitive::PortDock {
            id: "lane_unsure_port_in".into(),
            node_id: "lane_unsure".into(),
            role: "input".into(),
            x: lane_unsure_cell.x + 1.55,
            y: lane_unsure_cell.y - 0.3,
            z: 0.0,
            w: 2.4,
            d: 2.1,
            facing: IsoDir::NegY,
            stencil: "IN·?".into(),
            palette: IsoPalette::Yellow,
            active: !unsure_clauses.is_empty() || unsure_thinking,
            queued_count: unsure_clauses.len(),
            inspect: Some(InspectInfo {
                title: "? Lookback AI Conveyor Intake Gate".into(),
                badge: format!("{} arrived", unsure_clauses.len()),
                accent: "#b45309".into(),
                subtitle: Some("? Lookback branch belt lands here before blocks slide into the Clarifier AI Building".into()),
                body: self.unsure_call.input_preview.clone(),
                fields: vec![],
            }),
        });

        // Left Intake Bay (`in`) on ? Lookback AI Building (matches Q AI Building layout)
        primitives.push(RenderPrimitive::Box {
            id: "lane_unsure_in_dock".into(),
            node_id: "lane_unsure".into(),
            x: lane_unsure_cell.x + 0.7,
            y: lane_unsure_cell.y + 1.8,
            z: 0.6,
            w: 4.1,
            d: 4.1,
            h: 0.35,
            palette: IsoPalette::Grey,
            opacity: 0.85,
            dashed: true,
            struck: false,
            face_label: if unsure_clauses.is_empty() {
                Some("in".into())
            } else {
                None
            },
            anim: AnimHint::Static,
            inspect: Some(InspectInfo {
                title: "? Lookback AI Input Dock (in)".into(),
                badge: format!("{} arrived", unsure_clauses.len()),
                accent: "#b45309".into(),
                subtitle: Some("Ambiguous clauses enter here before ? Lookback AI drafts clarification".into()),
                body: self.unsure_call.input_preview.clone(),
                fields: vec![],
            }),
        });
        if unsure_thinking {
            primitives.push(RenderPrimitive::Connector {
                id: "conn_lane_unsure_in_to_model".into(),
                from: lane_unsure_cell.add(4.6, 3.8, 1.5),
                to: lane_unsure_cell.add(6.6, 3.8, 3.2),
                color: "#b45309".into(),
                dashed: true,
                animated: true,
            });
        }
        let (unsure_call_eff, unsure_is_override) =
            self.effective_llm_call_state("lane_unsure", &self.unsure_call);
        emit_llm_building(
            &mut primitives,
            LlmBuildingSpec {
                prefix: "lane_unsure_ai",
                node_id: "lane_unsure",
                origin: lane_unsure_cell.add(5.6, 1.5, 0.6),
                w: 4.8,
                d: 4.8,
                housing_h: 1.65,
                building_title: "? Lookback Clarifier AI Building",
                building_subtitle: "Drafts clarifying questions in Chat before mutating any project",
                accent: "#b45309",
                state: &unsure_call_eff,
                detail_override: None,
                context_fallback: &q_context_fallback,
            },
        );
        building_models.push(BuildingModelTarget {
            id: "lane_unsure".into(),
            kind: "llm_building".into(),
            label: "? Lookback Clarifier AI".into(),
            target_id: "lane_unsure".into(),
            harness: None,
            current_model: unsure_call_eff.model_label().to_string(),
            default_model: self.default_llm_model.clone(),
            is_override: unsure_is_override,
            linked_prim_ids: llm_building_prim_ids("lane_unsure_ai"),
        });
        emit_mini_factory_tool_board(
            &mut primitives,
            MiniFactoryToolBoardSpec {
                factory: HarnessFactoryId::Lookback,
                node_id: "lane_unsure",
                deck_origin: lane_unsure_cell.add(4.2, 8.4, 0.0),
                llm_anchor: lane_unsure_cell.add(8.0, 3.9, 4.1),
                accent: "#b45309",
                llm_state: &self.unsure_call,
                history: &self.factory_capability_calls,
            },
        );
        // Right Output Port (`out`) on ? Lookback AI Building
        primitives.push(RenderPrimitive::Box {
            id: "lane_unsure_out_port".into(),
            node_id: "lane_unsure".into(),
            x: lane_unsure_cell.x + 10.9,
            y: lane_unsure_cell.y + 3.0,
            z: 0.6,
            w: 2.2,
            d: 2.6,
            h: 0.45,
            palette: if latest_unsure_answer.is_some() {
                IsoPalette::Green
            } else {
                IsoPalette::Grey
            },
            opacity: if latest_unsure_answer.is_some() { 0.92 } else { 0.72 },
            dashed: latest_unsure_answer.is_none(),
            struck: false,
            face_label: if latest_unsure_answer.is_none() {
                Some("out".into())
            } else {
                None
            },
            anim: AnimHint::Static,
            inspect: Some(InspectInfo {
                title: "? Lookback AI Output Port (out)".into(),
                badge: latest_unsure_answer
                    .map(|a| a.model.clone())
                    .unwrap_or_else(|| "IDLE".into()),
                accent: "#15803d".into(),
                subtitle: Some("Clarifying questions leave here to Outbound Chat Bus".into()),
                body: latest_unsure_answer.map(|a| a.output_preview.clone()),
                fields: vec![],
            }),
        });
        for (uidx, clause) in unsure_clauses.iter().rev().take(4).enumerate() {
            let uz = 1.0 + (uidx as f64) * 0.82;
            primitives.push(RenderPrimitive::Box {
                id: format!(
                    "lane_unsure_item_{}_{}",
                    clause.burst_id, clause.clause_index
                ),
                node_id: "lane_unsure".into(),
                x: lane_unsure_cell.x + 1.0,
                y: lane_unsure_cell.y + 2.1,
                z: uz,
                w: 3.5,
                d: 3.4,
                h: 0.68,
                palette: IsoPalette::Yellow,
                opacity: 1.0,
                dashed: false,
                struck: false,
                face_label: Some(format!("?{}", unsure_clauses.len() - uidx)),
                anim: AnimHint::DropIn,
                inspect: Some(InspectInfo {
                    title: format!("Unsure: {}", clause.title),
                    badge: format!("unsure · {}", clause.intent),
                    accent: "#b45309".into(),
                    subtitle: Some(clause.action_summary.clone()),
                    body: Some(clause.directive.clone()),
                    fields: vec![("LLM Reasoning".into(), clause.reasoning.clone())],
                }),
            });
        }
        if let Some(u_ans) = latest_unsure_answer {
            primitives.push(RenderPrimitive::Box {
                id: format!("lane_unsure_out_packet_{}", u_ans.call_id),
                node_id: "lane_unsure".into(),
                x: lane_unsure_cell.x + 11.15,
                y: lane_unsure_cell.y + 3.25,
                z: 1.1,
                w: 1.7,
                d: 2.1,
                h: 0.75,
                palette: IsoPalette::Green,
                opacity: 1.0,
                dashed: false,
                struck: false,
                face_label: Some("out".into()),
                anim: AnimHint::DropIn,
                inspect: Some(InspectInfo {
                    title: "Clarification Leaving ? AI".into(),
                    badge: u_ans.model.clone(),
                    accent: "#15803d".into(),
                    subtitle: Some(format!("{} in / {} out tokens", u_ans.input_tokens, u_ans.output_tokens)),
                    body: Some(u_ans.output_preview.clone()),
                    fields: vec![],
                }),
            });
        }

        // Dedicated System Ops & Cluster Gate Building (`lane_ops`, always visible from start)
        let ops_clauses: Vec<_> = self
            .routed_clauses
            .iter()
            .filter(|c| c.lane == "system_ops")
            .collect();
        let ops_thinking = self.ops_call.is_calling();
        let latest_ops_answer = self
            .answer_flows
            .iter()
            .rev()
            .find(|a| a.lane == "system_ops");
        let has_ops_caps = self
            .factory_capability_calls
            .iter()
            .any(|c| c.factory_id == HarnessFactoryId::SystemOps.as_str());
        if !ops_clauses.is_empty() || ops_thinking || has_ops_caps {
            primitives.push(RenderPrimitive::Connector {
                id: "conn_global_lane_ops".into(),
                from: global_cell.add(3.0, 8.0, 0.8),
                to: lane_ops_cell.add(8.2, 1.4, 2.2),
                color: if ops_thinking { "#1d4ed8".into() } else { "#0284c7".into() },
                dashed: true,
                animated: ops_thinking,
            });
        }
        nodes.push(DraggableNodeInfo {
            node_id: "lane_ops".into(),
            label: "SYSTEM OPS & CLUSTER GATE".into(),
            anchor: lane_ops_cell,
            width: 13.8,
            depth: 15.0,
            bounds: IsoBounds::from_box(
                lane_ops_cell.x,
                lane_ops_cell.y,
                lane_ops_cell.z,
                13.8,
                15.0,
                0.5,
            ),
            accent: "#0284c7".into(),
        });
        primitives.push(RenderPrimitive::Box {
            id: "lane_ops_floor".into(),
            node_id: "lane_ops".into(),
            x: lane_ops_cell.x,
            y: lane_ops_cell.y,
            z: 0.0,
            w: 13.8,
            d: 8.0,
            h: 0.55,
            palette: IsoPalette::Blue,
            opacity: if ops_clauses.is_empty() && !ops_thinking { 0.86 } else { 0.98 },
            dashed: false,
            struck: false,
            face_label: None,
            anim: AnimHint::Static,
            inspect: Some(InspectInfo {
                title: "System Ops & Cluster Gate".into(),
                badge: if ops_thinking {
                    "CALLING…".into()
                } else {
                    format!(
                        "{} calls · {} tools",
                        self.ops_call.total_calls,
                        HarnessFactoryId::SystemOps.catalog().len()
                    )
                },
                accent: "#0284c7".into(),
                subtitle: Some(
                    "Primitive agent gate for internal config, mesh debugging, peer nodes, and streaming ops code".into(),
                ),
                body: Some(
                    "Handles chat requests about daemon settings, mesh discovery, diagnosing/connecting peers (e.g. archlinux, macOS/iOS), capability-aware node placement, and live streaming ops scripts (`run_ops_code`) across local or remote peers without touching user project stacks.".into(),
                ),
                fields: vec![
                    ("Model".into(), self.ops_call.model_label().to_string()),
                    (
                        "Connected Peers".into(),
                        self.daemon_topology
                            .as_ref()
                            .map(|t| t.peers.len().to_string())
                            .unwrap_or_else(|| "0".into()),
                    ),
                    (
                        "Node Cell".into(),
                        format!("({:.0}, {:.0})", lane_ops_cell.x, lane_ops_cell.y),
                    ),
                    (
                        "Applied Contexts".into(),
                        self.format_applied_contexts_field(
                            None,
                            &[],
                            CompositionRole::SystemOps,
                            None,
                        ),
                    ),
                ],
            }),
        });
        primitives.push(RenderPrimitive::FloorCaption {
            id: "cap_lane_ops".into(),
            node_id: "lane_ops".into(),
            at: lane_ops_cell.add(2.0, 15.4, 0.0),
            title: "SYSTEM OPS GATE".into(),
            metric: Some(if ops_thinking {
                format!("CALLING · {}", self.ops_call.model_label())
            } else if self.ops_call.total_calls > 0 {
                format!("{} · {} ops", self.ops_call.model_label(), self.ops_call.total_calls)
            } else {
                "nodes · cfg · code".into()
            }),
            color: if ops_thinking { "#15803d".into() } else { "#0284c7".into() },
        });
        primitives.push(RenderPrimitive::PortDock {
            id: "lane_ops_port_in".into(),
            node_id: "lane_ops".into(),
            role: "input".into(),
            x: lane_ops_cell.x + 1.55,
            y: lane_ops_cell.y - 0.3,
            z: 0.0,
            w: 2.4,
            d: 2.1,
            facing: IsoDir::NegY,
            stencil: "IN·OPS".into(),
            palette: IsoPalette::Blue,
            active: !ops_clauses.is_empty() || ops_thinking,
            queued_count: ops_clauses.len(),
            inspect: Some(InspectInfo {
                title: "System Ops Gate Conveyor Intake".into(),
                badge: format!("{} arrived", ops_clauses.len()),
                accent: "#0284c7".into(),
                subtitle: Some(
                    "Internal configuration, debugging, and node-connection clauses land here".into(),
                ),
                body: self.ops_call.input_preview.clone(),
                fields: vec![],
            }),
        });
        primitives.push(RenderPrimitive::Box {
            id: "lane_ops_in_dock".into(),
            node_id: "lane_ops".into(),
            x: lane_ops_cell.x + 0.7,
            y: lane_ops_cell.y + 1.8,
            z: 0.6,
            w: 4.1,
            d: 4.1,
            h: 0.35,
            palette: IsoPalette::Grey,
            opacity: 0.85,
            dashed: true,
            struck: false,
            face_label: if ops_clauses.is_empty() {
                Some("in".into())
            } else {
                None
            },
            anim: AnimHint::Static,
            inspect: Some(InspectInfo {
                title: "System Ops Input Dock (in)".into(),
                badge: format!("{} arrived", ops_clauses.len()),
                accent: "#0284c7".into(),
                subtitle: Some("Incoming internal ops, cluster, and debugging requests".into()),
                body: self.ops_call.input_preview.clone(),
                fields: vec![],
            }),
        });
        for (oidx, clause) in ops_clauses.iter().rev().take(4).enumerate() {
            let oz = 1.0 + (oidx as f64) * 0.82;
            primitives.push(RenderPrimitive::Box {
                id: format!("lane_ops_item_{}_{}", clause.burst_id, clause.clause_index),
                node_id: "lane_ops".into(),
                x: lane_ops_cell.x + 1.0,
                y: lane_ops_cell.y + 2.1,
                z: oz,
                w: 3.5,
                d: 3.4,
                h: 0.68,
                palette: IsoPalette::Blue,
                opacity: 1.0,
                dashed: false,
                struck: false,
                face_label: Some(format!("OPS{}", ops_clauses.len() - oidx)),
                anim: AnimHint::DropIn,
                inspect: Some(InspectInfo {
                    title: format!("Ops Request {}: {}", ops_clauses.len() - oidx, clause.title),
                    badge: "SYSTEM OPS".into(),
                    accent: "#0284c7".into(),
                    subtitle: Some(clause.action_summary.clone()),
                    body: Some(clause.directive.clone()),
                    fields: vec![("LLM Reasoning".into(), clause.reasoning.clone())],
                }),
            });
        }
        if ops_thinking {
            primitives.push(RenderPrimitive::Connector {
                id: "conn_lane_ops_in_to_model".into(),
                from: lane_ops_cell.add(4.6, 3.8, 1.5),
                to: lane_ops_cell.add(6.6, 3.8, 3.2),
                color: "#0284c7".into(),
                dashed: true,
                animated: true,
            });
        }
        let (ops_call_eff, ops_is_override) =
            self.effective_llm_call_state("system_ops", &self.ops_call);
        emit_llm_building(
            &mut primitives,
            LlmBuildingSpec {
                prefix: "lane_ops_ai",
                node_id: "lane_ops",
                origin: lane_ops_cell.add(5.6, 1.5, 0.6),
                w: 4.8,
                d: 4.8,
                housing_h: 1.65,
                building_title: "System Ops & Cluster AI",
                building_subtitle:
                    "Tool-calling primitive gate for internal config, mesh debugging, and connecting peer nodes",
                accent: "#0284c7",
                state: &ops_call_eff,
                detail_override: None,
                context_fallback: "Live cluster topology, mesh adapters, peer capabilities & daemon config",
            },
        );
        building_models.push(BuildingModelTarget {
            id: "system_ops".into(),
            kind: "llm_building".into(),
            label: "System Ops & Cluster AI".into(),
            target_id: "system_ops".into(),
            harness: None,
            current_model: ops_call_eff.model_label().to_string(),
            default_model: self.default_llm_model.clone(),
            is_override: ops_is_override,
            linked_prim_ids: llm_building_prim_ids("lane_ops_ai"),
        });
        emit_mini_factory_tool_board(
            &mut primitives,
            MiniFactoryToolBoardSpec {
                factory: HarnessFactoryId::SystemOps,
                node_id: "lane_ops",
                deck_origin: lane_ops_cell.add(1.9, 8.4, 0.0),
                llm_anchor: lane_ops_cell.add(8.0, 3.9, 4.1),
                accent: "#0284c7",
                llm_state: &self.ops_call,
                history: &self.factory_capability_calls,
            },
        );
        primitives.push(RenderPrimitive::Box {
            id: "lane_ops_out_port".into(),
            node_id: "lane_ops".into(),
            x: lane_ops_cell.x + 10.9,
            y: lane_ops_cell.y + 3.0,
            z: 0.6,
            w: 2.2,
            d: 2.6,
            h: 0.45,
            palette: if latest_ops_answer.is_some() {
                IsoPalette::Green
            } else {
                IsoPalette::Grey
            },
            opacity: if latest_ops_answer.is_some() { 0.92 } else { 0.72 },
            dashed: latest_ops_answer.is_none(),
            struck: false,
            face_label: if latest_ops_answer.is_none() {
                Some("out".into())
            } else {
                None
            },
            anim: AnimHint::Static,
            inspect: Some(InspectInfo {
                title: "System Ops Output Port (out)".into(),
                badge: latest_ops_answer
                    .map(|a| a.model.clone())
                    .unwrap_or_else(|| "IDLE".into()),
                accent: "#15803d".into(),
                subtitle: Some("Ops diagnostics & config confirmations leave to Outbound Chat Bus".into()),
                body: latest_ops_answer.map(|a| a.output_preview.clone()),
                fields: vec![],
            }),
        });
        if let Some(o_ans) = latest_ops_answer {
            primitives.push(RenderPrimitive::Box {
                id: format!("lane_ops_out_packet_{}", o_ans.call_id),
                node_id: "lane_ops".into(),
                x: lane_ops_cell.x + 11.15,
                y: lane_ops_cell.y + 3.25,
                z: 1.1,
                w: 1.7,
                d: 2.1,
                h: 0.75,
                palette: IsoPalette::Green,
                opacity: 1.0,
                dashed: false,
                struck: false,
                face_label: Some("out".into()),
                anim: AnimHint::DropIn,
                inspect: Some(InspectInfo {
                    title: format!(
                        "System Ops Report{}",
                        o_ans.reply_seq.map(|s| format!(" → a{s}")).unwrap_or_default()
                    ),
                    badge: o_ans.model.clone(),
                    accent: "#15803d".into(),
                    subtitle: Some(format!(
                        "{} in / {} out tokens",
                        o_ans.input_tokens, o_ans.output_tokens
                    )),
                    body: Some(o_ans.output_preview.clone()),
                    fields: vec![],
                }),
            });
        }

        // -------------------------------------------------------------------
        // NODE 8: CATEGORIZER OUTPUT CONVEYOR, DETERMINISTIC SPLITTER & BRANCH BELTS
        // Depicts the deterministic routing decision already resolved by Categorizer + route_clause.
        // Always visible from frame 0; never hosts an LLM box.
        // -------------------------------------------------------------------
        let resolve_project_slot = |pid: &str| -> Option<(usize, String, bool)> {
            if let Some(pidx) = self.projects.iter().position(|p| p.id == pid) {
                return Some((pidx, self.projects[pidx].name.clone(), true));
            }
            if let Some(pend_idx) = self.pending_project_slots.iter().position(|p| p == pid) {
                let slot = self.projects.len() + pend_idx;
                return Some((slot, pid.to_string(), false));
            }
            None
        };

        let splitter_center = splitter_cell.add(2.2, 2.2, 0.56);
        let splitter_in = splitter_cell.add(2.2, 0.0, 0.0);
        let exit_proj_pt = splitter_cell.add(4.4, 2.2, 0.0);
        let exit_ops_pt = splitter_cell.add(3.6, 4.4, 0.0);
        let exit_q_pt = splitter_cell.add(2.2, 4.4, 0.0);
        let exit_unsure_pt = splitter_cell.add(0.8, 4.4, 0.0);
        let exit_fluff_pt = splitter_cell.add(0.0, 3.4, 0.0);

        let latest_route_exit = self.routed_clauses.last().map(|c| match c.lane.as_str() {
            "general" => "exit_general".to_string(),
            "unsure" => "exit_unsure".to_string(),
            "system_ops" => "exit_ops".to_string(),
            "fluff" => "exit_fluff".to_string(),
            _ => "exit_project".to_string(),
        });

        let has_proj_clauses = self
            .routed_clauses
            .iter()
            .any(|c| c.lane == "project" || c.lane == "new_project");
        let has_fluff_clauses = self.routed_clauses.iter().any(|c| c.lane == "fluff");

        nodes.push(DraggableNodeInfo {
            node_id: "router_splitter".into(),
            label: "ROUTER SPLITTER".into(),
            anchor: splitter_cell,
            width: 4.4,
            depth: 4.4,
            bounds: IsoBounds::from_box(
                splitter_cell.x,
                splitter_cell.y,
                splitter_cell.z,
                4.4,
                4.4,
                0.5,
            ),
            accent: "#334155".into(),
        });

        primitives.push(RenderPrimitive::SplitterHub {
            id: "router_splitter_hub".into(),
            node_id: "router_splitter".into(),
            x: splitter_cell.x,
            y: splitter_cell.y,
            z: 0.0,
            w: 4.4,
            d: 4.4,
            in_facing: IsoDir::NegY,
            exits: vec![
                SplitterExit {
                    id: "exit_project".into(),
                    facing: IsoDir::PosX,
                    stencil: "PROJ".into(),
                    route_key: "project".into(),
                    palette: IsoPalette::Purple,
                    offset_x: 4.4,
                    offset_y: 2.2,
                },
                SplitterExit {
                    id: "exit_ops".into(),
                    facing: IsoDir::PosY,
                    stencil: "OPS".into(),
                    route_key: "system_ops".into(),
                    palette: IsoPalette::Blue,
                    offset_x: 3.6,
                    offset_y: 4.4,
                },
                SplitterExit {
                    id: "exit_general".into(),
                    facing: IsoDir::PosY,
                    stencil: "Q".into(),
                    route_key: "general".into(),
                    palette: IsoPalette::Cyan,
                    offset_x: 2.2,
                    offset_y: 4.4,
                },
                SplitterExit {
                    id: "exit_unsure".into(),
                    facing: IsoDir::PosY,
                    stencil: "?".into(),
                    route_key: "unsure".into(),
                    palette: IsoPalette::Yellow,
                    offset_x: 0.8,
                    offset_y: 4.4,
                },
                SplitterExit {
                    id: "exit_fluff".into(),
                    facing: IsoDir::NegX,
                    stencil: "⊘".into(),
                    route_key: "fluff".into(),
                    palette: IsoPalette::Grey,
                    offset_x: 0.0,
                    offset_y: 3.4,
                },
            ],
            active_exit_id: latest_route_exit,
            inspect: Some(InspectInfo {
                title: "Deterministic Router Splitter (code)".into(),
                badge: format!("{} sorted", self.routed_clauses.len()),
                accent: "#334155".into(),
                subtitle: Some("Pure Rust route_clause diverter — zero LLM calls".into()),
                body: Some(
                    "Sorts the Categorizer's mixed stream by already-resolved lane into physical branch belts for Projects, System Ops Gate, Q AI, ? Lookback AI, or Fluff Bin.".into(),
                ),
                fields: vec![
                    ("Node Cell".into(), format!("({:.0}, {:.0})", splitter_cell.x, splitter_cell.y)),
                    ("Exits".into(), "PROJ (+x) · OPS (+y) · Q (+y) · ? (+y) · ⊘ (-x)".into()),
                ],
            }),
        });
        primitives.push(RenderPrimitive::FloorCaption {
            id: "cap_router_splitter".into(),
            node_id: "router_splitter".into(),
            at: splitter_cell.add(0.4, 5.2, 0.0),
            title: "SPLITTER".into(),
            metric: Some("code".into()),
            color: "#334155".into(),
        });

        // Compute each grouped object's true aggregate 3D `IsoBounds` from all its emitted
        // structural primitives (base pad + protruding docks + attached tool decks + stacks + FS rows)
        // so `BeltRouter` automatically avoids the real outer footprint of every group!
        sync_node_group_bounds(&mut nodes, &primitives);

        // -------------------------------------------------------------------
        // PROCEDURAL ORTHOGONAL BELT ROUTER (Obstacle-aware A* + Shared Spines + Carry Surface)
        // Automatically routes around every grouped object's true aggregate bounds, keeps distinct
        // routes in parallel non-overlapping lanes, extends automatically for new/dragged projects,
        // and computes the exact 3D top-surface polyline each ConveyorParcel rides on top of!
        // -------------------------------------------------------------------
        let mut belt_router = BeltRouter::new();
        for node in &nodes {
            let pad = match node.node_id.as_str() {
                "router_splitter" => 0.35,
                "history" | "belt" | "outbound_bus" | "lane_q" | "lane_unsure" | "lane_ops" => 0.50,
                _ => 0.65,
            };
            belt_router.add_obstacle(ObstacleRect {
                id: node.node_id.clone(),
                x: node.bounds.min_x,
                y: node.bounds.min_y,
                w: node.bounds.width(),
                d: node.bounds.depth(),
                pad,
            });
        }

        // 0. Burst Bundle Intake Belt: History Stack `out` dock -> Categorizer `in` dock
        //    Carries sealed messages chopped/cut together at the History Stack cutoff seam!
        belt_router.add_belt(BeltSpec {
            id: "belt_history_to_cat".into(),
            node_id: "belt".into(),
            route_key: "burst_in".into(),
            shared_group: None,
            width: 2.05,
            palette: IsoPalette::Orange,
            rail_style: BeltRailStyle::Solid,
            chevron_style: BeltChevronStyle::Double,
            active_flow: !on_belt_bursts.is_empty() || self.categorizer_inflight.is_some(),
            label: Some("BURST".into()),
            start: BeltTerminal {
                anchor: history_out_edge,
                dir: IsoDir::PosX,
                stub_len: 1.5,
            },
            end: BeltTerminal {
                anchor: cat_in_edge,
                dir: IsoDir::NegX,
                stub_len: 1.5,
            },
            inspect: Some(InspectInfo {
                title: "MessageBurst Conveyor (History Stack → Categorizer)".into(),
                badge: format!(
                    "{} on belt · {} cut",
                    on_belt_bursts.len(),
                    processed_bursts
                ),
                accent: "#c2410c".into(),
                subtitle: Some("mpsc::UnboundedReceiver<MessageBurst> — procedural BeltRun".into()),
                body: Some(
                    "Delivers sealed burst bundles chopped together at the History Stack cutoff seam into the Categorizer input dock. Dynamically re-routes around buildings when dragged.".into(),
                ),
                fields: vec![
                    ("In Flight".into(), on_belt_bursts.len().to_string()),
                    ("Consumed".into(), processed_bursts.to_string()),
                ],
            }),
        });

        // 0b. Outbound Chat Bus -> History Stack Conveyor Belt (ONLY outgoing path to Chat / History!)
        //     Carries delivered assistant reply boxes (`a{seq}`) from the mandatory Outbound Chat Bus
        //     straight into the History Stack's north `CHAT` dock (never into the Burst Crate).
        belt_router.add_belt(BeltSpec {
            id: "belt_outbound_to_history".into(),
            node_id: "outbound_bus".into(),
            route_key: "outbound_chat".into(),
            shared_group: None,
            width: 1.75,
            palette: IsoPalette::Green,
            rail_style: BeltRailStyle::Solid,
            chevron_style: BeltChevronStyle::Single,
            active_flow: !self.outbound_pending.is_empty() || outbound_composing,
            label: Some("CHAT".into()),
            start: BeltTerminal {
                anchor: outbound_out_edge,
                dir: IsoDir::PosY,
                stub_len: 3.0,
            },
            end: BeltTerminal {
                anchor: history_chat_in_edge,
                dir: IsoDir::NegY,
                stub_len: 2.2,
            },
            inspect: Some(InspectInfo {
                title: "Outbound Chat Bus Conveyor (Outbound Bus → History Stack)".into(),
                badge: format!("{} delivered", self.outbound_deliveries.len()),
                accent: "#15803d".into(),
                subtitle: Some("Single mandatory outgoing Chat delivery conveyor — procedural BeltRun".into()),
                body: Some(
                    "Every outgoing assistant reply leaves the Shared Outbound Chat Bus here as a green chat box and lands on the History Stack without re-entering input ingress.".into(),
                ),
                fields: vec![
                    ("Direct Passthroughs".into(), self.outbound_total_passthrough.to_string()),
                    ("Composed Batches".into(), self.outbound_total_composed.to_string()),
                    ("Fallback Originals".into(), self.outbound_total_fallback.to_string()),
                ],
            }),
        });

        // 1. Mixed-stream Output Trunk: Categorizer `out` dock -> Splitter Hub north intake
        belt_router.add_belt(BeltSpec {
            id: "belt_cat_out".into(),
            node_id: "router_splitter".into(),
            route_key: "mixed_trunk".into(),
            shared_group: None,
            width: 1.9,
            palette: IsoPalette::Dark,
            rail_style: BeltRailStyle::Solid,
            chevron_style: BeltChevronStyle::Single,
            active_flow: !self.routed_clauses.is_empty() || self.categorizer_inflight.is_some(),
            label: Some("MIXED".into()),
            start: BeltTerminal {
                anchor: cat_out_edge,
                dir: IsoDir::PosX,
                stub_len: 1.5,
            },
            end: BeltTerminal {
                anchor: splitter_in,
                dir: IsoDir::NegY,
                stub_len: 1.2,
            },
            inspect: Some(InspectInfo {
                title: "Categorizer Output Conveyor".into(),
                badge: format!("{} blocks", self.routed_clauses.len()),
                accent: "#334155".into(),
                subtitle: Some("Carries a mixed stream of small resolved batch blocks into the Splitter".into()),
                body: None,
                fields: vec![],
            }),
        });

        // 2. Fluff / Discard narrow chute (west exit -> north wall of Cancel/Fluff Bin)
        belt_router.add_belt(BeltSpec {
            id: "belt_branch_fluff".into(),
            node_id: "router_splitter".into(),
            route_key: "fluff".into(),
            shared_group: None,
            width: 1.05,
            palette: IsoPalette::Grey,
            rail_style: BeltRailStyle::Chute,
            chevron_style: BeltChevronStyle::Single,
            active_flow: has_fluff_clauses,
            label: Some("⊘".into()),
            start: BeltTerminal {
                anchor: exit_fluff_pt,
                dir: IsoDir::NegX,
                stub_len: 2.0,
            },
            end: BeltTerminal {
                anchor: IsoCoord::new(bin_cell.x + 6.5, bin_cell.y, 0.0),
                dir: IsoDir::NegY,
                stub_len: 1.5,
            },
            inspect: Some(InspectInfo {
                title: "Fluff Discard Chute".into(),
                badge: format!("{} dropped", self.bin_entries.len()),
                accent: "#64748b".into(),
                subtitle: Some("Procedural narrow chute dropping conversational fluff into the bin (zero LLM calls)".into()),
                body: None,
                fields: vec![],
            }),
        });

        // 3. ? Lookback AI branch belt (middle planar lane: exits west-side +y port -> runs past Q AI -> drops cleanly into ? Lookback)
        belt_router.add_belt(BeltSpec {
            id: "belt_branch_unsure".into(),
            node_id: "router_splitter".into(),
            route_key: "unsure".into(),
            shared_group: None,
            width: 1.55,
            palette: IsoPalette::Yellow,
            rail_style: BeltRailStyle::Dashed,
            chevron_style: BeltChevronStyle::Bracketed,
            active_flow: !unsure_clauses.is_empty() || unsure_thinking,
            label: Some("?".into()),
            start: BeltTerminal {
                anchor: exit_unsure_pt,
                dir: IsoDir::PosY,
                stub_len: 4.6,
            },
            end: BeltTerminal {
                anchor: IsoCoord::new(lane_unsure_cell.x + 2.75, lane_unsure_cell.y - 0.3, 0.0),
                dir: IsoDir::NegY,
                stub_len: 1.5,
            },
            inspect: Some(InspectInfo {
                title: "? Lookback AI Branch Belt".into(),
                badge: format!("{} routed", unsure_clauses.len()),
                accent: "#b45309".into(),
                subtitle: Some("Procedural dashed-rail lane routing cleanly into ? Lookback AI input dock".into()),
                body: None,
                fields: vec![],
            }),
        });

        // 4. Q / General Question AI branch belt (middle planar lane: runs cleanly between ? and OPS with 0 crossings)
        belt_router.add_belt(BeltSpec {
            id: "belt_branch_q".into(),
            node_id: "router_splitter".into(),
            route_key: "general".into(),
            shared_group: None,
            width: 1.55,
            palette: IsoPalette::Cyan,
            rail_style: BeltRailStyle::Dotted,
            chevron_style: BeltChevronStyle::Double,
            active_flow: !general_clauses.is_empty() || q_thinking,
            label: Some("Q".into()),
            start: BeltTerminal {
                anchor: exit_q_pt,
                dir: IsoDir::PosY,
                stub_len: 7.6,
            },
            end: BeltTerminal {
                anchor: IsoCoord::new(lane_q_cell.x + 2.75, lane_q_cell.y - 0.3, 0.0),
                dir: IsoDir::NegY,
                stub_len: 1.5,
            },
            inspect: Some(InspectInfo {
                title: "Q / General AI Branch Belt".into(),
                badge: format!("{} routed", general_clauses.len()),
                accent: "#0e7490".into(),
                subtitle: Some("Procedural dotted-rail lane routing around obstacles into Q AI input dock".into()),
                body: None,
                fields: vec![],
            }),
        });

        // 4b. System Ops & Cluster Gate branch belt (inner planar lane: exits east-most +y port straight into IN·OPS)
        belt_router.add_belt(BeltSpec {
            id: "belt_branch_ops".into(),
            node_id: "router_splitter".into(),
            route_key: "system_ops".into(),
            shared_group: None,
            width: 1.55,
            palette: IsoPalette::Blue,
            rail_style: BeltRailStyle::Solid,
            chevron_style: BeltChevronStyle::Double,
            active_flow: !ops_clauses.is_empty() || ops_thinking,
            label: Some("OPS".into()),
            start: BeltTerminal {
                anchor: exit_ops_pt,
                dir: IsoDir::PosY,
                stub_len: 10.6,
            },
            end: BeltTerminal {
                anchor: IsoCoord::new(lane_ops_cell.x + 2.75, lane_ops_cell.y - 0.3, 0.0),
                dir: IsoDir::NegY,
                stub_len: 1.5,
            },
            inspect: Some(InspectInfo {
                title: "System Ops & Cluster Gate Branch Belt".into(),
                badge: format!("{} routed", ops_clauses.len()),
                accent: "#0284c7".into(),
                subtitle: Some(
                    "Routes internal configuration, debugging, and node-connection clauses directly to the System Ops Gate".into(),
                ),
                body: None,
                fields: vec![],
            }),
        });

        // 5. Auto-extending Project Distribution Belts (`shared_group = "project_manifold"`):
        //    Automatically share a clean procedural spine leaving `exit_proj_pt` and extend to
        //    every registered or pending project floor (0..MAX_RENDERED_PROJECTS) around all obstacles!
        let manifold_x = splitter_cell.x + 8.0;
        let total_project_slots =
            (self.projects.len() + self.pending_project_slots.len()).min(MAX_RENDERED_PROJECTS);

        if total_project_slots == 0 {
            belt_router.add_belt(BeltSpec {
                id: "belt_branch_proj_trunk".into(),
                node_id: "router_splitter".into(),
                route_key: "project".into(),
                shared_group: Some("project_manifold".into()),
                width: 1.75,
                palette: IsoPalette::Purple,
                rail_style: BeltRailStyle::Solid,
                chevron_style: BeltChevronStyle::Single,
                active_flow: has_proj_clauses,
                label: Some("PROJ".into()),
                start: BeltTerminal {
                    anchor: exit_proj_pt,
                    dir: IsoDir::PosX,
                    stub_len: 1.2,
                },
                end: BeltTerminal {
                    anchor: IsoCoord::new(manifold_x, exit_proj_pt.y, 0.0),
                    dir: IsoDir::NegX,
                    stub_len: 1.2,
                },
                inspect: Some(InspectInfo {
                    title: "Project Branch Trunk".into(),
                    badge: "0 projects".into(),
                    accent: "#7e22ce".into(),
                    subtitle: Some("Auto-extends procedurally as tracked projects are registered on the floor".into()),
                    body: None,
                    fields: vec![],
                }),
            });
            primitives.push(RenderPrimitive::PortDock {
                id: "proj_manifold_stub".into(),
                node_id: "router_splitter".into(),
                role: "input".into(),
                x: manifold_x,
                y: exit_proj_pt.y - 1.3,
                z: 0.0,
                w: 2.1,
                d: 2.6,
                facing: IsoDir::NegX,
                stencil: "+PROJ".into(),
                palette: IsoPalette::Purple,
                active: false,
                queued_count: 0,
                inspect: Some(InspectInfo {
                    title: "Project Branch Manifold (Ready)".into(),
                    badge: "0 PROJECTS".into(),
                    accent: "#7e22ce".into(),
                    subtitle: Some("Extends automatically as tracked projects are registered on the floor".into()),
                    body: None,
                    fields: vec![],
                }),
            });
        } else {
            for pidx in 0..total_project_slots {
                let node_key = format!("project:{pidx}");
                let pcell = self.anchor(&node_key, project_fallback(pidx));
                let dock_entry_x = pcell.x - 2.1;
                let dock_y = pcell.y + 6.2;
                let pal = project_palette(pidx);
                let letter = ((b'A' + (pidx as u8).min(25)) as char).to_string();
                let pid_opt = if pidx < self.projects.len() {
                    Some(self.projects[pidx].id.clone())
                } else {
                    self.pending_project_slots
                        .get(pidx - self.projects.len())
                        .cloned()
                };
                let spur_active = pid_opt.as_deref().is_some_and(|pid| {
                    self.routed_clauses
                        .iter()
                        .any(|c| c.project_id.as_deref() == Some(pid))
                });

                belt_router.add_belt(BeltSpec {
                    id: format!("belt_branch_proj_{pidx}"),
                    node_id: "router_splitter".into(),
                    route_key: format!("project:{pidx}"),
                    shared_group: Some("project_manifold".into()),
                    width: 1.65,
                    palette: pal,
                    rail_style: BeltRailStyle::Solid,
                    chevron_style: BeltChevronStyle::Single,
                    active_flow: spur_active,
                    label: Some(letter.clone()),
                    start: BeltTerminal {
                        anchor: exit_proj_pt,
                        dir: IsoDir::PosX,
                        stub_len: 2.2,
                    },
                    end: BeltTerminal {
                        anchor: IsoCoord::new(dock_entry_x, dock_y, 0.0),
                        dir: IsoDir::NegX,
                        stub_len: 1.5,
                    },
                    inspect: Some(InspectInfo {
                        title: format!(
                            "Project {} Branch Belt ({})",
                            letter,
                            pid_opt.as_deref().unwrap_or("pending")
                        ),
                        badge: format!("slot {pidx}"),
                        accent: pal.colors().stroke.into(),
                        subtitle: Some("Procedural solid-rail spine auto-extending around obstacles to this project's input dock".into()),
                        body: None,
                        fields: vec![],
                    }),
                });

                // If `ClauseRouted` arrived before `ProjectUpserted`, render a receiving stub dock at the reserved slot
                if pidx >= self.projects.len()
                    && let Some(pending_pid) = pid_opt
                {
                    primitives.push(RenderPrimitive::PortDock {
                        id: format!("p_in_dock_{pending_pid}"),
                        node_id: "router_splitter".into(),
                        role: "input".into(),
                        x: pcell.x - 2.1,
                        y: pcell.y + 4.9,
                        z: 0.0,
                        w: 2.1,
                        d: 2.6,
                        facing: IsoDir::NegX,
                        stencil: format!("+{letter}"),
                        palette: IsoPalette::Purple,
                        active: true,
                        queued_count: 1,
                        inspect: Some(InspectInfo {
                            title: format!("Incoming Project Dock ({pending_pid})"),
                            badge: "REGISTERING".into(),
                            accent: "#7e22ce".into(),
                            subtitle: Some("Reserved project floor slot awaiting ProjectUpserted".into()),
                            body: None,
                            fields: vec![],
                        }),
                    });
                }
            }
        }

        let belt_network = belt_router.route_all();
        primitives.extend(belt_network.into_primitives());

        // -------------------------------------------------------------------
        // CHOPPED-TOGETHER BURST BUNDLE PARCELS (History Stack `out` -> `belt_history_to_cat` -> Categorizer `in`)
        // Sealed multi-message bursts ride the procedural orange conveyor straight into the Cutter!
        // -------------------------------------------------------------------
        if let Some(belt_rule) = self
            .rules
            .find(VizEventKind::BurstFlushed, BehaviorOp::SlideOnBelt)
        {
            let default_pal = palette_for_part(belt_rule.part, IsoPalette::Orange);
            let burst_in_path = belt_network.direct_carry_path(
                history_out_center,
                "belt_history_to_cat",
                cat_in_center,
            );
            let cat_cutter_intake = belt_cell.add(1.6, 4.0, 1.15);
            let active_burst_count = on_belt_bursts.len().max(1);
            let mut active_slot = 0usize;

            for burst in &self.flushed_bursts {
                let is_processing = burst.status == BurstBeltStatus::Processing;
                let is_failed = burst.status == BurstBeltStatus::Failed;
                let is_consumed = burst.status == BurstBeltStatus::Consumed;
                let slot = if is_consumed {
                    0
                } else {
                    let s = active_slot;
                    active_slot += 1;
                    s
                };
                let pal = if is_failed {
                    IsoPalette::Red
                } else if is_processing {
                    IsoPalette::Yellow
                } else {
                    default_pal
                };
                let glyph = if is_processing {
                    format!("B{}…", burst.burst_seq)
                } else if is_failed {
                    format!("B{}!", burst.burst_seq)
                } else {
                    format!("B{}", burst.burst_seq)
                };
                let sub_glyph = if burst.count > 1 {
                    Some(format!("×{}", burst.count))
                } else {
                    None
                };
                let status_label = match burst.status {
                    BurstBeltStatus::Queued => "QUEUED ON BELT",
                    BurstBeltStatus::Processing => "CUTTING (LLM…)",
                    BurstBeltStatus::Failed => "FAILED",
                    BurstBeltStatus::Consumed => "CONSUMED",
                };
                primitives.push(RenderPrimitive::ConveyorParcel {
                    id: format!("burst_parcel_{}", burst.burst_seq),
                    route_id: format!("burst_route_{}", burst.burst_seq),
                    burst_id: burst.burst_id.clone(),
                    clause_index: 0,
                    route_seq: burst.burst_seq,
                    batch_slot: slot,
                    batch_size: active_burst_count,
                    lane: "burst_in".to_string(),
                    target_node_id: "belt".to_string(),
                    exit_id: String::new(),
                    shape: ParcelShape::Bundle,
                    glyph,
                    sub_glyph,
                    palette: pal,
                    path: burst_in_path.clone(),
                    splitter_waypoint_index: 0,
                    entry_target: cat_cutter_intake,
                    factory_claimed: is_consumed,
                    inspect: Some(InspectInfo {
                        title: format!("Burst Bundle B{} ({status_label})", burst.burst_seq),
                        badge: burst.flush_reason.as_str().to_string(),
                        accent: if is_failed { "#dc2626".into() } else { "#e8590c".into() },
                        subtitle: Some(format!(
                            "m{}..m{} ({} message{} chopped together)",
                            burst.first_seq,
                            burst.last_seq,
                            burst.count,
                            if burst.count == 1 { "" } else { "s" }
                        )),
                        body: Some(burst.preview.clone()),
                        fields: vec![
                            ("Burst ID".into(), burst.burst_id.clone()),
                            ("Conveyor State".into(), status_label.into()),
                            ("Cutoff Trigger".into(), burst.flush_reason.as_str().into()),
                        ],
                    }),
                });
            }
        }

        // -------------------------------------------------------------------
        // OUTGOING CHAT REPLY PARCELS (ONLY from Shared Outbound Chat Bus -> History Stack)
        // Delivered assistant messages ride `belt_outbound_to_history` as physical green reply boxes!
        // -------------------------------------------------------------------
        if !self.outbound_deliveries.is_empty() {
            let outbound_chat_path = belt_network.direct_carry_path(
                outbound_out_center,
                "belt_outbound_to_history",
                history_chat_in_center,
            );
            let history_entry_target = history_cell.add(14.3, 3.5, 1.35);
            for (didx, deliv) in self.outbound_deliveries.iter().enumerate() {
                let pal = if deliv.fallback_used {
                    IsoPalette::Yellow
                } else {
                    IsoPalette::Green
                };
                let sub_glyph = if deliv.composed {
                    Some(format!("{}→1", deliv.items.len()))
                } else if deliv.fallback_used {
                    Some("!".to_string())
                } else {
                    None
                };
                let mode_badge = if deliv.composed {
                    format!("COMPOSED {}→1", deliv.items.len())
                } else if deliv.fallback_used {
                    "FALLBACK".to_string()
                } else {
                    "DIRECT (1)".to_string()
                };
                primitives.push(RenderPrimitive::ConveyorParcel {
                    id: format!("outbound_parcel_{}", deliv.batch_id),
                    route_id: format!("bus_out_{}", deliv.batch_id),
                    burst_id: deliv
                        .burst_id
                        .clone()
                        .unwrap_or_else(|| deliv.batch_id.clone()),
                    clause_index: didx,
                    route_seq: deliv.seq,
                    batch_slot: 0,
                    batch_size: 1,
                    lane: "outbound_chat".to_string(),
                    target_node_id: "history".to_string(),
                    exit_id: String::new(),
                    shape: ParcelShape::Reply,
                    glyph: format!("a{}", deliv.seq),
                    sub_glyph,
                    palette: pal,
                    path: outbound_chat_path.clone(),
                    splitter_waypoint_index: 0,
                    entry_target: history_entry_target,
                    factory_claimed: true,
                    inspect: Some(InspectInfo {
                        title: format!("Chat Reply a{} (Outbound Chat Bus → History)", deliv.seq),
                        badge: mode_badge,
                        accent: if deliv.fallback_used {
                            "#b45309".into()
                        } else {
                            "#15803d".into()
                        },
                        subtitle: Some(
                            deliv
                                .model
                                .as_deref()
                                .map(|m| format!("Composed on `{m}` · {} item(s)", deliv.items.len()))
                                .unwrap_or_else(|| {
                                    format!("Direct passthrough · {} item(s)", deliv.items.len())
                                }),
                        ),
                        body: Some(deliv.content.clone()),
                        fields: vec![
                            ("Batch ID".into(), deliv.batch_id.clone()),
                            ("Message Seq".into(), format!("a{}", deliv.seq)),
                            ("Delivery Mode".into(), deliv.mode.clone()),
                        ],
                    }),
                });
            }
        }

        // -------------------------------------------------------------------
        // INTERACTIVE ROUTING DECISIONS & PHYSICAL CONVEYOR PARCELS
        // Every parcel rides strictly along the exact 3D top-surface centerline computed by `BeltNetwork`!
        // -------------------------------------------------------------------
        let mut burst_totals: HashMap<&str, usize> = HashMap::new();
        for clause in &self.routed_clauses {
            *burst_totals.entry(clause.burst_id.as_str()).or_insert(0) += 1;
        }
        let mut burst_seen: HashMap<&str, usize> = HashMap::new();

        let mut routes: Vec<RouteDecisionViz> = Vec::with_capacity(self.routed_clauses.len());

        for clause in &self.routed_clauses {
            let route_id = format!("route_{}_{}", clause.burst_id, clause.clause_index);
            let parcel_id = format!("parcel_{}_{}", clause.burst_id, clause.clause_index);
            let batch_slot = {
                let entry = burst_seen.entry(clause.burst_id.as_str()).or_insert(0);
                let cur = *entry;
                *entry += 1;
                cur
            };
            let batch_size = burst_totals
                .get(clause.burst_id.as_str())
                .copied()
                .unwrap_or(1);

            let burst_seq = self
                .flushed_bursts
                .iter()
                .find(|b| b.burst_id == clause.burst_id)
                .map(|b| b.burst_seq);
            let mut linked_prim_ids = vec![parcel_id.clone()];

            let (
                target_node_id,
                target_label,
                to,
                palette,
                short_badge,
                exit_id,
                branch_belt_id,
                shape,
                glyph,
                sub_glyph,
                entry_target,
                factory_claimed,
            ) = match clause.lane.as_str() {
                "general" => {
                    linked_prim_ids.push(format!(
                        "lane_q_item_{}_{}",
                        clause.burst_id, clause.clause_index
                    ));
                    let dock_center = lane_q_cell.add(2.75, 3.85, 0.85);
                    let claimed = self.q_call.burst_id.as_deref() == Some(clause.burst_id.as_str())
                        && self.q_call.status != "idle";
                    (
                        "lane_q".to_string(),
                        "General Q AI Building".to_string(),
                        dock_center,
                        IsoPalette::Cyan,
                        "→ Q AI · in".to_string(),
                        "exit_general".to_string(),
                        "belt_branch_q".to_string(),
                        ParcelShape::Pill,
                        "Q".to_string(),
                        intent_sub_glyph(&clause.intent).map(str::to_string),
                        lane_q_cell.add(6.6, 3.85, 1.35),
                        claimed,
                    )
                }
                "unsure" => {
                    linked_prim_ids.push(format!(
                        "lane_unsure_item_{}_{}",
                        clause.burst_id, clause.clause_index
                    ));
                    let dock_center = lane_unsure_cell.add(2.75, 3.85, 0.85);
                    let claimed = self.unsure_call.burst_id.as_deref()
                        == Some(clause.burst_id.as_str())
                        && self.unsure_call.status != "idle";
                    (
                        "lane_unsure".to_string(),
                        "? Lookback AI Building".to_string(),
                        dock_center,
                        IsoPalette::Yellow,
                        "→ ? AI · in".to_string(),
                        "exit_unsure".to_string(),
                        "belt_branch_unsure".to_string(),
                        ParcelShape::Parcel,
                        "?".to_string(),
                        None,
                        lane_unsure_cell.add(6.6, 3.85, 1.35),
                        claimed,
                    )
                }
                "system_ops" => {
                    linked_prim_ids.push(format!(
                        "lane_ops_item_{}_{}",
                        clause.burst_id, clause.clause_index
                    ));
                    let dock_center = lane_ops_cell.add(2.75, 3.85, 0.85);
                    let claimed = self.ops_call.burst_id.as_deref()
                        == Some(clause.burst_id.as_str())
                        && self.ops_call.status != "idle";
                    (
                        "lane_ops".to_string(),
                        "System Ops & Cluster Gate".to_string(),
                        dock_center,
                        IsoPalette::Blue,
                        "→ OPS · in".to_string(),
                        "exit_ops".to_string(),
                        "belt_branch_ops".to_string(),
                        ParcelShape::Loupe,
                        "OPS".to_string(),
                        None,
                        lane_ops_cell.add(6.6, 3.85, 1.35),
                        claimed,
                    )
                }
                "fluff" => {
                    let bin_drop = bin_cell.add(4.5, 3.45, 1.6);
                    (
                        "fluff_bin".to_string(),
                        "Cancel / Fluff Bin".to_string(),
                        bin_drop,
                        IsoPalette::Red,
                        "→ bin · fluff".to_string(),
                        "exit_fluff".to_string(),
                        "belt_branch_fluff".to_string(),
                        ParcelShape::Chip,
                        "⊘".to_string(),
                        None,
                        bin_cell.add(4.5, 3.45, 1.0),
                        false,
                    )
                }
                _ => {
                    let slot_opt = clause
                        .project_id
                        .as_deref()
                        .and_then(|pid| resolve_project_slot(pid));
                    if let Some((pidx, proj_name, is_registered)) =
                        slot_opt.filter(|(i, _, _)| *i < MAX_RENDERED_PROJECTS)
                    {
                        let pid = clause.project_id.clone().unwrap_or_else(|| proj_name.clone());
                        let node_key = format!("project:{pidx}");
                        let pcell = self.anchor(&node_key, project_fallback(pidx));
                        let pal = if clause.lane == "new_project" {
                            IsoPalette::Purple
                        } else {
                            project_palette(pidx)
                        };
                        let letter = ((b'A' + (pidx as u8).min(25)) as char).to_string();
                        if let Some(wid) = &clause.work_id {
                            linked_prim_ids.push(format!("pwork_{pid}_{wid}"));
                            linked_prim_ids.push(format!("pactive_{pid}_{wid}"));
                        } else {
                            linked_prim_ids.push(format!("p_in_dock_{pid}"));
                            linked_prim_ids.push(format!("pagent_cube_{pid}"));
                        }
                        let dock_center = pcell.add(-1.05, 6.2, 0.72);
                        let entry_pt = pcell.add(1.85, 6.1, 1.35);
                        let badge = if let Some(wid) = &clause.work_id {
                            if clause.priority > 0 {
                                format!("→ {pid} · {wid} (p={})", clause.priority)
                            } else {
                                format!("→ {pid} · {wid}")
                            }
                        } else if clause.lane == "new_project" {
                            format!("→ NEW · {pid}")
                        } else if clause.intent == "question" {
                            format!("→ {pid} · question")
                        } else {
                            format!("→ {pid} · in")
                        };
                        let claimed = if clause.lane == "new_project" {
                            is_registered
                        } else {
                            self.project_calls.get(&pid).is_some_and(|c| {
                                c.burst_id.as_deref() == Some(clause.burst_id.as_str())
                                    && c.status != "idle"
                            })
                        };
                        let glyph = if clause.lane == "new_project" {
                            format!("+{letter}")
                        } else {
                            letter
                        };
                        let sub = if clause.lane == "new_project" {
                            Some("★".to_string())
                        } else {
                            intent_sub_glyph(&clause.intent).map(str::to_string)
                        };
                        (
                            node_key,
                            format!("{proj_name} ({pid})"),
                            dock_center,
                            pal,
                            badge,
                            "exit_project".to_string(),
                            format!("belt_branch_proj_{pidx}"),
                            ParcelShape::Ticket,
                            glyph,
                            sub,
                            entry_pt,
                            claimed,
                        )
                    } else {
                        let pid = clause
                            .project_id
                            .clone()
                            .unwrap_or_else(|| clause.lane.clone());
                        let fallback_pt = IsoCoord::new(manifold_x, exit_proj_pt.y, 0.56);
                        let shape = if clause.lane == "discovery" {
                            ParcelShape::Loupe
                        } else {
                            ParcelShape::Ticket
                        };
                        let glyph = if clause.lane == "discovery" {
                            "⌕".to_string()
                        } else {
                            "P".to_string()
                        };
                        (
                            "global".to_string(),
                            format!("Project ({pid})"),
                            fallback_pt,
                            IsoPalette::Purple,
                            format!("→ {pid}"),
                            "exit_project".to_string(),
                            "belt_branch_proj_trunk".to_string(),
                            shape,
                            glyph,
                            None,
                            IsoCoord::new(manifold_x + 1.4, exit_proj_pt.y, 0.8),
                            false,
                        )
                    }
                }
            };

            let (parcel_path, splitter_waypoint_index) = belt_network.carry_path(
                cat_out_center,
                "belt_cat_out",
                splitter_center,
                &branch_belt_id,
                to,
            );
            let inspect = InspectInfo {
                title: format!("Clause #{}: {}", clause.clause_index + 1, clause.title),
                badge: format!("{} · {}", clause.lane, clause.intent),
                accent: palette.colors().stroke.into(),
                subtitle: Some(clause.action_summary.clone()),
                body: Some(clause.directive.clone()),
                fields: vec![
                    ("Destination".into(), target_label.clone()),
                    ("LLM Reasoning".into(), clause.reasoning.clone()),
                ],
            };

            if self
                .rules
                .find(VizEventKind::ClauseRouted, BehaviorOp::EmitClauseTray)
                .is_some()
            {
                primitives.push(RenderPrimitive::ConveyorParcel {
                    id: parcel_id,
                    route_id: route_id.clone(),
                    burst_id: clause.burst_id.clone(),
                    clause_index: clause.clause_index,
                    route_seq: clause.route_seq,
                    batch_slot,
                    batch_size,
                    lane: clause.lane.clone(),
                    target_node_id: target_node_id.clone(),
                    exit_id,
                    shape,
                    glyph,
                    sub_glyph,
                    palette,
                    path: parcel_path,
                    splitter_waypoint_index,
                    entry_target,
                    factory_claimed,
                    inspect: Some(inspect),
                });
            }

            let color = palette.colors().stroke.to_string();
            routes.push(RouteDecisionViz {
                id: route_id,
                burst_id: clause.burst_id.clone(),
                burst_seq,
                clause_index: clause.clause_index,
                lane: clause.lane.clone(),
                intent: clause.intent.clone(),
                flow_kind: "route".to_string(),
                from_node_id: "belt".to_string(),
                project_id: clause.project_id.clone(),
                work_id: clause.work_id.clone(),
                model: Some(self.categorizer_call.model_label().to_string()),
                priority: clause.priority,
                title: clause.title.clone(),
                directive: clause.directive.clone(),
                reasoning: clause.reasoning.clone(),
                action_summary: clause.action_summary.clone(),
                target_node_id,
                target_label,
                linked_prim_ids,
                from: cat_out_center,
                to,
                palette,
                color,
                short_badge,
            });
        }

        // -------------------------------------------------------------------
        // PROJECT AGENT AI TOOL ARCS (Exact Tool Deck Cube -> Todo Stack / Lease / Builder / Bus)
        // Driven by real LLM tool choices observed via `harness::Hook::before_tool` & `after_tool`!
        // -------------------------------------------------------------------
        for tc in self.project_tool_calls.iter().rev().take(6).rev() {
            let Some(pidx) = self.projects.iter().position(|p| p.id == tc.project_id) else {
                continue;
            };
            if pidx >= MAX_RENDERED_PROJECTS {
                continue;
            }
            let proj = &self.projects[pidx];
            let node_key = format!("project:{pidx}");
            let pcell = self.anchor(&node_key, project_fallback(pidx));

            let from_coord = project_tool_center(pcell, &tc.tool_name);
            let tool_meta = ProjectManagerTool::from_name(&tc.tool_name);
            let target = tool_meta
                .map(|t| t.target())
                .unwrap_or(ToolTarget::TodoStack);
            let is_read_only_inspect = tool_meta.is_some_and(|t| t.group() == ToolGroup::Inspect);

            let (to_coord, target_label) = match target {
                ToolTarget::TodoStack => (
                    pcell.add(9.8, 3.8, 2.55),
                    format!("{} Todo Stack", proj.id),
                ),
                ToolTarget::Summary => (
                    pcell.add(13.2, 6.8, 1.85),
                    format!("{} Rolling Summary (sum)", proj.id),
                ),
                ToolTarget::PropertySteward => (
                    pcell.add(4.85, 1.8, 1.85),
                    format!("{} Property Steward (git_repo)", proj.id),
                ),
                ToolTarget::StackLease => {
                    let slots = effective_builder_slots(proj);
                    let h_hint = extract_harness_hint_from_text(&tc.arguments_summary)
                        .or_else(|| {
                            tc.result_summary
                                .as_deref()
                                .and_then(extract_harness_hint_from_text)
                        })
                        .unwrap_or(&proj.builder_harness);
                    (
                        builder_bay_lease_center(pcell, &slots, Some(h_hint)),
                        format!(
                            "{} Protocol Bridge ({} StackLease)",
                            proj.id, h_hint
                        ),
                    )
                }
                ToolTarget::BuilderThread => {
                    let slots = effective_builder_slots(proj);
                    let h_hint = extract_harness_hint_from_text(&tc.arguments_summary)
                        .or_else(|| {
                            tc.result_summary
                                .as_deref()
                                .and_then(extract_harness_hint_from_text)
                        })
                        .unwrap_or(&proj.builder_harness);
                    (
                        builder_bay_reactor_center(pcell, &slots, Some(h_hint)),
                        format!("{} Builder Bay ({})", proj.id, h_hint),
                    )
                }
                ToolTarget::BuilderWorkspace => (
                    pcell.add(8.3, 27.5, 1.5),
                    format!("{} Builder Git Workspace", proj.id),
                ),
                ToolTarget::OutboundBus => (
                    outbound_bus_cell.add(2.7, 4.0, 1.55),
                    "Outbound Chat Bus (in)".to_string(),
                ),
                ToolTarget::SpecialistAgent => (
                    pcell.add(5.6, 9.6, 1.55),
                    format!("{} Specialist Agent Dock", proj.id),
                ),
                ToolTarget::ClusterMesh => (
                    lane_ops_cell.add(6.9, 3.8, 2.2),
                    "System Ops & Cluster Gate (lane_ops)".to_string(),
                ),
                ToolTarget::StackUnchanged
                | ToolTarget::ModelTurn
                | ToolTarget::ClauseChute
                | ToolTarget::ChatOutput
                | ToolTarget::RuntimeConfig
                | ToolTarget::HostTerminal
                | ToolTarget::BrowserHost => (
                    pcell.add(9.8, 3.8, 2.0),
                    format!("{} Stack (kept unchanged)", proj.id),
                ),
            };

            let (pal, color, suffix) = match tc.status.as_str() {
                "calling" => (IsoPalette::Orange, "#ea580c".to_string(), "…"),
                "failed" => (IsoPalette::Red, "#dc2626".to_string(), " !"),
                _ if is_read_only_inspect || target == ToolTarget::StackUnchanged => {
                    (IsoPalette::Cyan, "#0e7490".to_string(), " ✓")
                }
                _ => (IsoPalette::Green, "#15803d".to_string(), " ✓"),
            };

            let burst_seq = self
                .flushed_bursts
                .iter()
                .find(|b| b.burst_id == tc.burst_id)
                .map(|b| b.burst_seq);
            let model_opt = self
                .project_calls
                .get(&proj.id)
                .map(|c| c.model_label().to_string());

            routes.push(RouteDecisionViz {
                id: format!("tool_hook_{}_{}", tc.project_id, tc.tool_call_id),
                burst_id: tc.burst_id.clone(),
                burst_seq,
                clause_index: 0,
                lane: "tool_hook".to_string(),
                intent: tc.tool_name.clone(),
                flow_kind: "tool_hook".to_string(),
                from_node_id: node_key.clone(),
                project_id: Some(proj.id.clone()),
                work_id: None,
                model: model_opt,
                priority: 0,
                title: format!("AI Tool Call: {}", tc.tool_name),
                directive: tc
                    .result_summary
                    .clone()
                    .unwrap_or_else(|| tc.arguments_summary.clone()),
                reasoning: format!(
                    "`{}` Project Manager LLM chose to call tool `{}` ({}) — observed via `harness::Hook` ({}).",
                    proj.id, tc.tool_name, tc.arguments_summary, tc.status
                ),
                action_summary: format!("{} LLM → tool `{}` ({})", proj.id, tc.tool_name, tc.status),
                target_node_id: node_key,
                target_label,
                linked_prim_ids: vec![
                    format!("pagent_cube_{}", proj.id),
                    format!("ptool_{}_{}", proj.id, tc.tool_name),
                ],
                from: from_coord,
                to: to_coord,
                palette: pal,
                color,
                short_badge: format!("tool · {}{}", tc.tool_name, suffix),
            });
        }

        // -------------------------------------------------------------------
        // FEEDER DISPATCH & BUILDER CHECKPOINT ARCS (Project AI <-> Builder Station)
        // -------------------------------------------------------------------
        for flow in self.feeder_flows.iter().rev().take(6).rev() {
            let Some(pidx) = self.projects.iter().position(|p| p.id == flow.project_id) else {
                continue;
            };
            if pidx >= MAX_RENDERED_PROJECTS {
                continue;
            }
            let proj = &self.projects[pidx];
            let node_key = format!("project:{pidx}");
            let pcell = self.anchor(&node_key, project_fallback(pidx));
            let slots = effective_builder_slots(proj);
            let slot_idx = find_slot_index(&slots, Some(&flow.harness));
            let (bay_x, bay_w) = builder_bay_layout(pcell, slots.len(), slot_idx);
            let ai_pos = pcell.add(2.95, 6.1, 4.0);
            let bridge_pos = builder_bay_lease_center(pcell, &slots, Some(&flow.harness));
            let builder_pos = builder_bay_reactor_center(pcell, &slots, Some(&flow.harness));
            let worker_label =
                resolve_display_worker_label(&flow.worker_id, self.daemon_topology.as_ref());

            let is_feed = flow.direction == "feed";
            let (from, to, pal, color, short_badge, title, target_label) = if is_feed {
                let is_steer = flow.mode_or_reason.starts_with("steer");
                let is_negotiate = flow.mode_or_reason.starts_with("negotiate");
                (
                    bridge_pos,
                    builder_pos,
                    if is_steer {
                        IsoPalette::Red
                    } else if is_negotiate {
                        IsoPalette::Orange
                    } else {
                        harness_bay_palette(&flow.harness)
                    },
                    if is_steer {
                        "#dc2626".to_string()
                    } else if is_negotiate {
                        "#ea580c".to_string()
                    } else {
                        harness_accent_hex(&flow.harness).to_string()
                    },
                    format!("{} → {}", flow.mode_or_reason, flow.harness),
                    format!("Bridge → {} ({})", flow.harness, flow.mode_or_reason),
                    format!("{} Builder Bay ({} @ {})", proj.id, flow.harness, worker_label),
                )
            } else {
                (
                    IsoCoord::new(bay_x + bay_w - 2.0, pcell.y + 27.5, 2.0),
                    ai_pos,
                    IsoPalette::Green,
                    "#15803d".to_string(),
                    format!("{} ({}) → PM", flow.mode_or_reason, flow.harness),
                    format!("Builder Checkpoint ({} · {})", flow.harness, flow.mode_or_reason),
                    format!("{} Project Manager AI", proj.id),
                )
            };
            let linked_bay_prim = if slot_idx == 0 {
                format!("pbuilder_cube_{}", proj.id)
            } else {
                format!("pbuilder_bay_{}_{}_core", proj.id, flow.harness)
            };

            routes.push(RouteDecisionViz {
                id: flow.id.clone(),
                burst_id: flow.id.clone(),
                burst_seq: None,
                clause_index: 0,
                lane: if is_feed { "feeder".into() } else { "checkpoint".into() },
                intent: flow.mode_or_reason.clone(),
                flow_kind: if is_feed { "feeder".into() } else { "checkpoint".into() },
                from_node_id: node_key.clone(),
                project_id: Some(proj.id.clone()),
                work_id: flow.work_ids.first().cloned(),
                model: flow.model.clone(),
                priority: 0,
                title,
                directive: flow.summary.clone(),
                reasoning: format!(
                    "{} on `{}` [{} @ {}] ({})",
                    if is_feed { "Dispatched work to builder" } else { "Received builder checkpoint" },
                    proj.id,
                    flow.harness,
                    flow.worker_id,
                    flow.mode_or_reason
                ),
                action_summary: format!("{} · {}", proj.id, short_badge),
                target_node_id: node_key,
                target_label,
                linked_prim_ids: vec![
                    format!("pagent_cube_{}", proj.id),
                    linked_bay_prim,
                ],
                from,
                to,
                palette: pal,
                color,
                short_badge,
            });
        }

        // -------------------------------------------------------------------
        // OUTGOING ANSWER FLOWS (Legacy direct AI Building -> History Stack when bus wasn't used)
        // -------------------------------------------------------------------
        let history_top_z = (0.74 + (self.history_messages.len().min(12) as f64) * 1.05).min(13.5);
        let history_target = history_cell.add(14.3, 4.0, history_top_z);

        let bus_covered_burst = |bid: &str| -> bool {
            self.outbound_pending
                .iter()
                .any(|i| i.burst_id.as_deref() == Some(bid))
                || self
                    .outbound_composing_items
                    .iter()
                    .any(|i| i.burst_id.as_deref() == Some(bid))
                || self
                    .outbound_deliveries
                    .iter()
                    .any(|d| d.burst_id.as_deref() == Some(bid))
        };

        for ans in &self.answer_flows {
            if bus_covered_burst(&ans.burst_id) {
                continue;
            }
            let burst_seq = self
                .flushed_bursts
                .iter()
                .find(|b| b.burst_id == ans.burst_id)
                .map(|b| b.burst_seq);

            let (from_node_id, from_coord, mut linked, source_label) = match ans.lane.as_str() {
                "general" => (
                    "lane_q".to_string(),
                    lane_q_cell.add(12.0, 4.3, 1.9),
                    vec![
                        format!("lane_q_out_packet_{}", ans.call_id),
                        "lane_q_ai_model".to_string(),
                    ],
                    "General Q AI Building".to_string(),
                ),
                "unsure" => (
                    "lane_unsure".to_string(),
                    lane_unsure_cell.add(12.0, 4.3, 1.9),
                    vec![
                        format!("lane_unsure_out_packet_{}", ans.call_id),
                        "lane_unsure_ai_model".to_string(),
                    ],
                    "? Lookback AI Building".to_string(),
                ),
                "system_ops" => (
                    "lane_ops".to_string(),
                    lane_ops_cell.add(12.0, 4.3, 1.9),
                    vec![
                        format!("lane_ops_out_packet_{}", ans.call_id),
                        "lane_ops_ai_model".to_string(),
                    ],
                    "System Ops & Cluster Gate".to_string(),
                ),
                "project" => {
                    let pidx_opt = ans
                        .project_id
                        .as_deref()
                        .and_then(|pid| self.projects.iter().position(|p| p.id == pid));
                    if let Some(pidx) = pidx_opt.filter(|&i| i < MAX_RENDERED_PROJECTS) {
                        let proj = &self.projects[pidx];
                        let node_key = format!("project:{pidx}");
                        let pcell = self.anchor(&node_key, project_fallback(pidx));
                        (
                            node_key,
                            pcell.add(5.9, 8.1, 1.5),
                            vec![format!("pagent_out_{}", proj.id), format!("pagent_cube_{}", proj.id)],
                            format!("{} AI Building", proj.name),
                        )
                    } else {
                        continue;
                    }
                }
                _ => continue,
            };

            if let Some(seq) = ans.reply_seq {
                linked.push(format!("hist_msg_{seq}"));
            }
            let seq_tag = ans
                .reply_seq
                .map(|s| format!("a{s}"))
                .unwrap_or_else(|| "Chat".to_string());
            let short_badge = format!("out · {} → {}", ans.model, seq_tag);
            routes.push(RouteDecisionViz {
                id: format!("answer_{}", ans.call_id),
                burst_id: ans.burst_id.clone(),
                burst_seq,
                clause_index: 0,
                lane: "answer_out".to_string(),
                intent: "answer".to_string(),
                flow_kind: "answer".to_string(),
                from_node_id,
                project_id: ans.project_id.clone(),
                work_id: None,
                model: Some(ans.model.clone()),
                priority: 0,
                title: format!("Answer Out ({})", ans.model),
                directive: ans.output_preview.clone(),
                reasoning: format!(
                    "{source_label} completed real LLM call {} on `{}` ({} in / {} out tokens) and dispatched answer to Chat ({seq_tag}).",
                    ans.call_id, ans.model, ans.input_tokens, ans.output_tokens
                ),
                action_summary: format!("Dispatched answer from {source_label} → Chat ({seq_tag})"),
                target_node_id: "history".to_string(),
                target_label: format!("Chat & History Stack ({seq_tag})"),
                linked_prim_ids: linked,
                from: from_coord,
                to: history_target,
                palette: IsoPalette::Green,
                color: "#15803d".to_string(),
                short_badge,
            });
        }

        // -------------------------------------------------------------------
        // SHARED OUTBOUND CHAT BUS FLOWS (Any Component -> Outbound Bus -> Local Chat `a{seq}`)
        // -------------------------------------------------------------------
        let bus_in_target = outbound_bus_cell.add(2.7, 4.0, 1.55);
        let bus_out_origin = outbound_out_center;

        let resolve_bus_source = |item: &crate::events::OutboundItemViz| -> (String, IsoCoord, String) {
            if item.source_component == "general_q" || item.lane == "general" {
                return (
                    "lane_q".to_string(),
                    lane_q_cell.add(12.0, 4.3, 1.9),
                    "Q AI".to_string(),
                );
            }
            if item.source_component == "lookback_ai" || item.lane == "unsure" {
                return (
                    "lane_unsure".to_string(),
                    lane_unsure_cell.add(12.0, 4.3, 1.9),
                    "? AI".to_string(),
                );
            }
            if item.source_component == "system_ops" || item.lane == "system_ops" {
                return (
                    "lane_ops".to_string(),
                    lane_ops_cell.add(12.0, 4.3, 1.9),
                    "System Ops".to_string(),
                );
            }
            if let Some(pid) = item.project_id.as_deref()
                && let Some(pidx) = self.projects.iter().position(|p| p.id == pid)
                && pidx < MAX_RENDERED_PROJECTS
            {
                let pcell = self.anchor(&format!("project:{pidx}"), project_fallback(pidx));
                return (
                    format!("project:{pidx}"),
                    pcell.add(5.9, 8.1, 1.5),
                    pid.to_string(),
                );
            }
            (
                "global".to_string(),
                global_cell.add(3.0, 4.0, 2.1),
                item.source_component.clone(),
            )
        };

        // 1. Live pending or currently-composing items arriving onto the shared bus
        let inflight_group_id = self
            .outbound_composer_call
            .burst_id
            .clone()
            .unwrap_or_else(|| "outbound-pending".to_string());
        for (idx, item) in self
            .outbound_pending
            .iter()
            .chain(self.outbound_composing_items.iter())
            .enumerate()
        {
            let (from_node, from_coord, src_short) = resolve_bus_source(item);
            let (pal, kind_tag) = outbound_kind_visual(&item.kind);
            routes.push(RouteDecisionViz {
                id: format!("bus_in_live_{}", item.id),
                burst_id: inflight_group_id.clone(),
                burst_seq: None,
                clause_index: idx,
                lane: "bus_in".to_string(),
                intent: item.kind.clone(),
                flow_kind: "bus_in".to_string(),
                from_node_id: from_node,
                project_id: item.project_id.clone(),
                work_id: item.work_id.clone(),
                model: None,
                priority: 0,
                title: item
                    .title
                    .clone()
                    .unwrap_or_else(|| format!("{src_short} {kind_tag}")),
                directive: item.content.clone(),
                reasoning: format!(
                    "Published `{}` ({}) from `{}` onto the shared Outbound Chat Bus (short bounded batching window).",
                    item.kind, kind_tag, item.source_component
                ),
                action_summary: format!("{src_short} published {kind_tag} → Outbound Chat Bus"),
                target_node_id: "outbound_bus".to_string(),
                target_label: "Outbound Chat Bus (in)".to_string(),
                linked_prim_ids: vec![format!("outbound_item_{}", item.id)],
                from: from_coord,
                to: bus_in_target,
                palette: pal,
                color: pal.colors().stroke.to_string(),
                short_badge: format!("{src_short} · {kind_tag} → bus"),
            });
        }

        // 2. Delivered bus batches (both incoming component->bus arcs and outgoing bus->Chat arc!)
        let recent_deliveries: Vec<_> = self
            .outbound_deliveries
            .iter()
            .rev()
            .take(3)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        for deliv in recent_deliveries {
            let group_key = deliv.batch_id.clone();
            let burst_seq = deliv.burst_id.as_deref().and_then(|bid| {
                self.flushed_bursts
                    .iter()
                    .find(|b| b.burst_id == bid)
                    .map(|b| b.burst_seq)
            });

            for (idx, item) in deliv.items.iter().enumerate() {
                let (from_node, from_coord, src_short) = resolve_bus_source(item);
                let (pal, kind_tag) = outbound_kind_visual(&item.kind);
                routes.push(RouteDecisionViz {
                    id: format!("bus_in_{}_{}", deliv.batch_id, item.id),
                    burst_id: format!("in-{group_key}"),
                    burst_seq,
                    clause_index: idx,
                    lane: "bus_in".to_string(),
                    intent: item.kind.clone(),
                    flow_kind: "bus_in".to_string(),
                    from_node_id: from_node,
                    project_id: item.project_id.clone(),
                    work_id: item.work_id.clone(),
                    model: None,
                    priority: 0,
                    title: item
                        .title
                        .clone()
                        .unwrap_or_else(|| format!("{src_short} · {kind_tag}")),
                    directive: item.content.clone(),
                    reasoning: format!(
                        "`{}` published typed `{}` onto the shared Outbound Chat Bus (batch `{}`).",
                        item.source_component, item.kind, deliv.batch_id
                    ),
                    action_summary: format!("{src_short} published {kind_tag} → Outbound Bus"),
                    target_node_id: "outbound_bus".to_string(),
                    target_label: "Outbound Chat Bus (in)".to_string(),
                    linked_prim_ids: vec![format!("outbound_item_{}", item.id)],
                    from: from_coord,
                    to: bus_in_target,
                    palette: pal,
                    color: pal.colors().stroke.to_string(),
                    short_badge: format!("{src_short} · {kind_tag} → bus"),
                });
            }

            let (out_pal, out_color, short_badge, summary, reasoning) = if deliv.composed {
                let m = deliv.model.as_deref().unwrap_or("unknown");
                let sources: Vec<String> = deliv
                    .items
                    .iter()
                    .map(|i| format!("{} ({})", i.source_component, i.kind))
                    .collect();
                (
                    IsoPalette::Green,
                    "#15803d".to_string(),
                    format!("bus · {}→1 · {} → a{}", deliv.items.len(), m, deliv.seq),
                    format!(
                        "Composed {} outbound items on `{}` → Chat (a{})",
                        deliv.items.len(),
                        m,
                        deliv.seq
                    ),
                    format!(
                        "Grouped {} compatible items [{}] into one Chat update with a single LLM call on `{}` ({} in / {} out tokens). Delivered directly to local Chat without re-entering input.",
                        deliv.items.len(),
                        sources.join(" + "),
                        m,
                        deliv.input_tokens,
                        deliv.output_tokens
                    ),
                )
            } else if deliv.fallback_used {
                (
                    IsoPalette::Yellow,
                    "#b45309".to_string(),
                    format!("fallback (orig) → a{}", deliv.seq),
                    format!("Composer failed; delivered original unchanged → Chat (a{})", deliv.seq),
                    format!(
                        "Composer failed ({}); fell back to delivering the original item verbatim directly to local Chat without re-entering input.",
                        deliv.fallback_error.as_deref().unwrap_or("unknown error")
                    ),
                )
            } else {
                let src = deliv
                    .items
                    .first()
                    .map(|i| i.source_component.as_str())
                    .unwrap_or("component");
                (
                    IsoPalette::Cyan,
                    "#0f766e".to_string(),
                    format!("direct (1) → a{}", deliv.seq),
                    format!("Single-item passthrough from `{src}` → Chat (a{})", deliv.seq),
                    format!(
                        "Single item from `{src}` arrived alone in the bounded window — delivered unchanged directly to local Chat with ZERO composer LLM call and no feedback into input."
                    ),
                )
            };

            let mut linked = vec![
                format!("outbound_parcel_{}", deliv.batch_id),
                format!("outbound_bus_out_packet_{}", deliv.batch_id),
                format!("hist_msg_{}", deliv.seq),
            ];
            if deliv.composed {
                linked.push("outbound_composer_model".to_string());
            }

            routes.push(RouteDecisionViz {
                id: format!("bus_out_{}", deliv.batch_id),
                burst_id: group_key,
                burst_seq,
                clause_index: deliv.items.len(),
                lane: if deliv.composed {
                    "bus_composed".to_string()
                } else if deliv.fallback_used {
                    "bus_fallback".to_string()
                } else {
                    "bus_direct".to_string()
                },
                intent: deliv.mode.clone(),
                flow_kind: "bus_out".to_string(),
                from_node_id: "outbound_bus".to_string(),
                project_id: deliv.project_id.clone(),
                work_id: None,
                model: deliv.model.clone(),
                priority: 0,
                title: if deliv.composed {
                    format!(
                        "Bus Composed {}→1 ({})",
                        deliv.items.len(),
                        deliv.model.as_deref().unwrap_or("unknown")
                    )
                } else if deliv.fallback_used {
                    "Bus Fallback Original".to_string()
                } else {
                    "Bus Direct Passthrough (0 LLM calls)".to_string()
                },
                directive: deliv.content.clone(),
                reasoning,
                action_summary: summary,
                target_node_id: "history".to_string(),
                target_label: format!("Local Chat & History Stack (a{})", deliv.seq),
                linked_prim_ids: linked,
                from: bus_out_origin,
                to: history_target,
                palette: out_pal,
                color: out_color,
                short_badge,
            });
        }

        sync_node_group_bounds(&mut nodes, &primitives);

        RenderScene {
            show_grid: self.show_grid,
            show_fs_tree: self.show_fs_tree,
            snap_step: self.snap_step,
            nodes,
            primitives,
            routes,
            active_route_id: self.latest_route_id.clone(),
            courier_missions,
            building_models,
        }
    }

    /// Summarize the active composed contexts currently applied to a target harness for `InspectInfo`.
    fn format_applied_contexts_field(
        &self,
        project_id: Option<&str>,
        extra_attached: &[String],
        role: CompositionRole,
        harness: Option<&str>,
    ) -> String {
        if self.composable_contexts.is_empty() {
            return "(none configured)".to_string();
        }
        let empty: &[String] = &[];
        let (attached, disabled, default_skills) = project_id
            .and_then(|pid| self.project_context_override(pid))
            .map(|ov| {
                (
                    ov.attached_contexts.as_slice(),
                    ov.disabled_contexts.as_slice(),
                    ov.default_skills.as_slice(),
                )
            })
            .unwrap_or((empty, empty, empty));
        let bundle = compose_contexts_for_target(
            &self.composable_contexts,
            project_id,
            attached,
            disabled,
            extra_attached,
            default_skills,
            empty,
            role,
            harness,
        );
        if bundle.active.is_empty() {
            "(none active for this harness)".to_string()
        } else {
            bundle
                .active
                .iter()
                .map(|c| {
                    format!(
                        "{} [{} p={}]",
                        c.short_label,
                        c.kind.as_str().to_ascii_uppercase(),
                        c.priority
                    )
                })
                .collect::<Vec<_>>()
                .join(", ")
        }
    }

    /// Emit the draggable 3D Composable Contexts & Standing Laws Deck (`contexts_hub`)
    /// plus truthful overhead [`RenderPrimitive::ContextWire`] lines pointing from each
    /// Context slab directly to every Project Manager, Builder Bay, Specialist Agent, and
    /// System Ops building where [`compose_contexts_for_target`] actively injects it.
    fn emit_contexts_hub(
        &self,
        hub_cell: IsoCoord,
        agent_hall_ids: &[String],
        agent_hall_cell: IsoCoord,
        lane_ops_cell: IsoCoord,
        nodes: &mut Vec<DraggableNodeInfo>,
        primitives: &mut Vec<RenderPrimitive>,
    ) {
        let mut visible: Vec<&ComposableContext> = self
            .composable_contexts
            .iter()
            .filter(|c| c.kind != ContextKind::Capability)
            .collect();
        if visible.is_empty() {
            return;
        }
        visible.sort_by(|a, b| {
            b.enabled
                .cmp(&a.enabled)
                .then_with(|| a.kind.cmp(&b.kind))
                .then_with(|| b.priority.cmp(&a.priority))
                .then_with(|| a.id.cmp(&b.id))
        });
        visible.truncate(8);

        let (hub_w, hub_d) = contexts_hub_dimensions(visible.len());
        if hub_w <= 0.0 {
            return;
        }

        let ctx_style = |kind: ContextKind, enabled: bool| -> (IsoPalette, &'static str, f64) {
            if !enabled {
                return (IsoPalette::Grey, "#64748b", 0.95);
            }
            match kind {
                ContextKind::Guardrail => (IsoPalette::Orange, "#d97706", 1.65),
                ContextKind::Law => (IsoPalette::Blue, "#4f46e5", 1.45),
                ContextKind::Guidance => (IsoPalette::Cyan, "#0d9488", 1.22),
                ContextKind::Capability => (IsoPalette::Purple, "#7c3aed", 1.12),
            }
        };

        let n = visible.len();
        let row_w = (n as f64) * CONTEXT_SLAB_W + ((n.saturating_sub(1)) as f64) * CONTEXT_SLAB_GAP;
        let start_x = hub_cell.x + ((hub_w - row_w) * 0.5).max(1.0);

        let mut socket_by_id: HashMap<String, IsoCoord> = HashMap::with_capacity(n);
        let mut ctx_by_id: HashMap<String, &ComposableContext> = HashMap::with_capacity(n);
        for (idx, ctx) in visible.iter().enumerate() {
            let sx = start_x + (idx as f64) * (CONTEXT_SLAB_W + CONTEXT_SLAB_GAP);
            let sock = IsoCoord::new(sx + CONTEXT_SLAB_W * 0.5, hub_cell.y + 5.65, 1.05);
            socket_by_id.insert(ctx.id.clone(), sock);
            ctx_by_id.insert(ctx.id.clone(), *ctx);
        }

        // Resolve all truthful ContextWires via `anvil_tools::compose_contexts_for_target`
        // BEFORE building slabs so every slab & banner reflects exact live wire counts.
        let mut wires: Vec<RenderPrimitive> = Vec::new();
        let mut wired_targets_by_ctx: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let empty_slice: &[String] = &[];

        let mut push_bundle_wires = |bundle: anvil_tools::ComposedContextBundle,
                                     wire_suffix: &str,
                                     to_node_id: &str,
                                     target_role: &str,
                                     target_label: String,
                                     delivery_channel: String,
                                     base_to: IsoCoord| {
            let active_count = bundle.active.len();
            for (ridx, resolved) in bundle.active.into_iter().enumerate() {
                let Some(&from) = socket_by_id.get(&resolved.id) else {
                    continue;
                };
                let Some(src_ctx) = ctx_by_id.get(&resolved.id) else {
                    continue;
                };
                let (_, wire_color, _) = ctx_style(resolved.kind, src_ctx.enabled);
                let fan_x = if active_count > 1 {
                    ((ridx as f64) - ((active_count - 1) as f64) * 0.5) * 0.55
                } else {
                    0.0
                };
                let to = IsoCoord::new(base_to.x + fan_x, base_to.y, base_to.z);
                wired_targets_by_ctx
                    .entry(resolved.id.clone())
                    .or_default()
                    .push(target_label.clone());

                let kind_upper = resolved.kind.as_str().to_ascii_uppercase();
                wires.push(RenderPrimitive::ContextWire {
                    id: format!("ctx_wire_{}_{}", resolved.id, wire_suffix),
                    context_id: resolved.id.clone(),
                    context_label: resolved.short_label.clone(),
                    context_kind: resolved.kind.as_str().to_string(),
                    from_node_id: "contexts_hub".into(),
                    to_node_id: to_node_id.to_string(),
                    target_role: target_role.to_string(),
                    target_label: target_label.clone(),
                    from,
                    to,
                    color: wire_color.to_string(),
                    elevated: resolved.kind == ContextKind::Guardrail,
                    dashed: resolved.kind == ContextKind::Guidance,
                    inspect: Some(InspectInfo {
                        title: format!("{} → {}", resolved.name, target_label),
                        badge: format!("{kind_upper} · p{}", resolved.priority),
                        accent: wire_color.to_string(),
                        subtitle: Some(format!(
                            "Applied via {} · {}",
                            resolved.activation_source, delivery_channel
                        )),
                        body: Some(resolved.directive.clone()),
                        fields: vec![
                            ("Context ID".into(), resolved.id.clone()),
                            (
                                "Kind & Priority".into(),
                                format!("{kind_upper} (priority {})", resolved.priority),
                            ),
                            ("Target Harness".into(), target_label.clone()),
                            ("Delivery Channel".into(), delivery_channel.clone()),
                            (
                                "Scope / Source".into(),
                                format!(
                                    "{} ({})",
                                    resolved.scope.as_str(),
                                    resolved.activation_source
                                ),
                            ),
                            (
                                "Responsibility".into(),
                                resolved.responsibility.as_str().to_string(),
                            ),
                            (
                                "Bundled Skills".into(),
                                if resolved.skills.is_empty() {
                                    "(none)".into()
                                } else {
                                    resolved.skills.join(", ")
                                },
                            ),
                        ],
                    }),
                });
            }
        };

        // Pass A: Every rendered project's Project Manager LLM + each Coding Builder Bay
        for (pidx, proj) in self.projects.iter().take(MAX_RENDERED_PROJECTS).enumerate() {
            let node_key = format!("project:{pidx}");
            let pcell = self.anchor(&node_key, project_fallback(pidx));
            let (attached, disabled, default_skills) = self
                .project_context_override(&proj.id)
                .map(|ov| {
                    (
                        ov.attached_contexts.as_slice(),
                        ov.disabled_contexts.as_slice(),
                        ov.default_skills.as_slice(),
                    )
                })
                .unwrap_or((empty_slice, empty_slice, empty_slice));

            let pm_bundle = compose_contexts_for_target(
                &self.composable_contexts,
                Some(&proj.id),
                attached,
                disabled,
                empty_slice,
                default_skills,
                empty_slice,
                CompositionRole::ProjectManager,
                None,
            );
            push_bundle_wires(
                pm_bundle,
                &format!("pm_{}", proj.id),
                &node_key,
                "project_manager",
                format!("PM · {}", proj.id),
                "Project Manager system prompt".into(),
                pcell.add(2.95, 5.1, 3.85),
            );

            let builder_slots = effective_builder_slots(proj);
            let slot_count = builder_slots.len().max(1);
            for (sidx, slot) in builder_slots.iter().enumerate() {
                let (bay_x, bay_w) = builder_bay_layout(pcell, slot_count, sidx);
                let builder_bundle = compose_contexts_for_target(
                    &self.composable_contexts,
                    Some(&proj.id),
                    attached,
                    disabled,
                    empty_slice,
                    default_skills,
                    &slot.skills,
                    CompositionRole::Builder,
                    Some(&slot.harness),
                );
                push_bundle_wires(
                    builder_bundle,
                    &format!("builder_{}_{}", proj.id, slot.harness),
                    &node_key,
                    "builder",
                    format!("{} · {}", slot.harness.to_ascii_uppercase(), proj.id),
                    format!(
                        "stack-contract.md via {} (clean isolated launch)",
                        contract_channel_label(&slot.harness)
                    ),
                    IsoCoord::new(bay_x + bay_w * 0.5, pcell.y + 26.8, 2.35),
                );
            }
        }

        // Pass B: Shared Read-Only Specialist Agent Hall bays
        for (bidx, profile_id) in agent_hall_ids.iter().enumerate() {
            let Some(agent) = self.global_agents.get(profile_id) else {
                continue;
            };
            let bx = agent_hall_cell.x + 1.0 + (bidx as f64) * (AGENT_BAY_W + AGENT_BAY_GAP);
            let by = agent_hall_cell.y + 2.15;
            let spec_bundle = compose_contexts_for_target(
                &self.composable_contexts,
                agent.active_project_id.as_deref(),
                empty_slice,
                empty_slice,
                &agent.process_contexts,
                empty_slice,
                &agent.skills,
                CompositionRole::Specialist,
                None,
            );
            push_bundle_wires(
                spec_bundle,
                &format!("agent_{profile_id}"),
                "agent_hall",
                "specialist",
                format!("AGENT · {profile_id}"),
                "Specialist harness-core system prompt".into(),
                IsoCoord::new(bx + AGENT_BAY_W * 0.5, by + 3.8, 3.35),
            );
        }

        // Pass C: System Ops & Cluster Gate (`lane_ops`)
        let ops_bundle = compose_contexts_for_target(
            &self.composable_contexts,
            None,
            empty_slice,
            empty_slice,
            empty_slice,
            empty_slice,
            empty_slice,
            CompositionRole::SystemOps,
            None,
        );
        push_bundle_wires(
            ops_bundle,
            "ops",
            "lane_ops",
            "system_ops",
            "SYSTEM OPS".into(),
            "System Ops agent system prompt".into(),
            lane_ops_cell.add(8.0, 3.9, 3.65),
        );

        let total_wires = wires.len();
        let enabled_count = visible.iter().filter(|c| c.enabled).count();
        let guardrail_count = visible
            .iter()
            .filter(|c| c.enabled && c.kind == ContextKind::Guardrail)
            .count();
        let law_count = visible
            .iter()
            .filter(|c| c.enabled && c.kind == ContextKind::Law)
            .count();
        let hub_accent = if guardrail_count > 0 && law_count > 0 {
            "#4f46e5"
        } else if guardrail_count > 0 {
            "#d97706"
        } else if enabled_count > 0 {
            "#4f46e5"
        } else {
            "#64748b"
        };

        nodes.push(DraggableNodeInfo {
            node_id: "contexts_hub".into(),
            label: "LAWS & CONTEXTS".into(),
            anchor: hub_cell,
            width: hub_w,
            depth: hub_d,
            bounds: IsoBounds::from_box(
                hub_cell.x,
                hub_cell.y - 0.9,
                hub_cell.z,
                hub_w,
                hub_d + 0.9,
                4.4,
            ),
            accent: hub_accent.into(),
        });

        let mut hub_fields = vec![
            (
                "Active Contexts".into(),
                format!("{enabled_count}/{}", visible.len()),
            ),
            ("Live Target Wires".into(), total_wires.to_string()),
        ];
        for ctx in &visible {
            let targets_desc = wired_targets_by_ctx
                .get(&ctx.id)
                .map(|t| t.join(", "))
                .unwrap_or_else(|| {
                    if ctx.enabled {
                        "(no matching floor targets)".into()
                    } else {
                        "(disabled)".into()
                    }
                });
            hub_fields.push((
                format!(
                    "{} [{} p={}]",
                    ctx.short_label,
                    ctx.kind.as_str().to_ascii_uppercase(),
                    ctx.priority
                ),
                targets_desc,
            ));
        }

        primitives.push(RenderPrimitive::Box {
            id: "contexts_hub_floor".into(),
            node_id: "contexts_hub".into(),
            x: hub_cell.x,
            y: hub_cell.y,
            z: 0.0,
            w: hub_w,
            d: hub_d,
            h: 0.52,
            palette: IsoPalette::Dark,
            opacity: 0.94,
            dashed: false,
            struck: false,
            face_label: None,
            anim: AnimHint::Static,
            inspect: Some(InspectInfo {
                title: "Composable Contexts & Standing Laws Deck".into(),
                badge: format!("{enabled_count} ACTIVE · {total_wires} WIRES"),
                accent: hub_accent.into(),
                subtitle: Some(
                    "Application-level Laws, Guardrails & Guidance wired directly into responsible harnesses".into(),
                ),
                body: Some(
                    "Each slab represents one named composable prompt piece. Overhead wires trace live to every Project Manager, Coding Builder Bay, Specialist Agent, and System Ops station where Anvil injects it.".into(),
                ),
                fields: hub_fields,
            }),
        });

        let banner_w = (hub_w - 2.4).clamp(11.0, 16.0);
        let banner_x = (hub_w - banner_w) * 0.5;
        let banner_sub = if total_wires > 0 {
            format!(
                "{enabled_count} ACTIVE · {total_wires} {}",
                if total_wires == 1 { "WIRE" } else { "WIRES" }
            )
        } else {
            format!("{enabled_count} CONFIGURED · NO TARGETS")
        };
        emit_roadside_banner(
            primitives,
            RoadsideBannerSpec {
                id: "banner_contexts_hub".into(),
                node_id: "contexts_hub".into(),
                origin: hub_cell.add(banner_x, -0.78, 0.0),
                w: banner_w,
                d: 0.46,
                h: 1.82,
                post_h: 1.12,
                facing: IsoDir::PosY,
                headline: "LAWS & CONTEXTS".into(),
                subtitle: Some(banner_sub),
                accent: hub_accent.into(),
                palette: if guardrail_count > 0 && law_count == 0 {
                    IsoPalette::Orange
                } else {
                    IsoPalette::Blue
                },
                lamps: true,
                anim: AnimHint::Static,
                inspect: Some(InspectInfo {
                    title: "Composable Contexts & Standing Laws Deck".into(),
                    badge: format!("{total_wires} WIRES"),
                    accent: hub_accent.into(),
                    subtitle: Some(
                        "Click any slab or wire to inspect & spotlight where that rule applies".into(),
                    ),
                    body: None,
                    fields: vec![],
                }),
            },
        );

        primitives.push(RenderPrimitive::FloorCaption {
            id: "cap_contexts_hub".into(),
            node_id: "contexts_hub".into(),
            at: hub_cell.add(0.4, hub_d + 0.65, 0.0),
            title: "LAWS & CONTEXTS".into(),
            metric: Some(format!(
                "{enabled_count} active · {total_wires} {}",
                if total_wires == 1 { "wire" } else { "wires" }
            )),
            color: hub_accent.into(),
        });

        // Render each individual Context slab + pedestal + priority crown + wire socket jack
        for (idx, ctx) in visible.iter().enumerate() {
            let sx = start_x + (idx as f64) * (CONTEXT_SLAB_W + CONTEXT_SLAB_GAP);
            let (pal, accent, slab_h) = ctx_style(ctx.kind, ctx.enabled);
            let target_list = wired_targets_by_ctx
                .get(&ctx.id)
                .cloned()
                .unwrap_or_default();
            let wire_count = target_list.len();
            let resolved_targets: Vec<String> = ctx
                .resolved_targets()
                .into_iter()
                .map(|t| t.as_str().to_string())
                .collect();
            let kind_upper = ctx.kind.as_str().to_ascii_uppercase();

            let slab_inspect = InspectInfo {
                title: format!("{} ({})", ctx.name, ctx.id),
                badge: if !ctx.enabled {
                    "DISABLED".into()
                } else {
                    format!(
                        "{kind_upper} · p{} · {} {}",
                        ctx.priority,
                        wire_count,
                        if wire_count == 1 { "WIRE" } else { "WIRES" }
                    )
                },
                accent: accent.into(),
                subtitle: Some(if ctx.description.trim().is_empty() {
                    format!(
                        "scope={} · responsibility={}",
                        ctx.scope.as_str(),
                        ctx.responsibility.as_str()
                    )
                } else {
                    ctx.description.clone()
                }),
                body: Some(ctx.directive.clone()),
                fields: vec![
                    (
                        "Wired Into".into(),
                        if target_list.is_empty() {
                            if ctx.enabled {
                                "(no matching harnesses on floor yet)".into()
                            } else {
                                "(disabled globally)".into()
                            }
                        } else {
                            target_list.join(", ")
                        },
                    ),
                    (
                        "Resolved Targets".into(),
                        resolved_targets.join(", "),
                    ),
                    ("Scope".into(), ctx.scope.as_str().to_string()),
                    (
                        "Responsibility".into(),
                        ctx.responsibility.as_str().to_string(),
                    ),
                    (
                        "Bundled Skills".into(),
                        if ctx.skills.is_empty() {
                            "(none)".into()
                        } else {
                            ctx.skills.join(", ")
                        },
                    ),
                    (
                        "Bound Projects".into(),
                        if ctx.bound_projects.is_empty() {
                            "(all non-excluded)".into()
                        } else {
                            ctx.bound_projects.join(", ")
                        },
                    ),
                    (
                        "Excluded Projects".into(),
                        if ctx.excluded_projects.is_empty() {
                            "(none)".into()
                        } else {
                            ctx.excluded_projects.join(", ")
                        },
                    ),
                ],
            };

            // Riser pedestal
            primitives.push(RenderPrimitive::Box {
                id: format!("ctx_pedestal_{}", ctx.id),
                node_id: "contexts_hub".into(),
                x: sx,
                y: hub_cell.y + 1.15,
                z: 0.52,
                w: CONTEXT_SLAB_W,
                d: 4.05,
                h: 0.36,
                palette: IsoPalette::Grey,
                opacity: if ctx.enabled { 0.94 } else { 0.58 },
                dashed: !ctx.enabled,
                struck: false,
                face_label: None,
                anim: AnimHint::Static,
                inspect: Some(slab_inspect.clone()),
            });

            // Main sculpted Context Slab (ID prefix `ctx_slab_` lets IsoViewport spotlight its wires on hover/click!)
            primitives.push(RenderPrimitive::Box {
                id: format!("ctx_slab_{}", ctx.id),
                node_id: "contexts_hub".into(),
                x: sx + 0.2,
                y: hub_cell.y + 1.4,
                z: 0.88,
                w: CONTEXT_SLAB_W - 0.4,
                d: 3.45,
                h: slab_h,
                palette: pal,
                opacity: if ctx.enabled { 0.98 } else { 0.62 },
                dashed: !ctx.enabled,
                struck: !ctx.enabled,
                face_label: Some(ctx.short_label.clone()),
                anim: AnimHint::Static,
                inspect: Some(slab_inspect.clone()),
            });

            // Priority crown cap on top of slab
            primitives.push(RenderPrimitive::Box {
                id: format!("ctx_crown_{}", ctx.id),
                node_id: "contexts_hub".into(),
                x: sx + 1.25,
                y: hub_cell.y + 1.75,
                z: 0.88 + slab_h,
                w: 2.1,
                d: 1.05,
                h: 0.42,
                palette: if !ctx.enabled {
                    IsoPalette::Grey
                } else if ctx.kind == ContextKind::Guardrail {
                    IsoPalette::Yellow
                } else {
                    IsoPalette::Dark
                },
                opacity: if ctx.enabled { 0.98 } else { 0.65 },
                dashed: !ctx.enabled,
                struck: false,
                face_label: Some(if !ctx.enabled {
                    "OFF".into()
                } else if ctx.kind == ContextKind::Guardrail {
                    format!("G·p{}", ctx.priority)
                } else {
                    format!("p{}", ctx.priority)
                }),
                anim: AnimHint::Static,
                inspect: Some(slab_inspect.clone()),
            });

            // South conduit output jack socket where outgoing ContextWires leave
            primitives.push(RenderPrimitive::Box {
                id: format!("ctx_port_{}", ctx.id),
                node_id: "contexts_hub".into(),
                x: sx + (CONTEXT_SLAB_W - 1.3) * 0.5,
                y: hub_cell.y + 5.2,
                z: 0.52,
                w: 1.3,
                d: 0.85,
                h: 0.54,
                palette: if ctx.enabled && wire_count > 0 {
                    pal
                } else {
                    IsoPalette::Grey
                },
                opacity: if ctx.enabled && wire_count > 0 { 1.0 } else { 0.65 },
                dashed: !ctx.enabled || wire_count == 0,
                struck: false,
                face_label: Some(format!("{wire_count}")),
                anim: AnimHint::Static,
                inspect: Some(slab_inspect),
            });
        }

        primitives.extend(wires);
    }

    /// Emit the draggable 3D Cluster Mesh pad (`cluster_mesh`) visualizing the Leader host
    /// (`ubuntu-wsl`) and every peer machine (`archlinux`, `mac-studio`, etc.) side-by-side
    /// with live online status, platform badges, installed harnesses, JIT git bundle sync
    /// conduits, and active remote builder links.
    fn emit_cluster_mesh(
        &self,
        mesh_cell: IsoCoord,
        history_cell: IsoCoord,
        lane_ops_cell: IsoCoord,
        topo: &DaemonTopologyViz,
        nodes: &mut Vec<DraggableNodeInfo>,
        primitives: &mut Vec<RenderPrimitive>,
    ) {
        struct ClusterBayEntry<'a> {
            node_id: &'a str,
            label: &'a str,
            role: &'a str,
            is_local: bool,
            is_leader: bool,
            online: bool,
            os: &'a str,
            environment: &'a str,
            capabilities: &'a [String],
            harnesses: &'a [String],
        }

        let mut bays: Vec<ClusterBayEntry<'_>> = Vec::with_capacity(1 + topo.peers.len());
        let self_label = if topo.node_label.trim().is_empty() {
            topo.node_id.as_str()
        } else {
            topo.node_label.as_str()
        };
        bays.push(ClusterBayEntry {
            node_id: topo.node_id.as_str(),
            label: self_label,
            role: topo.role.as_str(),
            is_local: true,
            is_leader: topo.role.eq_ignore_ascii_case("leader"),
            online: true,
            os: topo.self_os.as_str(),
            environment: topo.self_environment.as_str(),
            capabilities: &topo.self_capabilities,
            harnesses: &topo.self_harnesses,
        });

        let mut sorted_peers: Vec<&crate::scene::DaemonPeerViz> = topo.peers.iter().collect();
        sorted_peers.sort_by(|a, b| {
            b.online
                .cmp(&a.online)
                .then_with(|| a.label.to_ascii_lowercase().cmp(&b.label.to_ascii_lowercase()))
        });
        for p in sorted_peers.into_iter().take(5) {
            let lbl = if p.label.trim().is_empty() {
                p.node_id.as_str()
            } else {
                p.label.as_str()
            };
            bays.push(ClusterBayEntry {
                node_id: p.node_id.as_str(),
                label: lbl,
                role: p.role.as_str(),
                is_local: false,
                is_leader: p.role.eq_ignore_ascii_case("leader"),
                online: p.online,
                os: p.os.as_str(),
                environment: p.environment.as_str(),
                capabilities: &p.capabilities,
                harnesses: &p.harnesses,
            });
        }

        let total_nodes = bays.len();
        let online_nodes = bays.iter().filter(|b| b.online).count();
        let (mesh_w, mesh_d) = cluster_mesh_dimensions(total_nodes);
        let leader_display = bays
            .iter()
            .find(|b| b.is_leader)
            .map(|b| b.label)
            .unwrap_or(self_label);

        let latest_rep = self.recent_replications.last();
        let rep_fresh = latest_rep.is_some_and(|r| self.event_count.saturating_sub(r.tick) <= 4);
        let ops_active = self.ops_call.is_calling();

        nodes.push(DraggableNodeInfo {
            node_id: "cluster_mesh".into(),
            label: "CLUSTER MESH".into(),
            anchor: mesh_cell,
            width: mesh_w,
            depth: mesh_d,
            bounds: IsoBounds::from_box(
                mesh_cell.x,
                mesh_cell.y - 1.2,
                mesh_cell.z,
                mesh_w,
                mesh_d + 1.2,
                5.4,
            ),
            accent: "#0d9488".into(),
        });

        let mut mesh_fields = vec![
            ("Online Nodes".into(), format!("{online_nodes}/{total_nodes}")),
            ("Leader".into(), format!("{leader_display} (term {})", topo.term)),
            ("Mesh".into(), topo.mesh_provider.clone()),
        ];
        for b in &bays {
            mesh_fields.push((
                format!(
                    "{} ({})",
                    b.label,
                    if b.is_leader { "leader" } else { "peer" }
                ),
                format!(
                    "{} · {} · harnesses=[{}]",
                    if b.online { "online" } else { "offline" },
                    cluster_platform_badge(b.os, b.environment, b.capabilities),
                    if b.harnesses.is_empty() {
                        "none".to_string()
                    } else {
                        b.harnesses.join(", ")
                    }
                ),
            ));
        }

        // Foundation Plinth
        primitives.push(RenderPrimitive::Box {
            id: "cluster_mesh_floor".into(),
            node_id: "cluster_mesh".into(),
            x: mesh_cell.x,
            y: mesh_cell.y,
            z: 0.0,
            w: mesh_w,
            d: mesh_d,
            h: 0.45,
            palette: IsoPalette::Cyan,
            opacity: 0.24,
            dashed: false,
            struck: false,
            face_label: None,
            anim: AnimHint::Static,
            inspect: Some(InspectInfo {
                title: "Anvil Cluster Mesh — Live Execution Nodes".into(),
                badge: format!("{online_nodes}/{total_nodes} ONLINE"),
                accent: "#0d9488".into(),
                subtitle: Some(format!(
                    "Leader: {} (t{}) · drag pad to reposition",
                    leader_display, topo.term
                )),
                body: Some(
                    "Live cluster topology showing the elected Leader and every attached peer daemon (such as archlinux or macOS nodes), their advertised harnesses, and real-time JIT git bundle replication.".into(),
                ),
                fields: mesh_fields,
            }),
        });

        // North Roadside Billboard Banner matching Global Context / Global Scheduler
        let banner_sub = if total_nodes == 1 {
            format!("1 NODE · {} (SOLO LEADER)", leader_display.to_ascii_uppercase())
        } else {
            format!(
                "{online_nodes}/{total_nodes} ONLINE · LEAD {}",
                leader_display.to_ascii_uppercase()
            )
        };
        emit_roadside_banner(
            primitives,
            RoadsideBannerSpec {
                id: "cluster_mesh_banner".into(),
                node_id: "cluster_mesh".into(),
                origin: IsoCoord::new(mesh_cell.x + 1.0, mesh_cell.y - 1.15, 0.45),
                w: (mesh_w - 2.0).clamp(11.0, 28.0),
                d: 0.50,
                h: 2.0,
                post_h: 1.5,
                facing: IsoDir::PosY,
                headline: "CLUSTER MESH".into(),
                subtitle: Some(banner_sub.clone()),
                accent: if rep_fresh { "#7c3aed" } else { "#0d9488" }.into(),
                palette: if rep_fresh { IsoPalette::Purple } else { IsoPalette::Cyan },
                lamps: true,
                anim: if rep_fresh || ops_active {
                    AnimHint::PulseActive
                } else {
                    AnimHint::Static
                },
                inspect: Some(InspectInfo {
                    title: "Cluster Mesh Topology".into(),
                    badge: format!("{online_nodes}/{total_nodes} ONLINE"),
                    accent: "#0d9488".into(),
                    subtitle: Some(banner_sub),
                    body: Some(
                        "Shows every node in the Anvil cluster (`ubuntu-wsl`, `archlinux`, etc.) with live heartbeat health, capabilities, harnesses, and JIT project sync links.".into(),
                    ),
                    fields: vec![
                        ("Term".into(), format!("t{}", topo.term)),
                        ("Mesh Provider".into(), topo.mesh_provider.clone()),
                    ],
                }),
            },
        );

        primitives.push(RenderPrimitive::FloorCaption {
            id: "cap_cluster_mesh".into(),
            node_id: "cluster_mesh".into(),
            at: mesh_cell.add(1.0, mesh_d + 1.15, 0.0),
            title: "CLUSTER MESH".into(),
            metric: Some(format!(
                "{online_nodes}/{total_nodes} online · t{}",
                topo.term
            )),
            color: "#0e7490".into(),
        });

        let mut bay_centers: Vec<(&str, &str, IsoCoord, bool)> = Vec::with_capacity(bays.len());

        // Emit each Node Bay side-by-side
        for (idx, bay) in bays.iter().enumerate() {
            let bx = mesh_cell.x + 1.0 + (idx as f64) * (CLUSTER_NODE_BAY_W + CLUSTER_NODE_BAY_GAP);
            let by = mesh_cell.y + 1.5;
            let bay_center = IsoCoord::new(bx + CLUSTER_NODE_BAY_W * 0.5, by + 4.0, 2.3);
            bay_centers.push((bay.node_id, bay.label, bay_center, bay.online));

            // Determine whether any active project is currently executing or replicated on this node
            let matches_bay = |wid: &str| -> bool {
                let w = wid.trim();
                if w.is_empty() {
                    return false;
                }
                if bay.is_local && w.eq_ignore_ascii_case("local") {
                    return true;
                }
                w.eq_ignore_ascii_case(bay.node_id) || w.eq_ignore_ascii_case(bay.label)
            };
            let hosted_projects: Vec<&str> = self
                .projects
                .iter()
                .filter(|p| {
                    (p.git_repo_state != "missing" && matches_bay(&p.worker_id))
                        || p.replicas.iter().any(|r| matches_bay(r))
                })
                .map(|p| p.id.as_str())
                .collect();
            let active_builder_here = self.projects.iter().any(|p| {
                effective_builder_slots(p)
                    .iter()
                    .any(|s| s.status == "busy" && matches_bay(&s.worker_id))
            });
            let sync_touches_here = rep_fresh
                && latest_rep.is_some_and(|r| {
                    matches_bay(&r.source_worker_id) || matches_bay(&r.target_worker_id)
                });

            let plat_badge = cluster_platform_badge(bay.os, bay.environment, bay.capabilities);
            let role_tag = if bay.is_leader {
                "LEADER"
            } else if bay.online {
                "PEER"
            } else {
                "OFFLINE"
            };
            let accent = if !bay.online {
                "#dc2626"
            } else if bay.is_leader {
                "#0891b2"
            } else if sync_touches_here {
                "#7c3aed"
            } else {
                "#0d9488"
            };
            let crown_pal = if !bay.online {
                IsoPalette::Red
            } else if bay.is_leader {
                IsoPalette::Cyan
            } else if sync_touches_here {
                IsoPalette::Purple
            } else {
                IsoPalette::Green
            };

            let mut bay_fields = vec![
                ("Node ID".into(), bay.node_id.to_string()),
                ("Role".into(), format!("{} ({})", bay.role, if bay.is_local { "local" } else { "remote" })),
                ("Status".into(), if bay.online { "ONLINE".into() } else { "OFFLINE".into() }),
                ("Platform".into(), plat_badge.clone()),
                (
                    "Capabilities".into(),
                    if bay.capabilities.is_empty() {
                        "(none)".into()
                    } else {
                        bay.capabilities.join(", ")
                    },
                ),
                (
                    "Harnesses".into(),
                    if bay.harnesses.is_empty() {
                        "(none advertised)".into()
                    } else {
                        bay.harnesses.join(", ")
                    },
                ),
            ];
            if !hosted_projects.is_empty() {
                bay_fields.push(("Projects / Replicas".into(), hosted_projects.join(", ")));
            }

            let bay_inspect = InspectInfo {
                title: format!(
                    "{} {} ({role_tag})",
                    if bay.is_leader { "★" } else if bay.online { "●" } else { "○" },
                    bay.label
                ),
                badge: if !bay.online {
                    "OFFLINE".into()
                } else if active_builder_here {
                    "BUILDING…".into()
                } else if sync_touches_here {
                    "JIT SYNCING".into()
                } else if bay.is_leader {
                    format!("LEADER t{}", topo.term)
                } else {
                    "ONLINE PEER".into()
                },
                accent: accent.into(),
                subtitle: Some(format!(
                    "{plat_badge} · {} harness{}",
                    bay.harnesses.len(),
                    if bay.harnesses.len() == 1 { "" } else { "es" }
                )),
                body: Some(if bay.is_leader {
                    "Elected cluster Leader coordinating chat intake, Categorizer, Project Managers, Global Scheduler, and JIT git bundle replication.".into()
                } else if bay.online {
                    "Connected remote peer execution daemon participating in heartbeats, control-plane replication, remote coding builds, and JIT git bundle handoffs.".into()
                } else {
                    "Peer daemon is currently offline/unreachable. Leader keeps control plane active and resumes remote execution automatically once it reconnects.".into()
                }),
                fields: bay_fields,
            };

            // A. Heavy Machined Chassis Deck
            primitives.push(RenderPrimitive::Box {
                id: format!("cluster_node_deck_{idx}"),
                node_id: "cluster_mesh".into(),
                x: bx,
                y: by,
                z: 0.45,
                w: CLUSTER_NODE_BAY_W,
                d: 8.6,
                h: 0.52,
                palette: if bay.online { IsoPalette::Dark } else { IsoPalette::Grey },
                opacity: if bay.online { 0.96 } else { 0.58 },
                dashed: !bay.online,
                struck: !bay.online,
                face_label: None,
                anim: AnimHint::Static,
                inspect: Some(bay_inspect.clone()),
            });

            // B. Illuminated Role/Status Bezel along front/north rim of deck
            primitives.push(RenderPrimitive::Box {
                id: format!("cluster_node_rim_{idx}"),
                node_id: "cluster_mesh".into(),
                x: bx + 0.35,
                y: by + 0.25,
                z: 0.97,
                w: CLUSTER_NODE_BAY_W - 0.7,
                d: 0.65,
                h: 0.16,
                palette: crown_pal,
                opacity: if bay.online { 0.98 } else { 0.65 },
                dashed: !bay.online,
                struck: false,
                face_label: None,
                anim: if active_builder_here || sync_touches_here {
                    AnimHint::PulseActive
                } else {
                    AnimHint::Static
                },
                inspect: None,
            });

            // C. 3-Tier Host Compute Tower (pedestal + core + status crown)
            let tx = bx + 3.2;
            let ty = by + 1.55;
            primitives.push(RenderPrimitive::Box {
                id: format!("cluster_node_pedestal_{idx}"),
                node_id: "cluster_mesh".into(),
                x: tx,
                y: ty,
                z: 0.97,
                w: 5.2,
                d: 3.8,
                h: 0.62,
                palette: IsoPalette::Grey,
                opacity: if bay.online { 0.94 } else { 0.55 },
                dashed: !bay.online,
                struck: false,
                face_label: None,
                anim: AnimHint::Static,
                inspect: Some(bay_inspect.clone()),
            });
            primitives.push(RenderPrimitive::Box {
                id: format!("cluster_node_core_{idx}"),
                node_id: "cluster_mesh".into(),
                x: tx + 0.65,
                y: ty + 0.5,
                z: 1.59,
                w: 3.9,
                d: 2.8,
                h: 1.25,
                palette: crown_pal,
                opacity: if bay.online { 0.96 } else { 0.55 },
                dashed: !bay.online,
                struck: !bay.online,
                face_label: Some(if bay.is_leader {
                    "LEAD".into()
                } else if bay.online {
                    "PEER".into()
                } else {
                    "OFF".into()
                }),
                anim: if active_builder_here || sync_touches_here || ops_active {
                    AnimHint::PulseActive
                } else {
                    AnimHint::Static
                },
                inspect: Some(bay_inspect.clone()),
            });

            // D. Crisp Floating Node Nameplate (`ModelTag`) above tower
            let tag_status = if !bay.online {
                "failed"
            } else if active_builder_here || sync_touches_here {
                "calling"
            } else {
                "completed"
            };
            let tag_detail = if !bay.online {
                format!("OFFLINE · {plat_badge}")
            } else if active_builder_here {
                format!("BUILDING · {plat_badge}")
            } else if sync_touches_here {
                format!("JIT SYNC · {plat_badge}")
            } else if bay.is_leader {
                format!("LEADER · {plat_badge}")
            } else {
                format!("PEER · {plat_badge}")
            };
            primitives.push(RenderPrimitive::ModelTag {
                id: format!("cluster_node_tag_{idx}"),
                node_id: "cluster_mesh".into(),
                at: IsoCoord::new(tx + 2.6, ty + 1.9, 3.45),
                model_label: bay.label.to_string(),
                status: tag_status.into(),
                detail: Some(tag_detail),
                inspect: Some(bay_inspect),
            });

            // E. Installed Harness Chips mounted along the front apron of the machine deck
            let shown_harnesses: Vec<&str> = if bay.harnesses.is_empty() {
                vec![]
            } else {
                bay.harnesses.iter().take(4).map(String::as_str).collect()
            };
            let chip_count = shown_harnesses.len();
            if chip_count > 0 {
                let chip_w = 2.45;
                let chip_gap = 0.35;
                let row_w =
                    (chip_count as f64) * chip_w + ((chip_count - 1) as f64) * chip_gap;
                let start_x = bx + (CLUSTER_NODE_BAY_W - row_w) * 0.5;
                for (hidx, hname) in shown_harnesses.iter().enumerate() {
                    let cx = start_x + (hidx as f64) * (chip_w + chip_gap);
                    primitives.push(RenderPrimitive::Box {
                        id: format!("cluster_node_harness_{idx}_{hidx}"),
                        node_id: "cluster_mesh".into(),
                        x: cx,
                        y: by + 6.15,
                        z: 0.97,
                        w: chip_w,
                        d: 1.9,
                        h: 0.58,
                        palette: harness_bay_palette(hname),
                        opacity: if bay.online { 0.94 } else { 0.45 },
                        dashed: !bay.online,
                        struck: false,
                        face_label: Some(hname.to_ascii_lowercase()),
                        anim: AnimHint::Static,
                        inspect: Some(InspectInfo {
                            title: format!("{} Harness on {}", hname.to_ascii_uppercase(), bay.label),
                            badge: if bay.online { "READY".into() } else { "OFFLINE".into() },
                            accent: harness_accent_hex(hname).into(),
                            subtitle: Some(format!("Advertised by `{}` over cluster heartbeats", bay.label)),
                            body: Some(
                                "Available coding builder harness executable directly on this node's filesystem.".into(),
                            ),
                            fields: vec![
                                ("Node".into(), bay.label.to_string()),
                                ("Harness".into(), (*hname).to_string()),
                            ],
                        }),
                    });
                }
            }
        }

        // F. Cluster Mesh Interconnect Bus between Leader bay (idx 0) and every Peer bay (idx 1..N)
        if let Some((_, _, lead_center, _)) = bay_centers.first().copied() {
            for (pidx, (_, _, peer_center, peer_online)) in bay_centers.iter().enumerate().skip(1) {
                primitives.push(RenderPrimitive::Connector {
                    id: format!("conn_cluster_bus_0_{pidx}"),
                    from: IsoCoord::new(lead_center.x + 2.6, lead_center.y, 1.8),
                    to: IsoCoord::new(peer_center.x - 2.6, peer_center.y, 1.8),
                    color: if *peer_online { "#0d9488".into() } else { "#94a3b8".into() },
                    dashed: !*peer_online,
                    animated: *peer_online,
                });
            }
        }

        // G. Live JIT Git Bundle Replication Arc + Badge between Source & Target Node Bays!
        if let Some(rep) = latest_rep {
            let find_center = |wid: &str| -> Option<IsoCoord> {
                let w = wid.trim();
                bay_centers
                    .iter()
                    .find(|(nid, lbl, _, _)| {
                        w.eq_ignore_ascii_case(nid)
                            || w.eq_ignore_ascii_case(lbl)
                            || (w.eq_ignore_ascii_case("local") && *nid == topo.node_id)
                    })
                    .map(|(_, _, c, _)| *c)
            };
            if let (Some(src_c), Some(dst_c)) = (
                find_center(&rep.source_worker_id),
                find_center(&rep.target_worker_id),
            ) {
                primitives.push(RenderPrimitive::Connector {
                    id: format!("conn_cluster_jit_sync_{}", rep.sync_generation),
                    from: IsoCoord::new(src_c.x, src_c.y - 1.2, 2.75),
                    to: IsoCoord::new(dst_c.x, dst_c.y - 1.2, 2.75),
                    color: "#7c3aed".into(),
                    dashed: !rep_fresh,
                    animated: rep_fresh,
                });
                let size_str = format_compact_bytes(rep.bytes_transferred);
                let dirty_str = if rep.dirty_snapshot { " · dirty" } else { "" };
                primitives.push(RenderPrimitive::IsoBadge {
                    id: format!("badge_cluster_jit_sync_{}", rep.sync_generation),
                    node_id: "cluster_mesh".into(),
                    at: IsoCoord::new(
                        (src_c.x + dst_c.x) * 0.5,
                        (src_c.y + dst_c.y) * 0.5 - 1.3,
                        3.55,
                    ),
                    text: format!("⚡ JIT {} · {size_str}{dirty_str}", rep.project_id),
                    bg: if rep_fresh { "#7c3aed".into() } else { "#0f766e".into() },
                    fg: "#ffffff".into(),
                    pulse: rep_fresh,
                    inspect: Some(InspectInfo {
                        title: format!("JIT Git Bundle Sync — {}", rep.project_id),
                        badge: format!("g{} · {size_str}", rep.sync_generation),
                        accent: "#7c3aed".into(),
                        subtitle: Some(format!(
                            "{} → {}",
                            resolve_display_worker_label(&rep.source_worker_id, Some(topo)),
                            resolve_display_worker_label(&rep.target_worker_id, Some(topo))
                        )),
                        body: Some(format!("Target workspace: {}", rep.target_path)),
                        fields: vec![
                            (
                                "Branch".into(),
                                rep.branch.clone().unwrap_or_else(|| "(unborn)".into()),
                            ),
                            (
                                "Dirty Working Tree".into(),
                                if rep.dirty_snapshot { "synced".into() } else { "clean".into() },
                            ),
                            ("Payload".into(), size_str),
                        ],
                    }),
                });
            }
        }

        // H. Subtle dashed mesh telemetry wire from LEADER GATE (`history`) -> CLUSTER MESH west rim
        if !bay_centers.is_empty() {
            primitives.push(RenderPrimitive::Connector {
                id: "conn_leader_gate_to_cluster_mesh".into(),
                from: IsoCoord::new(history_cell.x + 4.2, history_cell.y - 1.05, 0.85),
                to: IsoCoord::new(mesh_cell.x, mesh_cell.y + 4.5, 0.95),
                color: "#0891b2".into(),
                dashed: true,
                animated: ops_active || rep_fresh,
            });
        }

        // I. Live System Ops Gate -> Cluster Mesh inspection wire when System Ops is active
        if ops_active {
            primitives.push(RenderPrimitive::Connector {
                id: "conn_ops_gate_to_cluster_mesh".into(),
                from: lane_ops_cell.add(8.0, 1.5, 3.6),
                to: IsoCoord::new(mesh_cell.x + mesh_w * 0.5, mesh_cell.y + mesh_d, 1.6),
                color: "#0284c7".into(),
                dashed: true,
                animated: true,
            });
        }

        // J. Live Host Ownership & Execution conduits from Cluster Mesh Node Bays -> Bound Project Cards!
        // Unbound cluster projects (`git_repo_state == "missing"`) intentionally draw NO host conduit
        // until a checkout actually materializes on a machine.
        for (pidx, proj) in self.projects.iter().take(MAX_RENDERED_PROJECTS).enumerate() {
            if proj.git_repo_state == "missing" {
                continue;
            }
            let slots = effective_builder_slots(proj);
            let active_slot = slots
                .iter()
                .find(|s| is_remote_worker_id(&s.worker_id, Some(topo)))
                .or_else(|| slots.first());
            let Some(slot) = active_slot else {
                continue;
            };
            let is_remote = is_remote_worker_id(&slot.worker_id, Some(topo));
            let matched_bay = if is_remote {
                bay_centers.iter().skip(1).find(|(nid, lbl, _, _)| {
                    slot.worker_id.eq_ignore_ascii_case(nid)
                        || slot.worker_id.eq_ignore_ascii_case(lbl)
                })
            } else {
                bay_centers.first()
            };
            let Some((_, _, node_center, node_online)) = matched_bay else {
                continue;
            };
            let pcell = self.anchor(&format!("project:{pidx}"), project_fallback(pidx));
            let is_busy = slot.status == "busy";
            let color = if !*node_online {
                "#dc2626"
            } else if is_remote {
                "#0d9488"
            } else {
                "#0891b2"
            };
            primitives.push(RenderPrimitive::Connector {
                id: if is_remote {
                    format!("conn_cluster_peer_to_proj_{}", proj.id)
                } else {
                    format!("conn_cluster_local_to_proj_{}", proj.id)
                },
                from: IsoCoord::new(node_center.x, mesh_cell.y + mesh_d, 1.4),
                to: pcell.add(8.0, 24.75, 1.0),
                color: color.into(),
                dashed: !is_busy,
                animated: *node_online && is_busy,
            });
        }
    }

    /// Emit the Global Scheduler (`scheduler`) station hosting durable one-shot delays (`1×`)
    /// and recurring intervals (`↻`) registered by Project Managers (`schedule_task`).
    /// When due, the Global Scheduler wakes reusable read-only Agents on the Shared Agent Hall
    /// via a wake ping carrying context & references — it NEVER spawns a Courier Bot itself;
    /// the woken Agent delivers its own message to the target Project Manager's Docking Pad.
    fn emit_global_scheduler(
        &self,
        sched_cell: IsoCoord,
        agent_hall_ids: &[String],
        agent_hall_cell: IsoCoord,
        nodes: &mut Vec<DraggableNodeInfo>,
        primitives: &mut Vec<RenderPrimitive>,
    ) {
        let sched_w = 13.0;
        let sched_d = 10.6;
        let mut tasks: Vec<&crate::scene::ScheduledTaskViz> =
            self.scheduled_tasks.values().collect();
        tasks.sort_by(|a, b| {
            b.enabled
                .cmp(&a.enabled)
                .then_with(|| a.next_run_at.cmp(&b.next_run_at))
                .then_with(|| a.task_id.cmp(&b.task_id))
        });

        let active_count = tasks.iter().filter(|t| t.enabled).count();
        let recently_fired = tasks.iter().any(|t| {
            t.last_action == "fired"
                && t.fire_count > 0
                && self.event_count.saturating_sub(t.last_updated_tick) <= 4
        });
        let sched_accent = if recently_fired {
            "#ea580c"
        } else if active_count > 0 {
            "#1d4ed8"
        } else {
            "#0e7490"
        };

        nodes.push(DraggableNodeInfo {
            node_id: "scheduler".into(),
            label: "GLOBAL SCHEDULER".into(),
            anchor: sched_cell,
            width: sched_w,
            depth: sched_d,
            bounds: IsoBounds::from_box(sched_cell.x, sched_cell.y, sched_cell.z, sched_w, sched_d, 4.2),
            accent: sched_accent.into(),
        });

        let task_fields: Vec<(String, String)> = if tasks.is_empty() {
            vec![("Status".into(), "Standing by for `schedule_task` or API timers".into())]
        } else {
            tasks
                .iter()
                .take(6)
                .map(|t| {
                    let kind = if t.schedule_kind == "interval" {
                        let secs = t.interval_secs.unwrap_or(0);
                        if secs >= 60 && secs % 60 == 0 {
                            format!("↻ {}m", secs / 60)
                        } else {
                            format!("↻ {secs}s")
                        }
                    } else {
                        "1× one-shot".to_string()
                    };
                    let obligation = match (&t.required_harness, &t.required_model) {
                        (Some(h), Some(m)) => format!(" [{h} · {m}]"),
                        (Some(h), None) => format!(" [{h}]"),
                        (None, Some(m)) => format!(" [{m}]"),
                        (None, None) => String::new(),
                    };
                    (
                        t.task_id.clone(),
                        format!("{} · {} → {}{}", kind, t.title, t.project_id, obligation),
                    )
                })
                .collect()
        };

        primitives.push(RenderPrimitive::Box {
            id: "scheduler_pad".into(),
            node_id: "scheduler".into(),
            x: sched_cell.x,
            y: sched_cell.y,
            z: 0.0,
            w: sched_w,
            d: sched_d,
            h: 0.55,
            palette: if recently_fired {
                IsoPalette::Orange
            } else if active_count > 0 {
                IsoPalette::Blue
            } else {
                IsoPalette::Cyan
            },
            opacity: 0.90,
            dashed: false,
            struck: false,
            face_label: None,
            anim: AnimHint::Static,
            inspect: Some(InspectInfo {
                title: "Global Scheduler (One-Shot & Interval Clock)".into(),
                badge: if recently_fired {
                    "DISPATCHING".into()
                } else if active_count > 0 {
                    format!("{active_count} ARMED")
                } else {
                    "READY".into()
                },
                accent: sched_accent.into(),
                subtitle: Some(
                    "SQLite-backed global scheduler populated by PM `schedule_task` tool or Studio API".into(),
                ),
                body: Some(
                    "Drives both delayed one-shot checks (`after_secs`) and recurring intervals (`interval_secs`) registered by Project Managers. When due, it pings the target Agent on the Shared Agent Hall with stored context & references to wake it up — the Agent then delivers its message to the Project Manager's Docking Pad.".into(),
                ),
                fields: task_fields,
            }),
        });

        let sched_metric = if active_count > 0 {
            format!(
                "{active_count} armed · {} fired",
                tasks.iter().map(|t| t.fire_count).sum::<u64>()
            )
        } else if !tasks.is_empty() {
            format!(
                "{} done · {} fired",
                tasks.len(),
                tasks.iter().map(|t| t.fire_count).sum::<u64>()
            )
        } else {
            "1× / ↻ ready".to_string()
        };
        emit_roadside_banner(
            primitives,
            RoadsideBannerSpec {
                id: "banner_scheduler".into(),
                node_id: "scheduler".into(),
                origin: sched_cell.add(1.3, -0.78, 0.0),
                w: 10.4,
                d: 0.50,
                h: 1.95,
                post_h: 1.25,
                facing: IsoDir::PosY,
                headline: "⏱ GLOBAL SCHEDULER".into(),
                subtitle: Some(sched_metric.to_ascii_uppercase()),
                accent: sched_accent.into(),
                palette: if recently_fired {
                    IsoPalette::Orange
                } else if active_count > 0 {
                    IsoPalette::Blue
                } else {
                    IsoPalette::Cyan
                },
                lamps: true,
                anim: if recently_fired {
                    AnimHint::PulseActive
                } else {
                    AnimHint::Static
                },
                inspect: Some(InspectInfo {
                    title: "Global Scheduler (One-Shot & Interval Clock)".into(),
                    badge: if recently_fired {
                        "DISPATCHING".into()
                    } else if active_count > 0 {
                        format!("{active_count} ARMED")
                    } else {
                        "READY".into()
                    },
                    accent: sched_accent.into(),
                    subtitle: Some("Single-flight + 0-LLM state-change gated global clock".into()),
                    body: None,
                    fields: vec![],
                }),
            },
        );

        primitives.push(RenderPrimitive::FloorCaption {
            id: "cap_scheduler".into(),
            node_id: "scheduler".into(),
            at: sched_cell.add(0.4, sched_d + 0.65, 0.0),
            title: "GLOBAL SCHEDULER".into(),
            metric: Some(sched_metric),
            color: sched_accent.into(),
        });

        // Header Clock Module
        primitives.push(RenderPrimitive::Box {
            id: "scheduler_clock".into(),
            node_id: "scheduler".into(),
            x: sched_cell.x + 0.6,
            y: sched_cell.y + 0.55,
            z: 0.55,
            w: 4.5,
            d: 2.0,
            h: if recently_fired { 1.35 } else { 1.05 },
            palette: if recently_fired {
                IsoPalette::Orange
            } else {
                IsoPalette::Blue
            },
            opacity: 0.96,
            dashed: false,
            struck: false,
            face_label: Some(if recently_fired {
                "TICK!".into()
            } else {
                "CLOCK".into()
            }),
            anim: if recently_fired {
                AnimHint::PulseActive
            } else {
                AnimHint::Static
            },
            inspect: None,
        });

        // Wake Ping Bus module on the Scheduler pad (pure ping emitter — zero couriers start here!)
        let any_wake_fresh = self
            .agent_wake_pings
            .iter()
            .any(|w| w.source_kind == "scheduler" && self.event_count.saturating_sub(w.tick) <= 6);
        primitives.push(RenderPrimitive::Box {
            id: "scheduler_ping_bus".into(),
            node_id: "scheduler".into(),
            x: sched_cell.x + 5.5,
            y: sched_cell.y + 0.55,
            z: 0.55,
            w: 6.9,
            d: 2.0,
            h: if any_wake_fresh { 0.88 } else { 0.48 },
            palette: if any_wake_fresh {
                IsoPalette::Orange
            } else {
                IsoPalette::Dark
            },
            opacity: 0.94,
            dashed: false,
            struck: false,
            face_label: Some(if any_wake_fresh {
                "PINGING…".into()
            } else {
                "WAKE PING".into()
            }),
            anim: if any_wake_fresh {
                AnimHint::PulseActive
            } else {
                AnimHint::Static
            },
            inspect: Some(InspectInfo {
                title: "Global Scheduler Wake Ping Bus".into(),
                badge: if any_wake_fresh { "PINGING AGENT" } else { "READY" }.into(),
                accent: if any_wake_fresh { "#ea580c" } else { "#1d4ed8" }.into(),
                subtitle: Some(
                    "Wakes reusable read-only Agents on the Shared Agent Hall with PM-set context & references".into(),
                ),
                body: Some(
                    "The Global Scheduler does not spawn couriers — it pings the target Agent on the Shared Agent Hall to wake it up, and that Agent delivers its message back to the Project Manager's Docking Pad.".into(),
                ),
                fields: vec![],
            }),
        });

        // Task cards (2 columns × 3 rows)
        if tasks.is_empty() {
            primitives.push(RenderPrimitive::Box {
                id: "sched_empty_slot".into(),
                node_id: "scheduler".into(),
                x: sched_cell.x + 0.8,
                y: sched_cell.y + 3.2,
                z: 0.55,
                w: 11.4,
                d: 2.2,
                h: 0.35,
                palette: IsoPalette::Grey,
                opacity: 0.52,
                dashed: true,
                struck: false,
                face_label: Some("1× / ↻ schedules".into()),
                anim: AnimHint::Static,
                inspect: Some(InspectInfo {
                    title: "No Active Scheduled Tasks".into(),
                    badge: "STANDBY".into(),
                    accent: "#64748b".into(),
                    subtitle: Some("Ask in Chat to schedule a delayed or recurring check".into()),
                    body: Some(
                        "Example: 'In 20 seconds, have AGY run a read-only grill-me review on Pulse Flags'.".into(),
                    ),
                    fields: vec![],
                }),
            });
        } else {
            for (tidx, task) in tasks.iter().take(6).enumerate() {
                let col = tidx % 2;
                let row = tidx / 2;
                let tx = sched_cell.x + 0.65 + (col as f64) * 5.95;
                let ty = sched_cell.y + 3.05 + (row as f64) * 2.35;
                let just_fired = task.last_action == "fired"
                    && task.fire_count > 0
                    && self.event_count.saturating_sub(task.last_updated_tick) <= 4;
                let just_tuned = task.last_action == "self_tuned"
                    && self.event_count.saturating_sub(task.last_updated_tick) <= 8;
                let just_skipped = matches!(
                    task.last_action.as_str(),
                    "skipped_unchanged" | "skipped_in_flight"
                ) && self.event_count.saturating_sub(task.last_updated_tick) <= 6;
                let is_interval = task.schedule_kind == "interval";
                let kind_tag = if is_interval {
                    let secs = task.interval_secs.unwrap_or(0);
                    if secs >= 60 && secs % 60 == 0 {
                        format!("↻{}m", secs / 60)
                    } else {
                        format!("↻{secs}s")
                    }
                } else if !task.enabled && task.fire_count > 0 {
                    "1×✓".to_string()
                } else {
                    "1×".to_string()
                };
                let face = format!("{} {}", kind_tag, shorten_wt_label(&task.project_id, 7));
                let tpal = if just_fired {
                    IsoPalette::Orange
                } else if just_tuned {
                    IsoPalette::Green
                } else if just_skipped {
                    IsoPalette::Cyan
                } else if !task.enabled {
                    IsoPalette::Grey
                } else if task.target_kind == "run_agent" {
                    IsoPalette::Purple
                } else {
                    IsoPalette::Blue
                };
                let mut tfields = vec![
                    ("Task ID".into(), task.task_id.clone()),
                    ("Project".into(), task.project_id.clone()),
                    ("Schedule".into(), if is_interval {
                        format!("Interval every {}s", task.interval_secs.unwrap_or(0))
                    } else {
                        "One-Shot delay".into()
                    }),
                    ("Next Run".into(), task.next_run_at.clone()),
                    ("Target".into(), match &task.target_agent_id {
                        Some(aid) => format!("Wake Shared Agent `{aid}`"),
                        None => "Ping Project Docking Pad".into(),
                    }),
                    ("Fired".into(), format!("{} time(s)", task.fire_count)),
                ];
                if !task.last_action.is_empty() {
                    tfields.push(("Last Action".into(), task.last_action.clone()));
                }
                if let Some(ref h) = task.required_harness {
                    tfields.push(("Required Harness (OBLIGE)".into(), h.clone()));
                }
                if let Some(ref m) = task.required_model {
                    tfields.push(("Required Model (OBLIGE)".into(), m.clone()));
                }

                primitives.push(RenderPrimitive::Box {
                    id: format!("sched_task_{}", task.task_id),
                    node_id: "scheduler".into(),
                    x: tx,
                    y: ty,
                    z: 0.55,
                    w: 5.55,
                    d: 1.95,
                    h: if just_fired {
                        1.18
                    } else if task.enabled {
                        0.82
                    } else {
                        0.45
                    },
                    palette: tpal,
                    opacity: if task.enabled || just_fired { 0.96 } else { 0.62 },
                    dashed: !task.enabled,
                    struck: false,
                    face_label: Some(face),
                    anim: if just_fired {
                        AnimHint::PulseActive
                    } else {
                        AnimHint::DropIn
                    },
                    inspect: Some(InspectInfo {
                        title: format!("Scheduled Task · {}", task.title),
                        badge: if just_fired {
                            "FIRED".into()
                        } else if task.last_action == "self_tuned" {
                            "SELF-TUNED ✓".into()
                        } else if task.last_action == "skipped_unchanged" {
                            "SKIPPED (UNCHANGED · 0 LLM)".into()
                        } else if task.last_action == "skipped_in_flight" {
                            "SKIPPED (IN-FLIGHT · 0 LLM)".into()
                        } else if task.enabled {
                            kind_tag
                        } else {
                            "COMPLETED".into()
                        },
                        accent: if just_fired {
                            "#ea580c"
                        } else if task.target_kind == "run_agent" {
                            "#7e22ce"
                        } else {
                            "#1d4ed8"
                        }
                        .into(),
                        subtitle: Some(format!("→ project `{}`", task.project_id)),
                        body: Some(task.prompt.clone()),
                        fields: tfields,
                    }),
                });

                let just_armed = task.last_action == "upserted"
                    && self.event_count.saturating_sub(task.last_updated_tick) <= 6;
                let latest_wake = self
                    .agent_wake_pings
                    .iter()
                    .rev()
                    .find(|w| w.source_id == task.task_id);
                let wake_fresh = latest_wake
                    .is_some_and(|w| self.event_count.saturating_sub(w.tick) <= 8);

                // 1. PM -> Global Scheduler registration wire (shows PM set this instance on the Scheduler!)
                if let Some((pidx, _)) = self
                    .projects
                    .iter()
                    .enumerate()
                    .find(|(_, p)| p.id == task.project_id)
                {
                    let pcell = self.anchor(&format!("project:{pidx}"), project_fallback(pidx));
                    if just_armed || task.enabled {
                        primitives.push(RenderPrimitive::Connector {
                            id: format!("conn_pm_to_sched_{}", task.task_id),
                            from: project_tool_center(pcell, "schedule_task"),
                            to: IsoCoord::new(tx + 2.75, ty + 1.95, 1.05),
                            color: if just_armed { "#0284c7" } else { "#64748b" }.into(),
                            dashed: !just_armed,
                            animated: just_armed,
                        });
                    }
                }

                // 2. Global Scheduler -> Shared Agent Hall wake ping wire & pulsing badge!
                if task.target_kind == "run_agent"
                    && let Some(ref aid) = task.target_agent_id
                    && let Some(bidx) = agent_hall_ids.iter().position(|id| id == aid)
                {
                    let bx = agent_hall_cell.x
                        + 1.0
                        + (bidx as f64) * (AGENT_BAY_W + AGENT_BAY_GAP);
                    let agent_running = self
                        .global_agents
                        .get(aid)
                        .is_some_and(|a| a.status == "running");
                    let ping_active = just_fired || wake_fresh || agent_running;
                    let from_pt = IsoCoord::new(tx + 5.55, ty + 0.98, 1.15);
                    let to_pt = IsoCoord::new(bx + 2.1, agent_hall_cell.y + 3.2, 1.45);
                    primitives.push(RenderPrimitive::Connector {
                        id: format!("conn_sched_to_agent_{}", task.task_id),
                        from: from_pt,
                        to: to_pt,
                        color: if ping_active { "#ea580c" } else { "#7e22ce" }.into(),
                        dashed: !ping_active,
                        animated: ping_active,
                    });
                    if just_tuned {
                        let tuner_from = IsoCoord::new(bx + 9.0, agent_hall_cell.y + 6.0, 1.65);
                        primitives.push(RenderPrimitive::Connector {
                            id: format!("conn_agent_tuned_sched_{}", task.task_id),
                            from: tuner_from,
                            to: from_pt,
                            color: "#15803d".into(),
                            dashed: false,
                            animated: true,
                        });
                        let new_iv = task
                            .interval_secs
                            .map(|s| format!("↻{s}s"))
                            .unwrap_or_else(|| "paused".into());
                        primitives.push(RenderPrimitive::IsoBadge {
                            id: format!("sched_tuned_badge_{}", task.task_id),
                            node_id: "scheduler".into(),
                            at: IsoCoord::new(
                                (tuner_from.x + from_pt.x) * 0.5,
                                (tuner_from.y + from_pt.y) * 0.5,
                                2.85,
                            ),
                            text: format!("🎛 SELF-TUNED {new_iv}"),
                            bg: "#15803d".into(),
                            fg: "#ffffff".into(),
                            pulse: true,
                            inspect: Some(InspectInfo {
                                title: format!("Agent `{aid}` Self-Tuned Schedule"),
                                badge: format!("SELF-TUNED {new_iv}"),
                                accent: "#15803d".into(),
                                subtitle: Some(format!(
                                    "Agent adjusted `{}` cadence on Global Scheduler",
                                    task.task_id
                                )),
                                body: Some(task.prompt.clone()),
                                fields: vec![
                                    ("Schedule".into(), task.task_id.clone()),
                                    ("New Cadence".into(), new_iv),
                                ],
                            }),
                        });
                    }
                    if ping_active {
                        let req_tag = task
                            .required_harness
                            .as_deref()
                            .map(|h| format!(" [{h}]"))
                            .unwrap_or_default();
                        primitives.push(RenderPrimitive::IsoBadge {
                            id: format!("sched_wake_badge_{}", task.task_id),
                            node_id: "scheduler".into(),
                            at: IsoCoord::new(
                                (from_pt.x + to_pt.x) * 0.5,
                                (from_pt.y + to_pt.y) * 0.5,
                                2.35,
                            ),
                            text: format!(
                                "⚡ PING · {}{}",
                                shorten_wt_label(&task.project_id, 11),
                                req_tag
                            ),
                            bg: "#ea580c".into(),
                            fg: "#ffffff".into(),
                            pulse: true,
                            inspect: Some(InspectInfo {
                                title: format!("Scheduler Wake Ping → `{aid}`"),
                                badge: "WAKING AGENT".into(),
                                accent: "#ea580c".into(),
                                subtitle: Some(format!(
                                    "Context & references from `{}` passed to Shared Agent Hall",
                                    task.project_id
                                )),
                                body: Some(task.prompt.clone()),
                                fields: vec![
                                    ("Scheduled Task".into(), task.task_id.clone()),
                                    ("Target Project".into(), task.project_id.clone()),
                                    ("Woken Agent".into(), aid.clone()),
                                ],
                            }),
                        });
                    }
                }
            }
        }

        // 3. Also draw wake conduits for project lifecycle hooks (`on_stack_drained`) pinging Agent Hall!
        for wake in self.agent_wake_pings.iter().rev().take(4) {
            if wake.source_kind != "listener" {
                continue;
            }
            let age = self.event_count.saturating_sub(wake.tick);
            let agent_running = self
                .global_agents
                .get(&wake.profile_id)
                .is_some_and(|a| a.status == "running");
            if age > 8 && !agent_running {
                continue;
            }
            if let Some((pidx, _)) = self
                .projects
                .iter()
                .enumerate()
                .find(|(_, p)| p.id == wake.project_id)
                && let Some(bidx) = agent_hall_ids.iter().position(|id| id == &wake.profile_id)
            {
                let pcell = self.anchor(&format!("project:{pidx}"), project_fallback(pidx));
                let bx = agent_hall_cell.x
                    + 1.0
                    + (bidx as f64) * (AGENT_BAY_W + AGENT_BAY_GAP);
                primitives.push(RenderPrimitive::Connector {
                    id: format!("conn_hook_wake_agent_{}", wake.wake_id),
                    from: pcell.add(7.92, -1.15, 1.15),
                    to: IsoCoord::new(bx + 2.1, agent_hall_cell.y + 3.2, 1.45),
                    color: "#ea580c".into(),
                    dashed: false,
                    animated: true,
                });
            }
        }
    }

    /// Emit the draggable Shared Read-Only Agent Hall (`agent_hall`) hosting all reusable
    /// read-only Specialist Agents (`project_id = "*"`). Every agent renders as a full Mini LLM
    /// Factory (housing + dark compute plinth + green LLM model box + `ModelTag`) with trigger
    /// intake, read-only Context Reader, narrow tool deck, truthful cross-floor context-read
    /// wires reaching down to whichever target project it is currently inspecting, and a standby
    /// Agent Packet Courier Bot ready to deliver messages back to Project Managers.
    fn emit_shared_agent_hall(
        &self,
        hall_cell: IsoCoord,
        agent_ids: &[String],
        nodes: &mut Vec<DraggableNodeInfo>,
        primitives: &mut Vec<RenderPrimitive>,
        courier_missions: &mut Vec<CourierMissionViz>,
        building_models: &mut Vec<BuildingModelTarget>,
    ) {
        let (floor_w, floor_d) = agent_hall_dimensions(agent_ids.len());
        if floor_w <= 0.0 {
            return;
        }
        let hall_node_id = "agent_hall".to_string();

        let matches_factory = |c: &FactoryCapabilityCallViz, pid: &str| -> bool {
            c.factory_id == format!("agent_hall:{pid}")
                || (c.factory_id.starts_with("specialist:")
                    && c.factory_id.ends_with(&format!(":{pid}")))
        };

        let any_running = agent_ids.iter().any(|pid| {
            self.global_agents
                .get(pid)
                .is_some_and(|a| a.status == "running")
                || self
                    .factory_capability_calls
                    .iter()
                    .any(|c| matches_factory(c, pid) && c.status == "calling")
        });
        let any_findings = agent_ids.iter().any(|pid| {
            self.global_agents
                .get(pid)
                .is_some_and(|a| matches!(a.status.as_str(), "findings" | "escalate"))
        });

        let floor_accent = if any_running {
            "#ea580c"
        } else if any_findings {
            "#7e22ce"
        } else {
            "#0e7490"
        };

        nodes.push(DraggableNodeInfo {
            node_id: hall_node_id.clone(),
            label: "SHARED AGENT HALL".into(),
            anchor: hall_cell,
            width: floor_w,
            depth: floor_d,
            bounds: IsoBounds::from_box(hall_cell.x, hall_cell.y, hall_cell.z, floor_w, floor_d, 5.2),
            accent: floor_accent.into(),
        });

        primitives.push(RenderPrimitive::Box {
            id: "agent_hall_pad".into(),
            node_id: hall_node_id.clone(),
            x: hall_cell.x,
            y: hall_cell.y,
            z: 0.0,
            w: floor_w,
            d: floor_d,
            h: 0.38,
            palette: if any_running {
                IsoPalette::Orange
            } else {
                IsoPalette::Cyan
            },
            opacity: 0.28,
            dashed: false,
            struck: false,
            face_label: None,
            anim: AnimHint::Static,
            inspect: Some(InspectInfo {
                title: "Shared Read-Only Agent Hall".into(),
                badge: format!(
                    "{} REUSABLE {}",
                    agent_ids.len(),
                    if agent_ids.len() == 1 { "AGENT" } else { "AGENTS" }
                ),
                accent: floor_accent.into(),
                subtitle: Some(
                    "Global reusable read-only Specialist Mini LLM Factories shared across all projects".into(),
                ),
                body: Some(
                    "Each agent runs strictly read-only sandboxed to one target project per invocation, then dispatches a Packet Courier Bot with its message/proposal to that project's Docking Pad.".into(),
                ),
                fields: vec![
                    ("Scope".into(), "Global (`*`) — read-only".into()),
                    ("Registered Bays".into(), agent_ids.join(", ")),
                ],
            }),
        });

        primitives.push(RenderPrimitive::FloorCaption {
            id: "agent_hall_caption".into(),
            node_id: hall_node_id.clone(),
            at: hall_cell.add(floor_w * 0.5, floor_d + 1.15, 0.0),
            title: "SHARED AGENT HALL · READ-ONLY".into(),
            metric: Some(format!(
                "{} mini LLM {}",
                agent_ids.len(),
                if agent_ids.len() == 1 { "factory" } else { "factories" }
            )),
            color: floor_accent.into(),
        });

        for (bidx, profile_id) in agent_ids.iter().enumerate() {
            let Some(agent) = self.global_agents.get(profile_id) else {
                continue;
            };
            let cap_history: Vec<&FactoryCapabilityCallViz> = self
                .factory_capability_calls
                .iter()
                .filter(|c| matches_factory(c, profile_id))
                .collect();

            let active_cap = cap_history
                .iter()
                .rev()
                .find(|c| c.status == "calling")
                .copied();
            let is_running = agent.status == "running" || active_cap.is_some();
            let is_findings = matches!(agent.status.as_str(), "findings" | "escalate");
            let is_err = agent.status == "error";
            let is_pass = agent.status == "pass";
            let is_enabled = agent.enabled;

            let target_proj = agent.active_project_id.as_deref().and_then(|pid| {
                self.projects
                    .iter()
                    .enumerate()
                    .find(|(_, p)| p.id == pid)
            });

            let this_wake_fresh = self.agent_wake_pings.iter().any(|w| {
                w.profile_id == *profile_id && self.event_count.saturating_sub(w.tick) <= 6
            });
            let this_sig_fresh = this_wake_fresh
                || target_proj.is_some_and(|(_, p)| {
                    p.recent_signals.last().is_some_and(|s| {
                        s.source_id == *profile_id && self.event_count.saturating_sub(s.tick) <= 6
                    })
                });

            let bx = hall_cell.x + 1.0 + (bidx as f64) * (AGENT_BAY_W + AGENT_BAY_GAP);
            let sign_y = hall_cell.y + 0.40;
            let by = hall_cell.y + 2.15;

            // Distinct visual personality & architectural archetype derived from the agent's role/name.
            let lower_id_name = format!(
                "{} {}",
                profile_id.to_ascii_lowercase(),
                agent.profile_name.to_ascii_lowercase()
            );
            let (persona_role, persona_icon, persona_pal, persona_accent, prop_kind) =
                if lower_id_name.contains("grill")
                    || lower_id_name.contains("review")
                    || lower_id_name.contains("audit")
                    || lower_id_name.contains("critic")
                    || agent.skills.iter().any(|s| s.contains("grill"))
                {
                    ("INSPECTOR", "🔍", IsoPalette::Purple, "#9333ea", "loupe")
                } else if lower_id_name.contains("drift")
                    || lower_id_name.contains("watch")
                    || lower_id_name.contains("guard")
                    || lower_id_name.contains("sentinel")
                    || lower_id_name.contains("monitor")
                {
                    ("SENTINEL", "🛰", IsoPalette::Blue, "#0284c7", "radar")
                } else if lower_id_name.contains("proof")
                    || lower_id_name.contains("lean")
                    || lower_id_name.contains("verify")
                    || lower_id_name.contains("spec")
                    || lower_id_name.contains("test")
                {
                    ("VERIFIER", "✓", IsoPalette::Green, "#15803d", "seal")
                } else if lower_id_name.contains("timer")
                    || lower_id_name.contains("cron")
                    || lower_id_name.contains("pulse")
                    || agent.timer_interval_secs.is_some()
                {
                    ("CHRONO", "⏱", IsoPalette::Cyan, "#0d9488", "chrono")
                } else {
                    ("SPECIALIST", "⚙", IsoPalette::Cyan, "#0e7490", "vents")
                };

            let tuned_task = self.scheduled_tasks.values().find(|t| {
                t.target_agent_id.as_deref() == Some(profile_id.as_str())
                    && t.last_action == "self_tuned"
            });
            let tune_cap = cap_history
                .iter()
                .rev()
                .find(|c| c.capability_name == "tune_schedule")
                .copied();
            let is_tuning = tune_cap.is_some_and(|c| c.status == "calling");
            let has_tuned = tuned_task.is_some() || tune_cap.is_some();

            let (bay_pal, bay_accent) = if is_running {
                (IsoPalette::Orange, "#ea580c")
            } else if is_err {
                (IsoPalette::Red, "#dc2626")
            } else if is_findings {
                (IsoPalette::Purple, "#7e22ce")
            } else if is_pass {
                (IsoPalette::Green, "#15803d")
            } else if is_enabled {
                (persona_pal, persona_accent)
            } else {
                (IsoPalette::Grey, "#64748b")
            };

            let trigger_summary = if agent.has_stack_drained_listener {
                "hook: on_stack_drained".to_string()
            } else if let Some(secs) = agent.timer_interval_secs {
                if secs >= 60 && secs % 60 == 0 {
                    format!("timer: every {}m", secs / 60)
                } else {
                    format!("timer: every {secs}s")
                }
            } else if agent.has_agent_settled_listener {
                "hook: on_agent_settled".to_string()
            } else if !agent.last_trigger.is_empty() {
                format!("trigger: {}", agent.last_trigger)
            } else {
                "scheduler / PM callable".to_string()
            };

            let description = if !agent.description.trim().is_empty() {
                agent.description.clone()
            } else {
                "Reusable read-only Specialist Mini LLM Factory returning findings via Packet Courier Bot".into()
            };

            let pc_specs = anvil_tools::resolve_process_contexts(&agent.process_contexts);
            let pc_auto_tools = anvil_tools::auto_tools_for_process_contexts(&agent.process_contexts);
            let mut bay_fields = vec![
                ("Profile ID".into(), profile_id.clone()),
                ("Scope".into(), "Global (`*`) · Read-Only".into()),
                ("Trigger".into(), trigger_summary.clone()),
                (
                    "Active / Last Project".into(),
                    agent
                        .active_project_id
                        .clone()
                        .unwrap_or_else(|| "(any project)".into()),
                ),
                (
                    "Skills".into(),
                    if agent.skills.is_empty() {
                        "(none)".into()
                    } else {
                        agent.skills.join(", ")
                    },
                ),
                (
                    "Process Contexts".into(),
                    if pc_specs.is_empty() {
                        "(none)".into()
                    } else {
                        pc_specs.iter().map(|s| s.id).collect::<Vec<_>>().join(", ")
                    },
                ),
                (
                    "Auto-Registered Tools".into(),
                    if pc_auto_tools.is_empty() {
                        "(none — context-only)".into()
                    } else {
                        pc_auto_tools.join(", ")
                    },
                ),
                (
                    "Applied Laws & Guardrails".into(),
                    self.format_applied_contexts_field(
                        agent.active_project_id.as_deref(),
                        &agent.process_contexts,
                        CompositionRole::Specialist,
                        None,
                    ),
                ),
                ("Runs".into(), agent.run_count.to_string()),
            ];
            for (fidx, f) in agent.findings.iter().take(5).enumerate() {
                bay_fields.push((format!("Finding #{}", fidx + 1), f.clone()));
            }

            // 1. Bay Foundation Plinth (spans both the north roadside billboard shoulder and the factory bay)
            primitives.push(RenderPrimitive::Box {
                id: format!("spec_bay_global_{profile_id}"),
                node_id: hall_node_id.clone(),
                x: bx,
                y: hall_cell.y + 0.25,
                z: 0.38,
                w: AGENT_BAY_W,
                d: 13.75,
                h: 0.28,
                palette: bay_pal,
                opacity: if is_enabled || is_running { 0.36 } else { 0.16 },
                dashed: !is_enabled,
                struck: is_err,
                face_label: None,
                anim: AnimHint::Static,
                inspect: Some(InspectInfo {
                    title: format!("{persona_icon} {} ({persona_role})", agent.profile_name),
                    badge: if is_running {
                        "RUNNING…".into()
                    } else if is_findings {
                        format!("FINDINGS ({})", agent.findings.len().max(1))
                    } else if agent.status == "noop" {
                        "QUIET NO-OP".into()
                    } else if is_pass {
                        "PASS ✓".into()
                    } else if is_err {
                        "ERROR".into()
                    } else if is_enabled {
                        format!("{persona_role} · RO")
                    } else {
                        "DISABLED".into()
                    },
                    accent: bay_accent.into(),
                    subtitle: Some(format!("{trigger_summary} · read_only")),
                    body: Some(if !agent.summary.trim().is_empty() {
                        agent.summary.clone()
                    } else {
                        description.clone()
                    }),
                    fields: bay_fields,
                }),
            });

            // 1b. Reusable 3D Roadside Advert Billboard standing on the north bay shoulder
            let billboard_sub = if is_running {
                format!("{persona_role} · RUNNING…")
            } else if let Some(tt) = tuned_task {
                let iv = tt
                    .interval_secs
                    .map(|s| format!("↻{s}s"))
                    .unwrap_or_else(|| "PAUSED".into());
                format!("{persona_role} · TUNED {iv}")
            } else if let Some(ref target_p) = agent.active_project_id {
                format!("{persona_role} → {}", shorten_wt_label(target_p, 12))
            } else if agent.status == "noop" {
                format!("{persona_role} · QUIET")
            } else {
                format!("{persona_role} · READ-ONLY")
            };
            emit_roadside_banner(
                primitives,
                RoadsideBannerSpec {
                    id: format!("banner_agent_global_{profile_id}"),
                    node_id: hall_node_id.clone(),
                    origin: IsoCoord::new(bx + 0.55, sign_y, 0.66),
                    w: 9.5,
                    d: 0.50,
                    h: 2.15,
                    post_h: 1.62,
                    facing: IsoDir::PosY,
                    headline: format!("{persona_icon} {}", agent.profile_name.to_ascii_uppercase()),
                    subtitle: Some(billboard_sub.clone()),
                    accent: if is_running { "#ea580c" } else { persona_accent }.into(),
                    palette: if is_running { IsoPalette::Orange } else { persona_pal },
                    lamps: true,
                    anim: if is_running {
                        AnimHint::PulseActive
                    } else {
                        AnimHint::Static
                    },
                    inspect: Some(InspectInfo {
                        title: format!("{persona_icon} {}", agent.profile_name),
                        badge: persona_role.into(),
                        accent: if is_running { "#ea580c" } else { persona_accent }.into(),
                        subtitle: Some(format!("Profile `{profile_id}` · {billboard_sub}")),
                        body: Some(description.clone()),
                        fields: vec![
                            ("Archetype".into(), persona_role.into()),
                            ("Runs".into(), agent.run_count.to_string()),
                        ],
                    }),
                },
            );

            // 2. Trigger Intake Module
            let (trig_label, trig_badge_txt, trig_pal, trig_bg) = if agent.has_stack_drained_listener {
                (
                    if is_running || this_sig_fresh { "HOOK!" } else { "HOOK" }.to_string(),
                    "⚡ DRAIN".to_string(),
                    if is_running || this_sig_fresh { IsoPalette::Orange } else { IsoPalette::Cyan },
                    if is_running || this_sig_fresh { "#ea580c" } else { "#0e7490" },
                )
            } else if let Some(secs) = agent.timer_interval_secs {
                let dur = if secs >= 60 && secs % 60 == 0 {
                    format!("{}m", secs / 60)
                } else {
                    format!("{secs}s")
                };
                (
                    format!("TMR·{dur}"),
                    format!("⏱ {dur}"),
                    if is_running || this_sig_fresh { IsoPalette::Orange } else { IsoPalette::Blue },
                    if is_running || this_sig_fresh { "#ea580c" } else { "#1d4ed8" },
                )
            } else if agent.has_agent_settled_listener {
                (
                    "SETTLE".to_string(),
                    "⚡ SETTLE".to_string(),
                    if is_running || this_sig_fresh { IsoPalette::Orange } else { IsoPalette::Cyan },
                    if is_running || this_sig_fresh { "#ea580c" } else { "#0e7490" },
                )
            } else {
                (
                    if is_running || this_wake_fresh {
                        "PING!".to_string()
                    } else {
                        "SCHED".to_string()
                    },
                    if this_wake_fresh {
                        "⚡ WOKEN".to_string()
                    } else {
                        "📅 SHARED".to_string()
                    },
                    if is_running || this_sig_fresh { IsoPalette::Orange } else { IsoPalette::Purple },
                    if is_running || this_sig_fresh { "#ea580c" } else { "#7e22ce" },
                )
            };

            primitives.push(RenderPrimitive::Box {
                id: format!("spec_trig_global_{profile_id}"),
                node_id: hall_node_id.clone(),
                x: bx + 0.45,
                y: by + 0.45,
                z: 0.66,
                w: 3.3,
                d: 1.65,
                h: if is_running || this_sig_fresh { 1.05 } else { 0.72 },
                palette: trig_pal,
                opacity: 0.96,
                dashed: !is_enabled,
                struck: false,
                face_label: Some(trig_label),
                anim: if is_running || this_sig_fresh {
                    AnimHint::PulseActive
                } else {
                    AnimHint::Static
                },
                inspect: Some(InspectInfo {
                    title: format!("Trigger Intake · {}", agent.profile_name),
                    badge: trig_badge_txt.clone(),
                    accent: trig_bg.into(),
                    subtitle: Some(trigger_summary.clone()),
                    body: Some(description.clone()),
                    fields: vec![
                        ("Profile".into(), profile_id.clone()),
                        ("Enabled".into(), is_enabled.to_string()),
                    ],
                }),
            });

            // 3. Context Reader Port (`READ·ONLY`)
            let ctx_cap = cap_history
                .iter()
                .rev()
                .find(|c| c.capability_name == "context_read")
                .copied();
            let ctx_active = is_running
                || ctx_cap.is_some_and(|c| c.status == "calling")
                || active_cap.is_some_and(|c| {
                    matches!(
                        c.capability_name.as_str(),
                        "read_file" | "git_diff" | "grep" | "list_files"
                    )
                });
            let ctx_label = if !pc_specs.is_empty() {
                let tags: Vec<&str> = pc_specs.iter().take(2).map(|s| s.short_label).collect();
                tags.join("+")
            } else if !agent.skills.is_empty() {
                format!("RO·{}", shorten_wt_label(&agent.skills[0], 7))
            } else {
                "READ·ONLY".to_string()
            };
            let mut ctx_fields = vec![
                ("Access".into(), "read_only (strict)".into()),
                (
                    "Skills Loaded".into(),
                    if agent.skills.is_empty() {
                        "(none)".into()
                    } else {
                        agent.skills.join(", ")
                    },
                ),
                (
                    "Process Contexts".into(),
                    if pc_specs.is_empty() {
                        "(none)".into()
                    } else {
                        pc_specs
                            .iter()
                            .map(|s| format!("{} ({})", s.id, s.short_label))
                            .collect::<Vec<_>>()
                            .join(", ")
                    },
                ),
                (
                    "Auto-Registered Tools".into(),
                    if pc_auto_tools.is_empty() {
                        "none (context-only)".into()
                    } else {
                        pc_auto_tools.join(", ")
                    },
                ),
            ];
            if let Some(c) = ctx_cap {
                ctx_fields.push(("Context Read".into(), c.arguments_summary.clone()));
                if let Some(ref res) = c.result_summary {
                    ctx_fields.push(("Loaded".into(), res.clone()));
                }
            }
            primitives.push(RenderPrimitive::Box {
                id: format!("spec_ctx_global_{profile_id}"),
                node_id: hall_node_id.clone(),
                x: bx + 4.1,
                y: by + 0.45,
                z: 0.66,
                w: 5.65,
                d: 1.65,
                h: if ctx_active { 0.96 } else { 0.68 },
                palette: if ctx_active {
                    IsoPalette::Orange
                } else if ctx_cap.is_some() || !agent.skills.is_empty() || !pc_specs.is_empty() {
                    IsoPalette::Cyan
                } else {
                    IsoPalette::Grey
                },
                opacity: 0.95,
                dashed: !ctx_active,
                struck: false,
                face_label: Some(ctx_label),
                anim: if ctx_active {
                    AnimHint::PulseActive
                } else {
                    AnimHint::Static
                },
                inspect: Some(InspectInfo {
                    title: format!("Read-Only Context Reader · {}", agent.profile_name),
                    badge: if ctx_active {
                        "READING…".into()
                    } else if ctx_cap.is_some() {
                        "READ ✓".into()
                    } else {
                        "READ_ONLY".into()
                    },
                    accent: if ctx_active { "#ea580c" } else { "#0e7490" }.into(),
                    subtitle: Some(
                        "Sandboxed read-only view of target project history, skills, and workspace files".into(),
                    ),
                    body: ctx_cap
                        .and_then(|c| c.result_summary.clone())
                        .or_else(|| Some("Strictly read-only; returns message/proposal to PM via Courier Bot.".into())),
                    fields: ctx_fields,
                }),
            });

            // 4. Full Mini LLM Factory Building
            let llm_turn_cap = cap_history
                .iter()
                .rev()
                .find(|c| c.capability_name == "llm_turn")
                .copied();
            let pm_fallback_model = agent
                .active_project_id
                .as_deref()
                .and_then(|pid| self.project_calls.get(pid))
                .and_then(|c| c.model.clone())
                .or_else(|| self.categorizer_call.model.clone());
            let explicit_agent_model = agent
                .model
                .clone()
                .filter(|m| !m.trim().is_empty());
            let resolved_model = explicit_agent_model
                .clone()
                .or_else(|| {
                    llm_turn_cap
                        .and_then(|c| c.result_summary.as_deref())
                        .and_then(|s| s.split(" · ").next())
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && *s != "model")
                        .map(str::to_string)
                })
                .or(pm_fallback_model)
                .or_else(|| self.default_llm_model.clone());

            let llm_status = if is_running {
                "calling"
            } else if is_err {
                "failed"
            } else if agent.run_count > 0 {
                "completed"
            } else {
                "idle"
            };
            let llm_detail = if is_running {
                active_cap
                    .map(|c| format!("{}…", c.capability_name))
                    .unwrap_or_else(|| "running…".to_string())
            } else if is_findings {
                format!("findings ({})", agent.findings.len().max(1))
            } else if is_pass {
                "pass ✓".to_string()
            } else if is_err {
                "error".to_string()
            } else if is_enabled {
                "ready".to_string()
            } else {
                "disabled".to_string()
            };

            let spec_llm_state = LlmCallSiteState {
                status: llm_status.to_string(),
                call_id: llm_turn_cap.map(|c| c.call_id.clone()),
                burst_id: None,
                model: resolved_model,
                input_tokens: 0,
                output_tokens: 0,
                total_input_tokens: 0,
                total_output_tokens: 0,
                total_calls: cap_history
                    .iter()
                    .filter(|c| c.capability_name == "llm_turn")
                    .count()
                    .max(agent.run_count),
                input_preview: ctx_cap.map(|c| c.arguments_summary.clone()),
                output_preview: (!agent.summary.trim().is_empty()).then(|| agent.summary.clone()),
                context_preview: Some(format!(
                    "Shared Agent: {} ({profile_id})
Scope: global (*) · read_only
Target: {}
Trigger: {trigger_summary}",
                    agent.profile_name,
                    agent.active_project_id.as_deref().unwrap_or("(any project)")
                )),
                error: is_err.then(|| agent.summary.clone()),
            };

            let spec_prefix = format!("spec_llm_global_{profile_id}");
            let llm_origin = IsoCoord::new(bx + 2.95, by + 2.45, 0.66);
            emit_llm_building(
                primitives,
                LlmBuildingSpec {
                    prefix: &spec_prefix,
                    node_id: &hall_node_id,
                    origin: llm_origin,
                    w: 4.6,
                    d: 4.2,
                    housing_h: 1.3,
                    building_title: &format!("{persona_icon} {} ({persona_role} Mini LLM Factory)", agent.profile_name),
                    building_subtitle: &format!(
                        "global (*) · {trigger_summary} · read_only"
                    ),
                    accent: bay_accent,
                    state: &spec_llm_state,
                    detail_override: Some(llm_detail),
                    context_fallback: &description,
                },
            );
            building_models.push(BuildingModelTarget {
                id: format!("agent_profile:{profile_id}"),
                kind: "agent_profile".into(),
                label: format!("{} (Agent Hall)", agent.profile_name),
                target_id: profile_id.clone(),
                harness: None,
                current_model: spec_llm_state.model_label().to_string(),
                default_model: self.default_llm_model.clone(),
                is_override: explicit_agent_model.is_some(),
                linked_prim_ids: llm_building_prim_ids(&spec_prefix),
            });

            // 4b. West Flank Architectural Personality Prop (unique 3D silhouette per persona!)
            let (prop_base_h, prop_top_h, prop_face, prop_title) = match prop_kind {
                "loupe" => (1.15, 1.45, "SCAN", "Optical Loupe Scanner Tower"),
                "radar" => (1.35, 1.75, "RADAR", "Sentinel Telemetry Observatory"),
                "seal" => (1.05, 1.25, "SEAL", "Emerald Proof Seal Pillar"),
                "chrono" => (1.20, 1.35, "OSC", "Chrono Oscillator Column"),
                _ => (1.00, 1.15, "VENT", "Factory Exhaust Stacks"),
            };
            primitives.push(RenderPrimitive::Box {
                id: format!("spec_prop_base_global_{profile_id}"),
                node_id: hall_node_id.clone(),
                x: bx + 0.55,
                y: by + 2.85,
                z: 0.66,
                w: 1.95,
                d: 3.15,
                h: prop_base_h,
                palette: IsoPalette::Dark,
                opacity: 0.96,
                dashed: false,
                struck: false,
                face_label: None,
                anim: AnimHint::Static,
                inspect: Some(InspectInfo {
                    title: format!("{persona_icon} {} · {prop_title}", agent.profile_name),
                    badge: persona_role.into(),
                    accent: persona_accent.into(),
                    subtitle: Some("Signature factory silhouette on Shared Agent Hall".into()),
                    body: Some(description.clone()),
                    fields: vec![],
                }),
            });
            primitives.push(RenderPrimitive::Box {
                id: format!("spec_prop_global_{profile_id}"),
                node_id: hall_node_id.clone(),
                x: bx + 0.85,
                y: by + 3.25,
                z: 0.66 + prop_base_h,
                w: 1.35,
                d: 2.25,
                h: if is_running { prop_top_h + 0.35 } else { prop_top_h },
                palette: if is_running { IsoPalette::Orange } else { persona_pal },
                opacity: 0.98,
                dashed: false,
                struck: false,
                face_label: Some(prop_face.into()),
                anim: if is_running {
                    AnimHint::PulseActive
                } else {
                    AnimHint::Static
                },
                inspect: None,
            });

            // 4c. East Flank Self-Tuning Cadence Dial (`tune_schedule` self-improvement unit!)
            let tuner_face = if is_tuning {
                "TUNE…".to_string()
            } else if let Some(tt) = tuned_task {
                tt.interval_secs
                    .map(|s| format!("↻{s}s✓"))
                    .unwrap_or_else(|| "PAUSE✓".into())
            } else if has_tuned {
                "TUNED✓".to_string()
            } else {
                "TUNE".to_string()
            };
            primitives.push(RenderPrimitive::Box {
                id: format!("spec_tuner_global_{profile_id}"),
                node_id: hall_node_id.clone(),
                x: bx + 8.0,
                y: by + 2.95,
                z: 0.66,
                w: 2.1,
                d: 3.05,
                h: if is_tuning {
                    1.42
                } else if has_tuned {
                    1.12
                } else {
                    0.76
                },
                palette: if is_tuning {
                    IsoPalette::Orange
                } else if has_tuned {
                    IsoPalette::Green
                } else {
                    IsoPalette::Grey
                },
                opacity: if is_tuning || has_tuned { 0.98 } else { 0.66 },
                dashed: !is_tuning && !has_tuned,
                struck: false,
                face_label: Some(tuner_face),
                anim: if is_tuning {
                    AnimHint::PulseActive
                } else if has_tuned {
                    AnimHint::DropIn
                } else {
                    AnimHint::Static
                },
                inspect: Some(InspectInfo {
                    title: format!("Self-Tuning Cadence Dial · {}", agent.profile_name),
                    badge: if is_tuning {
                        "TUNING…".into()
                    } else if has_tuned {
                        "SELF-TUNED ✓".into()
                    } else {
                        "ADAPTIVE".into()
                    },
                    accent: if is_tuning {
                        "#ea580c".into()
                    } else if has_tuned {
                        "#15803d".into()
                    } else {
                        "#64748b".into()
                    },
                    subtitle: Some(
                        "Self-improving `tune_schedule` capability — agent can slow down or pause its own calling Global Scheduler interval when pinged too eagerly"
                            .into(),
                    ),
                    body: tune_cap
                        .and_then(|c| c.result_summary.clone())
                        .or_else(|| Some("Ready to self-tune calling schedule cadence if woken too aggressively.".into())),
                    fields: vec![],
                }),
            });

            let llm_center = IsoCoord::new(bx + 5.25, by + 4.55, 3.3);
            primitives.push(RenderPrimitive::Connector {
                id: format!("conn_spec_trig_llm_global_{profile_id}"),
                from: IsoCoord::new(bx + 2.1, by + 2.1, 1.4),
                to: IsoCoord::new(bx + 3.4, by + 3.3, 2.3),
                color: trig_bg.into(),
                dashed: !is_running && !this_sig_fresh,
                animated: is_running || this_sig_fresh,
            });
            primitives.push(RenderPrimitive::Connector {
                id: format!("conn_spec_ctx_llm_global_{profile_id}"),
                from: IsoCoord::new(bx + 6.9, by + 2.1, 1.4),
                to: IsoCoord::new(bx + 6.3, by + 3.3, 2.3),
                color: if ctx_active { "#ea580c" } else { "#0e7490" }.into(),
                dashed: !ctx_active,
                animated: ctx_active,
            });

            // 5. Narrow Read-Only Tool Deck (allowlisted tools + Process Context auto-registered tools)
            let mut tool_names: Vec<String> = Vec::new();
            // Always prioritize Process Context auto-registered tools (`ask_project_manager`, `tune_schedule`)
            // and actually invoked tools so they are never truncated off the 3×2 deck!
            for auto_t in &pc_auto_tools {
                if !tool_names.iter().any(|t| t == auto_t) {
                    tool_names.push((*auto_t).to_string());
                }
            }
            for c in &cap_history {
                if c.capability_kind == "tool"
                    && !tool_names.iter().any(|t| t == &c.capability_name)
                {
                    tool_names.push(c.capability_name.clone());
                }
            }
            let base_tools: Vec<String> = if agent.allowed_tools.is_empty() {
                vec![
                    "git_diff".into(),
                    "read_file".into(),
                    "grep".into(),
                    "propose_work_item".into(),
                ]
            } else {
                agent.allowed_tools.clone()
            };
            for t in base_tools {
                if !tool_names.iter().any(|existing| existing == &t) {
                    tool_names.push(t);
                }
            }
            if !tool_names.iter().any(|t| t == "tune_schedule") {
                tool_names.push("tune_schedule".into());
            }
            if !tool_names.iter().any(|t| t == "submit_report") {
                tool_names.push("submit_report".into());
            }
            // Keep at most 6 tiles on the 3×2 deck, always retaining `submit_report` if present.
            if tool_names.len() > 6 {
                let has_submit = tool_names.iter().any(|t| t == "submit_report");
                tool_names.truncate(if has_submit { 5 } else { 6 });
                if has_submit && !tool_names.iter().any(|t| t == "submit_report") {
                    tool_names.push("submit_report".into());
                }
            }

            let tdeck_x = bx + 0.4;
            let tdeck_y = by + 7.05;
            let tdeck_w = AGENT_BAY_W - 0.8;
            let tdeck_d = 4.45;
            let called_tools_count = tool_names
                .iter()
                .filter(|name| cap_history.iter().any(|c| c.capability_name == **name))
                .count();

            primitives.push(RenderPrimitive::Box {
                id: format!("spec_tdeck_global_{profile_id}"),
                node_id: hall_node_id.clone(),
                x: tdeck_x,
                y: tdeck_y,
                z: 0.66,
                w: tdeck_w,
                d: tdeck_d,
                h: 0.24,
                palette: if active_cap.is_some_and(|c| c.capability_kind == "tool") {
                    IsoPalette::Orange
                } else if called_tools_count > 0 {
                    IsoPalette::Purple
                } else {
                    IsoPalette::Grey
                },
                opacity: 0.52,
                dashed: called_tools_count == 0,
                struck: false,
                face_label: None,
                anim: AnimHint::Static,
                inspect: Some(InspectInfo {
                    title: format!("Read-Only Tool Deck — {}", agent.profile_name),
                    badge: format!("{called_tools_count}/{} USED", tool_names.len()),
                    accent: bay_accent.into(),
                    subtitle: Some(
                        "Strictly read-only allowlisted tools + Courier message handoff".into(),
                    ),
                    body: None,
                    fields: vec![
                        ("Allowlisted Tools".into(), tool_names.join(", ")),
                        ("Total Invocations".into(), cap_history.len().to_string()),
                    ],
                }),
            });

            let cols = 3usize;
            let cell_w = 2.8;
            let cell_d = 1.8;
            let col_pitch = 3.05;
            let row_pitch = 2.05;
            for (tidx, tname) in tool_names.iter().enumerate() {
                let col = tidx % cols;
                let row = tidx / cols;
                let tx = tdeck_x + 0.25 + (col as f64) * col_pitch;
                let ty = tdeck_y + 0.3 + (row as f64) * row_pitch;

                let matching: Vec<&FactoryCapabilityCallViz> = cap_history
                    .iter()
                    .copied()
                    .filter(|c| c.capability_name == *tname)
                    .collect();
                let latest = matching.last().copied();
                let is_calling = latest.is_some_and(|c| c.status == "calling");
                let is_failed = latest.is_some_and(|c| c.status == "failed");
                let was_called = !matching.is_empty()
                    || (tname == "submit_report" && agent.run_count > 0 && !is_running);

                let short_tlabel = match tname.as_str() {
                    "git_diff" => "git diff",
                    "read_file" => "read",
                    "list_files" => "files",
                    "grep" => "grep",
                    "run_check_command" => "check",
                    "propose_work_item" => "propose",
                    "ask_project_manager" => "ask pm",
                    "tune_schedule" => "tune",
                    "submit_report" => "report",
                    other => other,
                };
                let tool_pal = if is_calling {
                    IsoPalette::Orange
                } else if is_failed {
                    IsoPalette::Red
                } else if was_called {
                    match tname.as_str() {
                        "propose_work_item" => IsoPalette::Purple,
                        "tune_schedule" | "submit_report" => IsoPalette::Green,
                        _ => IsoPalette::Cyan,
                    }
                } else {
                    IsoPalette::Grey
                };
                let tool_h = if is_calling {
                    1.22
                } else if was_called {
                    0.82
                } else {
                    0.44
                };

                let mut tfields = vec![
                    ("Tool".into(), tname.clone()),
                    ("Calls".into(), matching.len().to_string()),
                ];
                if let Some(c) = latest {
                    if !c.arguments_summary.trim().is_empty() {
                        tfields.push(("Arguments".into(), c.arguments_summary.clone()));
                    }
                    if let Some(ref res) = c.result_summary {
                        tfields.push(("Result".into(), res.clone()));
                    }
                }

                primitives.push(RenderPrimitive::Box {
                    id: format!("spec_tool_global_{profile_id}_{tname}"),
                    node_id: hall_node_id.clone(),
                    x: tx,
                    y: ty,
                    z: 0.9,
                    w: cell_w,
                    d: cell_d,
                    h: tool_h,
                    palette: tool_pal,
                    opacity: if is_calling || was_called { 0.98 } else { 0.56 },
                    dashed: !is_calling && !was_called,
                    struck: is_failed,
                    face_label: Some(if is_calling {
                        format!("{short_tlabel}…")
                    } else if matching.len() > 1 {
                        format!("{short_tlabel}×{}", matching.len())
                    } else {
                        short_tlabel.to_string()
                    }),
                    anim: if is_calling {
                        AnimHint::PulseActive
                    } else if was_called {
                        AnimHint::DropIn
                    } else {
                        AnimHint::Static
                    },
                    inspect: Some(InspectInfo {
                        title: format!("{} · `{tname}`", agent.profile_name),
                        badge: if is_calling {
                            "CALLING…".into()
                        } else if is_failed {
                            "FAILED".into()
                        } else if was_called {
                            "USED ✓".into()
                        } else {
                            "READY".into()
                        },
                        accent: if is_calling { "#ea580c" } else { bay_accent }.into(),
                        subtitle: Some(format!("Read-only tool on `{profile_id}`")),
                        body: latest.and_then(|c| c.result_summary.clone()),
                        fields: tfields,
                    }),
                });

                if is_calling {
                    primitives.push(RenderPrimitive::Connector {
                        id: format!("conn_spec_llm_tool_global_{profile_id}_{tname}"),
                        from: llm_center,
                        to: IsoCoord::new(tx + cell_w * 0.5, ty + cell_d * 0.5, 0.9 + tool_h),
                        color: "#ea580c".into(),
                        dashed: false,
                        animated: true,
                    });
                }
            }

            // 6. Truthful Cross-Floor Context-Read Wires to the currently targeted project!
            if let Some((pidx, proj)) = target_proj {
                let pcell = self.anchor(&format!("project:{pidx}"), project_fallback(pidx));
                let has_completed = proj
                    .recent_terminal
                    .iter()
                    .any(|w| w.status == "completed");
                if is_running || this_sig_fresh || has_completed {
                    primitives.push(RenderPrimitive::Connector {
                        id: format!("conn_hist_to_global_agent_{}_{}", proj.id, profile_id),
                        from: pcell.add(11.1, 7.0, 1.35),
                        to: IsoCoord::new(bx + 6.9, by + 1.25, 1.45),
                        color: if is_running || this_sig_fresh {
                            "#ea580c"
                        } else {
                            "#15803d"
                        }
                        .into(),
                        dashed: !is_running && !this_sig_fresh,
                        animated: is_running || this_sig_fresh,
                    });
                }

                let ws_tool_active = active_cap.is_some_and(|c| {
                    matches!(
                        c.capability_name.as_str(),
                        "git_diff" | "read_file" | "grep" | "list_files"
                    )
                });
                let ws_tool_used = cap_history.iter().any(|c| {
                    matches!(
                        c.capability_name.as_str(),
                        "git_diff" | "read_file" | "grep" | "list_files"
                    )
                });
                if self.show_fs_tree
                    && proj.workspace_path.is_some()
                    && (is_running || ws_tool_active || ws_tool_used)
                {
                    let fs_cell = self.fs_anchor_for(pidx, &proj.id);
                    primitives.push(RenderPrimitive::Connector {
                        id: format!("conn_fs_to_global_agent_{}_{}", proj.id, profile_id),
                        from: fs_cell.add(4.5 + (bidx as f64) * 3.0, 0.3, 0.8),
                        to: IsoCoord::new(bx + 4.8, by + 11.4, 1.1),
                        color: if ws_tool_active || is_running {
                            "#ea580c"
                        } else {
                            "#0f766e"
                        }
                        .into(),
                        dashed: !ws_tool_active && !is_running,
                        animated: ws_tool_active || is_running,
                    });
                }
            }
        }

        // Park one standby Agent Packet Courier Bot on the Shared Agent Hall's south apron when no
        // live Agent delivery mission is currently active (Courier Bots ALWAYS originate from the
        // Shared Agent Hall, never from the Global Scheduler!).
        if courier_missions.is_empty() {
            let standby = hall_cell.add(floor_w * 0.5, floor_d + 0.6, 0.0);
            courier_missions.push(CourierMissionViz {
                id: "courier_standby_agent_hall".into(),
                project_id: String::new(),
                source_kind: "agent".into(),
                source_id: agent_ids.first().cloned().unwrap_or_else(|| "agent_hall".into()),
                label: "Agent Packet Courier".into(),
                trigger_reason: "standby".into(),
                origin: standby,
                dock_stand: standby,
                dock_target: hall_cell.add(floor_w * 0.5, floor_d - 0.8, 0.8),
                event_tick: 0,
                current_tick: self.event_count,
                phase: "idle".into(),
                required_harness: None,
                required_model: None,
            });
        }
    }

    /// Emit the draggable 3D Isometric Filesystem Island (`fs:<project_id>`) attached beside a project's
    /// bound `git ws` station, complete with:
    /// - A 3D Worktrees Board mounted on the west edge with clickable ▲ / ▼ arrows to navigate & stage worktrees
    /// - A live staged 3D Filesystem Tree plinth with foldable folders, folded notification badges,
    ///   on-iso `Unfold All` / `Fold All` controls, and animated `FileEditBeam`s on harness edits.
    fn emit_project_fs_island(
        &self,
        pidx: usize,
        proj: &ProjectVizState,
        pcell: IsoCoord,
        nodes: &mut Vec<DraggableNodeInfo>,
        primitives: &mut Vec<RenderPrimitive>,
    ) {
        struct VisibleFsRow<'a> {
            path: String,
            parent_path: Option<String>,
            name: String,
            is_dir: bool,
            depth: usize,
            status: String,
            added_lines: u32,
            removed_lines: u32,
            entry_ref: Option<&'a crate::events::FsTreeEntryViz>,
        }

        let fs_node_id = format!("fs:{}", proj.id);
        let fs_cell = self.fs_anchor_for(pidx, &proj.id);
        let empty_folded = BTreeSet::new();
        let folded_set = self
            .fs_folded_by_project
            .get(&proj.id)
            .unwrap_or(&empty_folded);
        let root_folded = folded_set.contains("");

        let worktrees = effective_worktrees(proj);
        let has_wt_board = !worktrees.is_empty();
        let staged_idx = effective_staged_worktree_index(proj, &worktrees);
        let staged_wt = worktrees.get(staged_idx);
        let staged_path = staged_wt
            .map(|w| w.path.clone())
            .or_else(|| proj.workspace_path.clone());
        let staged_is_active = staged_wt.is_none_or(|w| w.is_active_workspace);
        let staged_branch_label = staged_wt.map(|w| {
            w.branch
                .clone()
                .or_else(|| w.head_commit.as_ref().map(|h| format!("@{h}")))
                .unwrap_or_else(|| w.name.clone())
        });

        let (wt_board_w, wt_board_d) = worktree_board_dimensions(proj);
        let (plinth_w, plinth_d) = fs_tree_plinth_dimensions(proj, folded_set);
        let (total_w, total_d) = fs_island_dimensions(proj, folded_set);
        let tree_origin_x = if has_wt_board {
            fs_cell.x + wt_board_w + WT_BOARD_GAP
        } else {
            fs_cell.x
        };
        let row_pitch = 1.48;

        // Count total files and changed files across the currently staged worktree
        let total_files = proj.fs_entries.iter().filter(|e| !e.is_dir).count();
        let total_changed_files = proj
            .fs_entries
            .iter()
            .filter(|e| {
                !e.is_dir
                    && (e.status != "clean"
                        || (staged_is_active && proj.fs_file_edit_seq.contains_key(&e.path)))
            })
            .count();

        // Build visible hierarchical rows respecting folded directories
        let mut visible: Vec<VisibleFsRow<'_>> = Vec::new();
        visible.push(VisibleFsRow {
            path: String::new(),
            parent_path: None,
            name: format!("{}/", proj.id),
            is_dir: true,
            depth: 0,
            status: if total_changed_files > 0 {
                "modified".to_string()
            } else {
                "clean".to_string()
            },
            added_lines: proj.fs_entries.iter().map(|e| e.added_lines).sum(),
            removed_lines: proj.fs_entries.iter().map(|e| e.removed_lines).sum(),
            entry_ref: None,
        });

        let mut overflow_hidden = 0usize;
        const MAX_VISIBLE_ROWS: usize = 36;
        if !root_folded {
            for e in &proj.fs_entries {
                let ancs = ancestor_dirs(&e.path);
                if ancs.iter().any(|a| folded_set.contains(a)) {
                    continue;
                }
                if visible.len() >= MAX_VISIBLE_ROWS {
                    overflow_hidden += 1;
                    continue;
                }
                let parent_path = ancs.last().cloned().or_else(|| Some(String::new()));
                let depth = ancs.len() + 1;
                let base_name = e.path.rsplit('/').next().unwrap_or(&e.path);
                let display_name = if e.is_dir {
                    format!("{base_name}/")
                } else {
                    base_name.to_string()
                };
                visible.push(VisibleFsRow {
                    path: e.path.clone(),
                    parent_path,
                    name: display_name,
                    is_dir: e.is_dir,
                    depth,
                    status: e.status.clone(),
                    added_lines: e.added_lines,
                    removed_lines: e.removed_lines,
                    entry_ref: Some(e),
                });
            }
        }

        nodes.push(DraggableNodeInfo {
            node_id: fs_node_id.clone(),
            label: format!("FS · {}", proj.id),
            anchor: fs_cell,
            width: total_w,
            depth: total_d,
            bounds: IsoBounds::from_box(fs_cell.x, fs_cell.y, fs_cell.z, total_w, total_d, 0.5),
            accent: "#0f766e".into(),
        });

        // Dashed bridge connector from the Builder `git ws` cube to this FS Island (landing on the Worktrees Board)
        let recently_edited = proj.fs_last_edit_seq > 0
            && self.event_count.saturating_sub(proj.fs_last_edit_seq) <= 3;
        primitives.push(RenderPrimitive::Connector {
            id: format!("conn_git_fs_{}", proj.id),
            from: pcell.add(10.4, 27.6, 0.95),
            to: fs_cell.add(0.2, 2.3, 0.45),
            color: if recently_edited {
                "#ea580c".into()
            } else {
                "#0f766e".into()
            },
            dashed: true,
            animated: recently_edited,
        });

        // -----------------------------------------------------------------
        // 3D WORKTREES BOARD (west wing of FS Island, with ▲ / ▼ navigation)
        // -----------------------------------------------------------------
        if has_wt_board {
            let mut scroll = self
                .worktree_scroll_by_project
                .get(&proj.id)
                .copied()
                .unwrap_or(0);
            keep_worktree_in_view(&mut scroll, staged_idx, worktrees.len(), MAX_VISIBLE_WORKTREES);
            let visible_end = (scroll + MAX_VISIBLE_WORKTREES).min(worktrees.len());

            // Physical coupler bridge linking the Worktrees Board to the staged FS Tree plinth
            primitives.push(RenderPrimitive::Box {
                id: format!("wt_bridge_{}", proj.id),
                node_id: fs_node_id.clone(),
                x: fs_cell.x + wt_board_w - 0.1,
                y: fs_cell.y + 1.1,
                z: 0.0,
                w: WT_BOARD_GAP + 0.2,
                d: (wt_board_d.min(plinth_d) - 2.2).max(2.4),
                h: 0.28,
                palette: IsoPalette::Dark,
                opacity: 0.84,
                dashed: false,
                struck: false,
                face_label: None,
                anim: AnimHint::Static,
                inspect: None,
            });

            let desired_limit = proj.desired_worktree_limit.max(1) as usize;
            let is_over_limit = worktrees.len() > desired_limit;

            // Grounded Blue (or Orange when over soft limit) Worktrees Board Base Plinth
            primitives.push(RenderPrimitive::Box {
                id: format!("wt_board_base_{}", proj.id),
                node_id: fs_node_id.clone(),
                x: fs_cell.x,
                y: fs_cell.y,
                z: 0.0,
                w: wt_board_w,
                d: wt_board_d,
                h: 0.42,
                palette: if is_over_limit {
                    IsoPalette::Orange
                } else {
                    IsoPalette::Blue
                },
                opacity: 0.92,
                dashed: false,
                struck: false,
                face_label: None,
                anim: AnimHint::Static,
                inspect: Some(InspectInfo {
                    title: format!("Git Worktrees Board — {}", proj.id),
                    badge: if is_over_limit {
                        format!("{}/{} OVER", worktrees.len(), desired_limit)
                    } else {
                        format!(
                            "{}/{} WT · CAP {}",
                            staged_idx + 1,
                            worktrees.len(),
                            desired_limit
                        )
                    },
                    accent: if is_over_limit { "#ea580c" } else { "#1d4ed8" }.into(),
                    subtitle: staged_branch_label
                        .as_ref()
                        .map(|b| format!("Staged: {b}")),
                    body: Some(if is_over_limit {
                        "Over soft desired worktree limit — hover a linked worktree to Consolidate into main or Delete with confirmation."
                            .into()
                    } else {
                        "Use ▲ / ▼ or click any worktree slab to change the FS Tree stage. Hover a worktree for Checkout, Consolidate, Open in Editor, or Delete."
                            .into()
                    }),
                    fields: vec![
                        ("Worktrees".into(), worktrees.len().to_string()),
                        (
                            "Soft Limit".into(),
                            format!(
                                "{} / {} desired{}",
                                worktrees.len(),
                                desired_limit,
                                if is_over_limit {
                                    " (OVER — consolidate)"
                                } else {
                                    ""
                                }
                            ),
                        ),
                        (
                            "Staged".into(),
                            staged_branch_label
                                .clone()
                                .unwrap_or_else(|| "default".into()),
                        ),
                        (
                            "Active Builder WS".into(),
                            proj.workspace_path
                                .clone()
                                .unwrap_or_else(|| "(unbound)".into()),
                        ),
                    ],
                }),
            });

            // Sculpted dark backing deck recessed on the Worktrees Board
            primitives.push(RenderPrimitive::Box {
                id: format!("wt_board_frame_{}", proj.id),
                node_id: fs_node_id.clone(),
                x: fs_cell.x + 0.28,
                y: fs_cell.y + 0.28,
                z: 0.42,
                w: wt_board_w - 0.56,
                d: wt_board_d - 0.56,
                h: 0.20,
                palette: IsoPalette::Dark,
                opacity: 0.92,
                dashed: false,
                struck: false,
                face_label: None,
                anim: AnimHint::Static,
                inspect: None,
            });

            // Header bezel displaying worktree counter + soft desired limit (`WT 1/2 · CAP 2` or `WT 3/2 OVER`)
            primitives.push(RenderPrimitive::Box {
                id: format!("wt_header_rail_{}", proj.id),
                node_id: fs_node_id.clone(),
                x: fs_cell.x + 0.45,
                y: fs_cell.y + 0.42,
                z: 0.62,
                w: wt_board_w - 0.90,
                d: 1.75,
                h: 0.44,
                palette: if is_over_limit {
                    IsoPalette::Orange
                } else {
                    IsoPalette::Dark
                },
                opacity: 0.98,
                dashed: false,
                struck: false,
                face_label: Some(if is_over_limit {
                    format!("WT {}/{} OVER", worktrees.len(), desired_limit)
                } else {
                    format!(
                        "WT {}/{} · CAP {}",
                        staged_idx + 1,
                        worktrees.len(),
                        desired_limit
                    )
                }),
                anim: AnimHint::Static,
                inspect: None,
            });

            // Dedicated right arrow track housing the clickable ▲ / ▼ 3D controls
            primitives.push(RenderPrimitive::Box {
                id: format!("wt_nav_rail_{}", proj.id),
                node_id: fs_node_id.clone(),
                x: fs_cell.x + 8.55,
                y: fs_cell.y + 3.05,
                z: 0.62,
                w: 1.72,
                d: (wt_board_d - 3.55).max(4.4),
                h: 0.16,
                palette: IsoPalette::Grey,
                opacity: 0.88,
                dashed: false,
                struck: false,
                face_label: None,
                anim: AnimHint::Static,
                inspect: None,
            });

            // Clickable Up (▲) & Down (▼) 3D navigation arrows on the Worktrees Board
            primitives.push(RenderPrimitive::IsoActionChip {
                id: format!("wt_btn_up_{}", proj.id),
                node_id: fs_node_id.clone(),
                at: fs_cell.add(9.42, 3.85, 1.08),
                label: "▲".into(),
                action: "wt_nav_up".into(),
                project_id: proj.id.clone(),
                target_path: None,
                accent: "#1d4ed8".into(),
                disabled: staged_idx == 0,
            });
            primitives.push(RenderPrimitive::IsoActionChip {
                id: format!("wt_btn_down_{}", proj.id),
                node_id: fs_node_id.clone(),
                at: fs_cell.add(9.42, wt_board_d - 1.25, 1.08),
                label: "▼".into(),
                action: "wt_nav_down".into(),
                project_id: proj.id.clone(),
                target_path: None,
                accent: "#1d4ed8".into(),
                disabled: staged_idx + 1 >= worktrees.len(),
            });

            // Worktree rows inside the visible window
            let slot_pitch = 2.08;
            let mut staged_connector_from: Option<(IsoCoord, f64)> = None;

            for (vis_idx, wt) in worktrees[scroll..visible_end].iter().enumerate() {
                let abs_idx = scroll + vis_idx;
                let is_staged = abs_idx == staged_idx;
                let row_y = fs_cell.y + 3.25 + (vis_idx as f64) * slot_pitch;
                let slab_x = fs_cell.x + 0.62 + if is_staged { 0.30 } else { 0.0 };
                let slab_w = 7.25;
                let slab_d = 1.34;
                let slab_z = 0.64;
                let slab_h = if is_staged { 0.66 } else { 0.38 };

                if is_staged {
                    staged_connector_from = Some((
                        IsoCoord::new(
                            slab_x + slab_w,
                            row_y + slab_d * 0.5,
                            slab_z + 0.38,
                        ),
                        row_y + slab_d * 0.5,
                    ));
                }

                let palette = if wt.is_prunable {
                    IsoPalette::Red
                } else if wt.is_active_workspace {
                    IsoPalette::Green
                } else if is_staged {
                    IsoPalette::Cyan
                } else if wt.dirty_count > 0 {
                    IsoPalette::Orange
                } else {
                    IsoPalette::Grey
                };

                let raw_label = wt
                    .branch
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| wt.head_commit.as_ref().map(|h| format!("@{h}")))
                    .unwrap_or_else(|| wt.name.clone());
                let short_label = shorten_wt_label(&raw_label, 14);

                let status_badge = if wt.is_prunable {
                    "PRUNABLE".to_string()
                } else if wt.is_active_workspace && is_staged {
                    "ACTIVE · STAGED".to_string()
                } else if wt.is_active_workspace {
                    "CHECKED OUT".to_string()
                } else if is_staged {
                    "STAGED".to_string()
                } else if wt.is_locked {
                    "LOCKED".to_string()
                } else if wt.is_main {
                    "MAIN".to_string()
                } else {
                    "LINKED".to_string()
                };

                let mut wt_fields = vec![
                    (
                        "Branch".into(),
                        wt.branch
                            .clone()
                            .unwrap_or_else(|| {
                                if wt.is_detached {
                                    "detached HEAD".into()
                                } else {
                                    wt.name.clone()
                                }
                            }),
                    ),
                    (
                        "Role".into(),
                        if wt.is_main {
                            "Primary (main) worktree".into()
                        } else {
                            "Linked git worktree".into()
                        },
                    ),
                    (
                        "Builder WS".into(),
                        if wt.is_active_workspace {
                            "Checked out (git ws)".into()
                        } else {
                            "Not checked out".into()
                        },
                    ),
                    (
                        "FS Stage".into(),
                        if is_staged {
                            "Staged on FS Tree".into()
                        } else {
                            "Click slab or ▲/▼ to stage".into()
                        },
                    ),
                    (
                        "Changes".into(),
                        if wt.dirty_count > 0 {
                            format!("{} dirty file(s)", wt.dirty_count)
                        } else {
                            "Clean".into()
                        },
                    ),
                ];
                if let Some(ref commit) = wt.head_commit {
                    wt_fields.insert(1, ("HEAD".into(), commit.clone()));
                }
                if !wt.is_main && (wt.ahead_count > 0 || wt.behind_count > 0) {
                    wt_fields.push((
                        "vs Target".into(),
                        format!("+{} / -{}", wt.ahead_count, wt.behind_count),
                    ));
                }
                if !wt.touched_areas.is_empty() {
                    wt_fields.push(("Touched Areas".into(), wt.touched_areas.join(", ")));
                }
                wt_fields.push((
                    "Soft Limit".into(),
                    format!("{} / {} desired", worktrees.len(), desired_limit),
                ));
                if wt.is_locked {
                    wt_fields.push(("Lock".into(), "Locked".into()));
                }
                if wt.is_prunable {
                    wt_fields.push(("Directory".into(), "Missing (prunable)".into()));
                }

                let body_text = if wt.is_prunable {
                    "Worktree directory is missing on disk. Delete/prune to clean up git metadata."
                } else if wt.is_main {
                    "Primary repository checkout. Cannot be deleted via git worktree remove; click to stage or checkout."
                } else if wt.is_active_workspace {
                    "Currently checked out as the project's active git ws. Hover actions let you consolidate into main, open in editor, or delete with confirmation."
                } else {
                    "Linked git worktree. Click to stage its filesystem tree, or hover to Checkout, Consolidate into main, Open in Editor, or Delete."
                };

                primitives.push(RenderPrimitive::WorktreeNode {
                    id: format!("wt_node_{}_{}", proj.id, abs_idx),
                    node_id: fs_node_id.clone(),
                    project_id: proj.id.clone(),
                    path: wt.path.clone(),
                    label: short_label,
                    branch: wt.branch.clone(),
                    head_commit: wt.head_commit.clone(),
                    index: abs_idx,
                    total_count: worktrees.len(),
                    is_main: wt.is_main,
                    is_detached: wt.is_detached,
                    is_locked: wt.is_locked,
                    is_prunable: wt.is_prunable,
                    dirty_count: wt.dirty_count,
                    ahead_count: wt.ahead_count,
                    behind_count: wt.behind_count,
                    touched_areas: wt.touched_areas.clone(),
                    desired_worktree_limit: proj.desired_worktree_limit.max(1),
                    is_staged,
                    is_active_workspace: wt.is_active_workspace,
                    x: slab_x,
                    y: row_y,
                    z: slab_z,
                    w: slab_w,
                    d: slab_d,
                    h: slab_h,
                    palette,
                    inspect: Some(InspectInfo {
                        title: format!("Worktree · {raw_label}"),
                        badge: status_badge,
                        accent: palette.colors().stroke.into(),
                        subtitle: Some(wt.path.clone()),
                        body: Some(body_text.into()),
                        fields: wt_fields,
                    }),
                });

                if wt.dirty_count > 0 {
                    primitives.push(RenderPrimitive::IsoBadge {
                        id: format!("wt_dirty_badge_{}_{}", proj.id, abs_idx),
                        node_id: fs_node_id.clone(),
                        at: IsoCoord::new(
                            slab_x - 0.55,
                            row_y + slab_d * 0.68,
                            slab_z + 0.25,
                        ),
                        text: format!("{} Δ", wt.dirty_count),
                        bg: "#ea580c".into(),
                        fg: "#ffffff".into(),
                        pulse: false,
                        inspect: None,
                    });
                }
            }

            // Overflow scroll cues when > MAX_VISIBLE_WORKTREES exist
            if scroll > 0 {
                primitives.push(RenderPrimitive::IsoBadge {
                    id: format!("wt_scroll_up_{}", proj.id),
                    node_id: fs_node_id.clone(),
                    at: fs_cell.add(4.3, 2.75, 1.05),
                    text: format!("↑ {scroll}"),
                    bg: "#334155".into(),
                    fg: "#f8fafc".into(),
                    pulse: false,
                    inspect: None,
                });
            }
            if visible_end < worktrees.len() {
                primitives.push(RenderPrimitive::IsoBadge {
                    id: format!("wt_scroll_down_{}", proj.id),
                    node_id: fs_node_id.clone(),
                    at: fs_cell.add(4.3, wt_board_d - 0.35, 1.02),
                    text: format!("↓ {}", worktrees.len() - visible_end),
                    bg: "#334155".into(),
                    fg: "#f8fafc".into(),
                    pulse: false,
                    inspect: None,
                });
            }

            // Animated conduit from the staged worktree slab straight across into the FS Tree Stage!
            if let Some((from_pt, from_y)) = staged_connector_from {
                let target_y = from_y.clamp(fs_cell.y + 2.2, fs_cell.y + plinth_d - 1.0);
                primitives.push(RenderPrimitive::Connector {
                    id: format!("conn_wt_stage_{}", proj.id),
                    from: from_pt,
                    to: IsoCoord::new(tree_origin_x + 0.22, target_y, 0.52),
                    color: if staged_is_active {
                        "#15803d".into()
                    } else {
                        "#0891b2".into()
                    },
                    dashed: false,
                    animated: true,
                });
            }
        }

        // Grounded FS Tree Stage Plinth Floor + Top Control Rail
        let stage_header_label = staged_branch_label
            .as_deref()
            .map(|b| format!("FS · {}", shorten_wt_label(b, 14)))
            .unwrap_or_else(|| "FS TREE".to_string());

        primitives.push(RenderPrimitive::Box {
            id: format!("fs_plinth_{}", proj.id),
            node_id: fs_node_id.clone(),
            x: tree_origin_x,
            y: fs_cell.y,
            z: 0.0,
            w: plinth_w,
            d: plinth_d,
            h: 0.42,
            palette: IsoPalette::Cyan,
            opacity: 0.90,
            dashed: false,
            struck: false,
            face_label: None,
            anim: AnimHint::Static,
            inspect: Some(InspectInfo {
                title: format!("Filesystem Island — {}/", proj.id),
                badge: if total_changed_files > 0 {
                    format!("{total_changed_files} Δ")
                } else {
                    format!("{total_files} FILES")
                },
                accent: "#0f766e".into(),
                subtitle: staged_path.clone().or_else(|| proj.workspace_path.clone()),
                body: Some(
                    "Live isometric view of the staged git worktree. Use the Worktrees Board to switch stages, click folders to fold/unfold, or click files for Visual Diff."
                        .into(),
                ),
                fields: vec![
                    (
                        "Staged Worktree".into(),
                        staged_branch_label
                            .clone()
                            .unwrap_or_else(|| "default".into()),
                    ),
                    (
                        "Stage Mode".into(),
                        if staged_is_active {
                            "Checked out (active git ws)".into()
                        } else {
                            "Preview stage (not checked out)".into()
                        },
                    ),
                    ("Files".into(), total_files.to_string()),
                    ("Changed".into(), total_changed_files.to_string()),
                    ("Folded Dirs".into(), folded_set.len().to_string()),
                ],
            }),
        });

        primitives.push(RenderPrimitive::Box {
            id: format!("fs_header_rail_{}", proj.id),
            node_id: fs_node_id.clone(),
            x: tree_origin_x + 0.35,
            y: fs_cell.y + 0.35,
            z: 0.42,
            w: plinth_w - 0.7,
            d: 1.5,
            h: 0.16,
            palette: IsoPalette::Dark,
            opacity: 0.92,
            dashed: false,
            struck: false,
            face_label: Some(stage_header_label),
            anim: AnimHint::Static,
            inspect: None,
        });

        // On-Iso UI Options directly mounted on the FS plinth: `Unfold All` & `Fold All`
        let has_any_dir = proj.fs_entries.iter().any(|e| e.is_dir);
        let any_folded = !folded_set.is_empty();
        let any_unfolded_dir = !root_folded
            && (!has_any_dir
                || proj
                    .fs_entries
                    .iter()
                    .any(|e| e.is_dir && !folded_set.contains(&e.path)));

        primitives.push(RenderPrimitive::IsoActionChip {
            id: format!("fs_btn_unfold_{}", proj.id),
            node_id: fs_node_id.clone(),
            at: IsoCoord::new(tree_origin_x + plinth_w - 5.4, fs_cell.y + 1.05, 0.82),
            label: "Unfold All".into(),
            action: "fs_unfold_all".into(),
            project_id: proj.id.clone(),
            target_path: None,
            accent: "#0f766e".into(),
            disabled: !any_folded,
        });
        primitives.push(RenderPrimitive::IsoActionChip {
            id: format!("fs_btn_fold_{}", proj.id),
            node_id: fs_node_id.clone(),
            at: IsoCoord::new(tree_origin_x + plinth_w - 1.65, fs_cell.y + 1.05, 0.82),
            label: "Fold All".into(),
            action: "fs_fold_all".into(),
            project_id: proj.id.clone(),
            target_path: None,
            accent: "#475569".into(),
            disabled: !any_unfolded_dir,
        });

        // Floor caption below the FS Island
        let mut metric_parts: Vec<String> = Vec::new();
        if let Some(ref br) = staged_branch_label {
            metric_parts.push(br.clone());
        }
        if total_files == 0 {
            metric_parts.push("empty".to_string());
        } else if total_changed_files > 0 {
            metric_parts.push(format!("{total_files} files · {total_changed_files} Δ"));
        } else {
            metric_parts.push(format!("{total_files} files"));
        }
        if worktrees.len() > 1 {
            metric_parts.push(format!("{} wt", worktrees.len()));
        }
        let metric = metric_parts.join(" · ");
        primitives.push(RenderPrimitive::FloorCaption {
            id: format!("cap_fs_{}", proj.id),
            node_id: fs_node_id.clone(),
            at: fs_cell.add(total_w * 0.5, total_d + 0.8, 0.0),
            title: format!("FS · {}/", proj.id),
            metric: Some(metric),
            color: "#0f766e".into(),
        });

        // Render every visible folder prism and file slab + hierarchical connectors + notification badges
        let mut node_centers: BTreeMap<String, IsoCoord> = BTreeMap::new();
        let mut node_stems: BTreeMap<String, IsoCoord> = BTreeMap::new();
        let mut file_status_map: BTreeMap<String, String> = BTreeMap::new();
        let mut file_stats_map: BTreeMap<String, (u32, u32)> = BTreeMap::new();
        for e in &proj.fs_entries {
            if !e.is_dir {
                file_status_map.insert(e.path.clone(), e.status.clone());
                file_stats_map.insert(e.path.clone(), (e.added_lines, e.removed_lines));
            }
        }

        for (row_idx, row) in visible.iter().enumerate() {
            let indent_x = tree_origin_x + 0.85 + (row.depth as f64) * 1.45;
            let row_y = fs_cell.y + 2.35 + (row_idx as f64) * row_pitch;
            let slab_w = (plinth_w - (indent_x - tree_origin_x) - 1.35).clamp(3.6, 8.6);
            let slab_d = 1.04;
            let slab_h = if row.is_dir { 0.64 } else { 0.42 };
            let slab_z = 0.44;

            let center = IsoCoord::new(
                indent_x + slab_w * 0.5,
                row_y + slab_d * 0.5,
                slab_z + slab_h,
            );
            node_centers.insert(row.path.clone(), center);
            node_stems.insert(
                row.path.clone(),
                IsoCoord::new(indent_x + 0.55, row_y + slab_d * 0.85, slab_z + 0.12),
            );

            // Hierarchy tree branch wire from parent folder down to this child
            if let Some(parent_key) = &row.parent_path
                && let Some(parent_stem) = node_stems.get(parent_key)
            {
                primitives.push(RenderPrimitive::Connector {
                    id: format!("fs_edge_{}_{}", proj.id, row_idx),
                    from: *parent_stem,
                    to: IsoCoord::new(indent_x, row_y + slab_d * 0.5, slab_z + 0.14),
                    color: "#64748b".into(),
                    dashed: false,
                    animated: false,
                });
            }

            let is_folded = row.is_dir && folded_set.contains(&row.path);

            // Compute folder descendant stats (for folded notification badges & tooltip!)
            let (changed_descendants, dir_added, dir_removed, hidden_changed_list, last_edit_seq) =
                if row.is_dir {
                    let prefix = if row.path.is_empty() {
                        String::new()
                    } else {
                        format!("{}/", row.path)
                    };
                    let mut changed = 0usize;
                    let mut add_sum = 0u32;
                    let mut rem_sum = 0u32;
                    let mut max_seq = 0u64;
                    let mut changed_names: Vec<String> = Vec::new();
                    for e in &proj.fs_entries {
                        if e.is_dir {
                            continue;
                        }
                        if !prefix.is_empty() && !e.path.starts_with(&prefix) {
                            continue;
                        }
                        let seq = if staged_is_active {
                            proj.fs_file_edit_seq.get(&e.path).copied().unwrap_or(0)
                        } else {
                            0
                        };
                        let is_changed = e.status != "clean" || seq > 0;
                        if is_changed {
                            changed += 1;
                            add_sum = add_sum.saturating_add(e.added_lines);
                            rem_sum = rem_sum.saturating_add(e.removed_lines);
                            max_seq = max_seq.max(seq);
                            if changed_names.len() < 8 {
                                changed_names.push(format!("{} [{}]", e.path, e.status));
                            }
                        }
                    }
                    (changed, add_sum, rem_sum, changed_names, max_seq)
                } else {
                    let seq = if staged_is_active {
                        proj.fs_file_edit_seq.get(&row.path).copied().unwrap_or(0)
                    } else {
                        0
                    };
                    (0, row.added_lines, row.removed_lines, Vec::new(), seq)
                };

            let palette = if row.is_dir {
                if is_folded && changed_descendants > 0 {
                    IsoPalette::Orange
                } else {
                    IsoPalette::Yellow
                }
            } else {
                fs_file_palette(&row.path, &row.status)
            };

            let mut fields = vec![
                (
                    "Path".into(),
                    if row.path.is_empty() {
                        format!("{}/", proj.id)
                    } else {
                        row.path.clone()
                    },
                ),
                (
                    "Action".into(),
                    if row.is_dir {
                        if is_folded {
                            "Click folder to unfold".into()
                        } else {
                            "Click folder to fold".into()
                        }
                    } else {
                        "Click file for Visual Diff".into()
                    },
                ),
            ];
            if let Some(ref br) = staged_branch_label {
                fields.push(("Worktree".into(), br.clone()));
            }
            if row.is_dir {
                fields.push(("Changed Files Inside".into(), changed_descendants.to_string()));
                if dir_added > 0 || dir_removed > 0 {
                    fields.push(("Lines".into(), format!("+{dir_added} -{dir_removed}")));
                }
            } else {
                fields.push(("Status".into(), row.status.to_uppercase()));
                if row.added_lines > 0 || row.removed_lines > 0 {
                    fields.push((
                        "Diff".into(),
                        format!("+{} -{}", row.added_lines, row.removed_lines),
                    ));
                }
            }

            let inspect_body = if row.is_dir && !hidden_changed_list.is_empty() {
                Some(format!("Changed files:\n{}", hidden_changed_list.join("\n")))
            } else if !row.is_dir && row.entry_ref.is_some() && staged_is_active {
                proj.fs_diff_previews
                    .get(&row.path)
                    .map(|p| {
                        let first_lines: Vec<&str> = p.unified_diff.lines().take(6).collect();
                        first_lines.join("\n")
                    })
                    .filter(|s| !s.trim().is_empty())
            } else {
                None
            };

            primitives.push(RenderPrimitive::FsNode {
                id: format!("fs_node_{}_{}", proj.id, row_idx),
                node_id: fs_node_id.clone(),
                project_id: proj.id.clone(),
                worktree_path: staged_path.clone(),
                path: row.path.clone(),
                name: row.name.clone(),
                is_dir: row.is_dir,
                folded: is_folded,
                status: row.status.clone(),
                changed_descendants,
                added_lines: dir_added,
                removed_lines: dir_removed,
                last_edit_seq,
                x: indent_x,
                y: row_y,
                z: slab_z,
                w: slab_w,
                d: slab_d,
                h: slab_h,
                palette,
                inspect: Some(InspectInfo {
                    title: if row.is_dir {
                        format!("Folder · {}", row.name)
                    } else {
                        format!("File · {}", row.name)
                    },
                    badge: if row.is_dir {
                        if is_folded {
                            if changed_descendants > 0 {
                                format!("FOLDED · {changed_descendants} Δ")
                            } else {
                                "FOLDED".into()
                            }
                        } else {
                            "OPEN".into()
                        }
                    } else {
                        row.status.to_uppercase()
                    },
                    accent: palette.colors().stroke.into(),
                    subtitle: Some(match &staged_branch_label {
                        Some(br) => format!("{} [{}] · {}", proj.id, br, row.path),
                        None => format!("{} · {}", proj.id, row.path),
                    }),
                    body: inspect_body,
                    fields,
                }),
            });

            // Folded folder notification badge!
            if row.is_dir && is_folded && changed_descendants > 0 {
                let pulsing = last_edit_seq > 0 && last_edit_seq == proj.fs_last_edit_seq;
                primitives.push(RenderPrimitive::IsoBadge {
                    id: format!("fs_fold_badge_{}_{}", proj.id, row_idx),
                    node_id: fs_node_id.clone(),
                    at: IsoCoord::new(
                        indent_x + slab_w - 0.1,
                        row_y + 0.25,
                        slab_z + slab_h + 0.42,
                    ),
                    text: format!("{changed_descendants} Δ"),
                    bg: if pulsing { "#dc2626".into() } else { "#ea580c".into() },
                    fg: "#ffffff".into(),
                    pulse: pulsing,
                    inspect: None,
                });
            }

            // File change status / line delta badge
            if !row.is_dir && (row.status != "clean" || row.added_lines > 0 || row.removed_lines > 0)
            {
                let pulsing = last_edit_seq > 0 && last_edit_seq == proj.fs_last_edit_seq;
                let badge_text = if row.added_lines > 0 && row.removed_lines > 0 {
                    format!("+{} -{}", row.added_lines, row.removed_lines)
                } else if row.added_lines > 0 {
                    format!("+{}", row.added_lines)
                } else if row.removed_lines > 0 {
                    format!("-{}", row.removed_lines)
                } else {
                    match row.status.as_str() {
                        "added" => "NEW".into(),
                        "deleted" => "DEL".into(),
                        _ => "MOD".into(),
                    }
                };
                let badge_bg = match row.status.as_str() {
                    "added" => "#15803d",
                    "deleted" => "#dc2626",
                    _ => "#ea580c",
                };
                primitives.push(RenderPrimitive::IsoBadge {
                    id: format!("fs_file_badge_{}_{}", proj.id, row_idx),
                    node_id: fs_node_id.clone(),
                    at: IsoCoord::new(
                        indent_x + slab_w + 0.22,
                        row_y + 0.52,
                        slab_z + slab_h + 0.28,
                    ),
                    text: badge_text,
                    bg: badge_bg.into(),
                    fg: "#ffffff".into(),
                    pulse: pulsing,
                    inspect: None,
                });
            }
        }

        if overflow_hidden > 0 {
            primitives.push(RenderPrimitive::IsoBadge {
                id: format!("fs_overflow_{}", proj.id),
                node_id: fs_node_id.clone(),
                at: IsoCoord::new(
                    tree_origin_x + plinth_w * 0.5,
                    fs_cell.y + plinth_d - 0.55,
                    0.72,
                ),
                text: format!("+{overflow_hidden} more files"),
                bg: "#334155".into(),
                fg: "#f8fafc".into(),
                pulse: false,
                inspect: None,
            });
        }

        // Animated 3D FileEditBeam(s) from the editing Builder Bay's Reactor Tower -> edited File slab!
        if staged_is_active && proj.fs_last_edit_seq > 0 && !proj.fs_last_edit_paths.is_empty() {
            let slots = effective_builder_slots(proj);
            let builder_origin =
                builder_bay_reactor_center(pcell, &slots, proj.fs_last_edit_harness.as_deref());
            let builder_node_id = format!("project:{pidx}");
            for (beam_idx, edited_path) in proj.fs_last_edit_paths.iter().take(4).enumerate() {
                // Find the visible target: exact file if unfolded, else nearest visible folded ancestor folder!
                let target = node_centers.get(edited_path).copied().or_else(|| {
                    for anc in ancestor_dirs(edited_path).into_iter().rev() {
                        if let Some(c) = node_centers.get(&anc) {
                            return Some(*c);
                        }
                    }
                    node_centers.get("").copied()
                });
                let Some(target_coord) = target else {
                    continue;
                };
                let status = file_status_map
                    .get(edited_path)
                    .cloned()
                    .unwrap_or_else(|| "modified".to_string());
                let (add_l, rem_l) = file_stats_map.get(edited_path).copied().unwrap_or((0, 0));
                let color = match status.as_str() {
                    "added" => "#16a34a",
                    "deleted" => "#dc2626",
                    _ => "#ea580c",
                };
                let short_name = edited_path.rsplit('/').next().unwrap_or(edited_path);
                let delta_str = if add_l > 0 || rem_l > 0 {
                    format!(" (+{add_l} -{rem_l})")
                } else {
                    String::new()
                };
                primitives.push(RenderPrimitive::FileEditBeam {
                    id: format!("fs_beam_{}_{}_{}", proj.id, proj.fs_last_edit_seq, beam_idx),
                    project_id: proj.id.clone(),
                    from_node_id: builder_node_id.clone(),
                    to_node_id: fs_node_id.clone(),
                    from: builder_origin,
                    to: target_coord,
                    color: color.into(),
                    label: format!("{short_name}{delta_str}"),
                    path: edited_path.clone(),
                    status,
                    event_seq: proj.fs_last_edit_seq,
                });
            }
        }
    }
}

fn shorten_wt_label(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let prefix: String = trimmed.chars().take(keep).collect();
    format!("{prefix}…")
}

fn fs_file_palette(path: &str, status: &str) -> IsoPalette {
    match status {
        "added" => return IsoPalette::Green,
        "modified" => return IsoPalette::Orange,
        "deleted" => return IsoPalette::Red,
        _ => {}
    }
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".rs") {
        IsoPalette::Cyan
    } else if lower.ends_with(".toml") || lower.ends_with(".json") || lower.ends_with(".yaml") {
        IsoPalette::Purple
    } else if lower.ends_with(".md") || lower.ends_with(".txt") {
        IsoPalette::Blue
    } else {
        IsoPalette::Grey
    }
}

fn outbound_kind_visual(kind: &str) -> (IsoPalette, &'static str) {
    match kind {
        "progress_report" => (IsoPalette::Blue, "PROG"),
        "blocker" => (IsoPalette::Red, "BLOCK"),
        "question" => (IsoPalette::Yellow, "ASK"),
        "result" => (IsoPalette::Cyan, "RES"),
        _ => (IsoPalette::Green, "OUT"),
    }
}

struct LlmBuildingSpec<'a> {
    prefix: &'a str,
    node_id: &'a str,
    origin: IsoCoord,
    w: f64,
    d: f64,
    housing_h: f64,
    building_title: &'a str,
    building_subtitle: &'a str,
    accent: &'a str,
    state: &'a LlmCallSiteState,
    detail_override: Option<String>,
    context_fallback: &'a str,
}

fn build_llm_call_inspect(
    title: &str,
    subtitle: &str,
    accent: &str,
    state: &LlmCallSiteState,
    context_fallback: &str,
) -> InspectInfo {
    let badge = match state.status.as_str() {
        "calling" => format!("CALLING · {}", state.model_label()),
        "completed" => format!("DONE · {}", state.model_label()),
        "failed" => format!("FAILED · {}", state.model_label()),
        _ => "IDLE".to_string(),
    };
    let mut fields = vec![
        ("Model".to_string(), state.model_label().to_string()),
        ("Call State".to_string(), state.status.clone()),
        ("Completed Calls".to_string(), state.total_calls.to_string()),
    ];
    if let Some(cid) = &state.call_id {
        fields.push(("Call ID".to_string(), cid.clone()));
    }
    if state.input_tokens > 0 || state.output_tokens > 0 {
        fields.push((
            "Token Usage".to_string(),
            format!("{} in / {} out", state.input_tokens, state.output_tokens),
        ));
    }
    if let Some(inp) = &state.input_preview {
        fields.push(("Input".to_string(), inp.chars().take(120).collect()));
    }
    let body = if let Some(err) = &state.error {
        Some(format!("Error: {err}"))
    } else if let Some(out) = &state.output_preview {
        Some(out.clone())
    } else if let Some(ctx) = &state.context_preview {
        Some(ctx.clone())
    } else if !context_fallback.trim().is_empty() {
        Some(context_fallback.to_string())
    } else {
        None
    };

    InspectInfo {
        title: title.to_string(),
        badge,
        accent: if state.status == "failed" {
            "#dc2626".to_string()
        } else if state.is_calling() {
            "#15803d".to_string()
        } else {
            accent.to_string()
        },
        subtitle: Some(subtitle.to_string()),
        body,
        fields,
    }
}

/// Reusable dedicated isometric LLM building:
/// 1. Architectural stone housing shell (`IsoPalette::Grey`)
/// 2. Dark compute pedestal (`IsoPalette::Dark`)
/// 3. Distinct Green Model Box (`IsoPalette::Green`) representing the real LLM model
/// 4. Crisp readable [`RenderPrimitive::ModelTag`] displaying the real model name or explicit `unknown`
fn llm_building_prim_ids(prefix: &str) -> Vec<String> {
    vec![
        format!("{prefix}_housing"),
        format!("{prefix}_plinth"),
        format!("{prefix}_model"),
        format!("{prefix}_model_tag"),
    ]
}

fn emit_llm_building(out: &mut Vec<RenderPrimitive>, spec: LlmBuildingSpec<'_>) {
    let inspect = build_llm_call_inspect(
        spec.building_title,
        spec.building_subtitle,
        spec.accent,
        spec.state,
        spec.context_fallback,
    );

    // 1. Building housing shell
    out.push(RenderPrimitive::Box {
        id: format!("{}_housing", spec.prefix),
        node_id: spec.node_id.into(),
        x: spec.origin.x,
        y: spec.origin.y,
        z: spec.origin.z,
        w: spec.w,
        d: spec.d,
        h: spec.housing_h,
        palette: IsoPalette::Grey,
        opacity: 0.96,
        dashed: false,
        struck: false,
        face_label: None,
        anim: AnimHint::Static,
        inspect: Some(inspect.clone()),
    });

    // 2. Dark compute plinth on top of the housing
    let plinth_w = (spec.w - 1.1).max(2.6);
    let plinth_d = (spec.d - 1.1).max(2.6);
    let plinth_x = spec.origin.x + (spec.w - plinth_w) * 0.5;
    let plinth_y = spec.origin.y + (spec.d - plinth_d) * 0.5;
    let plinth_z = spec.origin.z + spec.housing_h;
    let plinth_h = 0.62;
    out.push(RenderPrimitive::Box {
        id: format!("{}_plinth", spec.prefix),
        node_id: spec.node_id.into(),
        x: plinth_x,
        y: plinth_y,
        z: plinth_z,
        w: plinth_w,
        d: plinth_d,
        h: plinth_h,
        palette: IsoPalette::Dark,
        opacity: 0.98,
        dashed: false,
        struck: false,
        face_label: None,
        anim: AnimHint::Static,
        inspect: Some(inspect.clone()),
    });

    // 3. Distinct Green Model Box representing the actual LLM model for this building!
    let model_w = (plinth_w - 0.7).max(2.0);
    let model_d = (plinth_d - 0.7).max(2.0);
    let model_x = spec.origin.x + (spec.w - model_w) * 0.5;
    let model_y = spec.origin.y + (spec.d - model_d) * 0.5;
    let model_z = plinth_z + plinth_h;
    let model_h = 1.65;
    let is_calling = spec.state.is_calling();
    let is_failed = spec.state.status == "failed";
    out.push(RenderPrimitive::Box {
        id: format!("{}_model", spec.prefix),
        node_id: spec.node_id.into(),
        x: model_x,
        y: model_y,
        z: model_z,
        w: model_w,
        d: model_d,
        h: model_h,
        palette: IsoPalette::Green,
        opacity: if spec.state.status == "idle" { 0.80 } else { 1.0 },
        dashed: false,
        struck: is_failed,
        face_label: Some(if is_calling { "LLM…".into() } else { "LLM".into() }),
        anim: if is_calling {
            AnimHint::PulseActive
        } else {
            AnimHint::Static
        },
        inspect: Some(inspect.clone()),
    });

    // 4. Readable ModelTag anchored right above the distinct green Model Box
    let detail = spec.detail_override.or_else(|| match spec.state.status.as_str() {
        "calling" => Some("calling…".to_string()),
        "failed" => Some("failed".to_string()),
        "completed" => Some(format!("{} out", spec.state.output_tokens)),
        _ => Some("idle".to_string()),
    });
    out.push(RenderPrimitive::ModelTag {
        id: format!("{}_model_tag", spec.prefix),
        node_id: spec.node_id.into(),
        at: IsoCoord::new(
            model_x + model_w * 0.5,
            model_y + model_d * 0.5,
            model_z + model_h + 0.15,
        ),
        model_label: spec.state.model_label().to_string(),
        status: spec.state.status.clone(),
        detail,
        inspect: Some(inspect),
    });
}

struct MiniFactoryToolBoardSpec<'a> {
    factory: HarnessFactoryId,
    node_id: &'a str,
    deck_origin: IsoCoord,
    llm_anchor: IsoCoord,
    accent: &'a str,
    llm_state: &'a LlmCallSiteState,
    history: &'a [FactoryCapabilityCallViz],
}

/// Reusable macro-driven Tool & Capability Board attached to each mini Rust `Harness` factory
/// (`Categorizer`, `General Q`, `? Lookback`, `Outbound Composer`).
///
/// Mirrors the Project Manager's `ptool_deck_*` design language 1-to-1:
/// - Driven directly from `factory.catalog()` (`#[derive(AnvilToolCatalog)]`) — zero code/UI drift.
/// - Shows real `Hook` / `Contract` / `Tool` cubes that light up orange pulsing with a live wire
///   from the LLM box while running, green on latest completion, group-colored on prior runs, and
///   red on error.
/// - Displays an explicit dashed `0 tools` slot whenever the factory currently registers 0 LLM tools,
///   and automatically expands to render real tool cubes the moment any `kind = Tool` variant is added.
fn emit_mini_factory_tool_board(
    out: &mut Vec<RenderPrimitive>,
    spec: MiniFactoryToolBoardSpec<'_>,
) {
    let factory_key = spec.factory.as_str();
    let catalog = spec.factory.catalog();
    let tool_count = catalog
        .iter()
        .filter(|d| d.kind == CapabilityKind::Tool)
        .count();
    let hook_count = catalog
        .iter()
        .filter(|d| d.kind == CapabilityKind::Hook)
        .count();
    let contract_count = catalog
        .iter()
        .filter(|d| d.kind == CapabilityKind::Contract)
        .count();

    let factory_history: Vec<&FactoryCapabilityCallViz> = spec
        .history
        .iter()
        .filter(|c| c.factory_id == factory_key)
        .collect();
    let active_cap = factory_history.iter().rev().find(|c| c.status == "calling").copied();
    let latest_completed_name = factory_history
        .iter()
        .rev()
        .find(|c| c.status != "calling")
        .map(|c| c.capability_name.as_str());

    // Backwards-compatible fallback for older recorded sessions captured before
    // `FactoryCapability*` events existed: reflect the building's real `LlmCallSiteState`.
    let use_legacy_fallback = factory_history.is_empty()
        && (spec.llm_state.is_calling()
            || spec.llm_state.total_calls > 0
            || spec.llm_state.status == "failed");

    let max_row = catalog.iter().map(|d| d.row).max().unwrap_or(0);
    let max_catalog_col = catalog.iter().map(|d| d.col).max().unwrap_or(0);
    let show_zero_tools_slot = tool_count == 0;
    let total_cols = if show_zero_tools_slot {
        max_catalog_col + 2
    } else {
        max_catalog_col + 1
    };
    let total_rows = max_row + 1;

    let slot_w = 2.02;
    let slot_d = 1.55;
    let col_step = 2.38;
    let row_step = 1.92;
    let pad_x = 0.45;
    let pad_y = 0.42;
    let deck_w = pad_x * 2.0 + ((total_cols.saturating_sub(1)) as f64) * col_step + slot_w;
    let deck_d = pad_y * 2.0 + ((total_rows.saturating_sub(1)) as f64) * row_step + slot_d;

    let any_active = active_cap.is_some() || (use_legacy_fallback && spec.llm_state.is_calling());
    let used_distinct = if use_legacy_fallback {
        catalog.len()
    } else {
        catalog
            .iter()
            .filter(|def| {
                factory_history
                    .iter()
                    .any(|c| c.capability_name == def.name)
            })
            .count()
    };

    // Subtle tether connecting the building's green LLM box down to its Tool Board deck
    out.push(RenderPrimitive::Connector {
        id: format!("conn_llm_to_fdeck_{factory_key}"),
        from: spec.llm_anchor,
        to: IsoCoord::new(
            spec.deck_origin.x + deck_w * 0.5,
            spec.deck_origin.y + 0.15,
            0.52,
        ),
        color: if any_active {
            "#ea580c".into()
        } else {
            spec.accent.into()
        },
        dashed: !any_active,
        animated: any_active,
    });

    // Base dark slate Tool Board deck (identical visual language to `ptool_deck_*`)
    out.push(RenderPrimitive::Box {
        id: format!("ftool_deck_{factory_key}"),
        node_id: spec.node_id.into(),
        x: spec.deck_origin.x,
        y: spec.deck_origin.y,
        z: 0.0,
        w: deck_w,
        d: deck_d,
        h: 0.48,
        palette: if any_active {
            IsoPalette::Orange
        } else {
            IsoPalette::Dark
        },
        opacity: 0.90,
        dashed: false,
        struck: false,
        face_label: None,
        anim: AnimHint::Static,
        inspect: Some(InspectInfo {
            title: format!("Tool & Capability Board — {}", spec.factory.display_name()),
            badge: format!("{tool_count} TOOLS · {hook_count} HOOKS · {contract_count} CTX"),
            accent: if any_active {
                "#ea580c".into()
            } else {
                spec.accent.into()
            },
            subtitle: Some(format!(
                "Zero-drift #[derive(AnvilToolCatalog)] on anvil_tools::{}",
                spec.factory.catalog_enum_name()
            )),
            body: Some(if tool_count == 0 {
                "Single-turn mini harness factory: 0 LLM-chosen tools registered (zero extra tool turns). Every real hook and prompt contract lights up live via MiniFactoryCapabilityHook; adding a `kind = Tool` variant automatically renders and wires it here."
                    .into()
            } else {
                "Live macro-driven capability board: every registered tool, harness::Hook, and prompt contract is tracked 1-to-1 with runtime code."
                    .into()
            }),
            fields: vec![
                ("LLM Tools".into(), tool_count.to_string()),
                ("Harness Hooks".into(), hook_count.to_string()),
                ("Prompt Contracts".into(), contract_count.to_string()),
                (
                    "Activated Slots".into(),
                    format!("{used_distinct}/{}", catalog.len()),
                ),
                (
                    "Observed Invocations".into(),
                    factory_history.len().to_string(),
                ),
                (
                    "Active Capability".into(),
                    active_cap
                        .map(|c| c.capability_name.clone())
                        .unwrap_or_else(|| {
                            if use_legacy_fallback && spec.llm_state.is_calling() {
                                "calling…".into()
                            } else {
                                "idle".into()
                            }
                        }),
                ),
            ],
        }),
    });

    for def in catalog {
        let tx = spec.deck_origin.x + pad_x + (def.col as f64) * col_step;
        let ty = spec.deck_origin.y + pad_y + (def.row as f64) * row_step;
        let group_pal = palette_for_tool_group(def.group);

        let matching: Vec<&FactoryCapabilityCallViz> = factory_history
            .iter()
            .copied()
            .filter(|c| c.capability_name == def.name)
            .collect();
        let explicit_count = matching.len();
        let latest_for_cap = matching.last().copied();

        let (call_count, is_calling, is_failed, is_just_completed) = if !use_legacy_fallback {
            let calling = latest_for_cap.is_some_and(|c| c.status == "calling");
            let failed = latest_for_cap.is_some_and(|c| c.status == "failed");
            let just_done = !calling && !failed && latest_completed_name == Some(def.name);
            (explicit_count, calling, failed, just_done)
        } else {
            let calling = spec.llm_state.is_calling() && def.kind == CapabilityKind::Hook;
            let failed = spec.llm_state.status == "failed" && def.kind == CapabilityKind::Hook;
            let just_done = !calling
                && !failed
                && spec.llm_state.status == "completed"
                && def.kind == CapabilityKind::Hook;
            let count = spec.llm_state.total_calls.max(usize::from(calling || failed));
            (count, calling, failed, just_done)
        };

        let (t_pal, t_h, t_opacity, t_dashed, t_anim, t_badge, t_accent) = if is_calling {
            (
                IsoPalette::Orange,
                1.42,
                1.0,
                false,
                AnimHint::PulseActive,
                if def.kind == CapabilityKind::Tool {
                    "AI CALLING…".to_string()
                } else {
                    "HOOK RUNNING…".to_string()
                },
                "#ea580c",
            )
        } else if is_failed {
            (
                IsoPalette::Red,
                0.92,
                1.0,
                false,
                AnimHint::Static,
                format!("FAILED (×{call_count})"),
                "#dc2626",
            )
        } else if is_just_completed {
            (
                IsoPalette::Green,
                0.96,
                1.0,
                false,
                AnimHint::DropIn,
                format!("LAST RAN ✓ (×{call_count})"),
                "#15803d",
            )
        } else if call_count > 0 {
            (
                group_pal,
                0.74,
                0.93,
                false,
                AnimHint::Static,
                format!("RAN ×{call_count} ✓"),
                group_pal.colors().stroke,
            )
        } else {
            (
                IsoPalette::Grey,
                0.42,
                0.62,
                true,
                AnimHint::Static,
                "READY".to_string(),
                "#64748b",
            )
        };

        let mut fields = vec![
            ("Kind".into(), def.kind.display_name().into()),
            ("Category".into(), def.group.display_name().into()),
            ("Times Ran".into(), call_count.to_string()),
        ];
        if let Some(last) = latest_for_cap {
            fields.push(("Latest Status".into(), last.status.clone()));
            if !last.arguments_summary.trim().is_empty() {
                fields.push(("Input / Context".into(), last.arguments_summary.clone()));
            }
            if let Some(ref res) = last.result_summary
                && !res.trim().is_empty()
            {
                fields.push(("Latest Result".into(), res.clone()));
            }
        } else if use_legacy_fallback {
            fields.push((
                "Telemetry Source".into(),
                "Synced from building LLM call state".into(),
            ));
        }

        out.push(RenderPrimitive::Box {
            id: format!("ftool_{factory_key}_{}", def.name),
            node_id: spec.node_id.into(),
            x: tx,
            y: ty,
            z: 0.52,
            w: slot_w,
            d: slot_d,
            h: t_h,
            palette: t_pal,
            opacity: t_opacity,
            dashed: t_dashed,
            struck: is_failed,
            face_label: Some(def.label.into()),
            anim: t_anim,
            inspect: Some(InspectInfo {
                title: format!("{}: {}", def.kind.short_tag(), def.name),
                badge: t_badge,
                accent: t_accent.into(),
                subtitle: Some(format!(
                    "{} · {} (anvil_tools::{})",
                    spec.factory.display_name(),
                    def.group.display_name(),
                    spec.factory.catalog_enum_name()
                )),
                body: Some(def.description.into()),
                fields,
            }),
        });

        if is_calling {
            out.push(RenderPrimitive::Connector {
                id: format!("conn_llm_to_ftool_{factory_key}_{}", def.name),
                from: spec.llm_anchor,
                to: IsoCoord::new(tx + slot_w * 0.5, ty + slot_d * 0.5, 0.52 + t_h),
                color: "#ea580c".into(),
                dashed: false,
                animated: true,
            });
        }
    }

    // Explicit dashed `0 tools` slot so it is unmistakably clear when a mini factory has zero
    // LLM-chosen tools (zero visual/code drift, ready to expand as soon as any tool is added).
    if show_zero_tools_slot {
        let tx = spec.deck_origin.x + pad_x + ((max_catalog_col + 1) as f64) * col_step;
        let ty = spec.deck_origin.y + pad_y;
        out.push(RenderPrimitive::Box {
            id: format!("ftool_{factory_key}__no_tools"),
            node_id: spec.node_id.into(),
            x: tx,
            y: ty,
            z: 0.52,
            w: slot_w,
            d: slot_d,
            h: 0.36,
            palette: IsoPalette::Grey,
            opacity: 0.52,
            dashed: true,
            struck: false,
            face_label: Some("0 tools".into()),
            anim: AnimHint::Static,
            inspect: Some(InspectInfo {
                title: format!("AI Tools: 0 Registered — {}", spec.factory.display_name()),
                badge: "0 LLM TOOLS".into(),
                accent: "#64748b".into(),
                subtitle: Some(
                    "Single-turn harness — zero extra tool-calling LLM turns".into(),
                ),
                body: Some(format!(
                    "This mini harness factory intentionally registers 0 LLM-chosen tools right now. Add a `#[tool(..., kind = Tool)]` variant to `anvil_tools::{}` and register it on `Harness::builder` — `MiniFactoryCapabilityHook` will automatically render its cube here and light it up live.",
                    spec.factory.catalog_enum_name()
                )),
                fields: vec![
                    ("Catalog Enum".into(), spec.factory.catalog_enum_name().into()),
                    ("Hook Observer".into(), "MiniFactoryCapabilityHook (ready)".into()),
                ],
            }),
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn push_hollow_crate_back(
    out: &mut Vec<RenderPrimitive>,
    node_id: &str,
    prefix: &str,
    origin: IsoCoord,
    w: f64,
    d: f64,
    h: f64,
    palette: IsoPalette,
) {
    let wall = 0.55;
    out.push(RenderPrimitive::Box {
        id: format!("{prefix}_base"),
        node_id: node_id.into(),
        x: origin.x,
        y: origin.y,
        z: origin.z,
        w,
        d,
        h: 0.42,
        palette,
        opacity: 0.92,
        dashed: false,
        struck: false,
        face_label: None,
        anim: AnimHint::Static,
        inspect: None,
    });
    out.push(RenderPrimitive::Box {
        id: format!("{prefix}_back_l"),
        node_id: node_id.into(),
        x: origin.x,
        y: origin.y,
        z: origin.z + 0.42,
        w: wall,
        d,
        h,
        palette,
        opacity: 0.96,
        dashed: false,
        struck: false,
        face_label: None,
        anim: AnimHint::Static,
        inspect: None,
    });
    out.push(RenderPrimitive::Box {
        id: format!("{prefix}_back_r"),
        node_id: node_id.into(),
        x: origin.x,
        y: origin.y,
        z: origin.z + 0.42,
        w,
        d: wall,
        h,
        palette,
        opacity: 0.96,
        dashed: false,
        struck: false,
        face_label: None,
        anim: AnimHint::Static,
        inspect: None,
    });
}

#[allow(clippy::too_many_arguments)]
fn push_hollow_crate_front(
    out: &mut Vec<RenderPrimitive>,
    node_id: &str,
    prefix: &str,
    origin: IsoCoord,
    w: f64,
    d: f64,
    h: f64,
    palette: IsoPalette,
) {
    let wall = 0.55;
    let fh = h * 0.62;
    out.push(RenderPrimitive::Box {
        id: format!("{prefix}_front_l"),
        node_id: node_id.into(),
        x: origin.x,
        y: origin.y + d - wall,
        z: origin.z + 0.42,
        w,
        d: wall,
        h: fh,
        palette,
        opacity: 0.84,
        dashed: false,
        struck: false,
        face_label: None,
        anim: AnimHint::Static,
        inspect: None,
    });
    out.push(RenderPrimitive::Box {
        id: format!("{prefix}_front_r"),
        node_id: node_id.into(),
        x: origin.x + w - wall,
        y: origin.y,
        z: origin.z + 0.42,
        w: wall,
        d,
        h: fh,
        palette,
        opacity: 0.84,
        dashed: false,
        struck: false,
        face_label: None,
        anim: AnimHint::Static,
        inspect: None,
    });
}

/// Reusable specification for a standing 3D isometric roadside advert billboard / banner sign
/// mountable on any platform (`agent_hall`, `scheduler`, `global`, `project:*`, etc.).
struct RoadsideBannerSpec {
    id: String,
    node_id: String,
    origin: IsoCoord,
    w: f64,
    d: f64,
    h: f64,
    post_h: f64,
    facing: IsoDir,
    headline: String,
    subtitle: Option<String>,
    accent: String,
    palette: IsoPalette,
    lamps: bool,
    anim: AnimHint,
    inspect: Option<InspectInfo>,
}

/// Emit one canonical [`RenderPrimitive::RoadsideBanner`] component onto any platform floor.
fn emit_roadside_banner(out: &mut Vec<RenderPrimitive>, spec: RoadsideBannerSpec) {
    out.push(RenderPrimitive::RoadsideBanner {
        id: spec.id,
        node_id: spec.node_id,
        x: spec.origin.x,
        y: spec.origin.y,
        z: spec.origin.z,
        w: spec.w,
        d: spec.d,
        h: spec.h,
        post_h: spec.post_h,
        facing: spec.facing,
        headline: spec.headline,
        subtitle: spec.subtitle,
        accent: spec.accent,
        palette: spec.palette,
        lamps: spec.lamps,
        anim: spec.anim,
        inspect: spec.inspect,
    });
}
