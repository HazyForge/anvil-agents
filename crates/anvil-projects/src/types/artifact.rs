use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::id::ProjectId;

/// Default TTL for automatic ephemeral captures (e.g. Human Trier screenshots & session recordings): 48 hours.
pub const DEFAULT_EPHEMERAL_ARTIFACT_TTL_SECS: u64 = 48 * 3600;
/// Default TTL for artifacts created on explicit user request or proactive PM delivery: 30 days.
pub const DEFAULT_RETAINED_ARTIFACT_TTL_SECS: u64 = 30 * 86_400;
/// Default per-project storage budget before oldest unpinned artifacts are LRU-evicted: 512 MiB.
pub const DEFAULT_MAX_ARTIFACT_BYTES_PER_PROJECT: u64 = 512 * 1024 * 1024;
/// Default cap on unpinned artifacts per project before oldest unpinned entries are evicted.
pub const DEFAULT_MAX_UNPINNED_ARTIFACTS_PER_PROJECT: usize = 120;

/// Canonical media/file archetype of a [`ProjectArtifact`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    Image,
    Video,
    Audio,
    Document,
    #[default]
    Other,
}

impl ArtifactKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Video => "video",
            Self::Audio => "audio",
            Self::Document => "document",
            Self::Other => "other",
        }
    }

    pub fn from_extension_and_mime(ext: &str, mime: &str) -> Self {
        let e = ext.trim().trim_start_matches('.').to_ascii_lowercase();
        let m = mime.trim().to_ascii_lowercase();
        if m.starts_with("image/")
            || matches!(e.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg" | "bmp" | "avif")
        {
            return Self::Image;
        }
        if m.starts_with("video/") || matches!(e.as_str(), "mp4" | "webm" | "mov" | "mkv" | "m4v") {
            return Self::Video;
        }
        if m.starts_with("audio/") || matches!(e.as_str(), "mp3" | "wav" | "ogg" | "m4a" | "flac") {
            return Self::Audio;
        }
        if m.starts_with("text/")
            || m == "application/pdf"
            || m == "application/json"
            || matches!(e.as_str(), "pdf" | "html" | "htm" | "md" | "txt" | "json" | "csv" | "log" | "diff")
        {
            return Self::Document;
        }
        Self::Other
    }
}

/// Infer a safe canonical MIME type from a file extension.
pub fn infer_artifact_mime(ext: &str) -> &'static str {
    match ext.trim().trim_start_matches('.').to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "avif" => "image/avif",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "m4a" => "audio/mp4",
        "pdf" => "application/pdf",
        "html" | "htm" => "text/html; charset=utf-8",
        "json" => "application/json",
        "csv" => "text/csv; charset=utf-8",
        "md" | "txt" | "log" | "diff" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// Retention tier governing automatic expiration and LRU cleanup for a [`ProjectArtifact`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "policy", rename_all = "snake_case")]
pub enum ArtifactRetentionPolicy {
    /// Short-lived automatic capture (e.g. Human Trier review recording/screenshots).
    /// Auto-purged once `expires_at` passes or when the project exceeds its artifact budget.
    Ephemeral { ttl_secs: u64 },
    /// Longer-lived deliverable (e.g. requested by the user or proactively shared by PM).
    /// Auto-purged after `ttl_secs` unless explicitly pinned/saved by the operator.
    Retained { ttl_secs: u64 },
    /// Explicitly saved/pinned by the operator — NEVER auto-purged.
    Pinned,
}

impl Default for ArtifactRetentionPolicy {
    fn default() -> Self {
        Self::Ephemeral {
            ttl_secs: DEFAULT_EPHEMERAL_ARTIFACT_TTL_SECS,
        }
    }
}

impl ArtifactRetentionPolicy {
    pub const fn policy_name(self) -> &'static str {
        match self {
            Self::Ephemeral { .. } => "ephemeral",
            Self::Retained { .. } => "retained",
            Self::Pinned => "pinned",
        }
    }

    pub const fn is_pinned(self) -> bool {
        matches!(self, Self::Pinned)
    }

    pub const fn ttl_secs(self) -> Option<u64> {
        match self {
            Self::Ephemeral { ttl_secs } | Self::Retained { ttl_secs } => Some(ttl_secs),
            Self::Pinned => None,
        }
    }

    pub fn compute_expires_at(self, from: DateTime<Utc>) -> Option<DateTime<Utc>> {
        self.ttl_secs()
            .map(|secs| from + Duration::seconds(secs.max(60) as i64))
    }

    pub fn parse(policy: &str, ttl_override: Option<u64>) -> std::result::Result<Self, String> {
        match policy.trim().to_ascii_lowercase().as_str() {
            "pinned" | "pin" | "save" | "saved" | "keep" | "forever" => Ok(Self::Pinned),
            "retained" | "retain" | "requested" | "standard" => Ok(Self::Retained {
                ttl_secs: ttl_override.unwrap_or(DEFAULT_RETAINED_ARTIFACT_TTL_SECS).max(60),
            }),
            "ephemeral" | "temp" | "temporary" | "auto_purge" | "unpin" => Ok(Self::Ephemeral {
                ttl_secs: ttl_override.unwrap_or(DEFAULT_EPHEMERAL_ARTIFACT_TTL_SECS).max(60),
            }),
            other => Err(format!(
                "unsupported artifact retention policy `{other}` (expected ephemeral|retained|pinned)"
            )),
        }
    }
}

/// Which subsystem produced a [`ProjectArtifact`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactSourceKind {
    HumanTrier,
    ArtifactProducer,
    ProjectManager,
    Builder,
    Specialist,
    #[default]
    Operator,
}

impl ArtifactSourceKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HumanTrier => "human_trier",
            Self::ArtifactProducer => "artifact_producer",
            Self::ProjectManager => "project_manager",
            Self::Builder => "builder",
            Self::Specialist => "specialist",
            Self::Operator => "operator",
        }
    }

    pub fn parse_loose(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "human_trier" | "trier" | "qa" => Self::HumanTrier,
            "artifact_producer" | "producer" | "videographer" | "media_producer" => {
                Self::ArtifactProducer
            }
            "project_manager" | "pm" => Self::ProjectManager,
            "builder" | "agent" | "coder" => Self::Builder,
            "specialist" | "research" => Self::Specialist,
            _ => Self::Operator,
        }
    }
}

/// Per-project (or daemon default) retention & storage quota configuration for artifacts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectArtifactRetentionConfig {
    pub default_ephemeral_ttl_secs: u64,
    pub default_retained_ttl_secs: u64,
    pub max_bytes_per_project: u64,
    pub max_unpinned_items_per_project: usize,
}

impl Default for ProjectArtifactRetentionConfig {
    fn default() -> Self {
        Self {
            default_ephemeral_ttl_secs: DEFAULT_EPHEMERAL_ARTIFACT_TTL_SECS,
            default_retained_ttl_secs: DEFAULT_RETAINED_ARTIFACT_TTL_SECS,
            max_bytes_per_project: DEFAULT_MAX_ARTIFACT_BYTES_PER_PROJECT,
            max_unpinned_items_per_project: DEFAULT_MAX_UNPINNED_ARTIFACTS_PER_PROJECT,
        }
    }
}

/// First-class media/file artifact (image, video, audio, document) owned by a project in its own
/// dedicated artifact storage (`<data_dir>/artifacts/<project_id>/...`), shareable interactively
/// in Chat and governed by automatic retention & purge policies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectArtifact {
    /// Stable artifact identifier (`art-<10 hex>`).
    pub id: String,
    pub project_id: ProjectId,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    #[serde(default)]
    pub kind: ArtifactKind,
    pub mime_type: String,
    /// Relative path inside `<data_dir>/artifacts/` (e.g. `world-economy/art-1234567890.mp4`).
    pub storage_rel_path: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub source_kind: ArtifactSourceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    /// Optional backing capability project ID (e.g. `"hazy-media-suite"`) whose recipes/tooling
    /// produced this artifact so user feedback/ratings route back automatically to that project's PM.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backing_project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_item_id: Option<String>,
    /// True when produced directly in response to an explicit operator request (defaults to
    /// `Retained(30d)` rather than `Ephemeral(48h)`).
    #[serde(default)]
    pub requested_by_user: bool,
    #[serde(default)]
    pub retention: ArtifactRetentionPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purged_at: Option<DateTime<Utc>>,
    /// First timestamp when an operator opened/viewed this artifact ("marked read").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewed_at: Option<DateTime<Utc>>,
    /// Most recent timestamp when an operator opened/viewed this artifact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_viewed_at: Option<DateTime<Utc>>,
    /// Number of times an operator opened/viewed this artifact.
    #[serde(default)]
    pub view_count: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl ProjectArtifact {
    pub fn generate_id() -> String {
        format!("art-{}", &Uuid::new_v4().simple().to_string()[..10])
    }

    pub fn is_purged(&self) -> bool {
        self.purged_at.is_some()
    }

    pub fn is_viewed(&self) -> bool {
        self.viewed_at.is_some()
    }

    /// Record that an operator opened/viewed this artifact at `now`.
    /// Preserves the original `viewed_at` timestamp, updates `last_viewed_at`,
    /// increments `view_count`, and bumps `updated_at`.
    pub fn mark_viewed_at(&mut self, now: DateTime<Utc>) {
        if self.viewed_at.is_none() {
            self.viewed_at = Some(now);
        }
        self.last_viewed_at = Some(now);
        self.view_count = self.view_count.saturating_add(1);
        self.updated_at = now;
    }

    pub fn is_expired_at(&self, now: DateTime<Utc>) -> bool {
        if self.retention.is_pinned() || self.is_purged() {
            return false;
        }
        self.expires_at.is_some_and(|exp| now >= exp)
    }

    /// Canonical Studio/viz-server content URL for streaming this artifact into Chat or UI.
    pub fn content_url(&self) -> String {
        format!("/api/artifacts/{}/{}/content", self.project_id, self.id)
    }
}

/// Summary returned by an automatic or manual artifact retention purge pass.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactPurgeSummary {
    pub purged_expired: usize,
    pub purged_over_quota: usize,
    pub bytes_reclaimed: u64,
    pub pinned_preserved: usize,
}
