use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use crate::error::Result;
use crate::state::RunContext;
use crate::types::{ToolOutput, ToolSpec};

/// An executable capability exposed to the model.
#[async_trait]
pub trait Tool: Send + Sync {
    /// Metadata and JSON Schema parameters describing this tool.
    fn spec(&self) -> ToolSpec;

    /// Execute the tool with parsed JSON arguments and the current run context.
    async fn execute(&self, args: Value, ctx: &RunContext) -> Result<ToolOutput>;
}

type BoxToolFuture = Pin<Box<dyn Future<Output = Result<ToolOutput>> + Send>>;
type ToolHandler = Box<dyn Fn(Value, RunContext) -> BoxToolFuture + Send + Sync>;

/// Closure-backed [`Tool`] adapter for lightweight inline tool definitions.
pub struct FnTool {
    spec: ToolSpec,
    handler: ToolHandler,
}

impl FnTool {
    /// Construct a new tool from a [`ToolSpec`] and an async handler closure.
    pub fn new<F, Fut>(spec: ToolSpec, handler: F) -> Self
    where
        F: Fn(Value, RunContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<ToolOutput>> + Send + 'static,
    {
        Self {
            spec,
            handler: Box::new(move |args, ctx| Box::pin(handler(args, ctx))),
        }
    }
}

#[async_trait]
impl Tool for FnTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    async fn execute(&self, args: Value, ctx: &RunContext) -> Result<ToolOutput> {
        (self.handler)(args, ctx.clone()).await
    }
}

/// Dynamic registry of boxed [`Tool`] implementations keyed by tool name.
#[derive(Default, Clone)]
pub struct ToolRegistry {
    tools: HashMap<String, Arc<dyn Tool>>,
}

impl std::fmt::Debug for ToolRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut names: Vec<&str> = self.tools.keys().map(String::as_str).collect();
        names.sort_unstable();
        f.debug_struct("ToolRegistry")
            .field("tools", &names)
            .finish()
    }
}

impl ToolRegistry {
    /// Create an empty tool registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a tool, replacing any existing tool with the same name.
    pub fn register(&mut self, tool: impl Tool + 'static) -> &mut Self {
        self.register_arc(Arc::new(tool))
    }

    /// Register a shared [`Tool`] trait object.
    pub fn register_arc(&mut self, tool: Arc<dyn Tool>) -> &mut Self {
        let name = tool.spec().name;
        self.tools.insert(name, tool);
        self
    }

    /// Register a closure-backed tool without defining a custom struct.
    pub fn register_fn<F, Fut>(&mut self, spec: ToolSpec, handler: F) -> &mut Self
    where
        F: Fn(Value, RunContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<ToolOutput>> + Send + 'static,
    {
        self.register(FnTool::new(spec, handler))
    }

    /// Remove a tool by name, returning it if present.
    pub fn unregister(&mut self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.remove(name)
    }

    /// Look up a registered tool by name.
    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(name).cloned()
    }

    /// Returns `true` if a tool with `name` is registered.
    pub fn contains(&self, name: &str) -> bool {
        self.tools.contains_key(name)
    }

    /// Number of registered tools.
    pub fn len(&self) -> usize {
        self.tools.len()
    }

    /// Returns `true` if no tools are registered.
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    /// Return all registered tool specifications sorted by name for deterministic prompts.
    pub fn specs(&self) -> Vec<ToolSpec> {
        let mut specs: Vec<ToolSpec> = self.tools.values().map(|t| t.spec()).collect();
        specs.sort_by(|a, b| a.name.cmp(&b.name));
        specs
    }
}
