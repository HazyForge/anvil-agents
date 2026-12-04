use std::sync::Arc;
use std::time::Duration;

use anvil_messages::{
    BurstConfig, FlushReason, HistoryStore, InMemoryHistoryStore, InboundMessage, IngressEvent,
    MessageError, MessageIngress, Sender,
};
#[cfg(feature = "sqlite")]
use anvil_messages::SqliteHistoryStore;
use chrono::Utc;
use serde_json::json;

/// Shared conformance suite every [`HistoryStore`] adapter must satisfy identically.
async fn run_history_store_conformance(store: Arc<dyn HistoryStore>) {
    assert_eq!(store.count().await.unwrap(), 0);
    assert!(store.recent(10).await.unwrap().is_empty());

    // Identical timestamp (0.0s apart, as observed in real Desktop bursts) still gets strict monotonic seq.
    let same_ts = Utc::now();
    let m1 = InboundMessage::user(
        "redesign the hazy chat to basically look like discord with the server room, with the canon style for hazy forge",
    )
    .with_timestamp(same_ts)
    .with_metadata("surface", json!("codex_desktop"));
    let m2 = InboundMessage::user(
        "Maybe we use not flutter for the windows app ? or something like rust gpu",
    )
    .with_timestamp(same_ts)
    .with_metadata("surface", json!("codex_desktop"));
    let m3 = InboundMessage::new(Sender::Assistant, "Got it — exploring GPUI options.")
        .with_metadata("surface", json!("system"));

    let s1 = store.append(m1.clone()).await.unwrap();
    let s2 = store.append(m2.clone()).await.unwrap();
    let s3 = store.append(m3.clone()).await.unwrap();

    assert_eq!((s1.seq, s2.seq, s3.seq), (1, 2, 3));
    assert_eq!(store.count().await.unwrap(), 3);

    // Duplicate ID rejected cleanly.
    let dup = store.append(m1.clone()).await;
    assert!(matches!(dup, Err(MessageError::Store(_))));

    // Exact lookup + verbatim content & metadata preservation.
    let fetched = store.get(&s1.id).await.unwrap().expect("m1 stored");
    assert_eq!(fetched.content, m1.content);
    assert_eq!(fetched.metadata.get("surface"), Some(&json!("codex_desktop")));

    // `recent(2)` returns oldest -> newest ([s2, s3]).
    let tail = store.recent(2).await.unwrap();
    assert_eq!(tail.len(), 2);
    assert_eq!(tail[0].seq, 2);
    assert_eq!(tail[1].seq, 3);
    assert_eq!(tail[1].sender, Sender::Assistant);

    // `range_after(1, 10)` paginates strictly after seq 1.
    let after = store.range_after(1, 10).await.unwrap();
    assert_eq!(after.len(), 2);
    assert_eq!(after[0].seq, 2);
    assert_eq!(after[1].seq, 3);
}

#[tokio::test]
async fn conformance_in_memory_history_store() {
    run_history_store_conformance(Arc::new(InMemoryHistoryStore::new())).await;
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn conformance_sqlite_history_store_and_cold_restart_durability() {
    let dir = std::env::temp_dir().join(format!(
        "anvil-messages-sqlite-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let db_path = dir.join("history.db");

    {
        let store = Arc::new(SqliteHistoryStore::open(&db_path).unwrap());
        run_history_store_conformance(store).await;
    }

    // Reopen from disk to prove cold-restart durability and monotonic seq continuation.
    let reopened = SqliteHistoryStore::open(&db_path).unwrap();
    assert_eq!(reopened.count().await.unwrap(), 3);
    let s4 = reopened
        .append(InboundMessage::user("I meant *").with_metadata("surface", json!("ios_remote")))
        .await
        .unwrap();
    assert_eq!(s4.seq, 4);
    assert_eq!(s4.content, "I meant *");
    assert_eq!(s4.metadata.get("surface"), Some(&json!("ios_remote")));

    let _ = std::fs::remove_dir_all(&dir);
}

/// S1.1 — Coalesce rapid refinement burst into one crate while storing both raw messages immediately.
#[tokio::test(start_paused = true)]
async fn s1_1_coalesce_rapid_refinement_burst_into_one_crate() {
    let store: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let cfg = BurstConfig {
        quiet_window: Duration::from_millis(500),
        max_window: Duration::from_millis(2500),
        max_messages: 16,
    };
    let (ingress, mut burst_rx) = MessageIngress::spawn(Arc::clone(&store), cfg).unwrap();
    let mut events = ingress.subscribe();

    let s1 = ingress
        .ingest_user("redesign the hazy chat to basically look like discord with the server room, with the canon style for hazy forge")
        .await
        .unwrap();
    // Persisted immediately at t = 0ms before burst flushes!
    assert_eq!(store.count().await.unwrap(), 1);
    assert!(burst_rx.try_recv().is_err());

    tokio::time::advance(Duration::from_millis(200)).await;
    let s2 = ingress
        .ingest_user("Maybe we use not flutter for the windows app ? or something like rust gpu")
        .await
        .unwrap();
    assert_eq!(store.count().await.unwrap(), 2);

    // At t = 550ms (only 350ms since m2), quiet window was reset by m2 — still buffered!
    tokio::time::advance(Duration::from_millis(350)).await;
    tokio::task::yield_now().await;
    assert!(burst_rx.try_recv().is_err());

    // Advance remaining 150ms (t = 700ms = 500ms after m2) -> burst flushes once with both messages.
    tokio::time::advance(Duration::from_millis(160)).await;
    let burst = burst_rx.recv().await.expect("burst should flush");

    assert_eq!(burst.flush_reason, FlushReason::QuietWindow);
    assert_eq!(burst.len(), 2);
    assert_eq!(burst.message_ids(), vec![s1.id, s2.id]);
    assert_eq!(burst.seq_range(), Some((1, 2)));
    assert!(burst.coalesced_text().contains("redesign the hazy chat"));
    assert!(burst.coalesced_text().contains("rust gpu"));

    // Verify event ordering: Stored(m1), Stored(m2), BurstFlushed.
    assert!(matches!(
        events.recv().await.unwrap(),
        IngressEvent::MessageStored { message } if message.seq == 1
    ));
    assert!(matches!(
        events.recv().await.unwrap(),
        IngressEvent::MessageStored { message } if message.seq == 2
    ));
    assert!(matches!(
        events.recv().await.unwrap(),
        IngressEvent::BurstFlushed { burst } if burst.len() == 2
    ));
}

/// S1.2 — Self-correction inside one burst (`script` -> `skill`) preserves both verbatim turns in order.
#[tokio::test(start_paused = true)]
async fn s1_2_self_correction_inside_burst_preserves_ordered_verbatim_messages() {
    let store: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let (ingress, mut burst_rx) =
        MessageIngress::spawn(Arc::clone(&store), BurstConfig::default()).unwrap();

    ingress
        .ingest_user("could you actually make it into a script for this repo to run ?")
        .await
        .unwrap();
    tokio::time::advance(Duration::from_millis(250)).await;
    ingress.ingest_user("I guess more like a skill").await.unwrap();

    tokio::time::advance(Duration::from_millis(550)).await;
    let burst = burst_rx.recv().await.unwrap();

    assert_eq!(burst.len(), 2);
    assert_eq!(
        burst.messages[0].content,
        "could you actually make it into a script for this repo to run ?"
    );
    assert_eq!(burst.messages[1].content, "I guess more like a skill");
    assert_eq!(store.recent(10).await.unwrap().len(), 2);
}

/// S1.3 — Continuous rapid typing hits `max_window` without starving flush, then starts a fresh burst.
#[tokio::test(start_paused = true)]
async fn s1_3_max_window_caps_continuous_typing_and_max_messages_flushes_immediately() {
    let store: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let cfg = BurstConfig {
        quiet_window: Duration::from_millis(500),
        max_window: Duration::from_millis(1500),
        max_messages: 16,
    };
    let (ingress, mut burst_rx) = MessageIngress::spawn(Arc::clone(&store), cfg).unwrap();

    // Send 6 messages spaced 300ms apart (t = 0, 300, 600, 900, 1200, 1500).
    for i in 1..=5 {
        ingress.ingest_user(format!("thought {i}")).await.unwrap();
        if i < 5 {
            tokio::time::advance(Duration::from_millis(300)).await;
        }
    }
    // At t = 1200ms (5 messages), advance 310ms -> hits max_window (1500ms) even though quiet_window hasn't elapsed!
    tokio::time::advance(Duration::from_millis(310)).await;
    let first_burst = burst_rx.recv().await.expect("max_window flush");
    assert_eq!(first_burst.flush_reason, FlushReason::MaxWindow);
    assert_eq!(first_burst.len(), 5);

    // Message 6 starts a fresh burst crate and flushes on quiet_window.
    ingress.ingest_user("thought 6").await.unwrap();
    tokio::time::advance(Duration::from_millis(510)).await;
    let second_burst = burst_rx.recv().await.expect("quiet_window flush");
    assert_eq!(second_burst.flush_reason, FlushReason::QuietWindow);
    assert_eq!(second_burst.len(), 1);
    assert_eq!(second_burst.messages[0].seq, 6);

    // Also test `max_messages` cap flushes immediately with `FlushReason::MaxMessages`.
    let cap_store: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let (cap_ingress, mut cap_rx) = MessageIngress::spawn(
        cap_store,
        BurstConfig {
            quiet_window: Duration::from_secs(10),
            max_window: Duration::from_secs(30),
            max_messages: 2,
        },
    )
    .unwrap();
    cap_ingress.ingest_user("one").await.unwrap();
    cap_ingress.ingest_user("two").await.unwrap();
    let capped = cap_rx.recv().await.expect("max_messages flush");
    assert_eq!(capped.flush_reason, FlushReason::MaxMessages);
    assert_eq!(capped.len(), 2);
}

/// S1.4 — Manual flush, graceful shutdown drain, and crash-before-flush durability on disk.
#[cfg(feature = "sqlite")]
#[tokio::test(start_paused = true)]
async fn s1_4_manual_flush_shutdown_and_crash_before_flush_durability() {
    let dir = std::env::temp_dir().join(format!(
        "anvil-messages-s14-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let db_path = dir.join("anvil.db");

    {
        let store: Arc<dyn HistoryStore> = Arc::new(SqliteHistoryStore::open(&db_path).unwrap());
        let (ingress, mut burst_rx) = MessageIngress::spawn(
            Arc::clone(&store),
            BurstConfig {
                quiet_window: Duration::from_secs(60),
                max_window: Duration::from_secs(120),
                max_messages: 16,
            },
        )
        .unwrap();

        // Manual flush emits immediately with `ManualFlush`.
        ingress
            .ingest_user("I dont mean about the alerts from prometheuse I mean custom when My sites are down")
            .await
            .unwrap();
        let flushed = ingress.flush_now().await.expect("manual flush");
        assert_eq!(flushed.flush_reason, FlushReason::ManualFlush);
        let received = burst_rx.recv().await.unwrap();
        assert_eq!(received.id, flushed.id);

        // Buffer a second message and simulate abrupt exit before quiet_window fires:
        // it must ALREADY be durable in SQLite on disk!
        ingress
            .ingest_user("then add to docs how it was done")
            .await
            .unwrap();
        let drained = ingress.shutdown().await.expect("shutdown drain");
        assert_eq!(drained.flush_reason, FlushReason::Shutdown);
        assert_eq!(drained.len(), 1);
    }

    // Reopen SQLite from disk: both raw messages are durably persisted.
    let reopened = SqliteHistoryStore::open(&db_path).unwrap();
    let all = reopened.recent(10).await.unwrap();
    assert_eq!(all.len(), 2);
    assert!(all[0].content.contains("prometheuse"));
    assert_eq!(all[1].content, "then add to docs how it was done");

    let _ = std::fs::remove_dir_all(&dir);
}

/// S1.5 — Self-resolved chatter & typo corrections stay verbatim; whitespace-only input is rejected.
#[tokio::test(start_paused = true)]
async fn s1_5_self_resolved_chatter_preserved_and_invalid_inputs_rejected() {
    let store: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let (ingress, mut burst_rx) =
        MessageIngress::spawn(Arc::clone(&store), BurstConfig::default()).unwrap();

    // Whitespace-only input rejected cleanly before touching storage.
    let bad = ingress.ingest_user("   \n\t  ").await;
    assert!(matches!(bad, Err(MessageError::InvalidInput(_))));
    assert_eq!(store.count().await.unwrap(), 0);

    // Self-resolved chatter coalesced verbatim for downstream categorizer/fluff bin.
    ingress
        .ingest_user("I at least hope they're temporary")
        .await
        .unwrap();
    tokio::time::advance(Duration::from_millis(180)).await;
    ingress.ingest_user("Uh it it's fine then").await.unwrap();

    tokio::time::advance(Duration::from_millis(520)).await;
    let burst = burst_rx.recv().await.unwrap();
    assert_eq!(burst.len(), 2);
    assert_eq!(burst.messages[0].content, "I at least hope they're temporary");
    assert_eq!(burst.messages[1].content, "Uh it it's fine then");

    // Invalid BurstConfig rejected cleanly.
    let err_zero = BurstConfig {
        max_messages: 0,
        ..BurstConfig::default()
    }
    .validate();
    assert!(matches!(err_zero, Err(MessageError::InvalidConfig(_))));

    let err_window = BurstConfig {
        quiet_window: Duration::from_secs(5),
        max_window: Duration::from_secs(1),
        max_messages: 4,
    }
    .validate();
    assert!(matches!(err_window, Err(MessageError::InvalidConfig(_))));
}
