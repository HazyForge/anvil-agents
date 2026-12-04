use thiserror::Error;

pub type Result<T> = std::result::Result<T, MessageError>;

#[derive(Debug, Error)]
pub enum MessageError {
    #[error("invalid message input: {0}")]
    InvalidInput(String),

    #[error("invalid burst configuration: {0}")]
    InvalidConfig(String),

    #[error("history store error: {0}")]
    Store(String),

    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}
