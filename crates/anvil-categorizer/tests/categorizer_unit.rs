use std::sync::Arc;
use std::time::Duration;

use anvil_categorizer::{
    BurstPipeline, CategorizerEvent, HarnessCategorizer, RouteAction, StrictCutBurst,
    strict_openai_schema,
};
use anvil_messages::{BurstConfig, HistoryStore, InMemoryHistoryStore, MessageIngress};
use anvil_projects::{
    InMemoryKnowledgeBase, InMemoryProjectStore, NoopGitLogReader, Project, ProjectId,
    ProjectRegistry,
};
use harness::adapters::MockModel;
use serde_json::{Value, json};

#[test]
fn strict_openai_schema_satisfies_all_openai_constraints() {
    let schema = strict_openai_schema::<StrictCutBurst>();
    assert_eq!(schema.get("type").and_then(Value::as_str), Some("object"));
    assert_strict_recursive(&schema, "$");
}

fn assert_strict_recursive(node: &Value, path: &str) {
    let Some(obj) = node.as_object() else {
        return;
    };

    for forbidden in ["$schema", "title", "default", "format", "minimum", "maximum", "oneOf"] {
        assert!(
            !obj.contains_key(forbidden),
            "forbidden strict-mode keyword '{forbidden}' found at {path}: {node}"
        );
    }

    if obj.contains_key("$ref") {
        assert_eq!(
            obj.len(),
            1,
            "$ref node at {path} must not contain sibling keys: {node}"
        );
        return;
    }

    if obj.get("type").and_then(Value::as_str) == Some("object") || obj.contains_key("properties") {
        assert_eq!(
            obj.get("additionalProperties").and_then(Value::as_bool),
            Some(false),
            "object at {path} missing additionalProperties=false"
        );
        let props = obj
            .get("properties")
            .and_then(Value::as_object)
            .expect("object has properties");
        let req: Vec<&str> = obj
            .get("required")
            .and_then(Value::as_array)
            .expect("object has required")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        for key in props.keys() {
            assert!(
                req.contains(&key.as_str()),
                "property '{key}' at {path} missing from required"
            );
            assert_strict_recursive(&props[key], &format!("{path}.{key}"));
        }
    }

    for defs_key in ["$defs", "definitions"] {
        if let Some(Value::Object(defs)) = obj.get(defs_key) {
            for (k, v) in defs {
                assert_strict_recursive(v, &format!("{path}.{defs_key}.{k}"));
            }
        }
    }
    for comb in ["anyOf", "oneOf", "allOf"] {
        if let Some(Value::Array(arr)) = obj.get(comb) {
            for (i, v) in arr.iter().enumerate() {
                assert_strict_recursive(v, &format!("{path}.{comb}[{i}]"));
            }
        }
    }
    if let Some(items) = obj.get("items") {
        assert_strict_recursive(items, &format!("{path}.items"));
    }
}

#[tokio::test]
async fn pipeline_routes_clauses_and_builds_project_todo_stacks_deterministically() {
    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let (ingress, mut burst_rx) = MessageIngress::spawn(
        Arc::clone(&history),
        BurstConfig {
            quiet_window: Duration::from_millis(20),
            max_window: Duration::from_millis(100),
            max_messages: 10,
        },
    )
    .unwrap();

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(NoopGitLogReader),
    );
    registry
        .register_project(
            Project::new("hazy-trade", "Hazy Trade")
                .with_aliases(["hazy trade"])
                .with_summary("Rust trading engine"),
        )
        .await
        .unwrap();
    registry
        .register_project(Project::new("hazy-chat", "Hazy Chat").with_summary("Encrypted chat app"))
        .await
        .unwrap();

    // Scripted structured JSON response matching StrictCutBurst schema.
    let mock_json = json!({
        "clauses": [
            {
                "subject_kind": "project",
                "project_ref": "hazy-trade",
                "new_project_summary": null,
                "intent": "new_work",
                "confidence": "clear",
                "title": "Design hazy-trade icon in hazy-chat style",
                "directive": "Create a hazy-trade icon matching the visual style of hazy-chat.",
                "priority": 10,
                "target_work_id": null,
                "source_message_ids": ["msg-1"],
                "reasoning": "hazy-chat is only a visual style reference; deliverable belongs to hazy-trade.",
                "clarification_question": null
            },
            {
                "subject_kind": "new_project",
                "project_ref": "marketing",
                "new_project_summary": "HazyForge marketing campaigns and assets",
                "intent": "new_work",
                "confidence": "clear",
                "title": "Create marketing project",
                "directive": "Register new project marketing.",
                "priority": 0,
                "target_work_id": null,
                "source_message_ids": ["msg-1"],
                "reasoning": "User explicitly asked to create a new project called marketing.",
                "clarification_question": null
            },
            {
                "subject_kind": "project",
                "project_ref": "marketing",
                "new_project_summary": null,
                "intent": "new_work",
                "confidence": "clear",
                "title": "Set up marketing project brief",
                "directive": "Initialize the marketing project structure and initial campaign checklist.",
                "priority": 0,
                "target_work_id": null,
                "source_message_ids": ["msg-1"],
                "reasoning": "Initial task for the newly created marketing project.",
                "clarification_question": null
            },
            {
                "subject_kind": "general",
                "project_ref": null,
                "new_project_summary": null,
                "intent": "question",
                "confidence": "clear",
                "title": "Lean concurrency support",
                "directive": "Does Lean support concurrency and multithreading?",
                "priority": 0,
                "target_work_id": null,
                "source_message_ids": ["msg-1"],
                "reasoning": "General programming language question unrelated to any coding project.",
                "clarification_question": null
            },
            {
                "subject_kind": "project",
                "project_ref": "hazy-chat",
                "new_project_summary": null,
                "intent": "fluff",
                "confidence": "clear",
                "title": "Acknowledgment",
                "directive": "ok sounds good thanks",
                "priority": 0,
                "target_work_id": null,
                "source_message_ids": ["msg-1"],
                "reasoning": "Pure conversational acknowledgment.",
                "clarification_question": null
            }
        ]
    });

    let mock_model = MockModel::new().with_text(mock_json.to_string());
    let categorizer = Arc::new(HarnessCategorizer::new(mock_model));
    let pipeline = BurstPipeline::new(categorizer, Arc::clone(&history), registry.clone());
    let mut events = pipeline.subscribe();

    ingress
        .ingest_user("in the same style of hazy chat I need a hazy trade icon, create marketing project, also does Lean do multithreading? ok thanks")
        .await
        .unwrap();
    let burst = ingress.flush_now().await.expect("burst flushed");
    let _ = burst_rx.try_recv();

    let processed = pipeline.process_burst(&burst).await.unwrap();
    assert_eq!(processed.cut_burst.clauses.len(), 5);

    // 1. hazy-trade received wi-1 (priority=10) on its ProjectStack; hazy-chat stayed completely idle!
    let hazy_stack = registry
        .project_stack(&ProjectId::new("hazy-trade"))
        .await
        .unwrap();
    assert_eq!(hazy_stack.queued.len(), 1);
    assert_eq!(hazy_stack.queued[0].id.as_str(), "wi-1");
    assert_eq!(hazy_stack.queued[0].priority, 10);

    let chat_stack = registry
        .project_stack(&ProjectId::new("hazy-chat"))
        .await
        .unwrap();
    assert!(chat_stack.is_idle(), "hazy-chat must not receive work from style reference or fluff");

    // 2. New project `marketing` was registered AND got its initial todo wi-1!
    let mkt = registry
        .get_project(&ProjectId::new("marketing"))
        .await
        .unwrap()
        .expect("marketing registered");
    assert_eq!(mkt.summary, "HazyForge marketing campaigns and assets");
    let mkt_stack = registry
        .project_stack(&ProjectId::new("marketing"))
        .await
        .unwrap();
    assert_eq!(mkt_stack.queued.len(), 1);

    // 3. Verify RouteActions include General and DroppedFluff.
    assert!(processed
        .actions
        .iter()
        .any(|a| matches!(a, RouteAction::RoutedGeneral { .. })));
    assert!(processed
        .actions
        .iter()
        .any(|a| matches!(a, RouteAction::DroppedFluff { .. })));

    // 4. Verify CategorizerEvent stream fired Started -> real capability hooks -> Categorized -> ClauseRouted.
    let mut emitted = Vec::new();
    while let Ok(ev) = events.try_recv() {
        emitted.push(ev);
    }
    assert!(matches!(
        emitted.first(),
        Some(CategorizerEvent::CategorizationStarted { .. })
    ));
    let idx_schema_done = emitted
        .iter()
        .position(|e| {
            matches!(
                e,
                CategorizerEvent::FactoryCapabilityCompleted {
                    factory_id,
                    capability_name,
                    success: true,
                    ..
                } if factory_id == "categorizer" && capability_name == "anvil_cut_burst"
            )
        })
        .expect("real JsonSchemaHook capability completion event must fire");
    let idx_categorized = emitted
        .iter()
        .position(|e| matches!(e, CategorizerEvent::BurstCategorized { .. }))
        .expect("BurstCategorized event");
    let idx_routed = emitted
        .iter()
        .position(|e| matches!(e, CategorizerEvent::ClauseRouted { .. }))
        .expect("ClauseRouted event");
    assert!(idx_schema_done < idx_categorized && idx_categorized < idx_routed);
}

#[tokio::test]
async fn unnamed_new_project_refuses_placeholder_and_emits_assistant_clarification() {
    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let (ingress, mut burst_rx) = MessageIngress::spawn(
        Arc::clone(&history),
        BurstConfig {
            quiet_window: Duration::from_millis(20),
            max_window: Duration::from_millis(100),
            max_messages: 10,
        },
    )
    .unwrap();

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(NoopGitLogReader),
    );

    // Even if a model tries to return `new_project` with null or `"new-project"`,
    // the safety guard must NEVER register a bogus `"new-project"` and must emit a
    // clarifying assistant message persisted to HistoryStore.
    let mock_json = json!({
        "clauses": [
            {
                "subject_kind": "new_project",
                "project_ref": "new-project",
                "new_project_summary": null,
                "intent": "new_work",
                "confidence": "clear",
                "title": "Set up new project",
                "directive": "Ask the user what to name the new project.",
                "priority": 0,
                "target_work_id": null,
                "source_message_ids": ["msg-1"],
                "reasoning": "User wants a new project but gave no name.",
                "clarification_question": "What would you like to name the new project, and what will it be about?"
            }
        ]
    });

    let categorizer = Arc::new(HarnessCategorizer::new(
        MockModel::new().with_text(mock_json.to_string()),
    ));
    let pipeline = BurstPipeline::new(categorizer, Arc::clone(&history), registry.clone());

    ingress
        .ingest_user("we should create a new project")
        .await
        .unwrap();
    let burst = ingress.flush_now().await.unwrap();
    let _ = burst_rx.try_recv();

    let processed = pipeline.process_burst(&burst).await.unwrap();
    assert!(
        registry.list_projects().await.unwrap().is_empty(),
        "placeholder 'new-project' must NOT be registered"
    );
    assert!(processed.actions.iter().any(|a| matches!(
        a,
        RouteAction::RoutedUnsure {
            clarification_question: Some(_),
            ..
        }
    )));
    assert_eq!(processed.replies.len(), 1);
    assert!(
        processed.replies[0].content.contains("name"),
        "expected clarifying reply asking for project name, got: {}",
        processed.replies[0].content
    );
    let recent = history.recent(10).await.unwrap();
    assert_eq!(recent.len(), 2, "expected user msg + assistant clarification in HistoryStore");
}

#[tokio::test]
async fn unsure_lane_always_invokes_ask_llm_factory_even_with_categorizer_draft() {
    use anvil_categorizer::{
        BurstCategorizer, ClauseConfidence, ClauseIntent, ClauseSubject, CutBurst, CutClause,
        HarnessResponder, ResponseSpeaker,
    };
    use anvil_messages::{FlushReason, MessageBurst, StoredMessage};
    use anvil_projects::LocalGitLogReader;
    use async_trait::async_trait;

    struct StubUnsureCategorizer;

    #[async_trait]
    impl BurstCategorizer for StubUnsureCategorizer {
        fn model_name(&self) -> Option<&str> {
            Some("stub-cat")
        }

        async fn categorize(
            &self,
            burst: &MessageBurst,
            _history_tail: &[StoredMessage],
            _global_context: &anvil_projects::GlobalProjectContext,
        ) -> anvil_categorizer::Result<CutBurst> {
            Ok(CutBurst {
                burst_id: burst.id.clone(),
                model: "stub-cat".into(),
                input_tokens: 10,
                output_tokens: 10,
                cached_input_tokens: 0,
                clauses: vec![CutClause {
                    index: 0,
                    subject: ClauseSubject::Unsure {
                        reason: "Target project not specified".into(),
                    },
                    intent: ClauseIntent::Question,
                    title: "Clarify target project".into(),
                    directive: "add dark mode".into(),
                    priority: 0,
                    source_message_ids: vec!["m1".into()],
                    target_work_id: None,
                    confidence: ClauseConfidence::Ambiguous,
                    reasoning: "Could apply to multiple tracked projects.".into(),
                    clarification_question: Some(
                        "Which project should I add dark mode to?".into(),
                    ),
                }],
            })
        }
    }

    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let stored = history
        .append(anvil_messages::InboundMessage::user("add dark mode"))
        .await
        .unwrap();
    let burst = MessageBurst {
        id: anvil_messages::BurstId::generate(),
        messages: vec![stored],
        flush_reason: FlushReason::ManualFlush,
        started_at: chrono::Utc::now(),
        flushed_at: chrono::Utc::now(),
    };

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    registry
        .register_project(Project::new("hazy-trade", "Hazy Trade"))
        .await
        .unwrap();

    let mock_responder = MockModel::new();
    mock_responder.push_response(harness::prelude::ModelResponse::text(
        "Which project would you like dark mode added to — Hazy Trade or another workspace?",
    ));
    let responder: Arc<dyn ResponseSpeaker> = Arc::new(HarnessResponder::new(mock_responder));

    let pipe = BurstPipeline::new(Arc::new(StubUnsureCategorizer), history, registry)
        .with_responder(responder);
    let mut rx = pipe.subscribe();

    let processed = pipe.process_burst(&burst).await.expect("process burst");
    assert_eq!(processed.replies.len(), 1);
    assert!(processed.replies[0].content.contains("Hazy Trade"));

    let mut saw_unsure_started = false;
    let mut saw_unsure_completed = false;
    while let Ok(ev) = rx.try_recv() {
        match ev {
            CategorizerEvent::ResponderStarted { lane, .. } if lane == "unsure" => {
                saw_unsure_started = true;
            }
            CategorizerEvent::ResponderCompleted { lane, .. } if lane == "unsure" => {
                saw_unsure_completed = true;
            }
            _ => {}
        }
    }
    assert!(saw_unsure_started, "expected ? Ask LLM factory ResponderStarted");
    assert!(
        saw_unsure_completed,
        "expected ? Ask LLM factory ResponderCompleted"
    );
}

#[tokio::test]
async fn adopting_existing_repo_from_burst_belt_registers_and_binds_workspace() {
    use anvil_categorizer::{
        AdoptedRepoReport, BurstCategorizer, ClauseConfidence, ClauseIntent, ClauseSubject,
        CutBurst, CutClause, WorkspaceAdopter,
    };
    use anvil_messages::{FlushReason, MessageBurst, StoredMessage};
    use anvil_projects::{LocalGitLogReader, WorkspaceBinding};
    use async_trait::async_trait;

    struct StubAdoptCategorizer;
    #[async_trait]
    impl BurstCategorizer for StubAdoptCategorizer {
        fn model_name(&self) -> Option<&str> {
            Some("stub-cat")
        }
        async fn categorize(
            &self,
            burst: &MessageBurst,
            _history_tail: &[StoredMessage],
            _global_context: &anvil_projects::GlobalProjectContext,
        ) -> anvil_categorizer::Result<CutBurst> {
            Ok(CutBurst {
                burst_id: burst.id.clone(),
                model: "stub-cat".into(),
                input_tokens: 12,
                output_tokens: 14,
                cached_input_tokens: 0,
                clauses: vec![CutClause {
                    index: 0,
                    subject: ClauseSubject::NewProject {
                        suggested_name: "demo-repo".into(),
                        summary: "Adopt existing repo".into(),
                        repo_path: Some("/tmp/demo-repo".into()),
                    },
                    intent: ClauseIntent::NewWork,
                    confidence: ClauseConfidence::Clear,
                    title: "Adopt demo-repo".into(),
                    directive: "Adopt /tmp/demo-repo".into(),
                    priority: 0,
                    target_work_id: None,
                    source_message_ids: vec!["m1".into()],
                    reasoning: "User supplied an existing local repo path.".into(),
                    clarification_question: None,
                }],
            })
        }
    }

    struct StubAdopter;
    #[async_trait]
    impl WorkspaceAdopter for StubAdopter {
        async fn adopt_existing_repo(&self, raw_path: &str) -> Result<AdoptedRepoReport, String> {
            Ok(AdoptedRepoReport {
                canonical_path: raw_path.to_string(),
                verified_git: true,
                branch: Some("main".to_string()),
                head_commit: Some("abc1234".to_string()),
                dirty_files: 0,
                detected_stack: Some("Rust (Cargo.toml)".to_string()),
                readme_summary: Some("Fast local CLI".to_string()),
                binding: WorkspaceBinding::local(raw_path)
                    .with_git_verified(true)
                    .with_branch("main"),
            })
        }
    }

    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let stored = history
        .append(anvil_messages::InboundMessage::user("adopt /tmp/demo-repo"))
        .await
        .unwrap();
    let burst = MessageBurst {
        id: anvil_messages::BurstId::generate(),
        messages: vec![stored],
        flush_reason: FlushReason::ManualFlush,
        started_at: chrono::Utc::now(),
        flushed_at: chrono::Utc::now(),
    };

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let pipe = BurstPipeline::new(Arc::new(StubAdoptCategorizer), history, registry.clone())
        .with_workspace_adopter(Arc::new(StubAdopter));

    let processed = pipe.process_burst(&burst).await.expect("process adopt burst");
    assert_eq!(processed.actions.len(), 1);
    match &processed.actions[0] {
        RouteAction::RegisteredProject {
            project_id,
            adopted_repo_path,
            verified_git,
            branch,
            ..
        } => {
            assert_eq!(project_id.as_str(), "demo-repo");
            assert_eq!(adopted_repo_path.as_deref(), Some("/tmp/demo-repo"));
            assert!(*verified_git);
            assert_eq!(branch.as_deref(), Some("main"));
        }
        other => panic!("expected RegisteredProject, got {other:?}"),
    }

    let proj = registry
        .get_project(&anvil_projects::ProjectId::new("demo-repo"))
        .await
        .unwrap()
        .expect("project registered");
    assert!(proj.properties.git_repo.is_acquired());
    assert_eq!(
        proj.properties.git_repo.as_acquired().map(|b| b.path.as_str()),
        Some("/tmp/demo-repo")
    );
    assert!(processed.replies[0].content.contains("Adopted existing local repo"));
}

#[tokio::test]
async fn new_project_emits_burst_categorized_and_clause_routed_before_project_upserted() {
    use anvil_categorizer::{
        BurstCategorizer, CategorizerError, ClauseConfidence, ClauseIntent, ClauseSubject,
        CutBurst, CutClause,
    };
    use anvil_messages::{FlushReason, MessageBurst};
    use anvil_projects::GlobalProjectContext;
    use async_trait::async_trait;
    use tokio::sync::broadcast;

    struct StubNewProjectCategorizer;
    #[async_trait]
    impl BurstCategorizer for StubNewProjectCategorizer {
        fn model_name(&self) -> Option<&str> {
            Some("stub-model")
        }
        async fn categorize(
            &self,
            burst: &MessageBurst,
            _history_tail: &[anvil_messages::StoredMessage],
            _global_context: &GlobalProjectContext,
        ) -> Result<CutBurst, CategorizerError> {
            Ok(CutBurst {
                burst_id: burst.id.clone(),
                model: "stub-model".to_string(),
                input_tokens: 10,
                output_tokens: 10,
                cached_input_tokens: 0,
                clauses: vec![CutClause {
                    index: 0,
                    subject: ClauseSubject::NewProject {
                        suggested_name: "notes-cli".to_string(),
                        summary: "Local markdown notes CLI".to_string(),
                        repo_path: None,
                    },
                    intent: ClauseIntent::NewWork,
                    confidence: ClauseConfidence::Clear,
                    title: "Create notes-cli".to_string(),
                    directive: "Create a new project called notes-cli".to_string(),
                    priority: 0,
                    target_work_id: None,
                    source_message_ids: vec![burst.messages[0].id.to_string()],
                    clarification_question: None,
                    reasoning: "explicit new project name".to_string(),
                }],
            })
        }
    }

    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let stored = history
        .append(anvil_messages::InboundMessage::user(
            "Create a new project called notes-cli",
        ))
        .await
        .unwrap();
    let burst = MessageBurst {
        id: anvil_messages::BurstId::generate(),
        messages: vec![stored],
        flush_reason: FlushReason::ManualFlush,
        started_at: chrono::Utc::now(),
        flushed_at: chrono::Utc::now(),
    };

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(NoopGitLogReader),
    );
    let pipe = BurstPipeline::new(Arc::new(StubNewProjectCategorizer), history, registry.clone());

    let mut cat_rx = pipe.subscribe();
    let mut proj_rx = registry.subscribe();

    // Observe the EXACT instant `ProjectUpserted` arrives on `proj_rx`:
    // both `BurstCategorized` and `ClauseRouted(RegisteredProject)` MUST already be queued on `cat_rx`!
    let observer = tokio::spawn(async move {
        let mut saw_cat_done = false;
        let mut saw_route_new_project = false;
        loop {
            match proj_rx.recv().await {
                Ok(anvil_projects::ProjectEvent::ProjectUpserted { project })
                    if project.id.as_str() == "notes-cli" =>
                {
                    loop {
                        match cat_rx.try_recv() {
                            Ok(CategorizerEvent::BurstCategorized { .. }) => {
                                saw_cat_done = true;
                            }
                            Ok(CategorizerEvent::ClauseRouted { action, .. })
                                if matches!(
                                    action.as_ref(),
                                    RouteAction::RegisteredProject { project_id, .. }
                                        if project_id.as_str() == "notes-cli"
                                ) =>
                            {
                                assert!(
                                    saw_cat_done,
                                    "BurstCategorized must precede ClauseRouted"
                                );
                                saw_route_new_project = true;
                            }
                            Ok(_) => {}
                            Err(broadcast::error::TryRecvError::Empty)
                            | Err(broadcast::error::TryRecvError::Closed) => break,
                            Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                        }
                    }
                    break;
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        (saw_cat_done, saw_route_new_project)
    });

    let _ = pipe
        .process_burst(&burst)
        .await
        .expect("process new_project burst");
    let (saw_cat_done, saw_route_new_project) = observer.await.unwrap();
    assert!(
        saw_cat_done,
        "BurstCategorized (CAT DONE) must already be emitted before ProjectUpserted"
    );
    assert!(
        saw_route_new_project,
        "ClauseRouted (ROUTE NEW_PROJECT) must already be emitted before ProjectUpserted"
    );
}

#[tokio::test]
async fn system_ops_clause_routes_to_system_ops_gate_with_hydrated_cluster_nodes_and_splits_mixed_burst() {
    use anvil_categorizer::{
        ClusterContextProvider, SystemOpsAgent, SystemOpsOutput, SystemOpsRequest,
    };
    use anvil_messages::{FlushReason, MessageBurst};
    use anvil_projects::ClusterNodeSummary;
    use async_trait::async_trait;
    use tokio::sync::Mutex;

    struct StubClusterProvider;
    #[async_trait]
    impl ClusterContextProvider for StubClusterProvider {
        async fn cluster_nodes(&self) -> Vec<ClusterNodeSummary> {
            vec![
                ClusterNodeSummary {
                    node_id: "node-wsl".into(),
                    label: "ubuntu-wsl".into(),
                    role: "leader".into(),
                    is_local: true,
                    online: true,
                    advertise_addr: Some("http://100.88.49.60:4180".into()),
                    os: "linux".into(),
                    environment: "wsl".into(),
                    arch: "x86_64".into(),
                    capabilities: vec!["linux".into(), "wsl".into(), "rust".into()],
                    harnesses: vec!["codex".into(), "pi".into()],
                    sandbox: false,
                    sandbox_root: None,
                    telemetry: Default::default(),
                },
                ClusterNodeSummary {
                    node_id: "node-arch".into(),
                    label: "archlinux".into(),
                    role: "follower".into(),
                    is_local: false,
                    online: true,
                    advertise_addr: Some("http://100.88.140.200:4180".into()),
                    os: "linux".into(),
                    environment: "archlinux".into(),
                    arch: "x86_64".into(),
                    capabilities: vec!["linux".into(), "archlinux".into(), "rust".into()],
                    harnesses: vec!["codex".into()],
                    sandbox: false,
                    sandbox_root: None,
                    telemetry: Default::default(),
                },
                ClusterNodeSummary {
                    node_id: "node-mac".into(),
                    label: "mac-studio".into(),
                    role: "follower".into(),
                    is_local: false,
                    online: true,
                    advertise_addr: Some("http://100.88.140.205:4180".into()),
                    os: "macos".into(),
                    environment: "macos".into(),
                    arch: "aarch64".into(),
                    capabilities: vec!["macos".into(), "xcode".into(), "ios".into()],
                    harnesses: vec!["claude".into(), "codex".into()],
                    sandbox: false,
                    sandbox_root: None,
                    telemetry: Default::default(),
                },
            ]
        }
    }

    struct CaptureSystemOps {
        captured: Arc<Mutex<Vec<SystemOpsRequest>>>,
    }
    #[async_trait]
    impl SystemOpsAgent for CaptureSystemOps {
        async fn handle(
            &self,
            req: SystemOpsRequest,
            _events: Option<&tokio::sync::broadcast::Sender<CategorizerEvent>>,
        ) -> anvil_categorizer::Result<SystemOpsOutput> {
            self.captured.lock().await.push(req);
            Ok(SystemOpsOutput {
                content: "Connected nodes: ubuntu-wsl (leader), archlinux (online), mac-studio (macos/ios).".into(),
                model: Some("stub-sysops".into()),
                input_tokens: 42,
                output_tokens: 18,
                cached_input_tokens: 0,
                tool_calls_executed: 1,
            })
        }
    }

    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(NoopGitLogReader),
    );
    registry
        .register_project(
            Project::new("hazy-trade", "Hazy Trade").with_summary("Rust trading engine"),
        )
        .await
        .unwrap();

    let stored = history
        .append(anvil_messages::InboundMessage::user(
            "check why archlinux isn't showing up and also add a health endpoint to hazy-trade",
        ))
        .await
        .unwrap();
    let burst = MessageBurst {
        id: anvil_messages::BurstId::generate(),
        messages: vec![stored.clone()],
        flush_reason: FlushReason::ManualFlush,
        started_at: chrono::Utc::now(),
        flushed_at: chrono::Utc::now(),
    };

    // Mixed burst: clause 0 -> system_ops, clause 1 -> project(hazy-trade)
    let scripted_cut = json!({
        "clauses": [
            {
                "subject_kind": "system_ops",
                "project_ref": "cluster_nodes",
                "new_project_summary": null,
                "repo_path": null,
                "intent": "question",
                "confidence": "clear",
                "title": "Diagnose archlinux node visibility",
                "directive": "Check why archlinux isn't showing up in the cluster.",
                "priority": 0,
                "target_work_id": null,
                "source_message_ids": [stored.id.to_string()],
                "reasoning": "User is asking about Anvil Agents' own cluster node visibility.",
                "clarification_question": null
            },
            {
                "subject_kind": "project",
                "project_ref": "hazy-trade",
                "new_project_summary": null,
                "repo_path": null,
                "intent": "new_work",
                "confidence": "clear",
                "title": "Add health endpoint",
                "directive": "Add a health endpoint to hazy-trade.",
                "priority": 0,
                "target_work_id": null,
                "source_message_ids": [stored.id.to_string()],
                "reasoning": "Concrete project work for hazy-trade.",
                "clarification_question": null
            }
        ]
    });

    let categorizer = Arc::new(HarnessCategorizer::new(
        MockModel::new().with_text(scripted_cut.to_string()),
    ));
    let captured = Arc::new(Mutex::new(Vec::new()));
    let sysops = Arc::new(CaptureSystemOps {
        captured: Arc::clone(&captured),
    });

    let pipe = BurstPipeline::new(categorizer, Arc::clone(&history), registry.clone())
        .with_cluster_context_provider(Arc::new(StubClusterProvider))
        .with_system_ops_agent(sysops);

    let outcome = pipe.process_burst(&burst).await.expect("process mixed burst");
    assert_eq!(outcome.actions.len(), 2);
    assert!(matches!(
        &outcome.actions[0],
        RouteAction::HandledSystemOps { topic, .. } if topic == "cluster_nodes"
    ));
    assert!(matches!(
        &outcome.actions[1],
        RouteAction::QueuedWork { project_id, .. } if project_id.as_str() == "hazy-trade"
    ));

    // SystemOps gate received live hydrated cluster nodes (including archlinux & mac-studio)!
    let reqs = captured.lock().await;
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].global_context.nodes.len(), 3);
    let rendered = reqs[0].global_context.render_for_prompt();
    assert!(rendered.contains("archlinux"), "prompt must include archlinux: {rendered}");
    assert!(rendered.contains("mac-studio"), "prompt must include mac-studio: {rendered}");
    assert!(rendered.contains("ios"), "prompt must include ios capability: {rendered}");

    // Outbound Chat Bus composes the System Ops answer + Hazy Trade receipt into a cohesive assistant reply!
    let tail = history.recent(10).await.unwrap();
    assert!(
        tail.iter().any(|m| {
            m.sender == anvil_messages::Sender::Assistant
                && m.content.contains("System Ops")
                && m.content.contains("archlinux")
                && m.content.contains("Hazy Trade")
        }),
        "expected composed assistant reply containing System Ops (archlinux) and Hazy Trade in history tail: {tail:?}"
    );
    let stack = registry
        .project_snapshot(&ProjectId::new("hazy-trade"))
        .await
        .unwrap()
        .expect("hazy-trade project snapshot");
    assert_eq!(stack.stack.queued.len(), 1);
    assert_eq!(stack.stack.queued[0].title, "Add health endpoint");
}

#[tokio::test]
async fn new_project_explicit_node_initializes_scratch_and_auto_stays_cluster_unbound() {
    use anvil_categorizer::{
        AdoptedRepoReport, ClusterContextProvider, InitializedScratchReport, WorkspaceAdopter,
    };
    use anvil_projects::{ClusterNodeSummary, WorkerId, WorkspaceBinding};
    use tokio::sync::Mutex;

    struct StubCluster;
    #[async_trait::async_trait]
    impl ClusterContextProvider for StubCluster {
        async fn cluster_nodes(&self) -> Vec<ClusterNodeSummary> {
            vec![
                ClusterNodeSummary {
                    node_id: "node-wsl".into(),
                    label: "ubuntu-wsl".into(),
                    role: "leader".into(),
                    is_local: true,
                    online: true,
                    os: "linux".into(),
                    environment: "wsl".into(),
                    arch: "x86_64".into(),
                    capabilities: vec!["linux".into(), "wsl".into()],
                    harnesses: vec!["codex".into()],
                    advertise_addr: Some("http://10.0.0.83:4180".into()),
                    sandbox: false,
                    sandbox_root: None,
                    telemetry: Default::default(),
                },
                ClusterNodeSummary {
                    node_id: "node-arch".into(),
                    label: "archlinux".into(),
                    role: "follower".into(),
                    is_local: false,
                    online: true,
                    os: "linux".into(),
                    environment: "archlinux".into(),
                    arch: "x86_64".into(),
                    capabilities: vec!["archlinux".into(), "linux".into()],
                    harnesses: vec!["codex".into()],
                    advertise_addr: Some("http://10.0.0.83:4181".into()),
                    sandbox: false,
                    sandbox_root: None,
                    telemetry: Default::default(),
                },
            ]
        }
    }

    struct RecordingAdopter {
        calls: Arc<Mutex<Vec<(String, String)>>>,
    }
    #[async_trait::async_trait]
    impl WorkspaceAdopter for RecordingAdopter {
        async fn adopt_existing_repo(&self, _raw_path: &str) -> Result<AdoptedRepoReport, String> {
            Err("unused".into())
        }
        async fn init_scratch_on_worker(
            &self,
            project_id: &str,
            target_worker: &str,
        ) -> Result<InitializedScratchReport, String> {
            self.calls
                .lock()
                .await
                .push((project_id.to_string(), target_worker.to_string()));
            let path = format!("/var/lib/anvil-agentd/workspaces/{project_id}");
            let binding = WorkspaceBinding::on_worker(WorkerId::new("node-arch"), path.clone())
                .with_git_verified(true)
                .with_branch("main");
            Ok(InitializedScratchReport {
                worker_id: "node-arch".into(),
                worker_label: "archlinux".into(),
                workspace_path: path,
                verified_git: true,
                branch: Some("main".into()),
                binding,
            })
        }
    }

    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(NoopGitLogReader),
    );
    let calls = Arc::new(Mutex::new(Vec::new()));

    // 1. Machine-independent Auto project creation (no node named -> stays cluster-unbound).
    let stored_auto = history
        .append(anvil_messages::InboundMessage::user(
            "make a new project called nebula",
        ))
        .await
        .unwrap();
    let burst_auto = anvil_messages::MessageBurst {
        id: anvil_messages::BurstId::generate(),
        messages: vec![stored_auto.clone()],
        flush_reason: anvil_messages::FlushReason::QuietWindow,
        started_at: chrono::Utc::now(),
        flushed_at: chrono::Utc::now(),
    };
    let cut_auto = serde_json::json!({
        "clauses": [{
            "subject_kind": "new_project",
            "project_ref": "nebula",
            "new_project_summary": "A cross-platform CLI tool",
            "repo_path": null,
            "intent": "new_work",
            "confidence": "clear",
            "title": "Create nebula",
            "directive": "Create a new project named nebula.",
            "priority": 0,
            "target_work_id": null,
            "source_message_ids": [stored_auto.id.to_string()],
            "reasoning": "New project with no specific machine requested.",
            "clarification_question": null
        }]
    });
    let pipe_auto = BurstPipeline::new(
        Arc::new(HarnessCategorizer::new(
            MockModel::new().with_text(cut_auto.to_string()),
        )),
        Arc::clone(&history),
        registry.clone(),
    )
    .with_cluster_context_provider(Arc::new(StubCluster))
    .with_workspace_adopter(Arc::new(RecordingAdopter {
        calls: Arc::clone(&calls),
    }));

    let res_auto = pipe_auto.process_burst(&burst_auto).await.unwrap();
    assert!(calls.lock().await.is_empty(), "Auto NewProject must stay cluster-unbound");
    assert!(matches!(
        &res_auto.actions[0],
        RouteAction::RegisteredProject {
            project_id,
            initialized_host_label: None,
            host_init_warning: None,
            ..
        } if project_id.as_str() == "nebula"
    ));
    assert!(
        res_auto.replies[0]
            .content
            .to_ascii_lowercase()
            .contains("no host checkout"),
        "expected honest unbound cluster confirmation: {}",
        res_auto.replies[0].content
    );

    // 2. Explicit target node requested ("on archlinux") -> initializes scratch workspace on archlinux immediately!
    let stored_arch = history
        .append(anvil_messages::InboundMessage::user("zeezeezaza"))
        .await
        .unwrap();
    let burst_arch = anvil_messages::MessageBurst {
        id: anvil_messages::BurstId::generate(),
        messages: vec![stored_arch.clone()],
        flush_reason: anvil_messages::FlushReason::QuietWindow,
        started_at: chrono::Utc::now(),
        flushed_at: chrono::Utc::now(),
    };
    let cut_arch = serde_json::json!({
        "clauses": [{
            "subject_kind": "new_project",
            "project_ref": "zeezeezaza",
            "new_project_summary": "A new project named zeezeezaza on archlinux",
            "repo_path": null,
            "intent": "new_work",
            "confidence": "clear",
            "title": "Create zeezeezaza",
            "directive": "Create a new project named `zeezeezaza` on the `archlinux` node.",
            "priority": 0,
            "target_work_id": null,
            "source_message_ids": [stored_arch.id.to_string()],
            "reasoning": "User explicitly requested archlinux.",
            "clarification_question": null
        }]
    });
    let pipe_arch = BurstPipeline::new(
        Arc::new(HarnessCategorizer::new(
            MockModel::new().with_text(cut_arch.to_string()),
        )),
        Arc::clone(&history),
        registry.clone(),
    )
    .with_cluster_context_provider(Arc::new(StubCluster))
    .with_workspace_adopter(Arc::new(RecordingAdopter {
        calls: Arc::clone(&calls),
    }));

    let res_arch = pipe_arch.process_burst(&burst_arch).await.unwrap();
    assert_eq!(
        *calls.lock().await,
        vec![("zeezeezaza".to_string(), "archlinux".to_string())]
    );
    assert!(matches!(
        &res_arch.actions[0],
        RouteAction::RegisteredProject {
            project_id,
            initialized_host_label: Some(host),
            initialized_workspace_path: Some(path),
            verified_git: true,
            ..
        } if project_id.as_str() == "zeezeezaza"
            && host == "archlinux"
            && path.ends_with("/zeezeezaza")
    ));
    assert!(
        res_arch.replies[0].content.contains("archlinux")
            && res_arch.replies[0].content.contains("cluster-portable"),
        "expected truthful archlinux + cluster-portable reply: {}",
        res_arch.replies[0].content
    );
}

#[tokio::test]
async fn deterministic_pm_question_reply_routes_directly_and_falls_back_to_llm_when_switching_projects() {
    use anvil_categorizer::{
        OutboundBatchConfig, OutboundChatBus, OutboundFacts, OutboundItem, ProjectOrganizeRequest,
        ProjectOrganizerOutput, ProjectStackOrganizer,
    };
    use tokio::sync::{Mutex, broadcast};

    struct CapturingOrganizer {
        received: Arc<Mutex<Vec<(String, String)>>>,
    }
    #[async_trait::async_trait]
    impl ProjectStackOrganizer for CapturingOrganizer {
        async fn organize(
            &self,
            req: ProjectOrganizeRequest,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<anvil_categorizer::CategorizerEvent>,
        ) -> anvil_categorizer::Result<ProjectOrganizerOutput> {
            self.received
                .lock()
                .await
                .push((req.project_id.to_string(), req.directive.clone()));
            Ok(ProjectOrganizerOutput {
                summary: format!("PM {} accepted reply.", req.project_id),
                mutated_stack: false,
                tool_calls_executed: 1,
                model: Some("stub-pm".into()),
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                uncached_input_tokens: 0,
                context_report_json: None,
                published_to_outbound: false,
                accepted_receipt_hint: None,
            })
        }
    }

    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(NoopGitLogReader),
    );
    registry
        .register_project(Project::new("alpha", "Alpha App").with_summary("Primary web app"))
        .await
        .unwrap();
    registry
        .register_project(Project::new("beta", "Beta CLI").with_summary("Secondary CLI tool"))
        .await
        .unwrap();

    // 1. Alpha's PM sends an asking question onto OutboundChatBus (`requires_reply = true`).
    let bus = OutboundChatBus::spawn(
        Arc::clone(&history),
        None,
        OutboundBatchConfig {
            quiet_window_ms: 200,
            max_window_ms: 500,
            max_items: 8,
            compose_timeout_ms: 1000,
        },
    )
    .unwrap();
    bus.publish(
        OutboundItem::question(
            "project:alpha",
            "Should we fix the clipped mobile Pay button before shipping?",
        )
        .with_lane("project")
        .with_project("alpha")
        .with_requires_reply(true)
        .with_facts(
            OutboundFacts::default()
                .with_subject("Human Trier found mobile checkout clip")
                .with_question("Should we fix the clipped mobile Pay button before shipping?")
                .with_question_id("pmq-alpha-1")
                .with_question_context("Human Trier saw Pay button cut off at 390x844")
                .with_choices(["Yes, fix it first", "Ship as-is"]),
        ),
    )
    .await
    .unwrap();
    // `OutboundItem::question` is non-batchable and delivers immediately; `flush_now()` acts as a barrier.
    let _ = bus.flush_now().await;

    let tail_after_q = history.recent(5).await.unwrap();
    let asst_q = tail_after_q
        .iter()
        .rev()
        .find(|m| m.sender == anvil_messages::Sender::Assistant)
        .expect("delivered PM question");
    assert_eq!(
        asst_q.metadata.get("asking_project_id").and_then(|v| v.as_str()),
        Some("alpha")
    );
    assert_eq!(
        asst_q.metadata.get("requires_reply").and_then(|v| v.as_bool()),
        Some(true)
    );
    let q_msg_id = asst_q.id.to_string();

    // 2. User answers plainly -> deterministically routed straight back to `alpha` PM with 0 LLM calls!
    let user_reply = history
        .append(anvil_messages::InboundMessage::user("yes, fix it first"))
        .await
        .unwrap();
    let reply_burst = anvil_messages::MessageBurst {
        id: anvil_messages::BurstId::generate(),
        messages: vec![user_reply],
        flush_reason: anvil_messages::FlushReason::QuietWindow,
        started_at: chrono::Utc::now(),
        flushed_at: chrono::Utc::now(),
    };
    let received_pm = Arc::new(Mutex::new(Vec::new()));
    let empty_llm = MockModel::new();
    let pipe_det = BurstPipeline::new(
        Arc::new(HarnessCategorizer::new(empty_llm.clone())),
        Arc::clone(&history),
        registry.clone(),
    )
    .with_project_organizer(Arc::new(CapturingOrganizer {
        received: Arc::clone(&received_pm),
    }));

    let det_out = pipe_det.process_burst(&reply_burst).await.unwrap();
    assert_eq!(det_out.cut_burst.model, "deterministic-pm-question-router");
    assert!(
        empty_llm.recorded_requests().is_empty(),
        "deterministic PM reply fast-path must consume 0 categorizer LLM calls"
    );
    let pm_calls = received_pm.lock().await.clone();
    assert_eq!(pm_calls.len(), 1);
    assert_eq!(pm_calls[0].0, "alpha");
    assert!(pm_calls[0].1.contains("Original PM Question:"));
    assert!(pm_calls[0].1.contains("Human Trier saw Pay button cut off"));
    assert!(pm_calls[0].1.contains("yes, fix it first"));

    // 3. Alpha asks again, user ignores it and names ANOTHER tracked project (`beta`) ->
    //    must yield cleanly and fall back to Categorizer LLM deducing `beta`!
    bus.publish(
        OutboundItem::question("project:alpha", "Keep dark theme default?")
            .with_lane("project")
            .with_project("alpha")
            .with_requires_reply(true)
            .with_facts(
                OutboundFacts::default()
                    .with_question("Keep dark theme default?")
                    .with_question_id("pmq-alpha-2"),
            ),
    )
    .await
    .unwrap();
    let _ = bus.flush_now().await;

    let switch_msg = history
        .append(anvil_messages::InboundMessage::user(
            "hold on, fix the arg parser bug in beta first",
        ))
        .await
        .unwrap();
    let switch_burst = anvil_messages::MessageBurst {
        id: anvil_messages::BurstId::generate(),
        messages: vec![switch_msg.clone()],
        flush_reason: anvil_messages::FlushReason::QuietWindow,
        started_at: chrono::Utc::now(),
        flushed_at: chrono::Utc::now(),
    };
    let llm_cut_beta = serde_json::json!({
        "clauses": [{
            "subject_kind": "project",
            "project_ref": "beta",
            "new_project_summary": null,
            "repo_path": null,
            "intent": "new_work",
            "confidence": "clear",
            "title": "Fix arg parser bug",
            "directive": "Fix the arg parser bug in beta.",
            "priority": 10,
            "target_work_id": null,
            "source_message_ids": [switch_msg.id.to_string()],
            "reasoning": "User explicitly named beta.",
            "clarification_question": null
        }]
    });
    let llm_mock = MockModel::new().with_text(llm_cut_beta.to_string());
    let pipe_fb = BurstPipeline::new(
        Arc::new(HarnessCategorizer::new(llm_mock.clone())),
        Arc::clone(&history),
        registry.clone(),
    )
    .with_project_organizer(Arc::new(CapturingOrganizer {
        received: Arc::clone(&received_pm),
    }));

    let fb_out = pipe_fb.process_burst(&switch_burst).await.unwrap();
    assert_eq!(llm_mock.recorded_requests().len(), 1);
    assert!(matches!(
        &fb_out.actions[0],
        RouteAction::DelegatedToProjectAgent { project_id, .. } if project_id.as_str() == "beta"
    ));

    // 4. Explicit `reply_to_message_id` metadata re-routes deterministically even after other turns!
    let explicit_msg = history
        .append(
            anvil_messages::InboundMessage::user("actually ship it as-is")
                .with_metadata("reply_to_message_id", serde_json::json!(q_msg_id)),
        )
        .await
        .unwrap();
    let explicit_burst = anvil_messages::MessageBurst {
        id: anvil_messages::BurstId::generate(),
        messages: vec![explicit_msg],
        flush_reason: anvil_messages::FlushReason::QuietWindow,
        started_at: chrono::Utc::now(),
        flushed_at: chrono::Utc::now(),
    };
    let zero_llm = MockModel::new();
    let pipe_exp = BurstPipeline::new(
        Arc::new(HarnessCategorizer::new(zero_llm.clone())),
        Arc::clone(&history),
        registry.clone(),
    )
    .with_project_organizer(Arc::new(CapturingOrganizer {
        received: Arc::clone(&received_pm),
    }));
    let exp_out = pipe_exp.process_burst(&explicit_burst).await.unwrap();
    assert_eq!(exp_out.cut_burst.model, "deterministic-pm-question-router");
    assert!(zero_llm.recorded_requests().is_empty());
    assert!(matches!(
        &exp_out.actions[0],
        RouteAction::DelegatedToProjectAgent { project_id, .. } if project_id.as_str() == "alpha"
    ));

    // 5. Explicit `reply_to_project_id` metadata also re-routes deterministically with 0 LLM calls.
    let explicit_pid_msg = history
        .append(
            anvil_messages::InboundMessage::user("yes keep dark theme")
                .with_metadata("reply_to_project_id", serde_json::json!("alpha")),
        )
        .await
        .unwrap();
    let explicit_pid_burst = anvil_messages::MessageBurst {
        id: anvil_messages::BurstId::generate(),
        messages: vec![explicit_pid_msg],
        flush_reason: anvil_messages::FlushReason::QuietWindow,
        started_at: chrono::Utc::now(),
        flushed_at: chrono::Utc::now(),
    };
    let zero_llm_2 = MockModel::new();
    let pipe_exp_2 = BurstPipeline::new(
        Arc::new(HarnessCategorizer::new(zero_llm_2.clone())),
        Arc::clone(&history),
        registry,
    )
    .with_project_organizer(Arc::new(CapturingOrganizer {
        received: Arc::clone(&received_pm),
    }));
    let exp_pid_out = pipe_exp_2.process_burst(&explicit_pid_burst).await.unwrap();
    assert_eq!(exp_pid_out.cut_burst.model, "deterministic-pm-question-router");
    assert!(zero_llm_2.recorded_requests().is_empty());
    assert!(matches!(
        &exp_pid_out.actions[0],
        RouteAction::DelegatedToProjectAgent { project_id, .. } if project_id.as_str() == "alpha"
    ));
}

#[tokio::test]
async fn human_trier_clause_routes_to_trier_agent_with_resolved_project() {
    use anvil_categorizer::{HumanTrierAgent, HumanTrierOutput, HumanTrierRequest};
    use tokio::sync::{Mutex, broadcast};

    struct StubHumanTrier {
        captured: Arc<Mutex<Vec<HumanTrierRequest>>>,
    }
    #[async_trait::async_trait]
    impl HumanTrierAgent for StubHumanTrier {
        fn model_name(&self) -> Option<&str> {
            Some("stub-trier")
        }
        async fn handle(
            &self,
            req: HumanTrierRequest,
            _events: Option<&broadcast::Sender<anvil_categorizer::CategorizerEvent>>,
        ) -> anvil_categorizer::Result<HumanTrierOutput> {
            self.captured.lock().await.push(req.clone());
            Ok(HumanTrierOutput {
                content: "Tested checkout at http://127.0.0.1:5173 and deployed feedback packet to PM."
                    .into(),
                verdict: "issues_found".into(),
                target_project_id: req.project_id,
                packet_deployed: true,
                packet_id: Some("trier-pkt-test1".into()),
                observations: Vec::new(),
                steps_taken: Vec::new(),
                model: Some("stub-trier".into()),
                input_tokens: 12,
                output_tokens: 8,
                cached_input_tokens: 0,
                tool_calls_executed: 3,
                incomplete_output: false,
                completed_work_ids: Vec::new(),
            })
        }
    }

    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(NoopGitLogReader),
    );
    registry
        .register_project(Project::new("hazy-chat", "Hazy Chat").with_summary("Private chat app"))
        .await
        .unwrap();

    let stored = history
        .append(anvil_messages::InboundMessage::user(
            "have the human trier test hazy-chat at http://127.0.0.1:5173 like a real user",
        ))
        .await
        .unwrap();
    let burst = anvil_messages::MessageBurst {
        id: anvil_messages::BurstId::generate(),
        messages: vec![stored.clone()],
        flush_reason: anvil_messages::FlushReason::QuietWindow,
        started_at: chrono::Utc::now(),
        flushed_at: chrono::Utc::now(),
    };
    let cut = serde_json::json!({
        "clauses": [{
            "subject_kind": "human_trier",
            "project_ref": "hazy-chat",
            "new_project_summary": null,
            "repo_path": null,
            "intent": "new_work",
            "confidence": "clear",
            "title": "Exploratory QA on hazy-chat",
            "directive": "Test hazy-chat at http://127.0.0.1:5173 as a real human user and deploy feedback packet to PM.",
            "priority": 0,
            "target_work_id": null,
            "source_message_ids": [stored.id.to_string()],
            "reasoning": "User explicitly asked the Human Trier to test hazy-chat.",
            "clarification_question": null
        }]
    });

    let captured = Arc::new(Mutex::new(Vec::new()));
    let pipe = BurstPipeline::new(
        Arc::new(HarnessCategorizer::new(MockModel::new().with_text(cut.to_string()))),
        Arc::clone(&history),
        registry,
    )
    .with_human_trier_agent(Arc::new(StubHumanTrier {
        captured: Arc::clone(&captured),
    }));

    let out = pipe.process_burst(&burst).await.unwrap();
    assert!(matches!(
        &out.actions[0],
        RouteAction::HandledHumanTrier { project_id: Some(pid), .. } if pid.as_str() == "hazy-chat"
    ));
    let reqs = captured.lock().await;
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].project_id.as_deref(), Some("hazy-chat"));
    assert_eq!(reqs[0].target_url.as_deref(), Some("http://127.0.0.1:5173"));
    assert!(reqs[0].auto_deploy_feedback_packet);
}

#[tokio::test]
async fn aa013_parallel_cross_project_delegation_preserves_same_project_serialization() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use anvil_categorizer::{
        CategorizerEvent, ProjectOrganizeRequest, ProjectOrganizerOutput, ProjectStackOrganizer,
    };
    use tokio::sync::{Mutex, broadcast};

    struct TimedParallelOrganizer {
        in_flight: Arc<AtomicUsize>,
        max_concurrent: Arc<AtomicUsize>,
        same_project_order: Arc<Mutex<Vec<String>>>,
        stockroom_active: Arc<AtomicUsize>,
        stockroom_overlap_detected: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl ProjectStackOrganizer for TimedParallelOrganizer {
        async fn organize(
            &self,
            req: ProjectOrganizeRequest,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<ProjectOrganizerOutput> {
            let cur = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_concurrent.fetch_max(cur, Ordering::SeqCst);

            if req.project_id.as_str() == "stockroom" {
                let prev = self.stockroom_active.fetch_add(1, Ordering::SeqCst);
                if prev > 0 {
                    self.stockroom_overlap_detected.fetch_add(1, Ordering::SeqCst);
                }
                self.same_project_order
                    .lock()
                    .await
                    .push(format!("start:{}", req.title));
                tokio::time::sleep(Duration::from_millis(80)).await;
                self.same_project_order
                    .lock()
                    .await
                    .push(format!("end:{}", req.title));
                self.stockroom_active.fetch_sub(1, Ordering::SeqCst);
            } else {
                tokio::time::sleep(Duration::from_millis(120)).await;
            }
            self.in_flight.fetch_sub(1, Ordering::SeqCst);

            Ok(ProjectOrganizerOutput {
                summary: format!("Processed {} on {}", req.title, req.project_id),
                mutated_stack: true,
                tool_calls_executed: 1,
                model: Some("stub-pm".into()),
                input_tokens: 150,
                output_tokens: 40,
                cached_input_tokens: 90,
                uncached_input_tokens: 60,
                context_report_json: None,
                published_to_outbound: false,
                accepted_receipt_hint: None,
            })
        }
    }

    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(NoopGitLogReader),
    );
    for (id, name) in [
        ("forgeplan", "Forgeplan"),
        ("stockroom", "Stockroom"),
        ("minutejar", "Minutejar"),
    ] {
        registry
            .register_project(Project::new(id, name).with_summary("Benchmark app"))
            .await
            .unwrap();
    }

    let stored = history
        .append(anvil_messages::InboundMessage::user(
            "Build forgeplan, stockroom phase 1, stockroom phase 2, and minutejar.",
        ))
        .await
        .unwrap();
    let burst = anvil_messages::MessageBurst {
        id: anvil_messages::BurstId::generate(),
        messages: vec![stored.clone()],
        flush_reason: anvil_messages::FlushReason::QuietWindow,
        started_at: chrono::Utc::now(),
        flushed_at: chrono::Utc::now(),
    };
    let cut = serde_json::json!({
        "clauses": [
            {
                "subject_kind": "project",
                "project_ref": "forgeplan",
                "intent": "new_work",
                "confidence": "clear",
                "title": "Build Forgeplan CLI",
                "directive": "Implement Forgeplan offline Rust CLI.",
                "priority": 10,
                "source_message_ids": [stored.id.to_string()],
                "reasoning": "Forgeplan work"
            },
            {
                "subject_kind": "project",
                "project_ref": "stockroom",
                "intent": "new_work",
                "confidence": "clear",
                "title": "Stockroom Phase 1",
                "directive": "Implement SQLite WAL reservations.",
                "priority": 10,
                "source_message_ids": [stored.id.to_string()],
                "reasoning": "Stockroom phase 1"
            },
            {
                "subject_kind": "project",
                "project_ref": "stockroom",
                "intent": "new_work",
                "confidence": "clear",
                "title": "Stockroom Phase 2",
                "directive": "Add 64-request concurrency verification.",
                "priority": 5,
                "source_message_ids": [stored.id.to_string()],
                "reasoning": "Stockroom phase 2"
            },
            {
                "subject_kind": "project",
                "project_ref": "minutejar",
                "intent": "new_work",
                "confidence": "clear",
                "title": "Build Minutejar",
                "directive": "Implement interval library and 78 tests.",
                "priority": 10,
                "source_message_ids": [stored.id.to_string()],
                "reasoning": "Minutejar work"
            }
        ]
    });

    let max_concurrent = Arc::new(AtomicUsize::new(0));
    let same_project_order = Arc::new(Mutex::new(Vec::new()));
    let stockroom_overlap = Arc::new(AtomicUsize::new(0));
    let pipe = BurstPipeline::new(
        Arc::new(HarnessCategorizer::new(MockModel::new().with_text(cut.to_string()))),
        Arc::clone(&history),
        registry,
    )
    .with_project_organizer(Arc::new(TimedParallelOrganizer {
        in_flight: Arc::new(AtomicUsize::new(0)),
        max_concurrent: Arc::clone(&max_concurrent),
        same_project_order: Arc::clone(&same_project_order),
        stockroom_active: Arc::new(AtomicUsize::new(0)),
        stockroom_overlap_detected: Arc::clone(&stockroom_overlap),
    }));

    let started = Instant::now();
    let _out = pipe.process_burst(&burst).await.unwrap();
    let elapsed = started.elapsed();

    assert!(
        max_concurrent.load(Ordering::SeqCst) >= 3,
        "AA-013: 3 distinct projects must delegate in parallel, observed max_concurrent={}",
        max_concurrent.load(Ordering::SeqCst)
    );
    assert_eq!(
        stockroom_overlap.load(Ordering::SeqCst),
        0,
        "AA-013: same-project directives MUST remain strictly serialized"
    );
    assert_eq!(
        *same_project_order.lock().await,
        vec![
            "start:Stockroom Phase 1",
            "end:Stockroom Phase 1",
            "start:Stockroom Phase 2",
            "end:Stockroom Phase 2",
        ],
        "AA-013: same-project FIFO ordering must be strictly preserved"
    );
    assert!(
        elapsed < Duration::from_millis(340),
        "AA-013: parallel 3-project dispatch took {elapsed:?}, expected <340ms (vs 400ms sequential)"
    );
}

#[tokio::test]
async fn aa015_completion_receipt_reports_node_cluster_scope_untruncated_caveats_and_evidence() {
    use anvil_categorizer::{
        OutboundBatchConfig, OutboundChatBus, OutboundItem, ReceiptActionKind, StackReceiptHint,
    };
    use anvil_projects::{
        NewWorkItem, ProjectId, WorkItemStatus, WorkVerificationEvidence, WorkerId,
        WorkspaceBinding,
    };

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(NoopGitLogReader),
    );
    let pid_stockroom = ProjectId::new("stockroom");
    let pid_forgeplan = ProjectId::new("forgeplan");
    registry
        .register_project(Project::new(pid_stockroom.clone(), "Stockroom"))
        .await
        .unwrap();
    registry
        .register_project(Project::new(pid_forgeplan.clone(), "Forgeplan"))
        .await
        .unwrap();
    registry
        .bind_workspace(
            &pid_stockroom,
            WorkspaceBinding::on_worker(WorkerId::new("archlinux"), "/srv/work/stockroom"),
        )
        .await
        .unwrap();
    registry
        .bind_workspace(
            &pid_forgeplan,
            WorkspaceBinding::on_worker(WorkerId::new("archlinux"), "/srv/work/forgeplan"),
        )
        .await
        .unwrap();

    // Sibling project `forgeplan` still has 1 active + 1 queued work item!
    let fp1 = registry
        .enqueue(&pid_forgeplan, NewWorkItem::new("Build Forgeplan core", "Compile CLI"))
        .await
        .unwrap();
    registry
        .sync_work_status(&pid_forgeplan, &fp1.id, WorkItemStatus::Active, None)
        .await
        .unwrap();
    let _fp2 = registry
        .enqueue(&pid_forgeplan, NewWorkItem::new("Run Forgeplan tests", "Offline verify"))
        .await
        .unwrap();

    // Target project `stockroom` completes its item with files, evidence, and an untruncated caveat!
    let sr1 = registry
        .enqueue(
            &pid_stockroom,
            NewWorkItem::new("SQLite WAL reservation engine", "Add WAL + retries"),
        )
        .await
        .unwrap();
    registry
        .update_work_assignment(
            &pid_stockroom,
            &sr1.id,
            Some("archlinux".into()),
            Some("thr-arch-1".into()),
            Some("codex".into()),
            vec!["src/db.rs".into(), "tests/reservations.rs".into()],
        )
        .await
        .unwrap();
    registry
        .record_verification_evidence(
            &pid_stockroom,
            &sr1.id,
            WorkVerificationEvidence {
                id: "ev-1".into(),
                kind: "test_output".into(),
                title: "64-request concurrent reservation test".into(),
                summary: "12 succeeded, 52 expected conflicts across 64 concurrent requests".into(),
                status: "passed".into(),
                before_artifact: None,
                after_artifact: Some("/srv/work/stockroom/target/reservation-report.json".into()),
                running_version: Some("abc1234".into()),
                observed_behavior: Some("Zero SQLITE_BUSY errors under WAL".into()),
                command: Some("cargo test --offline".into()),
                exit_code: Some(0),
                recorded_by: Some("codex".into()),
                recorded_at: chrono::Utc::now(),
            },
        )
        .await
        .unwrap();
    registry
        .sync_work_status(
            &pid_stockroom,
            &sr1.id,
            WorkItemStatus::Completed,
            Some("Completed SQLite WAL reservation engine with 12/52 concurrency pass.".into()),
        )
        .await
        .unwrap();

    let long_caveat = "Caveat: SQLite WAL mode uses synchronous=NORMAL for low-latency concurrent reservations; abrupt host power loss before a WAL checkpoint can roll back the most recent committed transactions unless synchronous=FULL is explicitly enabled for crash-strict deployments.";
    let item = OutboundItem::result(
        "project:stockroom",
        format!(
            "Completed Stockroom on archlinux.\n\nWarning: Ubuntu sibling disk headroom is low.\n{long_caveat}"
        ),
    )
    .with_project("stockroom")
    .with_receipt_hint(StackReceiptHint {
        project_id: "stockroom".into(),
        work_ids: vec![sr1.id.to_string()],
        action: ReceiptActionKind::Completed,
    });

    let bus = OutboundChatBus::spawn_with_verifier(
        Arc::new(InMemoryHistoryStore::new()),
        None,
        Some(Arc::new(registry)),
        OutboundBatchConfig {
            quiet_window_ms: 20,
            max_window_ms: 60,
            max_items: 4,
            compose_timeout_ms: 500,
        },
    )
    .expect("spawn outbound bus");
    let mut rx = bus.subscribe();
    bus.publish(item).await.expect("publish item");
    bus.flush_now().await;

    let mut delivery = None;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline && delivery.is_none() {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        if let Ok(Ok(anvil_categorizer::OutboundBusEvent::BatchDelivered(d))) =
            tokio::time::timeout(rem, rx.recv()).await
        {
            delivery = Some(d);
        }
    }
    let delivery = delivery.expect("timed out waiting for outbound delivery");

    let receipt = delivery
        .widgets
        .iter()
        .find_map(|w| match w {
            anvil_categorizer::ChatWidget::ProjectQueueReceipt(r) => Some(r),
            _ => None,
        })
        .expect("AA-015: expected ProjectQueueReceipt widget on delivery");

    assert_eq!(receipt.executing_node.as_deref(), Some("archlinux"));
    assert_eq!(receipt.project_remaining_active, 0);
    assert_eq!(receipt.project_remaining_queued, 0);
    assert_eq!(
        receipt.cluster_remaining_active, 1,
        "AA-015: must report sibling project active work"
    );
    assert_eq!(
        receipt.cluster_remaining_queued, 1,
        "AA-015: must report sibling project queued work"
    );
    assert!(
        receipt.cluster_active_projects.iter().any(|p| p.contains("Forgeplan")),
        "AA-015: must name active sibling projects: {:?}",
        receipt.cluster_active_projects
    );
    assert!(
        !receipt.next_step.to_ascii_lowercase().contains("all caught up"),
        "AA-015: must NOT claim cluster is all caught up while Forgeplan is still active: {}",
        receipt.next_step
    );
    assert!(
        receipt.technical_caveats.iter().any(|c| c.contains(long_caveat)),
        "AA-015: technical caveat must be preserved verbatim without truncation: {:?}",
        receipt.technical_caveats
    );
    assert!(
        receipt.warnings.iter().any(|w| w.contains("Ubuntu sibling disk headroom")),
        "AA-015: warnings must be surfaced: {:?}",
        receipt.warnings
    );
    assert_eq!(receipt.files_modified, vec!["src/db.rs", "tests/reservations.rs"]);
    assert!(
        receipt
            .verification_evidence
            .iter()
            .any(|e| e.contains("12 succeeded, 52 expected conflicts")),
        "AA-015: verification evidence must be surfaced: {:?}",
        receipt.verification_evidence
    );
    assert!(
        receipt
            .artifact_paths
            .iter()
            .any(|p| p == "/srv/work/stockroom/target/reservation-report.json"),
        "AA-015: direct artifact paths must be exposed: {:?}",
        receipt.artifact_paths
    );
}

#[tokio::test]
async fn cancel_clause_leaves_fenced_claim_untouched() {
    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let (ingress, mut burst_rx) = MessageIngress::spawn(
        Arc::clone(&history),
        BurstConfig {
            quiet_window: Duration::from_millis(20),
            max_window: Duration::from_millis(100),
            max_messages: 10,
        },
    )
    .unwrap();

    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(NoopGitLogReader),
    );
    registry
        .register_project(
            Project::new("hazy-trade", "Hazy Trade")
                .with_aliases(["hazy trade"])
                .with_summary("Rust trading engine"),
        )
        .await
        .unwrap();
    registry
        .register_project(Project::new("hazy-chat", "Hazy Chat").with_summary("Encrypted chat app"))
        .await
        .unwrap();

    // Scripted structured JSON response matching StrictCutBurst schema.
    let mock_json = json!({
        "clauses": [
            {
                "subject_kind": "project",
                "project_ref": "hazy-trade",
                "new_project_summary": null,
                "intent": "cancel",
                "confidence": "clear",
                "title": "Design hazy-trade icon in hazy-chat style",
                "directive": "Create a hazy-trade icon matching the visual style of hazy-chat.",
                "priority": 10,
                "target_work_id": "wi-1",
                "source_message_ids": ["msg-1"],
                "reasoning": "hazy-chat is only a visual style reference; deliverable belongs to hazy-trade.",
                "clarification_question": null
            }
        ]
    });
    let pid = ProjectId::new("hazy-trade");
    let wi = registry
        .enqueue(&pid, anvil_projects::NewWorkItem::new("item", "test"))
        .await
        .unwrap();
    let mut lease = anvil_projects::StackLease::new(
        "lease",
        pid.clone(),
        "thr",
        anvil_projects::WorkerId::local(),
        anvil_projects::HarnessKind::Codex,
        1,
        vec![wi.id.clone()],
    );
    lease.state = anvil_projects::LeaseState::Fenced;
    registry.upsert_lease(lease).await.unwrap();
    let mock_model = MockModel::new().with_text(mock_json.to_string());
    let categorizer = Arc::new(HarnessCategorizer::new(mock_model));
    let pipeline = BurstPipeline::new(categorizer, Arc::clone(&history), registry.clone());
    ingress
        .ingest_user("Cancel wi-1 on hazy-trade")
        .await
        .unwrap();
    let burst = ingress.flush_now().await.unwrap();
    let _ = burst_rx.try_recv();
    pipeline.process_burst(&burst).await.unwrap();
    assert_eq!(registry.project_stack(&pid).await.unwrap().queued.len(), 1);
    assert!(
        registry
            .get_active_lease(&pid)
            .await
            .unwrap()
            .unwrap()
            .state
            .is_fenced()
    );
}

#[tokio::test]
async fn parallel_bursts_answer_project_question_while_other_project_pm_is_blocked() {
    use anvil_categorizer::{
        BurstCategorizer, ClauseConfidence, ClauseIntent, ClauseSubject, CutBurst, CutClause,
        OutboundBatchConfig, OutboundBusEvent, OutboundChatBus, ProjectOrganizeRequest,
        ProjectOrganizerOutput, ProjectStackOrganizer, ResponseSpeaker, SpeakerOutput,
    };
    use anvil_messages::{MessageBurst, StoredMessage};
    use anvil_projects::GlobalProjectContext;
    use tokio::sync::{Notify, broadcast};

    struct RoutingCategorizer;

    #[async_trait::async_trait]
    impl BurstCategorizer for RoutingCategorizer {
        fn model_name(&self) -> Option<&str> {
            Some("stub-categorizer")
        }

        async fn categorize(
            &self,
            burst: &MessageBurst,
            _history_tail: &[StoredMessage],
            _global_context: &GlobalProjectContext,
        ) -> anvil_categorizer::Result<CutBurst> {
            let text = burst.coalesced_text();
            let msg_ids: Vec<String> = burst.messages.iter().map(|m| m.id.to_string()).collect();
            let clause = if text.to_ascii_lowercase().contains("client dashboard") {
                CutClause {
                    index: 0,
                    subject: ClauseSubject::Project {
                        label: "client-dashboard".into(),
                    },
                    intent: ClauseIntent::Question,
                    confidence: ClauseConfidence::Clear,
                    title: "Check client-dashboard iOS app".into(),
                    directive: text.clone(),
                    priority: 0,
                    target_work_id: None,
                    source_message_ids: msg_ids,
                    reasoning: "Direct question about client-dashboard".into(),
                    clarification_question: None,
                }
            } else {
                CutClause {
                    index: 0,
                    subject: ClauseSubject::Project {
                        label: "hazy-trade".into(),
                    },
                    intent: ClauseIntent::NewWork,
                    confidence: ClauseConfidence::Clear,
                    title: "Retry Docker test".into(),
                    directive: text.clone(),
                    priority: 5,
                    target_work_id: None,
                    source_message_ids: msg_ids,
                    reasoning: "Docker retry routes to hazy-trade".into(),
                    clarification_question: None,
                }
            };
            Ok(CutBurst {
                burst_id: burst.id.clone(),
                clauses: vec![clause],
                model: "stub-categorizer".into(),
                input_tokens: 10,
                output_tokens: 5,
                cached_input_tokens: 0,
            })
        }
    }

    struct BlockingHazyTradePm {
        entered: Arc<Notify>,
        release: Arc<Notify>,
    }

    #[async_trait::async_trait]
    impl ProjectStackOrganizer for BlockingHazyTradePm {
        fn model_name(&self) -> Option<&str> {
            Some("stub-pm")
        }

        async fn organize(
            &self,
            req: ProjectOrganizeRequest,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<ProjectOrganizerOutput> {
            self.entered.notify_waiters();
            self.release.notified().await;
            Ok(ProjectOrganizerOutput {
                summary: format!("Completed {} on {}", req.title, req.project_id),
                mutated_stack: false,
                tool_calls_executed: 1,
                model: Some("stub-pm".into()),
                input_tokens: 20,
                output_tokens: 10,
                cached_input_tokens: 0,
                uncached_input_tokens: 20,
                context_report_json: None,
                published_to_outbound: false,
                accepted_receipt_hint: None,
            })
        }
    }

    struct InstantQuestionSpeaker;

    #[async_trait::async_trait]
    impl ResponseSpeaker for InstantQuestionSpeaker {
        fn model_name(&self) -> Option<&str> {
            Some("stub-qa")
        }

        async fn answer_general(
            &self,
            q: &str,
            _ctx: &GlobalProjectContext,
            _hist: &[StoredMessage],
        ) -> anvil_categorizer::Result<SpeakerOutput> {
            Ok(SpeakerOutput {
                content: format!("General answer: {q}"),
                model: Some("stub-qa".into()),
                input_tokens: 10,
                output_tokens: 5,
                cached_input_tokens: 0,
            })
        }

        async fn answer_project_question(
            &self,
            project_id: &str,
            _project_context: &str,
            _question: &str,
            _hist: &[StoredMessage],
        ) -> anvil_categorizer::Result<SpeakerOutput> {
            Ok(SpeakerOutput {
                content: format!("Yes — {project_id} has a native SwiftUI iOS app in apps/ios."),
                model: Some("stub-qa".into()),
                input_tokens: 10,
                output_tokens: 12,
                cached_input_tokens: 0,
            })
        }

        async fn draft_clarification(
            &self,
            reason: &str,
            _directive: &str,
            _ctx: &GlobalProjectContext,
            _hist: &[StoredMessage],
        ) -> anvil_categorizer::Result<SpeakerOutput> {
            Ok(SpeakerOutput {
                content: format!("Clarify: {reason}"),
                model: Some("stub-qa".into()),
                input_tokens: 10,
                output_tokens: 5,
                cached_input_tokens: 0,
            })
        }
    }

    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let (ingress, burst_rx) = MessageIngress::spawn(
        Arc::clone(&history),
        BurstConfig {
            quiet_window: Duration::from_millis(20),
            max_window: Duration::from_millis(50),
            max_messages: 10,
        },
    )
    .unwrap();
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(NoopGitLogReader),
    );
    registry
        .register_project(Project::new("hazy-trade", "Hazy Trade").with_summary("Trading engine"))
        .await
        .unwrap();
    registry
        .register_project(
            Project::new("client-dashboard", "Client Dashboard").with_summary("Portal + iOS app"),
        )
        .await
        .unwrap();

    let outbound_bus = OutboundChatBus::spawn(
        Arc::clone(&history),
        None,
        OutboundBatchConfig {
            quiet_window_ms: 20,
            max_window_ms: 40,
            max_items: 8,
            compose_timeout_ms: 5_000,
        },
    )
    .unwrap();
    let mut out_rx = outbound_bus.subscribe();

    let pm_entered = Arc::new(Notify::new());
    let pm_release = Arc::new(Notify::new());
    let pipe = BurstPipeline::new(
        Arc::new(RoutingCategorizer),
        Arc::clone(&history),
        registry,
    )
    .with_outbound_bus(outbound_bus.clone())
    .with_project_organizer(Arc::new(BlockingHazyTradePm {
        entered: Arc::clone(&pm_entered),
        release: Arc::clone(&pm_release),
    }))
    .with_responder(Arc::new(InstantQuestionSpeaker));

    let consumer = pipe.spawn_consumer(burst_rx);

    // 1. Send Burst 1 (slow hazy-trade PM) and wait until hazy-trade PM is actively blocked.
    let pm_wait = pm_entered.notified();
    ingress
        .ingest_user("Docker is ready — retry the test")
        .await
        .unwrap();
    ingress.flush_now().await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), pm_wait)
        .await
        .expect("hazy-trade PM must enter organize()");

    // 2. While hazy-trade PM is STILL BLOCKED, ask a client-dashboard question in Burst 2.
    ingress
        .ingest_user("Did client dashboard get an ios app ?")
        .await
        .unwrap();
    ingress.flush_now().await.unwrap();

    // 3. Assert client-dashboard's answer delivers BEFORE hazy-trade PM is ever released!
    let qa_delivery = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Ok(OutboundBusEvent::BatchDelivered(delivery)) = out_rx.recv().await {
                if delivery.content.contains("apps/ios") {
                    return delivery;
                }
            }
        }
    })
    .await
    .expect("client-dashboard question MUST answer in parallel while hazy-trade PM is blocked");
    assert_eq!(qa_delivery.project_id.as_deref(), Some("client-dashboard"));

    // 4. Now release hazy-trade PM and verify its reply delivers cleanly too.
    pm_release.notify_waiters();
    let pm_delivery = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Ok(OutboundBusEvent::BatchDelivered(delivery)) = out_rx.recv().await {
                if delivery.project_id.as_deref() == Some("hazy-trade") {
                    return delivery;
                }
            }
        }
    })
    .await
    .expect("hazy-trade PM reply must deliver after release");
    assert!(pm_delivery.content.contains("Retry Docker test"));

    consumer.abort();
    let _ = ingress.shutdown().await;
    let _ = outbound_bus.shutdown().await;
}

#[tokio::test]
async fn parallel_bursts_preserve_same_project_fifo_order_and_abort_safety() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use anvil_categorizer::{
        BurstCategorizer, ClauseConfidence, ClauseIntent, ClauseSubject, CutBurst, CutClause,
        ProjectOrganizeRequest, ProjectOrganizerOutput, ProjectStackOrganizer,
    };
    use anvil_messages::{MessageBurst, StoredMessage};
    use anvil_projects::GlobalProjectContext;
    use tokio::sync::{Mutex, Notify, broadcast};

    struct SameProjectCategorizer;

    #[async_trait::async_trait]
    impl BurstCategorizer for SameProjectCategorizer {
        async fn categorize(
            &self,
            burst: &MessageBurst,
            _history_tail: &[StoredMessage],
            _global_context: &GlobalProjectContext,
        ) -> anvil_categorizer::Result<CutBurst> {
            let title = burst.coalesced_text();
            Ok(CutBurst {
                burst_id: burst.id.clone(),
                clauses: vec![CutClause {
                    index: 0,
                    subject: ClauseSubject::Project {
                        label: "hazy-trade".into(),
                    },
                    intent: ClauseIntent::NewWork,
                    confidence: ClauseConfidence::Clear,
                    title: title.clone(),
                    directive: title,
                    priority: 5,
                    target_work_id: None,
                    source_message_ids: burst.messages.iter().map(|m| m.id.to_string()).collect(),
                    reasoning: "Same project".into(),
                    clarification_question: None,
                }],
                model: "stub-cat".into(),
                input_tokens: 1,
                output_tokens: 1,
                cached_input_tokens: 0,
            })
        }
    }

    struct GatedOrderPm {
        gate_title: String,
        entered_gate: Arc<Notify>,
        release_gate: Arc<Notify>,
        active: Arc<AtomicUsize>,
        overlaps: Arc<AtomicUsize>,
        log: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait::async_trait]
    impl ProjectStackOrganizer for GatedOrderPm {
        async fn organize(
            &self,
            req: ProjectOrganizeRequest,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<ProjectOrganizerOutput> {
            if self.active.fetch_add(1, Ordering::SeqCst) > 0 {
                self.overlaps.fetch_add(1, Ordering::SeqCst);
            }
            self.log.lock().await.push(format!("start:{}", req.title));
            if req.title == self.gate_title {
                self.entered_gate.notify_waiters();
                self.release_gate.notified().await;
            } else {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            self.log.lock().await.push(format!("end:{}", req.title));
            self.active.fetch_sub(1, Ordering::SeqCst);
            Ok(ProjectOrganizerOutput {
                summary: format!("done {}", req.title),
                mutated_stack: false,
                tool_calls_executed: 1,
                model: Some("stub-pm".into()),
                input_tokens: 1,
                output_tokens: 1,
                cached_input_tokens: 0,
                uncached_input_tokens: 1,
                context_report_json: None,
                published_to_outbound: false,
                accepted_receipt_hint: None,
            })
        }
    }

    async fn make_burst(text: &str, history: Arc<dyn HistoryStore>) -> MessageBurst {
        let stored = history
            .append(anvil_messages::InboundMessage::user(text))
            .await
            .unwrap();
        MessageBurst {
            id: anvil_messages::BurstId::generate(),
            messages: vec![stored],
            flush_reason: anvil_messages::FlushReason::QuietWindow,
            started_at: chrono::Utc::now(),
            flushed_at: chrono::Utc::now(),
        }
    }

    // --- Part A: 3 concurrent bursts targeting the same project execute strictly in FIFO order ---
    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(NoopGitLogReader),
    );
    registry
        .register_project(Project::new("hazy-trade", "Hazy Trade"))
        .await
        .unwrap();

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let overlaps = Arc::new(AtomicUsize::new(0));
    let log = Arc::new(Mutex::new(Vec::new()));
    let pipe = BurstPipeline::new(
        Arc::new(SameProjectCategorizer),
        Arc::clone(&history),
        registry.clone(),
    )
    .with_project_organizer(Arc::new(GatedOrderPm {
        gate_title: "B1".into(),
        entered_gate: Arc::clone(&entered),
        release_gate: Arc::clone(&release),
        active: Arc::new(AtomicUsize::new(0)),
        overlaps: Arc::clone(&overlaps),
        log: Arc::clone(&log),
    }));

    let r1 = pipe
        .categorize_and_route(&make_burst("B1", Arc::clone(&history)).await)
        .await
        .unwrap();
    let r2 = pipe
        .categorize_and_route(&make_burst("B2", Arc::clone(&history)).await)
        .await
        .unwrap();
    let r3 = pipe
        .categorize_and_route(&make_burst("B3", Arc::clone(&history)).await)
        .await
        .unwrap();

    // Spawn in REVERSE order (B3, B2, B1) to prove FIFO arrival tickets prevent overtaking!
    let wait_b1 = entered.notified();
    let t3 = tokio::spawn({
        let p = pipe.clone();
        async move { p.execute_routed_burst(r3).await.unwrap() }
    });
    let t2 = tokio::spawn({
        let p = pipe.clone();
        async move { p.execute_routed_burst(r2).await.unwrap() }
    });
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert!(
        log.lock().await.is_empty(),
        "B2 and B3 must wait for B1 even if spawned first"
    );
    let t1 = tokio::spawn({
        let p = pipe.clone();
        async move { p.execute_routed_burst(r1).await.unwrap() }
    });
    tokio::time::timeout(Duration::from_secs(2), wait_b1)
        .await
        .expect("B1 must start first");
    release.notify_waiters();
    let _ = tokio::join!(t1, t2, t3);

    assert_eq!(overlaps.load(Ordering::SeqCst), 0);
    assert_eq!(
        *log.lock().await,
        vec![
            "start:B1", "end:B1", "start:B2", "end:B2", "start:B3", "end:B3"
        ]
    );

    // --- Part B: Dropping an intermediate queued burst while B1 is active preserves mutual
    //             exclusion between B1 and B3 and never deadlocks ---
    log.lock().await.clear();
    let r_a = pipe
        .categorize_and_route(&make_burst("B1", Arc::clone(&history)).await)
        .await
        .unwrap();
    let r_dropped = pipe
        .categorize_and_route(&make_burst("B_DROPPED", Arc::clone(&history)).await)
        .await
        .unwrap();
    let r_c = pipe
        .categorize_and_route(&make_burst("B_AFTER_DROP", Arc::clone(&history)).await)
        .await
        .unwrap();

    let wait_a = entered.notified();
    let ta = tokio::spawn({
        let p = pipe.clone();
        async move { p.execute_routed_burst(r_a).await.unwrap() }
    });
    tokio::time::timeout(Duration::from_secs(2), wait_a)
        .await
        .expect("B1 must enter gate");

    // Drop the middle burst while B1 is actively holding the project's mutex, then spawn B_AFTER_DROP.
    drop(r_dropped);
    let tc = tokio::spawn({
        let p = pipe.clone();
        async move { p.execute_routed_burst(r_c).await.unwrap() }
    });
    tokio::time::sleep(Duration::from_millis(35)).await;
    assert_eq!(
        *log.lock().await,
        vec!["start:B1"],
        "B_AFTER_DROP must still wait for active B1 even after intermediate burst dropped"
    );

    release.notify_waiters();
    tokio::time::timeout(Duration::from_secs(2), async {
        let _ = tokio::join!(ta, tc);
    })
    .await
    .expect("B_AFTER_DROP must complete without deadlocking after B1 finishes");
    assert_eq!(overlaps.load(Ordering::SeqCst), 0);
    assert_eq!(
        *log.lock().await,
        vec![
            "start:B1",
            "end:B1",
            "start:B_AFTER_DROP",
            "end:B_AFTER_DROP"
        ]
    );
}

#[tokio::test]
async fn mixed_single_burst_runs_project_question_in_parallel_with_blocked_pm_and_publishes_early() {
    use anvil_categorizer::{
        OutboundBatchConfig, OutboundBusEvent, OutboundChatBus, ProjectOrganizeRequest,
        ProjectOrganizerOutput, ProjectStackOrganizer, ResponseSpeaker, SpeakerOutput,
    };
    use anvil_messages::StoredMessage;
    use anvil_projects::GlobalProjectContext;
    use tokio::sync::{Notify, broadcast};

    struct BlockingPm {
        entered: Arc<Notify>,
        release: Arc<Notify>,
    }

    #[async_trait::async_trait]
    impl ProjectStackOrganizer for BlockingPm {
        async fn organize(
            &self,
            req: ProjectOrganizeRequest,
            _registry: &ProjectRegistry,
            _events: &broadcast::Sender<CategorizerEvent>,
        ) -> anvil_categorizer::Result<ProjectOrganizerOutput> {
            self.entered.notify_waiters();
            self.release.notified().await;
            Ok(ProjectOrganizerOutput {
                summary: format!("PM finished {}", req.project_id),
                mutated_stack: false,
                tool_calls_executed: 1,
                model: Some("stub-pm".into()),
                input_tokens: 10,
                output_tokens: 5,
                cached_input_tokens: 0,
                uncached_input_tokens: 10,
                context_report_json: None,
                published_to_outbound: false,
                accepted_receipt_hint: None,
            })
        }
    }

    struct FastQaSpeaker;

    #[async_trait::async_trait]
    impl ResponseSpeaker for FastQaSpeaker {
        async fn answer_general(
            &self,
            q: &str,
            _ctx: &GlobalProjectContext,
            _hist: &[StoredMessage],
        ) -> anvil_categorizer::Result<SpeakerOutput> {
            Ok(SpeakerOutput {
                content: q.to_string(),
                model: Some("stub-qa".into()),
                input_tokens: 5,
                output_tokens: 5,
                cached_input_tokens: 0,
            })
        }

        async fn answer_project_question(
            &self,
            project_id: &str,
            _ctx: &str,
            _question: &str,
            _hist: &[StoredMessage],
        ) -> anvil_categorizer::Result<SpeakerOutput> {
            Ok(SpeakerOutput {
                content: format!("Early answer for {project_id}: apps/ios exists"),
                model: Some("stub-qa".into()),
                input_tokens: 5,
                output_tokens: 5,
                cached_input_tokens: 0,
            })
        }

        async fn draft_clarification(
            &self,
            reason: &str,
            _directive: &str,
            _ctx: &GlobalProjectContext,
            _hist: &[StoredMessage],
        ) -> anvil_categorizer::Result<SpeakerOutput> {
            Ok(SpeakerOutput {
                content: reason.to_string(),
                model: Some("stub-qa".into()),
                input_tokens: 5,
                output_tokens: 5,
                cached_input_tokens: 0,
            })
        }
    }

    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let registry = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(NoopGitLogReader),
    );
    registry
        .register_project(Project::new("hazy-trade", "Hazy Trade"))
        .await
        .unwrap();
    registry
        .register_project(Project::new("client-dashboard", "Client Dashboard"))
        .await
        .unwrap();

    let stored = history
        .append(anvil_messages::InboundMessage::user(
            "Retry Docker test on hazy-trade, and did client dashboard get an ios app?",
        ))
        .await
        .unwrap();
    let burst = anvil_messages::MessageBurst {
        id: anvil_messages::BurstId::generate(),
        messages: vec![stored.clone()],
        flush_reason: anvil_messages::FlushReason::QuietWindow,
        started_at: chrono::Utc::now(),
        flushed_at: chrono::Utc::now(),
    };

    let cut = json!({
        "clauses": [
            {
                "subject_kind": "project",
                "project_ref": "hazy-trade",
                "intent": "new_work",
                "confidence": "clear",
                "title": "Retry Docker test",
                "directive": "Retry Docker test on hazy-trade",
                "priority": 5,
                "source_message_ids": [stored.id.to_string()],
                "reasoning": "Docker retry"
            },
            {
                "subject_kind": "project",
                "project_ref": "client-dashboard",
                "intent": "question",
                "confidence": "clear",
                "title": "Check iOS app",
                "directive": "Did client dashboard get an ios app?",
                "priority": 0,
                "source_message_ids": [stored.id.to_string()],
                "reasoning": "iOS question"
            }
        ]
    });

    let outbound_bus = OutboundChatBus::spawn(
        Arc::clone(&history),
        None,
        OutboundBatchConfig {
            quiet_window_ms: 20,
            max_window_ms: 40,
            max_items: 8,
            compose_timeout_ms: 5_000,
        },
    )
    .unwrap();
    let mut out_rx = outbound_bus.subscribe();

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let pipe = BurstPipeline::new(
        Arc::new(HarnessCategorizer::new(
            MockModel::new().with_text(cut.to_string()),
        )),
        Arc::clone(&history),
        registry,
    )
    .with_outbound_bus(outbound_bus.clone())
    .with_project_organizer(Arc::new(BlockingPm {
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
    }))
    .with_responder(Arc::new(FastQaSpeaker));

    let pm_wait = entered.notified();
    let task = tokio::spawn({
        let p = pipe.clone();
        async move { p.process_burst(&burst).await.unwrap() }
    });
    tokio::time::timeout(Duration::from_secs(2), pm_wait)
        .await
        .expect("hazy-trade PM must start");

    // Even inside the SAME burst, client-dashboard's question must publish & deliver while
    // hazy-trade PM is still blocked!
    let early = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Ok(OutboundBusEvent::BatchDelivered(d)) = out_rx.recv().await {
                if d.content.contains("apps/ios exists") {
                    return d;
                }
            }
        }
    })
    .await
    .expect("client-dashboard question in mixed burst must deliver before hazy-trade PM finishes");
    assert_eq!(early.project_id.as_deref(), Some("client-dashboard"));

    release.notify_waiters();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("mixed burst must complete after PM release")
        .unwrap();
    let _ = outbound_bus.shutdown().await;
}
