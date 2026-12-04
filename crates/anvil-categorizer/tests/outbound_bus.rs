use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anvil_categorizer::{
    CategorizerError, ChatWidget, ComposedOutboundOutput, OutboundBatchConfig, OutboundBusEvent,
    OutboundChatBus, OutboundComposeContext, OutboundComposer, OutboundDeliveryMode,
    OutboundGuidanceStamp, OutboundItem, OutboundPublisher, QueueReceiptStatus, ReceiptActionKind,
    Result, SpeakerOutput, StackReceiptHint, StackReceiptVerifier, StrictReceiptDraft,
};
use anvil_messages::{
    BurstConfig, HistoryStore, InMemoryHistoryStore, MessageIngress, Sender, StoredMessage,
};
use anvil_projects::{
    InMemoryKnowledgeBase, InMemoryProjectStore, LocalGitLogReader, NewWorkItem, Project,
    ProjectId, ProjectRegistry, WorkspaceBinding,
};
use async_trait::async_trait;

struct StubComposer {
    model: Option<String>,
    calls: Arc<AtomicUsize>,
    fail_with: Option<String>,
    delay_ms: u64,
    emit_receipts: bool,
    forge_anchor_id: Option<String>,
}

impl StubComposer {
    fn ok(model: &str, calls: Arc<AtomicUsize>) -> Self {
        Self {
            model: Some(model.into()),
            calls,
            fail_with: None,
            delay_ms: 0,
            emit_receipts: true,
            forge_anchor_id: None,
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
            .map(|i| format!("- [{}] {}", i.source_component, i.content))
            .collect();
        Ok(SpeakerOutput {
            content: format!("Combined update:\n{}", lines.join("\n")),
            model: self.model.clone(),
            input_tokens: 140,
            output_tokens: 64,
        })
    }

    async fn compose_structured_with_events(
        &self,
        ctx: &OutboundComposeContext,
        _call_id: &str,
        _events: Option<&tokio::sync::broadcast::Sender<OutboundBusEvent>>,
    ) -> Result<ComposedOutboundOutput> {
        self.calls.fetch_add(1, Ordering::SeqCst);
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

        let content = if ctx.items.len() == 1 {
            format!("Clean relay: {}", ctx.items[0].content)
        } else {
            let lines: Vec<String> = ctx
                .items
                .iter()
                .map(|i| format!("- [{}] {}", i.source_component, i.content))
                .collect();
            format!("Combined update:\n{}", lines.join("\n"))
        };

        Ok(ComposedOutboundOutput {
            content,
            receipt_drafts: drafts,
            model: self.model.clone(),
            input_tokens: 140,
            output_tokens: 64,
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
async fn validated_fast_path_delivers_clean_guided_reply_with_zero_composer_calls_and_no_input_feedback()
{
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
            instant_cleanup_raw_singles: true,
        },
    )
    .expect("spawn outbound bus");
    let mut bus_rx = bus.subscribe();

    let publisher: Arc<dyn OutboundPublisher> = Arc::new(bus.clone());
    publisher
        .publish(
            OutboundItem::question(
                "lookback_ai",
                "I understand you want dark mode added, but nothing is queued yet—should this go on Hazy Chat or Hazy Sites?",
            )
            .with_lane("unsure")
            .with_requires_reply(true)
            .with_guidance_stamp(OutboundGuidanceStamp::CURRENT),
        )
        .await
        .expect("publish guided quick reply");

    let mut delivered = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(300), bus_rx.recv()).await {
            match ev {
                OutboundBusEvent::ComposeStarted { .. } => {
                    panic!("validated fast path must NOT invoke composer LLM!");
                }
                OutboundBusEvent::BatchDelivered(d) => {
                    delivered = Some(d);
                    break;
                }
                _ => {}
            }
        }
    }

    let d = delivered.expect("expected validated fast-path delivery");
    assert_eq!(d.mode, OutboundDeliveryMode::ValidatedFastPath);
    assert!(!d.composed);
    assert!(d.widgets.is_empty());
    assert_eq!(d.telemetry.model_ms, 0);
    assert!(!d.telemetry.fast_path_downgraded);
    assert_eq!(composer_calls.load(Ordering::SeqCst), 0);

    let stored = history.recent(10).await.expect("history recent");
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].sender, Sender::Assistant);
    assert_eq!(stored[0].content, d.content);

    tokio::time::sleep(Duration::from_millis(90)).await;
    assert!(burst_rx.try_recv().is_err());
    assert!(ingress_events.try_recv().is_err());

    bus.shutdown().await;
    ingress.shutdown().await;
}

#[tokio::test]
async fn raw_or_leaked_single_item_downgrades_to_instant_cleanup() {
    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let composer_calls = Arc::new(AtomicUsize::new(0));
    let composer: Arc<dyn OutboundComposer> =
        Arc::new(StubComposer::ok("gpt-5.4-mini", Arc::clone(&composer_calls)));

    let bus = OutboundChatBus::spawn(
        Arc::clone(&history),
        Some(composer),
        OutboundBatchConfig {
            quiet_window_ms: 20,
            max_window_ms: 80,
            max_items: 6,
            compose_timeout_ms: 1000,
            instant_cleanup_raw_singles: true,
        },
    )
    .expect("spawn outbound bus");

    // 1. Even with a trusted guidance stamp, leaking `wi-3` fails validation and downgrades!
    bus.publish(
        OutboundItem::question("lookback_ai", "Should I steer wi-3 on hazy-chat?")
            .with_guidance_stamp(OutboundGuidanceStamp::CURRENT),
    )
    .await
    .unwrap();
    let deliveries = bus.flush_now().await;
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].mode, OutboundDeliveryMode::InstantCleanup);
    assert!(deliveries[0].telemetry.fast_path_downgraded);
    assert_eq!(
        deliveries[0].telemetry.downgrade_reason.as_deref(),
        Some("leaked_internal_token")
    );
    assert!(deliveries[0].widgets.is_empty());

    // 2. Uninstructed raw worker item defaults to InstantCleanup.
    bus.publish(
        OutboundItem::blocker(
            "worker:hazy-trade",
            "[hazy-trade/wi-4] ERROR auth 401; lease-ht-1 paused",
        )
        .with_project("hazy-trade"),
    )
    .await
    .unwrap();
    let raw_deliveries = bus.flush_now().await;
    assert_eq!(raw_deliveries.len(), 1);
    assert_eq!(raw_deliveries[0].mode, OutboundDeliveryMode::InstantCleanup);
    assert!(!raw_deliveries[0].telemetry.fast_path_downgraded);
    assert!(raw_deliveries[0].widgets.is_empty());
    assert_eq!(composer_calls.load(Ordering::SeqCst), 2);

    bus.shutdown().await;
}

#[tokio::test]
async fn verified_queue_receipt_groups_work_items_rejects_forged_anchors_and_dedups_updates() {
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
    let _ = reg
        .enqueue(&ProjectId::new("other"), NewWorkItem::new("Other 1", "Do 1"))
        .await
        .unwrap();
    let _ = reg
        .enqueue(&ProjectId::new("other"), NewWorkItem::new("Other 2", "Do 2"))
        .await
        .unwrap();
    let other_w3 = reg
        .enqueue(&ProjectId::new("other"), NewWorkItem::new("Other 3", "Do 3"))
        .await
        .unwrap();

    let composer_calls = Arc::new(AtomicUsize::new(0));
    let mut stub = StubComposer::ok("gpt-5.4-mini", Arc::clone(&composer_calls));
    stub.forge_anchor_id = Some("rcpt_forged".to_string());
    let composer: Arc<dyn OutboundComposer> = Arc::new(stub);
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
            instant_cleanup_raw_singles: true,
        },
    )
    .expect("spawn bus");

    // Publish two separate items for pulsecheck (wi-1 and wi-2) in the same batch -> folds into ONE receipt!
    bus.publish(
        OutboundItem::progress_report("project:pulsecheck", "Queued wi-1 on pulsecheck")
            .with_project("pulsecheck")
            .with_burst("b-1")
            .with_receipt_hint(StackReceiptHint {
                project_id: "pulsecheck".into(),
                work_ids: vec![w1.id.to_string()],
                action: ReceiptActionKind::Enqueued,
            }),
    )
    .await
    .unwrap();
    bus.publish(
        OutboundItem::progress_report("project:pulsecheck", "Queued wi-2 on pulsecheck")
            .with_project("pulsecheck")
            .with_burst("b-1")
            .with_receipt_hint(StackReceiptHint {
                project_id: "pulsecheck".into(),
                work_ids: vec![w2.id.to_string()],
                action: ReceiptActionKind::Enqueued,
            }),
    )
    .await
    .unwrap();

    let d1 = bus.flush_now().await;
    assert_eq!(d1.len(), 1);
    assert_eq!(d1[0].mode, OutboundDeliveryMode::Composed);
    assert_eq!(d1[0].widgets.len(), 1, "two internal work items must fold into 1 receipt");
    assert_eq!(d1[0].telemetry.anchors_rejected, 1, "forged anchor_id must be rejected fail-closed");

    let ChatWidget::ProjectQueueReceipt(ref r1) = d1[0].widgets[0];
    assert_eq!(r1.project_id, "pulsecheck");
    assert_eq!(r1.project_name, "Pulsecheck");
    assert_eq!(r1.status, QueueReceiptStatus::Queued);
    assert_eq!(r1.next_step, "Up next on the stack");
    assert!(!r1.understood.contains("wi-99"), "internal wi-N tokens must be scrubbed");

    // Cross-project mismatch: claiming other project's `wi-3` (not present on pulsecheck) must mint 0 anchors!
    bus.publish(
        OutboundItem::progress_report("project:pulsecheck", "Wrong work id")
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
    assert_eq!(d_cross.len(), 1);
    assert_eq!(d_cross[0].telemetry.anchors_offered, 0);
    assert!(d_cross[0].widgets.is_empty());

    // Nonexistent project hint must also mint 0 anchors (fail-closed).
    bus.publish(
        OutboundItem::progress_report("project:ghost", "Ghost project claim")
            .with_project("ghost")
            .with_receipt_hint(StackReceiptHint {
                project_id: "ghost".into(),
                work_ids: vec!["wi-1".into()],
                action: ReceiptActionKind::Enqueued,
            }),
    )
    .await
    .unwrap();
    let d_ghost = bus.flush_now().await;
    assert_eq!(d_ghost[0].telemetry.anchors_offered, 0);
    assert!(d_ghost[0].widgets.is_empty());

    // Exact repeat at same stack_revision -> anchor suppressed (0 widgets)!
    bus.publish(
        OutboundItem::progress_report("project:pulsecheck", "Repeat confirmation")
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

    // Amend wi-2 (increments stack_revision) -> anchor becomes `Updated` superseding r1!
    reg.amend_queued(
        &ProjectId::new("pulsecheck"),
        &w2.id,
        "Pretty-print --json",
        None,
    )
    .await
    .unwrap();
    bus.publish(
        OutboundItem::progress_report("project:pulsecheck", "Amended wi-2")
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
    let ChatWidget::ProjectQueueReceipt(ref r2) = d_upd[0].widgets[0];
    assert_eq!(r2.status, QueueReceiptStatus::Updated);
    assert_eq!(r2.supersedes_key.as_deref(), Some(r1.receipt_key.as_str()));

    bus.shutdown().await;
}

#[tokio::test]
async fn composer_timeout_falls_back_cleanly_with_verified_text_note_and_no_widgets() {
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

    let calls = Arc::new(AtomicUsize::new(0));
    let mut slow_stub = StubComposer::ok("gpt-5.4-mini", Arc::clone(&calls));
    slow_stub.delay_ms = 250;
    let composer: Arc<dyn OutboundComposer> = Arc::new(slow_stub);
    let verifier: Arc<dyn StackReceiptVerifier> = Arc::new(reg);

    let bus = OutboundChatBus::spawn_with_verifier(
        Arc::clone(&history),
        Some(composer),
        Some(verifier),
        OutboundBatchConfig {
            quiet_window_ms: 20,
            max_window_ms: 60,
            max_items: 6,
            compose_timeout_ms: 40,
            instant_cleanup_raw_singles: true,
        },
    )
    .expect("spawn bus");

    bus.publish(
        OutboundItem::question(
            "project:notes-cli",
            "Should I link an existing repo folder or create a scratch repo?",
        )
        .with_project("notes-cli")
        .with_requires_reply(true)
        .with_receipt_hint(StackReceiptHint {
            project_id: "notes-cli".into(),
            work_ids: vec![w1.id.to_string()],
            action: ReceiptActionKind::Enqueued,
        }),
    )
    .await
    .unwrap();

    let deliveries = bus.flush_now().await;
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].mode, OutboundDeliveryMode::TimeoutFallback);
    assert!(deliveries[0].fallback_used);
    assert!(deliveries[0].widgets.is_empty());
    assert!(
        deliveries[0]
            .content
            .contains("Should I link an existing repo folder")
    );
    assert!(
        deliveries[0]
            .content
            .contains("Notes CLI — Queued · waiting"),
        "timeout fallback should include honest app-verified plain-text status: {}",
        deliveries[0].content
    );

    bus.shutdown().await;
}

#[tokio::test]
async fn composer_failure_falls_back_to_delivering_all_original_items_intact() {
    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let composer_calls = Arc::new(AtomicUsize::new(0));
    let composer: Arc<dyn OutboundComposer> = Arc::new(StubComposer {
        model: Some("gpt-6.2-sol".into()),
        calls: Arc::clone(&composer_calls),
        fail_with: Some("upstream composer 503".into()),
        delay_ms: 0,
        emit_receipts: false,
        forge_anchor_id: None,
    });

    let bus = OutboundChatBus::spawn(
        Arc::clone(&history),
        Some(composer),
        OutboundBatchConfig {
            quiet_window_ms: 40,
            max_window_ms: 150,
            max_items: 6,
            compose_timeout_ms: 1000,
            instant_cleanup_raw_singles: true,
        },
    )
    .expect("spawn outbound bus");
    let mut bus_rx = bus.subscribe();

    bus.publish(
        OutboundItem::result("general_q", "Fact A: Rust workspace has 9 crates.")
            .with_lane("general"),
    )
    .await
    .unwrap();
    bus.publish(
        OutboundItem::question("worker:hazy-chat", "Ask B: Should we enable E2E key backup?")
            .with_project("hazy-chat"),
    )
    .await
    .unwrap();

    let mut saw_failed = false;
    let mut deliveries = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline && deliveries.len() < 2 {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(300), bus_rx.recv()).await {
            match ev {
                OutboundBusEvent::ComposeFailed { error, item_count, .. } => {
                    assert!(error.contains("503"));
                    assert_eq!(item_count, 2);
                    saw_failed = true;
                }
                OutboundBusEvent::BatchDelivered(d) => {
                    deliveries.push(d);
                }
                _ => {}
            }
        }
    }

    assert!(saw_failed, "expected ComposeFailed event");
    assert_eq!(deliveries.len(), 2, "expected both originals delivered intact");
    assert!(
        deliveries
            .iter()
            .all(|d| d.fallback_used && d.mode == OutboundDeliveryMode::FallbackOriginals)
    );
    assert_eq!(deliveries[0].content, "Fact A: Rust workspace has 9 crates.");
    assert_eq!(
        deliveries[1].content,
        "Ask B: Should we enable E2E key backup?"
    );

    bus.shutdown().await;
}
