use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::error::Result;
use crate::types::CategorizerEvent;

/// Minimal, non-sensitive metadata for a discovered project candidate.
///
/// Intentionally omits file contents, git diffs, author emails, env values, and raw grep lines.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectDiscoveryCandidate {
    pub path: String,
    pub name: String,
    pub source: String,
    pub is_git_repo: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack_hint: Option<String>,
}

/// Minimal directory/file entry returned by read-only discovery `ls` / `find` tools.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveryEntry {
    pub rel_path: String,
    pub name: String,
    pub is_dir: bool,
    pub is_git_repo: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack_hint: Option<String>,
}

/// Minimal manifest/doc match location returned by read-only discovery `grep` tool
/// (never includes raw line contents so secrets cannot leak).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveryGrepHit {
    pub rel_path: String,
    pub project_dir: String,
    pub line_number: usize,
    pub manifest_kind: String,
}

/// Input handed from [`BurstPipeline`](crate::BurstPipeline) to a [`ProjectDiscoverer`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectDiscoveryRequest {
    pub query: String,
    pub directive: String,
    #[serde(default)]
    pub tracked_project_ids: Vec<String>,
    #[serde(default)]
    pub tracked_repo_paths: Vec<String>,
}

/// Structured read-only output returned by a [`ProjectDiscoverer`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectDiscoveryResult {
    pub source: String,
    pub query: String,
    pub candidates: Vec<ProjectDiscoveryCandidate>,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cached_input_tokens: u64,
}

/// Source-independent read-only filesystem/project search backend.
///
/// Today backed by [`LocalHomeDiscoverySource`](crate::discovery::LocalHomeDiscoverySource) for
/// the target machine's `$HOME`; future remote sources (SSH workers, Git hosts, etc.) implement
/// this exact same trait without changing the discovery harness or pipeline.
#[async_trait]
pub trait ProjectDiscoverySource: Send + Sync {
    /// Stable identifier of this discovery source (e.g., `"local-home"`).
    fn source_id(&self) -> &str;

    /// Read-only listing of non-excluded entries inside `rel_path` (`""` = search root).
    async fn ls(&self, rel_path: &str, max_entries: usize) -> std::result::Result<Vec<DiscoveryEntry>, String>;

    /// Read-only recursive path/name search under `rel_path` matching `query` (case-insensitive).
    async fn find(
        &self,
        rel_path: &str,
        query: &str,
        max_depth: usize,
        max_results: usize,
    ) -> std::result::Result<Vec<DiscoveryEntry>, String>;

    /// Read-only grep over safe non-secret project manifest/readme files under `rel_path`.
    /// Returns only minimal match locations — never raw line contents.
    async fn grep(
        &self,
        rel_path: &str,
        query: &str,
        max_results: usize,
    ) -> std::result::Result<Vec<DiscoveryGrepHit>, String>;

    /// Inspect a single candidate directory and return ONLY minimal [`ProjectDiscoveryCandidate`] metadata.
    async fn inspect_candidate(
        &self,
        rel_path: &str,
    ) -> std::result::Result<ProjectDiscoveryCandidate, String>;
}

/// Dedicated read-only LLM discovery harness port used by [`BurstPipeline`](crate::BurstPipeline)
/// when the Categorizer explicitly delegates a project-search clause.
#[async_trait]
pub trait ProjectDiscoverer: Send + Sync {
    fn model_name(&self) -> Option<&str> {
        None
    }

    async fn discover(
        &self,
        request: &ProjectDiscoveryRequest,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> Result<ProjectDiscoveryResult>;
}
