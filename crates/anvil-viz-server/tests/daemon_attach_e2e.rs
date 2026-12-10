use std::time::Duration;

use anvil_agentd::{DaemonClient, DaemonConfig, DaemonServer};
use anvil_iso::VizEvent;
use anvil_protocol::{FailoverPolicy, MeshProviderKind};
use anvil_viz_server::bridge::{BurstConfigDto, LiveBridge, ServerWireMsg};
use uuid::Uuid;

#[tokio::test]
async fn viz_server_attaches_to_anvil_agentd_streams_events_seeds_and_resets() {
    let dir = std::env::temp_dir().join(format!(
        "anvil-viz-attach-e2e-{}",
        Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let sock = dir.join("daemon.sock");

    let cfg = DaemonConfig {
        data_dir: Some(dir.clone()),
        socket_path: Some(sock.clone()),
        http_bind: None,
        advertise_addr: None,
        node_id: Some("viz-attached-node".to_string()),
        node_label: Some("studio-host".to_string()),
        mesh_provider: MeshProviderKind::Static,
        peers: Vec::new(),
        failover_policy: FailoverPolicy::Auto,
        checkpoint_interval_secs: 0,
        enable_live_llm: false,
        ..DaemonConfig::default()
    };

    let daemon = DaemonServer::start(cfg).await.expect("start anvil-agentd");
    let client = DaemonClient::unix(&sock);
    let bridge = LiveBridge::start_attached(client.clone(), BurstConfigDto::default())
        .await
        .expect("attach LiveBridge to daemon");
    assert!(bridge.is_daemon_attached());

    let mut wire_rx = bridge.subscribe();

    // Send Studio + Mobile messages and register a project via Studio's LiveBridge -> lands in anvil-agentd and streams back as VizEvents with client thumbprints!
    bridge
        .ingest_message("hello from studio attached mode".to_string(), None)
        .await
        .expect("ingest via attached bridge");
    bridge
        .ingest_message_with_origin(
            "hello from mobile surface".to_string(),
            None,
            Some("mobile".to_string()),
            None,
            None,
            None,
        )
        .await
        .expect("ingest mobile surface via attached bridge");
    bridge
        .register_project(
            "hazy-trade".to_string(),
            "Hazy Trade".to_string(),
            "Trading bot".to_string(),
            None,
        )
        .await
        .expect("register project via attached bridge");

    let mut saw_msg = false;
    let mut saw_mobile_msg = false;
    let mut saw_proj = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && !(saw_msg && saw_mobile_msg && saw_proj) {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(rem, wire_rx.recv()).await {
            Ok(Ok(ServerWireMsg::Event { event, .. })) => match event {
                VizEvent::MessageStored {
                    content,
                    source_surface,
                    origin_node,
                    ..
                } if content.contains("hello from studio attached mode") => {
                    assert_eq!(source_surface.as_deref(), Some("studio"));
                    assert_eq!(origin_node.as_deref(), Some("viz-attached-node"));
                    saw_msg = true;
                }
                VizEvent::MessageStored {
                    content,
                    source_surface,
                    origin_node,
                    ..
                } if content.contains("hello from mobile surface") => {
                    assert_eq!(source_surface.as_deref(), Some("mobile"));
                    assert_eq!(origin_node.as_deref(), Some("viz-attached-node"));
                    saw_mobile_msg = true;
                }
                VizEvent::ProjectUpserted { project_id, .. } if project_id == "hazy-trade" => {
                    saw_proj = true;
                }
                _ => {}
            },
            _ => break,
        }
    }
    assert!(saw_msg, "Studio WS must receive studio MessageStored streamed from anvil-agentd");
    assert!(saw_mobile_msg, "Studio WS must receive mobile MessageStored thumbprint from anvil-agentd");
    assert!(saw_proj, "Studio WS must receive ProjectUpserted streamed from anvil-agentd");

    // Verify durable state landed on the background daemon itself.
    let tl = client
        .chat_timeline(Some("local_chat".into()), None, None, 20)
        .await
        .expect("daemon timeline");
    assert_eq!(tl.entries.len(), 2);
    assert_eq!(tl.entries[0].content, "hello from studio attached mode");
    assert_eq!(tl.entries[1].content, "hello from mobile surface");

    // Verify workspace seeding, burst config update, and native ResetRuntime work seamlessly
    // on the always-on anvil-agentd while preserving daemon NodeId & paired devices!
    bridge
        .seed_tracked_projects()
        .await
        .expect("seed tracked projects via attached daemon");
    let projects_after_seed = client.list_projects().await.expect("list seeded projects");
    assert!(projects_after_seed.iter().any(|p| p.project_id == "hazy-trade"));
    assert!(projects_after_seed.iter().any(|p| p.project_id == "hazy-chat"));
    assert!(projects_after_seed.iter().any(|p| p.project_id == "scout"));

    bridge
        .update_burst_config(BurstConfigDto {
            quiet_window_ms: 900,
            max_window_ms: 3500,
            max_messages: 6,
            checkpoint_interval_secs: 45,
        })
        .await
        .expect("update burst config via attached daemon");

    // Pair a device before reset and verify reset keeps device pairings & node identity intact.
    let paired = client
        .create_pairing_code("my-phone", anvil_protocol::ClientSurface::Mobile, 300)
        .await
        .expect("create pairing code");
    let _claimed = client
        .call(
            anvil_protocol::ClientRequest::ClaimPairingCode {
                code: paired.code,
                label: Some("my-phone".into()),
                surface: Some(anvil_protocol::ClientSurface::Mobile),
            },
            None,
        )
        .await
        .expect("claim pairing code");

    bridge
        .reset()
        .await
        .expect("reset runtime cleanly via attached anvil-agentd");

    // Verify daemon runtime state is wiped to clean slate while identity + paired devices survive!
    let tl_after = client
        .chat_timeline(Some("local_chat".into()), None, None, 20)
        .await
        .expect("daemon timeline after reset");
    assert!(tl_after.entries.is_empty(), "reset must clear durable messages");
    let projects_after_reset = client
        .list_projects()
        .await
        .expect("list projects after reset");
    assert!(
        projects_after_reset.is_empty(),
        "reset must clear durable projects"
    );
    let health_after = client.health().await.expect("health after reset");
    assert_eq!(health_after.node.node_id.as_str(), "viz-attached-node");
    let devices_after = client.list_devices().await.expect("devices after reset");
    assert_eq!(
        devices_after.len(),
        1,
        "paired remote devices must survive runtime reset"
    );

    // Verify post-reset seeded projects AND messages stream live over UDS (`sub.min_seq` reset to 0)!
    let mut post_reset_rx = bridge.subscribe();
    bridge
        .seed_tracked_projects()
        .await
        .expect("re-seed projects after reset");
    bridge
        .ingest_message("post-reset fresh message".to_string(), None)
        .await
        .expect("ingest after reset");

    let mut saw_post_proj = false;
    let mut saw_post_msg = false;
    let post_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < post_deadline && !(saw_post_proj && saw_post_msg) {
        let rem = post_deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(rem, post_reset_rx.recv()).await {
            Ok(Ok(ServerWireMsg::Event { event, .. })) => match event {
                VizEvent::ProjectUpserted { project_id, .. } if project_id == "hazy-trade" => {
                    saw_post_proj = true;
                }
                VizEvent::MessageStored { content, .. }
                    if content.contains("post-reset fresh message") =>
                {
                    saw_post_msg = true;
                }
                _ => {}
            },
            _ => break,
        }
    }
    assert!(
        saw_post_proj,
        "post-reset ProjectUpserted (seq=1) must stream live over UDS without being dropped by stale min_seq"
    );
    assert!(
        saw_post_msg,
        "post-reset MessageStored must stream live over UDS"
    );

    let tl_post = client
        .chat_timeline(Some("local_chat".into()), None, None, 20)
        .await
        .expect("timeline post reset");
    assert_eq!(tl_post.entries.len(), 1);
    assert_eq!(tl_post.entries[0].content, "post-reset fresh message");

    // Verify live Ops Code execution streams OpsCodeEvent frames over Studio's WS & updates ops_runs snapshot!
    let mut ops_rx = bridge.subscribe();
    let batch = bridge
        .run_ops_code(anvil_protocol::OpsCodeExecRequest {
            exec_id: "viz-ops-e2e-1".into(),
            language: anvil_protocol::OpsCodeLanguage::Python,
            code: "print('STUDIO_LIVE_LINE_1')\nprint('STUDIO_LIVE_LINE_2')\n".into(),
            args: vec![],
            cwd: None,
            timeout_secs: Some(15),
            target_node: None,
            principal: anvil_protocol::OpsCallerPrincipal::local_admin(
                Some(anvil_protocol::ClientSurface::Studio),
                None,
            ),
        })
        .await
        .expect("run_ops_code via LiveBridge");
    assert!(batch.all_ok, "expected studio ops run ok: {batch:?}");

    let mut saw_ops_start = false;
    let mut saw_ops_chunk = false;
    let mut saw_ops_finish = false;
    let ops_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < ops_deadline
        && !(saw_ops_start && saw_ops_chunk && saw_ops_finish)
    {
        let rem = ops_deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(rem, ops_rx.recv()).await {
            Ok(Ok(ServerWireMsg::OpsCodeEvent { event })) => match event {
                anvil_viz_server::daemon_attach::OpsCodeStreamEventDto::Started {
                    exec_id,
                    ..
                } if exec_id == "viz-ops-e2e-1" => saw_ops_start = true,
                anvil_viz_server::daemon_attach::OpsCodeStreamEventDto::Chunk {
                    exec_id,
                    data,
                    ..
                } if exec_id == "viz-ops-e2e-1" && data.contains("STUDIO_LIVE_LINE_1") => {
                    saw_ops_chunk = true;
                }
                anvil_viz_server::daemon_attach::OpsCodeStreamEventDto::Finished {
                    exec_id,
                    ok,
                    ..
                } if exec_id == "viz-ops-e2e-1" && ok => saw_ops_finish = true,
                _ => {}
            },
            Ok(Ok(_)) => continue,
            _ => break,
        }
    }
    assert!(saw_ops_start, "Studio WS must receive OpsCodeEvent::Started");
    assert!(saw_ops_chunk, "Studio WS must receive live OpsCodeEvent::Chunk");
    assert!(saw_ops_finish, "Studio WS must receive OpsCodeEvent::Finished");

    let snap_runs = bridge.ops_runs_snapshot().await;
    assert!(
        snap_runs
            .iter()
            .any(|r| r.exec_id == "viz-ops-e2e-1" && r.status == "ok" && !r.chunks.is_empty()),
        "ops_runs snapshot must retain streamed output: {snap_runs:?}"
    );

    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn composable_contexts_roundtrip_over_viz_bridge_and_daemon() {
    let dir = std::env::temp_dir().join(format!(
        "anvil-viz-ctx-e2e-{}",
        Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let sock = dir.join("daemon.sock");

    let cfg = DaemonConfig {
        data_dir: Some(dir.clone()),
        socket_path: Some(sock.clone()),
        http_bind: None,
        advertise_addr: None,
        node_id: Some("viz-ctx-node".to_string()),
        node_label: Some("studio-ctx".to_string()),
        mesh_provider: MeshProviderKind::Static,
        peers: Vec::new(),
        failover_policy: FailoverPolicy::Auto,
        checkpoint_interval_secs: 0,
        enable_live_llm: false,
        ..DaemonConfig::default()
    };

    let daemon = DaemonServer::start(cfg).await.expect("start anvil-agentd");
    let client = DaemonClient::unix(&sock);
    let bridge = LiveBridge::start_attached(client.clone(), BurstConfigDto::default())
        .await
        .expect("attach LiveBridge to daemon");

    // 1. Clean by default: zero custom contexts, 4 editable starter templates, 4 built-in capabilities.
    let initial = bridge.list_composable_contexts().await.unwrap();
    assert_eq!(initial["contexts"].as_array().unwrap().len(), 0);
    assert_eq!(initial["templates"].as_array().unwrap().len(), 4);
    assert_eq!(initial["process_contexts"].as_array().unwrap().len(), 4);

    // 2. Register a project + upsert a Law and a Guardrail over LiveBridge -> UDS -> anvil-agentd.
    bridge
        .register_project(
            "hazy-trade".into(),
            "Hazy Trade".into(),
            "Trading runtime".into(),
            None,
        )
        .await
        .unwrap();

    let saved_law = bridge
        .upsert_composable_context(serde_json::json!({
            "id": "direct-to-master",
            "name": "Direct-to-Master Delivery",
            "kind": "law",
            "responsibility": "delivery_and_git",
            "scope": "global",
            "targets": ["auto"],
            "priority": 70,
            "directive": "Operate directly on master; leave no stale worktrees.",
            "skills": ["linear-git"],
            "enabled": true
        }))
        .await
        .unwrap();
    assert_eq!(saved_law.id, "direct-to-master");

    let saved_guard = bridge
        .upsert_composable_context(serde_json::json!({
            "id": "pause-when-unsure",
            "name": "Pause When Unsure",
            "kind": "guardrail",
            "responsibility": "safety_and_uncertainty",
            "scope": "global",
            "targets": ["auto"],
            "priority": 95,
            "directive": "Do NOT commit or push when genuinely unsure.",
            "enabled": true
        }))
        .await
        .unwrap();
    assert_eq!(saved_guard.id, "pause-when-unsure");

    // 3. Preview effective builder prompt -> Strict isolation + Guardrail ahead of Law + bundled skill!
    let preview = bridge
        .preview_composed_contexts(
            Some("hazy-trade".into()),
            "builders".into(),
            Some("codex".into()),
        )
        .await
        .unwrap();
    assert_eq!(preview["context_policy"], "strict");
    assert!(
        preview["isolation_summary"]
            .as_str()
            .unwrap()
            .contains("skip_host_skill_discovery=true")
    );
    let md = preview["bundle"]["prompt_markdown"].as_str().unwrap();
    assert!(md.contains("Balancing `GUARDRAIL` vs `LAW / PROCESS`"));
    assert!(md.find("Pause When Unsure").unwrap() < md.find("Direct-to-Master Delivery").unwrap());
    assert_eq!(preview["bundle"]["composed_skills"][0]["skill"], "linear-git");

    // 4. Mute `direct-to-master` on `hazy-trade` and attach a project default skill.
    let updated_proj = bridge
        .update_project_context_config(
            "hazy-trade".into(),
            Some("project_only".into()),
            None,
            Some(vec!["direct-to-master".into()]),
            Some(vec!["rust-canonical".into()]),
        )
        .await
        .unwrap();
    assert_eq!(
        updated_proj.properties.disabled_contexts,
        vec!["direct-to-master"]
    );
    let preview_after = bridge
        .preview_composed_contexts(
            Some("hazy-trade".into()),
            "builders".into(),
            Some("claude".into()),
        )
        .await
        .unwrap();
    assert_eq!(preview_after["context_policy"], "project_only");
    assert!(
        preview_after["isolation_summary"]
            .as_str()
            .unwrap()
            .contains("--safe-mode")
    );
    let md_after = preview_after["bundle"]["prompt_markdown"].as_str().unwrap();
    assert!(md_after.contains("Pause When Unsure"));
    assert!(!md_after.contains("Direct-to-Master Delivery"));
    assert_eq!(
        preview_after["bundle"]["composed_skills"][0]["skill"],
        "rust-canonical"
    );

    // 5. Delete context cleanly.
    assert!(
        bridge
            .delete_composable_context("direct-to-master".into())
            .await
            .unwrap()
    );
    let final_list = bridge.list_composable_contexts().await.unwrap();
    assert_eq!(final_list["contexts"].as_array().unwrap().len(), 1);

    // 6. Per-building model overrides + Pi Gemini Ultra builder normalization roundtrip cleanly.
    let (models_after, _) = bridge
        .set_building_model("categorizer".into(), Some("gpt-5.4-mini".into()))
        .await
        .unwrap();
    assert_eq!(models_after.get("categorizer").map(String::as_str), Some("gpt-5.4-mini"));

    let (models_pm, _) = bridge
        .set_building_model("project_manager:hazy-trade".into(), Some("o3".into()))
        .await
        .unwrap();
    assert_eq!(
        models_pm.get("project_manager:hazy-trade").map(String::as_str),
        Some("o3")
    );

    let (fetched_models, _) = bridge.get_building_models().await.unwrap();
    assert_eq!(fetched_models.get("categorizer").map(String::as_str), Some("gpt-5.4-mini"));
    assert_eq!(
        fetched_models.get("project_manager:hazy-trade").map(String::as_str),
        Some("o3")
    );

    let (models_cleared, _) = bridge
        .set_building_model("categorizer".into(), None)
        .await
        .unwrap();
    assert!(!models_cleared.contains_key("categorizer"));

    let pi_props = bridge
        .set_builder_harness(
            "hazy-trade".into(),
            "pi".into(),
            Some("gemini-4-hydrogen:high".into()),
        )
        .await
        .unwrap();
    assert_eq!(
        pi_props.preferred_model,
        "google-ai-ultra/gemini-4-hydrogen:high"
    );

    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn studio_profiles_and_snapshots_atomic_ws_reload() {
    use anvil_protocol::{DEFAULT_PROFILE_ID, ProfileSeedMode};

    let dir = std::env::temp_dir().join(format!(
        "anvil-viz-profiles-e2e-{}",
        Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let sock = dir.join("daemon.sock");

    let cfg = DaemonConfig {
        data_dir: Some(dir.clone()),
        socket_path: Some(sock.clone()),
        http_bind: None,
        node_id: Some("viz-profiles-node".into()),
        node_label: Some("viz-profiles".into()),
        enable_live_llm: false,
        ..DaemonConfig::default()
    };
    let daemon = DaemonServer::start(cfg).await.expect("start daemon");
    let client = DaemonClient::unix(&sock);
    let bridge = LiveBridge::start_attached(client.clone(), BurstConfigDto::default())
        .await
        .expect("attach viz bridge");

    // Seed Main with one project and one message.
    let _ = client
        .call(
            anvil_protocol::ClientRequest::RegisterProject {
                id: "my-build-proj".into(),
                name: Some("My Build Proj".into()),
                summary: Some("Active building project".into()),
                aliases: vec![],
            },
            None,
        )
        .await
        .expect("register project");
    bridge
        .ingest_message("main profile message".into(), None)
        .await
        .expect("ingest msg");
    let _ = bridge
        .run_ops_code(anvil_protocol::OpsCodeExecRequest {
            exec_id: "profile-ops-1".into(),
            language: anvil_protocol::OpsCodeLanguage::Python,
            code: "print('MAIN_OPS_LINE')\n".into(),
            args: vec![],
            cwd: None,
            timeout_secs: Some(15),
            target_node: None,
            principal: anvil_protocol::OpsCallerPrincipal::local_admin(
                Some(anvil_protocol::ClientSurface::Studio),
                None,
            ),
        })
        .await
        .expect("run ops code on main");
    tokio::time::sleep(Duration::from_millis(120)).await;

    // Capture a snapshot of Main via LiveBridge.
    let snap = bridge
        .capture_snapshot(
            Some("Main Snap".into()),
            Some("Baseline".into()),
            vec!["main".into()],
        )
        .await
        .expect("capture snapshot via LiveBridge");
    assert_eq!(snap.source_profile_id, DEFAULT_PROFILE_ID);

    // Subscribe to Studio WS broadcasts and switch to a new SeededFixtures profile.
    let mut ws_rx = bridge.subscribe();
    let cat_fix = bridge
        .create_profile(
            "Fixture Sandbox".into(),
            Some("3-project sandbox".into()),
            vec!["fixtures".into()],
            ProfileSeedMode::SeededFixtures,
            None,
            None,
            true,
        )
        .await
        .expect("create & switch fixtures profile");
    assert_eq!(cat_fix.active_profile_id, "fixture-sandbox");

    let mut saw_fixture_snapshot = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(rem, ws_rx.recv()).await {
            Ok(Ok(ServerWireMsg::Snapshot {
                events,
                global_context,
                profiles_catalog,
                ..
            })) => {
                if profiles_catalog
                    .as_ref()
                    .is_some_and(|c| c.active_profile_id == "fixture-sandbox")
                {
                    assert_eq!(global_context.projects.len(), 3);
                    assert!(events.iter().any(|e| matches!(
                        e,
                        VizEvent::ProjectUpserted { project_id, .. } if project_id == "hazy-trade"
                    )));
                    saw_fixture_snapshot = true;
                    break;
                }
            }
            Ok(Ok(_)) => continue,
            _ => break,
        }
    }
    assert!(
        saw_fixture_snapshot,
        "switching profiles must broadcast an atomic ServerWireMsg::Snapshot with the new profile state"
    );

    // Switch back to Main and verify Studio snapshot restores Main's project & message cleanly!
    let cat_main = bridge
        .switch_profile(DEFAULT_PROFILE_ID)
        .await
        .expect("switch back to main");
    assert_eq!(cat_main.active_profile_id, DEFAULT_PROFILE_ID);

    let ServerWireMsg::Snapshot {
        events,
        global_context,
        ops_runs,
        profiles_catalog,
        ..
    } = bridge.snapshot().await
    else {
        panic!("expected Snapshot");
    };
    assert_eq!(
        profiles_catalog.as_ref().map(|c| c.active_profile_id.as_str()),
        Some(DEFAULT_PROFILE_ID)
    );
    assert_eq!(global_context.projects.len(), 1);
    assert_eq!(global_context.projects[0].project.id.as_str(), "my-build-proj");
    assert!(events.iter().any(|e| matches!(
        e,
        VizEvent::MessageStored { content, .. } if content.contains("main profile message")
    )));
    assert!(
        ops_runs.iter().any(|r| r.exec_id == "profile-ops-1"),
        "restoring Main profile must also re-hydrate durable Ops code runs"
    );

    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
