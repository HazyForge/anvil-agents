use thiserror::Error;

#[derive(Debug, Error)]
pub enum WorkerError {
    #[error("no worker adapter registered for worker '{worker_id}' harness '{harness}'")]
    AdapterNotFound { worker_id: String, harness: String },

    #[error("project '{0}' has no bound workspace (git_repo property is missing)")]
    WorkspaceUnbound(String),

    #[error("workspace path does not exist: {0}")]
    WorkspaceMissing(String),

    #[error("no active managed builder thread for project '{0}'")]
    ThreadNotRunning(String),

    #[error("invalid worker argument: {0}")]
    InvalidArgument(String),

    #[error("failed to spawn or communicate with harness process: {0}")]
    Process(String),

    #[error("harness RPC command '{command}' failed: {error}")]
    RpcFailed { command: String, error: String },

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, WorkerError>;
