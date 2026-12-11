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
  peers: PeerInfo[];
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

export type ChatWidgetDto = {
  widget: "queue_receipt";
} & ChatReceiptDto;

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
  delivery_state: "sending" | "sent" | "failed";
  idempotency_key?: string | null;
  created_at_ms: number;
}

export type ChatActivityState =
  | { state: "idle" }
  | { state: "buffering"; count: number }
  | { state: "thinking"; summary: string }
  | { state: "composing" };

export interface PendingReplyItem {
  seq: number;
  message_id: string;
  destination: string;
  project_id?: string | null;
  kind: string;
  title?: string | null;
  content: string;
  question?: string | null;
  choices: string[];
  created_at: string;
  resolved: boolean;
}

export type BrowserHandoffStatus = "waiting_for_user" | "completed" | "closed";

export interface BrowserHandoffSessionDto {
  session_id: string;
  node_id: string;
  node_label: string;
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
  created_at: string;
  updated_at: string;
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
  aliases: string[];
  workspace_host?: string | null;
  workspace_path?: string | null;
  host_status: WorkspaceHostStatus;
  preferred_harness: string;
  preferred_model: string;
  builder_paused: boolean;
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
  profile_id: string;
  name: string;
  description: string;
  tags: string[];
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
  reset_after_secs?: number | null;
  resets_at?: string | null;
  note?: string | null;
}

export interface SubscriptionQuotaDto {
  provider: string;
  display_name: string;
  harnesses: string[];
  status: string;
  account?: string | null;
  plan?: string | null;
  source_node: string;
  error?: string | null;
  windows: QuotaWindowDto[];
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
  mem_total_mib: number;
  mem_used_mib: number;
  mem_used_percent: number;
  disk_path: string;
  disk_total_gib: number;
  disk_used_gib: number;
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

export interface AttentionSummary {
  pending_reply_count: number;
  waiting_handoff_count: number;
  active_run_count: number;
  unread_chat_count: number;
  total_attention_count: number;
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
