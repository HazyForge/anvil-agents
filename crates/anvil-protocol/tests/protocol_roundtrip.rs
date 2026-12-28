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
                executing_node: Some("archlinux".to_string()),
                project_remaining_active: 0,
                project_remaining_queued: 1,
                cluster_remaining_active: 0,
                cluster_remaining_queued: 0,
                cluster_active_projects: Vec::new(),
                warnings: Vec::new(),
                dependency_issues: Vec::new(),
                technical_caveats: Vec::new(),
                files_modified: Vec::new(),
                verification_evidence: Vec::new(),
                artifact_paths: Vec::new(),
            })],
            items: Vec::new(),
            requires_reply: false,
            composed: true,
            fallback_used: false,
            model: Some("gpt-6.2-sol".to_string()),
            input_tokens: 120,
            output_tokens: 45,
            metadata_json: None,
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

#[test]
fn ops_code_frames_and_events_roundtrip() {
    use anvil_protocol::{
        OpsCallerPrincipal, OpsCodeExecRequest, OpsCodeLanguage, OpsCodeMode, OpsStreamKind,
        PeerOpsWsClientFrame, PeerOpsWsServerFrame,
    };

    assert_eq!(OpsCodeMode::parse_loose("cluster"), Some(OpsCodeMode::Cluster));
    assert_eq!(OpsCodeMode::parse_loose("local_only"), Some(OpsCodeMode::LocalOnly));
    assert_eq!(OpsCodeMode::parse_loose("disabled"), Some(OpsCodeMode::Disabled));
    assert_eq!(OpsCodeLanguage::parse_loose("py"), Some(OpsCodeLanguage::Python));
    assert_eq!(OpsCodeLanguage::parse_loose("pwsh"), Some(OpsCodeLanguage::Powershell));

    let req = OpsCodeExecRequest {
        exec_id: "ops-rt-1".into(),
        language: OpsCodeLanguage::Python,
        code: "print('ok')".into(),
        args: vec!["--flag".into()],
        cwd: Some("/tmp".into()),
        timeout_secs: Some(20),
        target_node: Some("archlinux".into()),
        principal: OpsCallerPrincipal {
            subject: "sub-1".into(),
            issuer: Some("https://zitadel.example".into()),
            roles: vec!["anvil:ops:exec".into()],
            surface: Some(ClientSurface::Cli),
            origin_node: Some(NodeId::new("node-wsl")),
        },
    };
    let client_frame = PeerOpsWsClientFrame::Start { request: req.clone() };
    let cf_json = serde_json::to_string(&client_frame).expect("encode start");
    let cf_back: PeerOpsWsClientFrame = serde_json::from_str(&cf_json).expect("decode start");
    assert_eq!(cf_back, client_frame);

    let chunk_frame = PeerOpsWsServerFrame::Chunk {
        exec_id: "ops-rt-1".into(),
        node_id: NodeId::new("node-arch"),
        node_label: "archlinux".into(),
        stream: OpsStreamKind::Stdout,
        seq: 1,
        data: "ok\n".into(),
    };
    let sf_json = serde_json::to_string(&chunk_frame).expect("encode chunk");
    let sf_back: PeerOpsWsServerFrame = serde_json::from_str(&sf_json).expect("decode chunk");
    assert_eq!(sf_back, chunk_frame);

    let ev_start = DaemonEvent::OpsCodeStarted {
        exec_id: "ops-rt-1".into(),
        target_node_id: NodeId::new("node-arch"),
        target_node_label: "archlinux".into(),
        language: OpsCodeLanguage::Python,
        caller: "sub-1".into(),
        code_preview: "print('ok')".into(),
        code: Some("print('ok')\nprint('line 2')".into()),
        cwd: Some("/tmp".into()),
    };
    let ev_start_json = serde_json::to_string(&ev_start).expect("encode OpsCodeStarted");
    let ev_start_back: DaemonEvent =
        serde_json::from_str(&ev_start_json).expect("decode OpsCodeStarted");
    assert_eq!(ev_start_back, ev_start);

    // Backwards-compatibility: persisted events written before `code` existed still decode cleanly.
    let legacy_json = r#"{"event":"ops_code_started","exec_id":"ops-old","target_node_id":"node-arch","target_node_label":"archlinux","language":"bash","caller":"ops","code_preview":"echo hi"}"#;
    let legacy: DaemonEvent = serde_json::from_str(legacy_json).expect("decode legacy OpsCodeStarted");
    assert!(matches!(
        legacy,
        DaemonEvent::OpsCodeStarted { code: None, .. }
    ));
    let ev_chunk = DaemonEvent::OpsCodeChunk {
        exec_id: "ops-rt-1".into(),
        target_node_id: NodeId::new("node-arch"),
        target_node_label: "archlinux".into(),
        stream: OpsStreamKind::Stdout,
        seq: 1,
        data: "ok\n".into(),
    };
    assert_eq!(ev_start.topic(), SubscriptionTopic::Cluster);
    assert!(ev_start.is_durable());
    assert_eq!(ev_chunk.topic(), SubscriptionTopic::Cluster);
    assert!(!ev_chunk.is_durable());
}

#[test]
fn browser_cua_handoff_and_peer_rpc_roundtrip() {
    use anvil_protocol::{
        BrowserBackendKind, BrowserHandoffInput, BrowserHandoffSessionDto, BrowserHandoffStatus,
        PeerBrowserRpcRequest, PeerBrowserRpcResponse,
    };

    assert_eq!(
        BrowserBackendKind::parse_loose("browseros"),
        Some(BrowserBackendKind::BrowserOsNeo)
    );
    assert_eq!(
        BrowserBackendKind::parse_loose("cua-driver"),
        Some(BrowserBackendKind::CuaDriver)
    );
    assert_eq!(
        BrowserBackendKind::parse_loose("cdp"),
        Some(BrowserBackendKind::ChromiumCdp)
    );

    let session = BrowserHandoffSessionDto {
        session_id: "brw-handoff-test1".into(),
        node_id: NodeId::new("node-arch"),
        node_label: "archlinux".into(),
        project_id: Some("hazy-trade".into()),
        backend: BrowserBackendKind::CuaDriver,
        title: "Sign in to OpenAI Codex".into(),
        reason: "Complete OAuth consent in browser".into(),
        target_url: Some("https://auth.openai.com/oauth/authorize".into()),
        current_url: Some("https://auth.openai.com/oauth/authorize".into()),
        page_title: Some("Sign in".into()),
        oauth_url: Some("https://auth.openai.com/oauth/authorize".into()),
        callback_port: Some(1455),
        profile: "default".into(),
        cdp_port: Some(9222),
        interactive_stream: true,
        status: BrowserHandoffStatus::WaitingForUser,
        completion_note: None,
        harness: None,
        auth_provider: None,
        auth_status: None,
        device_code: None,
        auth_error: None,
        verified_at: None,
        created_at: Utc::now(),
        updated_at: Utc::now(),
    };
    let ev = DaemonEvent::BrowserHandoffUpdated {
        session: session.clone(),
    };
    assert_eq!(ev.topic(), SubscriptionTopic::Cluster);
    assert!(ev.is_durable());
    let ev_json = serde_json::to_string(&ev).expect("encode handoff event");
    let ev_back: DaemonEvent = serde_json::from_str(&ev_json).expect("decode handoff event");
    assert_eq!(ev_back, ev);

    let rpc_req = PeerBrowserRpcRequest::DispatchCdpInput {
        profile: "default".into(),
        session_id: "brw-handoff-test1".into(),
        input: BrowserHandoffInput::Click { x: 420.0, y: 310.0 },
    };
    let rjson = serde_json::to_string(&rpc_req).expect("encode peer browser rpc");
    let rback: PeerBrowserRpcRequest =
        serde_json::from_str(&rjson).expect("decode peer browser rpc");
    assert_eq!(rback, rpc_req);

    let rpc_resp = PeerBrowserRpcResponse::OAuthCallbackRelayed {
        status_code: 200,
        target_url: "http://127.0.0.1:1455/auth/callback?code=ok".into(),
        body_excerpt: "Signed in".into(),
    };
    let resp_json = serde_json::to_string(&rpc_resp).expect("encode rpc resp");
    let resp_back: PeerBrowserRpcResponse =
        serde_json::from_str(&resp_json).expect("decode rpc resp");
    assert_eq!(resp_back, rpc_resp);
}

#[test]
fn global_goals_wire_frames_and_events_roundtrip_without_tag_collisions() {
    use anvil_protocol::{
        ChatWidgetDto, ClientRequest, ClientResponsePayload, DailyModelUsageDto,
        DailyProviderUsageDto, DailyUsageAnalyticsDto, DaemonEvent, DaemonWireFrame,
        GlobalGoalDto, GlobalGoalKind, GlobalGoalStatus, GoalAutonomyMode,
        GoalDirectorConfigDto, GoalDirectorOverviewDto, GoalDispatchDto,
        GoalDispatchNoticeDto, GoalDispatchOrigin, GoalDispatchStatus, GoalProgressNoteDto,
        ProjectQuotaAbsorption, ProjectQuotaProfileDto, ProviderPaceInsightDto,
        QuotaDispatchMode, QuotaEntropyPosture, QuotaPacingMode, SubscriptionTopic,
    };

    let now = Utc::now();
    let goal = GlobalGoalDto {
        id: "goal-roundtrip1".into(),
        title: "Idle Code & Docs Review".into(),
        description: "Review random modules and docs when quota would otherwise expire.".into(),
        kind: GlobalGoalKind::Evergreen,
        status: GlobalGoalStatus::Active,
        priority: 20,
        target_projects: vec!["*".into()],
        excluded_projects: Vec::new(),
        preferred_providers: vec!["anthropic-claude".into()],
        preferred_harnesses: vec!["claude".into()],
        autonomy: GoalAutonomyMode::PreFlightVeto,
        trigger: Some(anvil_protocol::GlobalGoalTrigger::OnStackDrained),
        cooldown_secs: 14400,
        dispatch_count: 1,
        completed_count: 0,
        vetoed_count: 0,
        last_dispatched_at: Some(now),
        progress_notes: vec![GoalProgressNoteDto {
            id: "gn-1".into(),
            timestamp: now,
            kind: "planned".into(),
            project_id: Some("hazy-trade".into()),
            provider: Some("anthropic-claude".into()),
            harness: Some("claude".into()),
            model: None,
            summary: "Staged contributor test doc verification".into(),
        }],
        created_at: now,
        updated_at: now,
    };
    let config = GoalDirectorConfigDto {
        last_decision_summary: Some("Staged one task on hazy-trade.".into()),
        project_quota_shares: std::collections::BTreeMap::from([
            ("hazy-trade".into(), 45.0),
            ("scout".into(), 25.0),
        ]),
        pacing_mode: QuotaPacingMode::ResetRatioRamp,
        cram_window_hours: 36,
        final_reserve_floor_percent: 5.0,
        project_quota_profiles: std::collections::BTreeMap::from([(
            "world-economy".into(),
            ProjectQuotaProfileDto {
                absorption: ProjectQuotaAbsorption::Unlimited,
                emphasis: "Continuous online registry & corporate supply-chain research".into(),
                allow_specialist_when_queued: true,
            },
        )]),
        ..GoalDirectorConfigDto::default()
    };
    let dispatch = GoalDispatchDto {
        id: "gd-roundtrip1".into(),
        goal_id: goal.id.clone(),
        goal_title: goal.title.clone(),
        project_id: "hazy-trade".into(),
        title: "Verify offline test instructions".into(),
        prompt: "Check README test commands.".into(),
        provider: "anthropic-claude".into(),
        window_id: Some("claude-seven_day".into()),
        required_harness: "claude".into(),
        required_model: None,
        rationale: "78% weekly quota unused before reset.".into(),
        status: GoalDispatchStatus::PendingVeto,
        created_at: now,
        execute_at: Some(now + chrono::Duration::seconds(300)),
        dispatched_at: None,
        resolved_at: None,
        resolution_note: None,
        signal_id: None,
        work_item_id: None,
        remaining_percent_at_plan: Some(80.2),
        reset_after_secs_at_plan: Some(97_000),
        pacing_mode: Some(QuotaPacingMode::ResetRatioRamp),
        urgency_score: Some(0.78),
        entropy_posture: Some(QuotaEntropyPosture::Liberal),
        pm_outcome: None,
        dispatch_mode: QuotaDispatchMode::QaPass,
        target_agent_profile_id: Some("human-trier".into()),
        origin: None,
        review_commit: Some("123456789abcdef".into()),
        drain_campaign_id: None,
    };
    for (origin, wire) in [
        (GoalDispatchOrigin::GoalDirector, "goal_director"),
        (GoalDispatchOrigin::QuotaStrategist, "quota_strategist"),
    ] {
        let mut record = dispatch.clone();
        record.origin = Some(origin);
        let json = serde_json::to_value(&record).unwrap();
        assert_eq!(json["origin"], wire);
        let decoded: GoalDispatchDto = serde_json::from_value(json).unwrap();
        assert_eq!(decoded.origin, Some(origin));
        assert_eq!(decoded.effective_origin(), origin);
    }
    let legacy_json = serde_json::to_value(&dispatch).unwrap();
    assert!(legacy_json.get("origin").is_none());
    let legacy: GoalDispatchDto = serde_json::from_value(legacy_json).unwrap();
    assert_eq!(legacy.origin, None);
    assert_eq!(legacy.effective_origin(), GoalDispatchOrigin::QuotaStrategist);

    let analytics = DailyUsageAnalyticsDto {
        generated_at: now,
        days: 7,
        provider_daily: vec![DailyProviderUsageDto {
            date: "2026-12-11".into(),
            provider: "anthropic-claude".into(),
            window_id: "claude-seven_day".into(),
            window_kind: "weekly".into(),
            samples_count: 4,
            min_remaining_percent: 80.2,
            max_remaining_percent: 82.2,
            latest_remaining_percent: 80.2,
            estimated_used_delta_percent: 2.0,
            resets_detected: 0,
            latest_resets_at: None,
            latest_reset_after_secs: Some(97_000),
        }],
        model_daily: vec![DailyModelUsageDto {
            date: "2026-12-11".into(),
            provider: "openai-codex".into(),
            harness: "ctrl:goal_director".into(),
            model: "gpt-6.2-astra".into(),
            runs_count: 1,
            input_tokens: 26_897,
            output_tokens: 390,
            cached_input_tokens: 0,
        }],
        pace_insights: vec![ProviderPaceInsightDto {
            provider: "anthropic-claude".into(),
            display_name: "Anthropic Claude".into(),
            harnesses: vec!["claude".into()],
            window_id: "claude-seven_day".into(),
            window_label: "7-Day All Models".into(),
            window_kind: "weekly".into(),
            remaining_percent: 80.2,
            used_percent: 19.8,
            metered: true,
            resets_at: None,
            reset_after_secs: Some(97_000),
            today_burn_percent: 2.0,
            avg_daily_burn_percent_7d: 2.0,
            projected_unspent_at_reset_percent: Some(77.9),
            above_reserve_floor: true,
            pacing_mode: QuotaPacingMode::ResetRatioRamp,
            effective_reserve_floor_percent: 16.2,
            time_remaining_ratio: Some(0.16),
            remaining_to_time_ratio: Some(5.01),
            daily_target_percent: Some(57.0),
            urgency_score: 0.92,
            urgency_band: "final_sprint".into(),
            recommended_entropy: QuotaEntropyPosture::Liberal,
            landing_target_percent: Some(5.0),
            landing_runway_hours: Some(25.0),
            required_burn_per_hour_percent: Some(3.01),
            recent_burn_per_hour_percent: Some(0.55),
            burn_velocity_ratio: Some(0.18),
            projected_remaining_at_landing_percent: Some(66.4),
            burst_guard_remaining_percent: Some(92.0),
            recommended_intensity: "maximum".into(),
            active_drain_id: None,
            active_drain_reset_at: None,
            active_drain_title: None,
        }],
    };
    let overview = GoalDirectorOverviewDto {
        config: config.clone(),
        goals: vec![goal.clone()],
        dispatches: vec![dispatch.clone()],
        analytics: analytics.clone(),
        project_allocations: vec![anvil_protocol::ProjectQuotaAllocationInsightDto {
            project_id: "hazy-trade".into(),
            project_name: "Hazy Trade".into(),
            configured_share_percent: Some(45.0),
            effective_target_percent: 64.3,
            recent_goal_dispatches: 1,
            actual_goal_share_percent: 100.0,
            recent_project_runs: 2,
            recent_project_tokens: 15_000,
            actual_usage_share_percent: 100.0,
            deficit_percent: -35.7,
            hours_since_last_goal_dispatch: Some(0.5),
            priority_rank: 2,
            focus_rank: Some(1),
            builder_paused: false,
            absorption: ProjectQuotaAbsorption::Standard,
            emphasis: String::new(),
            allow_specialist_when_queued: true,
        }],
        cluster_idle: true,
        idle_secs: 4200,
        active_builders_count: 0,
        model_expertise_kb: Some(anvil_protocol::default_model_expertise_kb(now)),
        quota_drains: Vec::new(),
    };
    let drain = anvil_protocol::QuotaDrainCampaignDto {
        id: "qd-roundtrip1".into(),
        provider: "openai-codex".into(),
        reset_at: now + chrono::Duration::hours(3),
        status: anvil_protocol::QuotaDrainStatus::Active,
        mode: anvil_protocol::QuotaDrainMode::Directed,
        title: "Codex Reset Drain".into(),
        focus_directive: "Run deep QA and backend reviews".into(),
        target_projects: vec!["hazy-trade".into()],
        excluded_projects: Vec::new(),
        target_goal_ids: vec![goal.id.clone()],
        target_agent_profiles: vec!["human-trier".into()],
        dispatch_modes: vec![QuotaDispatchMode::QaPass, QuotaDispatchMode::PmReviewBrief],
        target_floor_percent: 2.0,
        burst_floor_percent: 5.0,
        max_concurrent_runs: 5,
        allow_busy_projects: true,
        source: anvil_protocol::QuotaDrainSource::OperatorChat,
        source_label: Some("chat".into()),
        dedupe_key: Some("codex:2026-12-25T21:00:00Z".into()),
        raw_notice: Some("Codex will reset by dec 25 21:00 utc".into()),
        initial_remaining_percent: Some(64.0),
        last_remaining_percent: Some(58.0),
        dispatches_staged: 2,
        resolution_note: None,
        created_at: now,
        updated_at: now,
        completed_at: None,
    };

    // Every ClientResponsePayload wrapped in DaemonWireFrame must roundtrip cleanly
    // (specifically catches duplicate `kind` tag collisions like GlobalGoalDto.kind).
    let frames = vec![
        DaemonWireFrame::ok("r1", ClientResponsePayload::GlobalGoal { goal: goal.clone() }),
        DaemonWireFrame::ok("r2", ClientResponsePayload::GoalDirectorOverview(overview)),
        DaemonWireFrame::ok("r3", ClientResponsePayload::GoalDirectorConfig(config.clone())),
        DaemonWireFrame::ok("r4", ClientResponsePayload::GoalDispatch(dispatch.clone())),
        DaemonWireFrame::ok("r5", ClientResponsePayload::DailyUsageAnalytics(analytics)),
        DaemonWireFrame::ok("r6", ClientResponsePayload::QuotaDrain { drain: drain.clone() }),
        DaemonWireFrame::ok(
            "r7",
            ClientResponsePayload::QuotaDrains {
                drains: vec![drain.clone()],
            },
        ),
    ];
    for frame in frames {
        let json = serde_json::to_string(&frame).expect("encode goal response frame");
        let back: DaemonWireFrame =
            serde_json::from_str(&json).expect("decode goal response frame");
        assert_eq!(back, frame);
    }

    // ClientRequest variants roundtrip
    let reqs = vec![
        ClientRequest::GetGoalDirectorOverview { days: 7 },
        ClientRequest::UpsertGlobalGoal { goal: goal.clone() },
        ClientRequest::DeleteGlobalGoal {
            goal_id: goal.id.clone(),
        },
        ClientRequest::UpdateGoalDirectorConfig {
            config: config.clone(),
        },
        ClientRequest::TriggerGoalDirectorSweep {
            reason: Some("manual".into()),
            force: true,
        },
        ClientRequest::VetoGoalDispatch {
            dispatch_id: dispatch.id.clone(),
            reason: Some("testing".into()),
        },
        ClientRequest::ExecuteGoalDispatchNow {
            dispatch_id: dispatch.id.clone(),
        },
        ClientRequest::GetDailyUsageAnalytics { days: 7 },
        ClientRequest::ListQuotaDrains,
        ClientRequest::UpsertQuotaDrain {
            drain: drain.clone(),
        },
        ClientRequest::IngestQuotaResetNotice {
            request: anvil_protocol::QuotaResetNoticeIngestRequestDto {
                notice_text: Some("Codex will reset by dec 25 21:00 utc".into()),
                source: Some(anvil_protocol::QuotaDrainSource::ExternalWatcher),
                source_label: Some("telegram:@alerts".into()),
                ..Default::default()
            },
        },
        ClientRequest::CancelQuotaDrain {
            drain_id: drain.id.clone(),
            reason: Some("done early".into()),
        },
        ClientRequest::DeleteQuotaDrain {
            drain_id: drain.id.clone(),
        },
    ];
    for req in reqs {
        let json = serde_json::to_string(&req).expect("encode goal client request");
        let back: ClientRequest =
            serde_json::from_str(&json).expect("decode goal client request");
        assert_eq!(back, req);
    }

    // DaemonEvent variants + ChatWidgetDto::GoalDispatchNotice roundtrip
    let widget = ChatWidgetDto::GoalDispatchNotice(GoalDispatchNoticeDto {
        dispatch_id: dispatch.id.clone(),
        goal_id: goal.id.clone(),
        goal_title: goal.title.clone(),
        project_id: dispatch.project_id.clone(),
        title: dispatch.title.clone(),
        provider: dispatch.provider.clone(),
        required_harness: dispatch.required_harness.clone(),
        required_model: None,
        rationale: dispatch.rationale.clone(),
        status: GoalDispatchStatus::PendingVeto,
        execute_at: dispatch.execute_at,
        remaining_percent_label: Some("80% left".into()),
        reset_countdown_label: Some("1d 3h".into()),
    });
    let wjson = serde_json::to_string(&widget).expect("encode goal notice widget");
    let wback: ChatWidgetDto = serde_json::from_str(&wjson).expect("decode goal notice widget");
    assert_eq!(wback, widget);

    let events = vec![
        DaemonEvent::GlobalGoalUpdated { goal: goal.clone() },
        DaemonEvent::GlobalGoalDeleted {
            goal_id: goal.id.clone(),
        },
        DaemonEvent::GoalDirectorConfigUpdated { config },
        DaemonEvent::ModelExpertiseKbUpdated {
            kb: anvil_protocol::default_model_expertise_kb(now),
        },
        DaemonEvent::GoalDispatchUpdated { dispatch },
        DaemonEvent::QuotaDrainUpdated {
            drain: drain.clone(),
        },
        DaemonEvent::QuotaDrainDeleted {
            drain_id: drain.id.clone(),
        },
        DaemonEvent::GoalDirectorRunStatus {
            run_id: "gd-sweep-1".into(),
            status: "completed".into(),
            summary: "Staged 1 dispatch".into(),
            provider: Some("anthropic-claude".into()),
            model: Some("gpt-6.2-astra".into()),
            input_tokens: 1000,
            output_tokens: 100,
        },
    ];
    for ev in events {
        assert_eq!(ev.topic(), SubscriptionTopic::Projects);
        assert!(ev.is_durable());
        let json = serde_json::to_string(&ev).expect("encode goal event");
        let back: DaemonEvent = serde_json::from_str(&json).expect("decode goal event");
        assert_eq!(back, ev);
    }
}

#[test]
fn structured_question_prompt_protocol_roundtrip() {
    use anvil_protocol::{
        ClientResponsePayload, PendingReplyItem, QuestionAnswerDto, QuestionOptionDto,
        QuestionPromptDto, QuestionPromptSource, QuestionPromptStatus, StructuredQuestionDto,
    };

    let prompt = QuestionPromptDto {
        prompt_id: "qprompt-rt-1".into(),
        source: QuestionPromptSource::BuilderHarness,
        title: "Auth provider choice".into(),
        summary: Some("Codex paused mid-turn for your architectural call.".into()),
        project_id: Some("hazy-auth".into()),
        harness: Some("codex".into()),
        worker_id: Some("local".into()),
        thread_id: Some("thr-123".into()),
        destination: Some("local_chat".into()),
        topic_key: Some("auth_provider:hazy-auth".into()),
        fingerprint: Some("fp-auth-1".into()),
        superseded_by: None,
        questions: vec![
            StructuredQuestionDto {
                id: "q_provider".into(),
                header: Some("Auth".into()),
                question: "Which identity provider should we integrate?".into(),
                options: vec![
                    QuestionOptionDto {
                        label: "ZITADEL (Recommended)".into(),
                        description: Some("Default HazyForge production OIDC adapter".into()),
                        recommended: true,
                    },
                    QuestionOptionDto {
                        label: "Rauthy".into(),
                        description: Some("Lightweight local simulation adapter".into()),
                        recommended: false,
                    },
                ],
                multi_select: false,
                allow_other: true,
                is_secret: false,
            },
            StructuredQuestionDto {
                id: "q_scopes".into(),
                header: Some("Scopes".into()),
                question: "Select all OAuth scopes to request".into(),
                options: vec![
                    QuestionOptionDto {
                        label: "openid".into(),
                        description: None,
                        recommended: true,
                    },
                    QuestionOptionDto {
                        label: "profile".into(),
                        description: None,
                        recommended: false,
                    },
                    QuestionOptionDto {
                        label: "offline_access".into(),
                        description: Some("Enable refresh tokens".into()),
                        recommended: false,
                    },
                ],
                multi_select: true,
                allow_other: false,
                is_secret: false,
            },
        ],
        status: QuestionPromptStatus::Pending,
        answers: Vec::new(),
        resolved_by: None,
        created_at: Utc::now(),
        resolved_at: None,
        origin_voice_call_id: None,
        origin_voice_excerpt: None,
        product_spec_change: None,
    };

    let answer = QuestionAnswerDto {
        question_id: "q_scopes".into(),
        selected: vec!["openid".into(), "offline_access".into()],
        other_text: Some("email".into()),
    };
    assert_eq!(
        answer.flattened_values(),
        vec!["openid", "offline_access", "email"]
    );

    let widget = ChatWidgetDto::QuestionPrompt(prompt.clone());
    let wjson = serde_json::to_string(&widget).expect("encode question prompt widget");
    let wback: ChatWidgetDto = serde_json::from_str(&wjson).expect("decode question prompt widget");
    assert_eq!(wback, widget);

    let ev = DaemonEvent::QuestionPromptUpdated {
        destination: "local_chat".into(),
        prompt: prompt.clone(),
    };
    assert_eq!(ev.topic(), SubscriptionTopic::Chat);
    assert!(ev.is_durable());
    assert_eq!(ev.destination(), Some("local_chat"));
    let ejson = serde_json::to_string(&ev).expect("encode question prompt event");
    let eback: DaemonEvent = serde_json::from_str(&ejson).expect("decode question prompt event");
    assert_eq!(eback, ev);

    let reqs = vec![
        ClientRequest::AnswerQuestion {
            prompt_id: prompt.prompt_id.clone(),
            answers: vec![answer.clone()],
            destination: Some("local_chat".into()),
        },
        ClientRequest::DismissQuestion {
            prompt_id: prompt.prompt_id.clone(),
            reason: Some("Not needed".into()),
        },
        ClientRequest::ListQuestionPrompts {
            destination: Some("local_chat".into()),
            include_resolved: true,
        },
    ];
    for req in reqs {
        let json = serde_json::to_string(&req).expect("encode question request");
        let back: ClientRequest = serde_json::from_str(&json).expect("decode question request");
        assert_eq!(back, req);
    }

    let payload = ClientResponsePayload::QuestionPrompts {
        prompts: vec![prompt.clone()],
    };
    let pjson = serde_json::to_string(&payload).expect("encode question prompts payload");
    let pback: ClientResponsePayload =
        serde_json::from_str(&pjson).expect("decode question prompts payload");
    assert_eq!(pback, payload);

    let pending = PendingReplyItem {
        seq: 42,
        message_id: "msg-42".into(),
        destination: "local_chat".into(),
        project_id: Some("hazy-auth".into()),
        kind: "question".into(),
        title: Some(prompt.title.clone()),
        content: "Codex paused with a question".into(),
        question: Some("Which identity provider should we integrate?".into()),
        choices: vec!["ZITADEL (Recommended)".into(), "Rauthy".into()],
        question_prompt: Some(prompt),
        created_at: Utc::now(),
        resolved: false,
    };
    let pr_json = serde_json::to_string(&pending).expect("encode pending reply with prompt");
    let pr_back: PendingReplyItem =
        serde_json::from_str(&pr_json).expect("decode pending reply with prompt");
    assert_eq!(pr_back, pending);
}
