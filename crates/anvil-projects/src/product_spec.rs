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

use std::path::{Path, PathBuf};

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
pub fn is_reserved_product_spec_kb_slug(slug: &str) -> bool {
    let norm = slug
        .trim()
        .trim_end_matches(".md")
        .to_ascii_lowercase()
        .replace('_', "-");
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
/// then `PRODUCT_SPEC.md`), enforcing strict canonical-path containment inside `workspace_root`.
pub fn read_repo_product_spec(
    workspace_root: &Path,
) -> Option<(String, PathBuf, String, Option<DateTime<Utc>>)> {
    let canon_root = std::fs::canonicalize(workspace_root).ok()?;
    for rel in PRODUCT_SPEC_SEARCH_REL_PATHS {
        let candidate = workspace_root.join(rel);
        if !candidate.is_file() {
            continue;
        }
        let Ok(canon_file) = std::fs::canonicalize(&candidate) else {
            continue;
        };
        if !canon_file.starts_with(&canon_root) {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&canon_file) else {
            continue;
        };
        if raw.trim().is_empty() {
            continue;
        }
        let modified = std::fs::metadata(&canon_file)
            .ok()
            .and_then(|m| m.modified().ok())
            .map(DateTime::<Utc>::from);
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
    let local_root = project.local_repo_path().filter(|p| p.is_dir());

    if let Some(ref root) = local_root
        && let Some((rel, abs, content, updated_at)) = read_repo_product_spec(root)
    {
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

    if let Ok(Some(doc)) = kb.read_doc(&project.id, PRODUCT_SPEC_KB_SLUG).await
        && !doc.content.trim().is_empty()
    {
        let total_chars = doc.content.chars().count();
        return ResolvedProductSpec {
            project_id: project.id.to_string(),
            exists: true,
            source_kind: ProductSpecSourceKind::KbFallback,
            relative_path: local_root
                .as_ref()
                .map(|_| CANONICAL_PRODUCT_SPEC_REL_PATH.to_string()),
            absolute_path: local_root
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
        absolute_path: local_root
            .as_ref()
            .map(|r| r.join(CANONICAL_PRODUCT_SPEC_REL_PATH).display().to_string()),
        content: String::new(),
        total_chars: 0,
        truncated_for_prompt: false,
        updated_at: None,
    }
}

/// Write the operator-approved Product Spec directly to the project's local repository filesystem
/// (`docs/PRODUCT_SPEC.md`, or existing root `PRODUCT_SPEC.md` if that already exists without
/// `docs/PRODUCT_SPEC.md`) AND mirror a read-only cache copy into KB `product-spec`.
pub async fn write_project_product_spec(
    project: &Project,
    kb: &dyn KnowledgeBase,
    content: &str,
) -> std::result::Result<ResolvedProductSpec, String> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Err("Product Spec content must not be empty".to_string());
    }
    let total_chars = content.chars().count();
    if total_chars > MAX_PRODUCT_SPEC_WRITE_CHARS {
        return Err(format!(
            "Product Spec exceeds maximum size of {MAX_PRODUCT_SPEC_WRITE_CHARS} characters"
        ));
    }

    let normalized = if content.ends_with('\n') {
        content.to_string()
    } else {
        format!("{content}\n")
    };

    let local_root = project.local_repo_path().filter(|p| p.is_dir());
    let mut written_repo_file: Option<(String, PathBuf)> = None;

    if let Some(ref root) = local_root {
        let canon_root = std::fs::canonicalize(root)
            .map_err(|e| format!("canonicalize workspace {}: {e}", root.display()))?;
        // Prefer canonical `docs/PRODUCT_SPEC.md`; only keep root `PRODUCT_SPEC.md` if it already
        // exists on disk and `docs/PRODUCT_SPEC.md` does not yet exist.
        let rel = if root.join(CANONICAL_PRODUCT_SPEC_REL_PATH).is_file() {
            CANONICAL_PRODUCT_SPEC_REL_PATH.to_string()
        } else if root.join("PRODUCT_SPEC.md").is_file() {
            "PRODUCT_SPEC.md".to_string()
        } else {
            CANONICAL_PRODUCT_SPEC_REL_PATH.to_string()
        };
        let target = root.join(&rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create spec dir {}: {e}", parent.display()))?;
            let canon_parent = std::fs::canonicalize(parent)
                .map_err(|e| format!("canonicalize spec dir {}: {e}", parent.display()))?;
            if !canon_parent.starts_with(&canon_root) {
                return Err(format!(
                    "refusing to write Product Spec outside workspace root ({})",
                    canon_parent.display()
                ));
            }
        }
        // Reject symlink at target path.
        if let Ok(meta) = std::fs::symlink_metadata(&target)
            && meta.file_type().is_symlink()
        {
            return Err(format!(
                "refusing to write Product Spec through symlink {}",
                target.display()
            ));
        }
        let tmp_path = target.with_extension("md.anvil-tmp");
        std::fs::write(&tmp_path, &normalized)
            .map_err(|e| format!("write temp spec {}: {e}", tmp_path.display()))?;
        std::fs::rename(&tmp_path, &target)
            .map_err(|e| format!("replace spec {}: {e}", target.display()))?;
        written_repo_file = Some((rel, target));
    }

    // Mirror to KB `product-spec` so remote/offline surfaces still see the latest spec.
    let title = format!("Product Spec — {}", project.name);
    let _ = kb
        .write_doc(&project.id, PRODUCT_SPEC_KB_SLUG, &title, &normalized)
        .await;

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
                starter.push_str(&format!("\n{h}\n{body}\n"));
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

    if let Some(heading) = section_heading.map(str::trim).filter(|s| !s.is_empty()) {
        let heading_norm = heading.trim_start_matches('#').trim().to_ascii_lowercase();
        let lines: Vec<&str> = existing.lines().collect();
        if let Some(h_idx) = lines.iter().position(|line| {
            let t = line.trim();
            t.starts_with("##")
                && t.trim_start_matches('#')
                    .trim()
                    .to_ascii_lowercase()
                    .contains(&heading_norm)
        }) {
            let insert_idx = lines
                .iter()
                .enumerate()
                .skip(h_idx + 1)
                .find(|(_, line)| line.trim_start().starts_with("## "))
                .map(|(i, _)| i)
                .unwrap_or(lines.len());
            let mut out_lines: Vec<String> = lines.iter().map(|l| (*l).to_string()).collect();
            let mut pos = insert_idx;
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
        assert!(!is_reserved_product_spec_kb_slug("api-spec"));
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
}
