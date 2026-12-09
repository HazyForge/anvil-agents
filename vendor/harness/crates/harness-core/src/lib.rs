//! Core async AI agent harness library for Rust.
//!
//! `harness-core` provides a provider-agnostic agent execution loop with
//! real-time streaming & lifecycle events and clean extension points:
//!
//! 1. **Trait-based components** — implement [`Model`] (non-streaming or streaming),
//!    [`Tool`], and [`SessionStore`] to bring your own providers, capabilities,
//!    and persistence layers.
//! 2. **Live streaming & events** — consume real-time [`HarnessEvent`]s (text deltas,
//!    thinking deltas, tool call deltas, live tool progress, turn/run lifecycle)
//!    via [`Harness::run_stream`] or [`Harness::run_with_events`].
//! 3. **Lifecycle hooks / middleware** — implement [`Hook`] to intercept, mutate,
//!    short-circuit, or abort runs before/after model calls and tool invocations.
//! 4. **Dynamic registries, plugins & shared state** — register boxed trait objects
//!    via [`ToolRegistry`], [`HookRegistry`], and reusable [`Plugin`] bundles, backed
//!    by type-safe shared [`State`].

pub mod adapters;
pub mod config;
pub mod error;
pub mod event;
pub mod fallback;
pub mod hook;
pub mod memory;
pub mod model;
pub mod plugin;
pub mod runner;
pub mod state;
pub mod tool;
pub mod types;

pub use async_trait::async_trait;
pub use serde_json::{Value, json};

pub use config::HarnessConfig;
pub use error::{HarnessError, Result};
pub use event::{
    ChannelStream, EventReceiver, EventSender, EventStream, HarnessEvent, ModelStreamEvent,
    event_channel,
};
pub use fallback::{
    DEFAULT_AUTH_COOLDOWN, DEFAULT_RATE_LIMIT_COOLDOWN, DEFAULT_TRANSIENT_COOLDOWN, FailoverKind,
    FallbackModel, FallbackTier, FallbackTierStatus, META_FALLBACK_PRIMARY_ERROR,
    META_FALLBACK_TIER, META_FALLBACK_USED, ReloadableModel, classify_failover_error,
};
pub use hook::{Hook, HookAction, HookRegistry, ToolHookAction};
pub use memory::SessionStore;
pub use model::{
    Model, ModelStream, collect_model_stream, model_stream_from_events, model_stream_from_response,
};
pub use plugin::{Plugin, PluginRegistrar};
pub use runner::{Harness, HarnessBuilder};
pub use state::{RunContext, State};
pub use tool::{FnTool, Tool, ToolRegistry};
pub use types::{
    Message, ModelRequest, ModelResponse, Role, RunOutput, StopReason, ToolCall, ToolOutput,
    ToolSpec, Usage,
};

/// Convenient imports for downstream crates extending the harness.
pub mod prelude {
    pub use crate::{
        ChannelStream, EventReceiver, EventSender, EventStream, FailoverKind, FallbackModel,
        FallbackTier, FallbackTierStatus, FnTool, Harness, HarnessBuilder, HarnessConfig,
        HarnessError, HarnessEvent, Hook, HookAction, HookRegistry, Message, Model, ModelRequest,
        ModelResponse, ModelStream, ModelStreamEvent, Plugin, PluginRegistrar, ReloadableModel,
        Result, Role, RunContext, RunOutput, SessionStore, State, StopReason, Tool, ToolCall,
        ToolHookAction, ToolOutput, ToolRegistry, ToolSpec, Usage, Value, async_trait,
        collect_model_stream, event_channel, json, model_stream_from_events,
        model_stream_from_response,
    };
}
