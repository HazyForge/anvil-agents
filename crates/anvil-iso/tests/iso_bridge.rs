use std::collections::HashSet;

use anvil_iso::{
    BehaviorOp, BurstFlushReason, IsoCoord, IsoPart,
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
fn iso_part_macro_catalog_contains_all_82_typed_parts() {
    let _engine = IsoSceneEngine::new();
    assert_eq!(IsoPart::catalog().len(), 82);
    let mut ids = HashSet::new();
    for entry in IsoPart::catalog() {
        assert!(ids.insert(entry.id), "duplicate part id {}", entry.id);
    }
}

#[test]
fn procedural_houdini_mode_grows_stacks_slices_cutoffs_and_snaps_dragged_nodes() {
    let mut engine = IsoSceneEngine::new();
    assert_eq!(engine.mode(), SceneMode::ProceduralGrid);

    // Burst 1: two messages arrive, then cut off by quiet_window.
    iso_emit!(
        engine,
        MessageStored {
            seq: 1,
            id: "msg-1".into(),
            sender: "user".into(),
            content: "redesign hazy chat".into(),
            source_surface: Some("studio".into()),
            origin_node: Some("node-local".into()),
            destination: None,
            bypasses_burst_crate: false,
            already_flushed: false,
            reply_context: None,
        }
    );
    iso_emit!(
        engine,
        MessageStored {
            seq: 2,
            id: "msg-2".into(),
            sender: "user".into(),
            content: "actually use rust gpu".into(),
            source_surface: Some("cli".into()),
            origin_node: Some("node-local".into()),
            destination: None,
            bypasses_burst_crate: false,
            already_flushed: false,
            reply_context: None,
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
            source_surface: Some("mobile".into()),
            origin_node: Some("node-local".into()),
            destination: None,
            bypasses_burst_crate: false,
            already_flushed: false,
            reply_context: None,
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
            content: String::new(),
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

    // 1. Dragging the `history` node by a noisy screen offset snaps cleanly onto the iso lattice!
    let before = *engine.node_anchors().get("history").unwrap();
    let delta = IsoCoord::new(3.2, -1.8, 0.0).to_screen_delta();
    let snapped = engine
        .snap_node_delta("history", delta.x, delta.y)
        .expect("history node exists");
    assert_eq!(snapped, IsoCoord::new(before.x + 3.0, before.y - 2.0, 0.0));
    assert!(engine.render_graph_macro_source().contains("\"history\""));

    // 2. Dynamic rule reassignment: swap WorkCancelled DropToBin part from Struck -> Yeet!
    let mut rule = engine
        .rules()
        .find(VizEventKind::WorkCancelled, BehaviorOp::DropToBin)
        .expect("cancel rule exists")
        .clone();
    rule.part = IsoPart::Yeet;
    engine.set_rule(rule);
    assert!(engine.rules().render_macro_source().contains("Yeet"));

    // 3. Houdini RenderScene IR carries coupled History + Burst Crate, procedural belt, cutoff planes, and hover inspect metadata!
    let rs = engine.render_scene();
    assert!(rs.nodes.iter().any(|n| n.node_id == "history"));
    assert!(rs.nodes.iter().any(|n| n.node_id == "belt"));
    assert!(rs.nodes.iter().any(|n| n.node_id == "project:0"));
    assert!(rs.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, node_id, .. }
            if id == "ingress_floor" && node_id == "history"
    )));
    assert!(rs.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::BeltRun { id, route_key, .. }
            if id == "belt_history_to_cat" && route_key == "burst_in"
    )));
    assert!(rs.primitives.iter().any(|p| matches!(p, anvil_iso::RenderPrimitive::CutoffPlane { .. })));

    // 4. Standalone `.excalidraw` v2 export is generated straight from live RenderScene with unique element IDs.
    let doc = engine.export_excalidraw_document();
    assert_eq!(doc.get("type").and_then(Value::as_str), Some("excalidraw"));
    assert_eq!(doc.get("version").and_then(Value::as_u64), Some(2));
    let exported_elems = doc
        .get("elements")
        .and_then(Value::as_array)
        .expect("elements array");
    assert!(exported_elems.len() > 50, "expected rich exported factory elements");
    assert_unique_ids(exported_elems);
}

#[test]
fn llm_buildings_track_real_model_unknown_fallback_and_answer_out_flow() {
    let mut engine =
        IsoSceneEngine::new();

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
        IsoSceneEngine::new();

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
            destination: None,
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
            destination: None,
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
        IsoSceneEngine::new();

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
        IsoSceneEngine::new();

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
            desired_worktree_limit: 2,
        }
    );
    iso_emit!(
        engine,
        LeaseUpdated {
            project_id: "hazy-trade".into(),
            lease_id: "lease-ht-1".into(),
            harness: "pi".into(),
            worker_id: "local".into(),
            thread_id: "pi-hazy-trade".into(),
            stack_revision: 3,
            claimed_work_ids: vec!["wi-1".into()],
            state: "active".into(),
            negotiation_round: 0,
            role: None,
            owned_paths: Vec::new(),
            worktree_path: None,
            access: "read_write".into(),
            skills: Vec::new(),
            context_policy: "project_only".into(),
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
            requested_model: None,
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
        IsoSceneEngine::new();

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
        IsoSceneEngine::new();

    iso_emit!(
        engine,
        ProjectUpserted {
            project_id: "pulsecheck".into(),
            name: "Pulsecheck".into(),
            summary: "CLI health checker".into(),
            default_agent: "codex".into(),
        }
    );

    // Before git_repo is bound, NO node platform island should render.
    let unbound = engine.render_scene();
    assert!(
        !unbound.nodes.iter().any(|n| n.node_id.starts_with("fs:pulsecheck")),
        "Node platform island must not appear until folder/git is bound"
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
            desired_worktree_limit: 2,
        }
    );
    iso_emit!(
        engine,
        WorkspaceTreeSnapshot {
            project_id: "pulsecheck".into(),
            worker_id: Some("local".into()),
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
            worker_id: Some("local".into()),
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
    assert!(open_scene.nodes.iter().any(|n| n.node_id == "fs:pulsecheck@local"));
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

    // App-level toggle hides FS tree & worktree rows while keeping Node Platform + mounted worker visible!
    engine.set_show_fs_tree(false);
    let hidden = engine.render_scene();
    assert!(!hidden.show_fs_tree);
    assert!(hidden.nodes.iter().any(|n| n.node_id == "fs:pulsecheck@local"));
    assert!(
        !hidden.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::FsNode { .. } | anvil_iso::RenderPrimitive::WorktreeNode { .. }
        )),
        "toggling show_fs_tree OFF must hide FS tree and worktree rows"
    );
    assert!(
        hidden.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Box { id, node_id, .. }
                if id == "pbuilder_pad_pulsecheck" && node_id == "fs:pulsecheck@local"
        )),
        "toggling show_fs_tree OFF must keep the mounted worker visible on its node platform"
    );
}

#[test]
fn categorizer_conveyor_splitter_routes_mixed_batch_to_exact_docks_with_non_color_cues() {
    let mut engine =
        IsoSceneEngine::new();

    // 1. Even on a 100% idle floor, trunk, deterministic splitter, Q/?/fluff/proj belts & docks are visible.
    let idle = engine.render_scene();
    assert!(idle.nodes.iter().any(|n| n.node_id == "router_splitter"));
    for expected_belt in [
        "belt_cat_out",
        "belt_branch_q",
        "belt_branch_unsure",
        "belt_branch_ops",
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
                if id == "router_splitter_hub" && exits.len() == 5
        )),
        "expected deterministic 5-exit SplitterHub at idle (PROJ, Q, ?, OPS, BIN)"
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
        IsoSceneEngine::new();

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
        IsoSceneEngine::new();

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
            worker_id: None,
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
            worker_id: None,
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

    // Specifically verify `history` encloses its attached Burst Crate + east `history_out_dock` (+20.6),
    // `belt` encloses west `cat_in_dock` (-1.8) + east `cat_out_dock` (+12.2), and `project:0` encloses `p_in_dock` (-2.1)!
    let hist_node = scene.nodes.iter().find(|n| n.node_id == "history").unwrap();
    assert!(
        hist_node.bounds.max_x >= hist_node.anchor.x + 20.5,
        "history bounds must include attached Burst Crate and east history_out_dock, got {:?}",
        hist_node.bounds
    );
    let belt_node = scene.nodes.iter().find(|n| n.node_id == "belt").unwrap();
    assert!(
        belt_node.bounds.min_x <= belt_node.anchor.x - 1.7
            && belt_node.bounds.max_x >= belt_node.anchor.x + 12.1,
        "belt bounds must include west cat_in_dock and east cat_out_dock, got {:?}",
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

    // 3. Now test dragging a core building (`global`) right onto `project:0`'s default slot
    //    BEFORE any project exists — newly spawned `project:0` MUST NOT overlap the dragged `global`!
    engine.reset_state();
    let global_before = *engine.node_anchors().get("global").unwrap();
    let default_p0 = anvil_iso::preferred_project_slot(0);
    let from_s = global_before.project_from(anvil_iso::WORLD_ORIGIN);
    let to_s = default_p0.project_from(anvil_iso::WORLD_ORIGIN);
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

#[test]
fn worktrees_3d_board_navigates_stages_scrolls_and_stays_inside_fs_island_bounds() {
    let mut engine =
        IsoSceneEngine::new();

    iso_emit!(
        engine,
        ProjectUpserted {
            project_id: "anvil".into(),
            name: "Anvil".into(),
            summary: "Rust agent harness".into(),
            default_agent: "codex".into(),
        }
    );
    iso_emit!(
        engine,
        ProjectPropertiesUpdated {
            project_id: "anvil".into(),
            git_repo_state: "acquired".into(),
            worker_id: "local".into(),
            workspace_path: Some("/repo/anvil".into()),
            verified_git: true,
            preferred_harness: "codex".into(),
            preferred_model: "gpt-6.2-sol".into(),
            builder_paused: false,
            desired_worktree_limit: 2,
        }
    );

    // Emit 6 worktrees (> MAX_VISIBLE_WORKTREES=5 and > desired_worktree_limit=2) so scrolling, ▲/▼, and OVER limit indicator are tested!
    let worktrees = vec![
        anvil_iso::WorktreeViz {
            path: "/repo/anvil".into(),
            name: "anvil".into(),
            branch: Some("master".into()),
            head_commit: Some("857c30e".into()),
            is_main: true,
            is_detached: false,
            is_locked: false,
            is_prunable: false,
            dirty_count: 0,
            is_active_workspace: true,
            ahead_count: 0,
            behind_count: 0,
            touched_areas: Vec::new(),
        },
        anvil_iso::WorktreeViz {
            path: "/repo/anvil-wt-ui".into(),
            name: "anvil-wt-ui".into(),
            branch: Some("feat/worktrees-3d".into()),
            head_commit: Some("a4ffd72".into()),
            is_main: false,
            is_detached: false,
            is_locked: false,
            is_prunable: false,
            dirty_count: 2,
            is_active_workspace: false,
            ahead_count: 3,
            behind_count: 1,
            touched_areas: vec!["apps/excalidraw-bridge".into(), "crates/anvil-iso".into()],
        },
        anvil_iso::WorktreeViz {
            path: "/repo/anvil-wt-api".into(),
            name: "anvil-wt-api".into(),
            branch: Some("feat/api".into()),
            head_commit: Some("fd1cfe8".into()),
            is_main: false,
            is_detached: false,
            is_locked: false,
            is_prunable: false,
            dirty_count: 0,
            is_active_workspace: false,
            ahead_count: 1,
            behind_count: 0,
            touched_areas: vec!["crates/anvil-viz-server".into()],
        },
        anvil_iso::WorktreeViz {
            path: "/repo/anvil-wt-bench".into(),
            name: "anvil-wt-bench".into(),
            branch: Some("perf/bench".into()),
            head_commit: Some("9d96c57".into()),
            is_main: false,
            is_detached: false,
            is_locked: false,
            is_prunable: false,
            dirty_count: 0,
            is_active_workspace: false,
            ahead_count: 0,
            behind_count: 2,
            touched_areas: Vec::new(),
        },
        anvil_iso::WorktreeViz {
            path: "/repo/anvil-wt-docs".into(),
            name: "anvil-wt-docs".into(),
            branch: Some("docs/guide".into()),
            head_commit: Some("b23c9a6".into()),
            is_main: false,
            is_detached: false,
            is_locked: false,
            is_prunable: false,
            dirty_count: 0,
            is_active_workspace: false,
            ahead_count: 0,
            behind_count: 0,
            touched_areas: vec!["docs".into()],
        },
        anvil_iso::WorktreeViz {
            path: "/repo/anvil-wt-exp".into(),
            name: "anvil-wt-exp".into(),
            branch: Some("exp/shader".into()),
            head_commit: Some("c4fabcd".into()),
            is_main: false,
            is_detached: false,
            is_locked: false,
            is_prunable: false,
            dirty_count: 1,
            is_active_workspace: false,
            ahead_count: 2,
            behind_count: 0,
            touched_areas: vec!["shaders".into()],
        },
    ];
    iso_emit!(
        engine,
        WorkspaceWorktreesSnapshot {
            project_id: "anvil".into(),
            worker_id: None,
            active_workspace_path: "/repo/anvil".into(),
            staged_worktree_path: None,
            worktrees: worktrees.clone(),
            desired_worktree_limit: 2,
        }
    );

    // Populate distinct FS trees for master and feat/worktrees-3d
    iso_emit!(
        engine,
        WorkspaceTreeSnapshot {
            project_id: "anvil".into(),
            worker_id: None,
            workspace_path: "/repo/anvil".into(),
            entries: vec![anvil_iso::FsTreeEntryViz {
                path: "Cargo.toml".into(),
                is_dir: false,
                status: "clean".into(),
                added_lines: 0,
                removed_lines: 0,
            }],
        }
    );
    iso_emit!(
        engine,
        WorkspaceTreeSnapshot {
            project_id: "anvil".into(),
            worker_id: None,
            workspace_path: "/repo/anvil-wt-ui".into(),
            entries: vec![anvil_iso::FsTreeEntryViz {
                path: "src/worktree_board.rs".into(),
                is_dir: false,
                status: "added".into(),
                added_lines: 42,
                removed_lines: 0,
            }],
        }
    );

    // Initially staged on index 0 (/repo/anvil): Up disabled, Down enabled, 5 visible rows + ↓ 1 badge
    let s0 = engine.render_scene();
    assert_eq!(
        engine.staged_worktree_path("anvil").as_deref(),
        Some("/repo/anvil")
    );
    let wt_nodes_0: Vec<_> = s0
        .primitives
        .iter()
        .filter(|p| matches!(p, anvil_iso::RenderPrimitive::WorktreeNode { .. }))
        .collect();
    assert_eq!(wt_nodes_0.len(), 5, "window should show 5 of 6 worktrees");
    assert!(s0.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::IsoActionChip { action, disabled: true, .. }
            if action == "wt_nav_up"
    )));
    assert!(s0.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::IsoActionChip { action, disabled: false, .. }
            if action == "wt_nav_down"
    )));
    assert!(s0.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::IsoBadge { id, text, .. }
            if id == "wt_scroll_down_anvil" && text == "↓ 1"
    )));
    assert!(s0.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::FsNode { path, worktree_path, .. }
            if path == "Cargo.toml" && worktree_path.as_deref() == Some("/repo/anvil")
    )));

    // Step Down (▼): stage changes immediately to /repo/anvil-wt-ui and swaps FS tree stage!
    assert_eq!(
        engine.step_worktree("anvil", 1).as_deref(),
        Some("/repo/anvil-wt-ui")
    );
    let s1 = engine.render_scene();
    assert!(s1.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::WorktreeNode { path, is_staged: true, is_active_workspace: false, .. }
            if path == "/repo/anvil-wt-ui"
    )));
    assert!(s1.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::FsNode { path, worktree_path, status, .. }
            if path == "src/worktree_board.rs"
                && worktree_path.as_deref() == Some("/repo/anvil-wt-ui")
                && status == "added"
    )));
    assert!(s1.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::IsoActionChip { action, disabled: false, .. }
            if action == "wt_nav_up"
    )));

    // Jump straight to last worktree (index 5): scroll window slides to show index 5 + ↑ 1 badge, Down disabled!
    assert_eq!(
        engine.select_worktree("anvil", "/repo/anvil-wt-exp").as_deref(),
        Some("/repo/anvil-wt-exp")
    );
    let s5 = engine.render_scene();
    assert!(s5.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::WorktreeNode { path, is_staged: true, .. }
            if path == "/repo/anvil-wt-exp"
    )));
    assert!(s5.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::IsoBadge { id, text, .. }
            if id == "wt_scroll_up_anvil" && text == "↑ 1"
    )));
    assert!(s5.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::IsoActionChip { action, disabled: true, .. }
            if action == "wt_nav_down"
    )));

    // Verify all structural primitives (including WorktreeNode!) fit inside fs:anvil@local aggregate bounds
    let fs_node = s5
        .nodes
        .iter()
        .find(|n| n.node_id == "fs:anvil@local")
        .unwrap();
    for prim in &s5.primitives {
        if let Some((nid, pb)) = anvil_iso::structural_primitive_bounds(prim)
            && nid == "fs:anvil@local"
        {
            assert!(
                pb.min_x >= fs_node.bounds.min_x - 1e-4
                    && pb.max_x <= fs_node.bounds.max_x + 1e-4
                    && pb.min_y >= fs_node.bounds.min_y - 1e-4
                    && pb.max_y <= fs_node.bounds.max_y + 1e-4,
                "fs:anvil@local bounds {:?} failed to enclose {:?}",
                fs_node.bounds,
                pb
            );
        }
    }

    // Deleting currently staged worktree (/repo/anvil-wt-exp) cleanly falls back to active workspace (/repo/anvil)
    iso_emit!(
        engine,
        WorkspaceWorktreesSnapshot {
            project_id: "anvil".into(),
            worker_id: None,
            active_workspace_path: "/repo/anvil".into(),
            staged_worktree_path: None,
            worktrees: worktrees[..5].to_vec(),
            desired_worktree_limit: 2,
        }
    );
    assert_eq!(
        engine.staged_worktree_path("anvil").as_deref(),
        Some("/repo/anvil")
    );

    // Over-limit state (5 > desired_limit 2) renders orange OVER header; raising limit to 6 switches back to CAP 6!
    let over_scene = engine.render_scene();
    let over_header = over_scene
        .primitives
        .iter()
        .find_map(|p| match p {
            anvil_iso::RenderPrimitive::Box {
                id,
                face_label,
                palette,
                ..
            } if id == "wt_header_rail_anvil" => Some((face_label.clone(), *palette)),
            _ => None,
        })
        .expect("wt header rail");
    assert_eq!(over_header.0.as_deref(), Some("WT 5/2 OVER"));
    assert_eq!(over_header.1, anvil_iso::IsoPalette::Orange);

    iso_emit!(
        engine,
        WorkspaceWorktreesSnapshot {
            project_id: "anvil".into(),
            worker_id: None,
            active_workspace_path: "/repo/anvil".into(),
            staged_worktree_path: None,
            worktrees: worktrees[..5].to_vec(),
            desired_worktree_limit: 6,
        }
    );
    let ok_scene = engine.render_scene();
    let ok_header = ok_scene
        .primitives
        .iter()
        .find_map(|p| match p {
            anvil_iso::RenderPrimitive::Box {
                id,
                face_label,
                palette,
                ..
            } if id == "wt_header_rail_anvil" => Some((face_label.clone(), *palette)),
            _ => None,
        })
        .expect("wt header rail");
    assert_eq!(ok_header.0.as_deref(), Some("WT 1/5 · CAP 6"));
    assert_eq!(ok_header.1, anvil_iso::IsoPalette::Dark);
}

#[test]
fn history_attached_burst_crate_routes_chopped_bundles_to_categorizer_via_procedural_belt() {
    let mut engine =
        IsoSceneEngine::new();

    // 1. At idle: Burst Crate is physically attached to `history` (no detached `ingress` node),
    //    legacy `RenderPrimitive::Belt` (`main_belt`) is gone, and `belt_history_to_cat` connects
    //    `history_out_dock` -> `cat_in_dock` using the new procedural BeltRun system!
    let idle = engine.render_scene();
    assert!(
        !idle.nodes.iter().any(|n| n.node_id == "ingress"),
        "Burst Crate must be physically attached to `history`, not a separate floating node"
    );
    assert!(
        !idle
            .primitives
            .iter()
            .any(|p| matches!(p, anvil_iso::RenderPrimitive::Belt { .. })),
        "legacy RenderPrimitive::Belt must be replaced by procedural BeltRun"
    );
    assert!(idle.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, node_id, .. }
            if id == "history_crate_bridge" && node_id == "history"
    )));
    assert!(idle.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::PortDock { id, node_id, role, .. }
            if id == "history_out_dock" && node_id == "history" && role == "output"
    )));
    assert!(idle.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::PortDock { id, node_id, role, .. }
            if id == "cat_in_dock" && node_id == "belt" && role == "input"
    )));
    let idle_belt = idle
        .primitives
        .iter()
        .find_map(|p| match p {
            anvil_iso::RenderPrimitive::BeltRun {
                id,
                route_key,
                waypoints,
                ..
            } if id == "belt_history_to_cat" => Some((route_key.as_str(), waypoints.clone())),
            _ => None,
        })
        .expect("expected procedural BeltRun `belt_history_to_cat` at idle");
    assert_eq!(idle_belt.0, "burst_in");
    assert!(idle_belt.1.len() >= 2);

    // 2. Two rapid messages buffer in the attached Burst Crate & History Stack, then flush together!
    iso_emit!(
        engine,
        MessageStored {
            seq: 1,
            id: "m-1".into(),
            sender: "user".into(),
            content: "make a script for this repo".into(),
            source_surface: Some("studio".into()),
            origin_node: Some("node-local".into()),
            destination: None,
            bypasses_burst_crate: false,
            already_flushed: false,
            reply_context: None,
        }
    );
    iso_emit!(
        engine,
        MessageStored {
            seq: 2,
            id: "m-2".into(),
            sender: "user".into(),
            content: "actually more like a skill".into(),
            source_surface: Some("cli".into()),
            origin_node: Some("node-local".into()),
            destination: None,
            bypasses_burst_crate: false,
            already_flushed: false,
            reply_context: None,
        }
    );
    let buffered = engine.render_scene();
    assert!(buffered.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, node_id, .. }
            if id == "crate_msg_1" && node_id == "history"
    )));
    // Off-grid external cables & Leader Gate port render for Studio + CLI inputs (no cluttered cubes on History Stack).
    assert!(!buffered.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, .. } if id.starts_with("hist_thumb_")
    )));
    assert!(buffered.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, node_id, .. }
            if id == "daemon_leader_port" && node_id == "history"
    )));
    assert!(buffered.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::ExternalCable { id, label, .. }
            if id == "ext_cable_studio" && label == "STUDIO"
    )));
    assert!(buffered.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::ExternalCable { id, label, flow, active, .. }
            if id == "ext_cable_cli" && label == "CLI" && flow == "inbound" && *active
    )));
    assert!(buffered.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, node_id, .. }
            if id == "crate_msg_2" && node_id == "history"
    )));

    iso_emit!(
        engine,
        BurstFlushed {
            burst_id: "b-1".into(),
            burst_seq: 1,
            first_seq: 1,
            last_seq: 2,
            message_seqs: vec![1, 2],
            flush_reason: BurstFlushReason::QuietWindow,
            coalesced_preview: "make a script for this repo / actually more like a skill".into(),
        }
    );
    let flushed = engine.render_scene();
    assert!(
        flushed.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::CutoffPlane { id, badge, .. }
                if id == "hist_cutoff_2" && badge == "✂ B1 ×2"
        )),
        "expected multi-message cutoff badge `✂ B1 ×2` on History Stack"
    );
    let bundle_queued = flushed
        .primitives
        .iter()
        .find_map(|p| match p {
            anvil_iso::RenderPrimitive::ConveyorParcel {
                id,
                lane,
                shape,
                glyph,
                sub_glyph,
                path,
                factory_claimed,
                ..
            } if id == "burst_parcel_1" => Some((
                lane.as_str(),
                *shape,
                glyph.as_str(),
                sub_glyph.clone(),
                path.clone(),
                *factory_claimed,
            )),
            _ => None,
        })
        .expect("expected ConveyorParcel `burst_parcel_1` riding `belt_history_to_cat`");
    assert_eq!(bundle_queued.0, "burst_in");
    assert_eq!(bundle_queued.1, anvil_iso::ParcelShape::Bundle);
    assert_eq!(bundle_queued.2, "B1");
    assert_eq!(bundle_queued.3.as_deref(), Some("×2"));
    assert!(!bundle_queued.5, "queued burst must stay unconsumed on belt");
    assert!(
        bundle_queued
            .4
            .iter()
            .all(|pt| pt.z >= anvil_iso::BELT_SURFACE_Z_OFFSET - 1e-4),
        "bundle parcel must ride strictly on top of belt_history_to_cat carry surface"
    );

    // 3. Categorizer starts processing -> bundle turns active (`B1…`) still unconsumed, then completes -> `factory_claimed = true`!
    iso_emit!(
        engine,
        CategorizationStarted {
            burst_id: "b-1".into(),
            model: Some("gpt-6.2-sol".into()),
            message_count: 2,
            preview: "skill".into(),
        }
    );
    let processing = engine.render_scene();
    assert!(processing.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::ConveyorParcel {
            id,
            glyph,
            palette: anvil_iso::IsoPalette::Yellow,
            factory_claimed: false,
            ..
        } if id == "burst_parcel_1" && glyph == "B1…"
    )));

    iso_emit!(
        engine,
        BurstCategorized {
            burst_id: "b-1".into(),
            model: "gpt-6.2-sol".into(),
            clause_count: 1,
            input_tokens: 180,
            output_tokens: 45,
        }
    );
    let consumed = engine.render_scene();
    assert!(consumed.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::ConveyorParcel {
            id,
            factory_claimed: true,
            ..
        } if id == "burst_parcel_1"
    )));

    // 4. Dragging `history` moves the attached Burst Crate together AND dynamically re-routes `belt_history_to_cat`!
    let before_start = idle_belt.1.first().copied().unwrap();
    let drag_delta = IsoCoord::new(-4.0, -8.0, 0.0).to_screen_delta();
    engine
        .snap_node_delta("history", drag_delta.x, drag_delta.y)
        .expect("history snaps");
    let moved = engine.render_scene();
    let moved_belt_start = moved
        .primitives
        .iter()
        .find_map(|p| match p {
            anvil_iso::RenderPrimitive::BeltRun { id, waypoints, .. }
                if id == "belt_history_to_cat" =>
            {
                waypoints.first().copied()
            }
            _ => None,
        })
        .expect("belt_history_to_cat exists after dragging history");
    assert!(
        (moved_belt_start.x - (before_start.x - 4.0)).abs() < 1e-4
            && (moved_belt_start.y - (before_start.y - 8.0)).abs() < 1e-4,
        "belt_history_to_cat must stay locked to moved history_out_dock: before={before_start:?}, after={moved_belt_start:?}"
    );
    let crate_floor_x = moved
        .primitives
        .iter()
        .find_map(|p| match p {
            anvil_iso::RenderPrimitive::Box { id, x, .. } if id == "ingress_floor" => Some(*x),
            _ => None,
        })
        .unwrap();
    let moved_hist_anchor = moved
        .nodes
        .iter()
        .find(|n| n.node_id == "history")
        .unwrap()
        .anchor;
    assert!(
        (crate_floor_x - moved_hist_anchor.x).abs() < 1e-4,
        "attached Burst Crate must move rigidly with History Stack"
    );
}

#[test]
fn outbound_chat_bus_delivers_reply_boxes_exclusively_via_procedural_conveyor_to_history_stack() {
    let mut engine =
        IsoSceneEngine::new();

    // 1. At idle: green procedural conveyor `belt_outbound_to_history` links `outbound_bus_out_dock`
    //    -> `history_chat_in_dock` (on the History Stack, never into the Burst Crate), and legacy
    //    `conn_outbound_history` connector is gone!
    let idle = engine.render_scene();
    assert!(
        !idle.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Connector { id, .. } if id == "conn_outbound_history"
        )),
        "legacy dashed conn_outbound_history must be replaced by procedural belt_outbound_to_history"
    );
    assert!(idle.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::PortDock { id, node_id, role, .. }
            if id == "outbound_bus_out_dock" && node_id == "outbound_bus" && role == "output"
    )));
    assert!(idle.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::PortDock { id, node_id, role, .. }
            if id == "history_chat_in_dock" && node_id == "history" && role == "input"
    )));
    let idle_chat_belt = idle
        .primitives
        .iter()
        .find_map(|p| match p {
            anvil_iso::RenderPrimitive::BeltRun {
                id,
                route_key,
                palette: anvil_iso::IsoPalette::Green,
                waypoints,
                ..
            } if id == "belt_outbound_to_history" => Some((route_key.as_str(), waypoints.clone())),
            _ => None,
        })
        .expect("expected green procedural BeltRun `belt_outbound_to_history` at idle");
    assert_eq!(idle_chat_belt.0, "outbound_chat");
    assert!(idle_chat_belt.1.len() >= 2);
    assert!(
        idle_chat_belt.1.iter().all(|w| w.z <= 0.1),
        "default belt_outbound_to_history should be planar with 0 crossings"
    );

    // Verify `history` aggregate bounds enclose its north-protruding `history_chat_in_dock` (`min_y = anchor.y - 1.8`)!
    let hist_node = idle.nodes.iter().find(|n| n.node_id == "history").unwrap();
    assert!(
        hist_node.bounds.min_y <= hist_node.anchor.y - 1.7,
        "history bounds must include north history_chat_in_dock, got {:?}",
        hist_node.bounds
    );

    // 2. Non-bus ResponderCompleted / AssistantReplied MUST NOT spawn an `outbound_chat` conveyor parcel
    //    (only the mandatory Outbound Chat Bus feeds the conveyor into History Stack).
    iso_emit!(
        engine,
        ResponderCompleted {
            call_id: "direct-call".into(),
            burst_id: "b-direct".into(),
            lane: "general".into(),
            project_id: None,
            model: Some("gpt-6.2-sol".into()),
            input_tokens: 100,
            output_tokens: 20,
            output_preview: "Direct answer".into(),
        }
    );
    let no_bus_scene = engine.render_scene();
    assert!(
        !no_bus_scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::ConveyorParcel { lane, .. } if lane == "outbound_chat"
        )),
        "only OutboundDelivered from the Outbound Chat Bus may emit outbound_chat reply boxes"
    );

    // 3. Emit both a single-item direct passthrough (`a2`) and a 2->1 composed delivery (`a5`) from Outbound Chat Bus!
    let item_1 = anvil_iso::OutboundItemViz {
        id: "out-1".into(),
        source_component: "general_q".into(),
        lane: "general".into(),
        project_id: None,
        burst_id: Some("b-1".into()),
        work_id: None,
        kind: "result".into(),
        title: Some("Stack Summary".into()),
        content: "1 project queued.".into(),
        requires_reply: false,
    };
    let item_2 = anvil_iso::OutboundItemViz {
        id: "out-2".into(),
        source_component: "worker:pulsecheck".into(),
        lane: "project".into(),
        project_id: Some("pulsecheck".into()),
        burst_id: Some("b-2".into()),
        work_id: Some("wi-1".into()),
        kind: "progress_report".into(),
        title: Some("Build Done".into()),
        content: "Tests passed.".into(),
        requires_reply: false,
    };
    iso_emit!(
        engine,
        OutboundDelivered {
            batch_id: "batch-direct".into(),
            mode: "passthrough".into(),
            items: vec![item_1.clone()],
            composed: false,
            fallback_used: false,
            fallback_error: None,
            model: None,
            input_tokens: 0,
            output_tokens: 0,
            message_id: "msg-a2".into(),
            seq: 2,
            lane: "general".into(),
            project_id: None,
            burst_id: Some("b-1".into()),
            content: "1 project queued.".into(),
            widgets: Vec::new(),
            telemetry: None,
            destination: None,
        }
    );
    iso_emit!(
        engine,
        OutboundDelivered {
            batch_id: "batch-composed".into(),
            mode: "composed".into(),
            items: vec![item_1, item_2],
            composed: true,
            fallback_used: false,
            fallback_error: None,
            model: Some("gpt-6.2-sol".into()),
            input_tokens: 220,
            output_tokens: 60,
            message_id: "msg-a5".into(),
            seq: 5,
            lane: "bus_composed".into(),
            project_id: None,
            burst_id: Some("b-2".into()),
            content: "Combined update for pulsecheck and stacks.".into(),
            widgets: Vec::new(),
            telemetry: None,
            destination: None,
        }
    );

    let delivered = engine.render_scene();
    let direct_parcel = delivered
        .primitives
        .iter()
        .find_map(|p| match p {
            anvil_iso::RenderPrimitive::ConveyorParcel {
                id,
                lane,
                target_node_id,
                shape,
                glyph,
                sub_glyph,
                path,
                ..
            } if id == "outbound_parcel_batch-direct" => Some((
                lane.as_str(),
                target_node_id.as_str(),
                *shape,
                glyph.as_str(),
                sub_glyph.clone(),
                path.clone(),
            )),
            _ => None,
        })
        .expect("expected direct outbound reply parcel `outbound_parcel_batch-direct`");
    assert_eq!(direct_parcel.0, "outbound_chat");
    assert_eq!(direct_parcel.1, "history");
    assert_eq!(direct_parcel.2, anvil_iso::ParcelShape::Reply);
    assert_eq!(direct_parcel.3, "a2");
    assert_eq!(direct_parcel.4, None);
    assert!(
        direct_parcel
            .5
            .iter()
            .all(|pt| pt.z >= anvil_iso::BELT_SURFACE_Z_OFFSET - 1e-4),
        "chat reply box must ride strictly on top of belt_outbound_to_history carry surface"
    );

    assert!(delivered.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::ConveyorParcel {
            id,
            shape: anvil_iso::ParcelShape::Reply,
            glyph,
            sub_glyph,
            ..
        } if id == "outbound_parcel_batch-composed"
            && glyph == "a5"
            && sub_glyph.as_deref() == Some("2→1")
    )));

    // 4. Dragging `outbound_bus` dynamically re-routes `belt_outbound_to_history` cleanly!
    let before_start = idle_chat_belt.1.first().copied().unwrap();
    let drag_delta = IsoCoord::new(-6.0, 2.0, 0.0).to_screen_delta();
    engine
        .snap_node_delta("outbound_bus", drag_delta.x, drag_delta.y)
        .expect("outbound_bus snaps");
    let moved = engine.render_scene();
    let moved_start = moved
        .primitives
        .iter()
        .find_map(|p| match p {
            anvil_iso::RenderPrimitive::BeltRun { id, waypoints, .. }
                if id == "belt_outbound_to_history" =>
            {
                waypoints.first().copied()
            }
            _ => None,
        })
        .expect("belt_outbound_to_history exists after dragging outbound_bus");
    assert!(
        (moved_start.x - (before_start.x - 6.0)).abs() < 1e-4
            && (moved_start.y - (before_start.y + 2.0)).abs() < 1e-4,
        "belt_outbound_to_history must stay locked to moved outbound_bus_out_dock: before={before_start:?}, after={moved_start:?}"
    );
}

#[test]
fn remote_machine_worker_renders_mesh_relay_perimeter_cable_and_host_offline_state() {
    let mut engine = IsoSceneEngine::new();
    engine.apply(anvil_iso::VizEvent::ProjectUpserted {
        project_id: "edge-agent".into(),
        name: "Edge Telemetry".into(),
        summary: "Remote worker project".into(),
        default_agent: "agy".into(),
    });
    engine.apply(anvil_iso::VizEvent::ProjectPropertiesUpdated {
        project_id: "edge-agent".into(),
        git_repo_state: "acquired".into(),
        worker_id: "archlinux-wsl".into(),
        workspace_path: Some("/srv/repos/edge-agent".into()),
        verified_git: true,
        preferred_harness: "agy".into(),
        preferred_model: "gemini-4-neon-high".into(),
        builder_paused: false,
        desired_worktree_limit: 3,
    });

    let online_scene = engine.render_scene();
    // Remote worker now mounts on its own equivalent Node Platform Island (`fs:edge-agent@archlinux-wsl`)
    // instead of a special-case remote cable appendix on the Leader Project building!
    assert!(
        online_scene
            .nodes
            .iter()
            .any(|n| n.node_id == "fs:edge-agent@archlinux-wsl"),
        "expected dedicated Arch Linux node platform island"
    );
    assert!(online_scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, node_id, face_label: Some(lbl), .. }
            if id == "node_plat_header_edge-agent"
                && node_id == "fs:edge-agent@archlinux-wsl"
                && lbl.contains("ARCHLINUX-WSL")
    )));
    assert!(online_scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, node_id, .. }
            if id == "pbuilder_pad_edge-agent" && node_id == "fs:edge-agent@archlinux-wsl"
    )));
    assert!(
        !online_scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Box { id, .. }
                if id.starts_with("pbuilder_mesh_relay_") || id.starts_with("pbuilder_remote_frame_")
        )),
        "special-case remote relay/frame wrappers must not appear on Leader project building"
    );

    // Transition remote machine to host_offline -> node platform header & mounted builder cube reflect OFFLINE cleanly.
    engine.apply(anvil_iso::VizEvent::ProjectPropertiesUpdated {
        project_id: "edge-agent".into(),
        git_repo_state: "host_offline".into(),
        worker_id: "archlinux-wsl".into(),
        workspace_path: Some("/srv/repos/edge-agent".into()),
        verified_git: true,
        preferred_harness: "agy".into(),
        preferred_model: "gemini-4-neon-high".into(),
        builder_paused: true,
        desired_worktree_limit: 3,
    });

    let offline_scene = engine.render_scene();
    assert!(offline_scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::IsoBadge { id, text, .. }
            if id == "node_plat_badge_edge-agent" && text == "OFFLINE"
    )));
    assert!(offline_scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, node_id, face_label: Some(lbl), struck: true, .. }
            if id == "pbuilder_cube_edge-agent"
                && node_id == "fs:edge-agent@archlinux-wsl"
                && lbl == "OFFLINE"
    )));
}

#[test]
fn multi_builder_concurrent_bays_render_distinct_scoped_leases_and_clean_host_labels() {
    let mut engine = IsoSceneEngine::new();
    engine.set_daemon_topology(Some(anvil_iso::DaemonTopologyViz {
        attached: true,
        role: "leader".into(),
        term: 1,
        node_id: "node-5375328f404040a083b21dde5b56b11c".into(),
        node_label: "ubuntu-wsl".into(),
        mesh_provider: "static".into(),
        peers: Vec::new(),
        ..Default::default()
    }));
    engine.apply(anvil_iso::VizEvent::ProjectUpserted {
        project_id: "pulse-flags".into(),
        name: "Pulse Flags".into(),
        summary: "Rust + Vite feature flag service".into(),
        default_agent: "codex".into(),
    });
    engine.apply(anvil_iso::VizEvent::ProjectPropertiesUpdated {
        project_id: "pulse-flags".into(),
        git_repo_state: "acquired".into(),
        worker_id: "node-5375328f404040a083b21dde5b56b11c".into(),
        workspace_path: Some("/workspaces/pulse-flags".into()),
        verified_git: true,
        preferred_harness: "codex".into(),
        preferred_model: "gpt-6.2-sol".into(),
        builder_paused: false,
        desired_worktree_limit: 3,
    });
    engine.apply(anvil_iso::VizEvent::WorkActivated {
        project_id: "pulse-flags".into(),
        work_id: "wi-1".into(),
        title: "Add Rust search & audit API".into(),
        agent_name: "codex".into(),
    });
    engine.apply(anvil_iso::VizEvent::WorkActivated {
        project_id: "pulse-flags".into(),
        work_id: "wi-2".into(),
        title: "Add Vite search bar & audit drawer".into(),
        agent_name: "claude".into(),
    });
    engine.apply(anvil_iso::VizEvent::LeaseUpdated {
        project_id: "pulse-flags".into(),
        lease_id: "lease-codex-1".into(),
        harness: "codex".into(),
        worker_id: "node-5375328f404040a083b21dde5b56b11c".into(),
        thread_id: "codex-pulse-flags".into(),
        stack_revision: 4,
        claimed_work_ids: vec!["wi-1".into()],
        state: "active".into(),
        negotiation_round: 0,
        role: Some("backend".into()),
        owned_paths: vec!["backend/**".into(), "docs/API_CONTRACT.md".into()],
        worktree_path: None,
        access: "read_write".into(),
        skills: Vec::new(),
        context_policy: "project_only".into(),
        note: Some("Codex owns Rust backend".into()),
    });
    engine.apply(anvil_iso::VizEvent::LeaseUpdated {
        project_id: "pulse-flags".into(),
        lease_id: "lease-claude-1".into(),
        harness: "claude".into(),
        worker_id: "node-5375328f404040a083b21dde5b56b11c".into(),
        thread_id: "claude-pulse-flags".into(),
        stack_revision: 5,
        claimed_work_ids: vec!["wi-2".into()],
        state: "active".into(),
        negotiation_round: 0,
        role: Some("ui".into()),
        owned_paths: vec!["frontend/**".into()],
        worktree_path: None,
        access: "read_write".into(),
        skills: Vec::new(),
        context_policy: "project_only".into(),
        note: Some("Claude owns Vite UI".into()),
    });
    engine.apply(anvil_iso::VizEvent::FeederDispatched {
        project_id: "pulse-flags".into(),
        worker_id: "node-5375328f404040a083b21dde5b56b11c".into(),
        harness: "codex".into(),
        model: "gpt-6.2-sol".into(),
        requested_model: None,
        mode: "prompt".into(),
        work_ids: vec!["wi-1".into()],
        prompt_preview: "Implement backend search endpoint".into(),
        disposition: "started".into(),
    });
    engine.apply(anvil_iso::VizEvent::FeederDispatched {
        project_id: "pulse-flags".into(),
        worker_id: "node-5375328f404040a083b21dde5b56b11c".into(),
        harness: "claude".into(),
        model: "claude-opus-5-5".into(),
        requested_model: None,
        mode: "prompt".into(),
        work_ids: vec!["wi-2".into()],
        prompt_preview: "Build Vite search + audit panel".into(),
        disposition: "started".into(),
    });

    let scene = engine.render_scene();

    // 1. Both Builder Bays exist simultaneously with non-overlapping x footprints!
    let codex_pad = scene.primitives.iter().find_map(|p| match p {
        anvil_iso::RenderPrimitive::Box { id, x, w, .. } if id == "pbuilder_pad_pulse-flags" => {
            Some((x, w))
        }
        _ => None,
    });
    let claude_pad = scene.primitives.iter().find_map(|p| match p {
        anvil_iso::RenderPrimitive::Box { id, x, w, .. }
            if id == "pbuilder_bay_pulse-flags_claude_pad" =>
        {
            Some((x, w))
        }
        _ => None,
    });
    let (&cx, &cw) = codex_pad.expect("Codex bay pad rendered");
    let (&lx, &_lw) = claude_pad.expect("Claude bay pad rendered");
    assert!(
        cx + cw < lx,
        "Codex bay ({cx}..{}) must sit strictly left of Claude bay ({lx}..)",
        cx + cw
    );

    // 2. Separate Lease Pods + Scope Isolation Seam Barrier + upgraded 2x hub socket
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, face_label: Some(lbl), .. }
            if id == "pbuilder_lease_pulse-flags" && lbl == "L:wi-1"
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, face_label: Some(lbl), .. }
            if id == "pbuilder_lease_pulse-flags_claude" && lbl == "L:wi-2"
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, face_label: Some(lbl), .. }
            if id == "pbuilder_seam_pulse-flags_codex_claude" && lbl == "LOCK"
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, face_label: Some(lbl), .. }
            if id == "psocket_pulse-flags" && lbl == "2×"
    )));

    // 3. Both bays render distinct ModelTag pills with clean resolved host label (NO raw node-UUID!)
    let codex_tag = scene.primitives.iter().find_map(|p| match p {
        anvil_iso::RenderPrimitive::ModelTag {
            id,
            model_label,
            detail,
            ..
        } if id == "pbuilder_model_tag_pulse-flags" => Some((model_label.clone(), detail.clone())),
        _ => None,
    });
    let claude_tag = scene.primitives.iter().find_map(|p| match p {
        anvil_iso::RenderPrimitive::ModelTag {
            id,
            model_label,
            detail,
            ..
        } if id == "pbuilder_model_tag_pulse-flags_claude" => {
            Some((model_label.clone(), detail.clone()))
        }
        _ => None,
    });
    let (c_model, c_detail) = codex_tag.expect("Codex ModelTag present");
    let (l_model, l_detail) = claude_tag.expect("Claude ModelTag present");
    assert_eq!(c_model, "codex · gpt-6.2-sol");
    assert_eq!(l_model, "claude · claude-opus-5-5");
    assert!(
        c_detail.as_deref().unwrap_or("").contains("ubuntu-wsl")
            && !c_detail.as_deref().unwrap_or("").contains("node-5375"),
        "expected clean ubuntu-wsl host label, got {c_detail:?}"
    );
    assert!(
        l_detail.as_deref().unwrap_or("").contains("ubuntu-wsl")
            && l_detail.as_deref().unwrap_or("").contains("[UI]"),
        "expected [UI] + ubuntu-wsl on Claude ModelTag, got {l_detail:?}"
    );
}

#[test]
fn specialist_agent_pods_readonly_bay_and_composed_skills_render_cleanly() {
    let mut engine = IsoSceneEngine::new();
    engine.apply(anvil_iso::VizEvent::ProjectUpserted {
        project_id: "pulse-flags".into(),
        name: "Pulse Flags".into(),
        summary: "Test specialist pods + RO bay + composed skills".into(),
        default_agent: "codex".into(),
    });
    engine.apply(anvil_iso::VizEvent::LeaseUpdated {
        project_id: "pulse-flags".into(),
        lease_id: "lease-ro-1".into(),
        harness: "claude".into(),
        worker_id: "local".into(),
        thread_id: "claude-pulse-flags".into(),
        stack_revision: 2,
        claimed_work_ids: vec!["wi-1".into()],
        state: "active".into(),
        negotiation_round: 0,
        role: Some("auditor".into()),
        owned_paths: Vec::new(),
        worktree_path: None,
        access: "read_only".into(),
        skills: vec!["rust-api-rules".into(), "lean-proofs".into()],
        context_policy: "strict".into(),
        note: Some("Read-only contract review".into()),
    });
    engine.apply(anvil_iso::VizEvent::ProjectToolCallStarted {
        call_id: "pm-1".into(),
        tool_call_id: "tc-invoke-1".into(),
        burst_id: "b-1".into(),
        project_id: "pulse-flags".into(),
        tool_name: "invoke_agent".into(),
        arguments_summary: "profile_id=\"spec-auditor\"".into(),
    });
    engine.apply(anvil_iso::VizEvent::SpecialistAgentUpdated {
        project_id: "pulse-flags".into(),
        profile_id: "spec-auditor".into(),
        profile_name: "Spec & Rules Auditor".into(),
        trigger: "agent_settled:codex".into(),
        access: "read_only".into(),
        status: "findings".into(),
        target_harness: Some("codex".into()),
        skills: vec!["rust-api-rules".into()],
        summary: "Found API contract drift on /api/flags/stats.".into(),
        findings: vec!["docs/API_CONTRACT.md missing response schema".into()],
        model: None,
        input_tokens: 0,
        output_tokens: 0,
    });

    let scene = engine.render_scene();

    // 1. Specialist Agent Mini LLM Factory rendered on the Shared Read-Only Agent Hall (`agent_hall`), with zero per-project `agents:*` nodes!
    assert!(
        scene.nodes.iter().any(|n| n.node_id == "agent_hall"),
        "shared agent_hall node must exist"
    );
    assert!(
        !scene.nodes.iter().any(|n| n.node_id.starts_with("agents:")),
        "per-project agents:* side floors must not be emitted"
    );
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, inspect: Some(info), .. }
            if id == "spec_bay_global_spec-auditor" && info.badge.contains("FINDINGS")
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, .. }
            if id == "spec_llm_global_spec-auditor_model"
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, .. }
            if id == "ptool_pulse-flags_schedule_task"
    )));

    // 2. Composed Skills cartridge (`2sk`) and `[RO]` bay badge rendered cleanly!
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, face_label: Some(lbl), .. }
            if id == "pbuilder_skills_pulse-flags_claude" && lbl == "2sk"
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, inspect: Some(info), .. }
            if id == "pbuilder_pad_pulse-flags" && info.title.contains("[RO]")
    )));

    // 3. `invoke_agent` tool slab on row 4 fits strictly inside `ptool_deck` (`10.6..19.0`)!
    let invoke_box = scene.primitives.iter().find_map(|p| match p {
        anvil_iso::RenderPrimitive::Box { id, y, d, .. }
            if id == "ptool_pulse-flags_invoke_agent" =>
        {
            Some((y, d))
        }
        _ => None,
    });
    let deck_box = scene.primitives.iter().find_map(|p| match p {
        anvil_iso::RenderPrimitive::Box { id, y, d, .. }
            if id == "ptool_deck_pulse-flags" =>
        {
            Some((y, d))
        }
        _ => None,
    });
    let (iy, id) = invoke_box.expect("invoke_agent tool box present");
    let (dy, dd) = deck_box.expect("ptool_deck present");
    assert!(
        iy >= dy && iy + id <= dy + dd,
        "invoke_agent ({iy}..{}) must fit inside ptool_deck ({dy}..{})",
        iy + id,
        dy + dd
    );
}

#[test]
fn default_pi_property_never_fabricates_phantom_second_bay_when_codex_leases_first() {
    let mut engine = IsoSceneEngine::new();
    let count_bays = |scene: &anvil_iso::RenderScene| -> usize {
        scene
            .primitives
            .iter()
            .filter(|p| {
                matches!(
                    p,
                    anvil_iso::RenderPrimitive::Box { id, .. }
                        if id == "pbuilder_pad_pulse-flags"
                            || (id.starts_with("pbuilder_bay_pulse-flags_") && id.ends_with("_pad"))
                )
            })
            .count()
    };

    engine.apply(anvil_iso::VizEvent::ProjectUpserted {
        project_id: "pulse-flags".into(),
        name: "Pulse Flags".into(),
        summary: "Test bay transition truthfulness".into(),
        default_agent: "pi".into(),
    });
    engine.apply(anvil_iso::VizEvent::ProjectPropertiesUpdated {
        project_id: "pulse-flags".into(),
        git_repo_state: "acquired".into(),
        worker_id: "local".into(),
        workspace_path: Some("/tmp/pulse-flags".into()),
        verified_git: true,
        preferred_harness: "pi".into(),
        preferred_model: "openai-codex/gpt-6.2-sol".into(),
        builder_paused: false,
        desired_worktree_limit: 3,
    });
    assert_eq!(count_bays(&engine.render_scene()), 1, "standby bay before any builder starts");

    // Step 30: Codex lease created inside feed_builder (before BuilderThreadUpdated!)
    // MUST stay 1 bay (codex only), NEVER split into 2 bays (codex + phantom pi)!
    engine.apply(anvil_iso::VizEvent::LeaseUpdated {
        project_id: "pulse-flags".into(),
        lease_id: "lease-codex-1".into(),
        harness: "codex".into(),
        worker_id: "local".into(),
        thread_id: "codex-pulse-flags".into(),
        stack_revision: 2,
        claimed_work_ids: vec!["wi-1".into()],
        state: "active".into(),
        negotiation_round: 0,
        role: Some("backend".into()),
        owned_paths: vec!["backend/**".into()],
        worktree_path: None,
        access: "read_write".into(),
        skills: vec!["pulse-api-rules".into()],
        context_policy: "project_only".into(),
        note: Some("Dispatched via prompt".into()),
    });
    let after_codex_lease = engine.render_scene();
    assert_eq!(
        count_bays(&after_codex_lease),
        1,
        "leasing codex on a default-pi project must transition cleanly to 1 codex bay without phantom pi"
    );

    // Step 32: Codex thread updates -> still 1 bay
    engine.apply(anvil_iso::VizEvent::BuilderThreadUpdated {
        project_id: "pulse-flags".into(),
        thread_id: "01a249e8-9cf8".into(),
        worker_id: "local".into(),
        harness: "codex".into(),
        model: "gpt-6.2-sol".into(),
        requested_model: None,
        effective_access: None,
        effective_sandbox: None,
        ownership: "managed".into(),
        status: "busy".into(),
        active_tool: None,
        active_turn_id: None,
        backoff_reason: None,
        backoff_attempt: None,
        backoff_max_attempts: None,
        backoff_next_retry_at: None,
        paired_state: None,
        rolling_summary: String::new(),
    });
    assert_eq!(count_bays(&engine.render_scene()), 1);

    // Step 43: Claude lease opens concurrently -> cleanly expands 1 -> 2 real bays!
    engine.apply(anvil_iso::VizEvent::LeaseUpdated {
        project_id: "pulse-flags".into(),
        lease_id: "lease-claude-1".into(),
        harness: "claude".into(),
        worker_id: "local".into(),
        thread_id: "claude-pulse-flags".into(),
        stack_revision: 3,
        claimed_work_ids: vec!["wi-2".into()],
        state: "active".into(),
        negotiation_round: 0,
        role: Some("ui".into()),
        owned_paths: vec!["frontend/**".into()],
        worktree_path: None,
        access: "read_write".into(),
        skills: Vec::new(),
        context_policy: "project_only".into(),
        note: Some("Dispatched via prompt".into()),
    });
    assert_eq!(count_bays(&engine.render_scene()), 2);
}

#[test]
fn listener_timer_internal_signal_port_and_completed_history_render_cleanly() {
    let mut engine = IsoSceneEngine::new();
    engine.apply(anvil_iso::VizEvent::ProjectUpserted {
        project_id: "pulse-flags".into(),
        name: "Pulse Flags".into(),
        summary: "Test PM -> Global Scheduler -> Agent Hall wake -> Agent Courier -> Project DOCK".into(),
        default_agent: "codex".into(),
    });
    engine.apply(anvil_iso::VizEvent::AgentProfileChanged {
        project_id: "*".into(),
        profile_id: "post-batch-griller".into(),
        profile_name: "Post-Batch Griller".into(),
        enabled: true,
        action: "upserted".into(),
        has_stack_drained_listener: true,
        has_agent_settled_listener: false,
        timer_interval_secs: None,
        description: "Reusable read-only agent watching stack drain and proposing AGY grill-me".into(),
        access: "read_only".into(),
        skills: vec!["grill-me".into()],
        process_contexts: vec![],
        allowed_tools: vec![
            "git_diff".into(),
            "read_file".into(),
            "propose_work_item".into(),
        ],
        model: Some("gpt-6.2-sol".into()),
        agent_kind: "specialist".into(),
        origin: "operator".into(),
        backing_project_id: None,
    });
    // Phase 1: PM registers scheduled task in the Global Scheduler targeting `post-batch-griller`
    engine.apply(anvil_iso::VizEvent::ScheduledTaskChanged {
        task_id: "sch-grill-1".into(),
        project_id: "pulse-flags".into(),
        title: "One-shot AGY Grill-Me Check".into(),
        prompt: "Run grill-me review with AGY.".into(),
        schedule_kind: "one_shot".into(),
        interval_secs: None,
        next_run_at: "2026-12-07T00:45:00Z".into(),
        target_kind: "run_agent".into(),
        target_agent_id: Some("post-batch-griller".into()),
        required_harness: Some("agy".into()),
        required_model: Some("gemini-4-neon-high".into()),
        enabled: true,
        fire_count: 0,
        action: "upserted".into(),
    });
    let armed_scene = engine.render_scene();
    // PM -> Global Scheduler registration wire exists, and standby Courier Bot parks at Agent Hall (NOT Scheduler)!
    assert!(armed_scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Connector { id, animated: true, .. }
            if id == "conn_pm_to_sched_sch-grill-1"
    )));
    assert!(
        armed_scene
            .courier_missions
            .iter()
            .all(|m| m.source_kind == "agent" && m.id == "courier_standby_agent_hall"),
        "standby Courier Bot must park at Shared Agent Hall, never Global Scheduler"
    );

    // Phase 2: Global Scheduler fires and pings the Agent directly (`SchedulerPingedAgent`) — NO Courier yet!
    engine.apply(anvil_iso::VizEvent::ScheduledTaskChanged {
        task_id: "sch-grill-1".into(),
        project_id: "pulse-flags".into(),
        title: "One-shot AGY Grill-Me Check".into(),
        prompt: "Run grill-me review with AGY.".into(),
        schedule_kind: "one_shot".into(),
        interval_secs: None,
        next_run_at: "2026-12-07T00:45:00Z".into(),
        target_kind: "run_agent".into(),
        target_agent_id: Some("post-batch-griller".into()),
        required_harness: Some("agy".into()),
        required_model: Some("gemini-4-neon-high".into()),
        enabled: false,
        fire_count: 1,
        action: "fired".into(),
    });
    engine.apply(anvil_iso::VizEvent::SchedulerPingedAgent {
        wake_id: "wake-sch-1".into(),
        source_kind: "scheduler".into(),
        source_id: "sch-grill-1".into(),
        source_label: "One-shot AGY Grill-Me Check".into(),
        project_id: "pulse-flags".into(),
        profile_id: "post-batch-griller".into(),
        trigger_reason: "scheduled_one_shot".into(),
        summary: "Run grill-me review with AGY.".into(),
        required_harness: Some("agy".into()),
        required_model: Some("gemini-4-neon-high".into()),
    });
    let wake_scene = engine.render_scene();
    assert!(wake_scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Connector { id, animated: true, .. }
            if id == "conn_sched_to_agent_sch-grill-1"
    )));
    assert!(wake_scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::IsoBadge { id, pulse: true, .. }
            if id == "sched_wake_badge_sch-grill-1"
    )));
    assert!(
        wake_scene
            .courier_missions
            .iter()
            .all(|m| m.phase == "idle"),
        "Global Scheduler waking an Agent must NOT dispatch a Courier Bot to DOCK before the Agent finishes!"
    );

    // Phase 3: Work completes and the Agent finishes & delivers its message (`source_kind="agent"`) to `DOCK`!
    engine.apply(anvil_iso::VizEvent::WorkCompleted {
        project_id: "pulse-flags".into(),
        work_id: "wi-1".into(),
        title: "Add Rust stats API".into(),
        result_summary: "Implemented GET /api/flags/stats".into(),
    });
    engine.apply(anvil_iso::VizEvent::WorkCompleted {
        project_id: "pulse-flags".into(),
        work_id: "wi-2".into(),
        title: "Add Vite stats bar".into(),
        result_summary: "Rendered dashboard stats bar".into(),
    });
    engine.apply(anvil_iso::VizEvent::ProjectSignalEmitted {
        signal_id: "sig-agent-1".into(),
        project_id: "pulse-flags".into(),
        source_kind: "agent".into(),
        source_id: "post-batch-griller".into(),
        source_label: "Post-Batch Griller".into(),
        trigger_reason: "scheduled_one_shot:proposal".into(),
        summary: "Proposes AGY grill-me review after inspecting diff".into(),
        completed_work_ids: vec!["wi-1".into(), "wi-2".into()],
        proposed_work_titles: vec!["AGY Grill-Me Review".into()],
    });

    let scene = engine.render_scene();
    // 1. Global Scheduler (`scheduler`) + Wake Ping Bus + task slab render!
    assert!(scene.nodes.iter().any(|n| n.node_id == "scheduler"));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, .. } if id == "sched_task_sch-grill-1"
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, .. } if id == "scheduler_ping_bus"
    )));
    // 2. North Courier Docking Pad (`DOCK`), landed Agent parcel (`PROP`), and live Agent Courier Mission from `agent_hall`!
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::PortDock { id, stencil, .. }
            if id == "p_dock_pulse-flags" && stencil == "DOCK"
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, face_label: Some(lbl), .. }
            if id == "pdock_pkt_pulse-flags" && lbl == "PROP"
    )));
    let agent_hall_node = scene
        .nodes
        .iter()
        .find(|n| n.node_id == "agent_hall")
        .expect("agent_hall node");
    let mission = scene
        .courier_missions
        .iter()
        .find(|m| {
            m.project_id == "pulse-flags"
                && m.source_kind == "agent"
                && m.source_id == "post-batch-griller"
                && m.phase == "handoff"
        })
        .expect("expected live Agent courier mission in handoff phase for pulse-flags");
    assert!(
        mission.origin.x >= agent_hall_node.bounds.min_x
            && mission.origin.x <= agent_hall_node.bounds.max_x,
        "Agent Courier Bot origin {:?} must depart from agent_hall {:?}, NOT Global Scheduler!",
        mission.origin,
        agent_hall_node.bounds
    );
    assert_eq!(mission.required_harness.as_deref(), Some("agy"));
    // 3. Completed Work Stack History renders stacked green slabs (`✓2`)!
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, face_label: Some(lbl), .. }
            if id.starts_with("pdone_pulse-flags_") && lbl == "✓2"
    )));
}

#[test]
fn hook_and_timer_agents_render_as_mini_llm_factories_on_dedicated_side_floor() {
    let mut engine = IsoSceneEngine::new();
    engine.apply(anvil_iso::VizEvent::ProjectUpserted {
        project_id: "pulse-flags".into(),
        name: "Pulse Flags".into(),
        summary: "Feature flag service".into(),
        default_agent: "pi".into(),
    });
    engine.apply(anvil_iso::VizEvent::WorkspaceTreeSnapshot {
        project_id: "pulse-flags".into(),
        worker_id: None,
        workspace_path: "/tmp/pulse-flags".into(),
        entries: vec![anvil_iso::FsTreeEntryViz {
            path: "backend/src/main.rs".into(),
            is_dir: false,
            status: "modified".into(),
            added_lines: 12,
            removed_lines: 2,
        }],
    });
    engine.apply(anvil_iso::VizEvent::AgentProfileChanged {
        project_id: "*".into(),
        profile_id: "post-batch-griller".into(),
        profile_name: "Post-Batch Griller".into(),
        enabled: true,
        action: "upserted".into(),
        has_stack_drained_listener: true,
        has_agent_settled_listener: false,
        timer_interval_secs: None,
        description: "Proposes read-only AGY grill-me review after stack drains".into(),
        access: "read_only".into(),
        skills: vec!["grill-me".into()],
        process_contexts: vec![],
        allowed_tools: vec![
            "git_diff".into(),
            "read_file".into(),
            "propose_work_item".into(),
        ],
        model: Some("gpt-6.2-sol".into()),
        agent_kind: "specialist".into(),
        origin: "operator".into(),
        backing_project_id: None,
    });
    engine.apply(anvil_iso::VizEvent::AgentProfileChanged {
        project_id: "*".into(),
        profile_id: "periodic-drift-timer".into(),
        profile_name: "Periodic Drift Watch".into(),
        enabled: true,
        action: "upserted".into(),
        has_stack_drained_listener: false,
        has_agent_settled_listener: false,
        timer_interval_secs: Some(1800),
        description: "Periodic 30m API contract drift check".into(),
        access: "read_only".into(),
        skills: vec!["pulse-api-rules".into()],
        process_contexts: vec![],
        allowed_tools: vec!["git_diff".into(), "read_file".into()],
        model: Some("gpt-6.2-sol".into()),
        agent_kind: "specialist".into(),
        origin: "operator".into(),
        backing_project_id: None,
    });
    engine.apply(anvil_iso::VizEvent::SpecialistAgentUpdated {
        project_id: "pulse-flags".into(),
        profile_id: "post-batch-griller".into(),
        profile_name: "Post-Batch Griller".into(),
        trigger: "stack_drained".into(),
        access: "read_only".into(),
        status: "running".into(),
        target_harness: None,
        skills: vec!["grill-me".into()],
        summary: "Inspecting completed stack".into(),
        findings: Vec::new(),
        model: None,
        input_tokens: 0,
        output_tokens: 0,
    });
    engine.apply(anvil_iso::VizEvent::FactoryCapabilityStarted {
        factory_id: "agent_hall:post-batch-griller".into(),
        call_id: "spec-call-1".into(),
        invocation_id: "tc-1".into(),
        capability_name: "git_diff".into(),
        capability_kind: "tool".into(),
        arguments_summary: "{}".into(),
    });

    let scene = engine.render_scene();

    // 1. Global Scheduler + Shared Read-Only Agent Hall exist, ZERO per-project `agents:*` floors, and zero overlaps!
    let sched_node = scene
        .nodes
        .iter()
        .find(|n| n.node_id == "scheduler")
        .expect("global scheduler node must exist");
    let hall_node = scene
        .nodes
        .iter()
        .find(|n| n.node_id == "agent_hall")
        .expect("shared agent_hall node must exist");
    assert!(
        !scene.nodes.iter().any(|n| n.node_id.starts_with("agents:")),
        "per-project agents:* side floors must be removed"
    );
    let proj_node = scene
        .nodes
        .iter()
        .find(|n| n.node_id == "project:0")
        .expect("project:0 node");
    let fs_node = scene
        .nodes
        .iter()
        .find(|n| n.node_id == "fs:pulse-flags@local")
        .expect("fs:pulse-flags@local node");
    assert!(
        !sched_node.bounds.intersects_xy(&hall_node.bounds, 0.2),
        "scheduler {:?} must not overlap agent_hall {:?}",
        sched_node.bounds,
        hall_node.bounds
    );
    assert!(
        !hall_node.bounds.intersects_xy(&proj_node.bounds, 0.2),
        "agent_hall {:?} must not overlap project:0 {:?}",
        hall_node.bounds,
        proj_node.bounds
    );
    assert!(
        !hall_node.bounds.intersects_xy(&fs_node.bounds, 0.2),
        "agent_hall {:?} must not overlap fs:pulse-flags {:?}",
        hall_node.bounds,
        fs_node.bounds
    );

    // 2. Old hovering `pspec_*` cubes on the main Project Floor are completely gone!
    assert!(
        !scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Box { id, .. } if id.starts_with("pspec_")
        )),
        "old hovering pspec_* cubes must not appear on main project floor"
    );

    // 3. Both Shared Read-Only agents render as full Mini LLM Factories on `agent_hall`!
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, face_label: Some(lbl), .. }
            if id == "spec_llm_global_post-batch-griller_model" && lbl == "LLM…"
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, face_label: Some(lbl), .. }
            if id == "spec_llm_global_periodic-drift-timer_model" && lbl == "LLM"
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, face_label: Some(lbl), .. }
            if id == "spec_trig_global_periodic-drift-timer" && lbl == "TMR·30m"
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, .. }
            if id == "spec_ctx_global_post-batch-griller"
    )));

    // 4. Live calling tool (`git_diff`) pops with active wire from Mini LLM + context wires from target project's Work History & FS Island!
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Connector { id, animated: true, .. }
            if id == "conn_spec_llm_tool_global_post-batch-griller_git_diff"
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Connector { id, animated: true, .. }
            if id == "conn_hist_to_global_agent_pulse-flags_post-batch-griller"
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Connector { id, animated: true, .. }
            if id == "conn_fs_to_global_agent_pulse-flags_post-batch-griller"
    )));
}

#[test]
fn pm_inbox_queue_renders_active_and_queued_envelopes_without_overlapping_floor_elements() {
    let mut engine = IsoSceneEngine::new();
    engine.apply(anvil_iso::VizEvent::ProjectUpserted {
        project_id: "pulse-flags".into(),
        name: "Pulse Flags".into(),
        summary: "Feature flag service".into(),
        default_agent: "pi".into(),
    });
    engine.apply(anvil_iso::VizEvent::PmInboxUpdated {
        project_id: "pulse-flags".into(),
        active: Some(anvil_iso::PmInboxItemViz {
            id: "pmq-1".into(),
            source_kind: "chat".into(),
            label: "[new_work] Add /api/flags/stats".into(),
            active: true,
        }),
        queued: vec![
            anvil_iso::PmInboxItemViz {
                id: "pmq-2".into(),
                source_kind: "scheduler".into(),
                label: "Impatient Grill-Me Check · scheduled_interval".into(),
                active: false,
            },
            anvil_iso::PmInboxItemViz {
                id: "pmq-3".into(),
                source_kind: "checkpoint".into(),
                label: "agent_settled:pi".into(),
                active: false,
            },
        ],
    });

    let scene = engine.render_scene();
    let find_box = |target_id: &str| -> (f64, f64, f64, f64) {
        scene
            .primitives
            .iter()
            .find_map(|p| match p {
                anvil_iso::RenderPrimitive::Box { id, x, y, w, d, .. } if id == target_id => {
                    Some((*x, *y, *x + *w, *y + *d))
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing box primitive {target_id}"))
    };

    let inbox = find_box("pm_inbox_pulse-flags");
    for other_id in [
        "pbadge_pulse-flags",
        "pprop_git_pulse-flags",
        "pagent_housing_pulse-flags",
        "pplinth_pulse-flags",
    ] {
        let other = find_box(other_id);
        let overlaps = inbox.0 < other.2 && inbox.2 > other.0 && inbox.1 < other.3 && inbox.3 > other.1;
        assert!(
            !overlaps,
            "pm_inbox_pulse-flags {inbox:?} must not overlap {other_id} {other:?}"
        );
    }

    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, face_label: Some(lbl), .. }
            if id == "pm_inbox_active_pulse-flags" && lbl == "CHAT"
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, face_label: Some(lbl), .. }
            if id == "pm_inbox_q_pulse-flags_0" && lbl == "SCHED"
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, face_label: Some(lbl), .. }
            if id == "pm_inbox_q_pulse-flags_1" && lbl == "CHK"
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::IsoBadge { id, text, pulse: true, .. }
            if id == "pm_inbox_badge_pulse-flags" && text == "Q·2"
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Connector { id, animated: true, .. }
            if id == "conn_pm_inbox_to_llm_pulse-flags"
    )));

    // Draining back to idle removes active/queued envelopes and badge cleanly.
    engine.apply(anvil_iso::VizEvent::PmInboxUpdated {
        project_id: "pulse-flags".into(),
        active: None,
        queued: vec![],
    });
    let idle_scene = engine.render_scene();
    assert!(!idle_scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::IsoBadge { id, .. } if id == "pm_inbox_badge_pulse-flags"
    )));
    assert!(idle_scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, face_label: Some(lbl), dashed: true, .. }
            if id == "pm_inbox_pulse-flags" && lbl == "inbox"
    )));
}

#[test]
fn shared_agent_hall_renders_distinct_personas_nameplates_wider_spacing_and_self_tune_wire() {
    let mut engine = IsoSceneEngine::new();
    engine.apply(anvil_iso::VizEvent::ProjectUpserted {
        project_id: "pulse-flags".into(),
        name: "Pulse Flags".into(),
        summary: "Feature flags".into(),
        default_agent: "pi".into(),
    });
    engine.apply(anvil_iso::VizEvent::AgentProfileChanged {
        project_id: "*".into(),
        profile_id: "drift-watch".into(),
        profile_name: "Drift Watch".into(),
        enabled: true,
        action: "upserted".into(),
        has_stack_drained_listener: false,
        has_agent_settled_listener: false,
        timer_interval_secs: None,
        description: "Sentinel drift inspector".into(),
        access: "read_only".into(),
        skills: vec![],
        process_contexts: vec![],
        allowed_tools: vec!["git_diff".into(), "read_file".into()],
        model: None,
        agent_kind: "specialist".into(),
        origin: "operator".into(),
        backing_project_id: None,
    });
    engine.apply(anvil_iso::VizEvent::AgentProfileChanged {
        project_id: "*".into(),
        profile_id: "grill-me-scout".into(),
        profile_name: "Grill-Me Scout".into(),
        enabled: true,
        action: "upserted".into(),
        has_stack_drained_listener: false,
        has_agent_settled_listener: false,
        timer_interval_secs: None,
        description: "Inspector readiness scout".into(),
        access: "read_only".into(),
        skills: vec!["grill-me".into()],
        process_contexts: vec![],
        allowed_tools: vec!["git_diff".into(), "read_file".into()],
        model: None,
        agent_kind: "specialist".into(),
        origin: "operator".into(),
        backing_project_id: None,
    });
    engine.apply(anvil_iso::VizEvent::ScheduledTaskChanged {
        task_id: "sched-tune-1".into(),
        project_id: "pulse-flags".into(),
        title: "Readiness Probe".into(),
        prompt: "Check readiness.".into(),
        schedule_kind: "interval".into(),
        interval_secs: Some(45),
        next_run_at: "2026-12-07T16:40:00Z".into(),
        target_kind: "run_agent".into(),
        target_agent_id: Some("grill-me-scout".into()),
        required_harness: Some("agy".into()),
        required_model: Some("gemini-4-neon-high".into()),
        enabled: true,
        fire_count: 2,
        action: "self_tuned".into(),
    });

    let scene = engine.render_scene();

    // 1. Generous aisle gap >= 3.8 cells between sibling agent factories on agent_hall!
    let bay_box = |id_match: &str| -> (f64, f64) {
        scene
            .primitives
            .iter()
            .find_map(|p| match p {
                anvil_iso::RenderPrimitive::Box { id, x, w, .. } if id == id_match => Some((*x, *x + *w)),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing bay {id_match}"))
    };
    let (d_min, d_max) = bay_box("spec_bay_global_drift-watch");
    let (g_min, _g_max) = bay_box("spec_bay_global_grill-me-scout");
    assert!(
        g_min - d_max >= 3.5,
        "expected generous spacing >= 3.5 cells between agent bays (drift ends at {d_max}, grill starts at {g_min}; d_min={d_min})"
    );

    // 2. Distinct personality props (RADAR for Drift Watch vs SCAN for Grill-Me Scout)!
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, face_label: Some(lbl), .. }
            if id == "spec_prop_global_drift-watch" && lbl == "RADAR"
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, face_label: Some(lbl), .. }
            if id == "spec_prop_global_grill-me-scout" && lbl == "SCAN"
    )));

    // 3. Reusable first-class `RoadsideBanner` components render across Agent Hall, Global Scheduler,
    //    Global Context, and Project floors with ZERO stacked floating badges!
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::RoadsideBanner { id, headline, .. }
            if id == "banner_agent_global_grill-me-scout" && headline.contains("GRILL-ME SCOUT")
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::RoadsideBanner { id, headline, .. }
            if id == "banner_agent_global_drift-watch" && headline.contains("DRIFT WATCH")
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::RoadsideBanner { id, headline, .. }
            if id == "banner_scheduler" && headline.contains("GLOBAL SCHEDULER")
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::RoadsideBanner { id, headline, .. }
            if id == "banner_global" && headline.contains("GLOBAL CONTEXT")
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::RoadsideBanner { id, headline, .. }
            if id == "banner_project_pulse-flags" && headline.contains("PULSE FLAGS")
    )));
    assert!(
        !scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::IsoBadge { id, .. }
                if id.starts_with("spec_name_badge_") || id.starts_with("spec_trig_badge_")
        )),
        "must not stack floating name/trigger badges on top of the agent factory"
    );

    // 4. Self-tuning dial & animated green feedback wire back to Global Scheduler!
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, face_label: Some(lbl), .. }
            if id == "spec_tuner_global_grill-me-scout" && lbl == "↻45s✓"
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Connector { id, animated: true, .. }
            if id == "conn_agent_tuned_sched_sched-tune-1"
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::IsoBadge { id, text, pulse: true, .. }
            if id == "sched_tuned_badge_sched-tune-1" && text.contains("SELF-TUNED")
    )));
}

#[test]
fn process_contexts_auto_expose_ask_pm_tool_and_nonblocking_ro_pm_side_thread_pod() {
    let mut engine = IsoSceneEngine::new();
    engine.apply(anvil_iso::VizEvent::ProjectUpserted {
        project_id: "pulse-flags".into(),
        name: "Pulse Flags".into(),
        summary: "Feature flag service".into(),
        default_agent: "pi".into(),
    });
    // Agent A attaches `project-stacks` (0 tools) + `pm-confer` (auto-registers `ask_project_manager`)
    engine.apply(anvil_iso::VizEvent::AgentProfileChanged {
        project_id: "*".into(),
        profile_id: "grill-me-scout".into(),
        profile_name: "Grill-Me Scout".into(),
        enabled: true,
        action: "upserted".into(),
        has_stack_drained_listener: false,
        has_agent_settled_listener: false,
        timer_interval_secs: None,
        description: "Readiness scout with PM confer process context".into(),
        access: "read_only".into(),
        skills: vec!["grill-me".into()],
        process_contexts: vec!["project-stacks".into(), "pm-confer".into()],
        allowed_tools: vec!["git_diff".into(), "read_file".into()],
        model: None,
        agent_kind: "specialist".into(),
        origin: "operator".into(),
        backing_project_id: None,
    });
    // Agent B attaches ONLY `project-stacks` (context-only, 0 auto tools!)
    engine.apply(anvil_iso::VizEvent::AgentProfileChanged {
        project_id: "*".into(),
        profile_id: "drift-watch".into(),
        profile_name: "Drift Watch".into(),
        enabled: true,
        action: "upserted".into(),
        has_stack_drained_listener: false,
        has_agent_settled_listener: false,
        timer_interval_secs: None,
        description: "Drift watch with stacks context only".into(),
        access: "read_only".into(),
        skills: vec![],
        process_contexts: vec!["project-stacks".into()],
        allowed_tools: vec!["git_diff".into(), "read_file".into()],
        model: None,
        agent_kind: "specialist".into(),
        origin: "operator".into(),
        backing_project_id: None,
    });
    // Simultaneous non-blocking RO·PM side-thread consultation runs WHILE working PM inbox is busy!
    engine.apply(anvil_iso::VizEvent::PmInboxUpdated {
        project_id: "pulse-flags".into(),
        active: Some(anvil_iso::PmInboxItemViz {
            id: "pmq-1".into(),
            source_kind: "chat".into(),
            label: "Active working PM turn".into(),
            active: true,
        }),
        queued: vec![],
    });
    engine.apply(anvil_iso::VizEvent::ReadOnlyPmConsultUpdated {
        consult_id: "ropm-test1".into(),
        project_id: "pulse-flags".into(),
        requester_profile_id: "grill-me-scout".into(),
        status: "running".into(),
        question_preview: "Is omitting DB ping on /api/flags/health intentional per KB?".into(),
        answer_preview: None,
        model: None,
        input_tokens: 0,
        output_tokens: 0,
    });

    let scene = engine.render_scene();

    // 1. `grill-me-scout` auto-exposes `ask_project_manager` ("ask pm") on its Tool Deck + `STACKS+PM·CONFER` context badge!
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, face_label: Some(lbl), .. }
            if id == "spec_tool_global_grill-me-scout_ask_project_manager" && lbl == "ask pm"
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, face_label: Some(lbl), .. }
            if id == "spec_ctx_global_grill-me-scout" && lbl.contains("STACKS") && lbl.contains("PM")
    )));
    // 2. `drift-watch` (only `project-stacks`) does NOT get `ask_project_manager`!
    assert!(!scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, .. }
            if id == "spec_tool_global_drift-watch_ask_project_manager"
    )));
    // 3. Simultaneous cyan `RO·PM` side-thread pod renders cleanly north of `p_in_dock` & west of `pm_inbox` (ZERO overlap)!
    let ro_pod = scene
        .primitives
        .iter()
        .find_map(|p| match p {
            anvil_iso::RenderPrimitive::Box {
                id,
                x,
                y,
                w,
                d,
                face_label: Some(lbl),
                ..
            } if id == "pm_ro_consult_pulse-flags" && lbl == "RO·PM" => Some((*x, *y, *w, *d)),
            _ => None,
        })
        .expect("expected pm_ro_consult_pulse-flags RO·PM pod");
    let dock = scene
        .primitives
        .iter()
        .find_map(|p| match p {
            anvil_iso::RenderPrimitive::PortDock { id, x, y, w, d, .. }
                if id == "p_in_dock_pulse-flags" =>
            {
                Some((*x, *y, *w, *d))
            }
            _ => None,
        })
        .expect("expected p_in_dock_pulse-flags");
    let inbox = scene
        .primitives
        .iter()
        .find_map(|p| match p {
            anvil_iso::RenderPrimitive::Box { id, x, y, w, d, .. }
                if id == "pm_inbox_pulse-flags" =>
            {
                Some((*x, *y, *w, *d))
            }
            _ => None,
        })
        .expect("expected pm_inbox_pulse-flags");

    assert!(
        ro_pod.1 + ro_pod.3 < dock.1,
        "RO·PM pod (y={}..{}) must sit cleanly north of p_in_dock (y={})",
        ro_pod.1,
        ro_pod.1 + ro_pod.3,
        dock.1
    );
    assert!(
        ro_pod.0 + ro_pod.2 < inbox.0,
        "RO·PM pod (x={}..{}) must sit cleanly west of pm_inbox (x={})",
        ro_pod.0,
        ro_pod.0 + ro_pod.2,
        inbox.0
    );
    // 4. Both live animated cyan wires connect agent_hall -> RO·PM -> pplinth!
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Connector { id, animated: true, .. }
            if id == "conn_agent_to_ro_pm_pulse-flags"
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Connector { id, animated: true, .. }
            if id == "conn_ro_pm_to_plinth_pulse-flags"
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::IsoBadge { id, text, pulse: true, .. }
            if id == "pm_ro_badge_pulse-flags" && text.contains("RO·PM")
    )));
}

#[test]
fn system_ops_gate_renders_building_eight_tool_board_and_live_tool_pulse_without_overlap() {
    let mut engine = IsoSceneEngine::new();

    // 1. At idle, `lane_ops` building + macro-driven 8-tool SystemOps board render cleanly without overlapping neighbors!
    engine.apply(anvil_iso::VizEvent::ProjectUpserted {
        project_id: "hazy-trade".into(),
        name: "Hazy Trade".into(),
        summary: "Trading bot".into(),
        default_agent: "codex".into(),
    });
    let idle = engine.render_scene();
    let ops_node = idle
        .nodes
        .iter()
        .find(|n| n.node_id == "lane_ops")
        .expect("expected lane_ops node at idle");
    for neighbor_id in ["lane_q", "router_splitter", "project:0"] {
        let neighbor = idle
            .nodes
            .iter()
            .find(|n| n.node_id == neighbor_id)
            .unwrap_or_else(|| panic!("expected neighbor {neighbor_id}"));
        assert!(
            !ops_node.bounds.intersects_xy(&neighbor.bounds, 0.5),
            "lane_ops ({:?}) must not overlap {neighbor_id} ({:?})",
            ops_node.bounds,
            neighbor.bounds
        );
    }

    assert!(
        idle.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Box { id, .. } if id == "ftool_deck_system_ops"
        )),
        "expected macro-driven ftool_deck_system_ops tool board at idle"
    );
    for tool_name in [
        "inspect_cluster_nodes",
        "discover_mesh_peers",
        "diagnose_node_connection",
        "connect_peer_node",
        "inspect_runtime_config",
        "update_runtime_config",
        "manage_node_capabilities",
        "generate_node_join_guide",
        "run_ops_code",
        "install_browser_stack",
        "run_browser_cua",
        "browser_handoff",
    ] {
        let expected_id = format!("ftool_system_ops_{tool_name}");
        assert!(
            idle.primitives.iter().any(|p| matches!(
                p,
                anvil_iso::RenderPrimitive::Box { id, .. } if id == &expected_id
            )),
            "expected SystemOps tool cube `{expected_id}` on ftool_deck_system_ops"
        );
    }

    // 2. Route a system_ops clause -> verify conveyor parcel, live tool call pulse, and answer arc!
    iso_emit!(
        engine,
        BurstCategorized {
            burst_id: "b-ops".into(),
            model: "gpt-6.2-sol".into(),
            clause_count: 1,
            input_tokens: 120,
            output_tokens: 60,
        }
    );
    iso_emit!(
        engine,
        ClauseRouted {
            burst_id: "b-ops".into(),
            clause_index: 0,
            lane: "system_ops".into(),
            project_id: None,
            work_id: None,
            priority: 0,
            intent: "question".into(),
            title: "Connect archlinux node".into(),
            directive: "Check why archlinux is not showing up and connect it".into(),
            reasoning: "Internal cluster node management".into(),
            action_summary: "routed system_ops".into(),
        }
    );
    iso_emit!(
        engine,
        ResponderStarted {
            call_id: "ops-call-1".into(),
            burst_id: "b-ops".into(),
            lane: "system_ops".into(),
            project_id: None,
            model: Some("gpt-6.2-sol".into()),
            uses_global_context: true,
            input_preview: "Check why archlinux is not showing up".into(),
            context_preview: "- ubuntu-wsl (leader)".into(),
        }
    );
    iso_emit!(
        engine,
        FactoryCapabilityStarted {
            factory_id: "system_ops".into(),
            call_id: "ops-call-1".into(),
            invocation_id: "ops-call-1:connect_peer_node:t1".into(),
            capability_name: "connect_peer_node".into(),
            capability_kind: "tool".into(),
            arguments_summary: r#"{"addr":"http://100.88.140.200:4180"}"#.into(),
        }
    );

    let active = engine.render_scene();
    assert!(
        active.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::ConveyorParcel {
                target_node_id,
                exit_id,
                shape: anvil_iso::ParcelShape::Loupe,
                glyph,
                ..
            } if target_node_id == "lane_ops" && exit_id == "exit_ops" && glyph == "OPS"
        )),
        "expected OPS ConveyorParcel routing via exit_ops to lane_ops"
    );
    assert!(
        active.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Connector { id, animated: true, .. }
                if id == "conn_llm_to_ftool_system_ops_connect_peer_node"
        )),
        "expected animated beam to connect_peer_node tool cube on lane_ops"
    );

    iso_emit!(
        engine,
        FactoryCapabilityCompleted {
            factory_id: "system_ops".into(),
            call_id: "ops-call-1".into(),
            invocation_id: "ops-call-1:connect_peer_node:t1".into(),
            capability_name: "connect_peer_node".into(),
            capability_kind: "tool".into(),
            success: true,
            result_summary: "archlinux connected".into(),
        }
    );
    iso_emit!(
        engine,
        ResponderCompleted {
            call_id: "ops-call-1".into(),
            burst_id: "b-ops".into(),
            lane: "system_ops".into(),
            project_id: None,
            model: Some("gpt-6.2-sol".into()),
            input_tokens: 180,
            output_tokens: 75,
            output_preview: "Connected archlinux (online) to cluster.".into(),
        }
    );
    iso_emit!(
        engine,
        AssistantReplied {
            burst_id: "b-ops".into(),
            message_id: "msg-ops-1".into(),
            seq: 2,
            lane: "system_ops".into(),
            project_id: None,
            content: "Connected archlinux (online) to cluster.".into(),
        }
    );

    let done = engine.render_scene();
    assert!(
        done.routes
            .iter()
            .any(|r| r.flow_kind == "answer" && r.from_node_id == "lane_ops"),
        "expected outgoing answer arc from lane_ops"
    );
}

#[test]
fn cluster_mesh_renders_leader_and_archlinux_peer_with_jit_replication() {
    let mut engine =
        IsoSceneEngine::new();

    engine.set_daemon_topology(Some(anvil_iso::DaemonTopologyViz {
        attached: true,
        role: "leader".into(),
        term: 7,
        node_id: "node-wsl".into(),
        node_label: "ubuntu-wsl".into(),
        mesh_provider: "static".into(),
        self_os: "linux".into(),
        self_environment: "wsl".into(),
        self_capabilities: vec!["docker".into(), "linux".into(), "wsl".into()],
        self_harnesses: vec!["agy".into(), "claude".into(), "codex".into(), "pi".into()],
        peers: vec![anvil_iso::DaemonPeerViz {
            node_id: "node-arch".into(),
            label: "archlinux".into(),
            role: "follower".into(),
            mesh_provider: "static".into(),
            online: true,
            os: "linux".into(),
            environment: "archlinux".into(),
            capabilities: vec!["archlinux".into(), "linux".into()],
            harnesses: vec!["codex".into()],
            ..Default::default()
        }],
        ..Default::default()
    }));

    iso_emit!(
        engine,
        ProjectUpserted {
            project_id: "pulse-echo".into(),
            name: "Pulse Echo".into(),
            summary: "Cross-node Rust CLI".into(),
            default_agent: "codex".into(),
        }
    );
    iso_emit!(
        engine,
        WorkspaceReplicated {
            project_id: "pulse-echo".into(),
            source_worker_id: "node-wsl".into(),
            target_worker_id: "node-arch".into(),
            target_path: "/var/lib/anvil-agentd/workspaces/pulse-echo".into(),
            branch: Some("main".into()),
            commit_sha: Some("abc1234".into()),
            dirty_snapshot: true,
            bytes_transferred: 4096,
            sync_generation: 2,
        }
    );
    iso_emit!(
        engine,
        ProjectPropertiesUpdated {
            project_id: "pulse-echo".into(),
            git_repo_state: "acquired".into(),
            worker_id: "node-arch".into(),
            workspace_path: Some("/var/lib/anvil-agentd/workspaces/pulse-echo".into()),
            verified_git: true,
            preferred_harness: "codex".into(),
            preferred_model: "gpt-6.2-sol".into(),
            builder_paused: false,
            desired_worktree_limit: 2,
        }
    );

    let scene = engine.render_scene();
    let cluster_node = scene
        .nodes
        .iter()
        .find(|n| n.node_id == "cluster_mesh")
        .expect("draggable cluster_mesh station must be rendered when attached");

    // Verify cluster_mesh never overlaps outbound_bus, global, scheduler, or project:0!
    for other in &scene.nodes {
        if other.node_id == "cluster_mesh" {
            continue;
        }
        assert!(
            !cluster_node.bounds.intersects_xy(&other.bounds, 0.5),
            "cluster_mesh bounds {:?} must not overlap {} bounds {:?}",
            cluster_node.bounds,
            other.node_id,
            other.bounds
        );
    }

    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::ModelTag { id, model_label, .. }
                if id == "cluster_node_tag_0" && model_label == "ubuntu-wsl"
        )),
        "expected Leader ModelTag for ubuntu-wsl on cluster_mesh"
    );
    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::ModelTag { id, model_label, status, .. }
                if id == "cluster_node_tag_1" && model_label == "archlinux" && status != "failed"
        )),
        "expected online Peer ModelTag for archlinux on cluster_mesh"
    );
    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::FloorCaption { id, title, .. }
                if id == "daemon_leader_port_caption" && title.contains("UBUNTU-WSL")
        )),
        "expected LEADER GATE caption to include host label UBUNTU-WSL"
    );
    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Connector { id, animated: true, .. }
                if id == "conn_cluster_bus_0_1"
        )),
        "expected animated mesh interconnect bus between ubuntu-wsl and archlinux"
    );
    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Connector { id, animated: true, .. }
                if id == "conn_cluster_jit_sync_2"
        )),
        "expected animated JIT git bundle sync connector for generation 2"
    );
    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::IsoBadge { id, text, .. }
                if id == "badge_cluster_jit_sync_2" && text.contains("pulse-echo") && text.contains("dirty")
        )),
        "expected JIT sync badge on cluster_mesh"
    );
    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Connector { id, .. }
                if id == "conn_cluster_peer_to_proj_pulse-echo"
        )),
        "expected live remote exec link from archlinux cluster bay to pulse-echo project card"
    );
}

#[test]
fn project_card_distinguishes_cluster_unbound_local_and_remote_hosts_cleanly() {
    let mut engine =
        IsoSceneEngine::new();

    engine.set_daemon_topology(Some(anvil_iso::DaemonTopologyViz {
        attached: true,
        role: "leader".into(),
        term: 9,
        node_id: "node-wsl".into(),
        node_label: "ubuntu-wsl".into(),
        mesh_provider: "static".into(),
        self_os: "linux".into(),
        self_environment: "wsl".into(),
        self_capabilities: vec!["linux".into(), "wsl".into()],
        self_harnesses: vec!["codex".into(), "pi".into()],
        peers: vec![anvil_iso::DaemonPeerViz {
            node_id: "node-arch".into(),
            label: "archlinux".into(),
            role: "follower".into(),
            mesh_provider: "static".into(),
            online: true,
            os: "linux".into(),
            environment: "archlinux".into(),
            capabilities: vec!["archlinux".into(), "linux".into()],
            harnesses: vec!["codex".into()],
            ..Default::default()
        }],
        ..Default::default()
    }));

    // 1. Unbound cluster project (no workspace yet)
    iso_emit!(
        engine,
        ProjectUpserted {
            project_id: "zeezeezaza".into(),
            name: "zeezeezaza".into(),
            summary: "Cluster project without host checkout".into(),
            default_agent: "pi".into(),
        }
    );
    // 2. Local Leader-bound project (ubuntu-wsl)
    iso_emit!(
        engine,
        ProjectUpserted {
            project_id: "local-app".into(),
            name: "Local App".into(),
            summary: "Running on ubuntu-wsl".into(),
            default_agent: "codex".into(),
        }
    );
    iso_emit!(
        engine,
        ProjectPropertiesUpdated {
            project_id: "local-app".into(),
            git_repo_state: "acquired".into(),
            worker_id: "node-wsl".into(),
            workspace_path: Some("/home/user/.local/share/anvil-agentd/workspaces/local-app".into()),
            verified_git: true,
            preferred_harness: "codex".into(),
            preferred_model: "gpt-6.2-sol".into(),
            builder_paused: false,
            desired_worktree_limit: 3,
        }
    );
    // 3. Remote Peer-bound project (archlinux)
    iso_emit!(
        engine,
        ProjectUpserted {
            project_id: "arch-app".into(),
            name: "Arch App".into(),
            summary: "Running on archlinux".into(),
            default_agent: "codex".into(),
        }
    );
    iso_emit!(
        engine,
        ProjectPropertiesUpdated {
            project_id: "arch-app".into(),
            git_repo_state: "acquired".into(),
            worker_id: "node-arch".into(),
            workspace_path: Some("/var/lib/anvil-agentd/workspaces/arch-app".into()),
            verified_git: true,
            preferred_harness: "codex".into(),
            preferred_model: "gpt-6.2-sol".into(),
            builder_paused: false,
            desired_worktree_limit: 3,
        }
    );

    let scene = engine.render_scene();

    // Projects always run on the Leader -> NO redundant host-ownership `phost_badge_*` pills on project buildings!
    assert!(
        !scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::IsoBadge { id, .. } if id.starts_with("phost_badge_")
        )),
        "Leader project buildings must not display redundant host-ownership pills"
    );

    // Unbound project: `unbound · cluster` builder tag, NO node platform island, NO cluster_mesh wire!
    assert!(
        !scene
            .nodes
            .iter()
            .any(|n| n.node_id.starts_with("fs:zeezeezaza")),
        "unbound project must not spawn a node platform island"
    );
    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::ModelTag { id, detail: Some(d), .. }
                if id == "pbuilder_model_tag_zeezeezaza" && d.contains("unbound · cluster") && !d.contains("ubuntu-wsl")
        )),
        "unbound project builder tag must say `unbound · cluster`, never `@ ubuntu-wsl`"
    );
    assert!(
        !scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Connector { id, .. }
                if id.ends_with("_zeezeezaza") && id.starts_with("conn_cluster_")
        )),
        "unbound project must not draw a host ownership wire from cluster_mesh"
    );

    // Local Leader-bound project: cyan UBUNTU-WSL node platform island + local cluster wire!
    assert!(
        scene
            .nodes
            .iter()
            .any(|n| n.node_id == "fs:local-app@node-wsl" && n.accent == "#0891b2"),
        "expected cyan UBUNTU-WSL node platform island for local-app"
    );
    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Connector { id, .. }
                if id == "conn_cluster_local_to_proj_local-app"
        )),
        "expected local cluster link from ubuntu-wsl bay on cluster_mesh to local-app node island"
    );

    // Remote Peer-bound project: blue ARCHLINUX node platform island + peer cluster wire!
    assert!(
        scene
            .nodes
            .iter()
            .any(|n| n.node_id == "fs:arch-app@node-arch" && n.accent == "#2563eb"),
        "expected blue ARCHLINUX node platform island for arch-app"
    );
    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Connector { id, .. }
                if id == "conn_cluster_peer_to_proj_arch-app"
        )),
        "expected peer cluster link from archlinux bay on cluster_mesh to arch-app node island"
    );
}

#[test]
fn project_manager_consult_system_ops_renders_tool_cube_beam_and_ops_return_dock_parcel() {
    let mut engine = IsoSceneEngine::new();

    engine.apply(anvil_iso::VizEvent::ProjectUpserted {
        project_id: "hazy-trade".into(),
        name: "Hazy Trade".into(),
        summary: "Trading bot".into(),
        default_agent: "codex".into(),
    });
    engine.apply(anvil_iso::VizEvent::ProjectToolCallStarted {
        call_id: "pm-ops-1".into(),
        tool_call_id: "tc-pm-ops-1".into(),
        burst_id: "b-pm-ops".into(),
        project_id: "hazy-trade".into(),
        tool_name: "consult_system_ops".into(),
        arguments_summary: r#"{"target_node":"archlinux","topic":"host_env"}"#.into(),
    });
    engine.apply(anvil_iso::VizEvent::ProjectSignalEmitted {
        signal_id: "ops-pkt-1".into(),
        project_id: "hazy-trade".into(),
        source_kind: "system_ops".into(),
        source_id: "ops-pkt-1".into(),
        source_label: "System Ops (archlinux)".into(),
        trigger_reason: "ops_completed:host_env".into(),
        summary: "READY: verified bash & git on archlinux".into(),
        completed_work_ids: vec![],
        proposed_work_titles: vec![],
    });

    let scene = engine.render_scene();
    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Box { id, .. }
                if id == "ptool_hazy-trade_consult_system_ops"
        )),
        "expected consult_system_ops cube on hazy-trade PM tool board"
    );
    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Box { id, face_label: Some(lbl), .. }
                if id == "pdock_pkt_hazy-trade" && lbl == "OPS"
        )),
        "expected OPS parcel on hazy-trade Docking Pad"
    );
    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Connector { id, animated: true, .. }
                if id == "conn_ops_to_dock_hazy-trade"
        )),
        "expected animated return wire conn_ops_to_dock_hazy-trade from lane_ops to hazy-trade DOCK"
    );
}

#[test]
fn run_token_tracker_aggregates_and_deduplicates_control_plane_and_builders() {
    let mut engine = IsoSceneEngine::new();

    // 1. Live BurstCategorized + matching durable LlmUsageRecorded (must NOT double count).
    let events = vec![
        anvil_iso::VizEvent::BurstCategorized {
            burst_id: "burst-1".into(),
            model: "gpt-6.2-sol".into(),
            clause_count: 2,
            input_tokens: 500,
            output_tokens: 120,
        },
        anvil_iso::VizEvent::LlmUsageRecorded {
            call_id: "cat:burst-1".into(),
            lane: "categorizer".into(),
            project_id: None,
            source_label: "Categorizer".into(),
            model: Some("gpt-6.2-sol".into()),
            input_tokens: 500,
            output_tokens: 120,
            cached_input_tokens: 0,
        },
        // 2. Live ResponderCompleted + matching durable LlmUsageRecorded (must NOT double count).
        anvil_iso::VizEvent::ResponderCompleted {
            call_id: "pm-call-7".into(),
            burst_id: "burst-1".into(),
            lane: "project".into(),
            project_id: Some("alpha".into()),
            model: Some("gpt-6.2-sol".into()),
            input_tokens: 1200,
            output_tokens: 300,
            output_preview: "queued work".into(),
        },
        anvil_iso::VizEvent::LlmUsageRecorded {
            call_id: "resp:pm-call-7".into(),
            lane: "project".into(),
            project_id: Some("alpha".into()),
            source_label: "PM (alpha)".into(),
            model: Some("gpt-6.2-sol".into()),
            input_tokens: 1200,
            output_tokens: 300,
            cached_input_tokens: 0,
        },
        // 3. OutboundComposeCompleted + OutboundDelivered sharing batch_id (must NOT double count).
        anvil_iso::VizEvent::OutboundComposeCompleted {
            batch_id: "ob-9".into(),
            call_id: "ob-call-9".into(),
            model: Some("gpt-6.2-sol".into()),
            input_tokens: 400,
            output_tokens: 80,
            item_count: 2,
            output_preview: "combined".into(),
        },
        anvil_iso::VizEvent::OutboundDelivered {
            batch_id: "ob-9".into(),
            mode: "composed".into(),
            items: Vec::new(),
            composed: true,
            fallback_used: false,
            fallback_error: None,
            model: Some("gpt-6.2-sol".into()),
            input_tokens: 400,
            output_tokens: 80,
            message_id: "m-10".into(),
            seq: 10,
            lane: "bus_composed".into(),
            project_id: Some("alpha".into()),
            burst_id: Some("burst-1".into()),
            content: "combined".into(),
            widgets: Vec::new(),
            telemetry: None,
            destination: Some("local_chat".into()),
        },
        anvil_iso::VizEvent::LlmUsageRecorded {
            call_id: "out:ob-9".into(),
            lane: "outbound_composer".into(),
            project_id: None,
            source_label: "Outbound Composer".into(),
            model: Some("gpt-6.2-sol".into()),
            input_tokens: 400,
            output_tokens: 80,
            cached_input_tokens: 0,
        },
        // 4. Read-only PM consult (running=0 ignored, completed counted once, replay skipped).
        anvil_iso::VizEvent::ReadOnlyPmConsultUpdated {
            consult_id: "consult-1".into(),
            project_id: "alpha".into(),
            requester_profile_id: "auditor".into(),
            status: "running".into(),
            question_preview: "status?".into(),
            answer_preview: None,
            model: None,
            input_tokens: 0,
            output_tokens: 0,
        },
        anvil_iso::VizEvent::ReadOnlyPmConsultUpdated {
            consult_id: "consult-1".into(),
            project_id: "alpha".into(),
            requester_profile_id: "auditor".into(),
            status: "completed".into(),
            question_preview: "status?".into(),
            answer_preview: Some("ok".into()),
            model: Some("gpt-6.2-sol".into()),
            input_tokens: 600,
            output_tokens: 150,
        },
        // 5. Specialist agent running (0) + completed (real tokens).
        anvil_iso::VizEvent::SpecialistAgentUpdated {
            project_id: "alpha".into(),
            profile_id: "auditor".into(),
            profile_name: "Auditor".into(),
            trigger: "manual".into(),
            access: "read_only".into(),
            status: "running".into(),
            target_harness: None,
            skills: Vec::new(),
            summary: "running".into(),
            findings: Vec::new(),
            model: None,
            input_tokens: 0,
            output_tokens: 0,
        },
        anvil_iso::VizEvent::SpecialistAgentUpdated {
            project_id: "alpha".into(),
            profile_id: "auditor".into(),
            profile_name: "Auditor".into(),
            trigger: "manual".into(),
            access: "read_only".into(),
            status: "pass".into(),
            target_harness: None,
            skills: Vec::new(),
            summary: "clean".into(),
            findings: Vec::new(),
            model: Some("gpt-6.2-sol".into()),
            input_tokens: 900,
            output_tokens: 250,
        },
        // 6. Coding builder incremental deltas (codex + claude).
        anvil_iso::VizEvent::BuilderTokenUsage {
            project_id: "alpha".into(),
            thread_id: "codex-t1".into(),
            worker_id: "local".into(),
            harness: "codex".into(),
            model: "gpt-5.4".into(),
            input_tokens: 10_000,
            output_tokens: 1_500,
            cached_input_tokens: 6_000,
        },
        anvil_iso::VizEvent::BuilderTokenUsage {
            project_id: "alpha".into(),
            thread_id: "codex-t1".into(),
            worker_id: "local".into(),
            harness: "codex".into(),
            model: "gpt-5.4".into(),
            input_tokens: 4_000,
            output_tokens: 500,
            cached_input_tokens: 3_000,
        },
        anvil_iso::VizEvent::BuilderTokenUsage {
            project_id: "beta".into(),
            thread_id: "claude-t2".into(),
            worker_id: "archlinux".into(),
            harness: "claude".into(),
            model: "claude-opus-4-6".into(),
            input_tokens: 8_000,
            output_tokens: 2_000,
            cached_input_tokens: 5_000,
        },
    ];

    for ev in &events {
        engine.apply(ev.clone());
    }

    let telemetry = engine.telemetry();
    let rt = &telemetry.run_tokens;

    // Control plane: 500+1200+400+600+900 = 3600 in; 120+300+80+150+250 = 900 out; total 4500, 5 calls
    assert_eq!(rt.control_plane.input_tokens, 3_600);
    assert_eq!(rt.control_plane.output_tokens, 900);
    assert_eq!(rt.control_plane.total_tokens, 4_500);
    assert_eq!(rt.control_plane.call_count, 5);

    // Builders: 10000+4000+8000 = 22000 in; 1500+500+2000 = 4000 out; 14000 cached; total 26000, 3 reports
    assert_eq!(rt.builders.input_tokens, 22_000);
    assert_eq!(rt.builders.output_tokens, 4_000);
    assert_eq!(rt.builders.cached_input_tokens, 14_000);
    assert_eq!(rt.builders.total_tokens, 26_000);
    assert_eq!(rt.builders.call_count, 3);

    // Grand total: 25600 in + 4900 out = 30500 total
    assert_eq!(rt.total.input_tokens, 25_600);
    assert_eq!(rt.total.output_tokens, 4_900);
    assert_eq!(rt.total.cached_input_tokens, 14_000);
    assert_eq!(rt.total.total_tokens, 30_500);

    // Per-lane checks
    assert_eq!(rt.by_lane["categorizer"].total_tokens, 620);
    assert_eq!(rt.by_lane["project_pm"].total_tokens, 1_500);
    assert_eq!(rt.by_lane["outbound_composer"].total_tokens, 480);
    assert_eq!(rt.by_lane["ro_pm"].total_tokens, 750);
    assert_eq!(rt.by_lane["specialist"].total_tokens, 1_150);
    assert_eq!(rt.by_lane["builder:codex"].total_tokens, 16_000);
    assert_eq!(rt.by_lane["builder:claude"].total_tokens, 10_000);

    // Per-project checks: alpha = PM(1500) + RO-PM(750) + Specialist(1150) + codex(16000) = 19400
    assert_eq!(rt.by_project["alpha"].total_tokens, 19_400);
    assert_eq!(rt.by_project["beta"].total_tokens, 10_000);

    // Helper matches live engine exactly
    assert_eq!(anvil_iso::compute_run_tokens_from_events(&events), *rt);

    // reset_state clears token counters completely
    engine.reset_state();
    assert_eq!(engine.telemetry().run_tokens.total.total_tokens, 0);
}

#[test]
fn composable_contexts_hub_renders_slabs_truthful_wires_overrides_and_zero_overlap() {
    use std::collections::BTreeMap;

    let mut engine = IsoSceneEngine::new();

    // Attach cluster mesh + register hazy-trade (pi builder) + one shared specialist agent.
    engine.set_daemon_topology(Some(anvil_iso::DaemonTopologyViz {
        attached: true,
        role: "leader".into(),
        term: 1,
        node_id: "node-ubuntu".into(),
        node_label: "ubuntu-wsl".into(),
        mesh_provider: "netbird".into(),
        self_os: "linux".into(),
        self_environment: "wsl".into(),
        self_capabilities: vec!["rust".into()],
        self_harnesses: vec!["pi".into(), "codex".into(), "claude".into()],
        peers: vec![anvil_iso::DaemonPeerViz {
            node_id: "node-arch".into(),
            label: "archlinux".into(),
            role: "follower".into(),
            mesh_provider: "netbird".into(),
            online: true,
            os: "linux".into(),
            environment: "wsl".into(),
            capabilities: vec!["rust".into()],
            harnesses: vec!["pi".into(), "codex".into(), "claude".into()],
            ..Default::default()
        }],
        ..Default::default()
    }));

    engine.apply(anvil_iso::VizEvent::ProjectUpserted {
        project_id: "hazy-trade".into(),
        name: "HazyTrade".into(),
        summary: "Trading repo".into(),
        default_agent: "pi".into(),
    });
    engine.apply(anvil_iso::VizEvent::ProjectPropertiesUpdated {
        project_id: "hazy-trade".into(),
        git_repo_state: "acquired".into(),
        worker_id: "node-arch".into(),
        workspace_path: Some("/var/lib/anvil-agentd/workspaces/hazy-trade".into()),
        verified_git: true,
        preferred_harness: "pi".into(),
        preferred_model: "openai-codex/gpt-6.2-sol".into(),
        builder_paused: false,
        desired_worktree_limit: 3,
    });
    engine.apply(anvil_iso::VizEvent::AgentProfileChanged {
        project_id: "*".into(),
        profile_id: "post-batch-griller".into(),
        profile_name: "Post-Batch Griller".into(),
        enabled: true,
        action: "upserted".into(),
        has_stack_drained_listener: true,
        has_agent_settled_listener: false,
        timer_interval_secs: None,
        description: "Audits finished batches".into(),
        access: "read_only".into(),
        skills: vec![],
        process_contexts: vec![],
        allowed_tools: vec![],
        model: None,
        agent_kind: "specialist".into(),
        origin: "operator".into(),
        backing_project_id: None,
    });

    // 1. With no composable contexts configured, contexts_hub stays absent (clean floor).
    let empty_scene = engine.render_scene();
    assert!(
        !empty_scene.nodes.iter().any(|n| n.node_id == "contexts_hub"),
        "contexts_hub must not render when no composable contexts are defined"
    );

    // 2. Add the starter `direct-to-master` Law!
    let templates = anvil_tools::starter_context_templates();
    let dtm = templates
        .iter()
        .find(|c| c.id == "direct-to-master")
        .cloned()
        .expect("direct-to-master starter template");
    let pause = templates
        .iter()
        .find(|c| c.id == "pause-when-unsure")
        .cloned()
        .expect("pause-when-unsure starter template");

    engine.set_composable_contexts(vec![dtm.clone()]);
    let scene_dtm = engine.render_scene();

    let hub_node = scene_dtm
        .nodes
        .iter()
        .find(|n| n.node_id == "contexts_hub")
        .expect("contexts_hub node must render once direct-to-master is added");

    // Zero pairwise floor overlap between contexts_hub and every other station!
    for other in &scene_dtm.nodes {
        if other.node_id == "contexts_hub" {
            continue;
        }
        assert!(
            !hub_node.bounds.intersects_xy(&other.bounds, 0.5),
            "contexts_hub ({:?}) must not overlap {} ({:?})",
            hub_node.bounds,
            other.node_id,
            other.bounds
        );
    }

    assert!(
        scene_dtm.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Box { id, face_label: Some(lbl), .. }
                if id == "ctx_slab_direct-to-master" && lbl == "MASTER·LAW"
        )),
        "expected ctx_slab_direct-to-master slab labeled MASTER·LAW"
    );

    let dtm_wires: Vec<String> = scene_dtm
        .primitives
        .iter()
        .filter_map(|p| match p {
            anvil_iso::RenderPrimitive::ContextWire {
                id,
                context_id,
                from_node_id,
                ..
            } if context_id == "direct-to-master" => {
                assert_eq!(from_node_id, "contexts_hub");
                Some(id.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        dtm_wires,
        vec![
            "ctx_wire_direct-to-master_pm_hazy-trade".to_string(),
            "ctx_wire_direct-to-master_builder_hazy-trade_pi".to_string(),
        ],
        "direct-to-master (delivery_and_git) must wire strictly to hazy-trade PM and pi builder"
    );

    // 3. Add a 2nd project (`anvil-agents`) with concurrent codex + claude bays, plus
    //    `pause-when-unsure` (Guardrail), a `claude`-only Law, and a `system_ops` Law,
    //    while muting `direct-to-master` on `hazy-trade`!
    engine.apply(anvil_iso::VizEvent::ProjectUpserted {
        project_id: "anvil-agents".into(),
        name: "Anvil Agents".into(),
        summary: "Harness repo".into(),
        default_agent: "codex".into(),
    });
    engine.apply(anvil_iso::VizEvent::BuilderThreadUpdated {
        project_id: "anvil-agents".into(),
        thread_id: "th-codex".into(),
        worker_id: "node-ubuntu".into(),
        harness: "codex".into(),
        model: "gpt-5.4".into(),
        requested_model: None,
        effective_access: None,
        effective_sandbox: None,
        ownership: "managed".into(),
        status: "idle".into(),
        active_tool: None,
        active_turn_id: None,
        backoff_reason: None,
        backoff_attempt: None,
        backoff_max_attempts: None,
        backoff_next_retry_at: None,
        paired_state: None,
        rolling_summary: String::new(),
    });
    engine.apply(anvil_iso::VizEvent::BuilderThreadUpdated {
        project_id: "anvil-agents".into(),
        thread_id: "th-claude".into(),
        worker_id: "node-ubuntu".into(),
        harness: "claude".into(),
        model: "claude-opus-4-6".into(),
        requested_model: None,
        effective_access: None,
        effective_sandbox: None,
        ownership: "managed".into(),
        status: "idle".into(),
        active_tool: None,
        active_turn_id: None,
        backoff_reason: None,
        backoff_attempt: None,
        backoff_max_attempts: None,
        backoff_next_retry_at: None,
        paired_state: None,
        rolling_summary: String::new(),
    });

    let claude_only = anvil_tools::ComposableContext::new(
        "claude-ui-polish",
        "Claude UI Polish",
        anvil_tools::ContextKind::Law,
        "Run visual checks on UI edits.",
    )
    .with_targets([anvil_tools::ContextTarget::Claude])
    .with_priority(65);
    let ops_only = anvil_tools::ComposableContext::new(
        "ops-zero-wipe",
        "Never Wipe Prod Storage",
        anvil_tools::ContextKind::Guardrail,
        "Never run --fresh-start on prod.",
    )
    .with_targets([anvil_tools::ContextTarget::SystemOps])
    .with_priority(98);

    let mut overrides = BTreeMap::new();
    overrides.insert(
        "hazy-trade".to_string(),
        anvil_iso::ProjectContextOverrideViz {
            default_context_policy: "strict".into(),
            attached_contexts: vec![],
            disabled_contexts: vec!["direct-to-master".into()],
            default_skills: vec![],
        },
    );
    engine.set_composable_contexts_state(anvil_iso::ComposableContextsStateViz {
        contexts: vec![dtm, pause, claude_only, ops_only],
        project_overrides: overrides,
    });

    let scene_multi = engine.render_scene();
    let wire_ids_for = |ctx_id: &str| -> Vec<String> {
        scene_multi
            .primitives
            .iter()
            .filter_map(|p| match p {
                anvil_iso::RenderPrimitive::ContextWire { id, context_id, .. }
                    if context_id == ctx_id =>
                {
                    Some(id.clone())
                }
                _ => None,
            })
            .collect()
    };

    // direct-to-master is muted on hazy-trade, so it wires ONLY to anvil-agents PM + codex + claude!
    let dtm_multi = wire_ids_for("direct-to-master");
    assert!(
        !dtm_multi.iter().any(|id| id.contains("hazy-trade")),
        "muted project hazy-trade must not receive direct-to-master wires: {dtm_multi:?}"
    );
    assert!(dtm_multi.contains(&"ctx_wire_direct-to-master_pm_anvil-agents".to_string()));
    assert!(dtm_multi.contains(&"ctx_wire_direct-to-master_builder_anvil-agents_codex".to_string()));
    assert!(dtm_multi.contains(&"ctx_wire_direct-to-master_builder_anvil-agents_claude".to_string()));

    // pause-when-unsure (Guardrail, elevated=true) wires to both projects' PM/Builders + specialist agent!
    let pause_wires = wire_ids_for("pause-when-unsure");
    assert!(pause_wires.contains(&"ctx_wire_pause-when-unsure_pm_hazy-trade".to_string()));
    assert!(pause_wires.contains(&"ctx_wire_pause-when-unsure_builder_hazy-trade_pi".to_string()));
    assert!(pause_wires.contains(&"ctx_wire_pause-when-unsure_agent_post-batch-griller".to_string()));
    assert!(
        scene_multi.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::ContextWire { context_id, elevated: true, .. }
                if context_id == "pause-when-unsure"
        )),
        "Guardrail context wires must be marked elevated=true"
    );

    // claude-only Law wires strictly to anvil-agents' claude builder bay!
    assert_eq!(
        wire_ids_for("claude-ui-polish"),
        vec!["ctx_wire_claude-ui-polish_builder_anvil-agents_claude".to_string()]
    );

    // system_ops Guardrail wires strictly to lane_ops!
    assert_eq!(
        wire_ids_for("ops-zero-wipe"),
        vec!["ctx_wire_ops-zero-wipe_ops".to_string()]
    );

    // Still zero floor overlap with 4 contexts + cluster_mesh + global + scheduler + agent_hall + 2 projects!
    let hub_multi = scene_multi
        .nodes
        .iter()
        .find(|n| n.node_id == "contexts_hub")
        .unwrap();
    for other in &scene_multi.nodes {
        if other.node_id == "contexts_hub" {
            continue;
        }
        assert!(
            !hub_multi.bounds.intersects_xy(&other.bounds, 0.5),
            "expanded contexts_hub ({:?}) must not overlap {} ({:?})",
            hub_multi.bounds,
            other.node_id,
            other.bounds
        );
    }
}

#[test]
fn building_model_targets_link_every_ai_building_and_update_model_tags_live() {
    let mut engine =
        IsoSceneEngine::new();

    let mut overrides = std::collections::BTreeMap::new();
    overrides.insert("categorizer".into(), "gpt-5.4-mini".into());
    overrides.insert("project_manager:hazy-trade".into(), "o3".into());
    overrides.insert("system_ops".into(), "gpt-5.4".into());
    engine.set_building_models_state(anvil_iso::BuildingModelsStateViz {
        models: overrides,
        default_model: Some("gpt-6.2-sol".into()),
    });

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
            workspace_path: Some("/tmp/hazy-trade".into()),
            verified_git: true,
            preferred_harness: "pi".into(),
            preferred_model: "google-ai-ultra/gemini-4-neon".into(),
            builder_paused: false,
            desired_worktree_limit: 3,
        }
    );

    let scene = engine.render_scene();
    let find_target = |id: &str| {
        scene
            .building_models
            .iter()
            .find(|b| b.id == id)
            .unwrap_or_else(|| panic!("expected building_model target `{id}`"))
    };

    let cat = find_target("categorizer");
    assert_eq!(cat.kind, "llm_building");
    assert_eq!(cat.current_model, "gpt-5.4-mini");
    assert!(cat.is_override);
    assert!(cat.linked_prim_ids.contains(&"machine_categorizer_model_tag".to_string()));

    let pm = find_target("project_manager:hazy-trade");
    assert_eq!(pm.current_model, "o3");
    assert!(pm.is_override);
    assert!(pm.linked_prim_ids.contains(&"pagent_model_tag_hazy-trade".to_string()));

    let ops = find_target("system_ops");
    assert_eq!(ops.current_model, "gpt-5.4");
    assert!(ops.is_override);

    let lane_q = find_target("lane_q");
    assert_eq!(lane_q.current_model, "gpt-6.2-sol");
    assert!(!lane_q.is_override);

    let builder = find_target("builder:hazy-trade");
    assert_eq!(builder.kind, "builder");
    assert_eq!(builder.harness.as_deref(), Some("pi"));
    assert_eq!(builder.current_model, "google-ai-ultra/gemini-4-neon");
    assert!(builder.linked_prim_ids.contains(&"pbuilder_model_tag_hazy-trade".to_string()));

    // Floating ModelTag pills render the live overridden model immediately even while idle!
    let find_tag_label = |prim_id: &str| {
        scene
            .primitives
            .iter()
            .find_map(|p| match p {
                anvil_iso::RenderPrimitive::ModelTag { id, model_label, .. } if id == prim_id => {
                    Some(model_label.clone())
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("expected ModelTag `{prim_id}`"))
    };
    assert_eq!(find_tag_label("machine_categorizer_model_tag"), "gpt-5.4-mini");
    assert_eq!(find_tag_label("pagent_model_tag_hazy-trade"), "o3");
    assert_eq!(find_tag_label("lane_ops_ai_model_tag"), "gpt-5.4");
    assert_eq!(find_tag_label("pbuilder_model_tag_hazy-trade"), "pi · gemini-4-neon");
}

#[test]
fn multi_node_project_renders_equivalent_platform_islands_with_mounted_workers_and_clean_leader_project() {
    let mut engine = IsoSceneEngine::new();

    engine.set_daemon_topology(Some(anvil_iso::DaemonTopologyViz {
        attached: true,
        role: "leader".into(),
        term: 2,
        node_id: "node-ubuntu".into(),
        node_label: "ubuntu-wsl".into(),
        mesh_provider: "static".into(),
        self_os: "linux".into(),
        self_environment: "wsl".into(),
        self_harnesses: vec!["codex".into(), "pi".into(), "claude".into()],
        peers: vec![anvil_iso::DaemonPeerViz {
            node_id: "node-arch".into(),
            label: "archlinux".into(),
            role: "follower".into(),
            online: true,
            os: "linux".into(),
            environment: "archlinux".into(),
            harnesses: vec!["codex".into(), "pi".into()],
            ..Default::default()
        }],
        ..Default::default()
    }));

    iso_emit!(
        engine,
        ProjectUpserted {
            project_id: "hazy-trade".into(),
            name: "Hazy Trade".into(),
            summary: "Multi-node quant engine".into(),
            default_agent: "codex".into(),
        }
    );
    // Node 1: Ubuntu WSL checkout
    iso_emit!(
        engine,
        ProjectPropertiesUpdated {
            project_id: "hazy-trade".into(),
            git_repo_state: "acquired".into(),
            worker_id: "node-ubuntu".into(),
            workspace_path: Some("/home/palehazy/CodingFiles/HAZYFORGE/hazy-trade".into()),
            verified_git: true,
            preferred_harness: "codex".into(),
            preferred_model: "gpt-6.2-sol".into(),
            builder_paused: false,
            desired_worktree_limit: 3,
        }
    );
    // Node 2: Arch Linux checkout + active codex worker mounted on Arch!
    iso_emit!(
        engine,
        ProjectPropertiesUpdated {
            project_id: "hazy-trade".into(),
            git_repo_state: "acquired".into(),
            worker_id: "node-arch".into(),
            workspace_path: Some("/var/lib/anvil-agentd/workspaces/hazy-trade".into()),
            verified_git: true,
            preferred_harness: "codex".into(),
            preferred_model: "gpt-6.2-sol".into(),
            builder_paused: false,
            desired_worktree_limit: 3,
        }
    );
    iso_emit!(
        engine,
        BuilderThreadUpdated {
            project_id: "hazy-trade".into(),
            thread_id: "codex-arch-1".into(),
            worker_id: "node-arch".into(),
            harness: "codex".into(),
            model: "gpt-6.2-sol".into(),
            requested_model: None,
            effective_access: None,
            effective_sandbox: None,
            ownership: "managed".into(),
            status: "busy".into(),
            active_tool: Some("edit".into()),
            active_turn_id: None,
            backoff_reason: None,
            backoff_attempt: None,
            backoff_max_attempts: None,
            backoff_next_retry_at: None,
            paired_state: None,
            rolling_summary: "Editing engine on Arch".into(),
        }
    );
    // Distinct live FS trees for Ubuntu vs Arch
    iso_emit!(
        engine,
        WorkspaceTreeSnapshot {
            project_id: "hazy-trade".into(),
            worker_id: Some("node-ubuntu".into()),
            workspace_path: "/home/palehazy/CodingFiles/HAZYFORGE/hazy-trade".into(),
            entries: vec![
                anvil_iso::FsTreeEntryViz {
                    path: "src".into(),
                    is_dir: true,
                    status: "clean".into(),
                    added_lines: 0,
                    removed_lines: 0,
                },
                anvil_iso::FsTreeEntryViz {
                    path: "src/ubuntu_only.rs".into(),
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
        WorkspaceTreeSnapshot {
            project_id: "hazy-trade".into(),
            worker_id: Some("node-arch".into()),
            workspace_path: "/var/lib/anvil-agentd/workspaces/hazy-trade".into(),
            entries: vec![
                anvil_iso::FsTreeEntryViz {
                    path: "src".into(),
                    is_dir: true,
                    status: "clean".into(),
                    added_lines: 0,
                    removed_lines: 0,
                },
                anvil_iso::FsTreeEntryViz {
                    path: "src/arch_engine.rs".into(),
                    is_dir: false,
                    status: "modified".into(),
                    added_lines: 12,
                    removed_lines: 3,
                },
            ],
        }
    );

    let scene = engine.render_scene();

    // 1. Both equivalent node platform islands exist and DO NOT overlap each other or project:0!
    let proj_node = scene
        .nodes
        .iter()
        .find(|n| n.node_id == "project:0")
        .expect("project:0");
    let ubuntu_island = scene
        .nodes
        .iter()
        .find(|n| n.node_id == "fs:hazy-trade@node-ubuntu")
        .expect("UBUNTU-WSL node island must exist");
    let arch_island = scene
        .nodes
        .iter()
        .find(|n| n.node_id == "fs:hazy-trade@node-arch")
        .expect("ARCHLINUX node island must exist");
    assert!(
        !ubuntu_island.bounds.intersects_xy(&arch_island.bounds, 0.2),
        "UBUNTU-WSL island {:?} must not overlap ARCHLINUX island {:?}",
        ubuntu_island.bounds,
        arch_island.bounds
    );
    assert!(
        !proj_node.bounds.intersects_xy(&ubuntu_island.bounds, 0.2)
            && !proj_node.bounds.intersects_xy(&arch_island.bounds, 0.2),
        "project:0 must not overlap either node island"
    );

    // 2. Leader project building has NO host ownership pill!
    assert!(
        !scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::IsoBadge { id, .. } if id.starts_with("phost_badge_")
        ))
    );

    // 3. Codex worker is seated directly on the ARCHLINUX island; UBUNTU-WSL shows its equivalent standby worker deck!
    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Box { id, node_id, .. }
                if id == "pbuilder_pad_hazy-trade" && node_id == "fs:hazy-trade@node-arch"
        )),
        "codex builder bay must mount on the ARCHLINUX node platform island"
    );
    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Box { id, node_id, .. }
                if id.starts_with("node_standby_pad_hazy-trade_") && node_id == "fs:hazy-trade@node-ubuntu"
        )),
        "UBUNTU-WSL island should show equivalent standby worker deck"
    );

    // 4. Both nodes render their OWN real FS entries simultaneously with explicit `worker_id`!
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::FsNode { path, worker_id, node_id, .. }
            if path == "src/ubuntu_only.rs"
                && worker_id.as_deref() == Some("node-ubuntu")
                && node_id == "fs:hazy-trade@node-ubuntu"
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::FsNode { path, worker_id, node_id, .. }
            if path == "src/arch_engine.rs"
                && worker_id.as_deref() == Some("node-arch")
                && node_id == "fs:hazy-trade@node-arch"
    )));

    // 5. Direct inter-island JIT sync conduit links both node islands!
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Connector { id, .. } if id == "conn_node_sync_hazy-trade_0"
    )));

    // 6. Folding `src` on UBUNTU-WSL ONLY folds UBUNTU-WSL's tree, leaving ARCHLINUX unfolded!
    engine.toggle_fs_folder_for("hazy-trade", Some("node-ubuntu"), "src");
    let folded_ubuntu = engine.render_scene();
    assert!(!folded_ubuntu.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::FsNode { path, .. } if path == "src/ubuntu_only.rs"
    )));
    assert!(folded_ubuntu.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::FsNode { path, .. } if path == "src/arch_engine.rs"
    )));
}

#[test]
fn unified_agent_hall_hosts_human_trier_and_videographer_with_no_standalone_trier_station() {
    let mut engine = IsoSceneEngine::new();

    iso_emit!(
        engine,
        ProjectUpserted {
            project_id: "hazy-chat".into(),
            name: "Hazy Chat".into(),
            summary: "Private chat app".into(),
            default_agent: "codex".into(),
        }
    );
    engine.apply(anvil_iso::VizEvent::AgentProfileChanged {
        project_id: "*".into(),
        profile_id: "human-trier".into(),
        profile_name: "Human Trier".into(),
        enabled: true,
        action: "upserted".into(),
        has_stack_drained_listener: false,
        has_agent_settled_listener: false,
        timer_interval_secs: None,
        description: "Black-box exploratory QA tester".into(),
        access: "read_only".into(),
        skills: vec![],
        process_contexts: vec![],
        allowed_tools: vec![],
        model: None,
        agent_kind: "human_trier".into(),
        origin: "builtin".into(),
        backing_project_id: None,
    });
    engine.apply(anvil_iso::VizEvent::AgentProfileChanged {
        project_id: "*".into(),
        profile_id: "videographer".into(),
        profile_name: "Videographer".into(),
        enabled: true,
        action: "upserted".into(),
        has_stack_drained_listener: false,
        has_agent_settled_listener: false,
        timer_interval_secs: None,
        description: "Produces polished app walkthrough videos".into(),
        access: "read_only".into(),
        skills: vec![],
        process_contexts: vec![],
        allowed_tools: vec![],
        model: None,
        agent_kind: "artifact_producer".into(),
        origin: "builtin".into(),
        backing_project_id: Some("hazy-media-suite".into()),
    });
    iso_emit!(
        engine,
        WorkQueued {
            project_id: "hazy-chat".into(),
            work_id: "wi-3".into(),
            title: "Human Trier QA batch review".into(),
            priority: 8,
            agent_name: "human_trier".into(),
        }
    );
    iso_emit!(
        engine,
        ProjectToolCallStarted {
            call_id: "pm-call-trier".into(),
            tool_call_id: "tc-trier-1".into(),
            burst_id: "b-trier".into(),
            project_id: "hazy-chat".into(),
            tool_name: "invoke_agent".into(),
            arguments_summary: "{\"profile_id\":\"human-trier\",\"task\":\"test mobile layout\"}".into(),
        }
    );
    iso_emit!(
        engine,
        ProjectSignalEmitted {
            signal_id: "trier-pkt-iso1".into(),
            project_id: "hazy-chat".into(),
            source_kind: "human_trier".into(),
            source_id: "human-trier".into(),
            source_label: "Human Trier (issues_found)".into(),
            trigger_reason: "human_trier:issues_found".into(),
            summary: "Found clipped Send button at 390px viewport".into(),
            completed_work_ids: Vec::new(),
            proposed_work_titles: Vec::new(),
        }
    );

    let scene = engine.render_scene();

    // 1. Standalone `human_trier` station is consolidated into `agent_hall`!
    assert!(
        !scene.nodes.iter().any(|n| n.node_id == "human_trier"),
        "standalone human_trier station must be removed once folded into Shared Agent Hall"
    );
    let hall_node = scene
        .nodes
        .iter()
        .find(|n| n.node_id == "agent_hall")
        .expect("agent_hall must exist");
    for other in &scene.nodes {
        if other.node_id == "agent_hall" {
            continue;
        }
        assert!(
            !hall_node.bounds.intersects_xy(&other.bounds, 0.2),
            "agent_hall ({:?}) must not overlap {} ({:?})",
            hall_node.bounds,
            other.node_id,
            other.bounds
        );
    }

    // 2. Both built-in bays (`human-trier` and `videographer`) render inside `agent_hall`!
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, .. } if id == "spec_bay_global_human-trier"
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, .. } if id == "spec_bay_global_videographer"
    )));

    // 3. Human Trier feedback packet departs from `agent_hall` via Packet Courier Bot to `DOCK`!
    assert!(
        scene.courier_missions.iter().any(|m| {
            m.project_id == "hazy-chat"
                && m.source_kind == "human_trier"
                && m.source_id == "human-trier"
                && m.origin.x >= hall_node.bounds.min_x
                && m.origin.x <= hall_node.bounds.max_x
        }),
        "expected Human Trier courier mission departing from agent_hall: {:?}",
        scene.courier_missions
    );

    // 4. Unified PM `invoke_agent` cube & docked TRIER parcel & Orange QA work item render!
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, .. } if id == "ptool_hazy-chat_invoke_agent"
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box { id, face_label: Some(lbl), .. }
            if id == "pdock_pkt_hazy-chat" && lbl == "TRIER"
    )));
    assert!(scene.primitives.iter().any(|p| matches!(
        p,
        anvil_iso::RenderPrimitive::Box {
            id,
            palette: anvil_iso::IsoPalette::Orange,
            face_label: Some(lbl),
            ..
        } if id == "pwork_hazy-chat_wi-3" && lbl == "wi-3 QA"
    )));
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

#[test]
fn anv22_and_anv24_capacity_badges_and_time_travel_inspection() {
    let mut engine = IsoSceneEngine::new();
    engine.set_daemon_topology(Some(anvil_iso::DaemonTopologyViz {
        attached: true,
        role: "leader".into(),
        term: 4,
        node_id: "node-ubuntu".into(),
        node_label: "ubuntu-wsl".into(),
        mesh_provider: "netbird".into(),
        self_os: "linux".into(),
        self_environment: "wsl".into(),
        self_capabilities: vec!["rust".into(), "docker".into()],
        self_harnesses: vec!["pi".into(), "codex".into(), "claude".into()],
        self_cpu_pct: Some(42),
        self_mem_pct: Some(58),
        self_disk_pct: Some(61),
        self_active_builders: 1,
        self_active_builders_known: Some(true),
        self_waiting_agents: 2,
        self_pressure_level: Some("elevated".into()),
        self_availability_label: Some("Available (1 active)".into()),
        self_quota_summary: Some("Claude 82% · Codex 94%".into()),
        peers: vec![anvil_iso::DaemonPeerViz {
            node_id: "node-arch".into(),
            label: "archlinux".into(),
            role: "follower".into(),
            mesh_provider: "netbird".into(),
            online: true,
            os: "linux".into(),
            environment: "archlinux".into(),
            capabilities: vec!["rust".into()],
            harnesses: vec!["codex".into()],
            cpu_pct: Some(15),
            mem_pct: Some(30),
            disk_pct: Some(40),
            active_builders: 0,
            active_builders_known: Some(true),
            waiting_agents: 0,
            pressure_level: Some("healthy".into()),
            availability_label: Some("Idle · ready now".into()),
            quota_summary: Some("Codex 94%".into()),
        }],
    }));

    engine.apply(anvil_iso::VizEvent::ProjectUpserted {
        project_id: "demo-app".into(),
        name: "Demo App".into(),
        summary: "Test project".into(),
        default_agent: "pi".into(),
    });
    engine.apply(anvil_iso::VizEvent::KbUpdated {
        project_id: "demo-app".into(),
        slug: "overview".into(),
        title: "Overview".into(),
        content: "# Demo App\nArchitecture notes".into(),
    });
    engine.apply(anvil_iso::VizEvent::WorkQueued {
        project_id: "demo-app".into(),
        work_id: "wi-1".into(),
        title: "Add health endpoint".into(),
        priority: 80,
        agent_name: "pi".into(),
    });
    engine.apply(anvil_iso::VizEvent::BuilderReasoningUpdated {
        project_id: "demo-app".into(),
        harness: "pi".into(),
        thread_id: "thread-pi-1".into(),
        worker_id: "node-ubuntu".into(),
        summary: "Inspecting existing route handlers before adding /health".into(),
        is_final: false,
    });
    engine.apply(anvil_iso::VizEvent::PlacementDecisionRecorded {
        project_id: Some("demo-app".into()),
        chosen_node_id: Some("node-arch".into()),
        chosen_node_label: Some("archlinux".into()),
        strategy: "load_balanced".into(),
        reasons: vec!["Lowest CPU/RAM pressure (15% CPU, 0 active builders)".into()],
    });

    // ANV-22: cluster_mesh exposes CPU/RAM on ModelTag and active/waiting/availability on IsoBadge
    let scene = engine.render_scene();
    let has_cpu_tag = scene.primitives.iter().any(|p| match p {
        anvil_iso::RenderPrimitive::ModelTag {
            node_id,
            detail: Some(d),
            ..
        } => node_id == "cluster_mesh" && d.contains("CPU 42% RAM 58%"),
        _ => false,
    });
    assert!(has_cpu_tag, "expected live CPU/RAM telemetry on cluster_mesh ModelTag");
    let has_capacity_badge = scene.primitives.iter().any(|p| match p {
        anvil_iso::RenderPrimitive::IsoBadge { node_id, text, .. } => {
            node_id == "cluster_mesh" && text.contains("1 act · 2 wait")
        }
        _ => false,
    });
    assert!(has_capacity_badge, "expected live active/waiting capacity IsoBadge on cluster_mesh");

    // ANV-24: time-travel state snapshot exposes projects, agents, KB contents, tasks, placements
    let snap = engine.inspect_state_at_cursor(5, 5);
    assert_eq!(snap.cursor, 5);
    assert_eq!(snap.projects.len(), 1);
    assert_eq!(snap.projects[0].project_id, "demo-app");
    assert_eq!(snap.kb_documents.len(), 1);
    assert!(snap.kb_documents[0].content.contains("Architecture notes"));
    assert_eq!(snap.outstanding_tasks.len(), 1);
    assert_eq!(snap.outstanding_tasks[0].work_id, "wi-1");
    assert_eq!(snap.placement_decisions.len(), 1);
    assert_eq!(
        snap.placement_decisions[0].chosen_node_label.as_deref(),
        Some("archlinux")
    );
    assert!(snap
        .agents
        .iter()
        .any(|a| a.reasoning_summary.as_deref() == Some("Inspecting existing route handlers before adding /health")));
}

#[test]
fn anv24_time_travel_tracks_contexts_responses_and_unbounded_completed_counts() {
    let mut engine = IsoSceneEngine::new();
    engine.apply(anvil_iso::VizEvent::ProjectUpserted {
        project_id: "alpha".into(),
        name: "Alpha".into(),
        summary: "Time travel target".into(),
        default_agent: "pi".into(),
    });

    // Context enabled then disabled -> must reflect point-in-time state cleanly with zero live-state leak!
    engine.apply(anvil_iso::VizEvent::ComposableContextUpdated {
        context_id: "ctx-law-1".into(),
        name: "Strict TDD".into(),
        kind: "law".into(),
        scope: "Global".into(),
        enabled: true,
        action: "upserted".into(),
        directive_preview: "Always write tests first.".into(),
    });
    engine.apply(anvil_iso::VizEvent::ComposableContextUpdated {
        context_id: "ctx-disabled".into(),
        name: "Disabled SOP".into(),
        kind: "sop".into(),
        scope: "Global".into(),
        enabled: false,
        action: "upserted".into(),
        directive_preview: "Not active.".into(),
    });

    // Complete 6 work items -> completed_count must be 6 (not capped at 4)!
    for idx in 1..=6 {
        let wid = format!("wi-{idx}");
        engine.apply(anvil_iso::VizEvent::WorkQueued {
            project_id: "alpha".into(),
            work_id: wid.clone(),
            title: format!("Task {idx}"),
            priority: 10,
            agent_name: "pi".into(),
        });
        engine.apply(anvil_iso::VizEvent::WorkCompleted {
            project_id: "alpha".into(),
            work_id: wid,
            title: format!("Task {idx}"),
            result_summary: format!("Done {idx}"),
        });
    }

    // Reopen wi-6 -> completed_count drops to 5 and wi-6 is back in outstanding tasks
    engine.apply(anvil_iso::VizEvent::WorkQueued {
        project_id: "alpha".into(),
        work_id: "wi-6".into(),
        title: "Task 6 (Reopened)".into(),
        priority: 20,
        agent_name: "pi".into(),
    });

    // Model response emitted by responder -> must appear in time-travel snapshot `model_responses`!
    engine.apply(anvil_iso::VizEvent::ResponderCompleted {
        call_id: "resp-1".into(),
        burst_id: "burst-1".into(),
        lane: "project".into(),
        project_id: Some("alpha".into()),
        model: Some("gpt-6.2-sol".into()),
        input_tokens: 120,
        output_tokens: 45,
        output_preview: "Queued follow-up task and verified tests.".into(),
    });

    let snap = engine.inspect_state_at_cursor(18, 18);
    assert_eq!(snap.active_instructions.len(), 1);
    assert_eq!(snap.active_instructions[0].id, "ctx-law-1");
    assert_eq!(snap.projects[0].completed_count, 5);
    assert!(snap.outstanding_tasks.iter().any(|t| t.work_id == "wi-6"));
    assert!(
        snap.model_responses
            .iter()
            .any(|r| r.preview.contains("Queued follow-up task"))
    );

    // Also confirm Per-Node Platform Islands render operational capacity badge when bound
    engine.set_daemon_topology(Some(anvil_iso::DaemonTopologyViz {
        attached: true,
        role: "leader".into(),
        term: 1,
        node_id: "node-ubuntu".into(),
        node_label: "ubuntu-wsl".into(),
        mesh_provider: "netbird".into(),
        self_os: "linux".into(),
        self_environment: "wsl".into(),
        self_capabilities: vec!["rust".into()],
        self_harnesses: vec!["pi".into(), "codex".into()],
        self_cpu_pct: Some(28),
        self_mem_pct: Some(44),
        self_disk_pct: Some(52),
        self_active_builders: 1,
        self_active_builders_known: Some(true),
        self_waiting_agents: 0,
        self_pressure_level: Some("healthy".into()),
        self_availability_label: Some("Available (1 active)".into()),
        self_quota_summary: Some("Codex 90%".into()),
        peers: Vec::new(),
    }));
    engine.apply(anvil_iso::VizEvent::ProjectPropertiesUpdated {
        project_id: "alpha".into(),
        git_repo_state: "acquired".into(),
        worker_id: "node-ubuntu".into(),
        workspace_path: Some("/tmp/alpha".into()),
        verified_git: true,
        preferred_harness: "pi".into(),
        preferred_model: "gpt-6.2-sol".into(),
        builder_paused: false,
        desired_worktree_limit: 2,
    });
    let scene = engine.render_scene();
    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::IsoBadge { id, text, .. }
                if id.starts_with("node_plat_cap_badge_alpha") && text.contains("CPU 28%")
        )),
        "expected per-node island capacity badge for ubuntu-wsl"
    );
    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Box { id, inspect: Some(info), .. }
                if id.starts_with("pbuilder_cube_alpha")
                    && info.fields.iter().any(|(k, v)| k == "Debug Building" && v == "builder:alpha:pi")
        )),
        "expected builder cube inspect metadata to carry exact Debug Building identifier"
    );
}

#[test]
fn master_harness_renders_coupled_master_and_subordinate_reactors_with_driver_conduit() {
    let mut engine = IsoSceneEngine::new();
    engine.apply(anvil_iso::VizEvent::ProjectPropertiesUpdated {
        project_id: "anvil-agents".into(),
        git_repo_state: "acquired".into(),
        worker_id: "node-ubuntu".into(),
        workspace_path: Some("/tmp/anvil-agents".into()),
        verified_git: true,
        preferred_harness: "master".into(),
        preferred_model: "agy:gemini-4-neon-high -> codex:gpt-6.3-astra".into(),
        builder_paused: false,
        desired_worktree_limit: 3,
    });
    engine.apply(anvil_iso::VizEvent::BuilderThreadUpdated {
        project_id: "anvil-agents".into(),
        thread_id: "master-anvil-agents".into(),
        worker_id: "node-ubuntu".into(),
        harness: "master".into(),
        model: "agy:gemini-4-neon-high -> codex:gpt-6.3-astra".into(),
        requested_model: Some("agy:gemini-4-neon-high -> codex:gpt-6.3-astra".into()),
        effective_access: Some("read_write".into()),
        effective_sandbox: Some("master:supervisor+sub:read_write".into()),
        ownership: "managed".into(),
        status: "busy".into(),
        active_tool: Some("drive:codex:prompt".into()),
        active_turn_id: None,
        backoff_reason: None,
        backoff_attempt: None,
        backoff_max_attempts: None,
        backoff_next_retry_at: None,
        paired_state: Some(anvil_iso::PairedHarnessViz {
            master_harness: "agy".into(),
            master_model: "gemini-4-neon-high".into(),
            master_status: "busy".into(),
            master_active_tool: Some("anvil-drive".into()),
            master_access: "hands_off_supervisor".into(),
            master_input_tokens: 800,
            master_output_tokens: 240,
            subordinate_harness: "codex".into(),
            subordinate_model: "gpt-6.3-astra".into(),
            subordinate_status: "busy".into(),
            subordinate_active_tool: Some("cargo test".into()),
            subordinate_input_tokens: 1500,
            subordinate_output_tokens: 600,
            handoff_count: 2,
            last_handoff_summary: Some("[prompt] Implement master harness".into()),
            active_playbooks: vec![
                "master-driver-protocol".into(),
                "playbook-drive-gpt-6-3-astra".into(),
            ],
        }),
        rolling_summary: "Neon driving GPT-6.3 Astra".into(),
    });
    let scene = engine.render_scene();
    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Box { id, face_label: Some(lbl), .. }
                if id == "pbuilder_sub_core_anvil-agents" && lbl.contains("cargo")
        )),
        "expected coupled subordinate reactor cube showing live subordinate tool"
    );
    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Connector { id, animated: true, .. }
                if id == "conn_master_to_sub_anvil-agents"
        )),
        "expected live animated Master -> Subordinate driver conduit"
    );
    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Box { id, inspect: Some(info), .. }
                if id == "pbuilder_cube_anvil-agents"
                    && info.title.contains("AGY → CODEX")
                    && info.fields.iter().any(|(k, v)| k == "Driving Playbooks" && v.contains("playbook-drive-gpt-6-3-astra"))
        )),
        "expected unified Master bay inspect card to show both harnesses and active driving playbooks"
    );
}

#[test]
fn visual_project_mat_hiding_and_solo_focus_preserve_live_state() {
    let mut engine =
        IsoSceneEngine::new();

    for (pid, name) in [
        ("anvil-agents", "Anvil Agents"),
        ("hazy-trade", "Hazy Trade"),
        ("world-economy", "world-economy"),
    ] {
        iso_emit!(
            engine,
            ProjectUpserted {
                project_id: pid.into(),
                name: name.into(),
                summary: format!("Summary for {name}"),
                default_agent: "pi".into(),
            }
        );
        iso_emit!(
            engine,
            ProjectPropertiesUpdated {
                project_id: pid.into(),
                git_repo_state: "acquired".into(),
                worker_id: "local".into(),
                workspace_path: Some(format!("/tmp/anvil-ws/{pid}")),
                verified_git: true,
                preferred_harness: "pi".into(),
                preferred_model: "google-ai-ultra/gemini-4-neon".into(),
                builder_paused: false,
                desired_worktree_limit: 2,
            }
        );
    }

    let initial = engine.render_scene();
    assert_eq!(initial.all_projects.len(), 3);
    assert!(initial.hidden_projects.is_empty());
    assert!(initial.nodes.iter().any(|n| n.node_id == "project:0"));
    assert!(initial.nodes.iter().any(|n| n.node_id == "project:1"));
    assert!(initial.nodes.iter().any(|n| n.node_id == "project:2"));

    // Focus ONLY on `world-economy`: hides the other two mats, their node islands, and their branch belts.
    engine.focus_only_project("world-economy");
    let focused = engine.render_scene();
    assert_eq!(
        focused.hidden_projects,
        vec!["anvil-agents".to_string(), "hazy-trade".to_string()]
    );
    assert_eq!(focused.all_projects.len(), 3);
    assert!(focused.all_projects.iter().any(|p| p.id == "world-economy" && !p.hidden));
    assert!(focused.all_projects.iter().any(|p| p.id == "anvil-agents" && p.hidden));
    assert!(focused.all_projects.iter().any(|p| p.id == "hazy-trade" && p.hidden));

    assert!(!focused.nodes.iter().any(|n| n.node_id == "project:0"));
    assert!(!focused.nodes.iter().any(|n| n.node_id == "project:1"));
    assert!(focused.nodes.iter().any(|n| n.node_id == "project:2"));
    assert!(!focused.nodes.iter().any(|n| n.node_id.starts_with("fs:anvil-agents")));
    assert!(!focused.nodes.iter().any(|n| n.node_id.starts_with("fs:hazy-trade")));
    assert!(focused.nodes.iter().any(|n| n.node_id.starts_with("fs:world-economy")));
    assert!(
        focused.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::BeltRun { id, .. } if id == "belt_branch_proj_2"
        )),
        "focused project branch belt must stay visible"
    );
    assert!(
        !focused.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::BeltRun { id, .. }
                if id == "belt_branch_proj_0" || id == "belt_branch_proj_1"
        )),
        "hidden project branch belts must not emit"
    );

    // Live events for a hidden project MUST still update underlying state without re-showing its mat!
    iso_emit!(
        engine,
        WorkQueued {
            project_id: "hazy-trade".into(),
            work_id: "wi-99".into(),
            title: "Background queued task".into(),
            priority: 1,
            agent_name: "pi".into(),
        }
    );
    let while_hidden = engine.render_scene();
    assert!(!while_hidden.nodes.iter().any(|n| n.node_id == "project:1"));
    assert!(
        while_hidden
            .all_projects
            .iter()
            .any(|p| p.id == "hazy-trade" && p.hidden && p.queued_count == 1),
        "hidden project summary must reflect live queued work while mat remains visually hidden"
    );

    // Hiding the last visible project renders the hidden manifold stub cleanly without panicking.
    assert!(engine.toggle_project_hidden("world-economy"));
    let all_hidden = engine.render_scene();
    assert!(
        all_hidden.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::PortDock { id, stencil, .. }
                if id == "proj_manifold_stub" && stencil == "HIDE"
        )),
        "hiding all project mats should show clean HIDE manifold stub"
    );

    // Show all restores all 3 mats AND the live work item accumulated while hazy-trade was hidden!
    engine.show_all_projects();
    let restored = engine.render_scene();
    assert!(restored.hidden_projects.is_empty());
    assert!(restored.nodes.iter().any(|n| n.node_id == "project:0"));
    assert!(restored.nodes.iter().any(|n| n.node_id == "project:1"));
    assert!(restored.nodes.iter().any(|n| n.node_id == "project:2"));
    assert!(
        restored.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Box { id, .. } if id == "pwork_hazy-trade_wi-99"
        )),
        "restoring a hidden project mat must immediately show live work accumulated while hidden"
    );
}

#[test]
fn durable_replay_consumes_bursts_and_evicts_bypassed_crate_messages() {
    let mut engine = IsoSceneEngine::new();

    // 1. Legacy burst (pre-execution_spans): BurstFlushed + durable LlmUsageRecorded (`cat:{burst_id}`).
    iso_emit!(
        engine,
        MessageStored {
            seq: 1,
            id: "m-1".into(),
            sender: "user".into(),
            content: "adopt hazy-trade".into(),
            source_surface: Some("studio".into()),
            origin_node: Some("node-leader".into()),
            destination: Some("local_chat".into()),
            bypasses_burst_crate: false,
            already_flushed: false,
            reply_context: None,
        }
    );
    iso_emit!(
        engine,
        BurstFlushed {
            burst_id: "burst-legacy".into(),
            burst_seq: 2,
            first_seq: 1,
            last_seq: 1,
            message_seqs: vec![1],
            flush_reason: BurstFlushReason::ManualFlush,
            coalesced_preview: "adopt hazy-trade".into(),
        }
    );
    iso_emit!(
        engine,
        LlmUsageRecorded {
            call_id: "cat:burst-legacy".into(),
            lane: "categorizer".into(),
            project_id: None,
            source_label: "Categorizer".into(),
            model: Some("gpt-5.4-mini".into()),
            input_tokens: 400,
            output_tokens: 110,
            cached_input_tokens: 0,
        }
    );

    // 2. Direct question-prompt reply with `bypasses_burst_crate: true` must NOT enter open crate.
    iso_emit!(
        engine,
        MessageStored {
            seq: 44,
            id: "m-44".into(),
            sender: "user".into(),
            content: "Approve PATH change, restart and verification".into(),
            source_surface: None,
            origin_node: Some("node-leader".into()),
            destination: Some("local_chat".into()),
            bypasses_burst_crate: true,
            already_flushed: false,
            reply_context: None,
        }
    );
    assert_eq!(
        engine.telemetry().open_crate_count,
        0,
        "direct question reply must not occupy open Burst Crate"
    );

    // 3. Historical pre-fix direct reply (`bypasses_burst_crate: false`) followed by a later burst
    //    must be evicted from `open_crate_seqs` and marked bypassed once a newer burst flushes.
    iso_emit!(
        engine,
        MessageStored {
            seq: 45,
            id: "m-45".into(),
            sender: "user".into(),
            content: "Legacy direct reply".into(),
            source_surface: None,
            origin_node: Some("node-leader".into()),
            destination: Some("local_chat".into()),
            bypasses_burst_crate: false,
            already_flushed: false,
            reply_context: None,
        }
    );
    assert_eq!(engine.telemetry().open_crate_count, 1);

    iso_emit!(
        engine,
        MessageStored {
            seq: 47,
            id: "m-47".into(),
            sender: "user".into(),
            content: "start world-economy".into(),
            source_surface: Some("studio".into()),
            origin_node: Some("node-leader".into()),
            destination: Some("local_chat".into()),
            bypasses_burst_crate: false,
            already_flushed: false,
            reply_context: None,
        }
    );
    iso_emit!(
        engine,
        BurstFlushed {
            burst_id: "burst-modern".into(),
            burst_seq: 1604,
            first_seq: 47,
            last_seq: 47,
            message_seqs: vec![47],
            flush_reason: BurstFlushReason::QuietWindow,
            coalesced_preview: "start world-economy".into(),
        }
    );
    assert_eq!(
        engine.telemetry().open_crate_count,
        0,
        "flushing newer burst m47 must evict legacy bypassed m45 from the FIFO crate"
    );

    // 4. Duplicate BurstCategorized (e.g. ExecutionSpanRecorded + live VizTelemetry) + LlmUsageRecorded
    //    must mark burst-modern Consumed without double-counting tokens or calls.
    iso_emit!(
        engine,
        BurstCategorized {
            burst_id: "burst-modern".into(),
            model: "gpt-6.3-astra".into(),
            clause_count: 2,
            input_tokens: 700,
            output_tokens: 200,
        }
    );
    iso_emit!(
        engine,
        BurstCategorized {
            burst_id: "burst-modern".into(),
            model: "gpt-6.3-astra".into(),
            clause_count: 1,
            input_tokens: 700,
            output_tokens: 200,
        }
    );
    iso_emit!(
        engine,
        LlmUsageRecorded {
            call_id: "cat:burst-modern".into(),
            lane: "categorizer".into(),
            project_id: None,
            source_label: "Categorizer".into(),
            model: Some("gpt-6.3-astra".into()),
            input_tokens: 700,
            output_tokens: 200,
            cached_input_tokens: 0,
        }
    );
    // Late CategorizationFailed for an already-Consumed burst must NOT regress it to Failed.
    iso_emit!(
        engine,
        CategorizationFailed {
            burst_id: "burst-modern".into(),
            model: Some("gpt-6.3-astra".into()),
            error: "stale error".into(),
        }
    );

    // 5. Failed burst stays visible on the belt with `B1700!` and `factory_claimed = false`.
    iso_emit!(
        engine,
        BurstFlushed {
            burst_id: "burst-failed".into(),
            burst_seq: 1700,
            first_seq: 48,
            last_seq: 48,
            message_seqs: vec![48],
            flush_reason: BurstFlushReason::QuietWindow,
            coalesced_preview: "broken prompt".into(),
        }
    );
    iso_emit!(
        engine,
        CategorizationFailed {
            burst_id: "burst-failed".into(),
            model: Some("gpt-6.3-astra".into()),
            error: "provider offline".into(),
        }
    );

    let scene = engine.render_scene();
    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::ConveyorParcel { id, factory_claimed: true, .. }
                if id == "burst_parcel_2"
        )),
        "legacy burst B2 must be marked Consumed via LlmUsageRecorded cat:<burst_id>"
    );
    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::ConveyorParcel { id, factory_claimed: true, .. }
                if id == "burst_parcel_1604"
        )),
        "modern burst B1604 must remain Consumed even after duplicate events"
    );
    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::ConveyorParcel { id, glyph, factory_claimed: false, .. }
                if id == "burst_parcel_1700" && glyph == "B1700!"
        )),
        "failed burst B1700 must remain unconsumed with error badge"
    );
    assert!(
        !scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Box { id, .. }
                if id == "crate_msg_44" || id == "crate_msg_45"
        )),
        "neither explicit nor legacy bypassed messages may remain inside the hollow CRATE"
    );
    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Box { id, palette: anvil_iso::IsoPalette::Blue, inspect: Some(info), .. }
                if id == "hist_msg_44" && info.badge == "DIRECT REPLY"
        )),
        "direct reply m44 should render blue with DIRECT REPLY badge on the History Stack"
    );
    assert!(
        scene.primitives.iter().any(|p| matches!(
            p,
            anvil_iso::RenderPrimitive::Box { id, palette: anvil_iso::IsoPalette::Blue, inspect: Some(info), .. }
                if id == "hist_msg_45" && info.badge == "DIRECT REPLY"
        )),
        "legacy bypassed reply m45 should also render blue with DIRECT REPLY badge"
    );
    let tokens = engine.telemetry().run_tokens;
    assert_eq!(tokens.total.input_tokens, 1100);
    assert_eq!(tokens.total.output_tokens, 310);
}

#[test]
fn compound_spacing_engine_keeps_six_multi_node_multi_builder_projects_and_core_deck_well_spaced() {
    let mut engine = IsoSceneEngine::new();

    // 1. Live 2-node cluster + 4 starter composable contexts + 3 shared agents
    engine.set_daemon_topology(Some(anvil_iso::DaemonTopologyViz {
        attached: true,
        role: "leader".into(),
        term: 5,
        node_id: "node-ubuntu".into(),
        node_label: "ubuntu-wsl".into(),
        mesh_provider: "static".into(),
        self_os: "linux".into(),
        self_environment: "wsl".into(),
        self_harnesses: vec!["agy".into(), "claude".into(), "codex".into(), "pi".into()],
        peers: vec![anvil_iso::DaemonPeerViz {
            node_id: "node-arch".into(),
            label: "archlinux".into(),
            role: "follower".into(),
            online: true,
            os: "linux".into(),
            environment: "archlinux".into(),
            harnesses: vec!["claude".into(), "codex".into(), "pi".into()],
            ..Default::default()
        }],
        ..Default::default()
    }));
    engine.set_composable_contexts(anvil_tools::starter_context_templates());
    for (aid, aname) in [
        ("drift-watch", "Drift Watch"),
        ("grill-me-scout", "Grill-Me Scout"),
        ("web-research", "Web Research"),
    ] {
        engine.apply(anvil_iso::VizEvent::AgentProfileChanged {
            project_id: "*".into(),
            profile_id: aid.into(),
            profile_name: aname.into(),
            enabled: true,
            action: "upserted".into(),
            has_stack_drained_listener: false,
            has_agent_settled_listener: false,
            timer_interval_secs: None,
            description: format!("Shared agent {aname}"),
            access: "read_only".into(),
            skills: vec![],
            process_contexts: vec![],
            allowed_tools: vec![],
            model: None,
            agent_kind: "specialist".into(),
            origin: "operator".into(),
            backing_project_id: None,
        });
    }

    // 2. Register 6 realistic projects FIRST (before files/builders arrive — simulating real startup!)
    let proj_defs = [
        ("hazy-trade", "HazyTrade", 2usize, 2usize, 40usize),
        ("metric-vault", "MetricVault", 1, 1, 0),
        ("scout", "HazyForge Scout", 1, 1, 40),
        ("anvil-agents", "Anvil Agents", 1, 3, 40),
        ("wishlist", "Wishlist Site", 1, 2, 40),
        ("world-economy", "World Economy", 2, 5, 40),
    ];
    for (pid, name, _, _, _) in proj_defs {
        iso_emit!(
            engine,
            ProjectUpserted {
                project_id: pid.into(),
                name: name.into(),
                summary: format!("Project {name}"),
                default_agent: "codex".into(),
            }
        );
    }

    // 3. Stream workspaces, replicas, multiple builders (up to 5 on world-economy!), and 40-file trees
    let harnesses = ["master", "codex", "claude", "agy", "pi"];
    for (pid, _, node_count, builder_count, file_count) in proj_defs {
        let nodes_for_proj: &[&str] = if node_count >= 2 {
            &["node-ubuntu", "node-arch"]
        } else {
            &["node-ubuntu"]
        };
        for &wid in nodes_for_proj {
            iso_emit!(
                engine,
                ProjectPropertiesUpdated {
                    project_id: pid.into(),
                    git_repo_state: "acquired".into(),
                    worker_id: wid.into(),
                    workspace_path: Some(format!("/ws/{wid}/{pid}")),
                    verified_git: true,
                    preferred_harness: "codex".into(),
                    preferred_model: "gpt-6.3-astra".into(),
                    builder_paused: false,
                    desired_worktree_limit: 3,
                }
            );
            if file_count > 0 {
                let mut entries = vec![anvil_iso::FsTreeEntryViz {
                    path: "src".into(),
                    is_dir: true,
                    status: "modified".into(),
                    added_lines: 0,
                    removed_lines: 0,
                }];
                for i in 0..file_count {
                    entries.push(anvil_iso::FsTreeEntryViz {
                        path: format!("src/mod_{i}/file_{i}.rs"),
                        is_dir: false,
                        status: if i % 3 == 0 { "modified".into() } else { "clean".into() },
                        added_lines: (i as u32) % 10,
                        removed_lines: 1,
                    });
                }
                iso_emit!(
                    engine,
                    WorkspaceTreeSnapshot {
                        project_id: pid.into(),
                        worker_id: Some(wid.into()),
                        workspace_path: format!("/ws/{wid}/{pid}"),
                        entries: entries,
                    }
                );
            }
        }
        for bidx in 0..builder_count {
            let h = harnesses[bidx];
            iso_emit!(
                engine,
                BuilderThreadUpdated {
                    project_id: pid.into(),
                    thread_id: format!("tid-{pid}-{h}"),
                    worker_id: "node-ubuntu".into(),
                    harness: h.into(),
                    model: "gpt-6.3-astra".into(),
                    requested_model: None,
                    effective_access: None,
                    effective_sandbox: None,
                    ownership: "managed".into(),
                    status: if bidx == 0 { "busy".into() } else { "idle".into() },
                    active_tool: None,
                    active_turn_id: None,
                    backoff_reason: None,
                    backoff_attempt: None,
                    backoff_max_attempts: None,
                    backoff_next_retry_at: None,
                    paired_state: None,
                    rolling_summary: String::new(),
                }
            );
        }
    }

    let assert_all_well_spaced = |scene: &anvil_iso::RenderScene, label: &str, min_gap: f64| {
        for i in 0..scene.nodes.len() {
            for j in (i + 1)..scene.nodes.len() {
                let a = &scene.nodes[i];
                let b = &scene.nodes[j];
                assert!(
                    !a.bounds.intersects_xy(&b.bounds, min_gap),
                    "[{label}] `{}` ({:?}) and `{}` ({:?}) violate min_gap={min_gap}",
                    a.node_id,
                    a.bounds,
                    b.node_id,
                    b.bounds
                );
            }
        }
    };

    let scene = engine.render_scene();
    assert_all_well_spaced(&scene, "full-6-project-unfolded", 12.0);

    // 4. Verify every project's node island(s) sit directly east of their parent project (cohesive compounds!)
    for (pidx, (pid, _, node_count, _, _)) in proj_defs.iter().enumerate() {
        let pnode = scene
            .nodes
            .iter()
            .find(|n| n.node_id == format!("project:{pidx}"))
            .unwrap_or_else(|| panic!("missing project:{pidx}"));
        let u_island = scene
            .nodes
            .iter()
            .find(|n| n.node_id == format!("fs:{pid}@node-ubuntu"))
            .unwrap_or_else(|| panic!("missing ubuntu island for {pid}"));
        assert!(
            u_island.anchor.x >= pnode.anchor.x + 16.0 + anvil_iso::PROJECT_TO_ISLAND_GAP - 0.1,
            "{pid}: primary island ({:?}) must sit directly east of parent project ({:?})",
            u_island.anchor,
            pnode.anchor
        );
        assert!(
            (u_island.anchor.y - pnode.anchor.y).abs() <= 4.0,
            "{pid}: primary island ({:?}) must stay vertically aligned with parent project ({:?})",
            u_island.anchor,
            pnode.anchor
        );
        if *node_count >= 2 {
            let a_island = scene
                .nodes
                .iter()
                .find(|n| n.node_id == format!("fs:{pid}@node-arch"))
                .unwrap_or_else(|| panic!("missing arch island for {pid}"));
            assert!(
                a_island.anchor.x >= u_island.bounds.max_x + anvil_iso::SIBLING_ISLAND_GAP - 0.1,
                "{pid}: replica island ({:?}) must sit directly east of primary island ({:?})",
                a_island.anchor,
                u_island.bounds
            );
            assert!(
                (a_island.anchor.y - u_island.anchor.y).abs() <= 1.0,
                "{pid}: sibling islands must share row alignment"
            );
        }
    }

    // 5. Verify ALL belts across the full 6-project multi-node campus are 100% planar (0 crossings)!
    for prim in &scene.primitives {
        if let anvil_iso::RenderPrimitive::BeltRun { id, waypoints, .. } = prim {
            assert!(
                waypoints.iter().all(|w| w.z <= 0.1),
                "belt `{id}` unexpectedly required a crossing bridge: {waypoints:?}"
            );
        }
    }

    // 6. Folding Row 0 (`hazy-trade` on both nodes) smoothly tightens Row 1 (`scout`) upward;
    //    unfolding restores generous non-overlapping spacing!
    let scout_y_unfolded = scene
        .nodes
        .iter()
        .find(|n| n.node_id == "project:2")
        .unwrap()
        .anchor
        .y;
    engine.set_fs_fold_all_for("hazy-trade", Some("node-ubuntu"), true);
    engine.set_fs_fold_all_for("hazy-trade", Some("node-arch"), true);
    let folded_scene = engine.render_scene();
    assert_all_well_spaced(&folded_scene, "after-fold-row0", 12.0);
    let scout_y_folded = folded_scene
        .nodes
        .iter()
        .find(|n| n.node_id == "project:2")
        .unwrap()
        .anchor
        .y;
    assert!(
        scout_y_folded < scout_y_unfolded - 20.0,
        "folding Row 0 should pull Row 1 upward cleanly (unfolded={scout_y_unfolded}, folded={scout_y_folded})"
    );
    engine.set_fs_fold_all_for("hazy-trade", Some("node-ubuntu"), false);
    engine.set_fs_fold_all_for("hazy-trade", Some("node-arch"), false);
    let refolded_scene = engine.render_scene();
    assert_all_well_spaced(&refolded_scene, "after-unfold-row0", 12.0);

    // 7. Toggling `show_fs_tree` OFF & ON keeps zero overlap
    engine.set_show_fs_tree(false);
    assert_all_well_spaced(&engine.render_scene(), "fs-tree-off", 12.0);
    engine.set_show_fs_tree(true);
    assert_all_well_spaced(&engine.render_scene(), "fs-tree-on", 12.0);

    // 8. Focusing a single project brings it cleanly to the front of the project zone (keeping its
    //    wide 5-builder west bridge completely clear of System Ops); Show All restores all 6 cleanly.
    engine.focus_only_project("world-economy");
    let solo = engine.render_scene();
    assert_all_well_spaced(&solo, "solo-world-economy", 12.0);
    let we_solo = solo.nodes.iter().find(|n| n.node_id == "project:5").unwrap();
    let expected_zone_min_x = anvil_iso::PROJECT_ZONE_ORIGIN_X - 2.1;
    assert!(
        we_solo.bounds.min_x >= expected_zone_min_x - 0.5
            && we_solo.bounds.min_x <= expected_zone_min_x + 2.0
            && (we_solo.anchor.y - anvil_iso::PROJECT_ZONE_ORIGIN_Y).abs() < 1e-3,
        "solo focused project should compact cleanly to the front of the project zone while keeping its west bridge clear, got anchor={:?} bounds={:?}",
        we_solo.anchor,
        we_solo.bounds
    );
    engine.show_all_projects();
    assert_all_well_spaced(&engine.render_scene(), "show-all-restored", 12.0);

    // 9. Adding 5 cluster peers widens `cluster_mesh` eastward and slides `goal_director` & `human_trier` clear!
    engine.set_daemon_topology(Some(anvil_iso::DaemonTopologyViz {
        attached: true,
        role: "leader".into(),
        term: 5,
        node_id: "node-ubuntu".into(),
        node_label: "ubuntu-wsl".into(),
        mesh_provider: "static".into(),
        self_os: "linux".into(),
        self_environment: "wsl".into(),
        peers: (1..=5)
            .map(|i| anvil_iso::DaemonPeerViz {
                node_id: format!("node-peer-{i}"),
                label: format!("peer-{i}"),
                role: "follower".into(),
                online: true,
                os: "linux".into(),
                environment: "linux".into(),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }));
    assert_all_well_spaced(&engine.render_scene(), "wide-6-node-cluster-mesh", 12.0);

    // 10. `reset_layout()` preserves full zero-overlap compound cohesion
    engine.reset_layout();
    assert_all_well_spaced(&engine.render_scene(), "after-reset-layout", 12.0);
}

#[test]
fn shared_agent_hall_renders_kind_aware_tool_decks_for_trier_producer_and_specialist() {
    let mut engine = IsoSceneEngine::new();
    for (id, name, kind, backing) in [
        ("human-trier", "Human Trier", "human_trier", None),
        (
            "videographer",
            "Videographer",
            "artifact_producer",
            Some("hazy-media-suite".to_string()),
        ),
        ("drift-watch", "Drift Watch", "specialist", None),
    ] {
        engine.apply(anvil_iso::VizEvent::AgentProfileChanged {
            project_id: "*".into(),
            profile_id: id.into(),
            profile_name: name.into(),
            enabled: true,
            action: "upserted".into(),
            has_stack_drained_listener: false,
            has_agent_settled_listener: false,
            timer_interval_secs: None,
            description: format!("Test {name}"),
            access: "read_only".into(),
            skills: vec![],
            process_contexts: vec![],
            allowed_tools: vec![],
            model: Some("gpt-6.3-astra".into()),
            agent_kind: kind.into(),
            origin: "builtin".into(),
            backing_project_id: backing,
        });
    }

    let scene = engine.render_scene();
    let box_ids: Vec<&str> = scene
        .primitives
        .iter()
        .filter_map(|p| match p {
            anvil_iso::RenderPrimitive::Box { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect();

    // Human Trier bay shows black-box QA tools, NOT read-only Specialist `git_diff` / `submit_report`!
    assert!(box_ids.contains(&"spec_tool_global_human-trier_open_target_app"));
    assert!(box_ids.contains(&"spec_tool_global_human-trier_look_at_screen"));
    assert!(box_ids.contains(&"spec_tool_global_human-trier_deploy_feedback_packet"));
    assert!(!box_ids.contains(&"spec_tool_global_human-trier_git_diff"));
    assert!(!box_ids.contains(&"spec_tool_global_human-trier_submit_report"));

    // Videographer (artifact_producer) bay shows media studio & backing improvement tools!
    assert!(box_ids.contains(&"spec_tool_global_videographer_read_backing_repo"));
    assert!(box_ids.contains(&"spec_tool_global_videographer_run_production_command"));
    assert!(box_ids.contains(&"spec_tool_global_videographer_send_backing_improvement_note"));
    assert!(box_ids.contains(&"spec_tool_global_videographer_submit_production_result"));
    assert!(!box_ids.contains(&"spec_tool_global_videographer_git_diff"));

    // Specialist bay keeps read-only specialist tools!
    assert!(box_ids.contains(&"spec_tool_global_drift-watch_git_diff"));
    assert!(box_ids.contains(&"spec_tool_global_drift-watch_submit_report"));
}

#[test]
fn connector_visibility_metadata_keeps_at_rest_canvas_minimal_and_hover_scoped() {
    let mut engine = IsoSceneEngine::new();
    iso_emit!(
        engine,
        ProjectUpserted {
            project_id: "alpha".into(),
            name: "Alpha".into(),
            summary: "Visibility test project".into(),
            default_agent: "codex".into(),
        }
    );
    iso_emit!(
        engine,
        WorkspaceTreeSnapshot {
            project_id: "alpha".into(),
            worker_id: None,
            workspace_path: "/tmp/alpha".into(),
            entries: vec![anvil_iso::FsTreeEntryViz {
                path: "src/main.rs".into(),
                is_dir: false,
                status: "clean".into(),
                added_lines: 0,
                removed_lines: 0,
            }],
        }
    );
    engine.apply(anvil_iso::VizEvent::AgentProfileChanged {
        project_id: "*".into(),
        profile_id: "drift-watch".into(),
        profile_name: "Drift Watch".into(),
        enabled: true,
        action: "upserted".into(),
        has_stack_drained_listener: false,
        has_agent_settled_listener: false,
        timer_interval_secs: None,
        description: "Test specialist".into(),
        access: "read_only".into(),
        skills: vec![],
        process_contexts: vec![],
        allowed_tools: vec![],
        model: Some("gpt-6.3-astra".into()),
        agent_kind: "specialist".into(),
        origin: "builtin".into(),
        backing_project_id: None,
    });

    let scene = engine.render_scene();
    let connectors: Vec<_> = scene
        .primitives
        .iter()
        .filter_map(|p| match p {
            anvil_iso::RenderPrimitive::Connector {
                id,
                from_node_id,
                to_node_id,
                focus_id,
                visibility,
                ..
            } => Some((
                id.as_str(),
                from_node_id.as_deref(),
                to_node_id.as_deref(),
                focus_id.as_deref(),
                visibility.as_deref(),
            )),
            _ => None,
        })
        .collect();
    assert!(!connectors.is_empty(), "scene should emit connectors");

    // Every connector in the scene must declare explicit visibility & endpoint node IDs.
    for (id, from_nid, to_nid, _, vis) in &connectors {
        assert!(
            matches!(*vis, Some("always" | "active_or_hover" | "hover")),
            "connector `{id}` must declare explicit visibility, got {:?}",
            vis
        );
        assert!(
            from_nid.is_some() && to_nid.is_some(),
            "connector `{id}` must declare both from_node_id and to_node_id"
        );
    }

    // Reference fan-out lines stay hidden at rest (`hover`) and point to exact endpoints.
    let global_proj = connectors
        .iter()
        .find(|(id, ..)| *id == "conn_global_proj_0")
        .expect("conn_global_proj_0 present");
    assert_eq!(global_proj.1, Some("global"));
    assert_eq!(global_proj.2, Some("project:0"));
    assert_eq!(global_proj.4, Some("hover"));

    let global_cutter = connectors
        .iter()
        .find(|(id, ..)| *id == "conn_global_cutter")
        .expect("conn_global_cutter present");
    assert_eq!(global_cutter.4, Some("hover"));

    // Local FS tree branches stay visible at rest (`always`).
    assert!(
        connectors
            .iter()
            .any(|(id, _, _, _, vis)| id.starts_with("fs_edge_") && *vis == Some("always")),
        "local FS tree edges should remain `always` visible"
    );

    // Agent Hall sub-bay lines carry agent focus_id and use `active_or_hover`.
    let spec_ctx = connectors
        .iter()
        .find(|(id, ..)| *id == "conn_spec_ctx_llm_global_drift-watch")
        .expect("conn_spec_ctx_llm_global_drift-watch present");
    assert_eq!(spec_ctx.3, Some("agent:drift-watch"));
    assert_eq!(spec_ctx.4, Some("active_or_hover"));

    // Only tiny local structural connectors may be `always` visible at rest.
    for (id, _, _, _, vis) in &connectors {
        if *vis == Some("always") {
            assert!(
                id.starts_with("fs_edge_")
                    || id.starts_with("conn_wt_stage_")
                    || id.starts_with("conn_master_to_sub_")
                    || id.starts_with("conn_cluster_bus_0_"),
                "unexpected always-visible connector `{id}` would clutter at-rest canvas"
            );
        }
    }
}

#[test]
fn wi63_hall_status_and_legacy_receipts_count_once_live_and_on_replay() {
    use anvil_iso::VizEvent;
    let mut engine = IsoSceneEngine::new();
    let mut events = Vec::new();
    for (model, runs, input, output) in [
        ("agy:gemini-4-neon-high", 6, 3_400_000, 24_500),
        ("codex:gpt-6.3-astra", 4, 1_100_000, 5_625),
    ] {
        for run in 0..runs {
            let status = VizEvent::SpecialistAgentUpdated {
                project_id: "sample".into(),
                profile_id: "qa".into(),
                profile_name: "QA".into(),
                trigger: "human_trier:qa".into(),
                access: "read_only".into(),
                status: "pass".into(),
                target_harness: None,
                skills: vec![],
                summary: String::new(),
                findings: vec![],
                model: Some(model.into()),
                input_tokens: input,
                output_tokens: output,
            };
            let receipt = |lane: &str, call_id: String, cached| VizEvent::LlmUsageRecorded {
                call_id,
                lane: lane.into(),
                project_id: Some("sample".into()),
                source_label: "QA".into(),
                model: Some(model.into()),
                input_tokens: input,
                output_tokens: output,
                cached_input_tokens: cached,
            };
            events.push(status);
            events.push(receipt(
                "ctrl:agent_hall",
                format!("spec:qa:{model}-{run}"),
                0,
            ));
            events.push(receipt(
                "ctrl:human_trier",
                format!("resp:{model}-{run}"),
                42,
            ));
        }
    }
    for event in events.iter().chain(&events) {
        engine.apply(event.clone());
    }
    let rt = engine.telemetry().run_tokens;
    assert_eq!(rt, anvil_iso::compute_run_tokens_from_events(&events));
    assert_eq!(rt.by_lane.len(), 1);
    assert_eq!(rt.by_lane["human_trier"], rt.total);
    assert_eq!(rt.by_project["sample"], rt.total);
    assert_eq!(rt.total.call_count, 10);
    assert_eq!(rt.total.input_tokens, 24_800_000);
    assert_eq!(rt.total.output_tokens, 169_500);
    assert_eq!(rt.total.total_tokens, 24_969_500);
    assert_eq!(rt.total.cached_input_tokens, 420);

    // A generic specialist has no responder, and can also run standalone.
    let mut generic = events[0].clone();
    if let VizEvent::SpecialistAgentUpdated { trigger, .. } = &mut generic {
        *trigger = "manual".into();
    }
    let pair = [generic, events[1].clone()];
    let one = anvil_iso::compute_run_tokens_from_events(&pair);
    assert_eq!(one.by_lane.len(), 1);
    assert_eq!(one.by_lane["specialist"].call_count, 1);
    assert_eq!(one.total.total_tokens, 3_424_500);
    assert_eq!(one, anvil_iso::compute_run_tokens_from_events(&pair[..1]));

    // A different completion can race between status and receipt.
    let interleaved = [pair[0].clone(), events[2].clone(), pair[1].clone()];
    let totals = anvil_iso::compute_run_tokens_from_events(&interleaved);
    assert_eq!(totals.total.call_count, 2);
    assert_eq!(totals.by_lane["specialist"].call_count, 1);

    // Some bridges used a shared ID. Prefer the cached responder data in
    // either order without dropping an unrelated call with the same cost.
    let mut shared = events[2].clone();
    if let VizEvent::LlmUsageRecorded {
        lane,
        cached_input_tokens,
        ..
    } = &mut shared
    {
        *lane = "ctrl:agent_hall".into();
        *cached_input_tokens = 0;
    }
    for pair in [
        [shared.clone(), events[2].clone()],
        [events[2].clone(), shared],
    ] {
        let rt = anvil_iso::compute_run_tokens_from_events(&pair);
        assert_eq!(rt.by_lane.len(), 1);
        assert_eq!(rt.by_lane["human_trier"].call_count, 1);
        assert_eq!(rt.total.cached_input_tokens, 42);
    }
}
