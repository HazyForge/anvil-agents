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
