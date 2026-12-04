use std::sync::Arc;

use anvil_categorizer::{
    CategorizerEvent, ClauseIntent, OutboundBatchConfig, OutboundChatBus, ProjectFloorTrigger,
    ProjectOrganizeRequest, ProjectStackOrganizer,
};
use anvil_messages::{BurstId, InMemoryHistoryStore};
use anvil_project_manager::{HarnessProjectOrganizer, build_stack_contract_markdown};
use anvil_projects::{
    HarnessKind, InMemoryKnowledgeBase, InMemoryProjectStore, LeaseState, LocalGitLogReader,
    NewHarnessEvent, NewWorkItem, Project, ProjectId, ProjectRegistry, StackLease, WorkItemId,
    WorkItemStatus, WorkerId, WorkspaceBinding,
};
use anvil_workers::WorkerRegistry;
use harness::adapters::MockModel;
use harness::prelude::{ModelResponse, ToolCall};
use serde_json::json;
use tokio::sync::broadcast;

#[tokio::test]
async fn project_organizer_calls_stack_tool_and_emits_real_hook_events() {
    let store = Arc::new(InMemoryProjectStore::new());
    let kb = Arc::new(InMemoryKnowledgeBase::new());
    let git = Arc::new(LocalGitLogReader::new());
    let registry = ProjectRegistry::new(store, kb, git);
    registry
        .register_project(
            Project::new("hazy-trade", "Hazy Trade")
                .with_summary("Rust trading engine, price markers, and charting UI"),
        )
        .await
        .unwrap();

    // Scripted MockModel: turn 1 calls `add_todo`, turn 2 returns concise summary.
    let mock = MockModel::new();
    mock.push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "tc-1",
            "add_todo",
            json!({
                "title": "Add Candlestick Chart Support",
                "prompt": "Implement OHLCV candlestick rendering in Hazy Trade charting UI.",
                "priority": 5
            }),
        )],
    ))
    .push_response(ModelResponse::text(
        "Queued wi-1 (p=5) on hazy-trade: Add Candlestick Chart Support.",
    ));

    let organizer = HarnessProjectOrganizer::new(mock);
    let (events_tx, mut events_rx) = broadcast::channel(32);

    let global_context = registry.global_context().await.unwrap();
    let plinth = registry
        .project_plinth(&ProjectId::new("hazy-trade"), 1000, 3)
        .await
        .unwrap();

    let out = organizer
        .organize(
            ProjectOrganizeRequest {
                call_id: "call-1".into(),
                burst_id: BurstId::generate(),
                project_id: ProjectId::new("hazy-trade"),
                intent: ClauseIntent::NewWork,
                title: "Add Candlestick Chart Support".into(),
                directive: "Add candlestick charts to Hazy Trade.".into(),
                priority: 5,
                source_message_ids: vec!["msg-1".into()],
                target_work_id: None,
                history_tail: vec![],
                global_context,
                project_context: plinth.snapshot.render_compact(),
            },
            &registry,
            &events_tx,
        )
        .await
        .expect("organizer run succeeds");

    assert_eq!(out.tool_calls_executed, 1);
    assert!(out.mutated_stack);
    assert_eq!(out.model.as_deref(), Some("mock"));
    assert!(out.summary.contains("wi-1"));

    // Verify ProjectRegistry stack actually mutated via the real tool call!
    let stack = registry
        .project_stack(&ProjectId::new("hazy-trade"))
        .await
        .unwrap();
    assert_eq!(stack.queued.len(), 1);
    assert_eq!(stack.queued[0].title, "Add Candlestick Chart Support");
    assert_eq!(stack.queued[0].priority, 5);

    // Verify ProjectAgentVizHook fired BOTH before_tool and after_tool events!
    let mut saw_started = false;
    let mut saw_completed = false;
    while let Ok(ev) = events_rx.try_recv() {
        match ev {
            CategorizerEvent::ProjectToolCallStarted {
                project_id,
                tool_name,
                ..
            } => {
                assert_eq!(project_id, "hazy-trade");
                assert_eq!(tool_name, "add_todo");
                saw_started = true;
            }
            CategorizerEvent::ProjectToolCallCompleted {
                project_id,
                tool_name,
                success,
                ..
            } => {
                assert_eq!(project_id, "hazy-trade");
                assert_eq!(tool_name, "add_todo");
                assert!(success);
                saw_completed = true;
            }
            _ => {}
        }
    }
    assert!(saw_started, "expected ProjectAgentVizHook before_tool event");
    assert!(saw_completed, "expected ProjectAgentVizHook after_tool event");
}

#[tokio::test]
async fn property_steward_silences_permanently_once_acquired_or_dismissed_and_checkpoint_syncs_stack()
{
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("hazy-trade");
    registry
        .register_project(Project::new("hazy-trade", "Hazy Trade"))
        .await
        .unwrap();
    let wi = registry
        .enqueue(&pid, NewWorkItem::new("Candles", "Add OHLCV candles"))
        .await
        .unwrap();

    // 1. Dismiss git_repo -> PropertyMissing trigger must do ZERO LLM calls (MockModel has 0 scripted responses!).
    registry.dismiss_git_repo_property(&pid).await.unwrap();
    let zero_call_model = MockModel::new();
    let floor = HarnessProjectOrganizer::new(zero_call_model);
    let (ev_tx, _ev_rx) = broadcast::channel(32);
    let res = floor
        .handle_trigger(
            ProjectFloorTrigger::PropertyMissing {
                project_id: pid.clone(),
                property: "git_repo".into(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .unwrap();
    assert!(res.is_none(), "dismissed property must trigger 0 LLM calls");

    // 2. Bind workspace -> PropertyMissing trigger also does ZERO LLM calls.
    registry
        .bind_workspace(&pid, WorkspaceBinding::local("/tmp/hazy-trade").with_git_verified(true))
        .await
        .unwrap();
    let res2 = floor
        .handle_trigger(
            ProjectFloorTrigger::PropertyMissing {
                project_id: pid.clone(),
                property: "git_repo".into(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .unwrap();
    assert!(res2.is_none(), "acquired property must trigger 0 LLM calls");

    // 3. ThreadCheckpoint wakes the unified Project Floor Agent and syncs work item status -> Completed!
    let mock = MockModel::new();
    mock.push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "tc-sync-1",
            "sync_work_status",
            json!({
                "work_id": wi.id.to_string(),
                "status": "completed",
                "note": "pi implemented OHLCV candles and cargo test passed"
            }),
        )],
    ))
    .push_response(ModelResponse::text("Marked wi-1 completed after pi settled."));

    let floor_live = HarnessProjectOrganizer::new(mock);
    let mut ev_rx = ev_tx.subscribe();
    let out = floor_live
        .handle_trigger(
            ProjectFloorTrigger::ThreadCheckpoint {
                project_id: pid.clone(),
                reason: "agent_settled".into(),
                delta_text: "tool edit(src/candles.rs)\npi: Added candles and tests pass.".into(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .unwrap()
        .expect("checkpoint ran floor agent");
    assert_eq!(out.tool_calls_executed, 1);

    let stack = registry.project_stack(&pid).await.unwrap();
    assert!(stack.queued.is_empty());
    assert_eq!(stack.recent_terminal.len(), 1);
    assert_eq!(stack.recent_terminal[0].status, WorkItemStatus::Completed);

    let mut saw_checkpoint = false;
    while let Ok(ev) = ev_rx.try_recv() {
        if matches!(ev, CategorizerEvent::BuilderCheckpointReceived { .. }) {
            saw_checkpoint = true;
        }
    }
    assert!(saw_checkpoint);
}

#[tokio::test]
async fn two_stage_thread_inspection_lease_brokering_and_negotiation_cap_work() {
    let tmp = std::env::temp_dir().join(format!("anvil-pm-lease-{}", uuid::Uuid::new_v4()));
    let workers = WorkerRegistry::with_local_pi(tmp.clone()).await;

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("slime-hq");
    registry
        .register_project(
            Project::new("slime-hq", "Slime HQ").with_summary("Interactive slime recipe website"),
        )
        .await
        .unwrap();
    let wi1 = registry
        .enqueue(&pid, NewWorkItem::new("Scaffold site", "Create index.html"))
        .await
        .unwrap();
    let wi2 = registry
        .enqueue(&pid, NewWorkItem::new("Add theme", "Style slime green theme"))
        .await
        .unwrap();

    // Initialize scratch git repo and bind workspace.
    let scratch_path = workers.scratch_workspace_path(&pid);
    let binding: WorkspaceBinding = workers
        .init_git_workspace(&WorkerId::local(), HarnessKind::Pi, &scratch_path)
        .await
        .unwrap();
    registry.bind_workspace(&pid, binding).await.unwrap();

    // Seed stored verbatim harness events + an active lease already at round 2/2.
    let mut lease = StackLease::new(
        "lease-slime-1",
        pid.clone(),
        "pi-slime-hq",
        WorkerId::local(),
        HarnessKind::Pi,
        registry.get_project(&pid).await.unwrap().unwrap().stack_revision,
        vec![wi1.id.clone()],
    );
    lease.negotiation_round = 2;
    registry.upsert_lease(lease).await.unwrap();

    registry
        .append_harness_event(NewHarnessEvent {
            project_id: pid.clone(),
            thread_id: "pi-slime-hq".into(),
            worker_id: WorkerId::local(),
            harness_kind: HarnessKind::Pi,
            lease_id: Some("lease-slime-1".into()),
            stack_revision: 2,
            event_type: "tool_execution_end".into(),
            summary: "tool write ok: Wrote index.html".into(),
            raw_json: json!({"type":"tool_execution_end","toolName":"write","output":"Wrote index.html"}).to_string(),
        })
        .await
        .unwrap();

    // Contract markdown separates claimed wi-1 from queued wi-2 clearly.
    let contract = build_stack_contract_markdown(&registry, &pid).await;
    assert!(contract.contains("YOUR ACTIVE BROKERED WORK"));
    assert!(contract.contains("Scaffold site"));
    assert!(contract.contains("OTHER QUEUED STACK ITEMS"));
    assert!(contract.contains("Add theme"));

    // Scripted Project Manager run:
    // Turn 1: Stage 1 inspect_working_thread + Stage 2 read_thread_entries + inspect_workspace_diff
    // Turn 2: Attempt 3rd negotiate_with_builder (hits round cap -> WaitingForUser!)
    // Turn 3: Final concise summary.
    let mock = MockModel::new();
    mock.push_response(ModelResponse::tool_calls(
        "",
        vec![
            ToolCall::new("tc-1", "inspect_working_thread", json!({"tail_count": 10})),
            ToolCall::new("tc-2", "read_thread_entries", json!({"from_seq": 0, "limit": 5})),
            ToolCall::new("tc-3", "inspect_workspace_diff", json!({})),
        ],
    ))
    .push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "tc-4",
            "negotiate_with_builder",
            json!({
                "message": "Should we bundle wi-2 right now?",
                "reason": "scope unclear"
            }),
        )],
    ))
    .push_response(ModelResponse::text(
        "Escalated lease-slime-1 to waiting_for_user after hitting 2-round negotiation cap.",
    ));

    let outbound = OutboundChatBus::spawn(
        Arc::new(InMemoryHistoryStore::new()),
        None,
        OutboundBatchConfig::default(),
    )
    .unwrap();
    let organizer = HarnessProjectOrganizer::new(mock)
        .with_workers(workers.clone())
        .with_outbound(Arc::new(outbound));
    let (ev_tx, _ev_rx) = broadcast::channel(32);

    let out = organizer
        .handle_trigger(
            ProjectFloorTrigger::ThreadCheckpoint {
                project_id: pid.clone(),
                reason: "agent_settled".into(),
                delta_text: "tool write ok: Wrote index.html".into(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .unwrap()
        .expect("checkpoint ran");
    assert_eq!(out.tool_calls_executed, 4);

    // Lease must now be WaitingForUser (blocking auto-dispatch!).
    let updated_lease = registry.get_active_lease(&pid).await.unwrap().unwrap();
    assert_eq!(updated_lease.state, LeaseState::WaitingForUser);
    assert!(updated_lease.state.blocks_auto_dispatch());

    // OutsideStackChanged MUST perform 0 LLM calls while lease is WaitingForUser!
    let zero_call = HarnessProjectOrganizer::new(MockModel::new()).with_workers(workers);
    let skipped = zero_call
        .handle_trigger(
            ProjectFloorTrigger::OutsideStackChanged {
                project_id: pid.clone(),
                reason: "queue updated".into(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .unwrap();
    assert!(
        skipped.is_none(),
        "WaitingForUser lease must block automated OutsideStackChanged dispatch"
    );

    // Explicitly brokering both wi-1 and wi-2 back to Active unlocks the lease.
    let broker_mock = MockModel::new();
    broker_mock
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "tc-b1",
                "broker_lease",
                json!({
                    "claimed_work_ids": [wi1.id.to_string(), wi2.id.to_string()],
                    "state": "active",
                    "note": "User approved bundling wi-1 and wi-2"
                }),
            )],
        ))
        .push_response(ModelResponse::text("Brokered wi-1 and wi-2 into active lease."));
    let broker_org = HarnessProjectOrganizer::new(broker_mock);
    let _ = broker_org
        .handle_trigger(
            ProjectFloorTrigger::ThreadCheckpoint {
                project_id: pid.clone(),
                reason: "user_approved".into(),
                delta_text: String::new(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .unwrap();

    let rebrokered = registry.get_active_lease(&pid).await.unwrap().unwrap();
    assert_eq!(rebrokered.state, LeaseState::Active);
    assert_eq!(
        rebrokered.claimed_work_ids,
        vec![WorkItemId::new("wi-1"), WorkItemId::new("wi-2")]
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn anti_polling_guard_and_graceful_max_turns_recovery_prevent_false_failures() {
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("learno");
    registry
        .register_project(Project::new("learno", "Learno").with_summary("Kids lessons"))
        .await
        .unwrap();

    // 1) Repeated `inspect_working_thread` polling short-circuits on the 3rd call with STOP POLLING.
    let poll_mock = MockModel::new();
    poll_mock
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "tc-p1",
                "inspect_working_thread",
                json!({"tail_count": 5}),
            )],
        ))
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "tc-p2",
                "inspect_working_thread",
                json!({"tail_count": 5}),
            )],
        ))
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "tc-p3",
                "inspect_working_thread",
                json!({"tail_count": 5}),
            )],
        ))
        .push_response(ModelResponse::text(
            "Stopped polling after hook guard; awaiting agent_settled.",
        ));

    let organizer = HarnessProjectOrganizer::new(poll_mock);
    let (ev_tx, mut ev_rx) = broadcast::channel(64);
    let out = organizer
        .handle_trigger(
            ProjectFloorTrigger::ThreadCheckpoint {
                project_id: pid.clone(),
                reason: "poll_test".into(),
                delta_text: String::new(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .unwrap()
        .expect("checkpoint ran");
    assert_eq!(out.tool_calls_executed, 3);

    let mut saw_stop_polling = false;
    while let Ok(ev) = ev_rx.try_recv() {
        if let CategorizerEvent::ProjectToolCallCompleted {
            tool_call_id,
            tool_name,
            result_summary,
            ..
        } = ev
            && tool_call_id == "tc-p3"
            && tool_name == "inspect_working_thread"
            && result_summary.contains("STOP POLLING")
        {
            saw_stop_polling = true;
        }
    }
    assert!(
        saw_stop_polling,
        "3rd inspect_working_thread call in one run must be short-circuited with STOP POLLING"
    );

    // 2) If a stubborn model still hits the 12-turn cap AFTER mutating the stack, return graceful
    // Ok summarizing the real action taken instead of a misleading `failed to update stack` error.
    let stubborn_mutating = MockModel::new();
    stubborn_mutating.push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "tc-add",
            "add_todo",
            json!({
                "title": "Delete Learno scaffold",
                "prompt": "Delete the local workspace",
                "priority": 0
            }),
        )],
    ));
    for i in 0..15 {
        stubborn_mutating.push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                format!("tc-loop-{i}"),
                "inspect_working_thread",
                json!({"tail_count": 4}),
            )],
        ));
    }
    let organizer_mut = HarnessProjectOrganizer::new(stubborn_mutating);
    let req = ProjectOrganizeRequest {
        call_id: "call-mut-cap".into(),
        burst_id: BurstId::generate(),
        project_id: pid.clone(),
        intent: ClauseIntent::NewWork,
        title: "Delete Learno scaffold".into(),
        directive: "Delete the local workspace".into(),
        priority: 0,
        source_message_ids: vec!["msg-10".into()],
        target_work_id: None,
        history_tail: Vec::new(),
        global_context: registry.global_context().await.unwrap(),
        project_context: String::new(),
    };
    let recovered = organizer_mut
        .organize(req, &registry, &ev_tx)
        .await
        .expect("mutating run hitting max_turns should recover gracefully");
    assert!(recovered.mutated_stack);
    assert!(
        recovered.summary.contains("Queued wi-1"),
        "expected real completed action in summary, got: {}",
        recovered.summary
    );

    // 3) Conversely, a zero-mutation runaway that never changed stack state still returns Err.
    let stubborn_noop = MockModel::new();
    for i in 0..15 {
        stubborn_noop.push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                format!("tc-noop-{i}"),
                "inspect_working_thread",
                json!({"tail_count": 4}),
            )],
        ));
    }
    let organizer_noop = HarnessProjectOrganizer::new(stubborn_noop);
    let err = organizer_noop
        .handle_trigger(
            ProjectFloorTrigger::ThreadCheckpoint {
                project_id: pid.clone(),
                reason: "noop_cap".into(),
                delta_text: String::new(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .expect_err("zero-mutation max_turns runaway must still surface as an error");
    assert!(
        err.to_string().contains("maximum turns (12) exceeded"),
        "unexpected error: {err}"
    );
}
