use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anvil_categorizer::{
    CategorizerError, OutboundBatchConfig, OutboundBusEvent, OutboundChatBus, OutboundComposer,
    OutboundDeliveryMode, OutboundItem, OutboundPublisher, Result, SpeakerOutput,
};
use anvil_messages::{BurstConfig, HistoryStore, InMemoryHistoryStore, MessageIngress, Sender, StoredMessage};
use async_trait::async_trait;

struct StubComposer {
    model: Option<String>,
    calls: Arc<AtomicUsize>,
    fail_with: Option<String>,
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
}

#[tokio::test]
async fn single_item_passthrough_delivers_unchanged_with_zero_composer_calls_and_no_input_feedback()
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
    let composer: Arc<dyn OutboundComposer> = Arc::new(StubComposer {
        model: Some("gpt-6.2-sol".into()),
        calls: Arc::clone(&composer_calls),
        fail_with: None,
    });

    let bus = OutboundChatBus::spawn(
        Arc::clone(&history),
        Some(composer),
        OutboundBatchConfig {
            quiet_window_ms: 40,
            max_window_ms: 120,
            max_items: 6,
        },
    )
    .expect("spawn outbound bus");
    let mut bus_rx = bus.subscribe();

    let publisher: Arc<dyn OutboundPublisher> = Arc::new(bus.clone());
    publisher
        .publish(
            OutboundItem::progress_report(
                "worker:scout",
                "Scout scraper parsed 142 leads and is ready to rank them.",
            )
            .with_project("scout")
            .with_work("wi-1"),
        )
        .await
        .expect("publish single item");

    // Wait for bounded quiet window to auto-deliver without manual flush.
    let mut saw_queued = false;
    let mut delivered = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ev)) =
            tokio::time::timeout(Duration::from_millis(300), bus_rx.recv()).await
        {
            match ev {
                OutboundBusEvent::ItemQueued { pending_count, .. } => {
                    assert_eq!(pending_count, 1);
                    saw_queued = true;
                }
                OutboundBusEvent::ComposeStarted { .. } => {
                    panic!("single-item passthrough must NOT invoke the composer LLM!");
                }
                OutboundBusEvent::BatchDelivered(d) => {
                    delivered = Some(d);
                    break;
                }
                _ => {}
            }
        }
    }

    assert!(saw_queued, "expected ItemQueued event on shared bus");
    let d = delivered.expect("expected passthrough delivery");
    assert_eq!(d.mode, OutboundDeliveryMode::Passthrough);
    assert!(!d.composed);
    assert!(!d.fallback_used);
    assert_eq!(d.model, None);
    assert_eq!(
        d.content,
        "Scout scraper parsed 142 leads and is ready to rank them."
    );
    assert_eq!(
        composer_calls.load(Ordering::SeqCst),
        0,
        "composer must never be called for 1 item"
    );

    // Verify delivered output landed in local Chat HistoryStore (Sender::Assistant)...
    let stored = history.recent(10).await.expect("history recent");
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].sender, Sender::Assistant);
    assert_eq!(stored[0].content, d.content);

    // ...and NEVER fed back into MessageIngress / BurstBuffer!
    tokio::time::sleep(Duration::from_millis(90)).await;
    assert!(
        burst_rx.try_recv().is_err(),
        "delivered outbound message must NEVER enter input burst pipeline"
    );
    assert!(
        ingress_events.try_recv().is_err(),
        "delivered outbound message must NEVER emit ingress events"
    );

    bus.shutdown().await;
    ingress.shutdown().await;
}

#[tokio::test]
async fn multiple_compatible_items_across_components_compose_with_single_llm_call() {
    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let composer_calls = Arc::new(AtomicUsize::new(0));
    let composer: Arc<dyn OutboundComposer> = Arc::new(StubComposer {
        model: Some("gpt-6.2-sol".into()),
        calls: Arc::clone(&composer_calls),
        fail_with: None,
    });

    let bus = OutboundChatBus::spawn(
        Arc::clone(&history),
        Some(composer),
        OutboundBatchConfig {
            quiet_window_ms: 60,
            max_window_ms: 220,
            max_items: 6,
        },
    )
    .expect("spawn outbound bus");
    let mut bus_rx = bus.subscribe();

    // Publish two compatible items from DIFFERENT components within the short batching window.
    bus.publish(
        OutboundItem::progress_report("worker:scout", "Facebook comment runner passed preflight check on wi-1.")
            .with_project("scout")
            .with_work("wi-1"),
    )
    .await
    .expect("publish scout progress");
    bus.publish(
        OutboundItem::blocker(
            "worker:hazy-trade",
            "Binance testnet API key expired — should I refresh credentials or switch to replay mode?",
        )
        .with_project("hazy-trade"),
    )
    .await
    .expect("publish hazy-trade blocker");

    let mut saw_compose_started = false;
    let mut saw_compose_completed = false;
    let mut delivered = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ev)) =
            tokio::time::timeout(Duration::from_millis(300), bus_rx.recv()).await
        {
            match ev {
                OutboundBusEvent::ComposeStarted { model, items, .. } => {
                    assert_eq!(model.as_deref(), Some("gpt-6.2-sol"));
                    assert_eq!(items.len(), 2);
                    saw_compose_started = true;
                }
                OutboundBusEvent::ComposeCompleted {
                    model,
                    item_count,
                    output_tokens,
                    ..
                } => {
                    assert_eq!(model.as_deref(), Some("gpt-6.2-sol"));
                    assert_eq!(item_count, 2);
                    assert_eq!(output_tokens, 64);
                    saw_compose_completed = true;
                }
                OutboundBusEvent::BatchDelivered(d) => {
                    delivered = Some(d);
                    break;
                }
                _ => {}
            }
        }
    }

    assert!(saw_compose_started);
    assert!(saw_compose_completed);
    let d = delivered.expect("expected composed delivery");
    assert_eq!(d.mode, OutboundDeliveryMode::Composed);
    assert!(d.composed);
    assert!(!d.fallback_used);
    assert_eq!(d.model.as_deref(), Some("gpt-6.2-sol"));
    assert_eq!(d.items.len(), 2);
    assert!(d.content.contains("worker:scout"));
    assert!(d.content.contains("worker:hazy-trade"));
    assert_eq!(
        composer_calls.load(Ordering::SeqCst),
        1,
        "must group compatible items into exactly ONE LLM call"
    );

    let stored = history.recent(10).await.expect("history recent");
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].sender, Sender::Assistant);
    assert_eq!(stored[0].content, d.content);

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
    });

    let bus = OutboundChatBus::spawn(
        Arc::clone(&history),
        Some(composer),
        OutboundBatchConfig {
            quiet_window_ms: 40,
            max_window_ms: 150,
            max_items: 6,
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
        if let Ok(Ok(ev)) =
            tokio::time::timeout(Duration::from_millis(300), bus_rx.recv()).await
        {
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
    assert!(deliveries.iter().all(|d| d.fallback_used && d.mode == OutboundDeliveryMode::FallbackOriginals));
    assert_eq!(deliveries[0].content, "Fact A: Rust workspace has 9 crates.");
    assert_eq!(
        deliveries[1].content,
        "Ask B: Should we enable E2E key backup?"
    );

    let stored = history.recent(10).await.unwrap();
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[0].content, "Fact A: Rust workspace has 9 crates.");
    assert_eq!(stored[1].content, "Ask B: Should we enable E2E key backup?");

    bus.shutdown().await;
}
