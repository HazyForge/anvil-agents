use anvil_projects::{HarnessKind, ProjectId, TrackedThread, WorkerId, WorkspaceBinding};
use async_trait::async_trait;
use tokio::sync::broadcast;

use crate::error::Result;
use crate::runtime::HarnessCapabilities;
use crate::skills::BuilderLaunchScope;
use crate::types::{
    BuilderUserInputResolution, CanonicalThreadEvent, DispatchMode, EphemeralHarnessRunOutput,
    EphemeralHarnessRunSpec, ExternalSessionSummary, RawHarnessEmit, ThreadSnapshot,
    WorkspaceCheckResult, WorkspaceEvidence,
};

/// Universal harness-agnostic worker adapter port.
///
/// Implementations live behind `(worker_id, harness_kind)` so `PiLocalAdapter` (`"local"`, `Pi`)
/// and `CodexLocalAdapter` (`"local"`, `Codex`) run side-by-side while `Claude`, `OpenCode`,
/// and future remote worker transports drop in without modifying the Project Floor Agent or Outside Stack.
#[async_trait]
pub trait WorkerHarnessAdapter: Send + Sync {
    fn worker_id(&self) -> &WorkerId;
    fn harness_kind(&self) -> HarnessKind;

    /// Declare this harness's exact wire transport, contract-injection strategy, and native vs emulated capabilities.
    fn capabilities(&self) -> HarnessCapabilities;

    /// Attach the owning [`crate::registry::WorkloadAdmissionHandle`] so local adapters with
    /// internal follow-up queues enforce self-update drain and Global Pause admission policy
    /// atomically without launching queued turns outside admission (`wi-68` / M2).
    fn attach_admission_handle(&self, _handle: crate::registry::WorkloadAdmissionHandle) {}

    /// Toggle whether Anvil-managed threads are persisted into the harness's external app/CLI
    /// session history (e.g., Codex `thread/start { ephemeral: !persist }`).
    /// Returns `Ok(true)` when supported by this adapter, or `Ok(false)` otherwise.
    async fn set_persist_external_sessions(&self, _persist: bool) -> Result<bool> {
        Ok(false)
    }

    /// Subscribe to live normalized events from all managed threads on this adapter.
    fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent>;

    /// Subscribe to 100% of substantive raw JSONL records emitted by managed threads on this adapter.
    fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit>;

    /// Check whether a workspace path exists on this worker and inspect its git metadata.
    async fn verify_workspace(&self, path: &str) -> Result<WorkspaceCheckResult>;

    /// Gather real `git status`, `git diff --stat`, changed files, and recent commits from `path`.
    async fn inspect_workspace_diff(&self, path: &str) -> Result<WorkspaceEvidence>;

    /// Gather uncommitted AND committed changes since `baseline_commit` (when provided) on the
    /// executing node so modified-file tracking never misses committed files (Cross-Node #7).
    async fn inspect_workspace_diff_with_baseline(
        &self,
        path: &str,
        _baseline_commit: Option<&str>,
    ) -> Result<WorkspaceEvidence> {
        self.inspect_workspace_diff(path).await
    }

    /// Create (if needed) and initialize a git repository at `path` on this worker.
    async fn init_git_workspace(&self, path: &str) -> Result<WorkspaceBinding>;

    /// Persist/update the dynamic project stack contract injected into the builder's system prompt
    /// (preserving KV-cache prefix without adding extra tools to the builder harness).
    async fn sync_stack_contract(
        &self,
        project_id: &ProjectId,
        contract_markdown: &str,
    ) -> Result<()>;

    /// Configure the low-pollution launch isolation & skill-composition scope (`LeaseAccess`,
    /// `ContextPolicy`, composed `skills`, tool allow/deny lists) for `project_id`'s managed thread.
    ///
    /// Adapters MUST enforce every requested restriction or return an explicit error refusing
    /// unenforceable restrictions (no silent no-op fallback).
    async fn configure_launch_scope(
        &self,
        project_id: &ProjectId,
        scope: BuilderLaunchScope,
    ) -> Result<()>;

    /// Run a read-only, ephemeral side-thread consultation inside `binding` without disturbing the
    /// active managed builder thread.
    async fn consult_side_thread(
        &self,
        binding: &WorkspaceBinding,
        model: &str,
        question: &str,
    ) -> Result<String>;

    /// Run a read-only, ephemeral, isolated Specialist Agent execution inside `binding` with
    /// optional public web research & BrowserOS neo MCP capabilities, returning final assistant
    /// text plus real token telemetry without disturbing the project's active builder thread.
    async fn run_ephemeral_specialist(
        &self,
        binding: &WorkspaceBinding,
        spec: &EphemeralHarnessRunSpec,
    ) -> Result<EphemeralHarnessRunOutput> {
        let final_text = self
            .consult_side_thread(binding, &spec.model, &spec.prompt)
            .await?;
        Ok(EphemeralHarnessRunOutput {
            final_text,
            resolved_model: (!spec.model.trim().is_empty()).then(|| spec.model.trim().to_string()),
            input_tokens: 0,
            output_tokens: 0,
            cached_input_tokens: 0,
        })
    }

    /// Discover recent external (user-launched) sessions in `binding` read-only with compact summaries.
    async fn discover_external_sessions(
        &self,
        project_id: &ProjectId,
        binding: &WorkspaceBinding,
        max_sessions: usize,
    ) -> Result<Vec<ExternalSessionSummary>>;

    /// Ensure one dedicated Anvil-managed builder thread is running for `project_id` in `binding`.
    async fn ensure_managed_thread(
        &self,
        project_id: &ProjectId,
        binding: &WorkspaceBinding,
        model: &str,
    ) -> Result<TrackedThread>;

    /// Deliver work or redirection (`prompt`, `follow_up`, or `steer`) to `project_id`'s managed thread.
    async fn dispatch(
        &self,
        project_id: &ProjectId,
        mode: DispatchMode,
        message: &str,
    ) -> Result<String>;

    /// Answer or cancel a live mid-turn user-input request emitted by `project_id`'s managed thread.
    async fn respond_to_user_input(
        &self,
        _project_id: &ProjectId,
        request_id: &str,
        _resolution: BuilderUserInputResolution,
    ) -> Result<()> {
        Err(crate::error::WorkerError::Process(format!(
            "harness `{}` does not support mid-turn user input replies (request_id={request_id})",
            self.harness_kind()
        )))
    }

    /// Abort the currently running turn on `project_id`'s managed thread.
    async fn abort(&self, project_id: &ProjectId) -> Result<()>;

    /// Clear any pending steering or follow-up queue on `project_id`'s managed thread.
    async fn clear_queue(&self, project_id: &ProjectId) -> Result<()>;

    /// A retained diagnostic snapshot can outlive the underlying process.
    async fn managed_thread_alive(&self, project_id: &ProjectId) -> Result<bool> {
        Ok(self.thread_snapshot(project_id).await?.is_some())
    }

    /// Read the current compact runtime snapshot of `project_id`'s managed thread (if running).
    async fn thread_snapshot(&self, project_id: &ProjectId) -> Result<Option<ThreadSnapshot>>;

    /// List snapshots for all currently managed threads on this adapter, verifying subprocess
    /// liveness (`is_alive`) so dead/crashed processes never falsely report `is_busy = true` (AA-003/AA-004).
    async fn list_active_snapshots(&self) -> Vec<ThreadSnapshot> {
        Vec::new()
    }

    /// Drain new compact delta entries since the Project Floor Agent's last inspection.
    async fn take_delta_since_last_check(
        &self,
        project_id: &ProjectId,
    ) -> Result<Option<(String, ThreadSnapshot)>>;

    /// Gracefully stop the managed builder subprocess for `project_id` (e.g. on reset or shutdown).
    async fn shutdown_project(&self, project_id: &ProjectId) -> Result<()>;
}
