use std::sync::Arc;

use async_trait::async_trait;

use crate::error::{HarnessError, Result};
use crate::state::RunContext;
use crate::types::{Message, ModelRequest, ModelResponse, RunOutput, ToolCall, ToolOutput};

/// Control-flow decision returned by general lifecycle hooks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum HookAction {
    /// Continue execution normally.
    #[default]
    Continue,
    /// Abort the run with the given reason.
    Abort(String),
}

/// Control-flow decision returned by [`Hook::before_tool`].
#[derive(Debug, Clone, Default, PartialEq)]
pub enum ToolHookAction {
    /// Proceed to execute the requested tool.
    #[default]
    Continue,
    /// Skip invoking the tool and return a synthetic [`ToolOutput`] instead
    /// (for caching, policy denials, dry runs, or mocking).
    ShortCircuit(ToolOutput),
    /// Abort the entire run with the given reason.
    Abort(String),
}

/// Lifecycle interceptor / middleware trait.
///
/// Every method has a default no-op implementation so downstream hooks only
/// need to override the lifecycle events they care about.
#[async_trait]
pub trait Hook: Send + Sync {
    /// Name of this hook (used in error reporting and diagnostics).
    fn name(&self) -> &str;

    /// Called once before the agent loop starts. Can inspect or modify initial messages.
    async fn before_run(
        &self,
        _messages: &mut Vec<Message>,
        _ctx: &RunContext,
    ) -> Result<HookAction> {
        Ok(HookAction::Continue)
    }

    /// Called before each model invocation. Can modify messages, tools, or metadata
    /// (e.g. context compaction, prompt injection, dynamic tool filtering).
    async fn before_model(
        &self,
        _request: &mut ModelRequest,
        _ctx: &RunContext,
    ) -> Result<HookAction> {
        Ok(HookAction::Continue)
    }

    /// Called after each model invocation. Can inspect or transform the response.
    async fn after_model(
        &self,
        _response: &mut ModelResponse,
        _ctx: &RunContext,
    ) -> Result<HookAction> {
        Ok(HookAction::Continue)
    }

    /// Called before each tool call. Can modify arguments, short-circuit execution,
    /// or abort the run.
    async fn before_tool(
        &self,
        _call: &mut ToolCall,
        _ctx: &RunContext,
    ) -> Result<ToolHookAction> {
        Ok(ToolHookAction::Continue)
    }

    /// Called after each tool call completes (including short-circuited calls).
    /// Can redact, truncate, or annotate the [`ToolOutput`].
    async fn after_tool(
        &self,
        _call: &ToolCall,
        _output: &mut ToolOutput,
        _ctx: &RunContext,
    ) -> Result<HookAction> {
        Ok(HookAction::Continue)
    }

    /// Called once after the run succeeds.
    async fn after_run(&self, _output: &mut RunOutput, _ctx: &RunContext) -> Result<()> {
        Ok(())
    }

    /// Called whenever a run terminates with an error.
    async fn on_error(&self, _error: &HarnessError, _ctx: &RunContext) {}
}

/// Ordered collection of lifecycle [`Hook`]s executed in registration order.
#[derive(Default, Clone)]
pub struct HookRegistry {
    hooks: Vec<Arc<dyn Hook>>,
}

impl std::fmt::Debug for HookRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&str> = self.hooks.iter().map(|h| h.name()).collect();
        f.debug_struct("HookRegistry").field("hooks", &names).finish()
    }
}

impl HookRegistry {
    /// Create an empty hook registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a hook to the registry.
    pub fn register(&mut self, hook: impl Hook + 'static) -> &mut Self {
        self.register_arc(Arc::new(hook))
    }

    /// Append a shared [`Hook`] trait object to the registry.
    pub fn register_arc(&mut self, hook: Arc<dyn Hook>) -> &mut Self {
        self.hooks.push(hook);
        self
    }

    /// Number of registered hooks.
    pub fn len(&self) -> usize {
        self.hooks.len()
    }

    /// Returns `true` if no hooks are registered.
    pub fn is_empty(&self) -> bool {
        self.hooks.is_empty()
    }

    pub(crate) async fn run_before_run(
        &self,
        messages: &mut Vec<Message>,
        ctx: &RunContext,
    ) -> Result<()> {
        for hook in &self.hooks {
            if let HookAction::Abort(reason) = hook.before_run(messages, ctx).await? {
                return Err(HarnessError::HookAborted {
                    hook: hook.name().to_string(),
                    reason,
                });
            }
        }
        Ok(())
    }

    pub(crate) async fn run_before_model(
        &self,
        request: &mut ModelRequest,
        ctx: &RunContext,
    ) -> Result<()> {
        for hook in &self.hooks {
            if let HookAction::Abort(reason) = hook.before_model(request, ctx).await? {
                return Err(HarnessError::HookAborted {
                    hook: hook.name().to_string(),
                    reason,
                });
            }
        }
        Ok(())
    }

    pub(crate) async fn run_after_model(
        &self,
        response: &mut ModelResponse,
        ctx: &RunContext,
    ) -> Result<()> {
        for hook in &self.hooks {
            if let HookAction::Abort(reason) = hook.after_model(response, ctx).await? {
                return Err(HarnessError::HookAborted {
                    hook: hook.name().to_string(),
                    reason,
                });
            }
        }
        Ok(())
    }

    pub(crate) async fn run_before_tool(
        &self,
        call: &mut ToolCall,
        ctx: &RunContext,
    ) -> Result<Option<ToolOutput>> {
        for hook in &self.hooks {
            match hook.before_tool(call, ctx).await? {
                ToolHookAction::Continue => {}
                ToolHookAction::ShortCircuit(output) => return Ok(Some(output)),
                ToolHookAction::Abort(reason) => {
                    return Err(HarnessError::HookAborted {
                        hook: hook.name().to_string(),
                        reason,
                    });
                }
            }
        }
        Ok(None)
    }

    pub(crate) async fn run_after_tool(
        &self,
        call: &ToolCall,
        output: &mut ToolOutput,
        ctx: &RunContext,
    ) -> Result<()> {
        for hook in &self.hooks {
            if let HookAction::Abort(reason) = hook.after_tool(call, output, ctx).await? {
                return Err(HarnessError::HookAborted {
                    hook: hook.name().to_string(),
                    reason,
                });
            }
        }
        Ok(())
    }

    pub(crate) async fn run_after_run(&self, output: &mut RunOutput, ctx: &RunContext) -> Result<()> {
        for hook in &self.hooks {
            hook.after_run(output, ctx).await?;
        }
        Ok(())
    }

    pub(crate) async fn run_on_error(&self, error: &HarnessError, ctx: &RunContext) {
        for hook in &self.hooks {
            hook.on_error(error, ctx).await;
        }
    }
}
