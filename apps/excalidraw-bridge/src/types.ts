export type IsoPalette =
  | "grey"
  | "dark"
  | "orange"
  | "blue"
  | "purple"
  | "green"
  | "red"
  | "yellow"
  | "cyan"
  | "pink";

export interface IsoCoord {
  x: number;
  y: number;
  z: number;
}

export interface InspectInfo {
  title: string;
  badge: string;
  accent: string;
  subtitle?: string;
  body?: string;
  fields?: [string, string][];
}

export type IsoDir = "pos_x" | "neg_x" | "pos_y" | "neg_y";
export type BeltRailStyle = "solid" | "dotted" | "dashed" | "chute";
export type BeltChevronStyle = "single" | "double" | "bracketed";
export type ParcelShape = "bundle" | "reply" | "ticket" | "pill" | "parcel" | "chip" | "loupe";

export interface SplitterExit {
  id: string;
  facing: IsoDir;
  stencil: string;
  route_key: string;
  palette: IsoPalette;
  offset_x: number;
  offset_y: number;
}

export type AnimHint =
  | "static"
  | "drop_in"
  | "cutoff_slice"
  | "belt_flow"
  | "pulse_active"
  | "arc_bin";

export type RenderPrimitive =
  | {
      kind: "box";
      id: string;
      node_id: string;
      x: number;
      y: number;
      z: number;
      w: number;
      d: number;
      h: number;
      palette: IsoPalette;
      opacity: number;
      dashed: boolean;
      struck: boolean;
      face_label?: string;
      anim: AnimHint;
      inspect?: InspectInfo;
    }
  | {
      kind: "belt";
      id: string;
      node_id: string;
      x: number;
      y: number;
      z: number;
      length: number;
      width: number;
      palette: IsoPalette;
      active_flow: boolean;
      inspect?: InspectInfo;
    }
  | {
      kind: "cutoff_plane";
      id: string;
      node_id: string;
      x: number;
      y: number;
      z: number;
      w: number;
      d: number;
      badge: string;
      inspect?: InspectInfo;
    }
  | {
      kind: "connector";
      id: string;
      from: IsoCoord;
      to: IsoCoord;
      color: string;
      dashed: boolean;
      animated: boolean;
    }
  | {
      kind: "context_wire";
      id: string;
      context_id: string;
      context_label: string;
      context_kind: string;
      from_node_id: string;
      to_node_id: string;
      target_role: string;
      target_label: string;
      from: IsoCoord;
      to: IsoCoord;
      color: string;
      elevated: boolean;
      dashed: boolean;
      inspect?: InspectInfo;
    }
  | {
      kind: "external_cable";
      id: string;
      node_id: string;
      from: IsoCoord;
      elbow_outer: IsoCoord;
      elbow_inner: IsoCoord;
      to: IsoCoord;
      label: string;
      detail?: string;
      color: string;
      flow: "inbound" | "outbound" | "idle" | string;
      active: boolean;
      inspect?: InspectInfo;
    }
  | {
      kind: "floor_caption";
      id: string;
      node_id: string;
      at: IsoCoord;
      title: string;
      metric?: string;
      color: string;
    }
  | {
      kind: "model_tag";
      id: string;
      node_id: string;
      at: IsoCoord;
      model_label: string;
      status: string;
      detail?: string;
      inspect?: InspectInfo;
    }
  | {
      kind: "timer_dial";
      id: string;
      node_id: string;
      at: IsoCoord;
      is_open: boolean;
      buffered_count: number;
      max_messages: number;
      quiet_ratio: number;
      max_ratio: number;
      quiet_remaining_ms: number;
      max_remaining_ms: number;
      last_reason?: string;
      inspect?: InspectInfo;
    }
  | {
      kind: "fs_node";
      id: string;
      node_id: string;
      project_id: string;
      worker_id?: string;
      worktree_path?: string;
      path: string;
      name: string;
      is_dir: boolean;
      folded: boolean;
      status: string;
      changed_descendants: number;
      added_lines: number;
      removed_lines: number;
      last_edit_seq: number;
      x: number;
      y: number;
      z: number;
      w: number;
      d: number;
      h: number;
      palette: IsoPalette;
      inspect?: InspectInfo;
    }
  | {
      kind: "worktree_node";
      id: string;
      node_id: string;
      project_id: string;
      worker_id?: string;
      path: string;
      label: string;
      branch?: string;
      head_commit?: string;
      index: number;
      total_count: number;
      is_main: boolean;
      is_detached: boolean;
      is_locked: boolean;
      is_prunable: boolean;
      dirty_count: number;
      ahead_count?: number;
      behind_count?: number;
      touched_areas?: string[];
      desired_worktree_limit?: number;
      is_staged: boolean;
      is_active_workspace: boolean;
      x: number;
      y: number;
      z: number;
      w: number;
      d: number;
      h: number;
      palette: IsoPalette;
      inspect?: InspectInfo;
    }
  | {
      kind: "iso_action_chip";
      id: string;
      node_id: string;
      at: IsoCoord;
      label: string;
      action: string;
      project_id: string;
      worker_id?: string;
      target_path?: string;
      accent: string;
      disabled?: boolean;
    }
  | {
      kind: "iso_badge";
      id: string;
      node_id: string;
      at: IsoCoord;
      text: string;
      bg: string;
      fg: string;
      pulse?: boolean;
      inspect?: InspectInfo;
    }
  | {
      kind: "file_edit_beam";
      id: string;
      project_id: string;
      from_node_id: string;
      to_node_id: string;
      from: IsoCoord;
      to: IsoCoord;
      color: string;
      label: string;
      path: string;
      status: string;
      event_seq: number;
    }
  | {
      kind: "roadside_banner";
      id: string;
      node_id: string;
      x: number;
      y: number;
      z: number;
      w: number;
      d: number;
      h: number;
      post_h: number;
      facing: IsoDir;
      headline: string;
      subtitle?: string;
      accent: string;
      palette: IsoPalette;
      lamps?: boolean;
      anim: AnimHint;
      inspect?: InspectInfo;
    }
  | {
      kind: "belt_run";
      id: string;
      node_id: string;
      route_key: string;
      waypoints: IsoCoord[];
      width: number;
      palette: IsoPalette;
      rail_style: BeltRailStyle;
      chevron_style: BeltChevronStyle;
      active_flow: boolean;
      label?: string;
      inspect?: InspectInfo;
    }
  | {
      kind: "port_dock";
      id: string;
      node_id: string;
      role: "output" | "input";
      x: number;
      y: number;
      z: number;
      w: number;
      d: number;
      facing: IsoDir;
      stencil: string;
      palette: IsoPalette;
      active: boolean;
      queued_count: number;
      inspect?: InspectInfo;
    }
  | {
      kind: "splitter_hub";
      id: string;
      node_id: string;
      x: number;
      y: number;
      z: number;
      w: number;
      d: number;
      in_facing: IsoDir;
      exits: SplitterExit[];
      active_exit_id?: string;
      inspect?: InspectInfo;
    }
  | {
      kind: "conveyor_parcel";
      id: string;
      route_id: string;
      burst_id: string;
      clause_index: number;
      route_seq: number;
      batch_slot: number;
      batch_size: number;
      lane: string;
      target_node_id: string;
      exit_id: string;
      shape: ParcelShape;
      glyph: string;
      sub_glyph?: string;
      palette: IsoPalette;
      path: IsoCoord[];
      splitter_waypoint_index: number;
      entry_target: IsoCoord;
      factory_claimed: boolean;
      inspect?: InspectInfo;
    };

export interface IsoBounds {
  min_x: number;
  min_y: number;
  min_z: number;
  max_x: number;
  max_y: number;
  max_z: number;
}

export interface DraggableNodeInfo {
  node_id: string;
  label: string;
  anchor: IsoCoord;
  width: number;
  depth: number;
  bounds: IsoBounds;
  accent: string;
}

export interface RouteDecisionViz {
  id: string;
  burst_id: string;
  burst_seq?: number;
  clause_index: number;
  lane: string;
  intent: string;
  flow_kind?: string;
  from_node_id?: string;
  project_id?: string;
  work_id?: string;
  model?: string;
  priority: number;
  title: string;
  directive: string;
  reasoning: string;
  action_summary: string;
  target_node_id: string;
  target_label: string;
  linked_prim_ids?: string[];
  from: IsoCoord;
  to: IsoCoord;
  palette: IsoPalette;
  color: string;
  short_badge: string;
}

export interface CourierMissionViz {
  id: string;
  project_id: string;
  source_kind: string;
  source_id: string;
  label: string;
  trigger_reason: string;
  origin: IsoCoord;
  dock_stand: IsoCoord;
  dock_target: IsoCoord;
  event_tick: number;
  current_tick: number;
  phase: "handoff" | "returning" | "idle" | string;
  required_harness?: string | null;
  required_model?: string | null;
}

export interface BuildingModelTarget {
  id: string;
  kind: "builder" | "agent_profile" | "llm_building" | string;
  label: string;
  target_id: string;
  harness?: string | null;
  current_model: string;
  default_model?: string | null;
  is_override?: boolean;
  linked_prim_ids?: string[];
}

export interface RenderScene {
  show_grid: boolean;
  show_fs_tree?: boolean;
  snap_step: number;
  nodes: DraggableNodeInfo[];
  primitives: RenderPrimitive[];
  routes?: RouteDecisionViz[];
  active_route_id?: string | null;
  courier_missions?: CourierMissionViz[];
  building_models?: BuildingModelTarget[];
}

export interface FsTreeEntryViz {
  path: string;
  is_dir: boolean;
  status: string;
  added_lines: number;
  removed_lines: number;
}

export interface WorktreeViz {
  path: string;
  name: string;
  branch?: string;
  head_commit?: string;
  is_main: boolean;
  is_detached: boolean;
  is_locked: boolean;
  is_prunable: boolean;
  dirty_count: number;
  is_active_workspace: boolean;
  ahead_count?: number;
  behind_count?: number;
  touched_areas?: string[];
}

export interface WorktreeHoverMeta {
  projectId: string;
  workerId?: string;
  path: string;
  label: string;
  branch?: string;
  headCommit?: string;
  isMain: boolean;
  isDetached: boolean;
  isLocked: boolean;
  isPrunable: boolean;
  dirtyCount: number;
  aheadCount?: number;
  behindCount?: number;
  touchedAreas?: string[];
  desiredWorktreeLimit?: number;
  isStaged: boolean;
  isActiveWorkspace: boolean;
}

export interface FileDiffPreviewViz {
  path: string;
  status: string;
  added_lines: number;
  removed_lines: number;
  unified_diff: string;
}

export interface FileVisualDiff {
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

export interface EditorOption {
  id: string;
  label: string;
  command: string;
}

export interface OpenInEditorResult {
  editor_id: string;
  editor_label: string;
  path: string;
  is_dir: boolean;
}

export interface LocalDirEntry {
  name: string;
  path: string;
  is_git_repo: boolean;
  branch?: string;
  stack_hint?: string;
}

export interface LocalDirBrowseListing {
  current_path: string;
  parent_path?: string;
  current_is_git_repo: boolean;
  current_branch?: string;
  current_stack_hint?: string;
  entries: LocalDirEntry[];
}

export interface BurstConfigDto {
  quiet_window_ms: number;
  max_window_ms: number;
  max_messages: number;
  /** Per-project debounced periodic checkpoint interval in seconds (`0` disables `scheduled_tick`). */
  checkpoint_interval_secs?: number;
}

export interface BurstTimerViz {
  buffered_count: number;
  max_messages: number;
  quiet_remaining_ms: number;
  quiet_window_ms: number;
  max_remaining_ms: number;
  max_window_ms: number;
}

export interface FlushedBurstViz {
  burst_id: string;
  burst_seq: number;
  first_seq: number;
  last_seq: number;
  count: number;
  flush_reason: string;
  preview: string;
}

export interface CategorizerRunViz {
  burst_id: string;
  model: string;
  clause_count: number;
  input_tokens: number;
  output_tokens: number;
  error?: string | null;
}

export interface TokenUsageTotals {
  input_tokens: number;
  output_tokens: number;
  cached_input_tokens: number;
  total_tokens: number;
  call_count: number;
}

export interface RunTokenBreakdown {
  total: TokenUsageTotals;
  control_plane: TokenUsageTotals;
  builders: TokenUsageTotals;
  by_lane: Record<string, TokenUsageTotals>;
  by_project: Record<string, TokenUsageTotals>;
}

export interface SceneTelemetry {
  mode: string;
  show_grid: boolean;
  snap_step: number;
  event_count: number;
  total_messages: number;
  open_crate_count: number;
  total_bursts: number;
  project_count: number;
  bin_count: number;
  categorizer_inflight: boolean;
  routed_clauses: number;
  responder_inflight_lane?: string | null;
  responder_inflight_project?: string | null;
  active_llm_model?: string | null;
  outbound_pending_count?: number;
  outbound_composer_inflight?: boolean;
  outbound_composer_model?: string | null;
  outbound_total_passthrough?: number;
  outbound_total_composed?: number;
  active_timer: BurstTimerViz | null;
  last_cutoff: FlushedBurstViz | null;
  last_categorizer: CategorizerRunViz | null;
  run_tokens?: RunTokenBreakdown;
}

export interface LlmProviderStatus {
  configured: boolean;
  provider: string;
  model: string;
  auth_source: string;
  error?: string;
}

export interface SteeringNoteSnapshot {
  id: string;
  directive: string;
  source_message_ids?: string[];
  created_at: string;
}

export interface WorkItemSnapshot {
  id: string;
  project_id: string;
  title: string;
  prompt: string;
  status: "queued" | "active" | "completed" | "cancelled" | "failed";
  priority: number;
  agent_name: string;
  source_message_ids?: string[];
  steering_notes?: SteeringNoteSnapshot[];
  progress_note?: string;
  result_summary?: string;
  created_at: string;
  updated_at: string;
}

export interface ProjectStackSnapshot {
  active: WorkItemSnapshot | null;
  queued: WorkItemSnapshot[];
  recent_terminal: WorkItemSnapshot[];
}

export interface WorkspaceBindingSnapshot {
  worker_id: string;
  path: string;
  verified_git: boolean;
  default_branch?: string | null;
  git_remote?: string | null;
}

export type PropertyStateSnapshot<T> =
  | { state: "missing" }
  | { state: "dismissed" }
  | { state: "acquired"; value: T };

export interface WorkspaceReplicaSnapshot {
  worker_id: string;
  worker_label?: string;
  path: string;
  branch?: string | null;
  head_commit?: string | null;
  sync_commit?: string | null;
  has_dirty_snapshot?: boolean;
  sync_generation?: number;
  last_synced_at?: string;
}

export type ContextPolicy = "strict" | "project_only" | "host_default";

export type ContextKind = "guardrail" | "law" | "guidance" | "capability";

export type ContextResponsibility =
  | "general"
  | "delivery_and_git"
  | "safety_and_uncertainty"
  | "architecture_and_code"
  | "verification_and_review"
  | "ops_and_cluster";

export type ContextScope = "global" | "projects" | "attached_only";

export type ContextTarget =
  | "auto"
  | "project_manager"
  | "builders"
  | "codex"
  | "claude"
  | "pi"
  | "agy"
  | "specialists"
  | "system_ops";

export interface BuiltinProcessContextSpec {
  id: string;
  name: string;
  short_label: string;
  description: string;
  directive: string;
  auto_tools: string[];
  injects_live_context: boolean;
}

export interface ComposableContext {
  id: string;
  name: string;
  short_label?: string;
  description: string;
  kind: ContextKind;
  responsibility: ContextResponsibility;
  scope: ContextScope;
  targets: ContextTarget[];
  priority: number;
  directive: string;
  skills: string[];
  bound_projects: string[];
  excluded_projects: string[];
  enabled: boolean;
  builtin?: boolean;
  auto_tools?: string[];
  injects_live_context?: boolean;
  updated_at?: string;
}

export interface ResolvedComposedContext {
  id: string;
  name: string;
  short_label: string;
  kind: ContextKind;
  responsibility: ContextResponsibility;
  scope: ContextScope;
  priority: number;
  activation_source: string;
  resolved_targets: ContextTarget[];
  skills?: string[];
  directive: string;
}

export interface SkippedComposedContext {
  id: string;
  name: string;
  kind: ContextKind;
  reason: string;
}

export interface ComposedSkillRef {
  skill: string;
  sources: string[];
}

export interface ComposedContextBundle {
  target_role: string;
  target_harness?: string | null;
  project_id?: string | null;
  active: ResolvedComposedContext[];
  skipped: SkippedComposedContext[];
  composed_skills: ComposedSkillRef[];
  has_guardrails: boolean;
  has_laws: boolean;
  prompt_markdown: string;
}

export interface ComposedContextsPreviewResponse {
  ok?: boolean;
  bundle: ComposedContextBundle;
  context_policy: ContextPolicy | string;
  isolation_summary?: string | null;
  repo_root_instructions_present?: boolean;
  repo_root_instructions_preview?: string | null;
}

export interface AvailableSkillInfo {
  name: string;
  description: string;
  source: string;
  path: string;
}

export interface ProjectPropertiesSnapshot {
  git_repo: PropertyStateSnapshot<WorkspaceBindingSnapshot>;
  preferred_harness: string;
  preferred_model: string;
  builder_paused: boolean;
  desired_worktree_limit?: number;
  consecutive_worktree_overrides?: number;
  last_worktree_override_reason?: string | null;
  workspace_replicas?: WorkspaceReplicaSnapshot[];
  default_context_policy?: ContextPolicy | string;
  attached_contexts?: string[];
  disabled_contexts?: string[];
  default_skills?: string[];
}

export interface EffectiveLaunchPermissionsSnapshot {
  requested_access: string;
  effective_access: string;
  sandbox_mode: string;
  permission_mode: string;
  enforced_allowed_tools: string[];
  enforced_allowed_commands: string[];
  enforced_owned_paths: string[];
  enforcement_notes?: string[];
  acknowledged_by?: string;
}

export interface TrackedThreadSnapshot {
  thread_id: string;
  project_id: string;
  worker_id: string;
  harness_kind: string;
  session_ref: string;
  model: string;
  requested_model?: string | null;
  effective_permissions?: EffectiveLaunchPermissionsSnapshot | null;
  ownership: "managed" | "external";
  status: string;
  active_tool?: string | null;
  cursor: number;
  rolling_summary: string;
  active_work_ids: string[];
  updated_at: string;
}

export interface StackLeaseSnapshot {
  lease_id: string;
  project_id: string;
  thread_id: string;
  worker_id: string;
  harness_kind: string;
  stack_revision: number;
  claimed_work_ids: string[];
  state: "active" | "negotiating" | "waiting_for_user" | "settled" | "released" | string;
  negotiation_round: number;
  role?: string | null;
  owned_paths?: string[];
  worktree_path?: string | null;
  access?: "read_write" | "read_only" | string;
  skills?: string[];
  context_policy?: "project_only" | "strict" | "host_default" | string;
  baseline_git_head?: string | null;
  note?: string | null;
  created_at: string;
  updated_at: string;
}

export interface AgentProfileSnapshot {
  id: string;
  project_id: string;
  name: string;
  description: string;
  job_instructions: string;
  access: "read_write" | "read_only" | string;
  context_policy: "project_only" | "strict" | "host_default" | string;
  skills?: string[];
  allowed_tools?: string[];
  allowed_commands?: string[];
  triggers?: Array<
    | { kind: "manual" }
    | { kind: "on_agent_settled"; harnesses?: string[]; path_globs?: string[] }
    | { kind: "on_stack_drained"; ignore_internal_work?: boolean }
    | { kind: "timer"; interval_secs: number; prompt?: string | null }
  >;
  model?: string | null;
  enabled: boolean;
  created_at?: string;
  updated_at?: string;
}

export interface HarnessEventRecordSnapshot {
  seq: number;
  project_id: string;
  thread_id: string;
  worker_id: string;
  harness_kind: string;
  lease_id?: string | null;
  stack_revision: number;
  event_type: string;
  summary: string;
  raw_json: string;
  timestamp: string;
}

export interface WorkspaceEvidenceSnapshot {
  workspace_path: string;
  exists: boolean;
  is_git_repo: boolean;
  branch?: string | null;
  head_commit?: string | null;
  status_short: string;
  diff_stat: string;
  changed_files: string[];
  recent_commits: string[];
}

export interface HarnessCapabilitiesSnapshot {
  harness_kind: "pi" | "codex" | "claude" | "agy" | "opencode" | string;
  transport: string;
  contract_injection: string;
  native_follow_up_queue: boolean;
  supports_mid_turn_steer: boolean;
  native_plan_stream: boolean;
  side_thread_strategy: string;
  default_model: string;
  persist_external_sessions?: boolean | null;
}

export interface ProjectMetaSnapshot {
  id: string;
  name: string;
  aliases: string[];
  summary: string;
  repo_path?: string | null;
  properties?: ProjectPropertiesSnapshot;
  stack_revision?: number;
  default_agent: string;
  created_at: string;
  updated_at: string;
  last_active_at: string;
}

export interface ProjectSnapshot {
  project: ProjectMetaSnapshot;
  stack: ProjectStackSnapshot;
}

export interface GlobalProjectContextSnapshot {
  projects: ProjectSnapshot[];
}

export interface PartCatalogEntry {
  part: string;
  id: string;
  name: string;
  category: string;
}

export interface BehaviorRule {
  id: string;
  event: string;
  zone: string;
  part: string;
  op: string;
  label_template: string;
  enabled: boolean;
}

export interface VizEvent {
  type: string;
  [key: string]: unknown;
}

export type QueueReceiptStatus =
  | "queued"
  | "in_progress"
  | "updated"
  | "waiting_to_start"
  | "completed";

export interface QueueReceiptItem {
  title: string;
  status: QueueReceiptStatus;
}

export interface ProjectQueueReceiptWidget {
  kind: "project_queue_receipt";
  version: 1;
  receipt_key: string;
  supersedes_key?: string;
  project_id: string;
  project_name: string;
  status: QueueReceiptStatus;
  goal: string;
  understood: string;
  next_step: string;
  stack_revision: number;
  items?: QueueReceiptItem[];
}

export interface GoalDispatchNoticeWidget {
  kind: "goal_dispatch_notice";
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
  | "expired";

export interface QuestionOption {
  label: string;
  description?: string | null;
  recommended?: boolean;
}

export interface StructuredQuestion {
  id: string;
  header?: string | null;
  question: string;
  options: QuestionOption[];
  multi_select: boolean;
  allow_other: boolean;
  is_secret: boolean;
}

export interface QuestionAnswer {
  question_id: string;
  selected: string[];
  other_text?: string | null;
}

export interface QuestionPromptWidget {
  kind: "question_prompt";
  prompt_id: string;
  source: QuestionPromptSource;
  title: string;
  summary?: string | null;
  project_id?: string | null;
  harness?: string | null;
  worker_id?: string | null;
  thread_id?: string | null;
  destination?: string | null;
  questions: StructuredQuestion[];
  status: QuestionPromptStatus;
  answers: QuestionAnswer[];
  resolved_by?: string | null;
  created_at: string;
  resolved_at?: string | null;
}

export type ChatWidget =
  | ProjectQueueReceiptWidget
  | GoalDispatchNoticeWidget
  | QuestionPromptWidget;

export interface OutboundDeliveryTelemetry {
  queue_wait_ms: number;
  verify_ms: number;
  model_ms: number;
  end_to_end_ms: number;
  fast_path_downgraded?: boolean;
  downgrade_reason?: string | null;
  anchors_offered?: number;
  anchors_rejected?: number;
  widgets_emitted?: number;
  requires_reply_preserved?: boolean;
}

export interface ChatMessageItem {
  id: string;
  seq: number;
  sender: "user" | "assistant" | string;
  content: string;
  lane?: string;
  project_id?: string | null;
  burst_id?: string;
  batch_id?: string;
  delivery_mode?: string;
  composed_count?: number;
  model?: string | null;
  requires_reply?: boolean;
  sources?: string[];
  item_kinds?: string[];
  widgets?: ChatWidget[];
  telemetry?: OutboundDeliveryTelemetry | null;
  source_surface?: string | null;
  origin_node?: string | null;
  destination?: string | null;
}

export interface ChatStackSummary {
  destination: string;
  title: string;
  message_count: number;
  first_seq: number;
  last_seq: number;
  last_preview: string;
  created_at: string;
  updated_at: string;
}

export interface ChatArchiveSearchHit {
  seq: number;
  message_id: string;
  destination: string;
  sender: string;
  content: string;
  snippet: string;
  created_at: string;
  score: number;
}

export interface NodePlatformSnapshot {
  os?: string;
  arch?: string;
  environment?: string;
  capabilities?: string[];
}

export interface DaemonHealthSnapshot {
  ok: boolean;
  service: string;
  protocol_version: number;
  node: {
    node_id: string;
    label: string;
    created_at: string;
  };
  role: {
    role: "leader" | "follower" | "electing";
    term: number;
    leader_id?: string;
    leader_label?: string;
    leader_addr?: string | null;
  };
  head_cursor: {
    term: number;
    seq: number;
  };
  llm_configured: boolean;
  llm_provider: string;
  llm_model: string;
  llm_error?: string | null;
  mesh_provider: string;
  mesh_online: boolean;
  mesh_ip?: string | null;
  platform?: NodePlatformSnapshot;
}

export type ClusterHealthState =
  | "healthy"
  | "degraded_no_quorum"
  | "partitioned_suspended"
  | "reconciling"
  | string;

export type ReconciliationStrategy =
  | "backup_and_adopt_leader"
  | "adopt_leader"
  | "acknowledge_local";

export interface DaemonClusterSnapshot {
  self_node: {
    node_id: string;
    label: string;
  };
  role: DaemonHealthSnapshot["role"];
  term: number;
  failover_policy: string;
  leader_id?: string | null;
  leader_addr?: string | null;
  head_cursor: {
    term: number;
    seq: number;
  };
  health_state?: ClusterHealthState;
  writable?: boolean;
  quorum_size?: number;
  reachable_voters?: number;
  total_voters?: number;
  lease_remaining_ms?: number | null;
  pending_reconciliation?: boolean;
  divergence_reason?: string | null;
  mesh: {
    provider: string;
    online: boolean;
    ip?: string | null;
    dns_name?: string | null;
  };
  self_platform?: NodePlatformSnapshot;
  self_harnesses?: string[];
  peers: Array<{
    node_id: string;
    label: string;
    advertise_addr: string;
    role: string;
    online: boolean;
    last_applied_seq: number;
    harnesses?: string[];
    platform?: NodePlatformSnapshot;
  }>;
}

export type AuthScope = "view" | "execute" | "admin";

export interface PairedDeviceDto {
  device_id: string;
  label: string;
  surface: string;
  token_prefix?: string;
  scopes: AuthScope[];
  created_at: string;
  last_seen_at?: string | null;
  revoked?: boolean;
}

export interface PairingCodeDto {
  code: string;
  label: string;
  surface: string;
  scopes: AuthScope[];
  expires_at: string;
}

export interface ActiveSessionDto {
  session_id: string;
  device_id?: string | null;
  device_label: string;
  surface: string;
  transport: string;
  remote_addr?: string | null;
  scopes: AuthScope[];
  connected_at: string;
  last_activity_at: string;
}

export interface WorkspaceSyncConflictFileDto {
  path: string;
  status: string;
  side: string;
  detail?: string | null;
}

export interface WorkspaceSyncConflictDto {
  conflict_id: string;
  project_id: string;
  source_worker: string;
  target_worker: string;
  target_path: string;
  branch?: string | null;
  source_head_commit?: string | null;
  target_head_commit?: string | null;
  baseline_commit?: string | null;
  target_commits_ahead: number;
  reason: string;
  files: WorkspaceSyncConflictFileDto[];
  detected_at: string;
}

export type WorkspaceSyncResolution =
  | "keep_destination"
  | "backup_target_and_apply_source"
  | "sync_destination_to_source"
  | "overwrite_target";

export type StudioRuntimeModeDto =
  | { kind: "live" }
  | {
      kind: "simulation";
      simulation_name: string;
      isolated_profile_id?: string | null;
      previous_profile_id?: string | null;
      previous_profile_name?: string | null;
    };

export interface ChatProcessingFailureDto {
  message_id: string;
  destination: string;
  stage: string;
  error: string;
  actionable_hint?: string | null;
  retryable: boolean;
  retrying: boolean;
}

export interface OpsCodeChunkDto {
  stream: string;
  seq: number;
  data: string;
}

export interface OpsCodeRunDto {
  key: string;
  exec_id: string;
  node_id: string;
  node_label: string;
  language: string;
  caller: string;
  code_preview: string;
  cwd?: string;
  status: "running" | "ok" | "failed" | "timed_out" | "cancelled" | string;
  exit_code?: number;
  duration_ms?: number;
  truncated: boolean;
  error?: string;
  started_at_ms: number;
  finished_at_ms?: number;
  chunks: OpsCodeChunkDto[];
}

export type OpsCodeStreamEventDto =
  | {
      type: "started";
      exec_id: string;
      node_id: string;
      node_label: string;
      language: string;
      caller: string;
      code_preview: string;
      cwd?: string;
      timestamp_ms: number;
    }
  | {
      type: "chunk";
      exec_id: string;
      node_id: string;
      node_label: string;
      stream: string;
      seq: number;
      data: string;
    }
  | {
      type: "finished";
      exec_id: string;
      node_id: string;
      node_label: string;
      language: string;
      ok: boolean;
      exit_code: number;
      timed_out: boolean;
      cancelled: boolean;
      truncated: boolean;
      duration_ms: number;
      output_excerpt: string;
      error?: string;
      timestamp_ms: number;
    };

export type BrowserBackendKind = "auto" | "browseros_neo" | "cua_driver" | "chromium_cdp";

export type BrowserHandoffStatus = "waiting_for_user" | "completed" | "closed";

export interface BrowserHandoffSessionDto {
  session_id: string;
  node_id: string;
  node_label: string;
  backend: BrowserBackendKind;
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
  status: BrowserHandoffStatus;
  completion_note?: string | null;
  created_at: string;
  updated_at: string;
}

export interface BrowserHandoffFrameDto {
  session_id: string;
  node_id: string;
  node_label: string;
  mime_type: string;
  image_base64: string;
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

export type ProfileSeedMode =
  | "blank"
  | "seeded_fixtures"
  | "clone_current"
  | "clone_profile"
  | "from_snapshot";

export interface ProfileStateSummary {
  project_count: number;
  work_item_count: number;
  open_work_item_count: number;
  message_count: number;
  chat_stack_count: number;
  kb_doc_count: number;
  context_count: number;
  agent_profile_count: number;
  schedule_count: number;
  event_count: number;
}

export interface RuntimeProfileDto {
  id: string;
  name: string;
  description: string;
  tags: string[];
  is_default: boolean;
  is_active: boolean;
  created_at: string;
  updated_at: string;
  last_activated_at?: string | null;
  origin_snapshot_id?: string | null;
  origin_profile_id?: string | null;
  summary: ProfileStateSummary;
}

export interface RuntimeSnapshotDto {
  id: string;
  name: string;
  description: string;
  tags: string[];
  source_profile_id: string;
  source_profile_name: string;
  captured_at: string;
  size_bytes: number;
  summary: ProfileStateSummary;
}

export interface ProfileCatalogDto {
  active_profile_id: string;
  active_profile_name: string;
  state_epoch: number;
  profiles: RuntimeProfileDto[];
  snapshots: RuntimeSnapshotDto[];
}

export type ScheduleKindSnapshot =
  | { kind: "one_shot"; run_at: string }
  | { kind: "interval"; interval_secs: number; next_run_at: string };

export type ScheduleTargetSnapshot =
  | { kind: "ping_project" }
  | { kind: "run_agent"; profile_id: string }
  | {
      kind: "run_human_trier";
      target_url?: string | null;
      launch_hint?: string | null;
      target_node?: string | null;
    }
  | {
      kind: "ask_project_question";
      question: string;
      context_summary?: string | null;
      choices?: string[];
    };

export interface ScheduledTaskSnapshot {
  id: string;
  project_id: string;
  excluded_projects?: string[];
  title: string;
  prompt: string;
  schedule: ScheduleKindSnapshot;
  target: ScheduleTargetSnapshot;
  required_harness?: string | null;
  required_model?: string | null;
  skills?: string[];
  access?: "read_only" | "read_write" | null;
  enabled: boolean;
  skip_if_unchanged: boolean;
  last_state_fingerprint?: string | null;
  project_state_fingerprints?: Record<string, string>;
  consecutive_noops?: number;
  last_tuned_reason?: string | null;
  last_fired_at?: string | null;
  fire_count: number;
  created_at?: string;
  updated_at?: string;
}

export type ServerWireMsg =
  | {
      kind: "snapshot";
      events: VizEvent[];
      burst_config: BurstConfigDto;
      global_context_prompt: string;
      global_context: GlobalProjectContextSnapshot;
      llm_status: LlmProviderStatus;
      runtime_mode?: StudioRuntimeModeDto;
      ops_runs?: OpsCodeRunDto[];
      browser_handoffs?: BrowserHandoffSessionDto[];
      composable_contexts?: ComposableContext[];
      scheduled_tasks?: ScheduledTaskSnapshot[];
      building_models?: Record<string, string>;
      profiles_catalog?: ProfileCatalogDto | null;
      workspace_sync_conflicts?: WorkspaceSyncConflictDto[];
      chat_processing_failures?: ChatProcessingFailureDto[];
    }
  | {
      kind: "event";
      event: VizEvent;
      global_context_prompt: string;
      global_context: GlobalProjectContextSnapshot;
    }
  | {
      kind: "ops_code_event";
      event: OpsCodeStreamEventDto;
    }
  | {
      kind: "browser_handoff_updated";
      session: BrowserHandoffSessionDto;
    }
  | {
      kind: "browser_handoffs_synced";
      sessions: BrowserHandoffSessionDto[];
    }
  | {
      kind: "config_updated";
      burst_config: BurstConfigDto;
    }
  | {
      kind: "runtime_mode_updated";
      runtime_mode: StudioRuntimeModeDto;
    }
  | {
      kind: "workspace_sync_conflicts_updated";
      conflicts: WorkspaceSyncConflictDto[];
    }
  | {
      kind: "chat_processing_updated";
      failures: ChatProcessingFailureDto[];
    }
  | {
      kind: "cluster_updated";
      cluster?: DaemonClusterSnapshot | null;
    }
  | {
      kind: "contexts_updated";
    }
  | {
      kind: "goals_updated";
    }
  | {
      kind: "profiles_updated";
      catalog: ProfileCatalogDto;
    }
  | {
      kind: "building_models_updated";
      models: Record<string, string>;
      default_model: string;
    }
  | {
      kind: "reset";
      burst_config: BurstConfigDto;
      llm_status: LlmProviderStatus;
    };

export interface DaemonPeerViz {
  node_id: string;
  label: string;
  role: string;
  mesh_provider: string;
  online: boolean;
  os?: string;
  environment?: string;
  capabilities?: string[];
  harnesses?: string[];
}

export interface DaemonTopologyViz {
  attached: boolean;
  role: string;
  term: number;
  node_id: string;
  node_label: string;
  mesh_provider: string;
  self_os?: string;
  self_environment?: string;
  self_capabilities?: string[];
  self_harnesses?: string[];
  peers: DaemonPeerViz[];
}

export interface RecordedSimulation {
  id: string;
  name: string;
  description: string;
  source?: string;
  tags?: string[];
  recorded_at_unix_ms: number;
  duration_ms: number;
  event_count: number;
  llm_status: LlmProviderStatus;
  burst_config: BurstConfigDto;
  global_context_prompt: string;
  global_context: GlobalProjectContextSnapshot;
  daemon_topology?: DaemonTopologyViz | null;
  events: VizEvent[];
  event_offsets_ms?: number[];
}

export interface SavedRecordingMeta {
  id: string;
  name: string;
  description: string;
  source: string;
  tags: string[];
  recorded_at_unix_ms: number;
  duration_ms: number;
  event_count: number;
  size_bytes: number;
  model: string;
  has_remote_worker: boolean;
  total_input_tokens?: number;
  total_output_tokens?: number;
  total_cached_input_tokens?: number;
  total_tokens?: number;
}

export interface SimulationExpectationDto {
  id: string;
  label: string;
  passed: boolean;
  detail: string;
}

export interface SimulationStatus {
  running: boolean;
  state: "idle" | "running" | "completed" | "partial" | "failed" | "timed_out" | "stopped" | string;
  act: number;
  total_acts: number;
  phase: string;
  started_at_unix_ms?: number | null;
  finished_at_unix_ms?: number | null;
  event_count: number;
  error?: string | null;
  expectations?: SimulationExpectationDto[];
  failed_expectations?: string[];
  recording_id?: string | null;
}

export interface QuotaWindowDto {
  id: string;
  label: string;
  window: string;
  remaining_percent: number;
  used_percent: number;
  resets_at?: string | null;
  reset_after_secs?: number | null;
  limit_dollars?: number | null;
  used_dollars?: number | null;
  remaining_dollars?: number | null;
  note?: string | null;
}

export interface SubscriptionQuotaDto {
  provider: string;
  display_name: string;
  harnesses: string[];
  plan?: string | null;
  account?: string | null;
  source_node: string;
  status: "ok" | "unconfigured" | "error" | string;
  windows: QuotaWindowDto[];
  credits_balance?: number | null;
  model_availability?: Record<string, boolean>;
  error?: string | null;
  fetched_at: string;
}

export interface SubscriptionQuotasSnapshot {
  fetched_at: string;
  cached: boolean;
  subscriptions: SubscriptionQuotaDto[];
}

export interface NodeResourceSnapshot {
  node_id: string;
  node_label: string;
  role: string;
  online: boolean;
  logical_cpus: number;
  cpu_usage_percent?: number | null;
  load_avg_1m?: number | null;
  load_avg_5m?: number | null;
  load_avg_15m?: number | null;
  mem_total_mib: number;
  mem_used_mib: number;
  mem_available_mib: number;
  mem_used_percent: number;
  swap_total_mib: number;
  swap_used_mib: number;
  disk_path: string;
  disk_total_gib: number;
  disk_used_gib: number;
  disk_available_gib: number;
  disk_used_percent: number;
  active_builders: number;
  active_harnesses: string[];
  sampled_at: string;
  error?: string | null;
}

export interface ClusterResourcesSnapshot {
  sampled_at: string;
  nodes: NodeResourceSnapshot[];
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
  target_projects: string[];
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
  resets_at?: string | null;
  reset_after_secs?: number | null;
  today_burn_percent: number;
  avg_daily_burn_percent_7d: number;
  projected_unspent_at_reset_percent?: number | null;
  above_reserve_floor: boolean;
}

export interface DailyUsageAnalyticsDto {
  generated_at: string;
  days: number;
  pace_insights: ProviderPaceInsightDto[];
  provider_daily: DailyProviderUsageDto[];
  model_daily: DailyModelUsageDto[];
}

export interface GoalDirectorOverviewDto {
  config: GoalDirectorConfigDto;
  goals: GlobalGoalDto[];
  dispatches: GoalDispatchDto[];
  analytics: DailyUsageAnalyticsDto;
  cluster_idle: boolean;
  idle_secs: number;
  active_builders_count: number;
}

export type DoctorSeverity = "pass" | "warn" | "fail";

export type DoctorOverallStatus = "healthy" | "degraded" | "unhealthy" | "critical";

export interface DoctorCheckDto {
  id: string;
  title?: string;
  name?: string;
  category?: string;
  severity: DoctorSeverity;
  summary: string;
  node?: string | null;
  node_id?: string | null;
  node_label?: string | null;
  remediation?: string | null;
  detail?: string | null;
  details?: Record<string, unknown> | string | null;
}

export interface ClusterDoctorReport {
  overall_status?: DoctorOverallStatus;
  status?: DoctorOverallStatus;
  generated_at?: string;
  checked_at?: string;
  summary?: string;
  active_profile_id?: string;
  state_epoch?: number;
  node_id?: string | null;
  node_label?: string | null;
  passed?: number;
  warnings?: number;
  failures?: number;
  pass_count?: number;
  warn_count?: number;
  fail_count?: number;
  checks: DoctorCheckDto[];
}
