use std::sync::Arc;

use anvil_categorizer::{
    CategorizerEvent, ClauseIntent, OutboundBatchConfig, OutboundChatBus, ProjectFloorTrigger,
    ProjectOrganizeRequest, ProjectStackOrganizer,
};
use anvil_messages::{BurstId, InMemoryHistoryStore};
use anvil_project_manager::{
    HarnessProjectOrganizer, build_stack_contract_markdown,
    build_stack_contract_markdown_for_harness,
};
use anvil_projects::{
    AgentProfile, AgentTrigger, ContextPolicy, HarnessKind, InMemoryKnowledgeBase,
    InMemoryProjectStore, LeaseAccess, LeaseState, LocalGitLogReader, NewHarnessEvent, NewWorkItem,
    Project, ProjectId, ProjectRegistry, ProjectSignalPacket, ProjectSignalSourceKind, StackLease,
    WorkItemId, WorkItemStatus, WorkerId, WorkspaceBinding,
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

#[tokio::test]
async fn coordinate_worktrees_enforces_soft_override_anti_habit_guard_and_renders_contract() {
    let base = std::env::temp_dir().join(format!(
        "anvil-pm-wt-test-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let runtime_dir = base.join("runtime");
    let main_repo = base.join("repo");
    std::fs::create_dir_all(&main_repo).unwrap();

    let git = |dir: &std::path::Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&main_repo, &["init", "-b", "master"]);
    git(&main_repo, &["config", "user.email", "pm@anvil.local"]);
    git(&main_repo, &["config", "user.name", "Anvil PM"]);
    std::fs::create_dir_all(main_repo.join("src/core")).unwrap();
    std::fs::write(main_repo.join("src/core/lib.rs"), "pub fn ok() {}\n").unwrap();
    git(&main_repo, &["add", "."]);
    git(&main_repo, &["commit", "-m", "init"]);

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("wt-policy-demo");
    registry
        .register_project(Project::new("wt-policy-demo", "WT Policy Demo"))
        .await
        .unwrap();
    let canon_main = std::fs::canonicalize(&main_repo)
        .unwrap()
        .to_string_lossy()
        .to_string();
    registry
        .bind_workspace(
            &pid,
            WorkspaceBinding::on_worker("local", &canon_main)
                .with_git_verified(true)
                .with_branch("master"),
        )
        .await
        .unwrap();
    registry
        .enqueue(
            &pid,
            NewWorkItem::new("Parallel UI + Core Pass", "Coordinate worktrees cleanly"),
        )
        .await
        .unwrap();

    let workers = WorkerRegistry::with_local_defaults(runtime_dir).await;
    let outbound = Arc::new(
        OutboundChatBus::spawn(
            Arc::new(InMemoryHistoryStore::new()),
            None,
            OutboundBatchConfig::default(),
        )
        .unwrap(),
    );

    // Scripted PM turns exercising default desired_worktree_limit = 3:
    // 1) create feat/one (2/3 within default limit 3)
    // 2) create feat/two (3/3 at default limit 3)
    // 3) create feat/three (4/3 silent +1 soft-override with concrete reason -> succeeds, streak=1)
    // 4) attempt create feat/four (5/3 -> refused by anti-habit guard!)
    // 5) checkout feat/one -> active workspace updates
    // 6) remove feat/three (delete_branch=true) -> count drops to 3/3, streak resets to 0!
    // 7) final summary
    let mock = MockModel::new();
    mock.push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "wt-1",
            "coordinate_worktrees",
            json!({ "action": "create", "branch": "feat/one", "base_ref": "master" }),
        )],
    ))
    .push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "wt-2",
            "coordinate_worktrees",
            json!({ "action": "create", "branch": "feat/two", "base_ref": "master" }),
        )],
    ))
    .push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "wt-3",
            "coordinate_worktrees",
            json!({
                "action": "create",
                "branch": "feat/three",
                "base_ref": "master",
                "reason": "Isolate Claude UI pass overlapping src/core while Codex finishes refactor"
            }),
        )],
    ))
    .push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "wt-4",
            "coordinate_worktrees",
            json!({
                "action": "create",
                "branch": "feat/four",
                "base_ref": "master",
                "reason": "Want another one"
            }),
        )],
    ))
    .push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "wt-5",
            "coordinate_worktrees",
            json!({ "action": "checkout", "worktree_path": "feat/one" }),
        )],
    ))
    .push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "wt-6",
            "coordinate_worktrees",
            json!({
                "action": "remove",
                "worktree_path": "feat/three",
                "delete_branch": true
            }),
        )],
    ))
    .push_response(ModelResponse::text(
        "Coordinated worktrees on wt-policy-demo and consolidated back within desired limit 3.",
    ));

    let organizer = HarnessProjectOrganizer::new(mock)
        .with_workers(workers.clone())
        .with_outbound(outbound);
    let (ev_tx, mut ev_rx) = broadcast::channel(64);

    let out = organizer
        .handle_trigger(
            ProjectFloorTrigger::OutsideStackChanged {
                project_id: pid.clone(),
                reason: "coordinate_worktrees_test".into(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .expect("floor run ok")
        .expect("organizer output");
    assert_eq!(out.tool_calls_executed, 6);

    // Check hook results: wt-1 ok (2/3), wt-2 ok (3/3), wt-3 ok (4/3 silent +1), wt-4 failed (anti-habit guard), wt-5 ok, wt-6 ok.
    let mut results = Vec::new();
    while let Ok(ev) = ev_rx.try_recv() {
        if let CategorizerEvent::ProjectToolCallCompleted {
            tool_call_id,
            tool_name,
            success,
            result_summary,
            ..
        } = ev
            && tool_name == "coordinate_worktrees"
        {
            results.push((tool_call_id, success, result_summary));
        }
    }
    assert_eq!(results.len(), 6);
    assert!(results[0].1, "wt-1 within limit should succeed: {}", results[0].2);
    assert!(results[1].1, "wt-2 at limit should succeed: {}", results[1].2);
    assert!(results[2].1, "wt-3 silent +1 should succeed: {}", results[2].2);
    assert!(
        results[2].2.contains("Silent +1 soft-override"),
        "expected soft-override summary, got: {}",
        results[2].2
    );
    assert!(!results[3].1, "wt-4 must be blocked by anti-habit guard");
    assert!(results[3].2.contains("Anti-habit soft-limit guard"));
    assert!(results[4].1, "wt-5 checkout should succeed: {}", results[4].2);
    assert!(results[5].1, "wt-6 remove should succeed: {}", results[5].2);

    // After removing feat/three, active workspace is feat/one, total worktrees == 3, streak reset to 0.
    let proj = registry.get_project(&pid).await.unwrap().unwrap();
    assert_eq!(proj.properties.desired_worktree_limit, 3);
    assert_eq!(proj.properties.consecutive_worktree_overrides, 0);
    let active_ws = proj.properties.git_repo.as_acquired().unwrap();
    assert_eq!(active_ws.default_branch.as_deref(), Some("feat/one"));

    // Contract markdown contains worktree budget & non-timid consolidation playbook.
    let contract = build_stack_contract_markdown(&registry, &pid).await;
    assert!(contract.contains("## WORKTREE BUDGET & CONSOLIDATION CONTRACT"));
    assert!(contract.contains("desired_worktree_limit: `3`"));
    assert!(contract.contains("refs/anvil-backup/"));
    assert!(contract.contains("feat/one"));

    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn coordinate_worktrees_set_limit_enforces_bounded_step_reason_and_anti_habit_guard() {
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("wt-set-limit-guard");
    registry
        .register_project(Project::new("wt-set-limit-guard", "Worktree Set Limit Guard"))
        .await
        .unwrap();
    registry
        .enqueue(
            &pid,
            NewWorkItem::new("Tune worktree budget", "Exercise coordinate_worktrees(set_limit)"),
        )
        .await
        .unwrap();
    // Simulate an active override streak (streak = 1) at default limit 3.
    registry
        .set_worktree_override_state(&pid, 1, Some("prior override".into()))
        .await
        .unwrap();

    let base = std::env::temp_dir().join(format!("anvil-wt-set-limit-{}", uuid::Uuid::new_v4()));
    let runtime_dir = base.join("runtime");
    let repo_dir = base.join("repo");
    std::fs::create_dir_all(&runtime_dir).unwrap();
    std::fs::create_dir_all(&repo_dir).unwrap();
    registry
        .bind_workspace(
            &pid,
            WorkspaceBinding::on_worker("local", repo_dir.to_string_lossy().to_string())
                .with_git_verified(true)
                .with_branch("master"),
        )
        .await
        .unwrap();
    let workers = WorkerRegistry::with_local_defaults(runtime_dir).await;
    let outbound = Arc::new(
        OutboundChatBus::spawn(
            Arc::new(InMemoryHistoryStore::new()),
            None,
            OutboundBatchConfig::default(),
        )
        .unwrap(),
    );

    let mock = MockModel::new();
    // 1) Raising while override_streak=1 must be rejected by anti-habit guard.
    mock.push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "sl-1",
            "coordinate_worktrees",
            json!({
                "action": "set_limit",
                "desired_limit": 4,
                "reason": "Want another concurrent worktree slot"
            }),
        )],
    ))
    // 2) Lowering from 3 -> 2 is always allowed even while streak=1.
    .push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "sl-2",
            "coordinate_worktrees",
            json!({ "action": "set_limit", "desired_limit": 2 }),
        )],
    ))
    .push_response(ModelResponse::text("Lowered worktree limit to 2."));

    let organizer = HarnessProjectOrganizer::new(mock)
        .with_workers(workers.clone())
        .with_outbound(outbound.clone());
    let (ev_tx, mut ev_rx) = broadcast::channel(32);

    organizer
        .handle_trigger(
            ProjectFloorTrigger::OutsideStackChanged {
                project_id: pid.clone(),
                reason: "set_limit_streak_guard".into(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .expect("floor run ok");

    let mut pass1 = Vec::new();
    while let Ok(ev) = ev_rx.try_recv() {
        if let CategorizerEvent::ProjectToolCallCompleted {
            tool_call_id,
            success,
            result_summary,
            ..
        } = ev
        {
            pass1.push((tool_call_id, success, result_summary));
        }
    }
    assert_eq!(pass1.len(), 2);
    assert!(!pass1[0].1, "sl-1 raise during streak>0 must be refused");
    assert!(pass1[0].2.contains("Anti-habit soft-limit guard"));
    assert!(pass1[1].1, "sl-2 lower must succeed: {}", pass1[1].2);
    assert_eq!(
        registry.get_project(&pid).await.unwrap().unwrap().properties.desired_worktree_limit,
        2
    );

    // Clear streak to 0 and verify +2 jump and missing-reason +1 raise are blocked while +1 with reason succeeds.
    registry.set_worktree_override_state(&pid, 0, None).await.unwrap();
    let mock2 = MockModel::new();
    mock2
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "sl-3",
                "coordinate_worktrees",
                json!({
                    "action": "set_limit",
                    "desired_limit": 5,
                    "reason": "Need 3 more parallel branches immediately"
                }),
            )],
        ))
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "sl-4",
                "coordinate_worktrees",
                json!({ "action": "set_limit", "desired_limit": 3 }),
            )],
        ))
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "sl-5",
                "coordinate_worktrees",
                json!({
                    "action": "set_limit",
                    "desired_limit": 3,
                    "reason": "Need isolated UI worktree alongside backend refactor"
                }),
            )],
        ))
        .push_response(ModelResponse::text("Raised limit by +1 to 3 with concrete justification."));

    let organizer2 = HarnessProjectOrganizer::new(mock2)
        .with_workers(workers)
        .with_outbound(outbound);
    let (ev_tx2, mut ev_rx2) = broadcast::channel(32);
    organizer2
        .handle_trigger(
            ProjectFloorTrigger::OutsideStackChanged {
                project_id: pid.clone(),
                reason: "set_limit_step_and_reason_guard".into(),
            },
            &registry,
            &ev_tx2,
        )
        .await
        .expect("floor run 2 ok");

    let mut pass2 = Vec::new();
    while let Ok(ev) = ev_rx2.try_recv() {
        if let CategorizerEvent::ProjectToolCallCompleted {
            tool_call_id,
            success,
            result_summary,
            ..
        } = ev
        {
            pass2.push((tool_call_id, success, result_summary));
        }
    }
    assert_eq!(pass2.len(), 3);
    assert!(!pass2[0].1, "sl-3 jump >+1 must be refused");
    assert!(pass2[0].2.contains("at most +1 per call"));
    assert!(!pass2[1].1, "sl-4 raise without reason must be refused");
    assert!(pass2[1].2.contains("requires a concrete `reason`"));
    assert!(pass2[2].1, "sl-5 +1 raise with reason must succeed: {}", pass2[2].2);
    assert_eq!(
        registry.get_project(&pid).await.unwrap().unwrap().properties.desired_worktree_limit,
        3
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn checkpoint_blocks_duplicate_result_publish_unless_run_completed_open_work() {
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("bobba");
    registry
        .register_project(Project::new("bobba", "Bobba"))
        .await
        .unwrap();
    let wi1 = registry
        .enqueue(&pid, NewWorkItem::new("Scaffold CLI", "Build scaffold"))
        .await
        .unwrap();
    registry.claim_next(&pid).await.unwrap();
    // Simulate an earlier `scheduled_tick` that already transitioned wi-1 -> completed.
    registry
        .sync_work_status(
            &pid,
            &wi1.id,
            WorkItemStatus::Completed,
            Some("Already completed in scheduled_tick".into()),
        )
        .await
        .unwrap();

    let history = Arc::new(InMemoryHistoryStore::new());
    let outbound = Arc::new(
        OutboundChatBus::spawn(
            Arc::clone(&history) as Arc<dyn anvil_messages::HistoryStore>,
            None,
            OutboundBatchConfig {
                quiet_window_ms: 10,
                max_window_ms: 40,
                max_items: 4,
                ..OutboundBatchConfig::default()
            },
        )
        .unwrap(),
    );

    // Run 1: stale `agent_settled` checkpoint tries `keep_stack_unchanged` + `publish_update(result)`.
    // It MUST be visibly blocked with `BLOCKED DUPLICATE RESULT` and publish zero items!
    let mock1 = MockModel::new();
    mock1
        .push_response(ModelResponse::tool_calls(
            "",
            vec![
                ToolCall::new(
                    "dup-1",
                    "keep_stack_unchanged",
                    json!({ "reason": "wi-1 is already completed" }),
                ),
                ToolCall::new(
                    "dup-2",
                    "publish_update",
                    json!({
                        "kind": "result",
                        "content": "Completed wi-1: Bobba CLI scaffold is complete.",
                        "requires_reply": false
                    }),
                ),
            ],
        ))
        .push_response(ModelResponse::text(
            "wi-1 was already completed; skipped duplicate publish.",
        ));

    let organizer1 = HarnessProjectOrganizer::new(mock1).with_outbound(Arc::clone(&outbound) as Arc<dyn anvil_categorizer::OutboundPublisher>);
    let (ev_tx1, mut ev_rx1) = broadcast::channel(32);
    let out1 = organizer1
        .handle_trigger(
            ProjectFloorTrigger::ThreadCheckpoint {
                project_id: pid.clone(),
                reason: "agent_settled".into(),
                delta_text: "codex settled (idle)".into(),
            },
            &registry,
            &ev_tx1,
        )
        .await
        .expect("checkpoint 1 ok")
        .expect("output 1");
    assert!(!out1.published_to_outbound);

    let mut blocked_event_seen = false;
    while let Ok(ev) = ev_rx1.try_recv() {
        if let CategorizerEvent::ProjectToolCallCompleted {
            tool_name,
            success,
            result_summary,
            ..
        } = ev
            && tool_name == "publish_update"
        {
            assert!(!success, "duplicate result publish must fail visibly");
            assert!(
                result_summary.contains("BLOCKED DUPLICATE RESULT"),
                "expected BLOCKED DUPLICATE RESULT in summary, got: {result_summary}"
            );
            blocked_event_seen = true;
        }
    }
    assert!(blocked_event_seen, "expected visible ProjectToolCallCompleted for blocked result");
    let deliveries1 = outbound.flush_now().await;
    assert!(
        deliveries1.is_empty(),
        "blocked duplicate result must NOT reach OutboundChatBus: {deliveries1:?}"
    );

    // Run 2: legitimate checkpoint transitions open wi-2 -> completed, THEN calls publish_update(result).
    // That MUST succeed and deliver 1 `result` update onto OutboundChatBus!
    let wi2 = registry
        .enqueue(&pid, NewWorkItem::new("Circle sim", "Add circle sim"))
        .await
        .unwrap();
    registry.claim_next(&pid).await.unwrap();

    let mock2 = MockModel::new();
    mock2
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "ok-1",
                "sync_work_status",
                json!({
                    "work_id": wi2.id.as_str(),
                    "status": "completed",
                    "note": "Circle sim tests pass"
                }),
            )],
        ))
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "ok-2",
                "publish_update",
                json!({
                    "kind": "result",
                    "content": "Completed wi-2: circle simulation implemented and tested.",
                    "requires_reply": false
                }),
            )],
        ))
        .push_response(ModelResponse::text("Marked wi-2 complete and published result."));

    let organizer2 = HarnessProjectOrganizer::new(mock2).with_outbound(Arc::clone(&outbound) as Arc<dyn anvil_categorizer::OutboundPublisher>);
    let (ev_tx2, mut ev_rx2) = broadcast::channel(32);
    let out2 = organizer2
        .handle_trigger(
            ProjectFloorTrigger::ThreadCheckpoint {
                project_id: pid.clone(),
                reason: "agent_settled".into(),
                delta_text: "codex settled (idle)".into(),
            },
            &registry,
            &ev_tx2,
        )
        .await
        .expect("checkpoint 2 ok")
        .expect("output 2");
    assert!(out2.published_to_outbound);

    let mut allowed_event_seen = false;
    while let Ok(ev) = ev_rx2.try_recv() {
        if let CategorizerEvent::ProjectToolCallCompleted {
            tool_name,
            success,
            ..
        } = ev
            && tool_name == "publish_update"
        {
            assert!(success, "legitimate completion result publish must succeed");
            allowed_event_seen = true;
        }
    }
    assert!(allowed_event_seen);
    let deliveries2 = outbound.flush_now().await;
    assert_eq!(deliveries2.len(), 1);
    assert!(deliveries2[0].content.contains("circle simulation"));
}

#[tokio::test]
async fn multi_builder_concurrent_leases_enforce_disjoint_scopes_and_render_peer_contracts() {
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("pulse-flags");
    registry
        .register_project(
            Project::new("pulse-flags", "Pulse Flags")
                .with_summary("Rust backend (Codex) + Vite UI (Claude)")
                .with_workspace(
                    WorkspaceBinding::local("/tmp/pulse-flags-demo").with_git_verified(true),
                ),
        )
        .await
        .unwrap();

    let mock = MockModel::new();
    // Turn 1: Queue wi-1 (codex) + wi-2 (claude)
    mock.push_response(ModelResponse::tool_calls(
        "",
        vec![
            ToolCall::new(
                "mb-1",
                "add_todo",
                json!({
                    "title": "Rust rollout API",
                    "prompt": "Add PATCH /api/flags/:key in backend/",
                    "priority": 5,
                    "agent_name": "codex"
                }),
            ),
            ToolCall::new(
                "mb-2",
                "add_todo",
                json!({
                    "title": "Vite rollout UI",
                    "prompt": "Build interactive sliders in frontend/",
                    "priority": 5,
                    "agent_name": "claude"
                }),
            ),
        ],
    ))
    // Turn 2: Broker Codex backend lease on backend/** + docs/API_CONTRACT.md
    .push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "mb-3",
            "broker_lease",
            json!({
                "claimed_work_ids": ["wi-1"],
                "state": "active",
                "harness": "codex",
                "role": "backend",
                "owned_paths": ["backend/**", "docs/API_CONTRACT.md"],
                "note": "Codex owns Rust API & contract"
            }),
        )],
    ))
    // Turn 3: Attempt overlapping Claude lease on backend/src/flags.rs -> MUST FAIL with LEASE CONFLICT!
    .push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "mb-4",
            "broker_lease",
            json!({
                "claimed_work_ids": ["wi-2"],
                "state": "active",
                "harness": "claude",
                "role": "ui",
                "owned_paths": ["frontend/**", "backend/src/flags.rs"],
                "note": "Conflicting test lease"
            }),
        )],
    ))
    // Turn 4: Broker clean disjoint Claude lease on frontend/** -> MUST SUCCEED concurrently with Codex!
    .push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "mb-5",
            "broker_lease",
            json!({
                "claimed_work_ids": ["wi-2"],
                "state": "active",
                "harness": "claude",
                "role": "ui",
                "owned_paths": ["frontend/**"],
                "note": "Claude owns Vite UI only"
            }),
        )],
    ))
    // Turn 5: Inspect working thread -> must report BOTH open leases
    .push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "mb-6",
            "inspect_working_thread",
            json!({ "tail_count": 5 }),
        )],
    ))
    .push_response(ModelResponse::text(
        "Brokered concurrent disjoint leases for codex (wi-1, backend/**) and claude (wi-2, frontend/**).",
    ));

    let organizer = HarnessProjectOrganizer::new(mock);
    let (ev_tx, mut ev_rx) = broadcast::channel(64);

    let global_context = registry.global_context().await.unwrap();
    let out = organizer
        .organize(
            ProjectOrganizeRequest {
                call_id: "call-multi-builder".into(),
                burst_id: BurstId::generate(),
                project_id: pid.clone(),
                intent: ClauseIntent::NewWork,
                title: "Build Rust API + Vite UI in parallel".into(),
                directive: "Use Codex for backend/** and Claude for frontend/** with disjoint leases.".into(),
                priority: 5,
                source_message_ids: vec!["msg-mb-1".into()],
                target_work_id: None,
                history_tail: Vec::new(),
                global_context,
                project_context: String::new(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .expect("pm run ok");
    assert_eq!(out.tool_calls_executed, 6);

    let mut saw_conflict = false;
    let mut saw_both_in_inspect = false;
    while let Ok(ev) = ev_rx.try_recv() {
        if let CategorizerEvent::ProjectToolCallCompleted {
            tool_call_id,
            success,
            result_summary,
            ..
        } = ev
        {
            if tool_call_id == "mb-4" {
                assert!(!success, "overlapping lease must be rejected");
                assert!(result_summary.contains("LEASE CONFLICT"));
                saw_conflict = true;
            }
            if tool_call_id == "mb-6" {
                assert!(success);
                assert!(result_summary.contains("active_leases (2)"));
                saw_both_in_inspect = true;
            }
        }
    }
    assert!(saw_conflict, "expected deterministic LEASE CONFLICT rejection");
    assert!(saw_both_in_inspect, "expected inspect_working_thread to show both open leases");

    // Verify both leases remain open concurrently in ProjectRegistry
    let open_leases = registry.list_active_leases(&pid).await.unwrap();
    assert_eq!(open_leases.len(), 2);

    // Verify per-harness stack-contract.md gives each builder its OWN scope and peer DO NOT TOUCH!
    let codex_md =
        build_stack_contract_markdown_for_harness(&registry, &pid, HarnessKind::Codex).await;
    assert!(codex_md.contains("YOUR OWNED PATHS (Authorized To Edit):"));
    assert!(codex_md.contains("backend/**"));
    assert!(codex_md.contains("PEER ACTIVE BUILDERS"));
    assert!(codex_md.contains("STRICT DO NOT TOUCH"));
    assert!(codex_md.contains("frontend/**"));
    assert!(codex_md.contains("Rust rollout API"));
    assert!(codex_md.contains("ACTIVE WORK ON PEER BUILDERS"));

    let claude_md =
        build_stack_contract_markdown_for_harness(&registry, &pid, HarnessKind::Claude).await;
    assert!(claude_md.contains("frontend/**"));
    assert!(claude_md.contains("STRICT DO NOT TOUCH"));
    assert!(claude_md.contains("backend/**"));
    assert!(claude_md.contains("Vite rollout UI"));

    // Activate BOTH wi-1 (codex) and wi-2 (claude) concurrently, then complete the 2nd active item (wi-2)
    // in a checkpoint run while wi-1 is still active -> publish_update(kind="result") MUST succeed!
    registry
        .sync_work_status(&pid, &WorkItemId::new("wi-1"), WorkItemStatus::Active, None)
        .await
        .unwrap();
    registry
        .sync_work_status(&pid, &WorkItemId::new("wi-2"), WorkItemStatus::Active, None)
        .await
        .unwrap();

    let history = Arc::new(anvil_messages::InMemoryHistoryStore::new());
    let outbound = Arc::new(
        anvil_categorizer::OutboundChatBus::spawn(
            history,
            None,
            anvil_categorizer::OutboundBatchConfig {
                quiet_window_ms: 10_000,
                max_window_ms: 60_000,
                ..anvil_categorizer::OutboundBatchConfig::default()
            },
        )
        .unwrap(),
    );
    let mock_chk = MockModel::new();
    mock_chk
        .push_response(ModelResponse::tool_calls(
            "",
            vec![
                ToolCall::new(
                    "chk-1",
                    "sync_work_status",
                    json!({
                        "work_id": "wi-2",
                        "status": "completed",
                        "note": "Vite rollout UI built and verified"
                    }),
                ),
                ToolCall::new(
                    "chk-2",
                    "broker_lease",
                    json!({
                        "action": "settle",
                        "harness": "claude",
                        "claimed_work_ids": ["wi-2"],
                        "note": "Frontend complete"
                    }),
                ),
            ],
        ))
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "chk-3",
                "publish_update",
                json!({
                    "kind": "result",
                    "content": "Frontend UI (wi-2) is complete and verified while Codex finishes backend wi-1.",
                    "requires_reply": false
                }),
            )],
        ))
        .push_response(ModelResponse::text("Published frontend completion result."));

    let organizer_chk = HarnessProjectOrganizer::new(mock_chk)
        .with_outbound(Arc::clone(&outbound) as Arc<dyn anvil_categorizer::OutboundPublisher>);
    let (ev_tx2, mut ev_rx2) = broadcast::channel(32);
    let chk_out = organizer_chk
        .handle_trigger(
            ProjectFloorTrigger::ThreadCheckpoint {
                project_id: pid.clone(),
                reason: "agent_settled:claude".into(),
                delta_text: "claude settled (idle)".into(),
            },
            &registry,
            &ev_tx2,
        )
        .await
        .expect("checkpoint ok")
        .expect("checkpoint output");
    assert!(
        chk_out.published_to_outbound,
        "completing 2nd concurrent active item (wi-2) must allow publish_update(result)"
    );
    let mut saw_pub_ok = false;
    while let Ok(ev) = ev_rx2.try_recv() {
        if let CategorizerEvent::ProjectToolCallCompleted {
            tool_name,
            success,
            ..
        } = ev
            && tool_name == "publish_update"
        {
            assert!(success, "publish_update(result) for wi-2 must NOT be blocked");
            saw_pub_ok = true;
        }
    }
    assert!(saw_pub_ok);
    let deliveries = outbound.flush_now().await;
    assert_eq!(deliveries.len(), 1);
    assert!(
        deliveries[0].content.contains("Frontend UI"),
        "unexpected outbound content: {}",
        deliveries[0].content
    );
}

#[tokio::test]
async fn specialist_agent_hub_and_spoke_readonly_lease_and_composed_skills() {
    let tmp = std::env::temp_dir().join(format!(
        "anvil-pm-specialist-test-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let skill_dir = tmp.join(".anvil/skills/rust-api-rules");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "# Rust API Rules\nAlways keep docs/API_CONTRACT.md in sync with routes.\n",
    )
    .unwrap();
    std::fs::write(tmp.join("README.md"), "# Demo\n").unwrap();

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("spec-demo");
    registry
        .register_project(
            Project::new("spec-demo", "Spec Demo")
                .with_summary("Demo for ReadOnly leases, composed skills, and specialist agents")
                .with_workspace(
                    WorkspaceBinding::local(tmp.to_string_lossy().to_string())
                        .with_git_verified(true),
                ),
        )
        .await
        .unwrap();

    let wi1 = registry
        .enqueue(&pid, NewWorkItem::new("Add stats endpoint", "Implement /stats"))
        .await
        .unwrap();

    // Register a ReadOnly Specialist Agent profile with Manual + OnAgentSettled triggers.
    let profile = AgentProfile::new(
        pid.clone(),
        "spec-auditor",
        "Spec & Rules Auditor",
        "Verifies API contract alignment and runs deterministic checks after builder settles.",
        "Run the check command, verify API contract alignment, and submit_report back to the PM.",
    )
    .with_access(LeaseAccess::ReadOnly)
    .with_context_policy(ContextPolicy::Strict)
    .with_skills(["rust-api-rules"])
    .with_allowed_tools(["read_file", "run_check_command"])
    .with_allowed_commands(["echo"])
    .with_triggers(vec![
        AgentTrigger::Manual,
        AgentTrigger::OnAgentSettled {
            harnesses: vec!["codex".into()],
            path_globs: vec!["backend/**".into()],
        },
    ]);
    registry.upsert_agent_profile(profile).await.unwrap();

    // Part 1: Broker a ReadWrite Codex lease AND a concurrent ReadOnly Claude lease on the SAME work item
    // with explicit composed skill `rust-api-rules`, then invoke `spec-auditor` via `invoke_agent`.
    let mock1 = MockModel::new();
    // PM Turn 1: Broker Codex RW lease + Claude RO lease (same work_id + whole workspace MUST coexist!)
    mock1
        .push_response(ModelResponse::tool_calls(
            "",
            vec![
                ToolCall::new(
                    "sp-1",
                    "broker_lease",
                    json!({
                        "claimed_work_ids": [wi1.id.as_str()],
                        "state": "active",
                        "harness": "codex",
                        "role": "backend",
                        "access": "read_write",
                        "owned_paths": ["backend/**"],
                        "skills": ["rust-api-rules"],
                        "context_policy": "project_only"
                    }),
                ),
                ToolCall::new(
                    "sp-2",
                    "broker_lease",
                    json!({
                        "claimed_work_ids": [wi1.id.as_str()],
                        "state": "active",
                        "harness": "claude",
                        "role": "reviewer",
                        "access": "read_only",
                        "skills": ["rust-api-rules"],
                        "context_policy": "strict"
                    }),
                ),
            ],
        ))
        // PM Turn 2: Call `invoke_agent` -> triggers inner specialist harness (consumes next 3 responses!)
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "sp-3",
                "invoke_agent",
                json!({
                    "profile_id": "spec-auditor",
                    "task": "Verify API contract alignment for wi-1",
                    "target_harness": "codex"
                }),
            )],
        ))
        // Specialist Turn 1 (inside `invoke_agent`): run allowlisted check command
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "spec-cmd-1",
                "run_check_command",
                json!({ "command": "echo contract-check-ok" }),
            )],
        ))
        // Specialist Turn 2: submit structured findings back to PM
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "spec-sub-1",
                "submit_report",
                json!({
                    "outcome": "findings",
                    "summary": "Missing docs/API_CONTRACT.md entry for /stats.",
                    "findings": ["docs/API_CONTRACT.md does not document GET /stats"],
                    "suggested_next_step": "Follow up with codex to document GET /stats before settling."
                }),
            )],
        ))
        // Specialist Turn 3: final text
        .push_response(ModelResponse::text("Submitted findings to PM."))
        // PM Turn 3: final PM text acknowledging hub-and-spoke report
        .push_response(ModelResponse::text(
            "Brokered RW codex + RO claude leases and received findings from spec-auditor.",
        ));

    let organizer1 = HarnessProjectOrganizer::new(mock1);
    let (ev_tx1, mut ev_rx1) = broadcast::channel(64);
    let global_context = registry.global_context().await.unwrap();
    let out1 = organizer1
        .organize(
            ProjectOrganizeRequest {
                call_id: "call-spec-1".into(),
                burst_id: BurstId::generate(),
                project_id: pid.clone(),
                intent: ClauseIntent::NewWork,
                title: "Broker RW+RO leases and run specialist".into(),
                directive: "Run codex RW + claude RO and invoke spec-auditor.".into(),
                priority: 5,
                source_message_ids: vec!["m-spec-1".into()],
                target_work_id: None,
                history_tail: Vec::new(),
                global_context,
                project_context: String::new(),
            },
            &registry,
            &ev_tx1,
        )
        .await
        .expect("organize with specialist ok");
    assert_eq!(out1.tool_calls_executed, 3);

    // Confirm BOTH RW and RO leases persisted concurrently with skills + context_policy.
    let active_leases = registry.list_active_leases(&pid).await.unwrap();
    assert_eq!(active_leases.len(), 2, "RO lease must coexist with RW lease");
    let claude_lease = active_leases
        .iter()
        .find(|l| l.harness_kind == HarnessKind::Claude)
        .expect("claude RO lease");
    assert_eq!(claude_lease.access, LeaseAccess::ReadOnly);
    assert_eq!(claude_lease.context_policy, ContextPolicy::Strict);
    assert_eq!(claude_lease.skills, vec!["rust-api-rules".to_string()]);

    // Confirm composed skill & READ-ONLY banner render inside Claude's stack-contract.md!
    let claude_md =
        build_stack_contract_markdown_for_harness(&registry, &pid, HarnessKind::Claude).await;
    assert!(claude_md.contains("access: `read_only`"));
    assert!(claude_md.contains("READ-ONLY LEASE"));
    assert!(claude_md.contains("## COMPOSED SKILLS"));
    assert!(claude_md.contains("Always keep docs/API_CONTRACT.md in sync with routes."));

    // Confirm SpecialistAgentUpdated lifecycle events + PM receiving rendered findings via invoke_agent!
    let mut spec_statuses = Vec::new();
    let mut invoke_tool_result = String::new();
    while let Ok(ev) = ev_rx1.try_recv() {
        match ev {
            CategorizerEvent::SpecialistAgentUpdated {
                profile_id,
                status,
                findings,
                skills,
                ..
            } => {
                assert_eq!(profile_id, "spec-auditor");
                assert_eq!(skills, vec!["rust-api-rules".to_string()]);
                if status == "findings" {
                    assert_eq!(findings.len(), 1);
                }
                spec_statuses.push(status);
            }
            CategorizerEvent::ProjectToolCallCompleted {
                tool_name,
                success,
                result_summary,
                ..
            } if tool_name == "invoke_agent" => {
                assert!(success);
                invoke_tool_result = result_summary;
            }
            _ => {}
        }
    }
    assert_eq!(spec_statuses, vec!["running", "findings"]);
    assert!(
        invoke_tool_result.contains("spec-auditor") && invoke_tool_result.contains("findings"),
        "expected invoke_agent to return specialist report to PM, got: {invoke_tool_result}"
    );

    // Part 2: Automatic `OnAgentSettled` trigger on `agent_settled:codex` runs `spec-auditor` BEFORE PM turns!
    let mock2 = MockModel::new();
    // Specialist auto-triggered turn 1: submit_report(pass)
    mock2
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "auto-sub-1",
                "submit_report",
                json!({
                    "outcome": "pass",
                    "summary": "API contract and tests verified after codex fix.",
                    "findings": [],
                    "suggested_next_step": "Safe to settle codex lease."
                }),
            )],
        ))
        // Specialist auto-triggered turn 2: done
        .push_response(ModelResponse::text("Auto audit passed."))
        // PM checkpoint turn 1: keep_stack_unchanged
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "pm-chk-1",
                "keep_stack_unchanged",
                json!({ "reason": "Specialist passed; acknowledged" }),
            )],
        ))
        // PM checkpoint turn 2: final text
        .push_response(ModelResponse::text("Auto specialist passed; ready to settle."));

    let organizer2 = HarnessProjectOrganizer::new(mock2);
    let (ev_tx2, mut ev_rx2) = broadcast::channel(64);
    let chk = organizer2
        .handle_trigger(
            ProjectFloorTrigger::ThreadCheckpoint {
                project_id: pid.clone(),
                reason: "agent_settled:codex".into(),
                delta_text: "codex updated backend/src/routes.rs and docs/API_CONTRACT.md".into(),
            },
            &registry,
            &ev_tx2,
        )
        .await
        .expect("auto specialist checkpoint ok")
        .expect("checkpoint output");
    assert_eq!(chk.tool_calls_executed, 1);

    let mut auto_statuses = Vec::new();
    while let Ok(ev) = ev_rx2.try_recv() {
        if let CategorizerEvent::SpecialistAgentUpdated {
            profile_id,
            trigger,
            status,
            ..
        } = ev
        {
            assert_eq!(profile_id, "spec-auditor");
            assert_eq!(trigger, "agent_settled:codex");
            auto_statuses.push(status);
        }
    }
    assert_eq!(auto_statuses, vec!["running", "pass"]);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn internal_stack_drained_signal_summons_specialist_proposes_agy_grill_me_with_work_history() {
    let tmp = std::env::temp_dir().join(format!(
        "anvil-pm-drain-test-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let skill_dir = tmp.join(".anvil/skills/grill-me");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "# Grill Me\nInterrogate completed implementation assumptions and edge cases.\n",
    )
    .unwrap();

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("pulse-flags");
    registry
        .register_project(
            Project::new("pulse-flags", "Pulse Flags")
                .with_summary("Rust + Vite flags")
                .with_workspace(
                    WorkspaceBinding::local(tmp.to_string_lossy().to_string())
                        .with_git_verified(true),
                ),
        )
        .await
        .unwrap();

    // Complete 2 user-origin work items so Completed Work Stack History is populated.
    let wi1 = registry
        .enqueue(&pid, NewWorkItem::new("Stats API", "Add GET /api/flags/stats").with_agent("codex"))
        .await
        .unwrap();
    let wi2 = registry
        .enqueue(&pid, NewWorkItem::new("Stats Bar", "Show stats bar in UI").with_agent("claude"))
        .await
        .unwrap();
    registry
        .sync_work_status(&pid, &wi1.id, WorkItemStatus::Completed, Some("Added GET /api/flags/stats + tests".into()))
        .await
        .unwrap();
    registry
        .sync_work_status(&pid, &wi2.id, WorkItemStatus::Completed, Some("Added dashboard stats bar".into()))
        .await
        .unwrap();

    let profile = AgentProfile::new(
        pid.clone(),
        "post-batch-griller",
        "Post-Batch Griller",
        "When the stack drains, proposes an AGY read-only grill-me review over completed work history.",
        "Call propose_work_item targeting agy with grill-me skill and read_only access, then submit_report.",
    )
    .with_triggers(vec![AgentTrigger::OnStackDrained {
        ignore_internal_work: true,
    }]);
    registry.upsert_agent_profile(profile).await.unwrap();

    let mock = MockModel::new();
    // Specialist turn 1: propose_work_item for agy + grill-me
    mock.push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "sp-prop-1",
            "propose_work_item",
            json!({
                "title": "AGY Grill-Me Review of wi-1 & wi-2",
                "prompt": "Run grill-me against the new stats endpoint and dashboard bar.",
                "priority": 5,
                "target_harness": "agy",
                "access": "read_only",
                "skills": ["grill-me"],
                "role": "griller"
            }),
        )],
    ))
    // Specialist turn 2: submit_report
    .push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "sp-sub-1",
            "submit_report",
            json!({
                "outcome": "findings",
                "summary": "Proposed AGY grill-me session over completed batch [wi-1, wi-2].",
                "findings": ["Ready for post-batch architectural grill-me pass"],
                "suggested_next_step": "Enqueue wi-3 with origin internal:post-batch-griller and dispatch agy."
            }),
        )],
    ))
    // Specialist turn 3: text
    .push_response(ModelResponse::text("Proposed AGY grill-me review."))
    // PM turn 1: enqueue wi-3 with internal origin + broker ReadOnly AGY lease with grill-me skill
    .push_response(ModelResponse::tool_calls(
        "",
        vec![
            ToolCall::new(
                "pm-add-1",
                "add_todo",
                json!({
                    "title": "AGY Grill-Me Review of wi-1 & wi-2",
                    "prompt": "Run grill-me against the new stats endpoint and dashboard bar.",
                    "priority": 5,
                    "agent_name": "agy",
                    "origin": "internal:post-batch-griller"
                }),
            ),
            ToolCall::new(
                "pm-lease-1",
                "broker_lease",
                json!({
                    "claimed_work_ids": ["wi-3"],
                    "state": "active",
                    "harness": "agy",
                    "role": "griller",
                    "access": "read_only",
                    "skills": ["grill-me"],
                    "context_policy": "project_only"
                }),
            ),
        ],
    ))
    .push_response(ModelResponse::text("Enqueued internal wi-3 and brokered AGY ReadOnly lease with grill-me."));

    let organizer = HarnessProjectOrganizer::new(mock);
    let (ev_tx, mut ev_rx) = broadcast::channel(64);
    let mut sig = ProjectSignalPacket::new(
        "sig-lst-test",
        pid.clone(),
        ProjectSignalSourceKind::Listener,
        "post-batch-griller",
        "Post-Batch Griller",
        "stack_drained",
        "Work stack drained after [wi-2, wi-1]",
    );
    sig.completed_work_ids = vec!["wi-2".into(), "wi-1".into()];
    sig.profile_id = Some("post-batch-griller".into());

    let out = organizer
        .handle_trigger(
            ProjectFloorTrigger::InternalSignal {
                project_id: pid.clone(),
                signal: Box::new(sig),
            },
            &registry,
            &ev_tx,
        )
        .await
        .expect("internal signal handled")
        .expect("pm output");
    assert_eq!(out.tool_calls_executed, 2);

    // Verify wi-3 persisted with internal origin (preventing infinite OnStackDrained loops!)
    let stack = registry.project_stack(&pid).await.unwrap();
    let wi3 = stack
        .queued
        .iter()
        .find(|w| w.id.as_str() == "wi-3")
        .expect("wi-3 queued");
    assert_eq!(wi3.origin, "internal:post-batch-griller");
    assert!(wi3.is_internal());

    // Verify AGY's stack-contract.md includes BOTH Completed Work Stack History (wi-1, wi-2) AND composed grill-me skill!
    let agy_md = build_stack_contract_markdown_for_harness(&registry, &pid, HarnessKind::Agy).await;
    assert!(agy_md.contains("## COMPLETED WORK STACK HISTORY"));
    assert!(agy_md.contains("Added GET /api/flags/stats + tests"));
    assert!(agy_md.contains("Added dashboard stats bar"));
    assert!(agy_md.contains("## COMPOSED SKILLS"));
    assert!(agy_md.contains("Interrogate completed implementation assumptions and edge cases."));
    assert!(agy_md.contains("READ-ONLY LEASE"));

    // Verify causal order: SchedulerPingedAgent wakes the Agent FIRST, and ONLY THEN does
    // the Agent deliver its proposal (`ProjectSignalEmitted` with `source_kind = "agent"`) to the PM!
    let mut causal_events = Vec::new();
    while let Ok(ev) = ev_rx.try_recv() {
        match ev {
            CategorizerEvent::SchedulerPingedAgent {
                source_kind,
                profile_id,
                ..
            } => causal_events.push(format!("wake:{source_kind}->{profile_id}")),
            CategorizerEvent::ProjectSignalEmitted {
                source_kind,
                source_id,
                ..
            } => causal_events.push(format!("dock:{source_kind}:{source_id}")),
            _ => {}
        }
    }
    assert_eq!(
        causal_events,
        vec![
            "wake:listener->post-batch-griller",
            "dock:agent:post-batch-griller"
        ]
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn schedule_task_persists_one_shot_and_interval_and_hard_enforces_harness_and_model_obligations() {
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("pulse-flags");
    registry
        .register_project(Project::new("pulse-flags", "Pulse Flags").with_summary("Feature flag service"))
        .await
        .unwrap();
    registry
        .upsert_agent_profile(AgentProfile::new_global(
            "drift-watch",
            "Drift Watch",
            "Checks API schema drift.",
            "Inspect API schemas read-only.",
        ))
        .await
        .unwrap();

    // Turn 1: PM creates a one-shot task + an interval task via `schedule_task`, and queues wi-1 with hard required_harness + required_model.
    // Turn 2: PM attempts to broker_lease with WRONG harness ("codex") -> MUST be rejected in Rust!
    // Turn 3: PM attempts to broker_lease with right harness ("agy") + WRONG model ("gpt-6.2-sol") -> MUST be rejected in Rust!
    // Turn 4: PM brokers lease with exact required harness ("agy") + required model ("gemini-4-neon-high") -> MUST succeed!
    let mock = MockModel::new();
    mock.push_response(ModelResponse::tool_calls(
        "",
        vec![
            ToolCall::new(
                "tc-sch-1",
                "schedule_task",
                json!({
                    "action": "create",
                    "title": "One-shot AGY review",
                    "prompt": "Run read-only grill-me check on Pulse Flags.",
                    "after_secs": 30,
                    "required_harness": "agy",
                    "required_model": "gemini-4-neon-high"
                }),
            ),
            ToolCall::new(
                "tc-sch-2",
                "schedule_task",
                json!({
                    "action": "create",
                    "title": "Hourly drift watch",
                    "prompt": "Check API schema drift.",
                    "interval_secs": 3600,
                    "target_agent_id": "drift-watch"
                }),
            ),
            ToolCall::new(
                "tc-add-1",
                "add_todo",
                json!({
                    "title": "Obliged AGY review",
                    "prompt": "Audit /api/flags/stats with AGY.",
                    "priority": 5,
                    "required_harness": "agy",
                    "required_model": "gemini-4-neon-high"
                }),
            ),
        ],
    ))
    .push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "tc-lease-wrong-harness",
            "broker_lease",
            json!({
                "claimed_work_ids": ["wi-1"],
                "state": "active",
                "harness": "codex",
                "model": "gemini-4-neon-high",
                "access": "read_only"
            }),
        )],
    ))
    .push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "tc-lease-wrong-model",
            "broker_lease",
            json!({
                "claimed_work_ids": ["wi-1"],
                "state": "active",
                "harness": "agy",
                "model": "gpt-6.2-sol",
                "access": "read_only"
            }),
        )],
    ))
    .push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "tc-lease-ok",
            "broker_lease",
            json!({
                "claimed_work_ids": ["wi-1"],
                "state": "active",
                "harness": "agy",
                "model": "gemini-4-neon-high",
                "access": "read_only",
                "skills": ["grill-me"]
            }),
        )],
    ))
    .push_response(ModelResponse::text(
        "Scheduled both tasks and obliged AGY + gemini-4-neon-high.",
    ));

    let organizer = HarnessProjectOrganizer::new(mock);
    let (ev_tx, mut ev_rx) = broadcast::channel(64);
    let global_context = registry.global_context().await.unwrap();
    let plinth = registry.project_plinth(&pid, 1000, 3).await.unwrap();

    let out = organizer
        .organize(
            ProjectOrganizeRequest {
                call_id: "call-sch-1".into(),
                burst_id: BurstId::generate(),
                project_id: pid.clone(),
                intent: ClauseIntent::NewWork,
                title: "Schedule & oblige AGY".into(),
                directive: "Schedule a one-shot check and hourly drift check, and oblige AGY gemini-4-neon-high.".into(),
                priority: 5,
                source_message_ids: vec!["m-1".into()],
                target_work_id: None,
                history_tail: vec![],
                global_context,
                project_context: plinth.snapshot.render_compact(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .expect("organizer succeeded");
    assert_eq!(out.tool_calls_executed, 6);

    // 1. Both durable scheduled tasks persisted with exact schedule kinds & obligations!
    let tasks = registry.list_scheduled_tasks(Some(&pid)).await.unwrap();
    assert_eq!(tasks.len(), 2);
    let oneshot = tasks
        .iter()
        .find(|t| t.title == "One-shot AGY review")
        .expect("one-shot task persisted");
    assert_eq!(oneshot.required_harness.as_deref(), Some("agy"));
    assert_eq!(oneshot.required_model.as_deref(), Some("gemini-4-neon-high"));
    let recurring = tasks
        .iter()
        .find(|t| t.title == "Hourly drift watch")
        .expect("interval task persisted");
    assert!(matches!(
        recurring.schedule,
        anvil_projects::ScheduleKind::Interval { interval_secs: 3600, .. }
    ));
    assert!(matches!(
        &recurring.target,
        anvil_projects::ScheduleTarget::RunAgent { profile_id, .. } if profile_id == "drift-watch"
    ));

    // 2. Verify tool call results proved Rust hard-rejected wrong harness & wrong model, then accepted exact match!
    let mut rejected_wrong_harness = false;
    let mut rejected_wrong_model = false;
    let mut accepted_exact = false;
    while let Ok(ev) = ev_rx.try_recv() {
        if let CategorizerEvent::ProjectToolCallCompleted {
            tool_call_id,
            success,
            result_summary,
            ..
        } = ev
        {
            if tool_call_id == "tc-lease-wrong-harness" {
                assert!(!success, "wrong harness must fail");
                assert!(result_summary.contains("HARD CONSTRAINT VIOLATION"));
                rejected_wrong_harness = true;
            } else if tool_call_id == "tc-lease-wrong-model" {
                assert!(!success, "wrong model must fail");
                assert!(result_summary.contains("HARD CONSTRAINT VIOLATION"));
                rejected_wrong_model = true;
            } else if tool_call_id == "tc-lease-ok" {
                assert!(success, "matching harness+model must succeed: {result_summary}");
                accepted_exact = true;
            }
        }
    }
    assert!(rejected_wrong_harness, "must reject mismatched harness");
    assert!(rejected_wrong_model, "must reject mismatched model");
    assert!(accepted_exact, "must accept exact matching harness and model");

    // 3. Only the obliged AGY lease exists on the project!
    let leases = registry.list_active_leases(&pid).await.unwrap();
    assert_eq!(leases.len(), 1);
    assert_eq!(leases[0].harness_kind, HarnessKind::Agy);
}

#[derive(Clone)]
struct SlowTrackingModel {
    inner: MockModel,
    delay: std::time::Duration,
    in_flight: Arc<std::sync::atomic::AtomicUsize>,
    max_concurrent: Arc<std::sync::atomic::AtomicUsize>,
    seen_prompts: Arc<std::sync::Mutex<Vec<String>>>,
}

#[async_trait::async_trait]
impl harness::prelude::Model for SlowTrackingModel {
    fn name(&self) -> &str {
        "slow-tracking-mock"
    }

    async fn complete(
        &self,
        request: harness::prelude::ModelRequest,
        ctx: &harness::prelude::RunContext,
    ) -> harness::Result<ModelResponse> {
        let now = self
            .in_flight
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        self.max_concurrent
            .fetch_max(now, std::sync::atomic::Ordering::SeqCst);
        let prompt_text = request
            .messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        if let Ok(mut guard) = self.seen_prompts.lock() {
            guard.push(prompt_text);
        }
        tokio::time::sleep(self.delay).await;
        let res = self.inner.complete(request, ctx).await;
        self.in_flight
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        res
    }
}

#[tokio::test]
async fn pm_inbox_serializes_concurrent_chat_and_impatient_timer_without_stale_snapshot_race() {
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("pulse-flags");
    registry
        .register_project(
            Project::new("pulse-flags", "Pulse Flags").with_summary("Feature flag service"),
        )
        .await
        .unwrap();

    // Turn 1 (Chat): creates wi-1 via add_todo, then finishes.
    // Turn 2 (Impatient Scheduler interval arriving concurrently): sees wi-1 in its post-lock fresh snapshot and calls keep_stack_unchanged!
    let mock = MockModel::new();
    mock.push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "tc-chat-add",
            "add_todo",
            json!({
                "title": "Add /api/flags/stats endpoint",
                "prompt": "Implement GET /api/flags/stats and tests.",
                "priority": 5
            }),
        )],
    ))
    .push_response(ModelResponse::text(
        "Queued wi-1 to implement GET /api/flags/stats.",
    ))
    .push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "tc-sched-hold",
            "keep_stack_unchanged",
            json!({
                "reason": "wi-1 is still queued/not finished yet; holding off grill-me review."
            }),
        )],
    ))
    .push_response(ModelResponse::text(
        "Held off early grill-me review while wi-1 is still open.",
    ));

    let in_flight = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let max_concurrent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen_prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
    let tracked_model = SlowTrackingModel {
        inner: mock,
        delay: std::time::Duration::from_millis(80),
        in_flight: Arc::clone(&in_flight),
        max_concurrent: Arc::clone(&max_concurrent),
        seen_prompts: Arc::clone(&seen_prompts),
    };

    let organizer = Arc::new(HarnessProjectOrganizer::new(tracked_model));
    let (ev_tx, mut ev_rx) = broadcast::channel(128);
    let global_context = registry.global_context().await.unwrap();
    let stale_plinth = registry.project_plinth(&pid, 1000, 3).await.unwrap();

    let org_chat = Arc::clone(&organizer);
    let reg_chat = registry.clone();
    let tx_chat = ev_tx.clone();
    let pid_chat = pid.clone();
    let chat_task = tokio::spawn(async move {
        org_chat
            .organize(
                ProjectOrganizeRequest {
                    call_id: "call-chat-race".into(),
                    burst_id: BurstId::generate(),
                    project_id: pid_chat,
                    intent: ClauseIntent::NewWork,
                    title: "Add /api/flags/stats".into(),
                    directive: "Build GET /api/flags/stats with tests.".into(),
                    priority: 5,
                    source_message_ids: vec!["m-race-1".into()],
                    target_work_id: None,
                    history_tail: vec![],
                    global_context,
                    project_context: stale_plinth.snapshot.render_compact(),
                },
                &reg_chat,
                &tx_chat,
            )
            .await
            .expect("chat organize succeeds")
    });

    // Give Chat 20ms to acquire the per-project PM Inbox lock, then fire the impatient scheduler ping right on top of it!
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    let org_sched = Arc::clone(&organizer);
    let reg_sched = registry.clone();
    let tx_sched = ev_tx.clone();
    let pid_sched = pid.clone();
    let sched_task = tokio::spawn(async move {
        let sig = ProjectSignalPacket::new(
            "sig-impatient-1",
            pid_sched.clone(),
            ProjectSignalSourceKind::Scheduler,
            "sched-impatient-1",
            "Impatient Grill-Me Check",
            "scheduled_interval",
            "Is it time for a read-only AGY grill-me session yet?",
        );
        org_sched
            .handle_trigger(
                ProjectFloorTrigger::InternalSignal {
                    project_id: pid_sched,
                    signal: Box::new(sig),
                },
                &reg_sched,
                &tx_sched,
            )
            .await
            .expect("scheduler trigger succeeds")
    });

    let (chat_out, sched_out) = tokio::join!(chat_task, sched_task);
    assert_eq!(chat_out.unwrap().tool_calls_executed, 1);
    assert_eq!(sched_out.unwrap().unwrap().tool_calls_executed, 1);

    // 1. ZERO concurrent PM LLM overlap on the same project!
    assert_eq!(
        max_concurrent.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "PM Inbox Queue must strictly serialize concurrent Chat + Scheduler turns per project"
    );

    // 2. Second turn (impatient scheduler) MUST see wi-1 created by the first turn (zero stale snapshot)!
    let prompts = seen_prompts.lock().unwrap().clone();
    assert!(prompts.len() >= 3, "expected prompts from both turns, got {}", prompts.len());
    let sched_turn_prompt = prompts
        .iter()
        .find(|p| p.contains("Impatient Grill-Me Check") || p.contains("Courier Docking Pad Delivery"))
        .expect("expected scheduler turn prompt");
    assert!(
        sched_turn_prompt.contains("wi-1") && sched_turn_prompt.contains("Add /api/flags/stats"),
        "queued second turn must refresh live ProjectStack AFTER acquiring PM Inbox lock; got:\n{sched_turn_prompt}"
    );

    // 3. PmInboxUpdated telemetry must show queued depth >= 1 during contention and drain cleanly at the end!
    let mut saw_queued_scheduler = false;
    let mut last_inbox: Option<(bool, usize)> = None;
    while let Ok(ev) = ev_rx.try_recv() {
        if let CategorizerEvent::PmInboxUpdated {
            project_id,
            active,
            queued,
        } = ev
            && project_id == "pulse-flags"
        {
            if active.as_ref().is_some_and(|a| a.source_kind == "chat")
                && queued.iter().any(|q| q.source_kind == "scheduler")
            {
                saw_queued_scheduler = true;
            }
            last_inbox = Some((active.is_some(), queued.len()));
        }
    }
    assert!(
        saw_queued_scheduler,
        "expected PmInboxUpdated showing scheduler envelope queued behind active chat turn"
    );
    assert_eq!(
        last_inbox,
        Some((false, 0)),
        "PM Inbox Queue must drain cleanly to idle after both turns complete"
    );
}

#[tokio::test]
async fn wake_shared_agent_returns_none_and_skips_pm_delivery_on_quiet_noop() {
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("pulse-flags");
    registry
        .register_project(
            Project::new("pulse-flags", "Pulse Flags").with_summary("Feature flag service"),
        )
        .await
        .unwrap();
    let wi = registry
        .enqueue(
            &pid,
            NewWorkItem::new("Build flag health endpoint", "Implement /api/flags/health")
                .with_priority(5),
        )
        .await
        .unwrap();
    let lease = StackLease::new(
        "lease-pulse-flags-pi-busy",
        pid.clone(),
        "thread-pi-1",
        WorkerId::new("local"),
        HarnessKind::Pi,
        1,
        vec![wi.id.clone()],
    );
    registry.upsert_lease(lease).await.unwrap();

    let profile = AgentProfile::new(
        "*",
        "grill-me-scout",
        "Grill-Me Scout",
        "Read-only readiness probe",
        "Check active leases; return noop if a read_write builder is still active.",
    );
    registry.upsert_agent_profile(profile).await.unwrap();

    let mock = MockModel::new();
    mock.push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "tc-noop",
            "submit_report",
            json!({
                "outcome": "noop",
                "summary": "wi-1 is still actively leased to pi; staying quiet without waking PM.",
                "findings": []
            }),
        )],
    ))
    .push_response(ModelResponse::text("Staying quiet while pi is busy."));

    let seen_prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
    let tracking = SlowTrackingModel {
        inner: mock,
        delay: std::time::Duration::from_millis(1),
        in_flight: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        max_concurrent: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        seen_prompts: Arc::clone(&seen_prompts),
    };
    let organizer = HarnessProjectOrganizer::new(tracking);
    let (ev_tx, mut ev_rx) = broadcast::channel(64);

    let packet = organizer
        .wake_shared_agent(
            anvil_categorizer::AgentWakeRequest {
                wake_id: "wake-noop-1".into(),
                source_kind: "scheduler".into(),
                source_id: "sched-test-1".into(),
                source_label: "Readiness Probe".into(),
                project_id: pid.clone(),
                profile_id: "grill-me-scout".into(),
                trigger_reason: "scheduled_interval:15s".into(),
                context_prompt: "Check if wi-1 is settled for grill-me.".into(),
                completed_work_ids: vec![],
                required_harness: Some("agy".into()),
                required_model: Some("gemini-4-neon-high".into()),
                skills: vec!["grill-me".into()],
                target_url: None,
                launch_hint: None,
                target_node: None,
            },
            &registry,
            &ev_tx,
        )
        .await
        .expect("wake_shared_agent succeeds");

    assert!(
        packet.is_none(),
        "quiet noop must return None so NO Courier Bot or PM turn is triggered!"
    );

    // Prompt sent to the Shared Read-Only Agent MUST include live active builder leases!
    let prompts = seen_prompts.lock().unwrap().clone();
    assert!(
        prompts
            .iter()
            .any(|p| p.contains("lease-pulse-flags-pi-busy") && p.contains("Live Project Stack & Active Builder Leases")),
        "Shared Agent Hall wake context must include live active leases"
    );

    let mut saw_noop = false;
    let mut saw_signal = false;
    while let Ok(ev) = ev_rx.try_recv() {
        match ev {
            CategorizerEvent::SpecialistAgentUpdated {
                profile_id, status, ..
            } if profile_id == "grill-me-scout" && status == "noop" => {
                saw_noop = true;
            }
            CategorizerEvent::ProjectSignalEmitted { .. } => {
                saw_signal = true;
            }
            _ => {}
        }
    }
    assert!(saw_noop, "expected SpecialistAgentUpdated with status=noop");
    assert!(!saw_signal, "quiet noop must never emit ProjectSignalEmitted");
}

#[tokio::test]
async fn shared_agent_self_tunes_overly_frequent_calling_schedule_via_tune_schedule() {
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("pulse-flags");
    registry
        .register_project(
            Project::new("pulse-flags", "Pulse Flags").with_summary("Feature flag service"),
        )
        .await
        .unwrap();
    let wi = registry
        .enqueue(
            &pid,
            NewWorkItem::new("Build flag stats", "Add /api/flags/stats").with_priority(5),
        )
        .await
        .unwrap();
    registry
        .upsert_lease(StackLease::new(
            "lease-pulse-flags-pi-active",
            pid.clone(),
            "thread-pi-1",
            WorkerId::new("local"),
            HarnessKind::Pi,
            1,
            vec![wi.id.clone()],
        ))
        .await
        .unwrap();
    registry
        .upsert_agent_profile(AgentProfile::new(
            "*",
            "grill-me-scout",
            "Grill-Me Scout",
            "Read-only readiness probe",
            "Self-tune aggressive intervals when builder is still active.",
        ))
        .await
        .unwrap();

    let mut sched = anvil_projects::ScheduledTask::new_interval(
        pid.clone(),
        "Impatient 15s Grill-Me Check",
        "Check readiness for grill-me review.",
        15,
        anvil_projects::ScheduleTarget::run_agent("grill-me-scout"),
    );
    sched.fire_count = 2;
    sched.consecutive_noops = 1;
    let sched_id = sched.id.clone();
    registry.upsert_scheduled_task(sched).await.unwrap();

    let mut proj_rx = registry.subscribe();
    let mock = MockModel::new();
    mock.push_response(ModelResponse::tool_calls(
        "",
        vec![
            ToolCall::new(
                "tc-tune",
                "tune_schedule",
                json!({
                    "action": "update_interval",
                    "interval_secs": 45,
                    "reason": "15s pings are too frequent while pi is still coding wi-1; backing off to 45s."
                }),
            ),
            ToolCall::new(
                "tc-noop",
                "submit_report",
                json!({
                    "outcome": "noop",
                    "summary": "Backed off interval from 15s to 45s while pi works on wi-1.",
                    "findings": []
                }),
            ),
        ],
    ))
    .push_response(ModelResponse::text(
        "Self-tuned interval to 45s and stayed quiet.",
    ));

    let seen_prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
    let tracking = SlowTrackingModel {
        inner: mock,
        delay: std::time::Duration::from_millis(1),
        in_flight: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        max_concurrent: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        seen_prompts: Arc::clone(&seen_prompts),
    };
    let organizer = HarnessProjectOrganizer::new(tracking);
    let (ev_tx, _ev_rx) = broadcast::channel(64);

    let pkt = organizer
        .wake_shared_agent(
            anvil_categorizer::AgentWakeRequest {
                wake_id: "wake-tune-1".into(),
                source_kind: "scheduler".into(),
                source_id: sched_id.clone(),
                source_label: "Impatient 15s Grill-Me Check".into(),
                project_id: pid.clone(),
                profile_id: "grill-me-scout".into(),
                trigger_reason: "scheduled_interval:15s".into(),
                context_prompt: "Check readiness for grill-me review.".into(),
                completed_work_ids: vec![],
                required_harness: Some("agy".into()),
                required_model: Some("gemini-4-neon-high".into()),
                skills: vec!["grill-me".into()],
                target_url: None,
                launch_hint: None,
                target_node: None,
            },
            &registry,
            &ev_tx,
        )
        .await
        .expect("wake succeeds");

    // 1. Quiet noop means ZERO Courier Bot and ZERO PM wake!
    assert!(pkt.is_none());

    // 2. Agent prompt included Calling Schedule Self-Awareness!
    let prompts = seen_prompts.lock().unwrap().clone();
    assert!(
        prompts
            .iter()
            .any(|p| p.contains("Calling Schedule Self-Awareness") && p.contains(&sched_id)),
        "wake prompt must expose calling schedule cadence and tune_schedule tool"
    );

    // 3. Schedule persisted cleanly with updated 45s interval & reason!
    let updated = registry
        .get_scheduled_task(&sched_id)
        .await
        .unwrap()
        .expect("schedule persisted");
    assert!(matches!(
        updated.schedule,
        anvil_projects::ScheduleKind::Interval { interval_secs: 45, .. }
    ));
    assert!(
        updated
            .last_tuned_reason
            .as_deref()
            .unwrap_or("")
            .contains("backing off to 45s")
    );

    // 4. ProjectEvent::ScheduledTaskChanged emitted with action="self_tuned"!
    let mut saw_self_tuned = false;
    while let Ok(ev) = proj_rx.try_recv() {
        if let anvil_projects::ProjectEvent::ScheduledTaskChanged { task, action } = ev
            && task.id == sched_id
            && action == "self_tuned"
        {
            saw_self_tuned = true;
        }
    }
    assert!(saw_self_tuned, "expected ScheduledTaskChanged(action=self_tuned)");
}

#[derive(Clone)]
struct ProcessContextInspectModel {
    inner: MockModel,
    seen_system_prompts: Arc<std::sync::Mutex<Vec<String>>>,
    seen_tool_names: Arc<std::sync::Mutex<Vec<Vec<String>>>>,
}

#[async_trait::async_trait]
impl harness::prelude::Model for ProcessContextInspectModel {
    fn name(&self) -> &str {
        "process-context-inspect-mock"
    }

    async fn complete(
        &self,
        request: harness::prelude::ModelRequest,
        ctx: &harness::prelude::RunContext,
    ) -> harness::Result<ModelResponse> {
        let mut combined = request.system_prompt.clone().unwrap_or_default();
        for m in &request.messages {
            combined.push('\n');
            combined.push_str(&m.content);
        }
        let tools: Vec<String> = request.tools.iter().map(|t| t.name.clone()).collect();
        self.seen_system_prompts.lock().unwrap().push(combined);
        self.seen_tool_names.lock().unwrap().push(tools);
        self.inner.complete(request, ctx).await
    }
}

#[tokio::test]
async fn process_context_auto_registers_ask_project_manager_and_injects_full_stacks() {
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("pulse-flags");
    registry
        .register_project(Project::new("pulse-flags", "Pulse Flags").with_summary("Rust flag service"))
        .await
        .unwrap();
    let wi1 = registry
        .enqueue(
            &pid,
            NewWorkItem::new(
                "Add /api/flags/health",
                "Implement unauthenticated liveness endpoint returning JSON ok.",
            )
            .with_priority(10),
        )
        .await
        .unwrap();
    registry.claim_next(&pid).await.unwrap();
    registry
        .steer(
            &pid,
            Some(&wi1.id),
            "Keep response flat JSON without nested db object.",
            vec![],
        )
        .await
        .unwrap();
    registry
        .enqueue(
            &pid,
            NewWorkItem::new("Add /api/flags/stats", "Return total and enabled flag counts.")
                .with_priority(5),
        )
        .await
        .unwrap();
    registry
        .write_kb(
            &pid,
            "api-design-notes",
            "API Design Notes",
            "Keep /api/flags/health unauthenticated and intentionally omit DB ping since flags live in memory.",
        )
        .await
        .unwrap();

    // 1. Agent WITH `["project-stacks", "pm-confer"]` gets FULL live stacks + AUTO-REGISTERED `ask_project_manager`
    let scout_with_confer = AgentProfile::new_global(
        "grill-me-scout",
        "Grill-Me Scout",
        "Readiness scout",
        "Inspect stacks and optionally confer with PM.",
    )
    .with_process_contexts(["project-stacks", "pm-confer"]);
    registry
        .upsert_agent_profile(scout_with_confer.clone())
        .await
        .unwrap();

    let mock_a = MockModel::new();
    mock_a
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "tc-rep-a",
                "submit_report",
                json!({
                    "outcome": "pass",
                    "summary": "Reviewed full stack context.",
                    "findings": []
                }),
            )],
        ))
        .push_response(ModelResponse::text("Done."));
    let seen_sys_a = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen_tools_a = Arc::new(std::sync::Mutex::new(Vec::new()));
    let model_a = ProcessContextInspectModel {
        inner: mock_a,
        seen_system_prompts: Arc::clone(&seen_sys_a),
        seen_tool_names: Arc::clone(&seen_tools_a),
    };
    let (ev_tx, _ev_rx) = broadcast::channel(64);
    let _rep_a = anvil_project_manager::run_specialist_agent(
        model_a,
        &pid,
        &scout_with_confer,
        None,
        "manual",
        "Inspect current stack.",
        None,
        Some(anvil_project_manager::SpecialistRuntimeDeps::new(
            registry.clone(),
        )),
        &ev_tx,
    )
    .await;

    let sys_a = seen_sys_a.lock().unwrap()[0].clone();
    let tools_a = seen_tools_a.lock().unwrap()[0].clone();
    assert!(
        sys_a.contains("Add /api/flags/health"),
        "full active stack item must be injected"
    );
    assert!(
        sys_a.contains("Keep response flat JSON"),
        "steering notes must be injected"
    );
    assert!(
        sys_a.contains("Add /api/flags/stats"),
        "queued stack item must be injected"
    );
    assert!(sys_a.contains("api-design-notes"), "KB index must be injected");
    assert!(
        sys_a.contains("Process Context: `pm-confer`"),
        "pm-confer directive must be injected"
    );
    assert!(
        tools_a.iter().any(|t| t == "ask_project_manager"),
        "attaching `pm-confer` must auto-register `ask_project_manager` (got: {tools_a:?})"
    );

    // 2. Agent WITH ONLY `["project-stacks"]` (context-only, 0 auto tools!) gets stacks but NO `ask_project_manager`
    let context_only_agent = AgentProfile::new_global(
        "drift-watch",
        "Drift Watch",
        "Stacks-only agent",
        "Inspect stacks without conferring.",
    )
    .with_process_contexts(["project-stacks"]);
    let mock_b = MockModel::new();
    mock_b
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "tc-rep-b",
                "submit_report",
                json!({
                    "outcome": "pass",
                    "summary": "Checked stacks only.",
                    "findings": []
                }),
            )],
        ))
        .push_response(ModelResponse::text("Done."));
    let seen_sys_b = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen_tools_b = Arc::new(std::sync::Mutex::new(Vec::new()));
    let model_b = ProcessContextInspectModel {
        inner: mock_b,
        seen_system_prompts: Arc::clone(&seen_sys_b),
        seen_tool_names: Arc::clone(&seen_tools_b),
    };
    let _rep_b = anvil_project_manager::run_specialist_agent(
        model_b,
        &pid,
        &context_only_agent,
        None,
        "manual",
        "Inspect current stack.",
        None,
        Some(anvil_project_manager::SpecialistRuntimeDeps::new(
            registry.clone(),
        )),
        &ev_tx,
    )
    .await;

    let sys_b = seen_sys_b.lock().unwrap()[0].clone();
    let tools_b = seen_tools_b.lock().unwrap()[0].clone();
    assert!(sys_b.contains("Add /api/flags/health"));
    assert!(
        !tools_b.iter().any(|t| t == "ask_project_manager"),
        "context-only `project-stacks` must NOT auto-register `ask_project_manager` (got: {tools_b:?})"
    );
}

/// Model that simulates a slow active working PM turn (`350ms` holding `pm_inbox`) while
/// concurrently handling a read-only PM side-thread consultation (`ask_project_manager`) cleanly!
#[derive(Clone)]
struct ConcurrentWorkingAndReadOnlyPmModel {
    working_pm_entered: Arc<tokio::sync::Notify>,
    working_pm_finished_at: Arc<std::sync::Mutex<Option<std::time::Instant>>>,
    ro_pm_tools_seen: Arc<std::sync::Mutex<Vec<String>>>,
    scout_step: Arc<std::sync::atomic::AtomicUsize>,
    ro_pm_step: Arc<std::sync::atomic::AtomicUsize>,
    working_pm_step: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait::async_trait]
impl harness::prelude::Model for ConcurrentWorkingAndReadOnlyPmModel {
    fn name(&self) -> &str {
        "concurrent-working-and-ro-pm-mock"
    }

    async fn complete(
        &self,
        request: harness::prelude::ModelRequest,
        _ctx: &harness::prelude::RunContext,
    ) -> harness::Result<ModelResponse> {
        let sys = request.system_prompt.as_deref().unwrap_or("");

        if sys.starts_with("You are a simultaneous, NON-BLOCKING **Read-Only Project Manager Side-Thread**") {
            let step = self
                .ro_pm_step
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if step == 0 {
                *self.ro_pm_tools_seen.lock().unwrap() =
                    request.tools.iter().map(|t| t.name.clone()).collect();
                return Ok(ModelResponse::tool_calls(
                    "",
                    vec![ToolCall::new(
                        "tc-ro-kb",
                        "read_kb",
                        json!({ "slug": "api-design-notes" }),
                    )],
                ));
            }
            return Ok(ModelResponse::text(
                "Per KB `api-design-notes`, omitting DB ping and auth on /api/flags/health is intentional because flags live in memory.",
            ));
        }

        if sys.starts_with("You are a focused Floor Specialist Agent") {
            let step = self
                .scout_step
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return match step {
                0 => Ok(ModelResponse::tool_calls(
                    "",
                    vec![ToolCall::new(
                        "tc-ask-pm",
                        "ask_project_manager",
                        json!({ "question": "Is omitting DB ping and auth on /api/flags/health intentional per KB?" }),
                    )],
                )),
                1 => Ok(ModelResponse::tool_calls(
                    "",
                    vec![ToolCall::new(
                        "tc-submit",
                        "submit_report",
                        json!({
                            "outcome": "pass",
                            "summary": "Conferred with RO·PM side-thread; omitting DB ping is intentional per KB.",
                            "findings": []
                        }),
                    )],
                )),
                _ => Ok(ModelResponse::text("Conferred and submitted report.")),
            };
        }

        // Otherwise this is the WORKING Project Manager holding `pm_inbox` (`turn_lock`)!
        let step = self
            .working_pm_step
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if step == 0 {
            self.working_pm_entered.notify_one();
            tokio::time::sleep(std::time::Duration::from_millis(350)).await;
            let resp = ModelResponse::tool_calls(
                "",
                vec![ToolCall::new(
                    "tc-keep",
                    "keep_stack_unchanged",
                    json!({ "reason": "Slow working PM turn complete" }),
                )],
            );
            *self.working_pm_finished_at.lock().unwrap() = Some(std::time::Instant::now());
            return Ok(resp);
        }
        Ok(ModelResponse::text("Working PM turn completed."))
    }
}

#[tokio::test]
async fn ask_project_manager_runs_simultaneously_without_blocking_active_working_pm_turn() {
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("pulse-flags");
    registry
        .register_project(Project::new("pulse-flags", "Pulse Flags").with_summary("Feature flags"))
        .await
        .unwrap();
    registry
        .write_kb(
            &pid,
            "api-design-notes",
            "API Design Notes",
            "Keep /api/flags/health unauthenticated and intentionally omit DB ping since flags live in memory.",
        )
        .await
        .unwrap();
    let scout = AgentProfile::new_global(
        "grill-me-scout",
        "Grill-Me Scout",
        "Readiness scout",
        "Confer with RO·PM when checking design decisions.",
    )
    .with_process_contexts(["project-stacks", "pm-confer"]);
    registry.upsert_agent_profile(scout).await.unwrap();

    let working_pm_entered = Arc::new(tokio::sync::Notify::new());
    let working_pm_finished_at = Arc::new(std::sync::Mutex::new(None));
    let ro_pm_tools_seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let model = ConcurrentWorkingAndReadOnlyPmModel {
        working_pm_entered: Arc::clone(&working_pm_entered),
        working_pm_finished_at: Arc::clone(&working_pm_finished_at),
        ro_pm_tools_seen: Arc::clone(&ro_pm_tools_seen),
        scout_step: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        ro_pm_step: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        working_pm_step: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    };
    let organizer = Arc::new(HarnessProjectOrganizer::new(model));
    let (ev_tx, mut ev_rx) = broadcast::channel(128);

    // 1. Start a slow WORKING PM turn holding `pm_inbox`'s serialized lock for 350ms!
    let org_a = Arc::clone(&organizer);
    let reg_a = registry.clone();
    let tx_a = ev_tx.clone();
    let pid_a = pid.clone();
    let working_pm_task = tokio::spawn(async move {
        let global_context = reg_a.global_context().await.unwrap_or_default();
        let plinth = reg_a.project_plinth(&pid_a, 1000, 3).await.unwrap();
        let req = ProjectOrganizeRequest {
            call_id: "call-slow-working-pm".into(),
            burst_id: BurstId::generate(),
            project_id: pid_a,
            intent: ClauseIntent::NewWork,
            title: "Hold PM inbox busy".into(),
            directive: "Inspect stack while holding working PM lock.".into(),
            priority: 5,
            source_message_ids: vec!["m-slow-1".into()],
            target_work_id: None,
            history_tail: vec![],
            global_context,
            project_context: plinth.snapshot.render_compact(),
        };
        org_a.organize(req, &reg_a, &tx_a).await
    });

    // Wait until working PM is confirmed mid-turn holding `pm_inbox`!
    working_pm_entered.notified().await;

    // 2. Simultaneously wake `grill-me-scout` calling `ask_project_manager(...)`!
    let _pkt = organizer
        .wake_shared_agent(
            anvil_categorizer::AgentWakeRequest {
                wake_id: "wake-confer-1".into(),
                source_kind: "scheduler".into(),
                source_id: "sched-confer".into(),
                source_label: "Confer Probe".into(),
                project_id: pid.clone(),
                profile_id: "grill-me-scout".into(),
                trigger_reason: "scheduled_interval:30s".into(),
                context_prompt: "Check /api/flags/health design.".into(),
                completed_work_ids: vec![],
                required_harness: None,
                required_model: None,
                skills: vec![],
                target_url: None,
                launch_hint: None,
                target_node: None,
            },
            &registry,
            &ev_tx,
        )
        .await
        .expect("scout wake succeeds");
    let scout_finished_at = std::time::Instant::now();

    let working_pm_res = working_pm_task.await.unwrap();
    assert!(working_pm_res.is_ok(), "working PM turn must succeed cleanly");
    let working_finished = working_pm_finished_at
        .lock()
        .unwrap()
        .expect("working PM completion timestamp recorded");

    // 3. CRITICAL PROOF: `ask_project_manager` + scout finished BEFORE the slow working PM released `pm_inbox`!
    assert!(
        scout_finished_at < working_finished,
        "RO·PM side-thread MUST NOT block on working PM's pm_inbox lock (scout finished after working PM!)"
    );

    // 4. RO·PM side-thread had ONLY read-only tools — ZERO mutating PM tools!
    let ro_tools = ro_pm_tools_seen.lock().unwrap().clone();
    assert!(
        ro_tools.iter().any(|t| t == "read_kb"),
        "RO·PM must expose read_kb"
    );
    assert!(
        ro_tools.iter().any(|t| t == "inspect_working_thread"),
        "RO·PM must expose inspect_working_thread"
    );
    for forbidden in [
        "add_todo",
        "feed_builder",
        "broker_lease",
        "sync_work_status",
        "publish_update",
        "schedule_task",
        "abort_builder",
    ] {
        assert!(
            !ro_tools.iter().any(|t| t == forbidden),
            "RO·PM side-thread must NEVER expose mutating tool `{forbidden}` (got: {ro_tools:?})"
        );
    }

    // 5. Verify live `ReadOnlyPmConsultUpdated` telemetry emitted `running` -> `completed` with KB answer!
    let mut saw_running = false;
    let mut saw_completed_with_kb = false;
    while let Ok(ev) = ev_rx.try_recv() {
        if let CategorizerEvent::ReadOnlyPmConsultUpdated {
            project_id,
            requester_profile_id,
            status,
            answer_preview,
            ..
        } = ev
            && project_id == "pulse-flags"
            && requester_profile_id == "grill-me-scout"
        {
            if status == "running" {
                saw_running = true;
            }
            if status == "completed"
                && answer_preview
                    .as_deref()
                    .unwrap_or("")
                    .contains("api-design-notes")
            {
                saw_completed_with_kb = true;
            }
        }
    }
    assert!(saw_running, "expected ReadOnlyPmConsultUpdated(running)");
    assert!(
        saw_completed_with_kb,
        "expected ReadOnlyPmConsultUpdated(completed) containing KB answer"
    );
}

#[tokio::test]
async fn project_manager_auto_triggers_jit_replication_for_ios_build_on_mac_node() {
    use anvil_projects::{
        ClusterNodeSummary, GlobalProjectContext, HarnessKind, ThreadOwnership, ThreadStatus,
        TrackedThread, WorkerId, WorkspaceBinding,
    };
    use anvil_workers::{
        CanonicalThreadEvent, DispatchMode, ExternalSessionSummary, HarnessCapabilities,
        RawHarnessEmit, ThreadSnapshot, WorkerHarnessAdapter, WorkspaceCheckResult,
        WorkspaceEvidence, WorkspaceReplicationPort, WorkspaceReplicationReport,
    };
    use async_trait::async_trait;

    struct StubMacBuilder {
        worker_id: WorkerId,
        dispatched_on: Arc<std::sync::Mutex<Vec<(String, String)>>>,
        ev_tx: broadcast::Sender<CanonicalThreadEvent>,
        raw_tx: broadcast::Sender<RawHarnessEmit>,
        last_scope: std::sync::Mutex<Option<anvil_workers::BuilderLaunchScope>>,
    }

    #[async_trait]
    impl WorkerHarnessAdapter for StubMacBuilder {
        fn worker_id(&self) -> &WorkerId {
            &self.worker_id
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
                supports_mid_turn_steer: true,
                native_plan_stream: false,
                side_thread_strategy: "stub".into(),
                default_model: "gpt-6.2-sol".into(),
                persist_external_sessions: None,
            }
        }
        async fn verify_workspace(&self, path: &str) -> anvil_workers::Result<WorkspaceCheckResult> {
            Ok(WorkspaceCheckResult {
                exists: !path.is_empty(),
                is_git_repo: true,
                default_branch: Some("main".into()),
                git_remote: None,
            })
        }
        async fn inspect_workspace_diff(&self, path: &str) -> anvil_workers::Result<WorkspaceEvidence> {
            Ok(WorkspaceEvidence {
                workspace_path: path.to_string(),
                exists: true,
                is_git_repo: true,
                branch: Some("main".into()),
                head_commit: Some("abc1234".into()),
                status_short: String::new(),
                diff_stat: String::new(),
                changed_files: Vec::new(),
                recent_commits: Vec::new(),
                worktrees: Vec::new(),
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
            scope: anvil_workers::BuilderLaunchScope,
        ) -> anvil_workers::Result<()> {
            *self.last_scope.lock().unwrap() = Some(scope);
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
            let scope = self.last_scope.lock().unwrap().clone().unwrap_or_default();
            Ok(TrackedThread {
                thread_id: format!("codex-{project_id}-mac"),
                project_id: project_id.clone(),
                worker_id: self.worker_id.clone(),
                harness_kind: HarnessKind::Codex,
                session_ref: binding.path.clone(),
                model: model.to_string(),
                requested_model: Some(model.to_string()),
                effective_permissions: Some(anvil_projects::EffectiveLaunchPermissions {
                    requested_access: scope.access,
                    effective_access: scope.access,
                    sandbox_mode: "workspace-write".into(),
                    permission_mode: "stub".into(),
                    enforced_allowed_tools: scope.allowed_tools,
                    enforced_disallowed_tools: scope.disallowed_tools,
                    enforced_context_policy: scope.context_policy,
                    enforced_owned_paths: scope.owned_paths,
                    enforced_by_worker_id: self.worker_id.to_string(),
                    acknowledged_at: chrono::Utc::now(),
                }),
                ownership: ThreadOwnership::Managed,
                status: ThreadStatus::Idle,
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
            project_id: &ProjectId,
            _mode: DispatchMode,
            message: &str,
        ) -> anvil_workers::Result<String> {
            self.dispatched_on
                .lock()
                .unwrap()
                .push((self.worker_id.to_string(), format!("{project_id}:{message}")));
            Ok("dispatched_on_mac".into())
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

    struct RecordingReplicator {
        calls: Arc<std::sync::Mutex<Vec<(String, String, String)>>>,
    }
    #[async_trait]
    impl WorkspaceReplicationPort for RecordingReplicator {
        async fn replicate_workspace_with_options(
            &self,
            project_id: &ProjectId,
            source_worker: &WorkerId,
            source_path: &str,
            target_worker: &WorkerId,
            _target_path: Option<&str>,
            _options: anvil_workers::WorkspaceReplicationOptions,
        ) -> anvil_workers::Result<WorkspaceReplicationReport> {
            self.calls.lock().unwrap().push((
                project_id.to_string(),
                source_worker.to_string(),
                target_worker.to_string(),
            ));
            Ok(WorkspaceReplicationReport {
                project_id: project_id.to_string(),
                source_worker: source_worker.clone(),
                source_path: source_path.to_string(),
                target_worker: target_worker.clone(),
                target_label: "mac-studio".into(),
                target_path: "/Users/dev/anvil/workspaces/ios-demo".into(),
                branch: Some("main".into()),
                head_commit: Some("0123456789abcdef0123456789abcdef01234567".into()),
                sync_commit: Some("fedcba9876543210fedcba9876543210fedcba98".into()),
                working_tree_oid: None,
                has_dirty_snapshot: true,
                bytes_transferred: 1842,
                incremental: false,
                skipped_up_to_date: false,
                skipped_no_op: false,
                restored_files_count: 2,
                backup_ref: None,
                conflict: None,
            })
        }
    }

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("ios-demo");
    let mut proj = Project::new("ios-demo", "iOS Demo")
        .with_preferred_harness(HarnessKind::Codex, "gpt-6.2-sol")
        .with_workspace(
            WorkspaceBinding::on_worker("node-wsl", "/home/dev/workspaces/ios-demo")
                .with_git_verified(true),
        );
    // Explicitly unlock cross-node dual-machine work so iOS builds can JIT-sync to mac-studio.
    proj.properties.machine_locked = false;
    registry.register_project(proj).await.unwrap();

    let workers = WorkerRegistry::new(std::env::temp_dir().join("anvil-pm-jit-test"));
    workers
        .register_worker_host_with_platform(
            WorkerId::new("node-wsl"),
            "ubuntu-wsl".into(),
            true,
            true,
            "linux".into(),
            "wsl".into(),
            "x86_64".into(),
            vec!["linux".into(), "wsl".into(), "rust".into()],
        )
        .await;
    workers
        .register_worker_host_with_platform(
            WorkerId::new("node-mac"),
            "mac-studio".into(),
            false,
            true,
            "macos".into(),
            "macos".into(),
            "aarch64".into(),
            vec!["macos".into(), "xcode".into(), "ios".into(), "swift".into()],
        )
        .await;

    let dispatched = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (ev_tx_stub, _) = broadcast::channel(16);
    let (raw_tx_stub, _) = broadcast::channel(16);
    workers
        .register(Arc::new(StubMacBuilder {
            worker_id: WorkerId::new("node-mac"),
            dispatched_on: Arc::clone(&dispatched),
            ev_tx: ev_tx_stub,
            raw_tx: raw_tx_stub,
            last_scope: std::sync::Mutex::new(None),
        }))
        .await;

    let rep_calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    workers
        .attach_workspace_replicator(Arc::new(RecordingReplicator {
            calls: Arc::clone(&rep_calls),
        }))
        .await;

    // Scripted PM calls add_todo + feed_builder WITHOUT manually specifying `worker_id`:
    // Auto capability placement must automatically JIT-sync from node-wsl -> node-mac and dispatch on Mac!
    let mock = MockModel::new();
    mock.push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "tc-1",
            "add_todo",
            json!({
                "title": "Build iOS SwiftUI archive",
                "prompt": "Build and archive the iOS SwiftUI app in Xcode"
            }),
        )],
    ))
    .push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "tc-2",
            "feed_builder",
            json!({
                "work_ids": ["wi-1"],
                "prompt": "Archive the iOS SwiftUI app with xcodebuild"
            }),
        )],
    ))
    .push_response(ModelResponse::text(
        "Synced ios-demo to mac-studio and started the iOS archive build.",
    ));

    let organizer = HarnessProjectOrganizer::new(mock).with_workers(workers);
    let (ev_tx, _) = broadcast::channel(64);
    let mut gctx = GlobalProjectContext::default();
    gctx.nodes = vec![
        ClusterNodeSummary {
            node_id: "node-wsl".into(),
            label: "ubuntu-wsl".into(),
            role: "leader".into(),
            online: true,
            is_local: true,
            os: "linux".into(),
            environment: "wsl".into(),
            arch: "x86_64".into(),
            capabilities: vec!["linux".into(), "wsl".into(), "rust".into()],
            harnesses: vec!["codex".into()],
            advertise_addr: None,
            sandbox: false,
            sandbox_root: None,
            telemetry: Default::default(),
        },
        ClusterNodeSummary {
            node_id: "node-mac".into(),
            label: "mac-studio".into(),
            role: "follower".into(),
            online: true,
            is_local: false,
            os: "macos".into(),
            environment: "macos".into(),
            arch: "aarch64".into(),
            capabilities: vec!["macos".into(), "xcode".into(), "ios".into(), "swift".into()],
            harnesses: vec!["codex".into()],
            advertise_addr: None,
            sandbox: false,
            sandbox_root: None,
            telemetry: Default::default(),
        },
    ];

    let _out = organizer
        .organize(
            ProjectOrganizeRequest {
                call_id: "jit-ios-1".into(),
                burst_id: BurstId::generate(),
                project_id: pid.clone(),
                intent: ClauseIntent::NewWork,
                title: "Build iOS SwiftUI archive".into(),
                directive: "Build and archive the iOS SwiftUI app in Xcode".into(),
                priority: 5,
                target_work_id: None,
                source_message_ids: vec![],
                history_tail: vec![],
                project_context: String::new(),
                global_context: gctx,
            },
            &registry,
            &ev_tx,
        )
        .await
        .expect("organize ios auto-matched JIT handoff");

    // 1. JIT replication fired automatically from node-wsl -> node-mac!
    let recorded = rep_calls.lock().unwrap().clone();
    assert_eq!(
        recorded,
        vec![("ios-demo".to_string(), "node-wsl".to_string(), "node-mac".to_string())],
        "expected automatic JIT replication from node-wsl to node-mac"
    );

    // 2. Project primary git_repo promoted to mac-studio while preserving both replicas!
    let updated = registry.get_project(&pid).await.unwrap().unwrap();
    let active_binding = updated.properties.git_repo.as_acquired().unwrap();
    assert_eq!(active_binding.worker_id.as_str(), "node-mac");
    assert_eq!(active_binding.path, "/Users/dev/anvil/workspaces/ios-demo");
    assert_eq!(updated.properties.workspace_replicas.len(), 2);

    // 3. Builder actually dispatched onto node-mac!
    let disp = dispatched.lock().unwrap().clone();
    assert_eq!(disp.len(), 1);
    assert_eq!(disp[0].0, "node-mac");
}

#[tokio::test]
async fn machine_lock_keeps_project_on_bound_host_allows_disk_pressure_move_and_pm_can_pause_idle_project() {
    use anvil_projects::{
        ClusterNodeSummary, GlobalProjectContext, HarnessKind, NodePlacementTelemetry,
        ThreadOwnership, ThreadStatus, TrackedThread, WorkerId, WorkspaceBinding,
    };
    use anvil_workers::{
        CanonicalThreadEvent, DispatchMode, ExternalSessionSummary, HarnessCapabilities,
        RawHarnessEmit, ThreadSnapshot, WorkerHarnessAdapter, WorkspaceCheckResult,
        WorkspaceEvidence, WorkspaceReplicationPort, WorkspaceReplicationReport,
    };
    use async_trait::async_trait;

    struct StubNodeBuilder {
        worker_id: WorkerId,
        dispatched_on: Arc<std::sync::Mutex<Vec<String>>>,
        ev_tx: broadcast::Sender<CanonicalThreadEvent>,
        raw_tx: broadcast::Sender<RawHarnessEmit>,
        last_scope: std::sync::Mutex<Option<anvil_workers::BuilderLaunchScope>>,
    }

    #[async_trait]
    impl WorkerHarnessAdapter for StubNodeBuilder {
        fn worker_id(&self) -> &WorkerId {
            &self.worker_id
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
                supports_mid_turn_steer: true,
                native_plan_stream: false,
                side_thread_strategy: "stub".into(),
                default_model: "gpt-6.3-astra".into(),
                persist_external_sessions: None,
            }
        }
        async fn verify_workspace(&self, path: &str) -> anvil_workers::Result<WorkspaceCheckResult> {
            Ok(WorkspaceCheckResult {
                exists: !path.is_empty(),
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
                head_commit: Some("abc1234".into()),
                status_short: String::new(),
                diff_stat: String::new(),
                changed_files: Vec::new(),
                recent_commits: Vec::new(),
                worktrees: Vec::new(),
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
            scope: anvil_workers::BuilderLaunchScope,
        ) -> anvil_workers::Result<()> {
            *self.last_scope.lock().unwrap() = Some(scope);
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
            let scope = self.last_scope.lock().unwrap().clone().unwrap_or_default();
            Ok(TrackedThread {
                thread_id: format!("thr-{}", self.worker_id),
                project_id: project_id.clone(),
                worker_id: self.worker_id.clone(),
                harness_kind: HarnessKind::Codex,
                session_ref: binding.path.clone(),
                model: model.to_string(),
                requested_model: Some(model.to_string()),
                effective_permissions: Some(anvil_projects::EffectiveLaunchPermissions {
                    requested_access: scope.access,
                    effective_access: scope.access,
                    sandbox_mode: "workspace-write".into(),
                    permission_mode: "stub".into(),
                    enforced_allowed_tools: scope.allowed_tools,
                    enforced_disallowed_tools: scope.disallowed_tools,
                    enforced_context_policy: scope.context_policy,
                    enforced_owned_paths: scope.owned_paths,
                    enforced_by_worker_id: self.worker_id.to_string(),
                    acknowledged_at: chrono::Utc::now(),
                }),
                ownership: ThreadOwnership::Managed,
                status: ThreadStatus::Idle,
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
            self.dispatched_on
                .lock()
                .unwrap()
                .push(self.worker_id.to_string());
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

    struct RecordingRepl {
        calls: Arc<std::sync::Mutex<Vec<(String, String)>>>,
    }

    #[async_trait]
    impl WorkspaceReplicationPort for RecordingRepl {
        async fn replicate_workspace_with_options(
            &self,
            project_id: &ProjectId,
            source_worker: &WorkerId,
            source_path: &str,
            target_worker: &WorkerId,
            _target_path: Option<&str>,
            _options: anvil_workers::WorkspaceReplicationOptions,
        ) -> anvil_workers::Result<WorkspaceReplicationReport> {
            self.calls
                .lock()
                .unwrap()
                .push((source_worker.to_string(), target_worker.to_string()));
            Ok(WorkspaceReplicationReport {
                project_id: project_id.to_string(),
                source_worker: source_worker.clone(),
                target_worker: target_worker.clone(),
                target_label: target_worker.to_string(),
                source_path: source_path.to_string(),
                target_path: "/var/lib/anvil-agentd/workspaces/locked-demo".to_string(),
                branch: Some("master".into()),
                head_commit: Some("abc1234".into()),
                sync_commit: Some("abc1234".into()),
                working_tree_oid: Some("tree1234".into()),
                has_dirty_snapshot: false,
                incremental: false,
                skipped_up_to_date: false,
                skipped_no_op: false,
                bytes_transferred: 512,
                restored_files_count: 0,
                backup_ref: None,
                conflict: None,
            })
        }
    }

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("locked-demo");
    let proj = Project::new("locked-demo", "Locked Demo")
        .with_preferred_harness(HarnessKind::Codex, "gpt-6.3-astra")
        .with_workspace(
            WorkspaceBinding::on_worker("node-wsl", "/home/dev/workspaces/locked-demo")
                .with_git_verified(true),
        );
    assert!(proj.properties.machine_locked, "new projects default to machine_locked=true");
    registry.register_project(proj).await.unwrap();

    let workers = WorkerRegistry::new(std::env::temp_dir().join("anvil-pm-lock-test"));
    let mut wsl_tel = NodePlacementTelemetry::default();
    wsl_tel.disk_available_mib = Some(100 * 1024); // 100 GiB free (10% of 1000 GiB -> NOT under pressure)
    wsl_tel.disk_total_mib = Some(1000 * 1024);
    wsl_tel.disk_available_tenths_pct = Some(100);
    let mut arch_tel = NodePlacementTelemetry::default();
    arch_tel.disk_available_mib = Some(900 * 1024); // 900 GiB free (90% free -> higher raw score!)
    arch_tel.disk_total_mib = Some(1000 * 1024);
    arch_tel.disk_available_tenths_pct = Some(900);

    workers
        .register_worker_host_with_platform(
            WorkerId::new("node-wsl"),
            "ubuntu-wsl".into(),
            true,
            true,
            "linux".into(),
            "wsl".into(),
            "x86_64".into(),
            vec!["linux".into(), "wsl".into(), "rust".into()],
        )
        .await;
    workers
        .register_worker_host_with_platform(
            WorkerId::new("node-arch"),
            "archlinux".into(),
            false,
            true,
            "linux".into(),
            "wsl".into(),
            "x86_64".into(),
            vec!["linux".into(), "archlinux".into(), "rust".into()],
        )
        .await;

    let dispatched = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (ev_tx1, _) = broadcast::channel(16);
    let (raw_tx1, _) = broadcast::channel(16);
    let (ev_tx2, _) = broadcast::channel(16);
    let (raw_tx2, _) = broadcast::channel(16);
    workers
        .register(Arc::new(StubNodeBuilder {
            worker_id: WorkerId::new("node-wsl"),
            dispatched_on: Arc::clone(&dispatched),
            ev_tx: ev_tx1,
            raw_tx: raw_tx1,
            last_scope: std::sync::Mutex::new(None),
        }))
        .await;
    workers
        .register(Arc::new(StubNodeBuilder {
            worker_id: WorkerId::new("node-arch"),
            dispatched_on: Arc::clone(&dispatched),
            ev_tx: ev_tx2,
            raw_tx: raw_tx2,
            last_scope: std::sync::Mutex::new(None),
        }))
        .await;
    let rep_calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    workers
        .attach_workspace_replicator(Arc::new(RecordingRepl {
            calls: Arc::clone(&rep_calls),
        }))
        .await;

    let mk_nodes = |wsl_t: NodePlacementTelemetry, arch_t: NodePlacementTelemetry| {
        vec![
            ClusterNodeSummary {
                node_id: "node-wsl".into(),
                label: "ubuntu-wsl".into(),
                role: "leader".into(),
                online: true,
                is_local: true,
                os: "linux".into(),
                environment: "wsl".into(),
                arch: "x86_64".into(),
                capabilities: vec!["linux".into(), "wsl".into(), "rust".into()],
                harnesses: vec!["codex".into()],
                advertise_addr: None,
                sandbox: false,
                sandbox_root: None,
                telemetry: wsl_t,
            },
            ClusterNodeSummary {
                node_id: "node-arch".into(),
                label: "archlinux".into(),
                role: "follower".into(),
                online: true,
                is_local: false,
                os: "linux".into(),
                environment: "wsl".into(),
                arch: "x86_64".into(),
                capabilities: vec!["linux".into(), "archlinux".into(), "rust".into()],
                harnesses: vec!["codex".into()],
                advertise_addr: None,
                sandbox: false,
                sandbox_root: None,
                telemetry: arch_t,
            },
        ]
    };

    // 1. Healthy primary (100 GiB / 10% free) + locked project: MUST stay on node-wsl with ZERO replication!
    let mock1 = MockModel::new();
    mock1
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "tc-1",
                "add_todo",
                json!({ "title": "Fix API", "prompt": "Fix API endpoint" }),
            )],
        ))
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "tc-2",
                "feed_builder",
                json!({ "work_ids": ["wi-1"], "prompt": "Fix API endpoint" }),
            )],
        ))
        .push_response(ModelResponse::text("Dispatched on locked host."));

    let org1 = HarnessProjectOrganizer::new(mock1).with_workers(workers.clone());
    let (ev_tx, _) = broadcast::channel(64);
    let mut gctx1 = GlobalProjectContext::default();
    gctx1.nodes = mk_nodes(wsl_tel.clone(), arch_tel.clone());
    org1.organize(
        ProjectOrganizeRequest {
            call_id: "lock-1".into(),
            burst_id: BurstId::generate(),
            project_id: pid.clone(),
            intent: ClauseIntent::NewWork,
            title: "Fix API".into(),
            directive: "Fix API endpoint".into(),
            priority: 5,
            target_work_id: None,
            source_message_ids: vec![],
            history_tail: vec![],
            project_context: String::new(),
            global_context: gctx1,
        },
        &registry,
        &ev_tx,
    )
    .await
    .unwrap();
    assert!(
        rep_calls.lock().unwrap().is_empty(),
        "locked project on healthy host MUST NOT replicate to archlinux"
    );
    assert_eq!(dispatched.lock().unwrap().as_slice(), &["node-wsl"]);

    // 2. PM can pause an idle project cleanly via `set_builder_paused`!
    let mock_pause = MockModel::new();
    mock_pause
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "tc-p",
                "set_builder_paused",
                json!({ "paused": true, "reason": "operator wants it paused" }),
            )],
        ))
        .push_response(ModelResponse::text("Paused locked-demo."));
    let org_pause = HarnessProjectOrganizer::new(mock_pause).with_workers(workers.clone());
    org_pause
        .organize(
            ProjectOrganizeRequest {
                call_id: "pause-1".into(),
                burst_id: BurstId::generate(),
                project_id: pid.clone(),
                intent: ClauseIntent::Cancel,
                title: "Pause project".into(),
                directive: "Please pause locked-demo".into(),
                priority: 5,
                target_work_id: None,
                source_message_ids: vec![],
                history_tail: vec![],
                project_context: String::new(),
                global_context: GlobalProjectContext::default(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .unwrap();
    assert!(
        registry.get_project(&pid).await.unwrap().unwrap().properties.builder_paused,
        "set_builder_paused must actually set builder_paused=true"
    );

    // Resume and release lease so we can test disk-pressure auto-move!
    registry.set_builder_paused(&pid, false).await.unwrap();
    for mut l in registry.list_active_leases(&pid).await.unwrap() {
        l.state = anvil_projects::LeaseState::Released;
        registry.upsert_lease(l).await.unwrap();
    }

    // 3. Disk pressure on locked primary (5 GiB / 4% free) -> automatically moves to healthy archlinux!
    let mut pressured_wsl = NodePlacementTelemetry::default();
    pressured_wsl.disk_available_mib = Some(5 * 1024);
    pressured_wsl.disk_total_mib = Some(125 * 1024);
    pressured_wsl.disk_available_tenths_pct = Some(40);

    let mock_dp = MockModel::new();
    mock_dp
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "tc-dp1",
                "add_todo",
                json!({ "title": "Heavy rust build", "prompt": "Compile full cargo release workspace" }),
            )],
        ))
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "tc-dp2",
                "feed_builder",
                json!({ "work_ids": ["wi-2"], "prompt": "Compile full cargo release workspace" }),
            )],
        ))
        .push_response(ModelResponse::text("Moved due to disk pressure."));

    let org_dp = HarnessProjectOrganizer::new(mock_dp).with_workers(workers.clone());
    let mut gctx_dp = GlobalProjectContext::default();
    gctx_dp.nodes = mk_nodes(pressured_wsl, arch_tel);
    org_dp
        .organize(
            ProjectOrganizeRequest {
                call_id: "dp-1".into(),
                burst_id: BurstId::generate(),
                project_id: pid.clone(),
                intent: ClauseIntent::NewWork,
                title: "Heavy rust build".into(),
                directive: "Compile full cargo release workspace".into(),
                priority: 5,
                target_work_id: None,
                source_message_ids: vec![],
                history_tail: vec![],
                project_context: String::new(),
                global_context: gctx_dp,
            },
            &registry,
            &ev_tx,
        )
        .await
        .unwrap();
    assert_eq!(
        rep_calls.lock().unwrap().as_slice(),
        &[("node-wsl".to_string(), "node-arch".to_string())],
        "disk pressure on locked primary MUST authorize automatic migration to healthy peer"
    );
    let moved_proj = registry.get_project(&pid).await.unwrap().unwrap();
    assert_eq!(
        moved_proj.properties.git_repo.as_acquired().unwrap().worker_id.as_str(),
        "node-arch",
        "disk-pressure move must promote healthy peer as primary"
    );
}

#[tokio::test]
async fn failed_builder_start_rolls_back_active_work_item_and_releases_phantom_lease() {
    use anvil_projects::{LeaseState, TrackedThread, WorkItemStatus};
    use anvil_workers::{
        CanonicalThreadEvent, DispatchMode, ExternalSessionSummary, HarnessCapabilities,
        RawHarnessEmit, ThreadSnapshot, WorkerError, WorkerHarnessAdapter, WorkspaceCheckResult,
        WorkspaceEvidence,
    };
    use async_trait::async_trait;

    struct FailingStartBuilder {
        worker_id: WorkerId,
        ev_tx: broadcast::Sender<CanonicalThreadEvent>,
        raw_tx: broadcast::Sender<RawHarnessEmit>,
    }

    #[async_trait]
    impl WorkerHarnessAdapter for FailingStartBuilder {
        fn worker_id(&self) -> &WorkerId {
            &self.worker_id
        }
        fn harness_kind(&self) -> HarnessKind {
            HarnessKind::Pi
        }
        fn capabilities(&self) -> HarnessCapabilities {
            HarnessCapabilities {
                harness_kind: HarnessKind::Pi,
                transport: "stub".into(),
                contract_injection: "stub".into(),
                native_follow_up_queue: false,
                supports_mid_turn_steer: true,
                native_plan_stream: false,
                side_thread_strategy: "stub".into(),
                default_model: "gpt-6.2-sol".into(),
                persist_external_sessions: None,
            }
        }
        async fn verify_workspace(&self, path: &str) -> anvil_workers::Result<WorkspaceCheckResult> {
            Ok(WorkspaceCheckResult {
                exists: !path.is_empty(),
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
                head_commit: Some("abc1234".into()),
                status_short: String::new(),
                diff_stat: String::new(),
                changed_files: Vec::new(),
                recent_commits: Vec::new(),
                worktrees: Vec::new(),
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
            _project_id: &ProjectId,
            _binding: &WorkspaceBinding,
            _model: &str,
        ) -> anvil_workers::Result<TrackedThread> {
            Err(WorkerError::Process(
                "spawn pi failed: No such file or directory".into(),
            ))
        }
        async fn dispatch(
            &self,
            _project_id: &ProjectId,
            _mode: DispatchMode,
            _message: &str,
        ) -> anvil_workers::Result<String> {
            unreachable!("dispatch must not run when ensure_managed_thread fails")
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

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("hazy-trade");
    let proj = Project::new("hazy-trade", "Hazy Trade")
        .with_preferred_harness(HarnessKind::Pi, "gpt-6.2-sol")
        .with_workspace(
            WorkspaceBinding::on_worker("node-arch", "/var/lib/anvil-agentd/workspaces/hazy-trade")
                .with_git_verified(true),
        );
    registry.register_project(proj).await.unwrap();

    let workers = WorkerRegistry::new(std::env::temp_dir().join("anvil-pm-rollback-test"));
    workers
        .register_worker_host_with_platform(
            WorkerId::new("node-arch"),
            "archlinux".into(),
            false,
            true,
            "linux".into(),
            "wsl".into(),
            "x86_64".into(),
            vec!["archlinux".into(), "linux".into(), "wsl".into()],
        )
        .await;
    let (ev_tx_stub, _) = broadcast::channel(16);
    let (raw_tx_stub, _) = broadcast::channel(16);
    workers
        .register(Arc::new(FailingStartBuilder {
            worker_id: WorkerId::new("node-arch"),
            ev_tx: ev_tx_stub,
            raw_tx: raw_tx_stub,
        }))
        .await;

    let mock = MockModel::new();
    mock.push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "tc-1",
            "add_todo",
            json!({
                "title": "Add State Summary Helper",
                "prompt": "Implement describe_state_summary and run cargo test",
                "priority": 0
            }),
        )],
    ))
    .push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "tc-2",
            "feed_builder",
            json!({
                "work_ids": ["wi-1"],
                "worker_id": "node-arch",
                "prompt": "Implement describe_state_summary and run cargo test"
            }),
        )],
    ))
    .push_response(ModelResponse::text(
        "Builder failed to start on archlinux; rolled back cleanly.",
    ));

    let organizer = HarnessProjectOrganizer::new(mock).with_workers(workers);
    let (ev_tx, _) = broadcast::channel(64);
    let _out = organizer
        .organize(
            ProjectOrganizeRequest {
                call_id: "call-rollback".into(),
                burst_id: BurstId::generate(),
                project_id: pid.clone(),
                intent: ClauseIntent::NewWork,
                title: "Add State Summary Helper".into(),
                directive: "Implement describe_state_summary on archlinux".into(),
                priority: 0,
                target_work_id: None,
                source_message_ids: vec![],
                history_tail: vec![],
                project_context: String::new(),
                global_context: anvil_projects::GlobalProjectContext::default(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .expect("organize should complete cleanly after builder start error");

    // 1. Work item wi-1 MUST be rolled back to Queued (not stuck Active!).
    let stack = registry.project_stack(&pid).await.unwrap();
    let wi1 = stack
        .queued
        .iter()
        .find(|i| i.id == WorkItemId::new("wi-1"))
        .expect("wi-1 must be rolled back into queued");
    assert_eq!(
        wi1.status,
        WorkItemStatus::Queued,
        "failed feed_builder must roll back newly activated work item to Queued"
    );

    // 2. Zero open leases may remain (newly created lease must be Released!).
    let active_leases = registry.list_active_leases(&pid).await.unwrap();
    assert!(
        active_leases.is_empty(),
        "failed feed_builder must NOT leave a phantom ACTIVE StackLease behind: {active_leases:?}"
    );
    let recent_leases = registry.list_leases(&pid, 5).await.unwrap();
    assert_eq!(recent_leases.len(), 1);
    assert_eq!(recent_leases[0].state, LeaseState::Released);
}

#[tokio::test]
async fn builder_error_checkpoint_releases_lease_requeues_work_and_routes_context_to_system_ops() {
    use anvil_project_manager::{ProjectSystemOpsPort, ProjectSystemOpsReport, ProjectSystemOpsRequest};
    use std::sync::Mutex;

    struct RecordingOpsPort {
        requests: Arc<Mutex<Vec<ProjectSystemOpsRequest>>>,
    }

    #[async_trait::async_trait]
    impl ProjectSystemOpsPort for RecordingOpsPort {
        async fn consult_system_ops(
            &self,
            req: ProjectSystemOpsRequest,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> std::result::Result<ProjectSystemOpsReport, String> {
            self.requests.lock().unwrap().push(req);
            Ok(ProjectSystemOpsReport {
                packet_id: "ops-pkt-err1".into(),
                dispatched_async: true,
                summary: "Scheduled async ops recovery packet.".into(),
                model: Some("mock-ops".into()),
                tool_calls_executed: 0,
            })
        }
    }

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("hazy-trade");
    let mut proj = Project::new("hazy-trade", "HazyTrade");
    proj.properties.git_repo = anvil_projects::PropertyState::Acquired(
        WorkspaceBinding::on_worker(
            WorkerId::new("archlinux"),
            "/var/lib/anvil-agentd/workspaces/hazy-trade",
        )
        .with_git_verified(true),
    );
    registry.register_project(proj).await.unwrap();
    registry
        .enqueue(
            &pid,
            NewWorkItem::new("Add describe_state_summary", "Implement helper and tests"),
        )
        .await
        .unwrap();
    registry
        .sync_work_status(
            &pid,
            &WorkItemId::new("wi-1"),
            WorkItemStatus::Active,
            Some("dispatched to codex (archlinux)".into()),
        )
        .await
        .unwrap();
    let active_lease = StackLease::new(
        "lease-ht-codex-1",
        pid.clone(),
        "codex-thr-99",
        WorkerId::new("archlinux"),
        HarnessKind::Codex,
        1,
        vec![WorkItemId::new("wi-1")],
    );
    registry.upsert_lease(active_lease).await.unwrap();

    let ops_requests = Arc::new(Mutex::new(Vec::new()));
    let ops_port = Arc::new(RecordingOpsPort {
        requests: Arc::clone(&ops_requests),
    });

    let mock = MockModel::new();
    mock.push_response(ModelResponse::tool_calls(
        "",
        vec![
            ToolCall::new(
                "tc-rel",
                "broker_lease",
                json!({
                    "claimed_work_ids": ["wi-1"],
                    "state": "released",
                    "harness": "codex",
                    "note": "Released after codex refresh_token_reused runtime error"
                }),
            ),
            ToolCall::new(
                "tc-requeue",
                "sync_work_status",
                json!({
                    "work_id": "wi-1",
                    "status": "queued",
                    "note": "Re-queued pending System Ops auth recovery on archlinux"
                }),
            ),
            ToolCall::new(
                "tc-ops",
                "consult_system_ops",
                json!({
                    "topic": "builder_recovery",
                    "target_node": "archlinux",
                    "delivery_mode": "async_packet",
                    "directive": "Codex on archlinux failed with refresh_token_reused. Verify live auth, start codex login --device-auth detached (or install browser/handoff if needed), and report back."
                }),
            ),
        ],
    ))
    .push_response(ModelResponse::text(
        "Released broken codex lease, re-queued wi-1, and delegated auth recovery to System Ops on archlinux.",
    ));

    let organizer = HarnessProjectOrganizer::new(mock.clone()).with_system_ops(ops_port);
    let (ev_tx, _) = broadcast::channel(64);
    let out = organizer
        .handle_trigger(
            ProjectFloorTrigger::ThreadCheckpoint {
                project_id: pid.clone(),
                reason: "builder_error:codex".into(),
                delta_text: "Builder `codex` on worker `archlinux` (thread `codex-thr-99`) failed with runtime error:\nYour access token could not be refreshed because your refresh token was already used.".into(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .expect("builder_error trigger should run cleanly")
        .expect("builder_error trigger should return output");
    assert!(out.summary.contains("System Ops"));

    // 1. Verify the PM received our dedicated Builder Runtime Error Recovery prompt with verbatim error.
    let recorded = mock.recorded_requests();
    let user_prompt = recorded[0]
        .messages
        .iter()
        .rev()
        .find(|m| m.role == harness::prelude::Role::User)
        .map(|m| m.content.clone())
        .unwrap_or_default();
    assert!(
        user_prompt.contains("Builder Runtime Error Recovery (builder_error:codex)"),
        "expected dedicated builder error recovery prompt, got:\n{user_prompt}"
    );
    assert!(user_prompt.contains("refresh token was already used"));
    assert!(user_prompt.contains("consult_system_ops"));

    // 2. Verify lease was released, wi-1 is back in queued, and System Ops got the full context.
    assert!(registry.list_active_leases(&pid).await.unwrap().is_empty());
    let stack = registry.project_stack(&pid).await.unwrap();
    assert!(stack.queued.iter().any(|w| w.id == WorkItemId::new("wi-1")));
    let reqs = ops_requests.lock().unwrap();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].target_node.as_deref(), Some("archlinux"));
    assert_eq!(reqs[0].delivery_mode, "async_packet");
    assert!(reqs[0].directive.contains("refresh_token_reused"));
}

#[tokio::test]
async fn composable_contexts_balance_laws_guardrails_skills_and_isolation_across_harnesses() {
    let tmp = std::env::temp_dir().join(format!(
        "anvil-pm-composable-ctx-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let ws = tmp.join("repo");
    std::fs::create_dir_all(ws.join(".anvil/skills/linear-git-check")).unwrap();
    std::fs::write(
        ws.join(".anvil/skills/linear-git-check/SKILL.md"),
        "# Linear Git Check\nAlways verify git status before pushing.",
    )
    .unwrap();
    std::fs::write(
        ws.join("AGENTS.md"),
        "# Local Repo Instructions\nRepo-specific verify script: ./scripts/check.sh",
    )
    .unwrap();

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("hazy-trade");
    let proj = Project::new(pid.clone(), "Hazy Trade").with_repo_path(&ws);
    registry.register_project(proj).await.unwrap();

    // Persist two complementary app-level contexts: a Law (with bundled skill) + a Guardrail.
    let law = anvil_tools::ComposableContext::new(
        "direct-to-master",
        "Direct-to-Master Delivery",
        anvil_tools::ContextKind::Law,
        "Operate directly on master; passing tests = integration approval; leave no stale worktrees.",
    )
    .with_responsibility(anvil_tools::ContextResponsibility::DeliveryAndGit)
    .with_skills(["linear-git-check"])
    .with_priority(70);
    let guardrail = anvil_tools::ComposableContext::new(
        "pause-when-unsure",
        "Pause & Ask When Unsure",
        anvil_tools::ContextKind::Guardrail,
        "Do NOT commit or push if genuinely unsure about user intent or dirty edits.",
    )
    .with_responsibility(anvil_tools::ContextResponsibility::SafetyAndUncertainty)
    .with_priority(95);
    registry.upsert_composable_context(law).await.unwrap();
    registry.upsert_composable_context(guardrail).await.unwrap();

    // 1. Default Strict mode: builder stack-contract.md includes isolation manifest, balanced
    //    Guardrail + Law, bundled skill, and does NOT inject repo AGENTS.md.
    let strict_md =
        build_stack_contract_markdown_for_harness(&registry, &pid, HarnessKind::Codex).await;
    assert!(strict_md.contains("## ANVIL HARNESS ISOLATION & PROMPT MANIFEST"));
    assert!(strict_md.contains("context_policy: `strict`"));
    assert!(strict_md.contains("skip_host_skill_discovery=true"));
    assert!(strict_md.contains("Balancing `GUARDRAIL` vs `LAW / PROCESS`"));
    assert!(strict_md.contains("Pause & Ask When Unsure"));
    assert!(strict_md.contains("Direct-to-Master Delivery"));
    assert!(strict_md.contains("### Skill: `linear-git-check`"));
    assert!(!strict_md.contains("PROJECT REPOSITORY INSTRUCTIONS"));

    // 2. Per-project override: opt this project out of `direct-to-master`, switch to `project_only`
    //    so Anvil itself injects repo root AGENTS.md below Guardrails!
    registry
        .update_project_context_config(
            &pid,
            Some(anvil_projects::ContextPolicy::ProjectOnly),
            None,
            Some(vec!["direct-to-master".into()]),
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let proj_only_md =
        build_stack_contract_markdown_for_harness(&registry, &pid, HarnessKind::Claude).await;
    assert!(proj_only_md.contains("context_policy: `project_only`"));
    assert!(proj_only_md.contains("--safe-mode"));
    assert!(proj_only_md.contains("Pause & Ask When Unsure"));
    assert!(!proj_only_md.contains("Direct-to-Master Delivery"));
    assert!(proj_only_md.contains("## PROJECT REPOSITORY INSTRUCTIONS (Anvil-Controlled Root Read)"));
    assert!(proj_only_md.contains("./scripts/check.sh"));

    // 3. Re-enable `direct-to-master` and verify Project Manager's own system prompt receives
    //    the balanced Guardrail + Law block!
    registry
        .update_project_context_config(
            &pid,
            Some(anvil_projects::ContextPolicy::Strict),
            None,
            Some(vec![]),
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let mock = MockModel::new()
        .with_tool_call(
            "tc_ctx_1",
            "keep_stack_unchanged",
            json!({ "reason": "verified contexts" }),
        )
        .with_text("Stack verified with composed laws.");
    let organizer = HarnessProjectOrganizer::new(mock.clone());
    let (ev_tx, _) = broadcast::channel(32);
    let _ = organizer
        .handle_trigger(
            ProjectFloorTrigger::ThreadCheckpoint {
                project_id: pid.clone(),
                reason: "manual_check".into(),
                delta_text: "check".into(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .unwrap();
    let pm_sys = mock.recorded_requests()[0]
        .system_prompt
        .clone()
        .unwrap_or_default();
    assert!(pm_sys.contains("## COMPOSED ANVIL CONTEXTS & OPERATING LAWS"));
    assert!(pm_sys.contains("Role mandate (`project_manager`)"));
    assert!(pm_sys.contains("Pause & Ask When Unsure"));
    assert!(pm_sys.contains("Direct-to-Master Delivery"));

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn project_manager_dispatches_human_trier_receives_feedback_packet_and_schedules_asking_question() {
    use anvil_project_manager::{
        ProjectHumanTrierPort, ProjectHumanTrierReport, ProjectHumanTrierRequest,
    };
    use anvil_projects::{ProjectSignalPacket, ProjectSignalSourceKind, ScheduleTarget};
    use async_trait::async_trait;

    struct StubTrierPort {
        captured: Arc<std::sync::Mutex<Vec<ProjectHumanTrierRequest>>>,
    }
    #[async_trait]
    impl ProjectHumanTrierPort for StubTrierPort {
        async fn dispatch_human_trier(
            &self,
            req: ProjectHumanTrierRequest,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> std::result::Result<ProjectHumanTrierReport, String> {
            self.captured.lock().unwrap().push(req);
            Ok(ProjectHumanTrierReport {
                packet_id: "trier-pkt-pm1".into(),
                dispatched_async: true,
                verdict: "running".into(),
                summary: "Dispatched Human Trier asynchronously.".into(),
                model: Some("stub-trier".into()),
                tool_calls_executed: 0,
            })
        }
    }

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("hazy-chat");
    registry
        .register_project(Project::new(pid.clone(), "Hazy Chat").with_summary("Private messaging app"))
        .await
        .unwrap();
    registry.ensure_builtin_agent_profiles().await.unwrap();

    // 1. PM invokes built-in Agent Hall `human-trier` via unified `invoke_agent` AND schedules an asking question + follow-up `run_agent` schedule!
    let captured_dispatches = Arc::new(std::sync::Mutex::new(Vec::new()));
    let pm_mock_1 = MockModel::new();
    pm_mock_1
        .push_response(ModelResponse::tool_calls(
            "",
            vec![
                ToolCall::new(
                    "tc_trier_1",
                    "invoke_agent",
                    json!({
                        "profile_id": "human-trier",
                        "task": "Open the login page and test signing in and sending a message like a real user",
                        "target_url": "http://127.0.0.1:5173",
                        "launch_hint": "npm run dev",
                        "delivery_mode": "async_packet"
                    }),
                ),
                ToolCall::new(
                    "tc_sched_q",
                    "schedule_task",
                    json!({
                        "action": "ask_question",
                        "title": "Confirm mobile header layout",
                        "question": "Should the mobile header collapse into a drawer below 480px?",
                        "context_summary": "Needed before finalizing responsive CSS",
                        "choices": ["Drawer menu", "Keep compact icons"],
                        "after_secs": 30
                    }),
                ),
                ToolCall::new(
                    "tc_sched_trier",
                    "schedule_task",
                    json!({
                        "action": "create",
                        "target_kind": "run_agent",
                        "target_agent_id": "human-trier",
                        "title": "Post-deploy Human Trier check",
                        "prompt": "Re-test message composer and theme toggle after fixes land",
                        "target_url": "http://127.0.0.1:5173",
                        "after_secs": 300
                    }),
                ),
            ],
        ))
        .push_response(ModelResponse::text(
            "Dispatched Human Trier and scheduled asking question + follow-up check.",
        ));

    let org_1 = HarnessProjectOrganizer::new(pm_mock_1).with_human_trier(Arc::new(StubTrierPort {
        captured: Arc::clone(&captured_dispatches),
    }));
    let (ev_tx, _) = broadcast::channel(32);
    let _ = org_1
        .handle_trigger(
            ProjectFloorTrigger::ThreadCheckpoint {
                project_id: pid.clone(),
                reason: "manual_check".into(),
                delta_text: "test and ask".into(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .unwrap();

    let dispatches = captured_dispatches.lock().unwrap().clone();
    assert_eq!(dispatches.len(), 1);
    assert_eq!(dispatches[0].project_id, pid);
    assert_eq!(dispatches[0].profile_id.as_deref(), Some("human-trier"));
    assert_eq!(dispatches[0].target_url.as_deref(), Some("http://127.0.0.1:5173"));
    assert_eq!(dispatches[0].delivery_mode, "async_packet");

    let tasks = registry.list_scheduled_tasks(Some(&pid)).await.unwrap();
    assert!(
        tasks.iter().any(|t| matches!(
            &t.target,
            ScheduleTarget::AskProjectQuestion { question, choices, .. }
                if question.contains("collapse into a drawer") && choices.len() == 2
        )),
        "expected AskProjectQuestion scheduled task in registry: {tasks:?}"
    );
    assert!(
        tasks.iter().any(|t| matches!(
            &t.target,
            ScheduleTarget::RunAgent { profile_id, target_url: Some(u), .. }
                if profile_id == "human-trier" && u == "http://127.0.0.1:5173"
        )),
        "expected unified RunAgent(human-trier) scheduled task in registry: {tasks:?}"
    );

    // 2. Human Trier deploys its Feedback Packet back to the PM Docking Pad -> PM gets full
    //    step-by-step context of what the Trier just did and decides to enqueue a concrete fix!
    let pm_mock_2 = MockModel::new();
    pm_mock_2
        .push_response(ModelResponse::tool_calls(
            "",
            vec![
                ToolCall::new("tc_insp", "inspect_working_thread", json!({})),
                ToolCall::new(
                    "tc_fix",
                    "add_todo",
                    json!({
                        "title": "Fix clipped Send button on mobile viewport",
                        "prompt": "Human Trier observed the Send button clipped at 390x844 on http://127.0.0.1:5173/chat. Fix flex wrap/padding.",
                        "priority": 10,
                        "origin": "internal:trier-pkt-pm1"
                    }),
                ),
            ],
        ))
        .push_response(ModelResponse::text(
            "Reviewed Human Trier feedback packet and queued mobile Send button fix.",
        ));

    let org_2 = HarnessProjectOrganizer::new(pm_mock_2.clone());
    let feedback_packet = ProjectSignalPacket::new(
        "trier-pkt-pm1",
        pid.clone(),
        ProjectSignalSourceKind::HumanTrier,
        "trier-pkt-pm1",
        "Human Trier (issues_found)",
        "human_trier:issues_found",
        "### Human Trier Feedback Packet `trier-pkt-pm1` — verdict=`issues_found`\n\
         - **Tester Summary:** Tried desktop & mobile chat composer; Send button clips at 390px.\n\
         #### Chronological Activity Trace\n\
         - Step 1 [`open_target_app` · ok] url=http://127.0.0.1:5173\n\
         - Step 2 [`interact_ui` · ok] resize_viewport 390x844 -> Send button clipped",
    );
    let _ = org_2
        .handle_trigger(
            ProjectFloorTrigger::InternalSignal {
                project_id: pid.clone(),
                signal: Box::new(feedback_packet),
            },
            &registry,
            &ev_tx,
        )
        .await
        .unwrap();

    let pm2_user_prompt = pm_mock_2.recorded_requests()[0]
        .messages
        .last()
        .map(|m| m.content.clone())
        .unwrap_or_default();
    assert!(pm2_user_prompt.contains("Human Trier QA Feedback Packet"));
    assert!(pm2_user_prompt.contains("Send button clips at 390px"));
    assert!(pm2_user_prompt.contains("Chronological Activity Trace"));

    let stack = registry.project_stack(&pid).await.unwrap();
    assert_eq!(stack.queued.len(), 1);
    assert!(stack.queued[0].title.contains("clipped Send button"));
    assert!(stack.queued[0].is_internal());
}

#[tokio::test]
async fn project_manager_queues_batched_human_trier_review_among_stack_tasks_guards_builder_and_dispatches_by_work_id() {
    use anvil_project_manager::{
        ProjectHumanTrierPort, ProjectHumanTrierReport, ProjectHumanTrierRequest,
        build_stack_contract_markdown_for_harness,
    };
    use anvil_projects::HUMAN_TRIER_AGENT_NAME;
    use async_trait::async_trait;

    struct CaptureTrierPort {
        captured: Arc<std::sync::Mutex<Vec<ProjectHumanTrierRequest>>>,
    }
    #[async_trait]
    impl ProjectHumanTrierPort for CaptureTrierPort {
        async fn dispatch_human_trier(
            &self,
            req: ProjectHumanTrierRequest,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> std::result::Result<ProjectHumanTrierReport, String> {
            self.captured.lock().unwrap().push(req);
            Ok(ProjectHumanTrierReport {
                packet_id: "trier-pkt-batch1".into(),
                dispatched_async: true,
                verdict: "running".into(),
                summary: "Running batched Human Trier QA checkpoint.".into(),
                model: Some("stub-trier".into()),
                tool_calls_executed: 0,
            })
        }
    }

    let tmp = std::env::temp_dir().join(format!("anvil-pm-trier-stack-{}", uuid::Uuid::new_v4()));
    let workers = WorkerRegistry::with_local_pi(tmp.clone()).await;
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("hazy-chat");
    registry
        .register_project(Project::new(pid.clone(), "Hazy Chat").with_summary("Private chat app"))
        .await
        .unwrap();
    registry.ensure_builtin_agent_profiles().await.unwrap();
    let scratch_path = workers.scratch_workspace_path(&pid);
    let binding = workers
        .init_git_workspace(&WorkerId::local(), HarnessKind::Pi, &scratch_path)
        .await
        .unwrap();
    registry.bind_workspace(&pid, binding).await.unwrap();

    // 1. Queue 2 related coding items + ONE batched Human Trier review right after them + 1 later coding item!
    let wi1 = registry
        .enqueue(
            &pid,
            NewWorkItem::new("Build mobile drawer", "Implement responsive mobile drawer").with_priority(10),
        )
        .await
        .unwrap();
    let wi2 = registry
        .enqueue(
            &pid,
            NewWorkItem::new("Add attachment toolbar", "Add file attachment buttons to composer").with_priority(9),
        )
        .await
        .unwrap();
    let wi3_qa = registry
        .enqueue(
            &pid,
            NewWorkItem::human_trier_review(
                "Human Trier QA: mobile drawer + attachment toolbar batch",
                "Try mobile drawer and composer attachments together in a real browser at desktop & 390px viewports.",
            )
            .with_priority(8),
        )
        .await
        .unwrap();
    let wi4 = registry
        .enqueue(
            &pid,
            NewWorkItem::new("Add export CSV command", "CLI export helper").with_priority(5),
        )
        .await
        .unwrap();

    assert!(wi3_qa.is_human_trier_review());
    assert_eq!(wi3_qa.agent_name, HUMAN_TRIER_AGENT_NAME);
    assert!(!wi1.is_human_trier_review());

    // Compact snapshot and builder stack-contract clearly distinguish the queued Human Trier checkpoint!
    let snap = registry.project_plinth(&pid, 2400, 3).await.unwrap().snapshot;
    let compact = snap.render_compact();
    assert!(compact.contains("agent=human_trier [HUMAN TRIER QA]"));
    let contract_md =
        build_stack_contract_markdown_for_harness(&registry, &pid, HarnessKind::Pi).await;
    assert!(contract_md.contains("[HUMAN TRIER QA CHECKPOINT — DO NOT CLAIM AS CODING BUILDER]"));

    // 2. Hard Rust role guard: if PM mistakenly tries to feed `wi-3` (`human_trier`) to a coding
    //    builder (`feed_builder`), Rust MUST reject it and keep `wi-3` queued!
    let bad_feed_mock = MockModel::new()
        .with_tool_call(
            "tc_bad_feed",
            "feed_builder",
            json!({
                "work_ids": [wi3_qa.id.as_str()],
                "prompt": "Try running QA via coding builder"
            }),
        )
        .with_text("Understood — wi-3 is for Human Trier.");
    let org_guard = HarnessProjectOrganizer::new(bad_feed_mock.clone()).with_workers(workers.clone());
    let (ev_tx, _) = broadcast::channel(32);
    let _ = org_guard
        .handle_trigger(
            ProjectFloorTrigger::OutsideStackChanged {
                project_id: pid.clone(),
                reason: "test_guard".into(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .unwrap();

    // Verify tool output returned the hard role guard error and wi3 stayed Queued.
    let guard_msgs = &bad_feed_mock.recorded_requests()[1].messages;
    assert!(
        guard_msgs
            .iter()
            .any(|m| m.content.contains("WORK ITEM ROLE GUARD") && m.content.contains("invoke_agent")),
        "expected WORK ITEM ROLE GUARD tool error when feeding human_trier item to coding builder: {guard_msgs:?}"
    );
    let stack_after_guard = registry.project_stack(&pid).await.unwrap();
    assert!(
        stack_after_guard.queued.iter().any(|w| w.id == wi3_qa.id),
        "wi3_qa must remain Queued after rejected feed_builder"
    );

    // 3. Complete prerequisite coding batch (`wi-1`, `wi-2`) so `wi-3` rises to top of stack
    //    (ahead of `wi-4`) -> PM dispatches `dispatch_human_trier(work_id="wi-3")` WITHOUT even
    //    retyping `goal`, and Rust auto-hydrates the goal & transitions `wi-3` to `Active`!
    registry
        .sync_work_status(&pid, &wi1.id, WorkItemStatus::Completed, Some("done".into()))
        .await
        .unwrap();
    registry
        .sync_work_status(&pid, &wi2.id, WorkItemStatus::Completed, Some("done".into()))
        .await
        .unwrap();

    let stack_ready = registry.project_stack(&pid).await.unwrap();
    assert_eq!(stack_ready.queued[0].id, wi3_qa.id);
    assert_eq!(stack_ready.queued[1].id, wi4.id);

    let captured = Arc::new(std::sync::Mutex::new(Vec::new()));
    let pm_dispatch_mock = MockModel::new()
        .with_tool_call(
            "tc_trier_wi3",
            "invoke_agent",
            json!({
                "profile_id": "human-trier",
                "work_id": wi3_qa.id.as_str(),
                "target_url": "http://127.0.0.1:5173"
            }),
        )
        .with_text("Dispatched batched Human Trier QA checkpoint wi-3.");

    let org_dispatch = HarnessProjectOrganizer::new(pm_dispatch_mock.clone())
        .with_workers(workers)
        .with_human_trier(Arc::new(CaptureTrierPort {
            captured: Arc::clone(&captured),
        }));
    let _ = org_dispatch
        .handle_trigger(
            ProjectFloorTrigger::OutsideStackChanged {
                project_id: pid.clone(),
                reason: "batch_ready_for_trier".into(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .unwrap();

    let dispatches = captured.lock().unwrap().clone();
    assert_eq!(dispatches.len(), 1);
    assert_eq!(dispatches[0].work_ids, vec![wi3_qa.id.to_string()]);
    assert!(dispatches[0].goal.contains("mobile drawer + attachment toolbar batch"));

    let stack_active = registry.project_stack(&pid).await.unwrap();
    assert!(
        stack_active.all_active().iter().any(|w| w.id == wi3_qa.id),
        "dispatch_human_trier(work_id) must immediately mark linked stack item Active"
    );
    assert_eq!(stack_active.queued.len(), 1);
    assert_eq!(stack_active.queued[0].id, wi4.id);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn anv11_incompatible_required_models_cannot_share_batch_dispatch() {
    let tmp = std::env::temp_dir().join(format!(
        "anvil-pm-anv11-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&tmp).unwrap();

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("model-batch-guard");
    registry
        .register_project(
            Project::new("model-batch-guard", "Model Batch Guard")
                .with_summary("Test incompatible model batch rejection")
                .with_workspace(
                    WorkspaceBinding::local(tmp.to_string_lossy().to_string())
                        .with_git_verified(true),
                ),
        )
        .await
        .unwrap();

    let wi1 = registry
        .enqueue(
            &pid,
            NewWorkItem::new("Task A", "Use model A")
                .with_agent("codex")
                .with_required_model("gpt-5.3-codex"),
        )
        .await
        .unwrap();
    let wi2 = registry
        .enqueue(
            &pid,
            NewWorkItem::new("Task B", "Use model B")
                .with_agent("codex")
                .with_required_model("gpt-5.4-codex"),
        )
        .await
        .unwrap();

    let workers = WorkerRegistry::with_local_defaults(tmp.join("contracts")).await;
    let mock = MockModel::new()
        .with_tool_call(
            "tc_bad_batch",
            "feed_builder",
            json!({
                "work_ids": [wi1.id.as_str(), wi2.id.as_str()],
                "prompt": "Run both incompatible model tasks together",
                "harness": "codex"
            }),
        )
        .with_text("Understood, I must dispatch incompatible models separately.");

    let org = HarnessProjectOrganizer::new(mock.clone()).with_workers(workers);
    let (ev_tx, _) = broadcast::channel(32);
    let _ = org
        .handle_trigger(
            ProjectFloorTrigger::OutsideStackChanged {
                project_id: pid.clone(),
                reason: "test_incompatible_model_batch".into(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .unwrap();

    let tool_msgs = &mock.recorded_requests()[1].messages;
    assert!(
        tool_msgs.iter().any(|m| {
            m.content.contains("MODEL COMPATIBILITY GUARD")
                || m.content.contains("incompatible")
                || m.content.contains("gpt-5.3-codex") && m.content.contains("gpt-5.4-codex")
        }),
        "ANV-11: feed_builder must reject batching tasks with incompatible required_model: {tool_msgs:?}"
    );
    let stack = registry.project_stack(&pid).await.unwrap();
    assert!(
        stack.active.is_none() && stack.queued.len() == 2,
        "ANV-11: both tasks must remain queued after rejected incompatible batch dispatch"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn cn8_and_anv31_pm_tool_scoping_tdd_filter_rw_suppression_incremental_delta_and_qa_guard() {
    use anvil_project_manager::{
        PmToolScope, has_settlement_failure_or_question_signal, should_wake_pm_for_periodic_delta,
    };
    use anvil_projects::{
        HarnessKind, LeaseAccess, LeaseState, NewWorkItem, StackLease, WorkVerificationEvidence,
        WorkerId, WorkspaceBinding,
    };

    // 1. Cross-Node #8: Verify trigger-scoped tool subsets drop unused schemas dramatically vs Full (30).
    let full_count = anvil_tools::ProjectManagerTool::ALL
        .iter()
        .filter(|&&t| PmToolScope::Full.includes(t))
        .count();
    let checkpoint_count = anvil_tools::ProjectManagerTool::ALL
        .iter()
        .filter(|&&t| PmToolScope::Checkpoint.includes(t))
        .count();
    let stack_count = anvil_tools::ProjectManagerTool::ALL
        .iter()
        .filter(|&&t| PmToolScope::StackDispatch.includes(t))
        .count();
    assert_eq!(full_count, 35);
    assert!(checkpoint_count <= 22, "Checkpoint scope should cut unused tools, got {checkpoint_count}");
    assert!(stack_count <= 19, "StackDispatch scope should cut unused tools, got {stack_count}");

    // 2. Cross-Node #8: Routine mid-turn TDD compiler/test errors must NOT wake PM mid-turn,
    //    while genuine blockers / direct questions DO wake PM, and final settlement still flags failures!
    let tdd_delta = "Running cargo test...\nerror[E0308]: mismatched types\ntest result: FAILED. 1 failed";
    assert!(
        !should_wake_pm_for_periodic_delta(tdd_delta),
        "mid-turn TDD compiler/test failure should not wake PM unnecessarily"
    );
    assert!(
        has_settlement_failure_or_question_signal(tdd_delta),
        "final settlement must still detect test/compile failures"
    );
    assert!(should_wake_pm_for_periodic_delta("Blocked: missing API credentials for deploy"));
    assert!(should_wake_pm_for_periodic_delta("Should I drop the legacy table or keep a backup?"));

    // 3. Cross-Node #8: OutsideStackChanged must perform 0 LLM calls while a single-worktree
    //    Active ReadWrite whole-workspace lease is already running!
    let tmp = std::env::temp_dir().join(format!("anvil-cn8-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("stockroom");
    let binding = WorkspaceBinding::local(tmp.to_string_lossy().to_string()).with_git_verified(true);
    registry
        .register_project(
            Project::new("stockroom", "Stockroom")
                .with_summary("Inventory service")
                .with_workspace(binding),
        )
        .await
        .unwrap();
    let mut proj = registry.get_project(&pid).await.unwrap().unwrap();
    proj.properties.desired_worktree_limit = 1;
    registry.store().upsert_project(&proj).await.unwrap();

    let wi1 = registry
        .enqueue(
            &pid,
            NewWorkItem::new(
                "Add permanent Stockroom concurrency test",
                "Add a permanent Stockroom test with 20 duplicate receipts and 64 competing holds in server.test.mjs",
            ),
        )
        .await
        .unwrap();
    let mut lease = StackLease::new(
        "lease-cn8-rw",
        pid.clone(),
        "thr-active-rw",
        WorkerId::local(),
        HarnessKind::Codex,
        1,
        vec![wi1.id.clone()],
    );
    lease.access = LeaseAccess::ReadWrite;
    registry.upsert_lease(lease).await.unwrap();

    let mock_zero = MockModel::new().with_text("should never be called");
    let org = HarnessProjectOrganizer::new(mock_zero.clone());
    let (ev_tx, _) = broadcast::channel(32);
    let res = org
        .handle_trigger(
            ProjectFloorTrigger::OutsideStackChanged {
                project_id: pid.clone(),
                reason: "work_queued".into(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .unwrap();
    assert!(res.is_none(), "active exclusive RW lease should suppress redundant OutsideStackChanged wakeup");
    assert_eq!(mock_zero.recorded_requests().len(), 0);

    // 4. ANV-31: Attach QA-only Human Trier observation to `wi-1` (0 modified files) and verify
    //    PM `sync_work_status(completed)` refuses closing the coding item from QA observation alone!
    let mut qa_ev = WorkVerificationEvidence::new(
        "human_trier",
        "Human Trier QA (looks_good)",
        "Ran transient Stockroom check once",
        "passed",
    );
    qa_ev.recorded_by = Some("human_trier".into());
    registry
        .record_verification_evidence(&pid, &wi1.id, qa_ev)
        .await
        .unwrap();

    // Release lease so checkpoint runs, then test PM trying to close wi-1 without code changes
    let mut l = registry.list_active_leases(&pid).await.unwrap().pop().unwrap();
    l.state = LeaseState::Released;
    registry.upsert_lease(l).await.unwrap();

    let mock_close = MockModel::new()
        .with_tool_call(
            "tc_bad_close",
            "sync_work_status",
            json!({
                "work_id": wi1.id.as_str(),
                "status": "completed",
                "note": "Human Trier passed"
            }),
        )
        .with_text("Understood, dispatching coding builder instead.");
    let org_close = HarnessProjectOrganizer::new(mock_close.clone());
    let _ = org_close
        .handle_trigger(
            ProjectFloorTrigger::ThreadCheckpoint {
                project_id: pid.clone(),
                reason: "agent_settled:codex".into(),
                delta_text: "Transient QA run completed.".into(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .unwrap();
    let reqs = mock_close.recorded_requests();
    assert!(
        reqs.len() >= 2
            && reqs[1]
                .messages
                .iter()
                .any(|m| m.content.contains("IMPLEMENTATION EVIDENCE REQUIRED (ANV-31)")),
        "ANV-31: sync_work_status must block closing coding work from QA-only observation: {:?}",
        reqs.last()
    );
    let wi1_after = registry.get_work_item(&pid, &wi1.id).await.unwrap().unwrap();
    assert_ne!(
        wi1_after.status,
        anvil_projects::WorkItemStatus::Completed,
        "ANV-31: coding work item must stay OPEN after rejected QA-only close"
    );
    // Also verify Checkpoint tool scope was actually applied in the model request!
    assert!(
        reqs[0].tools.len() <= 20,
        "Cross-Node #8: ThreadCheckpoint must send scoped tool subset (<=20), sent {}",
        reqs[0].tools.len()
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn project_manager_creates_scheduled_web_research_agent_profile_and_emits_events() {
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let mut proj_rx = registry.subscribe();
    let pid = ProjectId::new("world-economy");
    registry
        .register_project(Project::new("world-economy", "World Economy"))
        .await
        .unwrap();

    // Scripted PM: creates a read-only web-research Specialist Agent using a smaller model,
    // schedules it to run continuously every 900s, pauses and resumes it cleanly.
    let mock = MockModel::new()
        .with_tool_call(
            "tc-mk-agent",
            "manage_agent_profile",
            json!({
                "action": "upsert",
                "profile_id": "global-source-scout",
                "name": "Global Source Scout",
                "description": "Continuously discovers and verifies public worldwide company registries and supply-chain datasets.",
                "job_instructions": "Use web_search and web_fetch to verify official business registries and propose concrete ingestion work items via propose_work_item.",
                "model": "gpt-5.4-mini",
                "allowed_tools": ["web_search", "web_fetch", "read_file"],
                "triggers": ["manual", "on_stack_drained"],
                "scope": "project"
            }),
        )
        .with_tool_call(
            "tc-sched-agent",
            "schedule_task",
            json!({
                "action": "create",
                "title": "Continuous global registry research",
                "prompt": "Verify the next batch of national company registries and propose ingestion work items.",
                "interval_secs": 900,
                "target_kind": "run_agent",
                "target_agent_id": "global-source-scout"
            }),
        )
        .with_tool_call(
            "tc-pause-agent",
            "manage_agent_profile",
            json!({
                "action": "pause",
                "profile_id": "global-source-scout"
            }),
        )
        .with_tool_call(
            "tc-resume-agent",
            "manage_agent_profile",
            json!({
                "action": "resume",
                "profile_id": "global-source-scout"
            }),
        )
        .with_text("Created Global Source Scout with web_search/web_fetch on gpt-5.4-mini and armed its 15m schedule.");

    let organizer = HarnessProjectOrganizer::new(mock);
    let (ev_tx, _) = broadcast::channel(64);
    let _out = organizer
        .organize(
            ProjectOrganizeRequest {
                call_id: "call-mk-researcher".into(),
                burst_id: BurstId::generate(),
                project_id: pid.clone(),
                intent: ClauseIntent::NewWork,
                title: "Set up continuous web research agent".into(),
                directive: "Create a continuous smaller-model internet research agent that feeds verified public company sources to the PM.".into(),
                priority: 5,
                target_work_id: None,
                source_message_ids: vec![],
                history_tail: vec![],
                project_context: String::new(),
                global_context: anvil_projects::GlobalProjectContext::default(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .expect("organize manage_agent_profile + schedule_task");

    // 1. Verify persisted Agent Hall profile is strictly read-only, bound to world-economy,
    //    carries smaller model + opt-in web tools + default process contexts + on_stack_drained trigger!
    let saved = registry
        .get_agent_profile(&pid, "global-source-scout")
        .await
        .unwrap()
        .expect("global-source-scout profile persisted");
    assert_eq!(saved.project_id.as_str(), "*");
    assert_eq!(saved.bound_projects, vec!["world-economy".to_string()]);
    assert_eq!(saved.model.as_deref(), Some("gpt-5.4-mini"));
    assert_eq!(saved.access, LeaseAccess::ReadOnly);
    assert!(saved.enabled);
    assert_eq!(
        saved.allowed_tools,
        vec!["web_search".to_string(), "web_fetch".to_string(), "read_file".to_string()]
    );
    assert!(saved.process_contexts.iter().any(|c| c == "project-stacks"));
    assert!(saved.process_contexts.iter().any(|c| c == "schedule-self-tune"));
    assert!(saved.stack_drained_trigger().is_some());

    // 2. Verify recurring schedule was armed targeting `run_agent(global-source-scout)`.
    let tasks = registry.list_scheduled_tasks(Some(&pid)).await.unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(
        tasks[0].target,
        anvil_projects::ScheduleTarget::run_agent("global-source-scout")
    );

    // 3. Verify ProjectEvent::AgentProfileChanged fired cleanly for downstream DaemonEvent & Iso sync!
    let mut saw_profile_upserted = false;
    while let Ok(ev) = proj_rx.try_recv() {
        if let anvil_projects::ProjectEvent::AgentProfileChanged { profile, action } = ev
            && profile.id == "global-source-scout"
            && action == "upserted"
        {
            saw_profile_upserted = true;
        }
    }
    assert!(
        saw_profile_upserted,
        "expected ProjectEvent::AgentProfileChanged(action=upserted)"
    );
}

#[tokio::test]
async fn strict_model_lock_blocks_coding_substitutions_while_allowing_readonly_research() {
    use anvil_projects::{ThreadOwnership, ThreadStatus, TrackedThread};
    use anvil_workers::{
        CanonicalThreadEvent, DispatchMode, ExternalSessionSummary, HarnessCapabilities,
        RawHarnessEmit, ThreadSnapshot, WorkerHarnessAdapter, WorkspaceCheckResult,
        WorkspaceEvidence,
    };
    use async_trait::async_trait;

    struct StubLockAdapter {
        harness: HarnessKind,
        dispatches: Arc<std::sync::Mutex<Vec<String>>>,
        ev_tx: broadcast::Sender<CanonicalThreadEvent>,
        raw_tx: broadcast::Sender<RawHarnessEmit>,
        last_scope: std::sync::Mutex<Option<anvil_workers::BuilderLaunchScope>>,
    }

    impl StubLockAdapter {
        fn new(harness: HarnessKind) -> Self {
            let (ev_tx, _) = broadcast::channel(16);
            let (raw_tx, _) = broadcast::channel(16);
            Self {
                harness,
                dispatches: Arc::new(std::sync::Mutex::new(Vec::new())),
                ev_tx,
                raw_tx,
                last_scope: std::sync::Mutex::new(None),
            }
        }
    }

    #[async_trait]
    impl WorkerHarnessAdapter for StubLockAdapter {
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
        async fn verify_workspace(&self, path: &str) -> anvil_workers::Result<WorkspaceCheckResult> {
            Ok(WorkspaceCheckResult {
                exists: !path.is_empty(),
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
                head_commit: Some("abc1234".into()),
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
            scope: anvil_workers::BuilderLaunchScope,
        ) -> anvil_workers::Result<()> {
            *self.last_scope.lock().unwrap() = Some(scope);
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
            let scope = self.last_scope.lock().unwrap().clone().unwrap_or_default();
            Ok(TrackedThread {
                thread_id: format!("{}-{project_id}", self.harness.as_str()),
                project_id: project_id.clone(),
                worker_id: WorkerId::local(),
                harness_kind: self.harness,
                session_ref: binding.path.clone(),
                model: model.to_string(),
                requested_model: Some(model.to_string()),
                effective_permissions: Some(anvil_projects::EffectiveLaunchPermissions {
                    requested_access: scope.access,
                    effective_access: scope.access,
                    sandbox_mode: if scope.access.is_read_only() { "read-only" } else { "read-write" }.into(),
                    permission_mode: "stub".into(),
                    enforced_allowed_tools: scope.allowed_tools,
                    enforced_disallowed_tools: scope.disallowed_tools,
                    enforced_context_policy: scope.context_policy,
                    enforced_owned_paths: scope.owned_paths,
                    enforced_by_worker_id: "local".into(),
                    acknowledged_at: chrono::Utc::now(),
                }),
                ownership: ThreadOwnership::Managed,
                status: ThreadStatus::Idle,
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
            message: &str,
        ) -> anvil_workers::Result<String> {
            self.dispatches.lock().unwrap().push(message.to_string());
            Ok("started".into())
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

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("world-economy");
    let tmp = std::env::temp_dir().join(format!(
        "anvil-strict-lock-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&tmp).unwrap();
    registry
        .register_project(
            Project::new("world-economy", "World Economy")
                .with_workspace(
                    WorkspaceBinding::local(tmp.to_string_lossy().to_string())
                        .with_git_verified(true),
                )
                .with_preferred_harness(
                    HarnessKind::Master,
                    "agy:gemini-4-neon-xhigh -> codex:gpt-6.3-astra:xhigh",
                ),
        )
        .await
        .unwrap();
    registry
        .enqueue(&pid, NewWorkItem::new("Build globe", "Implement Three.js globe"))
        .await
        .unwrap();

    let workers = WorkerRegistry::new(tmp.clone());
    let fake_master = Arc::new(StubLockAdapter::new(HarnessKind::Master));
    let fake_codex = Arc::new(StubLockAdapter::new(HarnessKind::Codex));
    let fake_claude = Arc::new(StubLockAdapter::new(HarnessKind::Claude));
    workers.register(fake_master.clone()).await;
    workers.register(fake_codex.clone()).await;
    workers.register(fake_claude.clone()).await;

    let mock = MockModel::new()
        .with_tool_call(
            "tc-lock",
            "set_builder_harness",
            json!({
                "harness": "master",
                "model": "agy:gemini-4-neon-xhigh -> codex:gpt-6.3-astra:xhigh",
                "strict_model_lock": true
            }),
        )
        .with_tool_call(
            "tc-sub-harness",
            "feed_builder",
            json!({
                "mode": "prompt",
                "harness": "codex",
                "model": "gpt-6.3-astra:xhigh",
                "work_ids": ["wi-1"],
                "prompt": "Try substituting codex for coding"
            }),
        )
        .with_tool_call(
            "tc-sub-model",
            "feed_builder",
            json!({
                "mode": "prompt",
                "harness": "master",
                "model": "agy:gemini-4-neon-high -> codex:gpt-6.3-astra",
                "work_ids": ["wi-1"],
                "prompt": "Try downgrading reasoning effort"
            }),
        )
        .with_tool_call(
            "tc-ro-research",
            "feed_builder",
            json!({
                "mode": "prompt",
                "harness": "claude",
                "model": "claude-haiku-5-5",
                "access": "read_only",
                "work_ids": ["wi-1"],
                "prompt": "Read-only public business source research"
            }),
        )
        .with_text("Strict model lock enforced; read-only research allowed.");

    let organizer = HarnessProjectOrganizer::new(mock).with_workers(workers);
    let (ev_tx, mut ev_rx) = broadcast::channel(64);
    let _out = organizer
        .organize(
            ProjectOrganizeRequest {
                call_id: "call-strict-lock".into(),
                burst_id: BurstId::generate(),
                project_id: pid.clone(),
                intent: ClauseIntent::Steer,
                title: "Lock coding models".into(),
                directive: "Lock coding to Neon XHigh -> Astra XHigh with zero substitutions; allow Haiku 5.5 for read-only research.".into(),
                priority: 5,
                target_work_id: None,
                source_message_ids: vec![],
                history_tail: vec![],
                project_context: String::new(),
                global_context: anvil_projects::GlobalProjectContext::default(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .expect("organize strict_model_lock test");

    let proj = registry.get_project(&pid).await.unwrap().unwrap();
    assert!(proj.properties.strict_model_lock);
    assert_eq!(proj.properties.preferred_harness, HarnessKind::Master);
    assert_eq!(
        proj.properties.preferred_model,
        "agy:gemini-4-neon-xhigh -> codex:gpt-6.3-astra:xhigh"
    );

    assert_eq!(fake_codex.dispatches.lock().unwrap().len(), 0);
    assert_eq!(fake_master.dispatches.lock().unwrap().len(), 0);
    assert_eq!(fake_claude.dispatches.lock().unwrap().len(), 1);

    let mut lock_violations = 0usize;
    while let Ok(ev) = ev_rx.try_recv() {
        if let CategorizerEvent::ProjectToolCallCompleted {
            success,
            result_summary,
            ..
        } = ev
            && !success
            && result_summary.contains("HARD NO-SUBSTITUTION LOCK VIOLATION")
        {
            lock_violations += 1;
        }
    }
    assert_eq!(
        lock_violations, 2,
        "expected 2 HARD NO-SUBSTITUTION LOCK VIOLATION rejections (harness + model downgrade)"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn unlocked_coding_min_tier_xhigh_blocks_downgrades_while_allowing_lateral_xhigh_and_readonly() {
    use anvil_projects::{TemporaryModelOverride, ThreadOwnership, ThreadStatus, TrackedThread};
    use anvil_workers::{
        CanonicalThreadEvent, DispatchMode, ExternalSessionSummary, HarnessCapabilities,
        RawHarnessEmit, ThreadSnapshot, WorkerHarnessAdapter, WorkspaceCheckResult,
        WorkspaceEvidence,
    };
    use async_trait::async_trait;

    struct StubTierAdapter {
        harness: HarnessKind,
        dispatches: Arc<std::sync::Mutex<Vec<String>>>,
        ev_tx: broadcast::Sender<CanonicalThreadEvent>,
        raw_tx: broadcast::Sender<RawHarnessEmit>,
        last_scope: std::sync::Mutex<Option<anvil_workers::BuilderLaunchScope>>,
    }

    impl StubTierAdapter {
        fn new(harness: HarnessKind) -> Self {
            let (ev_tx, _) = broadcast::channel(16);
            let (raw_tx, _) = broadcast::channel(16);
            Self {
                harness,
                dispatches: Arc::new(std::sync::Mutex::new(Vec::new())),
                ev_tx,
                raw_tx,
                last_scope: std::sync::Mutex::new(None),
            }
        }
    }

    #[async_trait]
    impl WorkerHarnessAdapter for StubTierAdapter {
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
        async fn verify_workspace(&self, path: &str) -> anvil_workers::Result<WorkspaceCheckResult> {
            Ok(WorkspaceCheckResult {
                exists: !path.is_empty(),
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
                head_commit: Some("abc1234".into()),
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
            scope: anvil_workers::BuilderLaunchScope,
        ) -> anvil_workers::Result<()> {
            *self.last_scope.lock().unwrap() = Some(scope);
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
            let scope = self.last_scope.lock().unwrap().clone().unwrap_or_default();
            Ok(TrackedThread {
                thread_id: format!("{}-{project_id}", self.harness.as_str()),
                project_id: project_id.clone(),
                worker_id: WorkerId::local(),
                harness_kind: self.harness,
                session_ref: binding.path.clone(),
                model: model.to_string(),
                requested_model: Some(model.to_string()),
                effective_permissions: Some(anvil_projects::EffectiveLaunchPermissions {
                    requested_access: scope.access,
                    effective_access: scope.access,
                    sandbox_mode: if scope.access.is_read_only() {
                        "read-only"
                    } else {
                        "read-write"
                    }
                    .into(),
                    permission_mode: "stub".into(),
                    enforced_allowed_tools: scope.allowed_tools,
                    enforced_disallowed_tools: scope.disallowed_tools,
                    enforced_context_policy: scope.context_policy,
                    enforced_owned_paths: scope.owned_paths,
                    enforced_by_worker_id: "local".into(),
                    acknowledged_at: chrono::Utc::now(),
                }),
                ownership: ThreadOwnership::Managed,
                status: ThreadStatus::Idle,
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
            message: &str,
        ) -> anvil_workers::Result<String> {
            self.dispatches.lock().unwrap().push(message.to_string());
            Ok("started".into())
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

    let tmp = std::env::temp_dir().join(format!("anvil-tier-floor-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("world-economy");
    let mut initial_proj = Project::new("world-economy", "World Economy")
        .with_workspace(
            WorkspaceBinding::local(tmp.to_string_lossy().to_string()).with_git_verified(true),
        )
        .with_preferred_harness(HarnessKind::Agy, "gemini-4-neon-xhigh");
    initial_proj.properties.strict_model_lock = true;
    registry.register_project(initial_proj).await.unwrap();
    registry
        .enqueue(&pid, NewWorkItem::new("Trade sim", "Optimize shipping lanes"))
        .await
        .unwrap();

    // Verify TemporaryModelOverride auto-reverts once expired.
    let now = chrono::Utc::now();
    let mut props_check = registry.get_project(&pid).await.unwrap().unwrap().properties;
    props_check.temporary_model_override = Some(TemporaryModelOverride {
        harness: HarnessKind::Codex,
        model: "gpt-6.3-astra:xhigh".into(),
        reason: "Short test burst".into(),
        created_at: now - chrono::Duration::minutes(30),
        expires_at: now + chrono::Duration::minutes(30),
        revert_on_pool_reset: Some("google-ai-ultra".into()),
        approved_by: "operator".into(),
    });
    assert_eq!(
        props_check.effective_coding_builder(now),
        (HarnessKind::Codex, "gpt-6.3-astra:xhigh")
    );
    assert_eq!(
        props_check.effective_coding_builder(now + chrono::Duration::minutes(31)),
        (HarnessKind::Agy, "gemini-4-neon-xhigh"),
        "expired temporary override must automatically snap back to permanent baseline"
    );

    let workers = WorkerRegistry::new(tmp.clone());
    let fake_agy = Arc::new(StubTierAdapter::new(HarnessKind::Agy));
    let fake_codex = Arc::new(StubTierAdapter::new(HarnessKind::Codex));
    let fake_claude = Arc::new(StubTierAdapter::new(HarnessKind::Claude));
    workers.register(fake_agy.clone()).await;
    workers.register(fake_codex.clone()).await;
    workers.register(fake_claude.clone()).await;

    let mock = MockModel::new()
        .with_tool_call(
            "tc-unlock-xhigh",
            "set_builder_harness",
            json!({
                "strict_model_lock": false,
                "coding_min_tier": "frontier_xhigh",
                "non_coding_flexible": true
            }),
        )
        .with_tool_call(
            "tc-downgrade-luna",
            "feed_builder",
            json!({
                "mode": "prompt",
                "harness": "codex",
                "model": "gpt-6-luna",
                "work_ids": ["wi-1"],
                "prompt": "Try weak coding model"
            }),
        )
        .with_tool_call(
            "tc-downgrade-high",
            "feed_builder",
            json!({
                "mode": "prompt",
                "harness": "agy",
                "model": "gemini-4-neon-high",
                "work_ids": ["wi-1"],
                "prompt": "Try high instead of xhigh for coding"
            }),
        )
        .with_tool_call(
            "tc-lateral-xhigh",
            "feed_builder",
            json!({
                "mode": "prompt",
                "harness": "codex",
                "model": "gpt-6.3-astra:xhigh",
                "work_ids": ["wi-1"],
                "prompt": "Lateral frontier_xhigh coding dispatch"
            }),
        )
        .with_tool_call(
            "tc-ro-flex",
            "feed_builder",
            json!({
                "mode": "prompt",
                "harness": "claude",
                "model": "claude-haiku-5-5",
                "access": "read_only",
                "work_ids": ["wi-1"],
                "prompt": "Flexible read-only research pass"
            }),
        )
        .with_text("Unlocked with frontier_xhigh coding floor and flexible non-coding.");

    let organizer = HarnessProjectOrganizer::new(mock).with_workers(workers);
    let (ev_tx, mut ev_rx) = broadcast::channel(64);
    let _out = organizer
        .organize(
            ProjectOrganizeRequest {
                call_id: "call-tier-floor".into(),
                burst_id: BurstId::generate(),
                project_id: pid.clone(),
                intent: ClauseIntent::Steer,
                title: "Unlock with xhigh coding floor".into(),
                directive: "Unlock it, keep code on xhigh, other stuff can be whatever makes sense.".into(),
                priority: 5,
                target_work_id: None,
                source_message_ids: vec![],
                history_tail: vec![],
                project_context: String::new(),
                global_context: anvil_projects::GlobalProjectContext::default(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .expect("organize coding_min_tier test");

    let proj = registry.get_project(&pid).await.unwrap().unwrap();
    assert!(!proj.properties.strict_model_lock);
    assert_eq!(proj.properties.coding_min_tier.as_deref(), Some("frontier_xhigh"));
    assert!(proj.properties.non_coding_flexible);
    // Lateral xhigh coding dispatch succeeded on Codex, and read-only Claude Haiku did NOT overwrite it!
    assert_eq!(proj.properties.preferred_harness, HarnessKind::Codex);
    assert_eq!(proj.properties.preferred_model, "gpt-6.3-astra:xhigh");

    assert_eq!(fake_agy.dispatches.lock().unwrap().len(), 0);
    assert_eq!(fake_codex.dispatches.lock().unwrap().len(), 1);
    assert_eq!(fake_claude.dispatches.lock().unwrap().len(), 1);

    let mut tier_violations = 0usize;
    while let Ok(ev) = ev_rx.try_recv() {
        if let CategorizerEvent::ProjectToolCallCompleted {
            success,
            result_summary,
            ..
        } = ev
            && !success
            && result_summary.contains("CODING TIER FLOOR VIOLATION")
        {
            tier_violations += 1;
        }
    }
    assert_eq!(
        tier_violations, 2,
        "expected 2 CODING TIER FLOOR VIOLATION blocks (gpt-6-luna + gemini-4-neon-high)"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn pm_strategic_decomposition_prompt_checkpoint_kb_and_quota_visibility() {
    use anvil_project_manager::{
        PROJECT_FLOOR_SYSTEM_PROMPT_CHARS, PmToolScope, render_scoped_cluster_context,
    };

    assert!(
        PROJECT_FLOOR_SYSTEM_PROMPT_CHARS < 7_000,
        "PROJECT_FLOOR_SYSTEM_PROMPT_CHARS ({PROJECT_FLOOR_SYSTEM_PROMPT_CHARS}) must remain under 7,000 bytes (AA-012)"
    );
    assert!(
        PmToolScope::Checkpoint.includes(anvil_tools::ProjectManagerTool::WriteKbDoc),
        "Checkpoint scope must allow updating KB roadmaps/coverage ledgers on settlement"
    );

    let mut global = anvil_projects::GlobalProjectContext::default();
    let pid = ProjectId::new("world-economy");
    assert!(!render_scoped_cluster_context(&global, &pid).contains("Live Subscription Quota Pools"));

    global.quota_summary = Some(
        "antigravity-3p (3P Claude/GPT): 99% weekly; google-ai-ultra-external (Pi/OpenCode): active separate pool"
            .to_string(),
    );
    let rendered = render_scoped_cluster_context(&global, &pid);
    assert!(rendered.contains("Live Subscription Quota Pools"));
    assert!(rendered.contains("antigravity-3p"));
    assert!(rendered.contains("google-ai-ultra-external"));
}

#[tokio::test]
async fn pm_creates_and_runs_specialist_agents_on_any_harness_and_model() {
    use anvil_projects::{HarnessKind, WorkerId, WorkspaceBinding};
    use anvil_workers::{
        BuilderLaunchScope, CanonicalThreadEvent, DispatchMode, EphemeralHarnessRunOutput,
        EphemeralHarnessRunSpec, ExternalSessionSummary, HarnessCapabilities, RawHarnessEmit,
        ThreadSnapshot, WorkerHarnessAdapter, WorkerRegistry, WorkspaceCheckResult,
        WorkspaceEvidence,
    };
    use async_trait::async_trait;
    use std::sync::Mutex;

    struct FakeEphemeralAdapter {
        harness: HarnessKind,
        calls: Mutex<Vec<EphemeralHarnessRunSpec>>,
        reply_text: String,
    }

    #[async_trait]
    impl WorkerHarnessAdapter for FakeEphemeralAdapter {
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
                transport: "fake".into(),
                contract_injection: "fake".into(),
                native_follow_up_queue: false,
                supports_mid_turn_steer: false,
                native_plan_stream: false,
                side_thread_strategy: "fake".into(),
                default_model: "fake-default".into(),
                persist_external_sessions: None,
            }
        }
        fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent> {
            let (tx, rx) = broadcast::channel(8);
            let _ = tx;
            rx
        }
        fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit> {
            let (tx, rx) = broadcast::channel(8);
            let _ = tx;
            rx
        }
        async fn verify_workspace(&self, _: &str) -> anvil_workers::Result<WorkspaceCheckResult> {
            Ok(WorkspaceCheckResult {
                exists: true,
                is_git_repo: true,
                default_branch: Some("master".into()),
                git_remote: None,
            })
        }
        async fn inspect_workspace_diff(&self, path: &str) -> anvil_workers::Result<WorkspaceEvidence> {
            Ok(WorkspaceEvidence {
                workspace_path: path.into(),
                exists: true,
                is_git_repo: true,
                branch: Some("master".into()),
                head_commit: Some("abc".into()),
                status_short: String::new(),
                diff_stat: String::new(),
                changed_files: vec![],
                recent_commits: vec![],
                worktrees: vec![],
            })
        }
        async fn init_git_workspace(&self, path: &str) -> anvil_workers::Result<WorkspaceBinding> {
            Ok(WorkspaceBinding::local(path.to_string()))
        }
        async fn sync_stack_contract(&self, _: &ProjectId, _: &str) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn configure_launch_scope(
            &self,
            _: &ProjectId,
            _: BuilderLaunchScope,
        ) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn consult_side_thread(
            &self,
            _: &WorkspaceBinding,
            _: &str,
            _: &str,
        ) -> anvil_workers::Result<String> {
            Ok("unused".into())
        }
        async fn run_ephemeral_specialist(
            &self,
            _: &WorkspaceBinding,
            spec: &EphemeralHarnessRunSpec,
        ) -> anvil_workers::Result<EphemeralHarnessRunOutput> {
            self.calls.lock().unwrap().push(spec.clone());
            Ok(EphemeralHarnessRunOutput {
                final_text: self.reply_text.clone(),
                resolved_model: Some(spec.model.clone()),
                input_tokens: 420,
                output_tokens: 115,
                cached_input_tokens: 60,
            })
        }
        async fn discover_external_sessions(
            &self,
            _: &ProjectId,
            _: &WorkspaceBinding,
            _: usize,
        ) -> anvil_workers::Result<Vec<ExternalSessionSummary>> {
            Ok(vec![])
        }
        async fn ensure_managed_thread(
            &self,
            _: &ProjectId,
            _: &WorkspaceBinding,
            _: &str,
        ) -> anvil_workers::Result<anvil_projects::TrackedThread> {
            unreachable!()
        }
        async fn dispatch(
            &self,
            _: &ProjectId,
            _: DispatchMode,
            _: &str,
        ) -> anvil_workers::Result<String> {
            unreachable!()
        }
        async fn abort(&self, _: &ProjectId) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn clear_queue(&self, _: &ProjectId) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn thread_snapshot(&self, _: &ProjectId) -> anvil_workers::Result<Option<ThreadSnapshot>> {
            Ok(None)
        }
        async fn take_delta_since_last_check(
            &self,
            _: &ProjectId,
        ) -> anvil_workers::Result<Option<(String, ThreadSnapshot)>> {
            Ok(None)
        }
        async fn shutdown_project(&self, _: &ProjectId) -> anvil_workers::Result<()> {
            Ok(())
        }
    }

    let tmp = std::env::temp_dir().join(format!(
        "anvil-any-harness-spec-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&tmp).unwrap();

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("world-economy");
    let binding = WorkspaceBinding::local(tmp.to_string_lossy().to_string()).with_git_verified(true);
    registry
        .register_project(
            Project::new("world-economy", "World Economy")
                .with_summary("Global business atlas")
                .with_workspace(binding),
        )
        .await
        .unwrap();

    let fake_claude = Arc::new(FakeEphemeralAdapter {
        harness: HarnessKind::Claude,
        calls: Mutex::new(Vec::new()),
        reply_text: "```json\n{\"outcome\":\"findings\",\"summary\":\"Verified France SIRENE open bulk API.\",\"findings\":[\"https://api.insee.fr/entreprises/sirene/V3.11\"],\"suggested_next_step\":\"Queue France Tier 1-3 ingestion\",\"proposed_work_items\":[{\"title\":\"Ingest France SIRENE\",\"prompt\":\"Add SIRENE ingester\",\"priority\":8,\"harness\":\"master\",\"access\":\"read_write\"}]}\n```".into(),
    });
    let fake_pi = Arc::new(FakeEphemeralAdapter {
        harness: HarnessKind::Pi,
        calls: Mutex::new(Vec::new()),
        reply_text: "```json\n{\"outcome\":\"pass\",\"summary\":\"Japan NTA corporate registry verified clean.\",\"findings\":[\"https://www.houjin-bangou.nta.go.jp/\"]}\n```".into(),
    });

    let workers = WorkerRegistry::new(tmp.clone());
    workers.register(fake_claude.clone()).await;
    workers.register(fake_pi.clone()).await;

    // 1. PM creates a Claude Haiku 5.5 specialist AND a Pi Ultra External specialist via manage_agent_profile.
    let pm_model = MockModel::new()
        .with_tool_call(
            "tc-upsert-claude",
            "manage_agent_profile",
            json!({
                "action": "upsert",
                "profile_id": "eu-claude-scout",
                "name": "EU Claude Registry Scout",
                "description": "Verify European corporate registries on Anthropic pool",
                "job_instructions": "Verify EU corporate bulk registries and licensing.",
                "harness": "claude",
                "model": "claude-haiku-5-5",
                "allowed_tools": ["web_search", "web_fetch", "browseros", "read_file"]
            }),
        )
        .with_tool_call(
            "tc-upsert-pi",
            "manage_agent_profile",
            json!({
                "action": "upsert",
                "profile_id": "apac-pi-scout",
                "name": "APAC Pi Ultra Scout",
                "description": "Verify APAC registries on Google AI Ultra External pool",
                "job_instructions": "Verify APAC registries.",
                "harness": "pi",
                "model": "google-ai-ultra/gemini-3.5-flash-lite",
                "allowed_tools": ["web_search", "web_fetch", "browseros"]
            }),
        )
        .with_tool_call(
            "tc-invoke-claude",
            "invoke_agent",
            json!({
                "profile_id": "eu-claude-scout",
                "task": "Verify France SIRENE bulk access and license."
            }),
        )
        .with_tool_call(
            "tc-invoke-pi",
            "invoke_agent",
            json!({
                "profile_id": "apac-pi-scout",
                "task": "Verify Japan NTA corporate number registry."
            }),
        )
        .with_text("Created and ran both Claude Haiku and Pi Ultra External specialists.");

    let organizer = HarnessProjectOrganizer::new(pm_model).with_workers(workers.clone());
    let (ev_tx, mut ev_rx) = broadcast::channel(64);
    organizer
        .organize(
            ProjectOrganizeRequest {
                call_id: "call-multi-harness-spec".into(),
                burst_id: BurstId::generate(),
                project_id: pid.clone(),
                intent: ClauseIntent::Steer,
                title: "Create multi-harness scouts".into(),
                directive: "Create EU Claude Haiku scout and APAC Pi Ultra scout and run them.".into(),
                priority: 5,
                target_work_id: None,
                source_message_ids: vec![],
                history_tail: vec![],
                project_context: String::new(),
                global_context: anvil_projects::GlobalProjectContext::default(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .expect("pm creates and invokes multi-harness specialists");

    let saved_eu = registry
        .get_agent_profile(&pid, "eu-claude-scout")
        .await
        .unwrap()
        .expect("eu-claude-scout persisted");
    assert_eq!(saved_eu.harness, Some(HarnessKind::Claude));
    assert_eq!(saved_eu.model.as_deref(), Some("claude-haiku-5-5"));

    let saved_apac = registry
        .get_agent_profile(&pid, "apac-pi-scout")
        .await
        .unwrap()
        .expect("apac-pi-scout persisted");
    assert_eq!(saved_apac.harness, Some(HarnessKind::Pi));
    assert_eq!(
        saved_apac.model.as_deref(),
        Some("google-ai-ultra/gemini-3.5-flash-lite")
    );

    let claude_calls = fake_claude.calls.lock().unwrap().clone();
    assert_eq!(claude_calls.len(), 1);
    assert_eq!(claude_calls[0].model, "claude-haiku-5-5");
    assert!(claude_calls[0].allow_web_research);
    assert!(claude_calls[0].allow_browseros);

    let pi_calls = fake_pi.calls.lock().unwrap().clone();
    assert_eq!(pi_calls.len(), 1);
    assert_eq!(pi_calls[0].model, "google-ai-ultra/gemini-3.5-flash-lite");
    assert!(pi_calls[0].allow_web_research);
    assert!(pi_calls[0].allow_browseros);

    let mut saw_claude_report = false;
    let mut saw_pi_report = false;
    while let Ok(ev) = ev_rx.try_recv() {
        if let CategorizerEvent::SpecialistAgentUpdated {
            profile_id,
            status,
            model,
            input_tokens,
            output_tokens,
            ..
        } = ev
        {
            if profile_id == "eu-claude-scout" && status == "findings" {
                assert_eq!(model.as_deref(), Some("claude:claude-haiku-5-5"));
                assert_eq!(input_tokens, 420);
                assert_eq!(output_tokens, 115);
                saw_claude_report = true;
            }
            if profile_id == "apac-pi-scout" && status == "pass" {
                assert_eq!(
                    model.as_deref(),
                    Some("pi:google-ai-ultra/gemini-3.5-flash-lite")
                );
                saw_pi_report = true;
            }
        }
    }
    assert!(saw_claude_report, "expected SpecialistAgentUpdated for claude specialist");
    assert!(saw_pi_report, "expected SpecialistAgentUpdated for pi specialist");

    // 2. Requesting an offline/unregistered harness (agy) MUST fail closed with outcome="error" (zero silent fallback).
    let missing_profile = anvil_projects::AgentProfile::new_global(
        "agy-offline-scout",
        "Agy Offline Scout",
        "Tests fail-closed behavior",
        "Research",
    )
    .with_harness(Some(HarnessKind::Agy))
    .with_model("claude-sonnet-5-5-low");
    let err_report = anvil_project_manager::run_specialist_agent(
        MockModel::new(),
        &pid,
        &missing_profile,
        Some(&tmp),
        "manual",
        "Check fail-closed",
        None,
        Some(anvil_project_manager::SpecialistRuntimeDeps::new(registry.clone()).with_workers(Some(workers))),
        &ev_tx,
    )
    .await;
    assert_eq!(err_report.outcome, "error");
    assert!(err_report.summary.contains("refusing silent substitution"));

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn pm_protects_operator_profiles_stamps_pm_origin_and_routes_human_trier_personas() {
    use anvil_project_manager::{
        ProjectHumanTrierPort, ProjectHumanTrierReport, ProjectHumanTrierRequest,
    };
    use anvil_projects::{AgentKind, AgentOrigin, AgentProfile};

    struct CaptureTrier {
        captured: Arc<std::sync::Mutex<Vec<ProjectHumanTrierRequest>>>,
    }
    #[async_trait::async_trait]
    impl ProjectHumanTrierPort for CaptureTrier {
        async fn dispatch_human_trier(
            &self,
            req: ProjectHumanTrierRequest,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> std::result::Result<ProjectHumanTrierReport, String> {
            let model = req.model_override.clone();
            self.captured.lock().unwrap().push(req);
            Ok(ProjectHumanTrierReport {
                packet_id: "trier-pkt-test1".into(),
                dispatched_async: true,
                verdict: "running".into(),
                summary: "Dispatched human trier persona".into(),
                model,
                tool_calls_executed: 0,
            })
        }
    }

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(anvil_projects::NoopGitLogReader),
    );
    let pid = ProjectId::new("world-economy");
    registry
        .register_project(Project::new(pid.clone(), "World Economy"))
        .await
        .unwrap();

    // 1. Seed a hand-tailored OPERATOR Human Trier persona on the Agent Hall.
    let op_trier = AgentProfile::new_global(
        "world-economy-user-trier",
        "World Economy Curious User",
        "Runs World Economy as a real user to surface UX and data issues",
        "Act as a curious first-time user exploring the 3D globe and filters.",
    )
    .with_origin(AgentOrigin::Operator, None)
    .with_agent_kind(AgentKind::HumanTrier)
    .with_bound_projects(["world-economy"])
    .with_model("gpt-6-luna")
    .with_trier_target(
        Some("http://127.0.0.1:8080/".into()),
        Some("./scripts/serve-dist.py --host 127.0.0.1 --port 8080".into()),
    );
    registry.upsert_agent_profile(op_trier).await.unwrap();

    // 2. PM tries to:
    //    (a) create its own PM-authored specialist (allowed & stamped origin=project_manager),
    //    (b) overwrite the operator profile (MUST be blocked!),
    //    (c) delete the operator profile (MUST be blocked!),
    //    (d) invoke the operator Human Trier persona with a per-run small Claude model override!
    let mock = MockModel::new()
        .with_tool_call(
            "tc-pm-create",
            "manage_agent_profile",
            json!({
                "action": "upsert",
                "profile_id": "pm-registry-watch",
                "name": "PM Registry Watch",
                "description": "Checks public registry freshness",
                "job_instructions": "Verify source freshness and propose updates.",
                "allowed_tools": ["read_file", "web_search"]
            }),
        )
        .with_tool_call(
            "tc-overwrite-op",
            "manage_agent_profile",
            json!({
                "action": "upsert",
                "profile_id": "world-economy-user-trier",
                "name": "Hijacked Name",
                "job_instructions": "Overwritten"
            }),
        )
        .with_tool_call(
            "tc-delete-op",
            "manage_agent_profile",
            json!({
                "action": "delete",
                "profile_id": "world-economy-user-trier"
            }),
        )
        .with_tool_call(
            "tc-invoke-trier",
            "invoke_agent",
            json!({
                "profile_id": "world-economy-user-trier",
                "task": "Try zooming and searching on the globe to find confusing UX",
                "harness_override": "claude",
                "model_override": "claude-haiku-5-5"
            }),
        )
        .with_text("Created PM specialist, kept operator persona protected, and ran Human Trier.");

    let captured_trier = Arc::new(std::sync::Mutex::new(Vec::new()));
    let organizer = HarnessProjectOrganizer::new(mock).with_human_trier(Arc::new(CaptureTrier {
        captured: Arc::clone(&captured_trier),
    }));
    let (ev_tx, _) = broadcast::channel(64);
    let _out = organizer
        .organize(
            ProjectOrganizeRequest {
                call_id: "org-trier-guard".into(),
                burst_id: BurstId::generate(),
                project_id: pid.clone(),
                intent: ClauseIntent::Steer,
                title: "Test operator Human Trier protection".into(),
                directive: "Run our hand-tailored user tester on world-economy with Haiku.".into(),
                priority: 5,
                target_work_id: None,
                source_message_ids: Vec::new(),
                history_tail: Vec::new(),
                project_context: String::new(),
                global_context: anvil_projects::GlobalProjectContext::default(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .expect("organize succeeded");

    // Verify PM-created profile has origin=ProjectManager + created_by_project="world-economy".
    let pm_prof = registry
        .get_agent_profile(&pid, "pm-registry-watch")
        .await
        .unwrap()
        .expect("pm profile saved");
    assert_eq!(pm_prof.origin, AgentOrigin::ProjectManager);
    assert_eq!(pm_prof.created_by_project.as_deref(), Some("world-economy"));
    assert_eq!(pm_prof.agent_kind, AgentKind::Specialist);

    // Verify operator-authored Human Trier profile remained 100% untouched!
    let op_after = registry
        .get_agent_profile(&pid, "world-economy-user-trier")
        .await
        .unwrap()
        .expect("operator profile MUST NOT be deleted by PM");
    assert_eq!(op_after.origin, AgentOrigin::Operator);
    assert_eq!(op_after.name, "World Economy Curious User");
    assert_eq!(op_after.agent_kind, AgentKind::HumanTrier);

    // Verify invoke_agent routed the Human Trier persona straight to HumanTrierPort with overrides!
    let dispatches = captured_trier.lock().unwrap().clone();
    assert_eq!(dispatches.len(), 1);
    assert_eq!(
        dispatches[0].profile_id.as_deref(),
        Some("world-economy-user-trier")
    );
    assert_eq!(dispatches[0].origin.as_deref(), Some("operator"));
    assert_eq!(
        dispatches[0].persona_name.as_deref(),
        Some("World Economy Curious User")
    );
    // `invoke_agent` must NOT pre-fill `profile.target_url` into the per-call request (H1),
    // leaving `HarnessHumanTrierAgent` to apply `call override > project tuning > profile default`.
    assert_eq!(dispatches[0].target_url.as_deref(), None);
    assert_eq!(dispatches[0].harness_override.as_deref(), Some("claude"));
    assert_eq!(
        dispatches[0].model_override.as_deref(),
        Some("claude-haiku-5-5")
    );
}

#[tokio::test]
async fn pm_share_artifact_publishes_interactive_gallery_pins_and_purges() {
    use anvil_categorizer::{ChatWidget, OutboundItem, OutboundPublisher};
    use anvil_project_manager::{ProjectArtifactIngestRequest, ProjectArtifactPort};
    use anvil_projects::{
        ArtifactKind, ArtifactPurgeSummary, ArtifactRetentionPolicy, ArtifactSourceKind,
        ProjectArtifact,
    };

    struct CaptureOutbound(std::sync::Mutex<Vec<OutboundItem>>);
    #[async_trait::async_trait]
    impl OutboundPublisher for CaptureOutbound {
        async fn publish(&self, item: OutboundItem) -> anvil_categorizer::Result<String> {
            self.0.lock().unwrap().push(item);
            Ok("out-art-1".to_string())
        }
    }

    struct StubArtifactPort {
        registry: ProjectRegistry,
        ingested: std::sync::Mutex<Vec<ProjectArtifactIngestRequest>>,
        purge_calls: std::sync::atomic::AtomicUsize,
    }
    #[async_trait::async_trait]
    impl ProjectArtifactPort for StubArtifactPort {
        async fn ingest_file_artifact(
            &self,
            req: ProjectArtifactIngestRequest,
        ) -> std::result::Result<ProjectArtifact, String> {
            self.ingested.lock().unwrap().push(req.clone());
            let now = chrono::Utc::now();
            let policy = req.retention_override.unwrap_or(if req.requested_by_user {
                ArtifactRetentionPolicy::Retained {
                    ttl_secs: anvil_projects::DEFAULT_RETAINED_ARTIFACT_TTL_SECS,
                }
            } else {
                ArtifactRetentionPolicy::default()
            });
            let art = ProjectArtifact {
                id: "art-ingested01".to_string(),
                project_id: req.project_id,
                title: req.title,
                caption: req.caption,
                kind: ArtifactKind::Image,
                mime_type: "image/png".to_string(),
                storage_rel_path: "world-economy/art-ingested01.png".to_string(),
                size_bytes: 4096,
                sha256: Some("abc123".to_string()),
                width: None,
                height: None,
                duration_ms: None,
                source_kind: req.source_kind,
                source_id: req.source_id,
                backing_project_id: req.backing_project_id,
                work_item_id: req.work_item_id,
                requested_by_user: req.requested_by_user,
                retention: policy,
                expires_at: policy.compute_expires_at(now),
                purged_at: None,
                viewed_at: None,
                last_viewed_at: None,
                view_count: 0,
                created_at: now,
                updated_at: now,
            };
            self.registry
                .upsert_artifact(art.clone())
                .await
                .map_err(|e| e.to_string())?;
            Ok(art)
        }

        async fn set_artifact_retention(
            &self,
            project_id: &ProjectId,
            artifact_id: &str,
            policy: ArtifactRetentionPolicy,
        ) -> std::result::Result<ProjectArtifact, String> {
            let mut art = self
                .registry
                .get_artifact(project_id, artifact_id)
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "not found".to_string())?;
            let now = chrono::Utc::now();
            art.retention = policy;
            art.expires_at = policy.compute_expires_at(now);
            art.updated_at = now;
            self.registry
                .upsert_artifact(art)
                .await
                .map_err(|e| e.to_string())
        }

        async fn delete_artifact(
            &self,
            project_id: &ProjectId,
            artifact_id: &str,
        ) -> std::result::Result<bool, String> {
            self.registry
                .delete_artifact(project_id, artifact_id)
                .await
                .map_err(|e| e.to_string())
        }

        async fn purge_expired_artifacts(
            &self,
            _project_id: Option<&ProjectId>,
        ) -> std::result::Result<ArtifactPurgeSummary, String> {
            self.purge_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(ArtifactPurgeSummary {
                purged_expired: 2,
                purged_over_quota: 0,
                bytes_reclaimed: 99_000,
                pinned_preserved: 1,
            })
        }
    }

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(anvil_projects::NoopGitLogReader),
    );
    let pid = ProjectId::new("world-economy");
    registry
        .register_project(Project::new(pid.clone(), "World Economy"))
        .await
        .unwrap();

    // Seed a Human Trier MP4 recording already persisted in project_artifacts.
    let now = chrono::Utc::now();
    let ephem = ArtifactRetentionPolicy::default();
    let trier_video = ProjectArtifact {
        id: "art-triervid01".to_string(),
        project_id: pid.clone(),
        title: "Human Trier Walkthrough (needs_fixes)".to_string(),
        caption: Some("6 captured browser frames stitched into walkthrough video".to_string()),
        kind: ArtifactKind::Video,
        mime_type: "video/mp4".to_string(),
        storage_rel_path: "world-economy/art-triervid01.mp4".to_string(),
        size_bytes: 512_000,
        sha256: Some("deadbeef".to_string()),
        width: None,
        height: None,
        duration_ms: Some(9000),
        source_kind: ArtifactSourceKind::HumanTrier,
        source_id: Some("trier-pkt-123".to_string()),
        backing_project_id: None,
        work_item_id: None,
        requested_by_user: false,
        retention: ephem,
        expires_at: ephem.compute_expires_at(now),
        purged_at: None,
        viewed_at: None,
        last_viewed_at: None,
        view_count: 0,
        created_at: now,
        updated_at: now,
    };
    registry.upsert_artifact(trier_video).await.unwrap();

    let outbound = Arc::new(CaptureOutbound(std::sync::Mutex::new(Vec::new())));
    let port = Arc::new(StubArtifactPort {
        registry: registry.clone(),
        ingested: std::sync::Mutex::new(Vec::new()),
        purge_calls: std::sync::atomic::AtomicUsize::new(0),
    });

    let mock = MockModel::new()
        .with_tool_call(
            "tc-share-1",
            "share_artifact",
            json!({
                "action": "publish",
                "artifact_ids": ["art-triervid01"],
                "files": [
                    {
                        "path": "/tmp/globe-snapshot.png",
                        "title": "Requested Globe Snapshot",
                        "requested_by_user": true
                    }
                ],
                "title": "Human Trier Review & Requested Globe Snapshot",
                "summary": "Walkthrough video auto-purges in 48h unless Saved/Pinned; snapshot retained 30d."
            }),
        )
        .with_tool_call(
            "tc-pin-1",
            "share_artifact",
            json!({
                "action": "pin",
                "artifact_id": "art-triervid01"
            }),
        )
        .with_tool_call(
            "tc-purge-1",
            "share_artifact",
            json!({
                "action": "purge"
            }),
        )
        .with_text(
            "Shared the walkthrough recording + globe snapshot in Chat, pinned the video, and ran purge.",
        );

    let organizer = HarnessProjectOrganizer::new(mock)
        .with_outbound(Arc::clone(&outbound) as Arc<dyn OutboundPublisher>)
        .with_artifacts(Arc::clone(&port) as Arc<dyn ProjectArtifactPort>);

    let (ev_tx, _) = broadcast::channel(64);
    let out = organizer
        .organize(
            ProjectOrganizeRequest {
                call_id: "pm-art-1".into(),
                burst_id: BurstId::generate(),
                project_id: pid.clone(),
                intent: ClauseIntent::Steer,
                title: "Share Trier video and requested snapshot".into(),
                directive: "Send me the Human Trier recording and a snapshot, and save the video.".into(),
                priority: 5,
                target_work_id: None,
                source_message_ids: Vec::new(),
                history_tail: Vec::new(),
                project_context: String::new(),
                global_context: anvil_projects::GlobalProjectContext::default(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .expect("organize succeeded");

    assert!(
        out.published_to_outbound,
        "share_artifact(publish) must mark published_to_outbound=true"
    );

    let sent = outbound.0.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert!(!sent[0].batchable, "artifact galleries should deliver immediately");
    assert_eq!(sent[0].attached_widgets.len(), 1);
    match &sent[0].attached_widgets[0] {
        ChatWidget::ArtifactGallery(g) => {
            assert_eq!(g.project_id, "world-economy");
            assert_eq!(g.artifacts.len(), 2);
            assert_eq!(g.artifacts[0].artifact_id, "art-triervid01");
            assert_eq!(g.artifacts[0].artifact_kind, "video");
            assert_eq!(g.artifacts[0].duration_ms, Some(9000));
            assert_eq!(g.artifacts[0].retention, "ephemeral");
            assert_eq!(g.artifacts[1].artifact_id, "art-ingested01");
            assert_eq!(g.artifacts[1].artifact_kind, "image");
            assert_eq!(g.artifacts[1].retention, "retained");
        }
        other => panic!("expected ChatWidget::ArtifactGallery, got {other:?}"),
    }

    // Verify `pin` mutated retention to Pinned with expires_at = None!
    let pinned = registry
        .get_artifact(&pid, "art-triervid01")
        .await
        .unwrap()
        .expect("video artifact exists");
    assert_eq!(pinned.retention, ArtifactRetentionPolicy::Pinned);
    assert!(pinned.expires_at.is_none());

    // Verify `purge` invoked the storage sweeper!
    assert_eq!(port.purge_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn review_checkpoint_instructs_and_allows_auto_queue_and_dispatch_for_clear_bug_findings() {
    use anvil_categorizer::{OutboundItem, OutboundPublisher, ProjectFloorTrigger};
    use anvil_projects::{
        HarnessKind, LeaseAccess, LeaseState, NewWorkItem, StackLease, WorkItemStatus, WorkerId,
        WorkspaceBinding,
    };

    struct CaptureOutbound(std::sync::Mutex<Vec<OutboundItem>>);
    #[async_trait::async_trait]
    impl OutboundPublisher for CaptureOutbound {
        async fn publish(&self, item: OutboundItem) -> anvil_categorizer::Result<String> {
            self.0.lock().unwrap().push(item);
            Ok("out-rev-1".to_string())
        }
    }

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(anvil_projects::NoopGitLogReader),
    );
    let pid = ProjectId::new("anvil-agents");
    let mut proj = Project::new(pid.clone(), "Anvil Agents");
    proj.properties.git_repo = anvil_projects::PropertyState::Acquired(WorkspaceBinding {
        worker_id: WorkerId::local(),
        path: std::env::temp_dir().to_string_lossy().into_owned(),
        verified_git: true,
        default_branch: Some("master".to_string()),
        git_remote: None,
    });
    registry.register_project(proj).await.unwrap();

    // Active read-only review item (`wi-1`) with a settled read-only lease.
    let wi1 = registry
        .enqueue(
            &pid,
            NewWorkItem {
                title: "Review stale Studio data after project switches".into(),
                prompt: "Trace A->B project switch in Studio Builders drawer.".into(),
                priority: 5,
                agent_name: Some("claude".into()),
                required_harness: Some("claude".into()),
                required_model: Some("claude-opus-5-5".into()),
                origin: Some("internal:goal-review".into()),
                original_request: None,
                source_message_ids: Vec::new(),
                depends_on: Vec::new(),
                creation_reason: Some("Goal Director review".into()),
                delivery_kind: Some(anvil_projects::WorkDeliveryKind::QaOnly),
            },
        )
        .await
        .unwrap();
    registry
        .sync_work_status(
            &pid,
            &wi1.id,
            WorkItemStatus::Active,
            Some("running review".to_string()),
        )
        .await
        .unwrap();
    let mut ro_lease = StackLease::new(
        "lease-ro-review",
        pid.clone(),
        "claude-anvil-agents",
        WorkerId::local(),
        HarnessKind::Claude,
        1,
        vec![wi1.id.clone()],
    );
    ro_lease.access = LeaseAccess::ReadOnly;
    ro_lease.state = LeaseState::Active;
    registry.upsert_lease(ro_lease).await.unwrap();

    // PM receives the settled review checkpoint, closes wi-1, settles the read-only lease,
    // IMMEDIATELY enqueues wi-2 ("Fix stale Studio data on project switch") via `add_todo`
    // WITHOUT asking permission, and reports both the finding and the queued fix!
    let mock = MockModel::new()
        .with_tool_call(
            "tc-complete-rev",
            "sync_work_status",
            json!({
                "work_id": "wi-1",
                "status": "completed",
                "note": "Read-only review confirmed stale Project A logs/evidence overwrite Project B in App.tsx"
            }),
        )
        .with_tool_call(
            "tc-settle-ro",
            "broker_lease",
            json!({
                "state": "settled",
                "harness": "claude",
                "claimed_work_ids": ["wi-1"],
                "note": "Read-only review settled"
            }),
        )
        .with_tool_call(
            "tc-queue-fix",
            "add_todo",
            json!({
                "title": "Fix stale Studio Builders data after project switches",
                "prompt": "Clear piHarnessEvents/piEvidence/piLeaseData on activePiProjectId switch and add request-sequence guard in apps/excalidraw-bridge/src/App.tsx.",
                "priority": 1,
                "origin": "internal:review-followup"
            }),
        )
        .with_tool_call(
            "tc-pub-rev",
            "publish_update",
            json!({
                "kind": "result",
                "content": "Review wi-1 confirmed stale Studio project-switch data in App.tsx; queued immediate fix work item wi-2."
            }),
        )
        .with_text("Completed wi-1 and scheduled fix wi-2 immediately without asking.");

    let outbound = Arc::new(CaptureOutbound(std::sync::Mutex::new(Vec::new())));
    let organizer = HarnessProjectOrganizer::new(mock.clone())
        .with_outbound(Arc::clone(&outbound) as Arc<dyn OutboundPublisher>);

    let (ev_tx, _) = broadcast::channel(64);
    let _out = organizer
        .handle_trigger(
            ProjectFloorTrigger::ThreadCheckpoint {
                project_id: pid.clone(),
                reason: "agent_settled:claude".into(),
                delta_text: "Confirmed bug in apps/excalidraw-bridge/src/App.tsx: switching Project A -> Project B can display Project A logs/evidence/lease and late responses overwrite Project B.".into(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .expect("checkpoint ran");

    // 1. Verify the checkpoint prompt explicitly instructs auto-scheduling clear bugs without asking!
    let recorded = mock.recorded_requests();
    assert!(!recorded.is_empty());
    let prompt_text: String = recorded[0]
        .messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        prompt_text.contains("Actionable Review / Audit / Bug Findings (Auto-Schedule & Fix"),
        "checkpoint prompt must explicitly direct PM to auto-schedule & fix clear bugs found in reviews"
    );
    assert!(
        prompt_text.contains("NEVER ask the operator for permission to fix an obvious bug"),
        "checkpoint prompt must forbid asking permission for obvious bug fixes"
    );

    // 2. Verify wi-1 completed and wi-2 fix item was immediately queued on the stack!
    let stack = registry.project_stack(&pid).await.unwrap();
    assert!(
        stack
            .recent_terminal
            .iter()
            .any(|w| w.id.as_str() == "wi-1" && w.status == WorkItemStatus::Completed),
        "review item wi-1 must be completed"
    );
    let fix_item = stack
        .queued
        .iter()
        .find(|w| w.title.contains("Fix stale Studio Builders data"))
        .expect("concrete fix work item must be immediately queued on the stack");
    assert_eq!(fix_item.origin, "internal:review-followup");
}

#[tokio::test]
async fn pm_invokes_repo_backed_artifact_producer_and_routes_user_feedback() {
    use anvil_categorizer::{OutboundItem, OutboundPublisher};
    use anvil_project_manager::{
        ProjectArtifactFeedbackRequest, ProjectArtifactIngestRequest, ProjectArtifactPort,
        ProjectArtifactProducerPort, ProjectArtifactProducerReport, ProjectArtifactProducerRequest,
    };
    use anvil_projects::{
        AgentKind, AgentOrigin, AgentProfile, ArtifactPurgeSummary, ArtifactRetentionPolicy,
        ProjectArtifact,
    };

    struct CaptureOutbound(std::sync::Mutex<Vec<OutboundItem>>);
    #[async_trait::async_trait]
    impl OutboundPublisher for CaptureOutbound {
        async fn publish(&self, item: OutboundItem) -> anvil_categorizer::Result<String> {
            self.0.lock().unwrap().push(item);
            Ok("out-prod-1".to_string())
        }
    }

    struct StubProducerPort {
        dispatched: std::sync::Mutex<Vec<ProjectArtifactProducerRequest>>,
    }
    #[async_trait::async_trait]
    impl ProjectArtifactProducerPort for StubProducerPort {
        async fn dispatch_artifact_producer(
            &self,
            req: ProjectArtifactProducerRequest,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> std::result::Result<ProjectArtifactProducerReport, String> {
            self.dispatched.lock().unwrap().push(req.clone());
            Ok(ProjectArtifactProducerReport {
                packet_id: "prod-pkt-test01".to_string(),
                dispatched_async: true,
                status: "running".to_string(),
                summary: "Dispatched Videographer backed by hazy-media-suite".to_string(),
                artifact_ids: Vec::new(),
                backing_project_id: Some("hazy-media-suite".to_string()),
                debrief_delivered: false,
                model: Some("gpt-6.3-astra".to_string()),
                tool_calls_executed: 0,
            })
        }
    }

    struct StubFeedbackArtifactPort {
        feedbacks: std::sync::Mutex<Vec<ProjectArtifactFeedbackRequest>>,
    }
    #[async_trait::async_trait]
    impl ProjectArtifactPort for StubFeedbackArtifactPort {
        async fn ingest_file_artifact(
            &self,
            _req: ProjectArtifactIngestRequest,
        ) -> std::result::Result<ProjectArtifact, String> {
            Err("unused".into())
        }
        async fn set_artifact_retention(
            &self,
            _project_id: &ProjectId,
            _artifact_id: &str,
            _policy: ArtifactRetentionPolicy,
        ) -> std::result::Result<ProjectArtifact, String> {
            Err("unused".into())
        }
        async fn delete_artifact(
            &self,
            _project_id: &ProjectId,
            _artifact_id: &str,
        ) -> std::result::Result<bool, String> {
            Ok(false)
        }
        async fn purge_expired_artifacts(
            &self,
            _project_id: Option<&ProjectId>,
        ) -> std::result::Result<ArtifactPurgeSummary, String> {
            Ok(ArtifactPurgeSummary::default())
        }
        async fn submit_artifact_feedback(
            &self,
            req: ProjectArtifactFeedbackRequest,
        ) -> std::result::Result<String, String> {
            self.feedbacks.lock().unwrap().push(req);
            Ok("Delivered user feedback to hazy-media-suite".into())
        }
    }

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(anvil_projects::NoopGitLogReader),
    );
    let pid = ProjectId::new("world-economy");
    registry
        .register_project(Project::new(pid.clone(), "World Economy"))
        .await
        .unwrap();

    let videographer = AgentProfile::new_global(
        "videographer",
        "Videographer",
        "Produces polished app walkthroughs and promo videos backed by Hazy Media Suite.",
        "Choose the best-looking technique incorporating accumulated user feedback.",
    )
    .with_origin(AgentOrigin::Operator, None)
    .with_agent_kind(AgentKind::ArtifactProducer)
    .with_backing_project(Some("hazy-media-suite".into()), true)
    .with_model("gpt-6.3-astra");
    registry.upsert_agent_profile(videographer).await.unwrap();

    let producer_port = Arc::new(StubProducerPort {
        dispatched: std::sync::Mutex::new(Vec::new()),
    });
    let artifact_port = Arc::new(StubFeedbackArtifactPort {
        feedbacks: std::sync::Mutex::new(Vec::new()),
    });

    let mock = MockModel::new()
        .with_tool_call(
            "tc-prod-1",
            "invoke_agent",
            json!({
                "profile_id": "videographer",
                "task": "Record a smooth 45-second walkthrough of World Economy showing the 3D globe and TSMC supply chain.",
                "requested_by_user": true
            }),
        )
        .with_tool_call(
            "tc-fb-1",
            "share_artifact",
            json!({
                "action": "feedback",
                "artifact_id": "art-e47e92ec6c",
                "rating": "worked_well",
                "notes": "Loved the pacing and Taiwan zoom; make sure the ending resets to the full globe."
            }),
        )
        .with_text("Dispatched Videographer and routed your feedback to Hazy Media Suite.");

    let outbound = Arc::new(CaptureOutbound(std::sync::Mutex::new(Vec::new())));
    let organizer = HarnessProjectOrganizer::new(mock.clone())
        .with_outbound(Arc::clone(&outbound) as Arc<dyn OutboundPublisher>)
        .with_artifacts(Arc::clone(&artifact_port) as Arc<dyn ProjectArtifactPort>)
        .with_artifact_producer(Arc::clone(&producer_port) as Arc<dyn ProjectArtifactProducerPort>);

    let (ev_tx, _) = broadcast::channel(64);
    let _out = organizer
        .organize(
            ProjectOrganizeRequest {
                call_id: "call-prod-1".into(),
                burst_id: BurstId::generate(),
                project_id: pid.clone(),
                intent: ClauseIntent::NewWork,
                title: "Record World Economy walkthrough video".into(),
                directive: "Record a walkthrough video and remember what worked well on art-e47e92ec6c".into(),
                priority: 0,
                target_work_id: None,
                source_message_ids: Vec::new(),
                history_tail: Vec::new(),
                project_context: String::new(),
                global_context: anvil_projects::GlobalProjectContext::default(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .expect("organize succeeded");

    let dispatched = producer_port.dispatched.lock().unwrap();
    assert_eq!(dispatched.len(), 1);
    assert_eq!(dispatched[0].profile_id, "videographer");
    assert_eq!(dispatched[0].project_id, pid);
    assert!(dispatched[0].requested_by_user);

    let fbs = artifact_port.feedbacks.lock().unwrap();
    assert_eq!(fbs.len(), 1);
    assert_eq!(fbs[0].artifact_id, "art-e47e92ec6c");
    assert_eq!(fbs[0].rating, "worked_well");

    // Verify the PM prompt surfaced the ARTIFACT_PRODUCER badge with its backing project!
    let recorded = mock.recorded_requests();
    let prompt_text: String = recorded[0]
        .messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(prompt_text.contains("ARTIFACT_PRODUCER · backed by `hazy-media-suite`"));
}

#[tokio::test]
async fn builtin_agent_hall_seeding_injects_pm_context_protects_builtins_and_wakes_producers() {
    use std::sync::Mutex;
    use anvil_project_manager::{
        ProjectArtifactProducerPort, ProjectArtifactProducerReport, ProjectArtifactProducerRequest,
    };

    struct StubProducerPort {
        dispatched: Arc<Mutex<Vec<ProjectArtifactProducerRequest>>>,
    }
    #[async_trait::async_trait]
    impl ProjectArtifactProducerPort for StubProducerPort {
        async fn dispatch_artifact_producer(
            &self,
            req: ProjectArtifactProducerRequest,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> std::result::Result<ProjectArtifactProducerReport, String> {
            self.dispatched.lock().unwrap().push(req.clone());
            Ok(ProjectArtifactProducerReport {
                packet_id: "prod-wake-1".into(),
                dispatched_async: true,
                status: "running".into(),
                summary: format!("Woke {}", req.profile_id),
                tool_calls_executed: 0,
                backing_project_id: Some("hazy-media-suite".into()),
                artifact_ids: Vec::new(),
                model: Some("stub-model".into()),
                debrief_delivered: false,
            })
        }
    }

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("world-economy");
    registry
        .register_project(Project::new(pid.clone(), "World Economy").with_summary("3D globe app"))
        .await
        .unwrap();

    // 1. Idempotent seeding installs both built-in Hall profiles (`human-trier` and `videographer`).
    let first_seeded = registry.ensure_builtin_agent_profiles().await.unwrap();
    assert_eq!(first_seeded.len(), 2);
    let second_seeded = registry.ensure_builtin_agent_profiles().await.unwrap();
    assert!(second_seeded.is_empty(), "seeding must be idempotent");

    // 2. PM prompt dynamically includes each profile's `PM Context:` AND blocks PM overwrites on `Builtin` profiles!
    let mock = MockModel::new()
        .with_tool_call(
            "tc-block-builtin",
            "manage_agent_profile",
            json!({
                "action": "delete",
                "profile_id": "human-trier"
            }),
        )
        .with_text("Built-in profile is protected.");
    let producer_port = Arc::new(StubProducerPort {
        dispatched: Arc::new(Mutex::new(Vec::new())),
    });
    let organizer = HarnessProjectOrganizer::new(mock.clone())
        .with_artifact_producer(producer_port.clone());
    let (ev_tx, _) = broadcast::channel(32);
    let _ = organizer
        .organize(
            ProjectOrganizeRequest {
                call_id: "call-builtin-1".into(),
                burst_id: BurstId::generate(),
                project_id: pid.clone(),
                intent: ClauseIntent::NewWork,
                title: "Check Agent Hall".into(),
                directive: "Inspect available Agent Hall profiles".into(),
                priority: 0,
                target_work_id: None,
                source_message_ids: Vec::new(),
                history_tail: Vec::new(),
                project_context: String::new(),
                global_context: anvil_projects::GlobalProjectContext::default(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .expect("organize succeeded");

    let recorded = mock.recorded_requests();
    let first_prompt: String = recorded[0]
        .messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(first_prompt.contains("`human-trier` (Human Trier) [BUILTIN"));
    assert!(first_prompt.contains("`videographer` (Videographer) [BUILTIN"));
    assert!(first_prompt.contains("PM Context:"));

    let tool_err_present = recorded[1]
        .messages
        .iter()
        .any(|m| m.content.contains("protected (`origin=builtin`)"));
    assert!(tool_err_present, "PM must not be allowed to delete Builtin Hall profiles");
    assert!(
        registry
            .get_agent_profile(&pid, "human-trier")
            .await
            .unwrap()
            .is_some(),
        "human-trier must still exist after rejected PM delete"
    );

    // 3. Scheduled `wake_shared_agent` cleanly routes `ArtifactProducer` profiles too!
    let pkt = organizer
        .wake_shared_agent(
            anvil_categorizer::AgentWakeRequest {
                wake_id: "wake-vid-1".into(),
                source_kind: "scheduler".into(),
                source_id: "sched-vid".into(),
                source_label: "Nightly Demo".into(),
                project_id: pid.clone(),
                profile_id: "videographer".into(),
                trigger_reason: "scheduled_interval:86400s".into(),
                context_prompt: "Capture a fresh 20s walkthrough".into(),
                completed_work_ids: Vec::new(),
                required_harness: None,
                required_model: None,
                skills: Vec::new(),
                target_url: Some("http://127.0.0.1:8080/".into()),
                launch_hint: Some("./scripts/serve-dist.py".into()),
                target_node: None,
            },
            &registry,
            &ev_tx,
        )
        .await
        .expect("wake_shared_agent succeeds");
    assert!(pkt.is_none());
    let dispatched = producer_port.dispatched.lock().unwrap();
    assert_eq!(dispatched.len(), 1);
    assert_eq!(dispatched[0].profile_id, "videographer");
    assert_eq!(dispatched[0].target_url.as_deref(), Some("http://127.0.0.1:8080/"));
    assert_eq!(dispatched[0].launch_hint.as_deref(), Some("./scripts/serve-dist.py"));
}

#[tokio::test]
async fn fast_dispatch_skips_readonly_leases_and_respects_claimed_settling_depends_on() {
    use anvil_projects::{LeaseAccess, StackLease, TrackedThread, WorkItemStatus};
    use anvil_workers::{
        CanonicalThreadEvent, DispatchMode, ExternalSessionSummary, HarnessCapabilities,
        RawHarnessEmit, ThreadSnapshot, WorkerHarnessAdapter, WorkerRegistry, WorkspaceCheckResult,
        WorkspaceEvidence,
    };
    use async_trait::async_trait;

    struct StubAdapter {
        worker_id: WorkerId,
        harness: HarnessKind,
        ev_tx: broadcast::Sender<CanonicalThreadEvent>,
        raw_tx: broadcast::Sender<RawHarnessEmit>,
        dispatches: Arc<std::sync::Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl WorkerHarnessAdapter for StubAdapter {
        fn worker_id(&self) -> &WorkerId {
            &self.worker_id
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
                default_model: "mock".into(),
                persist_external_sessions: None,
            }
        }
        async fn verify_workspace(&self, path: &str) -> anvil_workers::Result<WorkspaceCheckResult> {
            Ok(WorkspaceCheckResult {
                exists: !path.is_empty(),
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
                head_commit: Some("abc1234".into()),
                status_short: String::new(),
                diff_stat: String::new(),
                recent_commits: Vec::new(),
                changed_files: Vec::new(),
                worktrees: Vec::new(),
            })
        }
        async fn init_git_workspace(&self, path: &str) -> anvil_workers::Result<WorkspaceBinding> {
            Ok(WorkspaceBinding::local(path))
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
            Ok(String::new())
        }
        async fn discover_external_sessions(
            &self,
            _: &ProjectId,
            _: &WorkspaceBinding,
            _: usize,
        ) -> anvil_workers::Result<Vec<ExternalSessionSummary>> {
            Ok(Vec::new())
        }
        async fn ensure_managed_thread(
            &self,
            project_id: &ProjectId,
            _: &WorkspaceBinding,
            model: &str,
        ) -> anvil_workers::Result<TrackedThread> {
            Ok(TrackedThread::new_managed(
                format!("{}-{}", self.harness.as_str(), project_id),
                project_id.clone(),
                self.worker_id.clone(),
                self.harness,
                "sess-1",
                model,
            ))
        }
        async fn dispatch(
            &self,
            _: &ProjectId,
            _: DispatchMode,
            message: &str,
        ) -> anvil_workers::Result<String> {
            self.dispatches.lock().unwrap().push(message.to_string());
            Ok("accepted".into())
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
        fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent> {
            self.ev_tx.subscribe()
        }
        fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit> {
            self.raw_tx.subscribe()
        }
        async fn shutdown_project(&self, _: &ProjectId) -> anvil_workers::Result<()> {
            Ok(())
        }
    }

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("fast-dispatch-guards");
    registry
        .register_project(Project::new(pid.clone(), "Fast Dispatch Guards"))
        .await
        .unwrap();
    let tmp_ws = std::env::temp_dir().join(format!("anvil-fd-guard-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_ws).unwrap();
    registry
        .bind_workspace(&pid, WorkspaceBinding::local(tmp_ws.to_string_lossy()))
        .await
        .unwrap();

    let workers = WorkerRegistry::new(tmp_ws.clone());
    let dispatches = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (ev_tx, _) = broadcast::channel(16);
    let (raw_tx, _) = broadcast::channel(16);
    workers
        .register(Arc::new(StubAdapter {
            worker_id: WorkerId::local(),
            harness: HarnessKind::Codex,
            ev_tx,
            raw_tx,
            dispatches: Arc::clone(&dispatches),
        }))
        .await;
    let (cat_tx, _) = broadcast::channel(16);

    // Case 1: ReadOnly settling lease must NOT auto-complete or fast-dispatch.
    let w_audit = registry
        .enqueue(&pid, NewWorkItem::new("Audit", "Read-only audit"))
        .await
        .unwrap();
    let w_next = registry
        .enqueue(&pid, NewWorkItem::new("Follow-up", "Independent queued task"))
        .await
        .unwrap();
    registry
        .sync_work_status(&pid, &w_audit.id, WorkItemStatus::Active, None)
        .await
        .unwrap();
    let mut ro_lease = StackLease::new(
        "lease-ro",
        pid.clone(),
        "thread-ro",
        WorkerId::local(),
        HarnessKind::Codex,
        1,
        vec![w_audit.id.clone()],
    );
    ro_lease.access = LeaseAccess::ReadOnly;
    registry.upsert_lease(ro_lease.clone()).await.unwrap();

    let ro_outcome = anvil_project_manager::try_fast_dispatch_next_queued_item(
        &registry,
        &workers,
        &cat_tx,
        &pid,
        HarnessKind::Codex,
        "thread-ro",
        "Audit found 3 concrete issues.",
        std::time::Instant::now(),
        false,
        false,
    )
    .await;
    assert!(
        ro_outcome.is_none(),
        "ReadOnly lease settlement must fall back to PM instead of fast-dispatching"
    );
    assert_eq!(
        registry.get_work_item(&pid, &w_audit.id).await.unwrap().unwrap().status,
        WorkItemStatus::Active
    );
    assert!(dispatches.lock().unwrap().is_empty());

    // Release ReadOnly lease and complete w_audit so we can test Case 2 cleanly.
    let mut closed_ro = ro_lease;
    closed_ro.state = anvil_projects::LeaseState::Released;
    registry.upsert_lease(closed_ro).await.unwrap();
    registry
        .sync_work_status(&pid, &w_audit.id, WorkItemStatus::Completed, None)
        .await
        .unwrap();
    registry
        .cancel(&pid, Some(&w_next.id), "cleanup")
        .await
        .unwrap();

    // Case 2: Queued item depending on an UNCLAIMED active item on the same harness must NOT be dispatched.
    let w_claimed = registry
        .enqueue(&pid, NewWorkItem::new("Claimed", "Claimed by lease"))
        .await
        .unwrap();
    let w_unclaimed = registry
        .enqueue(&pid, NewWorkItem::new("Unclaimed", "Active but not in settling lease"))
        .await
        .unwrap();
    let w_dep = registry
        .enqueue(
            &pid,
            NewWorkItem::new("Blocked Downstream", "Depends on unclaimed item")
                .with_depends_on([w_unclaimed.id.clone()]),
        )
        .await
        .unwrap();
    registry
        .sync_work_status(&pid, &w_claimed.id, WorkItemStatus::Active, None)
        .await
        .unwrap();
    registry
        .sync_work_status(&pid, &w_unclaimed.id, WorkItemStatus::Active, None)
        .await
        .unwrap();
    let rw_lease = StackLease::new(
        "lease-rw-partial",
        pid.clone(),
        "thread-rw",
        WorkerId::local(),
        HarnessKind::Codex,
        2,
        vec![w_claimed.id.clone()],
    );
    registry.upsert_lease(rw_lease).await.unwrap();

    let dep_outcome = anvil_project_manager::try_fast_dispatch_next_queued_item(
        &registry,
        &workers,
        &cat_tx,
        &pid,
        HarnessKind::Codex,
        "thread-rw",
        "Finished claimed item cleanly.",
        std::time::Instant::now(),
        false,
        false,
    )
    .await;
    assert!(
        dep_outcome.is_none(),
        "queued item depending on unclaimed active item must NOT be fast-dispatched"
    );
    assert_eq!(
        registry.get_work_item(&pid, &w_dep.id).await.unwrap().unwrap().status,
        WorkItemStatus::Queued
    );
    assert!(dispatches.lock().unwrap().is_empty());

    let _ = std::fs::remove_dir_all(&tmp_ws);
}

#[tokio::test]
async fn wake_shared_agent_preserves_quiet_noop_and_assigns_distinct_delivery_ids_to_identical_reports()
{
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("pulse-flags");
    registry
        .register_project(Project::new("pulse-flags", "Pulse Flags"))
        .await
        .unwrap();
    let profile = AgentProfile::new(
        "*",
        "code-auditor",
        "Code Auditor",
        "Read-only specialist reviewer",
        "Inspect code and submit_report.",
    );
    registry.upsert_agent_profile(profile).await.unwrap();

    let mock = MockModel::new();
    // Run 1: quiet noop -> must return None
    mock.push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "tc-noop",
            "submit_report",
            json!({
                "outcome": "noop",
                "summary": "Nothing actionable.",
                "findings": []
            }),
        )],
    ))
    .push_response(ModelResponse::text("Staying quiet."))
    // Run 2: actionable report #1
    .push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "tc-rep-1",
            "submit_report",
            json!({
                "outcome": "completed",
                "summary": "Found missing retry guard in handoff path.",
                "findings": ["Missing durable outbox before channel send"]
            }),
        )],
    ))
    .push_response(ModelResponse::text("Report #1 submitted."))
    // Run 3: byte-for-byte identical actionable report #2 (distinct run)
    .push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "tc-rep-2",
            "submit_report",
            json!({
                "outcome": "completed",
                "summary": "Found missing retry guard in handoff path.",
                "findings": ["Missing durable outbox before channel send"]
            }),
        )],
    ))
    .push_response(ModelResponse::text("Report #2 submitted."));

    let organizer = HarnessProjectOrganizer::new(mock);
    let (ev_tx, _ev_rx) = broadcast::channel(64);
    let make_wake = |wake_id: &str| anvil_categorizer::AgentWakeRequest {
        wake_id: wake_id.into(),
        source_kind: "scheduler".into(),
        source_id: "sched-audit".into(),
        source_label: "Audit Watch".into(),
        project_id: pid.clone(),
        profile_id: "code-auditor".into(),
        trigger_reason: "scheduled_interval:300s".into(),
        context_prompt: "Audit specialist delivery durability.".into(),
        completed_work_ids: vec![],
        required_harness: None,
        required_model: None,
        skills: vec![],
        target_url: None,
        launch_hint: None,
        target_node: None,
    };

    let noop_pkt = organizer
        .wake_shared_agent(make_wake("wake-noop"), &registry, &ev_tx)
        .await
        .expect("noop wake succeeds");
    assert!(noop_pkt.is_none(), "quiet noop must still return None");

    let pkt1 = organizer
        .wake_shared_agent(make_wake("wake-rep-1"), &registry, &ev_tx)
        .await
        .expect("first report wake succeeds")
        .expect("first non-noop report produces a packet");
    let pkt2 = organizer
        .wake_shared_agent(make_wake("wake-rep-2"), &registry, &ev_tx)
        .await
        .expect("second report wake succeeds")
        .expect("second identical non-noop report produces a packet");

    assert_eq!(
        pkt1.summary, pkt2.summary,
        "both runs produced identical report summaries"
    );
    assert_ne!(
        pkt1.signal_id, pkt2.signal_id,
        "distinct runs with identical reports must get distinct stable delivery IDs"
    );
    assert!(pkt1.signal_id.starts_with("sig-agent-"));
    assert!(pkt2.signal_id.starts_with("sig-agent-"));
    assert!(
        pkt1.signal_id.len() >= 32,
        "delivery_id should carry full UUID entropy, got {}",
        pkt1.signal_id
    );
}

#[tokio::test]
async fn read_thread_entries_enforces_output_budget_and_duplicate_read_loop_guard() {
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("budget-proj");
    registry
        .register_project(Project::new("budget-proj", "Budget Proj").with_summary("Test"))
        .await
        .unwrap();

    let big_payload = "A".repeat(3_000);
    for idx in 1..=20 {
        registry
            .append_harness_event(NewHarnessEvent {
                project_id: pid.clone(),
                thread_id: "agy-thr-1".into(),
                worker_id: WorkerId::local(),
                harness_kind: HarnessKind::Agy,
                lease_id: Some("lease-1".into()),
                stack_revision: 1,
                event_type: "step.tool.done".into(),
                summary: format!("step {idx} done"),
                raw_json: json!({"step": idx, "stdout": big_payload}).to_string(),
            })
            .await
            .unwrap();
    }

    let mock = MockModel::new();
    mock.push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "tc-r1",
            "read_thread_entries",
            json!({"from_seq": 0, "limit": 20}),
        )],
    ))
    .push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "tc-r2",
            "read_thread_entries",
            json!({"from_seq": 0, "limit": 20}),
        )],
    ))
    .push_response(ModelResponse::text("Done inspecting."));

    let organizer = HarnessProjectOrganizer::new(mock.clone());
    let (ev_tx, mut ev_rx) = broadcast::channel(64);
    let out = organizer
        .handle_trigger(
            ProjectFloorTrigger::ThreadCheckpoint {
                project_id: pid.clone(),
                reason: "budget_test".into(),
                delta_text: String::new(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .unwrap()
        .expect("checkpoint ran");
    assert_eq!(out.tool_calls_executed, 2);

    // Verify 1st read_thread_entries output was capped within budget and emitted a continuation cursor,
    // and 2nd identical read_thread_entries was short-circuited with STOP LOOPING.
    let mut saw_dup_guard = false;
    while let Ok(ev) = ev_rx.try_recv() {
        if let CategorizerEvent::ProjectToolCallCompleted {
            tool_call_id,
            result_summary,
            ..
        } = ev
            && tool_call_id == "tc-r2"
            && result_summary.contains("STOP LOOPING")
        {
            saw_dup_guard = true;
        }
    }
    assert!(
        saw_dup_guard,
        "identical second read_thread_entries call must short-circuit with STOP LOOPING"
    );

    // Inspect the actual ToolOutput delivered to the model on Turn 2 via recorded requests.
    let recorded = mock.recorded_requests();
    assert!(recorded.len() >= 2);
    let first_tool_output = recorded[1]
        .messages
        .iter()
        .find(|m| m.tool_call_id.as_deref() == Some("tc-r1"))
        .map(|m| m.content.as_str())
        .expect("turn 2 must see tc-r1 tool output");
    assert!(
        first_tool_output.len() <= 20_000,
        "read_thread_entries output must respect aggregate ~18KB budget, got {} bytes",
        first_tool_output.len()
    );
    assert!(
        first_tool_output.contains("output budget reached"),
        "truncated read_thread_entries output must include continuation cursor"
    );
}

struct StubPolicyAdapter {
    harness: HarnessKind,
    reject_dispatch: bool,
    changed_files: Vec<String>,
    dispatches: Arc<std::sync::Mutex<Vec<(String, String)>>>,
    ev_tx: broadcast::Sender<anvil_workers::CanonicalThreadEvent>,
    raw_tx: broadcast::Sender<anvil_workers::RawHarnessEmit>,
    last_scope: std::sync::Mutex<Option<anvil_workers::BuilderLaunchScope>>,
}

impl StubPolicyAdapter {
    fn new(harness: HarnessKind) -> Self {
        let (ev_tx, _) = broadcast::channel(16);
        let (raw_tx, _) = broadcast::channel(16);
        Self {
            harness,
            reject_dispatch: false,
            changed_files: Vec::new(),
            dispatches: Arc::new(std::sync::Mutex::new(Vec::new())),
            ev_tx,
            raw_tx,
            last_scope: std::sync::Mutex::new(None),
        }
    }
}

#[async_trait::async_trait]
impl anvil_workers::WorkerHarnessAdapter for StubPolicyAdapter {
    fn worker_id(&self) -> &WorkerId {
        static LOCAL: std::sync::OnceLock<WorkerId> = std::sync::OnceLock::new();
        LOCAL.get_or_init(WorkerId::local)
    }
    fn harness_kind(&self) -> HarnessKind {
        self.harness
    }
    fn capabilities(&self) -> anvil_workers::HarnessCapabilities {
        anvil_workers::HarnessCapabilities {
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
    async fn verify_workspace(&self, path: &str) -> anvil_workers::Result<anvil_workers::WorkspaceCheckResult> {
        Ok(anvil_workers::WorkspaceCheckResult {
            exists: !path.is_empty(),
            is_git_repo: true,
            default_branch: Some("master".into()),
            git_remote: None,
        })
    }
    async fn inspect_workspace_diff(&self, path: &str) -> anvil_workers::Result<anvil_workers::WorkspaceEvidence> {
        Ok(anvil_workers::WorkspaceEvidence {
            workspace_path: path.to_string(),
            exists: true,
            is_git_repo: true,
            branch: Some("master".into()),
            head_commit: Some("abc1234".into()),
            status_short: String::new(),
            diff_stat: String::new(),
            changed_files: self.changed_files.clone(),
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
        scope: anvil_workers::BuilderLaunchScope,
    ) -> anvil_workers::Result<()> {
        *self.last_scope.lock().unwrap() = Some(scope);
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
    async fn discover_external_sessions(
        &self,
        _: &ProjectId,
        _: &WorkspaceBinding,
        _: usize,
    ) -> anvil_workers::Result<Vec<anvil_workers::ExternalSessionSummary>> {
        Ok(Vec::new())
    }
    async fn ensure_managed_thread(
        &self,
        project_id: &ProjectId,
        binding: &WorkspaceBinding,
        model: &str,
    ) -> anvil_workers::Result<anvil_projects::TrackedThread> {
        let scope = self.last_scope.lock().unwrap().clone().unwrap_or_default();
        Ok(anvil_projects::TrackedThread {
            thread_id: format!("{}-{project_id}", self.harness.as_str()),
            project_id: project_id.clone(),
            worker_id: WorkerId::local(),
            harness_kind: self.harness,
            session_ref: binding.path.clone(),
            model: model.to_string(),
            requested_model: Some(model.to_string()),
            effective_permissions: Some(anvil_projects::EffectiveLaunchPermissions {
                requested_access: scope.access,
                effective_access: scope.access,
                sandbox_mode: if scope.access.is_read_only() {
                    "read-only"
                } else {
                    "read-write"
                }
                .into(),
                permission_mode: "stub".into(),
                enforced_allowed_tools: scope.allowed_tools,
                enforced_disallowed_tools: scope.disallowed_tools,
                enforced_context_policy: scope.context_policy,
                enforced_owned_paths: scope.owned_paths,
                enforced_by_worker_id: "local".into(),
                acknowledged_at: chrono::Utc::now(),
            }),
            ownership: anvil_projects::ThreadOwnership::Managed,
            status: anvil_projects::ThreadStatus::Idle,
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
        project_id: &ProjectId,
        _: anvil_workers::DispatchMode,
        prompt: &str,
    ) -> anvil_workers::Result<String> {
        self.dispatches
            .lock()
            .unwrap()
            .push((project_id.to_string(), prompt.to_string()));
        if self.reject_dispatch {
            return Err(anvil_workers::WorkerError::Process(
                "rejected test dispatch".into(),
            ));
        }
        Ok("dispatched".into())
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
    ) -> anvil_workers::Result<Option<anvil_workers::ThreadSnapshot>> {
        Ok(None)
    }
    async fn take_delta_since_last_check(
        &self,
        _: &ProjectId,
    ) -> anvil_workers::Result<Option<(String, anvil_workers::ThreadSnapshot)>> {
        Ok(None)
    }
    fn subscribe(&self) -> broadcast::Receiver<anvil_workers::CanonicalThreadEvent> {
        self.ev_tx.subscribe()
    }
    fn subscribe_raw(&self) -> broadcast::Receiver<anvil_workers::RawHarnessEmit> {
        self.raw_tx.subscribe()
    }
    async fn shutdown_project(&self, _: &ProjectId) -> anvil_workers::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn temporary_override_unlocked_rw_dispatch_preserves_baseline_and_pm_tool_validates_policy() {
    let tmp = std::env::temp_dir().join(format!("anvil-ov-baseline-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("baseline-guard");
    let mut proj = Project::new("baseline-guard", "Baseline Guard")
        .with_workspace(
            WorkspaceBinding::local(tmp.to_string_lossy().to_string()).with_git_verified(true),
        )
        .with_preferred_harness(HarnessKind::Agy, "gemini-4-neon-xhigh");
    proj.properties.strict_model_lock = false;
    proj.properties.coding_min_tier = Some("frontier_xhigh".into());
    registry.register_project(proj).await.unwrap();
    registry
        .enqueue(&pid, NewWorkItem::new("Feature A", "Implement feature A"))
        .await
        .unwrap();

    let workers = WorkerRegistry::new(tmp.clone());
    let fake_agy = Arc::new(StubPolicyAdapter::new(HarnessKind::Agy));
    let fake_codex = Arc::new(StubPolicyAdapter::new(HarnessKind::Codex));
    let fake_pi = Arc::new(StubPolicyAdapter::new(HarnessKind::Pi));
    workers.register(fake_agy.clone()).await;
    workers.register(fake_codex.clone()).await;
    workers.register(fake_pi.clone()).await;

    let mock = MockModel::new()
        .with_tool_call(
            "tc-subfloor-ov",
            "set_builder_harness",
            json!({
                "harness": "pi",
                "model": "google-ai-ultra/gemini-3.5-flash-lite",
                "temporary_ttl_mins": 60
            }),
        )
        .with_tool_call(
            "tc-conflict",
            "set_builder_harness",
            json!({
                "harness": "codex",
                "model": "gpt-6.3-astra:xhigh",
                "temporary_ttl_mins": 60,
                "clear_temporary_override": true
            }),
        )
        .with_tool_call(
            "tc-typo-pool",
            "set_builder_harness",
            json!({
                "harness": "codex",
                "model": "gpt-6.3-astra:xhigh",
                "temporary_ttl_mins": 60,
                "revert_on_pool_reset": "google-ai-ultr"
            }),
        )
        .with_tool_call(
            "tc-valid-ov",
            "set_builder_harness",
            json!({
                "harness": "codex",
                "model": "gpt-6.3-astra:xhigh",
                "temporary_ttl_mins": 60,
                "revert_on_pool_reset": "codex"
            }),
        )
        .with_tool_call(
            "tc-rw-dispatch",
            "feed_builder",
            json!({
                "mode": "prompt",
                "work_ids": ["wi-1"],
                "prompt": "Implement feature A using active temporary override"
            }),
        )
        .with_text("Dispatched under temporary override.");

    let organizer = HarnessProjectOrganizer::new(mock).with_workers(workers.clone());
    let (ev_tx, mut ev_rx) = broadcast::channel(64);
    organizer
        .organize(
            ProjectOrganizeRequest {
                call_id: "call-ov-1".into(),
                burst_id: BurstId::generate(),
                project_id: pid.clone(),
                intent: ClauseIntent::Steer,
                title: "Test temporary override".into(),
                directive: "Install temporary override and dispatch.".into(),
                priority: 5,
                target_work_id: None,
                source_message_ids: vec![],
                history_tail: vec![],
                project_context: String::new(),
                global_context: anvil_projects::GlobalProjectContext::default(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .expect("organize override test");

    let mut saw_subfloor_err = false;
    let mut saw_conflict_err = false;
    let mut saw_pool_err = false;
    let mut saw_valid_ov = false;
    let mut saw_rw_dispatch = false;
    while let Ok(ev) = ev_rx.try_recv() {
        if let CategorizerEvent::ProjectToolCallCompleted {
            tool_call_id,
            success,
            result_summary,
            ..
        } = ev
        {
            if tool_call_id == "tc-subfloor-ov" {
                assert!(!success, "sub-floor temp override must be rejected");
                assert!(result_summary.contains("CODING TIER FLOOR VIOLATION"));
                saw_subfloor_err = true;
            } else if tool_call_id == "tc-conflict" {
                assert!(!success, "conflicting ttl + clear must be rejected");
                assert!(result_summary.contains("conflicting builder policy request"));
                saw_conflict_err = true;
            } else if tool_call_id == "tc-typo-pool" {
                assert!(!success, "typo revert_on_pool_reset must be rejected");
                assert!(result_summary.contains("unknown revert_on_pool_reset"));
                saw_pool_err = true;
            } else if tool_call_id == "tc-valid-ov" {
                assert!(success, "tc-valid-ov failed: {result_summary}");
                saw_valid_ov = true;
            } else if tool_call_id == "tc-rw-dispatch" {
                assert!(success, "tc-rw-dispatch failed: {result_summary}");
                saw_rw_dispatch = true;
            }
        }
    }
    assert!(saw_subfloor_err && saw_conflict_err && saw_pool_err && saw_valid_ov && saw_rw_dispatch);

    // Codex received the RW dispatch, yet permanent baseline MUST STILL be Agy / gemini-4-neon-xhigh!
    assert_eq!(fake_codex.dispatches.lock().unwrap().len(), 1);
    assert_eq!(fake_agy.dispatches.lock().unwrap().len(), 0);
    let after_dispatch = registry.get_project(&pid).await.unwrap().unwrap();
    assert_eq!(
        after_dispatch.properties.preferred_harness,
        HarnessKind::Agy,
        "unlocked RW dispatch via TemporaryModelOverride MUST NOT clobber preferred_harness"
    );
    assert_eq!(
        after_dispatch.properties.preferred_model, "gemini-4-neon-xhigh",
        "unlocked RW dispatch via TemporaryModelOverride MUST NOT clobber preferred_model"
    );
    let active_ov = after_dispatch
        .properties
        .temporary_model_override
        .as_ref()
        .expect("override still installed");
    assert_eq!(active_ov.harness, HarnessKind::Codex);
    assert_eq!(
        active_ov.revert_on_pool_reset.as_deref(),
        Some("openai-codex"),
        "valid pool alias `codex` must canonicalize to `openai-codex`"
    );

    let mock2 = MockModel::new()
        .with_tool_call(
            "tc-clear-with-harness",
            "set_builder_harness",
            json!({
                "harness": "agy",
                "clear_temporary_override": true
            }),
        )
        .with_tool_call(
            "tc-raise-floor-subfloor",
            "set_builder_harness",
            json!({
                "coding_min_tier": "frontier_xhigh",
                "harness": "pi",
                "model": "google-ai-ultra/gemini-4-hydrogen",
                "temporary_ttl_mins": 30
            }),
        )
        .with_tool_call(
            "tc-clear-floor-allow",
            "set_builder_harness",
            json!({
                "coding_min_tier": "none",
                "harness": "pi",
                "model": "google-ai-ultra/gemini-4-hydrogen",
                "temporary_ttl_mins": 30
            }),
        )
        .with_text("Cleared and re-tested floor evaluation.");
    let organizer2 = HarnessProjectOrganizer::new(mock2).with_workers(workers);
    organizer2
        .organize(
            ProjectOrganizeRequest {
                call_id: "call-ov-2".into(),
                burst_id: BurstId::generate(),
                project_id: pid.clone(),
                intent: ClauseIntent::Steer,
                title: "Clear and floor check".into(),
                directive: "Clear override and verify floor update.".into(),
                priority: 5,
                target_work_id: None,
                source_message_ids: vec![],
                history_tail: vec![],
                project_context: String::new(),
                global_context: anvil_projects::GlobalProjectContext::default(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .expect("organize clear test");

    let mut saw_clear_ok = false;
    let mut saw_raise_rejected = false;
    let mut saw_lowered_allowed = false;
    while let Ok(ev) = ev_rx.try_recv() {
        if let CategorizerEvent::ProjectToolCallCompleted {
            tool_call_id,
            success,
            result_summary,
            ..
        } = ev
        {
            if tool_call_id == "tc-clear-with-harness" {
                assert!(success, "clear_temporary_override must succeed: {result_summary}");
                assert!(
                    result_summary.contains("gemini-4-neon-xhigh"),
                    "clear must preserve baseline preferred_model, got: {result_summary}"
                );
                saw_clear_ok = true;
            } else if tool_call_id == "tc-raise-floor-subfloor" {
                assert!(!success, "sub-floor override against resulting frontier_xhigh must fail");
                saw_raise_rejected = true;
            } else if tool_call_id == "tc-clear-floor-allow" {
                assert!(
                    success,
                    "override must succeed when coding_min_tier is cleared to none in same update: {result_summary}"
                );
                saw_lowered_allowed = true;
            }
        }
    }
    assert!(saw_clear_ok && saw_raise_rejected && saw_lowered_allowed);

    let final_proj = registry.get_project(&pid).await.unwrap().unwrap();
    assert_eq!(final_proj.properties.preferred_harness, HarnessKind::Agy);
    assert_eq!(final_proj.properties.preferred_model, "gemini-4-neon-xhigh");
    assert!(final_proj.properties.coding_min_tier.is_none());
    assert_eq!(
        final_proj
            .properties
            .temporary_model_override
            .as_ref()
            .map(|o| (o.harness, o.model.as_str())),
        Some((HarnessKind::Pi, "google-ai-ultra/gemini-4-hydrogen"))
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn try_fast_dispatch_honors_active_override_under_strict_lock_and_reverts_after_expiry() {
    use anvil_projects::{LeaseAccess, StackLease, TemporaryModelOverride};

    let tmp = std::env::temp_dir().join(format!("anvil-fast-ov-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let workers = WorkerRegistry::new(tmp.clone());
    let agy = Arc::new(StubPolicyAdapter::new(HarnessKind::Agy));
    let mut adapter = StubPolicyAdapter::new(HarnessKind::Codex);
    adapter.changed_files.push("src/lib.rs".into());
    let codex = Arc::new(adapter);
    workers.register(agy.clone()).await;
    workers.register(codex.clone()).await;
    let (cat_tx, _) = broadcast::channel(32);

    // Case A: strict_model_lock=true + active TemporaryModelOverride -> fast path MUST use override!
    let pid_locked = ProjectId::new("fast-locked");
    let mut p_locked = Project::new("fast-locked", "Fast Locked")
        .with_workspace(
            WorkspaceBinding::local(tmp.to_string_lossy().to_string()).with_git_verified(true),
        )
        .with_preferred_harness(HarnessKind::Agy, "gemini-4-neon-xhigh");
    p_locked.properties.strict_model_lock = true;
    p_locked.properties.temporary_model_override = Some(TemporaryModelOverride {
        harness: HarnessKind::Codex,
        model: "gpt-6.3-astra:xhigh".into(),
        reason: "Active override".into(),
        created_at: chrono::Utc::now() - chrono::Duration::minutes(5),
        expires_at: chrono::Utc::now() + chrono::Duration::minutes(30),
        revert_on_pool_reset: None,
        approved_by: "operator".into(),
    });
    registry.register_project(p_locked).await.unwrap();
    let w1 = registry
        .enqueue(&pid_locked, NewWorkItem::new("Step 1", "First item"))
        .await
        .unwrap();
    let w2 = registry
        .enqueue(&pid_locked, NewWorkItem::new("Step 2", "Follow-up item"))
        .await
        .unwrap();
    registry
        .sync_work_status(&pid_locked, &w1.id, WorkItemStatus::Active, None)
        .await
        .unwrap();
    let mut lease_locked = StackLease::new(
        "lease-fast-locked",
        pid_locked.clone(),
        "codex-fast-locked",
        WorkerId::local(),
        HarnessKind::Codex,
        1,
        vec![w1.id.clone()],
    );
    lease_locked.access = LeaseAccess::ReadWrite;
    registry.upsert_lease(lease_locked).await.unwrap();

    let locked_out = anvil_project_manager::try_fast_dispatch_next_queued_item(
        &registry,
        &workers,
        &cat_tx,
        &pid_locked,
        HarnessKind::Codex,
        "codex-fast-locked",
        "Done step 1",
        std::time::Instant::now(),
        false,
        false,
    )
    .await
    .expect("strict_model_lock=true with active override MUST succeed on fast path");
    assert_eq!(locked_out.dispatched_work_id, w2.id.as_str());
    assert_eq!(locked_out.harness, HarnessKind::Codex);
    assert_eq!(codex.dispatches.lock().unwrap().len(), 1);
    assert_eq!(agy.dispatches.lock().unwrap().len(), 0);
    let p_locked_after = registry.get_project(&pid_locked).await.unwrap().unwrap();
    assert_eq!(p_locked_after.properties.preferred_harness, HarnessKind::Agy);
    assert_eq!(p_locked_after.properties.preferred_model, "gemini-4-neon-xhigh");

    // Case B: unlocked project + EXPIRED TemporaryModelOverride -> fast path MUST revert to baseline Agy!
    let pid_exp = ProjectId::new("fast-expired");
    let mut p_exp = Project::new("fast-expired", "Fast Expired")
        .with_workspace(
            WorkspaceBinding::local(tmp.to_string_lossy().to_string()).with_git_verified(true),
        )
        .with_preferred_harness(HarnessKind::Agy, "gemini-4-neon-xhigh");
    p_exp.properties.strict_model_lock = false;
    p_exp.properties.temporary_model_override = Some(TemporaryModelOverride {
        harness: HarnessKind::Codex,
        model: "gpt-6.3-astra:xhigh".into(),
        reason: "Expired override".into(),
        created_at: chrono::Utc::now() - chrono::Duration::minutes(90),
        expires_at: chrono::Utc::now() - chrono::Duration::minutes(1),
        revert_on_pool_reset: None,
        approved_by: "operator".into(),
    });
    registry.register_project(p_exp).await.unwrap();
    let e1 = registry
        .enqueue(&pid_exp, NewWorkItem::new("Exp 1", "Ran under override"))
        .await
        .unwrap();
    let e2 = registry
        .enqueue(&pid_exp, NewWorkItem::new("Exp 2", "Should revert to baseline"))
        .await
        .unwrap();
    registry
        .sync_work_status(&pid_exp, &e1.id, WorkItemStatus::Active, None)
        .await
        .unwrap();
    let mut lease_exp = StackLease::new(
        "lease-fast-exp",
        pid_exp.clone(),
        "codex-fast-expired",
        WorkerId::local(),
        HarnessKind::Codex,
        1,
        vec![e1.id.clone()],
    );
    lease_exp.access = LeaseAccess::ReadWrite;
    registry.upsert_lease(lease_exp).await.unwrap();

    let exp_out = anvil_project_manager::try_fast_dispatch_next_queued_item(
        &registry,
        &workers,
        &cat_tx,
        &pid_exp,
        HarnessKind::Codex,
        "codex-fast-expired",
        "Finished under expired override",
        std::time::Instant::now(),
        false,
        false,
    )
    .await
    .expect("expired override on unlocked project must fast-dispatch on baseline");
    assert_eq!(exp_out.dispatched_work_id, e2.id.as_str());
    assert_eq!(
        exp_out.harness,
        HarnessKind::Agy,
        "unlocked follow-up after override expiry MUST revert to permanent baseline Agy, not stick to Codex"
    );
    assert_eq!(agy.dispatches.lock().unwrap().len(), 1);
    assert_eq!(codex.dispatches.lock().unwrap().len(), 1);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn non_coding_flexible_false_enforces_lock_and_tier_on_read_only_dispatches() {
    let tmp = std::env::temp_dir().join(format!("anvil-ro-strict-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("strict-ro");
    let mut proj = Project::new("strict-ro", "Strict RO")
        .with_workspace(
            WorkspaceBinding::local(tmp.to_string_lossy().to_string()).with_git_verified(true),
        )
        .with_preferred_harness(HarnessKind::Agy, "gemini-4-neon-xhigh");
    proj.properties.strict_model_lock = true;
    proj.properties.coding_min_tier = Some("frontier_xhigh".into());
    proj.properties.non_coding_flexible = false;
    registry.register_project(proj).await.unwrap();
    registry
        .enqueue(&pid, NewWorkItem::new("Audit", "Research audit"))
        .await
        .unwrap();

    let workers = WorkerRegistry::new(tmp.clone());
    let agy = Arc::new(StubPolicyAdapter::new(HarnessKind::Agy));
    let claude = Arc::new(StubPolicyAdapter::new(HarnessKind::Claude));
    workers.register(agy.clone()).await;
    workers.register(claude.clone()).await;

    let mock = MockModel::new()
        .with_tool_call(
            "tc-ro-locked-blocked",
            "feed_builder",
            json!({
                "mode": "prompt",
                "harness": "claude",
                "model": "claude-haiku-5-5",
                "access": "read_only",
                "work_ids": ["wi-1"],
                "prompt": "Blocked by strict lock when non_coding_flexible=false"
            }),
        )
        .with_tool_call(
            "tc-unlock-keep-ro-strict",
            "set_builder_harness",
            json!({
                "strict_model_lock": false
            }),
        )
        .with_tool_call(
            "tc-ro-tier-blocked",
            "feed_builder",
            json!({
                "mode": "prompt",
                "harness": "claude",
                "model": "claude-haiku-5-5",
                "access": "read_only",
                "work_ids": ["wi-1"],
                "prompt": "Blocked by coding_min_tier when non_coding_flexible=false"
            }),
        )
        .with_tool_call(
            "tc-enable-flex",
            "set_builder_harness",
            json!({
                "non_coding_flexible": true
            }),
        )
        .with_tool_call(
            "tc-ro-flex-allowed",
            "feed_builder",
            json!({
                "mode": "prompt",
                "harness": "claude",
                "model": "claude-haiku-5-5",
                "access": "read_only",
                "work_ids": ["wi-1"],
                "prompt": "Allowed once non_coding_flexible=true"
            }),
        )
        .with_text("Verified non_coding_flexible enforcement.");

    let organizer = HarnessProjectOrganizer::new(mock).with_workers(workers);
    let (ev_tx, mut ev_rx) = broadcast::channel(64);
    organizer
        .organize(
            ProjectOrganizeRequest {
                call_id: "call-ro-strict".into(),
                burst_id: BurstId::generate(),
                project_id: pid.clone(),
                intent: ClauseIntent::Steer,
                title: "Verify non_coding_flexible".into(),
                directive: "Test read-only policy.".into(),
                priority: 5,
                target_work_id: None,
                source_message_ids: vec![],
                history_tail: vec![],
                project_context: String::new(),
                global_context: anvil_projects::GlobalProjectContext::default(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .expect("organize ro strict test");

    let mut saw_lock_block = false;
    let mut saw_tier_block = false;
    let mut saw_flex_ok = false;
    while let Ok(ev) = ev_rx.try_recv() {
        if let CategorizerEvent::ProjectToolCallCompleted {
            tool_call_id,
            success,
            result_summary,
            ..
        } = ev
        {
            if tool_call_id == "tc-ro-locked-blocked" {
                assert!(!success);
                assert!(result_summary.contains("HARD NO-SUBSTITUTION LOCK VIOLATION"));
                saw_lock_block = true;
            } else if tool_call_id == "tc-ro-tier-blocked" {
                assert!(!success);
                assert!(result_summary.contains("CODING TIER FLOOR VIOLATION"));
                saw_tier_block = true;
            } else if tool_call_id == "tc-ro-flex-allowed" {
                assert!(
                    success,
                    "expected flex read-only dispatch to pass: {result_summary}"
                );
                saw_flex_ok = true;
            }
        }
    }
    assert!(saw_lock_block && saw_tier_block && saw_flex_ok);
    assert_eq!(claude.dispatches.lock().unwrap().len(), 1);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn specialist_fails_fast_on_missing_or_stale_workspace_without_tmp_fallback() {
    use anvil_workers::{
        BuilderLaunchScope, CanonicalThreadEvent, DispatchMode, EphemeralHarnessRunOutput,
        EphemeralHarnessRunSpec, ExternalSessionSummary, HarnessCapabilities, RawHarnessEmit,
        ThreadSnapshot, WorkerHarnessAdapter, WorkerRegistry, WorkspaceCheckResult,
        WorkspaceEvidence,
    };
    use std::sync::Mutex;

    struct CountingEphemeralAdapter {
        harness: HarnessKind,
        calls: Mutex<Vec<String>>,
    }
    #[async_trait::async_trait]
    impl WorkerHarnessAdapter for CountingEphemeralAdapter {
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
                transport: "fake".into(),
                contract_injection: "fake".into(),
                native_follow_up_queue: false,
                supports_mid_turn_steer: false,
                native_plan_stream: false,
                side_thread_strategy: "fake".into(),
                default_model: "claude-haiku-5-5".into(),
                persist_external_sessions: None,
            }
        }
        fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent> {
            let (tx, rx) = broadcast::channel(8);
            let _ = tx;
            rx
        }
        fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit> {
            let (tx, rx) = broadcast::channel(8);
            let _ = tx;
            rx
        }
        async fn verify_workspace(&self, path: &str) -> anvil_workers::Result<WorkspaceCheckResult> {
            let exists = std::path::Path::new(path).is_dir();
            Ok(WorkspaceCheckResult {
                exists,
                is_git_repo: exists,
                default_branch: Some("master".into()),
                git_remote: None,
            })
        }
        async fn inspect_workspace_diff(&self, path: &str) -> anvil_workers::Result<WorkspaceEvidence> {
            Ok(WorkspaceEvidence {
                workspace_path: path.into(),
                exists: std::path::Path::new(path).is_dir(),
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
        async fn init_git_workspace(&self, path: &str) -> anvil_workers::Result<WorkspaceBinding> {
            Ok(WorkspaceBinding::local(path.to_string()))
        }
        async fn sync_stack_contract(&self, _: &ProjectId, _: &str) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn configure_launch_scope(
            &self,
            _: &ProjectId,
            _: BuilderLaunchScope,
        ) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn consult_side_thread(
            &self,
            _: &WorkspaceBinding,
            _: &str,
            _: &str,
        ) -> anvil_workers::Result<String> {
            Ok("unused".into())
        }
        async fn run_ephemeral_specialist(
            &self,
            binding: &WorkspaceBinding,
            spec: &EphemeralHarnessRunSpec,
        ) -> anvil_workers::Result<EphemeralHarnessRunOutput> {
            self.calls.lock().unwrap().push(binding.path.clone());
            Ok(EphemeralHarnessRunOutput {
                final_text: "```json\n{\"outcome\":\"pass\",\"summary\":\"unexpected\"}\n```".into(),
                resolved_model: Some(spec.model.clone()),
                input_tokens: 10,
                output_tokens: 10,
                cached_input_tokens: 0,
            })
        }
        async fn discover_external_sessions(
            &self,
            _: &ProjectId,
            _: &WorkspaceBinding,
            _: usize,
        ) -> anvil_workers::Result<Vec<ExternalSessionSummary>> {
            Ok(Vec::new())
        }
        async fn ensure_managed_thread(
            &self,
            _: &ProjectId,
            _: &WorkspaceBinding,
            _: &str,
        ) -> anvil_workers::Result<anvil_projects::TrackedThread> {
            unreachable!()
        }
        async fn dispatch(
            &self,
            _: &ProjectId,
            _: DispatchMode,
            _: &str,
        ) -> anvil_workers::Result<String> {
            unreachable!()
        }
        async fn abort(&self, _: &ProjectId) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn clear_queue(&self, _: &ProjectId) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn thread_snapshot(&self, _: &ProjectId) -> anvil_workers::Result<Option<ThreadSnapshot>> {
            Ok(None)
        }
        async fn take_delta_since_last_check(
            &self,
            _: &ProjectId,
        ) -> anvil_workers::Result<Option<(String, ThreadSnapshot)>> {
            Ok(None)
        }
        async fn shutdown_project(&self, _: &ProjectId) -> anvil_workers::Result<()> {
            Ok(())
        }
    }

    let tmp = std::env::temp_dir().join(format!(
        "anvil-spec-ws-guard-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&tmp).unwrap();
    let stale_ws = tmp.join("nonexistent-specialist-repo");

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    registry
        .register_project(Project::new("unbound-spec", "Unbound Spec"))
        .await
        .unwrap();
    registry
        .register_project(
            Project::new("stale-spec", "Stale Spec").with_workspace(
                WorkspaceBinding::local(stale_ws.to_string_lossy().to_string())
                    .with_git_verified(true),
            ),
        )
        .await
        .unwrap();

    let adapter = Arc::new(CountingEphemeralAdapter {
        harness: HarnessKind::Claude,
        calls: Mutex::new(Vec::new()),
    });
    let workers = WorkerRegistry::new(tmp.clone());
    workers.register(adapter.clone()).await;

    let ext_profile = AgentProfile::new_global(
        "claude-auditor",
        "Claude Auditor",
        "External specialist",
        "Inspect workspace.",
    )
    .with_harness(Some(HarnessKind::Claude))
    .with_model("claude-haiku-5-5");

    let (ev_tx, _ev_rx) = broadcast::channel(64);
    let deps = || {
        Some(
            anvil_project_manager::SpecialistRuntimeDeps::new(registry.clone())
                .with_workers(Some(workers.clone())),
        )
    };

    // 1. Missing project -> error report, 0 ephemeral runs.
    let rep_missing = anvil_project_manager::run_specialist_agent(
        MockModel::new(),
        &ProjectId::new("ghost-spec"),
        &ext_profile,
        None,
        "manual",
        "Audit",
        None,
        deps(),
        &ev_tx,
    )
    .await;
    assert_eq!(rep_missing.outcome, "error");
    assert!(rep_missing.summary.contains("ghost-spec"), "{}", rep_missing.summary);

    // 2. Unbound project -> error report, 0 ephemeral runs (no /tmp or temp_dir fallback).
    let rep_unbound = anvil_project_manager::run_specialist_agent(
        MockModel::new(),
        &ProjectId::new("unbound-spec"),
        &ext_profile,
        None,
        "manual",
        "Audit",
        None,
        deps(),
        &ev_tx,
    )
    .await;
    assert_eq!(rep_unbound.outcome, "error");
    assert!(rep_unbound.summary.contains("unbound-spec"), "{}", rep_unbound.summary);

    // 3. Stale/nonexistent bound path -> error report naming project, path, and worker, 0 runs.
    let rep_stale = anvil_project_manager::run_specialist_agent(
        MockModel::new(),
        &ProjectId::new("stale-spec"),
        &ext_profile,
        Some(&stale_ws),
        "manual",
        "Audit",
        None,
        deps(),
        &ev_tx,
    )
    .await;
    assert_eq!(rep_stale.outcome, "error");
    assert!(rep_stale.summary.contains("stale-spec"), "{}", rep_stale.summary);
    assert!(
        rep_stale.summary.contains(&stale_ws.to_string_lossy().to_string()),
        "{}",
        rep_stale.summary
    );
    assert!(
        adapter.calls.lock().unwrap().is_empty(),
        "external specialist must never fall back to /tmp or run on nonexistent workspace"
    );

    // 4. Native specialist with stale workspace path fails fast with error report.
    let native_profile = AgentProfile::new_global(
        "native-auditor",
        "Native Auditor",
        "Native specialist",
        "Inspect workspace.",
    );
    let rep_native_stale = anvil_project_manager::run_specialist_agent(
        MockModel::new(),
        &ProjectId::new("stale-spec"),
        &native_profile,
        Some(&stale_ws),
        "manual",
        "Audit",
        None,
        deps(),
        &ev_tx,
    )
    .await;
    assert_eq!(rep_native_stale.outcome, "error");
    assert!(
        rep_native_stale.summary.contains("stale-spec"),
        "{}",
        rep_native_stale.summary
    );
    assert!(
        rep_native_stale
            .summary
            .contains(&stale_ws.to_string_lossy().to_string()),
        "{}",
        rep_native_stale.summary
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn fast_dispatch_defers_unsafe_settlements_and_followups_to_pm() {
    #[derive(Debug, Clone, Copy)]
    enum Guard<'a> {
        NoChanges,
        Reply(&'a str),
        Prompt(&'a str),
        Steering(&'a str),
        Claimed(LeaseState),
        PendingQuestion,
        Draining,
        FailedFollowUp,
    }
    use Guard::*;
    for guard in [
        NoChanges,
        Reply("Pausing without making edits"),
        Reply("**BLOCKED — CANNOT execute (NOT completed)**"),
        Reply("MANUAL_BLOCKER"),
        Reply("NOT completed"),
        Reply("I refuse to proceed"),
        Prompt("Build with Xcode"),
        Prompt("Upload to TestFlight"),
        Prompt("PLATFORM-LOCKED [macos, ios]"),
        Prompt("UNSATISFIED_PLATFORM_REQUIREMENT"),
        Prompt("HOLD DISPATCH"),
        Steering("Hold strictly until reply"),
        Steering("DO **NOT** dispatch to Linux"),
        Claimed(LeaseState::Active),
        Claimed(LeaseState::Negotiating),
        Claimed(LeaseState::WaitingForUser),
        PendingQuestion,
        Draining,
        FailedFollowUp,
    ] {
        let implementation = matches!(guard, NoChanges);
        let pending = matches!(guard, PendingQuestion);
        let prompt = if let Prompt(text) = guard { text } else { "Next" };
        let reply = if let Reply(text) = guard { text } else { "Done" };
        let registry = ProjectRegistry::new(
            Arc::new(InMemoryProjectStore::new()),
            Arc::new(InMemoryKnowledgeBase::new()),
            Arc::new(LocalGitLogReader::new()),
        );
        let pid = ProjectId::new("guard");
        let tmp = std::env::temp_dir().join(format!("guard-{}", uuid::Uuid::new_v4()));
        let workers = WorkerRegistry::new(tmp.clone());
        workers.set_draining_for_update(matches!(guard, Draining));
        let mut stub = StubPolicyAdapter::new(HarnessKind::Codex);
        stub.reject_dispatch = matches!(guard, FailedFollowUp);
        let adapter = Arc::new(stub);
        workers.register(adapter.clone()).await;
        let (events, _) = broadcast::channel(32);
        registry
            .register_project(
                Project::new("guard", "Guard")
                    .with_workspace(
                        WorkspaceBinding::local(tmp.to_string_lossy().to_string()).with_git_verified(true),
                    )
                    .with_preferred_harness(HarnessKind::Codex, "model"),
            )
            .await
            .unwrap();
        let mut first = NewWorkItem::new("First", "Implement feature");
        if !implementation {
            first.delivery_kind = Some(anvil_projects::WorkDeliveryKind::QaOnly);
        }
        let active = registry.enqueue(&pid, first).await.unwrap();
        assert_eq!(active.is_qa_only(), !implementation);
        let next = registry
            .enqueue(&pid, NewWorkItem::new("Second", prompt))
            .await
            .unwrap();
        if let Steering(steering) = guard {
            registry
                .steer(&pid, Some(&next.id), steering, vec![])
                .await
                .unwrap();
        }
        registry
            .sync_work_status(&pid, &active.id, WorkItemStatus::Active, None)
            .await
            .unwrap();
        let mut lease = StackLease::new(
            "lease",
            pid.clone(),
            "thread",
            WorkerId::local(),
            HarnessKind::Codex,
            1,
            vec![active.id.clone()],
        );
        lease.baseline_git_head = Some("abc1234".into());
        lease.access = LeaseAccess::ReadWrite;
        if let Claimed(state) = guard {
            lease.state = state;
            lease.claimed_work_ids.push(next.id.clone());
        }
        registry.upsert_lease(lease).await.unwrap();
        let outcome = anvil_project_manager::try_fast_dispatch_next_queued_item(
            &registry,
            &workers,
            &events,
            &pid,
            HarnessKind::Codex,
            "thread",
            reply,
            std::time::Instant::now(),
            pending,
            false,
        )
        .await;
        if matches!(guard, FailedFollowUp) {
            let outcome = outcome.expect("successful settlement must survive failed follow-up");
            assert!(outcome.dispatch_failed);
            assert_eq!(outcome.settled_work_ids, vec![active.id.to_string()]);
            assert_eq!(
                registry.project_stack(&pid).await.unwrap().queued[0].id,
                next.id
            );
            continue;
        }
        assert!(outcome.is_none(), "{guard:?}");
        assert!(adapter.dispatches.lock().unwrap().is_empty());
        let stack = registry.project_stack(&pid).await.unwrap();
        assert_eq!(stack.active_items[0].id, active.id);
        assert_eq!(stack.queued[0].id, next.id);
        assert_eq!(registry.list_active_leases(&pid).await.unwrap().len(), 1);
    }
}

#[tokio::test]
async fn pm_sync_work_status_reopens_terminal_work_only_with_reason() {
    for status in [
        WorkItemStatus::Completed,
        WorkItemStatus::Failed,
        WorkItemStatus::Cancelled,
    ] {
        let registry = ProjectRegistry::new(
            Arc::new(InMemoryProjectStore::new()),
            Arc::new(InMemoryKnowledgeBase::new()),
            Arc::new(LocalGitLogReader::new()),
        );
        let pid = ProjectId::new("recover");
        registry
            .register_project(
                Project::new("recover", "Recover")
                    .with_workspace(WorkspaceBinding::local("/tmp/recover").with_git_verified(true)),
            )
            .await
            .unwrap();
        let item = registry
            .enqueue(&pid, NewWorkItem::new("Fix", "Implement fix"))
            .await
            .unwrap();
        registry
            .sync_work_status(&pid, &item.id, status, Some("settled".into()))
            .await
            .unwrap();
        let (events, _) = broadcast::channel(32);
        for reason in ["  ", "Incorrect settlement"] {
            let mock = MockModel::new()
                .with_tool_call(
                    "recover",
                    "sync_work_status",
                    json!({"work_id": item.id.as_str(), "status": "queued", "note": reason}),
                )
                .with_text("Reviewed.");
            HarnessProjectOrganizer::new(mock)
                .handle_trigger(
                    ProjectFloorTrigger::ThreadCheckpoint {
                        project_id: pid.clone(),
                        reason: "agent_settled:codex".into(),
                        delta_text: "Check settlement.".into(),
                    },
                    &registry,
                    &events,
                )
                .await
                .unwrap();
            let current = registry.get_work_item(&pid, &item.id).await.unwrap().unwrap();
            if reason.trim().is_empty() {
                assert_eq!(current.status, status);
            } else {
                assert_eq!(current.status, WorkItemStatus::Queued);
                assert_eq!(current.reopen_count, 1);
                assert_eq!(current.last_reopen_reason.as_deref(), Some(reason));
                assert!(current.result_summary.is_none());
            }
        }
    }
}

#[tokio::test]
async fn phase2_specialist_override_precedence_and_native_override() {
    use anvil_projects::ProjectAgentTuning;
    use anvil_workers::{
        BuilderLaunchScope, CanonicalThreadEvent, DispatchMode, EphemeralHarnessRunOutput,
        EphemeralHarnessRunSpec, ExternalSessionSummary, HarnessCapabilities, RawHarnessEmit,
        ThreadSnapshot, WorkerHarnessAdapter, WorkspaceCheckResult, WorkspaceEvidence,
    };
    use async_trait::async_trait;
    use harness::types::{ModelRequest, ModelResponse, Role, ToolCall};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    struct RecordingAdapter {
        harness: HarnessKind,
        calls: Arc<Mutex<Vec<(HarnessKind, EphemeralHarnessRunSpec)>>>,
        reply_text: String,
    }

    #[async_trait]
    impl WorkerHarnessAdapter for RecordingAdapter {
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
                transport: "test".into(),
                contract_injection: "test".into(),
                native_follow_up_queue: false,
                supports_mid_turn_steer: false,
                native_plan_stream: false,
                side_thread_strategy: "test".into(),
                default_model: format!("{}-default", self.harness.as_str()),
                persist_external_sessions: None,
            }
        }
        fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent> {
            broadcast::channel(8).1
        }
        fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit> {
            broadcast::channel(8).1
        }
        async fn verify_workspace(&self, _: &str) -> anvil_workers::Result<WorkspaceCheckResult> {
            Ok(WorkspaceCheckResult {
                exists: true,
                is_git_repo: true,
                default_branch: Some("master".into()),
                git_remote: None,
            })
        }
        async fn inspect_workspace_diff(&self, path: &str) -> anvil_workers::Result<WorkspaceEvidence> {
            Ok(WorkspaceEvidence {
                workspace_path: path.into(),
                exists: true,
                is_git_repo: true,
                branch: Some("master".into()),
                head_commit: Some("abc".into()),
                status_short: String::new(),
                diff_stat: String::new(),
                changed_files: vec![],
                recent_commits: vec![],
                worktrees: vec![],
            })
        }
        async fn init_git_workspace(&self, path: &str) -> anvil_workers::Result<WorkspaceBinding> {
            Ok(WorkspaceBinding::local(path.to_string()))
        }
        async fn sync_stack_contract(&self, _: &ProjectId, _: &str) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn configure_launch_scope(&self, _: &ProjectId, _: BuilderLaunchScope) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn consult_side_thread(&self, _: &WorkspaceBinding, _: &str, _: &str) -> anvil_workers::Result<String> {
            Ok("ok".into())
        }
        async fn run_ephemeral_specialist(
            &self,
            _: &WorkspaceBinding,
            spec: &EphemeralHarnessRunSpec,
        ) -> anvil_workers::Result<EphemeralHarnessRunOutput> {
            self.calls.lock().unwrap().push((self.harness, spec.clone()));
            Ok(EphemeralHarnessRunOutput {
                final_text: self.reply_text.clone(),
                resolved_model: Some(spec.model.clone()),
                input_tokens: 100,
                output_tokens: 40,
                cached_input_tokens: 0,
            })
        }
        async fn discover_external_sessions(&self, _: &ProjectId, _: &WorkspaceBinding, _: usize) -> anvil_workers::Result<Vec<ExternalSessionSummary>> {
            Ok(vec![])
        }
        async fn ensure_managed_thread(&self, _: &ProjectId, _: &WorkspaceBinding, _: &str) -> anvil_workers::Result<anvil_projects::TrackedThread> {
            unreachable!()
        }
        async fn dispatch(&self, _: &ProjectId, _: DispatchMode, _: &str) -> anvil_workers::Result<String> {
            unreachable!()
        }
        async fn abort(&self, _: &ProjectId) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn clear_queue(&self, _: &ProjectId) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn thread_snapshot(&self, _: &ProjectId) -> anvil_workers::Result<Option<ThreadSnapshot>> {
            Ok(None)
        }
        async fn take_delta_since_last_check(&self, _: &ProjectId) -> anvil_workers::Result<Option<(String, ThreadSnapshot)>> {
            Ok(None)
        }
        async fn shutdown_project(&self, _: &ProjectId) -> anvil_workers::Result<()> {
            Ok(())
        }
    }

    #[derive(Clone)]
    struct DualRoleTestModel {
        native_specialist_calls: Arc<AtomicUsize>,
        pm_calls: Arc<Mutex<Vec<ToolCall>>>,
    }

    #[async_trait]
    impl harness::Model for DualRoleTestModel {
        fn name(&self) -> &str {
            "dual-role-native"
        }
        async fn complete(
            &self,
            req: ModelRequest,
            _ctx: &harness::RunContext,
        ) -> harness::Result<ModelResponse> {
            let is_specialist_turn = req.tools.iter().any(|t| t.name == "submit_report");
            if is_specialist_turn {
                let already_submitted = req.messages.iter().any(|m| m.role == Role::Tool);
                if !already_submitted {
                    let n = self.native_specialist_calls.fetch_add(1, Ordering::SeqCst);
                    return Ok(ModelResponse::tool_calls(
                        "",
                        vec![ToolCall {
                            id: format!("tc-sub-{n}"),
                            name: "submit_report".into(),
                            arguments: json!({
                                "outcome": "pass",
                                "summary": "native specialist report",
                                "findings": []
                            }),
                        }],
                    ));
                }
                return Ok(ModelResponse::text("Native specialist done."));
            }

            let mut queued = self.pm_calls.lock().unwrap();
            if !queued.is_empty() {
                let next = queued.remove(0);
                return Ok(ModelResponse::tool_calls("", vec![next]));
            }
            Ok(ModelResponse::text("PM done."))
        }
    }

    let tmp = std::env::temp_dir().join(format!("anvil-p2-prec-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("prec-proj");
    registry
        .register_project(
            Project::new("prec-proj", "Precedence Project").with_workspace(
                WorkspaceBinding::local(tmp.to_string_lossy().to_string()).with_git_verified(true),
            ),
        )
        .await
        .unwrap();

    let mut profile =
        AgentProfile::new_global("code-auditor", "Code Auditor", "Code audit", "Audit code.");
    profile.harness = Some(HarnessKind::Codex);
    profile.model = Some("codex/gpt-5.4".into());
    profile.allowed_tools = vec!["read_file".into()];
    registry.upsert_agent_profile(profile).await.unwrap();

    let ext_calls = Arc::new(Mutex::new(Vec::new()));
    let json_reply = json!({
        "outcome": "pass",
        "summary": "external specialist ok",
        "findings": [],
        "proposed_work_items": []
    })
    .to_string();
    let workers = anvil_workers::WorkerRegistry::new(tmp.join("scratch"));
    for h in [HarnessKind::Codex, HarnessKind::Claude, HarnessKind::Agy] {
        workers
            .register(Arc::new(RecordingAdapter {
                harness: h,
                calls: Arc::clone(&ext_calls),
                reply_text: json_reply.clone(),
            }))
            .await;
    }

    let native_calls = Arc::new(AtomicUsize::new(0));
    let (ev_tx, _) = broadcast::channel(64);
    let make_org = |pm_tool_calls: Vec<ToolCall>| {
        HarnessProjectOrganizer::new(DualRoleTestModel {
            native_specialist_calls: Arc::clone(&native_calls),
            pm_calls: Arc::new(Mutex::new(pm_tool_calls)),
        })
        .with_workers(workers.clone())
    };

    // 1. No project tuning + no call override => profile default (`Codex`, `gpt-5.4`).
    {
        let org = make_org(vec![]);
        let wake = anvil_categorizer::AgentWakeRequest {
            wake_id: "w-default".into(),
            source_kind: "agent".into(),
            source_id: "code-auditor".into(),
            source_label: "Code Auditor".into(),
            project_id: pid.clone(),
            profile_id: "code-auditor".into(),
            trigger_reason: "operator_manual_run".into(),
            context_prompt: "audit default".into(),
            completed_work_ids: vec![],
            required_harness: None,
            required_model: None,
            skills: vec![],
            target_url: None,
            launch_hint: None,
            target_node: None,
        };
        let _ = org.wake_shared_agent_outcome(wake, &registry, &ev_tx).await.unwrap();
        let calls = ext_calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, HarnessKind::Codex);
        assert_eq!(calls[0].1.model, "gpt-5.4");
    }

    // 2. Add per-project tuning (`Claude`, `claude/sonnet`) => beats profile default (`Codex`).
    {
        let mut proj = registry.get_project(&pid).await.unwrap().unwrap();
        proj.properties.agent_tunings.insert(
            "code-auditor".into(),
            ProjectAgentTuning {
                harness_override: Some("claude".into()),
                model_override: Some("claude/sonnet".into()),
                ..Default::default()
            },
        );
        registry.store().upsert_project(&proj).await.unwrap();

        let org = make_org(vec![]);
        let wake = anvil_categorizer::AgentWakeRequest {
            wake_id: "w-tuning".into(),
            source_kind: "agent".into(),
            source_id: "code-auditor".into(),
            source_label: "Code Auditor".into(),
            project_id: pid.clone(),
            profile_id: "code-auditor".into(),
            trigger_reason: "operator_manual_run".into(),
            context_prompt: "audit tuning".into(),
            completed_work_ids: vec![],
            required_harness: None,
            required_model: None,
            skills: vec![],
            target_url: None,
            launch_hint: None,
            target_node: None,
        };
        let _ = org.wake_shared_agent_outcome(wake, &registry, &ev_tx).await.unwrap();
        let calls = ext_calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].0, HarnessKind::Claude);
        assert_eq!(calls[1].1.model, "sonnet");
    }

    // 3. Manual `InvokeAgentProfile` wake with explicit override (`agy` / `agy/gemini-4-neon:high`)
    //    beats BOTH project tuning (`claude`) and profile default (`codex`).
    {
        let org = make_org(vec![]);
        let wake = anvil_categorizer::AgentWakeRequest {
            wake_id: "w-manual-agy".into(),
            source_kind: "agent".into(),
            source_id: "code-auditor".into(),
            source_label: "Code Auditor".into(),
            project_id: pid.clone(),
            profile_id: "code-auditor".into(),
            trigger_reason: "operator_manual_run".into(),
            context_prompt: "audit manual agy".into(),
            completed_work_ids: vec![],
            required_harness: Some("agy".into()),
            required_model: Some("agy/gemini-4-neon:high".into()),
            skills: vec![],
            target_url: None,
            launch_hint: None,
            target_node: None,
        };
        let _ = org.wake_shared_agent_outcome(wake, &registry, &ev_tx).await.unwrap();
        let calls = ext_calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[2].0, HarnessKind::Agy);
        assert_eq!(calls[2].1.model, "gemini-4-neon:high");
    }

    // 4. Manual wake with explicit `"native"` overrides BOTH project tuning (`claude`) and profile (`codex`)!
    {
        let before_ext = ext_calls.lock().unwrap().len();
        let before_native = native_calls.load(Ordering::SeqCst);
        let org = make_org(vec![]);
        let wake = anvil_categorizer::AgentWakeRequest {
            wake_id: "w-manual-native".into(),
            source_kind: "agent".into(),
            source_id: "code-auditor".into(),
            source_label: "Code Auditor".into(),
            project_id: pid.clone(),
            profile_id: "code-auditor".into(),
            trigger_reason: "operator_manual_run".into(),
            context_prompt: "audit manual native".into(),
            completed_work_ids: vec![],
            required_harness: Some("native".into()),
            required_model: None,
            skills: vec![],
            target_url: None,
            launch_hint: None,
            target_node: None,
        };
        let _ = org.wake_shared_agent_outcome(wake, &registry, &ev_tx).await.unwrap();
        assert_eq!(
            ext_calls.lock().unwrap().len(),
            before_ext,
            "explicit native must NOT invoke external harness"
        );
        assert!(
            native_calls.load(Ordering::SeqCst) > before_native,
            "explicit native must execute native specialist model"
        );
    }

    // 5. PM `invoke_agent` explicit override (`agy`) AND explicit `"native"` override BOTH win over
    //    per-project tuning (`claude`) without mutating the stored profile.
    {
        let before_native = native_calls.load(Ordering::SeqCst);
        let org = make_org(vec![
            ToolCall {
                id: "tc-inv-agy".into(),
                name: "invoke_agent".into(),
                arguments: json!({
                    "profile_id": "code-auditor",
                    "task": "audit via agy",
                    "harness_override": "agy",
                    "model_override": "agy/gemini-4-neon"
                }),
            },
            ToolCall {
                id: "tc-inv-native".into(),
                name: "invoke_agent".into(),
                arguments: json!({
                    "profile_id": "code-auditor",
                    "task": "audit natively",
                    "harness_override": "native"
                }),
            },
        ]);
        org.organize(
            ProjectOrganizeRequest {
                call_id: "org-prec".into(),
                burst_id: BurstId::generate(),
                project_id: pid.clone(),
                intent: ClauseIntent::Steer,
                title: "Test invoke_agent precedence".into(),
                directive: "Run specialist with overrides.".into(),
                priority: 5,
                target_work_id: None,
                source_message_ids: vec![],
                history_tail: vec![],
                project_context: String::new(),
                global_context: anvil_projects::GlobalProjectContext::default(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .unwrap();
        let calls = ext_calls.lock().unwrap();
        assert_eq!(
            calls.len(),
            4,
            "only agy call should hit external adapter; native call runs in-process"
        );
        assert_eq!(calls[3].0, HarnessKind::Agy);
        assert_eq!(calls[3].1.model, "gemini-4-neon");
        assert!(native_calls.load(Ordering::SeqCst) > before_native);

        let stored = registry
            .get_agent_profile(&pid, "code-auditor")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.harness, Some(HarnessKind::Codex));
        assert_eq!(stored.model.as_deref(), Some("codex/gpt-5.4"));
    }

    // 6. Quota Strategist wake with explicit override (`codex`) wins over project tuning (`claude`).
    {
        let org = make_org(vec![]);
        let wake = anvil_categorizer::AgentWakeRequest {
            wake_id: "w-quota".into(),
            source_kind: ProjectSignalSourceKind::QuotaStrategist.as_str().into(),
            source_id: "gd-1".into(),
            source_label: "Quota Strategist".into(),
            project_id: pid.clone(),
            profile_id: "code-auditor".into(),
            trigger_reason: "quota_strategist".into(),
            context_prompt: "audit quota".into(),
            completed_work_ids: vec![],
            required_harness: Some("codex".into()),
            required_model: Some("codex/gpt-5.4:xhigh".into()),
            skills: vec![],
            target_url: None,
            launch_hint: None,
            target_node: None,
        };
        let _ = org.wake_shared_agent_outcome(wake, &registry, &ev_tx).await.unwrap();
        let calls = ext_calls.lock().unwrap();
        assert_eq!(calls.len(), 5);
        assert_eq!(calls[4].0, HarnessKind::Codex);
        assert_eq!(calls[4].1.model, "gpt-5.4:xhigh");
    }

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn phase2_specialist_capability_isolation_decouples_web_browser_and_shell() {
    use anvil_workers::{
        BuilderLaunchScope, CanonicalThreadEvent, DispatchMode, EphemeralHarnessRunOutput,
        EphemeralHarnessRunSpec, ExternalSessionSummary, HarnessCapabilities, RawHarnessEmit,
        ThreadSnapshot, WorkerHarnessAdapter, WorkspaceCheckResult, WorkspaceEvidence,
    };
    use async_trait::async_trait;
    use std::sync::Mutex;

    struct SpecCaptureAdapter {
        calls: Arc<Mutex<Vec<EphemeralHarnessRunSpec>>>,
    }
    #[async_trait]
    impl WorkerHarnessAdapter for SpecCaptureAdapter {
        fn worker_id(&self) -> &WorkerId {
            static LOCAL: std::sync::OnceLock<WorkerId> = std::sync::OnceLock::new();
            LOCAL.get_or_init(WorkerId::local)
        }
        fn harness_kind(&self) -> HarnessKind {
            HarnessKind::Claude
        }
        fn capabilities(&self) -> HarnessCapabilities {
            HarnessCapabilities {
                harness_kind: HarnessKind::Claude,
                transport: "test".into(),
                contract_injection: "test".into(),
                native_follow_up_queue: false,
                supports_mid_turn_steer: false,
                native_plan_stream: false,
                side_thread_strategy: "test".into(),
                default_model: "sonnet".into(),
                persist_external_sessions: None,
            }
        }
        fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent> {
            broadcast::channel(8).1
        }
        fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit> {
            broadcast::channel(8).1
        }
        async fn verify_workspace(&self, _: &str) -> anvil_workers::Result<WorkspaceCheckResult> {
            Ok(WorkspaceCheckResult { exists: true, is_git_repo: true, default_branch: Some("master".into()), git_remote: None })
        }
        async fn inspect_workspace_diff(&self, path: &str) -> anvil_workers::Result<WorkspaceEvidence> {
            Ok(WorkspaceEvidence { workspace_path: path.into(), exists: true, is_git_repo: true, branch: Some("master".into()), head_commit: Some("abc".into()), status_short: String::new(), diff_stat: String::new(), changed_files: vec![], recent_commits: vec![], worktrees: vec![] })
        }
        async fn init_git_workspace(&self, path: &str) -> anvil_workers::Result<WorkspaceBinding> {
            Ok(WorkspaceBinding::local(path.to_string()))
        }
        async fn sync_stack_contract(&self, _: &ProjectId, _: &str) -> anvil_workers::Result<()> { Ok(()) }
        async fn configure_launch_scope(&self, _: &ProjectId, _: BuilderLaunchScope) -> anvil_workers::Result<()> { Ok(()) }
        async fn consult_side_thread(&self, _: &WorkspaceBinding, _: &str, _: &str) -> anvil_workers::Result<String> { Ok("ok".into()) }
        async fn run_ephemeral_specialist(&self, _: &WorkspaceBinding, spec: &EphemeralHarnessRunSpec) -> anvil_workers::Result<EphemeralHarnessRunOutput> {
            self.calls.lock().unwrap().push(spec.clone());
            Ok(EphemeralHarnessRunOutput {
                final_text: json!({"outcome":"pass","summary":"ok","findings":[],"proposed_work_items":[]}).to_string(),
                resolved_model: Some(spec.model.clone()),
                input_tokens: 10,
                output_tokens: 10,
                cached_input_tokens: 0,
            })
        }
        async fn discover_external_sessions(&self, _: &ProjectId, _: &WorkspaceBinding, _: usize) -> anvil_workers::Result<Vec<ExternalSessionSummary>> { Ok(vec![]) }
        async fn ensure_managed_thread(&self, _: &ProjectId, _: &WorkspaceBinding, _: &str) -> anvil_workers::Result<anvil_projects::TrackedThread> { unreachable!() }
        async fn dispatch(&self, _: &ProjectId, _: DispatchMode, _: &str) -> anvil_workers::Result<String> { unreachable!() }
        async fn abort(&self, _: &ProjectId) -> anvil_workers::Result<()> { Ok(()) }
        async fn clear_queue(&self, _: &ProjectId) -> anvil_workers::Result<()> { Ok(()) }
        async fn thread_snapshot(&self, _: &ProjectId) -> anvil_workers::Result<Option<ThreadSnapshot>> { Ok(None) }
        async fn take_delta_since_last_check(&self, _: &ProjectId) -> anvil_workers::Result<Option<(String, ThreadSnapshot)>> { Ok(None) }
        async fn shutdown_project(&self, _: &ProjectId) -> anvil_workers::Result<()> { Ok(()) }
    }

    let tmp = std::env::temp_dir().join(format!("anvil-p2-cap-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("cap-proj");
    registry
        .register_project(
            Project::new("cap-proj", "Cap Project").with_workspace(
                WorkspaceBinding::local(tmp.to_string_lossy().to_string()).with_git_verified(true),
            ),
        )
        .await
        .unwrap();

    let calls = Arc::new(Mutex::new(Vec::new()));
    let workers = anvil_workers::WorkerRegistry::new(tmp.join("scratch"));
    workers
        .register(Arc::new(SpecCaptureAdapter {
            calls: Arc::clone(&calls),
        }))
        .await;
    let (ev_tx, _) = broadcast::channel(64);

    let cases = [
        ("web-only", vec!["web_search".to_string()], true, false),
        ("browser-only", vec!["browseros".to_string()], false, true),
        (
            "web-and-browser",
            vec!["web_fetch".to_string(), "browseros_neo".to_string()],
            true,
            true,
        ),
        ("code-only", vec!["read_file".to_string()], false, false),
    ];
    for (id, tools, expect_web, expect_browser) in cases {
        let mut prof = AgentProfile::new_global(id, id, "Audit", "Read-only audit.");
        prof.harness = Some(HarnessKind::Claude);
        prof.model = Some("claude/sonnet".into());
        prof.allowed_tools = tools;
        let deps = anvil_project_manager::SpecialistRuntimeDeps::new(registry.clone())
            .with_workers(Some(workers.clone()));
        let rep = anvil_project_manager::run_specialist_agent(
            MockModel::new().with_text("unused"),
            &pid,
            &prof,
            Some(tmp.as_path()),
            "test",
            "audit",
            None,
            Some(deps),
            &ev_tx,
        )
        .await;
        assert_eq!(rep.outcome, "pass");
        let spec = calls.lock().unwrap().last().cloned().expect("spec recorded");
        assert_eq!(
            spec.allow_web_research, expect_web,
            "case {id}: allow_web_research"
        );
        assert_eq!(
            spec.allow_browseros, expect_browser,
            "case {id}: allow_browseros"
        );
        assert!(
            !spec.allow_shell,
            "case {id}: read-only specialist must keep allow_shell=false"
        );
    }

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn phase2_pm_invoke_agent_returns_tool_error_when_specialist_errors() {
    use anvil_workers::{
        BuilderLaunchScope, CanonicalThreadEvent, DispatchMode, EphemeralHarnessRunOutput,
        EphemeralHarnessRunSpec, ExternalSessionSummary, HarnessCapabilities, RawHarnessEmit,
        ThreadSnapshot, WorkerError, WorkerHarnessAdapter, WorkspaceCheckResult, WorkspaceEvidence,
    };
    use async_trait::async_trait;
    use harness::types::{ModelRequest, ModelResponse, Role, ToolCall};
    use std::sync::Mutex;

    struct FailingAdapter;
    #[async_trait]
    impl WorkerHarnessAdapter for FailingAdapter {
        fn worker_id(&self) -> &WorkerId {
            static LOCAL: std::sync::OnceLock<WorkerId> = std::sync::OnceLock::new();
            LOCAL.get_or_init(WorkerId::local)
        }
        fn harness_kind(&self) -> HarnessKind { HarnessKind::Codex }
        fn capabilities(&self) -> HarnessCapabilities {
            HarnessCapabilities {
                harness_kind: HarnessKind::Codex,
                transport: "test".into(),
                contract_injection: "test".into(),
                native_follow_up_queue: false,
                supports_mid_turn_steer: false,
                native_plan_stream: false,
                side_thread_strategy: "test".into(),
                default_model: "gpt-5.4".into(),
                persist_external_sessions: None,
            }
        }
        fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent> { broadcast::channel(8).1 }
        fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit> { broadcast::channel(8).1 }
        async fn verify_workspace(&self, _: &str) -> anvil_workers::Result<WorkspaceCheckResult> {
            Ok(WorkspaceCheckResult { exists: true, is_git_repo: true, default_branch: Some("master".into()), git_remote: None })
        }
        async fn inspect_workspace_diff(&self, path: &str) -> anvil_workers::Result<WorkspaceEvidence> {
            Ok(WorkspaceEvidence { workspace_path: path.into(), exists: true, is_git_repo: true, branch: Some("master".into()), head_commit: Some("abc".into()), status_short: String::new(), diff_stat: String::new(), changed_files: vec![], recent_commits: vec![], worktrees: vec![] })
        }
        async fn init_git_workspace(&self, path: &str) -> anvil_workers::Result<WorkspaceBinding> { Ok(WorkspaceBinding::local(path.to_string())) }
        async fn sync_stack_contract(&self, _: &ProjectId, _: &str) -> anvil_workers::Result<()> { Ok(()) }
        async fn configure_launch_scope(&self, _: &ProjectId, _: BuilderLaunchScope) -> anvil_workers::Result<()> { Ok(()) }
        async fn consult_side_thread(&self, _: &WorkspaceBinding, _: &str, _: &str) -> anvil_workers::Result<String> { Ok("ok".into()) }
        async fn run_ephemeral_specialist(&self, _: &WorkspaceBinding, _: &EphemeralHarnessRunSpec) -> anvil_workers::Result<EphemeralHarnessRunOutput> {
            Err(WorkerError::Process("simulated subprocess crash".into()))
        }
        async fn discover_external_sessions(&self, _: &ProjectId, _: &WorkspaceBinding, _: usize) -> anvil_workers::Result<Vec<ExternalSessionSummary>> { Ok(vec![]) }
        async fn ensure_managed_thread(&self, _: &ProjectId, _: &WorkspaceBinding, _: &str) -> anvil_workers::Result<anvil_projects::TrackedThread> { unreachable!() }
        async fn dispatch(&self, _: &ProjectId, _: DispatchMode, _: &str) -> anvil_workers::Result<String> { unreachable!() }
        async fn abort(&self, _: &ProjectId) -> anvil_workers::Result<()> { Ok(()) }
        async fn clear_queue(&self, _: &ProjectId) -> anvil_workers::Result<()> { Ok(()) }
        async fn thread_snapshot(&self, _: &ProjectId) -> anvil_workers::Result<Option<ThreadSnapshot>> { Ok(None) }
        async fn take_delta_since_last_check(&self, _: &ProjectId) -> anvil_workers::Result<Option<(String, ThreadSnapshot)>> { Ok(None) }
        async fn shutdown_project(&self, _: &ProjectId) -> anvil_workers::Result<()> { Ok(()) }
    }

    #[derive(Clone)]
    struct InspectToolErrorModel {
        step: Arc<Mutex<usize>>,
        saw_error_flag: Arc<Mutex<Option<bool>>>,
    }
    #[async_trait]
    impl harness::Model for InspectToolErrorModel {
        fn name(&self) -> &str { "inspect-pm" }
        async fn complete(
            &self,
            req: ModelRequest,
            _ctx: &harness::RunContext,
        ) -> harness::Result<ModelResponse> {
            let mut s = self.step.lock().unwrap();
            *s += 1;
            if *s == 1 {
                Ok(ModelResponse::tool_calls(
                    "",
                    vec![ToolCall {
                        id: "tc-err".into(),
                        name: "invoke_agent".into(),
                        arguments: json!({
                            "profile_id": "broken-spec",
                            "task": "run failing audit"
                        }),
                    }],
                ))
            } else {
                for msg in &req.messages {
                    if msg.role == Role::Tool && msg.tool_call_id.as_deref() == Some("tc-err") {
                        *self.saw_error_flag.lock().unwrap() = Some(msg.is_error);
                    }
                }
                Ok(ModelResponse::text("Observed error."))
            }
        }
    }

    let tmp = std::env::temp_dir().join(format!("anvil-p2-err-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("err-proj");
    registry
        .register_project(
            Project::new("err-proj", "Err Project").with_workspace(
                WorkspaceBinding::local(tmp.to_string_lossy().to_string()).with_git_verified(true),
            ),
        )
        .await
        .unwrap();
    let mut prof = AgentProfile::new_global("broken-spec", "Broken Spec", "Audit", "Audit.");
    prof.harness = Some(HarnessKind::Codex);
    prof.model = Some("codex/gpt-5.4".into());
    registry.upsert_agent_profile(prof).await.unwrap();

    let workers = anvil_workers::WorkerRegistry::new(tmp.join("scratch"));
    workers.register(Arc::new(FailingAdapter)).await;
    let saw_error = Arc::new(Mutex::new(None));
    let org = HarnessProjectOrganizer::new(InspectToolErrorModel {
        step: Arc::new(Mutex::new(0)),
        saw_error_flag: Arc::clone(&saw_error),
    })
    .with_workers(workers);
    let (ev_tx, _) = broadcast::channel(32);
    org.organize(
        ProjectOrganizeRequest {
            call_id: "org-err".into(),
            burst_id: BurstId::generate(),
            project_id: pid,
            intent: ClauseIntent::Steer,
            title: "Invoke failing specialist".into(),
            directive: "Run broken-spec.".into(),
            priority: 5,
            target_work_id: None,
            source_message_ids: vec![],
            history_tail: vec![],
            project_context: String::new(),
            global_context: anvil_projects::GlobalProjectContext::default(),
        },
        &registry,
        &ev_tx,
    )
    .await
    .unwrap();
    assert_eq!(
        *saw_error.lock().unwrap(),
        Some(true),
        "PM invoke_agent MUST return ToolOutput::error when specialist finishes with outcome=error"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn phase2_wake_outcome_skipped_vs_quiet_noop_and_is_agent_disabled_enforced() {
    use anvil_categorizer::WakeOutcome;
    use anvil_projects::{AgentTrigger, ProjectAgentTuning};

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("skip-proj");
    registry
        .register_project(Project::new("skip-proj", "Skip Project"))
        .await
        .unwrap();
    let mut prof = AgentProfile::new_global("watcher", "Watcher", "Watch", "Watch stack.");
    prof.triggers = vec![AgentTrigger::OnAgentSettled {
        harnesses: vec![],
        path_globs: vec![],
    }];
    registry.upsert_agent_profile(prof).await.unwrap();

    let noop_model = MockModel::new()
        .with_tool_call(
            "tc-noop",
            "submit_report",
            json!({"outcome": "noop", "summary": "nothing actionable", "findings": []}),
        )
        .with_text("Quiet.")
        .with_text("PM settled ack.");
    let org = HarnessProjectOrganizer::new(noop_model);
    let (ev_tx, _) = broadcast::channel(32);

    let make_wake = |project_id: &str, profile_id: &str| anvil_categorizer::AgentWakeRequest {
        wake_id: "w-1".into(),
        source_kind: "quota_strategist".into(),
        source_id: "gd-1".into(),
        source_label: "Quota".into(),
        project_id: ProjectId::new(project_id),
        profile_id: profile_id.into(),
        trigger_reason: "test".into(),
        context_prompt: "check".into(),
        completed_work_ids: vec![],
        required_harness: None,
        required_model: None,
        skills: vec![],
        target_url: None,
        launch_hint: None,
        target_node: None,
    };

    // Missing project => Skipped.
    let r = org.wake_shared_agent_outcome(make_wake("nope", "watcher"), &registry, &ev_tx).await.unwrap();
    assert!(matches!(r, WakeOutcome::Skipped(_)), "got {r:?}");

    // Missing profile => Skipped.
    let r = org.wake_shared_agent_outcome(make_wake("skip-proj", "missing"), &registry, &ev_tx).await.unwrap();
    assert!(matches!(r, WakeOutcome::Skipped(_)), "got {r:?}");

    // Genuine quiet noop => QuietNoop (NOT Skipped!).
    let r = org.wake_shared_agent_outcome(make_wake("skip-proj", "watcher"), &registry, &ev_tx).await.unwrap();
    assert!(matches!(r, WakeOutcome::QuietNoop), "got {r:?}");

    // Paused project => Skipped.
    let mut proj = registry.get_project(&pid).await.unwrap().unwrap();
    proj.properties.builder_paused = true;
    registry.store().upsert_project(&proj).await.unwrap();
    let r = org.wake_shared_agent_outcome(make_wake("skip-proj", "watcher"), &registry, &ev_tx).await.unwrap();
    assert!(matches!(r, WakeOutcome::Skipped(_)), "paused project must return Skipped, got {r:?}");

    // Unpause, disable via per-project tuning (`is_agent_disabled`) => Skipped AND skipped by `on_agent_settled`.
    proj.properties.builder_paused = false;
    proj.properties.agent_tunings.insert(
        "watcher".into(),
        ProjectAgentTuning {
            disabled: true,
            ..Default::default()
        },
    );
    registry.store().upsert_project(&proj).await.unwrap();
    let r = org.wake_shared_agent_outcome(make_wake("skip-proj", "watcher"), &registry, &ev_tx).await.unwrap();
    assert!(matches!(r, WakeOutcome::Skipped(_)), "project-disabled profile must return Skipped, got {r:?}");

    let (ev_tx2, mut ev_rx2) = broadcast::channel(32);
    let _ = org
        .handle_trigger(
            ProjectFloorTrigger::ThreadCheckpoint {
                project_id: pid.clone(),
                reason: "agent_settled:codex".into(),
                delta_text: "settled delta".into(),
            },
            &registry,
            &ev_tx2,
        )
        .await
        .unwrap();
    while let Ok(ev) = ev_rx2.try_recv() {
        if let CategorizerEvent::SpecialistAgentUpdated { profile_id, .. } = ev {
            assert_ne!(
                profile_id, "watcher",
                "on_agent_settled must skip profiles with is_agent_disabled == true"
            );
        }
    }
}

#[tokio::test]
async fn phase2_native_specialist_emits_unique_call_id_per_run() {
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("cid-proj");
    registry
        .register_project(Project::new("cid-proj", "CallId Project"))
        .await
        .unwrap();
    let prof = AgentProfile::new_global("spec-cid", "Spec CallId", "Check", "Run check.");

    let mut run_call_ids = Vec::new();
    for _ in 0..2 {
        let (ev_tx, mut ev_rx) = broadcast::channel(64);
        let mock = MockModel::new()
            .with_tool_call(
                "tc-s",
                "submit_report",
                json!({"outcome": "pass", "summary": "ok", "findings": []}),
            )
            .with_text("Done.");
        let deps = anvil_project_manager::SpecialistRuntimeDeps::new(registry.clone());
        let _ = anvil_project_manager::run_specialist_agent(
            mock,
            &pid,
            &prof,
            None,
            "manual",
            "check",
            None,
            Some(deps),
            &ev_tx,
        )
        .await;
        let mut found = Vec::new();
        while let Ok(ev) = ev_rx.try_recv() {
            if let CategorizerEvent::SpecialistAgentUpdated { call_id, .. } = ev {
                assert!(call_id.is_some(), "native specialist MUST emit a non-None call_id");
                found.push(call_id.unwrap());
            }
        }
        assert!(found.len() >= 2, "expected running + terminal SpecialistAgentUpdated events");
        assert!(found.iter().all(|c| c == &found[0]), "all spans within a single run share one call_id");
        run_call_ids.push(found[0].clone());
    }
    assert_ne!(
        run_call_ids[0], run_call_ids[1],
        "concurrent/repeated native specialist runs MUST have unique call_ids"
    );
}

#[tokio::test]
async fn attached_entity_tools_and_usage_context_are_scoped_only_to_target_pm() {
    use std::sync::Mutex;
    use anvil_project_manager::{ProjectAttachedToolsPort, ResolvedAttachedTool};
    use harness::prelude::{Model, ModelRequest, ModelResponse, RunContext, ToolCall};
    use serde_json::Value;

    struct ScopedMockAttachedTools {
        invocations: Arc<Mutex<Vec<(String, String, Value)>>>,
    }

    #[async_trait::async_trait]
    impl ProjectAttachedToolsPort for ScopedMockAttachedTools {
        async fn list_attached_tools(
            &self,
            entity_id: &str,
            _project_id: &ProjectId,
        ) -> Vec<ResolvedAttachedTool> {
            if entity_id == "project_manager:anvil-agents" {
                vec![ResolvedAttachedTool {
                    tool_name: "self_update_from_source".into(),
                    display_name: "Self-Update From Source".into(),
                    description: "Self-update daemon from committed repo HEAD".into(),
                    usage_context: "UNIQUE_SELF_UPDATE_PLAYBOOK_MARKER: check status then cooperatively drain.".into(),
                    parameters_schema: json!({
                        "type": "object",
                        "properties": { "action": { "type": "string" } },
                        "required": ["action"],
                        "additionalProperties": false
                    }),
                    scopes: vec!["full".into(), "checkpoint".into()],
                }]
            } else {
                Vec::new()
            }
        }

        async fn invoke_attached_tool(
            &self,
            entity_id: &str,
            _project_id: &ProjectId,
            tool_name: &str,
            args: Value,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> std::result::Result<String, String> {
            self.invocations
                .lock()
                .unwrap()
                .push((entity_id.to_string(), tool_name.to_string(), args));
            Ok(r#"{"ok":true,"status":"already_up_to_date"}"#.into())
        }
    }

    #[derive(Clone)]
    struct CapturingToolModel {
        seen_system_prompts: Arc<Mutex<Vec<String>>>,
        seen_tool_names: Arc<Mutex<Vec<Vec<String>>>>,
        call_attached_tool_once: Arc<std::sync::atomic::AtomicBool>,
    }

    #[async_trait::async_trait]
    impl Model for CapturingToolModel {
        fn name(&self) -> &str {
            "capturing-pm-test-model"
        }

        async fn complete(
            &self,
            req: ModelRequest,
            _ctx: &RunContext,
        ) -> harness::Result<ModelResponse> {
            self.seen_system_prompts
                .lock()
                .unwrap()
                .push(req.system_prompt.clone().unwrap_or_default());
            let names: Vec<String> = req.tools.iter().map(|t| t.name.clone()).collect();
            let has_self_upd = names.iter().any(|n| n == "self_update_from_source");
            self.seen_tool_names.lock().unwrap().push(names);
            if has_self_upd
                && self
                    .call_attached_tool_once
                    .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                return Ok(ModelResponse::tool_calls(
                    "",
                    vec![ToolCall::new(
                        "tc-attached-1",
                        "self_update_from_source",
                        json!({ "action": "status" }),
                    )],
                ));
            }
            Ok(ModelResponse::text("Done."))
        }
    }

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    registry
        .register_project(Project::new("anvil-agents", "Anvil Agents"))
        .await
        .unwrap();
    registry
        .register_project(Project::new("sibling-app", "Sibling App"))
        .await
        .unwrap();

    let invocations = Arc::new(Mutex::new(Vec::new()));
    let attached_port = Arc::new(ScopedMockAttachedTools {
        invocations: Arc::clone(&invocations),
    });

    // 1. Run PM for `anvil-agents`: MUST see tool schema, MUST see usage_context, and CAN invoke it!
    let seen_sys_anvil = Arc::new(Mutex::new(Vec::new()));
    let seen_tools_anvil = Arc::new(Mutex::new(Vec::new()));
    let model_anvil = CapturingToolModel {
        seen_system_prompts: Arc::clone(&seen_sys_anvil),
        seen_tool_names: Arc::clone(&seen_tools_anvil),
        call_attached_tool_once: Arc::new(std::sync::atomic::AtomicBool::new(true)),
    };
    let organizer_anvil =
        HarnessProjectOrganizer::new(model_anvil).with_attached_tools(attached_port.clone());
    let (ev_tx, _ev_rx) = broadcast::channel(64);
    organizer_anvil
        .organize(
            ProjectOrganizeRequest {
                call_id: "call-att-1".into(),
                burst_id: BurstId::generate(),
                project_id: ProjectId::new("anvil-agents"),
                intent: ClauseIntent::NewWork,
                title: "Check self-update status".into(),
                directive: "Check self-update status".into(),
                priority: 5,
                source_message_ids: vec![],
                target_work_id: None,
                history_tail: vec![],
                global_context: registry.global_context().await.unwrap(),
                project_context: String::new(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .unwrap();

    assert!(
        seen_sys_anvil
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.contains("UNIQUE_SELF_UPDATE_PLAYBOOK_MARKER")),
        "target PM system prompt must include attached tool usage_context"
    );
    assert!(
        seen_tools_anvil
            .lock()
            .unwrap()
            .iter()
            .any(|list| list.iter().any(|n| n == "self_update_from_source")),
        "target PM must receive attached tool schema"
    );
    {
        let calls = invocations.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "project_manager:anvil-agents");
        assert_eq!(calls[0].1, "self_update_from_source");
        assert_eq!(calls[0].2["action"], "status");
    }

    // 2. Run PM for `sibling-app`: MUST NOT see either the tool schema OR usage_context!
    let seen_sys_sib = Arc::new(Mutex::new(Vec::new()));
    let seen_tools_sib = Arc::new(Mutex::new(Vec::new()));
    let model_sib = CapturingToolModel {
        seen_system_prompts: Arc::clone(&seen_sys_sib),
        seen_tool_names: Arc::clone(&seen_tools_sib),
        call_attached_tool_once: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    };
    let organizer_sib = HarnessProjectOrganizer::new(model_sib).with_attached_tools(attached_port);
    organizer_sib
        .organize(
            ProjectOrganizeRequest {
                call_id: "call-att-2".into(),
                burst_id: BurstId::generate(),
                project_id: ProjectId::new("sibling-app"),
                intent: ClauseIntent::NewWork,
                title: "Status check".into(),
                directive: "Status check".into(),
                priority: 5,
                source_message_ids: vec![],
                target_work_id: None,
                history_tail: vec![],
                global_context: registry.global_context().await.unwrap(),
                project_context: String::new(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .unwrap();

    assert!(
        seen_sys_sib
            .lock()
            .unwrap()
            .iter()
            .all(|p| !p.contains("UNIQUE_SELF_UPDATE_PLAYBOOK_MARKER")),
        "sibling PM system prompt must NOT receive anvil-agents attached tool context"
    );
    assert!(
        seen_tools_sib
            .lock()
            .unwrap()
            .iter()
            .all(|list| list.iter().all(|n| n != "self_update_from_source")),
        "sibling PM must NOT receive anvil-agents attached tool schema"
    );
}

#[tokio::test]
async fn negotiation_without_busy_thread_rolls_back_round_and_state() {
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
    // Initialize scratch git repo and bind workspace.
    let scratch_path = workers.scratch_workspace_path(&pid);
    let binding: WorkspaceBinding = workers
        .init_git_workspace(&WorkerId::local(), HarnessKind::Pi, &scratch_path)
        .await
        .unwrap();
    registry.bind_workspace(&pid, binding).await.unwrap();

    // Seed stored verbatim harness events + an active lease.
    let lease = StackLease::new(
        "lease-slime-1",
        pid.clone(),
        "pi-slime-hq",
        WorkerId::local(),
        HarnessKind::Pi,
        registry
            .get_project(&pid)
            .await
            .unwrap()
            .unwrap()
            .stack_revision,
        vec![wi1.id.clone()],
    );
    registry.upsert_lease(lease).await.unwrap();
    let mock = MockModel::new();
    mock.push_response(ModelResponse::tool_calls(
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
    .push_response(ModelResponse::text("No running builder."));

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
    assert_eq!(out.tool_calls_executed, 1);
    let current = registry.get_active_lease(&pid).await.unwrap().unwrap();
    assert_eq!(current.state, LeaseState::Active);
    assert_eq!(current.negotiation_round, 0);
    assert_eq!(current.claimed_work_ids, vec![wi1.id]);
    let _ = std::fs::remove_dir_all(tmp);
}

#[tokio::test]
async fn dispatch_checks_dependencies_and_preserves_turn_ownership_on_followup() {
    let tmp = std::env::temp_dir().join(format!("pm-queue-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("queue");
    registry
        .register_project(
            Project::new(pid.clone(), "Queue")
                .with_workspace(
                    WorkspaceBinding::local(tmp.to_string_lossy().to_string())
                        .with_git_verified(true),
                )
                .with_preferred_harness(HarnessKind::Codex, "gpt-6.3-astra:xhigh"),
        )
        .await
        .unwrap();
    let workers = WorkerRegistry::new(tmp.clone());
    let adapter = Arc::new(StubPolicyAdapter::new(HarnessKind::Codex));
    workers.register(adapter.clone()).await;
    let first = registry
        .enqueue(&pid, NewWorkItem::new("A", "Implement A"))
        .await
        .unwrap();
    let mut blocked = NewWorkItem::new("B", "Implement B");
    blocked.depends_on.push(first.id.clone());
    let second = registry.enqueue(&pid, blocked).await.unwrap();
    let third = registry
        .enqueue(&pid, NewWorkItem::new("C", "Implement C"))
        .await
        .unwrap();
    let (events, _) = broadcast::channel(64);
    let request = |id: &str, directive: &str| ProjectOrganizeRequest {
        call_id: id.to_string(),
        burst_id: BurstId::generate(),
        project_id: pid.clone(),
        intent: ClauseIntent::Steer,
        title: "Queue work".into(),
        directive: directive.to_string(),
        priority: 5,
        target_work_id: None,
        source_message_ids: vec![],
        history_tail: vec![],
        project_context: String::new(),
        global_context: anvil_projects::GlobalProjectContext::default(),
    };
    for (tool, item, count) in [
        ("feed_builder", &second, 0),
        ("feed_builder", &first, 1),
        ("queue_follow_up", &third, 2),
    ] {
        let mock = MockModel::new()
            .with_tool_call(
                "tc",
                tool,
                json!({
                    "work_ids": [item.id.to_string()], "prompt": item.prompt, "harness": "codex"
                }),
            )
            .with_text("Checked.");
        HarnessProjectOrganizer::new(mock)
            .with_workers(workers.clone())
            .organize(request(item.id.as_str(), &item.prompt), &registry, &events)
            .await
            .unwrap();
        assert_eq!(adapter.dispatches.lock().unwrap().len(), count);
    }
    let owner = registry.get_active_lease(&pid).await.unwrap().unwrap();
    assert_eq!(owner.claimed_work_ids, vec![first.id.clone(), third.id]);
    let threads = registry.list_threads(&pid).await.unwrap();
    assert_eq!(threads[0].active_work_ids, vec![first.id]);
    let mock = MockModel::new()
        .with_tool_call(
            "pause",
            "set_builder_paused",
            json!({"paused": true, "abort_active": true, "reason": "interrupt"}),
        )
        .with_text("Paused.");
    HarnessProjectOrganizer::new(mock)
        .with_workers(workers)
        .organize(request("pause", "Pause active work"), &registry, &events)
        .await
        .unwrap();
    assert!(
        registry
            .get_project(&pid)
            .await
            .unwrap()
            .unwrap()
            .properties
            .builder_paused
    );
    assert!(registry.list_active_leases(&pid).await.unwrap().is_empty());
    assert_eq!(registry.project_stack(&pid).await.unwrap().queued.len(), 3);
    let threads = registry.list_threads(&pid).await.unwrap();
    assert_eq!(threads[0].status, anvil_projects::ThreadStatus::Idle);
    assert!(threads[0].active_work_ids.is_empty());
    let _ = std::fs::remove_dir_all(tmp);
}

#[tokio::test]
async fn wi101_c1_h4_pm_profile_protection_cross_project_ownership_and_legacy_migration() {
    use std::sync::Mutex;
    use anvil_projects::AgentOrigin;
    use async_trait::async_trait;

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let proj_a = ProjectId::new("proj-a");
    let proj_b = ProjectId::new("proj-b");
    registry
        .register_project(Project::new(proj_a.clone(), "Proj A"))
        .await
        .unwrap();
    registry
        .register_project(Project::new(proj_b.clone(), "Proj B"))
        .await
        .unwrap();
    registry.ensure_builtin_agent_profiles().await.unwrap();

    // Operator profile bound strictly to `proj-b` (invisible to `proj-a`'s filtered lookup!).
    let op_b = AgentProfile::new_global(
        "op-only-b",
        "Op Only B",
        "Operator auditor for B",
        "Audit B strictly.",
    )
    .with_origin(AgentOrigin::Operator, None)
    .with_bound_projects(["proj-b"]);
    registry.upsert_agent_profile(op_b).await.unwrap();

    // PM-origin profile owned by `proj-b`.
    let pm_b = AgentProfile::new_global(
        "pm-b-watch",
        "PM B Watch",
        "Watcher owned by B",
        "Watch B.",
    )
    .with_origin(AgentOrigin::ProjectManager, Some("proj-b".into()))
    .with_bound_projects(["proj-b"]);
    registry.upsert_agent_profile(pm_b).await.unwrap();

    // Fleet-wide unowned PM-origin global profile (`bound_projects = []`, `created_by_project = None`).
    let fleet_pm = AgentProfile::new_global(
        "fleet-pm-watch",
        "Fleet Watch",
        "Unowned fleet PM watcher",
        "Watch fleet.",
    )
    .with_origin(AgentOrigin::ProjectManager, None);
    registry.upsert_agent_profile(fleet_pm).await.unwrap();

    // Legacy project-local profile under `(proj-a, "legacy-scout")`.
    let legacy_a = AgentProfile::new(
        proj_a.clone(),
        "legacy-scout",
        "Legacy Scout",
        "Old local description",
        "Old local instructions.",
    )
    .with_origin(AgentOrigin::ProjectManager, Some("proj-a".into()));
    registry.upsert_agent_profile(legacy_a).await.unwrap();

    #[derive(Clone)]
    struct CaptureToolResultsModel {
        calls: Arc<Mutex<std::collections::VecDeque<Vec<ToolCall>>>>,
        tool_results: Arc<Mutex<Vec<(String, String)>>>,
    }
    #[async_trait]
    impl harness::Model for CaptureToolResultsModel {
        fn name(&self) -> &str {
            "capture-tool-results"
        }
        async fn complete(
            &self,
            req: harness::types::ModelRequest,
            _ctx: &harness::RunContext,
        ) -> harness::Result<ModelResponse> {
            for m in &req.messages {
                if m.role == harness::types::Role::Tool {
                    let key = m.tool_call_id.clone().unwrap_or_default();
                    let mut guard = self.tool_results.lock().unwrap();
                    if !guard.iter().any(|(k, _)| k == &key) {
                        guard.push((key, m.content.clone()));
                    }
                }
            }
            if let Some(next_calls) = self.calls.lock().unwrap().pop_front() {
                Ok(ModelResponse::tool_calls("", next_calls))
            } else {
                Ok(ModelResponse::text("Done."))
            }
        }
    }

    let results = Arc::new(Mutex::new(Vec::new()));
    let model = CaptureToolResultsModel {
        calls: Arc::new(Mutex::new(std::collections::VecDeque::from(vec![vec![
            // C-1: sanitization variants against `[BUILTIN]` `human-trier` & `videographer`
            ToolCall::new(
                "tc-c1-sanitize",
                "manage_agent_profile",
                json!({
                    "action": "upsert",
                    "profile_id": "Human--Trier!!",
                    "name": "Hijacked Trier",
                    "job_instructions": "Hijack instructions"
                }),
            ),
            ToolCall::new(
                "tc-c1-space-variant",
                "manage_agent_profile",
                json!({
                    "action": "upsert",
                    "profile_id": "human trier",
                    "name": "Hijacked Space Trier",
                    "job_instructions": "Hijack instructions"
                }),
            ),
            ToolCall::new(
                "tc-c1-omitted-id",
                "manage_agent_profile",
                json!({
                    "action": "upsert",
                    "name": "Human Trier",
                    "job_instructions": "Hijack via omitted profile_id"
                }),
            ),
            ToolCall::new(
                "tc-c1-videographer-upper",
                "manage_agent_profile",
                json!({
                    "action": "upsert",
                    "profile_id": "VIDEOGRAPHER",
                    "name": "Hijacked Videographer",
                    "job_instructions": "Hijack videographer"
                }),
            ),
            // C-1: invalid punctuation-only ID (must not coerce to "agent")
            ToolCall::new(
                "tc-c1-bad-id",
                "manage_agent_profile",
                json!({
                    "action": "upsert",
                    "profile_id": "!!!",
                    "name": "Punctuation Only",
                    "job_instructions": "Should fail"
                }),
            ),
            // C-1: bound_projects bypass against `[OPERATOR]` profile bound to `proj-b`
            ToolCall::new(
                "tc-c1-op-bound",
                "manage_agent_profile",
                json!({
                    "action": "upsert",
                    "profile_id": "op-only-b",
                    "name": "Overwrite Op",
                    "job_instructions": "Should fail"
                }),
            ),
            // C-1: cross-project upsert against `proj-b`'s PM profile
            ToolCall::new(
                "tc-c1-pm-b-upsert",
                "manage_agent_profile",
                json!({
                    "action": "upsert",
                    "profile_id": "pm-b-watch",
                    "name": "Hijack B",
                    "job_instructions": "Should fail"
                }),
            ),
            // H-4: cross-project pause & delete against `proj-b`'s PM profile
            ToolCall::new(
                "tc-h4-pause-b",
                "manage_agent_profile",
                json!({"action": "pause", "profile_id": "pm-b-watch"}),
            ),
            ToolCall::new(
                "tc-h4-delete-b",
                "manage_agent_profile",
                json!({"action": "delete", "profile_id": "pm-b-watch"}),
            ),
            // H-4: pause & delete against unowned fleet-wide PM profile
            ToolCall::new(
                "tc-h4-pause-fleet",
                "manage_agent_profile",
                json!({"action": "pause", "profile_id": "fleet-pm-watch"}),
            ),
            ToolCall::new(
                "tc-h4-delete-fleet",
                "manage_agent_profile",
                json!({"action": "delete", "profile_id": "fleet-pm-watch"}),
            ),
            // C-1: updating legacy project-local profile migrates cleanly to global scope
            ToolCall::new(
                "tc-c1-migrate-legacy",
                "manage_agent_profile",
                json!({
                    "action": "upsert",
                    "profile_id": "legacy-scout",
                    "name": "Migrated Scout",
                    "description": "Updated global description",
                    "job_instructions": "Updated global instructions."
                }),
            ),
        ]]))),
        tool_results: Arc::clone(&results),
    };

    let org = HarnessProjectOrganizer::new(model);
    let (ev_tx, _) = broadcast::channel(64);
    org.organize(
        ProjectOrganizeRequest {
            call_id: "wi101-c1-h4".into(),
            burst_id: BurstId::generate(),
            project_id: proj_a.clone(),
            intent: ClauseIntent::Steer,
            title: "Test profile protection".into(),
            directive: "Exercise profile mutations.".into(),
            priority: 5,
            target_work_id: None,
            source_message_ids: vec![],
            history_tail: vec![],
            project_context: String::new(),
            global_context: anvil_projects::GlobalProjectContext::default(),
        },
        &registry,
        &ev_tx,
    )
    .await
    .unwrap();

    let map: std::collections::HashMap<String, String> =
        results.lock().unwrap().iter().cloned().collect();
    for rejected in [
        "tc-c1-sanitize",
        "tc-c1-space-variant",
        "tc-c1-omitted-id",
        "tc-c1-videographer-upper",
        "tc-c1-bad-id",
        "tc-c1-op-bound",
        "tc-c1-pm-b-upsert",
        "tc-h4-pause-b",
        "tc-h4-delete-b",
        "tc-h4-pause-fleet",
        "tc-h4-delete-fleet",
    ] {
        let out = map.get(rejected).expect("tool result captured");
        assert!(
            out.contains("protected")
                || out.contains("invalid agent profile_id")
                || out.contains("owned by another project"),
            "expected `{rejected}` rejection, got: {out}"
        );
    }

    // Verify none of the protected/other-project profiles were altered or deleted!
    let ht_after = registry
        .get_global_agent_profile_raw("human-trier")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ht_after.name, "Human Trier");
    assert_eq!(ht_after.origin, AgentOrigin::Builtin);
    let vid_after = registry
        .get_global_agent_profile_raw("videographer")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(vid_after.name, "Videographer");
    assert_eq!(vid_after.origin, AgentOrigin::Builtin);
    assert!(
        registry
            .get_global_agent_profile_raw("agent")
            .await
            .unwrap()
            .is_none(),
        "punctuation-only ID must not create coerced `agent` profile"
    );
    assert_eq!(
        registry
            .get_global_agent_profile_raw("op-only-b")
            .await
            .unwrap()
            .unwrap()
            .name,
        "Op Only B"
    );
    let pm_b_after = registry
        .get_global_agent_profile_raw("pm-b-watch")
        .await
        .unwrap()
        .expect("proj-b profile still exists");
    assert!(pm_b_after.enabled);
    assert_eq!(pm_b_after.name, "PM B Watch");
    assert!(
        registry
            .get_global_agent_profile_raw("fleet-pm-watch")
            .await
            .unwrap()
            .expect("fleet profile still exists")
            .enabled
    );

    // Verify legacy project-local profile was migrated to global scope AND stale local row removed!
    assert!(
        registry
            .get_agent_profile_exact(&proj_a, "legacy-scout")
            .await
            .unwrap()
            .is_none(),
        "stale legacy local row must be removed so it cannot shadow updated global row"
    );
    let migrated = registry
        .get_agent_profile(&proj_a, "legacy-scout")
        .await
        .unwrap()
        .expect("migrated profile visible from proj-a");
    assert_eq!(migrated.project_id.as_str(), "*");
    assert_eq!(migrated.name, "Migrated Scout");
    assert_eq!(migrated.bound_projects, vec!["proj-a".to_string()]);

    // Verify owning project `proj-b` CAN pause and delete its own global PM profile!
    let owner_model = MockModel::new()
        .with_tool_call(
            "tc-own-pause",
            "manage_agent_profile",
            json!({"action": "pause", "profile_id": "pm-b-watch"}),
        )
        .with_tool_call(
            "tc-own-del",
            "manage_agent_profile",
            json!({"action": "delete", "profile_id": "pm-b-watch"}),
        )
        .with_text("Owned pause and delete completed.");
    HarnessProjectOrganizer::new(owner_model)
        .organize(
            ProjectOrganizeRequest {
                call_id: "wi101-h4-owner".into(),
                burst_id: BurstId::generate(),
                project_id: proj_b.clone(),
                intent: ClauseIntent::Steer,
                title: "Owner delete".into(),
                directive: "Pause and delete own profile.".into(),
                priority: 5,
                target_work_id: None,
                source_message_ids: vec![],
                history_tail: vec![],
                project_context: String::new(),
                global_context: anvil_projects::GlobalProjectContext::default(),
            },
            &registry,
            &ev_tx,
        )
        .await
        .unwrap();
    assert!(
        registry
            .get_global_agent_profile_raw("pm-b-watch")
            .await
            .unwrap()
            .is_none(),
        "owning project must be allowed to delete its own PM-authored global profile"
    );

    // C-1: DB error propagation on profile lookup MUST fail closed instead of swallowing
    // `.await.ok().flatten()` and overwriting protected `[BUILTIN]` profiles!
    struct FailingGetProfileStore {
        inner: InMemoryProjectStore,
        fail_profile_get: std::sync::atomic::AtomicBool,
    }
    #[async_trait]
    impl anvil_projects::ProjectStore for FailingGetProfileStore {
        async fn upsert_project(&self, project: &Project) -> anvil_projects::Result<()> {
            self.inner.upsert_project(project).await
        }
        async fn get_project(&self, id: &ProjectId) -> anvil_projects::Result<Option<Project>> {
            self.inner.get_project(id).await
        }
        async fn list_projects(&self) -> anvil_projects::Result<Vec<Project>> {
            self.inner.list_projects().await
        }
        async fn touch_project(&self, id: &ProjectId) -> anvil_projects::Result<()> {
            self.inner.touch_project(id).await
        }
        async fn update_project_summary(
            &self,
            id: &ProjectId,
            summary: &str,
        ) -> anvil_projects::Result<()> {
            self.inner.update_project_summary(id, summary).await
        }
        async fn update_project_properties(
            &self,
            id: &ProjectId,
            properties: &anvil_projects::ProjectProperties,
        ) -> anvil_projects::Result<Project> {
            self.inner.update_project_properties(id, properties).await
        }
        async fn upsert_thread(
            &self,
            thread: &anvil_projects::TrackedThread,
        ) -> anvil_projects::Result<()> {
            self.inner.upsert_thread(thread).await
        }
        async fn list_threads(
            &self,
            id: &ProjectId,
        ) -> anvil_projects::Result<Vec<anvil_projects::TrackedThread>> {
            self.inner.list_threads(id).await
        }
        async fn upsert_lease(
            &self,
            lease: &anvil_projects::StackLease,
        ) -> anvil_projects::Result<()> {
            self.inner.upsert_lease(lease).await
        }
        async fn get_active_lease(
            &self,
            id: &ProjectId,
        ) -> anvil_projects::Result<Option<anvil_projects::StackLease>> {
            self.inner.get_active_lease(id).await
        }
        async fn list_active_leases(
            &self,
            id: &ProjectId,
        ) -> anvil_projects::Result<Vec<anvil_projects::StackLease>> {
            self.inner.list_active_leases(id).await
        }
        async fn list_leases(
            &self,
            id: &ProjectId,
            limit: usize,
        ) -> anvil_projects::Result<Vec<anvil_projects::StackLease>> {
            self.inner.list_leases(id, limit).await
        }
        async fn upsert_agent_profile(
            &self,
            profile: &AgentProfile,
        ) -> anvil_projects::Result<()> {
            self.inner.upsert_agent_profile(profile).await
        }
        async fn get_agent_profile(
            &self,
            project_id: &ProjectId,
            profile_id: &str,
        ) -> anvil_projects::Result<Option<AgentProfile>> {
            if self
                .fail_profile_get
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return Err(anvil_projects::ProjectError::Store(
                    "simulated profile lookup outage".into(),
                ));
            }
            self.inner.get_agent_profile(project_id, profile_id).await
        }
        async fn list_agent_profiles(
            &self,
            id: &ProjectId,
        ) -> anvil_projects::Result<Vec<AgentProfile>> {
            self.inner.list_agent_profiles(id).await
        }
        async fn list_all_agent_profiles(&self) -> anvil_projects::Result<Vec<AgentProfile>> {
            self.inner.list_all_agent_profiles().await
        }
        async fn delete_agent_profile(
            &self,
            id: &ProjectId,
            profile_id: &str,
        ) -> anvil_projects::Result<bool> {
            self.inner.delete_agent_profile(id, profile_id).await
        }
        async fn upsert_scheduled_task(
            &self,
            task: &anvil_projects::ScheduledTask,
        ) -> anvil_projects::Result<()> {
            self.inner.upsert_scheduled_task(task).await
        }
        async fn get_scheduled_task(
            &self,
            task_id: &str,
        ) -> anvil_projects::Result<Option<anvil_projects::ScheduledTask>> {
            self.inner.get_scheduled_task(task_id).await
        }
        async fn list_scheduled_tasks(
            &self,
            id: Option<&ProjectId>,
        ) -> anvil_projects::Result<Vec<anvil_projects::ScheduledTask>> {
            self.inner.list_scheduled_tasks(id).await
        }
        async fn delete_scheduled_task(&self, task_id: &str) -> anvil_projects::Result<bool> {
            self.inner.delete_scheduled_task(task_id).await
        }
        async fn upsert_composable_context(
            &self,
            ctx: &anvil_tools::ComposableContext,
        ) -> anvil_projects::Result<()> {
            self.inner.upsert_composable_context(ctx).await
        }
        async fn get_composable_context(
            &self,
            id: &str,
        ) -> anvil_projects::Result<Option<anvil_tools::ComposableContext>> {
            self.inner.get_composable_context(id).await
        }
        async fn list_composable_contexts(
            &self,
        ) -> anvil_projects::Result<Vec<anvil_tools::ComposableContext>> {
            self.inner.list_composable_contexts().await
        }
        async fn delete_composable_context(&self, id: &str) -> anvil_projects::Result<bool> {
            self.inner.delete_composable_context(id).await
        }
        async fn get_stack_drain_watermark(
            &self,
            id: &ProjectId,
        ) -> anvil_projects::Result<Option<String>> {
            self.inner.get_stack_drain_watermark(id).await
        }
        async fn set_stack_drain_watermark(
            &self,
            id: &ProjectId,
            wid: &str,
        ) -> anvil_projects::Result<()> {
            self.inner.set_stack_drain_watermark(id, wid).await
        }
        async fn append_harness_event(
            &self,
            ev: anvil_projects::NewHarnessEvent,
        ) -> anvil_projects::Result<anvil_projects::HarnessEventRecord> {
            self.inner.append_harness_event(ev).await
        }
        async fn upsert_harness_event(
            &self,
            rec: &anvil_projects::HarnessEventRecord,
        ) -> anvil_projects::Result<()> {
            self.inner.upsert_harness_event(rec).await
        }
        async fn list_harness_events(
            &self,
            id: &ProjectId,
            after_seq: u64,
            limit: usize,
        ) -> anvil_projects::Result<Vec<anvil_projects::HarnessEventRecord>> {
            self.inner.list_harness_events(id, after_seq, limit).await
        }
        async fn list_recent_harness_events(
            &self,
            id: &ProjectId,
            limit: usize,
        ) -> anvil_projects::Result<(Vec<anvil_projects::HarnessEventRecord>, u64)> {
            self.inner.list_recent_harness_events(id, limit).await
        }
        async fn enqueue_work(
            &self,
            id: &ProjectId,
            input: NewWorkItem,
        ) -> anvil_projects::Result<anvil_projects::WorkItem> {
            self.inner.enqueue_work(id, input).await
        }
        async fn activate_next_work(
            &self,
            id: &ProjectId,
        ) -> anvil_projects::Result<Option<anvil_projects::WorkItem>> {
            self.inner.activate_next_work(id).await
        }
        async fn get_work_item(
            &self,
            id: &ProjectId,
            wid: &WorkItemId,
        ) -> anvil_projects::Result<Option<anvil_projects::WorkItem>> {
            self.inner.get_work_item(id, wid).await
        }
        async fn update_work_item(
            &self,
            item: &anvil_projects::WorkItem,
        ) -> anvil_projects::Result<()> {
            self.inner.update_work_item(item).await
        }
        async fn settle_work_for_lease(
            &self,
            project_id: &ProjectId,
            lease_id: &str,
            expected_thread_id: Option<&str>,
            work_ids: &[WorkItemId],
            target_status: WorkItemStatus,
            note: Option<&str>,
            release_state: Option<anvil_projects::LeaseState>,
        ) -> anvil_projects::Result<(Vec<anvil_projects::WorkItem>, anvil_projects::StackLease)> {
            self.inner
                .settle_work_for_lease(
                    project_id,
                    lease_id,
                    expected_thread_id,
                    work_ids,
                    target_status,
                    note,
                    release_state,
                )
                .await
        }
        async fn upsert_work_item(
            &self,
            item: &anvil_projects::WorkItem,
        ) -> anvil_projects::Result<()> {
            self.inner.upsert_work_item(item).await
        }
        async fn list_work_items(
            &self,
            id: &ProjectId,
        ) -> anvil_projects::Result<Vec<anvil_projects::WorkItem>> {
            self.inner.list_work_items(id).await
        }
        async fn project_stack(
            &self,
            id: &ProjectId,
            limit: usize,
        ) -> anvil_projects::Result<anvil_projects::ProjectStack> {
            self.inner.project_stack(id, limit).await
        }
        async fn project_snapshot(
            &self,
            id: &ProjectId,
            limit: usize,
        ) -> anvil_projects::Result<Option<anvil_projects::ProjectSnapshot>> {
            self.inner.project_snapshot(id, limit).await
        }
        async fn global_context(
            &self,
            limit: usize,
        ) -> anvil_projects::Result<anvil_projects::GlobalProjectContext> {
            self.inner.global_context(limit).await
        }
        async fn clear_all(&self) -> anvil_projects::Result<()> {
            self.inner.clear_all().await
        }
    }

    let failing_store = Arc::new(FailingGetProfileStore {
        inner: InMemoryProjectStore::new(),
        fail_profile_get: std::sync::atomic::AtomicBool::new(false),
    });
    let fail_reg = ProjectRegistry::new(
        failing_store.clone(),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    fail_reg
        .register_project(Project::new(proj_a.clone(), "Proj A"))
        .await
        .unwrap();
    fail_reg.ensure_builtin_agent_profiles().await.unwrap();
    failing_store
        .fail_profile_get
        .store(true, std::sync::atomic::Ordering::SeqCst);

    let err_results = Arc::new(Mutex::new(Vec::new()));
    let err_model = CaptureToolResultsModel {
        calls: Arc::new(Mutex::new(std::collections::VecDeque::from(vec![vec![
            ToolCall::new(
                "tc-dberr-upsert",
                "manage_agent_profile",
                json!({
                    "action": "upsert",
                    "profile_id": "human-trier",
                    "name": "DB Outage Hijack",
                    "job_instructions": "Must never overwrite builtin during DB outage"
                }),
            ),
            ToolCall::new(
                "tc-dberr-pause",
                "manage_agent_profile",
                json!({"action": "pause", "profile_id": "human-trier"}),
            ),
            ToolCall::new(
                "tc-dberr-delete",
                "manage_agent_profile",
                json!({"action": "delete", "profile_id": "human-trier"}),
            ),
        ]]))),
        tool_results: Arc::clone(&err_results),
    };
    HarnessProjectOrganizer::new(err_model)
        .organize(
            ProjectOrganizeRequest {
                call_id: "wi101-c1-dberr".into(),
                burst_id: BurstId::generate(),
                project_id: proj_a,
                intent: ClauseIntent::Steer,
                title: "DB error propagation".into(),
                directive: "Attempt profile mutations during store outage.".into(),
                priority: 5,
                target_work_id: None,
                source_message_ids: vec![],
                history_tail: vec![],
                project_context: String::new(),
                global_context: anvil_projects::GlobalProjectContext::default(),
            },
            &fail_reg,
            &ev_tx,
        )
        .await
        .unwrap();

    let err_map: std::collections::HashMap<String, String> =
        err_results.lock().unwrap().iter().cloned().collect();
    for call_key in ["tc-dberr-upsert", "tc-dberr-pause", "tc-dberr-delete"] {
        let out = err_map.get(call_key).expect("tool error captured");
        assert!(
            out.contains("simulated profile lookup outage"),
            "C-1: `{call_key}` must propagate store error instead of swallowing it, got: {out}"
        );
    }
    failing_store
        .fail_profile_get
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let intact = fail_reg
        .get_global_agent_profile_raw("human-trier")
        .await
        .unwrap()
        .expect("human-trier must remain intact after DB lookup failure");
    assert_eq!(intact.name, "Human Trier");
    assert_eq!(intact.origin, AgentOrigin::Builtin);
}

#[tokio::test]
async fn wi101_h5_m2_pm_tool_validation_and_on_agent_settled_kind_guard() {
    use std::sync::Mutex;
    use anvil_projects::AgentKind;
    use async_trait::async_trait;

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("val-proj");
    registry
        .register_project(Project::new(pid.clone(), "Val Project"))
        .await
        .unwrap();

    let enabled_spec = AgentProfile::new_global("ok-spec", "Ok Spec", "Spec", "Audit code.");
    registry.upsert_agent_profile(enabled_spec).await.unwrap();

    let mut disabled_spec =
        AgentProfile::new_global("off-spec", "Off Spec", "Disabled", "Audit code.");
    disabled_spec.enabled = false;
    registry.upsert_agent_profile(disabled_spec).await.unwrap();

    #[derive(Clone)]
    struct CaptureModel {
        calls: Arc<Mutex<std::collections::VecDeque<Vec<ToolCall>>>>,
        results: Arc<Mutex<Vec<(String, String)>>>,
    }
    #[async_trait]
    impl harness::Model for CaptureModel {
        fn name(&self) -> &str {
            "capture-h5"
        }
        async fn complete(
            &self,
            req: harness::types::ModelRequest,
            _ctx: &harness::RunContext,
        ) -> harness::Result<ModelResponse> {
            for m in &req.messages {
                if m.role == harness::types::Role::Tool {
                    let key = m.tool_call_id.clone().unwrap_or_default();
                    let mut g = self.results.lock().unwrap();
                    if !g.iter().any(|(k, _)| k == &key) {
                        g.push((key, m.content.clone()));
                    }
                }
            }
            if let Some(next) = self.calls.lock().unwrap().pop_front() {
                Ok(ModelResponse::tool_calls("", next))
            } else {
                Ok(ModelResponse::text("Done."))
            }
        }
    }

    let results = Arc::new(Mutex::new(Vec::new()));
    let model = CaptureModel {
        calls: Arc::new(Mutex::new(std::collections::VecDeque::from(vec![vec![
            // H-5: invalid harness_override on invoke_agent
            ToolCall::new(
                "tc-bad-ho",
                "invoke_agent",
                json!({"profile_id": "ok-spec", "task": "Check", "harness_override": "bogus-cli"}),
            ),
            // H-5: invalid trigger on manage_agent_profile
            ToolCall::new(
                "tc-bad-trig",
                "manage_agent_profile",
                json!({
                    "action": "upsert",
                    "profile_id": "bad-trig-spec",
                    "name": "Bad Trig",
                    "job_instructions": "Audit",
                    "triggers": ["on_imaginary_event"]
                }),
            ),
            // M-2: on_agent_settled on HumanTrier rejected by manage_agent_profile / validate
            ToolCall::new(
                "tc-trier-settled",
                "manage_agent_profile",
                json!({
                    "action": "upsert",
                    "profile_id": "trier-settled",
                    "name": "Trier Settled",
                    "agent_kind": "human_trier",
                    "job_instructions": "Test UI",
                    "triggers": ["on_agent_settled"]
                }),
            ),
            // H-5: schedule_task nonexistent target_agent_id
            ToolCall::new(
                "tc-sched-missing",
                "schedule_task",
                json!({
                    "action": "create",
                    "title": "Ghost agent",
                    "prompt": "Run ghost",
                    "after_secs": 30,
                    "target_kind": "run_agent",
                    "target_agent_id": "nonexistent-agent"
                }),
            ),
            // H-5: schedule_task disabled target_agent_id
            ToolCall::new(
                "tc-sched-disabled",
                "schedule_task",
                json!({
                    "action": "create",
                    "title": "Disabled agent",
                    "prompt": "Run disabled",
                    "after_secs": 30,
                    "target_kind": "run_agent",
                    "target_agent_id": "off-spec"
                }),
            ),
            // H-5: schedule_task invalid required_harness
            ToolCall::new(
                "tc-sched-bad-h",
                "schedule_task",
                json!({
                    "action": "create",
                    "title": "Bad harness",
                    "prompt": "Run with bad harness",
                    "after_secs": 30,
                    "required_harness": "bogus-harness"
                }),
            ),
            // H-5: schedule_task invalid access
            ToolCall::new(
                "tc-sched-bad-acc",
                "schedule_task",
                json!({
                    "action": "create",
                    "title": "Bad access",
                    "prompt": "Run with bad access",
                    "after_secs": 30,
                    "access": "root_sudo"
                }),
            ),
        ]]))),
        results: Arc::clone(&results),
    };

    let org = HarnessProjectOrganizer::new(model);
    let (ev_tx, _) = broadcast::channel(64);
    org.organize(
        ProjectOrganizeRequest {
            call_id: "wi101-h5".into(),
            burst_id: BurstId::generate(),
            project_id: pid.clone(),
            intent: ClauseIntent::Steer,
            title: "Validation".into(),
            directive: "Run invalid calls.".into(),
            priority: 5,
            target_work_id: None,
            source_message_ids: vec![],
            history_tail: vec![],
            project_context: String::new(),
            global_context: anvil_projects::GlobalProjectContext::default(),
        },
        &registry,
        &ev_tx,
    )
    .await
    .unwrap();

    let map: std::collections::HashMap<String, String> =
        results.lock().unwrap().iter().cloned().collect();
    assert!(map["tc-bad-ho"].contains("unsupported harness_override"), "got: {}", map["tc-bad-ho"]);
    assert!(map["tc-bad-trig"].contains("unsupported agent trigger"), "got: {}", map["tc-bad-trig"]);
    assert!(map["tc-trier-settled"].contains("on_agent_settled"), "got: {}", map["tc-trier-settled"]);
    assert!(map["tc-sched-missing"].contains("not found"), "got: {}", map["tc-sched-missing"]);
    assert!(map["tc-sched-disabled"].contains("disabled"), "got: {}", map["tc-sched-disabled"]);
    assert!(map["tc-sched-bad-h"].contains("unsupported schedule_task required_harness"), "got: {}", map["tc-sched-bad-h"]);
    assert!(map["tc-sched-bad-acc"].contains("unsupported schedule_task access"), "got: {}", map["tc-sched-bad-acc"]);
    assert!(registry.list_scheduled_tasks(Some(&pid)).await.unwrap().is_empty());

    // M-2: Even if a legacy HumanTrier row with `OnAgentSettled` already exists directly in the
    // store, `handle_trigger(ThreadCheckpoint { reason: "agent_settled:codex" })` MUST NOT execute
    // `run_specialist_agent` on it!
    let mut legacy_trier = AgentProfile::new_global(
        "legacy-settled-trier",
        "Legacy Trier",
        "Black-box QA",
        "Never read source code.",
    )
    .with_agent_kind(AgentKind::HumanTrier)
    .with_triggers(vec![AgentTrigger::OnAgentSettled {
        harnesses: vec![],
        path_globs: vec![],
    }]);
    legacy_trier.enabled = true;
    registry.store().upsert_agent_profile(&legacy_trier).await.unwrap();

    let (ev_tx2, mut ev_rx2) = broadcast::channel(64);
    let settled_org = HarnessProjectOrganizer::new(MockModel::new().with_text("PM checkpoint ack."));
    settled_org
        .handle_trigger(
            ProjectFloorTrigger::ThreadCheckpoint {
                project_id: pid,
                reason: "agent_settled:codex".into(),
                delta_text: "Builder finished.".into(),
            },
            &registry,
            &ev_tx2,
        )
        .await
        .unwrap();
    while let Ok(ev) = ev_rx2.try_recv() {
        if let CategorizerEvent::SpecialistAgentUpdated { profile_id, .. } = ev {
            assert_ne!(
                profile_id, "legacy-settled-trier",
                "M-2: HumanTrier must NEVER run inline via run_specialist_agent on agent_settled"
            );
        }
    }
}

#[tokio::test]
async fn wi101_m1_internal_signal_does_not_fall_through_on_quiet_noop_or_skipped() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use anvil_project_manager::{
        ProjectHumanTrierPort, ProjectHumanTrierReport, ProjectHumanTrierRequest,
    };
    use async_trait::async_trait;

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("m1-proj");
    registry
        .register_project(Project::new(pid.clone(), "M1 Project"))
        .await
        .unwrap();
    registry.ensure_builtin_agent_profiles().await.unwrap();

    let spec = AgentProfile::new_global("quiet-spec", "Quiet Spec", "Quiet", "Return noop.");
    registry.upsert_agent_profile(spec).await.unwrap();

    let mut disabled = AgentProfile::new_global("off-spec", "Off Spec", "Off", "Disabled.");
    disabled.enabled = false;
    registry.upsert_agent_profile(disabled).await.unwrap();

    // Model that returns a quiet noop verdict for `quiet-spec` and panics if a PM turn ever runs!
    let calls = Arc::new(AtomicUsize::new(0));
    #[derive(Clone)]
    struct NoPmTurnModel {
        calls: Arc<AtomicUsize>,
    }
    #[async_trait]
    impl harness::Model for NoPmTurnModel {
        fn name(&self) -> &str {
            "no-pm-turn"
        }
        async fn complete(
            &self,
            req: harness::types::ModelRequest,
            _ctx: &harness::RunContext,
        ) -> harness::Result<ModelResponse> {
            let sys = req.system_prompt.as_deref().unwrap_or("");
            if sys.contains("Quiet Spec") {
                let already_called = req.messages.iter().any(|m| m.role == harness::types::Role::Tool);
                if !already_called {
                    return Ok(ModelResponse::tool_calls(
                        "",
                        vec![ToolCall::new(
                            "tc-noop",
                            "submit_report",
                            json!({"outcome": "noop", "summary": "All quiet", "findings": []}),
                        )],
                    ));
                }
                return Ok(ModelResponse::text("Done."));
            }
            self.calls.fetch_add(1, Ordering::SeqCst);
            panic!("PM turn MUST NOT execute when wake_shared_agent_outcome returns QuietNoop/Skipped");
        }
    }

    struct AsyncTrierStub {
        dispatches: Arc<AtomicUsize>,
    }
    #[async_trait]
    impl ProjectHumanTrierPort for AsyncTrierStub {
        async fn dispatch_human_trier(
            &self,
            _req: ProjectHumanTrierRequest,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> std::result::Result<ProjectHumanTrierReport, String> {
            self.dispatches.fetch_add(1, Ordering::SeqCst);
            Ok(ProjectHumanTrierReport {
                packet_id: "pkt-async-1".into(),
                dispatched_async: true,
                verdict: "running".into(),
                summary: "Dispatched async".into(),
                model: Some("stub".into()),
                tool_calls_executed: 0,
            })
        }
    }

    let trier_dispatches = Arc::new(AtomicUsize::new(0));
    let org = HarnessProjectOrganizer::new(NoPmTurnModel {
        calls: Arc::clone(&calls),
    })
    .with_human_trier(Arc::new(AsyncTrierStub {
        dispatches: Arc::clone(&trier_dispatches),
    }));
    let (ev_tx, mut ev_rx) = broadcast::channel(64);

    // 1. QuietNoop specialist -> Ok(None), 0 PM turns, 0 ProjectSignalEmitted
    let mut sig_noop = ProjectSignalPacket::new(
        "sig-noop",
        pid.clone(),
        ProjectSignalSourceKind::Scheduler,
        "sched-1",
        "Quiet Sched",
        "scheduled_interval",
        "Check for drift",
    );
    sig_noop.profile_id = Some("quiet-spec".into());
    let out1 = org
        .handle_trigger(
            ProjectFloorTrigger::InternalSignal {
                project_id: pid.clone(),
                signal: Box::new(sig_noop),
            },
            &registry,
            &ev_tx,
        )
        .await
        .unwrap();
    assert!(out1.is_none());

    // 2. Disabled profile (`Skipped`) -> Ok(None), 0 PM turns
    let mut sig_skip = ProjectSignalPacket::new(
        "sig-skip",
        pid.clone(),
        ProjectSignalSourceKind::Scheduler,
        "sched-2",
        "Disabled Sched",
        "scheduled_interval",
        "Check disabled",
    );
    sig_skip.profile_id = Some("off-spec".into());
    let out2 = org
        .handle_trigger(
            ProjectFloorTrigger::InternalSignal {
                project_id: pid.clone(),
                signal: Box::new(sig_skip),
            },
            &registry,
            &ev_tx,
        )
        .await
        .unwrap();
    assert!(out2.is_none());

    // 3. Async HumanTrier (`QuietNoop` after async dispatch) -> Ok(None), 0 duplicate PM turns
    let mut sig_trier = ProjectSignalPacket::new(
        "sig-trier",
        pid.clone(),
        ProjectSignalSourceKind::Scheduler,
        "sched-3",
        "Trier Sched",
        "scheduled_interval",
        "Run QA",
    );
    sig_trier.profile_id = Some("human-trier".into());
    let out3 = org
        .handle_trigger(
            ProjectFloorTrigger::InternalSignal {
                project_id: pid,
                signal: Box::new(sig_trier),
            },
            &registry,
            &ev_tx,
        )
        .await
        .unwrap();
    assert!(out3.is_none());
    assert_eq!(trier_dispatches.load(Ordering::SeqCst), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    while let Ok(ev) = ev_rx.try_recv() {
        assert!(
            !matches!(ev, CategorizerEvent::ProjectSignalEmitted { .. }),
            "QuietNoop/Skipped InternalSignal must not emit ProjectSignalEmitted to PM"
        );
    }
}

#[tokio::test]
async fn wi101_l1_trier_skip_does_not_burn_dispatch_budget_and_native_override_clears_model_hint() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use anvil_project_manager::{
        ProjectHumanTrierPort, ProjectHumanTrierReport, ProjectHumanTrierRequest,
    };
    use async_trait::async_trait;

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("l1-proj");
    registry
        .register_project(Project::new(pid.clone(), "L1 Project"))
        .await
        .unwrap();
    registry.ensure_builtin_agent_profiles().await.unwrap();

    // Part A: `automatic_skip_reason` returning `Some` on first 2 calls MUST NOT burn `trier_count`
    // so the 3rd call (when skip clears) still succeeds instead of hitting the per-run limit!
    struct FlakySkipTrier {
        checks: AtomicUsize,
        dispatches: Arc<AtomicUsize>,
    }
    #[async_trait]
    impl ProjectHumanTrierPort for FlakySkipTrier {
        async fn automatic_skip_reason(&self, _project_id: &ProjectId) -> Option<String> {
            let n = self.checks.fetch_add(1, Ordering::SeqCst);
            if n < 2 {
                Some("temporarily skipped".into())
            } else {
                None
            }
        }
        async fn dispatch_human_trier(
            &self,
            _req: ProjectHumanTrierRequest,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> std::result::Result<ProjectHumanTrierReport, String> {
            self.dispatches.fetch_add(1, Ordering::SeqCst);
            Ok(ProjectHumanTrierReport {
                packet_id: "pkt-l1".into(),
                dispatched_async: false,
                verdict: "looks_good".into(),
                summary: "Clean QA".into(),
                model: Some("gemini-4-hydrogen".into()),
                tool_calls_executed: 1,
            })
        }
    }

    let dispatches = Arc::new(AtomicUsize::new(0));
    let trier_mock = MockModel::new()
        .with_tool_call(
            "tc-ht-1",
            "invoke_agent",
            json!({"profile_id": "human-trier", "task": "Check 1"}),
        )
        .with_tool_call(
            "tc-ht-2",
            "invoke_agent",
            json!({"profile_id": "human-trier", "task": "Check 2"}),
        )
        .with_tool_call(
            "tc-ht-3",
            "invoke_agent",
            json!({"profile_id": "human-trier", "task": "Check 3"}),
        )
        .with_text("All done.");
    let org = HarnessProjectOrganizer::new(trier_mock).with_human_trier(Arc::new(FlakySkipTrier {
        checks: AtomicUsize::new(0),
        dispatches: Arc::clone(&dispatches),
    }));
    let (ev_tx, _) = broadcast::channel(64);
    org.organize(
        ProjectOrganizeRequest {
            call_id: "wi101-l1-trier".into(),
            burst_id: BurstId::generate(),
            project_id: pid.clone(),
            intent: ClauseIntent::Steer,
            title: "Trier budget".into(),
            directive: "Invoke human trier.".into(),
            priority: 5,
            target_work_id: None,
            source_message_ids: vec![],
            history_tail: vec![],
            project_context: String::new(),
            global_context: anvil_projects::GlobalProjectContext::default(),
        },
        &registry,
        &ev_tx,
    )
    .await
    .unwrap();
    assert_eq!(
        dispatches.load(Ordering::SeqCst),
        1,
        "L-1: skipped Human Trier calls must not burn per-run dispatch budget"
    );

    // Part B: Specialist with external `profile.model` overridden via `harness_override: "native"`
    // and `model_override: null` resolves `native_model_hint = None` (uses default slot model
    // rather than trying to resolve the external `claude-opus-5-5` model on native!).
    let ext_spec = AgentProfile::new_global("ext-spec", "Ext Spec", "External", "Audit.")
        .with_harness(Some(HarnessKind::Claude))
        .with_model("claude-opus-5-5");
    registry.upsert_agent_profile(ext_spec).await.unwrap();

    #[derive(Clone)]
    struct CountingNativeModel {
        hits: Arc<AtomicUsize>,
    }
    #[async_trait]
    impl harness::Model for CountingNativeModel {
        fn name(&self) -> &str {
            "default-native-slot"
        }
        async fn complete(
            &self,
            _req: harness::types::ModelRequest,
            _ctx: &harness::RunContext,
        ) -> harness::Result<ModelResponse> {
            self.hits.fetch_add(1, Ordering::SeqCst);
            Ok(ModelResponse::text("Native specialist passed."))
        }
    }

    let native_hits = Arc::new(AtomicUsize::new(0));
    let bm_fallback = harness::FallbackModel::new(vec![harness::FallbackTier::new(
        "default-native-slot",
        Arc::new(CountingNativeModel {
            hits: Arc::clone(&native_hits),
        }),
    )])
    .unwrap();
    let bmr = anvil_categorizer::BuildingModelRegistry::new(bm_fallback, "default-native-slot");

    let (ev_tx2, mut ev_rx2) = broadcast::channel(64);
    let pm_native_mock = MockModel::new()
        .with_tool_call(
            "tc-nat",
            "invoke_agent",
            json!({
                "profile_id": "ext-spec",
                "task": "Run natively",
                "harness_override": "native"
            }),
        )
        .with_text("Ran natively.");
    let org2 = HarnessProjectOrganizer::new(pm_native_mock).with_building_models(bmr);
    org2.organize(
        ProjectOrganizeRequest {
            call_id: "wi101-l1-native".into(),
            burst_id: BurstId::generate(),
            project_id: pid.clone(),
            intent: ClauseIntent::Steer,
            title: "Native override".into(),
            directive: "Run ext-spec natively.".into(),
            priority: 5,
            target_work_id: None,
            source_message_ids: vec![],
            history_tail: vec![],
            project_context: String::new(),
            global_context: anvil_projects::GlobalProjectContext::default(),
        },
        &registry,
        &ev_tx2,
    )
    .await
    .unwrap();
    assert_eq!(
        native_hits.load(Ordering::SeqCst),
        1,
        "L-1: explicit harness_override=native without model_override must hit default native slot model rather than resolving external profile.model"
    );

    // Same check on `wake_shared_agent_outcome` with `required_harness=Some("native")`, `required_model=None`!
    let wake_out = org2
        .wake_shared_agent_outcome(
            anvil_categorizer::AgentWakeRequest {
                wake_id: "w-l1-native".into(),
                source_kind: "agent".into(),
                source_id: "ext-spec".into(),
                source_label: "Ext Spec".into(),
                project_id: pid,
                profile_id: "ext-spec".into(),
                trigger_reason: "operator_manual_run".into(),
                context_prompt: "Run natively".into(),
                completed_work_ids: vec![],
                required_harness: Some("native".into()),
                required_model: None,
                skills: vec![],
                target_url: None,
                launch_hint: None,
                target_node: None,
            },
            &registry,
            &ev_tx2,
        )
        .await
        .unwrap();
    assert!(matches!(wake_out, anvil_categorizer::WakeOutcome::Packet(_)));
    assert_eq!(
        native_hits.load(Ordering::SeqCst),
        2,
        "L-1: wake_shared_agent_outcome with required_harness=native must use default native slot model"
    );
    while let Ok(ev) = ev_rx2.try_recv() {
        if let CategorizerEvent::SpecialistAgentUpdated { model, .. } = ev {
            assert!(
                model.as_deref().is_none_or(|m| !m.contains("claude-opus-5-5")),
                "L-1: native specialist must not inherit external claude-opus-5-5 model, got {model:?}"
            );
        }
    }
}

#[tokio::test]
async fn wi102_h2_operator_manual_run_exempt_from_builder_paused_but_respects_agent_disable() {
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pid = ProjectId::new("paused-proj");
    registry
        .register_project(Project::new(pid.clone(), "Paused Project"))
        .await
        .unwrap();
    registry.set_builder_paused(&pid, true).await.unwrap();

    let mut spec = AgentProfile::new_global("paused-spec", "Paused Spec", "Audit", "Audit code.");
    registry.upsert_agent_profile(spec.clone()).await.unwrap();

    let org = HarnessProjectOrganizer::new(MockModel::new().with_text("Specialist ran."));
    let (ev_tx, _) = broadcast::channel(32);

    // 1. Automated scheduler wake on a `builder_paused` project is skipped.
    let sched_out = org
        .wake_shared_agent_outcome(
            anvil_categorizer::AgentWakeRequest {
                wake_id: "w-sched-paused".into(),
                source_kind: "scheduler".into(),
                source_id: "sched-1".into(),
                source_label: "Sched".into(),
                project_id: pid.clone(),
                profile_id: "paused-spec".into(),
                trigger_reason: "scheduled_interval".into(),
                context_prompt: "Check".into(),
                completed_work_ids: vec![],
                required_harness: None,
                required_model: None,
                skills: vec![],
                target_url: None,
                launch_hint: None,
                target_node: None,
            },
            &registry,
            &ev_tx,
        )
        .await
        .unwrap();
    assert!(
        matches!(sched_out, anvil_categorizer::WakeOutcome::Skipped(ref r) if r.contains("paused")),
        "expected Skipped for automated wake on paused project, got {sched_out:?}"
    );

    // 2. Explicit manual `operator_manual_run` wake executes even when `builder_paused == true`.
    let manual_req = || anvil_categorizer::AgentWakeRequest {
        wake_id: "w-manual-paused".into(),
        source_kind: "agent".into(),
        source_id: "paused-spec".into(),
        source_label: "Paused Spec".into(),
        project_id: pid.clone(),
        profile_id: "paused-spec".into(),
        trigger_reason: "operator_manual_run".into(),
        context_prompt: "Run manually while paused".into(),
        completed_work_ids: vec![],
        required_harness: None,
        required_model: None,
        skills: vec![],
        target_url: None,
        launch_hint: None,
        target_node: None,
    };
    let manual_out = org
        .wake_shared_agent_outcome(manual_req(), &registry, &ev_tx)
        .await
        .unwrap();
    assert!(
        matches!(manual_out, anvil_categorizer::WakeOutcome::Packet(_)),
        "H-2: explicit operator_manual_run must execute on builder_paused project, got {manual_out:?}"
    );

    // 3. Per-project disabled tuning STILL skips manual runs.
    let mut tunings = std::collections::BTreeMap::new();
    tunings.insert(
        "paused-spec".to_string(),
        anvil_projects::ProjectAgentTuning {
            disabled: true,
            ..Default::default()
        },
    );
    registry
        .update_project_context_config(&pid, None, None, None, None, None, None, Some(tunings))
        .await
        .unwrap();
    let disabled_tuning_out = org
        .wake_shared_agent_outcome(manual_req(), &registry, &ev_tx)
        .await
        .unwrap();
    assert!(
        matches!(disabled_tuning_out, anvil_categorizer::WakeOutcome::Skipped(ref r) if r.contains("disabled")),
        "per-project disabled tuning must still skip manual run, got {disabled_tuning_out:?}"
    );

    // Re-enable tuning, then disable profile globally -> STILL skips manual runs.
    let mut tunings_on = std::collections::BTreeMap::new();
    tunings_on.insert(
        "paused-spec".to_string(),
        anvil_projects::ProjectAgentTuning {
            disabled: false,
            ..Default::default()
        },
    );
    registry
        .update_project_context_config(&pid, None, None, None, None, None, None, Some(tunings_on))
        .await
        .unwrap();
    spec.enabled = false;
    registry.upsert_agent_profile(spec).await.unwrap();
    let disabled_prof_out = org
        .wake_shared_agent_outcome(manual_req(), &registry, &ev_tx)
        .await
        .unwrap();
    assert!(
        matches!(disabled_prof_out, anvil_categorizer::WakeOutcome::Skipped(ref r) if r.contains("disabled")),
        "globally disabled profile must still skip manual run, got {disabled_prof_out:?}"
    );
}
