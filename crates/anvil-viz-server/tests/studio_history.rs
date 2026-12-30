use std::net::SocketAddr;

use anvil_agentd::{DaemonClient, DaemonConfig, DaemonServer, RunningDaemon};
use anvil_projects::{NewWorkItem, Project, ProjectId, WorkItemId, WorkItemStatus};
use anvil_protocol::{DaemonEvent, ExecutionSpanDto, GoalDispatchDto, MeshProviderKind};
use anvil_viz_server::bridge::{BurstConfigDto, LiveBridge};
use chrono::Utc;
use serde_json::{Value, json};

fn config() -> DaemonConfig {
    let dir = std::env::temp_dir().join(format!("studio-history-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    DaemonConfig {
        socket_path: Some(dir.join("daemon.sock")),
        data_dir: Some(dir),
        http_bind: None,
        database_url: None,
        node_id: Some("studio-history".into()),
        mesh_provider: MeshProviderKind::Static,
        enable_live_llm: false,
        checkpoint_interval_secs: 0,
        ..Default::default()
    }
}

struct Studio {
    base: String,
    server: tokio::task::JoinHandle<()>,
}

impl Studio {
    async fn attach(daemon: &RunningDaemon) -> Self {
        let client = DaemonClient::unix(daemon.socket_path.as_ref().unwrap());
        let bridge = LiveBridge::start_attached(client, BurstConfigDto::default())
            .await
            .unwrap();
        let router = anvil_viz_server::routes::build_router(bridge);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        Self { base, server }
    }

    async fn get(&self, path: &str) -> Value {
        reqwest::get(format!("{}{path}", self.base))
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    }
}

impl Drop for Studio {
    fn drop(&mut self) {
        self.server.abort();
    }
}

#[tokio::test]
async fn goals_http_returns_verbatim_settlements_after_daemon_reload() {
    let mut cfg = config();
    // Optional dedicated empty test database for the same restart/HTTP assertions.
    cfg.database_url = std::env::var("ANVIL_TEST_STUDIO_POSTGRES_URL").ok();
    let daemon = DaemonServer::start(cfg.clone()).await.unwrap();
    let reg = daemon.runtime.registry();
    let pid = ProjectId::new("demo");
    reg.register_project(Project::new(pid.clone(), "Demo"))
        .await
        .unwrap();
    let mut expected = Vec::new();
    for (status, work_status) in [
        ("failed", WorkItemStatus::Failed),
        ("skipped", WorkItemStatus::Failed),
        ("completed", WorkItemStatus::Completed),
    ] {
        let id = format!("gd-{status}");
        let input = if status == "skipped" {
            NewWorkItem::human_trier_review("QA", "Verify UI")
        } else {
            NewWorkItem::new(status, "Implement changes")
        };
        let item = reg.enqueue(&pid, input).await.unwrap();
        let dispatch: GoalDispatchDto = serde_json::from_value(json!({
            "id": id, "goal_id": "g", "goal_title": "Demo", "project_id": pid,
            "title": item.title, "prompt": item.prompt, "provider": "test",
            "required_harness": "codex", "rationale": "test", "status": "dispatched",
            "created_at": Utc::now(), "dispatched_at": Utc::now(), "work_item_id": item.id,
        }))
        .unwrap();
        daemon
            .runtime
            .store()
            .upsert_goal_dispatch(&dispatch)
            .unwrap();
        let note = format!(
            "  {status}\n{}\n  exact ending 🦀  \n",
            "λ line\n".repeat(700)
        );
        reg.sync_work_status(&pid, &item.id, work_status, Some(note.clone()))
            .await
            .unwrap();
        daemon.runtime.flush_project_events().await;
        expected.push((id, status, note));
    }
    drop(reg);
    daemon.shutdown().await;
    let daemon = DaemonServer::start(cfg.clone()).await.unwrap();
    let studio = Studio::attach(&daemon).await;
    let goals = studio.get("/api/goals?days=7").await;
    let events = daemon.runtime.store().all_events_after(0, 100).unwrap();
    let snapshot = daemon.runtime.export_snapshot().await.unwrap();
    for (id, status, note) in expected {
        assert!(
            snapshot
                .goal_dispatches_json
                .iter()
                .any(|row| row["id"] == id && row["resolution_note"] == note)
        );
        let saved = daemon
            .runtime
            .store()
            .get_goal_dispatch(&id)
            .unwrap()
            .unwrap();
        assert_eq!(saved.status.as_str(), status);
        assert_eq!(saved.resolution_note.as_ref(), Some(&note));
        assert!(events.iter().any(|e| matches!(&e.event,
            DaemonEvent::GoalDispatchUpdated { dispatch }
                if dispatch.id == id && dispatch.resolution_note.as_ref() == Some(&note))));
        let row = goals["overview"]["dispatches"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == id)
            .unwrap();
        assert_eq!(row["status"], status);
        assert_eq!(row["resolution_note"], note);
        let mut legacy = saved;
        legacy.id = format!("legacy-{id}");
        legacy.resolution_note = Some(note.trim().chars().take(280).collect());
        daemon
            .runtime
            .store()
            .upsert_goal_dispatch(&legacy)
            .unwrap();
        let recovered = studio.get("/api/goals?days=7").await;
        assert!(
            recovered["overview"]["dispatches"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["id"] == legacy.id && row["resolution_note"] == note)
        );
    }
    drop(studio);
    daemon.shutdown().await;
    std::fs::remove_dir_all(cfg.data_dir.unwrap()).unwrap();
}

#[tokio::test]
async fn work_http_selects_historical_item_by_project_and_id() {
    let cfg = config();
    let daemon = DaemonServer::start(cfg.clone()).await.unwrap();
    let reg = daemon.runtime.registry();
    let pid = ProjectId::new("demo");
    reg.register_project(Project::new(pid.clone(), "Demo"))
        .await
        .unwrap();
    let first = reg
        .enqueue(&pid, NewWorkItem::new("History", "Original prompt"))
        .await
        .unwrap();
    let original = reg
        .sync_work_status(
            &pid,
            &first.id,
            WorkItemStatus::Completed,
            Some("Original outcome".into()),
        )
        .await
        .unwrap();
    daemon.runtime.flush_project_events().await;
    for n in 2..=756 {
        let mut item = original.clone();
        item.id = WorkItemId::new(format!("wi-{n}"));
        item.updated_at = Utc::now();
        item.title = format!("Entry {n}");
        reg.store().upsert_work_item(&item).await.unwrap();
    }
    let old_dispatch: GoalDispatchDto = serde_json::from_value(json!({
        "id": "gd-restart", "goal_id": "g", "goal_title": "Recovery", "project_id": pid,
        "title": "History", "prompt": "Original prompt", "provider": "test",
        "required_harness": "codex", "rationale": "test", "status": "dispatched",
        "created_at": original.created_at, "work_item_id": original.id,
    }))
    .unwrap();
    daemon
        .runtime
        .store()
        .upsert_goal_dispatch(&old_dispatch)
        .unwrap();
    daemon
        .runtime
        .reconcile_stale_or_blocked_goal_dispatches()
        .await;
    let recovered = daemon
        .runtime
        .store()
        .get_goal_dispatch("gd-restart")
        .unwrap()
        .unwrap();
    assert_eq!(
        recovered.resolution_note.as_deref(),
        Some("Original outcome")
    );
    let studio = Studio::attach(&daemon).await;
    let all = studio.get("/api/work-items?project_id=demo").await;
    let rows = all["items"].as_array().unwrap();
    assert_eq!(rows.len(), 756);
    let old = rows
        .iter()
        .position(|r| r["work_item_id"] == "wi-69")
        .unwrap();
    assert!(old > 500);
    let detail = studio.get("/api/work-items/demo/wi-69").await;
    assert_eq!(detail["detail"]["work_item_id"], "wi-69");
    assert_eq!(detail["detail"]["title"], "Entry 69");
    assert_eq!(detail["detail"]["completion_summary"], "Original outcome");
    for query in [
        "project=demo&work_id=wi-69",
        "project_id=demo&work_item_id=wi-69",
    ] {
        let filtered = studio.get(&format!("/api/work-items?{query}")).await;
        assert_eq!(filtered["items"], json!([rows[old]]));
    }
    let none = studio
        .get("/api/work-items?project=other&work_id=wi-69")
        .await;
    assert_eq!(none["items"], json!([]));
    let missing = reqwest::get(format!("{}/api/work-items/demo/wi-999", studio.base))
        .await
        .unwrap();
    assert_eq!(missing.status().as_u16(), 404);
    drop(studio);
    daemon.shutdown().await;
    std::fs::remove_dir_all(cfg.data_dir.unwrap()).unwrap();
}

#[tokio::test]
async fn trier_http_directory_and_debug_share_the_same_legacy_window() {
    let cfg = config();
    let daemon = DaemonServer::start(cfg.clone()).await.unwrap();
    for n in 0..27 {
        let span: ExecutionSpanDto = serde_json::from_value(json!({
            "span_id": format!("resp-{n}"), "building_id": "human_trier",
            "building_label": "Trier", "kind": "human_trier",
            "status": if n < 7 { "failed" } else { "completed" },
            "started_at": Utc::now() - chrono::Duration::seconds(30 - n),
        }))
        .unwrap();
        daemon.runtime.store().upsert_execution_span(&span).unwrap();
    }
    let studio = Studio::attach(&daemon).await;
    let dir = studio.get("/api/agents/directory").await;
    for id in ["human_trier", "agent_hall:human-trier"] {
        let entity = dir["directory"]["entities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["entity_id"] == id)
            .unwrap();
        let debug = studio
            .get(&format!("/api/debug/building/{id}?limit=25"))
            .await;
        let spans = debug["snapshot"]["recent_spans"].as_array().unwrap();
        assert_eq!(spans.len(), 25);
        assert_eq!(entity["recent_runs"], spans.len());
        assert_eq!(entity["recent_errors"], 5);
        assert_eq!(spans.iter().filter(|s| s["status"] == "failed").count(), 5);
    }
    drop(studio);
    daemon.shutdown().await;
    std::fs::remove_dir_all(cfg.data_dir.unwrap()).unwrap();
}
