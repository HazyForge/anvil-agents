use thiserror::Error;

pub type Result<T> = std::result::Result<T, RuntimeError>;

#[derive(Debug, Error)]
pub enum RuntimeError {
    #[error("storage error: {0}")]
    Storage(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    #[error("unauthorized: {0}")]
    Unauthorized(String),
    #[error("rate limited: {0}")]
    RateLimited(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("not leader: {0}")]
    NotLeader(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("runtime error: {0}")]
    Internal(String),
}

impl From<anvil_projects::ProductSpecError> for RuntimeError {
    fn from(error: anvil_projects::ProductSpecError) -> Self {
        use anvil_projects::ProductSpecError::*;
        match error {
            Invalid(message) => Self::InvalidArgument(message),
            NotFound(message) => Self::NotFound(message),
            Conflict(message) => Self::Conflict(message),
            Storage(message) => Self::Storage(message),
        }
    }
}
