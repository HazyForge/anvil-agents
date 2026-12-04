use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use anvil_projects::{
    GitLogReader, InMemoryKnowledgeBase, InMemoryProjectStore, KnowledgeBase, LocalGitLogReader,
    MarkdownKb, NewWorkItem, NoopGitLogReader, Project, ProjectError, ProjectEvent, ProjectId,
    ProjectRegistry, ProjectStore, WorkItemId, WorkItemStatus,
};
#[cfg(feature = "sqlite")]
use anvil_projects::SqliteProjectStore;
use chrono::{Duration, Utc};
use tokio::sync::broadcast::error::TryRecvError;
use uuid::Uuid;

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Shared conformance suite run identically against every [`ProjectStore`] adapter.
async fn run_project_store_conformance(store: Arc<dyn ProjectStore>) {
    let base_time = Utc::now() - Duration::minutes(10);

    let mut hazy = Project::new("Hazy Trade", "Hazy Trade")
        .with_aliases(["hazy trade", "hazy-trade-next"])
        .with_summary("Rust trading engine migration")
        .with_default_agent("codex");
    hazy.created_at = base_time;
    hazy.updated_at = base_time;
    hazy.last_active_at = base_time;

    let mut scout = Project::new("scout", "HazyForge Scout")
        .with_aliases(["hazyforge scout"])
        .with_summary("Monitoring & web intelligence worker");
    scout.created_at = base_time + Duration::seconds(30);
    scout.updated_at = base_time + Duration::seconds(30);
    scout.last_active_at = base_time + Duration::seconds(30);

    store.upsert_project(&hazy).await.unwrap();
    store.upsert_project(&scout).await.unwrap();

    // Label / alias matching edge cases.
    let loaded_hazy = store.get_project(&hazy.id).await.unwrap().unwrap();
    assert_eq!(loaded_hazy.id.as_str(), "hazy-trade");
    assert!(loaded_hazy.matches_label("hazy-trade"));
    assert!(loaded_hazy.matches_label("Hazy Trade"));
    assert!(loaded_hazy.matches_label("hazy-trade-next"));
    assert!(loaded_hazy.matches_label("hazy trade next"));
    assert!(!loaded_hazy.matches_label(""));
    assert!(!loaded_hazy.matches_label("---"));
    assert!(!loaded_hazy.matches_label("scout"));

    // Ordering: most recently active first (scout > hazy initially).
    let list = store.list_projects().await.unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].id.as_str(), "scout");
    assert_eq!(list[1].id.as_str(), "hazy-trade");

    // Touching hazy promotes it above scout in list_projects and global_context.
    store.touch_project(&hazy.id).await.unwrap();
    let global = store.global_context(5).await.unwrap();
    assert_eq!(global.projects[0].project.id.as_str(), "hazy-trade");
    assert_eq!(global.projects[1].project.id.as_str(), "scout");
    assert!(global.find_by_label("hazy trade next").is_some());

    // Empty queue activation returns Ok(None).
    assert!(store.activate_next_work(&hazy.id).await.unwrap().is_none());

    // Independent monotonic wi-N counters per project + priority/FIFO ordering.
    let w1 = store
        .enqueue_work(
            &hazy.id,
            NewWorkItem::new("Normal task 1", "Do normal task 1").with_priority(0),
        )
        .await
        .unwrap();
    let w2 = store
        .enqueue_work(
            &hazy.id,
            NewWorkItem::new("Urgent task", "Do urgent fix first")
                .with_priority(10)
                .with_source_messages(["msg-1", "msg-2"]),
        )
        .await
        .unwrap();
    let w3 = store
        .enqueue_work(
            &hazy.id,
            NewWorkItem::new("Normal task 2", "Do normal task 2").with_priority(0),
        )
        .await
        .unwrap();
    let scout_w1 = store
        .enqueue_work(&scout.id, NewWorkItem::new("Scout task", "Check scraper"))
        .await
        .unwrap();

    assert_eq!(w1.id.as_str(), "wi-1");
    assert_eq!(w1.agent_name, "codex"); // inherited default_agent
    assert_eq!(w2.id.as_str(), "wi-2");
    assert_eq!(w3.id.as_str(), "wi-3");
    assert_eq!(scout_w1.id.as_str(), "wi-1"); // independent per-project sequence
    assert_eq!(scout_w1.agent_name, "default");

    // Stack queue order: w2 (p=10), w1 (p=0, seq=1), w3 (p=0, seq=3).
    let stack = store.project_stack(&hazy.id, 5).await.unwrap();
    assert!(stack.active.is_none());
    let queued_ids: Vec<&str> = stack.queued.iter().map(|w| w.id.as_str()).collect();
    assert_eq!(queued_ids, vec!["wi-2", "wi-1", "wi-3"]);
    assert_eq!(stack.top().unwrap().id.as_str(), "wi-2");

    // Atomic activate_next_work promotes w2 (highest priority).
    let activated = store.activate_next_work(&hazy.id).await.unwrap().unwrap();
    assert_eq!(activated.id.as_str(), "wi-2");
    assert_eq!(activated.status, WorkItemStatus::Active);
    assert_eq!(activated.source_message_ids, vec!["msg-1", "msg-2"]);

    // Strict max-1-active invariant: second call while wi-2 is Active MUST return None.
    assert!(store.activate_next_work(&hazy.id).await.unwrap().is_none());

    // Complete wi-2, then verify wi-1 (FIFO) activates next, not wi-3.
    let mut done_w2 = activated;
    done_w2.status = WorkItemStatus::Completed;
    done_w2.result_summary = Some("Fixed urgent issue".to_string());
    done_w2.updated_at = Utc::now();
    store.update_work_item(&done_w2).await.unwrap();

    let next_active = store.activate_next_work(&hazy.id).await.unwrap().unwrap();
    assert_eq!(next_active.id.as_str(), "wi-1");

    // recent_terminal_limit = 1 caps terminal history cleanly.
    let stack_after = store.project_stack(&hazy.id, 1).await.unwrap();
    assert_eq!(stack_after.active.as_ref().unwrap().id.as_str(), "wi-1");
    assert_eq!(stack_after.queued.len(), 1);
    assert_eq!(stack_after.queued[0].id.as_str(), "wi-3");
    assert_eq!(stack_after.recent_terminal.len(), 1);
    assert_eq!(stack_after.recent_terminal[0].id.as_str(), "wi-2");

    // Missing project returns ProjectNotFound.
    let missing = ProjectId::new("does-not-exist");
    assert!(matches!(
        store.activate_next_work(&missing).await,
        Err(ProjectError::ProjectNotFound(_))
    ));
    assert!(matches!(
        store.enqueue_work(&missing, NewWorkItem::new("x", "y")).await,
        Err(ProjectError::ProjectNotFound(_))
    ));
}

#[tokio::test]
async fn in_memory_project_store_conformance() {
    let store: Arc<dyn ProjectStore> = Arc::new(InMemoryProjectStore::new());
    run_project_store_conformance(store).await;
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_project_store_conformance() {
    let store: Arc<dyn ProjectStore> =
        Arc::new(SqliteProjectStore::in_memory().expect("open in-memory sqlite"));
    run_project_store_conformance(store).await;
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_cold_restart_preserves_stack_steering_summary_and_kb() {
    let tmp = TempDirGuard::new("anvil-projects-restart");
    let db_path = tmp.path().join("state").join("projects.db");

    let hazy_id = ProjectId::new("hazy-trade");
    let scout_id = ProjectId::new("scout");

    // Session 1: register projects, build stack, steer, update progress & KB, then drop everything.
    {
        let store = Arc::new(SqliteProjectStore::open(&db_path).expect("open sqlite file"));
        let kb = Arc::new(MarkdownKb::new(tmp.path()));
        let git = Arc::new(NoopGitLogReader);
        let registry = ProjectRegistry::new(store, kb, git);

        registry
            .register_project(
                Project::new("hazy-trade", "Hazy Trade")
                    .with_aliases(["hazy trade", "hazy-trade-next"])
                    .with_summary("Initial migration state"),
            )
            .await
            .unwrap();
        registry
            .register_project(Project::new("scout", "Scout").with_summary("Scraper pipeline"))
            .await
            .unwrap();

        let wi1 = registry
            .enqueue(
                &hazy_id,
                NewWorkItem::new(
                    "Rename legacy codebase",
                    "Move hazy-trade-next into hazy-trade",
                )
                .with_source_messages(["m-10"]),
            )
            .await
            .unwrap();
        let wi2 = registry
            .enqueue(
                &hazy_id,
                NewWorkItem::new("Verify Rust tests", "Run cargo test after rename"),
            )
            .await
            .unwrap();
        assert_eq!(wi1.id.as_str(), "wi-1");
        assert_eq!(wi2.id.as_str(), "wi-2");

        let agent = registry.agent_handle(&hazy_id);
        let claimed = agent.claim_next().await.unwrap().unwrap();
        assert_eq!(claimed.id, wi1.id);

        agent
            .update_progress(&wi1.id, "Legacy archived; moving hazy-trade-next files")
            .await
            .unwrap();
        registry
            .steer(
                &hazy_id,
                None,
                "Switch default branch to master and document it in KB",
                vec!["m-11".to_string()],
            )
            .await
            .unwrap();
        agent
            .update_summary("Legacy renamed; hazy-trade-next move in progress on master")
            .await
            .unwrap();
        agent
            .write_kb(
                "conventions",
                "Branch Conventions",
                "Always use `master` instead of `main`.",
            )
            .await
            .unwrap();
    }

    // Session 2: cold restart from the exact same SQLite file + Markdown KB directory.
    {
        let store = Arc::new(SqliteProjectStore::open(&db_path).expect("reopen sqlite file"));
        let kb = Arc::new(MarkdownKb::new(tmp.path()));
        let git = Arc::new(NoopGitLogReader);
        let registry = ProjectRegistry::new(store, kb, git);

        let ctx = registry.global_context().await.unwrap();
        assert_eq!(ctx.projects.len(), 2);
        assert_eq!(ctx.projects[0].project.id, hazy_id);
        assert_eq!(ctx.projects[1].project.id, scout_id);
        assert_eq!(
            ctx.projects[0].project.summary,
            "Legacy renamed; hazy-trade-next move in progress on master"
        );

        let active = ctx.projects[0].stack.active.as_ref().expect("active wi-1");
        assert_eq!(active.id.as_str(), "wi-1");
        assert_eq!(
            active.progress_note.as_deref(),
            Some("Legacy archived; moving hazy-trade-next files")
        );
        assert_eq!(active.steering_notes.len(), 1);
        assert_eq!(
            active.steering_notes[0].directive,
            "Switch default branch to master and document it in KB"
        );
        assert_eq!(active.steering_notes[0].source_message_ids, vec!["m-11"]);

        assert_eq!(ctx.projects[0].stack.queued.len(), 1);
        assert_eq!(ctx.projects[0].stack.queued[0].id.as_str(), "wi-2");

        // Monotonic wi-N counter continues at wi-3 after restart.
        let wi3 = registry
            .enqueue(&hazy_id, NewWorkItem::new("Push tags", "Tag clean cutover"))
            .await
            .unwrap();
        assert_eq!(wi3.id.as_str(), "wi-3");

        // Local .md KB doc survived restart.
        let doc = registry
            .kb()
            .read_doc(&hazy_id, "conventions")
            .await
            .unwrap()
            .expect("conventions.md exists");
        assert!(doc.content.contains("Always use `master` instead of `main`."));
    }
}

#[tokio::test]
async fn coding_agent_handle_updates_global_context_stack_and_kb() {
    let store = Arc::new(InMemoryProjectStore::new());
    let kb = Arc::new(InMemoryKnowledgeBase::new());
    let git = Arc::new(NoopGitLogReader);
    let registry = ProjectRegistry::new(store, kb, git);
    let mut events = registry.subscribe();

    let hazy_id = ProjectId::new("hazy-trade");
    let scout_id = ProjectId::new("scout");

    registry
        .register_project(
            Project::new("hazy-trade", "Hazy Trade")
                .with_aliases(["hazy trade", "hazy-trade-next"])
                .with_default_agent("codex"),
        )
        .await
        .unwrap();
    registry
        .register_project(Project::new("scout", "Scout").with_summary("Scraper jobs"))
        .await
        .unwrap();

    // Alias resolution works via registry.
    let resolved = registry
        .resolve_by_label("hazy trade next")
        .await
        .unwrap()
        .expect("alias resolves");
    assert_eq!(resolved.id, hazy_id);

    // Coordinator queues work on both projects.
    let wi1 = registry
        .enqueue(
            &hazy_id,
            NewWorkItem::new(
                "Promote hazy-trade-next",
                "Rename legacy repo and promote hazy-trade-next",
            )
            .with_source_messages(["m-1"]),
        )
        .await
        .unwrap();
    let wi2 = registry
        .enqueue(
            &hazy_id,
            NewWorkItem::new("Run test suite", "Run cargo test"),
        )
        .await
        .unwrap();
    let scout_wi1 = registry
        .enqueue(
            &scout_id,
            NewWorkItem::new("Check feed parser", "Verify RSS parser"),
        )
        .await
        .unwrap();

    // Coding agent receives a capability-scoped handle bound ONLY to hazy-trade.
    let agent = registry.agent_handle(&hazy_id);
    assert_eq!(agent.project_id(), &hazy_id);

    // 1. Agent claims wi-1 and posts a live progress note.
    let claimed = agent.claim_next().await.unwrap().unwrap();
    assert_eq!(claimed.id, wi1.id);
    agent
        .update_progress(&wi1.id, "Renamed legacy dir; verifying Cargo.toml")
        .await
        .unwrap();

    // Global context immediately renders live progress for Categorizer / status queries.
    let prompt_before_steer = registry.global_context().await.unwrap().render_for_prompt();
    assert!(prompt_before_steer.contains("ACTIVE wi-1: \"Promote hazy-trade-next\" (agent=codex)"));
    assert!(prompt_before_steer.contains("[progress: Renamed legacy dir; verifying Cargo.toml]"));

    // 2. Coordinator steers active wi-1 and amends queued wi-2.
    registry
        .steer(
            &hazy_id,
            None,
            "Change default branch from main to master",
            vec!["m-2".to_string()],
        )
        .await
        .unwrap();
    registry
        .amend_queued(
            &hazy_id,
            &wi2.id,
            "Run cargo test and confirm branch is master",
            Some("Verify tests on master".to_string()),
        )
        .await
        .unwrap();

    let prompt_after_steer = registry.global_context().await.unwrap().render_for_prompt();
    assert!(prompt_after_steer.contains("steer: Change default branch from main to master"));
    assert!(prompt_after_steer.contains("QUEUED: wi-2 (p=0) \"Verify tests on master\""));

    // 3. Agent writes KB convention, queues a follow-up item wi-3, and completes wi-1 with updated summary.
    agent
        .write_kb(
            "git-conventions",
            "Git Conventions",
            "Default branch is `master`.",
        )
        .await
        .unwrap();
    let wi3 = agent
        .queue_followup(NewWorkItem::new(
            "Clean up legacy remote",
            "Prune stale remote branches after cutover",
        ))
        .await
        .unwrap();
    assert_eq!(wi3.id.as_str(), "wi-3");

    let completed = agent
        .complete(
            &wi1.id,
            "Legacy renamed; hazy-trade-next promoted on master.",
            Some("Cutover complete; repo active on master.".to_string()),
        )
        .await
        .unwrap();
    assert_eq!(completed.status, WorkItemStatus::Completed);

    let snap = agent.snapshot().await.unwrap();
    assert_eq!(
        snap.project.summary,
        "Cutover complete; repo active on master."
    );
    assert!(snap.stack.active.is_none());
    assert_eq!(snap.stack.queued.len(), 2);
    assert_eq!(snap.stack.queued[0].id, wi2.id);
    assert_eq!(snap.stack.queued[0].title, "Verify tests on master");
    assert_eq!(snap.stack.queued[1].id, wi3.id);
    assert_eq!(snap.stack.recent_terminal.len(), 1);
    assert_eq!(snap.stack.recent_terminal[0].id, wi1.id);

    // 4. Agent claims wi-2 and fails it; coordinator cancels wi-3 -> stack becomes idle.
    let active_wi2 = agent.claim_next().await.unwrap().unwrap();
    assert_eq!(active_wi2.id, wi2.id);
    let failed_wi2 = agent
        .fail(&wi2.id, "2 integration tests failed due to missing fixture")
        .await
        .unwrap();
    assert_eq!(failed_wi2.status, WorkItemStatus::Failed);

    let cancelled_wi3 = registry
        .cancel(&hazy_id, None, "Defer remote cleanup until tests pass")
        .await
        .unwrap();
    assert_eq!(cancelled_wi3.id, wi3.id);
    assert_eq!(cancelled_wi3.status, WorkItemStatus::Cancelled);

    let final_hazy = registry.project_stack(&hazy_id).await.unwrap();
    assert!(final_hazy.is_idle());
    assert_eq!(final_hazy.open_count(), 0);
    assert_eq!(final_hazy.recent_terminal.len(), 3);

    // Scout stack remained strictly isolated and untouched.
    let scout_stack = registry.project_stack(&scout_id).await.unwrap();
    assert!(scout_stack.active.is_none());
    assert_eq!(scout_stack.queued.len(), 1);
    assert_eq!(scout_stack.queued[0].id, scout_wi1.id);

    // Verify expected lifecycle events were broadcast.
    let mut emitted = Vec::new();
    loop {
        match events.try_recv() {
            Ok(ev) => emitted.push(ev),
            Err(TryRecvError::Empty) => break,
            Err(err) => panic!("unexpected broadcast error: {err}"),
        }
    }
    assert!(emitted.iter().any(|e| matches!(e, ProjectEvent::ProjectUpserted { .. })));
    assert!(emitted.iter().any(|e| matches!(e, ProjectEvent::WorkQueued { .. })));
    assert!(emitted.iter().any(|e| matches!(e, ProjectEvent::WorkActivated { .. })));
    assert!(emitted.iter().any(|e| matches!(e, ProjectEvent::WorkProgressUpdated { .. })));
    assert!(emitted.iter().any(|e| matches!(e, ProjectEvent::WorkSteered { .. })));
    assert!(emitted.iter().any(|e| matches!(e, ProjectEvent::WorkAmended { .. })));
    assert!(emitted.iter().any(|e| matches!(e, ProjectEvent::KbUpdated { .. })));
    assert!(emitted.iter().any(|e| matches!(e, ProjectEvent::ProjectSummaryUpdated { .. })));
    assert!(emitted.iter().any(|e| matches!(e, ProjectEvent::WorkCompleted { .. })));
    assert!(emitted.iter().any(|e| matches!(e, ProjectEvent::WorkFailed { .. })));
    assert!(emitted.iter().any(|e| matches!(e, ProjectEvent::WorkCancelled { .. })));
}

#[tokio::test]
async fn rejects_invalid_transitions_and_inputs() {
    let store = Arc::new(InMemoryProjectStore::new());
    let kb = Arc::new(InMemoryKnowledgeBase::new());
    let git = Arc::new(NoopGitLogReader);
    let registry = ProjectRegistry::new(store, kb, git);

    // Empty project name.
    assert!(matches!(
        registry.register_project(Project::new("p1", "   ")).await,
        Err(ProjectError::InvalidInput(_))
    ));

    let pid = ProjectId::new("anvil-agents");
    registry
        .register_project(Project::new(&pid, "Anvil Agents"))
        .await
        .unwrap();

    // Empty title/prompt/directive/amend.
    assert!(matches!(
        registry.enqueue(&pid, NewWorkItem::new("", "prompt")).await,
        Err(ProjectError::InvalidInput(_))
    ));
    assert!(matches!(
        registry.enqueue(&pid, NewWorkItem::new("title", "   ")).await,
        Err(ProjectError::InvalidInput(_))
    ));
    assert!(matches!(
        registry.steer(&pid, None, "   ", vec![]).await,
        Err(ProjectError::InvalidInput(_))
    ));

    // Steering or cancelling when stack is idle fails with InvalidTransition.
    assert!(matches!(
        registry.steer(&pid, None, "keep going", vec![]).await,
        Err(ProjectError::InvalidTransition(_))
    ));
    assert!(matches!(
        registry.cancel(&pid, None, "stop").await,
        Err(ProjectError::InvalidTransition(_))
    ));

    let wi1 = registry
        .enqueue(&pid, NewWorkItem::new("Build store", "Implement trait"))
        .await
        .unwrap();

    // Empty amended prompt rejected.
    assert!(matches!(
        registry.amend_queued(&pid, &wi1.id, "  ", None).await,
        Err(ProjectError::InvalidInput(_))
    ));
    // Progress / complete / fail rejected while still Queued.
    assert!(matches!(
        registry.update_progress(&pid, &wi1.id, "halfway").await,
        Err(ProjectError::InvalidTransition(_))
    ));
    assert!(matches!(
        registry.complete(&pid, &wi1.id, "done", None).await,
        Err(ProjectError::InvalidTransition(_))
    ));
    assert!(matches!(
        registry.fail(&pid, &wi1.id, "boom").await,
        Err(ProjectError::InvalidTransition(_))
    ));

    // Activate -> amend rejected while Active.
    registry.claim_next(&pid).await.unwrap().unwrap();
    assert!(matches!(
        registry.amend_queued(&pid, &wi1.id, "new prompt", None).await,
        Err(ProjectError::InvalidTransition(_))
    ));

    // Complete -> further steer / cancel / complete rejected on terminal item.
    registry
        .complete(&pid, &wi1.id, "all done", None)
        .await
        .unwrap();
    assert!(matches!(
        registry.steer(&pid, Some(&wi1.id), "more work", vec![]).await,
        Err(ProjectError::InvalidTransition(_))
    ));
    assert!(matches!(
        registry.cancel(&pid, Some(&wi1.id), "too late").await,
        Err(ProjectError::InvalidTransition(_))
    ));
    assert!(matches!(
        registry.complete(&pid, &wi1.id, "again", None).await,
        Err(ProjectError::InvalidTransition(_))
    ));

    // Unknown work item / unknown project errors.
    assert!(matches!(
        registry
            .update_progress(&pid, &WorkItemId::new("wi-999"), "x")
            .await,
        Err(ProjectError::WorkItemNotFound { .. })
    ));
    assert!(matches!(
        registry
            .write_kb(&ProjectId::new("unknown-proj"), "notes", "Notes", "hello")
            .await,
        Err(ProjectError::ProjectNotFound(_))
    ));
}

#[tokio::test]
async fn markdown_kb_local_files_external_edits_and_safety() {
    let tmp = TempDirGuard::new("anvil-projects-kb");
    let kb = MarkdownKb::new(tmp.path());

    let proj = Project::new("hazy-trade", "Hazy Trade").with_summary("Rust trading engine");
    kb.ensure_project_kb(&proj).await.unwrap();

    // overview.md is created automatically on disk.
    let overview_path = kb.project_kb_dir(&proj.id).join("overview.md");
    assert!(overview_path.exists());
    let overview = kb
        .read_doc(&proj.id, "overview")
        .await
        .unwrap()
        .expect("overview exists");
    assert_eq!(overview.title, "Hazy Trade");
    assert!(overview.content.contains("Rust trading engine"));

    // Calling ensure_project_kb again must NOT overwrite customized overview.md.
    kb.write_doc(
        &proj.id,
        "overview",
        "Hazy Trade",
        "Custom hand-edited overview.",
    )
    .await
    .unwrap();
    kb.ensure_project_kb(&proj).await.unwrap();
    let overview_after = kb.read_doc(&proj.id, "overview").await.unwrap().unwrap();
    assert!(overview_after.content.contains("Custom hand-edited overview."));

    // Write additional docs and verify deterministic ordering (overview first, then alphabetical).
    kb.write_doc(
        &proj.id,
        "zeta-notes",
        "Zeta Notes",
        "Deployment checklist for staging.",
    )
    .await
    .unwrap();
    kb.write_doc(
        &proj.id,
        "branch-policy",
        "Branch Policy",
        "Always use `master` as the default branch.",
    )
    .await
    .unwrap();

    let docs = kb.list_docs(&proj.id).await.unwrap();
    let slugs: Vec<&str> = docs.iter().map(|d| d.slug.as_str()).collect();
    assert_eq!(slugs, vec!["overview", "branch-policy", "zeta-notes"]);

    // Direct human/external file edit on disk is immediately picked up.
    let external_doc = kb.project_kb_dir(&proj.id).join("manual-runbook.md");
    tokio::fs::write(
        &external_doc,
        "# Manual Runbook\n\nRestart orderbook worker via systemd.\n",
    )
    .await
    .unwrap();
    let found = kb.search_docs(&proj.id, "orderbook systemd").await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].slug, "manual-runbook");
    assert_eq!(found[0].title, "Manual Runbook");

    // summarize_kb enforces max_chars budget cleanly.
    let short_summary = kb.summarize_kb(&proj.id, 120).await.unwrap();
    assert!(short_summary.len() <= 125);
    assert!(short_summary.contains("overview.md"));

    // Path traversal & invalid slugs are rejected across both MarkdownKb and InMemoryKnowledgeBase.
    let mem_kb = InMemoryKnowledgeBase::new();
    for bad in ["../escape", "sub/dir", "a\\b", "", "   ", "!!!"] {
        assert!(
            matches!(
                kb.write_doc(&proj.id, bad, "Bad", "nope").await,
                Err(ProjectError::InvalidInput(_))
            ),
            "MarkdownKb should reject bad slug '{bad}'"
        );
        assert!(
            matches!(
                mem_kb.write_doc(&proj.id, bad, "Bad", "nope").await,
                Err(ProjectError::InvalidInput(_))
            ),
            "InMemoryKnowledgeBase should reject bad slug '{bad}'"
        );
    }
}

#[tokio::test]
async fn local_git_plinth_and_full_project_plinth_context() {
    let tmp = TempDirGuard::new("anvil-projects-git");
    let repo_dir = tmp.path().join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();

    // Non-git directory returns graceful empty snapshot.
    let git_reader = Arc::new(LocalGitLogReader::new());
    let non_git = git_reader.read_repo_snapshot(&repo_dir, 5).await.unwrap();
    assert!(non_git.branch.is_none());
    assert!(!non_git.dirty);
    assert!(non_git.recent_commits.is_empty());

    // Initialize a real temporary Git repository on `master` with 2 commits + 1 dirty file.
    let run_git = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(&repo_dir)
            .args(args)
            .status()
            .expect("spawn git");
        assert!(status.success(), "git {:?} failed", args);
    };

    run_git(&["init", "-b", "master"]);
    run_git(&["config", "user.name", "Anvil Test"]);
    run_git(&["config", "user.email", "anvil@example.com"]);
    run_git(&["config", "commit.gpgsign", "false"]);

    std::fs::write(repo_dir.join("README.md"), "# Hazy Trade\n").unwrap();
    run_git(&["add", "README.md"]);
    run_git(&["commit", "-m", "chore: initial repo import"]);

    std::fs::write(repo_dir.join("lib.rs"), "pub fn ping() -> bool { true }\n").unwrap();
    run_git(&["add", "lib.rs"]);
    run_git(&["commit", "-m", "feat: add ping helper"]);

    // Leave an untracked file to trigger dirty = true.
    std::fs::write(repo_dir.join("notes.tmp"), "wip\n").unwrap();

    let store = Arc::new(InMemoryProjectStore::new());
    let kb = Arc::new(MarkdownKb::new(tmp.path()));
    let registry = ProjectRegistry::new(store, kb, git_reader);

    let pid = ProjectId::new("hazy-trade");
    registry
        .register_project(
            Project::new(&pid, "Hazy Trade")
                .with_summary("Rust trading engine")
                .with_repo_path(&repo_dir),
        )
        .await
        .unwrap();
    registry
        .enqueue(&pid, NewWorkItem::new("Audit ping", "Check ping helper"))
        .await
        .unwrap();

    let agent = registry.agent_handle(&pid);
    agent
        .write_kb("architecture", "Architecture", "Single-node Rust core.")
        .await
        .unwrap();

    // Plinth combines Snapshot + local Markdown KB + live Git repo state.
    let plinth = agent.plinth(4000, 5).await.unwrap();
    assert_eq!(plinth.snapshot.project.id, pid);
    assert_eq!(plinth.snapshot.stack.queued.len(), 1);
    assert!(plinth.kb_summary.contains("Single-node Rust core."));
    assert_eq!(plinth.git.branch.as_deref(), Some("master"));
    assert!(plinth.git.dirty);
    assert_eq!(plinth.git.recent_commits.len(), 2);
    assert_eq!(plinth.git.recent_commits[0].subject, "feat: add ping helper");
    assert_eq!(
        plinth.git.recent_commits[1].subject,
        "chore: initial repo import"
    );
}
