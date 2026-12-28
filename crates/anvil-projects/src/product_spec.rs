//! Canonical filesystem-first Product Spec (`docs/PRODUCT_SPEC.md`) reader, writer, and merger.
//!
//! Design principles:
//! - **Filesystem is the primary source of truth:** Every project repository stores its
//!   operator-owned Product Spec at `docs/PRODUCT_SPEC.md` (with read fallback to root
//!   `PRODUCT_SPEC.md`).
//! - **KB fallback (`product-spec`):** Used only when a project has no bound local workspace yet
//!   or no spec file exists on disk, and kept mirrored as a read-only cache on operator writes.
//! - **Operator ownership:** Core spec edits come from the human operator (directly on disk, via
//!   Studio UI, or via 1-click Inbox approval of an agent-proposed amendment). Verified operator
//!   Question Card answers can be appended cleanly under `## 6. Settled Product Decisions` with
//!   `prompt_id` provenance without mutating any other section.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ports::KnowledgeBase;
use crate::types::Project;

/// Agreed-upon canonical relative path for every repository's Product Spec.
pub const CANONICAL_PRODUCT_SPEC_REL_PATH: &str = "docs/PRODUCT_SPEC.md";

/// Ordered search paths inside a repository root (canonical path first, root fallback second).
pub const PRODUCT_SPEC_SEARCH_REL_PATHS: &[&str] = &["docs/PRODUCT_SPEC.md", "PRODUCT_SPEC.md"];

/// Reserved Knowledge Base slug used as a fallback/cache for the project's Product Spec.
pub const PRODUCT_SPEC_KB_SLUG: &str = "product-spec";

/// Stable prompt-budget cap when auto-injecting `docs/PRODUCT_SPEC.md` into PM/Builder/Trier prompts.
pub const MAX_PRODUCT_SPEC_INJECT_CHARS: usize = 12_000;

/// Maximum allowed size of a Product Spec written through Anvil APIs (256 KiB).
pub const MAX_PRODUCT_SPEC_WRITE_CHARS: usize = 256_000;

/// Maximum on-disk byte size read from a local repository's Product Spec file (1 MiB).
pub const MAX_PRODUCT_SPEC_READ_BYTES: u64 = 1024 * 1024;

fn spec_project_lock(project_id: &str) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: OnceLock<std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
        OnceLock::new();
    let map = LOCKS.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let key = project_id.trim().to_ascii_lowercase();
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    Arc::clone(
        guard
            .entry(key)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
    )
}

/// Where a resolved Product Spec was loaded from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProductSpecSourceKind {
    RepoFile,
    KbFallback,
    Missing,
}

impl ProductSpecSourceKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RepoFile => "repo_file",
            Self::KbFallback => "kb_fallback",
            Self::Missing => "missing",
        }
    }
}

/// Resolved Product Spec snapshot for one tracked project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedProductSpec {
    pub project_id: String,
    pub exists: bool,
    pub source_kind: ProductSpecSourceKind,
    /// Relative path inside the repo (e.g. `docs/PRODUCT_SPEC.md`), when resolved on disk or
    /// targeting the canonical repo location.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relative_path: Option<String>,
    /// Absolute filesystem path on the local host when a local workspace is bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub absolute_path: Option<String>,
    /// Full raw Markdown content (empty when `exists == false`).
    #[serde(default)]
    pub content: String,
    pub total_chars: usize,
    pub truncated_for_prompt: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<DateTime<Utc>>,
}

/// True if `slug` refers to the reserved operator-owned `product-spec` KB document.
///
/// Shares [`crate::kb::sanitize_slug`] normalization so separator/punctuation variants such as
/// `"product--spec"`, `"product spec"`, `"product.spec"`, `"-product-spec-"`, `"Product_Spec.md"`,
/// and `"PRODUCTSPEC"` can never bypass the guard.
pub fn is_reserved_product_spec_kb_slug(slug: &str) -> bool {
    if let Ok(sanitized) = crate::kb::sanitize_slug(slug)
        && (sanitized == PRODUCT_SPEC_KB_SLUG || sanitized == "productspec")
    {
        return true;
    }
    let stripped = slug.trim().trim_end_matches(".md").trim();
    let mut collapsed = String::with_capacity(stripped.len());
    let mut prev_dash = false;
    for ch in stripped.chars() {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() {
            collapsed.push(c);
            prev_dash = false;
        } else if !prev_dash {
            collapsed.push('-');
            prev_dash = true;
        }
    }
    let norm = collapsed.trim_matches('-');
    norm == PRODUCT_SPEC_KB_SLUG || norm == "productspec"
}

/// Generate a crisp, structured starter `docs/PRODUCT_SPEC.md` template for a project.
pub fn starter_product_spec_template(project_name: &str, project_summary: &str) -> String {
    let clean_name = if project_name.trim().is_empty() {
        "Project"
    } else {
        project_name.trim()
    };
    let vision_line = if project_summary.trim().is_empty() {
        "- Describe who this product is for and the primary problem it solves."
    } else {
        project_summary.trim()
    };
    format!(
        "# Product Spec — {clean_name}\n\
         \n\
         > Canonical operator-owned Product Anchor (`{CANONICAL_PRODUCT_SPEC_REL_PATH}`).\n\
         > Agents build autonomously within this spec and escalate to the Execution Inbox only for genuine spec gaps, contradictions, or irreversible product-direction trade-offs.\n\
         \n\
         ## 1. Vision & Target Users\n\
         {vision_line}\n\
         \n\
         ## 2. Core Workflows & Experience\n\
         - Primary user journeys and expected UX defaults.\n\
         \n\
         ## 3. Product Invariants & Non-Negotiables\n\
         - Auth, security, data-integrity, and UX guarantees that must never regress.\n\
         \n\
         ## 4. Boundaries & Non-Goals\n\
         - What this product intentionally does NOT do.\n\
         \n\
         ## 5. Agent Autonomy Boundaries\n\
         - **Act independently** on implementation, refactoring, bug fixes, and reversible UX/product choices aligned with this spec.\n\
         - **Escalate via Inbox Question Card** only when a choice contradicts or hits an unaddressed gap in this spec (frame the question at the spec level so the answer settles future work too).\n\
         \n\
         ## 6. Settled Product Decisions\n\
         <!-- Operator-approved decisions appended chronologically with Question Card provenance. -->\n"
    )
}

/// Read the Product Spec directly from a local repository root (`docs/PRODUCT_SPEC.md` first,
/// then `PRODUCT_SPEC.md`), enforcing strict canonical-path containment inside `workspace_root`,
/// regular-file checks, and a bounded pre-read byte cap (`MAX_PRODUCT_SPEC_READ_BYTES`).
pub fn read_repo_product_spec(
    workspace_root: &Path,
) -> Option<(String, PathBuf, String, Option<DateTime<Utc>>)> {
    let canon_root = std::fs::canonicalize(workspace_root).ok()?;
    for rel in PRODUCT_SPEC_SEARCH_REL_PATHS {
        let candidate = workspace_root.join(rel);
        let Ok(link_meta) = std::fs::symlink_metadata(&candidate) else {
            continue;
        };
        if link_meta.file_type().is_symlink() {
            let Ok(canon_file) = std::fs::canonicalize(&candidate) else {
                continue;
            };
            if !canon_file.starts_with(&canon_root) {
                continue;
            }
        }
        let Ok(canon_file) = std::fs::canonicalize(&candidate) else {
            continue;
        };
        if !canon_file.starts_with(&canon_root) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&canon_file) else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_PRODUCT_SPEC_READ_BYTES {
            continue;
        }
        let Ok(file) = std::fs::File::open(&canon_file) else {
            continue;
        };
        let mut buf = Vec::with_capacity((meta.len() as usize).min(64 * 1024));
        if file
            .take(MAX_PRODUCT_SPEC_READ_BYTES.saturating_add(1))
            .read_to_end(&mut buf)
            .is_err()
        {
            continue;
        }
        if (buf.len() as u64) > MAX_PRODUCT_SPEC_READ_BYTES {
            continue;
        }
        let Ok(raw) = String::from_utf8(buf) else {
            continue;
        };
        if raw.trim().is_empty() {
            continue;
        }
        let modified = meta.modified().ok().map(DateTime::<Utc>::from);
        return Some(((*rel).to_string(), canon_file, raw, modified));
    }
    None
}

/// Resolve the authoritative Product Spec for `project`:
/// 1. Bound local workspace filesystem (`docs/PRODUCT_SPEC.md`, then `PRODUCT_SPEC.md`)
/// 2. Fallback to Knowledge Base slug `product-spec`
/// 3. `ProductSpecSourceKind::Missing` (with target canonical repo path populated if local repo exists)
pub async fn resolve_project_product_spec(
    project: &Project,
    kb: &dyn KnowledgeBase,
) -> ResolvedProductSpec {
    let local_root = project.local_repo_path();

    if let Some(ref root) = local_root {
        let root_bg = root.clone();
        let disk_read = tokio::task::spawn_blocking(move || {
            if !root_bg.is_dir() {
                return (false, None);
            }
            (true, read_repo_product_spec(&root_bg))
        })
        .await
        .unwrap_or((false, None));

        if let (true, Some((rel, abs, content, updated_at))) = disk_read {
            let total_chars = content.chars().count();
            return ResolvedProductSpec {
                project_id: project.id.to_string(),
                exists: true,
                source_kind: ProductSpecSourceKind::RepoFile,
                relative_path: Some(rel),
                absolute_path: Some(abs.display().to_string()),
                content,
                total_chars,
                truncated_for_prompt: total_chars > MAX_PRODUCT_SPEC_INJECT_CHARS,
                updated_at,
            };
        }
    }

    let existing_local_root = local_root.filter(|p| p.is_dir());

    if let Ok(Some(doc)) = kb.read_doc(&project.id, PRODUCT_SPEC_KB_SLUG).await
        && !doc.content.trim().is_empty()
    {
        let total_chars = doc.content.chars().count();
        return ResolvedProductSpec {
            project_id: project.id.to_string(),
            exists: true,
            source_kind: ProductSpecSourceKind::KbFallback,
            relative_path: existing_local_root
                .as_ref()
                .map(|_| CANONICAL_PRODUCT_SPEC_REL_PATH.to_string()),
            absolute_path: existing_local_root
                .as_ref()
                .map(|r| r.join(CANONICAL_PRODUCT_SPEC_REL_PATH).display().to_string()),
            content: doc.content,
            total_chars,
            truncated_for_prompt: total_chars > MAX_PRODUCT_SPEC_INJECT_CHARS,
            updated_at: Some(doc.updated_at),
        };
    }

    ResolvedProductSpec {
        project_id: project.id.to_string(),
        exists: false,
        source_kind: ProductSpecSourceKind::Missing,
        relative_path: Some(CANONICAL_PRODUCT_SPEC_REL_PATH.to_string()),
        absolute_path: existing_local_root
            .as_ref()
            .map(|r| r.join(CANONICAL_PRODUCT_SPEC_REL_PATH).display().to_string()),
        content: String::new(),
        total_chars: 0,
        truncated_for_prompt: false,
        updated_at: None,
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ProductSpecError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
    #[error("Product Spec storage: {0}")]
    Storage(String),
}

type SpecResult<T> = Result<T, ProductSpecError>;

pub fn normalize_product_spec(content: &str) -> SpecResult<String> {
    if content.trim().is_empty() {
        return Err(ProductSpecError::Invalid(
            "Product Spec content must not be empty".into(),
        ));
    }
    let normalized = if content.ends_with('\n') {
        content.to_owned()
    } else {
        format!("{content}\n")
    };
    if normalized.chars().count() > MAX_PRODUCT_SPEC_WRITE_CHARS {
        return Err(ProductSpecError::Invalid(format!(
            "Product Spec exceeds maximum size of {MAX_PRODUCT_SPEC_WRITE_CHARS} characters"
        )));
    }
    Ok(normalized)
}

fn storage(e: impl std::fmt::Display) -> ProductSpecError {
    ProductSpecError::Storage(e.to_string())
}

fn metadata_if_present(path: &Path) -> SpecResult<Option<std::fs::Metadata>> {
    match std::fs::symlink_metadata(path) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(storage(format!("inspect {}: {e}", path.display()))),
    }
}

/// Mutation must never infer absence from an unsuccessful read. In particular a dangling
/// symlink, an inaccessible directory or an oversized file cannot authorize KB fallback.
fn mutation_source(root: &Path) -> SpecResult<(PathBuf, String, Option<String>)> {
    let root = root.canonicalize().map_err(storage)?;
    if let Some(meta) = metadata_if_present(&root.join("docs"))? {
        if meta.is_symlink() {
            return Err(storage("refusing symlinked Product Spec directory"));
        }
        if !meta.is_dir() {
            return Err(storage("Product Spec parent is not a directory"));
        }
    }
    for &rel in PRODUCT_SPEC_SEARCH_REL_PATHS {
        let path = root.join(rel);
        let Some(meta) = metadata_if_present(&path)? else {
            continue;
        };
        if meta.is_symlink() {
            return Err(storage(format!("refusing Product Spec symlink {rel}")));
        }
        if !meta.is_file() || meta.len() > MAX_PRODUCT_SPEC_READ_BYTES {
            return Err(storage(format!(
                "{rel} is not a regular file within the read limit"
            )));
        }
        let path = path.canonicalize().map_err(storage)?;
        if !path.starts_with(&root) {
            return Err(storage("Product Spec path escapes workspace"));
        }
        let mut bytes = Vec::new();
        std::fs::File::open(&path)
            .map_err(storage)?
            .take(MAX_PRODUCT_SPEC_READ_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(storage)?;
        if bytes.len() as u64 > MAX_PRODUCT_SPEC_READ_BYTES {
            return Err(storage(format!("{rel} exceeds the read limit")));
        }
        return Ok((
            path,
            rel.into(),
            Some(String::from_utf8(bytes).map_err(storage)?),
        ));
    }
    Ok((
        root.join(CANONICAL_PRODUCT_SPEC_REL_PATH),
        CANONICAL_PRODUCT_SPEC_REL_PATH.into(),
        None,
    ))
}

/// Keep the same project lock across strict source selection, write-ahead intent, atomic
/// replacement, KB mirroring and the caller's durable completion of a decision.
pub struct ProductSpecMutation<'a> {
    project: &'a Project,
    kb: &'a dyn KnowledgeBase,
    guard: Arc<tokio::sync::OwnedMutexGuard<()>>,
    source: Option<(PathBuf, String, Option<String>)>,
    current: ResolvedProductSpec,
}

impl<'a> ProductSpecMutation<'a> {
    pub async fn begin(project: &'a Project, kb: &'a dyn KnowledgeBase) -> SpecResult<Self> {
        let guard = Arc::new(spec_project_lock(project.id.as_str()).lock_owned().await);
        let source = if let Some(root) = project.local_repo_path() {
            Some(
                tokio::task::spawn_blocking(move || mutation_source(&root))
                    .await
                    .map_err(storage)??,
            )
        } else {
            None
        };
        let (source_kind, content, updated_at) = match source.as_ref() {
            Some((_, _, Some(text))) => (ProductSpecSourceKind::RepoFile, text.clone(), None),
            _ => match kb
                .read_doc(&project.id, PRODUCT_SPEC_KB_SLUG)
                .await
                .map_err(storage)?
            {
                Some(doc) => (
                    ProductSpecSourceKind::KbFallback,
                    doc.content,
                    Some(doc.updated_at),
                ),
                None => (ProductSpecSourceKind::Missing, String::new(), None),
            },
        };
        let total_chars = content.chars().count();
        let current = ResolvedProductSpec {
            project_id: project.id.to_string(),
            exists: source_kind != ProductSpecSourceKind::Missing,
            source_kind,
            relative_path: source.as_ref().map(|(_, rel, _)| rel.clone()),
            absolute_path: source
                .as_ref()
                .map(|(path, _, _)| path.display().to_string()),
            content,
            total_chars,
            truncated_for_prompt: total_chars > MAX_PRODUCT_SPEC_INJECT_CHARS,
            updated_at,
        };
        Ok(Self {
            project,
            kb,
            guard,
            source,
            current,
        })
    }

    pub fn current(&self) -> &str {
        &self.current.content
    }

    pub async fn save(&self, content: &str) -> SpecResult<ResolvedProductSpec> {
        let normalized = normalize_product_spec(content)?;
        let project = self.project;
        let written_repo_file = if let Some(expected) = self.source.clone() {
            let root = project
                .local_repo_path()
                .ok_or_else(|| storage("missing workspace"))?;
            let data = normalized.clone();
            let guard = Arc::clone(&self.guard);
            Some(
                tokio::task::spawn_blocking(move || {
                    // Keep exclusion even when the awaiting task is cancelled.
                    let _guard = guard;
                    let actual = mutation_source(&root)?;
                    if actual != expected {
                        return Err(ProductSpecError::Conflict(
                            "Product Spec changed during update".into(),
                        ));
                    }
                    let (target, rel, prior) = actual;
                    if prior.as_ref() != Some(&data) {
                        let parent = target.parent().ok_or_else(|| storage("missing parent"))?;
                        std::fs::create_dir_all(parent).map_err(storage)?;
                        if parent.canonicalize().map_err(storage)? != parent {
                            return Err(storage("refusing symlinked Product Spec parent"));
                        }
                        anvil_protocol::atomic_write_file(&target, data.as_bytes())
                            .map_err(storage)?;
                    }
                    Ok((rel, target))
                })
                .await
                .map_err(storage)??,
            )
        } else {
            None
        };
        let title = format!("Product Spec — {}", project.name);
        self.kb
            .write_doc(&project.id, PRODUCT_SPEC_KB_SLUG, &title, &normalized)
            .await
            .map_err(|e| storage(format!("failed to write Product Spec to KB fallback: {e}")))?;
        let now = Utc::now();
        let final_chars = normalized.chars().count();
        Ok(match written_repo_file {
            Some((rel, abs)) => ResolvedProductSpec {
                project_id: project.id.to_string(),
                exists: true,
                source_kind: ProductSpecSourceKind::RepoFile,
                relative_path: Some(rel),
                absolute_path: Some(abs.display().to_string()),
                content: normalized,
                total_chars: final_chars,
                truncated_for_prompt: final_chars > MAX_PRODUCT_SPEC_INJECT_CHARS,
                updated_at: Some(now),
            },
            None => ResolvedProductSpec {
                project_id: project.id.to_string(),
                exists: true,
                source_kind: ProductSpecSourceKind::KbFallback,
                relative_path: None,
                absolute_path: None,
                content: normalized,
                total_chars: final_chars,
                truncated_for_prompt: final_chars > MAX_PRODUCT_SPEC_INJECT_CHARS,
                updated_at: Some(now),
            },
        })
    }
}

pub async fn write_project_product_spec(
    project: &Project,
    kb: &dyn KnowledgeBase,
    content: &str,
) -> SpecResult<ResolvedProductSpec> {
    normalize_product_spec(content)?;
    ProductSpecMutation::begin(project, kb)
        .await?
        .save(content)
        .await
}

pub async fn mutate_project_product_spec<F>(
    project: &Project,
    kb: &dyn KnowledgeBase,
    mutator: F,
) -> SpecResult<(ResolvedProductSpec, bool)>
where
    F: FnOnce(&ResolvedProductSpec) -> Result<Option<String>, String>,
{
    let tx = ProductSpecMutation::begin(project, kb).await?;
    let Some(next) = mutator(&tx.current).map_err(ProductSpecError::Invalid)? else {
        return Ok((tx.current, false));
    };
    Ok((tx.save(&next).await?, true))
}

/// Parse Markdown sections (`#` .. `######` headings outside fenced code blocks) from a project's
/// `docs/PRODUCT_SPEC.md` so clients can render section pickers, excerpts, and structured diffs.
pub fn parse_product_spec_sections(markdown: &str) -> Vec<anvil_protocol::ProductSpecSectionDto> {
    let lines: Vec<&str> = markdown.lines().collect();
    let mut headings: Vec<(usize, u8, String, String)> = Vec::new();
    let mut in_fence = false;
    let mut fence_char = '`';

    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            let ch = trimmed.chars().next().unwrap_or('`');
            if !in_fence {
                in_fence = true;
                fence_char = ch;
            } else if ch == fence_char {
                in_fence = false;
            }
            continue;
        }
        if in_fence {
            continue;
        }
        let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hashes) {
            let rest = &trimmed[hashes..];
            if rest.starts_with(' ') || rest.starts_with('\t') {
                let title = rest.trim().trim_end_matches('#').trim().to_string();
                if !title.is_empty() {
                    headings.push((idx, hashes as u8, trimmed.trim_end().to_string(), title));
                }
            }
        }
    }

    let mut out = Vec::with_capacity(headings.len());
    for (pos, (line_idx, level, heading, title)) in headings.iter().enumerate() {
        let end_exclusive = headings
            .iter()
            .skip(pos + 1)
            .find(|(_, next_lvl, _, _)| *next_lvl <= *level)
            .map(|(next_idx, _, _, _)| *next_idx)
            .unwrap_or(lines.len());
        let body = if *line_idx + 1 < end_exclusive {
            lines[*line_idx + 1..end_exclusive]
                .join("\n")
                .trim()
                .to_string()
        } else {
            String::new()
        };
        out.push(anvil_protocol::ProductSpecSectionDto {
            heading: heading.clone(),
            title: title.clone(),
            level: *level,
            body,
            start_line: *line_idx + 1,
            end_line: end_exclusive.max(*line_idx + 1),
        });
    }
    out
}

/// Extract a bounded excerpt of the matching section from `markdown` for baseline context on a
/// Product Spec change or conflict Question Card.
pub fn extract_section_excerpt(
    markdown: &str,
    section_heading: &str,
    max_chars: usize,
) -> Option<String> {
    let needle = section_heading
        .trim()
        .trim_start_matches('#')
        .trim()
        .to_ascii_lowercase();
    if needle.is_empty() || markdown.trim().is_empty() {
        return None;
    }
    let sections = parse_product_spec_sections(markdown);
    let matched = sections.iter().find(|s| {
        let t = s.title.to_ascii_lowercase();
        t == needle || t.contains(&needle) || needle.contains(&t)
    })?;
    let raw = if matched.body.is_empty() {
        matched.heading.clone()
    } else {
        format!("{}\n{}", matched.heading, matched.body)
    };
    if raw.chars().count() > max_chars {
        let prefix: String = raw.chars().take(max_chars).collect();
        Some(format!("{prefix}…"))
    } else {
        Some(raw)
    }
}

/// Idempotently append a verified operator Question Card decision under
/// `## 6. Settled Product Decisions` (or `## Settled Product Decisions`).
///
/// Returns `(updated_markdown, was_added)`. If `prompt_id` is already recorded, returns
/// `(existing, false)` untouched.
pub fn append_settled_decision_markdown(
    existing: &str,
    project_name: &str,
    project_summary: &str,
    prompt_id: &str,
    title: &str,
    decision: &str,
    decided_date: &str,
) -> (String, bool) {
    let base = if existing.trim().is_empty() {
        starter_product_spec_template(project_name, project_summary)
    } else {
        existing.to_string()
    };
    let clean_pid = prompt_id.trim();
    if !clean_pid.is_empty() && base.contains(clean_pid) {
        return (base, false);
    }

    let clean_title = title.trim().replace('\n', " ");
    let clean_decision = decision.trim().replace('\n', " ");
    let entry = if clean_title.is_empty() {
        format!("- **[{decided_date}]** {clean_decision} *(prompt: `{clean_pid}`)*")
    } else {
        format!("- **[{decided_date}] {clean_title}:** {clean_decision} *(prompt: `{clean_pid}`)*")
    };

    // Find an existing "Settled Product Decisions" heading (numbered or unnumbered).
    let lines: Vec<&str> = base.lines().collect();
    let heading_idx = lines.iter().position(|line| {
        let t = line.trim().to_ascii_lowercase();
        t.starts_with("##") && t.contains("settled") && t.contains("decision")
    });

    if let Some(h_idx) = heading_idx {
        // Insert right before the next `## ` heading (or at EOF).
        let insert_idx = lines
            .iter()
            .enumerate()
            .skip(h_idx + 1)
            .find(|(_, line)| line.trim_start().starts_with("## "))
            .map(|(i, _)| i)
            .unwrap_or(lines.len());
        let mut out_lines: Vec<String> = lines.iter().map(|l| (*l).to_string()).collect();
        // Trim trailing blank lines immediately before insertion point if inserting at EOF.
        let mut pos = insert_idx;
        while pos > h_idx + 1 && out_lines[pos - 1].trim().is_empty() {
            pos -= 1;
        }
        out_lines.insert(pos, entry);
        let mut rendered = out_lines.join("\n");
        if !rendered.ends_with('\n') {
            rendered.push('\n');
        }
        (rendered, true)
    } else {
        let mut rendered = base.trim_end().to_string();
        rendered.push_str("\n\n## 6. Settled Product Decisions\n");
        rendered.push_str(&entry);
        rendered.push('\n');
        (rendered, true)
    }
}

/// Apply an operator-approved Product Spec amendment cleanly.
///
/// Supported `mode` values:
/// - `"replace_full"`: Replace the full Product Spec document with `proposed_markdown`.
/// - `"replace_section"`: Replace the body under `section_heading` while preserving all other sections.
/// - `"append_section"`: Append `proposed_markdown` under `section_heading` (or create it at EOF).
pub fn apply_approved_spec_amendment(
    existing: &str,
    project_name: &str,
    project_summary: &str,
    mode: &str,
    section_heading: Option<&str>,
    proposed_markdown: &str,
) -> String {
    let body = proposed_markdown.trim();
    if mode.eq_ignore_ascii_case("replace_full") || existing.trim().is_empty() {
        if existing.trim().is_empty() && !body.starts_with('#') {
            let mut starter = starter_product_spec_template(project_name, project_summary);
            if let Some(h) = section_heading.map(str::trim).filter(|s| !s.is_empty()) {
                return apply_approved_spec_amendment(
                    &starter,
                    project_name,
                    project_summary,
                    if mode.eq_ignore_ascii_case("replace_section") {
                        "replace_section"
                    } else {
                        "append_section"
                    },
                    Some(h),
                    body,
                );
            } else {
                starter.push_str(&format!("\n{body}\n"));
            }
            return starter;
        }
        return if body.ends_with('\n') {
            body.to_string()
        } else {
            format!("{body}\n")
        };
    }

    let replace_section = mode.eq_ignore_ascii_case("replace_section");
    if let Some(heading) = section_heading.map(str::trim).filter(|s| !s.is_empty()) {
        let heading_norm = heading.trim_start_matches('#').trim().to_ascii_lowercase();
        let lines: Vec<&str> = existing.lines().collect();
        let mut in_fence = false;
        let mut fence_char = '`';
        let mut matched_idx: Option<(usize, usize)> = None;
        for (idx, line) in lines.iter().enumerate() {
            let t = line.trim();
            if t.starts_with("```") || t.starts_with("~~~") {
                let ch = t.chars().next().unwrap_or('`');
                if !in_fence {
                    in_fence = true;
                    fence_char = ch;
                } else if ch == fence_char {
                    in_fence = false;
                }
                continue;
            }
            if in_fence {
                continue;
            }
            let hashes = t.bytes().take_while(|&b| b == b'#').count();
            if hashes >= 2
                && hashes <= 6
                && t[hashes..].starts_with(' ')
                && t[hashes..]
                    .trim()
                    .to_ascii_lowercase()
                    .contains(&heading_norm)
            {
                matched_idx = Some((idx, hashes));
                break;
            }
        }

        if let Some((h_idx, h_level)) = matched_idx {
            let mut end_idx = lines.len();
            let mut in_inner_fence = false;
            let mut inner_fence_ch = '`';
            for (i, line) in lines.iter().enumerate().skip(h_idx + 1) {
                let t = line.trim();
                if t.starts_with("```") || t.starts_with("~~~") {
                    let ch = t.chars().next().unwrap_or('`');
                    if !in_inner_fence {
                        in_inner_fence = true;
                        inner_fence_ch = ch;
                    } else if ch == inner_fence_ch {
                        in_inner_fence = false;
                    }
                    continue;
                }
                if in_inner_fence {
                    continue;
                }
                let hashes = t.bytes().take_while(|&b| b == b'#').count();
                if (1..=h_level).contains(&hashes) && t[hashes..].starts_with(' ') {
                    end_idx = i;
                    break;
                }
            }

            if replace_section {
                let mut out_lines: Vec<String> = Vec::with_capacity(lines.len());
                // Preserve heading line unless `body` itself begins with the matching heading line.
                let body_starts_with_heading = body
                    .lines()
                    .next()
                    .map(|first| {
                        let ft = first.trim();
                        let fh = ft.bytes().take_while(|&b| b == b'#').count();
                        fh >= 2
                            && ft[fh..].starts_with(' ')
                            && ft[fh..]
                                .trim()
                                .to_ascii_lowercase()
                                .contains(&heading_norm)
                    })
                    .unwrap_or(false);
                if body_starts_with_heading {
                    out_lines.extend(lines[..h_idx].iter().map(|l| (*l).to_string()));
                } else {
                    out_lines.extend(lines[..=h_idx].iter().map(|l| (*l).to_string()));
                }
                out_lines.push(body.to_string());
                if end_idx < lines.len() {
                    out_lines.push(String::new());
                    out_lines.extend(lines[end_idx..].iter().map(|l| (*l).to_string()));
                }
                let mut rendered = out_lines.join("\n");
                if !rendered.ends_with('\n') {
                    rendered.push('\n');
                }
                return rendered;
            } else {
                let mut out_lines: Vec<String> = lines.iter().map(|l| (*l).to_string()).collect();
                let mut pos = end_idx;
                while pos > h_idx + 1 && out_lines[pos - 1].trim().is_empty() {
                    pos -= 1;
                }
                out_lines.insert(pos, body.to_string());
                let mut rendered = out_lines.join("\n");
                if !rendered.ends_with('\n') {
                    rendered.push('\n');
                }
                return rendered;
            }
        }
        let mut rendered = existing.trim_end().to_string();
        let formatted_heading = if heading.starts_with('#') {
            heading.to_string()
        } else {
            format!("## {heading}")
        };
        rendered.push_str(&format!("\n\n{formatted_heading}\n{body}\n"));
        return rendered;
    }

    let mut rendered = existing.trim_end().to_string();
    rendered.push_str(&format!("\n\n{body}\n"));
    rendered
}

/// Render a compact, cache-stable prompt block for automatic injection into PM, Builder, Human
/// Trier, and Specialist contexts whenever a Product Spec exists.
pub fn render_product_spec_prompt_section(spec: &ResolvedProductSpec) -> Option<String> {
    if !spec.exists || spec.content.trim().is_empty() {
        return None;
    }
    let source_label = match spec.source_kind {
        ProductSpecSourceKind::RepoFile => spec
            .relative_path
            .as_deref()
            .unwrap_or(CANONICAL_PRODUCT_SPEC_REL_PATH),
        ProductSpecSourceKind::KbFallback => "KB:product-spec (fallback; repo file not created yet)",
        ProductSpecSourceKind::Missing => return None,
    };
    let trimmed = spec.content.trim();
    let body = if trimmed.chars().count() > MAX_PRODUCT_SPEC_INJECT_CHARS {
        let prefix: String = trimmed.chars().take(MAX_PRODUCT_SPEC_INJECT_CHARS).collect();
        format!(
            "{prefix}\n\n…[truncated at {MAX_PRODUCT_SPEC_INJECT_CHARS} chars — read `{source_label}` directly in the repository for the remaining sections]…"
        )
    } else {
        trimmed.to_string()
    };
    Some(format!(
        "## PRODUCT SPEC (Operator-Owned Anchor — `{source_label}`)\n\
         - This document is the operator-defined product anchor for `{}`. Build and make independent product/UX/engineering calls freely WITHIN this spec.\n\
         - Escalate to the operator via Inbox Question Card ONLY when hitting a genuine spec gap, contradiction, or irreversible product-direction trade-off — NOT for nitty-gritty implementation details.\n\
         - Do NOT silently overwrite `{source_label}` directly; use `manage_product_spec` to record verified operator Question Card answers or propose spec amendments for 1-click Inbox approval.\n\n\
         {body}",
        spec.project_id
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kb::InMemoryKnowledgeBase;
    use crate::types::WorkspaceBinding;

    #[test]
    fn reserved_slug_detection_blocks_variants() {
        assert!(is_reserved_product_spec_kb_slug("product-spec"));
        assert!(is_reserved_product_spec_kb_slug("Product_Spec.md"));
        assert!(is_reserved_product_spec_kb_slug("PRODUCTSPEC"));
        assert!(is_reserved_product_spec_kb_slug("product--spec"));
        assert!(is_reserved_product_spec_kb_slug("product spec"));
        assert!(is_reserved_product_spec_kb_slug("product.spec"));
        assert!(is_reserved_product_spec_kb_slug("-product-spec-"));
        assert!(!is_reserved_product_spec_kb_slug("api-spec"));
    }

    #[tokio::test]
    async fn h6_product_spec_caps_reads_rejects_symlinks_and_propagates_kb_failure() {
        use crate::error::ProjectError;
        use crate::types::{KbDoc, ProjectId};

        struct FailingKb;

        #[async_trait::async_trait]
        impl KnowledgeBase for FailingKb {
            async fn ensure_project_kb(&self, _project: &Project) -> crate::error::Result<()> {
                Ok(())
            }
            async fn list_docs(&self, _project_id: &ProjectId) -> crate::error::Result<Vec<KbDoc>> {
                Ok(Vec::new())
            }
            async fn read_doc(
                &self,
                _project_id: &ProjectId,
                _slug: &str,
            ) -> crate::error::Result<Option<KbDoc>> {
                Ok(None)
            }
            async fn write_doc(
                &self,
                _project_id: &ProjectId,
                _slug: &str,
                _title: &str,
                _content: &str,
            ) -> crate::error::Result<KbDoc> {
                Err(ProjectError::KnowledgeBase("simulated KB write failure".into()))
            }
            async fn search_docs(
                &self,
                _project_id: &ProjectId,
                _query: &str,
            ) -> crate::error::Result<Vec<KbDoc>> {
                Ok(Vec::new())
            }
            async fn summarize_kb(
                &self,
                _project_id: &ProjectId,
                _max_chars: usize,
            ) -> crate::error::Result<String> {
                Ok(String::new())
            }
        }

        // 1. Without a local workspace, KB write failure MUST propagate as Err (never Ok(exists:true)).
        let no_repo_proj = Project::new("kb-only", "KB Only");
        let err = write_project_product_spec(&no_repo_proj, &FailingKb, "# Spec\nBody\n")
            .await
            .expect_err("KB failure without repo file must propagate");
        assert!(
            err.to_string().contains("KB fallback")
                || err.to_string().contains("simulated KB write failure")
        );

        // 2. Oversized on-disk Product Spec (> MAX_PRODUCT_SPEC_READ_BYTES) is skipped safely.
        let tmp = std::env::temp_dir().join(format!(
            "anvil-spec-h6-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(tmp.join("docs")).unwrap();
        let big = vec![b'x'; (MAX_PRODUCT_SPEC_READ_BYTES as usize) + 1024];
        std::fs::write(tmp.join("docs/PRODUCT_SPEC.md"), &big).unwrap();
        assert!(read_repo_product_spec(&tmp).is_none());
        let _ = std::fs::remove_file(tmp.join("docs/PRODUCT_SPEC.md"));

        // 3. Symlinked target or symlinked docs dir escaping workspace is rejected on read & write.
        #[cfg(unix)]
        {
            let outside = tmp.join("outside-secret.md");
            std::fs::write(&outside, "# Outside Secret\n").unwrap();
            let repo = tmp.join("repo");
            std::fs::create_dir_all(repo.join("docs")).unwrap();
            std::os::unix::fs::symlink(&outside, repo.join("docs/PRODUCT_SPEC.md")).unwrap();
            assert!(read_repo_product_spec(&repo).is_none());

            let proj = Project::new("sym-proj", "Sym")
                .with_workspace(WorkspaceBinding::local(repo.display().to_string()));
            let kb = InMemoryKnowledgeBase::new();
            let write_err = write_project_product_spec(&proj, &kb, "# Attempt\n")
                .await
                .expect_err("writing through symlink must fail");
            assert!(write_err.to_string().contains("symlink"));
            assert_eq!(std::fs::read_to_string(&outside).unwrap(), "# Outside Secret\n");
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn filesystem_is_authoritative_over_kb_and_write_mirrors_both() {
        let tmp = std::env::temp_dir().join(format!(
            "anvil-product-spec-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let kb = InMemoryKnowledgeBase::new();
        let proj = Project::new("wishlist", "Wishlist")
            .with_summary("Private gift wishlists")
            .with_workspace(WorkspaceBinding::local(tmp.display().to_string()));

        // Initially missing on disk and KB.
        let missing = resolve_project_product_spec(&proj, &kb).await;
        assert!(!missing.exists);
        assert_eq!(missing.source_kind, ProductSpecSourceKind::Missing);
        assert_eq!(
            missing.relative_path.as_deref(),
            Some(CANONICAL_PRODUCT_SPEC_REL_PATH)
        );

        // Write via canonical writer -> writes docs/PRODUCT_SPEC.md AND mirrors KB.
        let saved = write_project_product_spec(
            &proj,
            &kb,
            "# Product Spec — Wishlist\n\n## 1. Vision\nGift lists.\n",
        )
        .await
        .unwrap();
        assert!(saved.exists);
        assert_eq!(saved.source_kind, ProductSpecSourceKind::RepoFile);
        assert!(tmp.join("docs/PRODUCT_SPEC.md").is_file());
        assert!(kb.read_doc(&proj.id, PRODUCT_SPEC_KB_SLUG).await.unwrap().is_some());

        // Direct filesystem edit wins immediately on next read!
        std::fs::write(
            tmp.join("docs/PRODUCT_SPEC.md"),
            "# Product Spec — Wishlist\n\nDirect editor update!\n",
        )
        .unwrap();
        let resolved = resolve_project_product_spec(&proj, &kb).await;
        assert_eq!(resolved.source_kind, ProductSpecSourceKind::RepoFile);
        assert!(resolved.content.contains("Direct editor update!"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn append_settled_decision_is_idempotent_and_preserves_other_sections() {
        let base = starter_product_spec_template("Wishlist", "Gift wishlists");
        let (updated, added) = append_settled_decision_markdown(
            &base,
            "Wishlist",
            "Gift wishlists",
            "qprompt-1234",
            "Agent Key Lifetime",
            "Rotate OIDC refresh tokens to preserve 1-90d key TTL.",
            "2026-12-21",
        );
        assert!(added);
        assert!(updated.contains("Agent Key Lifetime"));
        assert!(updated.contains("qprompt-1234"));
        assert!(updated.contains("## 1. Vision & Target Users"));

        // Re-running with the same prompt_id is a strict no-op.
        let (again, added_again) = append_settled_decision_markdown(
            &updated,
            "Wishlist",
            "Gift wishlists",
            "qprompt-1234",
            "Agent Key Lifetime",
            "Duplicate attempt",
            "2026-12-21",
        );
        assert!(!added_again);
        assert_eq!(again, updated);
    }

    #[test]
    fn apply_approved_amendment_appends_under_matching_section() {
        let base = starter_product_spec_template("Demo", "Demo app");
        let next = apply_approved_spec_amendment(
            &base,
            "Demo",
            "Demo app",
            "append_section",
            Some("## 3. Product Invariants & Non-Negotiables"),
            "- Sign-out clears local session cookie only (keep IdP SSO intact).",
        );
        assert!(next.contains("Sign-out clears local session cookie only"));
        assert!(next.contains("## 4. Boundaries & Non-Goals"));
        let inv_pos = next.find("Sign-out clears local session").unwrap();
        let non_goals_pos = next.find("## 4. Boundaries & Non-Goals").unwrap();
        assert!(inv_pos < non_goals_pos);
    }

    #[test]
    fn wi54_parse_sections_skips_fences_extracts_excerpts_and_replaces_section_cleanly() {
        let doc = "# Product Spec — Atlas\n\n\
            ## 1. Vision & Target Users\n\
            Local-first studio.\n\n\
            ```markdown\n\
            ## Fake Heading Inside Code Fence\n\
            not a section\n\
            ```\n\n\
            ## 2. Core Workflows & Experience\n\
            - Old workflow bullet.\n\n\
            ## 3. Product Invariants & Non-Negotiables\n\
            - Never leak secrets.\n";

        let sections = parse_product_spec_sections(doc);
        assert_eq!(sections.len(), 4);
        assert_eq!(sections[0].title, "Product Spec — Atlas");
        assert_eq!(sections[1].title, "1. Vision & Target Users");
        assert_eq!(sections[2].title, "2. Core Workflows & Experience");
        assert_eq!(sections[3].title, "3. Product Invariants & Non-Negotiables");
        assert!(
            !sections.iter().any(|s| s.title.contains("Fake Heading")),
            "fenced markdown headings must not be parsed as spec sections"
        );

        let excerpt = extract_section_excerpt(doc, "2. Core Workflows", 200).unwrap();
        assert!(excerpt.contains("Old workflow bullet."));

        let replaced = apply_approved_spec_amendment(
            doc,
            "Atlas",
            "Local-first studio",
            "replace_section",
            Some("## 2. Core Workflows & Experience"),
            "- New workflow bullet.\n- Second workflow bullet.",
        );
        assert!(replaced.contains("New workflow bullet."));
        assert!(!replaced.contains("Old workflow bullet."));
        assert!(replaced.contains("Local-first studio."));
        assert!(replaced.contains("Never leak secrets."));
    }

    #[tokio::test]
    async fn wi54_mutate_project_product_spec_serializes_concurrent_updates_without_clobbering() {
        let tmp = std::env::temp_dir().join(format!(
            "anvil-spec-wi54-concurrent-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let kb = InMemoryKnowledgeBase::new();
        let proj = Project::new("atlas", "Atlas")
            .with_summary("Concurrent spec test")
            .with_workspace(WorkspaceBinding::local(tmp.display().to_string()));
        let base = starter_product_spec_template("Atlas", "Concurrent spec test");
        write_project_product_spec(&proj, &kb, &base).await.unwrap();

        let f1 = mutate_project_product_spec(&proj, &kb, |cur| {
            Ok(Some(apply_approved_spec_amendment(
                &cur.content,
                "Atlas",
                "Concurrent spec test",
                "append_section",
                Some("## 2. Core Workflows & Experience"),
                "- Concurrent change Alpha",
            )))
        });
        let f2 = mutate_project_product_spec(&proj, &kb, |cur| {
            Ok(Some(apply_approved_spec_amendment(
                &cur.content,
                "Atlas",
                "Concurrent spec test",
                "append_section",
                Some("## 3. Product Invariants & Non-Negotiables"),
                "- Concurrent change Beta",
            )))
        });
        let (r1, r2) = tokio::join!(f1, f2);
        r1.unwrap();
        r2.unwrap();

        let disk = std::fs::read_to_string(tmp.join("docs/PRODUCT_SPEC.md")).unwrap();
        assert!(disk.contains("Concurrent change Alpha"));
        assert!(disk.contains("Concurrent change Beta"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn wi69_t07_invalid_canonical_sources_cannot_be_overwritten_via_fallback() {
        let tmp = std::env::temp_dir().join(format!("spec-read-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(tmp.join("docs")).unwrap();
        let project = Project::new("strict-read", "Test")
            .with_workspace(WorkspaceBinding::local(tmp.display().to_string()));
        let kb = InMemoryKnowledgeBase::new();
        kb.write_doc(&project.id, PRODUCT_SPEC_KB_SLUG, "Good", "# fallback")
            .await
            .unwrap();
        let path = tmp.join(CANONICAL_PRODUCT_SPEC_REL_PATH);
        for bytes in [
            vec![0xff, 0xfe],
            vec![b'x'; MAX_PRODUCT_SPEC_READ_BYTES as usize + 1],
        ] {
            std::fs::write(&path, &bytes).unwrap();
            let prompt = resolve_project_product_spec(&project, &kb).await;
            assert_eq!(prompt.content, "# fallback");
            let result =
                mutate_project_product_spec(&project, &kb, |_| panic!("untrusted source")).await;
            assert!(matches!(result, Err(ProductSpecError::Storage(_))));
            assert!(matches!(
                write_project_product_spec(&project, &kb, "# overwrite").await,
                Err(ProductSpecError::Storage(_))
            ));
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
        std::fs::remove_dir_all(tmp).unwrap();
    }
}
