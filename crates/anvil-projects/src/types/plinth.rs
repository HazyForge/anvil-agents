use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::context::ProjectSnapshot;

/// Local Markdown knowledge base document belonging to a project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KbDoc {
    pub slug: String,
    pub title: String,
    pub path: PathBuf,
    pub content: String,
    pub updated_at: DateTime<Utc>,
}

/// Commit summary read from a project's local Git plinth.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitCommitSummary {
    pub hash: String,
    pub short_hash: String,
    pub subject: String,
    pub author: String,
    pub timestamp: String,
}

/// Lightweight local Git repository state for a project plinth.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitRepoSnapshot {
    pub branch: Option<String>,
    pub dirty: bool,
    pub recent_commits: Vec<GitCommitSummary>,
}

/// Full scoped context for ONE project's storage plinth (stack + summary + local `.md` KB + Git log).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectPlinthContext {
    pub snapshot: ProjectSnapshot,
    pub kb_summary: String,
    pub git: GitRepoSnapshot,
}
