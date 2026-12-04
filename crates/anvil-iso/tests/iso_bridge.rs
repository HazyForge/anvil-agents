use std::collections::HashSet;

use anvil_iso::{
    BehaviorOp, BurstFlushReason, DEFAULT_LIBRARY_JSON, DEFAULT_REDRAW_JSON, IsoCoord, IsoPart,
    IsoSceneEngine, SceneMode, VizEventKind, iso_emit,
};
use serde_json::Value;

#[test]
fn inverse_isometric_projection_roundtrips_and_snaps_cleanly() {
    for (x, y, z) in [(0.0, 0.0, 0.0), (14.0, -6.0, 0.0), (-5.0, 11.0, 3.0)] {
        let orig = IsoCoord::new(x, y, z);
        let screen = orig.to_screen_delta();
        let back = IsoCoord::from_screen_delta(screen.x, screen.y, z);
        assert!((back.x - x).abs() < 1e-9, "x mismatch: {back:?}");
        assert!((back.y - y).abs() < 1e-9, "y mismatch: {back:?}");
    }

    // Off-grid drag snaps cleanly to nearest integer cell.
    let noisy = IsoCoord::new(4.32, -2.74, 0.0);
    assert_eq!(noisy.snap_xy(1.0), IsoCoord::new(4.0, -3.0, 0.0));
    assert_eq!(noisy.snap_xy(2.0), IsoCoord::new(4.0, -2.0, 0.0));
}

#[test]
fn loads_all_82_isometric_parts_from_excalidrawlib() {
    let engine = IsoSceneEngine::new(DEFAULT_LIBRARY_JSON, Some(DEFAULT_REDRAW_JSON))
        .expect("parse embedded library and redraw");
    assert_eq!(engine.library().part_count(), 82);
    assert_eq!(IsoPart::catalog().len(), 82);

    for entry in IsoPart::catalog() {
        assert!(
            engine.library().get(entry.part).is_some(),
            "library missing macro catalog part {} ({})",
            entry.id,
            entry.name
        );
    }
}

#[test]
fn procedural_houdini_mode_grows_stacks_slices_cutoffs_and_snaps_dragged_nodes() {
    let mut engine = IsoSceneEngine::new(DEFAULT_LIBRARY_JSON, Some(DEFAULT_REDRAW_JSON)).unwrap();
    assert_eq!(engine.mode(), SceneMode::ProceduralGrid);

    // Burst 1: two messages arrive, then cut off by quiet_window.
    iso_emit!(
        engine,
        MessageStored {
            seq: 1,
            id: "msg-1".into(),
            sender: "user".into(),
            content: "redesign hazy chat".into(),
        }
    );
    iso_emit!(
        engine,
        MessageStored {
            seq: 2,
            id: "msg-2".into(),
            sender: "user".into(),
            content: "actually use rust gpu".into(),
        }
    );
    assert_eq!(engine.telemetry().open_crate_count, 2);

    iso_emit!(
        engine,
        BurstFlushed {
            burst_id: "burst-1".into(),
            burst_seq: 1,
            first_seq: 1,
            last_seq: 2,
            message_seqs: vec![1, 2],
            flush_reason: BurstFlushReason::QuietWindow,
            coalesced_preview: "redesign hazy chat / actually use rust gpu".into(),
        }
    );
    assert_eq!(engine.telemetry().open_crate_count, 0);
    assert_eq!(engine.telemetry().total_bursts, 1);

    // Burst 2: third message stays open inside the hollow crate.
    iso_emit!(
        engine,
        MessageStored {
            seq: 3,
            id: "msg-3".into(),
            sender: "user".into(),
            content: "also check scout runner".into(),
        }
    );

    // Project lifecycle events.
    iso_emit!(
        engine,
        ProjectUpserted {
            project_id: "hazy-trade".into(),
            name: "Hazy Trade".into(),
            summary: "Rust trading engine".into(),
            default_agent: "codex".into(),
        }
    );
    iso_emit!(
        engine,
        WorkQueued {
            project_id: "hazy-trade".into(),
            work_id: "wi-1".into(),
            title: "Rename legacy repo".into(),
            priority: 10,
            agent_name: "codex".into(),
        }
    );
    iso_emit!(
        engine,
        WorkActivated {
            project_id: "hazy-trade".into(),
            work_id: "wi-1".into(),
            title: "Rename legacy repo".into(),
            agent_name: "codex".into(),
        }
    );
    iso_emit!(
        engine,
        WorkSteered {
            project_id: "hazy-trade".into(),
            work_id: "wi-1".into(),
            directive: "Use master branch".into(),
        }
    );
    iso_emit!(
        engine,
        KbUpdated {
            project_id: "hazy-trade".into(),
            slug: "conventions".into(),
            title: "Branch Conventions".into(),
        }
    );
    iso_emit!(
        engine,
        WorkCancelled {
            project_id: "hazy-trade".into(),
            work_id: "wi-2".into(),
            title: "Old cleanup".into(),
            reason: "Superseded".into(),
        }
    );

    // 1. Procedural Houdini Grid mode renders cutoff slicing plane + iso reference grid + unique IDs.
    let proc_elems = engine.render_elements();
    assert_unique_ids(&proc_elems);
    assert!(proc_elems.iter().any(|e| {
        e.pointer("/customData/partKind").and_then(Value::as_str) == Some("cutoff_plane")
    }));
    assert!(proc_elems.iter().any(|e| {
        e.pointer("/customData/zone").and_then(Value::as_str) == Some("iso_grid")
    }));

    // 2. Dragging the `history` node by a noisy screen offset snaps cleanly onto the iso lattice!
    let before = *engine.node_anchors().get("history").unwrap();
    let delta = IsoCoord::new(3.2, -1.8, 0.0).to_screen_delta();
    let snapped = engine
        .snap_node_delta("history", delta.x, delta.y)
        .expect("history node exists");
    assert_eq!(snapped, IsoCoord::new(before.x + 3.0, before.y - 2.0, 0.0));
    assert!(engine.render_graph_macro_source().contains("\"history\""));

    // 3. Dynamic rule reassignment: swap WorkCancelled DropToBin part from Struck -> Yeet in LibraryStage!
    engine.set_mode(SceneMode::LiveStage);
    let mut rule = engine
        .rules()
        .find(VizEventKind::WorkCancelled, BehaviorOp::DropToBin)
        .expect("cancel rule exists")
        .clone();
    rule.part = IsoPart::Yeet;
    engine.set_rule(rule);

    let stage_elems = engine.render_elements();
    assert_unique_ids(&stage_elems);
    let has_yeet_in_bin = stage_elems.iter().any(|e| {
        e.pointer("/customData/zone").and_then(Value::as_str) == Some("fluff_bin")
            && e.pointer("/customData/partId").and_then(Value::as_str) == Some(IsoPart::Yeet.id())
    });
    assert!(has_yeet_in_bin, "reassigned Yeet part should render in fluff_bin");
    assert!(engine.rules().render_macro_source().contains("Yeet"));

    // 4. Houdini RenderScene IR carries draggable footprints, cutoff planes, and hover inspect metadata!
    let rs = engine.render_scene();
    assert!(rs.nodes.iter().any(|n| n.node_id == "ingress"));
    assert!(rs.nodes.iter().any(|n| n.node_id == "history"));
    assert!(rs.nodes.iter().any(|n| n.node_id == "project:0"));
    assert!(rs.primitives.iter().any(|p| matches!(p, anvil_iso::RenderPrimitive::CutoffPlane { .. })));

    // 5. Standalone `.excalidraw` v2 export is valid JSON.
    let doc = engine.export_excalidraw_document();
    assert_eq!(doc.get("type").and_then(Value::as_str), Some("excalidraw"));
    assert_eq!(doc.get("version").and_then(Value::as_u64), Some(2));

    // 6. RedrawOverlay mode renders full base redraw + live overlays with unique IDs.
    engine.set_mode(SceneMode::RedrawOverlay);
    let overlay = engine.render_elements();
    assert!(overlay.len() > 600);
    assert_unique_ids(&overlay);
}

#[test]
fn llm_buildings_track_real_model_unknown_fallback_and_answer_out_flow() {
    let mut engine =
        IsoSceneEngine::new(DEFAULT_LIBRARY_JSON, None).expect("load embedded assets");

    // 1. Before any call runs, Q AI building's ModelTag explicitly reports `unknown` + `idle`.
    let initial = engine.render_scene();
    let q_tag_idle = initial
        .primitives
        .iter()
        .find_map(|p| match p {
            anvil_iso::RenderPrimitive::ModelTag {
                id,
                model_label,
                status,
                ..
            } if id == "lane_q_ai_model_tag" => Some((model_label.clone(), status.clone())),
            _ => None,
        })
        .expect("Q AI building emits a ModelTag");
    assert_eq!(q_tag_idle.0, "unknown");
    assert_eq!(q_tag_idle.1, "idle");

    // 2. Active call with unavailable model (`None`) stays explicitly `unknown` while `calling`.
    iso_emit!(
        engine,
        ResponderStarted {
            call_id: "call-1".into(),
            burst_id: "b-1".into(),
            lane: "general".into(),
            project_id: None,
            model: None,
            uses_global_context: true,
            input_preview: "what are the projects?".into(),
            context_preview: "- hazy-trade".into(),
        }
    );
    let calling_unknown = engine.render_scene();
    let q_tag_unknown = calling_unknown
        .primitives
        .iter()
        .find_map(|p| match p {
            anvil_iso::RenderPrimitive::ModelTag {
                id,
                model_label,
                status,
                ..
            } if id == "lane_q_ai_model_tag" => Some((model_label.clone(), status.clone())),
            _ => None,
        })
        .unwrap();
    assert_eq!(q_tag_unknown.0, "unknown");
    assert_eq!(q_tag_unknown.1, "calling");

    // 3. Call completes with real model -> ModelTag updates to `gpt-6.2-sol` + `completed`
    //    and outgoing Answer Arc leaves `lane_q` -> `history`.
    iso_emit!(
        engine,
        ResponderCompleted {
            call_id: "call-1".into(),
            burst_id: "b-1".into(),
            lane: "general".into(),
            project_id: None,
            model: Some("gpt-6.2-sol".into()),
            input_tokens: 410,
            output_tokens: 95,
            output_preview: "Tracked projects: hazy-trade, hazy-chat, scout.".into(),
        }
    );
    iso_emit!(
        engine,
        AssistantReplied {
            burst_id: "b-1".into(),
            message_id: "msg-a2".into(),
            seq: 2,
            lane: "general".into(),
            project_id: None,
            content: "Tracked projects: hazy-trade, hazy-chat, scout.".into(),
        }
    );

    let done = engine.render_scene();
    let q_tag_done = done
        .primitives
        .iter()
        .find_map(|p| match p {
            anvil_iso::RenderPrimitive::ModelTag {
                id,
                model_label,
                status,
                ..
            } if id == "lane_q_ai_model_tag" => Some((model_label.clone(), status.clone())),
            _ => None,
        })
        .unwrap();
    assert_eq!(q_tag_done.0, "gpt-6.2-sol");
    assert_eq!(q_tag_done.1, "completed");

    let answer_arc = done
        .routes
        .iter()
        .find(|r| r.flow_kind == "answer" && r.from_node_id == "lane_q")
        .expect("expected outgoing Answer Arc from Q AI building");
    assert_eq!(answer_arc.target_node_id, "history");
    assert!(answer_arc.short_badge.contains("gpt-6.2-sol"));
    assert!(answer_arc.short_badge.contains("a2"));
}

#[test]
fn outbound_bus_shows_passthrough_idle_composer_and_grouped_composer_model_box() {
    let mut engine =
        IsoSceneEngine::new(DEFAULT_LIBRARY_JSON, None).expect("load embedded assets");

    iso_emit!(
        engine,
        ProjectUpserted {
            project_id: "scout".into(),
            name: "HazyForge Scout".into(),
            summary: "Lead scraper".into(),
            default_agent: "codex".into(),
        }
    );
    iso_emit!(
        engine,
        ProjectUpserted {
            project_id: "hazy-trade".into(),
            name: "Hazy Trade".into(),
            summary: "Trading engine".into(),
            default_agent: "codex".into(),
        }
    );

    // Case 1: Single item arrives -> delivered via passthrough -> Composer stays idle (`unknown`)!
    let single_item = anvil_iso::OutboundItemViz {
        id: "out-1".into(),
        source_component: "worker:scout".into(),
        lane: "project".into(),
        project_id: Some("scout".into()),
        burst_id: None,
        work_id: Some("wi-1".into()),
        kind: "progress_report".into(),
        title: Some("Scout Preflight".into()),
        content: "Scout preflight passed for 14 leads.".into(),
        requires_reply: false,
    };
    iso_emit!(
        engine,
        OutboundQueued {
            item: single_item.clone(),
            pending_count: 1,
            quiet_window_ms: 800,
            max_window_ms: 2000,
        }
    );
    iso_emit!(
        engine,
        OutboundDelivered {
            batch_id: "batch-single".into(),
            mode: "passthrough".into(),
            items: vec![single_item],
            composed: false,
            fallback_used: false,
            fallback_error: None,
            model: None,
            input_tokens: 0,
            output_tokens: 0,
            message_id: "msg-a1".into(),
            seq: 1,
            lane: "project".into(),
            project_id: Some("scout".into()),
            burst_id: None,
            content: "Scout preflight passed for 14 leads.".into(),
            widgets: Vec::new(),
            telemetry: None,
        }
    );

    let after_single = engine.render_scene();
    let composer_idle = after_single
        .primitives
        .iter()
        .find_map(|p| match p {
            anvil_iso::RenderPrimitive::ModelTag {
                id,
                model_label,
                status,
                ..
            } if id == "outbound_composer_model_tag" => Some((model_label.clone(), status.clone())),
            _ => None,
        })
        .expect("outbound composer ModelTag present");
    assert_eq!(composer_idle, ("unknown".into(), "idle".into()));
    assert!(
        after_single
            .routes
            .iter()
            .any(|r| r.flow_kind == "bus_out" && r.short_badge.contains("direct (1) → a1"))
    );

    // Case 2: Two compatible items from different components arrive -> Composer activates with real model!
    let item_a = anvil_iso::OutboundItemViz {
        id: "out-2".into(),
        source_component: "worker:scout".into(),
        lane: "project".into(),
        project_id: Some("scout".into()),
        burst_id: None,
        work_id: Some("wi-1".into()),
        kind: "progress_report".into(),
        title: Some("Runner Progress".into()),
        content: "Posted 5/14 Facebook comments.".into(),
        requires_reply: false,
    };
    let item_b = anvil_iso::OutboundItemViz {
        id: "out-3".into(),
        source_component: "worker:hazy-trade".into(),
        lane: "project".into(),
        project_id: Some("hazy-trade".into()),
        burst_id: None,
        work_id: None,
        kind: "blocker".into(),
        title: Some("Feed Auth Blocker".into()),
        content: "Price feed token expired — refresh or use replay data?".into(),
        requires_reply: true,
    };
    iso_emit!(
        engine,
        OutboundQueued {
            item: item_a.clone(),
            pending_count: 1,
            quiet_window_ms: 800,
            max_window_ms: 2000,
        }
    );
    iso_emit!(
        engine,
        OutboundQueued {
            item: item_b.clone(),
            pending_count: 2,
            quiet_window_ms: 800,
            max_window_ms: 2000,
        }
    );
    iso_emit!(
        engine,
        OutboundComposeStarted {
            batch_id: "batch-multi".into(),
            call_id: "compose-batch-multi".into(),
            model: Some("gpt-6.2-sol".into()),
            items: vec![item_a.clone(), item_b.clone()],
        }
    );
    assert!(engine.telemetry().outbound_composer_inflight);
    assert_eq!(
        engine.telemetry().active_llm_model.as_deref(),
        Some("gpt-6.2-sol")
    );

    iso_emit!(
        engine,
        OutboundComposeCompleted {
            batch_id: "batch-multi".into(),
            call_id: "compose-batch-multi".into(),
            model: Some("gpt-6.2-sol".into()),
            input_tokens: 210,
            output_tokens: 52,
            item_count: 2,
            output_preview: "Combined update for scout and hazy-trade.".into(),
        }
    );
    iso_emit!(
        engine,
        OutboundDelivered {
            batch_id: "batch-multi".into(),
            mode: "composed".into(),
            items: vec![item_a, item_b],
            composed: true,
            fallback_used: false,
            fallback_error: None,
            model: Some("gpt-6.2-sol".into()),
            input_tokens: 210,
            output_tokens: 52,
            message_id: "msg-a2".into(),
            seq: 2,
            lane: "bus_clarify".into(),
            project_id: None,
            burst_id: None,
            content: "Combined update for scout and hazy-trade.".into(),
            widgets: Vec::new(),
            telemetry: None,
        }
    );

    let after_multi = engine.render_scene();
    let composer_done = after_multi
        .primitives
        .iter()
        .find_map(|p| match p {
            anvil_iso::RenderPrimitive::ModelTag {
                id,
                model_label,
                status,
                ..
            } if id == "outbound_composer_model_tag" => Some((model_label.clone(), status.clone())),
            _ => None,
        })
        .unwrap();
    assert_eq!(composer_done, ("gpt-6.2-sol".into(), "completed".into()));
    assert!(
        after_multi
            .routes
            .iter()
            .any(|r| r.flow_kind == "bus_out" && r.short_badge.contains("2→1 · gpt-6.2-sol → a2"))
    );
}

#[test]
fn projects_keep_stable_floor_positions_and_tool_hook_animates_stack_updates() {
    let mut engine =
        IsoSceneEngine::new(DEFAULT_LIBRARY_JSON, None).expect("load embedded assets");

    for (id, name) in [
        ("hazy-trade", "Hazy Trade"),
        ("hazy-chat", "Hazy Chat"),
        ("scout", "HazyForge Scout"),
    ] {
        iso_emit!(
            engine,
            ProjectUpserted {
                project_id: id.into(),
                name: name.into(),
                summary: format!("{name} summary"),
                default_agent: "codex".into(),
            }
        );
    }

    let before = engine.render_scene();
    let labels_before: Vec<(&str, &str)> = before
        .nodes
        .iter()
        .filter(|n| n.node_id.starts_with("project:"))
        .map(|n| (n.node_id.as_str(), n.label.as_str()))
        .collect();
    assert_eq!(
        labels_before,
        vec![
            ("project:0", "HAZY-TRADE"),
            ("project:1", "HAZY-CHAT"),
            ("project:2", "SCOUT"),
        ]
    );

    // Touch project:2 (`scout`) and project:0 (`hazy-trade`) with tool hooks + work updates:
    // Physical floor slots A/B/C MUST NOT swap!
    iso_emit!(
        engine,
        ProjectToolCallStarted {
            call_id: "call-1".into(),
            tool_call_id: "tc-1".into(),
            burst_id: "b-1".into(),
            project_id: "scout".into(),
            tool_name: "add_todo".into(),
            arguments_summary: "title=\"Check Runner\", priority=5".into(),
        }
    );
    iso_emit!(
        engine,
        WorkQueued {
            project_id: "scout".into(),
            work_id: "wi-1".into(),
            title: "Check Runner".into(),
            priority: 5,
            agent_name: "codex".into(),
        }
    );
    iso_emit!(
        engine,
        ProjectToolCallCompleted {
            call_id: "call-1".into(),
            tool_call_id: "tc-1".into(),
            burst_id: "b-1".into(),
            project_id: "scout".into(),
            tool_name: "add_todo".into(),
            success: true,
            result_summary: "Queued wi-1 (p=5) on scout".into(),
        }
    );
    iso_emit!(
        engine,
        WorkAmended {
            project_id: "scout".into(),
            work_id: "wi-1".into(),
            title: "Check Runner Urgently".into(),
            priority: Some(10),
        }
    );

    let after = engine.render_scene();
    let labels_after: Vec<(&str, &str)> = after
        .nodes
        .iter()
        .filter(|n| n.node_id.starts_with("project:"))
        .map(|n| (n.node_id.as_str(), n.label.as_str()))
        .collect();
    assert_eq!(
        labels_after, labels_before,
        "activity on scout must never swap project floor slots A..C"
    );

    let hook_arc = after
        .routes
        .iter()
        .find(|r| r.flow_kind == "tool_hook" && r.project_id.as_deref() == Some("scout"))
        .expect("expected tool_hook arc on scout floor");
    assert_eq!(hook_arc.from_node_id, "project:2");
    assert_eq!(hook_arc.target_node_id, "project:2");
    assert!(hook_arc.short_badge.contains("tool · add_todo"));

    // Verify ALL 23 derived ProjectManagerTool capability cubes render on scout's Tool Deck
    // and that `add_todo` lit up solid while untouched tools stayed dormant dashed!
    let scout_tool_cubes: Vec<_> = after
        .primitives
        .iter()
        .filter_map(|p| match p {
            anvil_iso::RenderPrimitive::Box { id, dashed, h, .. }
                if id.starts_with("ptool_scout_") =>
            {
                Some((id.as_str(), *dashed, *h))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        scout_tool_cubes.len(),
        anvil_tools::ProjectManagerTool::ALL.len(),
        "Tool Deck must match #[derive(AnvilToolCatalog)] 1-to-1 with zero drift"
    );
    let add_cube = scout_tool_cubes
        .iter()
        .find(|(id, _, _)| *id == "ptool_scout_add_todo")
        .expect("ptool_scout_add_todo cube present");
    assert!(!add_cube.1 && add_cube.2 > 0.8, "called tool cube must be solid and elevated");
    let dormant_cube = scout_tool_cubes
        .iter()
        .find(|(id, _, _)| *id == "ptool_scout_abort_builder")
        .expect("ptool_scout_abort_builder cube present");
    assert!(dormant_cube.1 && dormant_cube.2 < 0.6, "uncalled tool cube stays dormant dashed");
}

#[test]
fn builder_station_property_steward_and_unsure_ask_factory_render_cleanly() {
    let mut engine =
        IsoSceneEngine::new(DEFAULT_LIBRARY_JSON, None).expect("load embedded assets");

    iso_emit!(
        engine,
        ProjectUpserted {
            project_id: "hazy-trade".into(),
            name: "Hazy Trade".into(),
            summary: "Rust trading engine".into(),
            default_agent: "pi".into(),
        }
    );
    iso_emit!(
        engine,
        ProjectPropertiesUpdated {
            project_id: "hazy-trade".into(),
            git_repo_state: "acquired".into(),
            worker_id: "local".into(),
            workspace_path: Some("/tmp/anvil-scratch/hazy-trade".into()),
            verified_git: true,
            preferred_harness: "pi".into(),
            preferred_model: "openai-codex/gpt-6.2-sol".into(),
            builder_paused: false,
        }
    );
    iso_emit!(
        engine,
        LeaseUpdated {
            project_id: "hazy-trade".into(),
            lease_id: "lease-ht-1".into(),
            stack_revision: 3,
            claimed_work_ids: vec!["wi-1".into()],
            state: "active".into(),
            negotiation_round: 0,
            note: Some("Dispatched via prompt".into()),
        }
    );
    iso_emit!(
        engine,
        FeederDispatched {
            project_id: "hazy-trade".into(),
            worker_id: "local".into(),
            harness: "pi".into(),
            model: "openai-codex/gpt-6.2-sol".into(),
            mode: "prompt".into(),
            work_ids: vec!["wi-1".into()],
            prompt_preview: "Initialize Rust crate and add OHLCV struct".into(),
            disposition: "started".into(),
        }
    );
    iso_emit!(
        engine,
        BuilderToolActivity {
            project_id: "hazy-trade".into(),
            thread_id: "pi-sess-1".into(),
            tool_call_id: "tc-1".into(),
            tool_name: "bash".into(),
            phase: "started".into(),
            is_error: false,
            summary: "cargo init".into(),
        }
    );
    iso_emit!(
        engine,
        BuilderCheckpointReceived {
            project_id: "hazy-trade".into(),
            worker_id: "local".into(),
            harness: "pi".into(),
            reason: "agent_settled".into(),
            delta_preview: "pi: Created Cargo.toml and tests pass.".into(),
        }
    );
    // Also exercise ? Lookback / Ask LLM factory while calling
    iso_emit!(
        engine,
        ClauseRouted {
            burst_id: "b-ask".into(),
            clause_index: 0,
            lane: "unsure".into(),
            project_id: None,
            work_id: None,
            priority: 0,
            intent: "question".into(),
            title: "Clarify project".into(),
            directive: "add dark mode".into(),
            reasoning: "Ambiguous target".into(),
            action_summary: "Routed to ? lane".into(),
        }
    );
    iso_emit!(
        engine,
        ResponderStarted {
            call_id: "call-ask-1".into(),
            burst_id: "b-ask".into(),
            lane: "unsure".into(),
            project_id: None,
            model: Some("gpt-6.2-sol".into()),
            uses_global_context: true,
            input_preview: "add dark mode".into(),
            context_preview: "hazy-trade".into(),
        }
    );

    let scene = engine.render_scene();
    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Box { id, face_label, .. }
                if id == "pprop_git_hazy-trade" && face_label.as_deref() == Some("git✓")
        )),
        "expected green git✓ Property Steward badge on hazy-trade"
    );
    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Box { id, face_label, .. }
                if id == "pbuilder_lease_hazy-trade" && face_label.as_deref() == Some("L:wi-1")
        )),
        "expected StackLease badge L:wi-1 on hazy-trade Protocol Bridge"
    );
    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Box { id, .. }
                if id == "pbridge_contract_hazy-trade"
        )),
        "expected stack-contract.md slab on hazy-trade Protocol Bridge"
    );
    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Box { id, face_label, .. }
                if id == "pbuilder_ws_hazy-trade" && face_label.as_deref() == Some("git ws")
        )),
        "expected git ws block on hazy-trade Builder Station"
    );
    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::ModelTag { id, model_label, .. }
                if id == "pbuilder_model_tag_hazy-trade" && model_label == "pi · gpt-6.2-sol"
        )),
        "expected pi · gpt-6.2-sol Builder ModelTag on hazy-trade"
    );
    assert!(
        scene.routes.iter().any(|r| r.flow_kind == "feeder"),
        "expected Project AI -> Builder feeder arc"
    );
    assert!(
        scene.routes.iter().any(|r| r.flow_kind == "checkpoint"),
        "expected Builder -> Project AI checkpoint arc"
    );
    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Connector { id, animated: true, .. }
                if id == "conn_lane_unsure_in_to_model"
        )),
        "expected active in -> model wire on ? Lookback Ask AI building while calling"
    );
}

#[test]
fn mini_harness_factories_render_macro_driven_tool_boards_and_animate_live_hooks() {
    let mut engine =
        IsoSceneEngine::new(DEFAULT_LIBRARY_JSON, None).expect("load embedded assets");

    // 1. Even at idle, all 4 always-visible mini factories (Categorizer, General Q, ? Lookback, Outbound Composer)
    // render their exact #[derive(AnvilToolCatalog)] boards + honest `0 tools` dashed slots.
    let idle = engine.render_scene();
    assert!(
        idle.nodes.iter().any(|n| n.node_id == "lane_unsure"),
        "expected ? Lookback AI building (`lane_unsure`) to be visible from the start at idle"
    );
    assert!(
        idle.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::ModelTag { id, status, .. }
                if id == "lane_unsure_ai_model_tag" && status == "idle"
        )),
        "expected idle ModelTag on ? Lookback AI building at startup"
    );
    for factory in [
        anvil_tools::HarnessFactoryId::Categorizer,
        anvil_tools::HarnessFactoryId::GeneralQ,
        anvil_tools::HarnessFactoryId::Lookback,
        anvil_tools::HarnessFactoryId::OutboundComposer,
    ] {
        let fkey = factory.as_str();
        assert!(
            idle.primitives.iter().any(|p| matches!(
                p,
                anvil_iso::RenderPrimitive::Box { id, .. } if id == &format!("ftool_deck_{fkey}")
            )),
            "missing tool board deck for mini factory `{fkey}`"
        );
        assert!(
            idle.primitives.iter().any(|p| matches!(
                p,
                anvil_iso::RenderPrimitive::Box { id, dashed: true, face_label, .. }
                    if id == &format!("ftool_{fkey}__no_tools")
                        && face_label.as_deref() == Some("0 tools")
            )),
            "missing honest `0 tools` slot on mini factory `{fkey}`"
        );
        for def in factory.catalog() {
            let expected_id = format!("ftool_{fkey}_{}", def.name);
            assert!(
                idle.primitives.iter().any(|p| matches!(
                    p,
                    anvil_iso::RenderPrimitive::Box { id, dashed: true, .. } if id == &expected_id
                )),
                "missing idle catalog cube `{expected_id}` on mini factory `{fkey}`"
            );
        }
    }

    // 2. Fire a real `JsonSchemaHook` capability call on Categorizer: cube pops tall orange with live wire!
    iso_emit!(
        engine,
        FactoryCapabilityStarted {
            factory_id: "categorizer".into(),
            call_id: "cat-b1".into(),
            invocation_id: "cat-b1:anvil_cut_burst:t1".into(),
            capability_name: "anvil_cut_burst".into(),
            capability_kind: "hook".into(),
            arguments_summary: "turn 1 · 1 msg · 0 tool(s) · strict JSON schema".into(),
        }
    );
    let calling = engine.render_scene();
    assert!(
        calling.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Box { id, dashed: false, h, anim: anvil_iso::AnimHint::PulseActive, .. }
                if id == "ftool_categorizer_anvil_cut_burst" && *h > 1.2
        )),
        "active Categorizer JsonSchemaHook cube must pop elevated orange pulsing"
    );
    assert!(
        calling.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Connector { id, animated: true, .. }
                if id == "conn_llm_to_ftool_categorizer_anvil_cut_burst"
        )),
        "expected animated orange wire from Categorizer LLM box to active JsonSchemaHook cube"
    );

    // 3. Complete Categorizer hook + trigger `? Lookback` capability so all 4 mini boards are exercised!
    iso_emit!(
        engine,
        FactoryCapabilityCompleted {
            factory_id: "categorizer".into(),
            call_id: "cat-b1".into(),
            invocation_id: "cat-b1:anvil_cut_burst:t1".into(),
            capability_name: "anvil_cut_burst".into(),
            capability_kind: "hook".into(),
            success: true,
            result_summary: "gpt-6.2-sol · EndTurn (420 in / 85 out)".into(),
        }
    );
    iso_emit!(
        engine,
        FactoryCapabilityStarted {
            factory_id: "lookback".into(),
            call_id: "ask-b1".into(),
            invocation_id: "ask-b1:clarify_turn:t1".into(),
            capability_name: "clarify_turn".into(),
            capability_kind: "hook".into(),
            arguments_summary: "turn 1 · 1 msg · 0 tool(s)".into(),
        }
    );
    let done = engine.render_scene();
    assert!(
        done.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Box { id, dashed: false, anim: anvil_iso::AnimHint::DropIn, .. }
                if id == "ftool_categorizer_anvil_cut_burst"
        )),
        "completed Categorizer hook cube should settle solid DropIn green"
    );
    assert!(
        done.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Box { id, .. } if id == "ftool_deck_lookback"
        )),
        "expected ? Lookback mini factory tool board deck"
    );
    assert!(
        done.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Box { id, dashed: false, anim: anvil_iso::AnimHint::PulseActive, .. }
                if id == "ftool_lookback_clarify_turn"
        )),
        "expected ? Lookback clarify_turn cube pulsing while active"
    );
}

#[test]
fn filesystem_island_renders_tree_folding_badges_edit_beams_and_toggle() {
    let mut engine =
        IsoSceneEngine::new(DEFAULT_LIBRARY_JSON, None).expect("load embedded assets");

    iso_emit!(
        engine,
        ProjectUpserted {
            project_id: "pulsecheck".into(),
            name: "Pulsecheck".into(),
            summary: "CLI health checker".into(),
            default_agent: "codex".into(),
        }
    );

    // Before git_repo is bound, NO filesystem island should render.
    let unbound = engine.render_scene();
    assert!(
        !unbound.nodes.iter().any(|n| n.node_id == "fs:pulsecheck"),
        "FS island must not appear until folder/git is bound"
    );

    // Bind git workspace + emit tree snapshot + harness file edit!
    iso_emit!(
        engine,
        ProjectPropertiesUpdated {
            project_id: "pulsecheck".into(),
            git_repo_state: "acquired".into(),
            worker_id: "local".into(),
            workspace_path: Some("/tmp/anvil-agents-studio/workspaces/pulsecheck".into()),
            verified_git: true,
            preferred_harness: "codex".into(),
            preferred_model: "gpt-6.2-sol".into(),
            builder_paused: false,
        }
    );
    iso_emit!(
        engine,
        WorkspaceTreeSnapshot {
            project_id: "pulsecheck".into(),
            workspace_path: "/tmp/anvil-agents-studio/workspaces/pulsecheck".into(),
            entries: vec![
                anvil_iso::FsTreeEntryViz {
                    path: "src".into(),
                    is_dir: true,
                    status: "clean".into(),
                    added_lines: 0,
                    removed_lines: 0,
                },
                anvil_iso::FsTreeEntryViz {
                    path: "src/main.rs".into(),
                    is_dir: false,
                    status: "clean".into(),
                    added_lines: 0,
                    removed_lines: 0,
                },
                anvil_iso::FsTreeEntryViz {
                    path: "Cargo.toml".into(),
                    is_dir: false,
                    status: "clean".into(),
                    added_lines: 0,
                    removed_lines: 0,
                },
            ],
        }
    );
    iso_emit!(
        engine,
        WorkspaceFileEdited {
            project_id: "pulsecheck".into(),
            harness: "codex".into(),
            tool_name: "file_change".into(),
            paths: vec!["src/main.rs".into()],
            statuses: vec!["modified".into()],
            added_lines: 18,
            removed_lines: 4,
            diff_previews: vec![anvil_iso::FileDiffPreviewViz {
                path: "src/main.rs".into(),
                status: "modified".into(),
                added_lines: 18,
                removed_lines: 4,
                unified_diff: "@@ -1,3 +1,5 @@\n+fn main() {}\n".into(),
            }],
        }
    );

    let open_scene = engine.render_scene();
    assert!(open_scene.show_fs_tree);
    assert!(open_scene.nodes.iter().any(|n| n.node_id == "fs:pulsecheck"));
    assert!(
        open_scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::IsoActionChip { action, .. } if action == "fs_unfold_all"
        )),
        "expected on-iso Unfold All chip"
    );
    assert!(
        open_scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::IsoActionChip { action, .. } if action == "fs_fold_all"
        )),
        "expected on-iso Fold All chip"
    );
    assert!(
        open_scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::FsNode { path, is_dir: false, status, .. }
                if path == "src/main.rs" && status == "modified"
        )),
        "expected src/main.rs FsNode marked modified"
    );
    assert!(
        open_scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::FileEditBeam { path, .. } if path == "src/main.rs"
        )),
        "expected animated FileEditBeam targeting src/main.rs"
    );
    assert!(engine.fs_diff_preview("pulsecheck", "src/main.rs").is_some());

    // Fold `src` -> `src/main.rs` hides, folded folder gets notification badge `1 Δ`,
    // and the FileEditBeam retargets to the visible folded `src` folder!
    engine.toggle_fs_folder("pulsecheck", "src");
    let folded_scene = engine.render_scene();
    assert!(
        !folded_scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::FsNode { path, .. } if path == "src/main.rs"
        )),
        "src/main.rs must collapse when src is folded"
    );
    assert!(
        folded_scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::IsoBadge { text, pulse: true, .. } if text == "1 Δ"
        )),
        "folded src folder must show pulsing notification badge `1 Δ`"
    );
    assert!(
        folded_scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::FileEditBeam { path, .. } if path == "src/main.rs"
        )),
        "FileEditBeam should still emit targeting the visible folded ancestor"
    );

    // Unfold All restores src/main.rs
    engine.set_fs_fold_all("pulsecheck", false);
    let unfolded = engine.render_scene();
    assert!(
        unfolded.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::FsNode { path, .. } if path == "src/main.rs"
        )),
        "Unfold All must expand src/main.rs again"
    );

    // App-level toggle hides FS island completely
    engine.set_show_fs_tree(false);
    let hidden = engine.render_scene();
    assert!(!hidden.show_fs_tree);
    assert!(!hidden.nodes.iter().any(|n| n.node_id == "fs:pulsecheck"));
}

#[test]
fn categorizer_conveyor_splitter_routes_mixed_batch_to_exact_docks_with_non_color_cues() {
    let mut engine =
        IsoSceneEngine::new(DEFAULT_LIBRARY_JSON, None).expect("load embedded assets");

    // 1. Even on a 100% idle floor, trunk, deterministic splitter, Q/?/fluff/proj belts & docks are visible.
    let idle = engine.render_scene();
    assert!(idle.nodes.iter().any(|n| n.node_id == "router_splitter"));
    for expected_belt in [
        "belt_cat_out",
        "belt_branch_q",
        "belt_branch_unsure",
        "belt_branch_fluff",
        "belt_branch_proj_trunk",
    ] {
        assert!(
            idle.primitives.iter().any(|p| matches!(
                p,
                anvil_iso::RenderPrimitive::BeltRun { id, .. } if id == expected_belt
            )),
            "expected always-visible BeltRun `{expected_belt}` at idle"
        );
    }
    assert!(
        idle.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::SplitterHub { id, exits, .. }
                if id == "router_splitter_hub" && exits.len() == 4
        )),
        "expected deterministic 4-exit SplitterHub at idle"
    );
    assert!(
        idle.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::PortDock { id, role, .. }
                if id == "cat_out_dock" && role == "output"
        )),
        "expected Categorizer output dock at idle"
    );

    // 2. Register Project A (`pulsecheck`), then fire a mixed 5-clause burst hitting ALL branches,
    //    including `new_project` for `notes-cli` BEFORE `ProjectUpserted` arrives!
    iso_emit!(
        engine,
        ProjectUpserted {
            project_id: "pulsecheck".into(),
            name: "Pulsecheck".into(),
            summary: "Rust CLI".into(),
            default_agent: "codex".into(),
        }
    );
    iso_emit!(
        engine,
        BurstCategorized {
            burst_id: "b-mix".into(),
            model: "gpt-6.2-sol".into(),
            clause_count: 5,
            input_tokens: 400,
            output_tokens: 180,
        }
    );
    for (idx, lane, pid, intent, title) in [
        (0, "general", None, "status_check", "List stacks"),
        (1, "unsure", None, "new_work", "Tweak timeout on other service"),
        (2, "project", Some("pulsecheck"), "new_work", "Exit code 2 on bad line"),
        (3, "new_project", Some("notes-cli"), "new_work", "Create notes-cli"),
        (4, "fluff", None, "fluff", "thanks!"),
    ] {
        iso_emit!(
            engine,
            ClauseRouted {
                burst_id: "b-mix".into(),
                clause_index: idx,
                lane: lane.into(),
                project_id: pid.map(str::to_string),
                work_id: None,
                priority: 0,
                intent: intent.into(),
                title: title.into(),
                directive: title.into(),
                reasoning: "mixed batch test".into(),
                action_summary: format!("routed {lane}"),
            }
        );
    }

    let mixed = engine.render_scene();
    let parcels: Vec<_> = mixed
        .primitives
        .iter()
        .filter_map(|p| match p {
            anvil_iso::RenderPrimitive::ConveyorParcel {
                clause_index,
                target_node_id,
                exit_id,
                shape,
                glyph,
                path,
                splitter_waypoint_index,
                ..
            } => Some((
                *clause_index,
                target_node_id.as_str(),
                exit_id.as_str(),
                *shape,
                glyph.as_str(),
                path.len(),
                *splitter_waypoint_index,
            )),
            _ => None,
        })
        .collect();

    assert_eq!(parcels.len(), 5, "all 5 mixed-batch clauses must emit ConveyorParcels");
    assert_eq!(parcels[0].1, "lane_q");
    assert_eq!(parcels[0].2, "exit_general");
    assert_eq!(parcels[0].3, anvil_iso::ParcelShape::Pill);
    assert_eq!(parcels[0].4, "Q");
    assert!(parcels[0].5 > parcels[0].6 + 1);

    assert_eq!(parcels[1].1, "lane_unsure");
    assert_eq!(parcels[1].2, "exit_unsure");
    assert_eq!(parcels[1].3, anvil_iso::ParcelShape::Parcel);
    assert_eq!(parcels[1].4, "?");

    assert_eq!(parcels[2].1, "project:0");
    assert_eq!(parcels[2].2, "exit_project");
    assert_eq!(parcels[2].3, anvil_iso::ParcelShape::Ticket);
    assert_eq!(parcels[2].4, "A");

    // Even BEFORE ProjectUpserted arrives, new_project `notes-cli` resolves to reserved slot `project:1` (NOT `global`)!
    assert_eq!(parcels[3].1, "project:1");
    assert_eq!(parcels[3].2, "exit_project");
    assert_eq!(parcels[3].3, anvil_iso::ParcelShape::Ticket);
    assert_eq!(parcels[3].4, "+B");

    assert_eq!(parcels[4].1, "fluff_bin");
    assert_eq!(parcels[4].2, "exit_fluff");
    assert_eq!(parcels[4].3, anvil_iso::ParcelShape::Chip);
    assert_eq!(parcels[4].4, "⊘");

    // Dedicated green LLM boxes must still be idle until ResponderStarted fires!
    assert!(mixed.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::ModelTag { id, status, .. }
            if id == "lane_q_ai_model_tag" && status == "idle"
    )));
    assert!(mixed.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::ModelTag { id, status, .. }
            if id == "lane_unsure_ai_model_tag" && status == "idle"
    )));

    // 3. Drag-snapping `lane_q` dynamically moves `belt_branch_q` endpoint with zero detachment!
    let before_q_end = mixed
        .primitives
        .iter()
        .find_map(|p| match p {
            anvil_iso::RenderPrimitive::BeltRun { id, waypoints, .. } if id == "belt_branch_q" => {
                waypoints.last().copied()
            }
            _ => None,
        })
        .expect("belt_branch_q exists");
    engine.snap_node_delta("lane_q", 42.0, 24.0);
    let moved = engine.render_scene();
    let after_q_end = moved
        .primitives
        .iter()
        .find_map(|p| match p {
            anvil_iso::RenderPrimitive::BeltRun { id, waypoints, .. } if id == "belt_branch_q" => {
                waypoints.last().copied()
            }
            _ => None,
        })
        .expect("belt_branch_q exists after drag");
    assert_ne!(before_q_end, after_q_end, "dragged node must keep branch belt attached");
}

#[test]
fn procedural_belt_router_avoids_all_buildings_and_auto_extends_for_five_projects() {
    let mut engine =
        IsoSceneEngine::new(DEFAULT_LIBRARY_JSON, None).expect("load embedded assets");

    // Register 5 projects — procedural router must automatically extend the shared Project Spine
    // to all 5 project input docks without clipping through any building!
    for (i, name) in [
        "pulsecheck",
        "notes-cli",
        "hazy-trade",
        "anvil-docs",
        "mesh-watch",
    ]
    .iter()
    .enumerate()
    {
        iso_emit!(
            engine,
            ProjectUpserted {
                project_id: (*name).into(),
                name: (*name).into(),
                summary: format!("Project #{i}"),
                default_agent: "codex".into(),
            }
        );
        iso_emit!(
            engine,
            ClauseRouted {
                burst_id: "b-ext".into(),
                clause_index: i,
                lane: "project".into(),
                project_id: Some((*name).into()),
                work_id: None,
                priority: 0,
                intent: "new_work".into(),
                title: format!("Task on {name}"),
                directive: format!("Build on {name}"),
                reasoning: "auto extension test".into(),
                action_summary: format!("routed to {name}"),
            }
        );
    }

    let scene = engine.render_scene();

    // Verify ALL belts on the default 5-project floor plan are 100% planar (0 forced bridges / crossings)!
    for prim in &scene.primitives {
        if let anvil_iso::RenderPrimitive::BeltRun { id, waypoints, .. } = prim {
            assert!(
                waypoints.iter().all(|w| w.z <= 0.1),
                "default floor belt `{id}` unexpectedly required a crossing bridge: {waypoints:?}"
            );
        }
    }

    // All 5 project belts AND 5 ConveyorParcels must exist and connect cleanly!
    for pidx in 0..5 {
        let expected_belt = format!("belt_branch_proj_{pidx}");
        let belt = scene.primitives.iter().find_map(|p| match p {
            anvil_iso::RenderPrimitive::BeltRun { id, waypoints, .. } if id == &expected_belt => {
                Some(waypoints)
            }
            _ => None,
        });
        let waypoints = belt.unwrap_or_else(|| panic!("missing auto-extended `{expected_belt}`"));
        assert!(waypoints.len() >= 2, "{expected_belt} must have >= 2 waypoints");

        // Verify no interior belt point slices through any building pad (except tiny terminal dock throat).
        for seg in waypoints.windows(2) {
            let a = seg[0];
            let b = seg[1];
            let len = ((b.x - a.x).powi(2) + (b.y - a.y).powi(2)).sqrt();
            let samples = (len.ceil() as usize).max(2);
            for s in 1..samples {
                let u = s as f64 / samples as f64;
                let px = a.x + (b.x - a.x) * u;
                let py = a.y + (b.y - a.y) * u;
                for node in &scene.nodes {
                    if node.node_id == "router_splitter" {
                        continue;
                    }
                    let strict_inside = px > node.anchor.x + 0.4
                        && px < node.anchor.x + node.width - 0.4
                        && py > node.anchor.y + 0.4
                        && py < node.anchor.y + node.depth - 0.4;
                    assert!(
                        !strict_inside,
                        "procedural belt `{expected_belt}` clipped through building `{}` at ({px:.1}, {py:.1})",
                        node.node_id
                    );
                }
            }
        }
    }

    // Every project parcel (including project #4 / slot 4 = "E") must ride on top of its auto-extended belt!
    let parcel_4 = scene
        .primitives
        .iter()
        .find_map(|p| match p {
            anvil_iso::RenderPrimitive::ConveyorParcel {
                clause_index: 4,
                target_node_id,
                glyph,
                path,
                ..
            } => Some((target_node_id.as_str(), glyph.as_str(), path.clone())),
            _ => None,
        })
        .expect("expected 5th project parcel");
    assert_eq!(parcel_4.0, "project:4");
    assert_eq!(parcel_4.1, "E");
    assert!(
        parcel_4.2.iter().all(|pt| pt.z >= anvil_iso::BELT_SURFACE_Z_OFFSET - 1e-4),
        "parcel must ride strictly on top of belt surface"
    );

    // Drag `fluff_bin` directly east into the `?` corridor and verify `belt_branch_unsure` detours cleanly!
    engine.snap_node_delta("fluff_bin", 120.0, 70.0);
    let rerouted = engine.render_scene();
    let moved_bin = rerouted
        .nodes
        .iter()
        .find(|n| n.node_id == "fluff_bin")
        .unwrap();
    let unsure_belt = rerouted
        .primitives
        .iter()
        .find_map(|p| match p {
            anvil_iso::RenderPrimitive::BeltRun { id, waypoints, .. }
                if id == "belt_branch_unsure" =>
            {
                Some(waypoints)
            }
            _ => None,
        })
        .expect("belt_branch_unsure exists after drag");
    for seg in unsure_belt.windows(2) {
        let a = seg[0];
        let b = seg[1];
        let len = ((b.x - a.x).powi(2) + (b.y - a.y).powi(2)).sqrt();
        let samples = (len.ceil() as usize).max(2);
        for s in 1..samples {
            let u = s as f64 / samples as f64;
            let px = a.x + (b.x - a.x) * u;
            let py = a.y + (b.y - a.y) * u;
            let inside = px > moved_bin.anchor.x + 0.4
                && px < moved_bin.anchor.x + moved_bin.width - 0.4
                && py > moved_bin.anchor.y + 0.4
                && py < moved_bin.anchor.y + moved_bin.depth - 0.4;
            assert!(
                !inside,
                "belt_branch_unsure must detour around moved fluff_bin at ({px:.1}, {py:.1})"
            );
        }
    }
}

#[test]
fn grouped_objects_track_true_aggregate_bounds_and_new_spawns_never_start_overlapped() {
    let mut engine =
        IsoSceneEngine::new(DEFAULT_LIBRARY_JSON, None).expect("load embedded assets");

    // 1. Spawn project:0 (`alpha`) + attach a wide, deeply nested 20-file FS island that expands
    //    into x = 66..85 (overlapping where project:2's default slot at x = 84 would normally start!).
    iso_emit!(
        engine,
        ProjectUpserted {
            project_id: "alpha".into(),
            name: "Alpha".into(),
            summary: "First project".into(),
            default_agent: "codex".into(),
        }
    );
    let mut entries = Vec::new();
    for i in 0..20 {
        entries.push(anvil_iso::FsTreeEntryViz {
            path: format!("src/deep/nested/module_{i}/file_{i}.rs"),
            is_dir: false,
            status: if i % 4 == 0 { "modified".into() } else { "clean".into() },
            added_lines: i as u32,
            removed_lines: 0,
        });
    }
    iso_emit!(
        engine,
        WorkspaceTreeSnapshot {
            project_id: "alpha".into(),
            workspace_path: "/tmp/alpha".into(),
            entries: entries,
        }
    );

    // 2. Spawn projects 1..4 (`beta`, `gamma`, `delta`, `epsilon`) + another FS island on `beta`!
    for (id, name) in [
        ("beta", "Beta"),
        ("gamma", "Gamma"),
        ("delta", "Delta"),
        ("epsilon", "Epsilon"),
    ] {
        iso_emit!(
            engine,
            ProjectUpserted {
                project_id: id.into(),
                name: name.into(),
                summary: format!("Project {name}"),
                default_agent: "codex".into(),
            }
        );
    }
    iso_emit!(
        engine,
        WorkspaceTreeSnapshot {
            project_id: "beta".into(),
            workspace_path: "/tmp/beta".into(),
            entries: (0..12)
                .map(|i| anvil_iso::FsTreeEntryViz {
                    path: format!("pkg/sub/item_{i}.rs"),
                    is_dir: false,
                    status: "clean".into(),
                    added_lines: 0,
                    removed_lines: 0,
                })
                .collect(),
        }
    );

    let scene = engine.render_scene();

    // Verify EVERY grouped object's `.bounds` encloses ALL structural primitives belonging to its `node_id`!
    for prim in &scene.primitives {
        if let Some((nid, pb)) = anvil_iso::structural_primitive_bounds(prim)
            && let Some(node) = scene.nodes.iter().find(|n| n.node_id == nid)
        {
            assert!(
                pb.min_x >= node.bounds.min_x - 1e-4
                    && pb.max_x <= node.bounds.max_x + 1e-4
                    && pb.min_y >= node.bounds.min_y - 1e-4
                    && pb.max_y <= node.bounds.max_y + 1e-4
                    && pb.max_z <= node.bounds.max_z + 1e-4,
                "node `{nid}` bounds {:?} failed to enclose structural primitive bounds {:?}",
                node.bounds,
                pb
            );
        }
    }

    // Specifically verify `belt` encloses `cat_out_dock` (+17.2) and `project:0` encloses `p_in_dock` (-2.1)!
    let belt_node = scene.nodes.iter().find(|n| n.node_id == "belt").unwrap();
    assert!(
        belt_node.bounds.max_x >= belt_node.anchor.x + 17.1,
        "belt bounds must include cat_out_dock, got {:?}",
        belt_node.bounds
    );
    let p0_node = scene.nodes.iter().find(|n| n.node_id == "project:0").unwrap();
    assert!(
        p0_node.bounds.min_x <= p0_node.anchor.x - 2.0,
        "project:0 bounds must include protruding p_in_dock, got {:?}",
        p0_node.bounds
    );

    // Verify ZERO pairwise overlap across ALL 16 grouped objects (9 core + 5 projects + 2 large FS islands)!
    for i in 0..scene.nodes.len() {
        for j in (i + 1)..scene.nodes.len() {
            let a = &scene.nodes[i];
            let b = &scene.nodes[j];
            assert!(
                !a.bounds.intersects_xy(&b.bounds, 0.0),
                "grouped objects `{}` ({:?}) and `{}` ({:?}) started overlapped!",
                a.node_id,
                a.bounds,
                b.node_id,
                b.bounds
            );
        }
    }

    // 3. Now test dragging a core building (`global`) right onto `project:0`'s default slot (48, 2)
    //    BEFORE any project exists — newly spawned `project:0` MUST NOT overlap the dragged `global`!
    engine.reset_state();
    let global_before = *engine.node_anchors().get("global").unwrap(); // (48, -17)
    // Move `global` from (48, -17) down to (48, 2) (dy = +19 cells)
    let from_s = global_before.project_from(anvil_iso::WORLD_ORIGIN);
    let to_s = anvil_iso::IsoCoord::new(48.0, 2.0, 0.0).project_from(anvil_iso::WORLD_ORIGIN);
    engine.snap_node_delta("global", to_s.x - from_s.x, to_s.y - from_s.y);

    iso_emit!(
        engine,
        ProjectUpserted {
            project_id: "fresh".into(),
            name: "Fresh".into(),
            summary: "Spawned after global moved into default slot".into(),
            default_agent: "codex".into(),
        }
    );
    let after_drag_spawn = engine.render_scene();
    let moved_global = after_drag_spawn
        .nodes
        .iter()
        .find(|n| n.node_id == "global")
        .unwrap();
    let fresh_proj = after_drag_spawn
        .nodes
        .iter()
        .find(|n| n.node_id == "project:0")
        .unwrap();
    assert!(
        !fresh_proj.bounds.intersects_xy(&moved_global.bounds, 0.0),
        "newly spawned project:0 ({:?}) must not start overlapped with dragged global ({:?})",
        fresh_proj.bounds,
        moved_global.bounds
    );
}

fn assert_unique_ids(elements: &[Value]) {
    let mut seen = HashSet::new();
    for el in elements {
        let id = el
            .get("id")
            .and_then(Value::as_str)
            .expect("every Excalidraw element has string id");
        assert!(seen.insert(id.to_string()), "duplicate element id '{id}'");
    }
}
