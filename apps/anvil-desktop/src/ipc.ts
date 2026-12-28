import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type {
  ProjectProductSpecResponse,
  ResolveProductSpecChangeRequest,
  ResolveProductSpecChangeResponse,
  StageProductSpecChangeRequest,
  StageProductSpecChangesResponse,
} from "@anvil/ui";
import type {
  BrowserHandoffFrameDto,
  BrowserHandoffInput,
  BrowserHandoffSessionDto,
  StartHarnessLoginRequest,
  ChatArchiveSearchHitDto,
  ChatAsideAnchorDto,
  ChatAsideThreadDto,
  ChatStackSummaryDto,
  ConnectionKind,
  ConnectionProbeResult,
  ContextCompositionReportDto,
  DesktopPreferences,
  DesktopSnapshot,
  DiscoveredMeshPeer,
  GlobalGoalDto,
  GlobalPauseActionResultDto,
  GoalDirectorConfigDto,
  GoalDispatchDto,
  InterAgentMessageDto,
  InterAgentRouteRequestDto,
  InterventionActionDto,
  PeerFsDiffResponse,
  PeerFsTreeResponse,
  QuestionAnswerDto,
  QuotaResetNoticeIngestRequestDto,
  ReconciliationStrategy,
  ReplyContextDto,
  SystemPromptCatalogDto,
  WorkspaceSyncResolution,
} from "./types";

export const desktopApi = {
  getSnapshot: () => invoke<DesktopSnapshot>("get_snapshot"),

  selectChat: (destination: string) =>
    invoke<DesktopSnapshot>("select_chat", { destination }),

  createChat: (title?: string) =>
    invoke<ChatStackSummaryDto>("create_chat", { title: title ?? null }),

  loadOlderHistory: () => invoke<DesktopSnapshot>("load_older_history"),

  sendMessage: (
    content: string,
    destination?: string | null,
    targetWorker?: string | null,
    replyContext?: ReplyContextDto | null
  ) =>
    invoke<DesktopSnapshot>("send_message", {
      content,
      destination: destination ?? null,
      targetWorker: targetWorker ?? null,
      replyContext: replyContext ?? null,
    }),

  retryMessage: (messageId: string, destination?: string | null) =>
    invoke<DesktopSnapshot>("retry_message", {
      messageId,
      destination: destination ?? null,
    }),

  flushBurst: () => invoke<void>("flush_burst"),

  setSelectedWorker: (worker: string | null) =>
    invoke<DesktopSnapshot>("set_selected_worker", { worker }),

  resolvePendingReply: (messageId: string) =>
    invoke<DesktopSnapshot>("resolve_pending_reply", { messageId }),

  searchChatArchive: (query: string) =>
    invoke<ChatArchiveSearchHitDto[]>("search_chat_archive", { query }),

  setBuilderPaused: (projectId: string, paused: boolean) =>
    invoke<DesktopSnapshot>("set_builder_paused", { projectId, paused }),

  pauseAll: (reason?: string | null, abortActive = true) =>
    invoke<GlobalPauseActionResultDto>("pause_all", { reason: reason ?? null, abortActive }),

  resumeAll: () => invoke<GlobalPauseActionResultDto>("resume_all"),

  setProjectMachineLock: (projectId: string, locked: boolean) =>
    invoke<DesktopSnapshot>("set_project_machine_lock", { projectId, locked }),

  setProjectFocusOrder: (projectIds: string[]) =>
    invoke<DesktopSnapshot>("set_project_focus_order", { projectIds }),

  abortBuilder: (projectId: string) =>
    invoke<void>("abort_builder", { projectId }),

  triggerFeeder: (projectId: string) =>
    invoke<void>("trigger_feeder", { projectId }),

  steerWork: (projectId: string, workItemId: string, note: string) =>
    invoke<void>("steer_work", { projectId, workItemId, note }),

  cancelWork: (projectId: string, workItemId: string, reason: string) =>
    invoke<void>("cancel_work", { projectId, workItemId, reason }),

  cancelOpsCode: (execId: string) =>
    invoke<void>("cancel_ops_code", { execId }),

  switchConnectionProfile: (profileId: string) =>
    invoke<DesktopSnapshot>("switch_connection_profile", { profileId }),

  upsertConnectionProfile: (args: {
    id?: string | null;
    name: string;
    baseUrl: string;
    studioUrl?: string | null;
    kind: ConnectionKind;
    bearerToken?: string | null;
    switchImmediately: boolean;
  }) =>
    invoke<DesktopSnapshot>("upsert_connection_profile", {
      id: args.id ?? null,
      name: args.name,
      baseUrl: args.baseUrl,
      studioUrl: args.studioUrl ?? null,
      kind: args.kind,
      bearerToken: args.bearerToken ?? null,
      switchImmediately: args.switchImmediately,
    }),

  deleteConnectionProfile: (profileId: string) =>
    invoke<DesktopSnapshot>("delete_connection_profile", { profileId }),

  pairConnection: (args: {
    baseUrl: string;
    code: string;
    profileName?: string | null;
    deviceLabel?: string | null;
  }) =>
    invoke<DesktopSnapshot>("pair_connection", {
      baseUrl: args.baseUrl,
      code: args.code,
      profileName: args.profileName ?? null,
      deviceLabel: args.deviceLabel ?? null,
    }),

  probeConnection: (baseUrl: string, profileId?: string | null) =>
    invoke<ConnectionProbeResult>("probe_connection", {
      baseUrl,
      profileId: profileId ?? null,
    }),

  reconnectNow: () => invoke<void>("reconnect_now"),

  updatePreferences: (preferences: DesktopPreferences) =>
    invoke<DesktopSnapshot>("update_preferences", { preferences }),

  testNotification: () => invoke<void>("test_notification"),

  switchRuntimeProfile: (profileId: string) =>
    invoke<DesktopSnapshot>("switch_runtime_profile", { profileId }),

  refreshTelemetry: (refreshQuotas: boolean) =>
    invoke<DesktopSnapshot>("refresh_telemetry", { refreshQuotas }),

  refreshGoalsOverview: (days = 7) =>
    invoke<DesktopSnapshot>("refresh_goals_overview", { days }),

  refreshExecutionInbox: () =>
    invoke<DesktopSnapshot>("refresh_execution_inbox"),

  dismissInboxEntry: (
    entryId: string,
    fingerprint?: string | null,
    snoozeSecs?: number | null
  ) =>
    invoke<DesktopSnapshot>("dismiss_inbox_entry", {
      entryId,
      fingerprint: fingerprint ?? null,
      snoozeSecs: snoozeSecs ?? null,
    }),

  triggerInboxCuration: (force = true) =>
    invoke<DesktopSnapshot>("trigger_inbox_curation", { force }),

  restoreInboxCuration: (entryId: string) =>
    invoke<DesktopSnapshot>("restore_inbox_curation", { entryId }),

  acknowledgeWorkReview: (
    projectId: string,
    workItemId: string,
    accepted: boolean,
    note?: string | null
  ) =>
    invoke<DesktopSnapshot>("acknowledge_work_review", {
      projectId,
      workItemId,
      accepted,
      note: note ?? null,
    }),

  reopenWorkItem: (projectId: string, workItemId: string, reason: string) =>
    invoke<DesktopSnapshot>("reopen_work_item", {
      projectId,
      workItemId,
      reason,
    }),

  resumeCheckpoint: (checkpointId: string) =>
    invoke<DesktopSnapshot>("resume_checkpoint", { checkpointId }),

  resolveWorkspaceSyncConflict: (
    conflictId: string,
    resolution: WorkspaceSyncResolution
  ) =>
    invoke<DesktopSnapshot>("resolve_workspace_sync_conflict", {
      conflictId,
      resolution,
    }),

  reconcileCluster: (strategy: ReconciliationStrategy) =>
    invoke<DesktopSnapshot>("reconcile_cluster", { strategy }),

  executeIntervention: (action: InterventionActionDto) =>
    invoke<DesktopSnapshot>("execute_intervention", { action }),

  upsertGlobalGoal: (goal: GlobalGoalDto) =>
    invoke<DesktopSnapshot>("upsert_global_goal", { goal }),

  deleteGlobalGoal: (goalId: string) =>
    invoke<DesktopSnapshot>("delete_global_goal", { goalId }),

  updateGoalDirectorConfig: (config: GoalDirectorConfigDto) =>
    invoke<DesktopSnapshot>("update_goal_director_config", { config }),

  triggerGoalDirectorSweep: (reason?: string | null, force = false) =>
    invoke<Record<string, unknown>>("trigger_goal_director_sweep", {
      reason: reason ?? null,
      force,
    }),

  ingestQuotaResetNotice: (request: QuotaResetNoticeIngestRequestDto) =>
    invoke<DesktopSnapshot>("ingest_quota_reset_notice", { request }),

  cancelQuotaDrain: (drainId: string, reason?: string | null) =>
    invoke<DesktopSnapshot>("cancel_quota_drain", {
      drainId,
      reason: reason ?? null,
    }),

  deleteQuotaDrain: (drainId: string) =>
    invoke<DesktopSnapshot>("delete_quota_drain", { drainId }),

  vetoGoalDispatch: (dispatchId: string, reason?: string | null) =>
    invoke<GoalDispatchDto>("veto_goal_dispatch", {
      dispatchId,
      reason: reason ?? null,
    }),

  executeGoalDispatchNow: (dispatchId: string) =>
    invoke<GoalDispatchDto>("execute_goal_dispatch_now", { dispatchId }),

  answerQuestion: (
    promptId: string,
    answers: QuestionAnswerDto[],
    destination?: string | null
  ) =>
    invoke<DesktopSnapshot>("answer_question", {
      promptId,
      answers,
      destination: destination ?? null,
    }),

  dismissQuestion: (promptId: string, reason?: string | null) =>
    invoke<DesktopSnapshot>("dismiss_question", {
      promptId,
      reason: reason ?? null,
    }),

  getProjectProductSpec: (projectId: string) =>
    invoke<ProjectProductSpecResponse>("get_project_product_spec", { projectId }),

  updateProjectProductSpec: (projectId: string, content: string) =>
    invoke<ProjectProductSpecResponse>("update_project_product_spec", { projectId, content }),

  stageProjectProductSpecChanges: (
    projectId: string,
    changes: StageProductSpecChangeRequest[]
  ) =>
    invoke<StageProductSpecChangesResponse>("stage_project_product_spec_changes", {
      projectId,
      changes,
    }),

  resolveProjectProductSpecChange: (
    projectId: string,
    promptId: string,
    request: ResolveProductSpecChangeRequest
  ) =>
    invoke<ResolveProductSpecChangeResponse>("resolve_project_product_spec_change", {
      request: { project_id: projectId, prompt_id: promptId, ...request },
    }),

  routeInterAgentMessage: (request: InterAgentRouteRequestDto) =>
    invoke<InterAgentMessageDto>("route_inter_agent_message", { request }),

  sendChatAside: (opts: {
    destination?: string | null;
    threadId?: string | null;
    anchor?: ChatAsideAnchorDto | null;
    message: string;
  }) =>
    invoke<ChatAsideThreadDto>("send_chat_aside", {
      destination: opts.destination ?? null,
      threadId: opts.threadId ?? null,
      anchor: opts.anchor ?? null,
      message: opts.message,
    }),

  listChatAsides: (destination?: string | null, limit = 40) =>
    invoke<ChatAsideThreadDto[]>("list_chat_asides", {
      destination: destination ?? null,
      limit,
    }),

  clearChatAside: (threadId: string) =>
    invoke<boolean>("clear_chat_aside", { threadId }),

  discoverMeshPeers: () => invoke<DiscoveredMeshPeer[]>("discover_mesh_peers"),

  captureHandoffFrame: (sessionId: string) =>
    invoke<BrowserHandoffFrameDto>("capture_handoff_frame", { sessionId }),

  dispatchHandoffInput: (sessionId: string, input: BrowserHandoffInput) =>
    invoke<BrowserHandoffFrameDto>("dispatch_handoff_input", { sessionId, input }),

  relayHandoffOauth: (sessionId: string, callbackUrl: string) =>
    invoke<void>("relay_handoff_oauth", { sessionId, callbackUrl }),

  completeHandoff: (sessionId: string, note?: string | null) =>
    invoke<DesktopSnapshot>("complete_handoff", { sessionId, note: note ?? null }),

  closeHandoff: (sessionId: string) =>
    invoke<DesktopSnapshot>("close_handoff", { sessionId }),

  startHarnessLogin: (request: StartHarnessLoginRequest) =>
    invoke<BrowserHandoffSessionDto>("start_harness_login", { request }),

  verifyHandoffAuth: (sessionId: string) =>
    invoke<BrowserHandoffSessionDto>("verify_handoff_auth", { sessionId }),

  inspectWorkspaceTree: (projectId: string) =>
    invoke<PeerFsTreeResponse>("inspect_workspace_tree", { projectId }),

  inspectWorkspaceFileDiff: (projectId: string, path: string) =>
    invoke<PeerFsDiffResponse>("inspect_workspace_file_diff", { projectId, path }),

  inspectContextComposition: (opts: {
    projectId?: string | null;
    targetRole: string;
    harness?: string | null;
  }) =>
    invoke<ContextCompositionReportDto>("inspect_context_composition", {
      projectId: opts.projectId ?? null,
      targetRole: opts.targetRole,
      harness: opts.harness ?? null,
    }),

  listSystemPrompts: () => invoke<SystemPromptCatalogDto>("list_system_prompts"),

  openIsoStudio: (opts?: { view?: string | null; projectId?: string | null }) =>
    invoke<string>("open_iso_studio", {
      view: opts?.view ?? null,
      projectId: opts?.projectId ?? null,
    }),

  openExternalUrl: (url: string) => invoke<void>("open_external_url", { url }),

  quitApp: () => invoke<void>("quit_app"),

  onSnapshot: (cb: (snap: DesktopSnapshot) => void): Promise<UnlistenFn> =>
    listen<DesktopSnapshot>("desktop:snapshot", (ev) => cb(ev.payload)),

  onNavigate: (cb: (payload: { view: string }) => void): Promise<UnlistenFn> =>
    listen<{ view: string }>("desktop:navigate", (ev) => cb(ev.payload)),
};
