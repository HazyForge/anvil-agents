use std::time::Duration;

/// Convenient result alias for harness operations.
pub type Result<T> = std::result::Result<T, HarnessError>;

/// Errors returned by the harness runtime and its extension points.
#[derive(Debug, thiserror::Error)]
pub enum HarnessError {
    /// The model provider failed to produce a completion.
    #[error("model error: {0}")]
    Model(String),

    /// The model requested a tool that is not registered.
    #[error("tool '{name}' not found")]
    ToolNotFound { name: String },

    /// A tool failed during execution.
    #[error("tool '{name}' failed: {message}")]
    ToolExecution { name: String, message: String },

    /// A tool exceeded the configured execution timeout.
    #[error("tool '{name}' timed out after {timeout:?}")]
    ToolTimeout { name: String, timeout: Duration },

    /// A lifecycle hook explicitly aborted the run.
    #[error("hook '{hook}' aborted execution: {reason}")]
    HookAborted { hook: String, reason: String },

    /// A session store / memory backend error occurred.
    #[error("memory error: {0}")]
    Memory(String),

    /// A plugin failed to register or initialize.
    #[error("plugin '{plugin}' failed: {message}")]
    Plugin { plugin: String, message: String },

    /// An MCP (Model Context Protocol) client or transport error occurred.
    #[error("mcp error: {0}")]
    Mcp(String),

    /// The agent loop reached `max_turns` without producing a final response.
    #[error("maximum turns ({0}) exceeded")]
    MaxTurnsExceeded(usize),

    /// Invalid harness configuration.
    #[error("invalid configuration: {0}")]
    Config(String),

    /// JSON serialization or deserialization failure.
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    /// Arbitrary downstream error.
    #[error("{0}")]
    Custom(Box<dyn std::error::Error + Send + Sync>),
}

impl HarnessError {
    /// Wrap any error implementing `std::error::Error + Send + Sync + 'static`.
    pub fn custom(err: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::Custom(Box::new(err))
    }
}
