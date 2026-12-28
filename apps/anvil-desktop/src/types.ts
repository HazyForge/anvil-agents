import type {
  ArtifactGalleryDto,
  ArtifactGalleryItemDto,
  ProductSpecChangeCardDto,
} from "@anvil/ui";

export type { ArtifactGalleryDto, ArtifactGalleryItemDto };

export type ConnectionPhase =
  | "disconnected"
  | "connecting"
  | "reconnecting"
  | "connected"
  | "auth_failed";

export type ConnectionKind = "local" | "peer" | "remote";

export interface PublicConnectionProfile {
  id: string;
  name: string;
  base_url: string;
  studio_url?: string | null;
  resolved_studio_url?: string;
  has_token: boolean;
  device_id?: string | null;
  device_label?: string | null;
  kind: ConnectionKind;
  last_connected_at?: string | null;
}

export interface NotificationPrefs {
  enabled: boolean;
  pending_replies: boolean;
  browser_handoffs: boolean;
  finished_runs: boolean;
  only_when_unfocused: boolean;
}

export interface DesktopPreferences {
  close_to_tray: boolean;
  theme: "dark" | "light";
  send_on_enter: boolean;
  notifications: NotificationPrefs;
}

export interface EventCursor {
  term: number;
  seq: number;
}

export interface NodeIdentity {
  node_id: string;
  label: string;
  created_at: string;
}

export interface NodePlatform {
  os?: string;
  arch?: string;
  environment?: string;
  capabilities?: string[];
}

export type NodeRole =
  | { role: "leader"; term: number; elected_at: string }
  | {
      role: "follower";
      term: number;
      leader_id: string;
      leader_label: string;
      leader_addr?: string | null;
    }
  | { role: "electing"; term: number };

export interface DaemonHealthDto {
  ok: boolean;
  service: string;
  protocol_version: number;
  node: NodeIdentity;
  role: NodeRole;
  head_cursor: EventCursor;
  llm_configured: boolean;
  llm_provider: string;
  llm_model: string;
  llm_fallback_tiers?: string[];
  llm_error?: string | null;
  mesh_provider: string;
  mesh_online: boolean;
  mesh_ip?: string | null;
  platform?: NodePlatform;
  active_profile_id?: string | null;
  active_profile_name?: string | null;
  state_epoch?: number;
  global_paused?: boolean;
  global_pause?: GlobalPauseStateDto | null;
}

/** Daemon-wide Pause All state, shared live by every connected client. */
export interface GlobalPauseStateDto {
  global_paused: boolean;
  paused_at?: string | null;
  reason?: string | null;
  paused_by?: string | null;
  /** Each project's own pause setting from before Pause All; restored by Resume All. */
  prior_project_paused?: Record<string, boolean>;
}

export interface GlobalPauseActionResultDto {
  state: GlobalPauseStateDto;
  changed: boolean;
  active_builders_aborted: number;
  work_items_requeued: number;
  projects_resumed: number;
  projects_kept_paused: number;
}

export interface PeerInfo {
  node_id: string;
  label: string;
  advertise_addr: string;
  role: string;
  term: number;
  online: boolean;
  last_seen_at: string;
  last_applied_seq: number;
  mesh_provider?: string;
  harnesses?: string[];
  platform?: NodePlatform;
}

export interface ClusterStatus {
  self_node: NodeIdentity;
  self_advertise_addr: string;
  self_harnesses?: string[];
  self_platform?: NodePlatform;
  role: NodeRole;
  term: number;
  leader_id?: string | null;
  leader_addr?: string | null;
  head_cursor: EventCursor;
  failover_policy: string;
  peers?: PeerInfo[];
}

export interface DiscoveredMeshPeer {
  provider: string;
  hostname: string;
  ip: string;
  online: boolean;
  suggested_url: string;
}

export interface ChatStackSummaryDto {
  destination: string;
  title: string;
  message_count: number;
  first_seq: number;
  last_seq: number;
  last_preview: string;
  created_at: string;
  updated_at: string;
}

export interface ChatReceiptItemDto {
  title: string;
  status: string;
}

export interface ChatReceiptDto {
  receipt_key: string;
  supersedes_key?: string | null;
  project_id: string;
  project_name: string;
  goal: string;
  understood: string;
  status: string;
  work_item_ids?: string[];
  active_work_item_id?: string | null;
  next_step?: string | null;
  stack_revision: number;
  items?: ChatReceiptItemDto[];
}

export interface GoalDispatchNoticeDto {
  dispatch_id: string;
  goal_id: string;
  goal_title: string;
  project_id: string;
  title: string;
  provider: string;
  required_harness: string;
  required_model?: string | null;
  rationale: string;
  status: GoalDispatchStatus;
  execute_at?: string | null;
  remaining_percent_label?: string | null;
  reset_countdown_label?: string | null;
}

export type QuestionPromptSource = "anvil_agent" | "builder_harness";
export type QuestionPromptStatus =
  | "pending"
  | "answered"
  | "answered_by_pm"
  | "dismissed"
  | "expired"
  | "superseded";

export interface QuestionOptionDto {
  label: string;
  description?: string | null;
  recommended?: boolean;
}

export interface StructuredQuestionDto {
  id: string;
  header?: string | null;
  question: string;
  options?: QuestionOptionDto[];
  multi_select?: boolean;
  allow_other?: boolean;
  is_secret?: boolean;
}

export interface QuestionAnswerDto {
  question_id: string;
  selected?: string[];
  other_text?: string | null;
}

export interface QuestionPromptDto {
  prompt_id: string;
  source: QuestionPromptSource;
  title: string;
  summary?: string | null;
  project_id?: string | null;
  harness?: string | null;
  worker_id?: string | null;
  thread_id?: string | null;
  destination?: string | null;
  questions?: StructuredQuestionDto[];
  status: QuestionPromptStatus;
  answers?: QuestionAnswerDto[];
  resolved_by?: string | null;
  created_at: string;
  resolved_at?: string | null;
  /** Per-change / per-conflict `docs/PRODUCT_SPEC.md` proposal carried by this card. */
  product_spec_change?: ProductSpecChangeCardDto | null;
}

export type ChatWidgetDto =
  | ({ widget: "queue_receipt" } & ChatReceiptDto)
  | ({ widget: "goal_dispatch_notice" } & GoalDispatchNoticeDto)
  | ({ widget: "question_prompt" } & QuestionPromptDto)
  | ({ widget: "artifact_gallery" } & ArtifactGalleryDto);

export interface ReplyContextDto {
  reply_to_message_id?: string | null;
  prompt_id?: string | null;
  project_id?: string | null;
  question_title?: string | null;
  question_preview?: string | null;
}

export interface DesktopChatMessage {
  id: string;
  seq: number;
  destination: string;
  sender_kind: "user" | "assistant" | "system";
  sender_label: string;
  content: string;
  project_id?: string | null;
  lane?: string | null;
  widgets: ChatWidgetDto[];
  requires_reply: boolean;
  source_surface?: string | null;
  reply_context?: ReplyContextDto | null;
  delivery_state: "sending" | "sent" | "failed";
  idempotency_key?: string | null;
  processing_error?: string | null;
  failed_stage?: string | null;
  actionable_hint?: string | null;
  retryable?: boolean;
  created_at_ms: number;
}

export type ChatActivityState =
  | { state: "idle" }
  | { state: "buffering"; count: number }
  | { state: "thinking"; summary: string }
  | { state: "composing" }
  | { state: "failed"; stage: string; summary: string; message_ids?: string[] };

export interface PendingReplyItem {
  seq: number;
  message_id: string;
  destination: string;
  project_id?: string | null;
  kind: string;
  title?: string | null;
  content: string;
  question?: string | null;
  choices?: string[];
  question_prompt?: QuestionPromptDto | null;
  created_at: string;
  resolved: boolean;
}

export type BrowserHandoffStatus = "waiting_for_user" | "completed" | "closed";

export interface BrowserHandoffSessionDto {
  session_id: string;
  node_id: string;
  node_label: string;
  project_id?: string | null;
  backend: string;
  status: BrowserHandoffStatus;
  title: string;
  reason: string;
  target_url?: string | null;
  current_url?: string | null;
  page_title?: string | null;
  oauth_url?: string | null;
  callback_port?: number | null;
  profile: string;
  cdp_port?: number | null;
  interactive_stream: boolean;
  completion_note?: string | null;
  harness?: string | null;
  auth_provider?: string | null;
  auth_status?: string | null;
  device_code?: string | null;
  auth_error?: string | null;
  verified_at?: string | null;
  created_at: string;
  updated_at: string;
}

export interface StartHarnessLoginRequest {
  harness: string;
  target_node?: string | null;
  provider?: string | null;
  device_auth?: boolean;
  project_id?: string | null;
  profile?: string | null;
}

export interface BrowserHandoffFrameDto {
  session_id: string;
  node_id: string;
  node_label: string;
  image_base64: string;
  mime_type: string;
  width: number;
  height: number;
  current_url?: string | null;
  page_title?: string | null;
  status: BrowserHandoffStatus;
  error?: string | null;
}

export type BrowserHandoffInput =
  | { action: "click"; x: number; y: number }
  | { action: "double_click"; x: number; y: number }
  | { action: "right_click"; x: number; y: number }
  | { action: "move"; x: number; y: number }
  | { action: "scroll"; x: number; y: number; delta_x: number; delta_y: number }
  | { action: "type_text"; text: string }
  | { action: "key_press"; key: string }
  | { action: "navigate"; url: string }
  | { action: "back" }
  | { action: "forward" }
  | { action: "reload" };

export type WorkspaceHostStatus =
  | { status: "unbound" }
  | { status: "online"; host_id: string }
  | { status: "host_offline"; host_id: string; reason: string };

export interface WorkspaceReplicaDto {
  worker_id: string;
  label: string;
  path: string;
  branch?: string | null;
  head_commit?: string | null;
  has_dirty_snapshot: boolean;
  sync_generation: number;
  last_synced_at: string;
}

export interface ProjectOverviewDto {
  project_id: string;
  name: string;
  summary: string;
  aliases?: string[];
  workspace_host?: string | null;
  workspace_path?: string | null;
  host_status: WorkspaceHostStatus;
  preferred_harness: string;
  preferred_model: string;
  builder_paused: boolean;
  machine_locked?: boolean;
  focus_rank?: number | null;
  stack_revision: number;
  active_work_title?: string | null;
  queued_count: number;
  replicas?: WorkspaceReplicaDto[];
}

export interface DesktopWorkItem {
  project_id: string;
  work_item_id: string;
  title: string;
  status: string;
  priority: number;
  summary: string;
  stack_revision: number;
  prompt?: string | null;
  agent_name: string;
  origin: string;
  updated_at_ms: number;
}

export interface DesktopActiveRun {
  run_key: string;
  project_id: string;
  lease_id?: string | null;
  thread_id?: string | null;
  worker_id: string;
  harness: string;
  model: string;
  status: string;
  is_active: boolean;
  active_tool?: string | null;
  summary: string;
  claimed_work_ids: string[];
  plan_items: string[];
  worktree_path?: string | null;
  updated_at_ms: number;
}

export interface PmInboxItemDto {
  id: string;
  source_kind: string;
  label: string;
  active: boolean;
}

export interface DesktopPmInbox {
  project_id: string;
  active?: PmInboxItemDto | null;
  queued: PmInboxItemDto[];
}

export interface OpsChunk {
  stream: string;
  seq: number;
  data: string;
}

export interface DesktopOpsRun {
  key: string;
  exec_id: string;
  node_id: string;
  node_label: string;
  language: string;
  caller: string;
  code_preview: string;
  code?: string | null;
  cwd?: string | null;
  status: string;
  exit_code?: number | null;
  duration_ms?: number | null;
  truncated: boolean;
  error?: string | null;
  started_at_ms: number;
  finished_at_ms?: number | null;
  chunks: OpsChunk[];
}

export interface RuntimeProfileDto {
  id: string;
  profile_id?: string;
  name: string;
  description: string;
  tags?: string[];
  is_active?: boolean;
}

export interface ProfileCatalogDto {
  active_profile_id: string;
  profiles: RuntimeProfileDto[];
}

export interface QuotaWindowDto {
  id: string;
  label: string;
  window: string;
  remaining_percent: number;
  used_percent: number;
  metered?: boolean;
  reset_after_secs?: number | null;
  resets_at?: string | null;
  note?: string | null;
}

export interface SubscriptionQuotaDto {
  provider: string;
  display_name: string;
  harnesses?: string[];
  status: string;
  account?: string | null;
  plan?: string | null;
  source_node: string;
  pool_note?: string | null;
  error?: string | null;
  windows?: QuotaWindowDto[];
  fetched_at: string;
}

export interface SubscriptionQuotasSnapshot {
  fetched_at: string;
  cached: boolean;
  subscriptions?: SubscriptionQuotaDto[];
}

export interface NodeResourceSnapshot {
  node_id: string;
  node_label: string;
  role: string;
  online: boolean;
  logical_cpus: number;
  cpu_usage_percent?: number | null;
  load_avg_1m?: number | null;
  mem_total_mib: number;
  mem_used_mib: number;
  mem_used_percent: number;
  disk_path: string;
  disk_total_gib: number;
  disk_used_gib: number;
  disk_available_gib?: number;
  disk_used_percent: number;
  disk_available_percent?: number;
  disk_actual_used_percent?: number | null;
  disk_reserved_bytes?: number;
  active_builders: number;
  active_builders_known?: boolean;
  active_harnesses?: string[];
  sampled_at: string;
  error?: string | null;
}

export interface ClusterResourcesSnapshot {
  sampled_at: string;
  nodes?: NodeResourceSnapshot[];
}

export type GlobalGoalKind = "milestone" | "evergreen";
export type GlobalGoalStatus = "active" | "paused" | "achieved" | "archived";
export type GoalAutonomyMode = "pre_flight_veto" | "propose_only" | "immediate";
export type GoalDispatchStatus =
  | "pending_veto"
  | "awaiting_approval"
  | "dispatched"
  | "completed"
  | "failed"
  | "vetoed"
  | "skipped";

export interface GoalProgressNoteDto {
  id: string;
  timestamp: string;
  kind: string;
  project_id?: string | null;
  provider?: string | null;
  harness?: string | null;
  model?: string | null;
  summary: string;
}

export interface GlobalGoalDto {
  id: string;
  title: string;
  description: string;
  kind: GlobalGoalKind;
  status: GlobalGoalStatus;
  priority: number;
  target_projects?: string[];
  excluded_projects?: string[];
  preferred_providers?: string[];
  preferred_harnesses?: string[];
  autonomy: GoalAutonomyMode;
  cooldown_secs: number;
  last_dispatched_at?: string | null;
  dispatch_count: number;
  completed_count: number;
  vetoed_count: number;
  progress_notes?: GoalProgressNoteDto[];
  created_at: string;
  updated_at: string;
}

export type QuotaPacingMode = "reset_ratio_ramp" | "steady_daily";
export type QuotaEntropyPosture = "focused" | "balanced" | "liberal";
export type ProjectQuotaAbsorption = "standard" | "high" | "unlimited";
export type QuotaDispatchMode = "pm_review_brief" | "qa_pass" | "specialist_run";

export interface ProjectQuotaProfileDto {
  absorption: ProjectQuotaAbsorption;
  emphasis?: string;
  allow_specialist_when_queued?: boolean;
}

export interface ProjectQuotaAllocationInsightDto {
  project_id: string;
  project_name: string;
  configured_share_percent?: number | null;
  effective_target_percent: number;
  recent_goal_dispatches: number;
  actual_goal_share_percent: number;
  recent_project_runs: number;
  recent_project_tokens: number;
  actual_usage_share_percent: number;
  deficit_percent: number;
  hours_since_last_goal_dispatch?: number | null;
  priority_rank: number;
  absorption?: ProjectQuotaAbsorption;
  emphasis?: string;
  allow_specialist_when_queued?: boolean;
  focus_rank?: number | null;
  builder_paused?: boolean;
}

export interface GoalDispatchDto {
  id: string;
  goal_id: string;
  goal_title: string;
  project_id: string;
  title: string;
  prompt: string;
  provider: string;
  window_id?: string | null;
  required_harness: string;
  required_model?: string | null;
  rationale: string;
  status: GoalDispatchStatus;
  created_at: string;
  execute_at?: string | null;
  dispatched_at?: string | null;
  resolved_at?: string | null;
  resolution_note?: string | null;
  signal_id?: string | null;
  work_item_id?: string | null;
  remaining_percent_at_plan?: number | null;
  reset_after_secs_at_plan?: number | null;
  pacing_mode?: QuotaPacingMode | null;
  urgency_score?: number | null;
  entropy_posture?: QuotaEntropyPosture | null;
  pm_outcome?: string | null;
  dispatch_mode?: QuotaDispatchMode;
  target_agent_profile_id?: string | null;
  drain_campaign_id?: string | null;
}

export interface GoalDirectorConfigDto {
  enabled: boolean;
  veto_window_secs: number;
  evaluation_interval_secs: number;
  idle_grace_secs: number;
  reserve_floor_percent: number;
  max_concurrent_goal_runs: number;
  allow_busy_projects: boolean;
  daily_usage_retention_days: number;
  next_evaluation_at?: string | null;
  last_evaluation_at?: string | null;
  last_decision_summary?: string | null;
  project_quota_shares?: Record<string, number>;
  pacing_mode?: QuotaPacingMode;
  cram_window_hours?: number;
  ramp_speed_multiplier?: number;
  final_reserve_floor_percent?: number;
  target_landing_buffer_hours?: number;
  daily_target_percent?: number | null;
  entropy_ceiling?: QuotaEntropyPosture;
  project_quota_profiles?: Record<string, ProjectQuotaProfileDto>;
}

export interface DailyProviderUsageDto {
  date: string;
  provider: string;
  window_id: string;
  window_kind: string;
  samples_count: number;
  min_remaining_percent: number;
  max_remaining_percent: number;
  latest_remaining_percent: number;
  estimated_used_delta_percent: number;
  resets_detected: number;
  latest_resets_at?: string | null;
  latest_reset_after_secs?: number | null;
}

export interface DailyModelUsageDto {
  date: string;
  provider: string;
  harness: string;
  model: string;
  runs_count: number;
  input_tokens: number;
  output_tokens: number;
  cached_input_tokens: number;
}

export interface ProviderPaceInsightDto {
  provider: string;
  display_name: string;
  harnesses: string[];
  window_id: string;
  window_label: string;
  window_kind: string;
  remaining_percent: number;
  used_percent: number;
  metered?: boolean;
  resets_at?: string | null;
  reset_after_secs?: number | null;
  today_burn_percent: number;
  avg_daily_burn_percent_7d: number;
  projected_unspent_at_reset_percent?: number | null;
  above_reserve_floor: boolean;
  pacing_mode?: QuotaPacingMode;
  effective_reserve_floor_percent?: number;
  time_remaining_ratio?: number | null;
  remaining_to_time_ratio?: number | null;
  daily_target_percent?: number | null;
  urgency_score?: number;
  urgency_band?: string;
  recommended_entropy?: QuotaEntropyPosture;
  landing_target_percent?: number;
  landing_runway_hours?: number | null;
  required_burn_per_hour_percent?: number | null;
  recent_burn_per_hour_percent?: number | null;
  burn_velocity_ratio?: number | null;
  projected_remaining_at_landing_percent?: number | null;
  burst_guard_remaining_percent?: number | null;
  recommended_intensity?: string;
  active_drain_id?: string | null;
  active_drain_reset_at?: string | null;
  active_drain_title?: string | null;
}

export type QuotaDrainSource =
  | "operator_chat"
  | "operator_ui"
  | "operator_cli"
  | "external_watcher"
  | "api_ingest";

export type QuotaDrainStatus = "active" | "completed" | "cancelled";

export type QuotaDrainMode = "priorities" | "directed";

export interface QuotaDrainCampaignDto {
  id: string;
  provider: string;
  reset_at: string;
  status: QuotaDrainStatus;
  mode: QuotaDrainMode;
  title: string;
  focus_directive?: string;
  target_projects?: string[];
  excluded_projects?: string[];
  target_goal_ids?: string[];
  target_agent_profiles?: string[];
  dispatch_modes?: QuotaDispatchMode[];
  target_floor_percent: number;
  burst_floor_percent: number;
  max_concurrent_runs: number;
  allow_busy_projects: boolean;
  source: QuotaDrainSource;
  source_label?: string | null;
  dedupe_key?: string | null;
  raw_notice?: string | null;
  initial_remaining_percent?: number | null;
  last_remaining_percent?: number | null;
  dispatches_staged: number;
  resolution_note?: string | null;
  created_at: string;
  updated_at: string;
  completed_at?: string | null;
}

export interface QuotaResetNoticeIngestRequestDto {
  notice_text?: string | null;
  provider?: string | null;
  reset_at?: string | null;
  mode?: QuotaDrainMode | null;
  title?: string | null;
  focus_directive?: string | null;
  target_projects?: string[];
  excluded_projects?: string[];
  target_goal_ids?: string[];
  target_agent_profiles?: string[];
  dispatch_modes?: QuotaDispatchMode[];
  target_floor_percent?: number | null;
  burst_floor_percent?: number | null;
  max_concurrent_runs?: number | null;
  allow_busy_projects?: boolean | null;
  source?: QuotaDrainSource | null;
  source_label?: string | null;
  dedupe_key?: string | null;
}

export interface DailyUsageAnalyticsDto {
  generated_at: string;
  days: number;
  pace_insights: ProviderPaceInsightDto[];
  provider_daily: DailyProviderUsageDto[];
  model_daily: DailyModelUsageDto[];
}

export type ModelIntelligenceTier =
  | "system_one"
  | "fast_router"
  | "balanced"
  | "frontier_high"
  | "frontier_xhigh";

export interface ModelExpertiseEntryDto {
  model_id: string;
  provider_pool: string;
  harness: string;
  intelligence_tier: ModelIntelligenceTier;
  best_for: string[];
  avoid_for: string[];
  quota_characteristics?: string;
  caching_notes?: string;
  operational_tips?: string;
  verified_runs: number;
  updated_at: string;
}

export interface SlotIntelligencePolicyDto {
  slot_key: string;
  label: string;
  min_intelligence_tier: ModelIntelligenceTier;
  autonomous_lateral_swap_allowed: boolean;
  downgrade_requires_operator_approval: boolean;
  notes?: string;
}

export type ModelProofKind =
  | "live_probe"
  | "shadow_comparison"
  | "production_telemetry"
  | "operator_approved";

export interface ModelProofRecordDto {
  id: string;
  model_id: string;
  target_role: string;
  proof_kind: ModelProofKind;
  passed: boolean;
  score_percent: number;
  checks_passed: number;
  checks_total: number;
  latency_ms: number;
  input_tokens: number;
  output_tokens: number;
  cached_input_tokens: number;
  compared_against_model?: string | null;
  evidence_summary: string;
  verified_at: string;
  expires_at?: string | null;
}

export interface ModelExpertiseChangeRecordDto {
  id: string;
  target_kind: string;
  target_id: string;
  previous_model?: string | null;
  new_model: string;
  previous_harness?: string | null;
  new_harness?: string | null;
  rationale: string;
  operator_approved: boolean;
  proof_id?: string | null;
  proof_summary?: string | null;
  changed_at: string;
}

export interface ModelExpertiseKbDto {
  operator_philosophy: string;
  playbook_markdown: string;
  models: ModelExpertiseEntryDto[];
  slot_policies: SlotIntelligencePolicyDto[];
  proofs?: ModelProofRecordDto[];
  recent_changes: ModelExpertiseChangeRecordDto[];
  updated_at: string;
}

export interface GoalDirectorOverviewDto {
  config: GoalDirectorConfigDto;
  goals: GlobalGoalDto[];
  dispatches: GoalDispatchDto[];
  analytics: DailyUsageAnalyticsDto;
  project_allocations?: ProjectQuotaAllocationInsightDto[];
  cluster_idle: boolean;
  idle_secs: number;
  active_builders_count: number;
  model_expertise_kb?: ModelExpertiseKbDto | null;
  quota_drains?: QuotaDrainCampaignDto[];
}

export type InboxCategory =
  | "question_awaiting_answer"
  | "blocked_agent"
  | "failed_task"
  | "conflicting_change"
  | "completed_awaiting_inspection"
  | "decision_awaiting_approval"
  | "agent_waiting_resources";

export type InboxSeverity = "critical" | "high" | "normal" | "low";

export interface InboxActionDto {
  kind: string;
  label: string;
  style?: "primary" | "danger" | "secondary" | string;
  payload?: Record<string, unknown>;
}

export type InboxAttentionLevel =
  | "informational"
  | "review_recommended"
  | "decision_required";

export interface InboxOperatorBriefDto {
  headline: string;
  what_was_done: string;
  why_it_matters: string;
  results?: string[];
  risks?: string[];
  attention_level: InboxAttentionLevel;
  attention_reason: string;
  whats_next?: string | null;
  technical_details?: string | null;
  generated_by?: string;
}

export interface InboxEntryDto {
  id: string;
  category: InboxCategory;
  severity: InboxSeverity;
  title: string;
  summary: string;
  detail?: string | null;
  project_id?: string | null;
  work_item_id?: string | null;
  iso_node_id?: string | null;
  created_at: string;
  metadata?: Record<string, unknown>;
  actions: InboxActionDto[];
  topic_key?: string | null;
  fingerprint?: string | null;
  bundled_entry_ids?: string[];
  superseded_entry_ids?: string[];
  curation_note?: string | null;
  operator_brief?: InboxOperatorBriefDto | null;
}

export type InboxCurationDecisionKind =
  | "supersede"
  | "auto_resolve"
  | "bundle"
  | "reprioritize"
  | "snooze";

export interface InboxCurationRecordDto {
  entry_id: string;
  fingerprint: string;
  decision_kind: InboxCurationDecisionKind;
  canonical_entry_id?: string | null;
  group_key?: string | null;
  override_title?: string | null;
  override_summary?: string | null;
  override_severity?: InboxSeverity | null;
  operator_brief?: InboxOperatorBriefDto | null;
  original_title?: string | null;
  original_category?: InboxCategory | null;
  project_id?: string | null;
  reason: string;
  law_id?: string | null;
  curated_by: string;
  expires_at?: string | null;
  user_restored?: boolean;
  created_at: string;
  updated_at: string;
}

export interface InboxStewardStatusDto {
  enabled: boolean;
  running: boolean;
  active_model?: string | null;
  last_run_at?: string | null;
  last_summary?: string | null;
  last_error?: string | null;
  active_curations_count: number;
  total_passes: number;
  total_zero_llm_skips: number;
  last_input_tokens: number;
  last_output_tokens: number;
}

export interface ExecutionInboxDto {
  total_count: number;
  critical_count: number;
  counts_by_category: Record<string, number>;
  entries: InboxEntryDto[];
  curated_entries?: InboxCurationRecordDto[];
  steward_status?: InboxStewardStatusDto | null;
  generated_at: string;
}

export type WorkspaceSyncResolution =
  | "keep_destination"
  | "backup_target_and_apply_source"
  | "overwrite_target_with_source"
  | "sync_destination_to_source";

export type ReconciliationStrategy =
  | "backup_and_adopt_leader"
  | "adopt_leader"
  | "acknowledge";

export type InterventionActionDto =
  | {
      action: "pause_agent" | "resume_agent";
      project_id: string;
      harness?: string | null;
      thread_id?: string | null;
    }
  | {
      action: "reassign_machine";
      project_id: string;
      work_item_id?: string | null;
      target_worker_id: string;
      harness?: string | null;
    };

export interface AttentionSummary {
  pending_reply_count: number;
  waiting_handoff_count: number;
  active_run_count: number;
  unread_chat_count: number;
  total_attention_count: number;
  critical_attention_count?: number;
  tray_mood: "offline" | "attention" | "active" | "online";
  status_line: string;
}

export interface DesktopSnapshot {
  connection_phase: ConnectionPhase;
  last_error?: string | null;
  active_profile_id: string;
  profiles: PublicConnectionProfile[];
  preferences: DesktopPreferences;
  health?: DaemonHealthDto | null;
  cluster?: ClusterStatus | null;
  active_destination: string;
  chats: ChatStackSummaryDto[];
  unread_by_destination: Record<string, number>;
  messages: DesktopChatMessage[];
  has_more_history: boolean;
  oldest_seq?: number | null;
  activity: ChatActivityState;
  selected_worker?: string | null;
  pending_replies: PendingReplyItem[];
  browser_handoffs: BrowserHandoffSessionDto[];
  projects: ProjectOverviewDto[];
  work_items_by_project: Record<string, DesktopWorkItem[]>;
  active_runs: DesktopActiveRun[];
  pm_inboxes: Record<string, DesktopPmInbox>;
  ops_runs: DesktopOpsRun[];
  profile_catalog?: ProfileCatalogDto | null;
  quotas?: SubscriptionQuotasSnapshot | null;
  resources?: ClusterResourcesSnapshot | null;
  goals_overview?: GoalDirectorOverviewDto | null;
  execution_inbox?: ExecutionInboxDto | null;
  attention: AttentionSummary;
}

export interface ConnectionProbeResult {
  reachable: boolean;
  authorized: boolean;
  latency_ms: number;
  auth_mode?: string | null;
  local_open_auth: boolean;
  health?: DaemonHealthDto | null;
  error?: string | null;
}

export interface ChatArchiveSearchHitDto {
  seq: number;
  message_id: string;
  destination: string;
  sender: string;
  content: string;
  snippet: string;
  created_at: string;
  score: number;
}

export interface PeerFsTreeEntry {
  path: string;
  is_dir: boolean;
  status: string;
  added_lines: number;
  removed_lines: number;
}

export interface PeerWorktreeInfo {
  path: string;
  name: string;
  branch?: string | null;
  head_commit?: string | null;
  is_main: boolean;
  dirty_count: number;
  is_active_workspace: boolean;
}

export interface PeerFsTreeResponse {
  ok: boolean;
  resolved_path: string;
  active_workspace_path: string;
  entries: PeerFsTreeEntry[];
  worktrees: PeerWorktreeInfo[];
  error?: string | null;
}

export interface PeerFileVisualDiff {
  project_id: string;
  path: string;
  status: string;
  added_lines: number;
  removed_lines: number;
  is_binary: boolean;
  truncated: boolean;
  unified_diff: string;
  old_content: string;
  new_content: string;
}

export interface PeerFsDiffResponse {
  ok: boolean;
  diff?: PeerFileVisualDiff | null;
  error?: string | null;
}

export interface ContextSelectionItemDto {
  id: string;
  category: string;
  title: string;
  source: string;
  chars: number;
  estimated_tokens: number;
  selection_reason: string;
  preview?: string | null;
  full_content?: string | null;
  origin_kind?: string | null;
  origin_label?: string | null;
  origin_location?: string | null;
  injection_channel?: string | null;
  source_node_id?: string | null;
}

export interface ContextExclusionItemDto {
  id: string;
  category: string;
  title: string;
  source: string;
  chars: number;
  estimated_tokens: number;
  exclusion_reason: string;
}

export interface ContextTokenBreakdownDto {
  kb_tokens: number;
  project_history_tokens: number;
  skills_tokens: number;
  instructions_tokens: number;
  conversations_tokens: number;
  total_estimated_tokens: number;
  excluded_estimated_tokens: number;
}

export interface ContextCompositionReportDto {
  target_role: string;
  project_id?: string | null;
  harness?: string | null;
  context_policy: string;
  included_kb_docs: ContextSelectionItemDto[];
  project_history: ContextSelectionItemDto[];
  selected_skills: ContextSelectionItemDto[];
  active_instructions: ContextSelectionItemDto[];
  relevant_conversations: ContextSelectionItemDto[];
  excluded_context: ContextExclusionItemDto[];
  token_breakdown: ContextTokenBreakdownDto;
  composed_prompt_preview: string;
  stable_prefix_estimated_tokens?: number;
  generated_at: string;
}

export interface SystemPromptCatalogEntryDto {
  id: string;
  building_id: string;
  building_label: string;
  role_id: string;
  title: string;
  category: string;
  source_crate: string;
  source_file: string;
  source_symbol: string;
  injection_channel: string;
  summary: string;
  prompt_text: string;
  chars: number;
  estimated_tokens: number;
}

export interface SystemPromptCatalogDto {
  entries: SystemPromptCatalogEntryDto[];
  total_prompts: number;
  total_chars: number;
  total_estimated_tokens: number;
  generated_at: string;
}

export interface InterAgentRouteRequestDto {
  from_entity_id: string;
  target_entity_id?: string | null;
  capability_query?: string | null;
  subject: string;
  message: string;
  project_id?: string | null;
  wait_for_reply?: boolean;
  hop_depth?: number;
  visited_chain?: string[];
}

export interface InterAgentMessageDto {
  msg_id: string;
  from_entity_id: string;
  to_entity_id: string;
  routing_mode: string;
  routing_reason: string;
  subject: string;
  payload: string;
  project_id?: string | null;
  response_summary?: string | null;
  hop_depth: number;
  status: string;
  created_at: string;
  completed_at?: string | null;
}

export interface ChatAsideAnchorDto {
  kind: "chat" | "message" | "question" | "inbox_entry" | "conflict" | string;
  message_id?: string | null;
  prompt_id?: string | null;
  entry_id?: string | null;
  project_id?: string | null;
  title?: string | null;
  excerpt?: string | null;
}

export interface ChatAsideTurnDto {
  turn_id: string;
  role: "user" | "assistant" | string;
  content: string;
  inspected_sources?: string[];
  model?: string | null;
  duration_ms?: number | null;
  created_at: string;
}

export interface ChatAsideThreadDto {
  thread_id: string;
  destination: string;
  anchor: ChatAsideAnchorDto;
  turns: ChatAsideTurnDto[];
  created_at: string;
  updated_at: string;
}
