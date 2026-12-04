use async_trait::async_trait;

use crate::error::{HarnessError, Result};
use crate::hook::{Hook, HookAction, ToolHookAction};
use crate::state::RunContext;
use crate::types::{Message, ModelRequest, ModelResponse, RunOutput, ToolCall, ToolOutput};

/// Built-in [`Hook`] that emits structured `tracing` events across the harness lifecycle
/// (feature `tracing`).
#[derive(Debug, Default, Clone, Copy)]
pub struct TracingHook;

impl TracingHook {
    /// Create a new [`TracingHook`].
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Hook for TracingHook {
    fn name(&self) -> &str {
        "tracing"
    }

    async fn before_run(
        &self,
        messages: &mut Vec<Message>,
        ctx: &RunContext,
    ) -> Result<HookAction> {
        tracing::info!(
            session_id = %ctx.session_id(),
            initial_messages = messages.len(),
            "harness run started"
        );
        Ok(HookAction::Continue)
    }

    async fn before_model(
        &self,
        request: &mut ModelRequest,
        ctx: &RunContext,
    ) -> Result<HookAction> {
        tracing::debug!(
            session_id = %ctx.session_id(),
            turn = ctx.turn(),
            messages = request.messages.len(),
            tools = request.tools.len(),
            "invoking model"
        );
        Ok(HookAction::Continue)
    }

    async fn after_model(
        &self,
        response: &mut ModelResponse,
        ctx: &RunContext,
    ) -> Result<HookAction> {
        tracing::debug!(
            session_id = %ctx.session_id(),
            turn = ctx.turn(),
            stop_reason = ?response.stop_reason,
            tool_calls = response.message.tool_calls.len(),
            usage = ?response.usage,
            "model completed"
        );
        Ok(HookAction::Continue)
    }

    async fn before_tool(
        &self,
        call: &mut ToolCall,
        ctx: &RunContext,
    ) -> Result<ToolHookAction> {
        tracing::debug!(
            session_id = %ctx.session_id(),
            turn = ctx.turn(),
            tool = %call.name,
            call_id = %call.id,
            "executing tool"
        );
        Ok(ToolHookAction::Continue)
    }

    async fn after_tool(
        &self,
        call: &ToolCall,
        output: &mut ToolOutput,
        ctx: &RunContext,
    ) -> Result<HookAction> {
        tracing::debug!(
            session_id = %ctx.session_id(),
            turn = ctx.turn(),
            tool = %call.name,
            call_id = %call.id,
            is_error = output.is_error,
            "tool finished"
        );
        Ok(HookAction::Continue)
    }

    async fn after_run(&self, output: &mut RunOutput, ctx: &RunContext) -> Result<()> {
        tracing::info!(
            session_id = %ctx.session_id(),
            turns = output.turns,
            total_tokens = output.usage.total_tokens(),
            "harness run completed"
        );
        Ok(())
    }

    async fn on_error(&self, error: &HarnessError, ctx: &RunContext) {
        tracing::error!(
            session_id = %ctx.session_id(),
            turn = ctx.turn(),
            error = %error,
            "harness run failed"
        );
    }
}
