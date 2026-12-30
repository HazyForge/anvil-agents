use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anvil_projects::{
    DEFAULT_MASTER_PAIR_SPEC, HarnessKind, LeaseAccess, MasterAccessMode, MasterHarnessSpec,
    ProjectId, ProviderBackoffState, ThreadStatus, TrackedThread, WorkerId, WorkspaceBinding,
};
use anvil_workers::{
    BuilderLaunchScope, BuilderQuestionAnswer, BuilderQuestionItem, BuilderQuestionOption,
    BuilderUserInputResolution, CanonicalThreadEvent, DispatchMode, DriverBridgeRequest,
    ExternalSessionSummary, HarnessCapabilities, MASTER_ACTIVE_PLAYBOOKS_PREFIX,
    MASTER_ACTIVE_PLAYBOOKS_SUFFIX, MASTER_ONLY_CONTRACT_END, MASTER_ONLY_CONTRACT_START,
    MasterHarnessAdapter, RawHarnessEmit, ThreadSnapshot, WorkerHarnessAdapter,
    WorkspaceCheckResult, WorkspaceEvidence, extract_active_playbooks_from_contract,
    send_driver_bridge_request, split_master_and_subordinate_contract,
};
use async_trait::async_trait;
use chrono::Utc;
use tokio::sync::{Mutex, RwLock, broadcast};
use uuid::Uuid;

struct MockChildAdapter {
    harness: HarnessKind,
    events_tx: broadcast::Sender<CanonicalThreadEvent>,
    raw_tx: broadcast::Sender<RawHarnessEmit>,
    scopes: RwLock<HashMap<ProjectId, BuilderLaunchScope>>,
    contracts: RwLock<HashMap<ProjectId, String>>,
    snapshots: RwLock<HashMap<ProjectId, ThreadSnapshot>>,
    dispatches: Mutex<Vec<(DispatchMode, String)>>,
    ephemeral_calls: Mutex<Vec<anvil_workers::EphemeralHarnessRunSpec>>,
    ephemeral_resolved_model_override: Mutex<Option<String>>,
    answered: Mutex<Vec<(String, BuilderUserInputResolution)>>,
    exited: Mutex<bool>,
    aborted: Mutex<usize>,
    shutdowns: Mutex<usize>,
    /// When true, `dispatch` triggers a mid-turn `UserInputRequested` question until `respond_to_user_input` resolves it.
    pause_for_question: bool,
}

impl MockChildAdapter {
    fn new(harness: HarnessKind, pause_for_question: bool) -> Self {
        let (events_tx, _) = broadcast::channel(128);
        let (raw_tx, _) = broadcast::channel(128);
        Self {
            harness,
            events_tx,
            raw_tx,
            scopes: RwLock::new(HashMap::new()),
            contracts: RwLock::new(HashMap::new()),
            snapshots: RwLock::new(HashMap::new()),
            dispatches: Mutex::new(Vec::new()),
            ephemeral_calls: Mutex::new(Vec::new()),
            ephemeral_resolved_model_override: Mutex::new(None),
            answered: Mutex::new(Vec::new()),
            exited: Mutex::new(false),
            aborted: Mutex::new(0),
            shutdowns: Mutex::new(0),
            pause_for_question,
        }
    }
}

#[async_trait]
impl WorkerHarnessAdapter for MockChildAdapter {
    fn worker_id(&self) -> &WorkerId {
        // Static leak avoided via lazy leak-free helper — use OnceLock.
        static LOCAL: std::sync::OnceLock<WorkerId> = std::sync::OnceLock::new();
        LOCAL.get_or_init(WorkerId::local)
    }

    fn harness_kind(&self) -> HarnessKind {
        self.harness
    }

    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities {
            harness_kind: self.harness,
            transport: "mock".to_string(),
            contract_injection: "mock".to_string(),
            native_follow_up_queue: false,
            supports_mid_turn_steer: true,
            native_plan_stream: false,
            side_thread_strategy: "mock".to_string(),
            default_model: self.harness.default_model().to_string(),
            persist_external_sessions: None,
        }
    }

    fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent> {
        self.events_tx.subscribe()
    }

    fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit> {
        self.raw_tx.subscribe()
    }

    async fn verify_workspace(&self, _path: &str) -> anvil_workers::Result<WorkspaceCheckResult> {
        Ok(WorkspaceCheckResult {
            exists: true,
            is_git_repo: true,
            default_branch: Some("master".into()),
            git_remote: None,
        })
    }

    async fn inspect_workspace_diff(&self, path: &str) -> anvil_workers::Result<WorkspaceEvidence> {
        Ok(WorkspaceEvidence {
            workspace_path: path.to_string(),
            exists: true,
            is_git_repo: true,
            branch: Some("master".into()),
            head_commit: Some("deadbeef".into()),
            status_short: " M src/lib.rs".into(),
            diff_stat: " src/lib.rs | 12 ++++++++++--".into(),
            changed_files: vec!["src/lib.rs".into()],
            recent_commits: vec!["deadbeef init".into()],
            worktrees: Vec::new(),
        })
    }

    async fn init_git_workspace(&self, path: &str) -> anvil_workers::Result<WorkspaceBinding> {
        Ok(WorkspaceBinding::local(path).with_git_verified(true))
    }

    async fn sync_stack_contract(
        &self,
        project_id: &ProjectId,
        contract_markdown: &str,
    ) -> anvil_workers::Result<()> {
        self.contracts
            .write()
            .await
            .insert(project_id.clone(), contract_markdown.to_string());
        Ok(())
    }

    async fn configure_launch_scope(
        &self,
        project_id: &ProjectId,
        scope: BuilderLaunchScope,
    ) -> anvil_workers::Result<()> {
        self.scopes.write().await.insert(project_id.clone(), scope);
        Ok(())
    }

    async fn consult_side_thread(
        &self,
        _binding: &WorkspaceBinding,
        model: &str,
        question: &str,
    ) -> anvil_workers::Result<String> {
        Ok(format!("consult({model}): {question}"))
    }

    async fn run_ephemeral_specialist(
        &self,
        _binding: &WorkspaceBinding,
        spec: &anvil_workers::EphemeralHarnessRunSpec,
    ) -> anvil_workers::Result<anvil_workers::EphemeralHarnessRunOutput> {
        self.ephemeral_calls.lock().await.push(spec.clone());
        let resolved = self
            .ephemeral_resolved_model_override
            .lock()
            .await
            .clone()
            .unwrap_or_else(|| spec.model.clone());
        Ok(anvil_workers::EphemeralHarnessRunOutput {
            final_text: format!("ok:{}", spec.model),
            resolved_model: Some(resolved),
            input_tokens: 11,
            output_tokens: 7,
            cached_input_tokens: 3,
        })
    }

    async fn discover_external_sessions(
        &self,
        _project_id: &ProjectId,
        _binding: &WorkspaceBinding,
        _max_sessions: usize,
    ) -> anvil_workers::Result<Vec<ExternalSessionSummary>> {
        Ok(Vec::new())
    }

    async fn managed_thread_alive(&self, project_id: &ProjectId) -> anvil_workers::Result<bool> {
        Ok(!*self.exited.lock().await && self.snapshots.read().await.contains_key(project_id))
    }

    async fn ensure_managed_thread(
        &self,
        project_id: &ProjectId,
        binding: &WorkspaceBinding,
        model: &str,
    ) -> anvil_workers::Result<TrackedThread> {
        let tid = format!("mock-{}-{project_id}", self.harness.as_str());
        *self.exited.lock().await = false;
        let snap = ThreadSnapshot {
            project_id: project_id.clone(),
            thread_id: tid.clone(),
            worker_id: WorkerId::local(),
            harness_kind: self.harness,
            model: model.to_string(),
            requested_model: Some(model.to_string()),
            effective_permissions: None,
            session_ref: binding.path.clone(),
            is_busy: false,
            active_turn_id: None,
            provider_backoff: None,
            paired_state: None,
            active_tool: None,
            pending_steering: 0,
            pending_follow_up: 0,
            tool_calls_since_start: 0,
            input_tokens: 0,
            output_tokens: 0,
            cached_input_tokens: 0,
            rolling_summary: String::new(),
            last_reasoning_summary: None,
            last_assistant_text: None,
            updated_at: Utc::now(),
        };
        self.snapshots.write().await.insert(project_id.clone(), snap);
        Ok(TrackedThread::new_managed(
            tid,
            project_id.clone(),
            WorkerId::local(),
            self.harness,
            binding.path.clone(),
            model.to_string(),
        ))
    }

    async fn dispatch(
        &self,
        project_id: &ProjectId,
        mode: DispatchMode,
        message: &str,
    ) -> anvil_workers::Result<String> {
        if message == "reject" || !self.managed_thread_alive(project_id).await? {
            return Err(anvil_workers::WorkerError::ThreadNotRunning(
                project_id.to_string(),
            ));
        }
        self.dispatches
            .lock()
            .await
            .push((mode, message.to_string()));
        let tid = format!("mock-{}-{project_id}", self.harness.as_str());
        if let Some(snap) = self.snapshots.write().await.get_mut(project_id) {
            snap.is_busy = true;
            snap.active_tool = Some("shell".into());
        }
        let _ = self.events_tx.send(CanonicalThreadEvent::TurnStarted {
            project_id: project_id.clone(),
            thread_id: tid.clone(),
        });
        let _ = self.events_tx.send(CanonicalThreadEvent::ToolStarted {
            project_id: project_id.clone(),
            thread_id: tid.clone(),
            tool_call_id: "tc-1".into(),
            tool_name: "shell".into(),
            args_summary: "cargo test".into(),
        });
        let _ = self.events_tx.send(CanonicalThreadEvent::TokenUsageReported {
            project_id: project_id.clone(),
            thread_id: tid.clone(),
            worker_id: WorkerId::local(),
            harness_kind: self.harness,
            model: self.harness.default_model().to_string(),
            input_tokens: 300,
            output_tokens: 120,
            cached_input_tokens: 50,
        });

        if self.pause_for_question {
            let pid = project_id.clone();
            let tx = self.events_tx.clone();
            let h = self.harness;
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(20)).await;
                let _ = tx.send(CanonicalThreadEvent::UserInputRequested {
                    project_id: pid,
                    thread_id: tid,
                    worker_id: WorkerId::local(),
                    harness_kind: h,
                    request_id: "sub-q-1".into(),
                    title: "Choose implementation strategy".into(),
                    questions: vec![BuilderQuestionItem {
                        id: "q1".into(),
                        header: Some("Strategy".into()),
                        question: "Use async channel or mutex?".into(),
                        options: vec![BuilderQuestionOption {
                            label: "Async channel".into(),
                            description: Some("Non-blocking".into()),
                            recommended: true,
                        }],
                        multi_select: false,
                        allow_other: true,
                        is_secret: false,
                    }],
                });
            });
        }
        Ok(format!("dispatched:{message}"))
    }

    async fn respond_to_user_input(
        &self,
        project_id: &ProjectId,
        request_id: &str,
        resolution: BuilderUserInputResolution,
    ) -> anvil_workers::Result<()> {
        self.answered
            .lock()
            .await
            .push((request_id.to_string(), resolution));
        let tid = format!("mock-{}-{project_id}", self.harness.as_str());
        if let Some(snap) = self.snapshots.write().await.get_mut(project_id) {
            snap.is_busy = false;
            snap.active_tool = None;
            snap.last_assistant_text = Some("Implemented with async channel and tests pass.".into());
        }
        let _ = self.events_tx.send(CanonicalThreadEvent::UserInputResolved {
            project_id: project_id.clone(),
            thread_id: tid.clone(),
            request_id: request_id.to_string(),
            cancelled: false,
        });
        let _ = self.events_tx.send(CanonicalThreadEvent::ToolFinished {
            project_id: project_id.clone(),
            thread_id: tid.clone(),
            tool_call_id: "tc-1".into(),
            tool_name: "shell".into(),
            is_error: false,
            result_summary: "ok".into(),
        });
        let _ = self.events_tx.send(CanonicalThreadEvent::AgentSettled {
            project_id: project_id.clone(),
            thread_id: tid,
            aborted: false,
            last_assistant_text: Some("Implemented with async channel and tests pass.".into()),
        });
        Ok(())
    }

    async fn abort(&self, project_id: &ProjectId) -> anvil_workers::Result<()> {
        *self.aborted.lock().await += 1;
        self.snapshots.write().await.remove(project_id);
        Ok(())
    }

    async fn clear_queue(&self, _project_id: &ProjectId) -> anvil_workers::Result<()> {
        Ok(())
    }

    async fn thread_snapshot(
        &self,
        project_id: &ProjectId,
    ) -> anvil_workers::Result<Option<ThreadSnapshot>> {
        Ok(self.snapshots.read().await.get(project_id).cloned())
    }

    async fn take_delta_since_last_check(
        &self,
        project_id: &ProjectId,
    ) -> anvil_workers::Result<Option<(String, ThreadSnapshot)>> {
        Ok(self
            .snapshots
            .read()
            .await
            .get(project_id)
            .cloned()
            .map(|s| ("mock delta".to_string(), s)))
    }

    async fn shutdown_project(&self, project_id: &ProjectId) -> anvil_workers::Result<()> {
        *self.shutdowns.lock().await += 1;
        if let Some(snap) = self.snapshots.write().await.remove(project_id)
            && snap.is_busy
        {
            let _ = self.events_tx.send(CanonicalThreadEvent::AgentSettled {
                project_id: project_id.clone(),
                thread_id: snap.thread_id,
                aborted: true,
                last_assistant_text: None,
            });
        }
        Ok(())
    }
}

#[test]
fn split_contract_keeps_master_playbooks_out_of_subordinate_prompt() {
    let spec = MasterHarnessSpec::parse(DEFAULT_MASTER_PAIR_SPEC).unwrap();
    let unified = format!(
        "# Stack Contract\nShared rules.\n{MASTER_ACTIVE_PLAYBOOKS_PREFIX} master-driver-protocol, playbook-drive-gpt-6-3-astra {MASTER_ACTIVE_PLAYBOOKS_SUFFIX}\n{MASTER_ONLY_CONTRACT_START}\n## MASTER PLAYBOOKS\nDrive GPT-6.3 Astra cleanly.\n{MASTER_ONLY_CONTRACT_END}\n## Lease\nOwned: crates/**"
    );
    let playbooks = extract_active_playbooks_from_contract(&unified);
    assert_eq!(
        playbooks,
        vec![
            "master-driver-protocol".to_string(),
            "playbook-drive-gpt-6-3-astra".to_string()
        ]
    );

    let (master_md, sub_md) = split_master_and_subordinate_contract(&unified, &spec);
    assert!(master_md.contains("Drive GPT-6.3 Astra cleanly."));
    assert!(master_md.contains("anvil-drive send"));
    assert!(master_md.contains("HANDS-OFF SUPERVISOR MODE"));
    assert!(!master_md.contains(MASTER_ONLY_CONTRACT_START));

    assert!(!sub_md.contains("Drive GPT-6.3 Astra cleanly."));
    assert!(!sub_md.contains("anvil-drive"));
    assert!(sub_md.contains("Shared rules."));
    assert!(sub_md.contains("Owned: crates/**"));
    assert!(sub_md.contains("ANVIL SUBORDINATE EXECUTION ROLE"));
}

#[tokio::test]
async fn master_adapter_drives_subordinate_through_uds_bridge_and_tracks_paired_state() {
    let tmp = std::env::temp_dir().join(format!("anvil-master-test-{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();

    let mock_master = Arc::new(MockChildAdapter::new(HarnessKind::Claude, false));
    let mock_sub = Arc::new(MockChildAdapter::new(HarnessKind::Codex, true));

    let mut children: HashMap<HarnessKind, Arc<dyn WorkerHarnessAdapter>> = HashMap::new();
    children.insert(HarnessKind::Claude, mock_master.clone());
    children.insert(HarnessKind::Codex, mock_sub.clone());

    let adapter = MasterHarnessAdapter::with_child_adapters(tmp.clone(), children);
    let mut outer_rx = adapter.subscribe();

    let pid = ProjectId::new("demo-pair");
    let binding = WorkspaceBinding::local(tmp.to_string_lossy().to_string()).with_git_verified(true);

    let unified_contract = format!(
        "# Project Contract\n{MASTER_ACTIVE_PLAYBOOKS_PREFIX} master-driver-protocol, playbook-drive-gpt-6-3-astra {MASTER_ACTIVE_PLAYBOOKS_SUFFIX}\n{MASTER_ONLY_CONTRACT_START}\n## Playbook\nGuide Astra carefully.\n{MASTER_ONLY_CONTRACT_END}"
    );
    adapter.sync_stack_contract(&pid, &unified_contract).await.unwrap();
    adapter
        .configure_launch_scope(&pid, BuilderLaunchScope::default())
        .await
        .unwrap();

    let thread = adapter
        .ensure_managed_thread(&pid, &binding, "claude:claude-opus-5-5 -> codex:gpt-6.3-astra")
        .await
        .unwrap();
    assert_eq!(thread.harness_kind, HarnessKind::Master);
    assert_eq!(thread.model, "claude:claude-opus-5-5 -> codex:gpt-6.3-astra");
    let ps = thread.paired_state.expect("paired_state must be populated");
    assert_eq!(ps.master_harness, HarnessKind::Claude);
    assert_eq!(ps.subordinate_harness, HarnessKind::Codex);
    assert_eq!(ps.master_access, MasterAccessMode::HandsOffSupervisor);
    assert_eq!(
        ps.active_playbooks,
        vec![
            "master-driver-protocol".to_string(),
            "playbook-drive-gpt-6-3-astra".to_string()
        ]
    );

    // Hands-Off Supervisor on Claude must structurally block Edit/Write/NotebookEdit while passing driver env.
    let master_scope = mock_master.scopes.read().await.get(&pid).cloned().unwrap();
    assert_eq!(master_scope.access, LeaseAccess::ReadWrite);
    assert!(master_scope.disallowed_tools.iter().any(|t| t == "Edit"));
    assert!(master_scope.disallowed_tools.iter().any(|t| t == "Write"));
    let sock_path = PathBuf::from(master_scope.extra_env.get("ANVIL_DRIVER_SOCKET").unwrap());
    let token = master_scope.extra_env.get("ANVIL_DRIVER_TOKEN").unwrap().clone();
    let bin_dir = PathBuf::from(master_scope.extra_env.get("ANVIL_PREPEND_PATH").unwrap());
    assert!(bin_dir.join("anvil-drive").is_file());

    // Subordinate contract must NOT contain Master-only playbook text.
    let sub_contract = mock_sub.contracts.read().await.get(&pid).cloned().unwrap();
    assert!(!sub_contract.contains("Guide Astra carefully."));
    assert!(sub_contract.contains("ANVIL SUBORDINATE EXECUTION ROLE"));

    // Dispatch outer prompt to Master.
    adapter
        .dispatch(&pid, DispatchMode::Prompt, "Build feature X using Astra")
        .await
        .unwrap();

    // Simulate Master invoking `anvil-drive send "..." --wait` over the real UDS bridge.
    let send_resp = send_driver_bridge_request(
        &sock_path,
        &token,
        DriverBridgeRequest::Send {
            prompt: "Implement async channel in src/lib.rs".into(),
            mode: DispatchMode::Prompt,
            wait: true,
            timeout_secs: 5,
        },
    )
    .await
    .unwrap();
    assert!(send_resp.ok);
    assert_eq!(send_resp.outcome, "user_input_requested");
    assert_eq!(send_resp.pending_questions.len(), 1);
    assert_eq!(send_resp.pending_questions[0].request_id, "sub-q-1");

    // Simulate Master answering the subordinate's mid-turn question via `anvil-drive answer --wait`.
    let ans_resp = send_driver_bridge_request(
        &sock_path,
        &token,
        DriverBridgeRequest::Answer {
            request_id: "sub-q-1".into(),
            answers: vec![BuilderQuestionAnswer {
                question_id: "q1".into(),
                answers: vec!["Async channel".into()],
            }],
            cancel: false,
            reason: None,
            wait: true,
            timeout_secs: 5,
        },
    )
    .await
    .unwrap();
    assert!(ans_resp.ok);
    assert_eq!(ans_resp.outcome, "settled");
    assert!(ans_resp
        .assistant_text
        .as_deref()
        .unwrap_or("")
        .contains("async channel"));
    assert_eq!(
        ans_resp.diff.as_ref().unwrap().changed_files,
        vec!["src/lib.rs".to_string()]
    );

    // Wait briefly for event forwarders to update PairedHarnessState.
    tokio::time::sleep(Duration::from_millis(40)).await;
    let snap = adapter.thread_snapshot(&pid).await.unwrap().unwrap();
    let paired = snap.paired_state.as_ref().unwrap();
    assert_eq!(paired.handoff_count, 1);
    assert_eq!(paired.subordinate_status, ThreadStatus::Idle);
    assert_eq!(paired.subordinate_input_tokens, 300);
    assert_eq!(paired.subordinate_output_tokens, 120);
    // Master is still busy until Master itself settles!
    assert!(snap.is_busy);

    // Verify Subordinate settling did NOT emit an outer AgentSettled yet!
    let mut saw_outer_settled = false;
    while let Ok(ev) = outer_rx.try_recv() {
        if matches!(ev, CanonicalThreadEvent::AgentSettled { .. }) {
            saw_outer_settled = true;
        }
    }
    assert!(
        !saw_outer_settled,
        "subordinate settle must NOT settle the outer Master thread prematurely"
    );

    // Simulate Subordinate provider backoff propagation.
    let _ = mock_sub.events_tx.send(CanonicalThreadEvent::ProviderBackoff {
        project_id: pid.clone(),
        thread_id: "mock-codex-demo-pair".into(),
        backoff: ProviderBackoffState {
            reason: "Selected model is at capacity".into(),
            attempt: Some(1),
            max_attempts: Some(5),
            retry_delay_ms: Some(30_000),
            next_retry_at: None,
            updated_at: Utc::now(),
        },
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    let snap_bo = adapter.thread_snapshot(&pid).await.unwrap().unwrap();
    assert_eq!(
        snap_bo.paired_state.as_ref().unwrap().subordinate_status,
        ThreadStatus::Waiting
    );
    assert!(snap_bo.provider_backoff.is_some());

    let aborted = send_driver_bridge_request(&sock_path, &token, DriverBridgeRequest::Abort)
        .await
        .unwrap();
    assert!(aborted.ok);
    assert!(mock_sub.thread_snapshot(&pid).await.unwrap().is_none());
    let retry = send_driver_bridge_request(
        &sock_path,
        &token,
        DriverBridgeRequest::Send {
            prompt: "retry after abort".into(),
            mode: DispatchMode::Prompt,
            wait: false,
            timeout_secs: 5,
        },
    )
    .await
    .unwrap();
    assert!(retry.ok, "{retry:?}");
    assert!(mock_sub.managed_thread_alive(&pid).await.unwrap());

    // Abort must abort BOTH Master and Subordinate cleanly.
    adapter.abort(&pid).await.unwrap();
    assert_eq!(*mock_master.aborted.lock().await, 1);
    assert_eq!(*mock_sub.aborted.lock().await, 2);

    // Shutdown cleans up both children and removes the UDS socket file.
    adapter.shutdown_project(&pid).await.unwrap();
    assert_eq!(*mock_master.shutdowns.lock().await, 1);
    assert_eq!(*mock_sub.shutdowns.lock().await, 1);
    assert!(!sock_path.exists());

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn master_ephemeral_specialist_propagates_effort_allow_shell_and_single_prefixed_resolved_model()
{
    let tmp = std::env::temp_dir().join(format!("anvil-master-wi41-{}", Uuid::new_v4()));
    let ws = tmp.join("repo");
    std::fs::create_dir_all(&ws).unwrap();

    let mock_agy = Arc::new(MockChildAdapter::new(HarnessKind::Agy, false));
    let mock_claude = Arc::new(MockChildAdapter::new(HarnessKind::Claude, false));
    let mock_codex = Arc::new(MockChildAdapter::new(HarnessKind::Codex, false));

    let mut children: HashMap<HarnessKind, Arc<dyn WorkerHarnessAdapter>> = HashMap::new();
    children.insert(HarnessKind::Agy, mock_agy.clone());
    children.insert(HarnessKind::Claude, mock_claude.clone());
    children.insert(HarnessKind::Codex, mock_codex.clone());

    let adapter = MasterHarnessAdapter::with_child_adapters(tmp.join("contracts"), children);
    let binding = WorkspaceBinding::local(ws.to_string_lossy().to_string());

    // 1. Colon pair spec propagates effort & allow_shell and emits single-prefixed `agy/<model>`.
    *mock_agy.ephemeral_resolved_model_override.lock().await =
        Some("gemini-4-neon-xhigh".to_string());
    let out1 = adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "agy:gemini-4-neon:xhigh -> codex:gpt-6.3-astra:xhigh".into(),
                prompt: "audit master".into(),
                allow_web_research: true,
                allow_browseros: true,
                allow_shell: false,
                timeout_secs: 120,
            },
        )
        .await
        .expect("master ephemeral run 1 ok");
    assert_eq!(out1.resolved_model.as_deref(), Some("agy/gemini-4-neon-xhigh"));
    let agy_calls = mock_agy.ephemeral_calls.lock().await;
    assert_eq!(agy_calls.len(), 1);
    assert_eq!(agy_calls[0].model, "gemini-4-neon:xhigh");
    assert!(!agy_calls[0].allow_shell);
    drop(agy_calls);

    // 2. Slash-qualified pair spec & already-prefixed child output must NEVER double-prefix
    //    (e.g. `master:agy:...` or `agy/agy:...`).
    *mock_claude.ephemeral_resolved_model_override.lock().await =
        Some("master:claude:claude-opus-5-5:high".to_string());
    let out2 = adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "master/claude-cli/claude-opus-5-5:high -> codex/astra-xhigh".into(),
                prompt: "audit with shell".into(),
                allow_web_research: false,
                allow_browseros: false,
                allow_shell: true,
                timeout_secs: 180,
            },
        )
        .await
        .expect("master ephemeral run 2 ok");
    assert_eq!(
        out2.resolved_model.as_deref(),
        Some("claude/claude-opus-5-5:high"),
        "M1: resolved_model must be single-prefixed without master: or duplicate harness prefix"
    );
    let claude_calls = mock_claude.ephemeral_calls.lock().await;
    assert_eq!(claude_calls.len(), 1);
    assert_eq!(claude_calls[0].model, "claude-opus-5-5:high");
    assert!(claude_calls[0].allow_shell);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn master_recovers_from_dispatch_failure_and_eof_and_forwards_shutdown() {
    let tmp = std::env::temp_dir().join(format!("master-recovery-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();
    let master = Arc::new(MockChildAdapter::new(HarnessKind::Claude, false));
    let sub = Arc::new(MockChildAdapter::new(HarnessKind::Codex, false));
    let mut children: HashMap<HarnessKind, Arc<dyn WorkerHarnessAdapter>> = HashMap::new();
    children.insert(HarnessKind::Claude, master.clone());
    children.insert(HarnessKind::Codex, sub);
    let adapter = MasterHarnessAdapter::with_child_adapters(tmp.clone(), children);
    let pid = ProjectId::new("recovery");
    let binding = WorkspaceBinding::local(tmp.to_string_lossy().to_string());
    let spec = "claude:claude-opus-5-5 -> codex:gpt-6.3-astra";
    adapter
        .ensure_managed_thread(&pid, &binding, spec)
        .await
        .unwrap();
    assert!(
        adapter
            .dispatch(&pid, DispatchMode::Prompt, "reject")
            .await
            .is_err()
    );
    let snap = adapter.thread_snapshot(&pid).await.unwrap().unwrap();
    assert!(!snap.is_busy);
    assert_eq!(snap.paired_state.unwrap().master_status, ThreadStatus::Idle);
    adapter
        .dispatch(&pid, DispatchMode::Prompt, "retry")
        .await
        .unwrap();

    // EOF leaves a diagnostic snapshot behind.
    *master.exited.lock().await = true;
    assert!(master.thread_snapshot(&pid).await.unwrap().is_some());
    adapter
        .ensure_managed_thread(&pid, &binding, spec)
        .await
        .unwrap();
    assert_eq!(*master.shutdowns.lock().await, 1);
    let mut events = adapter.subscribe();
    adapter
        .dispatch(&pid, DispatchMode::Prompt, "after restart")
        .await
        .unwrap();
    adapter.shutdown_project(&pid).await.unwrap();
    let mut aborted = 0;
    while let Ok(event) = events.try_recv() {
        if matches!(
            event,
            CanonicalThreadEvent::AgentSettled { aborted: true, .. }
        ) {
            aborted += 1;
        }
    }
    assert_eq!(aborted, 1);
    std::fs::remove_dir_all(tmp).unwrap();
}
