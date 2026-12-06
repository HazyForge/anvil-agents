use anvil_protocol::{
    ChatReceiptDto, ChatReceiptItemDto, ChatWidgetDto, ClientIdentity, ClientRequest,
    ClientRequestFrame,
    ClientSurface, DaemonEvent, DaemonEventEnvelope, DaemonWireFrame, EventCursor,
    FailoverPolicy, MeshProviderKind, NodeId, PROTOCOL_VERSION, PeerVoteRequest,
    SubscriptionTopic, WorkspaceHostStatus,
};
use chrono::Utc;

#[test]
fn cursor_ordering_and_topic_filtering() {
    let c1 = EventCursor::new(1, 5);
    let c2 = EventCursor::new(1, 6);
    let c3 = EventCursor::new(2, 1);
    assert!(c1 < c2);
    assert!(c2 < c3);

    let env = DaemonEventEnvelope {
        cursor: c2,
        origin_node: NodeId::new("node-a"),
        timestamp: Utc::now(),
        topic: SubscriptionTopic::Chat,
        destination: Some("local_chat".to_string()),
        event: DaemonEvent::OutboundDelivered {
            delivery_id: "del-1".to_string(),
            message_id: "msg-1".to_string(),
            history_seq: 10,
            destination: "local_chat".to_string(),
            project_id: Some("hazy-trade".to_string()),
            lane: "project".to_string(),
            content: "Queued your fix.".to_string(),
            widgets: vec![ChatWidgetDto::QueueReceipt(ChatReceiptDto {
                receipt_key: "rk-1".to_string(),
                supersedes_key: None,
                project_id: "hazy-trade".to_string(),
                project_name: "hazy-trade".to_string(),
                goal: "Fix order precision".to_string(),
                understood: "Round lot sizes before submit.".to_string(),
                status: "queued".to_string(),
                work_item_ids: vec!["wi-1".to_string()],
                active_work_item_id: None,
                next_step: Some("Run cargo test".to_string()),
                stack_revision: 1,
                items: vec![ChatReceiptItemDto {
                    title: "Fix order precision".to_string(),
                    status: "queued".to_string(),
                }],
            })],
            items: Vec::new(),
            requires_reply: false,
            composed: true,
            fallback_used: false,
            model: Some("gpt-6.2-sol".to_string()),
            input_tokens: 120,
            output_tokens: 45,
        },
    };

    assert!(env.matches_filter(&SubscriptionTopic::chat_only(), Some("local_chat")));
    assert!(!env.matches_filter(&[SubscriptionTopic::Viz], None));
    assert!(!env.matches_filter(&SubscriptionTopic::chat_only(), Some("chat:mobile-2")));

    let json = serde_json::to_string(&env).expect("serialize envelope");
    let decoded: DaemonEventEnvelope = serde_json::from_str(&json).expect("deserialize envelope");
    assert_eq!(decoded, env);
}

#[test]
fn request_and_wire_frames_roundtrip() {
    let frame = ClientRequestFrame {
        request_id: "req-1".to_string(),
        idempotency_key: Some("idem-123".to_string()),
        request: ClientRequest::Hello {
            protocol_version: PROTOCOL_VERSION,
            client: ClientIdentity {
                client_id: "iphone-1".to_string(),
                surface: ClientSurface::Mobile,
                label: Some("iPhone".to_string()),
            },
            token: Some("tok-abc".to_string()),
        },
    };
    let raw = serde_json::to_string(&frame).expect("encode frame");
    let parsed: ClientRequestFrame = serde_json::from_str(&raw).expect("decode frame");
    assert_eq!(parsed, frame);

    let vote = PeerVoteRequest {
        term: 3,
        candidate_id: NodeId::new("node-b"),
        candidate_label: "mac-mini".to_string(),
        candidate_addr: "http://100.64.0.2:4180".to_string(),
        last_cursor: EventCursor::new(2, 42),
        priority: 10,
    };
    let vjson = serde_json::to_string(&vote).expect("encode vote");
    let vparsed: PeerVoteRequest = serde_json::from_str(&vjson).expect("decode vote");
    assert_eq!(vparsed, vote);

    assert_eq!(MeshProviderKind::parse_loose("netbird"), Some(MeshProviderKind::NetBird));
    assert_eq!(MeshProviderKind::parse_loose("tailscale"), Some(MeshProviderKind::Tailscale));
    assert_eq!(FailoverPolicy::parse_loose("availability"), Some(FailoverPolicy::Availability));

    let offline = WorkspaceHostStatus::HostOffline {
        host_id: NodeId::new("node-a"),
        reason: "peer heartbeat timeout".to_string(),
    };
    assert!(offline.is_offline());

    let pong = DaemonWireFrame::Pong {
        server_time: Utc::now(),
        head_cursor: EventCursor::new(1, 9),
    };
    let pjson = serde_json::to_string(&pong).expect("encode pong");
    let pparsed: DaemonWireFrame = serde_json::from_str(&pjson).expect("decode pong");
    assert_eq!(pparsed, pong);
}
