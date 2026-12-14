use thiserror::Error;

pub type Result<T> = std::result::Result<T, CategorizerError>;

#[derive(Debug, Error)]
pub enum CategorizerError {
    #[error("LLM provider is not configured: {0}")]
    NotConfigured(String),

    #[error("harness runtime error: {0}")]
    Harness(#[from] harness::HarnessError),

    #[error("failed to parse structured categorizer JSON output: {0}")]
    Parse(String),

    #[error("invalid JSON schema: {0}")]
    Schema(String),

    #[error("project registry error: {0}")]
    Project(#[from] anvil_projects::ProjectError),

    #[error("message store error: {0}")]
    Message(#[from] anvil_messages::MessageError),

    #[error("outbound chat bus error: {0}")]
    Outbound(String),

    #[error("{0}")]
    Other(String),
}
