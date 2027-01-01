use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anvil_projects::{
    NewWorkItem, Project, ProjectId, WorkItemStatus, WorkReviewStatus, WorkVerificationEvidence,
};
use anvil_protocol::{
    ClientRequest, ClientRequestFrame, ClientResponsePayload, DaemonWireFrame, GoalDispatchDto,
    GoalDispatchStatus, InboxCurationDecisionKind, InboxStewardConfigDto, MeshProviderKind,
    QuestionAnswerDto, QuestionOptionDto, QuestionPromptDto, QuestionPromptSource,
    QuestionPromptStatus, StructuredQuestionDto, WorkspaceSyncConflictDto,
};
use anvil_runtime::inbox_steward::run_inbox_steward_pass;
use anvil_runtime::{AnvilRuntime, AnvilRuntimeConfig};
use async_trait::async_trait;
use chrono::Utc;
use harness::prelude::{Model, ModelRequest, ModelResponse, RunContext, ToolCall};
use serde_json::json;
use uuid::Uuid;

struct MockModel {
    responses: Mutex<VecDeque<ModelResponse>>,
    inspection: Mutex<Option<serde_json::Value>>,
    calls: AtomicUsize,
}

impl MockModel {
    fn new() -> Self {
        Self {
            responses: Mutex::new(VecDeque::new()),
            inspection: Mutex::new(None),
            calls: AtomicUsize::new(0),
        }
    }

    fn push_response(&self, resp: ModelResponse) {
        self.responses.lock().unwrap().push_back(resp);
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Model for MockModel {
    fn name(&self) -> &str {
        "scripted-inbox-steward-mock"
    }

    async fn complete(
        &self,
        request: ModelRequest,
        _ctx: &RunContext,
    ) -> harness::Result<ModelResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        for msg in request.messages {
            if let Ok(payload) = serde_json::from_str::<serde_json::Value>(&msg.content)
                && payload.get("inspected_open_count").is_some()
            {
                *self.inspection.lock().unwrap() = Some(payload);
            }
        }
        self.responses.lock().unwrap().pop_front().ok_or_else(|| {
            harness::HarnessError::custom(std::io::Error::other(
                "MockModel called with no remaining scripted responses",
            ))
        })
    }
}

fn temp_dir(prefix: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "anvil-inbox-steward-{prefix}-{}",
        Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn test_config(data_dir: std::path::PathBuf, node_id: &str) -> AnvilRuntimeConfig {
    AnvilRuntimeConfig {
        data_dir: Some(data_dir),
        node_id: Some(node_id.to_string()),
        node_label: Some("test-node".to_string()),
        advertise_addr: Some("http://127.0.0.1:4195".to_string()),
        mesh_provider: MeshProviderKind::Static,
        checkpoint_interval_secs: 0,
        enable_live_llm: false,
        ..AnvilRuntimeConfig::default()
    }
}

async fn rpc_ok(rt: &AnvilRuntime, request: ClientRequest) -> ClientResponsePayload {
    let request = serde_json::to_vec(&ClientRequestFrame {
        request_id: Uuid::new_v4().to_string(),
        idempotency_key: None,
        request,
    })
    .unwrap();
    let frame = rt
        .execute_request(serde_json::from_slice(&request).unwrap(), true)
        .await;
    let response = serde_json::to_vec(&frame).unwrap();
    match serde_json::from_slice(&response).unwrap() {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(p),
            ..
        } => p,
        other => panic!("unexpected response frame: {other:?}"),
    }
}

fn make_prompt(
    prompt_id: &str,
    project_id: &str,
    title: &str,
    question: &str,
    topic_key: Option<&str>,
) -> QuestionPromptDto {
    QuestionPromptDto {
        prompt_id: prompt_id.to_string(),
        source: QuestionPromptSource::AnvilAgent,
        title: title.to_string(),
        summary: Some(question.to_string()),
        project_id: Some(project_id.to_string()),
        harness: None,
        worker_id: None,
        thread_id: None,
        destination: Some("local_chat".to_string()),
        topic_key: topic_key.map(str::to_string),
        fingerprint: Some(format!("fp-{prompt_id}")),
        superseded_by: None,
        questions: vec![StructuredQuestionDto {
            id: "q1".to_string(),
            header: Some("Decision".to_string()),
            question: question.to_string(),
            options: vec![
                QuestionOptionDto {
                    label: "Keep".to_string(),
                    description: None,
                    recommended: true,
                },
                QuestionOptionDto {
                    label: "Delete".to_string(),
                    description: None,
                    recommended: false,
                },
            ],
            multi_select: false,
            allow_other: true,
            is_secret: false,
        }],
        status: QuestionPromptStatus::Pending,
        answers: Vec::new(),
        resolved_by: None,
        created_at: Utc::now(),
        resolved_at: None,
        origin_voice_call_id: None,
        origin_voice_excerpt: None,
        product_spec_change: None,
    }
}

#[tokio::test]
async fn failure_reason_round_trips_through_work_goal_events_and_studio_rpcs() {
    check_failure_reason_round_trip(None).await;
    if let Ok(url) = std::env::var("ANVIL_TEST_POSTGRES_URL")
        && !url.trim().is_empty()
    {
        let (client, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(conn);
        let schema = format!("failure_test_{}", Uuid::new_v4().simple());
        client
            .batch_execute(&format!("CREATE SCHEMA {schema}"))
            .await
            .unwrap();
        let sep = if url.contains('?') { '&' } else { '?' };
        check_failure_reason_round_trip(Some(format!(
            "{url}{sep}options=-csearch_path%3D{schema}"
        )))
        .await;
        client
            .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
            .await
            .unwrap();
    }
}

async fn check_failure_reason_round_trip(database_url: Option<String>) {
    let dir = temp_dir("failure-reason");
    let mut config = test_config(dir.clone(), "node-errors");
    config.database_url = database_url;
    let rt = AnvilRuntime::start(config.clone()).await.unwrap();
    let pid = ProjectId::new("build");
    rt.registry()
        .register_project(Project::new(pid.clone(), "Build"))
        .await
        .unwrap();
    let wi = rt
        .registry()
        .enqueue(
            &pid,
            NewWorkItem::new("Compile", "[goal_dispatch:gd-1] compile"),
        )
        .await
        .unwrap();
    rpc_ok(
        &rt,
        ClientRequest::ClaimNextWork {
            project_id: pid.to_string(),
        },
    )
    .await;
    let dispatch: GoalDispatchDto = serde_json::from_value(json!({
        "id": "gd-1", "goal_id": "g-1", "project_id": pid, "goal_title": "Release",
        "title": "Compile", "prompt": "compile", "provider": "openai-codex",
        "required_harness": "codex", "rationale": "test", "status": "dispatched",
        "created_at": Utc::now(), "dispatched_at": Utc::now(), "work_item_id": wi.id,
    }))
    .unwrap();
    rt.store().upsert_goal_dispatch(&dispatch).unwrap();
    let reason = format!(
        "compiler failed:\n{}\n  caused by: missing 函数 🦀\n",
        "λ🧰".repeat(700)
    );
    let mut events = rt.subscribe();
    let ClientResponsePayload::Json(failed) = rpc_ok(
        &rt,
        ClientRequest::FailWork {
            project_id: pid.to_string(),
            work_item_id: Some(wi.id.to_string()),
            reason: reason.clone(),
        },
    )
    .await
    else {
        panic!("missing failed work")
    };
    assert_eq!(failed["result_summary"], reason);
    rt.flush_project_events().await;
    let mut saw_work = false;
    let mut saw_goal = false;
    while let Ok(envelope) = events.try_recv() {
        match envelope.event {
            anvil_protocol::DaemonEvent::WorkItemChanged {
                status,
                summary,
                work_item_json,
                ..
            } if status == "failed" => {
                assert_eq!(summary, reason);
                assert_eq!(work_item_json.unwrap()["result_summary"], reason);
                saw_work = true;
            }
            anvil_protocol::DaemonEvent::GoalDispatchUpdated { dispatch } => {
                assert_eq!(dispatch.status, GoalDispatchStatus::Failed);
                assert_eq!(dispatch.resolution_note.as_ref(), Some(&reason));
                saw_goal = true;
            }
            _ => {}
        }
    }
    assert!(saw_work && saw_goal);
    rt.shutdown().await;
    drop(rt);

    // Read through fresh connections, including the curated Inbox projection.
    let rt = AnvilRuntime::start(config).await.unwrap();
    let work_card = format!("failed_work:{pid}:{}", wi.id);
    rt.store()
        .upsert_inbox_curation(
            &serde_json::from_value(json!({
                "entry_id": work_card, "decision_kind": "reprioritize", "override_title": "Urgent",
                "override_summary": "Short overview", "reason": "test", "curated_by": "test",
                "created_at": Utc::now(), "updated_at": Utc::now(),
            }))
            .unwrap(),
        )
        .unwrap();
    let ClientResponsePayload::WorkItemDetail(detail) = rpc_ok(
        &rt,
        ClientRequest::GetWorkItemDetail {
            project_id: pid.to_string(),
            work_item_id: wi.id.to_string(),
        },
    )
    .await
    else {
        panic!("missing work detail")
    };
    assert_eq!(detail.completion_summary.as_ref(), Some(&reason));
    assert_eq!(detail.lifecycle_history.last().unwrap().summary, reason);
    let ClientResponsePayload::Json(list) = rpc_ok(
        &rt,
        ClientRequest::ListAllWorkItems {
            work_item_id: None,
            project_id: Some(pid.to_string()),
        },
    )
    .await
    else {
        panic!("missing work list")
    };
    assert_eq!(list["items"][0]["completion_summary"], reason);
    let ClientResponsePayload::GoalDirectorOverview(overview) =
        rpc_ok(&rt, ClientRequest::GetGoalDirectorOverview { days: 1 }).await
    else {
        panic!("missing goals")
    };
    assert_eq!(
        overview.dispatches[0].resolution_note.as_ref(),
        Some(&reason)
    );
    let ClientResponsePayload::ExecutionInbox(inbox) =
        rpc_ok(&rt, ClientRequest::GetExecutionInbox).await
    else {
        panic!("missing inbox")
    };
    let work = inbox.entries.iter().find(|e| e.id == work_card).unwrap();
    assert_eq!(work.title, "Urgent");
    assert_eq!(work.summary, reason);
    let goal = inbox
        .entries
        .iter()
        .find(|e| e.id == "goal_failed:gd-1")
        .unwrap();
    assert_eq!(goal.summary, reason);
    // A later QA observation is evidence, not a new failure of the original work.
    let qa_error = format!("QA blocked\n{}\nmissing credentials", "試".repeat(400));
    anvil_runtime::human_trier::record_trier_outcome_on_linked_work_items(
        &rt,
        &pid,
        &[wi.id.to_string()],
        "qa-test",
        "blocked",
        &qa_error,
        &[],
        &[],
    )
    .await;
    let item = rt
        .registry()
        .get_work_item(&pid, &wi.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.result_summary.as_ref(), Some(&reason));
    assert_eq!(item.verification_evidence.last().unwrap().summary, qa_error);
    rt.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn layer1_failed_goal_dispatches_fold_into_single_group_entry() {
    let dir = temp_dir("failed-goals");
    let rt = AnvilRuntime::start(test_config(dir.clone(), "node-goals"))
        .await
        .expect("start runtime");

    let pid = ProjectId::new("hazy-trade");
    rt.registry()
        .register_project(Project::new(pid.clone(), "Test"))
        .await
        .unwrap();
    let reason = |idx| format!("Run #{idx}\n{}\nfailed due to timeout", "試".repeat(500));
    for idx in 1..=3 {
        let wi = rt
            .registry()
            .enqueue(&pid, NewWorkItem::new("Audit", "Audit repo"))
            .await
            .unwrap();
        let now = Utc::now();
        let mut failed = rt
            .registry()
            .sync_work_status(&pid, &wi.id, WorkItemStatus::Failed, Some(reason(idx)))
            .await
            .unwrap();
        if idx == 2 {
            // Historical work rows can have the diagnostic only in lifecycle metadata.
            failed.result_summary = None;
            rt.registry()
                .store()
                .update_work_item(&failed)
                .await
                .unwrap();
        }
        let dispatch = GoalDispatchDto {
            id: format!("disp-{idx}"),
            goal_id: "goal-weekly-audit".to_string(),
            goal_title: "Weekly Hygiene Audit".to_string(),
            project_id: "hazy-trade".to_string(),
            title: format!("Run pass #{idx}"),
            prompt: "Audit repo".to_string(),
            provider: "openai-codex".to_string(),
            window_id: None,
            required_harness: "codex".to_string(),
            required_model: None,
            rationale: "Headroom available".to_string(),
            status: GoalDispatchStatus::Failed,
            created_at: now,
            execute_at: None,
            dispatched_at: Some(now),
            resolved_at: Some(Utc::now()),
            resolution_note: match idx {
                1 => Some(reason(idx).chars().take(280).collect()),
                2 => Some("Goal dispatch failed".into()),
                _ => None,
            },
            signal_id: None,
            work_item_id: Some(wi.id.to_string()),
            remaining_percent_at_plan: None,
            reset_after_secs_at_plan: None,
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
        rt.store()
            .upsert_goal_dispatch(&dispatch)
            .expect("upsert failed dispatch");
    }

    let ClientResponsePayload::ExecutionInbox(inbox) =
        rpc_ok(&rt, ClientRequest::GetExecutionInbox).await
    else {
        panic!("missing inbox")
    };
    let failed_entries: Vec<_> = inbox
        .entries
        .iter()
        .filter(|e| e.id.starts_with("goal_failed"))
        .collect();
    assert_eq!(
        failed_entries.len(),
        1,
        "3 failed dispatches for same goal_id must fold into 1 group card"
    );
    let grp = failed_entries[0];
    assert_eq!(grp.id, "goal_failed_group:goal-weekly-audit");
    assert_eq!(grp.bundled_entry_ids.len(), 3);
    assert!(grp.title.contains("3 runs"));
    assert_eq!(grp.summary, reason(3));
    let runs = grp.metadata["bundle_members"].as_array().unwrap();
    assert_eq!(runs.len(), 3);
    for (idx, member) in runs.iter().enumerate() {
        assert_eq!(member["summary"], reason(3 - idx));
    }
    let detail = rt.get_work_item_detail(pid.as_str(), "wi-2").await.unwrap();
    assert_eq!(detail.completion_summary, Some(reason(2)));
    let legacy = rt
        .registry()
        .get_work_item(&pid, &"wi-2".into())
        .await
        .unwrap()
        .unwrap();
    assert!(legacy.result_summary.is_none());

    // A second level of curation must preserve all three per-run reasons.
    for entry_id in [grp.id.as_str(), "failed_work:hazy-trade:wi-1"] {
        let curation = serde_json::from_value(json!({
            "entry_id": entry_id, "decision_kind": "bundle", "group_key": "builds",
            "reason": "test", "curated_by": "test", "created_at": Utc::now(), "updated_at": Utc::now(),
        })).unwrap();
        rt.store().upsert_inbox_curation(&curation).unwrap();
    }
    let inbox = rt.get_execution_inbox().await.unwrap();
    let bundle = inbox
        .entries
        .iter()
        .find(|e| e.id == "bundle:builds")
        .unwrap();
    assert_eq!(bundle.bundled_entry_ids.len(), 2);
    assert_eq!(
        bundle.metadata["bundle_members"].as_array().unwrap().len(),
        4
    );
    rt.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn steward_semantic_dedup_zero_llm_pregate_and_user_restore_stickiness() {
    let dir = temp_dir("semantic-dedup");
    let rt = AnvilRuntime::start(test_config(dir, "node-dedup"))
        .await
        .expect("start runtime");

    rt.registry()
        .register_project(Project::new("hazy-trade", "Hazy Trade"))
        .await
        .expect("register project");

    // Two semantically overlapping prompts with distinct explicit topic_keys so Layer 1 passes both
    // through and the LLM Inbox Steward collapses them semantically.
    let qp1 = make_prompt(
        "qp-alpha",
        "hazy-trade",
        "HazyTrade detached branch cleanup",
        "Should we clean up detached branch checkouts in hazy-trade?",
        Some("custom:alpha"),
    );
    let qp2 = make_prompt(
        "qp-beta",
        "hazy-trade",
        "Remove leftover hazy-trade directories?",
        "There are leftover hazy-trade checkout folders — remove them?",
        Some("custom:beta"),
    );
    rt.store()
        .upsert_question_prompt(&qp1, None)
        .expect("seed qp1");
    // Link qp2 to a pending_reply row as OutboundChatBus does in production, so we verify
    // superseding qp2 also resolves its paired pending_reply and never resurfaces a zombie card.
    rt.store()
        .upsert_question_prompt(&qp2, Some("msg-linked-beta"))
        .expect("seed qp2");
    rt.store()
        .upsert_pending_reply(&anvil_protocol::PendingReplyItem {
            seq: 1,
            message_id: "msg-linked-beta".to_string(),
            destination: "local_chat".to_string(),
            project_id: Some("hazy-trade".to_string()),
            kind: "question".to_string(),
            title: Some(qp2.title.clone()),
            content: "Leftover hazy-trade checkout folders".to_string(),
            question: Some("Remove them?".to_string()),
            choices: vec!["Keep".into(), "Delete".into()],
            question_prompt: Some(qp2.clone()),
            created_at: Utc::now(),
            resolved: false,
        })
        .expect("seed linked pending_reply");

    let mock = MockModel::new();
    mock.push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new("tc-1", "inspect_open_inbox", json!({}))],
    ));
    mock.push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "tc-2",
            "supersede_entries",
            json!({
                "keep_id": "question:qp-alpha",
                "drop_ids": ["question:qp-beta"],
                "reason": "Duplicate question asking about the same hazy-trade cleanup"
            }),
        )],
    ));
    mock.push_response(ModelResponse::text(
        "Merged 1 duplicate hazy-trade cleanup question into question:qp-alpha.",
    ));

    let status = run_inbox_steward_pass(&rt, "test_dedup", false, false, Some(Arc::new(mock)))
        .await
        .expect("steward pass 1");
    assert_eq!(status.total_passes, 1);
    assert_eq!(status.active_curations_count, 1);

    let inbox = rt.get_execution_inbox().await.expect("get curated inbox");
    let visible_questions: Vec<_> = inbox
        .entries
        .iter()
        .filter(|e| e.id.starts_with("question:"))
        .collect();
    assert_eq!(visible_questions.len(), 1);
    assert_eq!(visible_questions[0].id, "question:qp-alpha");
    assert_eq!(
        visible_questions[0].superseded_entry_ids,
        vec!["question:qp-beta".to_string()]
    );
    assert!(
        visible_questions[0]
            .curation_note
            .as_deref()
            .unwrap_or("")
            .contains("Merged 1 duplicate")
    );
    assert!(
        !inbox
            .entries
            .iter()
            .any(|e| e.id == "pending_reply:msg-linked-beta"),
        "superseding qp-beta must also resolve its linked pending_reply without resurrecting a zombie card"
    );
    assert!(
        rt.store()
            .list_pending_replies(None)
            .expect("list pending_replies")
            .is_empty(),
        "linked pending_reply row must be marked resolved when its prompt is superseded"
    );

    // Audit trail records the Supersede decision and underlying question_prompt transitioned.
    assert_eq!(inbox.curated_entries.len(), 1);
    assert_eq!(inbox.curated_entries[0].entry_id, "question:qp-beta");
    assert_eq!(
        inbox.curated_entries[0].decision_kind,
        InboxCurationDecisionKind::Supersede
    );
    let dropped_row = rt
        .store()
        .get_question_prompt("qp-beta")
        .expect("get qp-beta")
        .expect("exists");
    assert_eq!(dropped_row.status, QuestionPromptStatus::Superseded);

    // 0-LLM pre-gate: unchanged inbox with force=false (even urgent_answer=true bypassing min
    // sweep interval!) must NOT call the model at all! Give a fresh MockModel with 0 scripted
    // responses (any LLM call would return an error).
    let zero_call_mock = Arc::new(MockModel::new());
    let status2 = run_inbox_steward_pass(
        &rt,
        "test_unchanged",
        false,
        true,
        Some(zero_call_mock.clone()),
    )
    .await
    .expect("pre-gate pass should succeed without calling LLM");
    assert_eq!(zero_call_mock.call_count(), 0, "0-LLM pre-gate must make 0 model calls");
    assert_eq!(status2.total_passes, 1, "must not run a second LLM pass");
    assert!(
        status2.total_zero_llm_skips >= 1,
        "fingerprint pre-gate must record a 0-LLM skip"
    );

    // Operator restores question:qp-beta via RPC -> re-opens qp-beta and pins user_restored = true.
    let restored_inbox = match rpc_ok(
        &rt,
        ClientRequest::RestoreInboxCuration {
            entry_id: "question:qp-beta".to_string(),
        },
    )
    .await
    {
        ClientResponsePayload::ExecutionInbox(inbox) => inbox,
        other => panic!("expected ExecutionInbox, got {other:?}"),
    };
    let visible_after_restore: Vec<_> = restored_inbox
        .entries
        .iter()
        .filter(|e| e.id.starts_with("question:"))
        .collect();
    assert_eq!(
        visible_after_restore.len(),
        2,
        "restored prompt must reappear in Execution Inbox"
    );
    assert!(
        rt.store()
            .is_entry_user_restored("question:qp-beta")
            .expect("check restored")
    );

    // Subsequent Steward pass attempting to suppress the user-restored entry must be blocked!
    let mock_retry = MockModel::new();
    mock_retry.push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "tc-3",
            "snooze_or_suppress_entry",
            json!({
                "entry_id": "question:qp-beta",
                "reason": "Trying to hide restored entry again",
                "snooze_secs": 3600
            }),
        )],
    ));
    mock_retry.push_response(ModelResponse::text("Respected user_restored guardrail."));

    let _ = run_inbox_steward_pass(
        &rt,
        "test_restored_pin",
        true,
        false,
        Some(Arc::new(mock_retry)),
    )
    .await
    .expect("guardrail pass");

    let inbox_final = rt.get_execution_inbox().await.expect("final inbox");
    assert!(
        inbox_final.entries.iter().any(|e| e.id == "question:qp-beta"),
        "Steward must never re-hide a user_restored entry"
    );
}

#[tokio::test]
async fn steward_answer_triggered_sibling_cleanup_via_resolve_from_answer() {
    let dir = temp_dir("answer-cleanup");
    let rt = AnvilRuntime::start(test_config(dir, "node-answer"))
        .await
        .expect("start runtime");

    rt.registry()
        .register_project(Project::new("hazy-trade", "Hazy Trade"))
        .await
        .expect("register project");

    let mut answered = make_prompt(
        "qp-answered",
        "hazy-trade",
        "HazyTrade worktree policy",
        "Keep or delete detached worktrees?",
        Some("custom:wt-1"),
    );
    answered.status = QuestionPromptStatus::Answered;
    answered.answers = vec![QuestionAnswerDto {
        question_id: "q1".to_string(),
        selected: vec!["Delete".to_string()],
        other_text: None,
    }];
    answered.resolved_by = Some("user".to_string());
    answered.resolved_at = Some(Utc::now());
    rt.store()
        .upsert_question_prompt(&answered, None)
        .expect("seed answered");

    let sibling = make_prompt(
        "qp-sibling",
        "hazy-trade",
        "Clean up old checkout dirs?",
        "Should I prune the stale checkout directories?",
        Some("custom:wt-2"),
    );
    rt.store()
        .upsert_question_prompt(&sibling, None)
        .expect("seed sibling");

    let mock = MockModel::new();
    mock.push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "tc-1",
            "resolve_from_answer",
            json!({
                "entry_id": "question:qp-sibling",
                "answer_ref": "qp-answered",
                "reason": "Operator already answered Delete on qp-answered"
            }),
        )],
    ));
    mock.push_response(ModelResponse::text(
        "Auto-resolved sibling question:qp-sibling from qp-answered.",
    ));

    let status = run_inbox_steward_pass(&rt, "answer_cleanup", false, true, Some(Arc::new(mock)))
        .await
        .expect("answer cleanup pass");
    assert_eq!(status.active_curations_count, 1);

    let inbox = rt.get_execution_inbox().await.expect("get inbox");
    assert!(
        !inbox.entries.iter().any(|e| e.id == "question:qp-sibling"),
        "auto-resolved sibling must be removed from open entries"
    );
    assert!(inbox.curated_entries.iter().any(|c| {
        c.entry_id == "question:qp-sibling"
            && c.decision_kind == InboxCurationDecisionKind::AutoResolve
    }));
    let sib_row = rt
        .store()
        .get_question_prompt("qp-sibling")
        .expect("get sibling")
        .expect("exists");
    assert_eq!(sib_row.status, QuestionPromptStatus::Superseded);
}

#[tokio::test]
async fn steward_bundles_review_work_and_enforces_critical_and_auto_approve_guardrails() {
    let dir = temp_dir("guardrails");
    let rt = AnvilRuntime::start(test_config(dir, "node-guard"))
        .await
        .expect("start runtime");

    let pid = ProjectId::new("hazy-trade");
    rt.registry()
        .register_project(Project::new("hazy-trade", "Hazy Trade"))
        .await
        .expect("register project");

    // Seed 3 Completed + PendingReview work items (2 verified, 1 unverified).
    let mut wi_ids = Vec::new();
    for idx in 1..=3 {
        let mut wi = rt
            .registry()
            .enqueue(
                &pid,
                NewWorkItem::new(format!("Fix #{idx}"), format!("Fix issue #{idx}")),
            )
            .await
            .expect("enqueue");
        wi.status = WorkItemStatus::Completed;
        wi.review_status = WorkReviewStatus::PendingReview;
        if idx <= 2 {
            wi.verification_evidence.push(WorkVerificationEvidence::new(
                "test_output",
                "cargo test",
                "All tests passed",
                "passed",
            ));
        }
        rt.registry()
            .store()
            .upsert_work_item(&wi)
            .await
            .expect("upsert completed review item");
        wi_ids.push(wi.id.as_str().to_string());
    }

    // Seed a critical sync conflict that must NEVER be suppressed without an active Law.
    rt.record_workspace_sync_conflict(WorkspaceSyncConflictDto {
        conflict_id: "conf-critical-1".to_string(),
        project_id: "hazy-trade".to_string(),
        source_worker: "node-a".to_string(),
        source_label: "node-a".to_string(),
        source_path: "/tmp/a".to_string(),
        target_worker: "node-b".to_string(),
        target_label: "node-b".to_string(),
        target_path: "/tmp/b".to_string(),
        source_branch: Some("master".to_string()),
        target_branch: Some("master".to_string()),
        source_head: Some("aaa111".to_string()),
        target_head: Some("bbb222".to_string()),
        baseline_head: Some("000000".to_string()),
        baseline_tree_oid: None,
        source_tree_oid: None,
        target_tree_oid: None,
        reason: "Divergent edits on src/lib.rs".to_string(),
        destination_commits_ahead: 1,
        files: Vec::new(),
        detected_at: Utc::now(),
    });

    let e1 = format!("review_work:hazy-trade:{}", wi_ids[0]);
    let e2 = format!("review_work:hazy-trade:{}", wi_ids[1]);
    let e3 = format!("review_work:hazy-trade:{}", wi_ids[2]);

    // Turn 1: Steward attempts BOTH forbidden actions (suppress critical conflict + auto-approve
    //         while allow_auto_approve_reviews == false) -> runtime must block both!
    // Turn 2: Steward legitimately bundles the 3 review_work entries into 1 review batch card.
    let mock = MockModel::new();
    mock.push_response(ModelResponse::tool_calls(
        "",
        vec![
            ToolCall::new(
                "tc-block-crit",
                "snooze_or_suppress_entry",
                json!({
                    "entry_id": "sync_conflict:conf-critical-1",
                    "reason": "Hide conflict",
                    "snooze_secs": 3600
                }),
            ),
            ToolCall::new(
                "tc-block-approve",
                "auto_approve_review_work",
                json!({
                    "project_id": "hazy-trade",
                    "work_item_id": wi_ids[0],
                    "reason": "Looks good"
                }),
            ),
        ],
    ));
    mock.push_response(ModelResponse::tool_calls(
        "",
        vec![ToolCall::new(
            "tc-bundle",
            "bundle_entries",
            json!({
                "group_key": "review_batch:hazy-trade",
                "title": "3 completed items ready for review in Hazy Trade",
                "summary": "Review and approve all 3 completed work items in one click.",
                "member_ids": [e1, e2, e3],
                "reason": "Bundle repetitive per-project review cards"
            }),
        )],
    ));
    mock.push_response(ModelResponse::text(
        "Bundled 3 hazy-trade review items while preserving critical sync conflict.",
    ));

    let _ = run_inbox_steward_pass(&rt, "test_guardrails", true, false, Some(Arc::new(mock)))
        .await
        .expect("guardrails pass");

    let inbox = rt.get_execution_inbox().await.expect("get inbox");
    assert!(
        inbox
            .entries
            .iter()
            .any(|e| e.id == "sync_conflict:conf-critical-1"),
        "hard guardrail must prevent Steward from suppressing critical sync_conflict"
    );
    let bundle = inbox
        .entries
        .iter()
        .find(|e| e.id == "bundle:review_batch:hazy-trade")
        .expect("bundle card must be emitted");
    assert_eq!(bundle.bundled_entry_ids.len(), 3);
    assert_eq!(
        inbox
            .curated_entries
            .iter()
            .filter(|c| c.decision_kind == InboxCurationDecisionKind::Bundle)
            .count(),
        3
    );
    assert!(
        bundle.actions.iter().any(|a| a.kind == "approve_bundle"),
        "review bundle must expose approve_bundle action"
    );
    assert!(
        bundle.actions.iter().any(|a| a.kind == "unbundle_entries"),
        "review bundle must expose unbundle_entries action"
    );
    let active_bundles = rt
        .store()
        .list_active_inbox_curations(Utc::now())
        .expect("list active curations")
        .into_iter()
        .filter(|c| c.decision_kind == InboxCurationDecisionKind::Bundle)
        .count();
    assert_eq!(active_bundles, 3, "all 3 review items must have active Bundle records");

    // Now opt in to `allow_auto_approve_reviews = true` via RPC:
    // - Verified item (wi_ids[0]) MUST succeed.
    // - Unverified item (wi_ids[2], 0 evidence) MUST still be blocked by runtime guardrail!
    let mut cfg = InboxStewardConfigDto::default();
    cfg.allow_auto_approve_reviews = true;
    cfg.min_sweep_interval_secs = 0;
    let saved = match rpc_ok(&rt, ClientRequest::UpdateInboxStewardConfig { config: cfg }).await {
        ClientResponsePayload::InboxStewardConfig(c) => c,
        other => panic!("expected InboxStewardConfig, got {other:?}"),
    };
    assert!(saved.allow_auto_approve_reviews);

    let mock2 = MockModel::new();
    mock2.push_response(ModelResponse::tool_calls(
        "",
        vec![
            ToolCall::new(
                "tc-approve-ok",
                "auto_approve_review_work",
                json!({
                    "project_id": "hazy-trade",
                    "work_item_id": wi_ids[0],
                    "reason": "Verified by passing cargo test"
                }),
            ),
            ToolCall::new(
                "tc-approve-no-ev",
                "auto_approve_review_work",
                json!({
                    "project_id": "hazy-trade",
                    "work_item_id": wi_ids[2],
                    "reason": "No evidence item"
                }),
            ),
        ],
    ));
    mock2.push_response(ModelResponse::text("Auto-approved verified item only."));

    let _ = run_inbox_steward_pass(&rt, "test_auto_approve", true, false, Some(Arc::new(mock2)))
        .await
        .expect("auto-approve pass");

    let items = rt.registry().list_work_items(&pid).await.expect("list items");
    let w0 = items.iter().find(|w| w.id.as_str() == wi_ids[0]).unwrap();
    let w2 = items.iter().find(|w| w.id.as_str() == wi_ids[2]).unwrap();
    assert_eq!(
        w0.review_status,
        WorkReviewStatus::Approved,
        "verified work item should be approved when allow_auto_approve_reviews is enabled"
    );
    assert_eq!(
        w2.review_status,
        WorkReviewStatus::PendingReview,
        "work item with 0 verification_evidence must NEVER be auto-approved"
    );
}

#[tokio::test]
async fn wi63_inspection_scope_is_reported_for_partial_and_full_passes() {
    let dir = temp_dir("window");
    let rt = AnvilRuntime::start(test_config(dir.clone(), "window"))
        .await
        .unwrap();
    rt.registry()
        .register_project(Project::new("sample", "Sample"))
        .await
        .unwrap();
    for i in 0..84 {
        let id = format!("q-{i}");
        let q = make_prompt(&id, "sample", &id, &format!("Keep item {i}?"), Some(&id));
        rt.store().upsert_question_prompt(&q, None).unwrap();
    }
    for (limit, expected) in [(60, 60), (100, 84)] {
        let mut cfg = rt.inbox_steward().config();
        cfg.max_entries_per_pass = limit;
        rt.inbox_steward().set_config(cfg);
        let mock = MockModel::new();
        mock.push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new("scan", "inspect_open_inbox", json!({}))],
        ));
        mock.push_response(ModelResponse::text(if limit == 60 {
            "All 60 open Execution Inbox entries are already curated"
        } else {
            "Reviewed all 84."
        }));
        let mock = Arc::new(mock);
        let status = run_inbox_steward_pass(&rt, "window", true, false, Some(mock.clone()))
            .await
            .unwrap();
        let payload = mock
            .inspection
            .lock()
            .unwrap()
            .take()
            .expect("inspect_open_inbox result");
        assert_eq!(payload["total_raw_open"], 84);
        assert_eq!(payload["total_open_count"], 84);
        assert_eq!(payload["inspected_open_count"], expected);
        assert_eq!(payload["remaining_open_count"], 84 - expected);
        assert_eq!(payload["truncated"], expected < 84);
        assert_eq!(
            payload["uncurated_open_entries"].as_array().unwrap().len(),
            expected
        );
        assert_eq!(
            (status.inspected_open_count, status.total_open_count),
            (expected, 84)
        );
        assert_eq!(status.remaining_open_count, 84 - expected);
        assert_eq!(status.truncated, expected < 84);
        let summary = status.last_summary.as_deref().unwrap();
        if status.truncated {
            assert!(summary.contains("60 of 84") && summary.contains("24 outside"));
            assert!(!summary.contains("All 60"));
        } else {
            assert_eq!(summary, "Reviewed all 84.");
        }
        let inbox = rt.get_execution_inbox().await.unwrap();
        let api = inbox.steward_status.unwrap();
        assert_eq!(api.total_open_count, 84);
        assert_eq!(api.inspected_open_count, expected);
        assert_eq!(api.truncated, expected < 84);
    }
    // A successful response that skipped the tool cannot claim an inspection.
    let mock = MockModel::new();
    mock.push_response(ModelResponse::text("All clear."));
    let skipped = run_inbox_steward_pass(&rt, "window", true, false, Some(Arc::new(mock)))
        .await
        .unwrap();
    assert_eq!(
        (skipped.inspected_open_count, skipped.remaining_open_count),
        (0, 84)
    );
    assert!(skipped.last_summary.unwrap().contains("0 of 84"));
    rt.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn inbox_steward_zero_llm_skips_when_window_already_curated() {
    use anvil_protocol::{InboxCurationDecisionKind, InboxCurationRecordDto, InboxSeverity};

    let dir = temp_dir("window-curated");
    let rt = AnvilRuntime::start(test_config(dir.clone(), "window-curated"))
        .await
        .unwrap();
    rt.registry()
        .register_project(Project::new("alpha", "Alpha"))
        .await
        .unwrap();
    let now = Utc::now();

    // Seed two open prompts (so pre-gate #2 len<=1 does not fire).
    for i in 1..=2 {
        let id = format!("q-curated-{i}");
        let q = make_prompt(&id, "alpha", &id, &format!("Prompt {i}?"), Some(&id));
        rt.store().upsert_question_prompt(&q, None).unwrap();
    }

    // Mark every open raw entry as already curated with matching fingerprint.
    let raw = rt.collect_raw_inbox_entries().await.unwrap();
    assert!(raw.len() >= 2, "expected at least 2 open entries");
    for entry in &raw {
        rt.store()
            .upsert_inbox_curation(&InboxCurationRecordDto {
                entry_id: entry.id.clone(),
                decision_kind: InboxCurationDecisionKind::Bundle,
                group_key: Some("review_batch:alpha".into()),
                canonical_entry_id: None,
                law_id: None,
                override_title: Some("Alpha updates".into()),
                override_summary: Some("Curated".into()),
                override_severity: Some(InboxSeverity::Normal),
                reason: "Already curated".into(),
                fingerprint: entry.fingerprint.clone().unwrap_or_default(),
                curated_by: "test".into(),
                expires_at: None,
                user_restored: false,
                created_at: now,
                updated_at: now,
                original_title: Some(entry.title.clone()),
                original_category: Some(entry.category),
                project_id: entry.project_id.clone(),
                operator_brief: None,
            })
            .unwrap();
    }

    // MockModel with zero queued responses: if the Steward tries to invoke the LLM, it will fail!
    let mock = MockModel::new();
    let status = run_inbox_steward_pass(&rt, "new_unrelated_event", false, false, Some(Arc::new(mock)))
        .await
        .expect("pre-gate #3 must skip LLM with 0 tokens");
    assert_eq!(status.total_zero_llm_skips, 1);
    assert!(
        status
            .last_summary
            .as_deref()
            .unwrap_or_default()
            .contains("already curated"),
        "unexpected summary: {:?}",
        status.last_summary
    );

    rt.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}
