//! Facade crate for the `harness` workspace.
//!
//! Re-exports [`harness_core`] at the crate root and optionally exposes
//! [`harness_mcp`] (feature `mcp`) and [`harness_openai`] (feature `openai`).
//! Downstream projects can either depend on this facade crate or depend directly
//! on `harness-core` plus only the specific adapter/provider crates they need.

pub use harness_core::*;

#[cfg(feature = "mcp")]
pub use harness_mcp as mcp;

#[cfg(feature = "openai")]
pub use harness_openai as openai;

/// Re-exported built-in adapters from `harness-core` and enabled sibling crates.
pub mod adapters {
    pub use harness_core::adapters::*;

    #[cfg(feature = "mcp")]
    pub use harness_mcp::{self as mcp, McpClient, McpTool};

    #[cfg(feature = "openai")]
    pub use harness_openai::{
        self as openai, DEFAULT_LOCAL_CHAT_COMPLETIONS_URL, JsonSchemaHook, OAuthFileAuth,
        OpenAiAuth, OpenAiChatCompletionsBuilder, OpenAiChatCompletionsModel,
        OpenAiResponsesBuilder, OpenAiResponsesModel,
    };
}
