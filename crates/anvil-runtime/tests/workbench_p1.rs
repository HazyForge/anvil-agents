use anvil_projects::{NewWorkItem, Project, ProjectId};
use anvil_protocol::{
    ClientRequest, ClientRequestFrame, ClientResponsePayload, ClientSurface, DaemonWireFrame,
    InterventionAckStatus, InterventionActionDto, MeshProviderKind, WorkVerificationEvidenceDto,
};
use anvil_runtime::{AnvilRuntime, AnvilRuntimeConfig};
use anvil_tools::{ComposableContext, ContextKind, ContextScope};
use uuid::Uuid;

fn temp_dir(prefix: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "anvil-runtime-p1-{prefix}-{}",
        Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn test_config(data_dir: std::path::PathBuf, node_id: &str) -> AnvilRuntimeConfig {
    AnvilRuntimeConfig {
        data_dir: Some(data_dir),
        node_id: Some(node_id.to_string()),
        node_label: Some("ubuntu-wsl".to_string()),
        advertise_addr: Some("http://127.0.0.1:4190".to_string()),
        mesh_provider: MeshProviderKind::Static,
        checkpoint_interval_secs: 0,
        enable_live_llm: false,
        ..AnvilRuntimeConfig::default()
    }
}

async fn req(rt: &AnvilRuntime, request: ClientRequest) -> ClientResponsePayload {
    let frame = rt
        .execute_request(
            ClientRequestFrame {
                request_id: Uuid::new_v4().to_string(),
                idempotency_key: None,
                request,
            },
            true,
        )
        .await;
    match frame {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(p),
            ..
        } => p,
        other => panic!("unexpected response frame: {other:?}"),
    }
}

#[tokio::test]
async fn p1_workbench_end_to_end_anv14_through_anv24() {
    let dir = temp_dir("e2e");
    let rt = AnvilRuntime::start(test_config(dir.clone(), "node-ubuntu"))
        .await
        .expect("start runtime");

    // Seed project + KB doc + enabled/disabled composable contexts
    let pid = ProjectId::new("anvil-web");
    rt.registry()
        .register_project(
            Project::new("anvil-web", "Anvil Web")
                .with_summary("Web dashboard for Anvil")
                .with_default_agent("codex"),
        )
        .await
        .expect("register project");
    rt.registry()
        .kb()
        .write_doc(
            &pid,
            "overview",
            "Overview",
            "# Anvil Web\nUses React + Vite + Rust WASM.",
        )
        .await
        .expect("write kb doc");

    let mut active_ctx = ComposableContext::new(
        "rust-law",
        "Strict Rust Law",
        ContextKind::Law,
        "Always run cargo test before completion.",
    );
    active_ctx.scope = ContextScope::Global;
    active_ctx.enabled = true;
    rt.registry()
        .upsert_composable_context(active_ctx)
        .await
        .expect("upsert active ctx");

    let mut disabled_ctx = ComposableContext::new(
        "legacy-sop",
        "Legacy SOP",
        ContextKind::Law,
        "Deprecated guidance.",
    );
    disabled_ctx.scope = ContextScope::Global;
    disabled_ctx.enabled = false;
    rt.registry()
        .upsert_composable_context(disabled_ctx)
        .await
        .expect("upsert disabled ctx");

    // 1. Send a chat message (triggers ANV-15 trace source + ANV-22 placement audit)
    let msg_id = match req(
        &rt,
        ClientRequest::SendMessage {
            content: "Build the billing screen on anvil-web".into(),
            sender: Some("user".into()),
            destination: Some("local_chat".into()),
            source_surface: Some(ClientSurface::Studio),
            target_worker: None,
            reply_context: None,
        },
    )
    .await
    {
        ClientResponsePayload::MessageAccepted { message_id, .. } => message_id,
        other => panic!("expected MessageAccepted, got {other:?}"),
    };

    // Enqueue a work item linked to that message, complete it, and verify ANV-18 + ANV-23 + ANV-16
    let mut nwi = NewWorkItem::new(
        "Build billing screen",
        "Implement billing dashboard with usage charts",
    );
    nwi.source_message_ids = vec![msg_id.clone()];
    nwi.original_request = Some("Build the billing screen on anvil-web".into());
    nwi.creation_reason = Some("Routed from chat message".into());
    let wi = rt
        .registry()
        .enqueue(&pid, nwi)
        .await
        .expect("enqueue work item");

    // ANV-14: Inspect building execution
    match req(
        &rt,
        ClientRequest::InspectBuildingExecution {
            building_id: "project:anvil-web".into(),
            limit: 10,
        },
    )
    .await
    {
        ClientResponsePayload::BuildingDebugSnapshot(snapshot) => {
            assert_eq!(snapshot.project_id.as_deref(), Some("anvil-web"));
            assert!(snapshot.live_context.is_some());
        }
        other => panic!("expected BuildingDebugSnapshot, got {other:?}"),
    }

    // ANV-20: Transparent context composition reports BOTH included and excluded items with reasons
    match req(
        &rt,
        ClientRequest::InspectContextComposition {
            project_id: Some("anvil-web".into()),
            target_role: "project_manager".into(),
            harness: None,
        },
    )
    .await
    {
        ClientResponsePayload::ContextComposition(report) => {
            assert!(
                report
                    .included_kb_docs
                    .iter()
                    .any(|d| d.id == "kb:overview")
            );
            assert!(
                report
                    .active_instructions
                    .iter()
                    .any(|i| i.id == "rust-law")
            );
            assert!(
                report
                    .excluded_context
                    .iter()
                    .any(|e| e.id == "legacy-sop" && e.exclusion_reason.contains("disabled"))
            );
            assert!(report.token_breakdown.total_estimated_tokens > 0);
        }
        other => panic!("expected ContextComposition, got {other:?}"),
    }

    // ANV-15: Follow a message through the entire factory
    match req(&rt, ClientRequest::ListRecentMessageTraces { limit: 10 }).await {
        ClientResponsePayload::MessageTraces { traces } => {
            assert!(traces.iter().any(|t| t.message_id == msg_id));
        }
        other => panic!("expected MessageTraces, got {other:?}"),
    }
    match req(
        &rt,
        ClientRequest::GetMessageTrace {
            message_id: msg_id.clone(),
        },
    )
    .await
    {
        ClientResponsePayload::MessageTrace(trace) => {
            assert_eq!(trace.original_message.message_id, msg_id);
            assert!(
                trace
                    .work_items_created
                    .iter()
                    .any(|w| w.work_item_id == wi.id.as_str())
            );
            assert!(trace.highlighted_project_ids.contains(&"anvil-web".to_string()));
        }
        other => panic!("expected MessageTrace, got {other:?}"),
    }

    // Claim & complete work item -> appears in ANV-16 Execution Inbox as CompletedAwaitingInspection
    rt.registry()
        .claim_next(&pid)
        .await
        .expect("claim work item");
    rt.registry()
        .complete(&pid, &wi.id, "Billing screen implemented", None)
        .await
        .expect("complete work item");

    match req(&rt, ClientRequest::GetExecutionInbox).await {
        ClientResponsePayload::ExecutionInbox(inbox) => {
            assert!(inbox.entries.iter().any(|e| {
                e.work_item_id.as_deref() == Some(wi.id.as_str())
                    && e.category == anvil_protocol::InboxCategory::CompletedAwaitingInspection
            }));
        }
        other => panic!("expected ExecutionInbox, got {other:?}"),
    }

    // ANV-18 + ANV-23: Work item detail, attach evidence, reopen, approve
    match req(
        &rt,
        ClientRequest::RecordWorkEvidence {
            project_id: "anvil-web".into(),
            work_item_id: wi.id.to_string(),
            evidence: WorkVerificationEvidenceDto {
                id: String::new(),
                kind: "ui_screenshot".into(),
                title: "Billing page before/after".into(),
                summary: "Charts render cleanly at 1680px".into(),
                status: "passed".into(),
                before_artifact: Some("/tmp/before.png".into()),
                after_artifact: Some("/tmp/after.png".into()),
                running_version: None,
                observed_behavior: Some("Zero horizontal overflow".into()),
                command: None,
                exit_code: None,
                recorded_by: Some("tester".into()),
                recorded_at: chrono::Utc::now(),
            },
        },
    )
    .await
    {
        ClientResponsePayload::WorkItemDetail(detail) => {
            assert_eq!(detail.permanent_uri, format!("anvil://work/anvil-web/{}", wi.id));
            assert_eq!(detail.verification_evidence.len(), 1);
        }
        other => panic!("expected WorkItemDetail, got {other:?}"),
    }

    match req(
        &rt,
        ClientRequest::ReopenWork {
            project_id: "anvil-web".into(),
            work_item_id: wi.id.to_string(),
            reason: "Add CSV export button".into(),
        },
    )
    .await
    {
        ClientResponsePayload::WorkItemDetail(detail) => {
            assert_eq!(detail.status, "queued");
            assert_eq!(detail.reopen_count, 1);
            assert_eq!(detail.last_reopen_reason.as_deref(), Some("Add CSV export button"));
        }
        other => panic!("expected WorkItemDetail after reopen, got {other:?}"),
    }

    // ANV-19: Capture execution checkpoint + assess recovery
    let cp_id = match req(
        &rt,
        ClientRequest::CaptureExecutionCheckpoint {
            project_id: "anvil-web".into(),
            thread_id: None,
            reason: Some("test_checkpoint".into()),
        },
    )
    .await
    {
        ClientResponsePayload::ExecutionCheckpoint(checkpoint) => {
            assert_eq!(checkpoint.project_id, "anvil-web");
            assert!(!checkpoint.outstanding_actions.is_empty());
            checkpoint.checkpoint_id
        }
        other => panic!("expected ExecutionCheckpoint, got {other:?}"),
    };

    match req(
        &rt,
        ClientRequest::AssessCheckpointRecovery {
            checkpoint_id: cp_id.clone(),
        },
    )
    .await
    {
        ClientResponsePayload::CheckpointRecoveryAssessment(assessment) => {
            assert_eq!(assessment.checkpoint_id, cp_id);
            assert!(!assessment.still_outstanding_actions.is_empty());
        }
        other => panic!("expected CheckpointRecoveryAssessment, got {other:?}"),
    }

    // ANV-21: Live Intervention Mode (pause, resume, change model, update instructions, stop message work)
    match req(
        &rt,
        ClientRequest::ExecuteIntervention {
            action: InterventionActionDto::PauseAgent {
                project_id: "anvil-web".into(),
                harness: None,
                thread_id: None,
            },
        },
    )
    .await
    {
        ClientResponsePayload::Intervention(intervention) => {
            // Project feeder paused; with no live builder thread active, ack is truthfully Delivered.
            assert!(matches!(
                intervention.ack_status,
                InterventionAckStatus::Delivered | InterventionAckStatus::Acknowledged
            ));
            let proj = rt
                .registry()
                .get_project(&pid)
                .await
                .expect("get project")
                .expect("project exists");
            assert!(proj.properties.builder_paused);
        }
        other => panic!("expected Intervention, got {other:?}"),
    }

    match req(
        &rt,
        ClientRequest::ExecuteIntervention {
            action: InterventionActionDto::UpdateInstructions {
                project_id: "anvil-web".into(),
                work_item_id: Some(wi.id.to_string()),
                harness: None,
                directive: "Use semantic tables for invoice rows".into(),
            },
        },
    )
    .await
    {
        ClientResponsePayload::Intervention(intervention) => {
            // Truthful ANV-21 ack: no live builder thread is currently running, so steering is persisted as Delivered (not falsely Acknowledged).
            assert_eq!(intervention.ack_status, InterventionAckStatus::Delivered);
        }
        other => panic!("expected Intervention for steering, got {other:?}"),
    }

    match req(
        &rt,
        ClientRequest::ExecuteIntervention {
            action: InterventionActionDto::StopMessageWork {
                message_id: msg_id.clone(),
                reason: Some("Operator cancelled".into()),
            },
        },
    )
    .await
    {
        ClientResponsePayload::Intervention(intervention) => {
            assert_eq!(intervention.ack_status, InterventionAckStatus::Acknowledged);
        }
        other => panic!("expected Intervention for stop_message_work, got {other:?}"),
    }

    // ANV-22: Cluster capacity report & placement reasons
    match req(&rt, ClientRequest::GetClusterCapacityReport { refresh_quotas: false }).await {
        ClientResponsePayload::ClusterCapacityReport(report) => {
            assert!(!report.machines.is_empty());
            assert_eq!(report.machines[0].node_label, "ubuntu-wsl");
            assert!(report.machines[0].online);
        }
        other => panic!("expected ClusterCapacityReport, got {other:?}"),
    }

    // ANV-24: Branch from historical point into isolated alternative execution profile
    match req(
        &rt,
        ClientRequest::BranchFromHistory {
            name: "alt-experiment".into(),
            source_snapshot_id: None,
            up_to_seq: Some(3),
            description: Some("Try alternative architecture".into()),
            switch_immediately: false,
        },
    )
    .await
    {
        ClientResponsePayload::HistoricalBranch(branch) => {
            assert_eq!(branch.profile_name, "alt-experiment");
            assert_eq!(branch.branched_at_seq, Some(3));
            assert!(!branch.switched);
        }
        other => panic!("expected HistoricalBranch, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn p1_regression_suite_dependencies_branch_rewind_exact_ids_and_all_roles() {
    let dir = temp_dir("regressions");
    let rt = AnvilRuntime::start(test_config(dir.clone(), "node-ubuntu"))
        .await
        .expect("start runtime");

    let pid = ProjectId::new("anvil-core");
    rt.registry()
        .register_project(
            Project::new("anvil-core", "Anvil Core")
                .with_summary("Core harness")
                .with_default_agent("codex"),
        )
        .await
        .expect("register project");

    // 1. ANV-18: `activate_next_work` MUST respect `depends_on`!
    let w1 = rt
        .registry()
        .enqueue(&pid, NewWorkItem::new("Base migration", "Create schema").with_priority(10))
        .await
        .expect("enqueue w1");
    let mut w2_new = NewWorkItem::new("Dependent UI", "Depends on base migration").with_priority(99);
    w2_new.depends_on = vec![w1.id.clone()];
    let w2 = rt
        .registry()
        .enqueue(&pid, w2_new)
        .await
        .expect("enqueue w2");

    // Even though w2 has priority 99 > 10, w1 MUST be claimed first because w2 depends on w1!
    let first_claimed = rt
        .registry()
        .claim_next(&pid)
        .await
        .expect("claim first")
        .expect("item claimed");
    assert_eq!(first_claimed.id, w1.id, "dependent item must not bypass unfinished dependency");

    // While w1 is in_progress (not completed), claiming next must NOT claim w2!
    let blocked_claim = rt.registry().claim_next(&pid).await.expect("claim while blocked");
    assert!(blocked_claim.is_none(), "dependent item w2 must remain blocked until w1 completes");

    // Complete w1 -> now w2 becomes claimable!
    rt.registry()
        .complete(&pid, &w1.id, "Schema created", None)
        .await
        .expect("complete w1");
    let second_claimed = rt
        .registry()
        .claim_next(&pid)
        .await
        .expect("claim second")
        .expect("w2 now unblocked");
    assert_eq!(second_claimed.id, w2.id);

    // 2. ANV-20: Inspect context composition across ALL 11 AI roles cleanly
    for role in [
        "project_manager",
        "builder",
        "specialist",
        "system_ops",
        "readonly_pm",
        "human_trier",
        "categorizer",
        "general_q",
        "lookback",
        "goal_director",
        "outbound_composer",
    ] {
        match req(
            &rt,
            ClientRequest::InspectContextComposition {
                project_id: Some("anvil-core".into()),
                target_role: role.into(),
                harness: None,
            },
        )
        .await
        {
            ClientResponsePayload::ContextComposition(report) => {
                assert_eq!(report.target_role, role);
                assert!(
                    !report.composed_prompt_preview.trim().is_empty(),
                    "role `{role}` should expose a composed prompt preview"
                );
                assert!(
                    report.token_breakdown.total_estimated_tokens > 0,
                    "role `{role}` should estimate positive token usage"
                );
            }
            other => panic!("expected ContextComposition for `{role}`, got {other:?}"),
        }
    }

    // 3. ANV-21: ModifyScope defaults to active item when work_item_id is omitted
    match req(
        &rt,
        ClientRequest::ExecuteIntervention {
            action: InterventionActionDto::ModifyScope {
                project_id: "anvil-core".into(),
                work_item_id: None,
                owned_paths: Some(vec!["src/ui/**".into()]),
                access: Some("read_write".into()),
                prompt_override: Some("Scoped to src/ui/** only".into()),
                priority: Some(77),
            },
        },
    )
    .await
    {
        ClientResponsePayload::Intervention(iv) => {
            assert_eq!(iv.ack_status, InterventionAckStatus::Delivered);
        }
        other => panic!("expected Intervention for ModifyScope, got {other:?}"),
    }
    let w2_detail = match req(
        &rt,
        ClientRequest::GetWorkItemDetail {
            project_id: "anvil-core".into(),
            work_item_id: w2.id.to_string(),
        },
    )
    .await
    {
        ClientResponsePayload::WorkItemDetail(d) => d,
        other => panic!("expected WorkItemDetail, got {other:?}"),
    };
    assert_eq!(w2_detail.priority, 77);
    assert!(w2_detail.prompt.contains("Scoped to src/ui/** only"));

    // 4. ANV-14: Builder bay without builder spans must NOT leak PM spans
    match req(
        &rt,
        ClientRequest::InspectBuildingExecution {
            building_id: "builder:anvil-core:codex".into(),
            limit: 10,
        },
    )
    .await
    {
        ClientResponsePayload::BuildingDebugSnapshot(snap) => {
            assert_eq!(snap.project_id.as_deref(), Some("anvil-core"));
            assert!(
                snap.recent_spans.iter().all(|s| s.kind == "builder"),
                "builder bay inspector must never mix non-builder spans"
            );
        }
        other => panic!("expected BuildingDebugSnapshot, got {other:?}"),
    }

    // 5. ANV-24: Branch from historical point BEFORE a second project existed & verify genuine rewind!
    let events_before = match req(
        &rt,
        ClientRequest::FetchEventsPage {
            after_seq: 0,
            limit: 500,
            destination: None,
            topics: Vec::new(),
        },
    )
    .await
    {
        ClientResponsePayload::EventsPage { events, .. } => {
            events.last().map(|e| e.cursor.seq).unwrap_or(0)
        }
        other => panic!("expected EventsPage, got {other:?}"),
    };
    rt.registry()
        .register_project(
            Project::new("later-proj", "Later Project")
                .with_summary("Created AFTER branch point")
                .with_default_agent("codex"),
        )
        .await
        .expect("register later-proj");

    match req(
        &rt,
        ClientRequest::BranchFromHistory {
            name: "rewind-verify".into(),
            source_snapshot_id: None,
            up_to_seq: Some(events_before),
            description: Some("Rewind before later-proj existed".into()),
            switch_immediately: true,
        },
    )
    .await
    {
        ClientResponsePayload::HistoricalBranch(branch) => {
            assert_eq!(branch.profile_name, "rewind-verify");
            assert_eq!(branch.branched_at_seq, Some(events_before));
            assert!(branch.switched, "switch_immediately=true must switch cleanly after rewind");
        }
        other => panic!("expected HistoricalBranch with switch_immediately=true, got {other:?}"),
    }

    let projects_after_switch = rt.registry().list_projects().await.expect("list projects");
    assert!(
        projects_after_switch.iter().any(|p| p.id.as_str() == "anvil-core"),
        "historical branch must preserve projects existing at branch point"
    );
    assert!(
        !projects_after_switch.iter().any(|p| p.id.as_str() == "later-proj"),
        "historical branch MUST rewind away projects created after `up_to_seq`"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn execution_inbox_failed_message_work_dismissal_and_blocked_dep_cancel() {
    use anvil_protocol::{ChatProcessingStage, DaemonEvent, InboxCategory, InboxSeverity};

    let dir = temp_dir("inbox-universal");
    let rt = AnvilRuntime::start(test_config(dir.clone(), "node-inbox-test"))
        .await
        .expect("start runtime");

    let pid = ProjectId::new("inbox-proj");
    rt.registry()
        .register_project(
            Project::new("inbox-proj", "Inbox Proj")
                .with_summary("Project for Execution Inbox tests")
                .with_default_agent("codex"),
        )
        .await
        .expect("register project");

    // 1. Failed work item surfaces with `dismiss_inbox_entry` (with fingerprint) and disappears when dismissed.
    let w_fail = rt
        .registry()
        .enqueue(&pid, NewWorkItem::new("Flaky migration", "Run db migrate"))
        .await
        .expect("enqueue fail item");
    rt.registry()
        .claim_next(&pid)
        .await
        .expect("claim fail item");
    // 2. Queue while the prerequisite is open, then fail it to exercise blocked-work cancellation.
    let mut dep_nwi = NewWorkItem::new("Post-migration smoke", "Verify schema");
    dep_nwi.depends_on = vec![w_fail.id.clone()];
    let w_dep = rt
        .registry()
        .enqueue(&pid, dep_nwi)
        .await
        .expect("enqueue dep item");

    rt.registry()
        .fail(&pid, &w_fail.id, "migration script exited 1")
        .await
        .expect("fail item");

    // 3. Post-ingest failed chat message surfaces in FailedTask with `retry_message` and `dismiss_inbox_entry`.
    let failed_msg_id = "msg-failed-001".to_string();
    rt.emit_event(DaemonEvent::MessageProcessingFailed {
        burst_id: Some(Uuid::new_v4().to_string()),
        message_ids: vec![failed_msg_id.clone()],
        destination: "local_chat".into(),
        stage: ChatProcessingStage::Responder,
        error: "provider timed out after 30s".into(),
        actionable_hint: "Retry or switch model".into(),
        retryable: true,
        failed_at: chrono::Utc::now(),
    })
    .expect("emit failed message");

    let inbox = match req(&rt, ClientRequest::GetExecutionInbox).await {
        ClientResponsePayload::ExecutionInbox(i) => i,
        other => panic!("expected ExecutionInbox, got {other:?}"),
    };

    let failed_work_entry = inbox
        .entries
        .iter()
        .find(|e| e.id == format!("failed_work:inbox-proj:{}", w_fail.id))
        .expect("failed_work entry must appear in inbox");
    assert_eq!(failed_work_entry.category, InboxCategory::FailedTask);
    let dismiss_act = failed_work_entry
        .actions
        .iter()
        .find(|a| a.kind == "dismiss_inbox_entry")
        .expect("failed_work must offer dismiss_inbox_entry");
    let fp = dismiss_act
        .payload
        .get("fingerprint")
        .and_then(|v| v.as_str())
        .map(ToString::to_string);

    let blocked_dep_entry = inbox
        .entries
        .iter()
        .find(|e| e.id == format!("blocked_dep:inbox-proj:{}", w_dep.id))
        .expect("blocked_dep entry must appear in inbox");
    assert!(
        blocked_dep_entry
            .actions
            .iter()
            .any(|a| a.kind == "cancel_work"),
        "blocked_dep must offer cancel_work"
    );

    let failed_msg_entry = inbox
        .entries
        .iter()
        .find(|e| e.id == format!("failed_message:{failed_msg_id}"))
        .expect("failed_message entry must appear in inbox");
    assert_eq!(failed_msg_entry.category, InboxCategory::FailedTask);
    assert_eq!(failed_msg_entry.severity, InboxSeverity::High);
    assert!(failed_msg_entry.actions.iter().any(|a| a.kind == "retry_message"));
    assert!(failed_msg_entry
        .actions
        .iter()
        .any(|a| a.kind == "dismiss_inbox_entry"));

    // Dismiss failed_work with its fingerprint -> disappears from inbox!
    let _ = req(
        &rt,
        ClientRequest::DismissInboxEntry {
            entry_id: failed_work_entry.id.clone(),
            fingerprint: fp,
            snooze_secs: None,
        },
    )
    .await;

    // Emit MessageProcessingRetrying -> failed_message disappears automatically!
    rt.emit_event(DaemonEvent::MessageProcessingRetrying {
        message_id: failed_msg_id.clone(),
        destination: "local_chat".into(),
    })
    .expect("emit retrying");

    let inbox_after = match req(&rt, ClientRequest::GetExecutionInbox).await {
        ClientResponsePayload::ExecutionInbox(i) => i,
        other => panic!("expected ExecutionInbox, got {other:?}"),
    };
    assert!(
        !inbox_after
            .entries
            .iter()
            .any(|e| e.id == failed_work_entry.id),
        "dismissed failed_work must not re-appear while fingerprint is unchanged"
    );
    assert!(
        !inbox_after
            .entries
            .iter()
            .any(|e| e.id == format!("failed_message:{failed_msg_id}")),
        "retried failed_message must clear automatically"
    );

    rt.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
