use std::collections::VecDeque;

use anvil_projects::{EffectiveLaunchPermissions, HarnessKind, ProjectId, WorkerId};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::pi_sessions::truncate_line;
use crate::types::ThreadSnapshot;

const MAX_ROLLING_LINES: usize = 36;
const MAX_DELTA_LINES: usize = 48;

/// Declares how a specific coding harness implements each universal Anvil coordination seam.
///
/// Surfaces exact capability differences (`native` vs `adapter-emulated`) across `pi`, `codex`,
/// `claude`, and `opencode` so the runtime and Studio UI stay transparent about how each layer works.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessCapabilities {
    pub harness_kind: HarnessKind,
    /// Wire protocol spoken with the subprocess (e.g. `"pi-rpc-jsonl"`, `"codex-app-server-jsonrpc2"`).
    pub transport: String,
    /// How `stack-contract.md` is injected without adding tools (`"before_agent_start_section"`, `"developer_instructions_and_inject_items"`).
    pub contract_injection: String,
    /// True if the harness buffers follow-up turns natively; false if `anvil-workers` drains a local follow-up queue on `turn_completed`.
    pub native_follow_up_queue: bool,
    /// True if the harness supports mid-turn steering (`steer` / `turn/steer`).
    pub supports_mid_turn_steer: bool,
    /// True if the harness emits structured native plans (`turn/plan/updated`, `TodoWrite`).
    pub native_plan_stream: bool,
    /// How read-only side-thread consultation runs (`"pi --mode json --no-session --tools read,grep,find,ls"`, `"codex exec --json --ephemeral --sandbox read-only"`).
    pub side_thread_strategy: String,
    /// Default model identifier recommended for this harness.
    pub default_model: String,
    /// Whether this harness persists Anvil-managed threads into its external app/CLI session list
    /// (e.g., Codex `thread/start { ephemeral: false }` so projects appear in the Codex app).
    /// `None` for harnesses without an ephemeral visibility toggle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persist_external_sessions: Option<bool>,
}

/// Shared Layer 2 (Managed Thread Runtime State):
/// Identical per-project rolling summary, checkpoint delta buffer, active turn tracking,
/// and adapter-managed follow-up queue shared across `Pi`, `Codex`, `Claude`, and `OpenCode`.
#[derive(Debug)]
pub struct ManagedRuntimeState {
    pub harness_kind: HarnessKind,
    pub thread_id: String,
    pub session_ref: String,
    pub model: String,
    pub requested_model: Option<String>,
    pub effective_permissions: Option<EffectiveLaunchPermissions>,
    pub workspace_path: String,
    pub is_busy: bool,
    pub active_turn_id: Option<String>,
    pub active_tool: Option<String>,
    pub pending_steering: usize,
    pub pending_follow_up: usize,
    pub queued_follow_ups: VecDeque<String>,
    pub tool_calls_since_start: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
    pub last_reported_total_input: u64,
    pub last_reported_total_output: u64,
    pub last_reported_total_cached: u64,
    pub rolling_lines: VecDeque<String>,
    pub delta_lines: VecDeque<String>,
    pub last_reasoning_summary: Option<String>,
    pub last_assistant_text: Option<String>,
    pub last_injected_contract: Option<String>,
    pub updated_at: DateTime<Utc>,
}

impl ManagedRuntimeState {
    pub fn new(
        harness_kind: HarnessKind,
        thread_id: String,
        session_ref: String,
        model: String,
        workspace_path: String,
    ) -> Self {
        Self {
            harness_kind,
            thread_id,
            session_ref,
            requested_model: Some(model.clone()),
            model,
            effective_permissions: None,
            workspace_path,
            is_busy: false,
            active_turn_id: None,
            active_tool: None,
            pending_steering: 0,
            pending_follow_up: 0,
            queued_follow_ups: VecDeque::new(),
            tool_calls_since_start: 0,
            input_tokens: 0,
            output_tokens: 0,
            cached_input_tokens: 0,
            last_reported_total_input: 0,
            last_reported_total_output: 0,
            last_reported_total_cached: 0,
            rolling_lines: VecDeque::new(),
            delta_lines: VecDeque::new(),
            last_reasoning_summary: None,
            last_assistant_text: None,
            last_injected_contract: None,
            updated_at: Utc::now(),
        }
    }

    pub fn record_token_delta(
        &mut self,
        input_tokens: u64,
        output_tokens: u64,
        cached_input_tokens: u64,
    ) {
        self.input_tokens = self.input_tokens.saturating_add(input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(output_tokens);
        self.cached_input_tokens = self.cached_input_tokens.saturating_add(cached_input_tokens);
        self.updated_at = Utc::now();
    }

    /// Compute positive delta from a cumulative thread-total reading (e.g. Codex `thread/tokenUsage/updated`),
    /// advancing the monotonic high-water mark so duplicate notifications never double-count.
    pub fn record_cumulative_totals(
        &mut self,
        total_input: u64,
        total_output: u64,
        total_cached: u64,
    ) -> Option<(u64, u64, u64)> {
        let d_in = total_input.saturating_sub(self.last_reported_total_input);
        let d_out = total_output.saturating_sub(self.last_reported_total_output);
        let d_cached = total_cached.saturating_sub(self.last_reported_total_cached);
        if total_input > self.last_reported_total_input {
            self.last_reported_total_input = total_input;
        }
        if total_output > self.last_reported_total_output {
            self.last_reported_total_output = total_output;
        }
        if total_cached > self.last_reported_total_cached {
            self.last_reported_total_cached = total_cached;
        }
        if d_in == 0 && d_out == 0 && d_cached == 0 {
            return None;
        }
        self.record_token_delta(d_in, d_out, d_cached);
        Some((d_in, d_out, d_cached))
    }

    pub fn push_note(&mut self, note: String) {
        let clean = truncate_line(&note, 220);
        if clean.is_empty() {
            return;
        }
        self.rolling_lines.push_back(clean.clone());
        while self.rolling_lines.len() > MAX_ROLLING_LINES {
            self.rolling_lines.pop_front();
        }
        self.delta_lines.push_back(clean);
        while self.delta_lines.len() > MAX_DELTA_LINES {
            self.delta_lines.pop_front();
        }
        self.updated_at = Utc::now();
    }

    pub fn rolling_summary(&self) -> String {
        if self.rolling_lines.is_empty() {
            return String::new();
        }
        self.rolling_lines
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn drain_delta(&mut self) -> String {
        self.delta_lines.drain(..).collect::<Vec<_>>().join("\n")
    }

    pub fn snapshot(&self, project_id: &ProjectId, worker_id: &WorkerId) -> ThreadSnapshot {
        ThreadSnapshot {
            project_id: project_id.clone(),
            thread_id: self.thread_id.clone(),
            worker_id: worker_id.clone(),
            harness_kind: self.harness_kind,
            model: self.model.clone(),
            requested_model: self.requested_model.clone(),
            effective_permissions: self.effective_permissions.clone(),
            session_ref: self.session_ref.clone(),
            is_busy: self.is_busy,
            active_tool: self.active_tool.clone(),
            pending_steering: self.pending_steering,
            pending_follow_up: self.pending_follow_up.max(self.queued_follow_ups.len()),
            tool_calls_since_start: self.tool_calls_since_start,
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            cached_input_tokens: self.cached_input_tokens,
            rolling_summary: self.rolling_summary(),
            last_reasoning_summary: self.last_reasoning_summary.clone(),
            last_assistant_text: self.last_assistant_text.clone(),
            updated_at: self.updated_at,
        }
    }
}
