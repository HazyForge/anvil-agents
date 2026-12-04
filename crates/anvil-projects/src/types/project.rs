use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::id::ProjectId;
use super::worker::{HarnessKind, ProjectProperties, PropertyState, WorkspaceBinding};

pub fn default_agent_name() -> String {
    "default".to_string()
}

/// Tracked project metadata, aliases, rolling summary, worker-addressed workspace properties, and default agent socket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub id: ProjectId,
    pub name: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    /// Concise high-level brief readable globally in context and updated by coding agents.
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub repo_path: Option<PathBuf>,
    /// Dedicated structured properties managed by the Property Steward (e.g. `git_repo`, harness, pause state).
    #[serde(default)]
    pub properties: ProjectProperties,
    /// Monotonic revision incremented on every Outside Stack mutation for `StackLease` integrity checks.
    #[serde(default)]
    pub stack_revision: u64,
    #[serde(default = "default_agent_name")]
    pub default_agent: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub last_active_at: DateTime<Utc>,
}

impl Project {
    pub fn new(id: impl Into<ProjectId>, name: impl Into<String>) -> Self {
        let now = Utc::now();
        Self {
            id: id.into(),
            name: name.into(),
            aliases: Vec::new(),
            summary: String::new(),
            repo_path: None,
            properties: ProjectProperties::default(),
            stack_revision: 0,
            default_agent: default_agent_name(),
            created_at: now,
            updated_at: now,
            last_active_at: now,
        }
    }

    pub fn with_aliases<I, S>(mut self, aliases: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.aliases = aliases.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_summary(mut self, summary: impl Into<String>) -> Self {
        self.summary = summary.into();
        self
    }

    pub fn with_repo_path(mut self, repo_path: impl Into<PathBuf>) -> Self {
        let path: PathBuf = repo_path.into();
        let path_str = path.to_string_lossy().into_owned();
        self.repo_path = Some(path);
        self.properties.git_repo = PropertyState::Acquired(WorkspaceBinding::local(path_str));
        self
    }

    pub fn with_workspace(mut self, binding: WorkspaceBinding) -> Self {
        if binding.worker_id.is_local() {
            self.repo_path = Some(PathBuf::from(&binding.path));
        }
        self.properties.git_repo = PropertyState::Acquired(binding);
        self
    }

    pub fn with_preferred_harness(
        mut self,
        harness: HarnessKind,
        model: impl Into<String>,
    ) -> Self {
        self.properties.preferred_harness = harness;
        self.properties.preferred_model = model.into();
        self.default_agent = harness.as_str().to_string();
        self
    }

    pub fn with_default_agent(mut self, agent: impl Into<String>) -> Self {
        let agent = agent.into();
        if let Some(kind) = HarnessKind::parse_loose(&agent) {
            self.properties.preferred_harness = kind;
        }
        self.default_agent = agent;
        self
    }

    /// Resolve a local filesystem path for Git/KB readers when the workspace lives on `"local"`.
    pub fn local_repo_path(&self) -> Option<PathBuf> {
        if let Some(binding) = self.properties.git_repo.as_acquired()
            && binding.worker_id.is_local()
        {
            return Some(PathBuf::from(&binding.path));
        }
        self.repo_path.clone()
    }

    /// Case-insensitive exact or slug-normalized match against project ID, display name, or any alias.
    pub fn matches_label(&self, candidate: &str) -> bool {
        let q = candidate.trim().to_ascii_lowercase();
        if q.is_empty() {
            return false;
        }
        let norm_q = ProjectId::try_normalize(&q);
        if self.id.as_str().eq_ignore_ascii_case(&q)
            || norm_q.as_ref() == Some(&self.id)
            || self.name.to_ascii_lowercase() == q
        {
            return true;
        }
        self.aliases.iter().any(|a| {
            a.to_ascii_lowercase() == q
                || (norm_q.is_some() && ProjectId::try_normalize(a) == norm_q)
        })
    }
}
