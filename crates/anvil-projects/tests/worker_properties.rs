use std::sync::Arc;

use anvil_projects::{
    HarnessKind, InMemoryKnowledgeBase, InMemoryProjectStore, LeaseAccess, LeaseState,
    LocalGitLogReader, NewWorkItem, NoopGitLogReader, Project, ProjectEvent, ProjectId,
    ProjectRegistry, PropertyState, SqliteProjectStore, StackLease, ThreadOwnership, ThreadStatus,
    TrackedThread, WorkItemStatus, WorkerId, WorkspaceBinding,
};

#[tokio::test]
async fn sqlite_persists_worker_workspace_properties_and_threads() {
    let store = Arc::new(SqliteProjectStore::in_memory().expect("in-memory sqlite"));
    let kb = Arc::new(InMemoryKnowledgeBase::new());
    let git = Arc::new(LocalGitLogReader::new());
    let reg = ProjectRegistry::new(store, kb, git);
    let mut rx = reg.subscribe();

    let pid = ProjectId::new("hazy-trade");
    reg.register_project(Project::new("hazy-trade", "Hazy Trade"))
        .await
        .unwrap();

    // Initially git_repo property is Missing (Property Steward active) and desired worktree limit defaults to 2.
    let p0 = reg.get_project(&pid).await.unwrap().unwrap();
    assert!(p0.properties.git_repo.is_missing());
    assert!(!p0.properties.git_repo.is_resolved());
    assert_eq!(
        p0.properties.desired_worktree_limit,
        anvil_projects::DEFAULT_DESIRED_WORKTREE_LIMIT
    );
    assert_eq!(p0.properties.consecutive_worktree_overrides, 0);
    assert!(p0.properties.last_worktree_override_reason.is_none());

    // Desired worktree limit updates persist and clamp into 1..=12.
    let p_lim = reg.set_desired_worktree_limit(&pid, 4).await.unwrap();
    assert_eq!(p_lim.properties.desired_worktree_limit, 4);
    let p_lim_clamped = reg.set_desired_worktree_limit(&pid, 0).await.unwrap();
    assert_eq!(p_lim_clamped.properties.desired_worktree_limit, 1);
    let p_lim_reset = reg.set_desired_worktree_limit(&pid, 2).await.unwrap();
    assert_eq!(p_lim_reset.properties.desired_worktree_limit, 2);

    // Override streak & reason persist via SQLite properties_json.
    let p_ovr = reg
        .set_worktree_override_state(
            &pid,
            1,
            Some("Isolated parallel Pi & Codex runs on overlapping parser module".into()),
        )
        .await
        .unwrap();
    assert_eq!(p_ovr.properties.consecutive_worktree_overrides, 1);
    assert_eq!(
        p_ovr.properties.last_worktree_override_reason.as_deref(),
        Some("Isolated parallel Pi & Codex runs on overlapping parser module")
    );
    let p_reloaded = reg.get_project(&pid).await.unwrap().unwrap();
    assert_eq!(p_reloaded.properties.desired_worktree_limit, 2);
    assert_eq!(p_reloaded.properties.consecutive_worktree_overrides, 1);

    // Bind a worker-addressed remote workspace -> Acquired (Property Steward permanently off).
    let binding = WorkspaceBinding::on_worker("mac-studio-1", "/Users/austin/code/hazy-trade")
        .with_git_verified(true)
        .with_branch("main");
    let p1 = reg.bind_workspace(&pid, binding.clone()).await.unwrap();
    assert!(p1.properties.git_repo.is_acquired());
    assert!(p1.properties.git_repo.is_resolved());
    assert_eq!(p1.properties.git_repo.as_acquired(), Some(&binding));
    // Remote binding does not pretend to be a local PathBuf.
    assert!(p1.local_repo_path().is_none());

    // Upsert both a managed thread and an external read-only thread on the project.
    let mut managed = TrackedThread::new_managed(
        "pi-managed-1",
        pid.clone(),
        WorkerId::new("mac-studio-1"),
        HarnessKind::Pi,
        "/Users/austin/.anvil/sessions/hazy-trade.jsonl",
        "openai-codex/gpt-6.2-sol",
    );
    managed.status = ThreadStatus::Busy;
    managed.active_tool = Some("edit".into());
    managed.rolling_summary = "Implementing candlestick parser".into();
    reg.upsert_thread(managed.clone()).await.unwrap();

    let mut ext = TrackedThread::new_external(
        "pi-ext-1",
        pid.clone(),
        WorkerId::local(),
        HarnessKind::Pi,
        "/home/palehazy/.pi/agent/sessions/ext.jsonl",
        "openai-codex/gpt-6.2-sol",
    );
    ext.rolling_summary = "Earlier manual debugging session".into();
    reg.upsert_thread(ext.clone()).await.unwrap();

    let threads = reg.list_threads(&pid).await.unwrap();
    assert_eq!(threads.len(), 2);
    assert_eq!(threads[0].ownership, ThreadOwnership::Managed);
    assert_eq!(threads[0].active_tool.as_deref(), Some("edit"));
    assert_eq!(threads[1].ownership, ThreadOwnership::External);

    // Dismissing git_repo on another project permanently resolves it too.
    let pid2 = ProjectId::new("notes");
    reg.register_project(Project::new("notes", "Notes"))
        .await
        .unwrap();
    let p2 = reg.dismiss_git_repo_property(&pid2).await.unwrap();
    assert_eq!(p2.properties.git_repo, PropertyState::Dismissed);
    assert!(p2.properties.git_repo.is_resolved());

    // sync_work_status cleanly transitions Queued -> Active -> Completed.
    let wi = reg
        .enqueue(&pid, NewWorkItem::new("Candles", "Add OHLCV candles"))
        .await
        .unwrap();
    let active = reg
        .sync_work_status(&pid, &wi.id, WorkItemStatus::Active, Some("editing chart.rs".into()))
        .await
        .unwrap();
    assert_eq!(active.status, WorkItemStatus::Active);
    assert_eq!(active.progress_note.as_deref(), Some("editing chart.rs"));
    let done = reg
        .sync_work_status(&pid, &wi.id, WorkItemStatus::Completed, Some("tests pass".into()))
        .await
        .unwrap();
    assert_eq!(done.status, WorkItemStatus::Completed);

    let mut saw_prop = false;
    let mut saw_thread = false;
    while let Ok(ev) = rx.try_recv() {
        match ev {
            ProjectEvent::ProjectPropertiesUpdated { .. } => saw_prop = true,
            ProjectEvent::ThreadUpdated { .. } => saw_thread = true,
            _ => {}
        }
    }
    assert!(saw_prop);
    assert!(saw_thread);

    // Verify monotonic stack_revision, single open StackLease invariant, and verbatim HarnessEventRecord store!
    let p_rev = reg.get_project(&pid).await.unwrap().unwrap();
    assert!(p_rev.stack_revision >= 3, "expected stack_revision to bump on stack mutations");

    use anvil_projects::{LeaseState, NewHarnessEvent, StackLease};
    let lease1 = StackLease::new(
        "lease-1",
        pid.clone(),
        "pi-managed-1",
        WorkerId::local(),
        HarnessKind::Pi,
        p_rev.stack_revision,
        vec![wi.id.clone()],
    );
    reg.upsert_lease(lease1).await.unwrap();
    let active1 = reg.get_active_lease(&pid).await.unwrap().unwrap();
    assert_eq!(active1.lease_id, "lease-1");
    assert_eq!(active1.state, LeaseState::Active);

    // Opening lease-2 automatically releases lease-1 (strictly 1 open lease per project!).
    let mut lease2 = StackLease::new(
        "lease-2",
        pid.clone(),
        "pi-managed-1",
        WorkerId::local(),
        HarnessKind::Pi,
        p_rev.stack_revision,
        vec![wi.id.clone()],
    );
    lease2.state = LeaseState::Negotiating;
    lease2.negotiation_round = 1;
    reg.upsert_lease(lease2).await.unwrap();
    let active2 = reg.get_active_lease(&pid).await.unwrap().unwrap();
    assert_eq!(active2.lease_id, "lease-2");
    assert_eq!(active2.state, LeaseState::Negotiating);
    let all_leases = reg.list_leases(&pid, 10).await.unwrap();
    assert_eq!(all_leases.len(), 2);
    assert!(all_leases.iter().any(|l| l.lease_id == "lease-1" && l.state == LeaseState::Released));

    // Append verbatim harness records and read back in order.
    let e1 = reg
        .append_harness_event(NewHarnessEvent {
            project_id: pid.clone(),
            thread_id: "pi-managed-1".into(),
            worker_id: WorkerId::local(),
            harness_kind: HarnessKind::Pi,
            lease_id: Some("lease-2".into()),
            stack_revision: p_rev.stack_revision,
            event_type: "tool_execution_start".into(),
            summary: "tool bash(cargo test)".into(),
            raw_json: r#"{"type":"tool_execution_start","toolName":"bash"}"#.into(),
        })
        .await
        .unwrap();
    assert_eq!(e1.seq, 1);
    let e2 = reg
        .append_harness_event(NewHarnessEvent {
            project_id: pid.clone(),
            thread_id: "pi-managed-1".into(),
            worker_id: WorkerId::local(),
            harness_kind: HarnessKind::Pi,
            lease_id: Some("lease-2".into()),
            stack_revision: p_rev.stack_revision,
            event_type: "message_end".into(),
            summary: "All tests pass".into(),
            raw_json: r#"{"type":"message_end","message":{"role":"assistant","content":"All tests pass"}}"#.into(),
        })
        .await
        .unwrap();
    assert_eq!(e2.seq, 2);

    let listed = reg.list_harness_events(&pid, 0, 10).await.unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].seq, 1);
    assert_eq!(listed[1].seq, 2);
    let after1 = reg.list_harness_events(&pid, 1, 10).await.unwrap();
    assert_eq!(after1.len(), 1);
    assert_eq!(after1[0].seq, 2);
}

#[tokio::test]
async fn concurrent_multi_harness_leases_coexist_and_detect_scope_conflicts() {
    for is_sqlite in [false, true] {
        let store: Arc<dyn anvil_projects::ProjectStore> = if is_sqlite {
            Arc::new(SqliteProjectStore::in_memory().unwrap())
        } else {
            Arc::new(InMemoryProjectStore::new())
        };
        let reg = ProjectRegistry::new(
            store,
            Arc::new(InMemoryKnowledgeBase::new()),
            Arc::new(NoopGitLogReader),
        );
        let pid = ProjectId::new("pulse-flags");
        reg.register_project(Project::new("pulse-flags", "Pulse Flags"))
            .await
            .unwrap();
        let wi1 = reg
            .enqueue(
                &pid,
                NewWorkItem::new("Rust backend", "Implement PATCH /api/flags").with_agent("codex"),
            )
            .await
            .unwrap();
        let wi2 = reg
            .enqueue(
                &pid,
                NewWorkItem::new("Vite UI", "Implement rollout sliders").with_agent("claude"),
            )
            .await
            .unwrap();

        reg.sync_work_status(&pid, &wi1.id, anvil_projects::WorkItemStatus::Active, None)
            .await
            .unwrap();
        reg.sync_work_status(&pid, &wi2.id, anvil_projects::WorkItemStatus::Active, None)
            .await
            .unwrap();

        let stack = reg.project_stack(&pid).await.unwrap();
        assert_eq!(stack.active_items.len(), 2, "both active items tracked");
        assert!(stack.queued.is_empty());

        let codex_lease = StackLease::new(
            "lease-codex",
            pid.clone(),
            "codex-pulse-flags",
            WorkerId::local(),
            HarnessKind::Codex,
            2,
            vec![wi1.id.clone()],
        )
        .with_role("backend")
        .with_owned_paths(["backend/**", "docs/API_CONTRACT.md"]);
        reg.upsert_lease(codex_lease.clone()).await.unwrap();

        let claude_lease = StackLease::new(
            "lease-claude",
            pid.clone(),
            "claude-pulse-flags",
            WorkerId::local(),
            HarnessKind::Claude,
            2,
            vec![wi2.id.clone()],
        )
        .with_role("ui")
        .with_owned_paths(["frontend/**"]);
        // Disjoint paths on the same worktree => ZERO conflict!
        assert!(
            claude_lease
                .conflicts_with(&codex_lease, Some("/repo/pulse-flags"))
                .is_none()
        );
        reg.upsert_lease(claude_lease.clone()).await.unwrap();

        // Both Codex and Claude leases stay open concurrently!
        let active_leases = reg.list_active_leases(&pid).await.unwrap();
        assert_eq!(active_leases.len(), 2);
        let c = reg
            .get_active_lease_for_harness(&pid, HarnessKind::Codex)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(c.role.as_deref(), Some("backend"));
        assert_eq!(c.owned_paths, vec!["backend/**", "docs/API_CONTRACT.md"]);
        let cl = reg
            .get_active_lease_for_harness(&pid, HarnessKind::Claude)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cl.role.as_deref(), Some("ui"));
        assert_eq!(cl.owned_paths, vec!["frontend/**"]);

        // Overlapping path on the same worktree IS detected as a conflict:
        let bad_claude = StackLease::new(
            "lease-claude-bad",
            pid.clone(),
            "claude-pulse-flags",
            WorkerId::local(),
            HarnessKind::Claude,
            2,
            vec![wi2.id.clone()],
        )
        .with_owned_paths(["backend/src/flags.rs"]);
        let conflict = bad_claude
            .conflicts_with(&codex_lease, Some("/repo/pulse-flags"))
            .expect("overlapping path must conflict");
        assert_eq!(conflict.other_harness, HarnessKind::Codex);
        assert!(!conflict.overlapping_paths.is_empty());

        // Same overlapping path on a DIFFERENT worktree is allowed (git worktree isolation):
        let wt_claude = bad_claude.with_worktree_path("/worktrees/pulse-flags/feat-ui");
        assert!(
            wt_claude
                .conflicts_with(&codex_lease, Some("/repo/pulse-flags"))
                .is_none()
        );
    }
}

#[tokio::test]
async fn readonly_leases_coexist_with_readwrite_and_agent_profiles_persist() {
    use anvil_projects::{AgentProfile, AgentTrigger, ContextPolicy, LeaseAccess, ProjectStore};

    let stores: Vec<Arc<dyn ProjectStore>> = vec![
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(SqliteProjectStore::in_memory().expect("sqlite in_memory")),
    ];

    for store in stores {
        let reg = ProjectRegistry::new(
            store,
            Arc::new(InMemoryKnowledgeBase::new()),
            Arc::new(NoopGitLogReader),
        );
        let pid = ProjectId::new("pulse-flags");
        reg.register_project(Project::new("pulse-flags", "Pulse Flags"))
            .await
            .unwrap();

        // ReadWrite Codex lease with composed skills and ProjectOnly isolation
        let rw_codex = StackLease::new(
            "lease-codex-rw",
            pid.clone(),
            "codex-pulse-flags",
            WorkerId::local(),
            HarnessKind::Codex,
            1,
            vec![anvil_projects::WorkItemId::new("wi-1")],
        )
        .with_role("backend")
        .with_access(LeaseAccess::ReadWrite)
        .with_skills(["rust-conventions", "lean4-spec"])
        .with_context_policy(ContextPolicy::ProjectOnly);
        reg.upsert_lease(rw_codex.clone()).await.unwrap();

        // ReadOnly Claude observer/auditor lease on the SAME worktree + same work item NEVER conflicts!
        let ro_claude = StackLease::new(
            "lease-claude-ro",
            pid.clone(),
            "claude-pulse-flags",
            WorkerId::local(),
            HarnessKind::Claude,
            1,
            vec![anvil_projects::WorkItemId::new("wi-1")],
        )
        .with_role("spec-audit")
        .with_access(LeaseAccess::ReadOnly)
        .with_context_policy(ContextPolicy::Strict);
        assert!(
            ro_claude
                .conflicts_with(&rw_codex, Some("/repo/pulse-flags"))
                .is_none(),
            "ReadOnly lease must never conflict with ReadWrite lease even on shared worktree/item"
        );
        reg.upsert_lease(ro_claude.clone()).await.unwrap();

        let fetched = reg
            .get_active_lease_for_harness(&pid, HarnessKind::Codex)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fetched.access, LeaseAccess::ReadWrite);
        assert_eq!(fetched.skills, vec!["rust-conventions", "lean4-spec"]);
        assert_eq!(fetched.context_policy, ContextPolicy::ProjectOnly);

        let fetched_ro = reg
            .get_active_lease_for_harness(&pid, HarnessKind::Claude)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fetched_ro.access, LeaseAccess::ReadOnly);
        assert_eq!(fetched_ro.context_policy, ContextPolicy::Strict);

        // AgentProfile CRUD + OnAgentSettled matching
        let profile = AgentProfile::new(
            pid.clone(),
            "lean-verifier",
            "Lean 4 Spec Verifier",
            "Checks Lean 4 proofs and spec conformance after backend changes settle.",
            "Run `lake build`, reject any `sorry`, and report missing theorem coverage to the PM.",
        )
        .with_access(LeaseAccess::ReadOnly)
        .with_context_policy(ContextPolicy::Strict)
        .with_skills(["lean4-spec"])
        .with_allowed_tools(["git_diff", "read_file", "run_check_command"])
        .with_allowed_commands(["lake build", "cargo test"])
        .with_triggers(vec![
            AgentTrigger::Manual,
            AgentTrigger::OnAgentSettled {
                harnesses: vec!["codex".into()],
                path_globs: vec!["backend/**".into(), "specs/**".into()],
            },
        ]);

        assert!(profile.matches_agent_settled("codex", &["backend/src/flags.rs".into()], &[]));
        assert!(!profile.matches_agent_settled("claude", &["frontend/src/main.ts".into()], &[]));
        assert!(!profile.matches_agent_settled("codex", &["frontend/src/main.ts".into()], &[]));

        reg.upsert_agent_profile(profile.clone()).await.unwrap();
        let listed = reg.list_agent_profiles(&pid).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "lean-verifier");
        assert_eq!(listed[0].allowed_commands, vec!["lake build", "cargo test"]);

        assert!(reg.delete_agent_profile(&pid, "lean-verifier").await.unwrap());
        assert!(reg.list_agent_profiles(&pid).await.unwrap().is_empty());

        // Global Agent Hall scope (`project_id = "*"`) must preserve `"*"` across `ProjectId::new("*")`
        // and be visible from every project via `get_agent_profile` and `list_agent_profiles`!
        assert_eq!(ProjectId::new("*").as_str(), "*");
        let global_prof = AgentProfile::new_global(
            "drift-watch",
            "API & Diff Drift Watch",
            "Shared read-only auditor across all projects",
            "Inspect git diff and propose review if needed.",
        );
        assert_eq!(global_prof.project_id.as_str(), "*");
        reg.upsert_agent_profile(global_prof).await.unwrap();
        let fetched_global = reg
            .get_agent_profile(&pid, "drift-watch")
            .await
            .unwrap()
            .expect("global '*' profile must resolve when queried by a concrete project_id");
        assert_eq!(fetched_global.id, "drift-watch");
        let proj_listed = reg.list_agent_profiles(&pid).await.unwrap();
        assert!(proj_listed.iter().any(|p| p.id == "drift-watch"));
        let all_global = reg.list_global_agent_profiles().await.unwrap();
        assert_eq!(all_global.len(), 1);
        assert_eq!(all_global[0].id, "drift-watch");
    }
}

#[tokio::test]
async fn composable_contexts_and_project_context_overrides_persist_in_memory_and_sqlite() {
    let mem: Arc<dyn anvil_projects::ProjectStore> = Arc::new(InMemoryProjectStore::new());
    let sql: Arc<dyn anvil_projects::ProjectStore> =
        Arc::new(SqliteProjectStore::in_memory().unwrap());

    for store in [mem, sql] {
        let reg = ProjectRegistry::new(
            store,
            Arc::new(InMemoryKnowledgeBase::new()),
            Arc::new(NoopGitLogReader),
        );
        let pid = ProjectId::new("hazy-trade");
        reg.register_project(Project::new(pid.clone(), "Hazy Trade"))
            .await
            .unwrap();

        // Clean default: zero custom contexts persisted and Strict isolation policy by default.
        assert!(reg.list_composable_contexts().await.unwrap().is_empty());
        let proj = reg.get_project(&pid).await.unwrap().unwrap();
        assert_eq!(
            proj.properties.default_context_policy,
            anvil_projects::ContextPolicy::Strict
        );

        let law = anvil_projects::ComposableContext::new(
            "direct-to-master",
            "Direct-to-Master Delivery",
            anvil_tools::ContextKind::Law,
            "Work directly on master and clean up temporary worktrees.",
        )
        .with_skills(["git-linear"])
        .with_priority(70);
        let saved_law = reg.upsert_composable_context(law).await.unwrap();
        assert_eq!(saved_law.id, "direct-to-master");
        assert!(!saved_law.updated_at.is_empty());

        let guard = anvil_projects::ComposableContext::new(
            "pause-when-unsure",
            "Pause When Unsure",
            anvil_tools::ContextKind::Guardrail,
            "Do not commit or push when genuinely unsure.",
        )
        .with_priority(95);
        reg.upsert_composable_context(guard).await.unwrap();

        // Reserved built-in runtime context IDs cannot be overwritten.
        let bad = anvil_projects::ComposableContext::new(
            "project-stacks",
            "Conflict",
            anvil_tools::ContextKind::Law,
            "Should fail",
        );
        assert!(reg.upsert_composable_context(bad).await.is_err());

        let listed = reg.list_composable_contexts().await.unwrap();
        assert_eq!(listed.len(), 2);
        // Guardrail sorts ahead of Law cleanly.
        assert_eq!(listed[0].id, "pause-when-unsure");
        assert_eq!(listed[1].id, "direct-to-master");

        let updated_proj = reg
            .update_project_context_config(
                &pid,
                Some(anvil_projects::ContextPolicy::ProjectOnly),
                Some(vec!["custom-extra".into()]),
                Some(vec!["direct-to-master".into()]),
                Some(vec!["rust-style".into()]),
                Some("http://127.0.0.1:5173".into()),
                Some("npm run dev".into()),
                Some(std::collections::BTreeMap::from([(
                    "human-trier".to_string(),
                    anvil_projects::ProjectAgentTuning {
                        instructions: Some("Sign in as demo@example.com".into()),
                        target_url: Some("http://127.0.0.1:5173/app".into()),
                        launch_hint: None,
                        target_node: Some("ubuntu-wsl".into()),
                        harness_override: None,
                        model_override: Some("gpt-6-luna".into()),
                        attached_contexts: vec!["qa-extra".into()],
                        disabled: false,
                    },
                )])),
            )
            .await
            .unwrap();
        assert_eq!(
            updated_proj.properties.default_context_policy,
            anvil_projects::ContextPolicy::ProjectOnly
        );
        assert_eq!(updated_proj.properties.attached_contexts, vec!["custom-extra"]);
        assert_eq!(
            updated_proj.properties.disabled_contexts,
            vec!["direct-to-master"]
        );
        assert_eq!(updated_proj.properties.default_skills, vec!["rust-style"]);
        assert_eq!(
            updated_proj.properties.preview_url.as_deref(),
            Some("http://127.0.0.1:5173")
        );
        assert_eq!(
            updated_proj.properties.launch_hint.as_deref(),
            Some("npm run dev")
        );
        let ht_tuning = updated_proj
            .properties
            .tuning_for_agent("human-trier")
            .expect("human-trier tuning persisted");
        assert_eq!(
            ht_tuning.instructions.as_deref(),
            Some("Sign in as demo@example.com")
        );
        assert_eq!(
            ht_tuning.target_url.as_deref(),
            Some("http://127.0.0.1:5173/app")
        );
        assert_eq!(ht_tuning.attached_contexts, vec!["qa-extra"]);

        assert!(reg.delete_composable_context("direct-to-master").await.unwrap());
        assert_eq!(reg.list_composable_contexts().await.unwrap().len(), 1);
    }
}

#[tokio::test]
async fn wildcard_global_scheduled_task_persists_and_filters_exclusions() {
    let mem: Arc<dyn anvil_projects::ProjectStore> = Arc::new(InMemoryProjectStore::new());
    let sql: Arc<dyn anvil_projects::ProjectStore> =
        Arc::new(SqliteProjectStore::in_memory().unwrap());

    for store in [mem, sql] {
        let reg = ProjectRegistry::new(
            store,
            Arc::new(InMemoryKnowledgeBase::new()),
            Arc::new(NoopGitLogReader),
        );
        let alpha = ProjectId::new("alpha-app");
        let beta = ProjectId::new("beta-app");
        reg.register_project(Project::new(alpha.clone(), "Alpha App"))
            .await
            .unwrap();
        reg.register_project(Project::new(beta.clone(), "Beta App"))
            .await
            .unwrap();

        let global_task = anvil_projects::ScheduledTask::new_interval(
            anvil_projects::GLOBAL_SCHEDULE_SCOPE,
            "Proactive old-file cleanup",
            "Clean up stale scratch files when idle.",
            86_400,
            anvil_projects::ScheduleTarget::PingProject,
        )
        .with_excluded_projects(["beta-app"]);
        let saved_global = reg.upsert_scheduled_task(global_task).await.unwrap();
        assert!(saved_global.is_global());
        assert!(saved_global.applies_to_project("alpha-app"));
        assert!(!saved_global.applies_to_project("beta-app"));

        let local_task = anvil_projects::ScheduledTask::new_interval(
            beta.clone(),
            "Beta-only check",
            "Check beta build.",
            3_600,
            anvil_projects::ScheduleTarget::PingProject,
        );
        let saved_local = reg.upsert_scheduled_task(local_task).await.unwrap();

        let all = reg.list_scheduled_tasks(None).await.unwrap();
        assert_eq!(all.len(), 2);

        let global_only = reg
            .list_scheduled_tasks(Some(&ProjectId::new(anvil_projects::GLOBAL_SCHEDULE_SCOPE)))
            .await
            .unwrap();
        assert_eq!(global_only.len(), 1);
        assert_eq!(global_only[0].id, saved_global.id);

        // Alpha inherits the global `*` schedule.
        let alpha_tasks = reg.list_scheduled_tasks(Some(&alpha)).await.unwrap();
        assert_eq!(alpha_tasks.len(), 1);
        assert_eq!(alpha_tasks[0].id, saved_global.id);

        // Beta is excluded from the global `*` schedule and only sees its own local schedule.
        let beta_tasks = reg.list_scheduled_tasks(Some(&beta)).await.unwrap();
        assert_eq!(beta_tasks.len(), 1);
        assert_eq!(beta_tasks[0].id, saved_local.id);
    }
}

#[tokio::test]
async fn failed_work_keeps_current_attempt_diagnostics_across_lease_pm_and_reopen() {
    let reg = ProjectRegistry::new(
        Arc::new(SqliteProjectStore::in_memory().unwrap()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(NoopGitLogReader),
    );
    let pid = ProjectId::new("failures");
    reg.register_project(Project::new(pid.clone(), "Failures"))
        .await
        .unwrap();
    let wi = reg
        .enqueue(&pid, NewWorkItem::new("Fix", "Repair build"))
        .await
        .unwrap();
    reg.claim_next(&pid).await.unwrap();
    let lease = StackLease::new(
        "lease",
        pid.clone(),
        "builder",
        WorkerId::local(),
        HarnessKind::Codex,
        1,
        vec![wi.id.clone()],
    );
    reg.upsert_lease(lease).await.unwrap();
    let reason = format!("cargo test\n{}\n根因: missing fixture", "🧱".repeat(500));
    reg.record_verification_evidence(
        &pid,
        &wi.id,
        anvil_projects::WorkVerificationEvidence::new("test_output", "Tests", &reason, "failed"),
    )
    .await
    .unwrap();
    let mut events = reg.subscribe();
    let (settled, _) = reg
        .settle_work_for_lease(
            &pid,
            "lease",
            Some("builder"),
            std::slice::from_ref(&wi.id),
            WorkItemStatus::Failed,
            Some("Work item failed."),
            Some(LeaseState::Released),
        )
        .await
        .unwrap();
    assert_eq!(settled[0].result_summary.as_ref(), Some(&reason));
    let ProjectEvent::WorkFailed { error, .. } = events.try_recv().unwrap() else {
        panic!("missing failure event")
    };
    assert_eq!(error, reason);
    reg.sync_work_status(&pid, &wi.id, WorkItemStatus::Failed, None)
        .await
        .unwrap();
    let failed = reg.get_work_item(&pid, &wi.id).await.unwrap().unwrap();
    assert_eq!(failed.result_summary.as_ref(), Some(&reason));
    assert_eq!(failed.lifecycle_history.last().unwrap().summary, reason);

    reg.reopen(&pid, &wi.id, "try again", "operator")
        .await
        .unwrap();
    reg.claim_next(&pid).await.unwrap();
    for status in ["failed", "passed"] {
        let check = anvil_projects::WorkVerificationEvidence::new(
            "command_check",
            "Retry",
            "superseded check",
            status,
        );
        reg.record_verification_evidence(&pid, &wi.id, check)
            .await
            .unwrap();
    }
    let empty = reg.fail(&pid, &wi.id, "  ").await.unwrap();
    assert_eq!(
        empty.failure_reason(),
        None,
        "must not reuse a previous attempt's error or a check that now passes"
    );

    reg.reopen(&pid, &wi.id, "retry on builder", "operator")
        .await
        .unwrap();
    reg.claim_next(&pid).await.unwrap();
    reg.update_work_assignment(&pid, &wi.id, None, Some("builder".into()), None, vec![])
        .await
        .unwrap();
    let mut thread = TrackedThread::new_managed(
        "builder",
        pid.clone(),
        WorkerId::local(),
        HarnessKind::Codex,
        "",
        "test",
    );
    thread.status = ThreadStatus::Error;
    thread.rolling_summary = "Worker crashed\n  missing binary".into();
    reg.upsert_thread(thread).await.unwrap();
    let failed = reg
        .sync_work_status(&pid, &wi.id, WorkItemStatus::Failed, None)
        .await
        .unwrap();
    assert_eq!(
        failed.result_summary.as_deref(),
        Some("Worker crashed\n  missing binary")
    );
}

#[tokio::test]
async fn wi8_fenced_lease_settlement_blocks_stale_success_failure_and_reopen_in_memory_and_sqlite() {
    use anvil_projects::LeaseState;

    let sqlite_store: Arc<dyn anvil_projects::ProjectStore> =
        Arc::new(SqliteProjectStore::in_memory().unwrap());
    let mem_store: Arc<dyn anvil_projects::ProjectStore> = Arc::new(InMemoryProjectStore::new());

    for store in [mem_store, sqlite_store] {
        let reg = ProjectRegistry::new(
            store,
            Arc::new(InMemoryKnowledgeBase::new()),
            Arc::new(NoopGitLogReader),
        );
        let pid = ProjectId::new("fence-proj");
        reg.register_project(Project::new(pid.clone(), "Fence Proj"))
            .await
            .unwrap();

        // --- Scenario A: Explicit release A -> reassign to B (different harness) ---
        let w1 = reg
            .enqueue(&pid, NewWorkItem::new("Task 1", "Implement feature 1"))
            .await
            .unwrap();
        reg.sync_work_status(&pid, &w1.id, WorkItemStatus::Active, None)
            .await
            .unwrap();
        reg.update_work_assignment(
            &pid,
            &w1.id,
            Some("worker-a".into()),
            Some("thread-a".into()),
            Some("codex".into()),
            Vec::new(),
        )
        .await
        .unwrap();

        let mut lease_a = StackLease::new(
            "lease-a",
            pid.clone(),
            "thread-a",
            WorkerId::new("worker-a"),
            HarnessKind::Codex,
            1,
            vec![w1.id.clone()],
        );
        reg.upsert_lease(lease_a.clone()).await.unwrap();

        // Explicitly release A.
        lease_a.state = LeaseState::Released;
        lease_a.updated_at = chrono::Utc::now();
        reg.upsert_lease(lease_a.clone()).await.unwrap();

        // Reassign w1 to B on Claude.
        let lease_b = StackLease::new(
            "lease-b",
            pid.clone(),
            "thread-b",
            WorkerId::new("worker-b"),
            HarnessKind::Claude,
            2,
            vec![w1.id.clone()],
        );
        reg.upsert_lease(lease_b.clone()).await.unwrap();
        reg.update_work_assignment(
            &pid,
            &w1.id,
            Some("worker-b".into()),
            Some("thread-b".into()),
            Some("claude".into()),
            Vec::new(),
        )
        .await
        .unwrap();

        // Delayed A success MUST be rejected atomically.
        let stale_ok = reg
            .settle_work_for_lease(
                &pid,
                "lease-a",
                Some("thread-a"),
                &[w1.id.clone()],
                WorkItemStatus::Completed,
                Some("stale A success"),
                Some(LeaseState::Released),
            )
            .await;
        assert!(
            stale_ok.is_err(),
            "stale released lease-a success must be rejected atomically"
        );

        // Delayed A failure MUST be rejected atomically.
        let stale_err = reg
            .settle_work_for_lease(
                &pid,
                "lease-a",
                Some("thread-a"),
                &[w1.id.clone()],
                WorkItemStatus::Failed,
                Some("stale A failure"),
                Some(LeaseState::Released),
            )
            .await;
        assert!(
            stale_err.is_err(),
            "stale released lease-a failure must be rejected atomically"
        );

        // Attempt to re-open closed lease-a MUST be rejected atomically.
        let mut reopened_a = lease_a.clone();
        reopened_a.state = LeaseState::Active;
        assert!(
            reg.upsert_lease(reopened_a).await.is_err(),
            "re-opening an already closed lease must be rejected"
        );

        // Assert B's lease and w1 status are completely untouched.
        let active_leases = reg.list_active_leases(&pid).await.unwrap();
        assert_eq!(active_leases.len(), 1);
        assert_eq!(active_leases[0].lease_id, "lease-b");
        assert_eq!(active_leases[0].state, LeaseState::Active);
        let w1_mid = reg.get_work_item(&pid, &w1.id).await.unwrap().unwrap();
        assert_eq!(w1_mid.status, WorkItemStatus::Active);
        assert_eq!(w1_mid.assigned_thread_id.as_deref(), Some("thread-b"));
        assert!(w1_mid.result_summary.is_none());

        // B completes normally.
        let (done_items, closed_b) = reg
            .settle_work_for_lease(
                &pid,
                "lease-b",
                Some("thread-b"),
                &[w1.id.clone()],
                WorkItemStatus::Completed,
                Some("B completed cleanly"),
                Some(LeaseState::Settled),
            )
            .await
            .unwrap();
        assert_eq!(done_items.len(), 1);
        assert_eq!(done_items[0].status, WorkItemStatus::Completed);
        assert_eq!(
            done_items[0].result_summary.as_deref(),
            Some("B completed cleanly")
        );
        assert_eq!(closed_b.state, LeaseState::Settled);
        assert!(reg.list_active_leases(&pid).await.unwrap().is_empty());

        // --- Scenario B: Same harness reuse + displacement on the same (worker, harness) ---
        let w2 = reg
            .enqueue(&pid, NewWorkItem::new("Task 2", "Implement feature 2"))
            .await
            .unwrap();
        reg.sync_work_status(&pid, &w2.id, WorkItemStatus::Active, None)
            .await
            .unwrap();
        reg.update_work_assignment(
            &pid,
            &w2.id,
            Some("worker-a".into()),
            Some("thread-a2".into()),
            Some("codex".into()),
            Vec::new(),
        )
        .await
        .unwrap();

        let lease_a2 = StackLease::new(
            "lease-a2",
            pid.clone(),
            "thread-a2",
            WorkerId::new("worker-a"),
            HarnessKind::Codex,
            3,
            vec![w2.id.clone()],
        );
        reg.upsert_lease(lease_a2.clone()).await.unwrap();

        // Displace lease-a2 by acquiring lease-b2 on the EXACT SAME (worker-a, Codex).
        let lease_b2 = StackLease::new(
            "lease-b2",
            pid.clone(),
            "thread-b2",
            WorkerId::new("worker-a"),
            HarnessKind::Codex,
            4,
            vec![w2.id.clone()],
        );
        reg.upsert_lease(lease_b2.clone()).await.unwrap();
        reg.update_work_assignment(
            &pid,
            &w2.id,
            Some("worker-a".into()),
            Some("thread-b2".into()),
            Some("codex".into()),
            Vec::new(),
        )
        .await
        .unwrap();

        // Stale displaced lease-a2 success/failure AND thread mismatch on lease-b2 MUST fail.
        assert!(
            reg.settle_work_for_lease(
                &pid,
                "lease-a2",
                Some("thread-a2"),
                &[w2.id.clone()],
                WorkItemStatus::Completed,
                Some("stale A2 ok"),
                Some(LeaseState::Released),
            )
            .await
            .is_err()
        );
        assert!(
            reg.settle_work_for_lease(
                &pid,
                "lease-a2",
                Some("thread-a2"),
                &[w2.id.clone()],
                WorkItemStatus::Failed,
                Some("stale A2 err"),
                Some(LeaseState::Released),
            )
            .await
            .is_err()
        );
        assert!(
            reg.settle_work_for_lease(
                &pid,
                "lease-b2",
                Some("thread-a2"),
                &[w2.id.clone()],
                WorkItemStatus::Completed,
                Some("wrong thread on lease-b2"),
                Some(LeaseState::Released),
            )
            .await
            .is_err()
        );
        // Re-opening lease-a2 MUST fail AND must NOT displace lease-b2!
        assert!(reg.upsert_lease(lease_a2).await.is_err());

        let active_after = reg.list_active_leases(&pid).await.unwrap();
        assert_eq!(active_after.len(), 1);
        assert_eq!(active_after[0].lease_id, "lease-b2");
        assert_eq!(active_after[0].state, LeaseState::Active);
        let w2_mid = reg.get_work_item(&pid, &w2.id).await.unwrap().unwrap();
        assert_eq!(w2_mid.status, WorkItemStatus::Active);

        // B2 completes normally on the reused harness.
        let (done_b2, closed_b2) = reg
            .settle_work_for_lease(
                &pid,
                "lease-b2",
                Some("thread-b2"),
                &[w2.id.clone()],
                WorkItemStatus::Completed,
                Some("B2 completed cleanly on reused Codex"),
                Some(LeaseState::Released),
            )
            .await
            .unwrap();
        assert_eq!(done_b2.len(), 1);
        assert_eq!(done_b2[0].status, WorkItemStatus::Completed);
        assert_eq!(closed_b2.state, LeaseState::Released);
    }
}

#[tokio::test]
async fn builtin_agent_hall_profiles_seed_idempotently_and_legacy_trier_schedule_migrates() {
    let tmp = std::env::temp_dir().join(format!(
        "anvil-projects-hall-seed-{}.db",
        uuid::Uuid::new_v4()
    ));
    let sql = Arc::new(SqliteProjectStore::open(&tmp).unwrap());
    let reg = ProjectRegistry::new(
        sql.clone(),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(NoopGitLogReader),
    );

    let seeded = reg.ensure_builtin_agent_profiles().await.unwrap();
    assert_eq!(seeded.len(), 2);
    assert!(seeded.iter().any(|p| p.id == "human-trier" && p.pm_context.is_some()));
    assert!(seeded.iter().any(|p| p.id == "videographer" && p.pm_context.is_some()));

    // Operator pause/edit on a builtin profile must survive subsequent startup seeding!
    let mut ht = reg
        .get_agent_profile(&ProjectId::new("*"), "human-trier")
        .await
        .unwrap()
        .unwrap();
    assert!(ht.is_protected_from_pm());
    ht.enabled = false;
    ht.model = Some("gpt-6-luna".into());
    reg.upsert_agent_profile(ht).await.unwrap();

    let reseeded = reg.ensure_builtin_agent_profiles().await.unwrap();
    assert!(reseeded.is_empty());
    let after = reg
        .get_agent_profile(&ProjectId::new("*"), "human-trier")
        .await
        .unwrap()
        .unwrap();
    assert!(!after.enabled);
    assert_eq!(after.model.as_deref(), Some("gpt-6-luna"));

    // Legacy `run_human_trier` JSON persisted in SQLite transparently deserializes as `RunAgent`!
    let legacy_json = serde_json::json!({
        "id": "sched-legacy-trier",
        "project_id": "hazy-chat",
        "title": "Legacy Human Trier QA",
        "prompt": "Test login flow",
        "schedule": { "kind": "one_shot", "run_at": "2026-12-15T10:00:00Z" },
        "target": {
            "kind": "run_human_trier",
            "target_url": "http://127.0.0.1:5173",
            "launch_hint": "npm run dev",
            "harness_override": "agy",
            "model_override": "gemini-4-neon-high"
        },
        "enabled": true,
        "skip_if_unchanged": false,
        "fire_count": 0,
        "created_at": "2026-12-14T10:00:00Z",
        "updated_at": "2026-12-14T10:00:00Z"
    })
    .to_string();
    {
        let conn = rusqlite::Connection::open(&tmp).unwrap();
        conn.execute(
            "INSERT INTO scheduled_tasks (id, project_id, task_json, updated_at) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![
                "sched-legacy-trier",
                "hazy-chat",
                legacy_json,
                "2026-12-14T10:00:00Z"
            ],
        )
        .unwrap();
    }

    let migrated = reg
        .get_scheduled_task("sched-legacy-trier")
        .await
        .unwrap()
        .expect("legacy row loads cleanly");
    assert_eq!(
        migrated.target,
        anvil_projects::ScheduleTarget::RunAgent {
            profile_id: "human-trier".into(),
            target_url: Some("http://127.0.0.1:5173".into()),
            launch_hint: Some("npm run dev".into()),
            target_node: None,
        }
    );
    assert_eq!(migrated.required_harness.as_deref(), Some("agy"));
    assert_eq!(migrated.required_model.as_deref(), Some("gemini-4-neon-high"));

    // Backing Capability Suite Steward seeds idempotently ONLY for registered backing projects,
    // and never overwrites operator edits!
    assert!(
        reg.ensure_builtin_backing_steward_contexts()
            .await
            .unwrap()
            .is_none(),
        "no backing projects registered yet -> seeds nothing"
    );
    reg.register_project(Project::new(
        ProjectId::new("hazy-media-suite"),
        "Hazy Media Suite",
    ))
    .await
    .unwrap();
    let steward = reg
        .ensure_builtin_backing_steward_contexts()
        .await
        .unwrap()
        .expect("seeded capability-suite-steward for hazy-media-suite");
    assert_eq!(steward.id, anvil_tools::CAPABILITY_SUITE_STEWARD_CONTEXT_ID);
    assert_eq!(steward.bound_projects, vec!["hazy-media-suite"]);
    assert!(steward.builtin);
    // Re-running is idempotent (no duplicate or re-write).
    assert!(
        reg.ensure_builtin_backing_steward_contexts()
            .await
            .unwrap()
            .is_none()
    );
    // Operator edits mark `builtin=false` and are preserved on future startups!
    let mut customized = steward.clone();
    customized.directive = "Custom operator suite rules.".into();
    reg.upsert_composable_context(customized).await.unwrap();
    reg.register_project(Project::new(
        ProjectId::new("brand-kit"),
        "Brand Kit",
    ))
    .await
    .unwrap();
    assert!(
        reg.ensure_builtin_backing_steward_contexts()
            .await
            .unwrap()
            .is_none()
    );
    let kept = reg
        .get_composable_context(anvil_tools::CAPABILITY_SUITE_STEWARD_CONTEXT_ID)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(kept.directive, "Custom operator suite rules.");
    assert!(!kept.builtin);

    let _ = std::fs::remove_file(&tmp);
}

#[tokio::test]
async fn work_item_terminal_guards_readonly_lease_fencing_and_reopen_clear_assignment() {
    let reg = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(NoopGitLogReader),
    );
    let pid = ProjectId::new("lifecycle-guards");
    reg.register_project(Project::new(pid.clone(), "Lifecycle Guards"))
        .await
        .unwrap();

    // 1. Cancelled item cannot be resurrected via sync_work_status or overwritten by settle_work_for_lease.
    let w1 = reg
        .enqueue(&pid, NewWorkItem::new("Cancelled Task", "Should stay cancelled"))
        .await
        .unwrap();
    reg.sync_work_status(&pid, &w1.id, WorkItemStatus::Active, None)
        .await
        .unwrap();
    let lease_rw = StackLease::new(
        "lease-rw-1",
        pid.clone(),
        "thread-1",
        WorkerId::local(),
        HarnessKind::Codex,
        1,
        vec![w1.id.clone()],
    );
    reg.upsert_lease(lease_rw.clone()).await.unwrap();
    assert!(
        reg.cancel(&pid, Some(&w1.id), "operator cancelled")
            .await
            .is_err()
    );
    reg.release_terminated_lease(lease_rw.clone())
        .await
        .unwrap();
    reg.cancel(&pid, Some(&w1.id), "operator cancelled")
        .await
        .unwrap();

    assert!(
        reg.sync_work_status(&pid, &w1.id, WorkItemStatus::Active, None)
            .await
            .is_err(),
        "sync_work_status must refuse resurrecting a cancelled work item"
    );
    assert!(
        reg.sync_work_status(&pid, &w1.id, WorkItemStatus::Completed, None)
            .await
            .is_err(),
        "sync_work_status must refuse completing a cancelled work item"
    );
    assert!(
        reg.settle_work_for_lease(
            &pid,
            &lease_rw.lease_id,
            Some("thread-1"),
            &[w1.id.clone()],
            WorkItemStatus::Completed,
            Some("late builder completion"),
            Some(LeaseState::Released),
        )
        .await
        .is_err(),
        "settle_work_for_lease must reject settling an already-cancelled work item"
    );
    let w1_after = reg.get_work_item(&pid, &w1.id).await.unwrap().unwrap();
    assert_eq!(w1_after.status, WorkItemStatus::Cancelled);

    // 2. ReadOnly lease must not settle work items to Completed/Failed.
    let w2 = reg
        .enqueue(&pid, NewWorkItem::new("Readonly Guard", "Cannot settle via ro lease"))
        .await
        .unwrap();
    reg.sync_work_status(&pid, &w2.id, WorkItemStatus::Active, None)
        .await
        .unwrap();
    let mut lease_ro = StackLease::new(
        "lease-ro-1",
        pid.clone(),
        "thread-ro",
        WorkerId::local(),
        HarnessKind::Claude,
        2,
        vec![w2.id.clone()],
    );
    lease_ro.access = LeaseAccess::ReadOnly;
    reg.upsert_lease(lease_ro.clone()).await.unwrap();
    assert!(
        reg.settle_work_for_lease(
            &pid,
            &lease_ro.lease_id,
            Some("thread-ro"),
            &[w2.id.clone()],
            WorkItemStatus::Completed,
            Some("audit finished"),
            Some(LeaseState::Released),
        )
        .await
        .is_err(),
        "read-only lease must not settle work items to terminal status"
    );
    let w2_after = reg.get_work_item(&pid, &w2.id).await.unwrap().unwrap();
    assert_eq!(w2_after.status, WorkItemStatus::Active);

    // 3. reopen() clears stale assigned_thread_id/assigned_machine so a different thread can settle cleanly.
    reg.update_work_assignment(
        &pid,
        &w2.id,
        Some("worker-old".into()),
        Some("thread-old".into()),
        Some("codex".into()),
        Vec::new(),
    )
    .await
    .unwrap();
    reg.fail(&pid, &w2.id, "initial attempt failed")
        .await
        .unwrap();
    let reopened = reg
        .reopen(&pid, &w2.id, "retry on new thread", "operator")
        .await
        .unwrap();
    assert_eq!(reopened.status, WorkItemStatus::Queued);
    assert!(reopened.assigned_thread_id.is_none());
    assert!(reopened.assigned_machine.is_none());
    assert!(reopened.result_summary.is_none());

    reg.sync_work_status(&pid, &w2.id, WorkItemStatus::Active, None)
        .await
        .unwrap();
    let lease_retry = StackLease::new(
        "lease-retry-2",
        pid.clone(),
        "thread-new",
        WorkerId::new("worker-new"),
        HarnessKind::Agy,
        5,
        vec![w2.id.clone()],
    );
    reg.upsert_lease(lease_retry.clone()).await.unwrap();
    let (settled, closed) = reg
        .settle_work_for_lease(
            &pid,
            &lease_retry.lease_id,
            Some("thread-new"),
            &[w2.id.clone()],
            WorkItemStatus::Completed,
            Some("retry succeeded"),
            Some(LeaseState::Released),
        )
        .await
        .unwrap();
    assert_eq!(settled.len(), 1);
    assert_eq!(settled[0].status, WorkItemStatus::Completed);
    assert_eq!(closed.state, LeaseState::Released);

    // 4. Rolling Active -> Queued via sync_work_status also clears stale thread/machine assignment
    // and atomically increments project stack_revision.
    let rev_before = reg.get_project(&pid).await.unwrap().unwrap().stack_revision;
    let w3 = reg
        .enqueue(&pid, NewWorkItem::new("Rollback Task", "Will be requeued"))
        .await
        .unwrap();
    reg.sync_work_status(&pid, &w3.id, WorkItemStatus::Active, None)
        .await
        .unwrap();
    reg.update_work_assignment(
        &pid,
        &w3.id,
        Some("worker-x".into()),
        Some("thread-x".into()),
        None,
        Vec::new(),
    )
    .await
    .unwrap();
    let requeued = reg
        .sync_work_status(&pid, &w3.id, WorkItemStatus::Queued, Some("requeued".into()))
        .await
        .unwrap();
    assert!(requeued.assigned_thread_id.is_none());
    assert!(requeued.assigned_machine.is_none());
    let rev_after = reg.get_project(&pid).await.unwrap().unwrap().stack_revision;
    assert!(rev_after > rev_before);
}

#[tokio::test]
async fn temporary_model_override_persists_in_sqlite_enforces_exact_expiry_boundary_and_compare_and_clear() {
    use anvil_projects::{BuilderPolicyUpdate, TemporaryModelOverride};
    use chrono::{Duration, Utc};

    let tmp_dir = std::env::temp_dir().join(format!(
        "anvil-projects-temp-ov-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let db_path = tmp_dir.join("projects.db");

    let pid = ProjectId::new("override-persist");
    let created_at = Utc::now() - Duration::minutes(10);
    let expires_at = created_at + Duration::minutes(60);
    let ov1 = TemporaryModelOverride {
        harness: HarnessKind::Codex,
        model: "gpt-6.3-astra:xhigh".into(),
        reason: "Temporary failover burst".into(),
        created_at,
        expires_at,
        revert_on_pool_reset: Some("google-ai-ultra".into()),
        approved_by: "operator".into(),
    };

    // 1. Persist project + TemporaryModelOverride to on-disk SQLite, then reopen fresh.
    {
        let store = Arc::new(SqliteProjectStore::open(&db_path).expect("open sqlite"));
        let reg = ProjectRegistry::new(
            store,
            Arc::new(InMemoryKnowledgeBase::new()),
            Arc::new(NoopGitLogReader),
        );
        let mut proj = Project::new("override-persist", "Override Persist")
            .with_preferred_harness(HarnessKind::Agy, "gemini-4-neon-xhigh");
        proj.properties.strict_model_lock = true;
        proj.properties.coding_min_tier = Some("frontier_xhigh".into());
        proj.properties.non_coding_flexible = false;
        reg.register_project(proj).await.unwrap();
        reg.set_preferred_builder_policy(
            &pid,
            BuilderPolicyUpdate {
                temporary_model_override: Some(Some(ov1.clone())),
                ..BuilderPolicyUpdate::default()
            },
        )
        .await
        .unwrap();
    }

    let store = Arc::new(SqliteProjectStore::open(&db_path).expect("reopen sqlite"));
    let reg = ProjectRegistry::new(
        store,
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(NoopGitLogReader),
    );
    let reloaded = reg.get_project(&pid).await.unwrap().expect("project reloaded");
    assert_eq!(reloaded.properties.preferred_harness, HarnessKind::Agy);
    assert_eq!(reloaded.properties.preferred_model, "gemini-4-neon-xhigh");
    assert!(reloaded.properties.strict_model_lock);
    assert_eq!(
        reloaded.properties.coding_min_tier.as_deref(),
        Some("frontier_xhigh")
    );
    assert!(!reloaded.properties.non_coding_flexible);
    assert_eq!(reloaded.properties.temporary_model_override, Some(ov1.clone()));

    // 2. Exact `now == expires_at` boundary: active strictly BEFORE `expires_at`, expired AT `expires_at`.
    let just_before = expires_at - Duration::milliseconds(1);
    let just_after = expires_at + Duration::milliseconds(1);
    assert!(ov1.is_active_at(just_before));
    assert!(!ov1.is_active_at(expires_at));
    assert!(!ov1.is_active_at(just_after));
    assert_eq!(
        reloaded.properties.effective_coding_builder(just_before),
        (HarnessKind::Codex, "gpt-6.3-astra:xhigh")
    );
    assert_eq!(
        reloaded.properties.effective_coding_builder(expires_at),
        (HarnessKind::Agy, "gemini-4-neon-xhigh"),
        "at exact now == expires_at boundary, effective_coding_builder must snap back to baseline"
    );
    assert_eq!(
        reloaded.properties.effective_coding_builder(just_after),
        (HarnessKind::Agy, "gemini-4-neon-xhigh")
    );

    // 3. Compare-and-clear MUST NOT wipe a concurrently installed newer override, and MUST clear
    // when the expected override matches while leaving permanent baseline untouched.
    let ov2 = TemporaryModelOverride {
        harness: HarnessKind::Claude,
        model: "claude-opus-5-5".into(),
        reason: "Newer concurrent override".into(),
        created_at: created_at + Duration::minutes(5),
        expires_at: expires_at + Duration::minutes(60),
        revert_on_pool_reset: Some("openai-codex".into()),
        approved_by: "operator".into(),
    };
    reg.set_preferred_builder_policy(
        &pid,
        BuilderPolicyUpdate {
            temporary_model_override: Some(Some(ov2.clone())),
            ..BuilderPolicyUpdate::default()
        },
    )
    .await
    .unwrap();

    // Clearing with stale `ov1` returns Ok(None) and preserves `ov2`.
    let stale_clear = reg
        .clear_temporary_override_if_matches(&pid, &ov1)
        .await
        .unwrap();
    assert!(stale_clear.is_none());
    let still_ov2 = reg.get_project(&pid).await.unwrap().unwrap();
    assert_eq!(still_ov2.properties.temporary_model_override, Some(ov2.clone()));

    // Clearing with matching `ov2` clears ONLY `temporary_model_override`, preserving permanent baseline.
    let matched_clear = reg
        .clear_temporary_override_if_matches(&pid, &ov2)
        .await
        .unwrap()
        .expect("matching override must clear");
    assert!(matched_clear.properties.temporary_model_override.is_none());
    assert_eq!(matched_clear.properties.preferred_harness, HarnessKind::Agy);
    assert_eq!(matched_clear.properties.preferred_model, "gemini-4-neon-xhigh");
    assert!(matched_clear.properties.strict_model_lock);

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn phase_b_c4_path_normalization_globs_worktree_canonicalization_and_transactional_db_conflicts()
{
    use anvil_projects::{
        lease_scope_paths_overlap, normalize_lease_scope_path, normalize_worktree_path,
    };

    // 1. Path & glob normalization (`.`, `..`, `//`, root-escape, file globs).
    assert_eq!(normalize_lease_scope_path("./src//a/../b/./c/"), "src/b/c");
    assert_eq!(normalize_lease_scope_path("src/*.rs"), "src");
    assert_eq!(normalize_lease_scope_path("src/**/foo.rs"), "src");
    assert_eq!(normalize_lease_scope_path("crates/*/src/lib.rs"), "crates");
    assert_eq!(normalize_lease_scope_path("*.rs"), "");
    assert_eq!(normalize_lease_scope_path("../outside"), "");
    assert_eq!(normalize_lease_scope_path("src/../../outside"), "");

    assert!(lease_scope_paths_overlap("src/*.rs", "src/main.rs"));
    assert!(lease_scope_paths_overlap("src/**/foo.rs", "src/nested/foo.rs"));
    assert!(lease_scope_paths_overlap("src/./a/../b//file.rs", "src/b/file.rs"));
    assert!(lease_scope_paths_overlap("../outside", "docs/readme.md"));
    assert!(!lease_scope_paths_overlap("src/*.rs", "docs/readme.md"));

    // 2. Worktree path canonicalization (trailing slash, dot segments, real symlinks).
    assert_eq!(
        normalize_worktree_path("/repo/pulse-flags/"),
        normalize_worktree_path("/repo/pulse-flags")
    );
    assert_eq!(
        normalize_worktree_path("/repo//pulse-flags/./sub/.."),
        "/repo/pulse-flags"
    );

    let tmp_dir = std::env::temp_dir().join(format!(
        "anvil-c4-lease-test-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let real_ws = tmp_dir.join("real-repo");
    std::fs::create_dir_all(&real_ws).unwrap();
    #[cfg(unix)]
    {
        let link_ws = tmp_dir.join("link-repo");
        std::os::unix::fs::symlink(&real_ws, &link_ws).unwrap();
        assert_eq!(
            normalize_worktree_path(link_ws.to_str().unwrap()),
            normalize_worktree_path(real_ws.to_str().unwrap()),
            "C4: symlinked worktree_path must canonicalize to the real workspace path"
        );
    }

    // 3. Transactional SQLite `upsert_lease_returning_displaced` enforces full `conflicts_with`:
    //    whole-workspace locks, overlapping owned_paths/globs, and canonicalized worktree_path.
    let db_path = tmp_dir.join("projects.db");
    let store = Arc::new(SqliteProjectStore::open(&db_path).unwrap());
    let kb = Arc::new(InMemoryKnowledgeBase::new());
    let git = Arc::new(NoopGitLogReader);
    let reg = ProjectRegistry::new(store, kb, git);
    let pid = ProjectId::new("c4-proj");
    let mut proj = Project::new(pid.clone(), "C4 Project");
    proj.properties.git_repo = PropertyState::Acquired(WorkspaceBinding {
        worker_id: WorkerId::local(),
        path: real_ws.to_string_lossy().into_owned(),
        verified_git: true,
        git_remote: None,
        default_branch: Some("master".into()),
    });
    reg.register_project(proj).await.unwrap();

    // Lease A: scoped to `src/*.rs` with trailing slash on worktree_path.
    let mut lease_a = StackLease::new(
        "lease-c4-a",
        pid.clone(),
        "thr-a",
        WorkerId::local(),
        HarnessKind::Codex,
        1,
        vec![],
    );
    lease_a.owned_paths = vec!["src/*.rs".into()];
    lease_a.worktree_path = Some(format!("{}/", real_ws.to_string_lossy()));
    reg.upsert_lease(lease_a.clone()).await.unwrap();

    // Lease B: overlapping `src/./foo/../main.rs` on canonical path (no trailing slash) -> MUST REJECT!
    let mut lease_b_overlap = StackLease::new(
        "lease-c4-b-overlap",
        pid.clone(),
        "thr-b",
        WorkerId::local(),
        HarnessKind::Agy,
        1,
        vec![],
    );
    lease_b_overlap.owned_paths = vec!["src/./foo/../main.rs".into()];
    lease_b_overlap.worktree_path = Some(real_ws.to_string_lossy().into_owned());
    assert!(
        reg.upsert_lease(lease_b_overlap).await.is_err(),
        "C4: SQLite tx must reject overlapping normalized owned_paths on canonicalized worktree"
    );

    // Lease C: whole-workspace ReadWrite (empty owned_paths) on same worktree -> MUST REJECT!
    let lease_c_whole = StackLease::new(
        "lease-c4-c-whole",
        pid.clone(),
        "thr-c",
        WorkerId::local(),
        HarnessKind::Claude,
        1,
        vec![],
    );
    assert!(
        reg.upsert_lease(lease_c_whole).await.is_err(),
        "C4: SQLite tx must reject whole-workspace ReadWrite lease against active scoped ReadWrite lease"
    );

    // Lease D: disjoint `docs/**` on same worktree -> MUST ALLOW!
    let mut lease_d_disjoint = StackLease::new(
        "lease-c4-d-disjoint",
        pid.clone(),
        "thr-d",
        WorkerId::local(),
        HarnessKind::Agy,
        1,
        vec![],
    );
    lease_d_disjoint.owned_paths = vec!["docs/**".into()];
    lease_d_disjoint.worktree_path = Some(real_ws.to_string_lossy().into_owned());
    reg.upsert_lease(lease_d_disjoint).await.unwrap();

    // Lease E: ReadOnly on whole workspace -> MUST ALLOW!
    let mut lease_e_ro = StackLease::new(
        "lease-c4-e-ro",
        pid.clone(),
        "thr-e",
        WorkerId::local(),
        HarnessKind::Claude,
        1,
        vec![],
    );
    lease_e_ro.access = LeaseAccess::ReadOnly;
    reg.upsert_lease(lease_e_ro).await.unwrap();

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn wi101_registry_raw_global_lookup_bypasses_bound_projects_and_validates_upsert() {
    use anvil_projects::AgentProfile;
    let mem: Arc<dyn anvil_projects::ProjectStore> = Arc::new(InMemoryProjectStore::new());
    let sql: Arc<dyn anvil_projects::ProjectStore> =
        Arc::new(SqliteProjectStore::in_memory().unwrap());

    for store in [mem, sql] {
        let reg = ProjectRegistry::new(
            store,
            Arc::new(InMemoryKnowledgeBase::new()),
            Arc::new(NoopGitLogReader),
        );
        let proj_a = ProjectId::new("proj-a");
        let proj_b = ProjectId::new("proj-b");
        reg.register_project(Project::new(proj_a.clone(), "Proj A"))
            .await
            .unwrap();
        reg.register_project(Project::new(proj_b.clone(), "Proj B"))
            .await
            .unwrap();

        // Operator global profile bound strictly to `proj-b`.
        let op_prof = AgentProfile::new_global("secret-audit", "Secret Audit", "Desc", "Instr")
            .with_bound_projects(["proj-b"]);
        reg.upsert_agent_profile(op_prof).await.unwrap();

        // Visibility-filtered lookup from `proj-a` hides it, while raw global lookup finds it!
        assert!(
            reg.get_agent_profile(&proj_a, "secret-audit")
                .await
                .unwrap()
                .is_none()
        );
        let raw = reg
            .get_global_agent_profile_raw("secret-audit")
            .await
            .unwrap()
            .expect("raw global lookup must ignore bound_projects filter");
        assert_eq!(raw.id, "secret-audit");
        assert_eq!(raw.bound_projects, vec!["proj-b".to_string()]);

        // Invalid allowed_tools / non-canonical ID are rejected by upsert_agent_profile.
        let invalid_tools = AgentProfile::new_global("bad-tools", "Bad", "Desc", "Instr")
            .with_allowed_tools(["shell_exec"]);
        assert!(reg.upsert_agent_profile(invalid_tools).await.is_err());

        let mut invalid_id = AgentProfile::new_global("valid", "Bad ID", "Desc", "Instr");
        invalid_id.id = "!!!".into();
        assert!(reg.upsert_agent_profile(invalid_id).await.is_err());
    }
}
