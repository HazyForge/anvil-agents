use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anvil_categorizer::{
    BurstCategorizer, BurstPipeline, CategorizerError, ChatWidget, ClauseConfidence, ClauseIntent,
    ClauseSubject, ComposedOutboundOutput, CutBurst, CutClause, OutboundBatchConfig,
    OutboundBusEvent, OutboundChatBus, OutboundComposeContext, OutboundComposer,
    OutboundDeliveryMode, OutboundDestination, OutboundFacts, OutboundItem, OutboundKind,
    OutboundPublisher, QueueReceiptStatus, ReceiptActionKind, Result, SpeakerOutput,
    StackReceiptHint, StackReceiptVerifier, StrictReceiptDraft,
};
use anvil_messages::{
    BurstConfig, FlushReason, HistoryStore, InMemoryHistoryStore, InboundMessage, MessageBurst,
    MessageIngress, Sender, StoredMessage,
};
use anvil_projects::{
    InMemoryKnowledgeBase, InMemoryProjectStore, LocalGitLogReader, NewWorkItem, Project,
    ProjectId, ProjectRegistry, WorkItemStatus, WorkspaceBinding,
};
use async_trait::async_trait;

#[derive(Clone)]
struct ObservedComposeCall {
    destination: OutboundDestination,
    sources: Vec<String>,
    source_message_ids: Vec<Vec<String>>,
    history_contents: Vec<String>,
    anchor_projects: Vec<String>,
    scope_completed_flags: Vec<bool>,
}

struct StubComposer {
    model: Option<String>,
    calls: Arc<AtomicUsize>,
    observed: Arc<Mutex<Vec<ObservedComposeCall>>>,
    fail_with: Option<String>,
    delay_ms: u64,
    emit_receipts: bool,
    forge_anchor_id: Option<String>,
    suppress_response: bool,
}

impl StubComposer {
    fn ok(model: &str, calls: Arc<AtomicUsize>) -> Self {
        Self {
            model: Some(model.into()),
            calls,
            observed: Arc::new(Mutex::new(Vec::new())),
            fail_with: None,
            delay_ms: 0,
            emit_receipts: true,
            forge_anchor_id: None,
            suppress_response: false,
        }
    }
}

#[async_trait]
impl OutboundComposer for StubComposer {
    fn model_name(&self) -> Option<&str> {
        self.model.as_deref()
    }

    async fn compose(
        &self,
        items: &[OutboundItem],
        _history_tail: &[StoredMessage],
    ) -> Result<SpeakerOutput> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
        }
        if let Some(err) = &self.fail_with {
            return Err(CategorizerError::Outbound(err.clone()));
        }
        let lines: Vec<String> = items
            .iter()
            .map(|i| format!("[{}] {}", i.source_component, i.facts.compact_summary()))
            .collect();
        Ok(SpeakerOutput {
            content: format!("Composed: {}", lines.join(" | ")),
            model: self.model.clone(),
            input_tokens: 120,
            output_tokens: 48,
            cached_input_tokens: 0,
        })
    }

    async fn compose_structured_with_events(
        &self,
        ctx: &OutboundComposeContext,
        _call_id: &str,
        _events: Option<&tokio::sync::broadcast::Sender<OutboundBusEvent>>,
    ) -> Result<ComposedOutboundOutput> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut guard) = self.observed.lock() {
            guard.push(ObservedComposeCall {
                destination: ctx.destination.clone(),
                sources: ctx
                    .items
                    .iter()
                    .map(|i| i.source_component.clone())
                    .collect(),
                source_message_ids: ctx
                    .items
                    .iter()
                    .map(|i| i.source_message_ids.clone())
                    .collect(),
                history_contents: ctx.history_tail.iter().map(|m| m.content.clone()).collect(),
                anchor_projects: ctx
                    .verified_anchors
                    .iter()
                    .map(|a| a.project_id.clone())
                    .collect(),
                scope_completed_flags: ctx
                    .items
                    .iter()
                    .map(|i| i.facts.scope_completed)
                    .collect(),
            });
        }
        if self.delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
        }
        if let Some(err) = &self.fail_with {
            return Err(CategorizerError::Outbound(err.clone()));
        }

        let mut drafts = Vec::new();
        if self.emit_receipts {
            for anchor in &ctx.verified_anchors {
                drafts.push(StrictReceiptDraft {
                    anchor_id: anchor.anchor_id.clone(),
                    goal: format!("Goal for {}", anchor.project_name),
                    understood: format!(
                        "Captured your request for {} (sanitizes wi-99 if leaked).",
                        anchor.project_name
                    ),
                });
            }
        }
        if let Some(forged) = &self.forge_anchor_id {
            drafts.push(StrictReceiptDraft {
                anchor_id: forged.clone(),
                goal: "Forged project goal".to_string(),
                understood: "Should be dropped fail-closed.".to_string(),
            });
        }

        let lines: Vec<String> = ctx
            .items
            .iter()
            .map(|i| {
                let summary = if !i.facts.is_empty() {
                    i.facts.compact_summary()
                } else {
                    i.content.clone()
                };
                format!("[{}] {}", i.source_component, summary)
            })
            .collect();

        if self.suppress_response {
            return Ok(ComposedOutboundOutput {
                content: String::new(),
                receipt_drafts: Vec::new(),
                suppress: true,
                model: self.model.clone(),
                input_tokens: 90,
                output_tokens: 12,
                cached_input_tokens: 0,
            });
        }

        Ok(ComposedOutboundOutput {
            content: format!("Bus composed: {}", lines.join(" | ")),
            receipt_drafts: drafts,
            suppress: false,
            model: self.model.clone(),
            input_tokens: 140,
            output_tokens: 64,
            cached_input_tokens: 0,
        })
    }
}

fn new_test_registry() -> ProjectRegistry {
    ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    )
}

#[tokio::test]
async fn polished_solo_update_still_invokes_composer_with_no_passthrough_or_input_feedback() {
    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let (ingress, mut burst_rx) = MessageIngress::spawn(
        Arc::clone(&history),
        BurstConfig {
            quiet_window: Duration::from_millis(20),
            max_window: Duration::from_millis(80),
            max_messages: 4,
        },
    )
    .expect("spawn ingress");
    let mut ingress_events = ingress.subscribe();

    let composer_calls = Arc::new(AtomicUsize::new(0));
    let composer: Arc<dyn OutboundComposer> =
        Arc::new(StubComposer::ok("gpt-5.4-mini", Arc::clone(&composer_calls)));

    let bus = OutboundChatBus::spawn(
        Arc::clone(&history),
        Some(composer),
        OutboundBatchConfig {
            quiet_window_ms: 40,
            max_window_ms: 120,
            max_items: 6,
            compose_timeout_ms: 1000,
        },
    )
    .expect("spawn outbound bus");
    let mut bus_rx = bus.subscribe();

    // Even a single, already-polished clarification update MUST go through the Output Bus composer.
    let publisher: Arc<dyn OutboundPublisher> = Arc::new(bus.clone());
    publisher
        .publish(
            OutboundItem::from_facts(
                "lookback_ai",
                OutboundKind::Question,
                OutboundFacts::default()
                    .with_subject("Dark mode target project")
                    .with_fact("Nothing has been queued yet")
                    .with_question("Should dark mode go on Hazy Chat or Hazy Sites?"),
            )
            .with_lane("unsure")
            .with_requires_reply(true),
        )
        .await
        .expect("publish polished solo update");

    let mut saw_compose_started = false;
    let mut delivered = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(300), bus_rx.recv()).await {
            match ev {
                OutboundBusEvent::ComposeStarted { items, .. } => {
                    assert_eq!(items.len(), 1);
                    saw_compose_started = true;
                }
                OutboundBusEvent::BatchDelivered(d) => {
                    delivered = Some(d);
                    break;
                }
                _ => {}
            }
        }
    }

    assert!(
        saw_compose_started,
        "solo polished update MUST invoke Output Bus composer (zero passthrough/fast-path bypass)"
    );
    let d = delivered.expect("expected composed delivery");
    assert_eq!(d.mode, OutboundDeliveryMode::Composed);
    assert!(d.composed);
    assert!(!d.fallback_used);
    assert!(d.widgets.is_empty());
    assert_eq!(composer_calls.load(Ordering::SeqCst), 1);
    assert!(d.content.starts_with("Bus composed:"));

    let stored = history.recent(10).await.expect("history recent");
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].sender, Sender::Assistant);
    assert_eq!(stored[0].content, d.content);

    // Delivered assistant message NEVER feeds back into MessageIngress.
    tokio::time::sleep(Duration::from_millis(90)).await;
    assert!(burst_rx.try_recv().is_err());
    assert!(ingress_events.try_recv().is_err());

    bus.shutdown().await;
    ingress.shutdown().await;
}

#[tokio::test]
async fn two_related_updates_preserve_per_source_attribution_and_selective_verified_receipts() {
    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let reg = new_test_registry();
    reg.register_project(
        Project::new("pulsecheck", "Pulsecheck").with_workspace(
            WorkspaceBinding::local("/tmp/pulsecheck").with_git_verified(true),
        ),
    )
    .await
    .unwrap();
    let w1 = reg
        .enqueue(&ProjectId::new("pulsecheck"), NewWorkItem::new("Table formatter", "Format table"))
        .await
        .unwrap();
    let _ = reg.claim_next(&ProjectId::new("pulsecheck")).await;
    let w2 = reg
        .enqueue(&ProjectId::new("pulsecheck"), NewWorkItem::new("Exit code 2", "Return exit 2"))
        .await
        .unwrap();
    let _ = w1;

    let calls = Arc::new(AtomicUsize::new(0));
    let mut stub = StubComposer::ok("gpt-5.4-mini", Arc::clone(&calls));
    stub.forge_anchor_id = Some("rcpt_forged".to_string());
    let observed = Arc::clone(&stub.observed);
    let composer: Arc<dyn OutboundComposer> = Arc::new(stub);
    let verifier: Arc<dyn StackReceiptVerifier> = Arc::new(reg);

    let bus = OutboundChatBus::spawn_with_verifier(
        Arc::clone(&history),
        Some(composer),
        Some(verifier),
        OutboundBatchConfig {
            quiet_window_ms: 40,
            max_window_ms: 150,
            max_items: 6,
            compose_timeout_ms: 1000,
        },
    )
    .expect("spawn bus");

    // Source 1: worker reporting partial progress (NOT completing the other queued work).
    bus.publish(
        OutboundItem::from_facts(
            "worker:pulsecheck",
            OutboundKind::ProgressReport,
            OutboundFacts::default()
                .with_subject("Table formatter")
                .with_fact("14/14 unit tests passing; JSON output starts next")
                .with_scope_completed(false),
        )
        .with_project("pulsecheck"),
    )
    .await
    .unwrap();

    // Source 2: project stack accepting a newly queued follow-up item (`w2`).
    bus.publish(
        OutboundItem::from_facts(
            "project:pulsecheck",
            OutboundKind::ProgressReport,
            OutboundFacts::default()
                .with_subject("Exit code 2 on malformed lines")
                .with_fact("Queued behind active work"),
        )
        .with_project("pulsecheck")
        .with_burst("b-rel")
        .with_receipt_hint(StackReceiptHint {
            project_id: "pulsecheck".into(),
            work_ids: vec![w2.id.to_string()],
            action: ReceiptActionKind::Enqueued,
        }),
    )
    .await
    .unwrap();

    let deliveries = bus.flush_now().await;
    assert_eq!(deliveries.len(), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1, "one low-latency compose call per compatible batch");
    assert_eq!(deliveries[0].mode, OutboundDeliveryMode::Composed);
    assert_eq!(deliveries[0].widgets.len(), 1, "receipt emitted ONLY for the verified queued item");
    assert_eq!(deliveries[0].telemetry.anchors_rejected, 1, "forged anchor dropped fail-closed");

    let ChatWidget::ProjectQueueReceipt(ref r) = deliveries[0].widgets[0] else {
        panic!("expected ProjectQueueReceipt");
    };
    assert_eq!(r.project_name, "Pulsecheck");
    assert_eq!(r.status, QueueReceiptStatus::Queued);
    assert_eq!(r.next_step, "Up next once current work finishes");
    assert!(!r.understood.contains("wi-99"));

    // Verify per-source attribution & scope_completed flags reached the composer distinctly.
    let obs = observed.lock().unwrap();
    assert_eq!(obs.len(), 1);
    assert_eq!(obs[0].destination, OutboundDestination::LocalChat);
    assert_eq!(obs[0].anchor_projects, vec!["pulsecheck"]);
    assert_eq!(obs[0].sources, vec!["worker:pulsecheck", "project:pulsecheck"]);
    assert_eq!(obs[0].scope_completed_flags, vec![false, false]);
    assert!(deliveries[0].content.contains("worker:pulsecheck"));
    assert!(deliveries[0].content.contains("project:pulsecheck"));

    bus.shutdown().await;
}

#[tokio::test]
async fn unrelated_chats_never_combine_or_leak_history() {
    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    // Seed distinct per-chat messages with destination tags.
    history
        .append(
            InboundMessage::user("LocalChat private context ALPHA")
                .with_metadata("destination", serde_json::json!("local_chat")),
        )
        .await
        .unwrap();
    history
        .append(
            InboundMessage::user("OtherChat private context BETA")
                .with_metadata("destination", serde_json::json!("chat:chat-2")),
        )
        .await
        .unwrap();

    let calls = Arc::new(AtomicUsize::new(0));
    let stub = StubComposer::ok("gpt-5.4-mini", Arc::clone(&calls));
    let observed = Arc::clone(&stub.observed);
    let composer: Arc<dyn OutboundComposer> = Arc::new(stub);

    let bus = OutboundChatBus::spawn(
        Arc::clone(&history),
        Some(composer),
        OutboundBatchConfig {
            quiet_window_ms: 40,
            max_window_ms: 150,
            max_items: 6,
            compose_timeout_ms: 1000,
        },
    )
    .expect("spawn bus");

    // Publish into two unrelated chats at the exact same time.
    bus.publish(
        OutboundItem::from_facts(
            "worker:alpha",
            OutboundKind::ProgressReport,
            OutboundFacts::default().with_fact("Alpha progress"),
        )
        .with_destination(OutboundDestination::LocalChat),
    )
    .await
    .unwrap();
    bus.publish(
        OutboundItem::from_facts(
            "worker:beta",
            OutboundKind::ProgressReport,
            OutboundFacts::default().with_fact("Beta progress"),
        )
        .with_destination(OutboundDestination::Chat("chat-2".into())),
    )
    .await
    .unwrap();

    let deliveries = bus.flush_now().await;
    assert_eq!(deliveries.len(), 2, "unrelated chats MUST NOT be combined into 1 batch");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(deliveries[0].destination, OutboundDestination::LocalChat);
    assert_eq!(deliveries[1].destination, OutboundDestination::Chat("chat-2".into()));

    let obs = observed.lock().unwrap();
    assert_eq!(obs.len(), 2);
    assert!(obs[0].history_contents.iter().any(|c| c.contains("ALPHA")));
    assert!(!obs[0].history_contents.iter().any(|c| c.contains("BETA")));
    assert!(obs[1].history_contents.iter().any(|c| c.contains("BETA")));
    assert!(!obs[1].history_contents.iter().any(|c| c.contains("ALPHA")));

    bus.shutdown().await;
}

#[tokio::test]
async fn verified_queue_receipt_dedups_repeats_handles_amendments_and_blocks_cross_project_claims() {
    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let reg = new_test_registry();
    reg.register_project(
        Project::new("pulsecheck", "Pulsecheck").with_workspace(
            WorkspaceBinding::local("/tmp/pulsecheck").with_git_verified(true),
        ),
    )
    .await
    .unwrap();
    reg.register_project(Project::new("other", "Other Project"))
        .await
        .unwrap();

    let w1 = reg
        .enqueue(&ProjectId::new("pulsecheck"), NewWorkItem::new("Parser", "Parse lines"))
        .await
        .unwrap();
    let w2 = reg
        .enqueue(&ProjectId::new("pulsecheck"), NewWorkItem::new("JSON", "Add --json"))
        .await
        .unwrap();
    let _ = reg.enqueue(&ProjectId::new("other"), NewWorkItem::new("O1", "1")).await.unwrap();
    let _ = reg.enqueue(&ProjectId::new("other"), NewWorkItem::new("O2", "2")).await.unwrap();
    let other_w3 = reg
        .enqueue(&ProjectId::new("other"), NewWorkItem::new("O3", "3"))
        .await
        .unwrap();

    let calls = Arc::new(AtomicUsize::new(0));
    let composer: Arc<dyn OutboundComposer> =
        Arc::new(StubComposer::ok("gpt-5.4-mini", Arc::clone(&calls)));
    let verifier: Arc<dyn StackReceiptVerifier> = Arc::new(reg.clone());

    let bus = OutboundChatBus::spawn_with_verifier(
        Arc::clone(&history),
        Some(composer),
        Some(verifier),
        OutboundBatchConfig {
            quiet_window_ms: 40,
            max_window_ms: 120,
            max_items: 6,
            compose_timeout_ms: 1000,
        },
    )
    .expect("spawn bus");

    // Two internal work items fold into ONE receipt.
    bus.publish(
        OutboundItem::from_facts(
            "project:pulsecheck",
            OutboundKind::ProgressReport,
            OutboundFacts::default().with_fact("Queued parser + JSON flag"),
        )
        .with_project("pulsecheck")
        .with_burst("b-1")
        .with_receipt_hint(StackReceiptHint {
            project_id: "pulsecheck".into(),
            work_ids: vec![w1.id.to_string(), w2.id.to_string()],
            action: ReceiptActionKind::Enqueued,
        }),
    )
    .await
    .unwrap();
    let d1 = bus.flush_now().await;
    assert_eq!(d1[0].widgets.len(), 1);
    let ChatWidget::ProjectQueueReceipt(ref r1) = d1[0].widgets[0] else {
        panic!("expected ProjectQueueReceipt");
    };

    // Cross-project mismatch & ghost project fail closed.
    bus.publish(
        OutboundItem::from_facts(
            "project:pulsecheck",
            OutboundKind::ProgressReport,
            OutboundFacts::default().with_fact("Mismatched work ID"),
        )
        .with_project("pulsecheck")
        .with_receipt_hint(StackReceiptHint {
            project_id: "pulsecheck".into(),
            work_ids: vec![other_w3.id.to_string()],
            action: ReceiptActionKind::Enqueued,
        }),
    )
    .await
    .unwrap();
    let d_cross = bus.flush_now().await;
    assert_eq!(d_cross[0].telemetry.anchors_offered, 0);
    assert!(d_cross[0].widgets.is_empty());

    // Exact repeat at same stack_revision -> suppressed.
    bus.publish(
        OutboundItem::from_facts(
            "project:pulsecheck",
            OutboundKind::ProgressReport,
            OutboundFacts::default().with_fact("Repeat"),
        )
        .with_project("pulsecheck")
        .with_burst("b-1")
        .with_receipt_hint(StackReceiptHint {
            project_id: "pulsecheck".into(),
            work_ids: vec![w1.id.to_string(), w2.id.to_string()],
            action: ReceiptActionKind::Enqueued,
        }),
    )
    .await
    .unwrap();
    let d_dup = bus.flush_now().await;
    assert_eq!(d_dup[0].telemetry.anchors_offered, 0);
    assert!(d_dup[0].widgets.is_empty());

    // Amendment -> `Updated` superseding r1 (never re-labeled `Queued`).
    reg.amend_queued(&ProjectId::new("pulsecheck"), &w2.id, "Pretty-print --json", None)
        .await
        .unwrap();
    bus.publish(
        OutboundItem::from_facts(
            "project:pulsecheck",
            OutboundKind::ProgressReport,
            OutboundFacts::default().with_fact("Pretty-print --json"),
        )
        .with_project("pulsecheck")
        .with_burst("b-2")
        .with_receipt_hint(StackReceiptHint {
            project_id: "pulsecheck".into(),
            work_ids: vec![w2.id.to_string()],
            action: ReceiptActionKind::Updated,
        }),
    )
    .await
    .unwrap();
    let d_upd = bus.flush_now().await;
    assert_eq!(d_upd[0].widgets.len(), 1);
    let ChatWidget::ProjectQueueReceipt(ref r2) = d_upd[0].widgets[0] else {
        panic!("expected ProjectQueueReceipt");
    };
    assert_eq!(r2.status, QueueReceiptStatus::Updated);
    assert_eq!(r2.supersedes_key.as_deref(), Some(r1.receipt_key.as_str()));

    bus.shutdown().await;
}

#[tokio::test]
async fn composer_timeout_and_failure_synthesize_sanitized_fallback_from_verified_facts_never_raw_prose()
{
    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let reg = new_test_registry();
    reg.register_project(Project::new("notes-cli", "Notes CLI"))
        .await
        .unwrap();
    let w1 = reg
        .enqueue(
            &ProjectId::new("notes-cli"),
            NewWorkItem::new("CLI flags", "Design flags"),
        )
        .await
        .unwrap();

    // 1. Timeout fallback with BOTH structured facts AND toxic raw `item.content` prose.
    let calls = Arc::new(AtomicUsize::new(0));
    let mut slow_stub = StubComposer::ok("gpt-5.4-mini", Arc::clone(&calls));
    slow_stub.delay_ms = 250;
    let bus_timeout = OutboundChatBus::spawn_with_verifier(
        Arc::clone(&history),
        Some(Arc::new(slow_stub)),
        Some(Arc::new(reg.clone())),
        OutboundBatchConfig {
            quiet_window_ms: 20,
            max_window_ms: 60,
            max_items: 6,
            compose_timeout_ms: 40,
        },
    )
    .expect("spawn timeout bus");

    bus_timeout
        .publish(
            OutboundItem::question(
                "project:notes-cli",
                "RAW_PROSE_MUST_NOT_LEAK wi-99 lease-abc-123 <script>alert(1)</script>",
            )
            .with_project("notes-cli")
            .with_requires_reply(true)
            .with_facts(
                OutboundFacts::default()
                    .with_subject("Markdown CLI flags")
                    .with_question("Link an existing folder or create a scratch repo?")
                    .with_choices(["Link existing folder", "Create scratch repo"]),
            )
            .with_receipt_hint(StackReceiptHint {
                project_id: "notes-cli".into(),
                work_ids: vec![w1.id.to_string()],
                action: ReceiptActionKind::Enqueued,
            }),
        )
        .await
        .unwrap();

    let d_to = bus_timeout.flush_now().await;
    assert_eq!(d_to.len(), 1);
    assert_eq!(d_to[0].mode, OutboundDeliveryMode::TimeoutFallback);
    assert!(d_to[0].fallback_used);
    assert!(d_to[0].widgets.is_empty());
    assert!(
        !d_to[0].content.contains("RAW_PROSE_MUST_NOT_LEAK"),
        "fallback must NEVER forward raw agent prose: {}",
        d_to[0].content
    );
    assert!(!d_to[0].content.contains("wi-99"));
    assert!(!d_to[0].content.contains("lease-abc"));
    assert!(d_to[0].content.contains("Notes CLI"));
    assert!(d_to[0].content.contains("Queued · waiting"));
    assert!(d_to[0].content.contains("Link an existing folder or create a scratch repo?"));
    bus_timeout.shutdown().await;

    // 2. Composer failure on a raw-only item (empty `OutboundFacts`) -> STILL never forwards raw prose!
    let err_stub = StubComposer {
        model: Some("gpt-5.4-mini".into()),
        calls: Arc::new(AtomicUsize::new(0)),
        observed: Arc::new(Mutex::new(Vec::new())),
        fail_with: Some("upstream 503".into()),
        delay_ms: 0,
        emit_receipts: false,
        forge_anchor_id: None,
        suppress_response: false,
    };
    let bus_err = OutboundChatBus::spawn_with_verifier(
        Arc::clone(&history),
        Some(Arc::new(err_stub)),
        Some(Arc::new(reg)),
        OutboundBatchConfig {
            quiet_window_ms: 20,
            max_window_ms: 60,
            max_items: 6,
            compose_timeout_ms: 500,
        },
    )
    .expect("spawn error bus");

    bus_err
        .publish(
            OutboundItem::blocker(
                "worker:notes-cli",
                "UNTRUSTED_RAW_STDERR_DUMP token=secret123 wi-4 lease-deadbeef",
            )
            .with_project("notes-cli"),
        )
        .await
        .unwrap();

    let d_err = bus_err.flush_now().await;
    assert_eq!(d_err.len(), 1);
    assert_eq!(d_err[0].mode, OutboundDeliveryMode::ComposerFallback);
    assert!(d_err[0].fallback_used);
    assert!(d_err[0].widgets.is_empty());
    assert!(
        !d_err[0].content.contains("UNTRUSTED_RAW_STDERR_DUMP")
            && !d_err[0].content.contains("secret123")
            && !d_err[0].content.contains("wi-4"),
        "raw agent prose must NEVER leak on composer failure: {}",
        d_err[0].content
    );
    assert!(d_err[0].content.contains("Notes CLI"));
    bus_err.shutdown().await;
}

#[tokio::test]
async fn burst_pipeline_enforces_single_delivery_path_through_outbound_bus() {
    struct StubCat;
    #[async_trait]
    impl BurstCategorizer for StubCat {
        fn model_name(&self) -> Option<&str> {
            Some("stub-cat")
        }
        async fn categorize(
            &self,
            burst: &MessageBurst,
            _history_tail: &[StoredMessage],
            _global_context: &anvil_projects::GlobalProjectContext,
        ) -> Result<CutBurst> {
            Ok(CutBurst {
                burst_id: burst.id.clone(),
                model: "stub-cat".into(),
                input_tokens: 10,
                output_tokens: 10,
                cached_input_tokens: 0,
                clauses: vec![CutClause {
                    index: 0,
                    subject: ClauseSubject::General,
                    intent: ClauseIntent::Question,
                    confidence: ClauseConfidence::Clear,
                    title: "Rust edition check".into(),
                    directive: "What Rust edition does Anvil use?".into(),
                    priority: 0,
                    target_work_id: None,
                    source_message_ids: vec!["m1".into()],
                    reasoning: "General question".into(),
                    clarification_question: None,
                }],
            })
        }
    }

    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let reg = new_test_registry();
    let stored_user = history
        .append(InboundMessage::user("What Rust edition does Anvil use?"))
        .await
        .unwrap();
    let burst = MessageBurst {
        id: anvil_messages::BurstId::generate(),
        messages: vec![stored_user],
        flush_reason: FlushReason::ManualFlush,
        started_at: chrono::Utc::now(),
        flushed_at: chrono::Utc::now(),
    };

    let composer_calls = Arc::new(AtomicUsize::new(0));
    let composer: Arc<dyn OutboundComposer> =
        Arc::new(StubComposer::ok("gpt-5.4-mini", Arc::clone(&composer_calls)));
    let bus = OutboundChatBus::spawn_with_verifier(
        Arc::clone(&history),
        Some(composer),
        Some(Arc::new(reg.clone())),
        OutboundBatchConfig {
            quiet_window_ms: 500,
            max_window_ms: 1500,
            max_items: 6,
            compose_timeout_ms: 1000,
        },
    )
    .expect("spawn bus");

    let pipeline = BurstPipeline::new(Arc::new(StubCat), Arc::clone(&history), reg)
        .with_outbound_bus(bus.clone());

    let processed = pipeline.process_burst(&burst).await.expect("process burst");
    assert!(
        processed.replies.is_empty(),
        "pipeline must NOT write assistant replies directly; it only publishes to OutboundChatBus"
    );
    assert_eq!(
        history.recent(10).await.unwrap().len(),
        1,
        "only the user message exists in HistoryStore until OutboundChatBus composes and delivers"
    );

    let delivered = bus.flush_now().await;
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].mode, OutboundDeliveryMode::Composed);
    assert_eq!(composer_calls.load(Ordering::SeqCst), 1);
    assert_eq!(history.recent(10).await.unwrap().len(), 2);

    bus.shutdown().await;
}

#[tokio::test]
async fn parallel_active_work_items_populate_multi_item_receipt_board() {
    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let reg = new_test_registry();
    reg.register_project(
        Project::new("pulsecheck", "Pulsecheck").with_workspace(
            WorkspaceBinding::local("/tmp/pulsecheck").with_git_verified(true),
        ),
    )
    .await
    .unwrap();
    let pid = ProjectId::new("pulsecheck");

    let w1 = reg
        .enqueue(
            &pid,
            NewWorkItem::new(
                "Add live flag stats endpoint",
                "Implement GET /api/flags/stats",
            ),
        )
        .await
        .unwrap();
    let w2 = reg
        .enqueue(
            &pid,
            NewWorkItem::new(
                "Display live flag stats in dashboard",
                "Add compact stats bar to top of dashboard",
            ),
        )
        .await
        .unwrap();

    // Activate BOTH work items simultaneously (parallel multi-builder scenario).
    reg.sync_work_status(&pid, &w1.id, WorkItemStatus::Active, None)
        .await
        .unwrap();
    reg.sync_work_status(&pid, &w2.id, WorkItemStatus::Active, None)
        .await
        .unwrap();

    let calls = Arc::new(AtomicUsize::new(0));
    let composer: Arc<dyn OutboundComposer> =
        Arc::new(StubComposer::ok("gpt-6.2-sol", Arc::clone(&calls)));
    let bus = OutboundChatBus::spawn_with_verifier(
        Arc::clone(&history),
        Some(composer),
        Some(Arc::new(reg.clone())),
        OutboundBatchConfig {
            quiet_window_ms: 500,
            max_window_ms: 2000,
            max_items: 6,
            compose_timeout_ms: 1000,
        },
    )
    .expect("spawn bus");

    bus.publish(
        OutboundItem::from_facts(
            "project:pulsecheck",
            OutboundKind::ProgressReport,
            OutboundFacts::default()
                .with_subject("Live flag stats")
                .with_fact("Started backend endpoint and dashboard stats bar in parallel"),
        )
        .with_project("pulsecheck")
        .with_burst("b-parallel")
        .with_receipt_hint(StackReceiptHint {
            project_id: "pulsecheck".into(),
            work_ids: vec![w1.id.to_string(), w2.id.to_string()],
            action: ReceiptActionKind::Enqueued,
        }),
    )
    .await
    .unwrap();

    let deliveries = bus.flush_now().await;
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].widgets.len(), 1);
    let ChatWidget::ProjectQueueReceipt(ref r) = deliveries[0].widgets[0] else {
        panic!("expected ProjectQueueReceipt");
    };
    assert_eq!(r.status, QueueReceiptStatus::InProgress);
    assert_eq!(r.next_step, "Working on 2 tasks in parallel");
    assert_eq!(
        r.items.len(),
        2,
        "chat receipt todo board must reflect both simultaneous active items: {:?}",
        r.items
    );
    assert_eq!(r.items[0].title, "Add live flag stats endpoint");
    assert_eq!(r.items[0].status, QueueReceiptStatus::InProgress);
    assert_eq!(r.items[1].title, "Display live flag stats in dashboard");
    assert_eq!(r.items[1].status, QueueReceiptStatus::InProgress);

    bus.shutdown().await;
}

#[tokio::test]
async fn completed_work_emits_completed_receipt_superseding_queued_receipt() {
    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let reg = new_test_registry();
    reg.register_project(
        Project::new("hazy-trade", "HazyTrade").with_workspace(
            WorkspaceBinding::local("/tmp/hazy-trade").with_git_verified(true),
        ),
    )
    .await
    .unwrap();
    let pid = ProjectId::new("hazy-trade");
    let w1 = reg
        .enqueue(
            &pid,
            NewWorkItem::new(
                "Add signal state summary helper",
                "Implement describe_state_summary and unit tests",
            ),
        )
        .await
        .unwrap();

    let calls = Arc::new(AtomicUsize::new(0));
    let composer: Arc<dyn OutboundComposer> =
        Arc::new(StubComposer::ok("gpt-6.2-sol", Arc::clone(&calls)));
    let bus = OutboundChatBus::spawn_with_verifier(
        Arc::clone(&history),
        Some(composer),
        Some(Arc::new(reg.clone())),
        OutboundBatchConfig {
            quiet_window_ms: 500,
            max_window_ms: 2000,
            max_items: 6,
            compose_timeout_ms: 1000,
        },
    )
    .expect("spawn bus");

    // 1. Initial queued receipt
    bus.publish(
        OutboundItem::from_facts(
            "project:hazy-trade",
            OutboundKind::ProgressReport,
            OutboundFacts::default()
                .with_subject("Signal state summary")
                .with_fact("Queued signal state summary helper"),
        )
        .with_project("hazy-trade")
        .with_burst("b-queue-1")
        .with_receipt_hint(StackReceiptHint {
            project_id: "hazy-trade".into(),
            work_ids: vec![w1.id.to_string()],
            action: ReceiptActionKind::Enqueued,
        }),
    )
    .await
    .unwrap();
    let queued_deliveries = bus.flush_now().await;
    assert_eq!(queued_deliveries.len(), 1);
    assert_eq!(queued_deliveries[0].widgets.len(), 1);
    let ChatWidget::ProjectQueueReceipt(ref queued_rcpt) = queued_deliveries[0].widgets[0] else {
        panic!("expected ProjectQueueReceipt");
    };
    assert_eq!(queued_rcpt.status, QueueReceiptStatus::Queued);

    // 2. Fail-closed: claiming completion BEFORE ProjectRegistry marks it Completed must emit NO receipt.
    bus.publish(
        OutboundItem::from_facts(
            "project:hazy-trade",
            OutboundKind::Result,
            OutboundFacts::default()
                .with_fact("Premature claim")
                .with_scope_completed(true),
        )
        .with_project("hazy-trade")
        .with_burst("b-premature")
        .with_receipt_hint(StackReceiptHint {
            project_id: "hazy-trade".into(),
            work_ids: vec![w1.id.to_string()],
            action: ReceiptActionKind::Completed,
        }),
    )
    .await
    .unwrap();
    let premature = bus.flush_now().await;
    assert_eq!(premature.len(), 1);
    assert!(
        premature[0].widgets.is_empty(),
        "unverified completion claim must not emit a receipt"
    );

    // 3. Mark genuinely Completed in ProjectRegistry and publish completion result
    reg.sync_work_status(
        &pid,
        &w1.id,
        WorkItemStatus::Completed,
        Some("All unit tests passed".into()),
    )
    .await
    .unwrap();

    bus.publish(
        OutboundItem::from_facts(
            "project:hazy-trade",
            OutboundKind::Result,
            OutboundFacts::default()
                .with_fact("Added describe_state_summary and verified unit tests pass")
                .with_scope_completed(true),
        )
        .with_project("hazy-trade")
        .with_burst("b-done-1")
        .with_receipt_hint(StackReceiptHint {
            project_id: "hazy-trade".into(),
            work_ids: vec![w1.id.to_string()],
            action: ReceiptActionKind::Completed,
        }),
    )
    .await
    .unwrap();

    let done_deliveries = bus.flush_now().await;
    assert_eq!(done_deliveries.len(), 1);
    assert_eq!(done_deliveries[0].widgets.len(), 1);
    let ChatWidget::ProjectQueueReceipt(ref done_rcpt) = done_deliveries[0].widgets[0] else {
        panic!("expected ProjectQueueReceipt");
    };
    assert_eq!(done_rcpt.status, QueueReceiptStatus::Completed);
    assert_eq!(
        done_rcpt.supersedes_key.as_deref(),
        Some(queued_rcpt.receipt_key.as_str()),
        "completed receipt must supersede the earlier queued receipt"
    );
    assert_eq!(done_rcpt.items.len(), 1);
    assert_eq!(done_rcpt.items[0].title, "Add signal state summary helper");
    assert_eq!(done_rcpt.items[0].status, QueueReceiptStatus::Completed);
    assert!(
        done_rcpt.next_step.contains("All caught up"),
        "expected clear stack next_step, got: {}",
        done_rcpt.next_step
    );

    bus.shutdown().await;
}

#[tokio::test]
async fn completed_receipt_auto_synthesizes_even_when_composer_omits_receipt_draft() {
    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let reg = new_test_registry();
    reg.register_project(
        Project::new("anvil-agents", "Anvil Agents").with_workspace(
            WorkspaceBinding::local("/tmp/anvil-agents").with_git_verified(true),
        ),
    )
    .await
    .unwrap();
    let pid = ProjectId::new("anvil-agents");
    let w1 = reg
        .enqueue(
            &pid,
            NewWorkItem::new(
                "Ship completion receipt cards",
                "Emit completed receipt cards when tasks finish",
            ),
        )
        .await
        .unwrap();
    reg.sync_work_status(&pid, &w1.id, WorkItemStatus::Completed, None)
        .await
        .unwrap();

    // Composer returns plain text with empty receipts array
    let calls = Arc::new(AtomicUsize::new(0));
    let mut stub = StubComposer::ok("gpt-6.2-sol", Arc::clone(&calls));
    stub.emit_receipts = false;
    let composer: Arc<dyn OutboundComposer> = Arc::new(stub);
    let bus = OutboundChatBus::spawn_with_verifier(
        Arc::clone(&history),
        Some(composer),
        Some(Arc::new(reg.clone())),
        OutboundBatchConfig {
            quiet_window_ms: 500,
            max_window_ms: 2000,
            max_items: 6,
            compose_timeout_ms: 1000,
        },
    )
    .expect("spawn bus");

    bus.publish(
        OutboundItem::from_facts(
            "project:anvil-agents",
            OutboundKind::Result,
            OutboundFacts::default()
                .with_fact("Shipped completion receipt cards")
                .with_scope_completed(true),
        )
        .with_project("anvil-agents")
        .with_burst("b-auto-done")
        .with_receipt_hint(StackReceiptHint {
            project_id: "anvil-agents".into(),
            work_ids: vec![w1.id.to_string()],
            action: ReceiptActionKind::Completed,
        }),
    )
    .await
    .unwrap();

    let deliveries = bus.flush_now().await;
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].widgets.len(), 1);
    let ChatWidget::ProjectQueueReceipt(ref r) = deliveries[0].widgets[0] else {
        panic!("expected ProjectQueueReceipt");
    };
    assert_eq!(r.status, QueueReceiptStatus::Completed);
    assert_eq!(r.goal, "Ship completion receipt cards");
    assert_eq!(r.items.len(), 1);
    assert_eq!(r.items[0].status, QueueReceiptStatus::Completed);

    bus.shutdown().await;
}

#[tokio::test]
async fn question_prompt_widget_passes_through_outbound_bus_and_preserves_requires_reply() {
    use anvil_categorizer::{
        QuestionOptionWidget, QuestionPromptWidget, StructuredQuestionWidget,
    };
    use chrono::Utc;

    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let mut stub = StubComposer::ok("gpt-6.2-sol", Arc::clone(&calls));
    stub.emit_receipts = false;
    let composer: Arc<dyn OutboundComposer> = Arc::new(stub);
    let bus = OutboundChatBus::spawn_with_verifier(
        Arc::clone(&history),
        Some(composer),
        None,
        OutboundBatchConfig {
            quiet_window_ms: 400,
            max_window_ms: 1500,
            max_items: 6,
            compose_timeout_ms: 1000,
        },
    )
    .expect("spawn bus");

    let prompt_widget = QuestionPromptWidget {
        prompt_id: "qprompt-bus-1".into(),
        source: "anvil_agent".into(),
        title: "Choose deployment target".into(),
        summary: Some("Select one or more environments to deploy.".into()),
        project_id: Some("hazy-chat".into()),
        harness: None,
        worker_id: None,
        thread_id: None,
        destination: Some("local_chat".into()),
        topic_key: None,
        fingerprint: None,
        superseded_by: None,
        questions: vec![StructuredQuestionWidget {
            id: "q_env".into(),
            header: Some("Target".into()),
            question: "Which environments should we roll out to?".into(),
            options: vec![
                QuestionOptionWidget {
                    label: "Staging".into(),
                    description: Some("Verify first on staging".into()),
                    recommended: true,
                },
                QuestionOptionWidget {
                    label: "Production".into(),
                    description: Some("Ship straight to prod".into()),
                    recommended: false,
                },
            ],
            multi_select: true,
            allow_other: true,
            is_secret: false,
        }],
        status: "pending".into(),
        answers: Vec::new(),
        resolved_by: None,
        created_at: Utc::now(),
        resolved_at: None,
        product_spec_change: None,
    };

    bus.publish(
        OutboundItem::from_facts(
            "project:hazy-chat",
            OutboundKind::Question,
            OutboundFacts::default()
                .with_subject("Choose deployment target")
                .with_question("Which environments should we roll out to?")
                .with_question_id("qprompt-bus-1")
                .with_choices(["Staging", "Production"]),
        )
        .with_project("hazy-chat")
        .with_requires_reply(true)
        .with_widget(ChatWidget::QuestionPrompt(prompt_widget.clone())),
    )
    .await
    .unwrap();

    let deliveries = bus.flush_now().await;
    assert_eq!(deliveries.len(), 1);
    assert!(deliveries[0].items.iter().any(|i| i.requires_reply));
    assert!(deliveries[0].telemetry.requires_reply_preserved);
    let found = deliveries[0].widgets.iter().find_map(|w| match w {
        ChatWidget::QuestionPrompt(qp) => Some(qp),
        _ => None,
    });
    let qp = found.expect("QuestionPrompt widget must pass through OutboundChatBus intact");
    assert_eq!(qp.prompt_id, "qprompt-bus-1");
    assert_eq!(qp.questions.len(), 1);
    assert!(qp.questions[0].multi_select);
    assert_eq!(qp.questions[0].options.len(), 2);

    bus.shutdown().await;
}

#[test]
fn sanitize_plain_text_never_truncates_mid_markdown_oauth_link() {
    let raw = "Claude Code starts on `archlinux`, but the periodic worker shutdown review is still queued because the live check returned `Not logged in · Please run /login`. Complete [Claude sign-in](https://claude.ai/oauth/authorize?code_challenge=z-DiWJ7iotttjiCfynlgFsfczjQ1oxdcYd1GykgwD_dqI&state=abc123) and reply done.";
    let out = anvil_categorizer::sanitize_plain_text(raw, 220);
    assert!(
        out.contains("[Claude sign-in](https://claude.ai/oauth/authorize?code_challenge=z-DiWJ7iotttjiCfynlgFsfczjQ1oxdcYd1GykgwD_dqI&state=abc123)"),
        "expected full unbroken markdown link, got: {out}"
    );
    assert!(
        !out.contains("(https://claude.ai/oauth/authorize…"),
        "must never slice inside OAuth URL: {out}"
    );
}

#[tokio::test]
async fn redundant_progress_update_suppressed_cleanly_without_raw_fallback() {
    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let mut stub = StubComposer::ok("gpt-5.4-mini", Arc::clone(&calls));
    stub.suppress_response = true;
    let observed = Arc::clone(&stub.observed);
    let composer: Arc<dyn OutboundComposer> = Arc::new(stub);

    let bus = OutboundChatBus::spawn(
        Arc::clone(&history),
        Some(composer),
        OutboundBatchConfig {
            quiet_window_ms: 40,
            max_window_ms: 120,
            max_items: 6,
            compose_timeout_ms: 1000,
        },
    )
    .expect("spawn bus");
    let mut bus_rx = bus.subscribe();

    bus.publish(
        OutboundItem::progress_report("project:world-economy", "Already stated status")
            .with_project("world-economy")
            .with_source_message_ids(["msg-59"]),
    )
    .await
    .unwrap();

    let deliveries = bus.flush_now().await;
    assert!(
        deliveries.is_empty(),
        "suppressed redundant progress batch must emit 0 deliveries"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(
        history.recent(10).await.unwrap().is_empty(),
        "suppressed batch must NOT write fallback text to HistoryStore"
    );

    let mut saw_suppressed_complete = false;
    let mut saw_failed = false;
    while let Ok(ev) = bus_rx.try_recv() {
        match ev {
            OutboundBusEvent::ComposeCompleted { output_preview, .. }
                if output_preview.contains("suppressed") =>
            {
                saw_suppressed_complete = true;
            }
            OutboundBusEvent::ComposeFailed { .. } => saw_failed = true,
            _ => {}
        }
    }
    assert!(saw_suppressed_complete, "expected ComposeCompleted with suppressed marker");
    assert!(!saw_failed, "clean suppression must not emit ComposeFailed");

    let obs = observed.lock().unwrap();
    assert_eq!(obs.len(), 1);
    assert_eq!(obs[0].source_message_ids, vec![vec!["msg-59".to_string()]]);

    bus.shutdown().await;
}

#[tokio::test]
async fn suppress_is_blocked_for_questions_blockers_and_verified_anchors() {
    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let reg = new_test_registry();
    reg.register_project(
        Project::new("world-economy", "World Economy").with_workspace(
            WorkspaceBinding::local("/tmp/world-economy").with_git_verified(true),
        ),
    )
    .await
    .unwrap();
    let w1 = reg
        .enqueue(
            &ProjectId::new("world-economy"),
            NewWorkItem::new("Build globe", "Interactive globe"),
        )
        .await
        .unwrap();

    let calls = Arc::new(AtomicUsize::new(0));
    let mut stub = StubComposer::ok("gpt-5.4-mini", Arc::clone(&calls));
    stub.suppress_response = true;
    let composer: Arc<dyn OutboundComposer> = Arc::new(stub);
    let verifier: Arc<dyn StackReceiptVerifier> = Arc::new(reg);

    let bus = OutboundChatBus::spawn_with_verifier(
        Arc::clone(&history),
        Some(composer),
        Some(verifier),
        OutboundBatchConfig {
            quiet_window_ms: 40,
            max_window_ms: 120,
            max_items: 6,
            compose_timeout_ms: 1000,
        },
    )
    .expect("spawn bus");

    // 1. Question (requires_reply = true) CANNOT be suppressed.
    bus.publish(
        OutboundItem::from_facts(
            "project:world-economy",
            OutboundKind::Question,
            OutboundFacts::default()
                .with_subject("Research cadence")
                .with_question("Should web research run every 15 minutes?"),
        )
        .with_project("world-economy")
        .with_requires_reply(true),
    )
    .await
    .unwrap();
    let q_deliveries = bus.flush_now().await;
    assert_eq!(q_deliveries.len(), 1, "questions must never be suppressed");

    // 2. Blocker CANNOT be suppressed.
    bus.publish(
        OutboundItem::from_facts(
            "project:world-economy",
            OutboundKind::Blocker,
            OutboundFacts::default()
                .with_subject("Auth needed")
                .with_blocker("Codex login required on archlinux"),
        )
        .with_project("world-economy"),
    )
    .await
    .unwrap();
    let b_deliveries = bus.flush_now().await;
    assert_eq!(b_deliveries.len(), 1, "blockers must never be suppressed");

    // 3. Verified receipt anchor CANNOT be suppressed.
    bus.publish(
        OutboundItem::from_facts(
            "project:world-economy",
            OutboundKind::ProgressReport,
            OutboundFacts::default()
                .with_subject("Build globe")
                .with_fact("Queued on ubuntu-wsl"),
        )
        .with_project("world-economy")
        .with_receipt_hint(StackReceiptHint {
            project_id: "world-economy".into(),
            work_ids: vec![w1.id.to_string()],
            action: ReceiptActionKind::Enqueued,
        }),
    )
    .await
    .unwrap();
    let r_deliveries = bus.flush_now().await;
    assert_eq!(
        r_deliveries.len(),
        1,
        "batches carrying verified receipt anchors must never be suppressed"
    );

    bus.shutdown().await;
}
