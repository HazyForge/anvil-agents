import type { ProductSpecChangeCardDto } from "@anvil/ui";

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
      from_node_id?: string;
      to_node_id?: string;
      focus_id?: string;
      visibility?: "always" | "active_or_hover" | "hover" | string;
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

export interface ProjectVisibilitySummary {
  id: string;
  name: string;
  node_id: string;
  accent: string;
  active: boolean;
  queued_count: number;
  hidden: boolean;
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
  hidden_projects?: string[];
  all_projects?: ProjectVisibilitySummary[];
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
  active_items?: WorkItemSnapshot[];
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
  | "ops_and_cluster"
  | "harness_driving"
  | "inbox_triage"
  | "artifact_production";

export type ContextScope = "global" | "projects" | "attached_only";

export type ContextTarget =
  | "auto"
  | "project_manager"
  | "builders"
  | "codex"
  | "claude"
  | "pi"
  | "agy"
  | "master_driver"
  | "specialists"
  | "human_trier"
  | "artifact_producer"
  | "system_ops"
  | "inbox_steward";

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
  target_models?: string[];
  target_profiles?: string[];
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
  target_models?: string[];
  target_profiles?: string[];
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
  target_model?: string | null;
  target_profile?: string | null;
  project_id?: string | null;
  active: ResolvedComposedContext[];
  skipped: SkippedComposedContext[];
  composed_skills: ComposedSkillRef[];
  has_guardrails: boolean;
  has_laws: boolean;
  prompt_markdown: string;
}

export interface ProjectAgentTuning {
  instructions?: string | null;
  target_url?: string | null;
  launch_hint?: string | null;
  target_node?: string | null;
  harness_override?: string | null;
  model_override?: string | null;
  attached_contexts?: string[];
  disabled?: boolean;
}

export interface ComposedContextsPreviewResponse {
  ok?: boolean;
  bundle: ComposedContextBundle;
  context_policy: ContextPolicy | string;
  isolation_summary?: string | null;
  repo_root_instructions_present?: boolean;
  repo_root_instructions_preview?: string | null;
  project_preview_url?: string | null;
  project_launch_hint?: string | null;
  agent_tuning?: ProjectAgentTuning | null;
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
  machine_locked?: boolean;
  focus_rank?: number | null;
  desired_worktree_limit?: number;
  consecutive_worktree_overrides?: number;
  last_worktree_override_reason?: string | null;
  workspace_replicas?: WorkspaceReplicaSnapshot[];
  default_context_policy?: ContextPolicy | string;
  attached_contexts?: string[];
  disabled_contexts?: string[];
  default_skills?: string[];
  preview_url?: string | null;
  launch_hint?: string | null;
  agent_tunings?: Record<string, ProjectAgentTuning>;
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

export interface PairedHarnessStateSnapshot {
  master_harness: string;
  master_model: string;
  master_status: string;
  master_active_tool?: string | null;
  master_thread_id?: string | null;
  master_access: "hands_off_supervisor" | "turn_locked_rw" | "read_only" | string;
  subordinate_harness: string;
  subordinate_model: string;
  subordinate_status: string;
  subordinate_active_tool?: string | null;
  subordinate_thread_id?: string | null;
  subordinate_last_summary?: string;
  subordinate_pending_question?: string | null;
  subordinate_backoff_secs?: number | null;
  drive_turns: number;
  active_playbooks?: string[];
  last_driver_action?: string | null;
}

export interface MasterPairPreset {
  id: string;
  label: string;
  spec: string;
  description: string;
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
  paired_state?: PairedHarnessStateSnapshot | null;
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

export type AgentOriginSnapshot = "operator" | "project_manager" | "builtin" | string;
export type AgentKindSnapshot = "specialist" | "human_trier" | "artifact_producer" | string;

export interface AgentProfileSnapshot {
  id: string;
  project_id: string;
  bound_projects?: string[];
  origin?: AgentOriginSnapshot;
  created_by_project?: string | null;
  agent_kind?: AgentKindSnapshot;
  name: string;
  description: string;
  pm_context?: string | null;
  job_instructions: string;
  target_url?: string | null;
  launch_hint?: string | null;
  backing_project_id?: string | null;
  auto_debrief_backing_project?: boolean;
  access: "read_write" | "read_only" | string;
  context_policy: "project_only" | "strict" | "host_default" | string;
  skills?: string[];
  process_contexts?: string[];
  allowed_tools?: string[];
  allowed_commands?: string[];
  triggers?: Array<
    | { kind: "manual" }
    | { kind: "on_agent_settled"; harnesses?: string[]; path_globs?: string[] }
    | { kind: "on_stack_drained"; ignore_internal_work?: boolean }
    | { kind: "timer"; interval_secs: number; prompt?: string | null }
  >;
  harness?: string | null;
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
  harness_kind: "pi" | "codex" | "claude" | "agy" | "master" | "opencode" | string;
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
  work_item_ids?: string[];
  active_work_item_id?: string | null;
  executing_node?: string | null;
  project_remaining_active?: number;
  project_remaining_queued?: number;
  cluster_remaining_active?: number;
  cluster_remaining_queued?: number;
  cluster_active_projects?: string[];
  warnings?: string[];
  dependency_issues?: string[];
  technical_caveats?: string[];
  files_modified?: string[];
  verification_evidence?: string[];
  artifact_paths?: string[];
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
  | "expired"
  | "superseded";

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
  /** Per-change / per-conflict `docs/PRODUCT_SPEC.md` proposal carried by this card. */
  product_spec_change?: ProductSpecChangeCardDto | null;
}

export type ArtifactMediaKind = "image" | "video" | "audio" | "document" | "other";
export type ArtifactRetentionName = "ephemeral" | "retained" | "pinned";

export interface ArtifactGalleryItemWidget {
  artifact_id: string;
  project_id: string;
  title: string;
  caption?: string | null;
  artifact_kind: ArtifactMediaKind;
  mime_type: string;
  url: string;
  size_bytes: number;
  source_kind: string;
  retention: ArtifactRetentionName;
  expires_at?: string | null;
  duration_ms?: number | null;
}

export interface ArtifactGalleryWidget {
  kind: "artifact_gallery";
  project_id: string;
  title: string;
  summary?: string | null;
  artifacts: ArtifactGalleryItemWidget[];
}

export interface ProjectArtifactRecord {
  id: string;
  project_id: string;
  title: string;
  caption?: string | null;
  kind: ArtifactMediaKind;
  mime_type: string;
  storage_rel_path: string;
  size_bytes: number;
  sha256: string;
  duration_ms?: number | null;
  source_kind: string;
  source_id?: string | null;
  work_item_id?: string | null;
  requested_by_user: boolean;
  retention:
    | { policy: "ephemeral"; ttl_secs: number }
    | { policy: "retained"; ttl_secs: number }
    | { policy: "pinned" };
  expires_at?: string | null;
  purged_at?: string | null;
  created_at: string;
  updated_at: string;
}

export interface ArtifactPurgeSummary {
  purged_expired: number;
  purged_over_quota: number;
  bytes_reclaimed: number;
  pinned_preserved: number;
}

export type ChatWidget =
  | ProjectQueueReceiptWidget
  | GoalDispatchNoticeWidget
  | QuestionPromptWidget
  | ArtifactGalleryWidget;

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

export interface ReplyContextDto {
  reply_to_message_id?: string | null;
  prompt_id?: string | null;
  project_id?: string | null;
  question_title?: string | null;
  question_preview?: string | null;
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
  reply_context?: ReplyContextDto | null;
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
  sandbox?: boolean;
  sandbox_root?: string | null;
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
  | "acknowledge";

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
  /** Canonical Rust `conflict_kind`: destination_modified, destination_untracked, destination_deleted,
   * destination_staged, destination_unmerged, both_modified, commit_diverged, branch_diverged, tag_diverged. */
  conflict_kind: string;
  source_status?: string | null;
  target_status?: string | null;
}

export interface WorkspaceSyncConflictDto {
  conflict_id: string;
  project_id: string;
  source_worker: string;
  source_label: string;
  source_path: string;
  target_worker: string;
  target_label: string;
  target_path: string;
  source_branch?: string | null;
  target_branch?: string | null;
  source_head?: string | null;
  target_head?: string | null;
  baseline_head?: string | null;
  baseline_tree_oid?: string | null;
  source_tree_oid?: string | null;
  target_tree_oid?: string | null;
  reason: string;
  destination_commits_ahead: number;
  files: WorkspaceSyncConflictFileDto[];
  detected_at: string;
}

export type WorkspaceSyncResolution =
  | "keep_destination"
  | "backup_target_and_apply_source"
  | "overwrite_target_with_source"
  | "sync_destination_to_source";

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
  code?: string;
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
      code?: string;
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
  project_id?: string | null;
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
  | {
      kind: "run_agent";
      profile_id: string;
      target_url?: string | null;
      launch_hint?: string | null;
      target_node?: string | null;
    }
  | {
      kind: "ask_project_question";
      question: string;
      context_summary?: string | null;
      choices?: string[];
    }
  | {
      kind: "run_system_ops";
      target_node?: string | null;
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
  projects_affected: number;
  active_builders_aborted: number;
  agent_hall_tasks_aborted: number;
  leases_released: number;
  work_items_requeued: number;
  projects_resumed: number;
  projects_kept_paused: number;
  projects_woken: number;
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
      agent_profiles?: AgentProfileSnapshot[];
      building_models?: Record<string, string>;
      profiles_catalog?: ProfileCatalogDto | null;
      workspace_sync_conflicts?: WorkspaceSyncConflictDto[];
      chat_processing_failures?: ChatProcessingFailureDto[];
      baseline_event_count?: number;
      archive_state?: ProfileArchiveStateDto | null;
      global_pause?: GlobalPauseStateDto | null;
    }
  | {
      kind: "global_pause_updated";
      state: GlobalPauseStateDto;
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
      kind: "workbench_updated";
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
  cpu_pct?: number | null;
  mem_pct?: number | null;
  disk_pct?: number | null;
  active_builders?: number;
  active_builders_known?: boolean | null;
  waiting_agents?: number;
  pressure_level?: string | null;
  availability_label?: string | null;
  quota_summary?: string | null;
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
  self_cpu_pct?: number | null;
  self_mem_pct?: number | null;
  self_disk_pct?: number | null;
  self_active_builders?: number;
  self_active_builders_known?: boolean | null;
  self_waiting_agents?: number;
  self_pressure_level?: string | null;
  self_availability_label?: string | null;
  self_quota_summary?: string | null;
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

export interface EventArchiveMetaDto {
  id: string;
  name: string;
  note: string;
  profile_id: string;
  profile_name: string;
  state_epoch: number;
  from_seq: number;
  to_seq: number;
  archived_at_unix_ms: number;
  duration_ms: number;
  event_count: number;
  archived_event_count: number;
  baseline_event_count: number;
  size_bytes: number;
  uncompressed_bytes: number;
  model: string;
  has_remote_worker: boolean;
  project_ids: string[];
  total_input_tokens?: number;
  total_output_tokens?: number;
  total_cached_input_tokens?: number;
  total_tokens?: number;
}

export interface ProfileArchiveStateDto {
  profile_id: string;
  state_epoch: number;
  cutoff_seq: number;
  total_archived_events: number;
  archive_count: number;
  baseline_event_count: number;
  last_archived_at_unix_ms: number;
  last_archive_id?: string | null;
}

export interface EventArchiveOverviewDto {
  active_event_count: number;
  baseline_event_count: number;
  active_new_event_count: number;
  active_approx_bytes: number;
  daemon_attached: boolean;
  profile_id: string;
  profile_name: string;
  state_epoch: number;
  head_seq: number;
  archive_state?: ProfileArchiveStateDto | null;
  archives: EventArchiveMetaDto[];
}

export interface ArchiveEventsResultDto {
  archive: EventArchiveMetaDto;
  archive_state: ProfileArchiveStateDto;
  active_event_count: number;
  baseline_event_count: number;
  kept_recent_count: number;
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
  metered?: boolean;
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
  pool_note?: string | null;
  error?: string | null;
  fetched_at: string;
}

export interface SubscriptionQuotasSnapshot {
  fetched_at: string;
  cached: boolean;
  subscriptions: SubscriptionQuotaDto[];
}

export interface ToolchainInfo {
  name: string;
  version?: string | null;
  path?: string | null;
}

export interface SharedHostPoolDto {
  physical_host_id: string;
  physical_host_label: string;
  member_node_ids: string[];
  member_node_labels: string[];
  logical_cpus: number;
  cpu_usage_percent?: number | null;
  mem_total_mib: number;
  mem_used_mib: number;
  mem_used_percent?: number | null;
  combined_active_builders: number;
  independent_disks_count: number;
}

export interface ProviderBackoffDto {
  reason: string;
  attempt?: number | null;
  max_attempts?: number | null;
  retry_delay_ms?: number | null;
  next_retry_at?: string | null;
  updated_at: string;
}

export interface NodeActiveBuilderDto {
  project_id: string;
  harness: string;
  thread_id: string;
  turn_id?: string | null;
  model: string;
  status: string;
  work_item_id?: string | null;
  provider_backoff?: ProviderBackoffDto | null;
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
  disk_available_percent?: number;
  disk_actual_used_percent?: number | null;
  disk_reserved_bytes?: number;
  active_builders: number;
  active_builders_known?: boolean;
  active_harnesses: string[];
  active_builder_entries?: NodeActiveBuilderDto[];
  physical_host_id?: string | null;
  physical_host_label?: string | null;
  shared_hardware_peers?: string[];
  sampled_at: string;
  error?: string | null;
}

export interface ClusterResourcesSnapshot {
  sampled_at: string;
  nodes: NodeResourceSnapshot[];
  shared_host_pools?: SharedHostPoolDto[];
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

export type QuotaPacingMode = "reset_ratio_ramp" | "steady_daily";
export type QuotaEntropyPosture = "focused" | "balanced" | "liberal";
export type ProjectQuotaAbsorption = "standard" | "high" | "unlimited";
export type QuotaDispatchMode = "pm_review_brief" | "qa_pass" | "specialist_run";

export interface ProjectQuotaProfileDto {
  absorption: ProjectQuotaAbsorption;
  emphasis?: string;
  allow_specialist_when_queued?: boolean;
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
  focus_rank?: number | null;
  builder_paused?: boolean;
  absorption?: ProjectQuotaAbsorption;
  emphasis?: string;
  allow_specialist_when_queued?: boolean;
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

// ============================================================================
// ANV-14..ANV-24 Workbench Types
// ============================================================================

export interface ExecutionToolCallDto {
  tool_call_id: string;
  tool_name: string;
  input_summary: string;
  output_summary: string;
  is_error: boolean;
  duration_ms: number;
  started_at: string;
  finished_at?: string | null;
}

export interface DbChangeRecordDto {
  table: string;
  operation: string;
  entity_id: string;
  summary: string;
  timestamp: string;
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
  is_overridden?: boolean;
  override_version?: number;
  pinned_by_operator?: boolean;
  canonical_baseline?: string | null;
  override_rationale?: string | null;
  override_updated_by?: string | null;
  override_updated_at?: string | null;
}

export interface SystemPromptCatalogDto {
  entries: SystemPromptCatalogEntryDto[];
  total_prompts: number;
  total_chars: number;
  total_estimated_tokens: number;
  generated_at: string;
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

export interface WorkLatencyMetricsDto {
  queue_wait_ms: number;
  planning_ms: number;
  dispatch_ms: number;
  harness_startup_ms: number;
  settlement_ms: number;
  followup_dispatch_ms?: number | null;
  total_ms: number;
  deterministic_fast_path?: boolean;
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
  repeated_unchanged_blocks?: string[];
  repeated_unchanged_estimated_tokens?: number;
  stable_prefix_estimated_tokens?: number;
  tool_schema_estimated_tokens?: number;
  composed_prompt_preview: string;
  generated_at: string;
}

export interface ExecutionSpanDto {
  span_id: string;
  building_id: string;
  building_label: string;
  kind: string;
  project_id?: string | null;
  work_item_id?: string | null;
  burst_id?: string | null;
  source_message_ids: string[];
  status: string;
  input_text: string;
  output_text: string;
  actual_prompt: string;
  supplied_context: string;
  context_report?: ContextCompositionReportDto | null;
  model: string;
  requested_model?: string | null;
  harness?: string | null;
  input_tokens: number;
  output_tokens: number;
  cached_input_tokens: number;
  uncached_input_tokens?: number;
  latency?: WorkLatencyMetricsDto | null;
  reasoning_summary?: string | null;
  tool_calls: ExecutionToolCallDto[];
  started_at: string;
  finished_at?: string | null;
  duration_ms: number;
  failure_detail?: string | null;
  db_changes: DbChangeRecordDto[];
}

export interface BuildingDebugSnapshotDto {
  building_id: string;
  building_label: string;
  project_id?: string | null;
  harness?: string | null;
  current_model?: string | null;
  active_span?: ExecutionSpanDto | null;
  recent_spans: ExecutionSpanDto[];
  live_context?: ContextCompositionReportDto | null;
  recent_db_changes: DbChangeRecordDto[];
  total_input_tokens: number;
  total_output_tokens: number;
  total_cached_input_tokens: number;
  total_uncached_input_tokens?: number;
  generated_at: string;
}

export interface TraceMessageDto {
  message_id: string;
  history_seq: number;
  destination: string;
  sender: string;
  content: string;
  timestamp: string;
}

export interface TraceBurstDto {
  burst_id: string;
  message_ids: string[];
  flush_reason: string;
  timestamp: string;
}

export interface TraceClauseDto {
  clause_index: number;
  text: string;
  intent: string;
  subject: string;
  confidence: string;
  target_label?: string | null;
}

export interface TraceRouteDto {
  route_id: string;
  clause_index: number;
  lane: string;
  action: string;
  target_node_id: string;
  target_label: string;
  rationale: string;
}

export interface TraceProjectDto {
  project_id: string;
  project_name: string;
  iso_node_id: string;
}

export interface TraceWorkItemDto {
  project_id: string;
  work_item_id: string;
  title: string;
  status: string;
  priority: number;
  agent_name: string;
  assigned_machine?: string | null;
}

export interface TraceAgentDispatchDto {
  project_id: string;
  worker_id: string;
  harness: string;
  model: string;
  thread_id: string;
  iso_node_id: string;
  status: string;
  work_item_ids: string[];
}

export interface TraceFileChangeDto {
  project_id: string;
  worker_id: string;
  path: string;
  status: string;
  added_lines: number;
  removed_lines: number;
}

export interface TraceVerificationDto {
  kind: string;
  title: string;
  status: string;
  summary: string;
  work_item_id?: string | null;
}

export interface TraceResponseDto {
  message_id: string;
  text_preview: string;
  timestamp: string;
  widgets_count: number;
}

export interface MessageTraceDto {
  original_message: TraceMessageDto;
  burst?: TraceBurstDto | null;
  clauses: TraceClauseDto[];
  routing_decisions: TraceRouteDto[];
  projects_affected: TraceProjectDto[];
  work_items_created: TraceWorkItemDto[];
  agents_dispatched: TraceAgentDispatchDto[];
  files_changed: TraceFileChangeDto[];
  verification: TraceVerificationDto[];
  final_response?: TraceResponseDto | null;
  highlighted_node_ids: string[];
  highlighted_route_ids: string[];
  highlighted_belt_keys: string[];
  highlighted_project_ids: string[];
  highlighted_file_paths: string[];
  has_active_work: boolean;
}

export interface MessageTraceSummaryDto {
  message_id: string;
  history_seq: number;
  destination: string;
  content_preview: string;
  timestamp: string;
  projects_count: number;
  work_items_count: number;
  has_response: boolean;
  has_active_work: boolean;
}

export interface IsoTraceHighlight {
  messageId?: string;
  label?: string;
  nodeIds: string[];
  routeIds: string[];
  beltKeys: string[];
  projectIds: string[];
  filePaths: string[];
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
  style: "primary" | "danger" | "secondary" | string;
  payload: Record<string, unknown>;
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
  metadata: Record<string, unknown>;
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

export interface InboxStewardConfigDto {
  enabled: boolean;
  min_sweep_interval_secs: number;
  coalesce_window_ms: number;
  max_entries_per_pass: number;
  allow_auto_approve_reviews: boolean;
  topic_reask_cooldown_hours: number;
  pre_triage_model?: string | null;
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

export interface WorkVerificationEvidenceDto {
  id?: string;
  kind: string;
  title: string;
  summary: string;
  status: string;
  before_artifact?: string | null;
  after_artifact?: string | null;
  running_version?: string | null;
  observed_behavior?: string | null;
  command?: string | null;
  exit_code?: number | null;
  recorded_by?: string | null;
  recorded_at?: string;
}

export interface WorkLifecycleEntryDto {
  seq: number;
  timestamp: string;
  kind: string;
  actor: string;
  summary: string;
  detail?: string | null;
}

export interface WorkDependencyStatusDto {
  work_item_id: string;
  title: string;
  status: string;
  satisfied: boolean;
}

export interface WorkSteeringEntryDto {
  id: string;
  directive: string;
  source_message_ids: string[];
  created_at: string;
}

export interface WorkItemSummaryRow {
  project_id: string;
  project_name: string;
  work_item_id: string;
  permanent_uri: string;
  title: string;
  status: string;
  priority: number;
  agent_name: string;
  assigned_machine?: string | null;
  review_status: string;
  evidence_count: number;
  files_modified_count: number;
  dependencies_count: number;
  reopen_count: number;
  completion_summary?: string | null;
  progress_note?: string | null;
  created_at: string;
  updated_at: string;
}

export interface ExecutionCheckpointDto {
  checkpoint_id: string;
  project_id: string;
  work_item_ids: string[];
  worker_id: string;
  harness_kind: string;
  model: string;
  thread_id?: string | null;
  session_ref?: string | null;
  objective: string;
  progress_summary: string;
  completed_actions: string[];
  outstanding_actions: string[];
  workspace_path?: string | null;
  git_head?: string | null;
  git_checkpoint_ref?: string | null;
  dirty_files: string[];
  workspace_fingerprint: string;
  trigger_reason: string;
  status: string;
  resumed_by_harness?: string | null;
  resumed_by_worker_id?: string | null;
  created_at: string;
}

export interface CheckpointRecoveryAssessmentDto {
  checkpoint_id: string;
  workspace_available?: boolean;
  workspace_unavailable_reason?: string | null;
  workspace_drifted: boolean;
  current_git_head?: string | null;
  current_dirty_files: string[];
  already_succeeded_actions: string[];
  still_outstanding_actions: string[];
  recommended_resume_prompt: string;
  assessed_at: string;
}

export interface CheckpointResumeResultDto {
  checkpoint: ExecutionCheckpointDto;
  assessment: CheckpointRecoveryAssessmentDto;
  dispatched_worker_id: string;
  dispatched_harness: string;
  dispatched_model: string;
  message: string;
}

export interface WorkItemDetailDto {
  project_id: string;
  project_name: string;
  work_item_id: string;
  permanent_uri: string;
  title: string;
  prompt: string;
  status: string;
  priority: number;
  origin: string;
  original_request?: string | null;
  creation_reason?: string | null;
  source_messages: TraceMessageDto[];
  dependencies: WorkDependencyStatusDto[];
  assigned_agent: string;
  required_harness?: string | null;
  required_model?: string | null;
  assigned_machine?: string | null;
  assigned_thread_id?: string | null;
  progress_note?: string | null;
  completion_summary?: string | null;
  files_modified: string[];
  steering_history: WorkSteeringEntryDto[];
  lifecycle_history: WorkLifecycleEntryDto[];
  execution_spans: ExecutionSpanDto[];
  verification_evidence: WorkVerificationEvidenceDto[];
  checkpoints: ExecutionCheckpointDto[];
  placement_decision?: PlacementDecisionRecordDto | null;
  review_status: string;
  delivery_kind?: string;
  has_implementation_evidence?: boolean;
  reopen_count: number;
  last_reopen_reason?: string | null;
  created_at: string;
  updated_at: string;
}

export type InterventionActionDto =
  | { action: "pause_agent"; project_id: string; harness?: string | null; thread_id?: string | null }
  | { action: "resume_agent"; project_id: string; harness?: string | null; thread_id?: string | null }
  | {
      action: "update_instructions";
      project_id: string;
      work_item_id?: string | null;
      harness?: string | null;
      directive: string;
    }
  | {
      action: "modify_scope";
      project_id: string;
      work_item_id?: string | null;
      owned_paths?: string[] | null;
      access?: string | null;
      prompt_override?: string | null;
      priority?: number | null;
    }
  | {
      action: "reassign_machine";
      project_id: string;
      work_item_id?: string | null;
      target_worker_id: string;
      harness?: string | null;
    }
  | { action: "change_model"; project_id: string; harness?: string | null; new_model: string }
  | { action: "ask_understanding"; project_id: string; harness?: string | null; question?: string | null }
  | { action: "stop_message_work"; message_id: string; reason?: string | null };

export type InterventionAckStatus =
  | "pending"
  | "delivered"
  | "acknowledged"
  | "failed"
  | "unsupported";

export interface InterventionRecordDto {
  intervention_id: string;
  project_id?: string | null;
  target_harness?: string | null;
  target_worker_id?: string | null;
  action: InterventionActionDto;
  ack_status: InterventionAckStatus;
  ack_detail: string;
  response_text?: string | null;
  checkpoint_id?: string | null;
  created_at: string;
  acknowledged_at?: string | null;
}

export type MachinePressureLevel = "healthy" | "elevated" | "high" | "critical" | "offline";

export interface MachineActiveAgentDto {
  project_id: string;
  harness: string;
  model: string;
  status: string;
  thread_id?: string | null;
  turn_id?: string | null;
  work_item_id?: string | null;
  work_title?: string | null;
  provider_backoff?: ProviderBackoffDto | null;
}

export interface MachineCapacityDto {
  node_id: string;
  node_label: string;
  role: string;
  os: string;
  arch: string;
  environment: string;
  online: boolean;
  capabilities: string[];
  available_harnesses: string[];
  logical_cpus: number;
  cpu_usage_percent?: number | null;
  load_avg_1m?: number | null;
  mem_total_mib: number;
  mem_used_mib: number;
  mem_used_percent?: number | null;
  disk_total_gib: number;
  disk_used_gib: number;
  disk_available_gib: number;
  disk_used_percent?: number | null;
  disk_available_percent?: number | null;
  disk_actual_used_percent?: number | null;
  disk_reserved_gib?: number;
  physical_host_id?: string | null;
  physical_host_label?: string | null;
  shared_hardware_peers?: string[];
  active_builders?: number;
  active_builders_known?: boolean;
  combined_host_active_builders?: number;
  toolchains?: ToolchainInfo[];
  pressure_level: MachinePressureLevel;
  active_agents: MachineActiveAgentDto[];
  waiting_agents_count: number;
  provider_quotas: SubscriptionQuotaDto[];
  estimated_availability: string;
  availability_score: number;
  error?: string | null;
}

export interface PlacementCandidateScoreDto {
  node_id: string;
  node_label: string;
  online: boolean;
  eligible: boolean;
  score: number;
  cpu_usage_percent?: number | null;
  mem_used_percent?: number | null;
  disk_available_gib?: number | null;
  disk_available_percent?: number | null;
  active_builders: number;
  active_builders_known?: boolean;
  combined_host_active_builders?: number;
  has_existing_repo?: boolean;
  has_warm_build_cache?: boolean;
  rejection_reason?: string | null;
}

export interface PlacementDecisionRecordDto {
  decision_id: string;
  project_id?: string | null;
  work_item_id?: string | null;
  message_id?: string | null;
  task_summary: string;
  chosen_node_id?: string | null;
  chosen_node_label?: string | null;
  strategy: string;
  reasons: string[];
  candidates: PlacementCandidateScoreDto[];
  timestamp: string;
}

export interface ClusterCapacityReportDto {
  sampled_at: string;
  machines: MachineCapacityDto[];
  shared_host_pools?: SharedHostPoolDto[];
  provider_quotas: SubscriptionQuotaDto[];
  recent_placements: PlacementDecisionRecordDto[];
}

export interface HistoricalBranchResultDto {
  profile_id: string;
  profile_name: string;
  source_snapshot_id?: string | null;
  branched_at_seq?: number | null;
  switched: boolean;
  summary: string;
}

export interface TimeTravelStateSnapshot {
  cursor: number;
  total_events: number;
  projects: Array<{
    project_id: string;
    name: string;
    summary: string;
    workspace_path?: string | null;
    worker_id: string;
    stack_revision: number;
    builder_paused: boolean;
    active_count: number;
    queued_count: number;
    completed_count: number;
    worktrees_count: number;
  }>;
  agents: Array<{
    project_id: string;
    harness: string;
    model: string;
    worker_id: string;
    status: string;
    active_tool?: string | null;
    reasoning_summary?: string | null;
    rolling_summary: string;
    lease_state?: string | null;
    claimed_work_ids: string[];
    input_tokens: number;
    output_tokens: number;
  }>;
  kb_documents: Array<{
    project_id: string;
    slug: string;
    title: string;
    content: string;
  }>;
  workspace_changes: Array<{
    project_id: string;
    worker_id: string;
    path: string;
    status: string;
    added_lines: number;
    removed_lines: number;
    unified_diff: string;
  }>;
  outstanding_tasks: Array<{
    project_id: string;
    work_id: string;
    title: string;
    status: string;
    priority: number;
    agent_name: string;
    summary?: string | null;
  }>;
  active_instructions: Array<{
    id: string;
    name: string;
    kind: string;
    scope: string;
    enabled: boolean;
    directive_preview: string;
  }>;
  model_responses: Array<{
    tick: number;
    lane: string;
    project_id?: string | null;
    model: string;
    preview: string;
    input_tokens: number;
    output_tokens: number;
  }>;
  placement_decisions: Array<{
    project_id?: string | null;
    chosen_node_id?: string | null;
    chosen_node_label?: string | null;
    strategy: string;
    reasons: string[];
    tick: number;
  }>;
  building_models: Record<string, string>;
}

export interface NodeBuildInfoDto {
  version: string;
  git_sha: string;
  git_dirty: boolean;
  built_at_epoch_secs: number;
  target_triple: string;
  binary_sha256: string;
}

export interface StagedReleaseDescriptorDto {
  target_triple: string;
  version: string;
  git_sha: string;
  git_dirty: boolean;
  built_at_epoch_secs: number;
  binary_sha256: string;
  size_bytes: number;
  source: string;
}

export type PeerUpdateStateKindDto =
  | "idle"
  | "downloading"
  | "verifying"
  | "draining"
  | "swapping"
  | "restarting"
  | "succeeded"
  | "rolled_back"
  | "failed";

export interface PeerUpdateNodeStatusDto {
  state: PeerUpdateStateKindDto;
  target_sha256?: string | null;
  target_git_sha?: string | null;
  active_builders: number;
  draining_for_update: boolean;
  can_rollback: boolean;
  rollback_sha256?: string | null;
  self_update_enabled: boolean;
  install_mode: string;
  detail?: string | null;
  last_error?: string | null;
  updated_at: string;
}

export interface ClusterUpdatePolicyDto {
  auto_update_enabled: boolean;
  drain_timeout_secs: number;
  health_verify_timeout_secs: number;
  max_concurrent_peers: number;
  cooldown_after_failure_secs: number;
  allow_downgrade: boolean;
}

export interface PeerUpdateSummaryDto {
  node_id: string;
  label: string;
  advertise_addr: string;
  online: boolean;
  role: string;
  target_triple?: string | null;
  current_build?: NodeBuildInfoDto | null;
  staged_release?: StagedReleaseDescriptorDto | null;
  up_to_date: boolean;
  update_available: boolean;
  update_status?: PeerUpdateNodeStatusDto | null;
  last_attempt_at?: string | null;
  last_result?: string | null;
}

export interface ClusterUpdateStatusDto {
  leader_id: string;
  leader_label: string;
  leader_build: NodeBuildInfoDto;
  policy: ClusterUpdatePolicyDto;
  staged_releases: StagedReleaseDescriptorDto[];
  active_rollout_peer_id?: string | null;
  peers: PeerUpdateSummaryDto[];
  outdated_peer_count: number;
  generated_at: string;
}

export interface ClusterUpdateRolloutResponseDto {
  ok: boolean;
  triggered_peers: string[];
  skipped: string[];
  message: string;
}

export interface ClusterUpdateRollbackResponseDto {
  ok: boolean;
  node_id: string;
  status: string;
  detail: string;
}

// --- Agent Game-Menu Cockpit, Live Prompt Overrides, Inter-Agent Router & Entity Forge ---

export type AgentPrivilege =
  | "mutate_agent_prompts"
  | "dispatch_self_improvement"
  | "route_inter_agent_comms"
  | "forge_custom_entities";

export type SettingActorDto =
  | { kind: "operator"; principal: string; surface: string }
  | { kind: "agent"; factory_id: string; agent_role: string; run_id?: string | null }
  | { kind: "automated_watcher"; watcher_id: string }
  | { kind: "system_migration" };

export interface PromptOverrideDto {
  prompt_id: string;
  override_text: string;
  baseline_hash: string;
  version: number;
  pinned_by_operator: boolean;
  updated_by: SettingActorDto;
  rationale: string;
  evidence?: string | null;
  updated_at: string;
}

export interface PromptOverrideRevisionDto {
  revision_id: string;
  prompt_id: string;
  version: number;
  prompt_text?: string | null;
  pinned_by_operator: boolean;
  actor: SettingActorDto;
  rationale: string;
  evidence?: string | null;
  created_at: string;
}

export interface PromptMutationOutcomeDto {
  status: "applied" | "reverted" | "approval_required" | "rejected" | string;
  prompt_id: string;
  message: string;
  active_override?: PromptOverrideDto | null;
  question_prompt_id?: string | null;
  change_id?: string | null;
}

export interface AgentEntityDescriptorDto {
  entity_id: string;
  display_name: string;
  category:
    | "efficiency_architect"
    | "control_plane"
    | "project_manager"
    | "builder"
    | "agent_hall"
    | "custom"
    | string;
  role_id: string;
  building_id: string;
  project_id?: string | null;
  backing_project_id?: string | null;
  custom_profile_id?: string | null;
  icon_glyph: string;
  accent_color: string;
  description: string;
  model_slot?: string | null;
  effective_model?: string | null;
  harness?: string | null;
  privileges: AgentPrivilege[];
  capabilities: string[];
  tools: string[];
  attached_tools?: EntityAttachedToolDto[];
  skills: string[];
  process_contexts: string[];
  prompt_ids: string[];
  has_prompt_override: boolean;
  prompt_pinned_by_operator: boolean;
  live_status: "idle" | "running" | "error" | "disabled" | string;
  recent_runs: number;
  recent_errors: number;
  avg_cache_hit_pct: number;
  total_recent_tokens: number;
  last_active_at?: string | null;
  removable: boolean;
}

export type EntityAttachedToolKind =
  | {
      kind: "builtin";
      handler_id: string;
      config?: Record<string, unknown>;
    }
  | {
      kind: "command";
      command: string;
      args?: string[];
      cwd?: string | null;
      timeout_secs?: number;
      detached?: boolean;
      parameters_schema?: Record<string, unknown> | null;
    };

export interface EntityAttachedToolDto {
  tool_name: string;
  entity_id: string;
  display_name: string;
  description: string;
  usage_context: string;
  backend: EntityAttachedToolKind;
  scopes?: string[];
  enabled: boolean;
  builtin_default?: boolean;
  updated_by: SettingActorDto;
  updated_at: string;
}

export interface UpsertEntityAttachedToolRequestDto {
  entity_id: string;
  tool_name: string;
  display_name?: string | null;
  description?: string | null;
  usage_context: string;
  backend: EntityAttachedToolKind;
  scopes?: string[];
  enabled: boolean;
}

export interface BuiltinAttachedToolCatalogEntryDto {
  handler_id: string;
  default_tool_name: string;
  display_name: string;
  description: string;
  default_usage_context: string;
  parameters_schema: Record<string, unknown>;
  default_scopes: string[];
}

export interface AgentDirectoryDto {
  entities: AgentEntityDescriptorDto[];
  builtin_attachable_tools?: BuiltinAttachedToolCatalogEntryDto[];
  generated_at: string;
}

export interface InterAgentRouteRequestDto {
  from_entity_id: string;
  target_entity_id?: string | null;
  capability_query?: string | null;
  subject: string;
  message: string;
  project_id?: string | null;
  hop_depth?: number;
  visited_chain?: string[];
  wait_for_reply?: boolean;
}

export interface InterAgentMessageDto {
  msg_id: string;
  from_entity_id: string;
  to_entity_id: string;
  routing_mode: "direct" | "decisions_api" | "heuristic_directory" | "blocked" | string;
  routing_reason: string;
  subject: string;
  payload: string;
  project_id?: string | null;
  response_summary?: string | null;
  hop_depth: number;
  status: "answered" | "delivered" | "failed" | "blocked_loop" | "blocked_privilege" | string;
  created_at: string;
  completed_at?: string | null;
}

export interface CreateCustomEntityRequestDto {
  id?: string | null;
  name: string;
  description: string;
  agent_kind?: "specialist" | "human_trier" | "artifact_producer" | string | null;
  job_instructions: string;
  icon_glyph?: string | null;
  backing_project_id?: string | null;
  bound_projects?: string[];
  harness?: string | null;
  model?: string | null;
  skills?: string[];
  process_contexts?: string[];
  allowed_tools?: string[];
  privileges?: AgentPrivilege[];
  target_url?: string | null;
  launch_hint?: string | null;
}

export interface EfficiencyArchitectResultDto {
  ok: boolean;
  summary: string;
  model: string;
  input_tokens: number;
  output_tokens: number;
  cached_input_tokens: number;
  tool_calls_executed: number;
}

export type VoiceProviderKind = "eleven_labs" | "openai_realtime" | "gemini_live";
export type VoiceCallChannel = "web" | "ios_voip" | "pstn";
export type VoiceCallStatus =
  | "pending"
  | "ringing"
  | "active"
  | "completed"
  | "failed"
  | "cancelled";

export interface VoiceAutoCallPolicyDto {
  enabled: boolean;
  call_on_blocked_work: boolean;
  call_on_decision_backlog: number;
  call_on_voice_clarification: boolean;
  suppress_routine_fyi: boolean;
  quiet_hours_start_utc?: number | null;
  quiet_hours_end_utc?: number | null;
  min_call_cooldown_mins: number;
  channel_preference: string;
}

export interface VoiceConfigDto {
  enabled: boolean;
  provider: VoiceProviderKind;
  elevenlabs_agent_id?: string | null;
  elevenlabs_voice_id?: string | null;
  elevenlabs_phone_number_id?: string | null;
  openai_realtime_model: string;
  openai_voice: string;
  gemini_live_model: string;
  gemini_voice: string;
  operator_phone_number?: string | null;
  webhook_public_base_url?: string | null;
  auto_call_policy: VoiceAutoCallPolicyDto;
  elevenlabs_api_key_configured: boolean;
  openai_api_key_configured: boolean;
  gemini_api_key_configured: boolean;
  twilio_configured: boolean;
  webhook_secret_configured: boolean;
}

export interface VoiceConfigUpdateDto {
  enabled?: boolean;
  provider?: VoiceProviderKind;
  elevenlabs_agent_id?: string;
  elevenlabs_voice_id?: string;
  elevenlabs_phone_number_id?: string;
  elevenlabs_api_key?: string;
  openai_realtime_model?: string;
  openai_voice?: string;
  openai_api_key?: string;
  gemini_live_model?: string;
  gemini_voice?: string;
  gemini_api_key?: string;
  operator_phone_number?: string;
  webhook_public_base_url?: string;
  webhook_secret?: string;
  auto_call_policy?: VoiceAutoCallPolicyDto;
}

export interface VoiceAgendaItemDto {
  agenda_num: number;
  entry_id: string;
  project_id?: string | null;
  work_item_id?: string | null;
  prompt_id?: string | null;
  category: InboxCategory;
  severity: string;
  attention_level: InboxAttentionLevel;
  is_voice_clarification: boolean;
  title: string;
  question_summary: string;
  options?: string[];
  origin_voice_excerpt?: string | null;
}

export interface VoiceSuppressedFyiGroupDto {
  project_id: string;
  count: number;
  entry_ids: string[];
  summary: string;
}

export interface VoiceBriefingAgendaDto {
  generated_at: string;
  spoken_items: VoiceAgendaItemDto[];
  suppressed_fyi_groups: VoiceSuppressedFyiGroupDto[];
  suppressed_fyi_total: number;
  should_auto_call: boolean;
  auto_call_reason?: string | null;
  system_instructions: string;
}

export interface VoiceTranscriptTurnDto {
  role: string;
  text: string;
  timestamp: string;
  routed_summary?: string | null;
}

export interface VoiceRoutedActionDto {
  kind: string;
  target: string;
  summary: string;
  timestamp: string;
}

export interface VoiceCallRecordDto {
  call_id: string;
  entity_id: string;
  provider: VoiceProviderKind;
  channel: VoiceCallChannel;
  status: VoiceCallStatus;
  trigger_reason: string;
  chat_destination: string;
  started_at: string;
  ended_at?: string | null;
  agenda_item_count: number;
  suppressed_fyi_count: number;
  transcript: VoiceTranscriptTurnDto[];
  actions: VoiceRoutedActionDto[];
  pending_clarifications: string[];
  summary?: string | null;
  error?: string | null;
}

export interface VoiceSessionBootstrapDto {
  call_id: string;
  provider: VoiceProviderKind;
  channel: VoiceCallChannel;
  transport: "webrtc" | "websocket" | "simulator" | string;
  session_url?: string | null;
  ephemeral_token?: string | null;
  model?: string | null;
  agent_id?: string | null;
  agenda: VoiceBriefingAgendaDto;
  tool_schemas: Array<Record<string, unknown>>;
  provider_warning?: string | null;
}

export interface VoiceToolExecResponseDto {
  ok: boolean;
  call_id: string;
  tool_name: string;
  result: unknown;
  spoken_hint?: string | null;
  actions_recorded: VoiceRoutedActionDto[];
  needs_clarification: Array<Record<string, unknown>>;
}
