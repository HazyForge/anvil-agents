//! Dedicated per-project Artifact Storage (`<data_dir>/artifacts/<project_id>/...`),
//! ffmpeg MP4 session-recording stitcher, and retention/LRU auto-purge engine.
//!
//! Keeps project-associated media (images, videos, audio, documents) completely isolated from
//! project git repositories, enforces automatic expiration + per-project storage budgets for
//! unpinned artifacts, and preserves explicitly pinned/saved artifacts forever.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use anvil_projects::{
    ArtifactKind, ArtifactPurgeSummary, ArtifactRetentionPolicy, ArtifactSourceKind,
    ProjectArtifact, ProjectArtifactRetentionConfig, ProjectId, ProjectRegistry,
    infer_artifact_mime, sanitize_profile_id,
};
use chrono::Utc;
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;

/// Maximum single-file artifact ingest size (128 MiB) enforced via pre-read metadata + `take()`.
pub const DEFAULT_MAX_ARTIFACT_INGEST_BYTES: u64 = 128 * 1024 * 1024;

/// Canonical artifact storage & retention controller rooted at `<data_dir>/artifacts`.
#[derive(Debug, Clone)]
pub struct ProjectArtifactStore {
    root_dir: PathBuf,
    retention_config: ProjectArtifactRetentionConfig,
    max_ingest_bytes: u64,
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
            max_ingest_bytes: DEFAULT_MAX_ARTIFACT_INGEST_BYTES,
        }
    }

    pub fn with_max_ingest_bytes(mut self, max_bytes: u64) -> Self {
        self.max_ingest_bytes = max_bytes.max(1);
        self
    }

    pub fn max_ingest_bytes(&self) -> u64 {
        self.max_ingest_bytes
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    pub fn project_staging_root(&self, project_id: &ProjectId) -> PathBuf {
        let proj_seg = sanitize_profile_id(project_id.as_str());
        self.root_dir.join(proj_seg).join(".staging")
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
    /// traversal, non-normal component, or symlink escape outside the artifact root (`L2`).
    pub fn resolve_artifact_path(&self, storage_rel_path: &str) -> std::result::Result<PathBuf, String> {
        let trimmed = storage_rel_path.trim();
        if trimmed.is_empty()
            || trimmed.starts_with('/')
            || trimmed.starts_with('\\')
            || trimmed.contains('\\')
            || trimmed.contains('\0')
        {
            return Err("invalid artifact storage path".to_string());
        }
        // Reject empty segments (`//`), `.`, and `..` before `Path::components()` (which
        // normalizes away interior `.` segments).
        if trimmed
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
        {
            return Err("invalid artifact storage path segment".to_string());
        }
        let mut clean_rel = PathBuf::new();
        for comp in Path::new(trimmed).components() {
            match comp {
                Component::Normal(seg) => clean_rel.push(seg),
                _ => return Err("invalid artifact storage path component".to_string()),
            }
        }
        if clean_rel.as_os_str().is_empty() {
            return Err("invalid artifact storage path".to_string());
        }
        let _ = std::fs::create_dir_all(&self.root_dir);
        let canon_root = std::fs::canonicalize(&self.root_dir)
            .map_err(|e| format!("failed to canonicalize artifact storage root: {e}"))?;

        // Inspect each path component with `symlink_metadata()` to reject existing & dangling symlinks.
        let mut cur = canon_root.clone();
        for comp in clean_rel.components() {
            if let Component::Normal(seg) = comp {
                cur.push(seg);
                match std::fs::symlink_metadata(&cur) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            return Err("artifact path cannot traverse or reference symlinks".to_string());
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => {
                        return Err(format!("failed inspecting artifact path: {err}"));
                    }
                }
            }
        }

        if std::fs::symlink_metadata(&cur).is_ok() {
            let canon_file = std::fs::canonicalize(&cur)
                .map_err(|e| format!("failed to resolve artifact path: {e}"))?;
            if !canon_file.starts_with(&canon_root) {
                return Err("artifact path escapes artifact storage root".to_string());
            }
            Ok(canon_file)
        } else {
            Ok(cur)
        }
    }

    /// True if `rel` (relative to a project workspace or staging root) traverses a dotfile/dotdir
    /// (`.env*`, `.git/config`, `.ssh/*`, etc.) or points at a secret/private-key file (`M3`).
    fn is_blocked_secret_source_path(rel: &Path) -> bool {
        for comp in rel.components() {
            if let Component::Normal(seg) = comp {
                let lower = seg.to_string_lossy().to_ascii_lowercase();
                if lower.starts_with('.') {
                    return true;
                }
            }
        }
        let fname = rel
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if fname.is_empty() {
            return true;
        }
        fname == ".env"
            || fname.starts_with(".env.")
            || fname.ends_with(".pem")
            || fname.ends_with(".key")
            || fname.ends_with(".p8")
            || fname.ends_with(".p12")
            || fname.ends_with(".pfx")
            || fname.ends_with(".jks")
            || fname.ends_with(".keystore")
            || fname.ends_with(".kdbx")
            || matches!(
                fname.as_str(),
                "id_rsa"
                    | "id_ed25519"
                    | "id_ecdsa"
                    | "id_dsa"
                    | "credentials"
                    | "credentials.json"
                    | "master.key"
                    | "shadow"
            )
            || fname.contains("private_key")
            || fname.contains("private-key")
    }

    /// Validate that `source_path` resolves to a canonical regular file strictly inside at least
    /// one canonical directory in `allowed_roots` (`C4`) and is not a dotfile or secret/key file (`M3`).
    pub fn validate_source_path_in_roots(
        source_path: &Path,
        allowed_roots: &[PathBuf],
    ) -> std::result::Result<PathBuf, String> {
        let canon_source = std::fs::canonicalize(source_path).map_err(|e| {
            format!(
                "artifact source path '{}' cannot be resolved: {e}",
                source_path.display()
            )
        })?;
        let meta = std::fs::metadata(&canon_source).map_err(|e| {
            format!(
                "artifact source path '{}' metadata unavailable: {e}",
                source_path.display()
            )
        })?;
        if !meta.is_file() {
            return Err(format!(
                "artifact source path '{}' must be a regular file",
                source_path.display()
            ));
        }
        let matched_rel = allowed_roots.iter().find_map(|root| {
            let cr = std::fs::canonicalize(root).ok()?;
            canon_source.strip_prefix(&cr).ok().map(Path::to_path_buf)
        });
        let Some(rel) = matched_rel else {
            return Err(format!(
                "artifact source path '{}' is outside the project's bound workspace and staging roots",
                source_path.display()
            ));
        };
        if Self::is_blocked_secret_source_path(&rel) {
            return Err(format!(
                "artifact source path '{}' blocked by dotfile/secret filter",
                source_path.display()
            ));
        }
        Ok(canon_source)
    }

    /// Copy an existing file strictly within `allowed_roots` into dedicated per-project artifact
    /// storage, enforcing regular-file checks, containment, and strict byte caps (`C4`).
    pub async fn ingest_file_from_allowed_roots(
        &self,
        registry: &ProjectRegistry,
        source_path: &Path,
        allowed_roots: &[PathBuf],
        input: NewArtifactInput,
    ) -> std::result::Result<ProjectArtifact, String> {
        let canon_source = Self::validate_source_path_in_roots(source_path, allowed_roots)?;
        self.ingest_file(registry, &canon_source, input).await
    }

    /// Copy an existing file (e.g. a screenshot, chart, or rendered MP4) into dedicated per-project
    /// artifact storage, persist metadata into `registry`, and enforce regular-file + size caps (`C4`).
    pub async fn ingest_file(
        &self,
        registry: &ProjectRegistry,
        source_path: &Path,
        mut input: NewArtifactInput,
    ) -> std::result::Result<ProjectArtifact, String> {
        let canon_source = tokio::fs::canonicalize(source_path).await.map_err(|e| {
            format!(
                "failed resolving artifact source '{}': {e}",
                source_path.display()
            )
        })?;
        let meta = tokio::fs::metadata(&canon_source).await.map_err(|e| {
            format!(
                "failed inspecting artifact source '{}': {e}",
                source_path.display()
            )
        })?;
        if !meta.is_file() {
            return Err(format!(
                "artifact source '{}' must be a regular file",
                source_path.display()
            ));
        }
        let max_bytes = self.max_ingest_bytes;
        if meta.len() > max_bytes {
            return Err(format!(
                "artifact source '{}' ({} bytes) exceeds maximum allowed size ({} bytes)",
                source_path.display(),
                meta.len(),
                max_bytes
            ));
        }
        let file = tokio::fs::File::open(&canon_source).await.map_err(|e| {
            format!(
                "failed opening artifact source '{}': {e}",
                source_path.display()
            )
        })?;
        let mut bytes = Vec::with_capacity((meta.len() as usize).min(1024 * 1024));
        file.take(max_bytes.saturating_add(1))
            .read_to_end(&mut bytes)
            .await
            .map_err(|e| {
                format!(
                    "failed reading artifact source '{}': {e}",
                    source_path.display()
                )
            })?;
        if (bytes.len() as u64) > max_bytes {
            return Err(format!(
                "artifact source '{}' exceeds maximum allowed size ({} bytes)",
                source_path.display(),
                max_bytes
            ));
        }
        let ext = canon_source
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
            input.duration_ms = probe_media_duration_ms(&canon_source).await;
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
        let bytes_owned = bytes.to_vec();
        let abs_clone = abs_path.clone();
        tokio::task::spawn_blocking(move || {
            anvil_protocol::atomic_write_file(&abs_clone, &bytes_owned)
        })
        .await
        .map_err(|e| format!("artifact write worker failed: {e}"))?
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
            viewed_at: None,
            last_viewed_at: None,
            view_count: 0,
            created_at: now,
            updated_at: now,
        };

        let saved = match registry.upsert_artifact(artifact).await {
            Ok(saved) => saved,
            Err(e) => {
                // M6: Remove the newly written file if persisting DB metadata fails so no orphan leaks.
                let _ = tokio::fs::remove_file(&abs_path).await;
                return Err(format!("failed persisting artifact metadata: {e}"));
            }
        };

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

    /// Delete one artifact DB metadata row first and then remove its file from disk (`M6`).
    pub async fn delete_artifact(
        &self,
        registry: &ProjectRegistry,
        project_id: &ProjectId,
        artifact_id: &str,
    ) -> std::result::Result<bool, String> {
        let abs_path = registry
            .get_artifact(project_id, artifact_id)
            .await
            .ok()
            .flatten()
            .and_then(|art| self.resolve_artifact_path(&art.storage_rel_path).ok());
        let deleted = registry
            .delete_artifact(project_id, artifact_id)
            .await
            .map_err(|e| e.to_string())?;
        if deleted && let Some(abs) = abs_path {
            let _ = tokio::fs::remove_file(&abs).await;
        }
        Ok(deleted)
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
                let abs_opt = self.resolve_artifact_path(&art.storage_rel_path).ok();
                art.purged_at = Some(now);
                art.updated_at = now;
                if registry.upsert_artifact(art.clone()).await.is_ok() {
                    if let Some(abs) = abs_opt {
                        let _ = tokio::fs::remove_file(&abs).await;
                    }
                    summary.purged_expired += 1;
                    summary.bytes_reclaimed += art.size_bytes;
                }
            } else {
                live_by_project
                    .entry(art.project_id.clone())
                    .or_default()
                    .push(art);
            }
        }

        // Enforce per-project unpinned storage bytes & count caps:
        // Evict already-viewed/reviewed unpinned artifacts BEFORE unreviewed ones (so unreviewed
        // deliverables are preserved as long as possible), and within each group evict Ephemeral
        // before Retained, oldest viewed/created first. Pinned/archived artifacts are NEVER purged.
        for (_pid, mut unpinned) in live_by_project {
            let mut total_bytes: u64 = unpinned.iter().map(|a| a.size_bytes).sum();
            let max_bytes = self.retention_config.max_bytes_per_project;
            let max_items = self.retention_config.max_unpinned_items_per_project;
            if total_bytes <= max_bytes && unpinned.len() <= max_items {
                continue;
            }
            unpinned.sort_by(|a, b| {
                let viewed_rank = |art: &ProjectArtifact| if art.is_viewed() { 0u8 } else { 1u8 };
                let tier = |p: ArtifactRetentionPolicy| match p {
                    ArtifactRetentionPolicy::Ephemeral { .. } => 0u8,
                    ArtifactRetentionPolicy::Retained { .. } => 1u8,
                    ArtifactRetentionPolicy::Pinned => 2u8,
                };
                viewed_rank(a)
                    .cmp(&viewed_rank(b))
                    .then_with(|| tier(a.retention).cmp(&tier(b.retention)))
                    .then_with(|| {
                        a.viewed_at
                            .unwrap_or(a.created_at)
                            .cmp(&b.viewed_at.unwrap_or(b.created_at))
                    })
                    .then_with(|| a.created_at.cmp(&b.created_at))
            });
            let mut remaining_count = unpinned.len();
            for mut victim in unpinned {
                if total_bytes <= max_bytes && remaining_count <= max_items {
                    break;
                }
                let abs_opt = self.resolve_artifact_path(&victim.storage_rel_path).ok();
                let victim_bytes = victim.size_bytes;
                victim.purged_at = Some(now);
                victim.updated_at = now;
                if registry.upsert_artifact(victim).await.is_ok() {
                    if let Some(abs) = abs_opt {
                        let _ = tokio::fs::remove_file(&abs).await;
                    }
                    total_bytes = total_bytes.saturating_sub(victim_bytes);
                    remaining_count = remaining_count.saturating_sub(1);
                    summary.purged_over_quota += 1;
                    summary.bytes_reclaimed += victim_bytes;
                }
            }
        }

        // H4: Delete aged purged artifact tombstone rows (>30d old) so `project_artifacts` stays bounded.
        let _ = registry
            .prune_purged_artifacts(now - chrono::Duration::days(30))
            .await;

        summary
    }

    /// Remove stale `.staging/<run_id>` directories and leftover `.tmp` files older than `max_age`
    /// under `<root_dir>/<project_id>/` (`M6`, `M7`).
    pub fn cleanup_stale_staging_and_temps(&self, max_age: std::time::Duration) -> usize {
        let mut removed = 0usize;
        let Ok(proj_entries) = std::fs::read_dir(&self.root_dir) else {
            return 0;
        };
        let now = std::time::SystemTime::now();
        for proj_entry in proj_entries.flatten() {
            let proj_path = proj_entry.path();
            if !proj_path.is_dir() {
                continue;
            }
            // Remove leftover atomic-write temp files older than `max_age`.
            if let Ok(files) = std::fs::read_dir(&proj_path) {
                for f in files.flatten() {
                    let p = f.path();
                    let fname = f.file_name();
                    let name = fname.to_string_lossy();
                    if name.starts_with('.') && name.ends_with(".tmp") && p.is_file() {
                        let old = f
                            .metadata()
                            .ok()
                            .and_then(|m| m.modified().ok())
                            .and_then(|t| now.duration_since(t).ok())
                            .is_some_and(|age| age >= max_age);
                        if old && std::fs::remove_file(&p).is_ok() {
                            removed += 1;
                        }
                    }
                }
            }
            // Remove orphaned `.staging/<run_id>` directories older than `max_age`.
            let staging_dir = proj_path.join(".staging");
            if let Ok(runs) = std::fs::read_dir(&staging_dir) {
                for run_entry in runs.flatten() {
                    let run_path = run_entry.path();
                    let old = run_entry
                        .metadata()
                        .ok()
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| now.duration_since(t).ok())
                        .is_some_and(|age| age >= max_age);
                    if old {
                        let ok = if run_path.is_dir() {
                            std::fs::remove_dir_all(&run_path).is_ok()
                        } else {
                            std::fs::remove_file(&run_path).is_ok()
                        };
                        if ok {
                            removed += 1;
                        }
                    }
                }
            }
        }
        removed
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
    struct TempDirCleanup(PathBuf);
    impl Drop for TempDirCleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _tmp_guard = TempDirCleanup(tmp_dir.clone());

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

    let mut ffmpeg_cmd = tokio::process::Command::new(&ffmpeg_bin);
    ffmpeg_cmd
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
        .arg(&out_mp4);
    let out = crate::process_util::run_bounded_command_capture(
        &mut ffmpeg_cmd,
        "ffmpeg walkthrough stitch",
        std::time::Duration::from_secs(120),
        32 * 1024,
        None,
    )
    .await
    .ok()?;

    let bytes = if out.success {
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
    let mut cmd = tokio::process::Command::new(&ffprobe_bin);
    cmd.args([
        "-v",
        "error",
        "-show_entries",
        "format=duration",
        "-of",
        "default=noprint_wrappers=1:nokey=1",
    ])
    .arg(path);
    let out = crate::process_util::run_bounded_command_capture(
        &mut cmd,
        "ffprobe duration",
        std::time::Duration::from_secs(15),
        16 * 1024,
        None,
    )
    .await
    .ok()?;
    if !out.success {
        return None;
    }
    let secs: f64 = out.stdout.trim().parse().ok()?;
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

    #[tokio::test]
    async fn artifact_quota_eviction_reclaims_viewed_before_unviewed_and_preserves_pinned() {
        let tmp = std::env::temp_dir().join(format!(
            "anvil-artifact-viewed-evict-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let registry = ProjectRegistry::new(
            std::sync::Arc::new(anvil_projects::InMemoryProjectStore::new()),
            std::sync::Arc::new(anvil_projects::InMemoryKnowledgeBase::new()),
            std::sync::Arc::new(anvil_projects::NoopGitLogReader),
        );
        let pid = ProjectId::new("client-dashboard");
        registry
            .register_project(anvil_projects::Project::new(pid.clone(), "Client Dashboard"))
            .await
            .unwrap();

        let store = ProjectArtifactStore::new(
            tmp.clone(),
            ProjectArtifactRetentionConfig {
                default_ephemeral_ttl_secs: 3600,
                default_retained_ttl_secs: 86_400,
                max_bytes_per_project: 220,
                max_unpinned_items_per_project: 2,
            },
        );

        let mk = |title: &str, requested: bool| NewArtifactInput {
            project_id: pid.clone(),
            title: title.into(),
            caption: None,
            source_kind: ArtifactSourceKind::ArtifactProducer,
            source_id: Some("videographer".into()),
            backing_project_id: None,
            work_item_id: None,
            requested_by_user: requested,
            retention_override: None,
            duration_ms: None,
        };

        // Older unreviewed artifact
        let unviewed_old = store
            .ingest_bytes(&registry, &vec![1u8; 100], "mp4", None, mk("Unreviewed Older", false))
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        // Newer artifact that operator opened/viewed (not pinned/archived)
        let viewed_newer = store
            .ingest_bytes(&registry, &vec![2u8; 100], "mp4", None, mk("Reviewed Newer", true))
            .await
            .unwrap();
        registry
            .mark_artifact_viewed(&pid, &viewed_newer.id)
            .await
            .unwrap()
            .expect("viewed");
        // Viewed AND pinned/archived artifact must NEVER be purged.
        let viewed_pinned = store
            .ingest_bytes(&registry, &vec![3u8; 100], "mp4", None, mk("Archived Walkthrough", true))
            .await
            .unwrap();
        store
            .set_retention(&registry, &pid, &viewed_pinned.id, ArtifactRetentionPolicy::Pinned)
            .await
            .unwrap();
        registry
            .mark_artifact_viewed(&pid, &viewed_pinned.id)
            .await
            .unwrap()
            .expect("viewed pinned");

        // Adding a third unpinned artifact pushes unpinned size to 300 > 220:
        // `viewed_newer` (reviewed, unpinned) must be evicted BEFORE `unviewed_old` (older, unreviewed).
        let newest_unviewed = store
            .ingest_bytes(&registry, &vec![4u8; 100], "mp4", None, mk("Unreviewed Newest", false))
            .await
            .unwrap();

        let viewed_after = registry.get_artifact(&pid, &viewed_newer.id).await.unwrap().unwrap();
        let unviewed_old_after = registry.get_artifact(&pid, &unviewed_old.id).await.unwrap().unwrap();
        let newest_after = registry.get_artifact(&pid, &newest_unviewed.id).await.unwrap().unwrap();
        let pinned_after = registry.get_artifact(&pid, &viewed_pinned.id).await.unwrap().unwrap();

        assert!(viewed_after.is_purged(), "reviewed unpinned artifact should be reclaimed first");
        assert!(!unviewed_old_after.is_purged(), "older unreviewed artifact must be preserved over reviewed one");
        assert!(!newest_after.is_purged(), "newest unreviewed artifact must remain live");
        assert!(!pinned_after.is_purged(), "pinned/archived artifact must NEVER be purged even after viewing");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn artifact_ingest_enforces_root_jail_size_cap_and_path_component_safety() {
        let tmp = std::env::temp_dir().join(format!(
            "anvil-artifact-sec-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let ws = tmp.join("ws");
        let outside = tmp.join("outside");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let store_dir = tmp.join("artifacts");
        let registry = ProjectRegistry::new(
            Arc::new(InMemoryProjectStore::new()),
            Arc::new(InMemoryKnowledgeBase::new()),
            Arc::new(NoopGitLogReader),
        );
        let pid = ProjectId::new("sec-app");
        registry
            .register_project(anvil_projects::Project::new(pid.clone(), "Sec App"))
            .await
            .unwrap();

        let store = ProjectArtifactStore::new(
            store_dir.clone(),
            ProjectArtifactRetentionConfig::default(),
        )
        .with_max_ingest_bytes(64);

        let inside_ok = ws.join("shot.png");
        std::fs::write(&inside_ok, vec![0x89u8; 32]).unwrap();
        let inside_big = ws.join("huge.png");
        std::fs::write(&inside_big, vec![0x89u8; 128]).unwrap();
        let outside_secret = outside.join("secret.txt");
        std::fs::write(&outside_secret, b"TOP_SECRET").unwrap();

        let mk_input = || NewArtifactInput {
            project_id: pid.clone(),
            title: "Test".into(),
            caption: None,
            source_kind: ArtifactSourceKind::Operator,
            source_id: None,
            backing_project_id: None,
            work_item_id: None,
            requested_by_user: false,
            retention_override: None,
            duration_ms: None,
        };

        // 1. Inside allowed root & under byte cap succeeds.
        let ok = store
            .ingest_file_from_allowed_roots(&registry, &inside_ok, std::slice::from_ref(&ws), mk_input())
            .await
            .expect("valid in-workspace artifact should ingest");
        assert_eq!(ok.size_bytes, 32);

        // 2. Outside allowed root rejected (C4).
        let out_err = store
            .ingest_file_from_allowed_roots(
                &registry,
                &outside_secret,
                std::slice::from_ref(&ws),
                mk_input(),
            )
            .await
            .unwrap_err();
        assert!(out_err.contains("outside"), "got {out_err}");

        // 3. Oversized file rejected via metadata + take() cap (C4).
        let big_err = store
            .ingest_file_from_allowed_roots(&registry, &inside_big, std::slice::from_ref(&ws), mk_input())
            .await
            .unwrap_err();
        assert!(big_err.contains("exceeds maximum allowed size"), "got {big_err}");

        // 4. Directory / non-regular path rejected (C4).
        let dir_err = store
            .ingest_file_from_allowed_roots(&registry, &ws, std::slice::from_ref(&ws), mk_input())
            .await
            .unwrap_err();
        assert!(dir_err.contains("regular file"), "got {dir_err}");

        // 5. L2: `resolve_artifact_path` rejects leading slash, `..`, `.`, backslash, and symlinks.
        assert!(store.resolve_artifact_path("/etc/passwd").is_err());
        assert!(store.resolve_artifact_path("../escape.png").is_err());
        assert!(store.resolve_artifact_path("sec-app/./shot.png").is_err());
        assert!(store.resolve_artifact_path("sec-app\\shot.png").is_err());
        #[cfg(unix)]
        {
            std::fs::create_dir_all(store_dir.join("sec-app")).unwrap();
            std::os::unix::fs::symlink(&outside_secret, store_dir.join("sec-app/link.txt"))
                .unwrap();
            assert!(store.resolve_artifact_path("sec-app/link.txt").is_err());

            // Symlink inside ws pointing outside must also be rejected by `ingest_file_from_allowed_roots`.
            std::os::unix::fs::symlink(&outside_secret, ws.join("escape.txt")).unwrap();
            assert!(
                store
                    .ingest_file_from_allowed_roots(
                        &registry,
                        &ws.join("escape.txt"),
                        std::slice::from_ref(&ws),
                        mk_input()
                    )
                    .await
                    .is_err()
            );
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
