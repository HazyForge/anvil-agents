use std::time::Duration;

use anvil_protocol::{
    ClientRequest, ClientRequestFrame, ClientResponsePayload, ClientSurface, DaemonEvent,
    DaemonWireFrame, EventCursor, FailoverPolicy, MeshProviderKind, NodeId, NotificationHookTarget,
    PeerHeartbeatRequest, PeerVoteRequest, SubscriptionTopic, WireErrorCode,
};
use anvil_runtime::{
    AnvilRuntime, AnvilRuntimeConfig, parse_netbird_status_json, parse_tailscale_status_json,
};
use uuid::Uuid;

fn temp_dir(prefix: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("anvil-runtime-test-{prefix}-{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn test_config(data_dir: Option<std::path::PathBuf>, node_id: &str) -> AnvilRuntimeConfig {
    AnvilRuntimeConfig {
        data_dir,
        node_id: Some(node_id.to_string()),
        node_label: Some(format!("label-{node_id}")),
        advertise_addr: Some("http://127.0.0.1:4180".to_string()),
        mesh_provider: MeshProviderKind::Static,
        checkpoint_interval_secs: 0,
        enable_live_llm: false,
        ..AnvilRuntimeConfig::default()
    }
}

#[tokio::test]
async fn persistent_node_identity_idempotency_chat_timeline_and_restart() {
    let dir = temp_dir("persist");

    // 1. Start runtime #1 and send messages with idempotency keys + publish outbound blocker.
    let rt1 = AnvilRuntime::start(test_config(Some(dir.clone()), "node-alpha"))
        .await
        .expect("start runtime 1");
    assert_eq!(rt1.identity().node_id.as_str(), "node-alpha");

    let send1 = rt1
        .execute_request(
            ClientRequestFrame {
                request_id: "r1".into(),
                idempotency_key: Some("mobile-msg-001".into()),
                request: ClientRequest::SendMessage {
                    content: "check hazy-trade status".into(),
                    sender: None,
                    destination: Some("local_chat".into()),
                    source_surface: Some(ClientSurface::Mobile),
                    target_worker: None,
                    reply_context: None,
                },
            },
            true,
        )
        .await;
    let first_msg_id = match send1 {
        DaemonWireFrame::Response {
            ok: true,
            payload:
                Some(ClientResponsePayload::MessageAccepted {
                    message_id,
                    deduplicated,
                    ..
                }),
            ..
        } => {
            assert!(!deduplicated);
            message_id
        }
        other => panic!("unexpected send1: {other:?}"),
    };

    // Duplicate retry with identical idempotency key must NOT duplicate the message!
    let send1_dup = rt1
        .execute_request(
            ClientRequestFrame {
                request_id: "r2".into(),
                idempotency_key: Some("mobile-msg-001".into()),
                request: ClientRequest::SendMessage {
                    content: "check hazy-trade status".into(),
                    sender: None,
                    destination: Some("local_chat".into()),
                    source_surface: Some(ClientSurface::Mobile),
                    target_worker: None,
                    reply_context: None,
                },
            },
            true,
        )
        .await;
    match send1_dup {
        DaemonWireFrame::Response {
            request_id,
            ok: true,
            payload:
                Some(ClientResponsePayload::MessageAccepted {
                    message_id,
                    deduplicated,
                    ..
                }),
            ..
        } => {
            assert_eq!(request_id, "r2");
            assert_eq!(message_id, first_msg_id);
            assert!(deduplicated);
        }
        other => panic!("unexpected dup response: {other:?}"),
    }

    // Publish an outbound blocker requiring reply & flush outbound bus.
    let _ = rt1
        .execute_request(
            ClientRequestFrame {
                request_id: "r3".into(),
                idempotency_key: None,
                request: ClientRequest::PublishOutbound {
                    source: "project:hazy-trade".into(),
                    kind: "blocker".into(),
                    content: "Need Binance testnet key confirmation".into(),
                    title: Some("API Key Required".into()),
                    project_id: Some("hazy-trade".into()),
                    lane: Some("project".into()),
                    destination: Some("local_chat".into()),
                    requires_reply: true,
                    question: Some("Use staging or prod credentials?".into()),
                    choices: vec!["staging".into(), "prod".into()],
                },
            },
            true,
        )
        .await;
    let _ = rt1
        .execute_request(
            ClientRequestFrame {
                request_id: "r4".into(),
                idempotency_key: None,
                request: ClientRequest::FlushOutbound,
            },
            true,
        )
        .await;

    // Give background OutboundChatBus forwarder a moment to commit the durable event.
    tokio::time::sleep(Duration::from_millis(120)).await;
    rt1.shutdown().await;

    // 2. Restart fresh runtime #2 against the SAME data_dir (no explicit node_id override -> reloads persisted node.json!).
    let cfg2 = AnvilRuntimeConfig {
        data_dir: Some(dir.clone()),
        mesh_provider: MeshProviderKind::Static,
        checkpoint_interval_secs: 0,
        enable_live_llm: false,
        ..AnvilRuntimeConfig::default()
    };
    let rt2 = AnvilRuntime::start(cfg2).await.expect("start runtime 2");
    assert_eq!(rt2.identity().node_id.as_str(), "node-alpha");

    // Durable paginated chat timeline has both the user message and the outbound blocker!
    let timeline_resp = rt2
        .execute_request(
            ClientRequestFrame {
                request_id: "r5".into(),
                idempotency_key: None,
                request: ClientRequest::GetChatTimeline {
                    destination: Some("local_chat".into()),
                    before_seq: None,
                    after_seq: None,
                    limit: 50,
                },
            },
            true,
        )
        .await;
    match timeline_resp {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::ChatTimeline(page)),
            ..
        } => {
            assert_eq!(page.entries.len(), 2, "expected 1 user msg + 1 outbound reply");
            assert_eq!(page.entries[0].sender, "user");
            assert_eq!(page.entries[1].sender, "assistant");
            assert!(page.entries[1].requires_reply);
        }
        other => panic!("unexpected timeline: {other:?}"),
    }

    // Pending replies inbox has the unresolved blocker and can be resolved cleanly.
    let pending_resp = rt2
        .execute_request(
            ClientRequestFrame {
                request_id: "r6".into(),
                idempotency_key: None,
                request: ClientRequest::GetPendingReplies { destination: None },
            },
            true,
        )
        .await;
    let pending_id = match pending_resp {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::PendingReplies { items }),
            ..
        } => {
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].choices, vec!["staging", "prod"]);
            items[0].message_id.clone()
        }
        other => panic!("unexpected pending replies: {other:?}"),
    };

    let _ = rt2
        .execute_request(
            ClientRequestFrame {
                request_id: "r7".into(),
                idempotency_key: None,
                request: ClientRequest::ResolvePendingReply {
                    message_id: pending_id,
                },
            },
            true,
        )
        .await;
    assert!(rt2.store().list_pending_replies(None).unwrap().is_empty());

    // Topic filtering: Chat subscribers only receive Chat events, not Viz telemetry.
    let chat_events = rt2
        .store()
        .events_after(0, &SubscriptionTopic::chat_only(), Some("local_chat"), 100)
        .unwrap();
    assert!(chat_events.iter().all(|e| e.topic == SubscriptionTopic::Chat));
    assert!(chat_events.len() >= 2);

    rt2.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn pairing_codes_device_tokens_revocation_and_notification_hooks() {
    let dir = temp_dir("auth");
    let rt = AnvilRuntime::start(test_config(Some(dir.clone()), "node-auth"))
        .await
        .expect("start runtime");

    // Untrusted remote caller cannot create pairing codes.
    let denied = rt
        .execute_request(
            ClientRequestFrame {
                request_id: "p0".into(),
                idempotency_key: None,
                request: ClientRequest::CreatePairingCode {
                    label: "iPhone".into(),
                    surface: ClientSurface::Mobile,
                    ttl_secs: 300,
                    scopes: Vec::new(),
                },
            },
            false,
        )
        .await;
    assert!(matches!(
        denied,
        DaemonWireFrame::Response {
            ok: false,
            error: Some(ref e),
            ..
        } if e.code == WireErrorCode::Unauthorized
    ));

    // Trusted local operator mints a pairing code.
    let code = match rt
        .execute_request(
            ClientRequestFrame {
                request_id: "p1".into(),
                idempotency_key: None,
                request: ClientRequest::CreatePairingCode {
                    label: "iPhone".into(),
                    surface: ClientSurface::Mobile,
                    ttl_secs: 300,
                    scopes: Vec::new(),
                },
            },
            true,
        )
        .await
    {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::PairingCode(c)),
            ..
        } => c.code,
        other => panic!("unexpected pairing code: {other:?}"),
    };

    // Mobile client claims code once -> receives bearer token.
    let claimed = match rt
        .execute_request(
            ClientRequestFrame {
                request_id: "p2".into(),
                idempotency_key: None,
                request: ClientRequest::ClaimPairingCode {
                    code: code.clone(),
                    label: Some("My iPhone 17".into()),
                    surface: Some(ClientSurface::Mobile),
                },
            },
            false,
        )
        .await
    {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::ClaimedDevice(c)),
            ..
        } => c,
        other => panic!("unexpected claim: {other:?}"),
    };
    assert!(claimed.token.starts_with("anv_"));

    // Second claim of same single-use code MUST fail!
    let replay_claim = rt
        .execute_request(
            ClientRequestFrame {
                request_id: "p3".into(),
                idempotency_key: None,
                request: ClientRequest::ClaimPairingCode {
                    code,
                    label: None,
                    surface: None,
                },
            },
            false,
        )
        .await;
    assert!(matches!(
        replay_claim,
        DaemonWireFrame::Response { ok: false, .. }
    ));

    // Token verifies cleanly until revoked.
    assert!(rt.store().verify_device_token(&claimed.token).unwrap().is_some());
    let _ = rt
        .execute_request(
            ClientRequestFrame {
                request_id: "p4".into(),
                idempotency_key: None,
                request: ClientRequest::RevokeDevice {
                    device_id: claimed.device.device_id.clone(),
                },
            },
            true,
        )
        .await;
    assert!(rt.store().verify_device_token(&claimed.token).unwrap().is_none());

    // Notification command hook fires asynchronously on a blocker and writes JSON to a file!
    let notify_out = dir.join("hook-payload.json");
    let _ = rt
        .execute_request(
            ClientRequestFrame {
                request_id: "h1".into(),
                idempotency_key: None,
                request: ClientRequest::RegisterNotificationHook {
                    label: "test-capture".into(),
                    target: NotificationHookTarget::Command {
                        program: "sh".into(),
                        args: vec![
                            "-c".into(),
                            format!("cat > {}", notify_out.display()),
                        ],
                    },
                    kinds: vec!["blocker".into()],
                    requires_reply_only: true,
                },
            },
            true,
        )
        .await;

    let _ = rt
        .execute_request(
            ClientRequestFrame {
                request_id: "h2".into(),
                idempotency_key: None,
                request: ClientRequest::PublishOutbound {
                    source: "project:scout".into(),
                    kind: "blocker".into(),
                    content: "Waiting for approval".into(),
                    title: None,
                    project_id: Some("scout".into()),
                    lane: Some("project".into()),
                    destination: None,
                    requires_reply: true,
                    question: Some("Proceed with migration?".into()),
                    choices: vec![],
                },
            },
            true,
        )
        .await;
    let _ = rt
        .execute_request(
            ClientRequestFrame {
                request_id: "h3".into(),
                idempotency_key: None,
                request: ClientRequest::FlushOutbound,
            },
            true,
        )
        .await;

    for _ in 0..30 {
        if notify_out.is_file() && std::fs::metadata(&notify_out).map(|m| m.len()).unwrap_or(0) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let captured = std::fs::read_to_string(&notify_out).expect("hook output written");
    assert!(captured.contains("Waiting for approval") || captured.contains("scout"));

    rt.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}


#[tokio::test]
async fn snapshot_replication_leader_failover_and_host_offline_handling() {
    let dir_a = temp_dir("node-a");
    let dir_b = temp_dir("node-b");

    // Node A starts as single-node leader with proj-a (bound to node-a) and proj-b (bound to node-b) + KB doc.
    let rt_a = AnvilRuntime::start(test_config(Some(dir_a.clone()), "node-a"))
        .await
        .expect("start node a");

    let _ = rt_a
        .execute_request(
            ClientRequestFrame {
                request_id: "a1".into(),
                idempotency_key: None,
                request: ClientRequest::RegisterProject {
                    id: "proj-a".into(),
                    name: Some("Project A".into()),
                    summary: Some("Lives on node-a".into()),
                    aliases: vec![],
                },
            },
            true,
        )
        .await;
    let _ = rt_a
        .execute_request(
            ClientRequestFrame {
                request_id: "a2".into(),
                idempotency_key: None,
                request: ClientRequest::BindWorkspace {
                    project_id: "proj-a".into(),
                    path: "/repos/proj-a".into(),
                    worker_id: None, // resolves to persistent node-a!
                },
            },
            true,
        )
        .await;
    let _ = rt_a
        .execute_request(
            ClientRequestFrame {
                request_id: "a3".into(),
                idempotency_key: None,
                request: ClientRequest::RegisterProject {
                    id: "proj-b".into(),
                    name: Some("Project B".into()),
                    summary: Some("Lives on node-b".into()),
                    aliases: vec![],
                },
            },
            true,
        )
        .await;
    let _ = rt_a
        .execute_request(
            ClientRequestFrame {
                request_id: "a4".into(),
                idempotency_key: None,
                request: ClientRequest::BindWorkspace {
                    project_id: "proj-b".into(),
                    path: "/repos/proj-b".into(),
                    worker_id: Some("node-b".into()),
                },
            },
            true,
        )
        .await;
    let _ = rt_a
        .execute_request(
            ClientRequestFrame {
                request_id: "a5".into(),
                idempotency_key: None,
                request: ClientRequest::WriteKbDoc {
                    project_id: "proj-a".into(),
                    slug: "conventions".into(),
                    title: "Conventions".into(),
                    content: "Always use master branch.".into(),
                },
            },
            true,
        )
        .await;
    let _ = rt_a
        .execute_request(
            ClientRequestFrame {
                request_id: "a6".into(),
                idempotency_key: None,
                request: ClientRequest::EnqueueWork {
                    project_id: "proj-a".into(),
                    title: "Initial task".into(),
                    prompt: "Audit config".into(),
                    priority: 5,
                },
            },
            true,
        )
        .await;

    tokio::time::sleep(Duration::from_millis(80)).await;
    let snapshot = rt_a.export_snapshot().await.expect("export snapshot");

    // Node B starts as clustered peer (2-node Auto -> Availability policy), receives heartbeat + snapshot from Node A.
    let mut cfg_b = test_config(Some(dir_b.clone()), "node-b");
    cfg_b.static_peers = vec!["http://127.0.0.1:4181".to_string()];
    cfg_b.failover_policy = FailoverPolicy::Auto;
    let rt_b = AnvilRuntime::start(cfg_b).await.expect("start node b");

    let (hb_resp, _) = rt_b.leadership().handle_heartbeat(
        PeerHeartbeatRequest {
            term: 1,
            leader_id: NodeId::new("node-a"),
            leader_label: "label-node-a".into(),
            leader_addr: "http://127.0.0.1:4181".into(),
            head_cursor: EventCursor::new(1, snapshot.seq),
            known_peers: vec![],
            leader_harnesses: vec!["pi".into()],
            leader_platform: Default::default(),
            mesh_provider: Some(MeshProviderKind::NetBird),
            state_epoch: 0,
            lease_duration_ms: 8_000,
            quorum_size: 1,
            leader_build: None,
            staged_releases: Vec::new(),
            auto_update_enabled: None,
        },
        EventCursor::ZERO,
        Some(MeshProviderKind::NetBird),
    );
    assert!(hb_resp.accepted);
    assert!(!rt_b.leadership().is_leader());

    // Follower rejects direct mutations with NotLeader { leader_addr } so HTTP/UDS layer can forward them!
    let not_leader = rt_b
        .execute_request(
            ClientRequestFrame {
                request_id: "b0".into(),
                idempotency_key: None,
                request: ClientRequest::SendMessage {
                    content: "hello".into(),
                    sender: None,
                    destination: None,
                    source_surface: None,
                    target_worker: None,
                    reply_context: None,
                },
            },
            true,
        )
        .await;
    assert!(matches!(
        not_leader,
        DaemonWireFrame::Response {
            ok: false,
            error: Some(ref e),
            ..
        } if e.code == WireErrorCode::NotLeader && e.leader_addr.as_deref() == Some("http://127.0.0.1:4181")
    ));

    // Hydrate Node B from snapshot.
    rt_b.apply_snapshot(snapshot).await.expect("apply snapshot");

    // Simulate Node A going offline -> Node B runs availability failover election with 0 reachable peers!
    rt_b.leadership().mark_node_offline(&NodeId::new("node-a"));
    let vote_req = rt_b
        .leadership()
        .begin_election(rt_b.head_cursor())
        .unwrap();
    assert_eq!(vote_req.term, 2);
    let won = rt_b.leadership().complete_election(2, 1, 0, 2);
    assert_eq!(won, Some(2));
    assert!(rt_b.leadership().is_leader());
    rt_b.notify_leadership_changed().await;

    // Verify all replicated projects, work items, and KB docs survived on Node B!
    let overviews = rt_b.list_project_overviews().await.unwrap();
    let proj_a = overviews.iter().find(|p| p.project_id == "proj-a").unwrap();
    let proj_b = overviews.iter().find(|p| p.project_id == "proj-b").unwrap();
    assert!(proj_a.host_status.is_offline(), "proj-a on dead node-a must be host_offline");
    assert!(!proj_b.host_status.is_offline(), "proj-b on surviving node-b must stay online");
    assert_eq!(proj_a.queued_count, 1);

    let kb_doc = rt_b
        .registry()
        .kb()
        .read_doc(&anvil_projects::ProjectId::new("proj-a"), "conventions")
        .await
        .unwrap()
        .expect("replicated KB doc present");
    assert!(kb_doc.content.contains("master branch"));

    // Queuing NEW work on proj-a still succeeds on surviving Node B even though node-a is offline,
    // while triggering builder dispatch cleanly reports HostOffline!
    let enq = rt_b
        .execute_request(
            ClientRequestFrame {
                request_id: "b1".into(),
                idempotency_key: None,
                request: ClientRequest::EnqueueWork {
                    project_id: "proj-a".into(),
                    title: "Queue while host offline".into(),
                    prompt: "Run once node-a returns".into(),
                    priority: 1,
                },
            },
            true,
        )
        .await;
    assert!(matches!(enq, DaemonWireFrame::Response { ok: true, .. }));

    let trigger_offline = rt_b
        .execute_request(
            ClientRequestFrame {
                request_id: "b2".into(),
                idempotency_key: None,
                request: ClientRequest::TriggerFeeder {
                    project_id: "proj-a".into(),
                },
            },
            true,
        )
        .await;
    assert!(matches!(
        trigger_offline,
        DaemonWireFrame::Response {
            ok: false,
            error: Some(ref e),
            ..
        } if e.code == WireErrorCode::HostOffline
    ));

    // Verify stale candidate vote with older cursor is rejected by Node B.
    let stale_vote = rt_b.leadership().handle_vote_request(
        PeerVoteRequest {
            term: 1,
            candidate_id: NodeId::new("node-a"),
            candidate_label: "label-node-a".into(),
            candidate_addr: "http://127.0.0.1:4181".into(),
            last_cursor: EventCursor::new(1, 1),
            priority: 1,
        },
        rt_b.head_cursor(),
    );
    assert!(!stale_vote.vote_granted);
    assert_eq!(stale_vote.term, 2);

    rt_a.shutdown().await;
    rt_b.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
}

#[test]
fn netbird_and_tailscale_status_json_adapters_parse_cleanly() {
    let netbird_sample = r#"{
        "netbirdIp": "100.78.10.2/16",
        "fqdn": "workstation.netbird.cloud.",
        "management": { "connected": true, "url": "https://api.netbird.io:443" },
        "peers": {
            "details": [
                {
                    "fqdn": "mac-mini.netbird.cloud.",
                    "netbirdIp": "100.78.10.9/16",
                    "hostname": "mac-mini",
                    "status": "Connected",
                    "groups": ["anvil-peers", "dev"]
                },
                {
                    "fqdn": "other-box.netbird.cloud.",
                    "netbirdIp": "100.78.10.12/16",
                    "hostname": "other-box",
                    "status": "Disconnected",
                    "groups": ["media"]
                }
            ]
        }
    }"#;
    let (nb_self, nb_peers) = parse_netbird_status_json(netbird_sample, 4180, Some("anvil-peers"));
    assert_eq!(nb_self.provider, MeshProviderKind::NetBird);
    assert!(nb_self.online);
    assert_eq!(nb_self.ip.as_deref(), Some("100.78.10.2"));
    assert_eq!(nb_self.dns_name.as_deref(), Some("workstation.netbird.cloud"));
    assert_eq!(nb_peers.len(), 1);
    assert_eq!(nb_peers[0].label, "mac-mini");
    assert_eq!(nb_peers[0].endpoint_url, "http://100.78.10.9:4180");
    assert!(nb_peers[0].online);

    let tailscale_sample = r#"{
        "BackendState": "Running",
        "Self": {
            "TailscaleIPs": ["100.101.20.3", "fd7a:115c:a1e0::1"],
            "DNSName": "workstation.tail1234.ts.net."
        },
        "Peer": {
            "nodekey:abc": {
                "HostName": "gpu-box",
                "DNSName": "gpu-box.tail1234.ts.net.",
                "TailscaleIPs": ["100.101.20.8"],
                "Online": true,
                "Tags": ["tag:anvil"]
            }
        }
    }"#;
    let (ts_self, ts_peers) = parse_tailscale_status_json(tailscale_sample, 4180, Some("anvil"));
    assert_eq!(ts_self.provider, MeshProviderKind::Tailscale);
    assert!(ts_self.online);
    assert_eq!(ts_self.ip.as_deref(), Some("100.101.20.3"));
    assert_eq!(ts_peers.len(), 1);
    assert_eq!(ts_peers[0].label, "gpu-box");
    assert_eq!(ts_peers[0].endpoint_url, "http://100.101.20.8:4180");

    // Ensure DaemonEvent durability check separates ephemeral activity from durable chat.
    assert!(DaemonEvent::BurstFlushed {
        burst_id: "b1".into(),
        first_seq: 1,
        last_seq: 1,
        message_seqs: vec![1],
        flush_reason: "manual".into(),
        coalesced_preview: "hi".into(),
    }
    .is_durable());
}

#[tokio::test]
async fn global_scheduler_skips_unchanged_recurring_intervals_until_project_state_changes() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use anvil_categorizer::{
        AgentWakeRequest, CategorizerEvent, ProjectFloorTrigger, ProjectOrganizeRequest,
        ProjectOrganizerOutput, ProjectStackOrganizer,
    };
    use anvil_projects::{
        NewWorkItem, Project, ProjectId, ProjectRegistry, ProjectSignalPacket, ScheduleKind,
        ScheduleTarget, ScheduledTask,
    };
    use anvil_runtime::AnvilRuntimeOverrides;
    use tokio::sync::broadcast;

    struct CountingWakeOrganizer {
        wakes: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl ProjectStackOrganizer for CountingWakeOrganizer {
        fn model_name(&self) -> Option<&str> {
            Some("counting-mock")
        }

        async fn organize(
            &self,
            _req: ProjectOrganizeRequest,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<ProjectOrganizerOutput> {
            Ok(ProjectOrganizerOutput {
                summary: "ok".into(),
                model: Some("counting-mock".into()),
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                uncached_input_tokens: 0,
                context_report_json: None,
                tool_calls_executed: 0,
                mutated_stack: false,
                published_to_outbound: false,
                accepted_receipt_hint: None,
            })
        }

        async fn handle_trigger(
            &self,
            _trigger: ProjectFloorTrigger,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<Option<ProjectOrganizerOutput>> {
            Ok(None)
        }

        async fn wake_shared_agent(
            &self,
            _req: AgentWakeRequest,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<Option<ProjectSignalPacket>> {
            self.wakes.fetch_add(1, Ordering::SeqCst);
            Ok(None)
        }
    }

    let wakes = Arc::new(AtomicUsize::new(0));
    let rt = AnvilRuntime::start_with_overrides(
        test_config(None, "node-sched"),
        AnvilRuntimeOverrides {
            organizer: Some(Arc::new(CountingWakeOrganizer {
                wakes: Arc::clone(&wakes),
            })),
            ..AnvilRuntimeOverrides::default()
        },
    )
    .await
    .expect("start runtime");

    let pid = ProjectId::new("pulse-flags");
    rt.registry()
        .register_project(Project::new("pulse-flags", "Pulse Flags"))
        .await
        .unwrap();

    let mut rx = rt.subscribe();
    let mut task = ScheduledTask::new_interval(
        pid.clone(),
        "Impatient 15s Scout",
        "Check readiness.",
        15,
        ScheduleTarget::run_agent("grill-me-scout"),
    );
    assert!(
        task.skip_if_unchanged,
        "interval tasks must default skip_if_unchanged=true"
    );
    // Make tick #1 immediately due.
    task.schedule = ScheduleKind::Interval {
        interval_secs: 15,
        next_run_at: chrono::Utc::now() - chrono::Duration::seconds(1),
    };
    let task_id = task.id.clone();
    rt.registry().upsert_scheduled_task(task).await.unwrap();

    // Wait for tick #1 to fire cleanly.
    tokio::time::sleep(Duration::from_millis(1400)).await;
    assert_eq!(wakes.load(Ordering::SeqCst), 1, "first tick must fire once");
    let after_first = rt
        .registry()
        .get_scheduled_task(&task_id)
        .await
        .unwrap()
        .expect("task present");
    assert_eq!(after_first.fire_count, 1);
    assert!(
        after_first.last_state_fingerprint.is_some(),
        "first fire must record project state fingerprint"
    );

    // Force tick #2 due while NOTHING changed on pulse-flags -> MUST skip with 0 wakes!
    let mut due_again = after_first.clone();
    due_again.schedule = ScheduleKind::Interval {
        interval_secs: 15,
        next_run_at: chrono::Utc::now() - chrono::Duration::seconds(1),
    };
    rt.registry()
        .upsert_scheduled_task_with_action(due_again, "upserted")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1400)).await;
    assert_eq!(
        wakes.load(Ordering::SeqCst),
        1,
        "unchanged project state MUST NOT wake agent again"
    );
    let after_skip = rt
        .registry()
        .get_scheduled_task(&task_id)
        .await
        .unwrap()
        .expect("task present");
    assert_eq!(
        after_skip.fire_count, 1,
        "skipped_unchanged must NOT increment fire_count"
    );

    // Now genuinely mutate project state (enqueue wi-1) and make tick #3 due -> MUST fire!
    rt.registry()
        .enqueue(
            &pid,
            NewWorkItem::new("Build health route", "Add /health").with_priority(5),
        )
        .await
        .unwrap();
    let mut due_after_change = after_skip.clone();
    due_after_change.schedule = ScheduleKind::Interval {
        interval_secs: 15,
        next_run_at: chrono::Utc::now() - chrono::Duration::seconds(1),
    };
    rt.registry()
        .upsert_scheduled_task_with_action(due_after_change, "upserted")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1400)).await;
    assert_eq!(
        wakes.load(Ordering::SeqCst),
        2,
        "changing project state MUST wake agent on the next tick"
    );
    let after_change = rt
        .registry()
        .get_scheduled_task(&task_id)
        .await
        .unwrap()
        .expect("task present");
    assert_eq!(after_change.fire_count, 2);

    // Verify skipped_unchanged DaemonEvent was emitted cleanly for Studio UI observability!
    let mut saw_skipped_unchanged = false;
    while let Ok(env) = rx.try_recv() {
        if let DaemonEvent::ScheduledTaskChanged {
            task_id: tid,
            action,
            ..
        } = env.event
            && tid == task_id
            && action == "skipped_unchanged"
        {
            saw_skipped_unchanged = true;
        }
    }
    assert!(
        saw_skipped_unchanged,
        "expected DaemonEvent::ScheduledTaskChanged(action=skipped_unchanged)"
    );

    rt.shutdown().await;
}

#[tokio::test]
async fn builder_runtime_error_updates_tracked_thread_and_wakes_pm_once_for_duplicate_frames() {
    use std::sync::{Arc, Mutex};

    use anvil_categorizer::{
        AgentWakeRequest, CategorizerEvent, ProjectFloorTrigger, ProjectOrganizeRequest,
        ProjectOrganizerOutput, ProjectStackOrganizer,
    };
    use anvil_projects::{
        HarnessKind, Project, ProjectId, ProjectRegistry, ProjectSignalPacket, ThreadOwnership,
        ThreadStatus, TrackedThread, WorkerId, WorkspaceBinding,
    };
    use anvil_runtime::AnvilRuntimeOverrides;
    use anvil_workers::{
        CanonicalThreadEvent, DispatchMode, ExternalSessionSummary, HarnessCapabilities,
        RawHarnessEmit, ThreadSnapshot, WorkerHarnessAdapter, WorkspaceCheckResult,
        WorkspaceEvidence,
    };
    use tokio::sync::broadcast;

    struct RecordingTriggerOrganizer {
        triggers: Arc<Mutex<Vec<(String, String)>>>,
    }

    #[async_trait::async_trait]
    impl ProjectStackOrganizer for RecordingTriggerOrganizer {
        fn model_name(&self) -> Option<&str> {
            Some("recording-mock")
        }

        async fn organize(
            &self,
            _req: ProjectOrganizeRequest,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<ProjectOrganizerOutput> {
            Ok(ProjectOrganizerOutput {
                summary: "ok".into(),
                model: Some("recording-mock".into()),
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                uncached_input_tokens: 0,
                context_report_json: None,
                tool_calls_executed: 0,
                mutated_stack: false,
                published_to_outbound: false,
                accepted_receipt_hint: None,
            })
        }

        async fn handle_trigger(
            &self,
            trigger: ProjectFloorTrigger,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<Option<ProjectOrganizerOutput>> {
            if let ProjectFloorTrigger::ThreadCheckpoint {
                reason, delta_text, ..
            } = trigger
            {
                self.triggers.lock().unwrap().push((reason, delta_text));
            }
            Ok(None)
        }

        async fn wake_shared_agent(
            &self,
            _req: AgentWakeRequest,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<Option<ProjectSignalPacket>> {
            Ok(None)
        }
    }

    struct StubErrorWorker {
        ev_tx: broadcast::Sender<CanonicalThreadEvent>,
        raw_tx: broadcast::Sender<RawHarnessEmit>,
    }

    #[async_trait::async_trait]
    impl WorkerHarnessAdapter for StubErrorWorker {
        fn worker_id(&self) -> &WorkerId {
            static WID: std::sync::OnceLock<WorkerId> = std::sync::OnceLock::new();
            WID.get_or_init(|| WorkerId::new("archlinux"))
        }
        fn harness_kind(&self) -> HarnessKind {
            HarnessKind::Codex
        }
        fn capabilities(&self) -> HarnessCapabilities {
            HarnessCapabilities {
                harness_kind: HarnessKind::Codex,
                transport: "stub".into(),
                contract_injection: "stub".into(),
                native_follow_up_queue: false,
                supports_mid_turn_steer: false,
                native_plan_stream: false,
                side_thread_strategy: "stub".into(),
                default_model: "gpt-6.2-sol".into(),
                persist_external_sessions: None,
            }
        }
        async fn verify_workspace(&self, _path: &str) -> anvil_workers::Result<WorkspaceCheckResult> {
            Ok(WorkspaceCheckResult {
                exists: true,
                is_git_repo: true,
                default_branch: Some("master".into()),
                git_remote: None,
            })
        }
        async fn inspect_workspace_diff(&self, path: &str) -> anvil_workers::Result<WorkspaceEvidence> {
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
            Ok(WorkspaceBinding::on_worker(self.worker_id().clone(), path).with_git_verified(true))
        }
        async fn sync_stack_contract(
            &self,
            _project_id: &ProjectId,
            _contract_markdown: &str,
        ) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn configure_launch_scope(
            &self,
            _project_id: &ProjectId,
            _scope: anvil_workers::BuilderLaunchScope,
        ) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn consult_side_thread(
            &self,
            _binding: &WorkspaceBinding,
            _model: &str,
            _question: &str,
        ) -> anvil_workers::Result<String> {
            Ok("ok".into())
        }
        async fn discover_external_sessions(
            &self,
            _project_id: &ProjectId,
            _binding: &WorkspaceBinding,
            _max_sessions: usize,
        ) -> anvil_workers::Result<Vec<ExternalSessionSummary>> {
            Ok(Vec::new())
        }
        async fn ensure_managed_thread(
            &self,
            project_id: &ProjectId,
            binding: &WorkspaceBinding,
            model: &str,
        ) -> anvil_workers::Result<TrackedThread> {
            Ok(TrackedThread {
                thread_id: format!("codex-{project_id}"),
                project_id: project_id.clone(),
                worker_id: self.worker_id().clone(),
                harness_kind: HarnessKind::Codex,
                session_ref: binding.path.clone(),
                model: model.to_string(),
                requested_model: Some(model.to_string()),
                effective_permissions: None,
                ownership: ThreadOwnership::Managed,
                status: ThreadStatus::Busy,
                active_tool: None,
                active_turn_id: None,
                provider_backoff: None,
                paired_state: None,
                cursor: 0,
                rolling_summary: String::new(),
                active_work_ids: Vec::new(),
                updated_at: chrono::Utc::now(),
            })
        }
        async fn dispatch(
            &self,
            _project_id: &ProjectId,
            _mode: DispatchMode,
            _message: &str,
        ) -> anvil_workers::Result<String> {
            Ok("dispatched".into())
        }
        async fn abort(&self, _project_id: &ProjectId) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn clear_queue(&self, _project_id: &ProjectId) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn thread_snapshot(
            &self,
            _project_id: &ProjectId,
        ) -> anvil_workers::Result<Option<ThreadSnapshot>> {
            Ok(None)
        }
        async fn take_delta_since_last_check(
            &self,
            _project_id: &ProjectId,
        ) -> anvil_workers::Result<Option<(String, ThreadSnapshot)>> {
            Ok(None)
        }
        fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent> {
            self.ev_tx.subscribe()
        }
        fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit> {
            self.raw_tx.subscribe()
        }
        async fn shutdown_project(&self, _project_id: &ProjectId) -> anvil_workers::Result<()> {
            Ok(())
        }
    }

    let triggers = Arc::new(Mutex::new(Vec::new()));
    let rt = AnvilRuntime::start_with_overrides(
        test_config(None, "node-err-wake"),
        AnvilRuntimeOverrides {
            organizer: Some(Arc::new(RecordingTriggerOrganizer {
                triggers: Arc::clone(&triggers),
            })),
            ..AnvilRuntimeOverrides::default()
        },
    )
    .await
    .expect("start runtime");

    let pid = ProjectId::new("hazy-trade");
    rt.registry()
        .register_project(Project::new("hazy-trade", "HazyTrade"))
        .await
        .unwrap();
    let mut busy_thread = TrackedThread::new_managed(
        "codex-thr-99",
        pid.clone(),
        WorkerId::new("archlinux"),
        HarnessKind::Codex,
        "/tmp/hazy-trade",
        "gpt-6.2-sol",
    );
    busy_thread.status = ThreadStatus::Busy;
    rt.registry().upsert_thread(busy_thread).await.unwrap();

    let (ev_tx, _) = broadcast::channel(16);
    let (raw_tx, _) = broadcast::channel(16);
    rt.workers()
        .register(Arc::new(StubErrorWorker {
            ev_tx: ev_tx.clone(),
            raw_tx,
        }))
        .await;

    let err_msg = "Your access token could not be refreshed because your refresh token was already used. Please log out and sign in again.";
    // Simulate Codex's back-to-back "error" + "turn/completed"(failed) notifications.
    let _ = ev_tx.send(CanonicalThreadEvent::Error {
        project_id: pid.clone(),
        thread_id: "codex-thr-99".into(),
        message: err_msg.into(),
    });
    let _ = ev_tx.send(CanonicalThreadEvent::Error {
        project_id: pid.clone(),
        thread_id: "codex-thr-99".into(),
        message: err_msg.into(),
    });

    tokio::time::sleep(Duration::from_millis(250)).await;

    // 1. TrackedThread must transition from Busy -> Error with the verbatim error summary.
    let threads = rt.registry().list_threads(&pid).await.unwrap();
    let t = threads
        .iter()
        .find(|t| t.thread_id == "codex-thr-99")
        .expect("tracked thread present");
    assert_eq!(t.status, ThreadStatus::Error);
    assert!(t.rolling_summary.contains("refresh token was already used"));

    // 2. Project Manager must have been woken ONCE with `builder_error:codex` and full error details.
    let seen = triggers.lock().unwrap().clone();
    assert_eq!(
        seen.len(),
        1,
        "back-to-back duplicate builder errors must wake PM exactly once, got: {seen:?}"
    );
    assert_eq!(seen[0].0, "builder_error:codex");
    assert_eq!(seen[0].1.contains("refresh token was already used"), true);
    assert!(seen[0].1.contains("archlinux"));

    rt.shutdown().await;
}

#[tokio::test]
async fn profiles_and_snapshots_roundtrip_isolate_state_without_touching_repos() {
    use anvil_projects::ProjectId;
    use anvil_protocol::{DEFAULT_PROFILE_ID, ProfileSeedMode};
    use anvil_tools::{ComposableContext, ContextKind};

    let data_dir = temp_dir("profiles-snapshots-data");
    let external_repo = temp_dir("profiles-external-repo");
    let sentinel_file = external_repo.join("uncommitted.txt");
    std::fs::write(&sentinel_file, "keep me untouched").unwrap();

    let rt = AnvilRuntime::start(test_config(Some(data_dir.clone()), "node-profiles"))
        .await
        .expect("start runtime");

    // 1. Auto-bootstrapped default profile is `main` ("Main").
    let cat0 = rt.list_profiles().await.expect("list initial profiles");
    assert_eq!(cat0.active_profile_id, DEFAULT_PROFILE_ID);
    assert_eq!(cat0.profiles.len(), 1);
    assert!(cat0.profiles[0].is_default && cat0.profiles[0].is_active);

    // 2. Populate Main with rich Anvil runtime state (project bound to external repo, work item,
    //    KB doc, composable context, building model override, custom chat stack + message).
    let _ = rt
        .execute_request(
            ClientRequestFrame {
                request_id: "p1".into(),
                idempotency_key: None,
                request: ClientRequest::RegisterProject {
                    id: "main-app".into(),
                    name: Some("Main App".into()),
                    summary: Some("Primary production build app".into()),
                    aliases: vec!["main app".into()],
                },
            },
            true,
        )
        .await;
    let _ = rt
        .execute_request(
            ClientRequestFrame {
                request_id: "p2".into(),
                idempotency_key: None,
                request: ClientRequest::BindWorkspace {
                    project_id: "main-app".into(),
                    path: external_repo.to_string_lossy().to_string(),
                    worker_id: None,
                },
            },
            true,
        )
        .await;
    let _ = rt
        .execute_request(
            ClientRequestFrame {
                request_id: "p3".into(),
                idempotency_key: None,
                request: ClientRequest::EnqueueWork {
                    project_id: "main-app".into(),
                    title: "Ship billing v2".into(),
                    prompt: "Implement billing v2".into(),
                    priority: 10,
                },
            },
            true,
        )
        .await;
    let _ = rt
        .execute_request(
            ClientRequestFrame {
                request_id: "p4".into(),
                idempotency_key: None,
                request: ClientRequest::WriteKbDoc {
                    project_id: "main-app".into(),
                    slug: "notes".into(),
                    title: "Notes".into(),
                    content: "Main KB invariant".into(),
                },
            },
            true,
        )
        .await;
    let ctx = ComposableContext::new(
        "law-no-force",
        "No Force Push",
        ContextKind::Law,
        "Never force-push master.",
    );
    rt.registry()
        .store()
        .upsert_composable_context(&ctx)
        .await
        .expect("upsert context");
    let _ = rt.set_building_model("categorizer", Some("gpt-5.4-mini".into()));
    let _ = rt
        .history()
        .register_chat_stack("chat-arch", Some("Architecture Chat"))
        .await;
    let _ = rt
        .execute_request(
            ClientRequestFrame {
                request_id: "p5".into(),
                idempotency_key: None,
                request: ClientRequest::SendMessage {
                    content: "Keep Main App clean".into(),
                    sender: None,
                    destination: Some("chat-arch".into()),
                    source_surface: None,
                    target_worker: None,
                    reply_context: None,
                },
            },
            true,
        )
        .await;

    // 3. Capture immutable snapshot of Main.
    let main_rev_before = rt
        .registry()
        .get_project(&ProjectId::new("main-app"))
        .await
        .unwrap()
        .unwrap()
        .stack_revision;
    let snap_main = rt
        .capture_snapshot(
            Some("Main Before Debug".into()),
            Some("Clean main state before switching".into()),
            vec!["main".into(), "baseline".into()],
        )
        .await
        .expect("capture main snapshot");
    assert_eq!(snap_main.summary.project_count, 1);
    assert_eq!(snap_main.summary.work_item_count, 1);
    assert_eq!(snap_main.summary.context_count, 1);
    assert!(snap_main.summary.message_count >= 1);

    // 4. Create & switch immediately to a 3-project Seeded Fixtures profile.
    let (fix_prof, cat_fix) = rt
        .create_profile(
            "3-Project Fixtures".into(),
            Some("Fixture testing workspace".into()),
            vec!["fixtures".into()],
            ProfileSeedMode::SeededFixtures,
            None,
            None,
            true,
        )
        .await
        .expect("create seeded fixtures profile");
    assert_eq!(cat_fix.active_profile_id, fix_prof.id);
    let fix_projects = rt.registry().list_projects().await.unwrap();
    assert_eq!(fix_projects.len(), 3);
    assert!(fix_projects.iter().any(|p| p.id.as_str() == "hazy-trade"));
    assert!(fix_projects.iter().any(|p| p.id.as_str() == "hazy-chat"));
    assert!(fix_projects.iter().any(|p| p.id.as_str() == "scout"));
    assert!(!fix_projects.iter().any(|p| p.id.as_str() == "main-app"));
    assert!(rt.building_models_snapshot().is_empty());
    assert!(rt.registry().list_composable_contexts().await.unwrap().is_empty());

    // 5. Mutate fixtures profile, snapshot it, mutate further, then revisit snapshot TWICE!
    let _ = rt
        .execute_request(
            ClientRequestFrame {
                request_id: "f1".into(),
                idempotency_key: None,
                request: ClientRequest::EnqueueWork {
                    project_id: "hazy-trade".into(),
                    title: "Repro bug step 1".into(),
                    prompt: "Reproduce chart race".into(),
                    priority: 5,
                },
            },
            true,
        )
        .await;
    let snap_repro = rt
        .capture_snapshot(Some("Chart Race Repro".into()), None, vec!["debug".into()])
        .await
        .expect("capture repro snapshot");

    // Mutate past the repro point.
    let _ = rt
        .execute_request(
            ClientRequestFrame {
                request_id: "f2".into(),
                idempotency_key: None,
                request: ClientRequest::EnqueueWork {
                    project_id: "hazy-trade".into(),
                    title: "Extra noisy task".into(),
                    prompt: "Noise".into(),
                    priority: 1,
                },
            },
            true,
        )
        .await;
    assert_eq!(
        rt.registry()
            .store()
            .list_work_items(&ProjectId::new("hazy-trade"))
            .await
            .unwrap()
            .len(),
        2
    );

    // Revisit 1st time (with backup_current=true -> creates an auto-backup snapshot).
    let cat_revisited_1 = rt
        .restore_snapshot(&snap_repro.id, true)
        .await
        .expect("restore repro snapshot 1");
    assert_eq!(
        rt.registry()
            .store()
            .list_work_items(&ProjectId::new("hazy-trade"))
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(
        cat_revisited_1
            .snapshots
            .iter()
            .any(|s| s.tags.iter().any(|t| t == "auto-backup")),
        "backup_current=true must capture an auto-backup snapshot"
    );

    // Mutate again and revisit 2nd time to prove the snapshot is immutable and reusable.
    let _ = rt
        .execute_request(
            ClientRequestFrame {
                request_id: "f3".into(),
                idempotency_key: None,
                request: ClientRequest::RegisterProject {
                    id: "temp-throwaway".into(),
                    name: None,
                    summary: None,
                    aliases: vec![],
                },
            },
            true,
        )
        .await;
    let _ = rt
        .restore_snapshot(&snap_repro.id, false)
        .await
        .expect("restore repro snapshot 2");
    assert_eq!(rt.registry().list_projects().await.unwrap().len(), 3);

    // 6. Fork Main's snapshot into a new isolated profile and verify every piece of state came back!
    let (fork_prof, _) = rt
        .create_profile(
            "Debug Main Fork".into(),
            None,
            vec!["debug".into()],
            ProfileSeedMode::FromSnapshot,
            None,
            Some(snap_main.id.clone()),
            true,
        )
        .await
        .expect("fork main snapshot as new profile");
    assert_eq!(fork_prof.origin_snapshot_id.as_deref(), Some(snap_main.id.as_str()));
    assert!(rt.registry().get_project(&ProjectId::new("main-app")).await.unwrap().is_some());
    assert!(
        rt.registry()
            .kb()
            .read_doc(&ProjectId::new("main-app"), "notes")
            .await
            .unwrap()
            .unwrap()
            .content
            .contains("Main KB invariant")
    );
    assert_eq!(
        rt.building_models_snapshot().get("categorizer").map(String::as_str),
        Some("gpt-5.4-mini")
    );
    assert_eq!(rt.registry().list_composable_contexts().await.unwrap().len(), 1);
    let chats = rt.history().list_chat_stacks(50).await.unwrap();
    assert!(chats.iter().any(|c| c.destination == "chat-arch" && c.title == "Architecture Chat"));

    // 7. Delete protections: cannot delete `main` or active profile.
    assert!(rt.delete_profile(DEFAULT_PROFILE_ID).await.is_err());
    assert!(rt.delete_profile(&fork_prof.id).await.is_err());

    // 8. Switch back to Main and verify Main survived completely intact, and delete inactive fork.
    let cat_main = rt
        .switch_profile(DEFAULT_PROFILE_ID)
        .await
        .expect("switch back to main");
    assert_eq!(cat_main.active_profile_id, DEFAULT_PROFILE_ID);
    let restored_main_proj = rt
        .registry()
        .get_project(&ProjectId::new("main-app"))
        .await
        .unwrap()
        .expect("main-app restored intact");
    assert_eq!(
        restored_main_proj.stack_revision, main_rev_before,
        "switching back to Main must preserve exact stack_revision without drifting"
    );
    let _ = rt.delete_profile(&fork_prof.id).await.expect("delete inactive fork");

    // 9. External repo file must NEVER be touched by any profile switch or snapshot restore!
    assert_eq!(std::fs::read_to_string(&sentinel_file).unwrap(), "keep me untouched");

    rt.shutdown().await;

    // 10. Reboot runtime on same data_dir and verify catalog + active profile + snapshots persist!
    let rt2 = AnvilRuntime::start(test_config(Some(data_dir.clone()), "node-profiles"))
        .await
        .expect("restart runtime");
    let cat_after_restart = rt2.list_profiles().await.expect("list after restart");
    assert_eq!(cat_after_restart.active_profile_id, DEFAULT_PROFILE_ID);
    assert!(cat_after_restart.profiles.iter().any(|p| p.id == fix_prof.id));
    assert!(cat_after_restart.snapshots.iter().any(|s| s.id == snap_main.id));
    assert!(cat_after_restart.snapshots.iter().any(|s| s.id == snap_repro.id));
    rt2.shutdown().await;

    let _ = std::fs::remove_dir_all(&data_dir);
    let _ = std::fs::remove_dir_all(&external_repo);
}

#[tokio::test]
async fn global_wildcard_scheduled_task_fans_out_across_active_projects_respecting_exclusions_and_paused()
{
    use anvil_projects::{GLOBAL_SCHEDULE_SCOPE, Project, ProjectId, ScheduleTarget, ScheduledTask};

    use anvil_categorizer::{
        CategorizerEvent, ProjectFloorTrigger, ProjectOrganizeRequest, ProjectOrganizerOutput,
        ProjectStackOrganizer,
    };
    use anvil_projects::ProjectRegistry;
    use tokio::sync::{broadcast, mpsc};

    struct OfflineFloor(mpsc::UnboundedSender<String>);

    #[async_trait::async_trait]
    impl ProjectStackOrganizer for OfflineFloor {
        async fn organize(
            &self,
            _: ProjectOrganizeRequest,
            _: &ProjectRegistry,
            _: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<ProjectOrganizerOutput> {
            unreachable!("only internal signals expected")
        }

        async fn handle_trigger(
            &self,
            trigger: ProjectFloorTrigger,
            _: &ProjectRegistry,
            _: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<Option<ProjectOrganizerOutput>> {
            if let ProjectFloorTrigger::InternalSignal { project_id, signal } = trigger
                && signal.source_kind == anvil_projects::ProjectSignalSourceKind::Scheduler
            {
                self.0.send(project_id.to_string()).unwrap();
            }
            Ok(None)
        }
    }

    let (tx, mut delivered) = mpsc::unbounded_channel();
    let rt = AnvilRuntime::start_with_overrides(
        test_config(None, "node-global-sched"),
        anvil_runtime::AnvilRuntimeOverrides {
            organizer: Some(std::sync::Arc::new(OfflineFloor(tx))),
            local_subscription_quotas: Some(std::sync::Arc::from([])),
            ..Default::default()
        },
    )
    .await
    .expect("start runtime");

    let p_alpha = ProjectId::new("alpha-cleanup");
    let p_beta = ProjectId::new("beta-cleanup");
    let p_excluded = ProjectId::new("excluded-app");
    let p_paused = ProjectId::new("paused-app");
    for (id, name) in [
        (&p_alpha, "Alpha"),
        (&p_beta, "Beta"),
        (&p_excluded, "Excluded"),
        (&p_paused, "Paused"),
    ] {
        rt.registry()
            .register_project(Project::new(id.clone(), name))
            .await
            .unwrap();
    }
    rt.registry()
        .set_builder_paused(&p_paused, true)
        .await
        .unwrap();

    let mut task = ScheduledTask::new_interval(
        GLOBAL_SCHEDULE_SCOPE,
        "Fleet-wide old file cleanup",
        "Audit and clean up stale files when idle.",
        3600,
        ScheduleTarget::PingProject,
    )
    .with_excluded_projects(["excluded-app"]);
    task.skip_if_unchanged = false;

    let upsert = rt
        .execute_request(
            ClientRequestFrame {
                request_id: "req-upsert-global-sched".into(),
                idempotency_key: None,
                request: ClientRequest::UpsertScheduledTask {
                    task: serde_json::to_value(&task).unwrap(),
                },
            },
            true,
        )
        .await;
    let saved_id = match upsert {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::Json(val)),
            ..
        } => {
            assert_eq!(val["task"]["project_id"].as_str(), Some("*"));
            val["task"]["id"].as_str().unwrap().to_string()
        }
        other => panic!("expected ok UpsertScheduledTask response, got {other:?}"),
    };

    let fire = rt
        .execute_request(
            ClientRequestFrame {
                request_id: "req-fire-global-sched".into(),
                idempotency_key: None,
                request: ClientRequest::FireScheduledTask {
                    task_id: saved_id.clone(),
                },
            },
            true,
        )
        .await;
    match fire {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::Json(val)),
            ..
        } => {
            assert_eq!(val["fired"].as_bool(), Some(true));
            assert_eq!(val["project_id"].as_str(), Some("*"));
            let mut dispatched: Vec<String> = val["dispatched_projects"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect();
            dispatched.sort();
            assert_eq!(
                dispatched,
                vec!["alpha-cleanup".to_string(), "beta-cleanup".to_string()],
                "global (*) schedule must fan out to all active non-excluded projects"
            );
            assert_eq!(val["signal_ids"].as_array().unwrap().len(), 2);
            let mut received = tokio::time::timeout(Duration::from_secs(5), async {
                vec![
                    delivered.recv().await.unwrap(),
                    delivered.recv().await.unwrap(),
                ]
            })
            .await
            .expect("both scheduler signals reached the offline organizer");
            received.sort();
            assert_eq!(received, dispatched);
        }
        other => panic!("expected ok FireScheduledTask response, got {other:?}"),
    }

    rt.shutdown().await;
}

#[tokio::test]
async fn wi70_closed_schedule_queue_preserves_one_shot_for_recovery() {
    use anvil_projects::{Project, ScheduleTarget, ScheduledTask};
    let rt = AnvilRuntime::start(test_config(None, "offline-scheduler"))
        .await
        .unwrap();
    rt.registry()
        .register_project(Project::new("offline", "Offline"))
        .await
        .unwrap();
    let task =
        ScheduledTask::new_one_shot("offline", "ping", "test", 600, ScheduleTarget::PingProject);
    let saved = rt.registry().upsert_scheduled_task(task).await.unwrap();
    let err = rt
        .fire_scheduled_task_now(&saved.id, "unavailable")
        .await
        .unwrap_err();
    assert!(err.to_string().contains("queue closed"), "{err}");
    let pending = rt
        .registry()
        .get_scheduled_task(&saved.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pending.fire_count, 1);
    assert!(pending.in_flight_since.is_some() && !pending.enabled);
    rt.shutdown().await;
}

#[tokio::test]
async fn telemetry_watch_config_persists_and_wakes_system_ops_in_advisory_mode() {
    use std::sync::{Arc, Mutex};

    use anvil_categorizer::{
        AgentWakeRequest, CategorizerEvent, ProjectFloorTrigger, ProjectOrganizeRequest,
        ProjectOrganizerOutput, ProjectStackOrganizer, SystemOpsAgent, SystemOpsOutput,
        SystemOpsRequest,
    };
    use anvil_projects::{
        HarnessKind, Project, ProjectId, ProjectRegistry, ProjectSignalPacket,
        ProjectSignalSourceKind, ThreadStatus, TrackedThread, WorkerId,
    };
    use anvil_protocol::{TelemetryThresholdBreach, TelemetryWatchConfig};
    use anvil_runtime::AnvilRuntimeOverrides;
    use tokio::sync::broadcast;

    // 1. Persistence across daemon restart + clamping
    let dir = temp_dir("telemetry-watch");
    {
        let rt = AnvilRuntime::start(test_config(Some(dir.clone()), "node-watch-a"))
            .await
            .expect("start runtime 1");
        let saved = rt.update_telemetry_watch_config(TelemetryWatchConfig {
            enabled: true,
            resource_poll_secs: 5, // clamped up to 15
            quota_poll_secs: 420,
            quota_remaining_warn_percent: 20.0,
            disk_free_warn_percent: 10.0,
            mem_used_warn_percent: 85.0,
            cpu_used_warn_percent: 92.0,
            consecutive_samples_required: 3,
            hysteresis_buffer_percent: 6.0,
            cooldown_secs: 900,
            disk_cleanup_on_low_disk: false,
        });
        assert_eq!(saved.resource_poll_secs, 15);
        assert_eq!(saved.quota_remaining_warn_percent, 20.0);
        rt.shutdown().await;
    }

    struct RecordingOpsAgent {
        topics: Arc<Mutex<Vec<String>>>,
    }
    #[async_trait::async_trait]
    impl SystemOpsAgent for RecordingOpsAgent {
        fn model_name(&self) -> Option<&str> {
            Some("mock-ops")
        }
        async fn handle(
            &self,
            req: SystemOpsRequest,
            _events: Option<&broadcast::Sender<CategorizerEvent>>,
        ) -> anvil_categorizer::Result<SystemOpsOutput> {
            self.topics.lock().unwrap().push(req.topic);
            Ok(SystemOpsOutput {
                content: "Advisory: Claude weekly quota is at 11.0%; Codex has 100% headroom."
                    .into(),
                model: Some("mock-ops".into()),
                input_tokens: 10,
                output_tokens: 12,
                cached_input_tokens: 0,
                tool_calls_executed: 0,
            })
        }
    }

    struct RecordingSignalOrganizer {
        signals: Arc<Mutex<Vec<(String, String, ProjectSignalSourceKind)>>>,
    }
    #[async_trait::async_trait]
    impl ProjectStackOrganizer for RecordingSignalOrganizer {
        async fn organize(
            &self,
            _req: ProjectOrganizeRequest,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<ProjectOrganizerOutput> {
            Ok(ProjectOrganizerOutput {
                summary: "ok".into(),
                model: None,
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                uncached_input_tokens: 0,
                context_report_json: None,
                tool_calls_executed: 0,
                mutated_stack: false,
                published_to_outbound: false,
                accepted_receipt_hint: None,
            })
        }
        async fn handle_trigger(
            &self,
            trigger: ProjectFloorTrigger,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<Option<ProjectOrganizerOutput>> {
            if let ProjectFloorTrigger::InternalSignal { project_id, signal } = trigger {
                self.signals.lock().unwrap().push((
                    project_id.to_string(),
                    signal.trigger_reason,
                    signal.source_kind,
                ));
            }
            Ok(None)
        }
        async fn wake_shared_agent(
            &self,
            _req: AgentWakeRequest,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<Option<ProjectSignalPacket>> {
            Ok(None)
        }
    }

    let ops_topics = Arc::new(Mutex::new(Vec::new()));
    let pm_signals = Arc::new(Mutex::new(Vec::new()));
    let rt = AnvilRuntime::start_with_overrides(
        test_config(Some(dir.clone()), "node-watch-a"),
        AnvilRuntimeOverrides {
            system_ops: Some(Arc::new(RecordingOpsAgent {
                topics: Arc::clone(&ops_topics),
            })),
            organizer: Some(Arc::new(RecordingSignalOrganizer {
                signals: Arc::clone(&pm_signals),
            })),
            ..AnvilRuntimeOverrides::default()
        },
    )
    .await
    .expect("restart runtime 2");

    // Verify persisted config survived restart cleanly.
    let loaded = rt.telemetry_watch_config();
    assert_eq!(loaded.resource_poll_secs, 15);
    assert_eq!(loaded.quota_poll_secs, 420);
    assert_eq!(loaded.quota_remaining_warn_percent, 20.0);
    assert_eq!(loaded.consecutive_samples_required, 3);

    // Register 2 projects: one actively Busy on Claude, one Idle on Codex.
    let p_busy = ProjectId::new("busy-claude-app");
    let p_idle = ProjectId::new("idle-codex-app");
    let mut proj_busy = Project::new(p_busy.clone(), "Busy Claude App");
    proj_busy.properties.preferred_harness = HarnessKind::Claude;
    rt.registry().register_project(proj_busy).await.unwrap();
    rt.registry()
        .register_project(Project::new(p_idle.clone(), "Idle Codex App"))
        .await
        .unwrap();

    let mut busy_thr = TrackedThread::new_managed(
        "claude-thr-1",
        p_busy.clone(),
        WorkerId::new("node-watch-a"),
        HarnessKind::Claude,
        "/tmp/busy",
        "claude-opus-4-6",
    );
    busy_thr.status = ThreadStatus::Busy;
    rt.registry().upsert_thread(busy_thr).await.unwrap();

    let mut ev_rx = rt.subscribe();
    let breaches = vec![TelemetryThresholdBreach {
        alert_key: "quota_low:anthropic-claude:claude-seven_day".into(),
        kind: "quota_low".into(),
        subject: "anthropic-claude/claude-seven_day".into(),
        measured_percent: 11.0,
        threshold_percent: 20.0,
        detail: "Anthropic Claude `7-Day All Models` (claude) dropped to 11.0% remaining".into(),
    }];

    let text = rt
        .trigger_telemetry_threshold_ops(breaches, None, None, None)
        .await
        .expect("trigger advisory ops");
    assert!(text.contains("Advisory: Claude weekly quota"));
    assert_eq!(
        ops_topics.lock().unwrap().as_slice(),
        &["telemetry_threshold_alert".to_string()]
    );

    // Wait briefly for OutboundChatBus delivery & floor trigger dispatch.
    tokio::time::sleep(Duration::from_millis(250)).await;

    // Only the actively Busy project on Claude should get a lightweight advisory packet.
    let sigs = pm_signals.lock().unwrap().clone();
    assert_eq!(sigs.len(), 1);
    assert_eq!(sigs[0].0, "busy-claude-app");
    assert_eq!(sigs[0].1, "telemetry_advisory");
    assert_eq!(sigs[0].2, ProjectSignalSourceKind::SystemOps);

    // Verify ZERO silent downgrading or pausing occurred.
    let proj_after = rt.registry().get_project(&p_busy).await.unwrap().unwrap();
    assert_eq!(proj_after.properties.preferred_harness, HarnessKind::Claude);
    assert!(!proj_after.properties.builder_paused);

    // Verify an advisory OutboundDelivered event was emitted with requires_reply=false.
    let mut saw_outbound = false;
    while let Ok(env) = ev_rx.try_recv() {
        if let DaemonEvent::OutboundDelivered {
            content,
            requires_reply,
            ..
        } = env.event
            && content.contains("Advisory: Claude weekly quota")
        {
            assert!(!requires_reply, "advisory must not require a reply");
            saw_outbound = true;
        }
    }
    assert!(saw_outbound, "expected advisory OutboundDelivered event");

    rt.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}


#[tokio::test]
async fn daily_quota_usage_rollup_tracks_burn_deltas_resets_and_model_tokens() {
    use anvil_protocol::{QuotaWindowDto, SubscriptionQuotaDto, SubscriptionQuotasSnapshot};
    use anvil_runtime::DaemonStore;
    use std::collections::BTreeMap;

    let store = DaemonStore::open_in_memory().expect("in-memory daemon store");
    let mk_snap = |rem: f64| SubscriptionQuotasSnapshot {
        fetched_at: chrono::Utc::now().to_rfc3339(),
        cached: false,
        subscriptions: vec![SubscriptionQuotaDto {
            provider: "anthropic-claude".into(),
            display_name: "Anthropic Claude".into(),
            harnesses: vec!["claude".into()],
            plan: Some("max".into()),
            account: None,
            source_node: "ubuntu-wsl".into(),
            status: "ok".into(),
            windows: vec![QuotaWindowDto {
                id: "claude-seven_day".into(),
                label: "7-Day All Models".into(),
                window: "weekly".into(),
                remaining_percent: rem,
                used_percent: 100.0 - rem,
                metered: true,
                resets_at: Some((chrono::Utc::now() + chrono::Duration::hours(24)).to_rfc3339()),
                reset_after_secs: Some(86_400),
                limit_dollars: None,
                used_dollars: None,
                remaining_dollars: None,
                note: None,
            }],
            credits_balance: None,
            model_availability: BTreeMap::new(),
            pool_note: None,
            error: None,
            fetched_at: chrono::Utc::now().to_rfc3339(),
        }],
    };

    // Sample 1: 80% remaining -> baseline (0 delta)
    store.record_quota_snapshot(&mk_snap(80.0), 30).unwrap();
    // Sample 2: 72% remaining -> +8% burn
    store.record_quota_snapshot(&mk_snap(72.0), 30).unwrap();
    // Sample 3: 100% remaining -> reset jump (+28% upward -> resets_detected=1, burn stays 8%)
    store.record_quota_snapshot(&mk_snap(100.0), 30).unwrap();
    // Sample 4: 95% remaining -> +5% burn -> total 13% burned today
    let latest = mk_snap(95.0);
    store.record_quota_snapshot(&latest, 30).unwrap();

    // Also append a durable BuilderTokenUsage event so model_daily_usage populates automatically.
    store
        .append_event(
            1,
            &anvil_protocol::NodeId::new("node-test"),
            DaemonEvent::BuilderTokenUsage {
                project_id: "anvil-agents".into(),
                thread_id: "thr-1".into(),
                worker_id: "local".into(),
                harness: "claude".into(),
                model: "claude-opus-4-6".into(),
                input_tokens: 12_000,
                output_tokens: 3_500,
                cached_input_tokens: 4_000,
            },
        )
        .unwrap();

    let analytics = store
        .build_daily_usage_analytics(&latest, 20.0, 7)
        .expect("analytics");
    assert_eq!(analytics.provider_daily.len(), 1);
    let day = &analytics.provider_daily[0];
    assert_eq!(day.samples_count, 4);
    assert_eq!(day.resets_detected, 1);
    assert!((day.estimated_used_delta_percent - 13.0).abs() < 0.2);

    assert_eq!(analytics.pace_insights.len(), 1);
    let pace = &analytics.pace_insights[0];
    assert!(pace.above_reserve_floor);
    assert!((pace.today_burn_percent - 13.0).abs() < 0.2);
    // 95% left with 1 day to reset at 13%/day -> ~82% projected unused at reset!
    let proj = pace.projected_unspent_at_reset_percent.unwrap();
    assert!((proj - 82.0).abs() < 0.5, "unexpected projected unspent: {proj}");

    assert_eq!(analytics.model_daily.len(), 1);
    let m = &analytics.model_daily[0];
    assert_eq!(m.provider, "anthropic-claude");
    assert_eq!(m.harness, "claude");
    assert_eq!(m.model, "claude-opus-4-6");
    assert_eq!(m.runs_count, 1);
    assert_eq!(m.input_tokens, 12_000);
    assert_eq!(m.output_tokens, 3_500);

    // Multi-pool attribution: Antigravity Gemini vs Antigravity 3P Claude/GPT vs External Pi Ultra!
    assert_eq!(
        anvil_runtime::infer_provider_from_harness_or_model("agy", "gemini-4-neon-xhigh"),
        "google-ai-ultra"
    );
    assert_eq!(
        anvil_runtime::infer_provider_from_harness_or_model("agy", "claude-sonnet-5-5-low"),
        "antigravity-3p"
    );
    assert_eq!(
        anvil_runtime::infer_provider_from_harness_or_model("agy", "claude-opus-5-5-high"),
        "antigravity-3p"
    );
    assert_eq!(
        anvil_runtime::infer_provider_from_harness_or_model("pi", "google-ai-ultra/gemini-3.5-flash-lite"),
        "google-ai-ultra-external"
    );
    assert_eq!(
        anvil_runtime::infer_provider_from_harness_or_model("pi", "openai-codex/gpt-6-luna"),
        "openai-codex"
    );
    assert_eq!(
        anvil_runtime::infer_provider_from_harness_or_model("claude", "claude-haiku-5-5"),
        "anthropic-claude"
    );
    assert_eq!(
        anvil_runtime::infer_provider_from_harness_or_model("codex", "gpt-6.3-astra:xhigh"),
        "openai-codex"
    );
}

#[tokio::test]
async fn five_hour_windows_are_omitted_from_pace_insights_when_healthy_and_flagged_only_when_low() {
    use anvil_protocol::{QuotaWindowDto, SubscriptionQuotaDto, SubscriptionQuotasSnapshot};
    use anvil_runtime::DaemonStore;
    use std::collections::BTreeMap;

    let store = DaemonStore::open_in_memory().expect("in-memory daemon store");
    let mk_snap = |weekly_rem: f64, five_h_rem: f64| SubscriptionQuotasSnapshot {
        fetched_at: chrono::Utc::now().to_rfc3339(),
        cached: false,
        subscriptions: vec![SubscriptionQuotaDto {
            provider: "google-ai-ultra".into(),
            display_name: "Antigravity · Gemini Models".into(),
            harnesses: vec!["agy".into()],
            plan: Some("Google AI Ultra".into()),
            account: None,
            source_node: "ubuntu-wsl".into(),
            status: "ok".into(),
            windows: vec![
                QuotaWindowDto {
                    id: "gemini-weekly".into(),
                    label: "Gemini Models (Weekly)".into(),
                    window: "weekly".into(),
                    remaining_percent: weekly_rem,
                    used_percent: 100.0 - weekly_rem,
                    metered: true,
                    resets_at: Some((chrono::Utc::now() + chrono::Duration::days(2)).to_rfc3339()),
                    reset_after_secs: Some(172_800),
                    limit_dollars: None,
                    used_dollars: None,
                    remaining_dollars: None,
                    note: None,
                },
                QuotaWindowDto {
                    id: "gemini-5h".into(),
                    label: "Gemini Models (5h)".into(),
                    window: "5h".into(),
                    remaining_percent: five_h_rem,
                    used_percent: 100.0 - five_h_rem,
                    metered: true,
                    resets_at: Some((chrono::Utc::now() + chrono::Duration::hours(3)).to_rfc3339()),
                    reset_after_secs: Some(10_800),
                    limit_dollars: None,
                    used_dollars: None,
                    remaining_dollars: None,
                    note: None,
                },
            ],
            credits_balance: None,
            model_availability: BTreeMap::new(),
            pool_note: None,
            error: None,
            fetched_at: chrono::Utc::now().to_rfc3339(),
        }],
    };

    // 1. Healthy 5h (98%) + healthy weekly (92%):
    //    Only weekly appears in pace_insights with projected_unspent_at_reset_percent; healthy 5h is omitted!
    let snap_healthy = mk_snap(92.0, 98.0);
    store.record_quota_snapshot(&snap_healthy, 30).unwrap();
    let analytics_healthy = store
        .build_daily_usage_analytics(&snap_healthy, 20.0, 7)
        .expect("analytics healthy");
    assert_eq!(analytics_healthy.pace_insights.len(), 1);
    assert_eq!(analytics_healthy.pace_insights[0].window_id, "gemini-weekly");
    assert!(analytics_healthy.pace_insights[0].projected_unspent_at_reset_percent.is_some());
    assert!(analytics_healthy.pace_insights[0].above_reserve_floor);

    // 2. Low 5h (12% < 20% reserve floor) + healthy weekly (92%):
    //    Low 5h DOES appear as a guardrail with above_reserve_floor=false and projected_unspent=None!
    let snap_low_5h = mk_snap(92.0, 12.0);
    store.record_quota_snapshot(&snap_low_5h, 30).unwrap();
    let analytics_low = store
        .build_daily_usage_analytics(&snap_low_5h, 20.0, 7)
        .expect("analytics low 5h");
    assert_eq!(analytics_low.pace_insights.len(), 2);
    let low_5h = analytics_low
        .pace_insights
        .iter()
        .find(|p| p.window_id == "gemini-5h")
        .expect("low 5h guardrail must appear");
    assert!(!low_5h.above_reserve_floor);
    assert_eq!(
        low_5h.projected_unspent_at_reset_percent, None,
        "5h window must NEVER have projected_unspent_at_reset_percent"
    );
    assert!(
        !snap_low_5h.subscriptions[0].has_consumable_headroom(20.0),
        "provider with low 5h guard must not be counted as having consumable headroom"
    );
}

fn weekly_quota(
    provider: &str,
    harness: &str,
    window_id: &str,
    remaining: f64,
) -> anvil_protocol::SubscriptionQuotaDto {
    let now = chrono::Utc::now();
    anvil_protocol::SubscriptionQuotaDto {
        provider: provider.into(),
        display_name: provider.into(),
        harnesses: vec![harness.into()],
        plan: None,
        account: None,
        source_node: "test-node".into(),
        status: "ok".into(),
        windows: vec![anvil_protocol::QuotaWindowDto {
            id: window_id.into(),
            label: "Weekly".into(),
            window: "weekly".into(),
            remaining_percent: remaining,
            used_percent: 100.0 - remaining,
            metered: true,
            resets_at: Some((now + chrono::Duration::hours(18)).to_rfc3339()),
            reset_after_secs: Some(18 * 3600),
            limit_dollars: None,
            used_dollars: None,
            remaining_dollars: None,
            note: None,
        }],
        credits_balance: None,
        model_availability: Default::default(),
        pool_note: None,
        error: None,
        fetched_at: now.to_rfc3339(),
    }
}

fn claude_quota(remaining: f64) -> anvil_runtime::AnvilRuntimeOverrides {
    anvil_runtime::AnvilRuntimeOverrides {
        local_subscription_quotas: Some(std::sync::Arc::new([weekly_quota(
            "anthropic-claude",
            "claude",
            "claude-seven_day",
            remaining,
        )])),
        ..Default::default()
    }
}

fn create_preflight_goal(rt: &AnvilRuntime) -> anvil_protocol::GlobalGoalDto {
    use anvil_protocol::{GlobalGoalDto, GlobalGoalKind, GlobalGoalStatus, GoalAutonomyMode};

    rt.upsert_global_goal(GlobalGoalDto {
        id: String::new(),
        title: "Continuous Code & Docs Review".into(),
        description: "Review random untested modules and docs when cluster is idle".into(),
        kind: GlobalGoalKind::Evergreen,
        status: GlobalGoalStatus::Active,
        priority: 20,
        target_projects: vec!["*".into()],
        excluded_projects: Vec::new(),
        preferred_providers: vec!["anthropic-claude".into()],
        preferred_harnesses: vec!["claude".into()],
        autonomy: GoalAutonomyMode::PreFlightVeto,
        trigger: None,
        cooldown_secs: 600,
        last_dispatched_at: None,
        dispatch_count: 0,
        completed_count: 0,
        vetoed_count: 0,
        progress_notes: Vec::new(),
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
    })
    .expect("create goal")
}

#[tokio::test]
async fn preflight_rejects_exhausted_fixture_even_after_forced_quota_refresh() {
    let dir = temp_dir("goals-reserve");
    let rt = AnvilRuntime::start_with_overrides(
        test_config(Some(dir.clone()), "node-reserve"),
        claude_quota(0.0),
    )
    .await
    .unwrap();
    rt.registry()
        .register_project(anvil_projects::Project::new("anvil-agents", "Anvil Agents"))
        .await
        .unwrap();
    let goal = create_preflight_goal(&rt);
    let refreshed = rt.inspect_subscription_quotas(true).await;
    assert_eq!(refreshed.subscriptions.len(), 1);
    assert_eq!(refreshed.subscriptions[0].windows[0].remaining_percent, 0.0);
    let error = rt
        .stage_goal_dispatch(
            goal.id,
            "anvil-agents".into(),
            "Review docs".into(),
            "Audit README".into(),
            "anthropic-claude".into(),
            Some("claude-seven_day".into()),
            "claude".into(),
            None,
            "Check reserve".into(),
            Some(300),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("claude-seven_day") && error.contains("reserve floor"),
        "{error}"
    );
    rt.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn global_goals_preflight_veto_and_execute_now_pin_required_harness() {
    use anvil_categorizer::{
        AgentWakeRequest, CategorizerEvent, ProjectFloorTrigger, ProjectOrganizeRequest,
        ProjectOrganizerOutput, ProjectStackOrganizer,
    };
    use anvil_projects::{
        Project, ProjectId, ProjectRegistry, ProjectSignalPacket, ProjectSignalSourceKind,
    };
    use anvil_protocol::{ChatWidgetDto, GoalDispatchStatus};
    use anvil_runtime::AnvilRuntimeOverrides;
    use async_trait::async_trait;
    use std::sync::{Arc, Mutex as StdMutex};
    use tokio::sync::broadcast;

    struct GoalSignalCaptureOrganizer {
        signals: Arc<StdMutex<Vec<(String, ProjectSignalSourceKind, Option<String>)>>>,
    }

    #[async_trait]
    impl ProjectStackOrganizer for GoalSignalCaptureOrganizer {
        async fn organize(
            &self,
            _req: ProjectOrganizeRequest,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<ProjectOrganizerOutput> {
            Ok(ProjectOrganizerOutput {
                summary: "noop".into(),
                model: Some("fake-pm".into()),
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                uncached_input_tokens: 0,
                context_report_json: None,
                tool_calls_executed: 0,
                mutated_stack: false,
                published_to_outbound: false,
                accepted_receipt_hint: None,
            })
        }

        async fn handle_trigger(
            &self,
            trigger: ProjectFloorTrigger,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<Option<ProjectOrganizerOutput>> {
            if let ProjectFloorTrigger::InternalSignal { project_id, signal } = trigger {
                self.signals.lock().unwrap().push((
                    project_id.to_string(),
                    signal.source_kind,
                    signal.required_harness,
                ));
            }
            Ok(None)
        }

        async fn wake_shared_agent(
            &self,
            _req: AgentWakeRequest,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<Option<ProjectSignalPacket>> {
            Ok(None)
        }
    }

    let dir = temp_dir("goals_preflight");
    let signals = Arc::new(StdMutex::new(Vec::new()));
    let organizer = Arc::new(GoalSignalCaptureOrganizer {
        signals: Arc::clone(&signals),
    });

    let rt = AnvilRuntime::start_with_overrides(
        AnvilRuntimeConfig {
            data_dir: Some(dir.clone()),
            node_id: Some("node-goals-1".into()),
            node_label: Some("goals-host".into()),
            enable_live_llm: false,
            ..AnvilRuntimeConfig::default()
        },
        AnvilRuntimeOverrides {
            organizer: Some(organizer),
            ..claude_quota(72.0)
        },
    )
    .await
    .expect("start runtime");

    let pid = ProjectId::new("anvil-agents");
    rt.registry()
        .register_project(Project::new(pid.clone(), "Anvil Agents"))
        .await
        .unwrap();

    // 1. Create an Evergreen Global Goal with default PreFlightVeto (5-min veto countdown).
    let goal = create_preflight_goal(&rt);

    let mut ev_rx = rt.subscribe();

    // 2. Stage a pre-flight dispatch -> must enter PendingVeto and publish a ChatWidgetDto::GoalDispatchNotice!
    let staged1 = rt
        .stage_goal_dispatch(
            goal.id.clone(),
            "anvil-agents".into(),
            "Review telemetry.rs docs and edge cases".into(),
            "Audit telemetry.rs for edge cases and doc clarity".into(),
            "anthropic-claude".into(),
            Some("claude-seven_day".into()),
            "claude".into(),
            None,
            "Claude weekly has 72% remaining with 18h before reset".into(),
            Some(300),
        )
        .await
        .expect("stage dispatch 1");
    assert_eq!(staged1.status, GoalDispatchStatus::PendingVeto);
    assert_eq!(staged1.remaining_percent_at_plan, Some(72.0));
    assert!(staged1.execute_at.is_some());

    // Wait briefly for OutboundChatBus delivery and confirm interactive GoalDispatchNotice widget arrived.
    let _ = rt.outbound_bus().flush_now().await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    let mut saw_widget = false;
    while let Ok(env) = ev_rx.try_recv() {
        if let DaemonEvent::OutboundDelivered { widgets, .. } = env.event {
            for w in widgets {
                if let ChatWidgetDto::GoalDispatchNotice(n) = w
                    && n.dispatch_id == staged1.id
                    && n.required_harness == "claude"
                {
                    saw_widget = true;
                }
            }
        }
    }
    assert!(saw_widget, "expected GoalDispatchNotice widget on OutboundDelivered");

    // 3. User vetoes staged1 -> status becomes Vetoed, goal.vetoed_count increments, zero signals fired!
    let vetoed = rt
        .veto_goal_dispatch(&staged1.id, Some("Working on something else".into()))
        .await
        .expect("veto dispatch 1");
    assert_eq!(vetoed.status, GoalDispatchStatus::Vetoed);
    let goal_after_veto = rt.get_global_goal(&goal.id).unwrap().unwrap();
    assert_eq!(goal_after_veto.vetoed_count, 1);
    assert!(signals.lock().unwrap().is_empty());

    // 4. Stage a second dispatch and execute immediately -> Docking Pad receives GoalDirector signal pinned to `claude`!
    let staged2 = rt
        .stage_goal_dispatch(
            goal.id.clone(),
            "anvil-agents".into(),
            "Audit README and CLI help accuracy".into(),
            "Check README commands against anvil-agentd CLI".into(),
            "anthropic-claude".into(),
            Some("claude-seven_day".into()),
            "claude".into(),
            None,
            "Spend expiring Claude weekly quota cleanly".into(),
            Some(300),
        )
        .await
        .expect("stage dispatch 2");

    let executed = rt
        .execute_goal_dispatch_now(&staged2.id)
        .await
        .expect("execute dispatch 2");
    assert_eq!(executed.status, GoalDispatchStatus::Dispatched);

    tokio::time::sleep(Duration::from_millis(200)).await;
    let captured = signals.lock().unwrap().clone();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].0, "anvil-agents");
    assert_eq!(captured[0].1, ProjectSignalSourceKind::GoalDirector);
    assert_eq!(captured[0].2.as_deref(), Some("claude"));

    let goal_after_run = rt.get_global_goal(&goal.id).unwrap().unwrap();
    assert_eq!(goal_after_run.dispatch_count, 1);

    rt.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}


#[tokio::test]
async fn scheduled_pm_asking_question_re_routes_reply_deterministically_and_scheduled_human_trier_delivers_feedback_packet() {
    use anvil_categorizer::{
        BurstCategorizer, CategorizerEvent, CutBurst, HumanTrierAgent, HumanTrierOutput,
        HumanTrierRequest, ProjectFloorTrigger, ProjectOrganizeRequest, ProjectOrganizerOutput,
        ProjectStackOrganizer,
    };
    use anvil_messages::{BurstConfig, MessageBurst, StoredMessage};
    use anvil_projects::{
        GlobalProjectContext, Project, ProjectId, ProjectRegistry, ProjectSignalPacket,
        ProjectSignalSourceKind, ScheduleTarget, ScheduledTask,
    };
    use anvil_runtime::AnvilRuntimeOverrides;
    use async_trait::async_trait;
    use std::sync::{Arc, Mutex};
    use tokio::sync::broadcast;

    struct CountingCategorizer {
        calls: Arc<Mutex<usize>>,
    }
    #[async_trait]
    impl BurstCategorizer for CountingCategorizer {
        async fn categorize(
            &self,
            burst: &MessageBurst,
            _history_tail: &[StoredMessage],
            _global_context: &GlobalProjectContext,
        ) -> anvil_categorizer::Result<CutBurst> {
            *self.calls.lock().unwrap() += 1;
            Ok(CutBurst {
                burst_id: burst.id.clone(),
                model: "fallback-categorizer".into(),
                clauses: Vec::new(),
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
            })
        }
    }

    struct CaptureOrganizer {
        directives: Arc<Mutex<Vec<(String, String)>>>,
        signals: Arc<Mutex<Vec<(String, ProjectSignalSourceKind, String)>>>,
    }
    #[async_trait]
    impl ProjectStackOrganizer for CaptureOrganizer {
        async fn organize(
            &self,
            req: ProjectOrganizeRequest,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<ProjectOrganizerOutput> {
            self.directives
                .lock()
                .unwrap()
                .push((req.project_id.to_string(), req.directive));
            Ok(ProjectOrganizerOutput {
                summary: "PM received answer.".into(),
                mutated_stack: false,
                tool_calls_executed: 1,
                model: Some("stub-pm".into()),
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                uncached_input_tokens: 0,
                context_report_json: None,
                published_to_outbound: false,
                accepted_receipt_hint: None,
            })
        }

        async fn handle_trigger(
            &self,
            trigger: ProjectFloorTrigger,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<Option<ProjectOrganizerOutput>> {
            if let ProjectFloorTrigger::InternalSignal { project_id, signal } = trigger {
                self.signals.lock().unwrap().push((
                    project_id.to_string(),
                    signal.source_kind,
                    signal.summary.clone(),
                ));
            }
            Ok(None)
        }
    }

    struct StubTrierWithPacket {
        rt_holder: Arc<Mutex<Option<AnvilRuntime>>>,
    }
    #[async_trait]
    impl HumanTrierAgent for StubTrierWithPacket {
        fn model_name(&self) -> Option<&str> {
            Some("stub-human-trier")
        }
        async fn handle(
            &self,
            req: HumanTrierRequest,
            _events: Option<&broadcast::Sender<CategorizerEvent>>,
        ) -> anvil_categorizer::Result<HumanTrierOutput> {
            let pid_str = req.project_id.clone().unwrap_or_else(|| "hazy-chat".into());
            let pid = ProjectId::new(&pid_str);
            let maybe_rt = self.rt_holder.lock().unwrap().clone();
            if let Some(rt) = maybe_rt {
                let pkt = ProjectSignalPacket::new(
                    "trier-pkt-e2e",
                    pid.clone(),
                    ProjectSignalSourceKind::HumanTrier,
                    "trier-pkt-e2e",
                    "Human Trier (issues_found)",
                    "human_trier:issues_found",
                    format!(
                        "Tested `{}` at `{}` and found broken tooltip alignment.",
                        pid_str,
                        req.target_url.as_deref().unwrap_or("local")
                    ),
                );
                let _ = rt
                    .execute_request(
                        ClientRequestFrame {
                            request_id: "fire-sig".into(),
                            idempotency_key: None,
                            request: ClientRequest::FireProjectSignal {
                                project_id: pid_str.clone(),
                                source_kind: "human_trier".into(),
                                source_id: pkt.source_id,
                                summary: Some(pkt.summary),
                                profile_id: None,
                            },
                        },
                        true,
                    )
                    .await;
            }
            Ok(HumanTrierOutput {
                content: "Deployed feedback packet.".into(),
                verdict: "issues_found".into(),
                target_project_id: Some(pid_str),
                packet_deployed: true,
                packet_id: Some("trier-pkt-e2e".into()),
                observations: Vec::new(),
                steps_taken: Vec::new(),
                model: Some("stub-human-trier".into()),
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                tool_calls_executed: 2,
                incomplete_output: false,
                completed_work_ids: Vec::new(),
            })
        }
    }

    let dir = temp_dir("human-trier-and-pm-question-e2e");
    let cat_calls = Arc::new(Mutex::new(0usize));
    let directives = Arc::new(Mutex::new(Vec::new()));
    let signals = Arc::new(Mutex::new(Vec::new()));
    let rt_holder: Arc<Mutex<Option<AnvilRuntime>>> = Arc::new(Mutex::new(None));

    let rt = AnvilRuntime::start_with_overrides(
        AnvilRuntimeConfig {
            data_dir: Some(dir.clone()),
            enable_live_llm: false,
            burst_config: BurstConfig {
                quiet_window: Duration::from_millis(60),
                max_window: Duration::from_millis(120),
                max_messages: 4,
            },
            outbound_batch_config: anvil_categorizer::OutboundBatchConfig {
                quiet_window_ms: 40,
                max_window_ms: 100,
                max_items: 8,
                compose_timeout_ms: 500,
            },
            ..Default::default()
        },
        AnvilRuntimeOverrides {
            categorizer: Some(Arc::new(CountingCategorizer {
                calls: Arc::clone(&cat_calls),
            })),
            organizer: Some(Arc::new(CaptureOrganizer {
                directives: Arc::clone(&directives),
                signals: Arc::clone(&signals),
            })),
            human_trier: Some(Arc::new(StubTrierWithPacket {
                rt_holder: Arc::clone(&rt_holder),
            })),
            ..Default::default()
        },
    )
    .await
    .expect("start runtime");
    *rt_holder.lock().unwrap() = Some(rt.clone());

    let pid = ProjectId::new("hazy-chat");
    rt.registry()
        .register_project(Project::new(pid.clone(), "Hazy Chat").with_summary("Private chat app"))
        .await
        .unwrap();

    // 1. PM schedules an Asking Question on the Global Scheduler and fires it!
    let q_task = ScheduledTask::new_one_shot(
        pid.clone(),
        "Confirm mobile drawer",
        "Should we switch to a mobile drawer menu?",
        60,
        ScheduleTarget::AskProjectQuestion {
            question: "Should we switch to a mobile drawer menu?".into(),
            context_summary: Some("Human Trier spotted header wrapping at 390px".into()),
            choices: vec!["Yes, drawer".into(), "Keep tabs".into()],
        },
    );
    let saved_q = rt.registry().upsert_scheduled_task(q_task).await.unwrap();
    rt.fire_scheduled_task_now(&saved_q.id, "manual_test")
        .await
        .expect("fire scheduled asking question");

    tokio::time::sleep(Duration::from_millis(220)).await;
    let pending_before = rt.store().list_pending_replies(None).unwrap();
    assert_eq!(
        pending_before.len(),
        1,
        "scheduled AskProjectQuestion must create a PendingReplyItem for hazy-chat"
    );
    assert_eq!(pending_before[0].project_id.as_deref(), Some("hazy-chat"));

    // 2. User posts a plain answer in Chat -> Categorizer routes it DETERMINISTICALLY back to
    //    hazy-chat's PM with 0 LLM categorizer calls AND auto-resolves the PendingReply!
    let _ = rt
        .execute_request(
            ClientRequestFrame {
                request_id: "user-reply-1".into(),
                idempotency_key: None,
                request: ClientRequest::SendMessage {
                    content: "Yes, go with the drawer menu".into(),
                    sender: None,
                    destination: Some("local_chat".into()),
                    source_surface: None,
                    target_worker: None,
                    reply_context: None,
                },
            },
            true,
        )
        .await;

    tokio::time::sleep(Duration::from_millis(320)).await;
    assert_eq!(
        *cat_calls.lock().unwrap(),
        0,
        "deterministic PM asking-question re-route must NOT invoke fallback LLM categorizer"
    );
    let got_directives = directives.lock().unwrap().clone();
    assert_eq!(got_directives.len(), 1);
    assert_eq!(got_directives[0].0, "hazy-chat");
    assert!(got_directives[0].1.contains("Should we switch to a mobile drawer menu?"));
    assert!(got_directives[0].1.contains("Yes, go with the drawer menu"));
    assert!(
        rt.store().list_pending_replies(None).unwrap().is_empty(),
        "answering the PM question must auto-resolve the PendingReplyItem"
    );

    // 3. PM schedules a Human Trier QA run via unified RunAgent(human-trier) on Global Scheduler
    //    and fires it -> Trier runs and deploys a `HumanTrier` feedback packet back to hazy-chat's PM floor!
    let trier_task = ScheduledTask::new_one_shot(
        pid.clone(),
        "Run Human Trier QA",
        "Check tooltip layout on chat view",
        60,
        ScheduleTarget::RunAgent {
            profile_id: anvil_projects::BUILTIN_HUMAN_TRIER_PROFILE_ID.into(),
            target_url: Some("http://127.0.0.1:5173".into()),
            launch_hint: None,
            target_node: None,
        },
    );
    let saved_trier = rt.registry().upsert_scheduled_task(trier_task).await.unwrap();
    rt.fire_scheduled_task_now(&saved_trier.id, "manual_test")
        .await
        .expect("fire scheduled human trier");

    tokio::time::sleep(Duration::from_millis(250)).await;
    let got_signals = signals.lock().unwrap().clone();
    assert!(
        got_signals.iter().any(|(p, kind, summary)| {
            p == "hazy-chat"
                && *kind == ProjectSignalSourceKind::HumanTrier
                && summary.contains("broken tooltip alignment")
        }),
        "expected HumanTrier feedback packet delivered to hazy-chat PM floor: {got_signals:?}"
    );

    rt.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn structured_question_prompts_pm_auto_answer_builder_proxy_and_anvil_native_e2e() {
    use anvil_categorizer::{
        ProjectFloorTrigger, ProjectOrganizeRequest, ProjectOrganizerOutput, ProjectStackOrganizer,
    };
    use anvil_messages::BurstConfig;
    use anvil_project_manager::{ProjectBuilderQuestionAction, ProjectBuilderQuestionAnswer};
    use anvil_projects::{
        HarnessKind, LeaseState, Project, ProjectId, ProjectRegistry, ScheduleTarget,
        ScheduledTask, StackLease, TrackedThread, WorkerId, WorkspaceBinding,
    };
    use anvil_protocol::{
        ChatWidgetDto, QuestionAnswerDto, QuestionPromptStatus,
    };
    use anvil_runtime::AnvilRuntimeOverrides;
    use anvil_workers::{
        BuilderQuestionItem, BuilderQuestionOption, BuilderUserInputResolution,
        CanonicalThreadEvent, DispatchMode, ExternalSessionSummary, HarnessCapabilities,
        RawHarnessEmit, ThreadSnapshot, WorkerHarnessAdapter, WorkspaceCheckResult,
        WorkspaceEvidence,
    };
    use async_trait::async_trait;
    use std::sync::{Arc, Mutex};
    use tokio::sync::broadcast;

    struct MockQuestionAdapter {
        worker_id: WorkerId,
        ev_tx: broadcast::Sender<CanonicalThreadEvent>,
        raw_tx: broadcast::Sender<RawHarnessEmit>,
        replies: Arc<Mutex<Vec<(String, BuilderUserInputResolution)>>>,
    }

    impl MockQuestionAdapter {
        fn new() -> Self {
            let (ev_tx, _) = broadcast::channel(64);
            let (raw_tx, _) = broadcast::channel(64);
            Self {
                worker_id: WorkerId::local(),
                ev_tx,
                raw_tx,
                replies: Arc::new(Mutex::new(Vec::new())),
            }
        }
    }

    #[async_trait]
    impl WorkerHarnessAdapter for MockQuestionAdapter {
        fn worker_id(&self) -> &WorkerId {
            &self.worker_id
        }
        fn harness_kind(&self) -> HarnessKind {
            HarnessKind::Codex
        }
        fn capabilities(&self) -> HarnessCapabilities {
            HarnessCapabilities {
                harness_kind: HarnessKind::Codex,
                transport: "mock".into(),
                contract_injection: "mock".into(),
                native_follow_up_queue: false,
                supports_mid_turn_steer: true,
                native_plan_stream: false,
                side_thread_strategy: "mock".into(),
                default_model: "gpt-5.3-codex".into(),
                persist_external_sessions: None,
            }
        }
        fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent> {
            self.ev_tx.subscribe()
        }
        fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit> {
            self.raw_tx.subscribe()
        }
        async fn verify_workspace(&self, _path: &str) -> anvil_workers::Result<WorkspaceCheckResult> {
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
                head_commit: None,
                status_short: String::new(),
                diff_stat: String::new(),
                changed_files: Vec::new(),
                recent_commits: Vec::new(),
                worktrees: Vec::new(),
            })
        }
        async fn init_git_workspace(
            &self,
            path: &str,
        ) -> anvil_workers::Result<WorkspaceBinding> {
            Ok(WorkspaceBinding::local(path).with_git_verified(true))
        }
        async fn sync_stack_contract(
            &self,
            _project_id: &ProjectId,
            _contract_markdown: &str,
        ) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn configure_launch_scope(
            &self,
            _project_id: &ProjectId,
            _scope: anvil_workers::BuilderLaunchScope,
        ) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn consult_side_thread(
            &self,
            _binding: &WorkspaceBinding,
            _model: &str,
            _question: &str,
        ) -> anvil_workers::Result<String> {
            Ok(String::new())
        }
        async fn discover_external_sessions(
            &self,
            _project_id: &ProjectId,
            _binding: &WorkspaceBinding,
            _max_sessions: usize,
        ) -> anvil_workers::Result<Vec<ExternalSessionSummary>> {
            Ok(Vec::new())
        }
        async fn ensure_managed_thread(
            &self,
            project_id: &ProjectId,
            _binding: &WorkspaceBinding,
            model: &str,
        ) -> anvil_workers::Result<TrackedThread> {
            Ok(TrackedThread::new_managed(
                "thr-mock-1",
                project_id.clone(),
                self.worker_id.clone(),
                HarnessKind::Codex,
                "sess-mock-1",
                model,
            ))
        }
        async fn dispatch(
            &self,
            _project_id: &ProjectId,
            _mode: DispatchMode,
            _message: &str,
        ) -> anvil_workers::Result<String> {
            Ok("thr-mock-1".into())
        }
        async fn respond_to_user_input(
            &self,
            _project_id: &ProjectId,
            request_id: &str,
            resolution: BuilderUserInputResolution,
        ) -> anvil_workers::Result<()> {
            self.replies
                .lock()
                .unwrap()
                .push((request_id.to_string(), resolution));
            Ok(())
        }
        async fn abort(&self, _project_id: &ProjectId) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn clear_queue(&self, _project_id: &ProjectId) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn thread_snapshot(
            &self,
            _project_id: &ProjectId,
        ) -> anvil_workers::Result<Option<ThreadSnapshot>> {
            Ok(None)
        }
        async fn take_delta_since_last_check(
            &self,
            _project_id: &ProjectId,
        ) -> anvil_workers::Result<Option<(String, ThreadSnapshot)>> {
            Ok(None)
        }
        async fn shutdown_project(&self, _project_id: &ProjectId) -> anvil_workers::Result<()> {
            Ok(())
        }
    }

    struct TriageOrganizer {
        rt_holder: Arc<Mutex<Option<AnvilRuntime>>>,
        pm_directives: Arc<Mutex<Vec<(String, String)>>>,
        triaged_requests: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl ProjectStackOrganizer for TriageOrganizer {
        async fn organize(
            &self,
            req: ProjectOrganizeRequest,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<anvil_categorizer::CategorizerEvent>,
        ) -> anvil_categorizer::Result<ProjectOrganizerOutput> {
            self.pm_directives
                .lock()
                .unwrap()
                .push((req.project_id.to_string(), req.directive));
            Ok(ProjectOrganizerOutput {
                summary: "PM processed user answer.".into(),
                mutated_stack: false,
                tool_calls_executed: 1,
                model: Some("stub-pm".into()),
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                uncached_input_tokens: 0,
                context_report_json: None,
                published_to_outbound: false,
                accepted_receipt_hint: None,
            })
        }

        async fn handle_trigger(
            &self,
            trigger: ProjectFloorTrigger,
            registry: &ProjectRegistry,
            events: &broadcast::Sender<anvil_categorizer::CategorizerEvent>,
        ) -> anvil_categorizer::Result<Option<ProjectOrganizerOutput>> {
            match trigger {
                ProjectFloorTrigger::UserDirective(req) => {
                    return self.organize(*req, registry, events).await.map(Some);
                }
                ProjectFloorTrigger::BuilderQuestionRequested {
                    project_id,
                    request_id,
                    ..
                } => {
                    self.triaged_requests.lock().unwrap().push(request_id.clone());
                    let maybe_rt = self.rt_holder.lock().unwrap().clone();
                    if let Some(rt) = maybe_rt {
                        if request_id == "req-pm-auto" {
                            // PM has authoritative context -> answers builder directly!
                            let _ = rt
                                .project_builder_question_bridge()
                                .resolve_builder_question(
                                    &project_id,
                                    &request_id,
                                    ProjectBuilderQuestionAction::Answer {
                                        answers: vec![ProjectBuilderQuestionAnswer {
                                            question_id: "q_adapter".into(),
                                            answers: vec!["ZITADEL".into()],
                                        }],
                                        rationale: Some(
                                            "Default HazyForge production adapter".into(),
                                        ),
                                    },
                                )
                                .await;
                        }
                        // For "req-proxy-user", PM leaves it unresolved -> runtime fail-safe auto-proxies to user!
                    }
                }
                _ => {}
            }
            Ok(None)
        }
    }

    let dir = temp_dir("structured-questions-e2e");
    let rt_holder: Arc<Mutex<Option<AnvilRuntime>>> = Arc::new(Mutex::new(None));
    let pm_directives = Arc::new(Mutex::new(Vec::new()));
    let triaged_requests = Arc::new(Mutex::new(Vec::new()));

    let rt = AnvilRuntime::start_with_overrides(
        AnvilRuntimeConfig {
            data_dir: Some(dir.clone()),
            enable_live_llm: false,
            burst_config: BurstConfig {
                quiet_window: Duration::from_millis(50),
                max_window: Duration::from_millis(120),
                max_messages: 4,
            },
            outbound_batch_config: anvil_categorizer::OutboundBatchConfig {
                quiet_window_ms: 40,
                max_window_ms: 100,
                max_items: 8,
                compose_timeout_ms: 500,
            },
            ..Default::default()
        },
        AnvilRuntimeOverrides {
            organizer: Some(Arc::new(TriageOrganizer {
                rt_holder: Arc::clone(&rt_holder),
                pm_directives: Arc::clone(&pm_directives),
                triaged_requests: Arc::clone(&triaged_requests),
            })),
            ..Default::default()
        },
    )
    .await
    .expect("start runtime");
    *rt_holder.lock().unwrap() = Some(rt.clone());

    let adapter = Arc::new(MockQuestionAdapter::new());
    let adapter_replies = Arc::clone(&adapter.replies);
    let adapter_ev_tx = adapter.ev_tx.clone();
    rt.workers().register(adapter).await;

    let pid = ProjectId::new("hazy-auth");
    rt.registry()
        .register_project(Project::new(pid.clone(), "Hazy Auth"))
        .await
        .unwrap();
    rt.registry()
        .upsert_lease(StackLease::new(
            "lease-auth-1",
            pid.clone(),
            "thr-mock-1",
            WorkerId::local(),
            HarnessKind::Codex,
            1,
            vec![anvil_projects::WorkItemId::new("wi-auth-1")],
        ))
        .await
        .unwrap();

    // 1) Builder emits `req-pm-auto` -> PM auto-answers directly without interrupting user!
    let _ = adapter_ev_tx.send(CanonicalThreadEvent::UserInputRequested {
        project_id: pid.clone(),
        thread_id: "thr-mock-1".into(),
        worker_id: WorkerId::local(),
        harness_kind: HarnessKind::Codex,
        request_id: "req-pm-auto".into(),
        title: "Choose OIDC adapter".into(),
        questions: vec![BuilderQuestionItem {
            id: "q_adapter".into(),
            header: Some("Auth".into()),
            question: "Which OIDC adapter?".into(),
            options: vec![
                BuilderQuestionOption {
                    label: "ZITADEL".into(),
                    description: Some("Default production".into()),
                    recommended: true,
                },
                BuilderQuestionOption {
                    label: "Rauthy".into(),
                    description: Some("Local sim".into()),
                    recommended: false,
                },
            ],
            multi_select: false,
            allow_other: true,
            is_secret: false,
        }],
    });

    tokio::time::sleep(Duration::from_millis(250)).await;
    {
        let replies = adapter_replies.lock().unwrap();
        assert_eq!(replies.len(), 1, "PM should answer req-pm-auto directly");
        assert_eq!(replies[0].0, "req-pm-auto");
        match &replies[0].1 {
            BuilderUserInputResolution::Answered { answers } => {
                assert_eq!(answers[0].question_id, "q_adapter");
                assert_eq!(answers[0].answers, vec!["ZITADEL"]);
            }
            other => panic!("expected Answered, got {other:?}"),
        }
    }
    assert!(
        rt.store().list_pending_replies(None).unwrap().is_empty(),
        "PM-answered builder question must NOT interrupt user with a pending reply"
    );
    let stored_auto = rt.store().get_question_prompt("req-pm-auto").unwrap().unwrap();
    assert_eq!(stored_auto.status, QuestionPromptStatus::AnsweredByPm);
    assert_eq!(stored_auto.resolved_by.as_deref(), Some("project_manager"));

    // 2) Builder emits `req-proxy-user` -> PM leaves unresolved -> fail-safe proxies to user!
    let _ = adapter_ev_tx.send(CanonicalThreadEvent::UserInputRequested {
        project_id: pid.clone(),
        thread_id: "thr-mock-1".into(),
        worker_id: WorkerId::local(),
        harness_kind: HarnessKind::Codex,
        request_id: "req-proxy-user".into(),
        title: "Configure OAuth scopes & client secret".into(),
        questions: vec![
            BuilderQuestionItem {
                id: "q_scopes".into(),
                header: Some("Scopes".into()),
                question: "Which scopes should be requested?".into(),
                options: vec![
                    BuilderQuestionOption {
                        label: "openid".into(),
                        description: None,
                        recommended: true,
                    },
                    BuilderQuestionOption {
                        label: "offline_access".into(),
                        description: Some("Enable refresh tokens".into()),
                        recommended: false,
                    },
                ],
                multi_select: true,
                allow_other: true,
                is_secret: false,
            },
            BuilderQuestionItem {
                id: "q_secret".into(),
                header: Some("Secret".into()),
                question: "Paste the staging client secret".into(),
                options: Vec::new(),
                multi_select: false,
                allow_other: true,
                is_secret: true,
            },
        ],
    });

    tokio::time::sleep(Duration::from_millis(300)).await;
    let pending_after_proxy = rt.store().list_pending_replies(None).unwrap();
    assert_eq!(pending_after_proxy.len(), 1);
    let proxied_qp = pending_after_proxy[0]
        .question_prompt
        .as_ref()
        .expect("pending reply should carry hydrated question_prompt");
    assert_eq!(proxied_qp.prompt_id, "req-proxy-user");
    assert_eq!(proxied_qp.status, QuestionPromptStatus::Pending);

    let lease_waiting = rt.registry().get_active_lease(&pid).await.unwrap().unwrap();
    assert_eq!(lease_waiting.state, LeaseState::WaitingForUser);

    // User answers via ClientRequest::AnswerQuestion
    let ans_frame = rt
        .execute_request(
            ClientRequestFrame {
                request_id: "ans-builder-1".into(),
                idempotency_key: None,
                request: ClientRequest::AnswerQuestion {
                    prompt_id: "req-proxy-user".into(),
                    answers: vec![
                        QuestionAnswerDto {
                            question_id: "q_scopes".into(),
                            selected: vec!["openid".into(), "offline_access".into()],
                            other_text: None,
                        },
                        QuestionAnswerDto {
                            question_id: "q_secret".into(),
                            selected: Vec::new(),
                            other_text: Some("super-secret-token-999".into()),
                        },
                    ],
                    destination: Some("local_chat".into()),
                },
            },
            true,
        )
        .await;
    match ans_frame {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::QuestionPrompt(p)),
            ..
        } => {
            assert_eq!(p.status, QuestionPromptStatus::Answered);
            assert_eq!(p.answers.len(), 2);
        }
        other => panic!("expected QuestionPrompt response, got {other:?}"),
    }

    // Builder adapter received exact UNMASKED answers!
    {
        let replies = adapter_replies.lock().unwrap();
        assert_eq!(replies.len(), 2);
        assert_eq!(replies[1].0, "req-proxy-user");
        match &replies[1].1 {
            BuilderUserInputResolution::Answered { answers } => {
                assert_eq!(answers[0].answers, vec!["openid", "offline_access"]);
                assert_eq!(answers[1].answers, vec!["super-secret-token-999"]);
            }
            other => panic!("expected Answered, got {other:?}"),
        }
    }

    // Lease resumed to Active & timeline hydrated to Answered & secret masked in chat echo!
    let lease_resumed = rt.registry().get_active_lease(&pid).await.unwrap().unwrap();
    assert_eq!(lease_resumed.state, LeaseState::Active);
    assert!(rt.store().list_pending_replies(None).unwrap().is_empty());

    let timeline = rt
        .store()
        .chat_timeline("local_chat", None, None, 20)
        .unwrap();
    let user_echo = timeline
        .entries
        .iter()
        .find(|e| e.sender == "user" && e.content.contains("openid"))
        .expect("expected user answer echo in chat timeline");
    assert!(
        !user_echo.content.contains("super-secret-token-999"),
        "secret answer must NEVER leak into chat timeline prose: {}",
        user_echo.content
    );
    assert!(user_echo.content.contains("••••••"));

    let hydrated_widget = timeline
        .entries
        .iter()
        .flat_map(|e| e.widgets.iter())
        .find_map(|w| match w {
            ChatWidgetDto::QuestionPrompt(qp) if qp.prompt_id == "req-proxy-user" => Some(qp),
            _ => None,
        })
        .expect("timeline must carry hydrated QuestionPrompt widget");
    assert_eq!(hydrated_widget.status, QuestionPromptStatus::Answered);

    // 3) Anvil-native QuestionPrompt (via ScheduleTarget::AskProjectQuestion) -> AnswerQuestion routes to PM!
    let native_task = ScheduledTask::new_one_shot(
        pid.clone(),
        "Token expiry choice",
        "How long should access tokens live?",
        60,
        ScheduleTarget::AskProjectQuestion {
            question: "How long should access tokens live?".into(),
            context_summary: Some("Setting default TTL for Hazy Auth".into()),
            choices: vec!["15 minutes".into(), "1 hour".into()],
        },
    );
    let saved_native = rt.registry().upsert_scheduled_task(native_task).await.unwrap();
    rt.fire_scheduled_task_now(&saved_native.id, "manual_test")
        .await
        .expect("fire native question");

    tokio::time::sleep(Duration::from_millis(260)).await;
    let native_pending = rt.store().list_pending_replies(None).unwrap();
    assert_eq!(native_pending.len(), 1);
    let native_qp = native_pending[0]
        .question_prompt
        .as_ref()
        .expect("AskProjectQuestion must attach structured question_prompt widget");
    assert_eq!(native_qp.questions.len(), 1);
    let native_qid = native_qp.questions[0].id.clone();

    let _ = rt
        .execute_request(
            ClientRequestFrame {
                request_id: "ans-native-1".into(),
                idempotency_key: None,
                request: ClientRequest::AnswerQuestion {
                    prompt_id: native_qp.prompt_id.clone(),
                    answers: vec![QuestionAnswerDto {
                        question_id: native_qid,
                        selected: vec!["15 minutes".into()],
                        other_text: None,
                    }],
                    destination: Some("local_chat".into()),
                },
            },
            true,
        )
        .await;

    tokio::time::sleep(Duration::from_millis(320)).await;
    assert!(rt.store().list_pending_replies(None).unwrap().is_empty());
    let stored_native = rt
        .store()
        .get_question_prompt(&native_qp.prompt_id)
        .unwrap()
        .unwrap();
    assert_eq!(stored_native.status, QuestionPromptStatus::Answered);
    let dirs = pm_directives.lock().unwrap().clone();
    assert!(
        dirs.iter()
            .any(|(p, d)| p == "hazy-auth" && d.contains("15 minutes")),
        "expected native AnswerQuestion to route answer back to hazy-auth PM: {dirs:?}"
    );

    rt.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn follower_replicates_schedules_models_and_clean_profile_switches_and_reconciles_stalled_goal_dispatch() {
    use anvil_projects::{Project, ProjectId, ScheduleTarget, ScheduledTask};
    use anvil_protocol::{
        GlobalGoalDto, GlobalGoalKind, GlobalGoalStatus, GoalAutonomyMode, GoalDirectorConfigDto,
        GoalDispatchDto, GoalDispatchStatus, ProfileSeedMode,
    };

    let dir_leader = temp_dir("qa-leader");
    let dir_follower = temp_dir("qa-follower");

    let leader = AnvilRuntime::start(test_config(Some(dir_leader.clone()), "node-leader"))
        .await
        .expect("start leader");
    let mut follower_cfg = test_config(Some(dir_follower.clone()), "node-follower");
    follower_cfg.static_peers = vec!["http://127.0.0.1:4180".into()];
    let follower = AnvilRuntime::start(follower_cfg)
        .await
        .expect("start follower");

    leader
        .registry()
        .register_project(Project::new("demo", "Demo"))
        .await
        .unwrap();
    let mut rx = leader.subscribe();
    let task = ScheduledTask::new_interval(
        ProjectId::new("*"),
        "Fleet Hygiene",
        "Check scratch files",
        3600,
        ScheduleTarget::PingProject,
    );
    let task_id = task.id.clone();
    leader.registry().upsert_scheduled_task(task).await.unwrap();
    let mut ctx = anvil_tools::starter_context_templates()
        .into_iter()
        .next()
        .expect("starter context template");
    ctx.id = "qa-law".into();
    leader
        .registry()
        .upsert_composable_context(ctx)
        .await
        .unwrap();
    leader
        .set_building_model("general_q", Some("gpt-6.2-sol"))
        .unwrap();

    let mut cfg = GoalDirectorConfigDto::default();
    cfg.last_decision_summary = Some("Main-only decision".into());
    leader.update_goal_director_config(cfg);

    let goal = GlobalGoalDto {
        id: "goal-test-1".into(),
        title: "Idle Reviews".into(),
        description: "Review docs".into(),
        kind: GlobalGoalKind::Evergreen,
        status: GlobalGoalStatus::Active,
        priority: 20,
        target_projects: vec!["*".into()],
        excluded_projects: Vec::new(),
        preferred_providers: Vec::new(),
        preferred_harnesses: Vec::new(),
        autonomy: GoalAutonomyMode::PreFlightVeto,
        trigger: None,
        cooldown_secs: 1800,
        last_dispatched_at: None,
        dispatch_count: 1,
        completed_count: 0,
        vetoed_count: 0,
        progress_notes: Vec::new(),
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
    };
    leader.upsert_global_goal(goal).unwrap();

    let stalled = GoalDispatchDto {
        id: "gd-stalled-1".into(),
        goal_id: "goal-test-1".into(),
        goal_title: "Idle Reviews".into(),
        project_id: "demo".into(),
        title: "Stalled auth review".into(),
        prompt: "Review auth".into(),
        provider: "anthropic-claude".into(),
        window_id: Some("claude-seven_day".into()),
        required_harness: "claude".into(),
        required_model: None,
        remaining_percent_at_plan: Some(80.0),
        reset_after_secs_at_plan: Some(86400),
        rationale: "Unused weekly quota".into(),
        status: GoalDispatchStatus::Dispatched,
        created_at: chrono::Utc::now() - chrono::Duration::minutes(20),
        execute_at: None,
        dispatched_at: Some(chrono::Utc::now() - chrono::Duration::minutes(15)),
        resolved_at: None,
        resolution_note: None,
        work_item_id: None,
        signal_id: Some("sig-gd-test".into()),
        pacing_mode: None,
        urgency_score: None,
        entropy_posture: None,
        pm_outcome: None,
        dispatch_mode: anvil_protocol::QuotaDispatchMode::PmReviewBrief,
        target_agent_profile_id: None,
        origin: None,
        review_commit: None,
        drain_campaign_id: None,
    };
    leader.store().upsert_goal_dispatch(&stalled).unwrap();

    let reconciled = leader.reconcile_stale_or_blocked_goal_dispatches().await;
    assert_eq!(reconciled, 1);
    assert!(
        leader
            .store()
            .active_or_pending_goal_dispatches()
            .unwrap()
            .is_empty(),
        "stalled dispatch must release concurrency slot"
    );

    tokio::time::sleep(Duration::from_millis(80)).await;
    while let Ok(env) = rx.try_recv() {
        let _ = follower.apply_replicated_event(env).await;
    }
    let follower_tasks = follower.registry().list_scheduled_tasks(None).await.unwrap();
    assert!(
        follower_tasks.iter().any(|t| t.id == task_id),
        "expected ScheduledTaskChanged to replicate to follower"
    );
    let follower_ctxs = follower
        .registry()
        .list_composable_contexts()
        .await
        .unwrap();
    assert!(
        follower_ctxs.iter().any(|c| c.id == "qa-law"),
        "expected ComposableContextChanged to replicate to follower"
    );
    assert_eq!(
        follower
            .building_models_snapshot()
            .get("lane_q")
            .map(String::as_str),
        Some("gpt-6.2-sol"),
        "expected BuildingModelsUpdated to replicate to follower"
    );

    leader
        .create_profile(
            "Clean QA".into(),
            None,
            Vec::new(),
            ProfileSeedMode::Blank,
            None,
            None,
            true,
        )
        .await
        .unwrap();
    assert!(leader.registry().list_projects().await.unwrap().is_empty());
    assert!(leader.goal_director_config().last_decision_summary.is_none());

    let blank_snap = leader.export_snapshot().await.unwrap();
    follower.apply_snapshot(blank_snap).await.unwrap();
    assert!(follower.registry().list_projects().await.unwrap().is_empty());
    assert!(
        follower
            .registry()
            .list_scheduled_tasks(None)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        follower
            .registry()
            .list_composable_contexts()
            .await
            .unwrap()
            .is_empty()
    );
    assert!(follower.store().list_global_goals().unwrap().is_empty());
    assert!(follower.goal_director_config().last_decision_summary.is_none());

    leader.shutdown().await;
    follower.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_leader);
    let _ = std::fs::remove_dir_all(&dir_follower);
}

#[tokio::test]
async fn anv03_unbounded_snapshot_100005_messages_incremental_and_recoverable_restore() {
    use anvil_messages::{MessageId, Sender, StoredMessage};
    use anvil_protocol::{DaemonEventEnvelope, ProfileSeedMode};
    use std::collections::BTreeMap;

    let dir = temp_dir("anv03-unbounded");
    let rt = AnvilRuntime::start(test_config(Some(dir.clone()), "node-anv03"))
        .await
        .expect("start runtime");

    // Seed 100,005 persisted messages + 25,005 durable events directly (exact ANV-03 reproduction scale)
    // using bulk transaction helpers so the test runs in ~1s while exercising real SQLite & snapshot I/O.
    let now = chrono::Utc::now();
    let msg_count: usize = 100_005;
    let mut bulk_msgs = Vec::with_capacity(msg_count);
    for i in 1..=msg_count {
        let mut meta = BTreeMap::new();
        meta.insert("destination".to_string(), serde_json::json!("local_chat"));
        bulk_msgs.push(StoredMessage {
            seq: i as u64,
            id: MessageId::new(format!("msg-{i:06}")),
            sender: Sender::User,
            content: format!("m{i}"),
            created_at: now,
            metadata: meta,
        });
    }
    rt.history()
        .bulk_restore(bulk_msgs)
        .await
        .expect("bulk restore 100,005 messages");

    let event_count: usize = 25_005;
    let mut bulk_events = Vec::with_capacity(event_count);
    for i in 1..=event_count {
        bulk_events.push(DaemonEventEnvelope {
            cursor: EventCursor::new(1, i as u64),
            timestamp: now,
            origin_node: NodeId::new("node-anv03"),
            topic: SubscriptionTopic::Chat,
            destination: Some("local_chat".into()),
            event: DaemonEvent::UserMessageAccepted {
                message_id: format!("msg-{i:06}"),
                history_seq: i as u64,
                sender: "user".into(),
                destination: "local_chat".into(),
                content: format!("m{i}"),
                source_surface: Some(ClientSurface::Cli),
                idempotency_key: None,
                bypasses_burst_crate: false,
                reply_context: None,
            },
        });
    }
    rt.store()
        .insert_replicated_events_batch(&bulk_events)
        .expect("bulk insert 25,005 events");

    assert_eq!(rt.history().count().await.unwrap(), msg_count as u64);
    assert_eq!(rt.store().count_events().unwrap() as usize, event_count);

    // 1. Switch to a fresh blank profile -> triggers full unbounded snapshot of `main`, then switch back!
    rt.create_profile(
        "Profile B".into(),
        None,
        vec![],
        ProfileSeedMode::Blank,
        None,
        None,
        true,
    )
    .await
    .expect("create & switch to profile B");
    assert_eq!(rt.history().count().await.unwrap(), 0);
    assert!(
        rt.store().count_events().unwrap() < 10,
        "blank profile should only have fresh profile bootstrap events"
    );

    rt.switch_profile(anvil_protocol::DEFAULT_PROFILE_ID)
        .await
        .expect("switch back to main");
    assert_eq!(
        rt.history().count().await.unwrap(),
        msg_count as u64,
        "ANV-03: ALL 100,005 messages must survive profile switch with zero truncation"
    );
    assert!(
        rt.store().count_events().unwrap() as usize >= event_count,
        "ANV-03: ALL 25,005 historical events must survive profile switch with zero truncation (got {})",
        rt.store().count_events().unwrap()
    );

    // 2. Capture full base snapshot, append 2 new messages, then capture an INCREMENTAL snapshot!
    let base_snap = rt
        .capture_snapshot_with_options(
            Some("Base 100k".into()),
            None,
            vec!["base".into()],
            false,
            None,
        )
        .await
        .expect("capture base snapshot");
    assert!(!base_snap.incremental);

    let _ = rt
        .execute_request(
            ClientRequestFrame {
                request_id: "inc-1".into(),
                idempotency_key: Some("inc-k1".into()),
                request: ClientRequest::SendMessage {
                    content: "incremental message A".into(),
                    sender: None,
                    destination: Some("local_chat".into()),
                    source_surface: Some(ClientSurface::Cli),
                    target_worker: None,
                    reply_context: None,
                },
            },
            true,
        )
        .await;
    let _ = rt
        .execute_request(
            ClientRequestFrame {
                request_id: "inc-2".into(),
                idempotency_key: Some("inc-k2".into()),
                request: ClientRequest::SendMessage {
                    content: "incremental message B".into(),
                    sender: None,
                    destination: Some("local_chat".into()),
                    source_surface: Some(ClientSurface::Cli),
                    target_worker: None,
                    reply_context: None,
                },
            },
            true,
        )
        .await;

    let inc_snap = rt
        .capture_snapshot_with_options(
            Some("Delta +2".into()),
            None,
            vec!["delta".into()],
            true,
            Some(base_snap.id.clone()),
        )
        .await
        .expect("capture incremental snapshot");
    assert!(
        inc_snap.incremental,
        "ANV-03: incremental snapshot flag must be set"
    );
    assert_eq!(
        inc_snap.parent_snapshot_id.as_deref(),
        Some(base_snap.id.as_str()),
        "ANV-03: incremental snapshot must link parent snapshot"
    );
    assert!(
        inc_snap.size_bytes < base_snap.size_bytes / 10,
        "ANV-03: incremental delta ({} bytes) must be far smaller than full base ({} bytes)",
        inc_snap.size_bytes,
        base_snap.size_bytes
    );

    // Switch to Profile B (empty), then restore the incremental snapshot -> full 100,007 messages materialized!
    rt.switch_profile("profile-b")
        .await
        .expect("switch to profile-b");
    rt.restore_snapshot(&inc_snap.id, false)
        .await
        .expect("restore incremental snapshot");
    assert_eq!(
        rt.history().count().await.unwrap(),
        (msg_count + 2) as u64,
        "ANV-03: restoring incremental snapshot must materialize full 100,007 messages"
    );

    // 3. Corrupt snapshot file on disk -> restoration MUST fail checksum verification AND leave live state intact!
    let corrupt_snap = rt
        .capture_snapshot_with_options(Some("Corrupt Me".into()), None, vec![], false, None)
        .await
        .expect("capture snapshot to corrupt");
    let snap_gz_path = dir
        .join("snapshots")
        .join(format!("{}.json.gz", corrupt_snap.id));
    let snap_plain_path = dir.join("snapshots").join(format!("{}.json", corrupt_snap.id));
    if snap_gz_path.is_file() {
        use flate2::Compression;
        use flate2::read::GzDecoder;
        use flate2::write::GzEncoder;
        use std::io::Write;
        let file = std::fs::File::open(&snap_gz_path).expect("open gzip snapshot");
        let mut json_val: serde_json::Value =
            serde_json::from_reader(GzDecoder::new(file)).expect("parse gzip snapshot json");
        json_val["meta"]["checksum_sha256"] = serde_json::json!(
            "0000000000000000000000000000000000000000000000000000000000000000"
        );
        let out = std::fs::File::create(&snap_gz_path).expect("rewrite gzip snapshot");
        let mut enc = GzEncoder::new(out, Compression::fast());
        serde_json::to_writer(&mut enc, &json_val).unwrap();
        enc.flush().unwrap();
        enc.finish().unwrap();
    } else {
        let raw = std::fs::read_to_string(&snap_plain_path).expect("read snapshot json");
        let mut json_val: serde_json::Value =
            serde_json::from_str(&raw).expect("parse snapshot json");
        json_val["meta"]["checksum_sha256"] = serde_json::json!(
            "0000000000000000000000000000000000000000000000000000000000000000"
        );
        std::fs::write(&snap_plain_path, serde_json::to_string(&json_val).unwrap()).unwrap();
    }

    let restore_err = rt.restore_snapshot(&corrupt_snap.id, false).await;
    assert!(
        restore_err.is_err(),
        "ANV-03: corrupt snapshot restore must fail checksum verification"
    );
    assert_eq!(
        rt.history().count().await.unwrap(),
        (msg_count + 2) as u64,
        "ANV-03: failed restoration must leave existing live history untouched & recoverable"
    );

    rt.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn anv06_atomic_goal_cancellation_parent_delete_and_duplicate_dispatch_prevention() {
    use anvil_projects::Project;
    use anvil_protocol::{
        GlobalGoalDto, GlobalGoalKind, GlobalGoalStatus, GoalAutonomyMode, GoalDispatchDto,
        GoalDispatchStatus,
    };

    let dir = temp_dir("anv06-goal-cancel");
    let rt = AnvilRuntime::start(test_config(Some(dir.clone()), "node-anv06"))
        .await
        .expect("start runtime");
    rt.registry()
        .register_project(Project::new("demo-anv06", "Demo ANV06"))
        .await
        .unwrap();

    let make_goal = |id: &str| GlobalGoalDto {
        id: id.into(),
        title: format!("Goal {id}"),
        description: "Test goal".into(),
        kind: GlobalGoalKind::Evergreen,
        status: GlobalGoalStatus::Active,
        priority: 10,
        target_projects: vec!["demo-anv06".into()],
        excluded_projects: Vec::new(),
        preferred_providers: Vec::new(),
        preferred_harnesses: Vec::new(),
        autonomy: GoalAutonomyMode::PreFlightVeto,
        trigger: None,
        cooldown_secs: 600,
        last_dispatched_at: None,
        dispatch_count: 0,
        completed_count: 0,
        vetoed_count: 0,
        progress_notes: Vec::new(),
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
    };

    let make_dispatch = |id: &str, goal_id: &str| GoalDispatchDto {
        id: id.into(),
        goal_id: goal_id.into(),
        goal_title: format!("Goal {goal_id}"),
        project_id: "demo-anv06".into(),
        title: format!("Task {id}"),
        prompt: "Run audit".into(),
        provider: "openai-codex".into(),
        window_id: None,
        required_harness: "codex".into(),
        required_model: None,
        remaining_percent_at_plan: Some(90.0),
        reset_after_secs_at_plan: Some(3600),
        rationale: "test".into(),
        status: GoalDispatchStatus::PendingVeto,
        created_at: chrono::Utc::now(),
        execute_at: Some(chrono::Utc::now() - chrono::Duration::seconds(5)),
        dispatched_at: None,
        resolved_at: None,
        resolution_note: None,
        work_item_id: None,
        signal_id: None,
        pacing_mode: None,
        urgency_score: None,
        entropy_posture: None,
        pm_outcome: None,
        dispatch_mode: anvil_protocol::QuotaDispatchMode::PmReviewBrief,
        target_agent_profile_id: None,
        origin: None,
        review_commit: None,
        drain_campaign_id: None,
    };

    // 1. Vetoed goal dispatch CANNOT execute even if ExecuteGoalDispatchNow is called immediately.
    rt.upsert_global_goal(make_goal("goal-veto")).unwrap();
    rt.store()
        .upsert_goal_dispatch(&make_dispatch("gd-veto-1", "goal-veto"))
        .unwrap();
    let vetoed = rt
        .veto_goal_dispatch("gd-veto-1", Some("operator cancelled".into()))
        .await
        .expect("veto dispatch");
    assert_eq!(vetoed.status, GoalDispatchStatus::Vetoed);

    let exec_vetoed = rt.execute_goal_dispatch_now("gd-veto-1").await;
    assert!(
        exec_vetoed.is_err(),
        "ANV-06: vetoed goal dispatch must never execute, got {exec_vetoed:?}"
    );
    assert!(
        rt.registry()
            .project_stack(&anvil_projects::ProjectId::new("demo-anv06"))
            .await
            .unwrap()
            .queued
            .is_empty(),
        "vetoed dispatch must not enqueue work"
    );

    // 2. Deleting parent Global Goal atomically cancels pending dispatches so they cannot execute.
    rt.upsert_global_goal(make_goal("goal-del")).unwrap();
    rt.store()
        .upsert_goal_dispatch(&make_dispatch("gd-del-1", "goal-del"))
        .unwrap();
    assert!(rt.delete_global_goal("goal-del").unwrap());

    let after_del = rt
        .store()
        .get_goal_dispatch("gd-del-1")
        .unwrap()
        .expect("dispatch record retained as cancelled");
    assert_eq!(
        after_del.status,
        GoalDispatchStatus::Vetoed,
        "ANV-06: deleting parent goal must atomically cancel/veto pending dispatches"
    );
    assert!(
        rt.execute_goal_dispatch_now("gd-del-1").await.is_err(),
        "ANV-06: dispatch whose parent goal was deleted must refuse execution"
    );

    // 3. Concurrent atomic claim prevents duplicate dispatches (exactly 1 winner out of 8).
    rt.upsert_global_goal(make_goal("goal-race")).unwrap();
    rt.store()
        .upsert_goal_dispatch(&make_dispatch("gd-race-1", "goal-race"))
        .unwrap();
    let mut handles = Vec::new();
    for i in 0..8 {
        let store = rt.store().clone();
        handles.push(tokio::spawn(async move {
            store
                .claim_goal_dispatch_for_execution(
                    "gd-race-1",
                    chrono::Utc::now(),
                    &format!("sig-race-{i}"),
                )
                .unwrap()
        }));
    }
    let mut winners = 0usize;
    for h in handles {
        if matches!(
            h.await.unwrap(),
            anvil_runtime::event_log::GoalDispatchClaimOutcome::Claimed(_)
        ) {
            winners += 1;
        }
    }
    assert_eq!(
        winners, 1,
        "ANV-06: atomic claim must permit exactly 1 execution winner across concurrent attempts"
    );

    rt.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn anv07_quorum_lease_fences_partitioned_leader_and_requires_explicit_reconciliation() {
    use anvil_protocol::{ClusterHealthState, ReconciliationStrategy, ReconciliationSummaryDto};

    let dir = temp_dir("anv07-quorum");
    let mut cfg = test_config(Some(dir.clone()), "node-a");
    cfg.failover_policy = FailoverPolicy::Quorum;
    cfg.static_peers = vec![
        "http://127.0.0.1:19901".into(),
        "http://127.0.0.1:19902".into(),
    ];
    let rt = AnvilRuntime::start(cfg).await.expect("start 3-node quorum runtime");

    // Promote node-a to Leader with valid 3-node quorum (3/3 votes -> writable!).
    let vote_req = rt.leadership().begin_election(EventCursor::ZERO).unwrap();
    let elected = rt.leadership().complete_election_with_lease(
        vote_req.term,
        3,
        2,
        vote_req.term,
        Duration::from_millis(600),
    );
    assert!(elected.is_some());
    let (stepped, _) = rt
        .leadership()
        .record_leader_heartbeat_round(3, Duration::from_millis(600));
    assert!(!stepped);
    assert!(rt.leadership().is_writable_leader());
    assert_eq!(rt.leadership().cluster_health(), ClusterHealthState::Healthy);

    // Simulate partition isolating node-a (only 1/3 voting nodes reachable -> below quorum of 2).
    // Two missed quorum heartbeat rounds MUST fence writes and suspend conflicting execution!
    let _ = rt
        .leadership()
        .record_leader_heartbeat_round(1, Duration::from_millis(100));
    let (stepped_down, _) = rt
        .leadership()
        .record_leader_heartbeat_round(1, Duration::from_millis(100));
    assert!(
        stepped_down || !rt.leadership().is_writable_leader(),
        "ANV-07: isolated leader without quorum must lose write authority"
    );
    assert!(
        !rt.leadership().is_writable_leader(),
        "ANV-07: partitioned leader must NOT accept writes"
    );
    assert!(
        matches!(
            rt.leadership().cluster_health(),
            ClusterHealthState::PartitionedSuspended | ClusterHealthState::DegradedNoQuorum
        ),
        "ANV-07: cluster health must report degraded/partitioned state, got {:?}",
        rt.leadership().cluster_health()
    );

    // Attempting a mutating SendMessage RPC while partitioned MUST be rejected!
    let write_resp = rt
        .execute_request(
            ClientRequestFrame {
                request_id: "part-write".into(),
                idempotency_key: None,
                request: ClientRequest::SendMessage {
                    content: "must not commit during partition".into(),
                    sender: None,
                    destination: Some("local_chat".into()),
                    source_surface: Some(ClientSurface::Cli),
                    target_worker: None,
                    reply_context: None,
                },
            },
            true,
        )
        .await;
    match write_resp {
        DaemonWireFrame::Response { ok: false, .. } => {}
        other => panic!("ANV-07: expected partitioned leader to reject write, got {other:?}"),
    }

    // Simulate split-brain divergence detected upon reconnection -> requires explicit reconciliation.
    rt.leadership().set_pending_reconciliation(ReconciliationSummaryDto {
        detected_at: chrono::Utc::now(),
        local_term: 2,
        local_seq: 14,
        leader_id: NodeId::new("node-b"),
        leader_term: 3,
        leader_seq: 18,
        reason: "Divergent log term detected after 3-node partition healed".into(),
        recovery_snapshot_id: None,
    }).unwrap();
    assert_eq!(
        rt.leadership().cluster_health(),
        ClusterHealthState::Reconciling
    );
    assert!(rt.leadership().pending_reconciliation().is_some());

    // Explicit reconciliation clears the pending conflict cleanly.
    let _msg = rt
        .reconcile_cluster(ReconciliationStrategy::Acknowledge)
        .await
        .expect("explicit reconciliation");
    assert!(
        rt.leadership().pending_reconciliation().is_none(),
        "ANV-07: explicit reconciliation must resolve pending_reconciliation"
    );

    rt.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn anv13_unavailable_provider_stops_buffering_emits_failed_stage_and_retries_without_duplication() {
    use anvil_protocol::{ChatActivityState, ChatProcessingStage};

    let dir = temp_dir("anv13-chat-err");
    let mut cfg = test_config(Some(dir.clone()), "node-anv13");
    cfg.enable_live_llm = false;
    cfg.burst_config.quiet_window = Duration::from_millis(50);
    cfg.burst_config.max_window = Duration::from_millis(120);
    let rt = AnvilRuntime::start(cfg).await.expect("start runtime");

    let mut ev_rx = rt.subscribe();

    // 1. Send message while LLM provider is unavailable (`enable_live_llm = false`).
    let send_resp = rt
        .execute_request(
            ClientRequestFrame {
                request_id: "anv13-send".into(),
                idempotency_key: Some("anv13-key-1".into()),
                request: ClientRequest::SendMessage {
                    content: "Please check deployment status".into(),
                    sender: None,
                    destination: Some("local_chat".into()),
                    source_surface: Some(ClientSurface::Mobile),
                    target_worker: None,
                    reply_context: None,
                },
            },
            true,
        )
        .await;
    let msg_id = match send_resp {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::MessageAccepted { message_id, .. }),
            ..
        } => message_id,
        other => panic!("expected MessageAccepted, got {other:?}"),
    };

    // 2. Wait for burst flush -> verify buffering clears to Idle AND MessageProcessingFailed is emitted!
    let mut saw_idle = false;
    let mut saw_failed = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline && !(saw_idle && saw_failed) {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(rem, ev_rx.recv()).await {
            Ok(Ok(env)) => match env.event {
                DaemonEvent::ChatActivityChanged {
                    activity: ChatActivityState::Idle,
                    ..
                } => saw_idle = true,
                DaemonEvent::MessageProcessingFailed {
                    message_ids,
                    stage,
                    error,
                    actionable_hint,
                    retryable,
                    ..
                } => {
                    assert!(
                        message_ids.contains(&msg_id),
                        "failed event must reference original message_id"
                    );
                    assert_eq!(stage, ChatProcessingStage::Categorization);
                    assert!(!error.trim().is_empty());
                    assert!(!actionable_hint.trim().is_empty());
                    assert!(retryable);
                    saw_failed = true;
                }
                _ => {}
            },
            _ => break,
        }
    }
    assert!(
        saw_idle,
        "ANV-13: chat activity must leave Buffering and settle to Idle when provider is unavailable"
    );
    assert!(
        saw_failed,
        "ANV-13: durable MessageProcessingFailed with stage & hint must be emitted"
    );
    assert_eq!(
        rt.history().count().await.unwrap(),
        1u64,
        "ANV-13: original message must be preserved in history"
    );

    // 3. RetryMessageProcessing must emit MessageProcessingRetrying and NOT duplicate the StoredMessage!
    let retry_resp = rt
        .execute_request(
            ClientRequestFrame {
                request_id: "anv13-retry".into(),
                idempotency_key: None,
                request: ClientRequest::RetryMessageProcessing {
                    message_id: msg_id.clone(),
                    destination: Some("local_chat".into()),
                },
            },
            true,
        )
        .await;
    match retry_resp {
        DaemonWireFrame::Response { ok: true, .. } => {}
        other => panic!("ANV-13: expected RetryMessageProcessing ok, got {other:?}"),
    }

    let mut saw_retrying = false;
    let retry_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < retry_deadline && !saw_retrying {
        let rem = retry_deadline.saturating_duration_since(tokio::time::Instant::now());
        if let Ok(Ok(env)) = tokio::time::timeout(rem, ev_rx.recv()).await
            && let DaemonEvent::MessageProcessingRetrying { message_id, .. } = env.event
            && message_id == msg_id
        {
            saw_retrying = true;
        }
    }
    assert!(saw_retrying, "ANV-13: expected MessageProcessingRetrying event");
    assert_eq!(
        rt.history().count().await.unwrap(),
        1u64,
        "ANV-13: retrying a failed message MUST NOT duplicate the stored user message"
    );

    rt.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn aa012_and_aa013_compact_pm_context_token_separation_and_zero_llm_fast_followup_dispatch() {
    exercise_fast_dispatch(false).await;
}

#[tokio::test]
async fn error_then_settlement_preserves_failed_thread_and_blocks_fast_dispatch() {
    exercise_fast_dispatch(true).await;
}

async fn exercise_fast_dispatch(fail_turn: bool) {
    use anvil_categorizer::{
        CategorizerEvent, ProjectFloorTrigger, ProjectOrganizeRequest, ProjectOrganizerOutput,
        ProjectStackOrganizer,
    };
    use anvil_project_manager::{
        PROJECT_FLOOR_SYSTEM_PROMPT_CHARS, render_scoped_cluster_context,
        should_wake_pm_for_periodic_delta,
    };
    use anvil_projects::{
        HarnessKind, LeaseAccess, LeaseState, NewWorkItem, Project, ProjectId, ProjectRegistry,
        StackLease, WorkItemStatus, WorkerId, WorkspaceBinding,
    };
    use anvil_runtime::AnvilRuntimeOverrides;
    use anvil_workers::{
        CanonicalThreadEvent, DispatchMode, ExternalSessionSummary, HarnessCapabilities,
        RawHarnessEmit, ThreadSnapshot, WorkerHarnessAdapter, WorkspaceCheckResult,
        WorkspaceEvidence,
    };
    use async_trait::async_trait;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::sync::broadcast;

    // 1. AA-012: Compact PM system prompt (>80% smaller than legacy 30,918-char prompt)
    assert!(
        PROJECT_FLOOR_SYSTEM_PROMPT_CHARS < 7_000,
        "AA-012: expected compact PM system prompt < 7000 chars, got {}",
        PROJECT_FLOOR_SYSTEM_PROMPT_CHARS
    );

    // 2. AA-012: Periodic checkpoint filter suppresses noisy healthy progress while waking on errors/questions.
    assert!(
        !should_wake_pm_for_periodic_delta("Running cargo build... compiling 12/40 crates"),
        "AA-012: healthy in-progress delta must NOT wake full-context PM"
    );
    assert!(
        should_wake_pm_for_periodic_delta("error[E0433]: compilation failed on serde"),
        "AA-012: compilation error delta must wake PM"
    );
    assert!(
        should_wake_pm_for_periodic_delta("Should I enable synchronous=FULL or keep NORMAL?"),
        "AA-012: direct question delta must wake PM"
    );

    struct FastPathMockAdapter {
        worker_id: WorkerId,
        ev_tx: broadcast::Sender<CanonicalThreadEvent>,
        raw_tx: broadcast::Sender<RawHarnessEmit>,
        dispatched_prompts: Arc<Mutex<Vec<String>>>,
        configure_scope_calls: Arc<AtomicUsize>,
    }

    impl FastPathMockAdapter {
        fn new() -> Self {
            let (ev_tx, _) = broadcast::channel(64);
            let (raw_tx, _) = broadcast::channel(64);
            Self {
                worker_id: WorkerId::local(),
                ev_tx,
                raw_tx,
                dispatched_prompts: Arc::new(Mutex::new(Vec::new())),
                configure_scope_calls: Arc::new(AtomicUsize::new(0)),
            }
        }
    }

    #[async_trait]
    impl WorkerHarnessAdapter for FastPathMockAdapter {
        fn worker_id(&self) -> &WorkerId {
            &self.worker_id
        }
        fn harness_kind(&self) -> HarnessKind {
            HarnessKind::Codex
        }
        fn capabilities(&self) -> HarnessCapabilities {
            HarnessCapabilities {
                harness_kind: HarnessKind::Codex,
                transport: "mock".into(),
                contract_injection: "mock".into(),
                native_follow_up_queue: false,
                supports_mid_turn_steer: true,
                native_plan_stream: false,
                side_thread_strategy: "mock".into(),
                default_model: "gpt-5.3-codex".into(),
                persist_external_sessions: None,
            }
        }
        fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent> {
            self.ev_tx.subscribe()
        }
        fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit> {
            self.raw_tx.subscribe()
        }
        async fn verify_workspace(&self, _path: &str) -> anvil_workers::Result<WorkspaceCheckResult> {
            Ok(WorkspaceCheckResult {
                exists: true,
                is_git_repo: true,
                default_branch: Some("master".into()),
                git_remote: None,
            })
        }
        async fn init_git_workspace(&self, path: &str) -> anvil_workers::Result<WorkspaceBinding> {
            Ok(WorkspaceBinding::on_worker(self.worker_id.clone(), path).with_git_verified(true))
        }
        async fn sync_stack_contract(
            &self,
            _project_id: &ProjectId,
            _contract_markdown: &str,
        ) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn configure_launch_scope(
            &self,
            _project_id: &ProjectId,
            _scope: anvil_workers::BuilderLaunchScope,
        ) -> anvil_workers::Result<()> {
            self.configure_scope_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        async fn inspect_workspace_diff(
            &self,
            workspace_path: &str,
        ) -> anvil_workers::Result<WorkspaceEvidence> {
            Ok(WorkspaceEvidence {
                workspace_path: workspace_path.to_string(),
                exists: true,
                is_git_repo: true,
                branch: Some("master".into()),
                head_commit: Some("deadbeef1234".into()),
                status_short: " M src/db.rs".into(),
                diff_stat: " src/db.rs | 42 ++++++++".into(),
                changed_files: vec!["src/db.rs".into()],
                recent_commits: vec!["deadbeef1234 Add WAL engine".into()],
                worktrees: Vec::new(),
            })
        }
        async fn consult_side_thread(
            &self,
            _binding: &WorkspaceBinding,
            _model: &str,
            _question: &str,
        ) -> anvil_workers::Result<String> {
            Ok(String::new())
        }
        async fn discover_external_sessions(
            &self,
            _project_id: &ProjectId,
            _binding: &WorkspaceBinding,
            _max_sessions: usize,
        ) -> anvil_workers::Result<Vec<ExternalSessionSummary>> {
            Ok(Vec::new())
        }
        async fn ensure_managed_thread(
            &self,
            project_id: &ProjectId,
            binding: &WorkspaceBinding,
            model: &str,
        ) -> anvil_workers::Result<anvil_projects::TrackedThread> {
            let mut t = anvil_projects::TrackedThread::new_managed(
                format!("thr-fast-{project_id}"),
                project_id.clone(),
                self.worker_id.clone(),
                HarnessKind::Codex,
                &binding.path,
                model,
            );
            t.effective_permissions = Some(anvil_projects::EffectiveLaunchPermissions {
                requested_access: LeaseAccess::ReadWrite,
                effective_access: LeaseAccess::ReadWrite,
                sandbox_mode: "workspace-write".into(),
                permission_mode: "workspace-write".into(),
                enforced_allowed_tools: Vec::new(),
                enforced_disallowed_tools: Vec::new(),
                enforced_context_policy: anvil_projects::ContextPolicy::Strict,
                enforced_owned_paths: Vec::new(),
                enforced_by_worker_id: self.worker_id.to_string(),
                acknowledged_at: chrono::Utc::now(),
            });
            Ok(t)
        }
        async fn dispatch(
            &self,
            _project_id: &ProjectId,
            _mode: DispatchMode,
            prompt: &str,
        ) -> anvil_workers::Result<String> {
            self.dispatched_prompts
                .lock()
                .unwrap()
                .push(prompt.to_string());
            Ok("dispatched_now".into())
        }
        async fn abort(&self, _project_id: &ProjectId) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn clear_queue(&self, _project_id: &ProjectId) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn shutdown_project(&self, _project_id: &ProjectId) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn thread_snapshot(
            &self,
            _project_id: &ProjectId,
        ) -> anvil_workers::Result<Option<ThreadSnapshot>> {
            Ok(None)
        }
        async fn take_delta_since_last_check(
            &self,
            _project_id: &ProjectId,
        ) -> anvil_workers::Result<Option<(String, ThreadSnapshot)>> {
            Ok(None)
        }
    }

    struct ZeroWakeOrganizer {
        pm_triggers: Arc<AtomicUsize>,
    }
    #[async_trait]
    impl ProjectStackOrganizer for ZeroWakeOrganizer {
        async fn organize(
            &self,
            _req: ProjectOrganizeRequest,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<ProjectOrganizerOutput> {
            Ok(ProjectOrganizerOutput {
                summary: "ok".into(),
                model: Some("mock-pm".into()),
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                uncached_input_tokens: 0,
                context_report_json: None,
                tool_calls_executed: 0,
                mutated_stack: false,
                published_to_outbound: false,
                accepted_receipt_hint: None,
            })
        }
        async fn handle_trigger(
            &self,
            _trigger: ProjectFloorTrigger,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<Option<ProjectOrganizerOutput>> {
            self.pm_triggers.fetch_add(1, Ordering::SeqCst);
            Ok(None)
        }
    }

    let dir = temp_dir("aa012_aa013_fast_dispatch");
    let pm_triggers = Arc::new(AtomicUsize::new(0));
    let rt = AnvilRuntime::start_with_overrides(
        test_config(Some(dir.clone()), "node-fast"),
        AnvilRuntimeOverrides {
            organizer: Some(Arc::new(ZeroWakeOrganizer {
                pm_triggers: Arc::clone(&pm_triggers),
            })),
            ..AnvilRuntimeOverrides::default()
        },
    )
    .await
    .expect("start runtime");

    let adapter = Arc::new(FastPathMockAdapter::new());
    let ev_tx = adapter.ev_tx.clone();
    let dispatched_prompts = Arc::clone(&adapter.dispatched_prompts);
    let configure_scope_calls = Arc::clone(&adapter.configure_scope_calls);
    rt.workers().register(adapter).await;

    // Seed 3 projects so we can also test `render_scoped_cluster_context` size vs full dump.
    let pid = ProjectId::new("stockroom");
    for (id, name) in [
        ("stockroom", "Stockroom"),
        ("forgeplan", "Forgeplan"),
        ("minutejar", "Minutejar"),
    ] {
        let mut proj = Project::new(id, name).with_summary("Benchmark application");
        if id == "stockroom" {
            proj = proj.with_preferred_harness(HarnessKind::Codex, "gpt-6.3-astra:xhigh");
        }
        rt.registry().register_project(proj).await.unwrap();
    }
    let ws_path = dir.join("stockroom_ws");
    std::fs::create_dir_all(&ws_path).unwrap();
    rt.registry()
        .bind_workspace(
            &pid,
            WorkspaceBinding::local(ws_path.to_string_lossy().to_string()).with_git_verified(true),
        )
        .await
        .unwrap();

    // Enqueue 3 items on stockroom: W1 (Active), W2 (Queued, depends_on W1), W3 (Queued, depends_on W2).
    let w1 = rt
        .registry()
        .enqueue(&pid, NewWorkItem::new("WAL Engine", "Implement SQLite WAL"))
        .await
        .unwrap();
    let w2 = rt
        .registry()
        .enqueue(
            &pid,
            NewWorkItem::new("Concurrency Suite", "Test 64 concurrent reservations")
                .with_depends_on(vec![w1.id.clone()]),
        )
        .await
        .unwrap();
    let w3 = rt
        .registry()
        .enqueue(
            &pid,
            NewWorkItem::new("Durability Docs", "Document synchronous=NORMAL trade-off")
                .with_depends_on(vec![w2.id.clone()]),
        )
        .await
        .unwrap();
    // Seed sibling work items to verify scoped cluster context compression.
    let _ = rt
        .registry()
        .enqueue(
            &ProjectId::new("forgeplan"),
            NewWorkItem::new("Offline Cargo Build", "A".repeat(400)),
        )
        .await
        .unwrap();
    let global = rt.registry().global_context().await.unwrap();
    let full_dump = global.render_for_prompt();
    let scoped = render_scoped_cluster_context(&global, &pid);
    assert!(
        scoped.len() < full_dump.len(),
        "AA-012: scoped cluster context ({} chars) must be smaller than full dump ({} chars)",
        scoped.len(),
        full_dump.len()
    );
    assert!(
        !scoped.contains("`stockroom`"),
        "AA-012: scoped cluster context must exclude the already-rendered current project"
    );
    assert!(
        scoped.contains("`forgeplan`"),
        "AA-012: scoped cluster context must retain 1-line sibling summary"
    );

    // Activate W1 with a ReadWrite lease on Codex.
    rt.registry()
        .sync_work_status(&pid, &w1.id, WorkItemStatus::Active, None)
        .await
        .unwrap();
    let lease = StackLease::new(
        "lease-fast-w1",
        pid.clone(),
        "thr-fast-stockroom",
        WorkerId::local(),
        HarnessKind::Codex,
        1,
        vec![w1.id.clone()],
    );
    rt.registry().upsert_lease(lease).await.unwrap();

    if fail_turn {
        std::fs::create_dir_all(ws_path.join("src")).unwrap();
        std::fs::write(ws_path.join("src/db.rs"), "// incomplete edit").unwrap();
        let tid = "thr-fast-stockroom";
        for event in [
            CanonicalThreadEvent::TurnStarted {
                project_id: pid.clone(),
                thread_id: tid.into(),
            },
            CanonicalThreadEvent::AssistantMessage {
                project_id: pid.clone(),
                thread_id: tid.into(),
                text: "Edited src/db.rs".into(),
            },
            CanonicalThreadEvent::Error {
                project_id: pid.clone(),
                thread_id: tid.into(),
                message: "test builder failed after editing src/db.rs".into(),
            },
            CanonicalThreadEvent::AgentSettled {
                project_id: pid.clone(),
                thread_id: tid.into(),
                aborted: false,
                last_assistant_text: Some("Edited src/db.rs".into()),
            },
            // A second project provides an ordered barrier through the same event loop.
            CanonicalThreadEvent::TurnStarted {
                project_id: ProjectId::new("forgeplan"),
                thread_id: "codex-barrier".into(),
            },
        ] {
            ev_tx.send(event).unwrap();
        }
        tokio::time::timeout(Duration::from_secs(5), async {
            while rt
                .registry()
                .list_threads(&ProjectId::new("forgeplan"))
                .await
                .unwrap()
                .iter()
                .all(|t| t.thread_id != "codex-barrier")
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let thread = rt
            .registry()
            .list_threads(&pid)
            .await
            .unwrap()
            .into_iter()
            .find(|t| t.thread_id == tid)
            .unwrap();
        assert_eq!(thread.status, anvil_projects::ThreadStatus::Error);
        assert_ne!(
            rt.registry()
                .get_work_item(&pid, &w1.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            WorkItemStatus::Completed
        );
        assert_eq!(
            rt.registry()
                .get_work_item(&pid, &w2.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            WorkItemStatus::Queued
        );
        assert!(dispatched_prompts.lock().unwrap().is_empty());
        rt.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }

    // Emit clean AgentSettled for W1 -> MUST trigger deterministic 0-LLM fast-path dispatch of W2!
    let settled_at = std::time::Instant::now();
    let _ = ev_tx.send(CanonicalThreadEvent::AgentSettled {
        project_id: pid.clone(),
        thread_id: "thr-fast-stockroom".into(),
        aborted: false,
        last_assistant_text: Some(
            "Implemented SQLite WAL mode with bounded retries; cargo test passed.".into(),
        ),
    });

    // Wait briefly for W2 to be dispatched directly (target < 500ms, vs 13.82s baseline!).
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        if !dispatched_prompts.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let elapsed_ms = settled_at.elapsed().as_millis();
    assert_eq!(
        dispatched_prompts.lock().unwrap().len(),
        1,
        "AA-013: W2 must be immediately fast-dispatched after W1 settles"
    );
    assert!(
        dispatched_prompts.lock().unwrap()[0].contains("Concurrency Suite"),
        "AA-013: must dispatch W2 (whose depends_on W1 is now satisfied), NOT W3"
    );
    assert!(
        elapsed_ms < 500,
        "AA-013: post-settlement follow-up dispatch took {elapsed_ms}ms (expected <500ms, baseline 13820ms)"
    );
    assert_eq!(
        pm_triggers.load(Ordering::SeqCst),
        0,
        "AA-012/AA-013: deterministic fast-path must consume ZERO PM LLM triggers"
    );

    // Verify W1 is Completed with captured workspace diff evidence, W2 is Active, W3 is still Queued!
    let w1_after = rt.registry().get_work_item(&pid, &w1.id).await.unwrap().unwrap();
    let w2_after = rt.registry().get_work_item(&pid, &w2.id).await.unwrap().unwrap();
    let w3_after = rt.registry().get_work_item(&pid, &w3.id).await.unwrap().unwrap();
    assert_eq!(w1_after.status, WorkItemStatus::Completed);
    assert_eq!(w1_after.files_modified, vec!["src/db.rs"]);
    assert!(
        !w1_after.verification_evidence.is_empty(),
        "AA-015: workspace diff evidence must be captured automatically on settlement"
    );
    assert_eq!(w2_after.status, WorkItemStatus::Active);
    assert_eq!(w3_after.status, WorkItemStatus::Queued);

    // Emit clean AgentSettled for W2 -> W3 dispatches immediately AND configure_launch_scope is cached!
    let _ = ev_tx.send(CanonicalThreadEvent::AgentSettled {
        project_id: pid.clone(),
        thread_id: "thr-fast-stockroom".into(),
        aborted: false,
        last_assistant_text: Some("64 concurrent reservation test passed (12 ok, 52 conflicts).".into()),
    });
    let deadline2 = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline2 {
        if dispatched_prompts.lock().unwrap().len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(dispatched_prompts.lock().unwrap().len(), 2);
    assert!(dispatched_prompts.lock().unwrap()[1].contains("Durability Docs"));
    assert_eq!(
        configure_scope_calls.load(Ordering::SeqCst),
        1,
        "AA-013: unchanged launch scope must be deduplicated across repeated dispatches"
    );

    // Inspect BuildingDebugSnapshotDto to confirm separate uncached/cached tokens & fast-path latency span!
    tokio::time::sleep(Duration::from_millis(80)).await;
    let dbg = rt
        .inspect_building_execution("project:stockroom", 20)
        .await
        .expect("inspect building execution");
    let fast_spans: Vec<_> = dbg
        .recent_spans
        .iter()
        .filter(|s| s.kind == "fast_dispatch")
        .collect();
    assert!(
        !fast_spans.is_empty(),
        "AA-013: fast_dispatch latency span must be persisted on building debugger"
    );
    let lat = fast_spans[0]
        .latency
        .as_ref()
        .expect("WorkLatencyMetricsDto must be attached");
    assert!(lat.deterministic_fast_path);
    assert_eq!(lat.planning_ms, 0);
    assert_eq!(
        dbg.total_cached_input_tokens + dbg.total_uncached_input_tokens,
        dbg.total_input_tokens,
        "AA-012: cached + uncached input tokens must reconcile to total input tokens"
    );

    // Verify all open leases on W1 & W2 were cleanly released (only W3 holds an active lease).
    let open_leases: Vec<_> = rt
        .registry()
        .list_active_leases(&pid)
        .await
        .unwrap()
        .into_iter()
        .filter(|l| l.state == LeaseState::Active)
        .collect();
    assert_eq!(open_leases.len(), 1);
    assert_eq!(open_leases[0].claimed_work_ids, vec![w3.id.clone()]);

    rt.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn anv31_anv32_anv33_qa_evidence_gate_conflict_wire_contract_and_backoff_lifecycle() {
    use std::sync::Arc;
    use anvil_projects::{
        HarnessKind, NewWorkItem, Project, ProjectId, ProviderBackoffState, ThreadStatus,
        TrackedThread, WorkDeliveryKind, WorkVerificationEvidence, WorkerId, WorkspaceBinding,
    };
    use anvil_protocol::{ClientRequest, WorkspaceSyncResolution};
    use anvil_runtime::human_trier::record_trier_outcome_on_linked_work_items;
    use anvil_workers::{
        CanonicalThreadEvent, HarnessCapabilities, WorkspaceCheckResult, WorkspaceEvidence,
    };

    // --- ANV-32: Verify all 4 Studio conflict resolution wire names decode cleanly ---
    for (wire, expected) in [
        (r#""keep_destination""#, WorkspaceSyncResolution::KeepDestination),
        (r#""backup_target_and_apply_source""#, WorkspaceSyncResolution::BackupTargetAndApplySource),
        (r#""overwrite_target_with_source""#, WorkspaceSyncResolution::OverwriteTargetWithSource),
        (r#""sync_destination_to_source""#, WorkspaceSyncResolution::SyncDestinationToSource),
    ] {
        let parsed: WorkspaceSyncResolution =
            serde_json::from_str(wire).expect("resolution wire value must decode");
        assert_eq!(parsed, expected);
    }

    let dir = temp_dir("anv31-32-33");
    let rt = AnvilRuntime::start(test_config(Some(dir.clone()), "node-ubuntu-31"))
        .await
        .expect("start runtime");

    let pid = ProjectId::new("stockroom");
    rt.registry()
        .register_project(Project::new("stockroom", "Stockroom").with_summary("Inventory service"))
        .await
        .unwrap();

    struct BackoffMockAdapter {
        wid: WorkerId,
        ev_tx: tokio::sync::broadcast::Sender<CanonicalThreadEvent>,
        raw_tx: tokio::sync::broadcast::Sender<anvil_workers::RawHarnessEmit>,
    }
    #[async_trait::async_trait]
    impl anvil_workers::WorkerHarnessAdapter for BackoffMockAdapter {
        fn worker_id(&self) -> &WorkerId { &self.wid }
        fn harness_kind(&self) -> HarnessKind { HarnessKind::Codex }
        fn capabilities(&self) -> HarnessCapabilities {
            HarnessCapabilities {
                harness_kind: HarnessKind::Codex,
                transport: "mock".into(),
                contract_injection: "mock".into(),
                native_follow_up_queue: false,
                supports_mid_turn_steer: true,
                native_plan_stream: false,
                side_thread_strategy: "mock".into(),
                default_model: "gpt-5.4-codex".into(),
                persist_external_sessions: None,
            }
        }
        async fn verify_workspace(&self, _p: &str) -> anvil_workers::Result<WorkspaceCheckResult> {
            Ok(WorkspaceCheckResult { exists: true, is_git_repo: true, default_branch: Some("main".into()), git_remote: None })
        }
        async fn inspect_workspace_diff(&self, p: &str) -> anvil_workers::Result<WorkspaceEvidence> {
            Ok(WorkspaceEvidence {
                workspace_path: p.into(),
                exists: true,
                is_git_repo: true,
                branch: Some("main".into()),
                head_commit: None,
                status_short: String::new(),
                diff_stat: String::new(),
                changed_files: Vec::new(),
                recent_commits: Vec::new(),
                worktrees: Vec::new(),
            })
        }
        async fn init_git_workspace(&self, p: &str) -> anvil_workers::Result<WorkspaceBinding> {
            Ok(WorkspaceBinding::local(p.to_string()).with_git_verified(true))
        }
        async fn sync_stack_contract(&self, _: &ProjectId, _: &str) -> anvil_workers::Result<()> { Ok(()) }
        async fn configure_launch_scope(&self, _: &ProjectId, _: anvil_workers::BuilderLaunchScope) -> anvil_workers::Result<()> { Ok(()) }
        async fn consult_side_thread(&self, _: &WorkspaceBinding, _: &str, _: &str) -> anvil_workers::Result<String> { Ok("ok".into()) }
        async fn discover_external_sessions(&self, _: &ProjectId, _: &WorkspaceBinding, _: usize) -> anvil_workers::Result<Vec<anvil_workers::ExternalSessionSummary>> { Ok(vec![]) }
        async fn ensure_managed_thread(&self, p: &ProjectId, b: &WorkspaceBinding, m: &str) -> anvil_workers::Result<TrackedThread> {
            Ok(TrackedThread::new_managed("thr-codex-backoff", p.clone(), self.wid.clone(), HarnessKind::Codex, b.path.clone(), m.to_string()))
        }
        async fn dispatch(&self, _: &ProjectId, _: anvil_workers::DispatchMode, _: &str) -> anvil_workers::Result<String> { Ok("ok".into()) }
        async fn respond_to_user_input(&self, _: &ProjectId, _: &str, _: anvil_workers::BuilderUserInputResolution) -> anvil_workers::Result<()> { Ok(()) }
        async fn abort(&self, _: &ProjectId) -> anvil_workers::Result<()> { Ok(()) }
        async fn clear_queue(&self, _: &ProjectId) -> anvil_workers::Result<()> { Ok(()) }
        async fn thread_snapshot(&self, _: &ProjectId) -> anvil_workers::Result<Option<anvil_workers::ThreadSnapshot>> { Ok(None) }
        async fn list_active_snapshots(&self) -> Vec<anvil_workers::ThreadSnapshot> { vec![] }
        async fn take_delta_since_last_check(&self, _: &ProjectId) -> anvil_workers::Result<Option<(String, anvil_workers::ThreadSnapshot)>> { Ok(None) }
        async fn shutdown_project(&self, _: &ProjectId) -> anvil_workers::Result<()> { Ok(()) }
        fn subscribe(&self) -> tokio::sync::broadcast::Receiver<CanonicalThreadEvent> { self.ev_tx.subscribe() }
        fn subscribe_raw(&self) -> tokio::sync::broadcast::Receiver<anvil_workers::RawHarnessEmit> { self.raw_tx.subscribe() }
    }
    let (mock_ev_tx, _) = tokio::sync::broadcast::channel(32);
    let (mock_raw_tx, _) = tokio::sync::broadcast::channel(32);
    rt.workers()
        .register(Arc::new(BackoffMockAdapter {
            wid: WorkerId::local(),
            ev_tx: mock_ev_tx.clone(),
            raw_tx: mock_raw_tx,
        }))
        .await;

    // --- ANV-31: Stockroom permanent test request vs QA-only request ---
    let wi_coding = rt
        .registry()
        .enqueue(
            &pid,
            NewWorkItem::new(
                "Add permanent Stockroom concurrency test",
                "Add a permanent Stockroom test with 20 duplicate receipts and 64 competing holds in server.test.mjs",
            ),
        )
        .await
        .unwrap();
    let wi_qa = rt
        .registry()
        .enqueue(
            &pid,
            NewWorkItem::human_trier_review(
                "QA smoke check live Stockroom UI",
                "Exercise live Stockroom endpoints without code changes",
            ),
        )
        .await
        .unwrap();
    assert_eq!(wi_coding.delivery_kind, WorkDeliveryKind::Implementation);
    assert_eq!(wi_qa.delivery_kind, WorkDeliveryKind::QaOnly);

    // Human Trier runs transient scenario once (`looks_good`) on BOTH items:
    // - wi_qa (`QaOnly`) MUST complete cleanly without code changes
    // - wi_coding (`Implementation`, 0 modified files) MUST stay OPEN with `human_trier` QA evidence attached!
    let completed = record_trier_outcome_on_linked_work_items(
        &rt,
        &pid,
        &[wi_coding.id.to_string(), wi_qa.id.to_string()],
        "trier-pkt-stockroom-1",
        "looks_good",
        "Ran 20 duplicate receipts and 64 competing holds transiently against live server.",
        &[],
        &[],
    )
    .await;
    assert_eq!(completed, vec![wi_qa.id.to_string()], "ANV-31: only QA-only item may close without code delivery");

    let coding_after_qa = rt
        .get_work_item_detail("stockroom", wi_coding.id.as_str())
        .await
        .expect("detail");
    assert_ne!(coding_after_qa.status, "completed", "ANV-31: coding item must remain OPEN after transient QA");
    assert_eq!(coding_after_qa.delivery_kind, "implementation");
    assert!(!coding_after_qa.has_implementation_evidence);
    assert!(
        coding_after_qa
            .verification_evidence
            .iter()
            .any(|e| e.kind == "human_trier" && e.status == "passed"),
        "ANV-31: ANV-23 human_trier observation evidence must be recorded"
    );

    let qa_after = rt
        .get_work_item_detail("stockroom", wi_qa.id.as_str())
        .await
        .expect("qa detail");
    assert_eq!(qa_after.status, "completed", "ANV-31: QA-only request must still complete without code changes");
    assert_eq!(qa_after.delivery_kind, "qa_only");

    // Now deliver the permanent test file + passing test suite evidence -> coding item can complete!
    let _ = rt
        .registry()
        .update_work_assignment(
            &pid,
            &wi_coding.id,
            None,
            Some("thr-codex-1".into()),
            None,
            vec!["server.test.mjs".to_string()],
        )
        .await
        .unwrap();
    let mut suite_ev = WorkVerificationEvidence::new(
        "test_output",
        "Stockroom node --test suite (6/6 passed)",
        "Verified 6th test covering 20 duplicate receipts and 64 competing holds",
        "passed",
    );
    suite_ev.command = Some("node --test server.test.mjs".into());
    suite_ev.exit_code = Some(0);
    let _ = rt
        .registry()
        .record_verification_evidence(&pid, &wi_coding.id, suite_ev)
        .await
        .unwrap();

    let completed_after_delivery = record_trier_outcome_on_linked_work_items(
        &rt,
        &pid,
        &[wi_coding.id.to_string()],
        "trier-pkt-stockroom-2",
        "looks_good",
        "Verified delivered 6th test in server.test.mjs.",
        &[],
        &[],
    )
    .await;
    assert_eq!(completed_after_delivery, vec![wi_coding.id.to_string()]);
    let coding_done = rt
        .get_work_item_detail("stockroom", wi_coding.id.as_str())
        .await
        .unwrap();
    assert_eq!(coding_done.status, "completed");
    assert!(coding_done.has_implementation_evidence);

    // --- ANV-33: Provider backoff Waiting state -> Resume -> Abort -> Exhausted Error ---
    let mut thread = TrackedThread::new_managed(
        "thr-codex-backoff",
        pid.clone(),
        WorkerId::new("node-ubuntu-31"),
        HarnessKind::Codex,
        "/tmp/stockroom",
        "gpt-5.4-codex",
    );
    thread.requested_model = Some("gpt-5.4-codex".into());
    thread.status = ThreadStatus::Busy;
    thread.active_turn_id = Some("turn-429".into());
    rt.registry().upsert_thread(thread).await.unwrap();

    // Inject provider backoff directly through the worker event bridge (simulated 429 retry, 145s delay)
    let backoff = ProviderBackoffState {
        reason: "exceeded retry limit, last status: 429 Too Many Requests".into(),
        attempt: Some(1),
        max_attempts: Some(5),
        retry_delay_ms: Some(145_000),
        next_retry_at: Some(chrono::Utc::now() + chrono::Duration::seconds(145)),
        updated_at: chrono::Utc::now(),
    };
    let _ = mock_ev_tx.send(CanonicalThreadEvent::ProviderBackoff {
        project_id: pid.clone(),
        thread_id: "thr-codex-backoff".into(),
        backoff: backoff.clone(),
    });
    tokio::time::sleep(Duration::from_millis(80)).await;

    let threads_wait = rt.registry().list_threads(&pid).await.unwrap();
    let tw = threads_wait
        .iter()
        .find(|t| t.thread_id == "thr-codex-backoff")
        .expect("thread exists");
    assert_eq!(tw.status, ThreadStatus::Waiting, "ANV-33: status must be Waiting, not Busy/RUN");
    assert_eq!(tw.model, "gpt-5.4-codex", "ANV-33: retry must preserve selected model");
    let b = tw.provider_backoff.as_ref().expect("backoff state persisted");
    assert!(b.reason.contains("429"));
    assert_eq!(b.attempt, Some(1));
    assert_eq!(b.max_attempts, Some(5));
    assert!(b.next_retry_at.is_some());

    // Resume after backoff clears -> returns to Busy cleanly
    let _ = mock_ev_tx.send(CanonicalThreadEvent::ProviderBackoffCleared {
        project_id: pid.clone(),
        thread_id: "thr-codex-backoff".into(),
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    let t_resumed = rt
        .registry()
        .list_threads(&pid)
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.thread_id == "thr-codex-backoff")
        .unwrap();
    assert_eq!(t_resumed.status, ThreadStatus::Busy);
    assert!(t_resumed.provider_backoff.is_none());

    // Enter backoff with UNKNOWN delay, then abort via ClientRequest::AbortBuilder -> clears cleanly to Idle!
    let unk_backoff = ProviderBackoffState {
        reason: "Selected model is at capacity".into(),
        attempt: Some(2),
        max_attempts: Some(5),
        retry_delay_ms: None,
        next_retry_at: None,
        updated_at: chrono::Utc::now(),
    };
    let _ = mock_ev_tx.send(CanonicalThreadEvent::ProviderBackoff {
        project_id: pid.clone(),
        thread_id: "thr-codex-backoff".into(),
        backoff: unk_backoff,
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    let t_unk = rt
        .registry()
        .list_threads(&pid)
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.thread_id == "thr-codex-backoff")
        .unwrap();
    assert_eq!(t_unk.status, ThreadStatus::Waiting);
    assert!(t_unk.provider_backoff.as_ref().unwrap().next_retry_at.is_none());

    let abort_frame = rt
        .execute_request(
            anvil_protocol::ClientRequestFrame {
                request_id: "req-abort-wait".into(),
                idempotency_key: None,
                request: ClientRequest::AbortBuilder {
                    project_id: "stockroom".into(),
                },
            },
            true,
        )
        .await;
    let _ = abort_frame;
    let t_aborted = rt
        .registry()
        .list_threads(&pid)
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.thread_id == "thr-codex-backoff")
        .unwrap();
    assert_eq!(t_aborted.status, ThreadStatus::Idle, "ANV-33: cancellation during Waiting must transition to Idle");
    assert!(t_aborted.provider_backoff.is_none());

    // Exhausted retries -> Error clears provider_backoff
    let _ = mock_ev_tx.send(CanonicalThreadEvent::ProviderBackoff {
        project_id: pid.clone(),
        thread_id: "thr-codex-backoff".into(),
        backoff,
    });
    tokio::time::sleep(Duration::from_millis(60)).await;
    let _ = mock_ev_tx.send(CanonicalThreadEvent::Error {
        project_id: pid.clone(),
        thread_id: "thr-codex-backoff".into(),
        message: "exceeded retry limit (5/5): 429 Too Many Requests".into(),
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    let t_err = rt
        .registry()
        .list_threads(&pid)
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.thread_id == "thr-codex-backoff")
        .unwrap();
    assert_eq!(t_err.status, ThreadStatus::Error);
    assert!(t_err.provider_backoff.is_none());

    rt.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn scheduled_system_ops_and_low_disk_auto_cleanup_guard() {
    use std::sync::{Arc, Mutex};

    use anvil_categorizer::{CategorizerEvent, SystemOpsAgent, SystemOpsOutput, SystemOpsRequest};
    use anvil_projects::{SYSTEM_OPS_SCHEDULE_SCOPE, ScheduleTarget, ScheduledTask};
    use anvil_protocol::{TelemetryThresholdBreach, TelemetryWatchConfig};
    use anvil_runtime::AnvilRuntimeOverrides;
    use tokio::sync::broadcast;

    struct RecordingOpsAgent {
        calls: Arc<Mutex<Vec<(String, String)>>>,
    }
    #[async_trait::async_trait]
    impl SystemOpsAgent for RecordingOpsAgent {
        fn model_name(&self) -> Option<&str> {
            Some("mock-ops")
        }
        async fn handle(
            &self,
            req: SystemOpsRequest,
            _events: Option<&broadcast::Sender<CategorizerEvent>>,
        ) -> anvil_categorizer::Result<SystemOpsOutput> {
            self.calls
                .lock()
                .unwrap()
                .push((req.topic.clone(), req.directive.clone()));
            Ok(SystemOpsOutput {
                content: format!("Ops handled {}", req.topic),
                model: Some("mock-ops".into()),
                input_tokens: 12,
                output_tokens: 8,
                cached_input_tokens: 0,
                tool_calls_executed: 1,
            })
        }
    }

    let dir = temp_dir("scheduled-system-ops");
    let calls = Arc::new(Mutex::new(Vec::new()));
    let rt = AnvilRuntime::start_with_overrides(
        test_config(Some(dir.clone()), "node-ops-sched"),
        AnvilRuntimeOverrides {
            system_ops: Some(Arc::new(RecordingOpsAgent {
                calls: Arc::clone(&calls),
            })),
            ..AnvilRuntimeOverrides::default()
        },
    )
    .await
    .expect("start runtime");

    // 1. Register a System Ops schedule with ZERO tracked projects.
    let task = ScheduledTask::new_interval(
        SYSTEM_OPS_SCHEDULE_SCOPE,
        "WSL Disk Hygiene",
        "Prune safe regenerable caches on ubuntu-wsl and report reclaimed GiB.",
        43_200,
        ScheduleTarget::RunSystemOps {
            target_node: Some("ubuntu-wsl".into()),
        },
    );
    assert!(task.is_system_ops());
    assert!(!task.is_global());
    assert!(!task.skip_if_unchanged);
    assert!(!task.applies_to_project("any-project"));

    let saved = rt
        .registry()
        .upsert_scheduled_task(task)
        .await
        .expect("upsert system_ops schedule");

    // 2. Fire immediately even with zero projects registered.
    let (fired_task, targets, run_ids) = rt
        .fire_scheduled_task_now(&saved.id, "manual_test")
        .await
        .expect("fire system_ops schedule");
    assert_eq!(fired_task.fire_count, 1);
    assert_eq!(targets, vec!["system_ops:ubuntu-wsl"]);
    assert_eq!(run_ids.len(), 1);

    // Wait briefly for the spawned System Ops task to finish.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if !calls.lock().unwrap().is_empty() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for scheduled System Ops invocation"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    {
        let recorded = calls.lock().unwrap();
        assert_eq!(recorded[0].0, format!("scheduled_system_ops:{}", saved.id));
        assert!(recorded[0].1.contains("Target Node: ubuntu-wsl"));
        assert!(recorded[0].1.contains("Prune safe regenerable caches"));
    }

    // 3. Opt into `disk_cleanup_on_low_disk` and verify disk_low uses safe cleanup directive,
    //    while quota_low alone remains strictly advisory.
    let updated_cfg = rt.update_telemetry_watch_config(TelemetryWatchConfig {
        disk_cleanup_on_low_disk: true,
        ..TelemetryWatchConfig::default()
    });
    assert!(updated_cfg.disk_cleanup_on_low_disk);

    let _ = rt
        .trigger_telemetry_threshold_ops(
            vec![TelemetryThresholdBreach {
                alert_key: "disk_low:ubuntu-wsl".into(),
                kind: "disk_low".into(),
                subject: "ubuntu-wsl".into(),
                measured_percent: 6.2,
                threshold_percent: 8.0,
                detail: "Node `ubuntu-wsl` disk available dropped to 6.2%".into(),
            }],
            None,
            None,
            None,
        )
        .await
        .expect("trigger disk cleanup ops");

    let _ = rt
        .trigger_telemetry_threshold_ops(
            vec![TelemetryThresholdBreach {
                alert_key: "quota_low:claude".into(),
                kind: "quota_low".into(),
                subject: "anthropic-claude/weekly".into(),
                measured_percent: 11.0,
                threshold_percent: 15.0,
                detail: "Claude weekly quota dropped to 11.0%".into(),
            }],
            None,
            None,
            None,
        )
        .await
        .expect("trigger quota advisory ops");

    {
        let recorded = calls.lock().unwrap();
        assert_eq!(recorded.len(), 3);
        assert_eq!(recorded[1].0, "telemetry_disk_cleanup");
        assert!(recorded[1].1.contains("SAFE REGENERABLE CLEANUP ONLY"));
        assert!(recorded[1].1.contains("ubuntu-wsl"));
        assert_eq!(recorded[2].0, "telemetry_threshold_alert");
        assert!(recorded[2].1.contains("STRICTLY ADVISORY"));
    }

    rt.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn goal_director_project_quota_shares_track_usage_and_soft_rank_without_starvation() {
    use std::collections::BTreeMap;
    use anvil_projects::Project;
    use anvil_protocol::{
        DaemonEvent, GlobalGoalDto, GlobalGoalKind, GlobalGoalStatus, GoalAutonomyMode,
        GoalDirectorConfigDto, GoalDispatchDto, GoalDispatchStatus,
    };

    let dir = temp_dir("gd-project-shares");
    let rt = AnvilRuntime::start(test_config(Some(dir.clone()), "node-shares"))
        .await
        .expect("start runtime");

    for (id, name) in [
        ("hazy-trade", "Hazy Trade"),
        ("anvil-agents", "Anvil Agents"),
        ("scout", "Scout"),
        ("wishlist", "Wishlist"),
    ] {
        rt.registry()
            .register_project(Project::new(id, name))
            .await
            .unwrap();
    }

    // Configure soft target shares: 40 / 30 / 20 / 10.
    let mut cfg = GoalDirectorConfigDto::default();
    cfg.project_quota_shares = BTreeMap::from([
        ("hazy-trade".into(), 40.0),
        ("anvil-agents".into(), 30.0),
        ("scout".into(), 20.0),
        ("wishlist".into(), 10.0),
    ]);
    let saved = rt.update_goal_director_config(cfg);
    assert_eq!(saved.project_quota_shares.get("hazy-trade"), Some(&40.0));

    // Seed an active global goal and one completed Goal Director dispatch on hazy-trade + builder usage.
    let goal = GlobalGoalDto {
        id: "goal-shares-1".into(),
        title: "Idle Reviews".into(),
        description: "Review code".into(),
        kind: GlobalGoalKind::Evergreen,
        status: GlobalGoalStatus::Active,
        priority: 20,
        target_projects: vec!["*".into()],
        excluded_projects: Vec::new(),
        preferred_providers: Vec::new(),
        preferred_harnesses: Vec::new(),
        autonomy: GoalAutonomyMode::PreFlightVeto,
        trigger: None,
        cooldown_secs: 1800,
        last_dispatched_at: None,
        dispatch_count: 1,
        completed_count: 1,
        vetoed_count: 0,
        progress_notes: Vec::new(),
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
    };
    rt.upsert_global_goal(goal).unwrap();

    // Record one completed dispatch on hazy-trade and one vetoed dispatch on wishlist (vetoed must not count).
    let now = chrono::Utc::now();
    rt.store()
        .upsert_goal_dispatch(&GoalDispatchDto {
            id: "gd-ht-1".into(),
            goal_id: "goal-shares-1".into(),
            goal_title: "Idle Reviews".into(),
            project_id: "hazy-trade".into(),
            title: "Audit parser".into(),
            prompt: "Audit".into(),
            provider: "openai-codex".into(),
            window_id: None,
            required_harness: "codex".into(),
            required_model: None,
            rationale: "test".into(),
            status: GoalDispatchStatus::Completed,
            created_at: now - chrono::Duration::hours(2),
            execute_at: None,
            dispatched_at: Some(now - chrono::Duration::hours(2)),
            resolved_at: Some(now - chrono::Duration::hours(1)),
            resolution_note: None,
            signal_id: None,
            work_item_id: None,
            remaining_percent_at_plan: Some(85.0),
            reset_after_secs_at_plan: Some(3600),
            pacing_mode: None,
            urgency_score: None,
            entropy_posture: None,
            pm_outcome: None,
            dispatch_mode: anvil_protocol::QuotaDispatchMode::PmReviewBrief,
            target_agent_profile_id: None,
            origin: None,
            review_commit: None,
            drain_campaign_id: None,
        })
        .unwrap();
    rt.store()
        .upsert_goal_dispatch(&GoalDispatchDto {
            id: "gd-wl-vetoed".into(),
            goal_id: "goal-shares-1".into(),
            goal_title: "Idle Reviews".into(),
            project_id: "wishlist".into(),
            title: "Vetoed check".into(),
            prompt: "Check".into(),
            provider: "openai-codex".into(),
            window_id: None,
            required_harness: "codex".into(),
            required_model: None,
            rationale: "test".into(),
            status: GoalDispatchStatus::Vetoed,
            created_at: now - chrono::Duration::hours(1),
            execute_at: None,
            dispatched_at: None,
            resolved_at: Some(now - chrono::Duration::minutes(55)),
            resolution_note: Some("vetoed".into()),
            signal_id: None,
            work_item_id: None,
            remaining_percent_at_plan: Some(85.0),
            reset_after_secs_at_plan: Some(3600),
            pacing_mode: None,
            urgency_score: None,
            entropy_posture: None,
            pm_outcome: None,
            dispatch_mode: anvil_protocol::QuotaDispatchMode::PmReviewBrief,
            target_agent_profile_id: None,
            origin: None,
            review_commit: None,
            drain_campaign_id: None,
        })
        .unwrap();

    // Emit token usage on hazy-trade so project_daily_usage rollup records it.
    let _ = rt.emit_event(DaemonEvent::BuilderTokenUsage {
        project_id: "hazy-trade".into(),
        thread_id: "thr-1".into(),
        worker_id: "node-shares".into(),
        harness: "codex".into(),
        model: "gpt-6.3-astra".into(),
        input_tokens: 12_000,
        output_tokens: 3_000,
        cached_input_tokens: 0,
    });

    let ov = rt.goal_director_overview(7).await;
    assert_eq!(ov.project_allocations.len(), 4);
    assert_eq!(ov.project_allocations[0].project_id, "anvil-agents");
    assert_eq!(ov.project_allocations[0].priority_rank, 1);

    let ht = ov
        .project_allocations
        .iter()
        .find(|p| p.project_id == "hazy-trade")
        .unwrap();
    assert_eq!(ht.recent_goal_dispatches, 1);
    assert_eq!(ht.recent_project_runs, 1);
    assert_eq!(ht.recent_project_tokens, 15_000);
    assert!((ht.actual_goal_share_percent - 100.0).abs() < 0.01);
    assert!(ht.deficit_percent < 0.0);

    let wl = ov
        .project_allocations
        .iter()
        .find(|p| p.project_id == "wishlist")
        .unwrap();
    assert_eq!(wl.recent_goal_dispatches, 0);
    assert!((wl.effective_target_percent - 10.0).abs() < 0.01);

    rt.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn send_message_with_reply_context_enriches_resolves_pending_and_persists_timeline() {
    use anvil_protocol::{ClientRequest, ClientRequestFrame, ClientSurface, ReplyContextDto};

    let dir = temp_dir("reply-context-e2e");
    let cfg = test_config(Some(dir.clone()), "node-reply");
    let rt = AnvilRuntime::start(cfg).await.expect("start runtime");
    let mut ev_rx = rt.subscribe();

    // 1. Publish a project-scoped question requiring a reply.
    let pub_resp = rt
        .execute_request(
            ClientRequestFrame {
                request_id: "pub-q-1".into(),
                idempotency_key: None,
                request: ClientRequest::PublishOutbound {
                    source: "project:hazy-trade".into(),
                    kind: "question".into(),
                    content: "Should we enable strict paper-mode guardrails?".into(),
                    title: Some("Paper Mode Guardrails".into()),
                    project_id: Some("hazy-trade".into()),
                    lane: Some("project".into()),
                    destination: Some("local_chat".into()),
                    requires_reply: true,
                    question: Some("Enable strict paper-mode guardrails?".into()),
                    choices: vec!["Enable".into(), "Skip".into()],
                },
            },
            true,
        )
        .await;
    assert!(matches!(pub_resp, DaemonWireFrame::Response { ok: true, .. }));
    let _ = rt
        .execute_request(
            ClientRequestFrame {
                request_id: "flush-out-1".into(),
                idempotency_key: None,
                request: ClientRequest::FlushOutbound,
            },
            true,
        )
        .await;

    // Wait briefly for pending_replies row to land.
    let mut pending_msg_id = None;
    for _ in 0..20 {
        let items = rt
            .store()
            .list_pending_replies(Some("local_chat"))
            .unwrap_or_default();
        if let Some(first) = items.first() {
            pending_msg_id = Some(first.message_id.clone());
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let pending_msg_id = pending_msg_id.expect("expected pending reply row");

    // 2. Reply referencing only `reply_to_message_id` — runtime should enrich project/title/question
    //    AND automatically resolve the pending reply!
    let send_resp = rt
        .execute_request(
            ClientRequestFrame {
                request_id: "send-reply-1".into(),
                idempotency_key: Some("idem-reply-1".into()),
                request: ClientRequest::SendMessage {
                    content: "Enable".into(),
                    sender: None,
                    destination: Some("local_chat".into()),
                    source_surface: Some(ClientSurface::Desktop),
                    target_worker: None,
                    reply_context: Some(ReplyContextDto {
                        reply_to_message_id: Some(pending_msg_id.clone()),
                        prompt_id: None,
                        project_id: None,
                        question_title: None,
                        question_preview: None,
                    }),
                },
            },
            true,
        )
        .await;
    let reply_msg_id = match send_resp {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::MessageAccepted { message_id, .. }),
            ..
        } => message_id,
        other => panic!("expected MessageAccepted, got {other:?}"),
    };

    // 3. Verify pending reply is automatically resolved.
    let remaining = rt
        .store()
        .list_pending_replies(Some("local_chat"))
        .unwrap_or_default();
    assert!(
        remaining.is_empty(),
        "expected targeted pending reply to be auto-resolved, remaining={remaining:?}"
    );

    // 4. Verify timeline entry preserves enriched reply_context.
    let page = rt
        .store()
        .chat_timeline("local_chat", None, None, 20)
        .expect("get timeline");
    let user_entry = page
        .entries
        .iter()
        .find(|e| e.message_id == reply_msg_id)
        .expect("reply entry in timeline");
    let rc = user_entry
        .reply_context
        .as_ref()
        .expect("reply_context must persist on ChatTimelineEntry");
    assert_eq!(rc.reply_to_message_id.as_deref(), Some(pending_msg_id.as_str()));
    assert_eq!(rc.project_id.as_deref(), Some("hazy-trade"));
    assert_eq!(rc.question_title.as_deref(), Some("Paper Mode Guardrails"));
    assert_eq!(
        rc.question_preview.as_deref(),
        Some("Enable strict paper-mode guardrails?")
    );

    // 5. Verify both UserMessageAccepted (with reply_context) and PendingReplyResolved were emitted.
    let mut saw_user_ev = false;
    let mut saw_resolved_ev = false;
    while let Ok(Ok(env)) = tokio::time::timeout(Duration::from_millis(120), ev_rx.recv()).await {
        match env.event {
            DaemonEvent::UserMessageAccepted {
                message_id,
                reply_context: Some(rc),
                ..
            } if message_id == reply_msg_id && rc.project_id.as_deref() == Some("hazy-trade") => {
                saw_user_ev = true;
            }
            DaemonEvent::PendingReplyResolved { message_id, .. } if message_id == pending_msg_id => {
                saw_resolved_ev = true;
            }
            _ => {}
        }
    }
    assert!(saw_user_ev, "expected UserMessageAccepted with enriched reply_context");
    assert!(saw_resolved_ev, "expected PendingReplyResolved for targeted pending reply");

    rt.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn wi8_late_worker_success_and_failure_fenced_after_release_and_same_harness_reassignment() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use anvil_categorizer::{
        CategorizerEvent, ProjectFloorTrigger, ProjectOrganizeRequest, ProjectOrganizerOutput,
        ProjectStackOrganizer,
    };
    use anvil_runtime::AnvilRuntimeOverrides;
    use anvil_projects::{
        HarnessKind, LeaseAccess, LeaseState, NewWorkItem, Project, ProjectId, ProjectRegistry,
        StackLease, ThreadStatus, TrackedThread, WorkItemStatus, WorkerId, WorkspaceBinding,
    };
    use anvil_workers::{
        CanonicalThreadEvent, DispatchMode, ExternalSessionSummary, HarnessCapabilities,
        RawHarnessEmit, ThreadSnapshot, WorkerHarnessAdapter, WorkspaceCheckResult,
        WorkspaceEvidence,
    };
    use async_trait::async_trait;
    use tokio::sync::broadcast;

    struct FencingMockAdapter {
        worker_id: WorkerId,
        harness: HarnessKind,
        ev_tx: broadcast::Sender<CanonicalThreadEvent>,
        raw_tx: broadcast::Sender<RawHarnessEmit>,
        live_thread_id: Arc<Mutex<String>>,
        dispatched_prompts: Arc<Mutex<Vec<String>>>,
        delta_drains: Arc<AtomicUsize>,
    }

    impl FencingMockAdapter {
        fn new(harness: HarnessKind, initial_tid: &str) -> Self {
            let (ev_tx, _) = broadcast::channel(64);
            let (raw_tx, _) = broadcast::channel(64);
            Self {
                worker_id: WorkerId::local(),
                harness,
                ev_tx,
                raw_tx,
                live_thread_id: Arc::new(Mutex::new(initial_tid.to_string())),
                dispatched_prompts: Arc::new(Mutex::new(Vec::new())),
                delta_drains: Arc::new(AtomicUsize::new(0)),
            }
        }
    }

    #[async_trait]
    impl WorkerHarnessAdapter for FencingMockAdapter {
        fn worker_id(&self) -> &WorkerId {
            &self.worker_id
        }
        fn harness_kind(&self) -> HarnessKind {
            self.harness
        }
        fn capabilities(&self) -> HarnessCapabilities {
            HarnessCapabilities {
                harness_kind: self.harness,
                transport: "mock".into(),
                contract_injection: "mock".into(),
                native_follow_up_queue: false,
                supports_mid_turn_steer: true,
                native_plan_stream: false,
                side_thread_strategy: "mock".into(),
                default_model: "mock-model".into(),
                persist_external_sessions: None,
            }
        }
        fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent> {
            self.ev_tx.subscribe()
        }
        fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit> {
            self.raw_tx.subscribe()
        }
        async fn verify_workspace(&self, _path: &str) -> anvil_workers::Result<WorkspaceCheckResult> {
            Ok(WorkspaceCheckResult {
                exists: true,
                is_git_repo: true,
                default_branch: Some("master".into()),
                git_remote: None,
            })
        }
        async fn init_git_workspace(&self, path: &str) -> anvil_workers::Result<WorkspaceBinding> {
            Ok(WorkspaceBinding::on_worker(self.worker_id.clone(), path).with_git_verified(true))
        }
        async fn sync_stack_contract(
            &self,
            _project_id: &ProjectId,
            _contract_markdown: &str,
        ) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn configure_launch_scope(
            &self,
            _project_id: &ProjectId,
            _scope: anvil_workers::BuilderLaunchScope,
        ) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn inspect_workspace_diff(
            &self,
            workspace_path: &str,
        ) -> anvil_workers::Result<WorkspaceEvidence> {
            Ok(WorkspaceEvidence {
                workspace_path: workspace_path.to_string(),
                exists: true,
                is_git_repo: true,
                branch: Some("master".into()),
                head_commit: Some("cafebabe0001".into()),
                status_short: " M src/fencing.rs".into(),
                diff_stat: " src/fencing.rs | 12 ++++++".into(),
                changed_files: vec!["src/fencing.rs".into()],
                recent_commits: vec!["cafebabe0001 Add fencing".into()],
                worktrees: Vec::new(),
            })
        }
        async fn consult_side_thread(
            &self,
            _binding: &WorkspaceBinding,
            _model: &str,
            _question: &str,
        ) -> anvil_workers::Result<String> {
            Ok(String::new())
        }
        async fn discover_external_sessions(
            &self,
            _project_id: &ProjectId,
            _binding: &WorkspaceBinding,
            _max_sessions: usize,
        ) -> anvil_workers::Result<Vec<ExternalSessionSummary>> {
            Ok(Vec::new())
        }
        async fn ensure_managed_thread(
            &self,
            project_id: &ProjectId,
            binding: &WorkspaceBinding,
            model: &str,
        ) -> anvil_workers::Result<TrackedThread> {
            let tid = self.live_thread_id.lock().unwrap().clone();
            let mut t = TrackedThread::new_managed(
                tid,
                project_id.clone(),
                self.worker_id.clone(),
                self.harness,
                &binding.path,
                model,
            );
            t.effective_permissions = Some(anvil_projects::EffectiveLaunchPermissions {
                requested_access: LeaseAccess::ReadWrite,
                effective_access: LeaseAccess::ReadWrite,
                sandbox_mode: "workspace-write".into(),
                permission_mode: "workspace-write".into(),
                enforced_allowed_tools: Vec::new(),
                enforced_disallowed_tools: Vec::new(),
                enforced_context_policy: anvil_projects::ContextPolicy::Strict,
                enforced_owned_paths: Vec::new(),
                enforced_by_worker_id: self.worker_id.to_string(),
                acknowledged_at: chrono::Utc::now(),
            });
            Ok(t)
        }
        async fn dispatch(
            &self,
            _project_id: &ProjectId,
            _mode: DispatchMode,
            prompt: &str,
        ) -> anvil_workers::Result<String> {
            self.dispatched_prompts
                .lock()
                .unwrap()
                .push(prompt.to_string());
            Ok("dispatched_now".into())
        }
        async fn abort(&self, _project_id: &ProjectId) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn clear_queue(&self, _project_id: &ProjectId) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn shutdown_project(&self, _project_id: &ProjectId) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn thread_snapshot(
            &self,
            project_id: &ProjectId,
        ) -> anvil_workers::Result<Option<ThreadSnapshot>> {
            let tid = self.live_thread_id.lock().unwrap().clone();
            Ok(Some(ThreadSnapshot {
                project_id: project_id.clone(),
                thread_id: tid,
                worker_id: self.worker_id.clone(),
                harness_kind: self.harness,
                session_ref: "/tmp/fence-repo".into(),
                model: "mock-model".into(),
                requested_model: None,
                is_busy: true,
                active_tool: None,
                active_turn_id: Some("turn-b".into()),
                provider_backoff: None,
                paired_state: None,
                rolling_summary: "B actively working".into(),
                effective_permissions: None,
                pending_steering: 0,
                pending_follow_up: 0,
                tool_calls_since_start: 0,
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                last_reasoning_summary: None,
                last_assistant_text: None,
                updated_at: chrono::Utc::now(),
            }))
        }
        async fn take_delta_since_last_check(
            &self,
            project_id: &ProjectId,
        ) -> anvil_workers::Result<Option<(String, ThreadSnapshot)>> {
            self.delta_drains.fetch_add(1, Ordering::SeqCst);
            let snap = self.thread_snapshot(project_id).await?.unwrap();
            Ok(Some(("B live delta".into(), snap)))
        }
    }

    struct CountingOrganizer {
        pm_triggers: Arc<AtomicUsize>,
    }
    #[async_trait]
    impl ProjectStackOrganizer for CountingOrganizer {
        async fn organize(
            &self,
            _req: ProjectOrganizeRequest,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<ProjectOrganizerOutput> {
            Ok(ProjectOrganizerOutput {
                summary: "ok".into(),
                model: Some("mock-pm".into()),
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                uncached_input_tokens: 0,
                context_report_json: None,
                tool_calls_executed: 0,
                mutated_stack: false,
                published_to_outbound: false,
                accepted_receipt_hint: None,
            })
        }
        async fn handle_trigger(
            &self,
            _trigger: ProjectFloorTrigger,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<Option<ProjectOrganizerOutput>> {
            self.pm_triggers.fetch_add(1, Ordering::SeqCst);
            Ok(None)
        }
    }

    let dir = temp_dir("wi8_fenced_late_events");
    let pm_triggers = Arc::new(AtomicUsize::new(0));
    let rt = AnvilRuntime::start_with_overrides(
        test_config(Some(dir.clone()), "node-fence"),
        AnvilRuntimeOverrides {
            organizer: Some(Arc::new(CountingOrganizer {
                pm_triggers: Arc::clone(&pm_triggers),
            })),
            ..Default::default()
        },
    )
    .await
    .expect("start runtime");

    let codex_adapter = Arc::new(FencingMockAdapter::new(HarnessKind::Codex, "thr-b"));
    let codex_ev_tx = codex_adapter.ev_tx.clone();
    let codex_prompts = Arc::clone(&codex_adapter.dispatched_prompts);
    let codex_drains = Arc::clone(&codex_adapter.delta_drains);
    rt.workers().register(codex_adapter).await;

    let claude_adapter = Arc::new(FencingMockAdapter::new(HarnessKind::Claude, "thr-b-claude"));
    let claude_ev_tx = claude_adapter.ev_tx.clone();
    rt.workers().register(claude_adapter).await;

    let pid = ProjectId::new("fence-lab");
    let mut proj = Project::new(pid.clone(), "Fence Lab");
    proj.properties.preferred_harness = HarnessKind::Codex;
    proj.properties.preferred_model = "mock-model".into();
    proj.properties.git_repo = anvil_projects::PropertyState::Acquired(
        WorkspaceBinding::on_worker(WorkerId::local(), "/tmp/fence-repo").with_git_verified(true),
    );
    rt.registry().register_project(proj).await.unwrap();

    let w1 = rt
        .registry()
        .enqueue(&pid, NewWorkItem::new("Primary Task", "Implement fencing"))
        .await
        .unwrap();
    let w2 = rt
        .registry()
        .enqueue(
            &pid,
            NewWorkItem::new("Follow-up Task", "Run verification")
                .with_depends_on(vec![w1.id.clone()]),
        )
        .await
        .unwrap();
    rt.registry()
        .sync_work_status(&pid, &w1.id, WorkItemStatus::Active, None)
        .await
        .unwrap();

    // 1. Worker A claims w1 under Codex (`lease-a`, `thr-a`), then is explicitly released.
    let mut lease_a = StackLease::new(
        "lease-a",
        pid.clone(),
        "thr-a",
        WorkerId::local(),
        HarnessKind::Codex,
        1,
        vec![w1.id.clone()],
    );
    rt.registry().upsert_lease(lease_a.clone()).await.unwrap();
    lease_a.state = LeaseState::Released;
    lease_a.updated_at = chrono::Utc::now();
    rt.registry().upsert_lease(lease_a).await.unwrap();

    // 2. Reassign w1 to Worker B REUSING THE SAME HARNESS (Codex) with `lease-b` / `thr-b`.
    let lease_b = StackLease::new(
        "lease-b",
        pid.clone(),
        "thr-b",
        WorkerId::local(),
        HarnessKind::Codex,
        2,
        vec![w1.id.clone()],
    );
    rt.registry().upsert_lease(lease_b).await.unwrap();
    rt.registry()
        .update_work_assignment(
            &pid,
            &w1.id,
            Some("node-fence".into()),
            Some("thr-b".into()),
            Some("codex".into()),
            Vec::new(),
        )
        .await
        .unwrap();
    let mut thread_b = TrackedThread::new_managed(
        "thr-b",
        pid.clone(),
        WorkerId::new("node-fence"),
        HarnessKind::Codex,
        "/tmp/fence-repo",
        "mock-model",
    );
    thread_b.status = ThreadStatus::Busy;
    rt.registry().upsert_thread(thread_b).await.unwrap();

    // 3. Deliver delayed A success AND delayed A failure on the reused Codex harness!
    let _ = codex_ev_tx.send(CanonicalThreadEvent::AgentSettled {
        project_id: pid.clone(),
        thread_id: "thr-a".into(),
        aborted: false,
        last_assistant_text: Some("Stale A claims completion!".into()),
    });
    let _ = codex_ev_tx.send(CanonicalThreadEvent::Error {
        project_id: pid.clone(),
        thread_id: "thr-a".into(),
        message: "Stale A runtime crash!".into(),
    });
    tokio::time::sleep(Duration::from_millis(200)).await;

    // 4. Assert B's lease, work status, queued follow-up, live delta, and Busy thread are UNTOUCHED!
    let active_leases = rt.registry().list_active_leases(&pid).await.unwrap();
    assert_eq!(active_leases.len(), 1);
    assert_eq!(active_leases[0].lease_id, "lease-b");
    assert_eq!(active_leases[0].thread_id, "thr-b");
    assert_eq!(active_leases[0].state, LeaseState::Active);

    let w1_mid = rt.registry().get_work_item(&pid, &w1.id).await.unwrap().unwrap();
    let w2_mid = rt.registry().get_work_item(&pid, &w2.id).await.unwrap().unwrap();
    assert_eq!(w1_mid.status, WorkItemStatus::Active);
    assert_eq!(w1_mid.assigned_thread_id.as_deref(), Some("thr-b"));
    assert!(w1_mid.result_summary.is_none());
    assert_eq!(w2_mid.status, WorkItemStatus::Queued);

    let threads_mid = rt.registry().list_threads(&pid).await.unwrap();
    let thr_b_mid = threads_mid
        .iter()
        .find(|t| t.thread_id == "thr-b")
        .expect("thr-b must exist");
    assert_eq!(
        thr_b_mid.status,
        ThreadStatus::Busy,
        "stale A events must not clobber B's Busy thread status"
    );
    assert_eq!(
        codex_drains.load(Ordering::SeqCst),
        0,
        "stale A events must not drain B's live worker delta"
    );
    assert!(
        codex_prompts.lock().unwrap().is_empty(),
        "stale A settlement must not trigger fast-dispatch of w2"
    );
    assert_eq!(
        pm_triggers.load(Ordering::SeqCst),
        0,
        "stale A events must not wake PM"
    );

    // 5. Now B completes normally on the reused Codex harness -> w1 completes & w2 dispatches!
    let _ = codex_ev_tx.send(CanonicalThreadEvent::AgentSettled {
        project_id: pid.clone(),
        thread_id: "thr-b".into(),
        aborted: false,
        last_assistant_text: Some("B implemented and verified wi-1 cleanly.".into()),
    });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        if !codex_prompts.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(
        codex_prompts.lock().unwrap().len(),
        1,
        "B's legitimate completion must fast-dispatch w2"
    );
    let w1_done = rt.registry().get_work_item(&pid, &w1.id).await.unwrap().unwrap();
    let w2_active = rt.registry().get_work_item(&pid, &w2.id).await.unwrap().unwrap();
    assert_eq!(w1_done.status, WorkItemStatus::Completed);
    assert_eq!(
        w1_done.result_summary.as_deref(),
        Some("B implemented and verified wi-1 cleanly.")
    );
    assert_eq!(w2_active.status, WorkItemStatus::Active);

    let all_leases = rt.registry().list_leases(&pid, 16).await.unwrap();
    assert!(
        all_leases
            .iter()
            .any(|l| l.lease_id == "lease-b" && l.state == LeaseState::Released),
        "lease-b must be Released after B completes"
    );

    // 6. Cross-harness reassignment check: release Codex lease on w2, reassign to Claude (`thr-b-claude`),
    //    deliver stale Codex success/failure -> Claude lease & w2 stay untouched!
    for mut l in rt.registry().list_active_leases(&pid).await.unwrap() {
        l.state = LeaseState::Released;
        l.updated_at = chrono::Utc::now();
        rt.registry().upsert_lease(l).await.unwrap();
    }
    let claude_lease = StackLease::new(
        "lease-b-claude",
        pid.clone(),
        "thr-b-claude",
        WorkerId::local(),
        HarnessKind::Claude,
        5,
        vec![w2.id.clone()],
    );
    rt.registry().upsert_lease(claude_lease).await.unwrap();
    rt.registry()
        .update_work_assignment(
            &pid,
            &w2.id,
            Some("node-fence".into()),
            Some("thr-b-claude".into()),
            Some("claude".into()),
            Vec::new(),
        )
        .await
        .unwrap();

    // Deliver stale Codex events for the just-released `thr-b`.
    let _ = codex_ev_tx.send(CanonicalThreadEvent::AgentSettled {
        project_id: pid.clone(),
        thread_id: "thr-b".into(),
        aborted: false,
        last_assistant_text: Some("Stale Codex completion on w2".into()),
    });
    let _ = codex_ev_tx.send(CanonicalThreadEvent::Error {
        project_id: pid.clone(),
        thread_id: "thr-b".into(),
        message: "Stale Codex error on w2".into(),
    });
    tokio::time::sleep(Duration::from_millis(200)).await;

    let active_after_cross = rt.registry().list_active_leases(&pid).await.unwrap();
    assert_eq!(active_after_cross.len(), 1);
    assert_eq!(active_after_cross[0].lease_id, "lease-b-claude");
    assert_eq!(active_after_cross[0].state, LeaseState::Active);
    let w2_after_cross = rt.registry().get_work_item(&pid, &w2.id).await.unwrap().unwrap();
    assert_eq!(w2_after_cross.status, WorkItemStatus::Active);
    assert_eq!(pm_triggers.load(Ordering::SeqCst), 0);

    // Keep claude_ev_tx alive until shutdown.
    drop(claude_ev_tx);
    rt.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn quota_strategist_qa_pass_runs_human_trier_docks_at_pm_and_reconciles_when_queued() {
    verify_qa_wake(false, false).await;
}

#[tokio::test]
async fn wi71_automatic_goal_wake_pins_gemini_then_codex_despite_claude_headroom() {
    verify_qa_wake(true, false).await;
    verify_qa_wake(true, true).await;
}

async fn verify_qa_wake(guarded: bool, gemini_exhausted: bool) {
    use anvil_categorizer::{
        CategorizerEvent, HumanTrierAgent, HumanTrierOutput, HumanTrierRequest,
        ProjectFloorTrigger, ProjectOrganizeRequest, ProjectOrganizerOutput, ProjectStackOrganizer,
    };
    use anvil_projects::{NewWorkItem, Project, ProjectId, ProjectRegistry, ProjectSignalSourceKind};
    use anvil_protocol::{
        ClientRequest, ClientRequestFrame, GlobalGoalDto, GlobalGoalKind, GlobalGoalStatus,
        GoalAutonomyMode, GoalDispatchStatus, QuotaDispatchMode, QuotaEntropyPosture,
    };
    use async_trait::async_trait;
    use std::sync::{Arc, Mutex};
    use tokio::sync::broadcast;

    struct RecordingPm {
        docked: Arc<Mutex<Vec<(String, ProjectSignalSourceKind, String)>>>,
    }
    #[async_trait]
    impl ProjectStackOrganizer for RecordingPm {
        async fn organize(
            &self,
            _req: ProjectOrganizeRequest,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<ProjectOrganizerOutput> {
            Ok(ProjectOrganizerOutput {
                summary: "ok".into(),
                mutated_stack: false,
                tool_calls_executed: 0,
                model: None,
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                uncached_input_tokens: 0,
                context_report_json: None,
                published_to_outbound: false,
                accepted_receipt_hint: None,
            })
        }

        async fn handle_trigger(
            &self,
            trigger: ProjectFloorTrigger,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<Option<ProjectOrganizerOutput>> {
            if let ProjectFloorTrigger::InternalSignal { project_id, signal } = trigger {
                self.docked.lock().unwrap().push((
                    project_id.to_string(),
                    signal.source_kind,
                    signal.summary.clone(),
                ));
            }
            Ok(None)
        }
    }

    struct CapturingQaTrier {
        rt_holder: Arc<Mutex<Option<AnvilRuntime>>>,
        captured: Arc<Mutex<Vec<(Option<String>, Option<String>, Option<String>, String)>>>,
    }
    #[async_trait]
    impl HumanTrierAgent for CapturingQaTrier {
        fn model_name(&self) -> Option<&str> {
            Some("stub-qa-trier")
        }
        async fn handle(
            &self,
            req: HumanTrierRequest,
            _events: Option<&broadcast::Sender<CategorizerEvent>>,
        ) -> anvil_categorizer::Result<HumanTrierOutput> {
            self.captured.lock().unwrap().push((
                req.project_id.clone(),
                req.harness_override.clone(),
                req.model_override.clone(),
                req.directive.clone(),
            ));
            let pid_str = req.project_id.clone().unwrap_or_else(|| "world-economy".into());
            let maybe_rt = self.rt_holder.lock().unwrap().clone();
            if let Some(rt) = maybe_rt {
                let _ = rt
                    .execute_request(
                        ClientRequestFrame {
                            request_id: "fire-qa-pkt".into(),
                            idempotency_key: None,
                            request: ClientRequest::FireProjectSignal {
                                project_id: pid_str.clone(),
                                source_kind: "human_trier".into(),
                                source_id: "qa-pkt-1".into(),
                                summary: Some("QA pass found 3D globe filter overlap.".into()),
                                profile_id: None,
                            },
                        },
                        true,
                    )
                    .await;
            }
            Ok(HumanTrierOutput {
                content: "QA pass completed and delivered report to PM.".into(),
                verdict: "issues_found".into(),
                target_project_id: Some(pid_str),
                packet_deployed: true,
                packet_id: Some("qa-pkt-1".into()),
                observations: Vec::new(),
                steps_taken: Vec::new(),
                model: Some("stub-qa-trier".into()),
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                tool_calls_executed: 3,
                incomplete_output: false,
                completed_work_ids: Vec::new(),
            })
        }
    }

    let dir = temp_dir("quota-strategist-qa-pass");
    let docked = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::new(Mutex::new(Vec::new()));
    let rt_holder: Arc<Mutex<Option<AnvilRuntime>>> = Arc::new(Mutex::new(None));

    let overrides = anvil_runtime::AnvilRuntimeOverrides {
        local_subscription_quotas: Some(Arc::new([
            weekly_quota("google-ai-ultra", "agy", "gemini-weekly", if gemini_exhausted { 0.0 } else { 85.0 }),
            weekly_quota("openai-codex", "codex", "codex-weekly", 85.0),
            weekly_quota("anthropic-claude", "claude", "claude-weekly", 99.0),
        ])),
        organizer: Some(Arc::new(RecordingPm {
            docked: Arc::clone(&docked),
        })),
        human_trier: Some(Arc::new(CapturingQaTrier {
            rt_holder: Arc::clone(&rt_holder),
            captured: Arc::clone(&captured),
        })),
        ..Default::default()
    };
    let rt = AnvilRuntime::start_with_overrides(test_config(Some(dir.clone()), "node-qs-qa"), overrides)
        .await
        .expect("start runtime");
    *rt_holder.lock().unwrap() = Some(rt.clone());

    if guarded {
        rt.registry()
            .upsert_composable_context(anvil_tools::ComposableContext::new(
                anvil_projects::model_routing::POLICY_ID,
                "QA routing",
                anvil_tools::ContextKind::Guardrail,
                "Gemini first",
            ))
            .await
            .unwrap();
    }
    let pid = ProjectId::new("world-economy");
    rt.registry()
        .register_project(Project::new(pid.clone(), "World Economy"))
        .await
        .unwrap();
    // Queue a coding work item so `queued_count == 1` — QA passes MUST still proceed cleanly!
    rt.registry()
        .enqueue(
            &pid,
            NewWorkItem::new("Pending ingestion wave", "Ingest next registry batch")
                .with_priority(10),
        )
        .await
        .unwrap();

    let goal = rt
        .upsert_global_goal(GlobalGoalDto {
            id: "goal-qa-e2e".into(),
            title: "Continuous QA & Research".into(),
            description: "Run live QA passes and domain research.".into(),
            kind: GlobalGoalKind::Evergreen,
            status: GlobalGoalStatus::Active,
            priority: 20,
            target_projects: vec!["world-economy".into()],
            excluded_projects: Vec::new(),
            preferred_providers: Vec::new(),
            preferred_harnesses: Vec::new(),
            autonomy: GoalAutonomyMode::Immediate,
            trigger: None,
            cooldown_secs: 600,
            last_dispatched_at: None,
            dispatch_count: 0,
            completed_count: 0,
            vetoed_count: 0,
            progress_notes: Vec::new(),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        })
        .unwrap();

    let dispatched = rt
        .stage_quota_dispatch(
            goal.id.clone(),
            "world-economy".into(),
            "Explore 3D globe filter interactions".into(),
            "Test filter toggles, zoom transitions, and country tooltips end-to-end.".into(),
            if guarded { "anthropic-claude" } else { "google-ai-ultra" }.into(),
            None,
            if guarded { "claude" } else { "agy" }.into(),
            Some(if guarded { "claude-opus-5-6" } else { "gemini-4-neon-high" }.into()),
            "Late-week cram on unlimited research/QA project".into(),
            Some(60),
            QuotaDispatchMode::QaPass,
            Some("human-trier".into()),
            Some(QuotaEntropyPosture::Liberal),
        )
        .await
        .expect("stage & execute QA pass immediately even with queued coding work");

    assert_eq!(dispatched.dispatch_mode, QuotaDispatchMode::QaPass);
    assert_eq!(dispatched.remaining_percent_at_plan, Some(85.0));
    assert_eq!(
        dispatched.target_agent_profile_id.as_deref(),
        Some("human-trier")
    );
    assert_eq!(dispatched.entropy_posture, Some(QuotaEntropyPosture::Liberal));

    // Wait for async agent_wake_rx -> HumanTrier -> PM Docking Pad -> reconciliation!
    for _ in 0..40 {
        let cur = rt.store().get_goal_dispatch(&dispatched.id).unwrap().unwrap();
        if cur.status == GoalDispatchStatus::Completed && !docked.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let cap = captured.lock().unwrap().clone();
    assert_eq!(cap.len(), 1, "Human Trier must have executed directly");
    assert_eq!(cap[0].0.as_deref(), Some("world-economy"));
    let (pool, harness, model) = if gemini_exhausted {
        ("openai-codex", "codex", "gpt-6.3-astra:xhigh")
    } else if guarded {
        ("google-ai-ultra", "agy", "gemini-4-hydrogen")
    } else {
        ("google-ai-ultra", "agy", "gemini-4-neon-high")
    };
    assert_eq!(dispatched.provider, pool);
    assert_eq!(dispatched.required_harness, harness);
    assert_eq!(dispatched.required_model.as_deref(), Some(model));
    assert_eq!(cap[0].1.as_deref(), Some(harness));
    assert_eq!(cap[0].2.as_deref(), Some(model));
    assert!(
        !cap[0].3.contains("remaining_percent") && !cap[0].3.contains("reserve_floor"),
        "Human Trier prompt must stay quota-math-free: {}",
        cap[0].3
    );

    let pm_packets = docked.lock().unwrap().clone();
    assert!(
        pm_packets
            .iter()
            .any(|(p, k, s)| p == "world-economy"
                && *k == ProjectSignalSourceKind::HumanTrier
                && s.contains("3D globe filter overlap")),
        "QA results must be delivered to PM Docking Pad so PM can act or ask: {pm_packets:?}"
    );

    let final_disp = rt.store().get_goal_dispatch(&dispatched.id).unwrap().unwrap();
    assert_eq!(final_disp.status, GoalDispatchStatus::Completed);
    assert_eq!(final_disp.pm_outcome.as_deref(), Some("qa_delivered_to_pm"));

    let updated_goal = rt.get_global_goal(&goal.id).unwrap().unwrap();
    assert_eq!(updated_goal.completed_count, 1);

    rt.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn flag_partition_divergence_never_freezes_leader_and_deduplicates_follower_backups() {
    use anvil_protocol::{ClusterHealthState, NodeId, ReconciliationStrategy};

    // 1. Leader node: stale follower divergence check MUST NOT freeze the Leader or write backups.
    let dir_leader = temp_dir("div-race-leader");
    let leader_cfg = test_config(Some(dir_leader.clone()), "leader-wsl");
    let leader = AnvilRuntime::start(leader_cfg).await.expect("start leader");
    assert!(leader.leadership().is_leader());
    assert!(leader.leadership().is_writable_leader());

    let _ = leader
        .flag_partition_divergence(
            1,
            10,
            NodeId::new("old-leader"),
            1,
            5,
            "stale follower check".into(),
        )
        .await
        .unwrap();
    assert!(
        leader.leadership().pending_reconciliation().is_none(),
        "stale divergence flag must never freeze an active Leader"
    );
    assert_eq!(
        leader.leadership().cluster_health(),
        ClusterHealthState::Healthy
    );
    assert!(leader.leadership().is_writable_leader());
    assert!(
        leader.list_profiles().await.unwrap().snapshots.is_empty(),
        "ignored stale divergence check on Leader must not export a backup snapshot"
    );
    leader.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_leader);

    // 2. Follower node: concurrent + repeated divergence flags for the same (term, seq) create ONLY 1 backup!
    let dir_follower = temp_dir("div-race-follower");
    let mut follower_cfg = test_config(Some(dir_follower.clone()), "follower-arch");
    follower_cfg.static_peers = vec!["http://127.0.0.1:19999".to_string()];
    let follower = AnvilRuntime::start(follower_cfg)
        .await
        .expect("start follower");
    assert!(!follower.leadership().is_leader());

    let (s1, s2, s3) = tokio::join!(
        follower.flag_partition_divergence(
            2,
            42,
            NodeId::new("leader-node"),
            3,
            40,
            "diverged at 42".into()
        ),
        follower.flag_partition_divergence(
            2,
            42,
            NodeId::new("leader-node"),
            3,
            40,
            "diverged at 42".into()
        ),
        follower.flag_partition_divergence(
            2,
            42,
            NodeId::new("leader-node"),
            3,
            40,
            "diverged at 42".into()
        ),
    );
    let (s1, s2, s3) = (s1.unwrap(), s2.unwrap(), s3.unwrap());
    assert!(follower.leadership().pending_reconciliation().is_some());
    assert_eq!(s1.local_seq, 42);
    assert_eq!(s2.local_seq, 42);
    assert_eq!(s3.local_seq, 42);
    let snaps_after_concurrent = follower.list_profiles().await.unwrap().snapshots;
    assert_eq!(
        snaps_after_concurrent.len(),
        1,
        "concurrent divergence flags must only create 1 backup snapshot, got {}",
        snaps_after_concurrent.len()
    );
    let first_backup_id = snaps_after_concurrent[0].id.clone();

    // Clear and re-flag the exact same (term=2, seq=42) -> must reuse existing backup without duplicating!
    follower
        .reconcile_cluster(ReconciliationStrategy::Acknowledge)
        .await
        .expect("ack");
    let s4 = follower
        .flag_partition_divergence(
            2,
            42,
            NodeId::new("leader-node"),
            3,
            40,
            "diverged at 42 again".into(),
        )
        .await
        .unwrap();
    assert_eq!(
        s4.recovery_snapshot_id.as_deref(),
        Some(first_backup_id.as_str()),
        "re-flagging identical (term, seq) must reuse the existing auto-backup"
    );
    assert_eq!(
        follower.list_profiles().await.unwrap().snapshots.len(),
        1
    );

    follower.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_follower);
}

#[tokio::test]
async fn phase2_skipped_wake_releases_goal_dispatch_without_incrementing_completed_count() {
    use anvil_categorizer::{
        AgentWakeRequest, CategorizerEvent, ProjectFloorTrigger, ProjectOrganizeRequest,
        ProjectOrganizerOutput, ProjectStackOrganizer, WakeOutcome,
    };
    use anvil_projects::{AgentProfile, Project, ProjectId, ProjectRegistry};
    use anvil_protocol::{
        GlobalGoalDto, GlobalGoalKind, GlobalGoalStatus, GoalAutonomyMode, GoalDispatchStatus,
        QuotaDispatchMode,
    };
    use async_trait::async_trait;
    use std::sync::Arc;
    use tokio::sync::broadcast;

    struct SkippingOrganizer;
    #[async_trait]
    impl ProjectStackOrganizer for SkippingOrganizer {
        async fn organize(
            &self,
            _req: ProjectOrganizeRequest,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<ProjectOrganizerOutput> {
            Ok(ProjectOrganizerOutput {
                summary: "ok".into(),
                model: None,
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                uncached_input_tokens: 0,
                tool_calls_executed: 0,
                mutated_stack: false,
                published_to_outbound: false,
                accepted_receipt_hint: None,
                context_report_json: None,
            })
        }
        async fn handle_trigger(
            &self,
            _trigger: ProjectFloorTrigger,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<Option<ProjectOrganizerOutput>> {
            Ok(None)
        }
        async fn wake_shared_agent_outcome(
            &self,
            req: AgentWakeRequest,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<WakeOutcome> {
            Ok(WakeOutcome::Skipped(format!(
                "project `{}` is paused",
                req.project_id
            )))
        }
    }

    let dir = temp_dir("p2-skipped-wake");
    let overrides = anvil_runtime::AnvilRuntimeOverrides {
        organizer: Some(Arc::new(SkippingOrganizer)),
        ..Default::default()
    };
    let rt = AnvilRuntime::start_with_overrides(test_config(Some(dir.clone()), "node-p2-skip"), overrides)
        .await
        .expect("start runtime");

    let pid = ProjectId::new("paused-proj");
    rt.registry()
        .register_project(Project::new(pid.clone(), "Paused Proj"))
        .await
        .unwrap();
    rt.registry()
        .upsert_agent_profile(AgentProfile::new_global(
            "code-auditor",
            "Code Auditor",
            "Audit",
            "Audit code.",
        ))
        .await
        .unwrap();

    let goal = rt
        .upsert_global_goal(GlobalGoalDto {
            id: "goal-skip".into(),
            title: "Skip Goal".into(),
            description: "Check skipped wake failure".into(),
            kind: GlobalGoalKind::Evergreen,
            status: GlobalGoalStatus::Active,
            priority: 10,
            target_projects: vec!["paused-proj".into()],
            excluded_projects: Vec::new(),
            preferred_providers: Vec::new(),
            preferred_harnesses: Vec::new(),
            autonomy: GoalAutonomyMode::Immediate,
            trigger: None,
            cooldown_secs: 60,
            last_dispatched_at: None,
            dispatch_count: 0,
            completed_count: 0,
            vetoed_count: 0,
            progress_notes: Vec::new(),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        })
        .unwrap();

    let disp = rt
        .stage_quota_dispatch(
            goal.id.clone(),
            "paused-proj".into(),
            "Audit paused project".into(),
            "Audit".into(),
            "openai-codex".into(),
            None,
            "codex".into(),
            None,
            "test".into(),
            Some(60),
            QuotaDispatchMode::SpecialistRun,
            Some("code-auditor".into()),
            None,
        )
        .await
        .expect("stage dispatch");

    for _ in 0..40 {
        let cur = rt.store().get_goal_dispatch(&disp.id).unwrap().unwrap();
        if cur.status != GoalDispatchStatus::Dispatched {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let final_disp = rt.store().get_goal_dispatch(&disp.id).unwrap().unwrap();
    assert_eq!(
        final_disp.status,
        GoalDispatchStatus::Skipped,
        "a skipped wake must release the slot silently without counting as completed"
    );
    assert_eq!(final_disp.pm_outcome.as_deref(), Some("agent_wake_skipped"));
    let updated_goal = rt.get_global_goal(&goal.id).unwrap().unwrap();
    assert_eq!(
        updated_goal.completed_count, 0,
        "skipped wake MUST NOT increment goal.completed_count"
    );

    rt.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn phase2_missing_human_trier_fails_goal_dispatch_and_docks_pm_error() {
    use anvil_categorizer::{
        CategorizerEvent, ProjectFloorTrigger, ProjectOrganizeRequest, ProjectOrganizerOutput,
        ProjectStackOrganizer,
    };
    use anvil_projects::{Project, ProjectId, ProjectRegistry, ProjectSignalSourceKind};
    use anvil_protocol::{
        GlobalGoalDto, GlobalGoalKind, GlobalGoalStatus, GoalAutonomyMode, GoalDispatchStatus,
        QuotaDispatchMode,
    };
    use async_trait::async_trait;
    use std::sync::{Arc, Mutex};
    use tokio::sync::broadcast;

    struct DockCaptureOrg {
        docked: Arc<Mutex<Vec<(String, ProjectSignalSourceKind, String, String)>>>,
    }
    #[async_trait]
    impl ProjectStackOrganizer for DockCaptureOrg {
        async fn organize(
            &self,
            _req: ProjectOrganizeRequest,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<ProjectOrganizerOutput> {
            Ok(ProjectOrganizerOutput {
                summary: "ok".into(),
                model: None,
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                uncached_input_tokens: 0,
                tool_calls_executed: 0,
                mutated_stack: false,
                published_to_outbound: false,
                accepted_receipt_hint: None,
                context_report_json: None,
            })
        }
        async fn handle_trigger(
            &self,
            trigger: ProjectFloorTrigger,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<Option<ProjectOrganizerOutput>> {
            if let ProjectFloorTrigger::InternalSignal { project_id, signal } = trigger {
                self.docked.lock().unwrap().push((
                    project_id.to_string(),
                    signal.source_kind,
                    signal.trigger_reason.clone(),
                    signal.summary.clone(),
                ));
            }
            Ok(None)
        }
    }

    let dir = temp_dir("p2-missing-trier");
    let docked = Arc::new(Mutex::new(Vec::new()));
    let overrides = anvil_runtime::AnvilRuntimeOverrides {
        organizer: Some(Arc::new(DockCaptureOrg {
            docked: Arc::clone(&docked),
        })),
        // Intentionally leave `human_trier: None` with `enable_live_llm: false` so
        // `rt.resolve_human_trier_agent()` returns `None`!
        ..Default::default()
    };
    let rt = AnvilRuntime::start_with_overrides(test_config(Some(dir.clone()), "node-p2-notrier"), overrides)
        .await
        .expect("start runtime");

    let pid = ProjectId::new("trier-missing-proj");
    rt.registry()
        .register_project(Project::new(pid.clone(), "Trier Missing"))
        .await
        .unwrap();

    let goal = rt
        .upsert_global_goal(GlobalGoalDto {
            id: "goal-notrier".into(),
            title: "QA Goal".into(),
            description: "QA pass".into(),
            kind: GlobalGoalKind::Evergreen,
            status: GlobalGoalStatus::Active,
            priority: 10,
            target_projects: vec!["trier-missing-proj".into()],
            excluded_projects: Vec::new(),
            preferred_providers: Vec::new(),
            preferred_harnesses: Vec::new(),
            autonomy: GoalAutonomyMode::Immediate,
            trigger: None,
            cooldown_secs: 60,
            last_dispatched_at: None,
            dispatch_count: 0,
            completed_count: 0,
            vetoed_count: 0,
            progress_notes: Vec::new(),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        })
        .unwrap();

    let disp = rt
        .stage_quota_dispatch(
            goal.id.clone(),
            "trier-missing-proj".into(),
            "Run QA".into(),
            "QA".into(),
            "google-ai-ultra".into(),
            None,
            "agy".into(),
            None,
            "test".into(),
            Some(60),
            QuotaDispatchMode::QaPass,
            Some("human-trier".into()),
            None,
        )
        .await
        .expect("stage dispatch");

    for _ in 0..40 {
        let cur = rt.store().get_goal_dispatch(&disp.id).unwrap().unwrap();
        if cur.status != GoalDispatchStatus::Dispatched && !docked.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let final_disp = rt.store().get_goal_dispatch(&disp.id).unwrap().unwrap();
    assert_eq!(
        final_disp.status,
        GoalDispatchStatus::Failed,
        "missing Human Trier MUST mark GoalDispatch Failed instead of stranding in Dispatched"
    );
    assert_eq!(
        final_disp.pm_outcome.as_deref(),
        Some("human_trier_unavailable")
    );
    let pkts = docked.lock().unwrap().clone();
    assert!(
        pkts.iter().any(|(p, k, r, _)| {
            p == "trier-missing-proj"
                && *k == ProjectSignalSourceKind::HumanTrier
                && r == "human_trier:unavailable"
        }),
        "missing Human Trier MUST dock an unavailable error packet to PM, got: {pkts:?}"
    );

    rt.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn phase2_quota_strategist_specialist_failure_fails_dispatch_and_docks_pm_error() {
    use anvil_categorizer::{
        AgentWakeRequest, CategorizerError, CategorizerEvent, ProjectFloorTrigger,
        ProjectOrganizeRequest, ProjectOrganizerOutput, ProjectStackOrganizer, WakeOutcome,
    };
    use anvil_projects::{
        AgentProfile, Project, ProjectId, ProjectRegistry, ProjectSignalSourceKind,
    };
    use anvil_protocol::{
        GlobalGoalDto, GlobalGoalKind, GlobalGoalStatus, GoalAutonomyMode, GoalDispatchStatus,
        QuotaDispatchMode,
    };
    use async_trait::async_trait;
    use std::sync::{Arc, Mutex};
    use tokio::sync::broadcast;

    fn specialist_error() -> String {
        format!(
            "simulated specialist crash\n{}\nroot cause: missing tool",
            "🧰".repeat(4500)
        )
    }
    struct FailingSpecialistOrg {
        docked: Arc<Mutex<Vec<(String, ProjectSignalSourceKind, String, String)>>>,
    }
    #[async_trait]
    impl ProjectStackOrganizer for FailingSpecialistOrg {
        async fn organize(
            &self,
            _req: ProjectOrganizeRequest,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<ProjectOrganizerOutput> {
            Ok(ProjectOrganizerOutput {
                summary: "ok".into(),
                model: None,
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                uncached_input_tokens: 0,
                tool_calls_executed: 0,
                mutated_stack: false,
                published_to_outbound: false,
                accepted_receipt_hint: None,
                context_report_json: None,
            })
        }
        async fn handle_trigger(
            &self,
            trigger: ProjectFloorTrigger,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<Option<ProjectOrganizerOutput>> {
            if let ProjectFloorTrigger::InternalSignal { project_id, signal } = trigger {
                self.docked.lock().unwrap().push((
                    project_id.to_string(),
                    signal.source_kind,
                    signal.trigger_reason.clone(),
                    signal.summary.clone(),
                ));
            }
            Ok(None)
        }
        async fn wake_shared_agent_outcome(
            &self,
            _req: AgentWakeRequest,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<WakeOutcome> {
            Err(CategorizerError::Other(specialist_error()))
        }
    }

    let dir = temp_dir("p2-qs-spec-err");
    let docked = Arc::new(Mutex::new(Vec::new()));
    let overrides = anvil_runtime::AnvilRuntimeOverrides {
        organizer: Some(Arc::new(FailingSpecialistOrg {
            docked: Arc::clone(&docked),
        })),
        ..Default::default()
    };
    let rt = AnvilRuntime::start_with_overrides(test_config(Some(dir.clone()), "node-p2-specerr"), overrides)
        .await
        .expect("start runtime");

    let pid = ProjectId::new("spec-err-proj");
    rt.registry()
        .register_project(Project::new(pid.clone(), "Spec Err"))
        .await
        .unwrap();
    rt.registry()
        .upsert_agent_profile(AgentProfile::new_global(
            "code-auditor",
            "Code Auditor",
            "Audit",
            "Audit code.",
        ))
        .await
        .unwrap();

    let goal = rt
        .upsert_global_goal(GlobalGoalDto {
            id: "goal-specerr".into(),
            title: "Spec Goal".into(),
            description: "Spec audit".into(),
            kind: GlobalGoalKind::Evergreen,
            status: GlobalGoalStatus::Active,
            priority: 10,
            target_projects: vec!["spec-err-proj".into()],
            excluded_projects: Vec::new(),
            preferred_providers: Vec::new(),
            preferred_harnesses: Vec::new(),
            autonomy: GoalAutonomyMode::Immediate,
            trigger: None,
            cooldown_secs: 60,
            last_dispatched_at: None,
            dispatch_count: 0,
            completed_count: 0,
            vetoed_count: 0,
            progress_notes: Vec::new(),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        })
        .unwrap();

    let disp = rt
        .stage_quota_dispatch(
            goal.id.clone(),
            "spec-err-proj".into(),
            "Run Specialist".into(),
            "Audit".into(),
            "openai-codex".into(),
            None,
            "codex".into(),
            None,
            "test".into(),
            Some(60),
            QuotaDispatchMode::SpecialistRun,
            Some("code-auditor".into()),
            None,
        )
        .await
        .expect("stage dispatch");

    for _ in 0..40 {
        let cur = rt.store().get_goal_dispatch(&disp.id).unwrap().unwrap();
        if cur.status != GoalDispatchStatus::Dispatched && !docked.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let final_disp = rt.store().get_goal_dispatch(&disp.id).unwrap().unwrap();
    assert_eq!(final_disp.status, GoalDispatchStatus::Failed);
    assert_eq!(final_disp.pm_outcome.as_deref(), Some("specialist_failed"));
    assert_eq!(final_disp.resolution_note, Some(specialist_error()));
    let pkts = docked.lock().unwrap().clone();
    assert!(
        pkts.iter().any(|(p, k, r, s)| {
            p == "spec-err-proj"
                && *k == ProjectSignalSourceKind::Agent
                && r == "specialist:error"
                && s.contains("simulated specialist crash")
        }),
        "Quota Strategist specialist failure MUST dock an error packet to PM, got: {pkts:?}"
    );

    rt.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn phase2_agent_hall_task_tracker_aborts_tasks_on_demotion_and_shutdown() {
    use anvil_categorizer::{CategorizerEvent, HumanTrierAgent, HumanTrierOutput, HumanTrierRequest};
    use anvil_projects::{Project, ProjectId};
    use anvil_protocol::{DaemonWireFrame, EventCursor, NodeId, NodePlatform, PeerHeartbeatRequest};
    use async_trait::async_trait;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::broadcast;

    struct BlockingTrier {
        started: Arc<AtomicBool>,
        dropped: Arc<AtomicBool>,
    }
    #[async_trait]
    impl HumanTrierAgent for BlockingTrier {
        async fn handle(
            &self,
            _req: HumanTrierRequest,
            _events: Option<&broadcast::Sender<CategorizerEvent>>,
        ) -> anvil_categorizer::Result<HumanTrierOutput> {
            struct DropSentinel(Arc<AtomicBool>);
            impl Drop for DropSentinel {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::SeqCst);
                }
            }
            let _guard = DropSentinel(Arc::clone(&self.dropped));
            self.started.store(true, Ordering::SeqCst);
            std::future::pending::<()>().await;
            unreachable!()
        }
    }

    // 1. Demotion to Follower aborts tracked `InvokeAgentProfile` tasks immediately.
    let dir1 = temp_dir("p2-track-demote");
    let started1 = Arc::new(AtomicBool::new(false));
    let dropped1 = Arc::new(AtomicBool::new(false));
    let rt1 = AnvilRuntime::start_with_overrides(
        test_config(Some(dir1.clone()), "node-demote"),
        anvil_runtime::AnvilRuntimeOverrides {
            human_trier: Some(Arc::new(BlockingTrier {
                started: Arc::clone(&started1),
                dropped: Arc::clone(&dropped1),
            })),
            ..Default::default()
        },
    )
    .await
    .expect("start rt1");
    rt1.registry()
        .register_project(Project::new(ProjectId::new("track-proj"), "Track"))
        .await
        .unwrap();

    let resp = rt1
        .execute_request(
            ClientRequestFrame {
                request_id: "inv-1".into(),
                idempotency_key: None,
                request: ClientRequest::InvokeAgentProfile {
                    project_id: "track-proj".into(),
                    profile_id: "human-trier".into(),
                    directive: Some("Run QA".into()),
                    harness_override: None,
                    model_override: None,
                    target_url: None,
                    launch_hint: None,
                    target_node: None,
                },
            },
            true,
        )
        .await;
    assert!(
        matches!(resp, DaemonWireFrame::Response { ok: true, .. }),
        "InvokeAgentProfile failed: {resp:?}"
    );

    for _ in 0..40 {
        if started1.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(started1.load(Ordering::SeqCst), "tracked task should start");
    assert!(rt1.active_agent_hall_task_count() >= 1);

    // Demote rt1 to Follower via higher-term heartbeat from another leader.
    let higher_term = rt1.leadership().current_term().saturating_add(5);
    let (_hb_resp, changed) = rt1.leadership().handle_heartbeat(
        PeerHeartbeatRequest {
            term: higher_term,
            leader_id: NodeId::new("other-leader"),
            leader_label: "other-leader".into(),
            leader_addr: "http://127.0.0.1:19991".into(),
            head_cursor: EventCursor::new(higher_term, 100),
            known_peers: Vec::new(),
            leader_harnesses: Vec::new(),
            mesh_provider: None,
            leader_platform: NodePlatform::default(),
            state_epoch: 0,
            quorum_size: 1,
            lease_duration_ms: 4000,
            leader_build: None,
            staged_releases: Vec::new(),
            auto_update_enabled: None,
        },
        rt1.head_cursor(),
        None,
    );
    assert!(changed);
    assert!(!rt1.leadership().is_writable_leader());
    rt1.notify_leadership_changed().await;

    for _ in 0..40 {
        if dropped1.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        dropped1.load(Ordering::SeqCst),
        "leadership demotion MUST abort tracked Agent Hall tasks"
    );
    assert_eq!(rt1.active_agent_hall_task_count(), 0);
    rt1.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir1);

    // 2. Daemon shutdown aborts tracked tasks immediately.
    let dir2 = temp_dir("p2-track-shutdown");
    let started2 = Arc::new(AtomicBool::new(false));
    let dropped2 = Arc::new(AtomicBool::new(false));
    let rt2 = AnvilRuntime::start_with_overrides(
        test_config(Some(dir2.clone()), "node-shut"),
        anvil_runtime::AnvilRuntimeOverrides {
            human_trier: Some(Arc::new(BlockingTrier {
                started: Arc::clone(&started2),
                dropped: Arc::clone(&dropped2),
            })),
            ..Default::default()
        },
    )
    .await
    .expect("start rt2");
    rt2.registry()
        .register_project(Project::new(ProjectId::new("track-proj-2"), "Track 2"))
        .await
        .unwrap();

    let resp2 = rt2
        .execute_request(
            ClientRequestFrame {
                request_id: "inv-2".into(),
                idempotency_key: None,
                request: ClientRequest::InvokeAgentProfile {
                    project_id: "track-proj-2".into(),
                    profile_id: "human-trier".into(),
                    directive: Some("Run QA".into()),
                    harness_override: None,
                    model_override: None,
                    target_url: None,
                    launch_hint: None,
                    target_node: None,
                },
            },
            true,
        )
        .await;
    assert!(
        matches!(resp2, DaemonWireFrame::Response { ok: true, .. }),
        "InvokeAgentProfile failed: {resp2:?}"
    );

    for _ in 0..40 {
        if started2.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(started2.load(Ordering::SeqCst));
    rt2.shutdown().await;

    for _ in 0..40 {
        if dropped2.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        dropped2.load(Ordering::SeqCst),
        "daemon shutdown MUST abort tracked Agent Hall tasks"
    );
    assert_eq!(rt2.active_agent_hall_task_count(), 0);
    let _ = std::fs::remove_dir_all(&dir2);
}

#[tokio::test]
async fn fenced_work_rejects_operator_mutations_until_confirmed_resume() {
    use anvil_projects::{
        HarnessKind, LeaseState, NewWorkItem, Project, ProjectId, StackLease, ThreadStatus,
        TrackedThread, WorkItemStatus, WorkerId,
    };
    let rt = AnvilRuntime::start(test_config(None, "fenced"))
        .await
        .unwrap();
    let reg = rt.registry();
    let pid = ProjectId::new("source");
    let dest = ProjectId::new("destination");
    reg.register_project(Project::new(pid.clone(), "Source"))
        .await
        .unwrap();
    reg.register_project(Project::new(dest.clone(), "Destination"))
        .await
        .unwrap();
    let item = reg.enqueue(&pid, NewWorkItem::new("A", "A")).await.unwrap();
    reg.sync_work_status(&pid, &item.id, WorkItemStatus::Active, None)
        .await
        .unwrap();
    reg.set_builder_paused(&pid, true).await.unwrap();
    let mut thread = TrackedThread::new_managed(
        "owner",
        pid.clone(),
        WorkerId::local(),
        HarnessKind::Codex,
        "s",
        "model",
    );
    thread.status = ThreadStatus::Busy;
    thread.active_work_ids.push(item.id.clone());
    reg.upsert_thread(thread).await.unwrap();
    let mut lease = StackLease::new(
        "lease",
        pid.clone(),
        "owner",
        WorkerId::local(),
        HarnessKind::Codex,
        1,
        vec![item.id.clone()],
    );
    lease.state = LeaseState::Fenced;
    reg.upsert_lease(lease).await.unwrap();
    for request in [
        ClientRequest::CompleteWork {
            project_id: pid.to_string(),
            work_item_id: None,
            summary: "done".into(),
        },
        ClientRequest::FailWork {
            project_id: pid.to_string(),
            work_item_id: None,
            reason: "failed".into(),
        },
        ClientRequest::CancelWork {
            project_id: pid.to_string(),
            work_item_id: None,
            reason: "cancel".into(),
        },
        ClientRequest::RerouteWork {
            from_project_id: pid.to_string(),
            to_project_id: dest.to_string(),
            work_item_id: None,
            reason: None,
        },
    ] {
        let response = rt
            .execute_request(
                ClientRequestFrame {
                    request_id: Uuid::new_v4().to_string(),
                    idempotency_key: None,
                    request,
                },
                true,
            )
            .await;
        assert!(matches!(
            response,
            DaemonWireFrame::Response { ok: false, .. }
        ));
        assert_eq!(
            reg.get_work_item(&pid, &item.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            WorkItemStatus::Active
        );
        assert!(reg.project_stack(&dest).await.unwrap().is_idle());
    }
    rt.execute_intervention(anvil_protocol::InterventionActionDto::ResumeAgent {
        project_id: pid.to_string(),
        harness: Some("codex".into()),
        thread_id: None,
    })
    .await
    .unwrap();
    assert!(reg.list_active_leases(&pid).await.unwrap().is_empty());
    assert_eq!(
        reg.list_threads(&pid).await.unwrap()[0].status,
        ThreadStatus::Idle
    );
    assert_eq!(reg.project_stack(&pid).await.unwrap().queued[0].id, item.id);

    // Implicit cancel must resolve the queued top, including a reserved claim before activation.
    reg.upsert_lease(StackLease::new(
        "reserved",
        pid.clone(),
        "reserved",
        WorkerId::local(),
        HarnessKind::Codex,
        2,
        vec![item.id.clone()],
    ))
    .await
    .unwrap();
    rt.execute_request(
        ClientRequestFrame {
            request_id: Uuid::new_v4().to_string(),
            idempotency_key: None,
            request: ClientRequest::CancelWork {
                project_id: pid.to_string(),
                work_item_id: None,
                reason: "cancel reservation".into(),
            },
        },
        true,
    )
    .await;
    assert!(reg.list_active_leases(&pid).await.unwrap().is_empty());
    assert_eq!(
        reg.get_work_item(&pid, &item.id)
            .await
            .unwrap()
            .unwrap()
            .status,
        WorkItemStatus::Cancelled
    );
    rt.shutdown().await;
}

#[tokio::test]
async fn wi102_h2_h4_h5_h6_m3_l1_agent_hall_dispatch_delete_validation_wire_errors_and_oneshot_skip() {
    use std::sync::{Arc, Mutex};
    use tokio::sync::broadcast;
    use anvil_categorizer::ProjectFloorTrigger;
    use anvil_projects::{
        AgentKind, AgentOrigin, AgentProfile, AgentTrigger, Project, ProjectAgentTuning, ProjectId,
        ProjectRegistry, ProjectSignalPacket, ScheduleTarget, ScheduledTask,
    };
    use anvil_protocol::{
        BrowserBackendKind, BrowserHandoffInput, BrowserHandoffSessionDto, BrowserHandoffStatus,
        DaemonEvent, WireErrorCode,
    };

    // --- Part A (H-2): Closed `agent_wake_tx` (`project_organizer == None`) MUST fail closed
    //     on `InvokeAgentProfile` instead of returning `ok: true { dispatched: true }`. ---
    let dir_closed = temp_dir("wi102-h2-closed-wake");
    let rt_closed = AnvilRuntime::start_with_overrides(
        test_config(Some(dir_closed.clone()), "node-closed"),
        anvil_runtime::AnvilRuntimeOverrides::default(),
    )
    .await
    .expect("start closed-wake runtime");
    let pid_c = ProjectId::new("closed-proj");
    rt_closed
        .registry()
        .register_project(Project::new(pid_c.clone(), "Closed Proj"))
        .await
        .unwrap();
    rt_closed
        .registry()
        .upsert_agent_profile(AgentProfile::new_global(
            "scout",
            "Scout",
            "Read-only scout",
            "Inspect codebase.",
        ))
        .await
        .unwrap();

    let closed_resp = rt_closed
        .execute_request(
            ClientRequestFrame {
                request_id: "inv-closed".into(),
                idempotency_key: None,
                request: ClientRequest::InvokeAgentProfile {
                    project_id: pid_c.to_string(),
                    profile_id: "scout".into(),
                    directive: Some("Run check".into()),
                    harness_override: None,
                    model_override: None,
                    target_url: None,
                    launch_hint: None,
                    target_node: None,
                },
            },
            true,
        )
        .await;
    match closed_resp {
        DaemonWireFrame::Response {
            ok: false,
            error: Some(err),
            ..
        } => {
            assert_eq!(err.code, WireErrorCode::Internal);
            assert!(
                err.message.contains("agent wake runner is unavailable"),
                "unexpected message: {}",
                err.message
            );
        }
        other => panic!("H-2: closed agent_wake_tx must fail closed, got {other:?}"),
    }
    rt_closed.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_closed);

    // --- Part B (H-2, H-4, H-5, H-6, M-3, L-1): Runtime with active organizer ---
    #[derive(Clone)]
    struct Wi102TestOrganizer {
        ran_wakes: Arc<Mutex<Vec<String>>>,
        force_skip_profile: Arc<Mutex<Option<String>>>,
    }
    #[async_trait::async_trait]
    impl anvil_categorizer::ProjectStackOrganizer for Wi102TestOrganizer {
        async fn organize(
            &self,
            _req: anvil_categorizer::ProjectOrganizeRequest,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<anvil_categorizer::CategorizerEvent>,
        ) -> anvil_categorizer::Result<anvil_categorizer::ProjectOrganizerOutput> {
            Ok(anvil_categorizer::ProjectOrganizerOutput {
                summary: "ok".into(),
                model: None,
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                uncached_input_tokens: 0,
                tool_calls_executed: 0,
                mutated_stack: false,
                published_to_outbound: false,
                accepted_receipt_hint: None,
                context_report_json: None,
            })
        }
        async fn handle_trigger(
            &self,
            _trigger: ProjectFloorTrigger,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<anvil_categorizer::CategorizerEvent>,
        ) -> anvil_categorizer::Result<Option<anvil_categorizer::ProjectOrganizerOutput>> {
            Ok(None)
        }
        async fn wake_shared_agent(
            &self,
            req: anvil_categorizer::AgentWakeRequest,
            registry: &ProjectRegistry,
            events: &broadcast::Sender<anvil_categorizer::CategorizerEvent>,
        ) -> anvil_categorizer::Result<Option<ProjectSignalPacket>> {
            self.wake_shared_agent_outcome(req, registry, events)
                .await
                .map(anvil_categorizer::WakeOutcome::into_packet)
        }
        async fn wake_shared_agent_outcome(
            &self,
            req: anvil_categorizer::AgentWakeRequest,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<anvil_categorizer::CategorizerEvent>,
        ) -> anvil_categorizer::Result<anvil_categorizer::WakeOutcome> {
            if self
                .force_skip_profile
                .lock()
                .unwrap()
                .as_deref()
                == Some(req.profile_id.as_str())
            {
                return Ok(anvil_categorizer::WakeOutcome::Skipped(format!(
                    "forced skip for `{}`",
                    req.profile_id
                )));
            }
            self.ran_wakes
                .lock()
                .unwrap()
                .push(format!("{}:{}:{}", req.project_id, req.profile_id, req.trigger_reason));
            Ok(anvil_categorizer::WakeOutcome::QuietNoop)
        }
    }

    let dir = temp_dir("wi102-full-phase2");
    let ran_wakes = Arc::new(Mutex::new(Vec::new()));
    let force_skip_profile = Arc::new(Mutex::new(None));
    let rt = AnvilRuntime::start_with_overrides(
        test_config(Some(dir.clone()), "node-wi102"),
        anvil_runtime::AnvilRuntimeOverrides {
            organizer: Some(Arc::new(Wi102TestOrganizer {
                ran_wakes: Arc::clone(&ran_wakes),
                force_skip_profile: Arc::clone(&force_skip_profile),
            })),
            ..Default::default()
        },
    )
    .await
    .expect("start wi102 runtime");
    let mut ev_rx = rt.subscribe();

    let proj_a = ProjectId::new("proj-a");
    let proj_b = ProjectId::new("proj-b");
    rt.registry()
        .register_project(Project::new(proj_a.clone(), "Proj A"))
        .await
        .unwrap();
    rt.registry()
        .register_project(Project::new(proj_b.clone(), "Proj B"))
        .await
        .unwrap();
    rt.registry().ensure_builtin_agent_profiles().await.unwrap();

    // --- H-4: Project-scoped DeleteAgentProfile guards ---
    let op_bound_a = AgentProfile::new_global("op-bound-a", "Op A", "Desc", "Instr")
        .with_origin(AgentOrigin::Operator, None)
        .with_bound_projects(["proj-a"]);
    rt.registry().upsert_agent_profile(op_bound_a).await.unwrap();

    let pm_fleet = AgentProfile::new_global("pm-fleet", "PM Fleet", "Desc", "Instr")
        .with_origin(AgentOrigin::ProjectManager, None);
    rt.registry().upsert_agent_profile(pm_fleet).await.unwrap();

    let pm_other = AgentProfile::new_global("pm-only-b", "PM B", "Desc", "Instr")
        .with_origin(AgentOrigin::ProjectManager, Some("proj-b".into()))
        .with_bound_projects(["proj-b"]);
    rt.registry().upsert_agent_profile(pm_other).await.unwrap();

    let pm_multi = AgentProfile::new_global("pm-multi", "PM Multi", "Desc", "Instr")
        .with_origin(AgentOrigin::ProjectManager, Some("proj-a".into()))
        .with_bound_projects(["proj-a", "proj-b"]);
    rt.registry().upsert_agent_profile(pm_multi).await.unwrap();

    let pm_solo_a = AgentProfile::new_global("pm-solo-a", "PM Solo A", "Desc", "Instr")
        .with_origin(AgentOrigin::ProjectManager, Some("proj-a".into()))
        .with_bound_projects(["proj-a"]);
    rt.registry().upsert_agent_profile(pm_solo_a).await.unwrap();

    let exec = |req: ClientRequest| {
        let rt = rt.clone();
        async move {
            rt.execute_request(
                ClientRequestFrame {
                    request_id: Uuid::new_v4().to_string(),
                    idempotency_key: None,
                    request: req,
                },
                true,
            )
            .await
        }
    };

    // 1. Project-scoped delete rejects `[BUILTIN]` (even via sanitization variant), `[OPERATOR]`,
    //    fleet-wide PM, and other-project PM with `Conflict`.
    for (pid_str, prof_str) in [
        ("proj-a", "human-trier"),
        ("proj-a", "Human Trier"),
        ("*", "human-trier"),
        ("proj-a", "op-bound-a"),
        ("proj-a", "pm-fleet"),
        ("proj-a", "pm-only-b"),
    ] {
        let resp = exec(ClientRequest::DeleteAgentProfile {
            project_id: pid_str.into(),
            profile_id: prof_str.into(),
        })
        .await;
        match resp {
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => assert_eq!(
                err.code,
                WireErrorCode::Conflict,
                "H-4 expected Conflict deleting ({pid_str}, {prof_str}), got {err:?}"
            ),
            other => panic!("H-4 expected error deleting ({pid_str}, {prof_str}), got {other:?}"),
        }
    }
    assert!(rt.registry().get_global_agent_profile_raw("human-trier").await.unwrap().is_some());
    assert!(rt.registry().get_global_agent_profile_raw("op-bound-a").await.unwrap().is_some());
    assert!(rt.registry().get_global_agent_profile_raw("pm-fleet").await.unwrap().is_some());
    assert!(rt.registry().get_global_agent_profile_raw("pm-only-b").await.unwrap().is_some());

    // 2. Multi-project PM profile: deleting from `proj-a` unbinds `proj-a` and preserves `proj-b`!
    let multi_del = exec(ClientRequest::DeleteAgentProfile {
        project_id: "proj-a".into(),
        profile_id: "pm-multi".into(),
    })
    .await;
    match multi_del {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::Json(val)),
            ..
        } => {
            assert_eq!(val["deleted"], true);
            assert_eq!(val["unbound"], true);
        }
        other => panic!("expected unbind response, got {other:?}"),
    }
    let multi_after = rt
        .registry()
        .get_global_agent_profile_raw("pm-multi")
        .await
        .unwrap()
        .expect("multi-project global profile must NOT be deleted cluster-wide");
    assert_eq!(multi_after.bound_projects, vec!["proj-b".to_string()]);

    // 3. Exclusively bound single-project PM profile deletes cleanly from `"*"`.
    let solo_del = exec(ClientRequest::DeleteAgentProfile {
        project_id: "proj-a".into(),
        profile_id: "pm-solo-a".into(),
    })
    .await;
    assert!(matches!(solo_del, DaemonWireFrame::Response { ok: true, .. }));
    assert!(rt.registry().get_global_agent_profile_raw("pm-solo-a").await.unwrap().is_none());

    // 4. Operator global delete (`project_id == "*"`) deletes `[OPERATOR]` profile cleanly.
    let op_global_del = exec(ClientRequest::DeleteAgentProfile {
        project_id: "*".into(),
        profile_id: "op-bound-a".into(),
    })
    .await;
    assert!(matches!(op_global_del, DaemonWireFrame::Response { ok: true, .. }));
    assert!(rt.registry().get_global_agent_profile_raw("op-bound-a").await.unwrap().is_none());

    // --- H-5 & L-1: UpsertAgentProfile, InvokeAgentProfile, FireProjectSignal, UpsertScheduledTask ---
    for bad_id in ["", "!!!"] {
        let mut p = AgentProfile::new_global("placeholder", "Bad", "Desc", "Instr");
        p.id = bad_id.into();
        let resp = exec(ClientRequest::UpsertAgentProfile {
            profile: serde_json::to_value(&p).unwrap(),
        })
        .await;
        assert!(
            matches!(
                resp,
                DaemonWireFrame::Response {
                    ok: false,
                    error: Some(ref e),
                    ..
                } if e.code == WireErrorCode::InvalidRequest
            ),
            "H-5: UpsertAgentProfile with id `{bad_id}` must return InvalidRequest, got {resp:?}"
        );
    }
    assert!(rt.registry().get_global_agent_profile_raw("agent").await.unwrap().is_none());

    let bad_tools = AgentProfile::new_global("bad-tools-rpc", "Bad Tools", "Desc", "Instr")
        .with_allowed_tools(["shell_exec"]);
    let bad_tools_resp = exec(ClientRequest::UpsertAgentProfile {
        profile: serde_json::to_value(&bad_tools).unwrap(),
    })
    .await;
    assert!(matches!(
        bad_tools_resp,
        DaemonWireFrame::Response {
            ok: false,
            error: Some(ref e),
            ..
        } if e.code == WireErrorCode::InvalidRequest
    ));

    // L-1 ordering: even while globally paused, empty project_id/profile_id & bogus harness_override
    // return `InvalidRequest` (400) rather than `Conflict` (409) from `admit_agent_hall()`.
    rt.pause_all(Some("test pause".into()), Some("test".into()), false)
        .await
        .unwrap();
    let empty_id_paused = exec(ClientRequest::InvokeAgentProfile {
        project_id: "".into(),
        profile_id: "".into(),
        directive: None,
        harness_override: None,
        model_override: None,
        target_url: None,
        launch_hint: None,
        target_node: None,
    })
    .await;
    assert!(
        matches!(
            empty_id_paused,
            DaemonWireFrame::Response {
                ok: false,
                error: Some(ref e),
                ..
            } if e.code == WireErrorCode::InvalidRequest
        ),
        "L-1: empty IDs must return InvalidRequest BEFORE admit_agent_hall() pause check, got {empty_id_paused:?}"
    );
    let bogus_harness_paused = exec(ClientRequest::InvokeAgentProfile {
        project_id: "proj-a".into(),
        profile_id: "pm-fleet".into(),
        directive: None,
        harness_override: Some("bogus-cli".into()),
        model_override: None,
        target_url: None,
        launch_hint: None,
        target_node: None,
    })
    .await;
    assert!(matches!(
        bogus_harness_paused,
        DaemonWireFrame::Response {
            ok: false,
            error: Some(ref e),
            ..
        } if e.code == WireErrorCode::InvalidRequest
    ));
    let ext_prod_resp = exec(ClientRequest::InvokeAgentProfile {
        project_id: "proj-a".into(),
        profile_id: "videographer".into(),
        directive: None,
        harness_override: Some("codex".into()),
        model_override: None,
        target_url: None,
        launch_hint: None,
        target_node: None,
    })
    .await;
    assert!(
        matches!(
            ext_prod_resp,
            DaemonWireFrame::Response {
                ok: false,
                error: Some(ref e),
                ..
            } if e.code == WireErrorCode::InvalidRequest
                && e.message.contains("only supports native")
        ),
        "H-5: external harness on ArtifactProducer must return InvalidRequest, got {ext_prod_resp:?}"
    );

    rt.resume_all().await.unwrap();

    // H-2: Manual `InvokeAgentProfile` for Specialist executes on `builder_paused == true` project!
    rt.registry().set_builder_paused(&proj_a, true).await.unwrap();
    let paused_manual_resp = exec(ClientRequest::InvokeAgentProfile {
        project_id: "proj-a".into(),
        profile_id: "pm-fleet".into(),
        directive: Some("Run while paused".into()),
        harness_override: None,
        model_override: None,
        target_url: None,
        launch_hint: None,
        target_node: None,
    })
    .await;
    assert!(matches!(paused_manual_resp, DaemonWireFrame::Response { ok: true, .. }));
    let mut saw_manual_wake = false;
    for _ in 0..40 {
        if ran_wakes
            .lock()
            .unwrap()
            .iter()
            .any(|s| s == "proj-a:pm-fleet:operator_manual_run")
        {
            saw_manual_wake = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        saw_manual_wake,
        "H-2: manual InvokeAgentProfile specialist must run on builder_paused project"
    );
    rt.registry().set_builder_paused(&proj_a, false).await.unwrap();

    // H-5: FireProjectSignal validation
    assert!(matches!(
        exec(ClientRequest::FireProjectSignal {
            project_id: "ghost-proj".into(),
            source_kind: "listener".into(),
            source_id: "s1".into(),
            summary: None,
            profile_id: None,
        })
        .await,
        DaemonWireFrame::Response {
            ok: false,
            error: Some(ref e),
            ..
        } if e.code == WireErrorCode::NotFound
    ));
    assert!(matches!(
        exec(ClientRequest::FireProjectSignal {
            project_id: "proj-a".into(),
            source_kind: "listener".into(),
            source_id: "   ".into(),
            summary: None,
            profile_id: None,
        })
        .await,
        DaemonWireFrame::Response {
            ok: false,
            error: Some(ref e),
            ..
        } if e.code == WireErrorCode::InvalidRequest
    ));
    assert!(matches!(
        exec(ClientRequest::FireProjectSignal {
            project_id: "proj-a".into(),
            source_kind: "bogus_kind".into(),
            source_id: "s1".into(),
            summary: None,
            profile_id: None,
        })
        .await,
        DaemonWireFrame::Response {
            ok: false,
            error: Some(ref e),
            ..
        } if e.code == WireErrorCode::InvalidRequest
    ));
    assert!(matches!(
        exec(ClientRequest::FireProjectSignal {
            project_id: "proj-a".into(),
            source_kind: "agent".into(),
            source_id: "s1".into(),
            summary: None,
            profile_id: Some("missing-profile".into()),
        })
        .await,
        DaemonWireFrame::Response {
            ok: false,
            error: Some(ref e),
            ..
        } if e.code == WireErrorCode::NotFound
    ));

    // H-5: UpsertScheduledTask validates unknown project, unknown RunAgent profile, invalid harness.
    let bad_proj_sched = ScheduledTask::new_one_shot(
        "ghost-proj",
        "Bad Proj",
        "Ping",
        60,
        ScheduleTarget::PingProject,
    );
    assert!(matches!(
        exec(ClientRequest::UpsertScheduledTask {
            task: serde_json::to_value(&bad_proj_sched).unwrap(),
        })
        .await,
        DaemonWireFrame::Response {
            ok: false,
            error: Some(ref e),
            ..
        } if e.code == WireErrorCode::NotFound
    ));
    let bad_prof_sched = ScheduledTask::new_one_shot(
        "proj-a",
        "Bad Prof",
        "Run",
        60,
        ScheduleTarget::RunAgent {
            profile_id: "nonexistent-prof".into(),
            target_url: None,
            launch_hint: None,
            target_node: None,
        },
    );
    assert!(matches!(
        exec(ClientRequest::UpsertScheduledTask {
            task: serde_json::to_value(&bad_prof_sched).unwrap(),
        })
        .await,
        DaemonWireFrame::Response {
            ok: false,
            error: Some(ref e),
            ..
        } if e.code == WireErrorCode::NotFound
    ));
    let mut bad_h_sched = ScheduledTask::new_one_shot(
        "proj-a",
        "Bad H",
        "Ping",
        60,
        ScheduleTarget::PingProject,
    );
    bad_h_sched.required_harness = Some("bogus-cli".into());
    assert!(matches!(
        exec(ClientRequest::UpsertScheduledTask {
            task: serde_json::to_value(&bad_h_sched).unwrap(),
        })
        .await,
        DaemonWireFrame::Response {
            ok: false,
            error: Some(ref e),
            ..
        } if e.code == WireErrorCode::InvalidRequest
    ));

    // --- H-6: Browser handoff 404/409, FireScheduledTask 404/409, ProjectError 404 ---
    assert!(matches!(
        exec(ClientRequest::CaptureBrowserHandoffFrame {
            session_id: "brw-missing".into(),
        })
        .await,
        DaemonWireFrame::Response {
            ok: false,
            error: Some(ref e),
            ..
        } if e.code == WireErrorCode::NotFound
    ));
    assert!(matches!(
        exec(ClientRequest::DispatchBrowserHandoffInput {
            session_id: "brw-missing".into(),
            input: BrowserHandoffInput::Click { x: 10.0, y: 10.0 },
        })
        .await,
        DaemonWireFrame::Response {
            ok: false,
            error: Some(ref e),
            ..
        } if e.code == WireErrorCode::NotFound
    ));
    // Insert a closed handoff session -> Capture/Dispatch must return Conflict (409), NOT Internal (500)!
    let closed_session = BrowserHandoffSessionDto {
        session_id: "brw-closed-1".into(),
        node_id: rt.identity().node_id.clone(),
        node_label: rt.identity().label.clone(),
        project_id: Some("proj-a".into()),
        backend: BrowserBackendKind::BrowserOsNeo,
        title: "Closed login".into(),
        reason: "Already closed".into(),
        target_url: None,
        current_url: None,
        page_title: None,
        oauth_url: None,
        callback_port: None,
        profile: "default".into(),
        cdp_port: None,
        interactive_stream: false,
        status: BrowserHandoffStatus::Closed,
        completion_note: None,
        harness: None,
        auth_provider: None,
        auth_status: None,
        device_code: None,
        auth_error: None,
        verified_at: None,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
    };
    rt.browser().upsert_handoff(closed_session).await;
    assert!(matches!(
        exec(ClientRequest::CaptureBrowserHandoffFrame {
            session_id: "brw-closed-1".into(),
        })
        .await,
        DaemonWireFrame::Response {
            ok: false,
            error: Some(ref e),
            ..
        } if e.code == WireErrorCode::Conflict
    ));
    assert!(matches!(
        exec(ClientRequest::DispatchBrowserHandoffInput {
            session_id: "brw-closed-1".into(),
            input: BrowserHandoffInput::Click { x: 10.0, y: 10.0 },
        })
        .await,
        DaemonWireFrame::Response {
            ok: false,
            error: Some(ref e),
            ..
        } if e.code == WireErrorCode::Conflict
    ));

    // FireScheduledTask on missing task -> NotFound; on paused project -> Conflict.
    assert!(matches!(
        exec(ClientRequest::FireScheduledTask {
            task_id: "sched-does-not-exist".into(),
        })
        .await,
        DaemonWireFrame::Response {
            ok: false,
            error: Some(ref e),
            ..
        } if e.code == WireErrorCode::NotFound
    ));
    // ProjectError -> NotFound via project_err_to_wire on CompleteWork & UpdateProjectContextConfig.
    assert!(matches!(
        exec(ClientRequest::CompleteWork {
            project_id: "proj-a".into(),
            work_item_id: Some("wi-999".into()),
            summary: "Done".into(),
        })
        .await,
        DaemonWireFrame::Response {
            ok: false,
            error: Some(ref e),
            ..
        } if e.code == WireErrorCode::NotFound
    ));
    assert!(matches!(
        exec(ClientRequest::UpdateProjectContextConfig {
            project_id: "ghost-proj".into(),
            default_context_policy: None,
            attached_contexts: None,
            disabled_contexts: None,
            default_skills: None,
            preview_url: None,
            launch_hint: None,
            agent_tunings: None,
        })
        .await,
        DaemonWireFrame::Response {
            ok: false,
            error: Some(ref e),
            ..
        } if e.code == WireErrorCode::NotFound
    ));

    // --- M-3: OneShot RunAgent returning WakeOutcome::Skipped MUST NOT mark OneShot executed ---
    *force_skip_profile.lock().unwrap() = Some("pm-fleet".into());
    let oneshot_task = ScheduledTask::new_one_shot(
        "proj-a",
        "Skipped OneShot",
        "Run skipped agent",
        600,
        ScheduleTarget::RunAgent {
            profile_id: "pm-fleet".into(),
            target_url: None,
            launch_hint: None,
            target_node: None,
        },
    );
    let saved_oneshot = rt
        .registry()
        .upsert_scheduled_task(oneshot_task)
        .await
        .unwrap();
    rt.fire_scheduled_task_now(&saved_oneshot.id, "manual_test")
        .await
        .expect("fire oneshot task");

    let mut saw_skip_event = false;
    for _ in 0..40 {
        while let Ok(env) = ev_rx.try_recv() {
            if let DaemonEvent::SpecialistAgentUpdated {
                profile_id,
                status,
                summary,
                ..
            } = env.event
                && profile_id == "pm-fleet"
                && status == "skipped"
                && summary.contains("forced skip")
            {
                saw_skip_event = true;
            }
        }
        if saw_skip_event {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        saw_skip_event,
        "M-3: WakeOutcome::Skipped must emit SpecialistAgentUpdated with status='skipped'"
    );
    // Allow any asynchronous `Drop` completion task a moment to settle if it were erroneously spawned.
    tokio::time::sleep(Duration::from_millis(120)).await;
    let oneshot_after = rt
        .registry()
        .get_scheduled_task(&saved_oneshot.id)
        .await
        .unwrap()
        .unwrap();
    assert!(
        oneshot_after.in_flight_since.is_some(),
        "M-3: OneShot RunAgent returning WakeOutcome::Skipped must preserve in_flight_since instead of falsely marking executed"
    );

    // Silence unused imports if any variant check changes.
    let _ = (AgentKind::Specialist, AgentTrigger::Manual, ProjectAgentTuning::default());

    rt.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn concurrent_project_question_burst_executes_in_parallel_with_slow_pm_and_preserves_thinking_activity() {
    use std::sync::Arc;

    use anvil_categorizer::{
        BurstCategorizer, CategorizerEvent, ClauseConfidence, ClauseIntent, ClauseSubject,
        CutBurst, CutClause, OutboundComposer, OutboundItem, ProjectOrganizeRequest,
        ProjectOrganizerOutput, ProjectStackOrganizer, ResponseSpeaker, SpeakerOutput,
    };
    use anvil_messages::{MessageBurst, StoredMessage};
    use anvil_projects::{GlobalProjectContext, Project};
    use anvil_protocol::{ChatActivityState, ClientSurface};
    use anvil_runtime::AnvilRuntimeOverrides;
    use tokio::sync::{Notify, broadcast};

    struct ParallelTestCategorizer;

    #[async_trait::async_trait]
    impl BurstCategorizer for ParallelTestCategorizer {
        fn model_name(&self) -> Option<&str> {
            Some("test-cat")
        }

        async fn categorize(
            &self,
            burst: &MessageBurst,
            _history_tail: &[StoredMessage],
            _global_context: &GlobalProjectContext,
        ) -> anvil_categorizer::Result<CutBurst> {
            let text = burst.coalesced_text();
            let msg_ids: Vec<String> = burst.messages.iter().map(|m| m.id.to_string()).collect();
            let clause = if text.to_ascii_lowercase().contains("client dashboard") {
                CutClause {
                    index: 0,
                    subject: ClauseSubject::Project {
                        label: "client-dashboard".into(),
                    },
                    intent: ClauseIntent::Question,
                    confidence: ClauseConfidence::Clear,
                    title: "Client dashboard iOS app question".into(),
                    directive: text,
                    priority: 0,
                    target_work_id: None,
                    source_message_ids: msg_ids,
                    reasoning: "Question targeting client-dashboard".into(),
                    clarification_question: None,
                }
            } else {
                CutClause {
                    index: 0,
                    subject: ClauseSubject::Project {
                        label: "hazy-trade".into(),
                    },
                    intent: ClauseIntent::NewWork,
                    confidence: ClauseConfidence::Clear,
                    title: "Retry Docker test".into(),
                    directive: text,
                    priority: 5,
                    target_work_id: None,
                    source_message_ids: msg_ids,
                    reasoning: "Docker retry targeting hazy-trade".into(),
                    clarification_question: None,
                }
            };
            Ok(CutBurst {
                burst_id: burst.id.clone(),
                clauses: vec![clause],
                model: "test-cat".into(),
                input_tokens: 10,
                output_tokens: 5,
                cached_input_tokens: 0,
            })
        }
    }

    struct BlockingRuntimePm {
        entered: Arc<Notify>,
        release: Arc<Notify>,
    }

    #[async_trait::async_trait]
    impl ProjectStackOrganizer for BlockingRuntimePm {
        fn model_name(&self) -> Option<&str> {
            Some("test-pm")
        }

        async fn organize(
            &self,
            req: ProjectOrganizeRequest,
            _registry: &anvil_projects::ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<ProjectOrganizerOutput> {
            self.entered.notify_waiters();
            self.release.notified().await;
            Ok(ProjectOrganizerOutput {
                summary: format!("hazy-trade PM completed: {}", req.title),
                mutated_stack: false,
                tool_calls_executed: 1,
                model: Some("test-pm".into()),
                input_tokens: 10,
                output_tokens: 5,
                cached_input_tokens: 0,
                uncached_input_tokens: 10,
                context_report_json: None,
                published_to_outbound: false,
                accepted_receipt_hint: None,
            })
        }
    }

    struct FastRuntimeSpeaker;

    #[async_trait::async_trait]
    impl ResponseSpeaker for FastRuntimeSpeaker {
        fn model_name(&self) -> Option<&str> {
            Some("test-qa")
        }

        async fn answer_general(
            &self,
            q: &str,
            _ctx: &GlobalProjectContext,
            _hist: &[StoredMessage],
        ) -> anvil_categorizer::Result<SpeakerOutput> {
            Ok(SpeakerOutput {
                content: q.to_string(),
                model: Some("test-qa".into()),
                input_tokens: 5,
                output_tokens: 5,
                cached_input_tokens: 0,
            })
        }

        async fn answer_project_question(
            &self,
            project_id: &str,
            _ctx: &str,
            _question: &str,
            _hist: &[StoredMessage],
        ) -> anvil_categorizer::Result<SpeakerOutput> {
            Ok(SpeakerOutput {
                content: format!("Yes, {project_id} has a SwiftUI iOS app in apps/ios."),
                model: Some("test-qa".into()),
                input_tokens: 5,
                output_tokens: 5,
                cached_input_tokens: 0,
            })
        }

        async fn draft_clarification(
            &self,
            reason: &str,
            _directive: &str,
            _ctx: &GlobalProjectContext,
            _hist: &[StoredMessage],
        ) -> anvil_categorizer::Result<SpeakerOutput> {
            Ok(SpeakerOutput {
                content: reason.to_string(),
                model: Some("test-qa".into()),
                input_tokens: 5,
                output_tokens: 5,
                cached_input_tokens: 0,
            })
        }
    }

    struct PassthroughComposer;

    #[async_trait::async_trait]
    impl OutboundComposer for PassthroughComposer {
        fn model_name(&self) -> Option<&str> {
            Some("test-composer")
        }

        async fn compose(
            &self,
            items: &[OutboundItem],
            _history_tail: &[StoredMessage],
        ) -> anvil_categorizer::Result<SpeakerOutput> {
            let text = items
                .iter()
                .map(|i| i.content.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            Ok(SpeakerOutput {
                content: text,
                model: Some("test-composer".into()),
                input_tokens: 5,
                output_tokens: 5,
                cached_input_tokens: 0,
            })
        }
    }

    let dir = temp_dir("parallel-burst-qa");
    let mut cfg = test_config(Some(dir.clone()), "node-parallel-qa");
    cfg.enable_live_llm = false;
    cfg.burst_config.quiet_window = Duration::from_millis(25);
    cfg.burst_config.max_window = Duration::from_millis(60);
    cfg.outbound_batch_config.quiet_window_ms = 20;
    cfg.outbound_batch_config.max_window_ms = 40;

    let pm_entered = Arc::new(Notify::new());
    let pm_release = Arc::new(Notify::new());
    let rt = AnvilRuntime::start_with_overrides(
        cfg,
        AnvilRuntimeOverrides {
            categorizer: Some(Arc::new(ParallelTestCategorizer)),
            organizer: Some(Arc::new(BlockingRuntimePm {
                entered: Arc::clone(&pm_entered),
                release: Arc::clone(&pm_release),
            })),
            responder: Some(Arc::new(FastRuntimeSpeaker)),
            composer: Some(Arc::new(PassthroughComposer)),
            ..AnvilRuntimeOverrides::default()
        },
    )
    .await
    .expect("start runtime");

    rt.registry()
        .register_project(Project::new("hazy-trade", "Hazy Trade"))
        .await
        .unwrap();
    rt.registry()
        .register_project(Project::new("client-dashboard", "Client Dashboard"))
        .await
        .unwrap();

    let mut ev_rx = rt.subscribe();

    // 1. Send Burst 1 targeting hazy-trade PM and wait until hazy-trade PM is actively blocked.
    let pm_wait = pm_entered.notified();
    rt.execute_request(
        ClientRequestFrame {
            request_id: "par-1".into(),
            idempotency_key: Some("par-idem-1".into()),
            request: ClientRequest::SendMessage {
                content: "Docker is ready — retry the test".into(),
                sender: None,
                destination: Some("local_chat".into()),
                source_surface: Some(ClientSurface::Mobile),
                target_worker: None,
                reply_context: None,
            },
        },
        true,
    )
    .await;
    tokio::time::timeout(Duration::from_secs(3), pm_wait)
        .await
        .expect("hazy-trade PM must enter organize()");

    // 2. While hazy-trade PM is STILL BLOCKED, ask a client-dashboard question in Burst 2.
    rt.execute_request(
        ClientRequestFrame {
            request_id: "par-2".into(),
            idempotency_key: Some("par-idem-2".into()),
            request: ClientRequest::SendMessage {
                content: "Did client dashboard get an ios app ?".into(),
                sender: None,
                destination: Some("local_chat".into()),
                source_surface: Some(ClientSurface::Mobile),
                target_worker: None,
                reply_context: None,
            },
        },
        true,
    )
    .await;

    // 3. Assert client-dashboard's answer delivers BEFORE hazy-trade PM is released, AND that
    //    local_chat stays Thinking (for hazy-trade) instead of clearing to Idle prematurely!
    let mut saw_qa_delivered = false;
    let mut saw_thinking_after_qa = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline && !(saw_qa_delivered && saw_thinking_after_qa) {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        if let Ok(Ok(env)) = tokio::time::timeout(rem, ev_rx.recv()).await {
            match env.event {
                DaemonEvent::OutboundDelivered { content, .. } if content.contains("apps/ios") => {
                    saw_qa_delivered = true;
                }
                DaemonEvent::ChatActivityChanged {
                    destination,
                    activity: ChatActivityState::Thinking { summary },
                    ..
                } if saw_qa_delivered
                    && destination == "local_chat"
                    && summary.contains("hazy-trade") =>
                {
                    saw_thinking_after_qa = true;
                }
                _ => {}
            }
        }
    }
    assert!(
        saw_qa_delivered,
        "client-dashboard question MUST deliver while hazy-trade PM is still blocked"
    );
    assert!(
        saw_thinking_after_qa,
        "local_chat must remain Thinking for still-running hazy-trade PM after client-dashboard Q&A delivers"
    );
    assert!(
        rt.active_chat_activities().iter().any(|a| {
            a.destination == "local_chat"
                && matches!(a.activity, ChatActivityState::Thinking { .. })
        }),
        "chat_activity_cache must still show Thinking while hazy-trade PM is active"
    );

    // 4. Release hazy-trade PM -> verify its reply delivers and chat activity settles to Idle!
    pm_release.notify_waiters();
    let mut saw_pm_delivered = false;
    let mut saw_final_idle = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline && !(saw_pm_delivered && saw_final_idle) {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        if let Ok(Ok(env)) = tokio::time::timeout(rem, ev_rx.recv()).await {
            match env.event {
                DaemonEvent::OutboundDelivered { content, .. }
                    if content.contains("hazy-trade PM completed") =>
                {
                    saw_pm_delivered = true;
                }
                DaemonEvent::ChatActivityChanged {
                    destination,
                    activity: ChatActivityState::Idle,
                    ..
                } if saw_pm_delivered && destination == "local_chat" => {
                    saw_final_idle = true;
                }
                _ => {}
            }
        }
    }
    assert!(saw_pm_delivered, "hazy-trade PM reply must deliver after release");
    assert!(
        saw_final_idle,
        "local_chat must settle to Idle once all concurrent bursts finish"
    );
    assert!(
        rt.active_chat_activities()
            .iter()
            .all(|a| a.destination != "local_chat"),
        "chat_activity_cache must clear local_chat once idle"
    );

    rt.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
