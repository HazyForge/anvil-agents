use std::time::Duration;

/// Runtime configuration controlling how the [`crate::Harness`] executes turns and tools.
#[derive(Debug, Clone)]
pub struct HarnessConfig {
    /// Maximum number of model turns allowed per run (must be >= 1).
    pub max_turns: usize,
    /// Optional system prompt passed to the model on every turn.
    pub system_prompt: Option<String>,
    /// Optional per-tool execution timeout.
    pub tool_timeout: Option<Duration>,
    /// Whether multiple tool calls in a single turn execute concurrently.
    pub parallel_tool_calls: bool,
    /// When `true` (default), missing tools, tool execution errors, and timeouts are
    /// fed back to the model as error [`crate::ToolOutput`] messages so it can self-correct.
    /// When `false`, they fail the run immediately.
    pub tool_error_as_result: bool,
    /// Channel buffer size used by streaming run APIs (`run_stream`, `run_session_stream`).
    pub event_buffer_size: usize,
}

impl Default for HarnessConfig {
    fn default() -> Self {
        Self {
            max_turns: 16,
            system_prompt: None,
            tool_timeout: Some(Duration::from_secs(60)),
            parallel_tool_calls: false,
            tool_error_as_result: true,
            event_buffer_size: 128,
        }
    }
}
