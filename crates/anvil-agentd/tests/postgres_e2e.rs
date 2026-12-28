//! End-to-end PostgreSQL backend & SQLite -> PostgreSQL migration verification.
//!
//! Run against a live PostgreSQL 16 instance (e.g. a dedicated test DB):
//!   ANVIL_TEST_DATABASE_URL=postgres://anvil:pw@127.0.0.1:5432/anvil_test \
//!     cargo test -p anvil-agentd --test postgres_e2e -- --nocapture

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use anvil_agentd::client::DaemonClient;
use anvil_agentd::pg_migrate::{MigrateToPostgresOptions, run_sqlite_to_postgres_migration};
use anvil_agentd::{DaemonConfig, DaemonServer};
use anvil_messages::{HistoryStore, InboundMessage, PostgresHistoryStore, SqliteHistoryStore};
use anvil_projects::{
    HarnessKind, LeaseAccess, LeaseState, NewHarnessEvent, NewWorkItem, PostgresProjectStore,
    Project, ProjectId, ProjectStore, SqliteProjectStore, StackLease, WorkItemStatus, WorkerId,
};
use anvil_protocol::{
    DaemonEvent, FailoverPolicy, MeshProviderKind, NodeId, QuestionOptionDto, QuestionPromptDto,
    QuestionPromptSource, QuestionPromptStatus, StructuredQuestionDto,
};
use anvil_runtime::DaemonStore;
use chrono::Utc;
use serde_json::json;
use uuid::Uuid;

fn temp_dir(prefix: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "anvil-pg-e2e-{prefix}-{}",
        Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind port");
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    port
}

#[tokio::test]
async fn postgres_stores_and_sqlite_migration_roundtrip_end_to_end() {
    let Ok(db_url) = std::env::var("ANVIL_TEST_DATABASE_URL") else {
        eprintln!(
            "Skipping live PostgreSQL E2E test (set ANVIL_TEST_DATABASE_URL=postgres://... to run)."
        );
        return;
    };
    let db_url = db_url.trim().to_string();
    if db_url.is_empty() {
        return;
    }

    // 1. Seed a realistic local SQLite data_dir with messages, projects, work items, leases,
    //    harness events, daemon events, and an open question prompt.
    let data_dir = temp_dir("sqlite-source");
    {
        let sq_hist = SqliteHistoryStore::open(data_dir.join("messages.db")).unwrap();
        sq_hist
            .append(
                InboundMessage::user("Decided to migrate Anvil control plane to PostgreSQL 16")
                    .with_metadata("destination", json!("local_chat")),
            )
            .await
            .unwrap();
        sq_hist
            .register_chat_stack("chat-pg", Some("Postgres Migration"))
            .await
            .unwrap();
        sq_hist
            .append(
                InboundMessage::user("Confirm GIN tsvector archive search works cleanly")
                    .with_metadata("destination", json!("chat-pg")),
            )
            .await
            .unwrap();

        let sq_proj = SqliteProjectStore::open(data_dir.join("projects.db")).unwrap();
        let pid = ProjectId::new("wishlist");
        sq_proj
            .upsert_project(&Project::new(pid.clone(), "Wishlist"))
            .await
            .unwrap();
        let wi = sq_proj
            .enqueue_work(
                &pid,
                NewWorkItem {
                    title: "Ship archive flow".into(),
                    prompt: "Implement soft-delete for wishlist items".into(),
                    priority: 5,
                    agent_name: None,
                    origin: Some("user".into()),
                    required_harness: None,
                    required_model: None,
                    source_message_ids: vec!["msg-1".into()],
                    original_request: None,
                    creation_reason: None,
                    depends_on: Vec::new(),
                    delivery_kind: None,
                },
            )
            .await
            .unwrap();
        sq_proj
            .append_harness_event(NewHarnessEvent {
                project_id: pid.clone(),
                thread_id: "codex-wishlist".into(),
                worker_id: WorkerId::local(),
                harness_kind: HarnessKind::Codex,
                lease_id: None,
                stack_revision: 1,
                event_type: "turn_completed".into(),
                summary: format!("Completed {}", wi.id),
                raw_json: "{}".into(),
            })
            .await
            .unwrap();

        let sq_daemon = DaemonStore::open(data_dir.join("daemon.db")).unwrap();
        let nid = NodeId::new("node-leader");
        sq_daemon.save_election_state(42, Some(&nid)).unwrap();
        sq_daemon
            .append_event(
                42,
                &nid,
                DaemonEvent::BuilderTokenUsage {
                    project_id: "migration".into(),
                    thread_id: "thread".into(),
                    worker_id: "local".into(),
                    harness: "codex".into(),
                    model: "offline".into(),
                    input_tokens: 31,
                    output_tokens: 7,
                    cached_input_tokens: 10,
                },
            )
            .unwrap();
        let now = Utc::now();
        sq_daemon
            .upsert_question_prompt(
                &QuestionPromptDto {
                    prompt_id: "qprompt-pg-mig-1".into(),
                    source: QuestionPromptSource::AnvilAgent,
                    title: "Postgres migration check".into(),
                    summary: Some("Verify prompt migrates cleanly".into()),
                    project_id: Some("wishlist".into()),
                    harness: None,
                    worker_id: None,
                    thread_id: None,
                    destination: Some("local_chat".into()),
                    topic_key: Some("pg-mig".into()),
                    fingerprint: Some("fp-pg".into()),
                    superseded_by: None,
                    questions: vec![StructuredQuestionDto {
                        id: "q1".into(),
                        header: Some("Check".into()),
                        question: "Ready?".into(),
                        multi_select: false,
                        allow_other: true,
                        is_secret: false,
                        options: vec![QuestionOptionDto {
                            label: "Yes".into(),
                            description: Some("Proceed".into()),
                            recommended: true,
                        }],
                    }],
                    status: QuestionPromptStatus::Pending,
                    answers: Vec::new(),
                    resolved_by: None,
                    created_at: now,
                    resolved_at: None,
                    origin_voice_call_id: None,
                    origin_voice_excerpt: None,
                    product_spec_change: None,
                },
                None,
            )
            .unwrap();
    }

    // 2. Run the 42-table verified migration into PostgreSQL.
    let report = run_sqlite_to_postgres_migration(MigrateToPostgresOptions {
        data_dir: data_dir.clone(),
        database_url: db_url.clone(),
        truncate_first: true,
        batch_size: 100,
        allow_live: true,
    })
    .await
    .expect("SQLite -> PostgreSQL migration must succeed and verify all 42 tables");
    assert_eq!(report.tables.len(), 42);
    assert_eq!(report.total_sqlite_rows, report.total_postgres_rows);
    assert!(report.total_postgres_rows >= 8);

    // 3. Verify PostgresHistoryStore FTS search + sequence continuation after migration.
    let pg_hist = PostgresHistoryStore::connect(&db_url).await.unwrap();
    let hits = pg_hist
        .search_archive("tsvector archive", None, Some("local_chat"), 10)
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].destination, "chat-pg");
    let appended = pg_hist
        .append(
            InboundMessage::user("Post-migration message")
                .with_metadata("destination", json!("local_chat")),
        )
        .await
        .unwrap();
    assert!(appended.seq >= 3, "identity sequence must advance past imported rows");

    // 4. Verify PostgresProjectStore transactional enqueue, activate, lease conflict, and settle.
    let pg_proj = PostgresProjectStore::connect(&db_url).await.unwrap();
    let pid = ProjectId::new("wishlist");
    let active = pg_proj.activate_next_work(&pid).await.unwrap().expect("activate wi-1");
    assert_eq!(active.id.as_str(), "wi-1");
    let now = Utc::now();
    let lease = StackLease {
        lease_id: "lease-pg-1".into(),
        project_id: pid.clone(),
        thread_id: "thread-pg-1".into(),
        worker_id: WorkerId::local(),
        harness_kind: HarnessKind::Codex,
        stack_revision: 2,
        claimed_work_ids: vec![active.id.clone()],
        state: LeaseState::Active,
        negotiation_round: 0,
        baseline_git_head: None,
        note: None,
        role: None,
        owned_paths: Vec::new(),
        worktree_path: None,
        access: LeaseAccess::ReadWrite,
        skills: Vec::new(),
        context_policy: Default::default(),
        created_at: now,
        updated_at: now,
    };
    pg_proj.upsert_lease(&lease).await.unwrap();
    let (settled, closed_lease) = pg_proj
        .settle_work_for_lease(
            &pid,
            "lease-pg-1",
            Some("thread-pg-1"),
            &[active.id.clone()],
            WorkItemStatus::Completed,
            Some("Verified on Postgres"),
            Some(LeaseState::Settled),
        )
        .await
        .unwrap();
    assert_eq!(settled.len(), 1);
    assert_eq!(settled[0].status, WorkItemStatus::Completed);
    assert_eq!(closed_lease.state, LeaseState::Settled);

    // 5. Verify concurrent DaemonStore::open_postgres event appends produce gapless monotonic seqs.
    let pg_daemon = DaemonStore::open_postgres(&db_url).unwrap();
    assert_eq!(
        pg_daemon.query_project_usage_summary(2).unwrap()["migration"],
        (1, 38)
    );
    let (term, voted) = pg_daemon.load_election_state().unwrap();
    assert_eq!(term, 42);
    assert_eq!(voted.as_ref().map(|n| n.as_str()), Some("node-leader"));
    let mut handles = Vec::new();
    for _ in 0..8 {
        let store = pg_daemon.clone();
        handles.push(std::thread::spawn(move || {
            for _ in 0..5 {
                store
                    .append_event(42, &NodeId::new("node-leader"), DaemonEvent::ProfilesCatalogChanged)
                    .unwrap();
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(pg_daemon.count_events().unwrap(), 41);
    assert_eq!(pg_daemon.head_cursor().unwrap().seq, 41);

    // 6. Boot a live DaemonServer against PostgreSQL and verify migrated projects & prompts via RPC!
    let port = free_port();
    let token = format!("pg-e2e-{}", Uuid::new_v4().simple());
    let server_dir = temp_dir("pg-daemon");
    let cfg = DaemonConfig {
        data_dir: Some(server_dir.clone()),
        database_url: Some(db_url.clone()),
        socket_path: Some(server_dir.join("daemon.sock")),
        http_bind: Some(SocketAddr::from(([127, 0, 0, 1], port))),
        advertise_addr: Some(format!("http://127.0.0.1:{port}")),
        node_id: Some("node-pg-leader".into()),
        node_label: Some("pg-leader".into()),
        mesh_provider: MeshProviderKind::Static,
        failover_policy: FailoverPolicy::Auto,
        cluster_token: Some(token.clone()),
        admin_token: Some(token.clone()),
        allow_unauthenticated_loopback: true,
        checkpoint_interval_secs: 0,
        enable_live_llm: false,
        ..DaemonConfig::default()
    };
    let server = DaemonServer::start(cfg).await.expect("start daemon on postgres");
    assert!(server.runtime.is_postgres());

    let client = DaemonClient::remote(format!("http://127.0.0.1:{port}"), Some(token));
    let projects = client.list_projects().await.unwrap();
    assert!(projects.iter().any(|p| p.project_id == "wishlist"));
    let prompts = client
        .list_question_prompts(Some("local_chat".into()), false)
        .await
        .unwrap();
    assert!(prompts.iter().any(|q| q.prompt_id == "qprompt-pg-mig-1"));

    server.shutdown().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let _ = std::fs::remove_dir_all(&data_dir);
    let _ = std::fs::remove_dir_all(&server_dir);
}

#[tokio::test]
async fn phase3_postgres_h1_h2_h3_m4_fault_rollback_pairing_race_lock_order_and_migrate_parity() {
    let Ok(db_url) = std::env::var("ANVIL_TEST_DATABASE_URL") else {
        eprintln!(
            "Skipping Phase 3 PostgreSQL E2E test (set ANVIL_TEST_DATABASE_URL=postgres://... to run)."
        );
        return;
    };
    let db_url = db_url.trim().to_string();
    if db_url.is_empty() {
        return;
    }

    // 0. Ensure clean initialized schema and verify M4 42-table schema parity.
    let pg_pool = anvil_messages::store::postgres::build_pg_pool(&db_url, 16).unwrap();
    let _pg_hist = PostgresHistoryStore::from_pool(pg_pool.clone()).await.unwrap();
    let pg_proj = PostgresProjectStore::from_pool(pg_pool.clone()).await.unwrap();
    let pg_daemon = DaemonStore::open_postgres(&db_url).unwrap();
    anvil_agentd::pg_migrate::verify_postgres_schema_parity(&pg_pool)
        .await
        .expect("M4: all 42 tables & columns must exist in PostgreSQL");

    // 1. H2: Concurrent claim_pairing_code race on PostgreSQL -> exact 1 winner, N-1 rejected!
    let code = pg_daemon
        .create_pairing_code(
            "pg-racer".into(),
            anvil_protocol::ClientSurface::Mobile,
            300,
            None,
        )
        .unwrap();
    let threads = 12usize;
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(threads));
    let mut handles = Vec::with_capacity(threads);
    for i in 0..threads {
        let st = pg_daemon.clone();
        let b = std::sync::Arc::clone(&barrier);
        let c = code.code.clone();
        handles.push(std::thread::spawn(move || {
            b.wait();
            st.claim_pairing_code(&c, Some(format!("pg-racer-{i}")), None)
        }));
    }
    let mut winners = 0usize;
    for h in handles {
        match h.join().unwrap() {
            Ok(_) => winners += 1,
            Err(anvil_runtime::RuntimeError::Unauthorized(_))
            | Err(anvil_runtime::RuntimeError::RateLimited(_)) => {}
            Err(other) => panic!("unexpected Postgres claim_pairing_code error: {other:?}"),
        }
    }
    assert_eq!(
        winners, 1,
        "H2: exactly ONE concurrent claim_pairing_code must succeed on PostgreSQL"
    );

    // 2. H3: Concurrent update_work_item + settle_work_for_lease stress test -> ZERO 40P01 deadlocks!
    let pid = ProjectId::new(format!("pg-lock-order-{}", &Uuid::new_v4().simple().to_string()[..8]));
    pg_proj
        .upsert_project(&Project::new(pid.clone(), "PG Lock Order"))
        .await
        .unwrap();
    for round in 0..15u32 {
        let wi = pg_proj
            .enqueue_work(
                &pid,
                NewWorkItem {
                    title: format!("Lock order task {round}"),
                    prompt: "Verify canonical lock order".into(),
                    priority: 5,
                    agent_name: None,
                    origin: Some("user".into()),
                    required_harness: None,
                    required_model: None,
                    source_message_ids: Vec::new(),
                    original_request: None,
                    creation_reason: None,
                    depends_on: Vec::new(),
                    delivery_kind: None,
                },
            )
            .await
            .unwrap();
        let active = pg_proj.activate_next_work(&pid).await.unwrap().expect("active");
        let now = Utc::now();
        let lease_id = format!("lease-h3-{round}");
        let thread_id = format!("thr-h3-{round}");
        pg_proj
            .upsert_lease(&StackLease {
                lease_id: lease_id.clone(),
                project_id: pid.clone(),
                thread_id: thread_id.clone(),
                worker_id: WorkerId::local(),
                harness_kind: HarnessKind::Codex,
                stack_revision: 1,
                claimed_work_ids: vec![active.id.clone()],
                state: LeaseState::Active,
                negotiation_round: 0,
                baseline_git_head: None,
                note: None,
                role: None,
                owned_paths: Vec::new(),
                worktree_path: None,
                access: LeaseAccess::ReadWrite,
                skills: Vec::new(),
                context_policy: Default::default(),
                created_at: now,
                updated_at: now,
            })
            .await
            .unwrap();

        let p1 = pg_proj.clone();
        let p2 = pg_proj.clone();
        let mut updated_wi = wi.clone();
        updated_wi.progress_note = Some(format!("progress-{round}"));
        updated_wi.updated_at = Utc::now();
        let pid_c = pid.clone();
        let wid_c = active.id.clone();

        let (r_upd, r_settle) = tokio::join!(
            async move { p1.update_work_item(&updated_wi).await },
            async move {
                p2.settle_work_for_lease(
                    &pid_c,
                    &lease_id,
                    Some(&thread_id),
                    &[wid_c],
                    WorkItemStatus::Completed,
                    Some("settled"),
                    Some(LeaseState::Settled),
                )
                .await
            }
        );
        if let Err(err) = &r_upd {
            assert!(
                !err.to_string().contains("40P01") && !err.to_string().to_ascii_lowercase().contains("deadlock"),
                "H3: update_work_item hit Postgres deadlock: {err}"
            );
        }
        r_settle.expect("H3: settle_work_for_lease must succeed without deadlock");
    }

    // 3. H1: Fault-injected replace_runtime_state_locked on PostgreSQL -> atomic rollback across
    //    history + projects + daemon tables AND restarted ingress/background loops!
    let port = free_port();
    let token = format!("pg-h1-{}", Uuid::new_v4().simple());
    let server_dir = temp_dir("pg-h1-daemon");
    let cfg = DaemonConfig {
        data_dir: Some(server_dir.clone()),
        database_url: Some(db_url.clone()),
        socket_path: Some(server_dir.join("daemon.sock")),
        http_bind: Some(SocketAddr::from(([127, 0, 0, 1], port))),
        advertise_addr: Some(format!("http://127.0.0.1:{port}")),
        node_id: Some("node-pg-h1".into()),
        node_label: Some("pg-h1".into()),
        mesh_provider: MeshProviderKind::Static,
        failover_policy: FailoverPolicy::Auto,
        cluster_token: Some(token.clone()),
        admin_token: Some(token.clone()),
        allow_unauthenticated_loopback: true,
        checkpoint_interval_secs: 0,
        enable_live_llm: false,
        ..DaemonConfig::default()
    };
    let server = DaemonServer::start(cfg).await.expect("start pg daemon for H1");
    let client = DaemonClient::remote(format!("http://127.0.0.1:{port}"), Some(token));

    client
        .call(
            anvil_protocol::ClientRequest::RegisterProject {
                id: "pg-snap-v1".into(),
                name: Some("PG Snap V1".into()),
                summary: Some("Baseline".into()),
                aliases: vec![],
            },
            None,
        )
        .await
        .unwrap();
    let snap = server
        .runtime
        .capture_snapshot(Some("pg-snap-v1".into()), None, vec![])
        .await
        .expect("capture pg snap");

    client
        .call(
            anvil_protocol::ClientRequest::RegisterProject {
                id: "pg-snap-v2-must-survive".into(),
                name: Some("PG Snap V2".into()),
                summary: Some("Must survive failed PG replace".into()),
                aliases: vec![],
            },
            None,
        )
        .await
        .unwrap();

    for stage in ["after_projects", "before_commit"] {
        unsafe {
            std::env::set_var("ANVIL_TEST_FAIL_REPLACE_AT_STAGE", stage);
        }
        let err = server
            .runtime
            .restore_snapshot(&snap.id, false)
            .await
            .unwrap_err();
        unsafe {
            std::env::remove_var("ANVIL_TEST_FAIL_REPLACE_AT_STAGE");
        }
        assert!(
            err.to_string().contains(stage),
            "H1: expected injected fault '{stage}', got: {err}"
        );
        let projects = client.list_projects().await.unwrap();
        assert!(
            projects.iter().any(|p| p.project_id == "pg-snap-v2-must-survive"),
            "H1 ({stage}): Postgres transaction must roll back completely preserving pg-snap-v2-must-survive"
        );
        let send_resp = client
            .call(
                anvil_protocol::ClientRequest::SendMessage {
                    sender: Some("phase3-pg-test".into()),
                    content: format!("alive after pg rollback at {stage}"),
                    destination: Some("local_chat".into()),
                    source_surface: Some(anvil_protocol::ClientSurface::Cli),
                    target_worker: None,
                    reply_context: None,
                },
                None,
            )
            .await
            .unwrap();
        assert!(
            matches!(send_resp, anvil_protocol::DaemonWireFrame::Response { ok: true, .. }),
            "H1 ({stage}): ingress & loops must restart cleanly after Postgres rollback; got {send_resp:?}"
        );
    }

    server.shutdown().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let _ = std::fs::remove_dir_all(&server_dir);
}
