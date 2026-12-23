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
        database_url: None,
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
            Ok(Ok(_)) => continue,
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
            Ok(Ok(_)) => continue,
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
                    code,
                    ..
                } if exec_id == "viz-ops-e2e-1"
                    && code
                        .as_deref()
                        .is_some_and(|c| c.contains("STUDIO_LIVE_LINE_1") && c.contains("STUDIO_LIVE_LINE_2")) =>
                {
                    saw_ops_start = true;
                }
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
        snap_runs.iter().any(|r| {
            r.exec_id == "viz-ops-e2e-1"
                && r.status == "ok"
                && !r.chunks.is_empty()
                && r.code
                    .as_deref()
                    .is_some_and(|c| c.contains("STUDIO_LIVE_LINE_1") && c.contains("STUDIO_LIVE_LINE_2"))
        }),
        "ops_runs snapshot must retain full command & streamed output: {snap_runs:?}"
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
        database_url: None,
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

    // 1. Clean by default: zero custom contexts, 9 editable starter templates (including
    //    `product-spec-governance`, 2 Inbox triage templates, and 2 per-project Hall QA/Recording
    //    templates), 4 built-in capabilities.
    let initial = bridge.list_composable_contexts().await.unwrap();
    assert_eq!(initial["contexts"].as_array().unwrap().len(), 0);
    let templates = initial["templates"].as_array().unwrap();
    assert_eq!(templates.len(), 9);
    let template_ids: Vec<&str> = templates
        .iter()
        .filter_map(|t| t["id"].as_str())
        .collect();
    assert_eq!(
        template_ids,
        vec![
            "direct-to-master",
            "pause-when-unsure",
            "single-canonical-code",
            "verify-before-done",
            "product-spec-governance",
            "inbox-signal-hygiene",
            "inbox-bundle-reviews",
            "project-qa-playbook",
            "project-recording-guide",
        ]
    );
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
            None,
            None,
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

    // 4. Mute `direct-to-master` on `hazy-trade`, attach a project default skill, and save per-project agent tuning.
    let updated_proj = bridge
        .update_project_context_config(
            "hazy-trade".into(),
            Some("project_only".into()),
            None,
            Some(vec!["direct-to-master".into()]),
            Some(vec!["rust-canonical".into()]),
            Some("http://127.0.0.1:5179".into()),
            Some("npm run dev".into()),
            Some(std::collections::BTreeMap::from([(
                "videographer".to_string(),
                anvil_projects::ProjectAgentTuning {
                    instructions: Some("Film hazy-trade in dark mode 16:9.".into()),
                    ..Default::default()
                },
            )])),
        )
        .await
        .unwrap();
    assert_eq!(
        updated_proj.properties.disabled_contexts,
        vec!["direct-to-master"]
    );
    assert_eq!(
        updated_proj.properties.preview_url.as_deref(),
        Some("http://127.0.0.1:5179")
    );
    let preview_after = bridge
        .preview_composed_contexts(
            Some("hazy-trade".into()),
            "builders".into(),
            Some("claude".into()),
            None,
            None,
        )
        .await
        .unwrap();
    let producer_preview = bridge
        .preview_composed_contexts(
            Some("hazy-trade".into()),
            "artifact_producer".into(),
            None,
            None,
            Some("videographer".into()),
        )
        .await
        .unwrap();
    assert_eq!(
        producer_preview["project_preview_url"].as_str(),
        Some("http://127.0.0.1:5179")
    );
    assert_eq!(
        producer_preview["agent_tuning"]["instructions"].as_str(),
        Some("Film hazy-trade in dark mode 16:9.")
    );
    let master_preview = bridge
        .preview_composed_contexts(
            Some("hazy-trade".into()),
            "master_driver".into(),
            Some("codex".into()),
            Some("gpt-6.3-astra".into()),
            None,
        )
        .await
        .unwrap();
    let master_md = master_preview["bundle"]["prompt_markdown"].as_str().unwrap();
    assert!(master_md.contains("Master Harness Driving Protocol"));
    assert!(master_md.contains("GPT-6.3 Astra"));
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
        database_url: None,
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


#[tokio::test]
async fn anv01_pre_reset_recovery_snapshot_and_simulation_isolation() {
    use anvil_protocol::DEFAULT_PROFILE_ID;
    use anvil_viz_server::bridge::StudioRuntimeModeDto;

    let dir = std::env::temp_dir().join(format!(
        "anvil-viz-anv01-{}",
        Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let sock = dir.join("daemon.sock");

    let cfg = DaemonConfig {
        data_dir: Some(dir.clone()),
        database_url: None,
        socket_path: Some(sock.clone()),
        http_bind: None,
        advertise_addr: None,
        node_id: Some("anv01-node".to_string()),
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
        .expect("attach LiveBridge");

    // 1. Seed production state on `main` profile.
    bridge
        .ingest_message("production-critical-message".into(), None)
        .await
        .expect("ingest prod message");
    bridge
        .register_project(
            "prod-app".into(),
            "Prod App".into(),
            "Live production project".into(),
            None,
        )
        .await
        .expect("register prod project");
    assert_eq!(bridge.runtime_mode().await, StudioRuntimeModeDto::Live);

    // 2. Destructive Reset State MUST automatically create a recovery snapshot BEFORE wiping!
    let recovery_id = bridge
        .reset()
        .await
        .expect("reset with automatic recovery snapshot")
        .expect("ANV-01: reset must return recovery_snapshot_id");
    assert!(
        client
            .chat_timeline(Some("local_chat".into()), None, None, 20)
            .await
            .unwrap()
            .entries
            .is_empty(),
        "reset must wipe active state"
    );

    // Restoring that automatic recovery snapshot recovers production history & projects!
    bridge
        .restore_snapshot(&recovery_id, false)
        .await
        .expect("restore automatic pre-reset recovery snapshot");
    let restored_tl = client
        .chat_timeline(Some("local_chat".into()), None, None, 20)
        .await
        .unwrap();
    assert!(
        restored_tl
            .entries
            .iter()
            .any(|e| e.content == "production-critical-message"),
        "ANV-01: restoring pre-reset recovery snapshot must recover wiped messages"
    );
    assert!(
        client
            .list_projects()
            .await
            .unwrap()
            .iter()
            .any(|p| p.project_id == "prod-app"),
        "ANV-01: restoring pre-reset recovery snapshot must recover wiped projects"
    );

    // 3. Running a simulation/demo MUST auto-isolate into a separate Simulation profile without wiping `main`!
    let _deliveries = bridge
        .run_queue_receipts_demo()
        .await
        .expect("run isolated queue receipts demo");
    let sim_mode = bridge.runtime_mode().await;
    match sim_mode {
        StudioRuntimeModeDto::Simulation {
            isolated_profile_id,
            previous_profile_id,
            ..
        } => {
            assert_ne!(
                isolated_profile_id.as_deref(),
                Some(DEFAULT_PROFILE_ID),
                "ANV-01: simulation must run in an isolated profile, NOT main"
            );
            assert_eq!(previous_profile_id.as_deref(), Some(DEFAULT_PROFILE_ID));
        }
        other => panic!("ANV-01: expected StudioRuntimeModeDto::Simulation, got {other:?}"),
    }

    // 4. Exiting simulation isolation returns to LIVE `main` with ALL production data untouched!
    let back_mode = bridge
        .exit_simulation_isolation(true)
        .await
        .expect("exit simulation isolation");
    assert_eq!(back_mode, StudioRuntimeModeDto::Live);
    let main_tl = client
        .chat_timeline(Some("local_chat".into()), None, None, 20)
        .await
        .unwrap();
    assert!(
        main_tl
            .entries
            .iter()
            .any(|e| e.content == "production-critical-message"),
        "ANV-01: main production conversation history must survive isolated simulation untouched"
    );
    assert!(
        client
            .list_projects()
            .await
            .unwrap()
            .iter()
            .any(|p| p.project_id == "prod-app"),
        "ANV-01: main production projects must survive isolated simulation untouched"
    );

    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn anv05_studio_authoritative_project_controls_and_error_propagation() {
    use std::net::SocketAddr;

    let dir = std::env::temp_dir().join(format!(
        "anvil-viz-anv05-{}",
        Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let sock = dir.join("daemon.sock");

    let cfg = DaemonConfig {
        data_dir: Some(dir.clone()),
        database_url: None,
        socket_path: Some(sock.clone()),
        http_bind: None,
        advertise_addr: None,
        node_id: Some("anv05-node".to_string()),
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
        .expect("attach LiveBridge");

    let router = anvil_viz_server::routes::build_router(bridge.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind studio test port");
    let addr = listener.local_addr().unwrap();
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    // 1. ANV-05: Create project -> Enqueue task -> Claim -> Cancel via Studio HTTP API
    //    MUST all execute against the authoritative daemon and mutate daemon state!
    let create_res = http
        .post(format!("{base}/api/projects"))
        .json(&serde_json::json!({
            "id": "alpha-ctrl",
            "name": "Alpha Ctrl",
            "summary": "ANV-05 control verification"
        }))
        .send()
        .await
        .expect("POST /api/projects");
    assert_eq!(create_res.status(), 200);
    assert!(
        client
            .list_projects()
            .await
            .unwrap()
            .iter()
            .any(|p| p.project_id == "alpha-ctrl"),
        "ANV-05: created project must exist on authoritative daemon"
    );

    let enq_res = http
        .post(format!("{base}/api/projects/enqueue"))
        .json(&serde_json::json!({
            "project_id": "alpha-ctrl",
            "title": "Build auth screen",
            "description": "Implement device scope editor"
        }))
        .send()
        .await
        .expect("POST /api/projects/enqueue");
    assert_eq!(enq_res.status(), 200);
    let enq_json: serde_json::Value = enq_res.json().await.unwrap();
    let work_id = enq_json["work_id"]
        .as_str()
        .expect("enqueue response must return work_id")
        .to_string();

    // Claim via Studio HTTP API -> MUST succeed and NOT report "project does not exist"!
    let claim_res = http
        .post(format!("{base}/api/projects/claim"))
        .json(&serde_json::json!({ "project_id": "alpha-ctrl" }))
        .send()
        .await
        .expect("POST /api/projects/claim");
    let claim_status = claim_res.status();
    let claim_json: serde_json::Value = claim_res.json().await.unwrap();
    assert_eq!(
        claim_status, 200,
        "ANV-05: claiming queued task on daemon-backed project must succeed: {claim_json}"
    );
    assert_eq!(claim_json["ok"].as_bool(), Some(true));

    let stack_after_claim = daemon
        .runtime
        .registry()
        .project_stack(&anvil_projects::ProjectId::new("alpha-ctrl"))
        .await
        .expect("fetch authoritative stack after claim");
    assert_eq!(
        stack_after_claim.active.as_ref().map(|w| w.id.as_str()),
        Some(work_id.as_str()),
        "ANV-05: daemon stack must reflect claimed task as active"
    );

    // Cancel via Studio HTTP API -> MUST succeed on authoritative daemon!
    let cancel_res = http
        .post(format!("{base}/api/projects/cancel"))
        .json(&serde_json::json!({
            "project_id": "alpha-ctrl",
            "work_id": work_id,
            "reason": "operator cancelled via Studio"
        }))
        .send()
        .await
        .expect("POST /api/projects/cancel");
    assert_eq!(cancel_res.status(), 200);
    let stack_after_cancel = daemon
        .runtime
        .registry()
        .project_stack(&anvil_projects::ProjectId::new("alpha-ctrl"))
        .await
        .expect("fetch authoritative stack after cancel");
    assert!(
        stack_after_cancel.active.is_none(),
        "ANV-05: daemon stack must clear active task after Cancel"
    );

    // 2. ANV-05: Operations rejected by daemon (nonexistent project) MUST return HTTP 400 and NEVER ok: true!
    let bad_claim = http
        .post(format!("{base}/api/projects/claim"))
        .json(&serde_json::json!({ "project_id": "nonexistent-project-xyz" }))
        .send()
        .await
        .expect("POST bad claim");
    assert_eq!(
        bad_claim.status(),
        400,
        "ANV-05: claiming on nonexistent project must return HTTP 400"
    );
    let bad_claim_json: serde_json::Value = bad_claim.json().await.unwrap();
    assert!(
        bad_claim_json["error"].as_str().is_some(),
        "ANV-05: rejected request must return explicit error message: {bad_claim_json}"
    );

    let bad_cancel = http
        .post(format!("{base}/api/projects/cancel"))
        .json(&serde_json::json!({
            "project_id": "nonexistent-project-xyz",
            "reason": "nope"
        }))
        .send()
        .await
        .expect("POST bad cancel");
    assert_eq!(bad_cancel.status(), 400);

    server_task.abort();
    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn event_archive_compacts_live_snapshot_persists_across_restarts_and_can_restore() {
    let dir = std::env::temp_dir().join(format!(
        "anvil-viz-archive-e2e-{}",
        Uuid::new_v4().simple()
    ));
    let viz_data = dir.join("viz-data");
    std::fs::create_dir_all(&viz_data).expect("create temp dirs");
    let sock = dir.join("daemon.sock");

    let cfg = DaemonConfig {
        data_dir: Some(dir.clone()),
        database_url: None,
        socket_path: Some(sock.clone()),
        http_bind: None,
        advertise_addr: None,
        node_id: Some("archive-test-node".to_string()),
        node_label: Some("archive-host".to_string()),
        mesh_provider: MeshProviderKind::Static,
        peers: Vec::new(),
        failover_policy: FailoverPolicy::Auto,
        checkpoint_interval_secs: 0,
        enable_live_llm: false,
        ..DaemonConfig::default()
    };

    let daemon = DaemonServer::start(cfg).await.expect("start daemon");
    let client = DaemonClient::unix(&sock);
    let bridge = LiveBridge::start_attached_with_data_dir(
        client.clone(),
        BurstConfigDto::default(),
        Some(viz_data.clone()),
    )
    .await
    .expect("attach bridge");
    // Use a long burst quiet window so the 1.8s default auto-flush does not race with
    // the exact pre/post archive event count assertions below.
    let _ = bridge
        .update_burst_config(BurstConfigDto {
            quiet_window_ms: 60_000,
            max_window_ms: 60_000,
            max_messages: 100,
            checkpoint_interval_secs: 0,
        })
        .await;

    // Create a project, work items, messages, and noisy durable progress updates.
    bridge
        .register_project(
            "demo-app".to_string(),
            "Demo App".to_string(),
            "Archive verification project".to_string(),
            Some("codex".to_string()),
        )
        .await
        .expect("register project");
    let wi_id = bridge
        .enqueue_work(
            "demo-app".to_string(),
            "Implement archive".to_string(),
            "Implement archive".to_string(),
            1,
        )
        .await
        .expect("enqueue work");
    let _ = bridge.claim_next("demo-app".to_string()).await.expect("claim");
    for i in 0..25 {
        bridge
            .update_progress(
                "demo-app".to_string(),
                wi_id.clone(),
                format!("progress tick #{i}"),
            )
            .await
            .expect("progress update");
    }
    bridge
        .ingest_message("hello before archive".to_string(), None)
        .await
        .expect("ingest message");

    // Wait briefly until pump catches up through the final ingested message.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let snap = bridge.snapshot().await;
        if let ServerWireMsg::Snapshot { events, .. } = snap
            && events.len() >= 25
            && events.iter().any(|e| matches!(
                e,
                VizEvent::MessageStored { content, .. } if content == "hello before archive"
            ))
        {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("timed out waiting for live events to land in bridge");
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    let pre_count = match bridge.snapshot().await {
        ServerWireMsg::Snapshot { events, .. } => events.len(),
        _ => unreachable!(),
    };
    assert!(pre_count >= 25, "expected >=25 events before archive, got {pre_count}");

    // Archive all events up to now!
    let archived = bridge
        .archive_events(
            Some("Test Archive #1".to_string()),
            Some("Put old progress ticks aside".to_string()),
            0,
        )
        .await
        .expect("archive_events");
    assert_eq!(archived.archive.name, "Test Archive #1");
    assert!(
        archived.active_event_count < pre_count,
        "expected compacted baseline ({}) < pre_count ({pre_count})",
        archived.active_event_count
    );
    assert!(archived.archive_state.cutoff_seq > 0);
    assert_eq!(archived.kept_recent_count, 0);

    // Compacted snapshot still preserves the project, active work item, and user message!
    if let ServerWireMsg::Snapshot {
        events,
        baseline_event_count,
        archive_state,
        ..
    } = bridge.snapshot().await
    {
        assert_eq!(baseline_event_count, archived.baseline_event_count);
        assert!(archive_state.is_some());
        assert!(events.iter().any(|e| matches!(
            e,
            VizEvent::ProjectUpserted { project_id, .. } if project_id == "demo-app"
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            VizEvent::WorkActivated { work_id, .. } if work_id == &wi_id
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            VizEvent::MessageStored { content, .. } if content == "hello before archive"
        )));
    } else {
        panic!("expected snapshot");
    }

    // Load saved archive bundle back from disk -> full uncompacted history preserved!
    let loaded_rec = bridge
        .get_event_archive(archived.archive.id.clone())
        .await
        .expect("load archive");
    assert_eq!(loaded_rec.events.len(), pre_count);

    // Emit one brand-new post-archive live event, then simulate a full `anvil-viz-server` restart!
    bridge
        .ingest_message("hello AFTER archive".to_string(), None)
        .await
        .expect("post-archive message");
    tokio::time::sleep(Duration::from_millis(120)).await;
    drop(bridge);

    let bridge2 = LiveBridge::start_attached_with_data_dir(
        client.clone(),
        BurstConfigDto::default(),
        Some(viz_data.clone()),
    )
    .await
    .expect("restart bridge");

    if let ServerWireMsg::Snapshot {
        events,
        baseline_event_count,
        archive_state,
        ..
    } = bridge2.snapshot().await
    {
        assert_eq!(baseline_event_count, archived.baseline_event_count);
        assert_eq!(
            archive_state.as_ref().map(|s| s.cutoff_seq),
            Some(archived.archive_state.cutoff_seq)
        );
        assert!(
            events.len() < pre_count,
            "restarted bridge must hydrate compact baseline + post-archive tail (got {} vs {})",
            events.len(),
            pre_count
        );
        assert!(events.iter().any(|e| matches!(
            e,
            VizEvent::MessageStored { content, .. } if content == "hello AFTER archive"
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            VizEvent::ProjectUpserted { project_id, .. } if project_id == "demo-app"
        )));
    } else {
        panic!("expected snapshot on restarted bridge");
    }

    // Clear watermark -> full daemon history reloads cleanly while archive file stays on disk!
    assert!(
        bridge2
            .clear_event_archive_watermark()
            .await
            .expect("clear watermark")
    );
    if let ServerWireMsg::Snapshot {
        events,
        archive_state,
        ..
    } = bridge2.snapshot().await
    {
        assert!(archive_state.is_none());
        assert!(
            events.len() >= pre_count + 1,
            "clearing watermark must reload full daemon log (got {}, expected >= {})",
            events.len(),
            pre_count + 1
        );
    }
    let still_saved = bridge2.list_event_archives().await.expect("list archives");
    assert_eq!(still_saved.len(), 1);
    assert!(
        bridge2
            .delete_event_archive(archived.archive.id)
            .await
            .expect("delete archive")
    );
    assert!(
        bridge2
            .list_event_archives()
            .await
            .expect("empty after delete")
            .is_empty()
    );

    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn http_set_builder_harness_unified_clear_optional_harness_and_validation() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use anvil_projects::{HarnessKind, Project, ProjectId, TrackedThread, WorkerId, WorkspaceBinding};
    use anvil_workers::{
        CanonicalThreadEvent, DispatchMode, ExternalSessionSummary, HarnessCapabilities,
        RawHarnessEmit, ThreadSnapshot, WorkerHarnessAdapter, WorkspaceCheckResult,
        WorkspaceEvidence,
    };
    use async_trait::async_trait;
    use tokio::sync::broadcast;

    struct HttpCountingAdapter {
        harness: HarnessKind,
        shutdown_calls: Arc<AtomicUsize>,
        ev_tx: broadcast::Sender<CanonicalThreadEvent>,
        raw_tx: broadcast::Sender<RawHarnessEmit>,
    }
    impl HttpCountingAdapter {
        fn new(harness: HarnessKind, shutdown_calls: Arc<AtomicUsize>) -> Self {
            let (ev_tx, _) = broadcast::channel(8);
            let (raw_tx, _) = broadcast::channel(8);
            Self {
                harness,
                shutdown_calls,
                ev_tx,
                raw_tx,
            }
        }
    }
    #[async_trait]
    impl WorkerHarnessAdapter for HttpCountingAdapter {
        fn worker_id(&self) -> &WorkerId {
            static LOCAL: std::sync::OnceLock<WorkerId> = std::sync::OnceLock::new();
            LOCAL.get_or_init(WorkerId::local)
        }
        fn harness_kind(&self) -> HarnessKind {
            self.harness
        }
        fn capabilities(&self) -> HarnessCapabilities {
            HarnessCapabilities {
                harness_kind: self.harness,
                transport: "stub".into(),
                contract_injection: "stub".into(),
                native_follow_up_queue: false,
                supports_mid_turn_steer: true,
                native_plan_stream: false,
                side_thread_strategy: "stub".into(),
                default_model: self.harness.default_model().to_string(),
                persist_external_sessions: None,
            }
        }
        async fn verify_workspace(&self, _: &str) -> anvil_workers::Result<WorkspaceCheckResult> {
            Ok(WorkspaceCheckResult {
                exists: true,
                is_git_repo: true,
                default_branch: Some("master".into()),
                git_remote: None,
            })
        }
        async fn inspect_workspace_diff(
            &self,
            path: &str,
        ) -> anvil_workers::Result<WorkspaceEvidence> {
            Ok(WorkspaceEvidence {
                workspace_path: path.to_string(),
                exists: true,
                is_git_repo: true,
                branch: Some("master".into()),
                head_commit: Some("abc".into()),
                status_short: String::new(),
                diff_stat: String::new(),
                changed_files: Vec::new(),
                recent_commits: Vec::new(),
                worktrees: Vec::new(),
            })
        }
        async fn init_git_workspace(&self, path: &str) -> anvil_workers::Result<WorkspaceBinding> {
            Ok(WorkspaceBinding::local(path).with_git_verified(true))
        }
        async fn sync_stack_contract(&self, _: &ProjectId, _: &str) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn configure_launch_scope(
            &self,
            _: &ProjectId,
            _: anvil_workers::BuilderLaunchScope,
        ) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn consult_side_thread(
            &self,
            _: &WorkspaceBinding,
            _: &str,
            _: &str,
        ) -> anvil_workers::Result<String> {
            Ok("ok".into())
        }
        async fn ensure_managed_thread(
            &self,
            pid: &ProjectId,
            _: &WorkspaceBinding,
            model: &str,
        ) -> anvil_workers::Result<TrackedThread> {
            Ok(TrackedThread::new_managed(
                format!("{}-{pid}", self.harness),
                pid.clone(),
                WorkerId::local(),
                self.harness,
                "stub://sess",
                model,
            ))
        }
        async fn dispatch(
            &self,
            _: &ProjectId,
            _: DispatchMode,
            _: &str,
        ) -> anvil_workers::Result<String> {
            Ok("ok".into())
        }
        async fn discover_external_sessions(
            &self,
            _: &ProjectId,
            _: &WorkspaceBinding,
            _: usize,
        ) -> anvil_workers::Result<Vec<ExternalSessionSummary>> {
            Ok(Vec::new())
        }
        async fn abort(&self, _: &ProjectId) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn clear_queue(&self, _: &ProjectId) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn thread_snapshot(
            &self,
            _: &ProjectId,
        ) -> anvil_workers::Result<Option<ThreadSnapshot>> {
            Ok(None)
        }
        async fn take_delta_since_last_check(
            &self,
            _: &ProjectId,
        ) -> anvil_workers::Result<Option<(String, ThreadSnapshot)>> {
            Ok(None)
        }
        async fn shutdown_project(&self, _: &ProjectId) -> anvil_workers::Result<()> {
            self.shutdown_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent> {
            self.ev_tx.subscribe()
        }
        fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit> {
            self.raw_tx.subscribe()
        }
    }

    let dir = std::env::temp_dir().join(format!(
        "anvil-viz-http-temp-ov-{}",
        Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let sock = dir.join("daemon.sock");

    let cfg = DaemonConfig {
        data_dir: Some(dir.clone()),
        database_url: None,
        socket_path: Some(sock.clone()),
        http_bind: None,
        advertise_addr: None,
        node_id: Some("http-ov-node".into()),
        node_label: Some("http-ov-host".into()),
        mesh_provider: MeshProviderKind::Static,
        peers: Vec::new(),
        failover_policy: FailoverPolicy::Auto,
        checkpoint_interval_secs: 0,
        enable_live_llm: false,
        ..DaemonConfig::default()
    };
    let daemon = DaemonServer::start(cfg).await.expect("start daemon");

    let shutdown_calls = Arc::new(AtomicUsize::new(0));
    daemon
        .runtime
        .workers()
        .register(Arc::new(HttpCountingAdapter::new(
            HarnessKind::Agy,
            Arc::clone(&shutdown_calls),
        )))
        .await;
    daemon
        .runtime
        .workers()
        .register(Arc::new(HttpCountingAdapter::new(
            HarnessKind::Codex,
            Arc::clone(&shutdown_calls),
        )))
        .await;

    let pid = ProjectId::new("http-ov-app");
    let proj = Project::new("http-ov-app", "HTTP Override App")
        .with_preferred_harness(HarnessKind::Agy, "gemini-4-neon-xhigh");
    daemon.runtime.registry().register_project(proj).await.unwrap();

    let client = DaemonClient::unix(&sock);
    let bridge = LiveBridge::start_attached(client, BurstConfigDto::default())
        .await
        .expect("attach LiveBridge");

    let router = anvil_viz_server::routes::build_router(bridge);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind studio test port");
    let addr = listener.local_addr().unwrap();
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await;
    });

    let http = reqwest::Client::new();
    let url = format!("http://{addr}/api/projects/builder/harness");

    // 1. Policy-only update OMITTING `harness` must succeed and preserve baseline!
    let r_pol = http
        .post(&url)
        .json(&serde_json::json!({
            "project_id": "http-ov-app",
            "coding_min_tier": "frontier_xhigh",
            "non_coding_flexible": false
        }))
        .send()
        .await
        .expect("policy-only HTTP POST");
    assert_eq!(r_pol.status(), reqwest::StatusCode::OK);
    let pol_body: serde_json::Value = r_pol.json().await.unwrap();
    assert_eq!(pol_body["properties"]["preferred_harness"], "agy");
    assert_eq!(pol_body["properties"]["preferred_model"], "gemini-4-neon-xhigh");
    assert_eq!(pol_body["properties"]["coding_min_tier"], "frontier_xhigh");
    assert_eq!(pol_body["properties"]["non_coding_flexible"], false);
    assert_eq!(shutdown_calls.load(Ordering::SeqCst), 0);

    // 2. Sub-floor temporary override -> 400 Bad Request.
    let r_sub = http
        .post(&url)
        .json(&serde_json::json!({
            "project_id": "http-ov-app",
            "harness": "pi",
            "model": "google-ai-ultra/gemini-3.5-flash-lite",
            "temporary_ttl_mins": 60
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_sub.status(), reqwest::StatusCode::BAD_REQUEST);
    let sub_err = r_sub.text().await.unwrap();
    assert!(sub_err.contains("CODING TIER FLOOR VIOLATION"), "got: {sub_err}");

    // 3. Conflicting temporary_ttl_mins + clear_temporary_override=true -> 400 Bad Request.
    let r_conf = http
        .post(&url)
        .json(&serde_json::json!({
            "project_id": "http-ov-app",
            "harness": "codex",
            "model": "gpt-6.3-astra:xhigh",
            "temporary_ttl_mins": 60,
            "clear_temporary_override": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_conf.status(), reqwest::StatusCode::BAD_REQUEST);
    assert!(r_conf.text().await.unwrap().contains("conflicting"));

    // 4. Unknown revert_on_pool_reset -> 400 Bad Request.
    let r_pool = http
        .post(&url)
        .json(&serde_json::json!({
            "project_id": "http-ov-app",
            "harness": "codex",
            "model": "gpt-6.3-astra:xhigh",
            "temporary_ttl_mins": 60,
            "revert_on_pool_reset": "google-ai-ultr"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_pool.status(), reqwest::StatusCode::BAD_REQUEST);
    assert!(r_pool.text().await.unwrap().contains("unknown revert_on_pool_reset"));

    // 5. Valid temporary override installs cleanly over baseline.
    let r_inst = http
        .post(&url)
        .json(&serde_json::json!({
            "project_id": "http-ov-app",
            "harness": "codex",
            "model": "gpt-6.3-astra:xhigh",
            "temporary_ttl_mins": 60,
            "revert_on_pool_reset": "codex"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_inst.status(), reqwest::StatusCode::OK);
    let inst_body: serde_json::Value = r_inst.json().await.unwrap();
    assert_eq!(inst_body["properties"]["preferred_harness"], "agy");
    assert_eq!(inst_body["properties"]["preferred_model"], "gemini-4-neon-xhigh");
    assert_eq!(
        inst_body["properties"]["temporary_model_override"]["revert_on_pool_reset"],
        "openai-codex"
    );

    // 6. Clear override OMITTING `harness` -> 200 OK, drops ONLY override, keeps baseline & no shutdown!
    shutdown_calls.store(0, Ordering::SeqCst);
    let r_clr1 = http
        .post(&url)
        .json(&serde_json::json!({
            "project_id": "http-ov-app",
            "clear_temporary_override": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_clr1.status(), reqwest::StatusCode::OK);
    let clr1_body: serde_json::Value = r_clr1.json().await.unwrap();
    assert!(clr1_body["properties"]["temporary_model_override"].is_null());
    assert_eq!(clr1_body["properties"]["preferred_harness"], "agy");
    assert_eq!(clr1_body["properties"]["preferred_model"], "gemini-4-neon-xhigh");
    assert_eq!(
        shutdown_calls.load(Ordering::SeqCst),
        0,
        "HTTP clear_temporary_override (omitting harness) MUST NOT shut down running builders"
    );

    // 7. Re-install override, then clear WITH `harness: "agy"` echoed & `model` omitted -> MUST still
    // preserve `gemini-4-neon-xhigh` (never reset to default!) and MUST NOT shut down builders!
    let r_reinst = http
        .post(&url)
        .json(&serde_json::json!({
            "project_id": "http-ov-app",
            "harness": "codex",
            "model": "gpt-6.3-astra:xhigh",
            "temporary_ttl_mins": 30
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_reinst.status(), reqwest::StatusCode::OK);

    shutdown_calls.store(0, Ordering::SeqCst);
    let r_clr2 = http
        .post(&url)
        .json(&serde_json::json!({
            "project_id": "http-ov-app",
            "harness": "agy",
            "clear_temporary_override": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_clr2.status(), reqwest::StatusCode::OK);
    let clr2_body: serde_json::Value = r_clr2.json().await.unwrap();
    assert!(clr2_body["properties"]["temporary_model_override"].is_null());
    assert_eq!(clr2_body["properties"]["preferred_harness"], "agy");
    assert_eq!(
        clr2_body["properties"]["preferred_model"],
        "gemini-4-neon-xhigh",
        "HTTP clear_temporary_override with harness echoed MUST NOT reset preferred_model to default"
    );
    assert_eq!(
        shutdown_calls.load(Ordering::SeqCst),
        0,
        "HTTP clear_temporary_override MUST NOT shut down running builders"
    );

    let saved = daemon.runtime.registry().get_project(&pid).await.unwrap().unwrap();
    assert!(saved.properties.temporary_model_override.is_none());
    assert_eq!(saved.properties.preferred_harness, HarnessKind::Agy);
    assert_eq!(saved.properties.preferred_model, "gemini-4-neon-xhigh");

    server_task.abort();
    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn wi50_viz_server_h8_h10_m12_l5_boundaries_and_status_mapping() {
    use std::net::SocketAddr;

    // 1. Standalone viz-server checks: H10 standalone workspace_path jail, H10 Origin/Sec-Fetch-Site
    //    enforcement on GET /api/* and /ws, and M12 require_daemon -> 503 Service Unavailable.
    let dir = std::env::temp_dir().join(format!(
        "anvil-viz-wi50-{}",
        Uuid::new_v4().simple()
    ));
    let ws = dir.join("proj-ws");
    let outside = dir.join("outside");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(ws.join("ok.txt"), "inside\n").unwrap();
    std::fs::write(outside.join("secret.txt"), "TOP_SECRET\n").unwrap();

    let standalone_bridge = LiveBridge::start(None, BurstConfigDto::default())
        .await
        .expect("start standalone bridge");
    standalone_bridge
        .register_project(
            "standalone-demo".into(),
            "Standalone Demo".into(),
            "Standalone H10 test".into(),
            None,
        )
        .await
        .unwrap();
    standalone_bridge
        .bind_workspace("standalone-demo".into(), None, ws.display().to_string())
        .await
        .unwrap();

    let standalone_router = anvil_viz_server::routes::build_router(standalone_bridge);
    let standalone_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let standalone_addr = standalone_listener.local_addr().unwrap();
    let standalone_task = tokio::spawn(async move {
        let _ = axum::serve(
            standalone_listener,
            standalone_router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    let s_base = format!("http://{standalone_addr}");
    let http = reqwest::Client::new();

    // H10: Standalone `/api/projects/fs-tree` & `/api/projects/file-diff` reject unregistered `workspace_path`!
    let fs_tree_res = http
        .get(format!("{s_base}/api/projects/fs-tree"))
        .query(&[
            ("project_id", "standalone-demo"),
            ("workspace_path", outside.to_str().unwrap()),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(
        fs_tree_res.status(),
        reqwest::StatusCode::FORBIDDEN,
        "H10: standalone fs-tree must reject arbitrary workspace_path"
    );

    let file_diff_res = http
        .get(format!("{s_base}/api/projects/file-diff"))
        .query(&[
            ("project_id", "standalone-demo"),
            ("workspace_path", outside.to_str().unwrap()),
            ("path", "secret.txt"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(
        file_diff_res.status(),
        reqwest::StatusCode::FORBIDDEN,
        "H10: standalone file-diff must reject arbitrary workspace_path"
    );

    // H10: Forbidden Origin rejected on GET `/api/*` as well as mutating routes.
    let bad_origin_get = http
        .get(format!("{s_base}/api/state"))
        .header("origin", "https://evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_origin_get.status(), reqwest::StatusCode::FORBIDDEN);

    // M12: Standalone `require_daemon` endpoints return 503 Service Unavailable (not 400).
    let no_daemon_res = http
        .get(format!("{s_base}/api/projects/standalone-demo/product-spec"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        no_daemon_res.status(),
        reqwest::StatusCode::SERVICE_UNAVAILABLE,
        "M12: require_daemon must return 503"
    );

    // L5: Loopback `/api/health` includes full diagnostics (`runtime_mode`, `daemon_attached`).
    let loopback_health: serde_json::Value = http
        .get(format!("{s_base}/api/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(loopback_health["ok"], true);
    assert!(loopback_health.get("runtime_mode").is_some());

    standalone_task.abort();

    // 2. Attached viz-server checks: H8 entity_id mismatch -> 400, M12 WireErrorCode preservation -> 404.
    let daemon_dir = dir.join("daemon");
    std::fs::create_dir_all(&daemon_dir).unwrap();
    let sock = daemon_dir.join("daemon.sock");
    let daemon = DaemonServer::start(DaemonConfig {
        data_dir: Some(daemon_dir),
        socket_path: Some(sock.clone()),
        http_bind: None,
        advertise_addr: None,
        node_id: Some("viz-wi50-node".into()),
        node_label: Some("viz-wi50".into()),
        mesh_provider: MeshProviderKind::Static,
        failover_policy: FailoverPolicy::Auto,
        checkpoint_interval_secs: 0,
        enable_live_llm: false,
        ..DaemonConfig::default()
    })
    .await
    .unwrap();
    let client = DaemonClient::unix(&sock);
    let attached_bridge = LiveBridge::start_attached(client, BurstConfigDto::default())
        .await
        .unwrap();
    let attached_router = anvil_viz_server::routes::build_router(attached_bridge);
    let attached_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let attached_addr = attached_listener.local_addr().unwrap();
    let attached_task = tokio::spawn(async move {
        let _ = axum::serve(
            attached_listener,
            attached_router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    let a_base = format!("http://{attached_addr}");

    // H8: Mismatched URL `{id}` vs JSON `req.entity_id` returns 400 BAD_REQUEST.
    let mismatch_res = http
        .post(format!("{a_base}/api/agents/entities/project_manager:demo/tools"))
        .json(&serde_json::json!({
            "entity_id": "system_ops",
            "tool_name": "spoof_tool",
            "usage_context": "test",
            "backend": {
                "kind": "command",
                "command": "echo",
                "args": ["hi"]
            },
            "enabled": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        mismatch_res.status(),
        reqwest::StatusCode::BAD_REQUEST,
        "H8: entity_id path/body mismatch must return 400"
    );

    // M12: Product Spec / Work Item / Trace NotFound propagates as 404 (not 400).
    let missing_spec = http
        .get(format!("{a_base}/api/projects/does-not-exist-wi50/product-spec"))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_spec.status(), reqwest::StatusCode::NOT_FOUND);

    let missing_wi = http
        .get(format!("{a_base}/api/work-items/does-not-exist-wi50/wi-999"))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_wi.status(), reqwest::StatusCode::NOT_FOUND);

    let missing_trace = http
        .get(format!("{a_base}/api/traces/messages/missing-msg-wi50"))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_trace.status(), reqwest::StatusCode::NOT_FOUND);

    attached_task.abort();
    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn wi56_studio_bridge_global_pause_http_and_ws_sync() {
    let dir = std::env::temp_dir().join(format!(
        "anvil-viz-wi56-{}",
        Uuid::new_v4().simple()
    ));
    let daemon_dir = dir.join("daemon");
    std::fs::create_dir_all(&daemon_dir).unwrap();
    let sock = dir.join("daemon.sock");

    let daemon = DaemonServer::start(DaemonConfig {
        data_dir: Some(daemon_dir),
        socket_path: Some(sock.clone()),
        http_bind: None,
        advertise_addr: None,
        node_id: Some("viz-wi56-node".into()),
        node_label: Some("viz-wi56".into()),
        mesh_provider: MeshProviderKind::Static,
        failover_policy: FailoverPolicy::Auto,
        checkpoint_interval_secs: 0,
        enable_live_llm: false,
        ..DaemonConfig::default()
    })
    .await
    .unwrap();
    daemon
        .runtime
        .registry()
        .register_project(anvil_projects::Project::new("studio-a", "Studio A"))
        .await
        .unwrap();

    let client = DaemonClient::unix(&sock);
    let bridge = LiveBridge::start_attached(client, BurstConfigDto::default())
        .await
        .unwrap();
    let mut wire_rx = bridge.subscribe();

    let router = anvil_viz_server::routes::build_router(bridge.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await;
    });
    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    // 1. Initial GET /api/runtime/pause -> false.
    let j0: serde_json::Value = http
        .get(format!("{base}/api/runtime/pause"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(j0["global_paused"], false);

    // 2. POST /api/runtime/pause activates global pause and emits `GlobalPauseUpdated` on WS.
    let r1 = http
        .post(format!("{base}/api/runtime/pause"))
        .json(&serde_json::json!({ "reason": "studio button" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), reqwest::StatusCode::OK);
    let j1: serde_json::Value = r1.json().await.unwrap();
    assert_eq!(j1["changed"], true);
    assert_eq!(j1["state"]["global_paused"], true);

    let mut saw_paused_ws = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(anvil_viz_server::bridge::ServerWireMsg::GlobalPauseUpdated { state })) =
            tokio::time::timeout(Duration::from_millis(200), wire_rx.recv()).await
            && state.global_paused
        {
            saw_paused_ws = true;
            break;
        }
    }
    assert!(saw_paused_ws, "WS stream must emit GlobalPauseUpdated(true)");

    // Snapshot also reflects live global_pause state.
    match bridge.snapshot().await {
        anvil_viz_server::bridge::ServerWireMsg::Snapshot { global_pause, .. } => {
            assert!(global_pause.as_ref().is_some_and(|g| g.global_paused));
        }
        other => panic!("expected Snapshot, got {other:?}"),
    }

    // 3. POST /api/runtime/resume lifts global pause and emits `GlobalPauseUpdated(false)`.
    let r2 = http
        .post(format!("{base}/api/runtime/resume"))
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), reqwest::StatusCode::OK);
    let j2: serde_json::Value = r2.json().await.unwrap();
    assert_eq!(j2["changed"], true);
    assert_eq!(j2["state"]["global_paused"], false);

    let mut saw_resumed_ws = false;
    let deadline2 = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline2 {
        if let Ok(Ok(anvil_viz_server::bridge::ServerWireMsg::GlobalPauseUpdated { state })) =
            tokio::time::timeout(Duration::from_millis(200), wire_rx.recv()).await
            && !state.global_paused
        {
            saw_resumed_ws = true;
            break;
        }
    }
    assert!(saw_resumed_ws, "WS stream must emit GlobalPauseUpdated(false)");

    server_task.abort();
    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
