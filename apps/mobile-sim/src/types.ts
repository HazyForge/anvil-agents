export type MobileConnectionPhase =
  | "disconnected"
  | "connecting"
  | "connected"
  | "reconnecting"
  | "auth_failed";

export type MobileChatActivity =
  | { kind: "idle" }
  | { kind: "buffering"; count: number }
  | { kind: "thinking"; summary: string }
  | { kind: "composing" }
  | { kind: "failed"; stage: string; summary: string };

export type MobileDeliveryState =
  | { kind: "sending" }
  | { kind: "sent" }
  | { kind: "failed"; reason: string };

export type MobileSenderKind = "user" | "assistant" | "system";

export interface MobileReceiptItem {
  title: string;
  status: string;
}

export interface MobileQueueReceipt {
  receipt_key: string;
  supersedes_key: string | null;
  project_id: string;
  project_name: string;
  goal: string;
  understood: string;
  status: string;
  next_step: string | null;
  stack_revision: number;
  items: MobileReceiptItem[];
}

export interface MobileChatMessage {
  id: string;
  seq: number;
  sender_kind: MobileSenderKind;
  sender_label: string;
  content: string;
  project_id: string | null;
  lane: string | null;
  receipts: MobileQueueReceipt[];
  requires_reply: boolean;
  delivery_state: MobileDeliveryState;
  idempotency_key: string | null;
  processing_error?: string | null;
  failed_stage?: string | null;
  actionable_hint?: string | null;
  retryable?: boolean;
  created_at_epoch_ms: number;
}

export interface MobilePendingReply {
  message_id: string;
  seq: number;
  project_id: string | null;
  kind: string;
  title: string | null;
  content: string;
  question: string | null;
  choices: string[];
  created_at_epoch_ms: number;
}

export interface MobileClusterSummary {
  target_url: string;
  node_id: string;
  node_label: string;
  role: string;
  term: number;
  leader_id: string | null;
  leader_label: string | null;
  leader_addr: string | null;
  head_seq: number;
  llm_provider: string;
  llm_model: string;
  llm_configured: boolean;
  mesh_provider: string;
  mesh_online: boolean;
  online_peer_count: number;
}

export interface MobileWorkerHost {
  node_id: string;
  label: string;
  role: string;
  online: boolean;
  is_self: boolean;
  os: string;
  environment: string;
  capabilities: string[];
  platform_badge: string;
  harnesses: string[];
}

export interface MobileSyncProgress {
  replayed_count: number;
  total_to_replay: number;
  last_replayed_seq: number;
  is_syncing: boolean;
}

export interface MobileChatSnapshot {
  connection_phase: MobileConnectionPhase;
  server_url: string;
  destination: string;
  device_label: string | null;
  active_profile_id: string;
  active_profile_name: string;
  state_epoch: number;
  draft_text: string;
  cluster: MobileClusterSummary | null;
  available_workers: MobileWorkerHost[];
  selected_worker: string | null;
  activity: MobileChatActivity;
  sync_progress?: MobileSyncProgress | null;
  messages: MobileChatMessage[];
  pending_replies: MobilePendingReply[];
  has_more_history: boolean;
  is_loading_history: boolean;
  last_error: string | null;
}

export type SimScenarioId =
  | "live"
  | "arch_follower_active"
  | "ubuntu_leader_multi_host"
  | "failed_send_retry"
  | "auth_revoked"
  | "pairing";
