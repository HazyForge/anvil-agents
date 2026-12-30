//! AA-018 — End-to-End Operator Journey Through Chat & Studio API/WS.
//!
//! Exercises the complete user-facing journey across an isolated 2-node cluster (`ubuntu-wsl`
//! Leader + `archlinux` Follower):
//!   1. Submit all three application requests (`Forgeplan`, `Stockroom`, `Minutejar`) through
//!      normal chat (`ClientRequest::SendMessage` / `BurstPipeline`).
//!   2. Verify project creation and requirement interpretation by `HarnessCategorizer` + PM.
//!   3. Verify BOTH explicit host selection (`ubuntu-wsl` for Minutejar) AND automatic disk-aware
//!      placement (`archlinux` for heavy Rust/SQLite builds Forgeplan & Stockroom).
//!   4. Observe concurrent builders in Studio API (`GetClusterCapacityReport`, live WS stream).
//!   5. Verify live progress updates, mid-flight steering (`SteerWork`), cancellation
//!      (`AbortBuilder`), and follow-up work execution.
//!   6. Confirm completion receipts (`ChatReceiptDto`) match real filesystem evidence, report
//!      executing nodes & sibling cluster work, and preserve technical caveats without truncation.
//!   7. Verify WebSocket reconnection with cursor catch-up AND leadership transfer continuity!

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anvil_agentd::{DaemonClient, DaemonConfig, DaemonServer};
use anvil_categorizer::{
    BurstCategorizer, CategorizerEvent, CutBurst, HarnessCategorizer, OutboundBatchConfig,
    OutboundItem, ProjectFloorTrigger, ProjectOrganizeRequest, ProjectOrganizerOutput,
    ProjectStackOrganizer, ReceiptActionKind, StackReceiptHint,
};
use anvil_messages::{BurstConfig, MessageBurst, StoredMessage};
use anvil_projects::{
    ClusterNodeSummary, ContextPolicy, EffectiveLaunchPermissions, GlobalProjectContext,
    HarnessKind, LeaseAccess, NewWorkItem, NodePlacementTelemetry, ProjectId, ProjectRegistry,
    StackLease, ThreadOwnership, ThreadStatus, TrackedThread, WorkItemStatus,
    WorkVerificationEvidence, WorkerId, WorkspaceBinding, resolve_node_placement_detailed,
};
use anvil_protocol::{
    ChatWidgetDto, ClientRequest, ClientSurface, DaemonEvent, DaemonWireFrame, FailoverPolicy,
    MeshProviderKind, SubscriptionTopic,
};
use anvil_runtime::AnvilRuntimeOverrides;
use anvil_workers::{
    BuilderLaunchScope, CanonicalThreadEvent, DispatchMode, ExternalSessionSummary,
    HarnessCapabilities, RawHarnessEmit, ThreadSnapshot, WorkerHarnessAdapter,
    WorkspaceCheckResult, WorkspaceEvidence,
};
use async_trait::async_trait;
use chrono::Utc;
use harness::adapters::MockModel;
use tokio::sync::broadcast;
use uuid::Uuid;

fn isolated_dir(prefix: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("anvil-aa018-{prefix}-{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind port")
        .local_addr()
        .unwrap()
        .port()
}

fn init_git_ws(dir: &Path) {
    std::fs::create_dir_all(dir).expect("mkdir ws");
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git");
        assert!(out.status.success());
    };
    run(&["init", "-q", "-b", "main"]);
    run(&["config", "user.email", "journey@anvil.local"]);
    run(&["config", "user.name", "Anvil Journey"]);
    std::fs::write(dir.join("README.md"), "# Studio E2E Workspace\n").unwrap();
    run(&["add", "README.md"]);
    run(&["commit", "-q", "-m", "init"]);
}

struct JourneyWorkerAdapter {
    worker_id: WorkerId,
    busy: Arc<Mutex<HashMap<ProjectId, bool>>>,
    aborted: Arc<Mutex<Vec<ProjectId>>>,
    ev_tx: broadcast::Sender<CanonicalThreadEvent>,
    raw_tx: broadcast::Sender<RawHarnessEmit>,
}

impl JourneyWorkerAdapter {
    fn new() -> Self {
        let (ev_tx, _) = broadcast::channel(128);
        let (raw_tx, _) = broadcast::channel(128);
        Self {
            worker_id: WorkerId::local(),
            busy: Arc::new(Mutex::new(HashMap::new())),
            aborted: Arc::new(Mutex::new(Vec::new())),
            ev_tx,
            raw_tx,
        }
    }
    fn settle(&self, pid: &ProjectId, summary: &str) {
        self.busy.lock().unwrap().insert(pid.clone(), false);
        let _ = self.ev_tx.send(CanonicalThreadEvent::AgentSettled {
            project_id: pid.clone(),
            thread_id: format!("journey-codex-{pid}"),
            aborted: false,
            last_assistant_text: Some(summary.to_string()),
        });
    }
}

#[async_trait]
impl WorkerHarnessAdapter for JourneyWorkerAdapter {
    fn worker_id(&self) -> &WorkerId {
        &self.worker_id
    }
    fn harness_kind(&self) -> HarnessKind {
        HarnessKind::Codex
    }
    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities {
            harness_kind: HarnessKind::Codex,
            transport: "journey-mock".into(),
            contract_injection: "test".into(),
            native_follow_up_queue: false,
            supports_mid_turn_steer: true,
            native_plan_stream: false,
            side_thread_strategy: "mock".into(),
            default_model: "gpt-5.3-codex".into(),
            persist_external_sessions: None,
        }
    }
    fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent> {
        self.ev_tx.subscribe()
    }
    fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit> {
        self.raw_tx.subscribe()
    }
    async fn verify_workspace(&self, path: &str) -> anvil_workers::Result<WorkspaceCheckResult> {
        Ok(WorkspaceCheckResult {
            exists: Path::new(path).exists(),
            is_git_repo: Path::new(path).join(".git").exists(),
            default_branch: Some("main".into()),
            git_remote: None,
        })
    }
    async fn inspect_workspace_diff(&self, path: &str) -> anvil_workers::Result<WorkspaceEvidence> {
        let mut changed = Vec::new();
        if let Ok(out) = Command::new("git")
            .args(["status", "--porcelain"])
            .current_dir(path)
            .output()
        {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                if line.len() > 3 {
                    changed.push(line[3..].trim().to_string());
                }
            }
        }
        Ok(WorkspaceEvidence {
            workspace_path: path.into(),
            exists: Path::new(path).exists(),
            is_git_repo: Path::new(path).join(".git").exists(),
            branch: Some("main".into()),
            head_commit: Some("e2e1234".into()),
            status_short: changed.join("\n"),
            diff_stat: format!("{} file(s) changed", changed.len()),
            changed_files: changed,
            recent_commits: vec!["init".into()],
            worktrees: Vec::new(),
        })
    }
    async fn init_git_workspace(&self, path: &str) -> anvil_workers::Result<WorkspaceBinding> {
        Ok(WorkspaceBinding::on_worker(self.worker_id.clone(), path).with_git_verified(true))
    }
    async fn sync_stack_contract(&self, _pid: &ProjectId, _md: &str) -> anvil_workers::Result<()> {
        Ok(())
    }
    async fn configure_launch_scope(
        &self,
        _pid: &ProjectId,
        _scope: BuilderLaunchScope,
    ) -> anvil_workers::Result<()> {
        Ok(())
    }
    async fn consult_side_thread(
        &self,
        _binding: &WorkspaceBinding,
        _model: &str,
        _q: &str,
    ) -> anvil_workers::Result<String> {
        Ok("ok".into())
    }
    async fn discover_external_sessions(
        &self,
        _pid: &ProjectId,
        _b: &WorkspaceBinding,
        _max: usize,
    ) -> anvil_workers::Result<Vec<ExternalSessionSummary>> {
        Ok(Vec::new())
    }
    async fn ensure_managed_thread(
        &self,
        project_id: &ProjectId,
        binding: &WorkspaceBinding,
        model: &str,
    ) -> anvil_workers::Result<TrackedThread> {
        self.busy
            .lock()
            .unwrap()
            .entry(project_id.clone())
            .or_insert(false);
        let mut t = TrackedThread::new_managed(
            format!("journey-codex-{project_id}"),
            project_id.clone(),
            self.worker_id.clone(),
            HarnessKind::Codex,
            binding.path.clone(),
            model.to_string(),
        );
        t.ownership = ThreadOwnership::Managed;
        t.status = ThreadStatus::Idle;
        t.requested_model = Some(model.into());
        t.effective_permissions = Some(EffectiveLaunchPermissions {
            requested_access: LeaseAccess::ReadWrite,
            effective_access: LeaseAccess::ReadWrite,
            sandbox_mode: "workspace-write".into(),
            permission_mode: "workspace-write".into(),
            enforced_allowed_tools: Vec::new(),
            enforced_disallowed_tools: Vec::new(),
            enforced_context_policy: ContextPolicy::Strict,
            enforced_owned_paths: Vec::new(),
            enforced_by_worker_id: self.worker_id.to_string(),
            acknowledged_at: Utc::now(),
        });
        Ok(t)
    }
    async fn dispatch(
        &self,
        project_id: &ProjectId,
        _mode: DispatchMode,
        _prompt: &str,
    ) -> anvil_workers::Result<String> {
        self.busy.lock().unwrap().insert(project_id.clone(), true);
        let _ = self.ev_tx.send(CanonicalThreadEvent::ThreadStarted {
            project_id: project_id.clone(),
            thread_id: format!("journey-codex-{project_id}"),
            worker_id: self.worker_id.clone(),
            harness_kind: HarnessKind::Codex,
            model: "gpt-5.3-codex".into(),
            requested_model: Some("gpt-5.3-codex".into()),
            session_ref: format!("journey-{project_id}"),
        });
        Ok("dispatched_now".into())
    }
    async fn abort(&self, project_id: &ProjectId) -> anvil_workers::Result<()> {
        self.busy.lock().unwrap().insert(project_id.clone(), false);
        self.aborted.lock().unwrap().push(project_id.clone());
        let _ = self.ev_tx.send(CanonicalThreadEvent::AgentSettled {
            project_id: project_id.clone(),
            thread_id: format!("journey-codex-{project_id}"),
            aborted: true,
            last_assistant_text: Some("Cancelled by operator".into()),
        });
        Ok(())
    }
    async fn clear_queue(&self, _pid: &ProjectId) -> anvil_workers::Result<()> {
        Ok(())
    }
    async fn shutdown_project(&self, project_id: &ProjectId) -> anvil_workers::Result<()> {
        self.busy.lock().unwrap().remove(project_id);
        Ok(())
    }
    async fn thread_snapshot(
        &self,
        project_id: &ProjectId,
    ) -> anvil_workers::Result<Option<ThreadSnapshot>> {
        let Some(is_busy) = self.busy.lock().unwrap().get(project_id).copied() else {
            return Ok(None);
        };
        Ok(Some(ThreadSnapshot {
            thread_id: format!("journey-codex-{project_id}"),
            project_id: project_id.clone(),
            worker_id: self.worker_id.clone(),
            harness_kind: HarnessKind::Codex,
            session_ref: format!("journey-{project_id}"),
            model: "gpt-5.3-codex".into(),
            requested_model: Some("gpt-5.3-codex".into()),
            effective_permissions: None,
            is_busy,
            active_tool: is_busy.then(|| "build_step".into()),
            pending_steering: 0,
            pending_follow_up: 0,
            tool_calls_since_start: 1,
            input_tokens: 0,
            output_tokens: 0,
            cached_input_tokens: 0,
            rolling_summary: String::new(),
            last_reasoning_summary: None,
            last_assistant_text: None,
            active_turn_id: None,
            provider_backoff: None,
            paired_state: None,
            updated_at: Utc::now(),
        }))
    }
    async fn list_active_snapshots(&self) -> Vec<ThreadSnapshot> {
        let guard = self.busy.lock().unwrap();
        guard
            .iter()
            .map(|(pid, &is_busy)| ThreadSnapshot {
                thread_id: format!("journey-codex-{pid}"),
                project_id: pid.clone(),
                worker_id: self.worker_id.clone(),
                harness_kind: HarnessKind::Codex,
                session_ref: format!("journey-{pid}"),
                model: "gpt-5.3-codex".into(),
                requested_model: Some("gpt-5.3-codex".into()),
                effective_permissions: None,
                is_busy,
                active_tool: is_busy.then(|| "build_step".into()),
                pending_steering: 0,
                pending_follow_up: 0,
                tool_calls_since_start: 1,
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                rolling_summary: String::new(),
                last_reasoning_summary: None,
                last_assistant_text: None,
                active_turn_id: None,
                provider_backoff: None,
                paired_state: None,
                updated_at: Utc::now(),
            })
            .collect()
    }
    async fn take_delta_since_last_check(
        &self,
        project_id: &ProjectId,
    ) -> anvil_workers::Result<Option<(String, ThreadSnapshot)>> {
        Ok(self
            .thread_snapshot(project_id)
            .await?
            .map(|s| (String::new(), s)))
    }
}

/// Journey PM organizer that exercises real disk-aware placement (`resolve_node_placement_detailed`)
/// for automatic placement AND honors explicit `target_worker` metadata from user chat, binds
/// isolated workspaces, and enqueues interpreted work items!
struct JourneyPmOrganizer {
    ws_root: PathBuf,
    placements: Arc<Mutex<HashMap<String, (String, String)>>>,
    cluster_nodes: Vec<ClusterNodeSummary>,
}

#[async_trait]
impl ProjectStackOrganizer for JourneyPmOrganizer {
    fn model_name(&self) -> Option<&str> {
        Some("journey-pm-v1")
    }

    async fn organize(
        &self,
        req: ProjectOrganizeRequest,
        registry: &ProjectRegistry,
        _events: &broadcast::Sender<CategorizerEvent>,
    ) -> anvil_categorizer::Result<ProjectOrganizerOutput> {
        let explicit_worker = req
            .history_tail
            .iter()
            .rev()
            .find(|m| {
                req.source_message_ids
                    .iter()
                    .any(|sid| sid == m.id.as_str())
                    && m.metadata.get("target_worker").and_then(|v| v.as_str()).is_some()
            })
            .and_then(|m| m.metadata.get("target_worker").and_then(|v| v.as_str()))
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let hint = format!("{} {}", req.title, req.directive);
        let detailed = resolve_node_placement_detailed(
            &self.cluster_nodes,
            explicit_worker,
            &hint,
            Some(req.project_id.as_str()),
            &[],
        );
        let chosen_node = match &detailed.decision {
            anvil_projects::NodePlacementDecision::Explicit { node, .. }
            | anvil_projects::NodePlacementDecision::AutoMatched { node, .. }
            | anvil_projects::NodePlacementDecision::AutoDefault { node } => node.node_id.clone(),
            anvil_projects::NodePlacementDecision::UnsatisfiedRequirement { .. } => {
                "ubuntu-wsl".to_string()
            }
        };
        self.placements.lock().unwrap().insert(
            req.project_id.to_string(),
            (chosen_node.clone(), detailed.strategy.clone()),
        );

        let ws_path = self.ws_root.join(req.project_id.as_str());
        if !ws_path.join(".git").exists() {
            init_git_ws(&ws_path);
        }
        let _ = registry
            .bind_workspace(
                &req.project_id,
                WorkspaceBinding::on_worker(chosen_node.as_str(), ws_path.to_string_lossy().to_string())
                    .with_git_verified(true),
            )
            .await;

        let item = registry
            .enqueue(
                &req.project_id,
                NewWorkItem::new(req.title.clone(), req.directive.clone())
                    .with_priority(req.priority),
            )
            .await
            .map_err(anvil_categorizer::CategorizerError::Project)?;

        Ok(ProjectOrganizerOutput {
            summary: format!(
                "Queued `{}` on `{}` ({}) -> {}",
                item.id, chosen_node, detailed.strategy, req.title
            ),
            mutated_stack: true,
            tool_calls_executed: 2,
            model: Some("journey-pm-v1".into()),
            input_tokens: 420,
            output_tokens: 95,
            cached_input_tokens: 280,
            uncached_input_tokens: 140,
            context_report_json: None,
            published_to_outbound: false,
            accepted_receipt_hint: Some(StackReceiptHint {
                project_id: req.project_id.to_string(),
                work_ids: vec![item.id.to_string()],
                action: ReceiptActionKind::Enqueued,
            }),
        })
    }

    async fn handle_trigger(
        &self,
        _trigger: ProjectFloorTrigger,
        _registry: &ProjectRegistry,
        _events: &broadcast::Sender<CategorizerEvent>,
    ) -> anvil_categorizer::Result<Option<ProjectOrganizerOutput>> {
        Ok(None)
    }
}

#[tokio::test]
async fn aa018_complete_operator_journey_chat_placement_studio_controls_and_failover() {
    let root = isolated_dir("journey");
    let ws_root = root.join("workspaces");
    std::fs::create_dir_all(&ws_root).unwrap();
    let port_u = free_port();
    let port_a = free_port();
    let addr_u = format!("http://127.0.0.1:{port_u}");
    let addr_a = format!("http://127.0.0.1:{port_a}");
    let tok = format!("journey-tok-{}", Uuid::new_v4().simple());

    // Realistic cluster telemetry mirroring Ubuntu (5.7 GiB avail) vs Arch (950 GiB avail).
    let cluster_nodes = vec![
        ClusterNodeSummary {
            node_id: "ubuntu-wsl".into(),
            label: "ubuntu-wsl".into(),
            role: "leader".into(),
            online: true,
            is_local: true,
            os: "linux".into(),
            environment: "wsl".into(),
            arch: "x86_64".into(),
            capabilities: vec!["cargo".into(), "rustc".into(), "python".into()],
            harnesses: vec!["codex".into()],
            advertise_addr: Some(addr_u.clone()),
            sandbox: false,
            sandbox_root: None,
            telemetry: NodePlacementTelemetry {
                disk_available_mib: Some(5_800), // ~5.7 GiB
                disk_total_mib: Some(1_048_576),
                disk_available_tenths_pct: Some(5),
                active_builders: 0,
                ..NodePlacementTelemetry::default()
            },
        },
        ClusterNodeSummary {
            node_id: "archlinux".into(),
            label: "archlinux".into(),
            role: "follower".into(),
            online: true,
            is_local: false,
            os: "linux".into(),
            environment: "wsl".into(),
            arch: "x86_64".into(),
            capabilities: vec!["cargo".into(), "rustc".into()],
            harnesses: vec!["codex".into()],
            advertise_addr: Some(addr_a.clone()),
            sandbox: false,
            sandbox_root: None,
            telemetry: NodePlacementTelemetry {
                disk_available_mib: Some(950 * 1024), // ~950 GiB
                disk_total_mib: Some(1_048_576),
                disk_available_tenths_pct: Some(906),
                active_builders: 0,
                ..NodePlacementTelemetry::default()
            },
        },
    ];

    // Categorizer wrapper backed by the real `HarnessCategorizer` + `MockModel` that injects the
    // live burst's real `source_message_ids` so `target_worker` metadata flows end-to-end!
    struct JourneyHarnessCategorizer;
    #[async_trait]
    impl BurstCategorizer for JourneyHarnessCategorizer {
        async fn categorize(
            &self,
            burst: &MessageBurst,
            history_tail: &[StoredMessage],
            global_context: &GlobalProjectContext,
        ) -> anvil_categorizer::Result<CutBurst> {
            let text = burst
                .messages
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            let msg_ids: Vec<String> = burst.messages.iter().map(|m| m.id.to_string()).collect();
            let lower = text.to_ascii_lowercase();
            let (proj, summary, title, directive, priority) = if lower.contains("forgeplan") {
                (
                    "forgeplan",
                    "Offline Rust build planner CLI",
                    "Build Forgeplan Rust workspace offline",
                    "Create heavy Rust cargo build for Forgeplan with verified non-yanked dependencies.",
                    10,
                )
            } else if lower.contains("stockroom") {
                (
                    "stockroom",
                    "SQLite WAL inventory service",
                    "Build Stockroom SQLite WAL reservation server",
                    "Implement heavy Rust cargo SQLite WAL backend with 64-request concurrency tests.",
                    10,
                )
            } else {
                (
                    "minutejar",
                    "Lightweight time interval helper",
                    "Build Minutejar lightweight interval library",
                    "Create lightweight interval utility with 78 test cases.",
                    5,
                )
            };
            let cut = serde_json::json!({
                "clauses": [
                    {
                        "subject_kind": "new_project",
                        "project_ref": proj,
                        "new_project_summary": summary,
                        "repo_path": null,
                        "intent": "new_work",
                        "confidence": "clear",
                        "title": format!("Create {proj}"),
                        "directive": format!("Register project {proj}."),
                        "priority": priority,
                        "target_work_id": null,
                        "source_message_ids": msg_ids,
                        "reasoning": format!("User asked to create {proj}"),
                        "clarification_question": null
                    },
                    {
                        "subject_kind": "project",
                        "project_ref": proj,
                        "new_project_summary": null,
                        "repo_path": null,
                        "intent": "new_work",
                        "confidence": "clear",
                        "title": title,
                        "directive": directive,
                        "priority": priority,
                        "target_work_id": null,
                        "source_message_ids": msg_ids,
                        "reasoning": format!("Delegate initial work to {proj}"),
                        "clarification_question": null
                    }
                ]
            });
            let inner = HarnessCategorizer::new(MockModel::new().with_text(cut.to_string()));
            inner.categorize(burst, history_tail, global_context).await
        }
    }

    let placements = Arc::new(Mutex::new(HashMap::new()));
    let organizer = Arc::new(JourneyPmOrganizer {
        ws_root: ws_root.clone(),
        placements: Arc::clone(&placements),
        cluster_nodes,
    });

    let mk_cfg = |dir: PathBuf, id: &str, port: u16, peers: Vec<String>| DaemonConfig {
        data_dir: Some(dir.clone()),
        database_url: None,
        socket_path: Some(dir.join("daemon.sock")),
        http_bind: Some(SocketAddr::from(([127, 0, 0, 1], port))),
        advertise_addr: Some(format!("http://127.0.0.1:{port}")),
        bind_mesh_ip: false,
        node_id: Some(id.to_string()),
        node_label: Some(id.to_string()),
        mesh_provider: MeshProviderKind::Static,
        mesh_tag_or_group: None,
        peers,
        failover_policy: FailoverPolicy::Auto,
        cluster_token: Some(tok.clone()),
        admin_token: Some(tok.clone()),
        allow_unauthenticated_loopback: true,
        heartbeat_interval: Duration::from_millis(120),
        election_timeout: Duration::from_millis(550),
        replication_interval: Duration::from_millis(80),
        mesh_discovery_interval: Duration::from_secs(60),
        checkpoint_interval_secs: 0,
        enable_live_llm: false,
        burst_config: BurstConfig {
            quiet_window: Duration::from_millis(50),
            max_window: Duration::from_millis(100),
            max_messages: 1,
        },
        outbound_batch_config: OutboundBatchConfig {
            quiet_window_ms: 30,
            max_window_ms: 80,
            max_items: 8,
            compose_timeout_ms: 500,
        },
        ..DaemonConfig::default()
    };

    let ubuntu = DaemonServer::start_with_overrides(
        mk_cfg(root.join("u"), "ubuntu-wsl", port_u, vec![]),
        AnvilRuntimeOverrides {
            categorizer: Some(Arc::new(JourneyHarnessCategorizer)),
            organizer: Some(organizer),
            ..AnvilRuntimeOverrides::default()
        },
    )
    .await
    .expect("start ubuntu-wsl leader");
    let dl = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < dl && !ubuntu.runtime.leadership().is_writable_leader() {
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    let arch = DaemonServer::start(mk_cfg(
        root.join("a"),
        "archlinux",
        port_a,
        vec![addr_u.clone()],
    ))
    .await
    .expect("start archlinux follower");

    let ubuntu_adapter = Arc::new(JourneyWorkerAdapter::new());
    let arch_adapter = Arc::new(JourneyWorkerAdapter::new());
    ubuntu
        .runtime
        .workers()
        .register(Arc::clone(&ubuntu_adapter) as Arc<dyn WorkerHarnessAdapter>)
        .await;
    ubuntu
        .runtime
        .workers()
        .alias_local_node(WorkerId::new("ubuntu-wsl"))
        .await;
    arch.runtime
        .workers()
        .register(Arc::clone(&arch_adapter) as Arc<dyn WorkerHarnessAdapter>)
        .await;
    arch.runtime
        .workers()
        .alias_local_node(WorkerId::new("archlinux"))
        .await;

    let peer_dl = tokio::time::Instant::now() + Duration::from_secs(6);
    while tokio::time::Instant::now() < peer_dl {
        if ubuntu
            .runtime
            .workers()
            .adapter_for(&WorkerId::new("archlinux"), HarnessKind::Codex)
            .await
            .is_ok()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }

    let client = DaemonClient::remote(&addr_u, Some(tok.clone()));

    // Subscribe over live WebSocket like Studio does!
    let mut studio_ws = client
        .subscribe(
            SubscriptionTopic::all(),
            None,
            Some("local_chat".into()),
            ClientSurface::Studio,
        )
        .await
        .expect("Studio WS subscribe");

    // 1. Submit all 3 application requests via normal chat (2 automatic disk-aware + 1 explicit Ubuntu)!
    for (msg, target_worker) in [
        ("Build Forgeplan: an offline Rust cargo CLI build planner.", None),
        ("Build Stockroom: a Rust cargo SQLite WAL concurrent reservation server.", None),
        (
            "Build Minutejar: a lightweight interval calculation helper.",
            Some("ubuntu-wsl".to_string()),
        ),
    ] {
        let resp = client
            .call(
                ClientRequest::SendMessage {
                    content: msg.into(),
                    sender: Some("operator".into()),
                    destination: Some("local_chat".into()),
                    source_surface: Some(ClientSurface::Studio),
                    target_worker,
                    reply_context: None,
                },
                None,
            )
            .await
            .expect("send chat message");
        assert!(matches!(resp, DaemonWireFrame::Response { ok: true, .. }));
        tokio::time::sleep(Duration::from_millis(160)).await;
    }

    // 2. Wait for all 3 projects to be created and interpreted by Categorizer -> PM!
    let proj_dl = tokio::time::Instant::now() + Duration::from_secs(6);
    while tokio::time::Instant::now() < proj_dl {
        if placements.lock().unwrap().len() == 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let placed = placements.lock().unwrap().clone();
    assert_eq!(placed.len(), 3, "all 3 chat apps must be created & placed: {placed:?}");

    // 3. Verify BOTH automatic disk-aware placement (Forgeplan & Stockroom -> archlinux)
    //    AND explicit operator placement (Minutejar -> ubuntu-wsl)!
    assert_eq!(
        placed.get("forgeplan").map(|(n, _)| n.as_str()),
        Some("archlinux"),
        "AA-018/AA-010: heavy Rust Forgeplan must auto-place on high-capacity archlinux"
    );
    assert_eq!(
        placed.get("stockroom").map(|(n, _)| n.as_str()),
        Some("archlinux"),
        "AA-018/AA-010: heavy Rust/SQLite Stockroom must auto-place on high-capacity archlinux"
    );
    assert_eq!(
        placed.get("minutejar").map(|(n, _)| n.as_str()),
        Some("ubuntu-wsl"),
        "AA-018/AA-010: explicit operator target ubuntu-wsl must be honored for Minutejar"
    );

    // 4. Launch concurrent builders across Arch (2) + Ubuntu (1) and observe in Studio capacity report & WS!
    let reg = ubuntu.runtime.registry();
    let mut item_ids: HashMap<&str, anvil_projects::WorkItemId> = HashMap::new();
    for (pid_str, worker) in [
        ("forgeplan", "archlinux"),
        ("stockroom", "archlinux"),
        ("minutejar", "ubuntu-wsl"),
    ] {
        let pid = ProjectId::new(pid_str);
        let items = reg.list_work_items(&pid).await.unwrap();
        assert!(!items.is_empty(), "project `{pid_str}` must have interpreted work item");
        let wi_id = items[0].id.clone();
        item_ids.insert(pid_str, wi_id.clone());
        reg.sync_work_status(&pid, &wi_id, WorkItemStatus::Active, None)
            .await
            .unwrap();
        reg.upsert_lease(StackLease::new(
            format!("lease-j-{pid_str}"),
            pid.clone(),
            format!("journey-codex-{pid_str}"),
            WorkerId::new(worker),
            HarnessKind::Codex,
            1,
            vec![wi_id.clone()],
        ))
        .await
        .unwrap();
        let binding = reg
            .get_project(&pid)
            .await
            .unwrap()
            .unwrap()
            .properties
            .git_repo
            .as_acquired()
            .unwrap()
            .clone();
        ubuntu
            .runtime
            .workers()
            .ensure_managed_thread(&pid, &binding, HarnessKind::Codex, "gpt-5.3-codex")
            .await
            .unwrap();
        ubuntu
            .runtime
            .workers()
            .dispatch(&pid, &WorkerId::new(worker), HarnessKind::Codex, DispatchMode::Prompt, "build")
            .await
            .unwrap();
    }
    tokio::time::sleep(Duration::from_millis(250)).await;

    // Studio capacity report must reflect concurrent active builders across nodes!
    let cap_resp = client
        .call(
            ClientRequest::GetClusterCapacityReport {
                refresh_quotas: false,
            },
            None,
        )
        .await
        .expect("Studio GetClusterCapacityReport");
    let report = match cap_resp {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(anvil_protocol::ClientResponsePayload::ClusterCapacityReport(r)),
            ..
        } => r,
        other => panic!("expected capacity report ok, got {other:?}"),
    };
    let total_active: usize = report.machines.iter().map(|m| m.active_agents.len()).sum();
    assert!(
        total_active >= 2,
        "AA-018: Studio capacity report must observe concurrent active builders (got {total_active}): {:?}",
        report.machines
    );

    // 5. Exercise live progress, mid-flight steering (`SteerWork`), cancellation (`AbortBuilder`), and follow-up work!
    let prog_resp = client
        .call(
            ClientRequest::UpdateWorkProgress {
                project_id: "stockroom".into(),
                work_item_id: Some(item_ids["stockroom"].to_string()),
                summary: "Configured WAL mode and running 64-way concurrency stress test".into(),
            },
            None,
        )
        .await
        .unwrap();
    assert!(matches!(prog_resp, DaemonWireFrame::Response { ok: true, .. }));

    let steer_resp = client
        .call(
            ClientRequest::SteerWork {
                project_id: "stockroom".into(),
                work_item_id: Some(item_ids["stockroom"].to_string()),
                note: "Document synchronous=NORMAL durability trade-off clearly in completion receipt".into(),
            },
            None,
        )
        .await
        .unwrap();
    assert!(matches!(steer_resp, DaemonWireFrame::Response { ok: true, .. }));
    let sr_steered = reg
        .get_work_item(&ProjectId::new("stockroom"), &item_ids["stockroom"])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(sr_steered.steering_notes.len(), 1);

    // Cancel Forgeplan mid-flight via Studio AbortBuilder!
    let abort_resp = client
        .call(
            ClientRequest::AbortBuilder {
                project_id: "forgeplan".into(),
            },
            None,
        )
        .await
        .unwrap();
    assert!(matches!(abort_resp, DaemonWireFrame::Response { ok: true, .. }));
    assert!(
        arch_adapter
            .aborted
            .lock()
            .unwrap()
            .contains(&ProjectId::new("forgeplan")),
        "AA-018: AbortBuilder must propagate cancellation to remote Arch builder"
    );

    // Queue follow-up work on Stockroom and settle item 1 -> triggers 0-LLM follow-up dispatch!
    let sr_ws = ws_root.join("stockroom");
    std::fs::write(sr_ws.join("reservations.rs"), "pub fn reserve() -> bool { true }\n").unwrap();
    let sr_followup = reg
        .enqueue(
            &ProjectId::new("stockroom"),
            NewWorkItem::new("Stockroom durability report", "Verify durability docs")
                // Only the Codex adapter is mocked. A default harness can try
                // to launch an external process after briefly claiming the item.
                .with_required_harness("codex")
                .with_depends_on(vec![item_ids["stockroom"].clone()]),
        )
        .await
        .unwrap();
    arch_adapter.settle(
        &ProjectId::new("stockroom"),
        "WAL concurrency passed: 12 succeeded, 52 expected conflicts across 64 requests.",
    );
    let received = || {
        arch_adapter
            .busy
            .lock()
            .unwrap()
            .get(&ProjectId::new("stockroom"))
            .copied()
            .unwrap_or(false)
    };
    let fu_dl = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < fu_dl {
        let f_item = reg
            .get_work_item(&ProjectId::new("stockroom"), &sr_followup.id)
            .await
            .unwrap()
            .unwrap();
        if f_item.status == WorkItemStatus::Active && received() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    let f_item = reg
        .get_work_item(&ProjectId::new("stockroom"), &sr_followup.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        f_item.status,
        WorkItemStatus::Active,
        "AA-018/AA-013: Stockroom follow-up must automatically dispatch after item 1 settles"
    );
    assert!(received(), "offline adapter never received the follow-up");

    // 6. Complete Stockroom follow-up with filesystem evidence + untruncated durability caveat & verify receipt!
    let caveat = "Caveat: Stockroom SQLite WAL uses synchronous=NORMAL; power-loss durability requires hardware sync testing.";
    reg.update_work_assignment(
        &ProjectId::new("stockroom"),
        &sr_followup.id,
        Some("archlinux".into()),
        Some("journey-codex-stockroom".into()),
        Some("codex".into()),
        vec!["reservations.rs".into()],
    )
    .await
    .unwrap();
    reg.record_verification_evidence(
        &ProjectId::new("stockroom"),
        &sr_followup.id,
        WorkVerificationEvidence {
            id: "ev-j1".into(),
            kind: "test_output".into(),
            title: "Stockroom 64-request verification".into(),
            summary: "12 succeeded, 52 conflicts".into(),
            status: "passed".into(),
            before_artifact: None,
            after_artifact: Some(sr_ws.join("reservations.rs").to_string_lossy().to_string()),
            running_version: Some("e2e1234".into()),
            observed_behavior: Some("WAL contention resolved".into()),
            command: Some("cargo test".into()),
            exit_code: Some(0),
            recorded_by: Some("codex".into()),
            recorded_at: Utc::now(),
        },
    )
    .await
    .unwrap();
    let stockroom = ProjectId::new("stockroom");
    let owner = reg.get_active_lease(&stockroom).await.unwrap().unwrap();
    reg.settle_work_for_lease(
        &stockroom,
        &owner.lease_id,
        Some("journey-codex-stockroom"),
        std::slice::from_ref(&sr_followup.id),
        WorkItemStatus::Completed,
        Some("Stockroom complete."),
        Some(anvil_projects::LeaseState::Released),
    )
    .await
    .unwrap();
    ubuntu
        .runtime
        .outbound_bus()
        .publish(
            OutboundItem::result(
                "project:stockroom",
                format!("Stockroom finished on archlinux.\n{caveat}"),
            )
            .with_project("stockroom")
            .with_receipt_hint(StackReceiptHint {
                project_id: "stockroom".into(),
                work_ids: vec![sr_followup.id.to_string()],
                action: ReceiptActionKind::Completed,
            }),
        )
        .await
        .unwrap();
    let _ = ubuntu.runtime.outbound_bus().flush_now().await;

    // Drain WS stream to capture the completion receipt AND record our last WS cursor!
    let mut saw_verified_receipt = false;
    let mut last_cursor = None;
    let ws_dl = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < ws_dl && !saw_verified_receipt {
        if let Some(env) = DaemonClient::collect_next_event(&mut studio_ws, Duration::from_millis(400)).await {
            last_cursor = Some(env.cursor);
            if let DaemonEvent::OutboundDelivered { widgets, .. } = env.event {
                for w in widgets {
                    if let ChatWidgetDto::QueueReceipt(r) = w
                        && r.project_id == "stockroom"
                        && r.status == "completed"
                        // The predecessor can also complete on this stream.
                        && r.work_item_ids.contains(&sr_followup.id.to_string())
                    {
                        assert_eq!(r.executing_node.as_deref(), Some("archlinux"));
                        assert!(r.files_modified.iter().any(|f| f == "reservations.rs"));
                        assert!(r.technical_caveats.iter().any(|c| c.contains(caveat)));
                        assert!(
                            r.cluster_remaining_active >= 1,
                            "Minutejar is still active -> cluster_remaining_active must be >= 1"
                        );
                        saw_verified_receipt = true;
                    }
                }
            }
        }
    }
    assert!(
        saw_verified_receipt,
        "AA-018/AA-015: Studio WS must receive verified completion receipt matching filesystem evidence"
    );

    // 7. Simulate browser WS disconnect + reconnect with cursor catch-up AND leadership failover!
    drop(studio_ws);
    let reconnect_cursor = last_cursor.expect("last WS cursor");
    let _ = client
        .send_message(
            "Message sent while Studio browser was disconnected",
            Some("local_chat".into()),
            ClientSurface::Cli,
            None,
        )
        .await
        .unwrap();

    // Wait for replication to Arch, then shut down Ubuntu Leader -> Arch becomes new Leader!
    let conv_dl = tokio::time::Instant::now() + Duration::from_secs(6);
    while tokio::time::Instant::now() < conv_dl {
        if arch.runtime.head_cursor().seq == ubuntu.runtime.head_cursor().seq
            && arch.runtime.head_cursor().seq > reconnect_cursor.seq
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    ubuntu.shutdown().await;

    let fail_dl = tokio::time::Instant::now() + Duration::from_secs(6);
    while tokio::time::Instant::now() < fail_dl && !arch.runtime.leadership().is_writable_leader() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        arch.runtime.leadership().is_writable_leader(),
        "AA-018: Arch must become Leader cleanly"
    );

    // Reconnect Studio client directly to new Leader (`archlinux`) using saved cursor -> gapless catch-up!
    let new_leader_client = DaemonClient::remote(&addr_a, Some(tok));
    let mut reconnected_ws = new_leader_client
        .subscribe(
            SubscriptionTopic::chat_only(),
            Some(reconnect_cursor),
            Some("local_chat".into()),
            ClientSurface::Studio,
        )
        .await
        .expect("reconnect Studio WS to promoted Leader");

    let mut caught_up_missed_chat = false;
    for _ in 0..20 {
        match tokio::time::timeout(Duration::from_secs(2), reconnected_ws.recv()).await {
            Ok(Some(DaemonWireFrame::Event { envelope })) => {
                if let DaemonEvent::UserMessageAccepted { content, .. } = envelope.event
                    && content.contains("Studio browser was disconnected")
                {
                    caught_up_missed_chat = true;
                }
            }
            Ok(Some(DaemonWireFrame::ReplayComplete { .. })) => break,
            _ => break,
        }
    }
    assert!(
        caught_up_missed_chat,
        "AA-018: browser WS reconnection after leadership failover must replay missed chat events gaplessly"
    );

    // Verify all 3 projects remain intact on the promoted Leader!
    let projs_after = arch.runtime.registry().list_projects().await.unwrap();
    for expected in ["forgeplan", "stockroom", "minutejar"] {
        assert!(
            projs_after.iter().any(|p| p.id.as_str() == expected),
            "project `{expected}` missing after leadership change"
        );
    }

    arch.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}
