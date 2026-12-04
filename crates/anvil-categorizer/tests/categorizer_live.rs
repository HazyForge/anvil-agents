//! REAL LIVE LLM integration tests backed by `harness` + `OpenAiResponsesModel` + `schemars` strict JSON Schema.
//!
//! Zero mocks, zero heuristics — every test executes real API calls using `OPENAI_API_KEY` or `~/.codex/auth.json`.
//! Run with:
//!   cargo test -p anvil-categorizer --test categorizer_live -- --ignored --nocapture

use std::sync::Arc;
use std::time::Duration;

use anvil_categorizer::{
    BurstPipeline, ClauseIntent, ClauseSubject, HarnessCategorizer, HarnessResponder, RouteAction,
    build_live_openai_model,
};
use anvil_messages::{BurstConfig, HistoryStore, InMemoryHistoryStore, MessageIngress};
use anvil_projects::{
    InMemoryKnowledgeBase, InMemoryProjectStore, NoopGitLogReader, Project, ProjectId,
    ProjectRegistry,
};

async fn setup_live_pipeline() -> (MessageIngress, ProjectRegistry, BurstPipeline) {
    let (model, status) = build_live_openai_model().expect(
        "live test requires OPENAI_API_KEY or ~/.codex/auth.json",
    );
    println!(
        "[live LLM] provider={} model={} auth={}",
        status.provider, status.model, status.auth_source
    );

    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let (ingress, _rx) = MessageIngress::spawn(
        Arc::clone(&history),
        BurstConfig {
            quiet_window: Duration::from_secs(30),
            max_window: Duration::from_secs(60),
            max_messages: 16,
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
                .with_aliases(["hazy trade", "hazy-trade-next"])
                .with_summary("Rust trading engine and charting UI"),
        )
        .await
        .unwrap();
    registry
        .register_project(
            Project::new("hazy-chat", "Hazy Chat")
                .with_aliases(["hazy chat"])
                .with_summary("Local-first encrypted chat app with distinctive icon & brand style"),
        )
        .await
        .unwrap();
    registry
        .register_project(
            Project::new("scout", "HazyForge Scout")
                .with_aliases(["hazyforge scout"])
                .with_summary("Lead discovery scraper, lead marking UI, and Facebook comment runner"),
        )
        .await
        .unwrap();

    let categorizer = Arc::new(HarnessCategorizer::new(model.clone()));
    let responder = Arc::new(HarnessResponder::new(model));
    let pipeline =
        BurstPipeline::new(categorizer, history, registry.clone()).with_responder(responder);
    (ingress, registry, pipeline)
}

/// Real live LLM test for Scenario S2.2: Style-Reference Trap!
#[tokio::test]
#[ignore = "real live LLM call (requires OPENAI_API_KEY or ~/.codex/auth.json)"]
async fn live_s2_2_style_reference_trap_routes_only_to_hazy_trade() {
    let (ingress, registry, pipeline) = setup_live_pipeline().await;

    ingress
        .ingest_user("in the same style of hazy chat I need a hazy trade icon")
        .await
        .unwrap();
    let burst = ingress.flush_now().await.unwrap();
    let processed = pipeline.process_burst(&burst).await.unwrap();

    println!(
        "[S2.2] model={} tokens={}in/{}out clauses={:#?}",
        processed.cut_burst.model,
        processed.cut_burst.input_tokens,
        processed.cut_burst.output_tokens,
        processed.cut_burst.clauses
    );

    let hazy_trade_stack = registry
        .project_stack(&ProjectId::new("hazy-trade"))
        .await
        .unwrap();
    let hazy_chat_stack = registry
        .project_stack(&ProjectId::new("hazy-chat"))
        .await
        .unwrap();

    assert_eq!(
        hazy_trade_stack.queued.len(),
        1,
        "expected hazy-trade to receive the icon work item"
    );
    assert!(
        hazy_chat_stack.is_idle(),
        "hazy-chat is ONLY a visual style reference and must NOT receive queued work!"
    );
}

/// Real live LLM test for Scenario S2.1: Multi-intent packed burst for `scout` (question + new work).
#[tokio::test]
#[ignore = "real live LLM call (requires OPENAI_API_KEY or ~/.codex/auth.json)"]
async fn live_s2_1_multi_intent_scout_split_and_stack_build() {
    let (ingress, registry, pipeline) = setup_live_pipeline().await;

    ingress
        .ingest_user(
            "How can I mark leadss ? I still dont see ? can you fix what's blocking the Facebook runner and trigger a run for the leads we marked? I want to see it actually follow through and comment.",
        )
        .await
        .unwrap();
    let burst = ingress.flush_now().await.unwrap();
    let processed = pipeline.process_burst(&burst).await.unwrap();

    println!(
        "[S2.1] clauses={:#?}\nactions={:#?}",
        processed.cut_burst.clauses, processed.actions
    );

    assert!(
        processed.cut_burst.clauses.len() >= 2,
        "expected burst to be cut into at least question + new_work clauses"
    );
    assert!(
        processed
            .cut_burst
            .clauses
            .iter()
            .any(|c| c.intent == ClauseIntent::Question),
        "expected a non-mutating Question clause for 'How can I mark leads?'"
    );

    let scout_stack = registry
        .project_stack(&ProjectId::new("scout"))
        .await
        .unwrap();
    assert!(
        !scout_stack.queued.is_empty(),
        "expected scout ProjectStack to queue the Facebook runner fix task"
    );
    let trade_stack = registry
        .project_stack(&ProjectId::new("hazy-trade"))
        .await
        .unwrap();
    assert!(trade_stack.is_idle());
}

/// Real live LLM test for Scenario S2.3 (decoupled Q lane) + Dynamic NewProject + Todo Stack build.
#[tokio::test]
#[ignore = "real live LLM call (requires OPENAI_API_KEY or ~/.codex/auth.json)"]
async fn live_s2_3_general_question_and_new_project_creation() {
    let (ingress, registry, pipeline) = setup_live_pipeline().await;

    // 1. General conceptual question -> Q lane, zero project stack mutations.
    ingress
        .ingest_user(
            "So to actually make sure that my code is verifiable, I need to port it to lean identically? Does Lean do concurrency and multithreading and stuff like that?",
        )
        .await
        .unwrap();
    let b1 = ingress.flush_now().await.unwrap();
    let p1 = pipeline.process_burst(&b1).await.unwrap();
    println!("[S2.3 General] clauses={:#?}", p1.cut_burst.clauses);
    assert!(
        p1.cut_burst
            .clauses
            .iter()
            .any(|c| matches!(c.subject, ClauseSubject::General)),
        "expected Lean concurrency question to route to General (Q) lane"
    );
    assert!(
        p1.actions
            .iter()
            .any(|a| matches!(a, RouteAction::RoutedGeneral { .. }))
    );

    // 2. Dynamic new project creation + initial queued todo task!
    ingress
        .ingest_user(
            "create a new project in HAZYFORGE call it hazy-harness and it will be a rust based harness, and queue a task to implement the core Model trait",
        )
        .await
        .unwrap();
    let b2 = ingress.flush_now().await.unwrap();
    let p2 = pipeline.process_burst(&b2).await.unwrap();
    println!("[NewProject] clauses={:#?}\nactions={:#?}", p2.cut_burst.clauses, p2.actions);

    let created = registry
        .get_project(&ProjectId::new("hazy-harness"))
        .await
        .unwrap()
        .expect("expected real LLM + Router to register hazy-harness project");
    assert_eq!(created.id.as_str(), "hazy-harness");
    let stack = registry
        .project_stack(&ProjectId::new("hazy-harness"))
        .await
        .unwrap();
    assert!(
        !stack.queued.is_empty(),
        "expected initial Model trait task to be queued onto hazy-harness ProjectStack"
    );
}

/// Real live multi-turn LLM test:
/// Turn 1: "we should create a new project" (no name!) -> asks clarifying question, registers ZERO projects.
/// Turn 2: "call it anvil-forge, it's a rust workflow runner" -> reads assistant question from HistoryStore and creates `anvil-forge`!
#[tokio::test]
#[ignore = "real live LLM call (requires OPENAI_API_KEY or ~/.codex/auth.json)"]
async fn live_s2_4_unnamed_new_project_clarifies_then_creates_on_followup() {
    let (ingress, registry, pipeline) = setup_live_pipeline().await;
    let initial_count = registry.list_projects().await.unwrap().len();

    // Turn 1: vague request with no project name
    ingress
        .ingest_user("we should create a new project")
        .await
        .unwrap();
    let b1 = ingress.flush_now().await.unwrap();
    let p1 = pipeline.process_burst(&b1).await.unwrap();
    println!(
        "[S2.4 Turn 1] clauses={:#?}\nactions={:#?}\nreplies={:#?}",
        p1.cut_burst.clauses, p1.actions, p1.replies
    );

    assert_eq!(
        registry.list_projects().await.unwrap().len(),
        initial_count,
        "must NOT create a placeholder project when user gave no name!"
    );
    assert!(
        p1.actions
            .iter()
            .any(|a| matches!(a, RouteAction::RoutedUnsure { .. })),
        "expected RoutedUnsure clarification action"
    );
    assert!(
        !p1.replies.is_empty(),
        "expected assistant clarifying question in chat"
    );

    // Turn 2: user follows up in chat answering the assistant's question!
    ingress
        .ingest_user("call it anvil-forge, it will be a local rust workflow runner")
        .await
        .unwrap();
    let b2 = ingress.flush_now().await.unwrap();
    let p2 = pipeline.process_burst(&b2).await.unwrap();
    println!(
        "[S2.4 Turn 2] clauses={:#?}\nactions={:#?}\nreplies={:#?}",
        p2.cut_burst.clauses, p2.actions, p2.replies
    );

    let created = registry
        .get_project(&ProjectId::new("anvil-forge"))
        .await
        .unwrap()
        .expect("expected Turn 2 follow-up to register `anvil-forge` using chat history");
    assert_eq!(created.id.as_str(), "anvil-forge");
}
