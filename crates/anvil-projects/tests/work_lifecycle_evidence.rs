use std::sync::Arc;

use anvil_projects::{
    InMemoryKnowledgeBase, InMemoryProjectStore, NewWorkItem, NoopGitLogReader, Project,
    ProjectId, ProjectRegistry, ProjectStore, WorkItemStatus, WorkReviewStatus,
    WorkVerificationEvidence,
};
#[cfg(feature = "sqlite")]
use anvil_projects::SqliteProjectStore;
use chrono::Utc;
use uuid::Uuid;

async fn run_work_lifecycle_suite(store: Arc<dyn ProjectStore>) {
    let kb = Arc::new(InMemoryKnowledgeBase::new());
    let git = Arc::new(NoopGitLogReader);
    let reg = ProjectRegistry::new(store, kb, git);

    let proj = Project::new("billing-api", "Billing API").with_default_agent("codex");
    reg.register_project(proj).await.expect("register project");
    let pid = ProjectId::new("billing-api");

    // 1. Enqueue upstream dependency item + main work item with original request & creation reason
    let dep = reg
        .enqueue(&pid, NewWorkItem::new("Add schema migration", "Create invoices table"))
        .await
        .expect("enqueue dep");

    let mut main_new = NewWorkItem::new(
        "Implement invoice PDF export",
        "Render invoice PDF and expose /invoices/:id.pdf",
    );
    main_new.original_request = Some("Please let customers download PDF invoices".into());
    main_new.creation_reason = Some("Direct user request routed to billing-api".into());
    main_new.depends_on = vec![dep.id.clone()];
    let item = reg.enqueue(&pid, main_new).await.expect("enqueue main");

    assert_eq!(
        item.original_request.as_deref(),
        Some("Please let customers download PDF invoices")
    );
    assert_eq!(item.depends_on, vec![dep.id.clone()]);
    assert!(!item.lifecycle_history.is_empty());

    // 2. Record assignment, machine, thread, and modified files
    let assigned = reg
        .update_work_assignment(
            &pid,
            &item.id,
            Some("archlinux".into()),
            Some("thread-codex-1".into()),
            Some("codex".into()),
            vec!["src/pdf.rs".into(), "src/routes.rs".into()],
        )
        .await
        .expect("update assignment");
    assert_eq!(assigned.assigned_machine.as_deref(), Some("archlinux"));
    assert_eq!(assigned.assigned_thread_id.as_deref(), Some("thread-codex-1"));
    assert_eq!(assigned.files_modified.len(), 2);

    // 3. Claim & complete dep, then claim & complete main item -> review_status becomes PendingReview
    let claimed_dep = reg.claim_next(&pid).await.expect("claim dep").expect("dep claimed");
    assert_eq!(claimed_dep.id, dep.id);
    reg.complete(&pid, &dep.id, "Schema migration applied", None)
        .await
        .expect("complete dep");

    let claimed_main = reg.claim_next(&pid).await.expect("claim main").expect("main claimed");
    assert_eq!(claimed_main.id, item.id);
    let completed = reg
        .complete(&pid, &item.id, "Exported PDF invoices with tests passing", None)
        .await
        .expect("complete item");
    assert_eq!(completed.status, WorkItemStatus::Completed);
    assert_eq!(completed.review_status, WorkReviewStatus::PendingReview);

    // 4. Record ANV-23 verification evidence
    let evidenced = reg
        .record_verification_evidence(
            &pid,
            &item.id,
            WorkVerificationEvidence {
                id: "ev-1".into(),
                kind: "deployment_check".into(),
                title: "Live PDF endpoint verification".into(),
                summary: "GET /invoices/42.pdf returned 200 application/pdf".into(),
                status: "passed".into(),
                before_artifact: None,
                after_artifact: Some("/tmp/invoice-42.pdf".into()),
                running_version: Some("v0.4.2".into()),
                observed_behavior: Some("Valid 2-page PDF rendered in 42ms".into()),
                command: Some("curl -I http://127.0.0.1:8080/invoices/42.pdf".into()),
                exit_code: Some(0),
                recorded_by: Some("human_trier".into()),
                recorded_at: Utc::now(),
            },
        )
        .await
        .expect("record evidence");
    assert_eq!(evidenced.verification_evidence.len(), 1);
    assert_eq!(
        evidenced.verification_evidence[0].running_version.as_deref(),
        Some("v0.4.2")
    );

    // 5. Reopen when evidence does not satisfy request
    let reopened = reg
        .reopen(
            &pid,
            &item.id,
            "Currency symbol missing on EUR invoices",
            "operator",
        )
        .await
        .expect("reopen item");
    assert_eq!(reopened.status, WorkItemStatus::Queued);
    assert_eq!(reopened.review_status, WorkReviewStatus::Reopened);
    assert_eq!(reopened.reopen_count, 1);
    assert_eq!(
        reopened.last_reopen_reason.as_deref(),
        Some("Currency symbol missing on EUR invoices")
    );

    // 6. Update scope & approve after second completion
    let scoped = reg
        .update_work_scope(
            &pid,
            &item.id,
            None,
            Some("Include localized currency symbol on all invoice line items".into()),
            Some(95),
            None,
            "operator",
        )
        .await
        .expect("update scope");
    assert_eq!(scoped.priority, 95);

    let reclaimed = reg
        .claim_next(&pid)
        .await
        .expect("reclaim reopened")
        .expect("reopened item claimed");
    assert_eq!(reclaimed.id, item.id);
    reg.complete(&pid, &item.id, "Fixed EUR currency formatting", None)
        .await
        .expect("complete 2nd time");
    let approved = reg
        .set_work_review_status(
            &pid,
            &item.id,
            WorkReviewStatus::Approved,
            Some("Verified EUR & USD PDFs".into()),
            "operator",
        )
        .await
        .expect("approve review");
    assert_eq!(approved.review_status, WorkReviewStatus::Approved);

    // Reload from store to confirm durable metadata_json round-trip
    let fetched = reg
        .get_work_item(&pid, &item.id)
        .await
        .expect("get work item")
        .expect("item exists");
    assert_eq!(fetched.reopen_count, 1);
    assert_eq!(fetched.verification_evidence.len(), 1);
    assert_eq!(fetched.review_status, WorkReviewStatus::Approved);
    assert!(fetched.lifecycle_history.len() >= 6);
}

#[tokio::test]
async fn work_item_lifecycle_and_evidence_in_memory() {
    run_work_lifecycle_suite(Arc::new(InMemoryProjectStore::new())).await;
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn work_item_lifecycle_and_evidence_sqlite() {
    let db_path = std::env::temp_dir().join(format!(
        "anvil-projects-lifecycle-{}.db",
        Uuid::new_v4().simple()
    ));
    let store = SqliteProjectStore::open(&db_path).expect("open sqlite store");
    run_work_lifecycle_suite(Arc::new(store)).await;
    let _ = std::fs::remove_file(&db_path);
}

#[tokio::test]
async fn cancel_warns_on_open_dependents_and_superseder_remaps_deduplicated() {
    let reg = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(NoopGitLogReader),
    );
    reg.register_project(Project::new("atlas", "Atlas").with_default_agent("codex"))
        .await
        .expect("register project");
    let pid = ProjectId::new("atlas");

    let old_dep = reg
        .enqueue(&pid, NewWorkItem::new("Old wave", "old"))
        .await
        .expect("enqueue old");
    let replacement = reg
        .enqueue(&pid, NewWorkItem::new("Replacement wave", "new"))
        .await
        .expect("enqueue replacement");

    let mut downstream_warn = NewWorkItem::new("Downstream warn", "d1");
    downstream_warn.depends_on = vec![old_dep.id.clone()];
    let d1 = reg
        .enqueue(&pid, downstream_warn)
        .await
        .expect("enqueue d1");

    let cancelled_warn = reg
        .cancel(&pid, Some(&old_dep.id), "superseded")
        .await
        .expect("cancel without superseder");
    let warn_summary = cancelled_warn.result_summary.unwrap_or_default();
    assert!(
        warn_summary.contains("WARNING: open dependent(s)")
            && warn_summary.contains(&d1.id.to_string()),
        "expected deadlock warning in summary, got: {warn_summary}"
    );

    let old_dep2 = reg
        .enqueue(&pid, NewWorkItem::new("Old wave 2", "old2"))
        .await
        .expect("enqueue old2");
    let mut downstream_remap = NewWorkItem::new("Downstream remap", "d2");
    downstream_remap.depends_on = vec![old_dep2.id.clone(), replacement.id.clone()];
    let d2 = reg
        .enqueue(&pid, downstream_remap)
        .await
        .expect("enqueue d2");

    let cancelled_remap = reg
        .cancel_with_superseder(&pid, Some(&old_dep2.id), "continued", Some(&replacement.id))
        .await
        .expect("cancel with superseder");
    assert!(
        cancelled_remap
            .result_summary
            .unwrap_or_default()
            .contains(&replacement.id.to_string())
    );
    let updated_d2 = reg
        .get_work_item(&pid, &d2.id)
        .await
        .expect("get d2")
        .expect("d2 exists");
    assert_eq!(updated_d2.depends_on, vec![replacement.id]);
    assert!(updated_d2
        .lifecycle_history
        .iter()
        .any(|e| e.kind == "dependency_remapped"));
}

#[tokio::test]
async fn dependency_edits_and_supersession_reject_cycles_missing_and_closed_nodes() {
    use anvil_projects::WorkItemId;
    let reg = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(NoopGitLogReader),
    );
    let pid = ProjectId::new("dag");
    reg.register_project(Project::new(pid.clone(), "DAG"))
        .await
        .unwrap();
    let mut input = NewWorkItem::new("A", "A");
    input.depends_on = vec![WorkItemId::new("wi-1")];
    assert!(reg.enqueue(&pid, input).await.is_err());
    let a = reg.enqueue(&pid, NewWorkItem::new("A", "A")).await.unwrap();
    let mut child = NewWorkItem::new("B", "B");
    child.depends_on = vec![a.id.clone()];
    let b = reg.enqueue(&pid, child).await.unwrap();
    let mut grandchild = NewWorkItem::new("C", "C");
    grandchild.depends_on = vec![b.id.clone()];
    let c = reg.enqueue(&pid, grandchild).await.unwrap();
    for id in [&a.id, &b.id, &c.id, &WorkItemId::new("missing")] {
        assert!(
            reg.cancel_with_superseder(&pid, Some(&a.id), "bad", Some(id))
                .await
                .is_err()
        );
        assert!(
            reg.update_work_scope(
                &pid,
                &a.id,
                None,
                None,
                None,
                Some(vec![id.clone()]),
                "test"
            )
            .await
            .is_err()
        );
    }
    for status in [
        WorkItemStatus::Failed,
        WorkItemStatus::Cancelled,
        WorkItemStatus::Completed,
    ] {
        let d = reg.enqueue(&pid, NewWorkItem::new("D", "D")).await.unwrap();
        reg.sync_work_status(&pid, &d.id, status, None)
            .await
            .unwrap();
        assert!(
            reg.update_work_scope(&pid, &d.id, None, None, Some(2), None, "test")
                .await
                .is_err()
        );
        assert!(
            reg.cancel_with_superseder(&pid, Some(&a.id), "bad", Some(&d.id))
                .await
                .is_err()
        );
        let mut input = NewWorkItem::new("E", "E");
        input.depends_on = vec![d.id];
        assert!(reg.enqueue(&pid, input).await.is_err());
    }
    assert_eq!(
        reg.get_work_item(&pid, &b.id)
            .await
            .unwrap()
            .unwrap()
            .depends_on,
        vec![a.id]
    );
}

#[tokio::test]
async fn settlement_prunes_only_completed_claims_and_stale_writes_lose() {
    use anvil_projects::{HarnessKind, LeaseState, StackLease, WorkerId};
    let store = Arc::new(InMemoryProjectStore::new());
    let reg = ProjectRegistry::new(
        store.clone(),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(NoopGitLogReader),
    );
    let pid = ProjectId::new("partial");
    reg.register_project(Project::new(pid.clone(), "Partial"))
        .await
        .unwrap();
    let a = reg.enqueue(&pid, NewWorkItem::new("A", "A")).await.unwrap();
    let b = reg.enqueue(&pid, NewWorkItem::new("B", "B")).await.unwrap();
    let stale = reg
        .sync_work_status(&pid, &a.id, WorkItemStatus::Active, None)
        .await
        .unwrap();
    reg.sync_work_status(&pid, &b.id, WorkItemStatus::Active, None)
        .await
        .unwrap();
    let lease = StackLease::new(
        "lease",
        pid.clone(),
        "t",
        WorkerId::local(),
        HarnessKind::Codex,
        1,
        vec![a.id.clone(), b.id.clone()],
    );
    reg.upsert_lease(lease).await.unwrap();
    let (items, mut remaining) = reg
        .settle_work_for_lease(
            &pid,
            "lease",
            Some("t"),
            &[a.id.clone(), a.id.clone()],
            WorkItemStatus::Completed,
            Some("done"),
            None,
        )
        .await
        .unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(remaining.claimed_work_ids, vec![b.id.clone()]);
    let mut late = stale.clone();
    late.progress_note = Some("late progress".into());
    assert!(
        store
            .compare_and_update_work(&[(stale, late)], None)
            .await
            .is_err()
    );
    assert_eq!(
        reg.get_work_item(&pid, &a.id)
            .await
            .unwrap()
            .unwrap()
            .status,
        WorkItemStatus::Completed
    );
    reg.reopen(&pid, &a.id, "retry", "test").await.unwrap();
    remaining.state = LeaseState::Fenced;
    reg.upsert_lease(remaining.clone()).await.unwrap();
    assert!(reg.claim_next(&pid).await.unwrap().is_none());
    assert!(reg.cancel(&pid, Some(&b.id), "interrupt").await.is_err());
    reg.release_interrupted_lease(remaining, "stop")
        .await
        .unwrap();
    assert_eq!(reg.project_stack(&pid).await.unwrap().queued.len(), 2);
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn independent_connections_serialize_drain_claims_and_terminal_writers() {
    let path = std::env::temp_dir().join(format!("cas-{}.db", Uuid::new_v4()));
    let left = Arc::new(SqliteProjectStore::open(&path).unwrap());
    let right = SqliteProjectStore::open(&path).unwrap();
    let reg = ProjectRegistry::new(
        left.clone(),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(NoopGitLogReader),
    );
    let pid = ProjectId::new("race");
    reg.register_project(Project::new(pid.clone(), "Race"))
        .await
        .unwrap();
    let item = reg.enqueue(&pid, NewWorkItem::new("A", "A")).await.unwrap();
    assert!(!left.claim_stack_drain(&pid, "a", "wi-1#0").await.unwrap());
    let mut done = item.clone();
    done.status = WorkItemStatus::Completed;
    done.updated_at = Utc::now();
    let mut cancelled = done.clone();
    cancelled.status = WorkItemStatus::Cancelled;
    let first = [(item.clone(), done)];
    let second = [(item.clone(), cancelled)];
    let (a, b) = tokio::join!(
        left.compare_and_update_work(&first, None),
        right.compare_and_update_work(&second, None),
    );
    assert_ne!(a.is_ok(), b.is_ok());
    let mut late = item.clone();
    late.progress_note = Some("late progress".into());
    assert!(
        right
            .compare_and_update_work(&[(item, late)], None)
            .await
            .is_err()
    );
    reg.set_stack_drain_watermark(&pid, "wi-1").await.unwrap();
    assert!(
        !left
            .claim_stack_drain(&pid, "first", "wi-1#0")
            .await
            .unwrap()
    );
    let (a, b) = tokio::join!(
        left.claim_stack_drain(&pid, "second", "wi-1#0"),
        right.claim_stack_drain(&pid, "second", "wi-1#0"),
    );
    assert_ne!(a.unwrap(), b.unwrap());
    assert!(
        !right
            .claim_stack_drain(&pid, "first", "wi-1#0")
            .await
            .unwrap()
    );
    drop((reg, left, right));
    let _ = std::fs::remove_file(path);
}
