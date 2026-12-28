use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use tokio::sync::RwLock;

use crate::error::{ProjectError, Result};
use crate::ports::KnowledgeBase;
use crate::types::{KbDoc, Project, ProjectId};

/// Local-first Markdown knowledge base adapter storing plain `.md` files under:
/// `<root>/projects/<project_id>/kb/<slug>.md`
#[derive(Debug, Clone)]
pub struct MarkdownKb {
    root: PathBuf,
}

impl MarkdownKb {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn project_kb_dir(&self, project_id: &ProjectId) -> PathBuf {
        let norm = ProjectId::normalize(project_id.as_str());
        self.root
            .join("projects")
            .join(norm.as_str())
            .join("kb")
    }

    fn validated_project_kb_dir(&self, project_id: &ProjectId) -> Result<PathBuf> {
        let raw = project_id.as_str().trim();
        if is_reserved_kb_id(raw) {
            return Err(ProjectError::InvalidInput(format!(
                "invalid KB project_id '{raw}'"
            )));
        }
        let clean_pid = sanitize_slug(raw)?;
        Ok(self.root.join("projects").join(clean_pid).join("kb"))
    }

    fn doc_path(&self, project_id: &ProjectId, slug: &str) -> Result<PathBuf> {
        let dir = self.validated_project_kb_dir(project_id)?;
        let clean_slug = sanitize_slug(slug)?;
        Ok(dir.join(format!("{clean_slug}.md")))
    }
}

#[async_trait]
impl KnowledgeBase for MarkdownKb {
    async fn ensure_project_kb(&self, project: &Project) -> Result<()> {
        let dir = self.validated_project_kb_dir(&project.id)?;
        tokio::fs::create_dir_all(&dir).await?;
        reject_symlink_path(&dir).await?;
        let overview = dir.join("overview.md");
        match tokio::fs::symlink_metadata(&overview).await {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Err(ProjectError::InvalidInput(
                        "KB overview path cannot be a symlink or non-regular file".to_string(),
                    ));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let body = if project.summary.trim().is_empty() {
                    format!(
                        "# {}\n\nProject ID: `{}`\n\n## Overview\n\n(Add architecture, stack, conventions, and key decisions here.)\n",
                        project.name, project.id
                    )
                } else {
                    format!(
                        "# {}\n\nProject ID: `{}`\n\n## Overview\n\n{}\n",
                        project.name,
                        project.id,
                        project.summary.trim()
                    )
                };
                let overview_clone = overview.clone();
                tokio::task::spawn_blocking(move || {
                    anvil_protocol::atomic_write_file(&overview_clone, body.as_bytes())
                })
                .await
                .map_err(|e| ProjectError::KnowledgeBase(format!("kb write task failed: {e}")))??;
            }
            Err(err) => return Err(ProjectError::Io(err)),
        }
        Ok(())
    }

    async fn list_docs(&self, project_id: &ProjectId) -> Result<Vec<KbDoc>> {
        let dir = self.validated_project_kb_dir(project_id)?;
        match tokio::fs::symlink_metadata(&dir).await {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(ProjectError::InvalidInput(
                        "KB directory cannot be a symlink".to_string(),
                    ));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(ProjectError::Io(err)),
        }
        let mut entries = tokio::fs::read_dir(&dir).await?;
        let mut docs = Vec::new();
        while let Some(entry) = entries.next_entry().await? {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("md") {
                continue;
            }
            let Ok(meta) = tokio::fs::symlink_metadata(&path).await else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_file() {
                continue;
            }
            if let Some(doc) = read_md_file(&path).await? {
                docs.push(doc);
            }
        }
        sort_docs(&mut docs);
        Ok(docs)
    }

    async fn read_doc(&self, project_id: &ProjectId, slug: &str) -> Result<Option<KbDoc>> {
        let dir = self.validated_project_kb_dir(project_id)?;
        if tokio::fs::symlink_metadata(&dir).await.is_ok() {
            reject_symlink_path(&dir).await?;
        }
        let path = self.doc_path(project_id, slug)?;
        match tokio::fs::symlink_metadata(&path).await {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Err(ProjectError::InvalidInput(format!(
                        "KB doc '{}' cannot be a symlink or non-regular file",
                        slug
                    )));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(ProjectError::Io(err)),
        }
        read_md_file(&path).await
    }

    async fn write_doc(
        &self,
        project_id: &ProjectId,
        slug: &str,
        title: &str,
        content: &str,
    ) -> Result<KbDoc> {
        let dir = self.validated_project_kb_dir(project_id)?;
        tokio::fs::create_dir_all(&dir).await?;
        reject_symlink_path(&dir).await?;
        let path = self.doc_path(project_id, slug)?;
        match tokio::fs::symlink_metadata(&path).await {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Err(ProjectError::InvalidInput(format!(
                        "refusing to write KB doc '{}': target is a symlink or non-regular file",
                        slug
                    )));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(ProjectError::Io(err)),
        }
        let normalized = format_kb_doc(slug, title, content);
        let path_clone = path.clone();
        tokio::task::spawn_blocking(move || {
            anvil_protocol::atomic_write_file(&path_clone, normalized.as_bytes())
        })
        .await
        .map_err(|e| ProjectError::KnowledgeBase(format!("kb write task failed: {e}")))??;
        read_md_file(&path).await?.ok_or_else(|| {
            ProjectError::KnowledgeBase(format!("failed to read back {}", path.display()))
        })
    }

    async fn search_docs(&self, project_id: &ProjectId, query: &str) -> Result<Vec<KbDoc>> {
        let docs = self.list_docs(project_id).await?;
        Ok(filter_docs(docs, query))
    }

    async fn summarize_kb(&self, project_id: &ProjectId, max_chars: usize) -> Result<String> {
        let docs = self.list_docs(project_id).await?;
        Ok(render_kb_summary(&docs, max_chars))
    }
}

/// Ephemeral in-memory [`KnowledgeBase`] adapter for fast zero-I/O unit tests.
#[derive(Clone, Default)]
pub struct InMemoryKnowledgeBase {
    docs: Arc<RwLock<HashMap<ProjectId, HashMap<String, KbDoc>>>>,
}

impl InMemoryKnowledgeBase {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl KnowledgeBase for InMemoryKnowledgeBase {
    async fn ensure_project_kb(&self, project: &Project) -> Result<()> {
        let mut guard = self.docs.write().await;
        let map = guard.entry(project.id.clone()).or_default();
        map.entry("overview".to_string()).or_insert_with(|| KbDoc {
            slug: "overview".to_string(),
            title: project.name.clone(),
            path: PathBuf::from(format!("memory://{}/kb/overview.md", project.id)),
            content: format_markdown(&project.name, &project.summary),
            updated_at: Utc::now(),
        });
        Ok(())
    }

    async fn list_docs(&self, project_id: &ProjectId) -> Result<Vec<KbDoc>> {
        let guard = self.docs.read().await;
        let mut docs: Vec<KbDoc> = guard
            .get(project_id)
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default();
        sort_docs(&mut docs);
        Ok(docs)
    }

    async fn read_doc(&self, project_id: &ProjectId, slug: &str) -> Result<Option<KbDoc>> {
        let clean = sanitize_slug(slug)?;
        let guard = self.docs.read().await;
        Ok(guard.get(project_id).and_then(|m| m.get(&clean).cloned()))
    }

    async fn write_doc(
        &self,
        project_id: &ProjectId,
        slug: &str,
        title: &str,
        content: &str,
    ) -> Result<KbDoc> {
        let clean = sanitize_slug(slug)?;
        let formatted = format_kb_doc(&clean, title, content);
        let doc = KbDoc {
            slug: clean.clone(),
            title: extract_title(&formatted).unwrap_or_else(|| {
                if title.trim().is_empty() {
                    clean.clone()
                } else {
                    title.trim().to_string()
                }
            }),
            path: PathBuf::from(format!("memory://{project_id}/kb/{clean}.md")),
            content: formatted,
            updated_at: Utc::now(),
        };
        self.docs
            .write()
            .await
            .entry(project_id.clone())
            .or_default()
            .insert(clean, doc.clone());
        Ok(doc)
    }

    async fn search_docs(&self, project_id: &ProjectId, query: &str) -> Result<Vec<KbDoc>> {
        let docs = self.list_docs(project_id).await?;
        Ok(filter_docs(docs, query))
    }

    async fn summarize_kb(&self, project_id: &ProjectId, max_chars: usize) -> Result<String> {
        let docs = self.list_docs(project_id).await?;
        Ok(render_kb_summary(&docs, max_chars))
    }
}

async fn reject_symlink_path(path: &Path) -> Result<()> {
    let meta = tokio::fs::symlink_metadata(path).await?;
    if meta.file_type().is_symlink() {
        return Err(ProjectError::InvalidInput(format!(
            "KB path '{}' cannot be a symlink",
            path.display()
        )));
    }
    Ok(())
}

async fn read_md_file(path: &Path) -> Result<Option<KbDoc>> {
    let meta = match tokio::fs::symlink_metadata(path).await {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(ProjectError::Io(err)),
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(ProjectError::InvalidInput(format!(
            "KB document '{}' cannot be a symlink or non-regular file",
            path.display()
        )));
    }
    let content = match tokio::fs::read_to_string(path).await {
        Ok(c) => c,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(ProjectError::Io(err)),
    };
    let updated_at: DateTime<Utc> = meta
        .modified()
        .map(DateTime::<Utc>::from)
        .unwrap_or_else(|_| Utc::now());
    let slug = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("note")
        .to_string();
    let title = extract_title(&content).unwrap_or_else(|| slug.clone());
    Ok(Some(KbDoc {
        slug,
        title,
        path: path.to_path_buf(),
        content,
        updated_at,
    }))
}

fn format_kb_doc(slug: &str, title: &str, content: &str) -> String {
    // Preserve the exact revision for KB-only recovery after an interrupted approval.
    if slug == crate::product_spec::PRODUCT_SPEC_KB_SLUG {
        content.to_owned()
    } else {
        format_markdown(title, content)
    }
}

fn format_markdown(title: &str, content: &str) -> String {
    if content.trim_start().starts_with('#') || title.trim().is_empty() {
        format!("{}\n", content.trim_end())
    } else if content.trim().is_empty() {
        format!("# {}\n", title.trim())
    } else {
        format!("# {}\n\n{}\n", title.trim(), content.trim())
    }
}

fn extract_title(markdown: &str) -> Option<String> {
    for line in markdown.lines() {
        if let Some(rest) = line.trim().strip_prefix("# ") {
            let t = rest.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    None
}

fn is_reserved_kb_id(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.is_empty()
        || trimmed == "*"
        || trimmed == "."
        || trimmed == ".."
        || trimmed.eq_ignore_ascii_case(crate::types::SYSTEM_OPS_SCHEDULE_SCOPE)
        || trimmed.contains('*')
        || trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
}

pub fn sanitize_slug(raw: &str) -> Result<String> {
    let stripped = raw.trim().trim_end_matches(".md").trim();
    if is_reserved_kb_id(stripped) {
        return Err(ProjectError::InvalidInput(format!(
            "invalid KB doc slug '{raw}'"
        )));
    }
    let Some(clean) = ProjectId::try_normalize(stripped) else {
        return Err(ProjectError::InvalidInput(format!(
            "invalid KB doc slug '{raw}'"
        )));
    };
    let s = clean.as_str();
    if is_reserved_kb_id(s)
        || !s
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(ProjectError::InvalidInput(format!(
            "invalid KB doc slug '{raw}'"
        )));
    }
    Ok(s.to_string())
}

fn sort_docs(docs: &mut [KbDoc]) {
    docs.sort_by(|a, b| match (a.slug == "overview", b.slug == "overview") {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => a.slug.cmp(&b.slug),
    });
}

fn filter_docs(docs: Vec<KbDoc>, query: &str) -> Vec<KbDoc> {
    let terms: Vec<String> = query
        .split_whitespace()
        .map(|t| t.to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    if terms.is_empty() {
        return docs;
    }
    docs.into_iter()
        .filter(|doc| {
            let hay = format!("{} {} {}", doc.slug, doc.title, doc.content).to_ascii_lowercase();
            terms.iter().any(|t| hay.contains(t))
        })
        .collect()
}

fn render_kb_summary(docs: &[KbDoc], max_chars: usize) -> String {
    if docs.is_empty() || max_chars == 0 {
        return String::new();
    }
    let mut out = String::new();
    for doc in docs {
        let section = format!(
            "--- KB: {} ({}.md) ---\n{}\n\n",
            doc.title,
            doc.slug,
            doc.content.trim()
        );
        if out.len() + section.len() <= max_chars {
            out.push_str(&section);
        } else {
            let remaining = max_chars.saturating_sub(out.len());
            if remaining > 24 {
                let snippet: String = section.chars().take(remaining.saturating_sub(4)).collect();
                out.push_str(&snippet);
                out.push_str("...\n");
            }
            break;
        }
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn markdown_kb_rejects_reserved_slugs_and_symlinks() {
        let tmp = std::env::temp_dir().join(format!(
            "anvil-kb-sec-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let kb = MarkdownKb::new(&tmp);
        let pid = ProjectId::new("demo-proj");

        // L2: Reserved/wildcard slugs and project IDs rejected.
        assert!(kb.write_doc(&pid, "*", "Wild", "nope").await.is_err());
        assert!(kb.write_doc(&pid, "__system_ops__", "Sys", "nope").await.is_err());
        assert!(kb.write_doc(&pid, "../escape", "Esc", "nope").await.is_err());
        assert!(kb.write_doc(&ProjectId::new("*"), "overview", "Wild", "nope").await.is_err());
        assert!(
            kb.write_doc(&ProjectId::new("__system_ops__"), "overview", "Sys", "nope")
                .await
                .is_err()
        );

        // Normal doc works cleanly.
        let doc = kb
            .write_doc(&pid, "architecture", "Architecture", "Hello KB")
            .await
            .expect("normal KB doc writes");
        assert_eq!(doc.slug, "architecture");

        // L2: Symlink inside KB dir is ignored by list_docs and rejected by read_doc/write_doc.
        #[cfg(unix)]
        {
            let outside = tmp.join("outside-secret.md");
            std::fs::write(&outside, "# Secret\nDO_NOT_LEAK").unwrap();
            let link_path = kb.project_kb_dir(&pid).join("leak.md");
            std::os::unix::fs::symlink(&outside, &link_path).unwrap();

            assert!(kb.read_doc(&pid, "leak").await.is_err());
            assert!(kb.write_doc(&pid, "leak", "Overwrite", "pwned").await.is_err());
            assert_eq!(std::fs::read_to_string(&outside).unwrap(), "# Secret\nDO_NOT_LEAK");
            let listed = kb.list_docs(&pid).await.unwrap();
            assert!(!listed.iter().any(|d| d.slug == "leak"));
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
