import type {
  ProjectProductSpecResponse,
  ResolveProductSpecChangeRequest,
  ResolveProductSpecChangeResponse,
  StageProductSpecChangeRequest,
  StageProductSpecChangesResponse,
} from "@anvil/ui";
import type {
  GlobalPauseActionResultDto,
  GlobalPauseStateDto,
  ActiveSessionDto,
  AgentDirectoryDto,
  AgentEntityDescriptorDto,
  AgentPrivilege,
  ArchiveEventsResultDto,
  AuthScope,
  AvailableSkillInfo,
  BrowserHandoffFrameDto,
  BrowserHandoffInput,
  BrowserHandoffSessionDto,
  StartHarnessLoginRequest,
  BuildingDebugSnapshotDto,
  BuiltinProcessContextSpec,
  BurstConfigDto,
  ChatArchiveSearchHit,
  ChatStackSummary,
  CheckpointRecoveryAssessmentDto,
  CheckpointResumeResultDto,
  ClusterCapacityReportDto,
  ClusterDoctorReport,
  ClusterResourcesSnapshot,
  ClusterUpdatePolicyDto,
  ClusterUpdateRollbackResponseDto,
  ClusterUpdateRolloutResponseDto,
  ClusterUpdateStatusDto,
  ComposableContext,
  ComposedContextsPreviewResponse,
  ContextCompositionReportDto,
  CreateCustomEntityRequestDto,
  EfficiencyArchitectResultDto,
  EntityAttachedToolDto,
  BuiltinAttachedToolCatalogEntryDto,
  UpsertEntityAttachedToolRequestDto,
  InterAgentMessageDto,
  InterAgentRouteRequestDto,
  PromptMutationOutcomeDto,
  PromptOverrideDto,
  PromptOverrideRevisionDto,
  SystemPromptCatalogDto,
  DaemonClusterSnapshot,
  DaemonHealthSnapshot,
  DailyUsageAnalyticsDto,
  EditorOption,
  EventArchiveMetaDto,
  EventArchiveOverviewDto,
  ExecutionCheckpointDto,
  ExecutionInboxDto,
  FileVisualDiff,
  FsTreeEntryViz,
  GlobalGoalDto,
  GoalDirectorConfigDto,
  GoalDirectorOverviewDto,
  GoalDispatchDto,
  QuotaDrainCampaignDto,
  QuotaResetNoticeIngestRequestDto,
  HarnessCapabilitiesSnapshot,
  HarnessEventRecordSnapshot,
  HistoricalBranchResultDto,
  InboxStewardConfigDto,
  InterventionActionDto,
  MasterPairPreset,
  ModelExpertiseEntryDto,
  InterventionRecordDto,
  LocalDirBrowseListing,
  MessageTraceDto,
  MessageTraceSummaryDto,
  OpenInEditorResult,
  OpsCodeRunDto,
  PairedDeviceDto,
  PairingCodeDto,
  ProfileCatalogDto,
  ProfileSeedMode,
  ProjectMetaSnapshot,
  ProjectAgentTuning,
  ProjectPropertiesSnapshot,
  QuestionAnswer,
  ArtifactPurgeSummary,
  ArtifactRetentionName,
  ProjectArtifactRecord,
  QuestionPromptWidget,
  ReconciliationStrategy,
  RecordedSimulation,
  ReplyContextDto,
  RuntimeProfileDto,
  RuntimeSnapshotDto,
  SavedRecordingMeta,
  ScheduledTaskSnapshot,
  ServerWireMsg,
  SimulationStatus,
  StudioRuntimeModeDto,
  SubscriptionQuotasSnapshot,
  VoiceBriefingAgendaDto,
  VoiceCallChannel,
  VoiceCallRecordDto,
  VoiceConfigDto,
  VoiceConfigUpdateDto,
  VoiceProviderKind,
  VoiceSessionBootstrapDto,
  VoiceToolExecResponseDto,
  AgentProfileSnapshot,
  StackLeaseSnapshot,
  TrackedThreadSnapshot,
  WorkItemDetailDto,
  WorkItemSummaryRow,
  WorkVerificationEvidenceDto,
  WorkspaceBindingSnapshot,
  WorkspaceEvidenceSnapshot,
  WorkspaceSyncConflictDto,
  WorkspaceSyncResolution,
  WorktreeViz,
} from "./types";

const resolveDefaultVizBase = (): string => {
  const envUrl = import.meta.env.VITE_ANVIL_VIZ_URL as string | undefined;
  if (envUrl && envUrl.trim().length > 0) {
    return envUrl.replace(/\/+$/, "");
  }
  if (typeof window === "undefined") {
    return "http://127.0.0.1:4177";
  }
  const { protocol, hostname, port, origin } = window.location;
  // When running via Vite dev server (:5177), talk to sibling Rust anvil-viz-server (:4177).
  // When served directly by anvil-viz-server (or behind any DNS/proxy), stay same-origin.
  if (port === "5177") {
    return `${protocol}//${hostname || "127.0.0.1"}:4177`;
  }
  return origin;
};

export const SERVER_HTTP_BASE = resolveDefaultVizBase();

export const SERVER_WS_URL = SERVER_HTTP_BASE.replace(/^http/, "ws") + "/ws";

async function getJson<T = unknown>(path: string): Promise<T> {
  const res = await fetch(`${SERVER_HTTP_BASE}${path}`);
  const data = await res.json().catch(() => ({}));
  if (!res.ok) {
    throw new Error((data as { error?: string }).error ?? `HTTP ${res.status}`);
  }
  return data as T;
}

async function postJson<T = unknown>(path: string, body: unknown = {}): Promise<T> {
  const res = await fetch(`${SERVER_HTTP_BASE}${path}`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) {
    throw new Error((data as { error?: string }).error ?? `HTTP ${res.status}`);
  }
  return data as T;
}

async function deleteJson<T = unknown>(path: string): Promise<T> {
  const res = await fetch(`${SERVER_HTTP_BASE}${path}`, {
    method: "DELETE",
  });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) {
    throw new Error((data as { error?: string }).error ?? `HTTP ${res.status}`);
  }
  return data as T;
}

export const bridgeApi = {
  sendMessage: (
    content: string,
    sender = "user",
    source_surface?: string,
    origin_node?: string,
    target_worker?: string | null,
    destination?: string | null,
    idempotency_key?: string | null,
    reply_context?: ReplyContextDto | null
  ) =>
    postJson("/api/messages", {
      content,
      sender,
      ...(source_surface ? { source_surface } : {}),
      ...(origin_node ? { origin_node } : {}),
      ...(target_worker ? { target_worker } : {}),
      ...(destination ? { destination } : {}),
      ...(idempotency_key ? { idempotency_key } : {}),
      ...(reply_context ? { reply_context } : {}),
    }),
  retryMessageProcessing: (message_id: string, destination?: string | null) =>
    postJson<{ ok: boolean; result: Record<string, unknown> }>("/api/chat/retry", {
      message_id,
      ...(destination ? { destination } : {}),
    }),
  listChats: (limit = 50) =>
    getJson<{ ok: boolean; chats: ChatStackSummary[] }>(
      `/api/chats?limit=${encodeURIComponent(String(limit))}`
    ),
  createChat: (title?: string) =>
    postJson<{ ok: boolean; chat: ChatStackSummary }>(
      "/api/chats",
      title && title.trim().length > 0 ? { title: title.trim() } : {}
    ),
  searchChatArchive: (
    q: string,
    opts?: { destination?: string; exclude_destination?: string; limit?: number }
  ) => {
    const params = new URLSearchParams({ q });
    if (opts?.destination) params.set("destination", opts.destination);
    if (opts?.exclude_destination) params.set("exclude_destination", opts.exclude_destination);
    if (opts?.limit) params.set("limit", String(opts.limit));
    return getJson<{ ok: boolean; query: string; hits: ChatArchiveSearchHit[] }>(
      `/api/chats/search?${params.toString()}`
    );
  },
  getCatalog: () =>
    getJson<{
      ok: boolean;
      building_slots: string[];
      default_codex_model: string;
      default_agy_model: string;
      harnesses: HarnessCapabilitiesSnapshot[];
      master_presets: MasterPairPreset[];
      models: ModelExpertiseEntryDto[];
    }>("/api/catalog"),
  runOpsCode: (opts: {
    code: string;
    language?: string;
    target_node?: string;
    cwd?: string;
    timeout_secs?: number;
    args?: string[];
  }) => postJson<{ ok: boolean; result: unknown }>("/api/ops/run", opts),
  cancelOpsCode: (exec_id: string) =>
    postJson<{ ok: boolean; message: string }>("/api/ops/cancel", { exec_id }),
  captureBrowserHandoffFrame: (sessionId: string) =>
    getJson<{ ok: boolean; frame: BrowserHandoffFrameDto }>(
      `/api/browser/handoffs/${encodeURIComponent(sessionId)}/frame`
    ),
  dispatchBrowserHandoffInput: (sessionId: string, input: BrowserHandoffInput) =>
    postJson<{ ok: boolean; frame: BrowserHandoffFrameDto }>(
      `/api/browser/handoffs/${encodeURIComponent(sessionId)}/input`,
      input
    ),
  relayBrowserOAuthCallback: (sessionId: string, callback_url: string) =>
    postJson<{ ok: boolean; message: string }>(
      `/api/browser/handoffs/${encodeURIComponent(sessionId)}/relay-oauth`,
      { callback_url }
    ),
  completeBrowserHandoff: (sessionId: string, note?: string) =>
    postJson<{ ok: boolean; session: BrowserHandoffSessionDto }>(
      `/api/browser/handoffs/${encodeURIComponent(sessionId)}/complete`,
      note ? { note } : {}
    ),
  closeBrowserHandoff: (sessionId: string) =>
    postJson<{ ok: boolean; session: BrowserHandoffSessionDto }>(
      `/api/browser/handoffs/${encodeURIComponent(sessionId)}/close`,
      {}
    ),
  startHarnessLogin: (req: StartHarnessLoginRequest) =>
    postJson<{ ok: boolean; session: BrowserHandoffSessionDto }>(
      "/api/browser/handoffs/login",
      req
    ),
  verifyBrowserHandoffAuth: (sessionId: string) =>
    postJson<{ ok: boolean; session: BrowserHandoffSessionDto }>(
      `/api/browser/handoffs/${encodeURIComponent(sessionId)}/verify`,
      {}
    ),
  flushBurst: () => postJson("/api/messages/flush"),
  updateBurstConfig: (cfg: BurstConfigDto) => postJson("/api/messages/config", cfg),
  seedWorkspace: () => postJson("/api/projects/seed-workspace"),
  listProfiles: () =>
    getJson<{ ok: boolean; catalog: ProfileCatalogDto }>("/api/profiles"),
  createProfile: (payload: {
    name: string;
    description?: string;
    tags?: string[];
    seed_mode?: ProfileSeedMode;
    source_profile_id?: string;
    source_snapshot_id?: string;
    switch_immediately?: boolean;
  }) =>
    postJson<{ ok: boolean; catalog: ProfileCatalogDto }>(
      "/api/profiles/create",
      payload
    ),
  switchProfile: (profile_id: string) =>
    postJson<{ ok: boolean; catalog: ProfileCatalogDto }>(
      "/api/profiles/switch",
      { profile_id }
    ),
  updateProfile: (payload: {
    profile_id: string;
    name?: string;
    description?: string;
    tags?: string[];
  }) =>
    postJson<{ ok: boolean; profile: RuntimeProfileDto }>(
      "/api/profiles/update",
      payload
    ),
  deleteProfile: (profile_id: string) =>
    postJson<{ ok: boolean; catalog: ProfileCatalogDto }>(
      "/api/profiles/delete",
      { profile_id }
    ),
  captureSnapshot: (payload?: {
    name?: string;
    description?: string;
    tags?: string[];
    incremental?: boolean;
    base_snapshot_id?: string | null;
  }) =>
    postJson<{ ok: boolean; snapshot: RuntimeSnapshotDto }>(
      "/api/snapshots/capture",
      payload ?? {}
    ),
  restoreSnapshot: (snapshot_id: string, backup_current = false) =>
    postJson<{ ok: boolean; catalog: ProfileCatalogDto }>(
      "/api/snapshots/restore",
      { snapshot_id, backup_current }
    ),
  updateSnapshot: (payload: {
    snapshot_id: string;
    name?: string;
    description?: string;
    tags?: string[];
  }) =>
    postJson<{ ok: boolean; snapshot: RuntimeSnapshotDto }>(
      "/api/snapshots/update",
      payload
    ),
  deleteSnapshot: (snapshot_id: string) =>
    postJson<{ ok: boolean; catalog: ProfileCatalogDto }>(
      "/api/snapshots/delete",
      { snapshot_id }
    ),
  getStateSnapshot: () =>
    getJson<Extract<ServerWireMsg, { kind: "snapshot" }>>("/api/state"),
  getMetadataSnapshot: () =>
    getJson<Extract<ServerWireMsg, { kind: "snapshot" }>>("/api/state?include_events=false"),
  listEventArchives: () =>
    getJson<{ ok: boolean; overview: EventArchiveOverviewDto }>("/api/events/archives"),
  archiveEvents: (opts?: { name?: string; note?: string; keep_recent?: number }) =>
    postJson<{ ok: boolean; result: ArchiveEventsResultDto }>("/api/events/archive", opts ?? {}),
  clearEventArchiveWatermark: () =>
    postJson<{ ok: boolean; reloaded: boolean }>("/api/events/archives/clear-watermark", {}),
  getEventArchive: (id: string) =>
    getJson<RecordedSimulation>(`/api/events/archives/${encodeURIComponent(id)}`),
  deleteEventArchive: (id: string) =>
    deleteJson<{ ok: boolean; deleted: boolean; id: string }>(
      `/api/events/archives/${encodeURIComponent(id)}`
    ),
  exportRecording: () => getJson<RecordedSimulation>("/api/recording"),
  listRecordings: () =>
    getJson<{ ok: boolean; recordings: SavedRecordingMeta[] }>("/api/recordings"),
  getRecording: (id: string) =>
    getJson<RecordedSimulation>(`/api/recordings/${encodeURIComponent(id)}`),
  saveCurrentRecording: (opts?: {
    name?: string;
    description?: string;
    source?: string;
    tags?: string[];
  }) =>
    postJson<{ ok: boolean; recording: SavedRecordingMeta }>(
      "/api/recordings/save-current",
      opts ?? {}
    ),
  saveRemoteWorkerWalkthrough: () =>
    postJson<{ ok: boolean; recording: SavedRecordingMeta }>(
      "/api/recordings/save-remote-worker-walkthrough"
    ),
  deleteRecording: (id: string) =>
    deleteJson<{ ok: boolean; deleted: boolean; id: string }>(
      `/api/recordings/${encodeURIComponent(id)}`
    ),
  startFullLifecycleSim: () =>
    postJson<{ ok: boolean; simulation: SimulationStatus }>("/api/simulations/full-lifecycle/start"),
  startParallelTwoSim: () =>
    postJson<{ ok: boolean; simulation: SimulationStatus }>("/api/simulations/parallel-two/start"),
  startParallelChatsSim: () =>
    postJson<{ ok: boolean; simulation: SimulationStatus }>("/api/simulations/parallel-chats/start"),
  startCavemanParallelSim: () =>
    postJson<{ ok: boolean; simulation: SimulationStatus }>("/api/simulations/caveman-parallel/start"),
  startHazySitesRedesignSim: () =>
    postJson<{ ok: boolean; simulation: SimulationStatus }>("/api/simulations/hazy-sites-redesign/start"),
  stopSimulation: () =>
    postJson<{ ok: boolean; simulation: SimulationStatus }>("/api/simulations/stop"),
  exitSimulationIsolation: (delete_sim_profile = false) =>
    postJson<{ ok: boolean; runtime_mode: StudioRuntimeModeDto }>(
      "/api/simulations/exit-isolation",
      { delete_sim_profile }
    ),
  getSimulationStatus: () => getJson<SimulationStatus>("/api/simulations/status"),
  listDevices: () => getJson<{ ok: boolean; devices: PairedDeviceDto[] }>("/api/devices"),
  createPairingCode: (opts?: {
    label?: string;
    surface?: string;
    ttl_secs?: number;
    scopes?: AuthScope[];
  }) => postJson<{ ok: boolean; pairing: PairingCodeDto }>("/api/devices/pair", opts ?? {}),
  updateDeviceScopes: (device_id: string, scopes: AuthScope[]) =>
    postJson<{ ok: boolean; device: PairedDeviceDto }>(
      `/api/devices/${encodeURIComponent(device_id)}/scopes`,
      { scopes }
    ),
  revokeDevice: (device_id: string) =>
    postJson<{ ok: boolean; message: string }>(
      `/api/devices/${encodeURIComponent(device_id)}/revoke`,
      {}
    ),
  listActiveSessions: () =>
    getJson<{ ok: boolean; sessions: ActiveSessionDto[] }>("/api/sessions"),
  disconnectSession: (session_id: string) =>
    postJson<{ ok: boolean; message: string }>(
      `/api/sessions/${encodeURIComponent(session_id)}/disconnect`,
      {}
    ),
  listWorkspaceSyncConflicts: (project_id?: string | null) =>
    getJson<{ ok: boolean; conflicts: WorkspaceSyncConflictDto[] }>(
      project_id
        ? `/api/workspace/conflicts?project_id=${encodeURIComponent(project_id)}`
        : "/api/workspace/conflicts"
    ),
  resolveWorkspaceSyncConflict: (
    conflict_id: string,
    resolution: WorkspaceSyncResolution
  ) =>
    postJson<{ ok: boolean; result: Record<string, unknown> }>(
      `/api/workspace/conflicts/${encodeURIComponent(conflict_id)}/resolve`,
      { resolution }
    ),
  reconcileCluster: (strategy: ReconciliationStrategy) =>
    postJson<{ ok: boolean; reconciliation: Record<string, unknown> }>(
      "/api/cluster/reconcile",
      { strategy }
    ),
  registerProject: (id: string, name: string, summary: string, default_agent = "codex") =>
    postJson("/api/projects", { id, name, summary, default_agent }),
  enqueueWork: (project_id: string, title: string, priority = 0) =>
    postJson<{ work_id: string }>("/api/projects/enqueue", {
      project_id,
      title,
      prompt: title,
      priority,
    }),
  claimNext: (project_id: string) =>
    postJson<{ work_id: string | null }>("/api/projects/claim", { project_id }),
  updateProgress: (project_id: string, work_id: string, progress: string) =>
    postJson("/api/projects/progress", { project_id, work_id, progress }),
  steer: (project_id: string, directive: string, work_id?: string) =>
    postJson("/api/projects/steer", { project_id, directive, work_id }),
  complete: (
    project_id: string,
    work_id: string,
    result_summary: string,
    updated_project_summary?: string
  ) =>
    postJson("/api/projects/complete", {
      project_id,
      work_id,
      result_summary,
      updated_project_summary,
    }),
  cancel: (project_id: string, reason: string, work_id?: string) =>
    postJson("/api/projects/cancel", { project_id, reason, work_id }),
  rerouteWork: (from_project_id: string, work_id: string, to_project_id: string) =>
    postJson<{ work_id: string }>("/api/projects/reroute", {
      from_project_id,
      work_id,
      to_project_id,
    }),
  writeKb: (project_id: string, slug: string, title: string, content: string) =>
    postJson("/api/projects/kb", { project_id, slug, title, content }),
  bindWorkspace: (project_id: string, path: string, worker_id = "local") =>
    postJson<{ ok: boolean; binding: WorkspaceBindingSnapshot }>("/api/projects/workspace/bind", {
      project_id,
      worker_id,
      path,
    }),
  initScratchWorkspace: (project_id: string, worker_id = "local", path?: string) =>
    postJson<{ ok: boolean; binding: WorkspaceBindingSnapshot }>(
      "/api/projects/workspace/init-scratch",
      { project_id, worker_id, path: path || null }
    ),
  syncWorkspace: (
    project_id: string,
    target_worker: string,
    promote_primary = true,
    source_worker?: string,
    opts?: { force_overwrite?: boolean; create_backup_ref?: boolean }
  ) =>
    postJson<{
      ok: boolean;
      report: {
        project_id: string;
        source_worker: string;
        target_worker: string;
        target_label: string;
        target_path: string;
        branch?: string | null;
        head_commit?: string | null;
        has_dirty_snapshot: boolean;
        bytes_transferred: number;
        incremental: boolean;
        skipped_up_to_date: boolean;
        restored_files_count: number;
      };
    }>("/api/projects/workspace/sync", {
      project_id,
      target_worker,
      source_worker: source_worker || null,
      promote_primary,
      ...(opts?.force_overwrite !== undefined ? { force_overwrite: opts.force_overwrite } : {}),
      ...(opts?.create_backup_ref !== undefined
        ? { create_backup_ref: opts.create_backup_ref }
        : {}),
    }),
  dismissGitRepo: (project_id: string) =>
    postJson("/api/projects/workspace/dismiss", { project_id }),
  getGlobalPause: () => getJson<GlobalPauseStateDto>("/api/runtime/pause"),
  pauseAll: (reason?: string, abortActive = true) =>
    postJson<GlobalPauseActionResultDto>("/api/runtime/pause", {
      reason,
      abort_active: abortActive,
    }),
  resumeAll: () => postJson<GlobalPauseActionResultDto>("/api/runtime/resume"),
  setBuilderPaused: (project_id: string, paused: boolean) =>
    postJson("/api/projects/builder/pause", { project_id, paused }),
  setProjectMachineLock: (project_id: string, locked: boolean) =>
    postJson<{ ok: boolean; properties: ProjectPropertiesSnapshot }>(
      "/api/projects/machine-lock",
      { project_id, locked }
    ),
  setProjectFocusOrder: (project_ids: string[]) =>
    postJson<{ ok: boolean; project_ids: string[] }>(
      "/api/projects/focus-order",
      { project_ids }
    ),
  setBuilderHarness: (project_id: string, harness: string, model?: string) =>
    postJson<{ ok: boolean; properties: ProjectPropertiesSnapshot }>("/api/projects/builder/harness", {
      project_id,
      harness,
      model: model ?? null,
    }),
  getHarnesses: () =>
    getJson<{
      ok: boolean;
      harnesses: HarnessCapabilitiesSnapshot[];
      master_presets?: import("./types").MasterPairPreset[];
    }>("/api/harnesses"),
  setHarnessPersistSessions: (harness: string, persist: boolean) =>
    postJson<{ ok: boolean; harnesses: HarnessCapabilitiesSnapshot[] }>("/api/harnesses/persist-sessions", {
      harness,
      persist,
    }),
  getBuildingModels: () =>
    getJson<{ ok: boolean; models: Record<string, string>; default_model: string }>(
      "/api/models/buildings"
    ),
  setBuildingModel: (slot: string, model: string | null) =>
    postJson<{ ok: boolean; models: Record<string, string>; default_model: string }>(
      "/api/models/building",
      {
        slot,
        model: model && model.trim() ? model.trim() : null,
      }
    ),
  getDaemonStatus: () =>
    getJson<{ attached: boolean; daemon: DaemonHealthSnapshot | null }>("/api/daemon/status"),
  getDaemonCluster: () =>
    getJson<{ attached: boolean; cluster: DaemonClusterSnapshot | null }>("/api/daemon/cluster"),
  getEditors: () =>
    getJson<{ ok: boolean; editors: EditorOption[] }>("/api/editors"),
  browseLocalFs: (path?: string) =>
    getJson<{ ok: boolean; listing: LocalDirBrowseListing }>(
      path ? `/api/fs/browse?path=${encodeURIComponent(path)}` : "/api/fs/browse"
    ),
  openInEditor: (
    project_id: string,
    path: string,
    editor?: string,
    worktree_path?: string
  ) =>
    postJson<{ ok: boolean; opened: OpenInEditorResult }>("/api/projects/open-in-editor", {
      project_id,
      path,
      editor: editor && editor !== "auto" ? editor : null,
      worktree_path: worktree_path ?? null,
    }),
  abortBuilder: (project_id: string) =>
    postJson("/api/projects/builder/abort", { project_id }),
  triggerFeeder: (project_id: string, reason?: string) =>
    postJson("/api/projects/builder/trigger", { project_id, reason }),
  getProjectThreads: (project_id: string) =>
    getJson<{ ok: boolean; threads: TrackedThreadSnapshot[]; live_snapshot: unknown }>(
      `/api/projects/threads?project_id=${encodeURIComponent(project_id)}`
    ),
  getProjectHarnessEvents: (project_id: string, after_seq = 0, limit = 200) =>
    getJson<{ ok: boolean; count: number; events: HarnessEventRecordSnapshot[] }>(
      `/api/projects/harness-events?project_id=${encodeURIComponent(project_id)}&after_seq=${after_seq}&limit=${limit}`
    ),
  getProjectEvidence: (project_id: string) =>
    getJson<{ ok: boolean; evidence: WorkspaceEvidenceSnapshot | null }>(
      `/api/projects/evidence?project_id=${encodeURIComponent(project_id)}`
    ),
  getProjectFsTree: (
    project_id: string,
    worktree_path?: string,
    worker_id?: string,
    workspace_path?: string
  ) => {
    const params = new URLSearchParams({ project_id });
    if (worker_id) params.set("worker_id", worker_id);
    if (workspace_path) params.set("workspace_path", workspace_path);
    if (worktree_path) params.set("worktree_path", worktree_path);
    return getJson<{
      ok: boolean;
      project_id: string;
      worker_id?: string;
      workspace_path: string;
      entries: FsTreeEntryViz[];
      worktrees?: WorktreeViz[];
    }>(`/api/projects/fs-tree?${params.toString()}`);
  },
  getProjectFileDiff: (
    project_id: string,
    path: string,
    worktree_path?: string,
    worker_id?: string,
    workspace_path?: string
  ) => {
    const params = new URLSearchParams({ project_id, path });
    if (worker_id) params.set("worker_id", worker_id);
    if (workspace_path) params.set("workspace_path", workspace_path);
    if (worktree_path) params.set("worktree_path", worktree_path);
    return getJson<{ ok: boolean; diff: FileVisualDiff }>(
      `/api/projects/file-diff?${params.toString()}`
    );
  },
  checkoutWorktree: (project_id: string, worktree_path: string) =>
    postJson<{
      ok: boolean;
      project_id: string;
      binding: WorkspaceBindingSnapshot;
      worktrees: WorktreeViz[];
      entries: FsTreeEntryViz[];
    }>("/api/projects/worktrees/checkout", {
      project_id,
      worktree_path,
    }),
  deleteWorktree: (project_id: string, worktree_path: string, force = false) =>
    postJson<{
      ok: boolean;
      project_id: string;
      deleted_path: string;
      active_workspace_path: string;
      worktrees: WorktreeViz[];
      entries: FsTreeEntryViz[];
    }>("/api/projects/worktrees/delete", {
      project_id,
      worktree_path,
      force,
    }),
  setWorktreePolicy: (project_id: string, desired_worktree_limit: number) =>
    postJson<{
      ok: boolean;
      project_id: string;
      desired_worktree_limit: number;
      properties: ProjectPropertiesSnapshot;
      worktrees: WorktreeViz[];
    }>("/api/projects/worktrees/policy", {
      project_id,
      desired_worktree_limit,
    }),
  consolidateWorktree: (project_id: string, worktree_path: string) =>
    postJson<{
      ok: boolean;
      project_id: string;
      work_id: string;
      source_branch: string;
      target_branch: string;
    }>("/api/projects/worktrees/consolidate", {
      project_id,
      worktree_path,
    }),
  getProjectLease: (project_id: string, limit = 12) =>
    getJson<{
      ok: boolean;
      stack_revision: number;
      active_lease: StackLeaseSnapshot | null;
      active_leases?: StackLeaseSnapshot[];
      leases: StackLeaseSnapshot[];
    }>(`/api/projects/lease?project_id=${encodeURIComponent(project_id)}&limit=${limit}`),
  listProjectAgents: (project_id: string) =>
    getJson<{ ok: boolean; profiles: AgentProfileSnapshot[] }>(
      `/api/projects/agents?project_id=${encodeURIComponent(project_id)}`,
    ),
  upsertProjectAgent: (profile: Partial<AgentProfileSnapshot> & { project_id: string; id: string; name: string; job_instructions: string }) =>
    postJson<{ ok: boolean; profile: AgentProfileSnapshot }>("/api/projects/agents/upsert", profile),
  deleteProjectAgent: (project_id: string, profile_id: string) =>
    postJson<{ ok: boolean; deleted: boolean }>("/api/projects/agents/delete", {
      project_id,
      profile_id,
    }),
  runProjectAgent: (payload: {
    project_id: string;
    profile_id: string;
    directive?: string | null;
    harness_override?: string | null;
    model_override?: string | null;
    target_url?: string | null;
    launch_hint?: string | null;
    target_node?: string | null;
  }) =>
    postJson<{
      ok: boolean;
      result: {
        dispatched: boolean;
        run_id: string;
        agent_kind: string;
        origin: string;
        project_id: string;
        profile_id: string;
        harness: string;
        model?: string | null;
      };
    }>("/api/projects/agents/run", payload),
  listProcessContexts: () =>
    getJson<{
      ok: boolean;
      process_contexts: BuiltinProcessContextSpec[];
      contexts: ComposableContext[];
      templates: ComposableContext[];
      driving_playbooks?: ComposableContext[];
    }>("/api/process-contexts"),
  upsertComposableContext: (context: Partial<ComposableContext> & { name: string; directive: string }) =>
    postJson<{ ok: boolean; context: ComposableContext }>("/api/process-contexts/upsert", context),
  deleteComposableContext: (context_id: string) =>
    postJson<{ ok: boolean; deleted: boolean; context_id: string }>("/api/process-contexts/delete", {
      context_id,
    }),
  previewComposedContexts: (params: {
    project_id?: string | null;
    target: string;
    harness?: string | null;
    model?: string | null;
    profile_id?: string | null;
  }) => {
    const qs = new URLSearchParams({ target: params.target });
    if (params.project_id) qs.set("project_id", params.project_id);
    if (params.harness) qs.set("harness", params.harness);
    if (params.model) qs.set("model", params.model);
    if (params.profile_id) qs.set("profile_id", params.profile_id);
    return getJson<ComposedContextsPreviewResponse>(
      `/api/process-contexts/preview?${qs.toString()}`
    );
  },
  updateProjectContextConfig: (req: {
    project_id: string;
    default_context_policy?: string;
    attached_contexts?: string[];
    disabled_contexts?: string[];
    default_skills?: string[];
    preview_url?: string;
    launch_hint?: string;
    agent_tunings?: Record<string, ProjectAgentTuning>;
  }) => postJson<{ ok: boolean; project: ProjectMetaSnapshot }>("/api/projects/context-config", req),
  listAvailableSkills: (project_id?: string | null) => {
    const qs = project_id ? `?project_id=${encodeURIComponent(project_id)}` : "";
    return getJson<{ ok: boolean; skills: AvailableSkillInfo[] }>(`/api/skills${qs}`);
  },
  fireProjectSignal: (req: {
    project_id: string;
    source_kind: "listener" | "timer" | "agent";
    source_id: string;
    summary?: string;
    profile_id?: string;
  }) =>
    postJson<{ ok: boolean; signal: Record<string, unknown> }>("/api/projects/signals/fire", req),
  listSchedules: (project_id?: string | null) => {
    const qs = project_id ? `?project_id=${encodeURIComponent(project_id)}` : "";
    return getJson<{ ok: boolean; tasks: ScheduledTaskSnapshot[] }>(`/api/schedules${qs}`);
  },
  upsertSchedule: (task: ScheduledTaskSnapshot) =>
    postJson<{ ok: boolean; task: ScheduledTaskSnapshot }>("/api/schedules/upsert", task),
  deleteSchedule: (task_id: string) =>
    postJson<{ ok: boolean; deleted: boolean }>("/api/schedules/delete", { task_id }),
  fireSchedule: (task_id: string) =>
    postJson<{
      ok: boolean;
      result: {
        fired: boolean;
        task_id: string;
        project_id: string;
        signal_id?: string;
        signal_ids?: string[];
        dispatched_projects?: string[];
      };
    }>("/api/schedules/fire", { task_id }),
  publishOutbound: (req: {
    source_component: string;
    kind: "progress_report" | "blocker" | "question" | "result";
    content: string;
    lane?: string;
    project_id?: string;
    work_id?: string;
    title?: string;
    requires_reply?: boolean;
    batchable?: boolean;
  }) => postJson<{ ok: boolean; item_id: string }>("/api/outbound/publish", req),
  runQueueReceiptsDemo: () =>
    postJson<{ ok: boolean; delivered_count: number }>("/api/demos/queue-receipts"),
  getQuotas: (refresh = false) =>
    getJson<{ ok: boolean; quotas: SubscriptionQuotasSnapshot }>(
      `/api/quotas${refresh ? "?refresh=true" : ""}`
    ),
  getResources: (node?: string) => {
    const qs = node ? `?node=${encodeURIComponent(node)}` : "";
    return getJson<{ ok: boolean; resources: ClusterResourcesSnapshot }>(`/api/resources${qs}`);
  },
  getClusterDoctor: async (): Promise<{ ok: boolean; report: ClusterDoctorReport }> => {
    let res: Response;
    try {
      res = await fetch(`${SERVER_HTTP_BASE}/api/doctor`);
    } catch (err) {
      throw new Error(
        `Unable to reach /api/doctor (server offline or unreachable): ${
          err instanceof Error ? err.message : String(err)
        }`
      );
    }
    const data = (await res.json().catch(() => null)) as
      | ({
          ok?: boolean;
          error?: string;
          report?: ClusterDoctorReport;
          doctor?: ClusterDoctorReport;
        } & Partial<ClusterDoctorReport>)
      | null;
    if (!res.ok) {
      if (res.status === 404) {
        throw new Error(
          "HTTP 404: /api/doctor is not available on this server yet (upgrade or attach a daemon with Cluster Doctor enabled)."
        );
      }
      throw new Error(data?.error ?? `HTTP ${res.status}`);
    }
    const report: ClusterDoctorReport | undefined =
      data?.report ??
      data?.doctor ??
      (data && Array.isArray(data.checks) ? (data as ClusterDoctorReport) : undefined);
    if (!report) {
      throw new Error("Invalid Cluster Doctor payload returned by /api/doctor");
    }
    return { ok: data?.ok ?? true, report };
  },
  getGoalsOverview: (days = 7) =>
    getJson<{ ok: boolean; overview: GoalDirectorOverviewDto }>(`/api/goals?days=${days}`),
  upsertGlobalGoal: (goal: GlobalGoalDto) =>
    postJson<{ ok: boolean; goal: GlobalGoalDto }>("/api/goals/upsert", goal),
  deleteGlobalGoal: (goal_id: string) =>
    postJson<{ ok: boolean; message: string }>("/api/goals/delete", { goal_id }),
  updateGoalDirectorConfig: (config: GoalDirectorConfigDto) =>
    postJson<{ ok: boolean; config: GoalDirectorConfigDto }>("/api/goals/config", config),
  triggerGoalDirectorSweep: (reason?: string, force = false) =>
    postJson<{ ok: boolean; result: Record<string, unknown> }>("/api/goals/sweep", {
      reason,
      force,
    }),
  vetoGoalDispatch: (dispatch_id: string, reason?: string) =>
    postJson<{ ok: boolean; dispatch: GoalDispatchDto }>("/api/goals/dispatches/veto", {
      dispatch_id,
      reason,
    }),
  executeGoalDispatchNow: (dispatch_id: string) =>
    postJson<{ ok: boolean; dispatch: GoalDispatchDto }>("/api/goals/dispatches/run-now", {
      dispatch_id,
    }),
  listQuotaDrains: () =>
    getJson<{ ok: boolean; drains: QuotaDrainCampaignDto[] }>("/api/quotas/drains"),
  upsertQuotaDrain: (drain: QuotaDrainCampaignDto) =>
    postJson<{ ok: boolean; drain: QuotaDrainCampaignDto }>("/api/quotas/drains/upsert", drain),
  ingestQuotaResetNotice: (request: QuotaResetNoticeIngestRequestDto) =>
    postJson<{ ok: boolean; drain: QuotaDrainCampaignDto }>("/api/quotas/drains/ingest", request),
  cancelQuotaDrain: (drain_id: string, reason?: string) =>
    postJson<{ ok: boolean; drain: QuotaDrainCampaignDto }>("/api/quotas/drains/cancel", {
      drain_id,
      reason,
    }),
  deleteQuotaDrain: (drain_id: string) =>
    postJson<{ ok: boolean; message: string }>("/api/quotas/drains/delete", {
      drain_id,
    }),
  answerQuestion: (promptId: string, answers: QuestionAnswer[], destination?: string) =>
    postJson<{ ok: boolean; prompt: QuestionPromptWidget }>(
      `/api/questions/${encodeURIComponent(promptId)}/answer`,
      { answers, destination }
    ),
  dismissQuestion: (promptId: string, reason?: string) =>
    postJson<{ ok: boolean; prompt: QuestionPromptWidget }>(
      `/api/questions/${encodeURIComponent(promptId)}/dismiss`,
      { reason }
    ),

  // --- ANV-14..ANV-24 Workbench Endpoints ---
  inspectBuildingExecution: (buildingId: string, limit = 25) =>
    getJson<{ ok: boolean; snapshot: BuildingDebugSnapshotDto }>(
      `/api/debug/building/${encodeURIComponent(buildingId)}?limit=${limit}`
    ),
  inspectContextComposition: (opts: {
    project_id?: string | null;
    target_role?: string;
    harness?: string | null;
  }) => {
    const params = new URLSearchParams();
    if (opts.project_id) params.set("project_id", opts.project_id);
    if (opts.target_role) params.set("target_role", opts.target_role);
    if (opts.harness) params.set("harness", opts.harness);
    const qs = params.toString() ? `?${params.toString()}` : "";
    return getJson<{ ok: boolean; report: ContextCompositionReportDto }>(
      `/api/context/composition${qs}`
    );
  },
  listSystemPrompts: () =>
    getJson<{ ok: boolean; catalog: SystemPromptCatalogDto }>(
      "/api/context/system-prompts"
    ),
  listRecentMessageTraces: (limit = 30) =>
    getJson<{ ok: boolean; traces: MessageTraceSummaryDto[] }>(
      `/api/traces/messages?limit=${limit}`
    ),
  getMessageTrace: (messageId: string) =>
    getJson<{ ok: boolean; trace: MessageTraceDto }>(
      `/api/traces/messages/${encodeURIComponent(messageId)}`
    ),
  getExecutionInbox: () =>
    getJson<{ ok: boolean; inbox: ExecutionInboxDto }>("/api/inbox"),
  dismissInboxEntry: (entry_id: string, fingerprint?: string | null, snooze_secs?: number | null) =>
    postJson<{ ok: boolean; message: string }>("/api/inbox/dismiss", {
      entry_id,
      ...(fingerprint ? { fingerprint } : {}),
      ...(typeof snooze_secs === "number" && snooze_secs > 0 ? { snooze_secs } : {}),
    }),
  triggerInboxCuration: (force = true) =>
    postJson<{ ok: boolean; inbox: ExecutionInboxDto }>("/api/inbox/curate", { force }),
  restoreInboxCuration: (entry_id: string) =>
    postJson<{ ok: boolean; inbox: ExecutionInboxDto }>("/api/inbox/restore", { entry_id }),
  getVoiceConfig: () =>
    getJson<{ ok: boolean; config: VoiceConfigDto }>("/api/voice/config"),
  updateVoiceConfig: (update: VoiceConfigUpdateDto) =>
    postJson<{ ok: boolean; config: VoiceConfigDto }>("/api/voice/config", update),
  getVoiceAgenda: () =>
    getJson<{ ok: boolean; agenda: VoiceBriefingAgendaDto }>("/api/voice/agenda"),
  startVoiceSession: (body?: {
    entity_id?: string;
    provider?: VoiceProviderKind;
    channel?: VoiceCallChannel;
    trigger_reason?: string;
  }) =>
    postJson<{ ok: boolean; session: VoiceSessionBootstrapDto }>("/api/voice/session", body ?? {}),
  executeVoiceTool: (call_id: string, tool_name: string, arguments_obj: Record<string, unknown> = {}) =>
    postJson<{ ok: boolean; result: VoiceToolExecResponseDto }>("/api/voice/tool", {
      call_id,
      tool_name,
      arguments: arguments_obj,
    }),
  endVoiceSession: (call_id: string, summary?: string) =>
    postJson<{ ok: boolean; call: VoiceCallRecordDto }>(
      `/api/voice/session/${encodeURIComponent(call_id)}/end`,
      summary ? { summary } : {}
    ),
  placeOutboundVoiceCall: (body?: {
    entity_id?: string;
    provider?: VoiceProviderKind;
    phone_number?: string;
    trigger_reason?: string;
  }) =>
    postJson<{ ok: boolean; call: VoiceCallRecordDto }>("/api/voice/call", body ?? {}),
  listVoiceCalls: (limit = 20) =>
    getJson<{ ok: boolean; calls: VoiceCallRecordDto[] }>(`/api/voice/calls?limit=${limit}`),
  resolvePendingReply: (messageId: string) =>
    postJson<{ ok: boolean; message_id: string }>(
      `/api/pending-replies/${encodeURIComponent(messageId)}/resolve`,
      {}
    ),
  evidenceArtifactUrl: (artifactPath: string) =>
    `/api/evidence/artifact?path=${encodeURIComponent(artifactPath)}`,
  artifactContentUrl: (projectId: string, artifactId: string, download = false) =>
    `/api/artifacts/${encodeURIComponent(projectId)}/${encodeURIComponent(artifactId)}/content${
      download ? "?download=1" : ""
    }`,
  listArtifacts: (projectId?: string, includePurged = false, limit = 100) => {
    const params = new URLSearchParams();
    if (projectId) params.set("project_id", projectId);
    if (includePurged) params.set("include_purged", "true");
    if (limit) params.set("limit", String(limit));
    const qs = params.toString() ? `?${params.toString()}` : "";
    return getJson<{ ok: boolean; artifacts: ProjectArtifactRecord[]; storage_root?: string }>(
      `/api/artifacts${qs}`
    );
  },
  setArtifactRetention: (
    projectId: string,
    artifactId: string,
    retention: ArtifactRetentionName,
    ttlSecs?: number
  ) =>
    postJson<{ ok: boolean; artifact: ProjectArtifactRecord }>("/api/artifacts/retention", {
      project_id: projectId,
      artifact_id: artifactId,
      retention,
      ...(ttlSecs !== undefined ? { ttl_secs: ttlSecs } : {}),
    }),
  deleteArtifact: (projectId: string, artifactId: string) =>
    postJson<{ ok: boolean; deleted: boolean }>("/api/artifacts/delete", {
      project_id: projectId,
      artifact_id: artifactId,
    }),
  submitArtifactFeedback: (
    projectId: string,
    artifactId: string,
    rating: "worked_well" | "needs_work" | "mixed",
    notes?: string,
    backingProjectId?: string
  ) =>
    postJson<{ ok: boolean; message?: string }>("/api/artifacts/feedback", {
      project_id: projectId,
      artifact_id: artifactId,
      rating,
      ...(notes && notes.trim() ? { notes: notes.trim() } : {}),
      ...(backingProjectId ? { backing_project_id: backingProjectId } : {}),
    }),
  listAllWorkItems: (projectId?: string) => {
    const qs = projectId ? `?project_id=${encodeURIComponent(projectId)}` : "";
    return getJson<{ ok: boolean; items: WorkItemSummaryRow[] }>(`/api/work-items${qs}`);
  },
  getWorkItemDetail: (projectId: string, workItemId: string) =>
    getJson<{ ok: boolean; detail: WorkItemDetailDto }>(
      `/api/work-items/${encodeURIComponent(projectId)}/${encodeURIComponent(workItemId)}`
    ),
  recordWorkEvidence: (
    projectId: string,
    workItemId: string,
    evidence: WorkVerificationEvidenceDto
  ) =>
    postJson<{ ok: boolean; detail: WorkItemDetailDto }>(
      `/api/work-items/${encodeURIComponent(projectId)}/${encodeURIComponent(workItemId)}/evidence`,
      evidence
    ),
  reopenWorkItem: (projectId: string, workItemId: string, reason: string) =>
    postJson<{ ok: boolean; detail: WorkItemDetailDto }>(
      `/api/work-items/${encodeURIComponent(projectId)}/${encodeURIComponent(workItemId)}/reopen`,
      { reason }
    ),
  acknowledgeWorkReview: (
    projectId: string,
    workItemId: string,
    accepted: boolean,
    note?: string
  ) =>
    postJson<{ ok: boolean; detail: WorkItemDetailDto }>(
      `/api/work-items/${encodeURIComponent(projectId)}/${encodeURIComponent(workItemId)}/review`,
      { accepted, note }
    ),
  updateWorkScope: (
    projectId: string,
    workItemId: string,
    body: { title?: string; prompt?: string; priority?: number; depends_on?: string[] }
  ) =>
    postJson<{ ok: boolean; detail: WorkItemDetailDto }>(
      `/api/work-items/${encodeURIComponent(projectId)}/${encodeURIComponent(workItemId)}/scope`,
      body
    ),
  listExecutionCheckpoints: (projectId?: string) => {
    const qs = projectId ? `?project_id=${encodeURIComponent(projectId)}` : "";
    return getJson<{ ok: boolean; checkpoints: ExecutionCheckpointDto[] }>(
      `/api/checkpoints${qs}`
    );
  },
  captureExecutionCheckpoint: (project_id: string, thread_id?: string, reason?: string) =>
    postJson<{ ok: boolean; checkpoint: ExecutionCheckpointDto }>("/api/checkpoints/capture", {
      project_id,
      thread_id,
      reason,
    }),
  assessCheckpointRecovery: (checkpointId: string) =>
    getJson<{ ok: boolean; assessment: CheckpointRecoveryAssessmentDto }>(
      `/api/checkpoints/${encodeURIComponent(checkpointId)}/assess`
    ),
  resumeFromCheckpoint: (
    checkpointId: string,
    body: {
      target_worker_id?: string;
      target_harness?: string;
      target_model?: string;
      extra_instructions?: string;
    }
  ) =>
    postJson<{ ok: boolean; result: CheckpointResumeResultDto }>(
      `/api/checkpoints/${encodeURIComponent(checkpointId)}/resume`,
      body
    ),
  listInterventions: (projectId?: string, limit = 25) => {
    const params = new URLSearchParams();
    if (projectId) params.set("project_id", projectId);
    params.set("limit", String(limit));
    return getJson<{ ok: boolean; interventions: InterventionRecordDto[] }>(
      `/api/interventions?${params.toString()}`
    );
  },
  executeIntervention: (action: InterventionActionDto) =>
    postJson<{ ok: boolean; intervention: InterventionRecordDto }>(
      "/api/interventions/execute",
      action
    ),
  getClusterCapacityReport: (refresh = false) =>
    getJson<{ ok: boolean; report: ClusterCapacityReportDto }>(
      `/api/capacity${refresh ? "?refresh=true" : ""}`
    ),
  getClusterUpdateStatus: () =>
    getJson<{ ok: boolean; status: ClusterUpdateStatusDto }>("/api/cluster/update/status"),
  updateClusterUpdatePolicy: (patch: Partial<ClusterUpdatePolicyDto>) =>
    postJson<{ ok: boolean; policy: ClusterUpdatePolicyDto }>("/api/cluster/update/policy", patch),
  triggerClusterUpdateRollout: (body?: {
    node_id?: string;
    force?: boolean;
    allow_downgrade?: boolean;
  }) =>
    postJson<{ ok: boolean; result: ClusterUpdateRolloutResponseDto }>(
      "/api/cluster/update/rollout",
      body ?? {}
    ),
  rollbackPeerUpdate: (body: { node_id: string; force?: boolean }) =>
    postJson<{ ok: boolean; result: ClusterUpdateRollbackResponseDto }>(
      "/api/cluster/update/rollback",
      body
    ),
  branchFromHistory: (body: {
    name: string;
    source_snapshot_id?: string;
    up_to_seq?: number;
    description?: string;
    switch_immediately?: boolean;
  }) => postJson<{ ok: boolean; branch: HistoricalBranchResultDto }>("/api/history/branch", body),
  // --- Agent Game-Menu Cockpit, Prompt Overrides, Inter-Agent Router, Efficiency Architect & Entity Forge ---
  getAgentDirectory: () =>
    getJson<{ ok: boolean; directory: AgentDirectoryDto }>("/api/agents/directory"),
  listPromptOverrides: () =>
    getJson<{ ok: boolean; overrides: PromptOverrideDto[] }>("/api/prompts/overrides"),
  getPromptHistory: (promptId: string) =>
    getJson<{ ok: boolean; history: PromptOverrideRevisionDto[] }>(
      `/api/prompts/${encodeURIComponent(promptId)}/history`
    ),
  upsertPromptOverride: (
    promptId: string,
    body: {
      override_text: string;
      pinned_by_operator?: boolean | null;
      rationale?: string;
      evidence?: string | null;
    }
  ) =>
    postJson<{ ok: boolean; outcome: PromptMutationOutcomeDto }>(
      `/api/prompts/${encodeURIComponent(promptId)}/override`,
      body
    ),
  revertPromptOverride: (
    promptId: string,
    body?: { to_version?: number | null; rationale?: string }
  ) =>
    postJson<{ ok: boolean; outcome: PromptMutationOutcomeDto }>(
      `/api/prompts/${encodeURIComponent(promptId)}/revert`,
      body ?? {}
    ),
  listInterAgentMessages: (entityId?: string | null, limit = 50) => {
    const params = new URLSearchParams();
    if (entityId) params.set("entity_id", entityId);
    params.set("limit", String(limit));
    return getJson<{ ok: boolean; messages: InterAgentMessageDto[] }>(
      `/api/agents/comms?${params.toString()}`
    );
  },
  routeInterAgentMessage: (req: InterAgentRouteRequestDto) =>
    postJson<{ ok: boolean; message: InterAgentMessageDto }>("/api/agents/route", req),
  invokeEfficiencyArchitect: (body: {
    directive: string;
    project_id?: string | null;
    error_context?: string | null;
  }) =>
    postJson<{ ok: boolean; result: EfficiencyArchitectResultDto }>(
      "/api/agents/efficiency/invoke",
      body
    ),
  createCustomEntity: (req: CreateCustomEntityRequestDto) =>
    postJson<{
      ok: boolean;
      entity: AgentEntityDescriptorDto;
      warnings?: string[];
    }>("/api/agents/entities", req),
  updateEntityPrivileges: (entityId: string, privileges: AgentPrivilege[]) =>
    postJson<{ ok: boolean; entity_id: string; privileges: AgentPrivilege[] }>(
      `/api/agents/entities/${encodeURIComponent(entityId)}/privileges`,
      { privileges }
    ),
  listEntityAttachedTools: (entityId: string) =>
    getJson<{
      ok: boolean;
      entity_id?: string | null;
      tools: EntityAttachedToolDto[];
      builtin_attachable_tools: BuiltinAttachedToolCatalogEntryDto[];
    }>(`/api/agents/entities/${encodeURIComponent(entityId)}/tools`),
  upsertEntityAttachedTool: (entityId: string, req: UpsertEntityAttachedToolRequestDto) =>
    postJson<{ ok: boolean; tool: EntityAttachedToolDto }>(
      `/api/agents/entities/${encodeURIComponent(entityId)}/tools`,
      req
    ),
  deleteEntityAttachedTool: (entityId: string, toolName: string) =>
    postJson<{ ok: boolean; entity_id: string; tool_name: string; deleted: boolean }>(
      `/api/agents/entities/${encodeURIComponent(entityId)}/tools/delete`,
      { tool_name: toolName }
    ),
  getProjectProductSpec: (projectId: string) =>
    getJson<ProjectProductSpecResponse>(
      `/api/projects/${encodeURIComponent(projectId)}/product-spec`
    ),
  updateProjectProductSpec: (projectId: string, content: string) =>
    postJson<ProjectProductSpecResponse>(
      `/api/projects/${encodeURIComponent(projectId)}/product-spec`,
      { content }
    ),
  stageProjectProductSpecChanges: (
    projectId: string,
    changes: StageProductSpecChangeRequest[]
  ) =>
    postJson<StageProductSpecChangesResponse>(
      `/api/projects/${encodeURIComponent(projectId)}/product-spec/changes`,
      { changes }
    ),
  resolveProjectProductSpecChange: (
    projectId: string,
    promptId: string,
    request: ResolveProductSpecChangeRequest
  ) =>
    postJson<ResolveProductSpecChangeResponse>(
      `/api/projects/${encodeURIComponent(projectId)}/product-spec/changes/${encodeURIComponent(promptId)}/resolve`,
      request
    ),
  reset: () =>
    postJson<{ ok: boolean; recovery_snapshot_id?: string | null }>("/api/reset"),
};
