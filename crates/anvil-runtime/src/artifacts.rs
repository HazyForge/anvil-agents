//! Dedicated per-project Artifact Storage (`<data_dir>/artifacts/<project_id>/...`),
//! ffmpeg MP4 session-recording stitcher, and retention/LRU auto-purge engine.
//!
//! Keeps project-associated media (images, videos, audio, documents) completely isolated from
//! project git repositories, enforces automatic expiration + per-project storage budgets for
//! unpinned artifacts, and preserves explicitly pinned/saved artifacts forever.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anvil_projects::{
    ArtifactKind, ArtifactPurgeSummary, ArtifactRetentionPolicy, ArtifactSourceKind,
    ProjectArtifact, ProjectArtifactRetentionConfig, ProjectId, ProjectRegistry,
    infer_artifact_mime, sanitize_profile_id,
};
use chrono::Utc;
use sha2::{Digest, Sha256};

/// Canonical artifact storage & retention controller rooted at `<data_dir>/artifacts`.
#[derive(Debug, Clone)]
pub struct ProjectArtifactStore {
    root_dir: PathBuf,
    retention_config: ProjectArtifactRetentionConfig,
}

/// Parameters for storing a new artifact into a project's dedicated artifact directory.
#[derive(Debug, Clone)]
pub struct NewArtifactInput {
    pub project_id: ProjectId,
    pub title: String,
    pub caption: Option<String>,
    pub source_kind: ArtifactSourceKind,
    pub source_id: Option<String>,
    pub backing_project_id: Option<String>,
    pub work_item_id: Option<String>,
    pub requested_by_user: bool,
    pub retention_override: Option<ArtifactRetentionPolicy>,
    pub duration_ms: Option<u64>,
}

impl ProjectArtifactStore {
    pub fn new(root_dir: PathBuf, retention_config: ProjectArtifactRetentionConfig) -> Self {
        Self {
            root_dir,
            retention_config,
        }
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    pub fn retention_config(&self) -> ProjectArtifactRetentionConfig {
        self.retention_config
    }

    /// Create an isolated, writable private staging directory inside `<root>/<project_id>/.staging/<run_id>/`
    /// so Artifact Producers (e.g. Videographer) can write temporary capture scripts, Playwright
    /// buffers, extracted QA frames, and intermediate renders completely outside the client project's
    /// git repository without hitting read-only sandbox `EROFS` errors or polluting `/tmp`.
    pub async fn create_staging_dir(
        &self,
        project_id: &ProjectId,
        run_id: &str,
    ) -> std::result::Result<PathBuf, String> {
        let proj_seg = sanitize_profile_id(project_id.as_str());
        let run_seg = sanitize_profile_id(run_id);
        let dir = self.root_dir.join(proj_seg).join(".staging").join(run_seg);
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| format!("failed creating artifact staging dir '{}': {e}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
        Ok(dir)
    }

    /// Remove a temporary `.staging/<run_id>` directory after artifacts have been committed into
    /// canonical `<root>/<project_id>/art-*.<ext>` storage.
    pub async fn cleanup_staging_dir(&self, staging_dir: &Path) {
        let canon_root = std::fs::canonicalize(&self.root_dir)
            .unwrap_or_else(|_| self.root_dir.clone());
        if let Ok(canon_stage) = std::fs::canonicalize(staging_dir)
            && canon_stage.starts_with(&canon_root)
            && canon_stage
                .components()
                .any(|c| c.as_os_str() == ".staging")
        {
            let _ = tokio::fs::remove_dir_all(&canon_stage).await;
        }
    }

    /// Resolve a stored `storage_rel_path` strictly inside `self.root_dir`, rejecting any path
    /// traversal or symlink escape outside the artifact root.
    pub fn resolve_artifact_path(&self, storage_rel_path: &str) -> std::result::Result<PathBuf, String> {
        let trimmed = storage_rel_path.trim().trim_start_matches('/');
        if trimmed.is_empty() || trimmed.contains("..") {
            return Err("invalid artifact storage path".to_string());
        }
        let _ = std::fs::create_dir_all(&self.root_dir);
        let canon_root = std::fs::canonicalize(&self.root_dir)
            .unwrap_or_else(|_| self.root_dir.clone());
        let candidate = canon_root.join(trimmed);
        if candidate.exists() {
            let canon_file = std::fs::canonicalize(&candidate)
                .map_err(|e| format!("failed to resolve artifact path: {e}"))?;
            if !canon_file.starts_with(&canon_root) {
                return Err("artifact path escapes artifact storage root".to_string());
            }
            Ok(canon_file)
        } else {
            Ok(candidate)
        }
    }

    /// Copy an existing file (e.g. a screenshot, chart, or rendered MP4) into dedicated per-project
    /// artifact storage, persist metadata into `registry`, and enforce retention budgets.
    pub async fn ingest_file(
        &self,
        registry: &ProjectRegistry,
        source_path: &Path,
        mut input: NewArtifactInput,
    ) -> std::result::Result<ProjectArtifact, String> {
        let bytes = tokio::fs::read(source_path)
            .await
            .map_err(|e| format!("failed reading artifact source '{}': {e}", source_path.display()))?;
        let ext = source_path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("bin")
            .to_ascii_lowercase();
        if input.duration_ms.is_none()
            && matches!(
                ext.as_str(),
                "mp4" | "webm" | "mov" | "mkv" | "m4v" | "mp3" | "wav" | "ogg" | "m4a" | "flac"
            )
        {
            input.duration_ms = probe_media_duration_ms(source_path).await;
        }
        self.ingest_bytes(registry, &bytes, &ext, None, input).await
    }

    /// Write raw artifact bytes into dedicated per-project storage (`<root>/<project_id>/<id>.<ext>`),
    /// persist metadata into `registry`, and enforce LRU budgets on unpinned entries.
    pub async fn ingest_bytes(
        &self,
        registry: &ProjectRegistry,
        bytes: &[u8],
        ext_raw: &str,
        mime_override: Option<&str>,
        input: NewArtifactInput,
    ) -> std::result::Result<ProjectArtifact, String> {
        if bytes.is_empty() {
            return Err("cannot store empty artifact".to_string());
        }
        let ext = sanitize_ext(ext_raw);
        let mime_type = mime_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| infer_artifact_mime(&ext))
            .to_string();
        let kind = ArtifactKind::from_extension_and_mime(&ext, &mime_type);
        let proj_seg = sanitize_profile_id(input.project_id.as_str());
        let proj_dir = self.root_dir.join(&proj_seg);
        tokio::fs::create_dir_all(&proj_dir)
            .await
            .map_err(|e| format!("failed creating project artifact dir: {e}"))?;

        let id = ProjectArtifact::generate_id();
        let rel_path = format!("{proj_seg}/{id}.{ext}");
        let abs_path = proj_dir.join(format!("{id}.{ext}"));
        tokio::fs::write(&abs_path, bytes)
            .await
            .map_err(|e| format!("failed writing artifact file: {e}"))?;

        let mut hasher = Sha256::new();
        hasher.update(bytes);
        let sha256: String = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();

        let now = Utc::now();
        let retention = input.retention_override.unwrap_or_else(|| {
            if input.requested_by_user {
                ArtifactRetentionPolicy::Retained {
                    ttl_secs: self.retention_config.default_retained_ttl_secs,
                }
            } else {
                ArtifactRetentionPolicy::Ephemeral {
                    ttl_secs: self.retention_config.default_ephemeral_ttl_secs,
                }
            }
        });
        let expires_at = retention.compute_expires_at(now);

        let artifact = ProjectArtifact {
            id,
            project_id: input.project_id.clone(),
            title: {
                let t = input.title.trim();
                if t.is_empty() {
                    format!("Artifact ({})", kind.as_str())
                } else {
                    t.to_string()
                }
            },
            caption: input
                .caption
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            kind,
            mime_type,
            storage_rel_path: rel_path,
            size_bytes: bytes.len() as u64,
            sha256: Some(sha256),
            width: None,
            height: None,
            duration_ms: input.duration_ms,
            source_kind: input.source_kind,
            source_id: input.source_id,
            backing_project_id: input
                .backing_project_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            work_item_id: input.work_item_id,
            requested_by_user: input.requested_by_user,
            retention,
            expires_at,
            purged_at: None,
            created_at: now,
            updated_at: now,
        };

        let saved = registry
            .upsert_artifact(artifact)
            .await
            .map_err(|e| format!("failed persisting artifact metadata: {e}"))?;

        // Run a fast per-project retention/quota check in the background so storage never balloons.
        let _ = self
            .purge_expired_and_over_quota(registry, Some(&input.project_id))
            .await;

        Ok(saved)
    }

    /// Update retention policy (`pinned`, `retained`, or `ephemeral`) on an existing artifact.
    pub async fn set_retention(
        &self,
        registry: &ProjectRegistry,
        project_id: &ProjectId,
        artifact_id: &str,
        policy: ArtifactRetentionPolicy,
    ) -> std::result::Result<ProjectArtifact, String> {
        let Some(mut art) = registry
            .get_artifact(project_id, artifact_id)
            .await
            .map_err(|e| e.to_string())?
        else {
            return Err(format!("artifact `{artifact_id}` not found on `{project_id}`"));
        };
        if art.is_purged() {
            return Err(format!("artifact `{artifact_id}` has already been purged"));
        }
        let now = Utc::now();
        art.retention = policy;
        art.expires_at = policy.compute_expires_at(now);
        art.updated_at = now;
        registry.upsert_artifact(art).await.map_err(|e| e.to_string())
    }

    /// Delete one artifact file from disk and remove its DB metadata row.
    pub async fn delete_artifact(
        &self,
        registry: &ProjectRegistry,
        project_id: &ProjectId,
        artifact_id: &str,
    ) -> std::result::Result<bool, String> {
        if let Ok(Some(art)) = registry.get_artifact(project_id, artifact_id).await
            && let Ok(abs) = self.resolve_artifact_path(&art.storage_rel_path)
        {
            let _ = tokio::fs::remove_file(&abs).await;
        }
        registry
            .delete_artifact(project_id, artifact_id)
            .await
            .map_err(|e| e.to_string())
    }

    /// Sweep expired unpinned artifacts AND LRU-evict oldest unpinned artifacts (ephemeral first,
    /// then retained) whenever a project exceeds `max_bytes_per_project` or
    /// `max_unpinned_items_per_project`. **Pinned artifacts are NEVER purged.**
    pub async fn purge_expired_and_over_quota(
        &self,
        registry: &ProjectRegistry,
        project_id: Option<&ProjectId>,
    ) -> ArtifactPurgeSummary {
        let now = Utc::now();
        let all = registry
            .list_artifacts(project_id, false, 0)
            .await
            .unwrap_or_default();

        let mut summary = ArtifactPurgeSummary::default();
        let mut live_by_project: HashMap<ProjectId, Vec<ProjectArtifact>> = HashMap::new();

        for mut art in all {
            if art.retention.is_pinned() {
                summary.pinned_preserved += 1;
                continue;
            }
            if art.is_expired_at(now) {
                if let Ok(abs) = self.resolve_artifact_path(&art.storage_rel_path) {
                    let _ = tokio::fs::remove_file(&abs).await;
                }
                summary.purged_expired += 1;
                summary.bytes_reclaimed += art.size_bytes;
                art.purged_at = Some(now);
                art.updated_at = now;
                let _ = registry.upsert_artifact(art).await;
            } else {
                live_by_project
                    .entry(art.project_id.clone())
                    .or_default()
                    .push(art);
            }
        }

        // Enforce per-project unpinned storage bytes & count caps (evict Ephemeral oldest first,
        // then Retained oldest first).
        for (_pid, mut unpinned) in live_by_project {
            let mut total_bytes: u64 = unpinned.iter().map(|a| a.size_bytes).sum();
            let max_bytes = self.retention_config.max_bytes_per_project;
            let max_items = self.retention_config.max_unpinned_items_per_project;
            if total_bytes <= max_bytes && unpinned.len() <= max_items {
                continue;
            }
            // Sort eviction candidates: Ephemeral before Retained, oldest created_at first.
            unpinned.sort_by(|a, b| {
                let tier = |p: ArtifactRetentionPolicy| match p {
                    ArtifactRetentionPolicy::Ephemeral { .. } => 0u8,
                    ArtifactRetentionPolicy::Retained { .. } => 1u8,
                    ArtifactRetentionPolicy::Pinned => 2u8,
                };
                tier(a.retention)
                    .cmp(&tier(b.retention))
                    .then_with(|| a.created_at.cmp(&b.created_at))
            });
            let mut remaining_count = unpinned.len();
            for mut victim in unpinned {
                if total_bytes <= max_bytes && remaining_count <= max_items {
                    break;
                }
                if let Ok(abs) = self.resolve_artifact_path(&victim.storage_rel_path) {
                    let _ = tokio::fs::remove_file(&abs).await;
                }
                total_bytes = total_bytes.saturating_sub(victim.size_bytes);
                remaining_count = remaining_count.saturating_sub(1);
                summary.purged_over_quota += 1;
                summary.bytes_reclaimed += victim.size_bytes;
                victim.purged_at = Some(now);
                victim.updated_at = now;
                let _ = registry.upsert_artifact(victim).await;
            }
        }

        summary
    }
}

/// Stitch a sequence of Human Trier screenshots into a browser-playable H.264 MP4 walkthrough video
/// (`yuv420p`, `+faststart`, 1.5s per frame) using system `ffmpeg` when available.
/// Returns `Some((mp4_bytes, duration_ms))` on success, or `None` if fewer than 2 frames or `ffmpeg` is absent.
pub async fn stitch_screenshots_to_mp4(screenshots: &[PathBuf]) -> Option<(Vec<u8>, u64)> {
    let valid: Vec<&PathBuf> = screenshots.iter().filter(|p| p.is_file()).collect();
    if valid.len() < 2 {
        return None;
    }
    let ffmpeg_bin = find_ffmpeg()?;
    let tmp_dir = std::env::temp_dir().join(format!(
        "anvil-trier-vid-{}",
        uuid::Uuid::new_v4().simple()
    ));
    tokio::fs::create_dir_all(&tmp_dir).await.ok()?;

    // Build an ffmpeg concat demuxer playlist (1.5s per frame so every step reads clearly).
    let mut playlist = String::new();
    for path in &valid {
        let escaped = path.to_string_lossy().replace('\'', "'\\''");
        playlist.push_str(&format!("file '{escaped}'\nduration 1.5\n"));
    }
    if let Some(last) = valid.last() {
        let escaped = last.to_string_lossy().replace('\'', "'\\''");
        playlist.push_str(&format!("file '{escaped}'\n"));
    }
    let list_path = tmp_dir.join("frames.txt");
    let out_mp4 = tmp_dir.join("walkthrough.mp4");
    tokio::fs::write(&list_path, playlist).await.ok()?;

    let status = tokio::process::Command::new(&ffmpeg_bin)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "concat",
            "-safe",
            "0",
            "-i",
        ])
        .arg(&list_path)
        .args([
            "-vf",
            "scale=trunc(iw/2)*2:trunc(ih/2)*2,fps=10",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "26",
            "-pix_fmt",
            "yuv420p",
            "-movflags",
            "+faststart",
        ])
        .arg(&out_mp4)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await
        .ok()?;

    let bytes = if status.success() {
        tokio::fs::read(&out_mp4).await.ok().filter(|b| !b.is_empty())
    } else {
        None
    };
    let _ = tokio::fs::remove_dir_all(&tmp_dir).await;
    let duration_ms = (valid.len() as u64) * 1500;
    bytes.map(|b| (b, duration_ms))
}

/// Probe media file duration in milliseconds via `ffprobe` when available.
pub async fn probe_media_duration_ms(path: &Path) -> Option<u64> {
    let ffprobe_bin = find_binary("ffprobe")?;
    let out = tokio::process::Command::new(&ffprobe_bin)
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
        ])
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let secs: f64 = text.trim().parse().ok()?;
    if secs.is_finite() && secs > 0.0 {
        Some((secs * 1000.0).round() as u64)
    } else {
        None
    }
}

pub(crate) fn find_ffmpeg() -> Option<PathBuf> {
    find_binary("ffmpeg")
}

pub(crate) fn find_binary(name: &str) -> Option<PathBuf> {
    for dir in ["/usr/bin", "/usr/local/bin", "/opt/homebrew/bin"] {
        let p = PathBuf::from(dir).join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|dir| dir.join(name))
            .find(|p| p.is_file())
    })
}

fn sanitize_ext(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(10)
        .collect();
    if cleaned.is_empty() {
        "bin".to_string()
    } else {
        cleaned
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anvil_projects::{InMemoryKnowledgeBase, InMemoryProjectStore, NoopGitLogReader, Project};
    use std::sync::Arc;

    #[tokio::test]
    async fn artifact_storage_enforces_ephemeral_expiry_lru_quota_and_protects_pinned() {
        let tmp = std::env::temp_dir().join(format!(
            "anvil-artifact-store-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let registry = ProjectRegistry::new(
            Arc::new(InMemoryProjectStore::new()),
            Arc::new(InMemoryKnowledgeBase::new()),
            Arc::new(NoopGitLogReader),
        );
        let pid = ProjectId::new("world-economy");
        registry
            .register_project(Project::new(pid.clone(), "World Economy"))
            .await
            .unwrap();

        // Tiny 200-byte budget so LRU eviction triggers deterministically while preserving Pinned!
        let store = ProjectArtifactStore::new(
            tmp.clone(),
            ProjectArtifactRetentionConfig {
                default_ephemeral_ttl_secs: 3600,
                default_retained_ttl_secs: 86_400,
                max_bytes_per_project: 200,
                max_unpinned_items_per_project: 10,
            },
        );

        // 1. Store an automatic ephemeral artifact and explicitly PIN it -> must survive everything!
        let pinned_art = store
            .ingest_bytes(
                &registry,
                &vec![1u8; 150],
                "png",
                None,
                NewArtifactInput {
                    project_id: pid.clone(),
                    title: "Saved Globe Shot".into(),
                    caption: Some("User pinned this".into()),
                    source_kind: ArtifactSourceKind::HumanTrier,
                    source_id: Some("trier-1".into()),
                    backing_project_id: None,
                    work_item_id: None,
                    requested_by_user: false,
                    retention_override: None,
                    duration_ms: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(pinned_art.retention.policy_name(), "ephemeral");
        let pinned_art = store
            .set_retention(&registry, &pid, &pinned_art.id, ArtifactRetentionPolicy::Pinned)
            .await
            .unwrap();
        assert!(pinned_art.retention.is_pinned());
        assert!(pinned_art.expires_at.is_none());

        // 2. Store two unpinned ephemeral artifacts exceeding the 200-byte unpinned budget:
        //    the oldest ephemeral artifact gets evicted while the newest & pinned remain!
        let old_eph = store
            .ingest_bytes(
                &registry,
                &vec![2u8; 130],
                "png",
                None,
                NewArtifactInput {
                    project_id: pid.clone(),
                    title: "Old Ephemeral Shot".into(),
                    caption: None,
                    source_kind: ArtifactSourceKind::HumanTrier,
                    source_id: Some("trier-2".into()),
                    backing_project_id: None,
                    work_item_id: None,
                    requested_by_user: false,
                    retention_override: None,
                    duration_ms: None,
                },
            )
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        let new_req = store
            .ingest_bytes(
                &registry,
                &vec![3u8; 130],
                "mp4",
                None,
                NewArtifactInput {
                    project_id: pid.clone(),
                    title: "Requested Walkthrough Video".into(),
                    caption: None,
                    source_kind: ArtifactSourceKind::ProjectManager,
                    source_id: None,
                    backing_project_id: None,
                    work_item_id: None,
                    requested_by_user: true,
                    retention_override: None,
                    duration_ms: Some(4500),
                },
            )
            .await
            .unwrap();
        assert_eq!(new_req.kind, ArtifactKind::Video);
        assert_eq!(new_req.retention.policy_name(), "retained");

        // Old ephemeral artifact was LRU-evicted from disk & marked purged; pinned & requested remain live!
        let old_reloaded = registry.get_artifact(&pid, &old_eph.id).await.unwrap().unwrap();
        assert!(old_reloaded.is_purged(), "oldest unpinned ephemeral must be evicted");
        assert!(!store.resolve_artifact_path(&old_eph.storage_rel_path).unwrap().exists());

        let live = registry.list_artifacts(Some(&pid), false, 50).await.unwrap();
        let live_ids: Vec<&str> = live.iter().map(|a| a.id.as_str()).collect();
        assert!(live_ids.contains(&pinned_art.id.as_str()));
        assert!(live_ids.contains(&new_req.id.as_str()));
        assert!(!live_ids.contains(&old_eph.id.as_str()));

        // 3. Force-expire `new_req` and verify purge reclaims it while STILL keeping `pinned_art`!
        let mut expired = new_req.clone();
        expired.expires_at = Some(Utc::now() - chrono::Duration::seconds(5));
        registry.upsert_artifact(expired).await.unwrap();
        let summary = store.purge_expired_and_over_quota(&registry, Some(&pid)).await;
        assert_eq!(summary.purged_expired, 1);
        assert_eq!(summary.pinned_preserved, 1);
        assert!(store.resolve_artifact_path(&pinned_art.storage_rel_path).unwrap().is_file());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
