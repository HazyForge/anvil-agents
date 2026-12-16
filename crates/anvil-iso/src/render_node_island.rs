//! Equivalent Per-Node Platform Islands (`fs:<project_id>@<worker_key>`) and canonical
//! 3-tier sculpted Builder Bay rendering.
//!
//! Projects always live on the Leader; each cluster node (`ubuntu-wsl`, `archlinux`, `macos`, ...)
//! holding a checkout/replica or active worker for a project renders as its own equivalent,
//! independently draggable 3D Node Platform Island containing:
//! 1. Machine-colored platform deck + crisp node identity header (`UBUNTU-WSL` vs `ARCHLINUX`)
//! 2. Mounted Builder Bay(s) running on that node (or a standby worker deck when ready for dispatch)
//! 3. That node's own 3D Worktrees Board + Staged Filesystem Tree + same-island `FileEditBeam`s

use std::collections::{BTreeMap, BTreeSet, HashMap};

use anvil_tools::CompositionRole;

use crate::floor_layout::{
    FS_TREE_ROW_PITCH, MAX_VISIBLE_WORKTREES, MULTI_BUILDER_BAY_GAP, MULTI_BUILDER_BAY_W,
    NODE_ISLAND_HEADER_H, NODE_ISLAND_PAD_X, NODE_ISLAND_STANDBY_WORKER_D, NODE_ISLAND_WORKER_GAP,
    WT_BOARD_GAP, fs_tree_plinth_dimensions_for, node_island_dimensions,
    node_worker_strip_dimensions, worktree_board_dimensions_for,
};
use crate::grid::IsoCoord;
use crate::render_ir::{
    AnimHint, BuildingModelTarget, DraggableNodeInfo, InspectInfo, IsoBounds, RenderPrimitive,
};
use crate::render_scene::{
    MountedBayCoords, fs_file_palette, harness_accent_hex, harness_bay_palette,
    node_platform_theme, resolve_display_worker_label, resolve_node_platform_meta,
    sanitize_id_part, short_scope_label, shorten_wt_label,
};
use crate::scene::{
    BuilderSlotViz, IsoSceneEngine, ProjectNodeWorkspaceViz, ProjectVizState, ancestor_dirs,
    default_model_for_harness, effective_node_staged_worktree_index, effective_node_worktrees,
    effective_worktrees, keep_worktree_in_view,
};
use crate::sop::IsoPalette;

impl IsoSceneEngine {
    /// Emit one canonical 3-tier sculpted Builder Bay (machined chassis deck, illuminated status
    /// bezel, 3-tier Harness Reactor Tower, floating claimed work ticket, role/scope pod,
    /// composed skills cartridge, git workspace dock, and clickable ModelTag) onto either a
    /// Per-Node Platform Island (`fs:<proj>@<node>`) or an unbound project standby dock.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn emit_sculpted_builder_bay(
        &self,
        proj: &ProjectVizState,
        slot: &BuilderSlotViz,
        is_primary_slot: bool,
        multi_bay: bool,
        host_node_id: &str,
        bay_x: f64,
        bay_y: f64,
        bay_w: f64,
        builder_bound: bool,
        host_offline: bool,
        node_ws: Option<&ProjectNodeWorkspaceViz>,
        base_z_override: Option<f64>,
        primitives: &mut Vec<RenderPrimitive>,
        building_models: &mut Vec<BuildingModelTarget>,
    ) -> MountedBayCoords {
        let base_z = base_z_override.unwrap_or(0.0);
        let slot_offline = host_offline || slot.status == "host_offline";
        let slot_err = !slot_offline && slot.status == "error";
        let slot_waiting = !slot_offline && slot.status == "waiting";
        let slot_busy = !slot_offline && slot.status == "busy";
        let slot_settled = !slot_busy && !slot_waiting && slot.lease_state.as_deref() == Some("settled");
        let sig_pal = harness_bay_palette(&slot.harness);
        let sig_accent = harness_accent_hex(&slot.harness);
        let slot_worker_display =
            resolve_display_worker_label(&slot.worker_id, self.daemon_topology.as_ref());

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
        } else if slot_waiting {
            if let Some(att) = slot.backoff_attempt {
                if let Some(max) = slot.backoff_max_attempts {
                    format!("WAIT · RETRY {att}/{max}")
                } else {
                    format!("WAIT · RETRY #{att}")
                }
            } else {
                "WAIT · BACKOFF".to_string()
            }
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
        let ws_path_display = slot
            .worktree_path
            .as_deref()
            .or_else(|| node_ws.and_then(|nw| nw.workspace_path.as_deref()))
            .or(proj.workspace_path.as_deref());

        let is_master_slot = slot.harness.eq_ignore_ascii_case("master");
        let parsed_pair_endpoints = if is_master_slot {
            if let Some(ref ps) = slot.paired_state {
                Some((
                    ps.master_harness.clone(),
                    ps.master_model.clone(),
                    ps.subordinate_harness.clone(),
                    ps.subordinate_model.clone(),
                    if ps.master_access.is_empty() {
                        "hands_off_supervisor".to_string()
                    } else {
                        ps.master_access.clone()
                    },
                ))
            } else {
                let spec_str = if slot.model.contains("->") {
                    slot.model.as_str()
                } else {
                    "agy:gemini-4-neon-high -> codex:gpt-6.3-astra"
                };
                let (pair_part, access_tag) = spec_str
                    .rsplit_once('|')
                    .map(|(l, r)| (l.trim(), r.trim()))
                    .unwrap_or((spec_str.trim(), "supervisor"));
                let (lhs, rhs) = pair_part
                    .split_once("->")
                    .unwrap_or(("agy:gemini-4-neon-high", "codex:gpt-6.3-astra"));
                let (mh, mm) = lhs
                    .trim()
                    .split_once(':')
                    .map(|(h, m)| (h.trim().to_string(), m.trim().to_string()))
                    .unwrap_or_else(|| ("agy".to_string(), lhs.trim().to_string()));
                let (sh, sm) = rhs
                    .trim()
                    .split_once(':')
                    .map(|(h, m)| (h.trim().to_string(), m.trim().to_string()))
                    .unwrap_or_else(|| ("codex".to_string(), rhs.trim().to_string()));
                let access_str = match access_tag.to_ascii_lowercase().as_str() {
                    "rw" | "turn_locked_rw" => "turn_locked_rw",
                    "ro" | "read_only" => "read_only",
                    _ => "hands_off_supervisor",
                };
                Some((mh, mm, sh, sm, access_str.to_string()))
            }
        } else {
            None
        };

        let bay_pad_id = if is_primary_slot {
            format!("pbuilder_pad_{}", proj.id)
        } else {
            format!("pbuilder_bay_{}_{}_pad", proj.id, slot.harness)
        };
        let mut bay_fields = vec![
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
            ("Node Platform".into(), slot_worker_display.clone()),
            (
                "Workspace".into(),
                ws_path_display
                    .map(ToString::to_string)
                    .unwrap_or_else(|| "(unbound)".into()),
            ),
            (
                "Active Tool".into(),
                slot.active_tool
                    .clone()
                    .unwrap_or_else(|| "none".into()),
            ),
            (
                "Provider Backoff".into(),
                if slot_waiting {
                    let reason = slot
                        .backoff_reason
                        .as_deref()
                        .unwrap_or("provider retry wait");
                    let att = match (slot.backoff_attempt, slot.backoff_max_attempts) {
                        (Some(a), Some(m)) => format!(" · attempt {a}/{m}"),
                        (Some(a), None) => format!(" · attempt {a}"),
                        _ => String::new(),
                    };
                    let retry = slot
                        .backoff_next_retry_at
                        .as_deref()
                        .map(|r| format!(" · next retry {r}"))
                        .unwrap_or_else(|| " · next retry unknown".to_string());
                    format!("{reason}{att}{retry}")
                } else {
                    "none".into()
                },
            ),
            (
                "Claimed Items".into(),
                if slot.claimed_work_ids.is_empty() {
                    "(none)".into()
                } else {
                    slot.claimed_work_ids.join(", ")
                },
            ),
            (
                "Debug Building".into(),
                format!("builder:{}:{}", proj.id, slot.harness),
            ),
        ];
        if let Some((ref mh, ref mm, ref sh, ref sm, ref m_access)) = parsed_pair_endpoints {
            let ps = slot.paired_state.as_ref();
            bay_fields.insert(
                2,
                (
                    "Master Harness".into(),
                    format!(
                        "{mh} · {mm} ({}, mode={m_access})",
                        ps.map(|p| p.master_status.as_str()).unwrap_or(&slot.status)
                    ),
                ),
            );
            bay_fields.insert(
                3,
                (
                    "Subordinate Harness".into(),
                    format!(
                        "{sh} · {sm} ({})",
                        ps.map(|p| p.subordinate_status.as_str()).unwrap_or("idle")
                    ),
                ),
            );
            if let Some(p) = ps {
                bay_fields.insert(
                    4,
                    (
                        "Driver Handoffs".into(),
                        format!(
                            "{}{}",
                            p.handoff_count,
                            p.last_handoff_summary
                                .as_deref()
                                .map(|s| format!(" · {}", shorten_wt_label(s, 48)))
                                .unwrap_or_default()
                        ),
                    ),
                );
                if !p.active_playbooks.is_empty() {
                    bay_fields.insert(
                        5,
                        ("Driving Playbooks".into(), p.active_playbooks.join(", ")),
                    );
                }
            }
        }
        let bay_inspect = InspectInfo {
            title: if let Some((ref mh, _, ref sh, _, _)) = parsed_pair_endpoints {
                format!(
                    "Master Pair Bay · {} → {} — {}",
                    mh.to_ascii_uppercase(),
                    sh.to_ascii_uppercase(),
                    proj.id
                )
            } else {
                format!(
                    "Builder Bay · {}{}{} — {}",
                    slot.harness.to_ascii_uppercase(),
                    if slot_is_ro { " [RO]" } else { "" },
                    role_label
                        .as_deref()
                        .map(|r| format!(" [{r}]"))
                        .unwrap_or_default(),
                    proj.id
                )
            },
            badge: bay_badge,
            accent: if slot_err || slot_offline {
                "#dc2626".into()
            } else if slot_waiting {
                "#d97706".into()
            } else if slot_busy {
                "#ea580c".into()
            } else {
                sig_accent.into()
            },
            subtitle: Some(if let Some((ref mh, ref mm, ref sh, ref sm, _)) = parsed_pair_endpoints {
                format!(
                    "master {mh}:{} → sub {sh}:{} @ {slot_worker_display}",
                    mm.rsplit('/').next().unwrap_or(mm),
                    sm.rsplit('/').next().unwrap_or(sm)
                )
            } else {
                format!("{} · {} @ {}", slot.harness, slot.model, slot_worker_display)
            }),
            body: Some(if !slot.rolling_summary.trim().is_empty() {
                slot.rolling_summary.clone()
            } else if is_master_slot && builder_bound {
                "Native Master-over-Subordinate harness bay: Master plans, verifies diffs/tests, and drives the managed Subordinate via anvil-drive with auto-matched Model Driving Playbooks.".into()
            } else if builder_bound {
                "Isolated managed coding harness bay mounted directly on its execution node platform; every emitted JSONL record is captured verbatim.".into()
            } else {
                "Waiting for git_repo property to be bound before launching coding builder.".into()
            }),
            fields: bay_fields,
        };
        let bay_d = if builder_bound { 4.95 } else { 2.05 };
        primitives.push(RenderPrimitive::Box {
            id: bay_pad_id.clone(),
            node_id: host_node_id.to_string(),
            x: bay_x,
            y: bay_y,
            z: base_z,
            w: bay_w,
            d: bay_d,
            h: 0.48,
            palette: deck_pal,
            opacity: if builder_bound || slot_busy { 0.96 } else { 0.72 },
            dashed: !builder_bound && !slot_busy,
            struck: false,
            face_label: if !builder_bound {
                Some(format!("{} (unbound)", slot.harness))
            } else {
                None
            },
            anim: AnimHint::Static,
            inspect: Some(bay_inspect.clone()),
        });

        let short_model_owned = if let Some((ref mh, ref mm, ref sh, ref sm, _)) = parsed_pair_endpoints {
            let short_m = mm
                .rsplit('/')
                .next()
                .unwrap_or(mm)
                .strip_prefix("gemini-4-")
                .unwrap_or_else(|| mm.rsplit('/').next().unwrap_or(mm));
            let short_s = sm
                .rsplit('/')
                .next()
                .unwrap_or(sm)
                .strip_prefix("claude-")
                .unwrap_or_else(|| sm.rsplit('/').next().unwrap_or(sm));
            format!("{mh}:{short_m} → {sh}:{short_s}")
        } else {
            slot.model
                .rsplit('/')
                .next()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&slot.model)
                .to_string()
        };
        let short_model = short_model_owned.as_str();
        let builder_tag_status = if slot_offline || slot_err {
            "failed"
        } else if slot_waiting {
            "waiting"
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
        } else if slot_waiting {
            let att = match (slot.backoff_attempt, slot.backoff_max_attempts) {
                (Some(a), Some(m)) => format!(" ({a}/{m})"),
                (Some(a), None) => format!(" (#{a})"),
                _ => String::new(),
            };
            Some(format!("{role_prefix}WAIT backoff{att} @ {slot_worker_display}"))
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
        let builder_tag_id = if is_primary_slot {
            format!("pbuilder_model_tag_{}", proj.id)
        } else {
            format!("pbuilder_model_tag_{}_{}", proj.id, slot.harness)
        };

        // Compact unbound standby dock stops after chassis + ModelTag so unbound projects stay sleek!
        if !builder_bound {
            let tag_anchor = IsoCoord::new(bay_x + bay_w * 0.5, bay_y + 1.0, base_z + 1.45);
            primitives.push(RenderPrimitive::ModelTag {
                id: builder_tag_id.clone(),
                node_id: host_node_id.to_string(),
                at: tag_anchor,
                model_label: format!("{} · {}", slot.harness, short_model),
                status: builder_tag_status.to_string(),
                detail: builder_tag_detail,
                inspect: Some(bay_inspect),
            });
            let default_h_model = default_model_for_harness(&slot.harness);
            building_models.push(BuildingModelTarget {
                id: if is_primary_slot {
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
            return MountedBayCoords {
                node_id: host_node_id.to_string(),
                reactor_center: IsoCoord::new(bay_x + 2.25, bay_y + 1.0, base_z + 1.1),
                ws_center: IsoCoord::new(bay_x + bay_w - 2.0, bay_y + 1.0, base_z + 1.0),
                north_port: IsoCoord::new(bay_x + 2.4, bay_y, base_z + 0.72),
                south_port: IsoCoord::new(bay_x + bay_w - 2.2, bay_y, base_z + 0.72),
            };
        }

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
        } else {
            sig_pal
        };
        primitives.push(RenderPrimitive::Box {
            id: format!("pbuilder_bezel_{}_{}", proj.id, slot.harness),
            node_id: host_node_id.to_string(),
            x: bay_x + 0.2,
            y: bay_y + 4.45,
            z: base_z + 0.06,
            w: (bay_w - 0.4).max(2.0),
            d: 0.46,
            h: 0.62,
            palette: bezel_pal,
            opacity: 0.98,
            dashed: slot_offline || slot_is_ro,
            struck: false,
            face_label: None,
            anim: if slot_busy {
                AnimHint::PulseActive
            } else {
                AnimHint::Static
            },
            inspect: Some(bay_inspect.clone()),
        });

        // C. 3-Tier Sculpted Harness Reactor Tower (Pedestal Collar + Core Cube + Signature Crown)
        primitives.push(RenderPrimitive::Box {
            id: if is_primary_slot {
                format!("pbuilder_base_{}", proj.id)
            } else {
                format!("pbuilder_bay_{}_{}_base", proj.id, slot.harness)
            },
            node_id: host_node_id.to_string(),
            x: bay_x + 0.65,
            y: bay_y + 0.40,
            z: base_z + 0.50,
            w: 3.2,
            d: 3.0,
            h: 0.56,
            palette: IsoPalette::Grey,
            opacity: 0.96,
            dashed: false,
            struck: false,
            face_label: None,
            anim: AnimHint::Static,
            inspect: Some(bay_inspect.clone()),
        });
        let master_reactor_pal = parsed_pair_endpoints
            .as_ref()
            .map(|(mh, _, _, _, _)| harness_bay_palette(mh))
            .unwrap_or(sig_pal);
        let core_face = if slot_offline {
            "OFFLINE".to_string()
        } else if let Some((ref mh, _, _, _, _)) = parsed_pair_endpoints {
            slot.paired_state
                .as_ref()
                .and_then(|p| p.master_active_tool.as_deref())
                .map(|t| shorten_wt_label(t, 10))
                .unwrap_or_else(|| format!("M:{mh}"))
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
        } else {
            master_reactor_pal
        };
        primitives.push(RenderPrimitive::Box {
            id: if is_primary_slot {
                format!("pbuilder_cube_{}", proj.id)
            } else {
                format!("pbuilder_bay_{}_{}_core", proj.id, slot.harness)
            },
            node_id: host_node_id.to_string(),
            x: bay_x + 0.95,
            y: bay_y + 0.70,
            z: base_z + 1.08,
            w: 2.6,
            d: 2.4,
            h: 1.52,
            palette: core_pal,
            opacity: if slot_offline { 0.78 } else { 1.0 },
            dashed: slot_offline,
            struck: slot_err || slot_offline,
            face_label: Some(core_face),
            anim: if slot_busy {
                AnimHint::PulseActive
            } else {
                AnimHint::Static
            },
            inspect: Some(bay_inspect.clone()),
        });

        // Tier 3: Signature-Colored Harness Crown Cap
        primitives.push(RenderPrimitive::Box {
            id: format!("pbuilder_crest_{}_{}", proj.id, slot.harness),
            node_id: host_node_id.to_string(),
            x: bay_x + 1.3,
            y: bay_y + 1.05,
            z: base_z + 2.62,
            w: 1.9,
            d: 1.7,
            h: 0.44,
            palette: if slot_offline || slot_err {
                IsoPalette::Red
            } else {
                sig_pal
            },
            opacity: 0.98,
            dashed: false,
            struck: false,
            face_label: Some(slot.harness.clone()),
            anim: AnimHint::Static,
            inspect: Some(bay_inspect.clone()),
        });

        // Floating Claimed Work Ticket Cube directly atop the Bay Reactor when actively leased
        if !slot.claimed_work_ids.is_empty()
            && (slot_busy || slot.lease_state.as_deref() == Some("active"))
        {
            let ticket_label = if slot.claimed_work_ids.len() == 1 {
                slot.claimed_work_ids[0].clone()
            } else {
                format!(
                    "{}+{}",
                    slot.claimed_work_ids[0],
                    slot.claimed_work_ids.len() - 1
                )
            };
            primitives.push(RenderPrimitive::Box {
                id: format!("pbuilder_ticket_{}_{}", proj.id, slot.harness),
                node_id: host_node_id.to_string(),
                x: bay_x + 1.55,
                y: bay_y + 1.25,
                z: base_z + 3.16,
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
                inspect: Some(bay_inspect.clone()),
            });
        }

        // D1. Either Coupled Subordinate Reactor Tower (when `harness == "master"`, visually showing
        //     Master + Subordinate working together inside one native bay!) OR standard Role/Scope Module.
        let (scope_x, scope_y, scope_w, scope_d): (f64, f64, f64, f64) = if multi_bay {
            (bay_x + 4.35, bay_y + 0.40, (bay_w - 4.9).clamp(3.6, 5.1), 1.7)
        } else {
            (bay_x + 4.7, bay_y + 0.55, 4.1, 2.65)
        };
        if let Some((ref mh, _, ref sh, ref sm, _)) = parsed_pair_endpoints {
            let ps = slot.paired_state.as_ref();
            let sub_status = ps
                .map(|p| p.subordinate_status.as_str())
                .unwrap_or("idle");
            let sub_busy = !slot_offline && sub_status == "busy";
            let sub_waiting = !slot_offline && sub_status == "waiting";
            let sub_err = !slot_offline && sub_status == "error";
            let sub_pal = harness_bay_palette(sh);
            let sub_accent = harness_accent_hex(sh);
            let sub_core_pal = if sub_err || slot_offline {
                IsoPalette::Red
            } else if sub_waiting {
                IsoPalette::Yellow
            } else if sub_busy {
                IsoPalette::Orange
            } else {
                sub_pal
            };
            let sub_face = if slot_offline {
                "OFFLINE".to_string()
            } else {
                ps.and_then(|p| p.subordinate_active_tool.as_deref())
                    .map(|t| shorten_wt_label(t, 10))
                    .unwrap_or_else(|| format!("S:{sh}"))
            };
            let sub_inspect = InspectInfo {
                title: format!(
                    "Subordinate Reactor · {} (driven by {}) — {}",
                    sh.to_ascii_uppercase(),
                    mh.to_ascii_uppercase(),
                    proj.id
                ),
                badge: sub_status.to_ascii_uppercase(),
                accent: if sub_err {
                    "#dc2626".into()
                } else if sub_waiting {
                    "#d97706".into()
                } else if sub_busy {
                    "#ea580c".into()
                } else {
                    sub_accent.into()
                },
                subtitle: Some(format!("{sh} · {sm} (managed via anvil-drive)")),
                body: Some(
                    ps.and_then(|p| p.last_handoff_summary.clone())
                        .unwrap_or_else(|| {
                            "Managed subordinate coding harness driven natively by the Master harness inside this unified bay."
                                .into()
                        }),
                ),
                fields: vec![
                    ("Subordinate Harness".into(), sh.clone()),
                    ("Subordinate Model".into(), sm.clone()),
                    ("Subordinate Status".into(), sub_status.to_string()),
                    (
                        "Subordinate Tool".into(),
                        ps.and_then(|p| p.subordinate_active_tool.clone())
                            .unwrap_or_else(|| "none".into()),
                    ),
                    (
                        "Handoffs".into(),
                        ps.map(|p| p.handoff_count.to_string())
                            .unwrap_or_else(|| "0".into()),
                    ),
                    (
                        "Subordinate Tokens".into(),
                        ps.map(|p| format!("{} in / {} out", p.subordinate_input_tokens, p.subordinate_output_tokens))
                            .unwrap_or_else(|| "0 in / 0 out".into()),
                    ),
                    ("Owned Paths".into(), owned_summary.clone()),
                ],
            };

            // Subordinate pedestal base
            let sub_w = (scope_w - 0.9).max(2.4);
            let sub_d = (scope_d + 0.15).min(2.8);
            primitives.push(RenderPrimitive::Box {
                id: format!("pbuilder_sub_base_{}", proj.id),
                node_id: host_node_id.to_string(),
                x: scope_x + 0.35,
                y: bay_y + 0.48,
                z: base_z + 0.50,
                w: sub_w,
                d: sub_d,
                h: 0.48,
                palette: IsoPalette::Grey,
                opacity: 0.96,
                dashed: false,
                struck: false,
                face_label: None,
                anim: AnimHint::Static,
                inspect: Some(sub_inspect.clone()),
            });
            // Subordinate core cube
            primitives.push(RenderPrimitive::Box {
                id: format!("pbuilder_sub_core_{}", proj.id),
                node_id: host_node_id.to_string(),
                x: scope_x + 0.60,
                y: bay_y + 0.74,
                z: base_z + 1.00,
                w: (sub_w - 0.50).max(1.8),
                d: (sub_d - 0.52).max(1.4),
                h: 1.28,
                palette: sub_core_pal,
                opacity: if slot_offline { 0.78 } else { 1.0 },
                dashed: slot_offline,
                struck: sub_err || slot_offline,
                face_label: Some(sub_face),
                anim: if sub_busy {
                    AnimHint::PulseActive
                } else {
                    AnimHint::Static
                },
                inspect: Some(sub_inspect.clone()),
            });
            // Subordinate signature cap
            primitives.push(RenderPrimitive::Box {
                id: format!("pbuilder_sub_crest_{}", proj.id),
                node_id: host_node_id.to_string(),
                x: scope_x + 0.90,
                y: bay_y + 1.04,
                z: base_z + 2.30,
                w: (sub_w - 1.10).max(1.3),
                d: (sub_d - 1.12).max(1.0),
                h: 0.36,
                palette: if sub_err || slot_offline {
                    IsoPalette::Red
                } else {
                    sub_pal
                },
                opacity: 0.98,
                dashed: false,
                struck: false,
                face_label: Some(sh.clone()),
                anim: AnimHint::Static,
                inspect: Some(sub_inspect),
            });

            // Live Master -> Subordinate Driver Conduit linking the two reactors!
            let conduit_active = sub_busy || slot_busy;
            primitives.push(RenderPrimitive::Connector {
                id: format!("conn_master_to_sub_{}", proj.id),
                from: IsoCoord::new(bay_x + 3.55, bay_y + 1.90, base_z + 1.75),
                to: IsoCoord::new(scope_x + 0.60, bay_y + 1.85, base_z + 1.65),
                color: if sub_waiting {
                    "#d97706".into()
                } else if sub_busy {
                    "#ea580c".into()
                } else {
                    "#7c3aed".into()
                },
                dashed: !conduit_active,
                animated: conduit_active,
                from_node_id: Some(host_node_id.to_string()),
                to_node_id: Some(host_node_id.to_string()),
                focus_id: None,
                visibility: Some("always".into()),
            });
        } else {
            let role_face = role_label
                .clone()
                .unwrap_or_else(|| short_scope_label(slot));
            let has_explicit_scope = role_label.is_some() || !slot.owned_paths.is_empty();
            primitives.push(RenderPrimitive::Box {
                id: format!("pbuilder_scope_{}_{}", proj.id, slot.harness),
                node_id: host_node_id.to_string(),
                x: scope_x,
                y: scope_y,
                z: base_z + 0.50,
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
                    badge: role_label.clone().unwrap_or_else(|| "GENERAL".into()),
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

            // D1b. Composed Skills Cartridge stacked cleanly atop Scope Module
            if !slot.skills.is_empty() {
                let skill_z = base_z + if has_explicit_scope { 1.48 } else { 1.14 };
                primitives.push(RenderPrimitive::Box {
                    id: format!("pbuilder_skills_{}_{}", proj.id, slot.harness),
                    node_id: host_node_id.to_string(),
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
                        body: Some(
                            slot.skills
                                .iter()
                                .map(|s| format!("• {s}"))
                                .collect::<Vec<_>>()
                                .join("\n"),
                        ),
                        fields: vec![
                            ("Harness".into(), slot.harness.clone()),
                            ("Access".into(), slot.access.clone()),
                            ("Context Policy".into(), slot.context_policy.clone()),
                        ],
                    }),
                });
            }
        }

        // D2. Git Workspace / Worktree Dock Module
        let (ws_x, ws_y, ws_w, ws_d) = if multi_bay {
            (bay_x + 4.35, bay_y + 2.40, (bay_w - 4.9).clamp(3.6, 5.1), 1.65)
        } else {
            (bay_x + 9.4, bay_y + 0.55, 4.2, 2.65)
        };
        let ws_face = if let Some(ref wt_path) = slot.worktree_path {
            let leaf = wt_path
                .trim_end_matches(['/', '\\'])
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or("worktree");
            shorten_wt_label(leaf, 11)
        } else {
            "git ws".to_string()
        };
        let node_verified_git = node_ws.map(|nw| nw.verified_git).unwrap_or(proj.verified_git);
        let node_wts = node_ws
            .map(|nw| effective_node_worktrees(&proj.id, nw))
            .unwrap_or_else(|| effective_worktrees(proj));
        primitives.push(RenderPrimitive::Box {
            id: if is_primary_slot {
                format!("pbuilder_ws_{}", proj.id)
            } else {
                format!("pbuilder_ws_{}_{}", proj.id, slot.harness)
            },
            node_id: host_node_id.to_string(),
            x: ws_x,
            y: ws_y,
            z: base_z + 0.50,
            w: ws_w,
            d: ws_d,
            h: 0.88,
            palette: IsoPalette::Green,
            opacity: 0.94,
            dashed: false,
            struck: false,
            face_label: Some(ws_face),
            anim: AnimHint::Static,
            inspect: Some(InspectInfo {
                title: format!("Builder Git Workspace ({}) — {}", slot.harness, proj.id),
                badge: "BOUND".into(),
                accent: "#15803d".into(),
                subtitle: Some(
                    ws_path_display
                        .map(|p| format!("{slot_worker_display}:{p}"))
                        .unwrap_or_else(|| "Bound workspace".into()),
                ),
                body: Some(
                    "Inspected read-only by Stage 2 tools (`inspect_workspace_diff`, `consult_side_thread`) without disturbing the active builder."
                        .into(),
                ),
                fields: {
                    let mut ws_fields = vec![(
                        "Verified Git".into(),
                        if node_verified_git { "yes" } else { "no" }.into(),
                    )];
                    if !node_wts.is_empty() {
                        ws_fields.push(("Worktrees".into(), node_wts.len().to_string()));
                        if let Some(active_wt) = node_wts.iter().find(|w| w.is_active_workspace)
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
        let tag_anchor = if multi_bay {
            IsoCoord::new(bay_x + bay_w * 0.52, bay_y + 2.35, base_z + 3.65)
        } else {
            IsoCoord::new(bay_x + 10.0, bay_y + 2.2, base_z + 2.95)
        };
        primitives.push(RenderPrimitive::ModelTag {
            id: builder_tag_id.clone(),
            node_id: host_node_id.to_string(),
            at: tag_anchor,
            model_label: format!("{} · {}", slot.harness, short_model),
            status: builder_tag_status.to_string(),
            detail: builder_tag_detail,
            inspect: Some(bay_inspect),
        });
        let default_h_model = default_model_for_harness(&slot.harness);
        building_models.push(BuildingModelTarget {
            id: if is_primary_slot {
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

        MountedBayCoords {
            node_id: host_node_id.to_string(),
            reactor_center: IsoCoord::new(bay_x + 2.25, bay_y + 1.9, base_z + 2.75),
            ws_center: IsoCoord::new(ws_x + ws_w * 0.5, ws_y + ws_d * 0.5, base_z + 1.4),
            north_port: IsoCoord::new(bay_x, bay_y + 1.4, base_z + 0.95),
            south_port: IsoCoord::new(bay_x, bay_y + 3.2, base_z + 0.95),
        }
    }

    /// Emit one equivalent, draggable Per-Node Platform Island (`fs:<project_id>@<worker_key>`)
    /// hosting its machine identity header, mounted Builder Bay(s) (or standby worker pad),
    /// and (when `self.show_fs_tree`) that node's live 3D Worktrees Board + Filesystem Tree.
    ///
    /// Returns `(fs_node_id, island_anchor, total_width)` so callers can draw inter-island sync links.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn emit_project_node_island(
        &self,
        pidx: usize,
        proj: &ProjectVizState,
        node_ws: &ProjectNodeWorkspaceViz,
        island_idx: usize,
        island_count: usize,
        all_builder_slots: &[BuilderSlotViz],
        nodes: &mut Vec<DraggableNodeInfo>,
        primitives: &mut Vec<RenderPrimitive>,
        building_models: &mut Vec<BuildingModelTarget>,
        mounted_bay_coords: &mut HashMap<(String, String), MountedBayCoords>,
    ) -> (String, IsoCoord, f64) {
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

        let wkey = &node_ws.worker_id;
        let fs_node_id = Self::fs_island_node_id(&proj.id, wkey);
        let id_suffix = if island_count <= 1 {
            proj.id.clone()
        } else {
            format!("{}_{}", proj.id, sanitize_id_part(wkey))
        };
        let island_cell = self.node_fs_anchor_for(pidx, &proj.id, wkey, island_idx);
        let empty_folded = BTreeSet::new();
        let folded_set = self
            .fs_folded_by_project
            .get(&fs_node_id)
            .unwrap_or(&empty_folded);
        let root_folded = folded_set.contains("");

        let meta =
            resolve_node_platform_meta(wkey, node_ws.host_offline, self.daemon_topology.as_ref());
        let (plat_pal, plat_accent, plat_badge) = node_platform_theme(&meta);
        let node_slots = self.builder_slots_for_node(proj, wkey);
        let primary_wkey = self.canonical_worker_key(&proj.worker_id);
        let is_primary_node = wkey.eq_ignore_ascii_case(&primary_wkey);

        let (total_w, total_d, fs_origin_y) = node_island_dimensions(
            &proj.id,
            node_ws,
            node_slots.len(),
            folded_set,
            self.show_fs_tree,
        );
        let inner_w = (total_w - 2.0 * NODE_ISLAND_PAD_X).max(12.0);
        let (worker_w, _) = node_worker_strip_dimensions(node_slots.len());

        let worktrees = effective_node_worktrees(&proj.id, node_ws);
        let has_wt_board = self.show_fs_tree && !worktrees.is_empty();
        let staged_idx = effective_node_staged_worktree_index(node_ws, &worktrees);
        let staged_wt = worktrees.get(staged_idx);
        let staged_path = staged_wt
            .map(|w| w.path.clone())
            .or_else(|| node_ws.workspace_path.clone());
        let staged_is_active = staged_wt.is_none_or(|w| w.is_active_workspace);
        let staged_branch_label = staged_wt.map(|w| {
            w.branch
                .clone()
                .or_else(|| w.head_commit.as_ref().map(|h| format!("@{h}")))
                .unwrap_or_else(|| w.name.clone())
        });

        let total_files = node_ws.fs_entries.iter().filter(|e| !e.is_dir).count();
        let total_changed_files = node_ws
            .fs_entries
            .iter()
            .filter(|e| {
                !e.is_dir
                    && (e.status != "clean"
                        || (staged_is_active && node_ws.fs_file_edit_seq.contains_key(&e.path)))
            })
            .count();

        nodes.push(DraggableNodeInfo {
            node_id: fs_node_id.clone(),
            label: format!("{} · {}", meta.display_label.to_ascii_uppercase(), proj.id),
            anchor: island_cell,
            width: total_w,
            depth: total_d,
            bounds: IsoBounds::from_box(
                island_cell.x,
                island_cell.y,
                island_cell.z,
                total_w,
                total_d,
                4.6,
            ),
            accent: plat_accent.into(),
        });

        // -----------------------------------------------------------------
        // 1. EQUIVALENT NODE PLATFORM OUTER DECK & MACHINE IDENTITY HEADER
        // -----------------------------------------------------------------
        let role_pill = if !meta.online {
            "OFFLINE"
        } else if island_count <= 1 {
            "ACTIVE NODE"
        } else if is_primary_node {
            "PRIMARY"
        } else {
            "REPLICA"
        };
        let path_display = node_ws
            .workspace_path
            .as_deref()
            .unwrap_or("(workspace path pending)");
        let harnesses_summary = if meta.harnesses.is_empty() {
            "(default)".to_string()
        } else {
            meta.harnesses.join(", ")
        };

        let mut plat_fields = vec![
            ("Machine".into(), meta.display_label.clone()),
            ("Node ID".into(), wkey.clone()),
            ("Environment".into(), plat_badge.clone()),
            (
                "Status".into(),
                if meta.online {
                    "ONLINE".into()
                } else {
                    "HOST OFFLINE".into()
                },
            ),
            ("Workspace Path".into(), path_display.to_string()),
            (
                "Mounted Workers".into(),
                if node_slots.is_empty() {
                    "Standby (0 active)".into()
                } else {
                    node_slots
                        .iter()
                        .map(|s| format!("{} ({})", s.harness, s.status))
                        .collect::<Vec<_>>()
                        .join(" · ")
                },
            ),
            ("Available Harnesses".into(), harnesses_summary.clone()),
            ("Files".into(), format!("{total_files} ({total_changed_files} Δ)")),
        ];
        if meta.cpu_pct.is_some() || meta.mem_pct.is_some() || meta.disk_pct.is_some() {
            let cap_parts: Vec<String> = [
                meta.cpu_pct.map(|c| format!("CPU {c}%")),
                meta.mem_pct.map(|m| format!("RAM {m}%")),
                meta.disk_pct.map(|d| format!("Disk {d}%")),
            ]
            .into_iter()
            .flatten()
            .collect();
            plat_fields.push(("Operational Capacity".into(), cap_parts.join(" · ")));
        }
        plat_fields.push((
            "Machine Load".into(),
            if meta.active_builders_known {
                format!("{} active · {} waiting", meta.active_builders, meta.waiting_agents)
            } else {
                format!("telemetry unavailable · {} waiting", meta.waiting_agents)
            },
        ));
        if let Some(ref avail) = meta.availability_label {
            plat_fields.push(("Availability".into(), avail.clone()));
        }
        if let Some(ref qs) = meta.quota_summary
            && !qs.trim().is_empty()
        {
            plat_fields.push(("Provider Quotas".into(), qs.clone()));
        }
        if let Some(last_place) = self.placement_decisions.iter().rev().find(|d| {
            d.project_id.as_deref() == Some(proj.id.as_str())
                || d.chosen_node_id
                    .as_deref()
                    .is_some_and(|cid| cid.eq_ignore_ascii_case(&wkey))
                || d.chosen_node_label
                    .as_deref()
                    .is_some_and(|cl| cl.eq_ignore_ascii_case(&meta.display_label))
        }) && !last_place.reasons.is_empty()
        {
            plat_fields.push((
                "Placement Rationale".into(),
                last_place.reasons.join("; "),
            ));
        }

        let node_plat_inspect = InspectInfo {
            title: format!(
                "Node Platform · {} — {}",
                meta.display_label.to_ascii_uppercase(),
                proj.name
            ),
            badge: format!("{role_pill} · {plat_badge}"),
            accent: plat_accent.into(),
            subtitle: Some(path_display.to_string()),
            body: Some(
                "Equivalent per-node execution platform hosting this machine's mounted coding worker(s), git worktrees, live capacity telemetry, and filesystem checkout."
                    .into(),
            ),
            fields: plat_fields,
        };

        primitives.push(RenderPrimitive::Box {
            id: format!("node_plat_base_{id_suffix}"),
            node_id: fs_node_id.clone(),
            x: island_cell.x,
            y: island_cell.y,
            z: 0.0,
            w: total_w,
            d: total_d,
            h: 0.34,
            palette: plat_pal,
            opacity: if meta.online { 0.86 } else { 0.62 },
            dashed: !meta.online,
            struck: false,
            face_label: None,
            anim: AnimHint::Static,
            inspect: Some(node_plat_inspect.clone()),
        });

        primitives.push(RenderPrimitive::Box {
            id: format!("node_plat_header_{id_suffix}"),
            node_id: fs_node_id.clone(),
            x: island_cell.x + 0.35,
            y: island_cell.y + 0.32,
            z: 0.34,
            w: total_w - 0.70,
            d: NODE_ISLAND_HEADER_H - 0.50,
            h: 0.44,
            palette: if meta.online {
                IsoPalette::Dark
            } else {
                IsoPalette::Red
            },
            opacity: 0.98,
            dashed: false,
            struck: false,
            face_label: Some(format!(
                "{} · {}",
                meta.display_label.to_ascii_uppercase(),
                plat_badge
            )),
            anim: AnimHint::Static,
            inspect: Some(node_plat_inspect.clone()),
        });

        // ANV-22: Surface operational capacity (CPU/RAM/Disk + active/waiting + pressure) directly
        // on every Per-Node Platform Island!
        if meta.online && (meta.cpu_pct.is_some() || meta.mem_pct.is_some() || meta.disk_pct.is_some() || meta.active_builders > 0 || meta.waiting_agents > 0) {
            let (cap_bg, cap_fg) = match meta.pressure_level.as_deref() {
                Some("critical") => ("#fee2e2", "#991b1b"),
                Some("high") => ("#ffedd5", "#9a3412"),
                Some("elevated") => ("#fef3c7", "#92400e"),
                _ => ("#dcfce7", "#166534"),
            };
            let mut parts = Vec::new();
            if let Some(c) = meta.cpu_pct {
                parts.push(format!("CPU {c}%"));
            }
            if let Some(m) = meta.mem_pct {
                parts.push(format!("RAM {m}%"));
            }
            if let Some(d) = meta.disk_pct {
                parts.push(format!("DSK {d}%"));
            }
            if meta.active_builders_known {
                parts.push(format!("{}a/{}w", meta.active_builders, meta.waiting_agents));
            }
            primitives.push(RenderPrimitive::IsoBadge {
                id: format!("node_plat_cap_badge_{id_suffix}"),
                node_id: fs_node_id.clone(),
                at: IsoCoord::new(
                    island_cell.x + (total_w * 0.34).clamp(4.8, (total_w - 6.8).max(4.8)),
                    island_cell.y + 1.05,
                    1.32,
                ),
                text: parts.join(" · "),
                bg: cap_bg.into(),
                fg: cap_fg.into(),
                pulse: matches!(meta.pressure_level.as_deref(), Some("critical" | "high")),
                inspect: Some(node_plat_inspect.clone()),
            });
        }

        let badge_bg = if !meta.online {
            "#dc2626"
        } else if is_primary_node {
            plat_accent
        } else {
            "#0f766e"
        };
        primitives.push(RenderPrimitive::IsoBadge {
            id: format!("node_plat_badge_{id_suffix}"),
            node_id: fs_node_id.clone(),
            at: IsoCoord::new(island_cell.x + total_w - 2.3, island_cell.y + 1.35, 1.32),
            text: role_pill.to_string(),
            bg: badge_bg.into(),
            fg: "#ffffff".into(),
            pulse: false,
            inspect: None,
        });

        // -----------------------------------------------------------------
        // 2. MOUNTED WORKER DECK (SCULPTED BUILDER BAYS OR STANDBY PAD)
        // -----------------------------------------------------------------
        let worker_origin_x = island_cell.x + NODE_ISLAND_PAD_X;
        let worker_origin_y = island_cell.y + NODE_ISLAND_HEADER_H + NODE_ISLAND_WORKER_GAP;
        let mut island_bay_centers: Vec<(String, IsoCoord)> = Vec::new();

        if node_slots.is_empty() {
            let standby_label = if !meta.online {
                "HOST OFFLINE".to_string()
            } else if !meta.harnesses.is_empty() {
                format!(
                    "STANDBY · {}",
                    shorten_wt_label(&meta.harnesses.join(" · "), 22)
                )
            } else {
                "STANDBY · READY".to_string()
            };
            primitives.push(RenderPrimitive::Box {
                id: format!("node_standby_pad_{id_suffix}"),
                node_id: fs_node_id.clone(),
                x: worker_origin_x,
                y: worker_origin_y,
                z: 0.36,
                w: inner_w,
                d: NODE_ISLAND_STANDBY_WORKER_D,
                h: 0.36,
                palette: if meta.online {
                    IsoPalette::Dark
                } else {
                    IsoPalette::Red
                },
                opacity: 0.84,
                dashed: true,
                struck: !meta.online,
                face_label: Some(standby_label),
                anim: AnimHint::Static,
                inspect: Some(InspectInfo {
                    title: format!("Worker Deck (Standby) — {}", meta.display_label),
                    badge: if meta.online { "READY" } else { "OFFLINE" }.into(),
                    accent: plat_accent.into(),
                    subtitle: Some(path_display.to_string()),
                    body: Some(
                        "No coding worker is currently active on this node. Dispatch work here or target this node in chat to spin up a builder directly on this platform."
                            .into(),
                    ),
                    fields: vec![
                        ("Available Harnesses".into(), harnesses_summary.clone()),
                        ("Workspace Path".into(), path_display.to_string()),
                    ],
                }),
            });
        } else {
            let multi_on_node = node_slots.len() >= 2;
            let bay_w = if multi_on_node {
                MULTI_BUILDER_BAY_W
            } else {
                14.4
            };
            let bay_gap = MULTI_BUILDER_BAY_GAP;
            for (local_idx, slot) in node_slots.iter().enumerate() {
                let global_slot_idx = all_builder_slots
                    .iter()
                    .position(|s| s.harness == slot.harness)
                    .unwrap_or(local_idx);
                let bx = worker_origin_x + (local_idx as f64) * (bay_w + bay_gap);
                let coords = self.emit_sculpted_builder_bay(
                    proj,
                    slot,
                    global_slot_idx == 0,
                    multi_on_node,
                    &fs_node_id,
                    bx,
                    worker_origin_y,
                    bay_w,
                    true,
                    !meta.online,
                    Some(node_ws),
                    Some(0.36),
                    primitives,
                    building_models,
                );
                island_bay_centers.push((slot.harness.clone(), coords.reactor_center));
                mounted_bay_coords.insert((proj.id.clone(), slot.harness.clone()), coords);
            }

            // When extra width exists beside the mounted Builder Bay(s), show a crisp Path/Host Spec slab
            let free_right_w = inner_w - worker_w - 0.8;
            if free_right_w >= 4.2 {
                let path_leaf = compact_workspace_path(path_display, 24);
                primitives.push(RenderPrimitive::Box {
                    id: format!("node_plat_info_{id_suffix}"),
                    node_id: fs_node_id.clone(),
                    x: worker_origin_x + worker_w + 0.8,
                    y: worker_origin_y + 0.35,
                    z: 0.38,
                    w: free_right_w,
                    d: 4.15,
                    h: 0.44,
                    palette: IsoPalette::Dark,
                    opacity: 0.86,
                    dashed: false,
                    struck: false,
                    face_label: Some(path_leaf),
                    anim: AnimHint::Static,
                    inspect: Some(InspectInfo {
                        title: format!("Checkout Path — {}", meta.display_label),
                        badge: plat_badge.clone(),
                        accent: plat_accent.into(),
                        subtitle: Some(path_display.to_string()),
                        body: None,
                        fields: vec![
                            ("Node".into(), meta.display_label.clone()),
                            ("Harnesses".into(), harnesses_summary.clone()),
                            ("Files".into(), format!("{total_files} ({total_changed_files} Δ)")),
                        ],
                    }),
                });
            }
        }

        // Floor caption beneath the Node Platform Island
        let mut metric_parts: Vec<String> = Vec::new();
        if let Some(ref br) = staged_branch_label {
            metric_parts.push(br.clone());
        }
        if !node_slots.is_empty() {
            let workers_str = node_slots
                .iter()
                .map(|s| s.harness.as_str())
                .collect::<Vec<_>>()
                .join("+");
            metric_parts.push(workers_str);
        } else {
            metric_parts.push("standby".to_string());
        }
        if self.show_fs_tree {
            if total_files == 0 {
                metric_parts.push("no files".to_string());
            } else if total_changed_files > 0 {
                metric_parts.push(format!("{total_files} files · {total_changed_files} Δ"));
            } else {
                metric_parts.push(format!("{total_files} files"));
            }
            if worktrees.len() > 1 {
                metric_parts.push(format!("{} wt", worktrees.len()));
            }
        }
        primitives.push(RenderPrimitive::FloorCaption {
            id: format!("cap_fs_{id_suffix}"),
            node_id: fs_node_id.clone(),
            at: island_cell.add(total_w * 0.5, total_d + 0.85, 0.0),
            title: format!("{} · {}/", meta.display_label.to_ascii_uppercase(), proj.id),
            metric: Some(metric_parts.join(" · ")),
            color: plat_accent.into(),
        });

        // If the app-level FS Tree toggle is OFF, stop here — Node Platform + Mounted Workers stay visible!
        if !self.show_fs_tree {
            return (fs_node_id, island_cell, total_w);
        }

        // -----------------------------------------------------------------
        // 3. NODE WORKTREES BOARD + STAGED FILESYSTEM TREE WING
        // -----------------------------------------------------------------
        let fs_x = island_cell.x + NODE_ISLAND_PAD_X;
        let fs_y = island_cell.y + fs_origin_y;
        let fs_base_z = 0.36;
        let (wt_board_w, wt_board_d) = worktree_board_dimensions_for(&proj.id, node_ws);
        let (plinth_w, plinth_d) = fs_tree_plinth_dimensions_for(node_ws, folded_set);
        let tree_origin_x = if has_wt_board {
            fs_x + wt_board_w + WT_BOARD_GAP
        } else {
            fs_x
        };
        let row_pitch = FS_TREE_ROW_PITCH;

        // Build visible hierarchical rows respecting this island's folded directories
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
            added_lines: node_ws.fs_entries.iter().map(|e| e.added_lines).sum(),
            removed_lines: node_ws.fs_entries.iter().map(|e| e.removed_lines).sum(),
            entry_ref: None,
        });

        let mut overflow_hidden = 0usize;
        const MAX_VISIBLE_ROWS: usize = 36;
        if !root_folded {
            for e in &node_ws.fs_entries {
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

        // 3D WORKTREES BOARD (west wing)
        if has_wt_board {
            let mut scroll = self
                .worktree_scroll_by_project
                .get(&fs_node_id)
                .copied()
                .unwrap_or(0);
            keep_worktree_in_view(&mut scroll, staged_idx, worktrees.len(), MAX_VISIBLE_WORKTREES);
            let visible_end = (scroll + MAX_VISIBLE_WORKTREES).min(worktrees.len());

            primitives.push(RenderPrimitive::Box {
                id: format!("wt_bridge_{id_suffix}"),
                node_id: fs_node_id.clone(),
                x: fs_x + wt_board_w - 0.1,
                y: fs_y + 1.1,
                z: fs_base_z,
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

            primitives.push(RenderPrimitive::Box {
                id: format!("wt_board_base_{id_suffix}"),
                node_id: fs_node_id.clone(),
                x: fs_x,
                y: fs_y,
                z: fs_base_z,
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
                    title: format!("Git Worktrees ({}) — {}", meta.display_label, proj.id),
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
                        "Use ▲ / ▼ or click any worktree slab to change this node's FS Tree stage."
                            .into()
                    }),
                    fields: vec![
                        ("Node".into(), meta.display_label.clone()),
                        ("Worktrees".into(), worktrees.len().to_string()),
                        (
                            "Soft Limit".into(),
                            format!("{} / {} desired", worktrees.len(), desired_limit),
                        ),
                        (
                            "Active Node WS".into(),
                            node_ws
                                .workspace_path
                                .clone()
                                .unwrap_or_else(|| "(unbound)".into()),
                        ),
                    ],
                }),
            });

            primitives.push(RenderPrimitive::Box {
                id: format!("wt_board_frame_{id_suffix}"),
                node_id: fs_node_id.clone(),
                x: fs_x + 0.28,
                y: fs_y + 0.28,
                z: fs_base_z + 0.42,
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

            primitives.push(RenderPrimitive::Box {
                id: format!("wt_header_rail_{id_suffix}"),
                node_id: fs_node_id.clone(),
                x: fs_x + 0.45,
                y: fs_y + 0.42,
                z: fs_base_z + 0.62,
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

            primitives.push(RenderPrimitive::Box {
                id: format!("wt_nav_rail_{id_suffix}"),
                node_id: fs_node_id.clone(),
                x: fs_x + 8.55,
                y: fs_y + 3.05,
                z: fs_base_z + 0.62,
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

            primitives.push(RenderPrimitive::IsoActionChip {
                id: format!("wt_btn_up_{id_suffix}"),
                node_id: fs_node_id.clone(),
                at: IsoCoord::new(fs_x + 9.42, fs_y + 3.85, fs_base_z + 1.08),
                label: "▲".into(),
                action: "wt_nav_up".into(),
                project_id: proj.id.clone(),
                worker_id: Some(wkey.clone()),
                target_path: None,
                accent: "#1d4ed8".into(),
                disabled: staged_idx == 0,
            });
            primitives.push(RenderPrimitive::IsoActionChip {
                id: format!("wt_btn_down_{id_suffix}"),
                node_id: fs_node_id.clone(),
                at: IsoCoord::new(fs_x + 9.42, fs_y + wt_board_d - 1.25, fs_base_z + 1.08),
                label: "▼".into(),
                action: "wt_nav_down".into(),
                project_id: proj.id.clone(),
                worker_id: Some(wkey.clone()),
                target_path: None,
                accent: "#1d4ed8".into(),
                disabled: staged_idx + 1 >= worktrees.len(),
            });

            let slot_pitch = 2.08;
            let mut staged_connector_from: Option<(IsoCoord, f64)> = None;

            for (vis_idx, wt) in worktrees[scroll..visible_end].iter().enumerate() {
                let abs_idx = scroll + vis_idx;
                let is_staged = abs_idx == staged_idx;
                let row_y = fs_y + 3.25 + (vis_idx as f64) * slot_pitch;
                let slab_x = fs_x + 0.62 + if is_staged { 0.30 } else { 0.0 };
                let slab_w = 7.25;
                let slab_d = 1.34;
                let slab_z = fs_base_z + 0.64;
                let slab_h = if is_staged { 0.66 } else { 0.38 };

                if is_staged {
                    staged_connector_from = Some((
                        IsoCoord::new(slab_x + slab_w, row_y + slab_d * 0.5, slab_z + 0.38),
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
                    ("Node".into(), meta.display_label.clone()),
                    (
                        "Branch".into(),
                        wt.branch.clone().unwrap_or_else(|| {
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
                        "Changes".into(),
                        if wt.dirty_count > 0 {
                            format!("{} dirty file(s)", wt.dirty_count)
                        } else {
                            "Clean".into()
                        },
                    ),
                ];
                if let Some(ref commit) = wt.head_commit {
                    wt_fields.insert(2, ("HEAD".into(), commit.clone()));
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

                primitives.push(RenderPrimitive::WorktreeNode {
                    id: format!("wt_node_{id_suffix}_{abs_idx}"),
                    node_id: fs_node_id.clone(),
                    project_id: proj.id.clone(),
                    worker_id: Some(wkey.clone()),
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
                        title: format!("Worktree ({}) · {raw_label}", meta.display_label),
                        badge: status_badge,
                        accent: palette.colors().stroke.into(),
                        subtitle: Some(wt.path.clone()),
                        body: None,
                        fields: wt_fields,
                    }),
                });

                if wt.dirty_count > 0 {
                    primitives.push(RenderPrimitive::IsoBadge {
                        id: format!("wt_dirty_badge_{id_suffix}_{abs_idx}"),
                        node_id: fs_node_id.clone(),
                        at: IsoCoord::new(slab_x - 0.55, row_y + slab_d * 0.68, slab_z + 0.25),
                        text: format!("{} Δ", wt.dirty_count),
                        bg: "#ea580c".into(),
                        fg: "#ffffff".into(),
                        pulse: false,
                        inspect: None,
                    });
                }
            }

            if scroll > 0 {
                primitives.push(RenderPrimitive::IsoBadge {
                    id: format!("wt_scroll_up_{id_suffix}"),
                    node_id: fs_node_id.clone(),
                    at: IsoCoord::new(fs_x + 4.3, fs_y + 2.75, fs_base_z + 1.05),
                    text: format!("↑ {scroll}"),
                    bg: "#334155".into(),
                    fg: "#f8fafc".into(),
                    pulse: false,
                    inspect: None,
                });
            }
            if visible_end < worktrees.len() {
                primitives.push(RenderPrimitive::IsoBadge {
                    id: format!("wt_scroll_down_{id_suffix}"),
                    node_id: fs_node_id.clone(),
                    at: IsoCoord::new(fs_x + 4.3, fs_y + wt_board_d - 0.35, fs_base_z + 1.02),
                    text: format!("↓ {}", worktrees.len() - visible_end),
                    bg: "#334155".into(),
                    fg: "#f8fafc".into(),
                    pulse: false,
                    inspect: None,
                });
            }

            if let Some((from_pt, from_y)) = staged_connector_from {
                let target_y = from_y.clamp(fs_y + 2.2, fs_y + plinth_d - 1.0);
                primitives.push(RenderPrimitive::Connector {
                    id: format!("conn_wt_stage_{id_suffix}"),
                    from: from_pt,
                    to: IsoCoord::new(tree_origin_x + 0.22, target_y, fs_base_z + 0.52),
                    color: if staged_is_active {
                        "#15803d".into()
                    } else {
                        "#0891b2".into()
                    },
                    dashed: false,
                    animated: true,
                    from_node_id: Some(fs_node_id.clone()),
                    to_node_id: Some(fs_node_id.clone()),
                    focus_id: None,
                    visibility: Some("always".into()),
                });
            }
        }

        // STAGED FS TREE PLINTH (east wing)
        let stage_header_label = staged_branch_label
            .as_deref()
            .map(|b| format!("FS · {}", shorten_wt_label(b, 14)))
            .unwrap_or_else(|| "FS TREE".to_string());

        primitives.push(RenderPrimitive::Box {
            id: format!("fs_plinth_{id_suffix}"),
            node_id: fs_node_id.clone(),
            x: tree_origin_x,
            y: fs_y,
            z: fs_base_z,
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
                title: format!(
                    "Filesystem ({}) — {}/",
                    meta.display_label.to_ascii_uppercase(),
                    proj.id
                ),
                badge: if total_changed_files > 0 {
                    format!("{total_changed_files} Δ")
                } else {
                    format!("{total_files} FILES")
                },
                accent: plat_accent.into(),
                subtitle: staged_path.clone().or_else(|| node_ws.workspace_path.clone()),
                body: Some(
                    "Live isometric view of this node's staged git worktree. Click folders to fold/unfold, or click files for Visual Diff."
                        .into(),
                ),
                fields: vec![
                    ("Node".into(), meta.display_label.clone()),
                    (
                        "Staged Worktree".into(),
                        staged_branch_label
                            .clone()
                            .unwrap_or_else(|| "default".into()),
                    ),
                    ("Files".into(), total_files.to_string()),
                    ("Changed".into(), total_changed_files.to_string()),
                    ("Folded Dirs".into(), folded_set.len().to_string()),
                ],
            }),
        });

        primitives.push(RenderPrimitive::Box {
            id: format!("fs_header_rail_{id_suffix}"),
            node_id: fs_node_id.clone(),
            x: tree_origin_x + 0.35,
            y: fs_y + 0.35,
            z: fs_base_z + 0.42,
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

        let has_any_dir = node_ws.fs_entries.iter().any(|e| e.is_dir);
        let any_folded = !folded_set.is_empty();
        let any_unfolded_dir = !root_folded
            && (!has_any_dir
                || node_ws
                    .fs_entries
                    .iter()
                    .any(|e| e.is_dir && !folded_set.contains(&e.path)));

        primitives.push(RenderPrimitive::IsoActionChip {
            id: format!("fs_btn_unfold_{id_suffix}"),
            node_id: fs_node_id.clone(),
            at: IsoCoord::new(tree_origin_x + plinth_w - 6.8, fs_y + 1.05, fs_base_z + 0.82),
            label: "Unfold All".into(),
            action: "fs_unfold_all".into(),
            project_id: proj.id.clone(),
            worker_id: Some(wkey.clone()),
            target_path: None,
            accent: "#0f766e".into(),
            disabled: !any_folded,
        });
        primitives.push(RenderPrimitive::IsoActionChip {
            id: format!("fs_btn_fold_{id_suffix}"),
            node_id: fs_node_id.clone(),
            at: IsoCoord::new(tree_origin_x + plinth_w - 1.8, fs_y + 1.05, fs_base_z + 0.82),
            label: "Fold All".into(),
            action: "fs_fold_all".into(),
            project_id: proj.id.clone(),
            worker_id: Some(wkey.clone()),
            target_path: None,
            accent: "#475569".into(),
            disabled: !any_unfolded_dir,
        });

        let mut node_centers: BTreeMap<String, IsoCoord> = BTreeMap::new();
        let mut node_stems: BTreeMap<String, IsoCoord> = BTreeMap::new();
        let mut file_status_map: BTreeMap<String, String> = BTreeMap::new();
        let mut file_stats_map: BTreeMap<String, (u32, u32)> = BTreeMap::new();
        for e in &node_ws.fs_entries {
            if !e.is_dir {
                file_status_map.insert(e.path.clone(), e.status.clone());
                file_stats_map.insert(e.path.clone(), (e.added_lines, e.removed_lines));
            }
        }

        for (row_idx, row) in visible.iter().enumerate() {
            let indent_x = tree_origin_x + 0.85 + (row.depth as f64) * 1.45;
            let row_y = fs_y + 2.35 + (row_idx as f64) * row_pitch;
            let slab_w = (plinth_w - (indent_x - tree_origin_x) - 1.35).clamp(3.6, 8.6);
            let slab_d = 1.04;
            let slab_h = if row.is_dir { 0.64 } else { 0.42 };
            let slab_z = fs_base_z + 0.44;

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

            if let Some(parent_key) = &row.parent_path
                && let Some(parent_stem) = node_stems.get(parent_key)
            {
                primitives.push(RenderPrimitive::Connector {
                    id: format!("fs_edge_{id_suffix}_{row_idx}"),
                    from: *parent_stem,
                    to: IsoCoord::new(indent_x, row_y + slab_d * 0.5, slab_z + 0.14),
                    color: "#64748b".into(),
                    dashed: false,
                    animated: false,
                    from_node_id: Some(fs_node_id.clone()),
                    to_node_id: Some(fs_node_id.clone()),
                    focus_id: None,
                    visibility: Some("always".into()),
                });
            }

            let is_folded = row.is_dir && folded_set.contains(&row.path);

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
                    for e in &node_ws.fs_entries {
                        if e.is_dir {
                            continue;
                        }
                        if !prefix.is_empty() && !e.path.starts_with(&prefix) {
                            continue;
                        }
                        let seq = if staged_is_active {
                            node_ws.fs_file_edit_seq.get(&e.path).copied().unwrap_or(0)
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
                        node_ws.fs_file_edit_seq.get(&row.path).copied().unwrap_or(0)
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
                ("Node".into(), meta.display_label.clone()),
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
                node_ws
                    .fs_diff_previews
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
                id: format!("fs_node_{id_suffix}_{row_idx}"),
                node_id: fs_node_id.clone(),
                project_id: proj.id.clone(),
                worker_id: Some(wkey.clone()),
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
                        format!("Folder ({}) · {}", meta.display_label, row.name)
                    } else {
                        format!("File ({}) · {}", meta.display_label, row.name)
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
                        Some(br) => format!("{} [{}] · {}", meta.display_label, br, row.path),
                        None => format!("{} · {}", meta.display_label, row.path),
                    }),
                    body: inspect_body,
                    fields,
                }),
            });

            if row.is_dir && is_folded && changed_descendants > 0 {
                let pulsing = last_edit_seq > 0 && last_edit_seq == node_ws.fs_last_edit_seq;
                primitives.push(RenderPrimitive::IsoBadge {
                    id: format!("fs_fold_badge_{id_suffix}_{row_idx}"),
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

            if !row.is_dir && (row.status != "clean" || row.added_lines > 0 || row.removed_lines > 0)
            {
                let pulsing = last_edit_seq > 0 && last_edit_seq == node_ws.fs_last_edit_seq;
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
                    id: format!("fs_file_badge_{id_suffix}_{row_idx}"),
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
                id: format!("fs_overflow_{id_suffix}"),
                node_id: fs_node_id.clone(),
                at: IsoCoord::new(
                    tree_origin_x + plinth_w * 0.5,
                    fs_y + plinth_d - 0.55,
                    fs_base_z + 0.72,
                ),
                text: format!("+{overflow_hidden} more files"),
                bg: "#334155".into(),
                fg: "#f8fafc".into(),
                pulse: false,
                inspect: None,
            });
        }

        // Animated 3D FileEditBeam(s) shooting directly from the editing Builder Bay ON THIS NODE ISLAND
        // straight down to the edited File slab (or folded ancestor folder) ON THIS SAME NODE ISLAND!
        if staged_is_active
            && node_ws.fs_last_edit_seq > 0
            && !node_ws.fs_last_edit_paths.is_empty()
        {
            let builder_origin = node_ws
                .fs_last_edit_harness
                .as_deref()
                .and_then(|h| {
                    island_bay_centers
                        .iter()
                        .find(|(bh, _)| bh.eq_ignore_ascii_case(h))
                        .map(|(_, c)| *c)
                })
                .or_else(|| island_bay_centers.first().map(|(_, c)| *c))
                .unwrap_or_else(|| {
                    IsoCoord::new(worker_origin_x + 3.0, worker_origin_y + 1.4, 1.5)
                });
            for (beam_idx, edited_path) in node_ws.fs_last_edit_paths.iter().take(4).enumerate() {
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
                    id: format!(
                        "fs_beam_{}_{}_{}",
                        id_suffix, node_ws.fs_last_edit_seq, beam_idx
                    ),
                    project_id: proj.id.clone(),
                    from_node_id: fs_node_id.clone(),
                    to_node_id: fs_node_id.clone(),
                    from: builder_origin,
                    to: target_coord,
                    color: color.into(),
                    label: format!("{short_name}{delta_str}"),
                    path: edited_path.clone(),
                    status,
                    event_seq: node_ws.fs_last_edit_seq,
                });
            }
        }

        (fs_node_id, island_cell, total_w)
    }
}

fn compact_workspace_path(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let parts: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() >= 2 {
        let tail = format!("…/{}/{}", parts[parts.len() - 2], parts[parts.len() - 1]);
        if tail.chars().count() <= max_chars {
            return tail;
        }
    }
    shorten_wt_label(trimmed, max_chars)
}

