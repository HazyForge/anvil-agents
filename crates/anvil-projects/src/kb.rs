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
        self.root
            .join("projects")
            .join(ProjectId::normalize(project_id.as_str()).as_str())
            .join("kb")
    }

    fn doc_path(&self, project_id: &ProjectId, slug: &str) -> Result<PathBuf> {
        let clean_slug = sanitize_slug(slug)?;
        Ok(self.project_kb_dir(project_id).join(format!("{clean_slug}.md")))
    }
}

#[async_trait]
impl KnowledgeBase for MarkdownKb {
    async fn ensure_project_kb(&self, project: &Project) -> Result<()> {
        let dir = self.project_kb_dir(&project.id);
        tokio::fs::create_dir_all(&dir).await?;
        let overview = dir.join("overview.md");
        if tokio::fs::metadata(&overview).await.is_err() {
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
            tokio::fs::write(&overview, body).await?;
        }
        Ok(())
    }

    async fn list_docs(&self, project_id: &ProjectId) -> Result<Vec<KbDoc>> {
        let dir = self.project_kb_dir(project_id);
        if tokio::fs::metadata(&dir).await.is_err() {
            return Ok(Vec::new());
        }
        let mut entries = tokio::fs::read_dir(&dir).await?;
        let mut docs = Vec::new();
        while let Some(entry) = entries.next_entry().await? {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("md") {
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
        let path = self.doc_path(project_id, slug)?;
        if tokio::fs::metadata(&path).await.is_err() {
            return Ok(None);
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
        let dir = self.project_kb_dir(project_id);
        tokio::fs::create_dir_all(&dir).await?;
        let path = self.doc_path(project_id, slug)?;
        let normalized = format_markdown(title, content);
        tokio::fs::write(&path, &normalized).await?;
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
        let formatted = format_markdown(title, content);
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

async fn read_md_file(path: &Path) -> Result<Option<KbDoc>> {
    let content = match tokio::fs::read_to_string(path).await {
        Ok(c) => c,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(ProjectError::Io(err)),
    };
    let meta = tokio::fs::metadata(path).await?;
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

fn sanitize_slug(raw: &str) -> Result<String> {
    let stripped = raw.trim().trim_end_matches(".md");
    if stripped.is_empty()
        || stripped.contains("..")
        || stripped.contains('/')
        || stripped.contains('\\')
    {
        return Err(ProjectError::InvalidInput(format!(
            "invalid KB doc slug '{raw}'"
        )));
    }
    let Some(clean) = ProjectId::try_normalize(stripped) else {
        return Err(ProjectError::InvalidInput(format!(
            "invalid KB doc slug '{raw}'"
        )));
    };
    Ok(clean.as_str().to_string())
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
