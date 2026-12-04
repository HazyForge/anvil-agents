use std::future::Future;
use std::sync::Arc;

use serde_json::Value;

use crate::error::Result;
use crate::hook::{Hook, HookRegistry};
use crate::state::{RunContext, State};
use crate::tool::{Tool, ToolRegistry};
use crate::types::{ToolOutput, ToolSpec};

/// Extension bundle that packages tools, hooks, and shared state into a single unit.
///
/// Downstream projects and third-party crates can implement [`Plugin`] to offer
/// self-contained capabilities (e.g. filesystem tools + permission hook + config state)
/// installed via [`crate::HarnessBuilder::plugin`].
pub trait Plugin: Send + Sync {
    /// Unique or human-readable name of this plugin.
    fn name(&self) -> &str;

    /// Register this plugin's tools, hooks, and initial state with the harness.
    fn register(&self, registrar: &mut PluginRegistrar<'_>) -> Result<()>;
}

/// Mutable view passed to [`Plugin::register`] for contributing extensions.
pub struct PluginRegistrar<'a> {
    tools: &'a mut ToolRegistry,
    hooks: &'a mut HookRegistry,
    state: &'a State,
}

impl<'a> PluginRegistrar<'a> {
    pub(crate) fn new(
        tools: &'a mut ToolRegistry,
        hooks: &'a mut HookRegistry,
        state: &'a State,
    ) -> Self {
        Self {
            tools,
            hooks,
            state,
        }
    }

    /// Register a [`Tool`].
    pub fn tool(&mut self, tool: impl Tool + 'static) -> &mut Self {
        self.tools.register(tool);
        self
    }

    /// Register a shared [`Tool`] trait object.
    pub fn tool_arc(&mut self, tool: Arc<dyn Tool>) -> &mut Self {
        self.tools.register_arc(tool);
        self
    }

    /// Register a closure-backed tool.
    pub fn tool_fn<F, Fut>(&mut self, spec: ToolSpec, handler: F) -> &mut Self
    where
        F: Fn(Value, RunContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<ToolOutput>> + Send + 'static,
    {
        self.tools.register_fn(spec, handler);
        self
    }

    /// Register a lifecycle [`Hook`].
    pub fn hook(&mut self, hook: impl Hook + 'static) -> &mut Self {
        self.hooks.register(hook);
        self
    }

    /// Register a shared [`Hook`] trait object.
    pub fn hook_arc(&mut self, hook: Arc<dyn Hook>) -> &mut Self {
        self.hooks.register_arc(hook);
        self
    }

    /// Access the harness shared [`State`] to insert plugin-owned dependencies or config.
    pub fn state(&self) -> &State {
        self.state
    }
}
