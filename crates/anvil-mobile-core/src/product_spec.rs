//! Mobile Product Spec (`docs/PRODUCT_SPEC.md`) read models and edit planning shared across UniFFI
//! and pure-Rust consumers.
//!
//! Every decision about *where* an edit lands lives here (exact line-range splicing, drift
//! detection, safe section targeting for staged cards) so SwiftUI stays strictly visual.

use anvil_protocol::{
    ProductSpecApplyMode, ProductSpecChangeCardDto, ProductSpecChangeKind, ProductSpecSectionDto,
    StageProductSpecChangeRequestDto,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::types::MobileClientError;

/// One parsed heading section. `body` excludes the heading line and includes nested sub-sections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileProductSpecSection {
    pub heading: String,
    pub title: String,
    pub level: u8,
    pub body: String,
    /// 1-indexed line of the heading.
    pub start_line: u64,
    /// 1-indexed inclusive last line of the section.
    pub end_line: u64,
    /// Whether a staged review card can target this section by name without ambiguity.
    pub can_stage: bool,
}

/// One pending (or resolved) per-change / per-conflict Product Spec proposal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileProductSpecChange {
    pub prompt_id: String,
    pub project_id: String,
    /// `"initial_spec"`, `"amendment"`, or `"conflict"`.
    pub change_kind: String,
    /// `"append_section"`, `"replace_section"`, or `"replace_full"`.
    pub mode: String,
    pub title: String,
    pub section_heading: Option<String>,
    pub baseline_excerpt: Option<String>,
    pub conflicting_instruction: Option<String>,
    pub proposed_markdown: String,
    pub rationale: String,
    pub target_path: String,
    /// Plain-language description of what approving does to the document.
    pub effect_summary: String,
}

/// Live Product Spec for one project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileProductSpec {
    pub project_id: String,
    pub exists: bool,
    /// `"repo_file"`, `"kb_fallback"`, or `"missing"`.
    pub source_kind: String,
    pub path: String,
    pub content: String,
    pub total_chars: u64,
    pub sections: Vec<MobileProductSpecSection>,
    pub pending_changes: Vec<MobileProductSpecChange>,
    pub starter_template: Option<String>,
}

/// An operator edit, carrying the baseline it was started from so drift can be detected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Enum))]
pub enum MobileProductSpecEdit {
    /// Create the spec (empty `baseline`) or rewrite the whole document.
    Document { baseline: String, text: String },
    ReplaceSection {
        section: MobileProductSpecSection,
        text: String,
    },
    AppendToSection {
        section: MobileProductSpecSection,
        text: String,
    },
    NewSection { heading: String, text: String },
}

/// Result of saving a [`MobileProductSpecEdit`] straight to the document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Enum))]
pub enum MobileProductSpecSaveOutcome {
    Saved {
        spec: MobileProductSpec,
    },
    /// Nothing was written: the document changed since the edit began.
    Drifted {
        message: String,
        can_overwrite: bool,
        latest: MobileProductSpec,
    },
}

/// Result of staging a review card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileProductSpecStageResult {
    pub pending_changes: Vec<MobileProductSpecChange>,
    /// The daemon folded this proposal into a matching card that was already open.
    pub merged_into_existing: bool,
}

/// Operator decision on one card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Enum))]
pub enum MobileProductSpecDecision {
    Approve,
    EditAndApprove { markdown: String },
    Reject { note: Option<String> },
}

/// Result of resolving one card; siblings remain in `spec.pending_changes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileProductSpecResolution {
    pub applied: bool,
    pub spec: MobileProductSpec,
}

fn heading_title(heading: &str) -> &str {
    heading.trim().trim_start_matches('#').trim()
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|s| !s.trim().is_empty())
}

pub(crate) fn map_product_spec_change(card: &ProductSpecChangeCardDto) -> MobileProductSpecChange {
    let section = card
        .section_heading
        .as_deref()
        .map(heading_title)
        .filter(|s| !s.is_empty());
    let effect_summary = match (card.mode, section) {
        (ProductSpecApplyMode::ReplaceFull, _) => {
            if card.change_kind == ProductSpecChangeKind::InitialSpec {
                "Creates the document".to_string()
            } else {
                "Replaces the entire document".to_string()
            }
        }
        (ProductSpecApplyMode::ReplaceSection, Some(s)) => format!("Replaces section “{s}”"),
        (ProductSpecApplyMode::AppendSection, Some(s)) => format!("Adds to section “{s}”"),
        (_, None) => "Adds to the end of the document".to_string(),
    };
    MobileProductSpecChange {
        prompt_id: card.prompt_id.clone(),
        project_id: card.project_id.clone(),
        change_kind: card.change_kind.as_str().to_string(),
        mode: card.mode.as_str().to_string(),
        title: card.title.clone(),
        section_heading: non_empty(card.section_heading.clone()),
        baseline_excerpt: non_empty(card.baseline_excerpt.clone()),
        conflicting_instruction: non_empty(card.conflicting_instruction.clone()),
        proposed_markdown: card.proposed_markdown.clone(),
        rationale: card.rationale.clone(),
        target_path: card.target_path.clone(),
        effect_summary,
    }
}

/// The daemon targets the FIRST level 2–6 heading containing the requested title.
fn first_heading_match(sections: &[ProductSpecSectionDto], title: &str) -> Option<usize> {
    let needle = title.to_lowercase();
    sections
        .iter()
        .find(|s| s.level >= 2 && heading_title(&s.heading).to_lowercase().contains(&needle))
        .map(|s| s.start_line)
}

fn map_sections(sections: &[ProductSpecSectionDto]) -> Vec<MobileProductSpecSection> {
    sections
        .iter()
        .map(|s| MobileProductSpecSection {
            heading: s.heading.clone(),
            title: s.title.clone(),
            level: s.level,
            body: s.body.clone(),
            start_line: s.start_line as u64,
            end_line: s.end_line as u64,
            can_stage: s.level >= 2
                && first_heading_match(sections, heading_title(&s.heading)) == Some(s.start_line),
        })
        .collect()
}

#[derive(Deserialize)]
struct SpecWire {
    project_id: String,
    exists: bool,
    source_kind: String,
    #[serde(default)]
    relative_path: Option<String>,
    #[serde(default)]
    content: String,
    #[serde(default)]
    total_chars: u64,
}

#[derive(Deserialize)]
struct SpecResponseWire {
    spec: SpecWire,
    #[serde(default)]
    sections: Vec<ProductSpecSectionDto>,
    #[serde(default)]
    pending_changes: Vec<ProductSpecChangeCardDto>,
    #[serde(default)]
    starter_template: Option<String>,
}

fn decode_error(err: serde_json::Error) -> MobileClientError {
    MobileClientError::Protocol {
        message: format!("decode Product Spec response: {err}"),
    }
}

/// Decode the payload shared by the get, update, and resolve Product Spec RPCs.
pub(crate) fn decode_product_spec(value: Value) -> Result<MobileProductSpec, MobileClientError> {
    let wire: SpecResponseWire = serde_json::from_value(value).map_err(decode_error)?;
    Ok(MobileProductSpec {
        project_id: wire.spec.project_id,
        exists: wire.spec.exists,
        source_kind: wire.spec.source_kind,
        path: non_empty(wire.spec.relative_path)
            .unwrap_or_else(|| "docs/PRODUCT_SPEC.md".to_string()),
        content: wire.spec.content,
        total_chars: wire.spec.total_chars,
        sections: map_sections(&wire.sections),
        pending_changes: wire
            .pending_changes
            .iter()
            .map(map_product_spec_change)
            .collect(),
        starter_template: non_empty(wire.starter_template),
    })
}

pub(crate) fn decode_stage_result(
    value: Value,
    pending_before: &[MobileProductSpecChange],
) -> Result<MobileProductSpecStageResult, MobileClientError> {
    #[derive(Deserialize)]
    struct Wire {
        #[serde(default)]
        cards: Vec<ProductSpecChangeCardDto>,
        #[serde(default)]
        pending_changes: Vec<ProductSpecChangeCardDto>,
    }
    let wire: Wire = serde_json::from_value(value).map_err(decode_error)?;
    Ok(MobileProductSpecStageResult {
        merged_into_existing: wire
            .cards
            .iter()
            .any(|c| pending_before.iter().any(|p| p.prompt_id == c.prompt_id)),
        pending_changes: wire
            .pending_changes
            .iter()
            .map(map_product_spec_change)
            .collect(),
    })
}

// ---------------------------------------------------------------------------
// Saving: compose the next full document from the freshest copy
// ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ComposedDocument {
    Ready(String),
    Drift { message: String, can_overwrite: bool },
}

/// Replace a section body by its exact line range, leaving every other line untouched.
fn splice_section_body(content: &str, section: &MobileProductSpecSection, body: &str) -> String {
    let lines: Vec<&str> = content.lines().collect();
    let head = (section.start_line as usize).min(lines.len());
    let tail = (section.end_line as usize).clamp(head, lines.len());
    let mut out: Vec<&str> = lines[..head].to_vec();
    let body_lines: Vec<&str> = body.trim().lines().collect();
    out.extend(body_lines);
    if lines[tail..].iter().any(|l| !l.trim().is_empty()) {
        out.push("");
        out.extend(&lines[tail..]);
    }
    finish_document(content, &out.join("\n"))
}

/// Normalize the trailing newline and preserve CRLF documents.
fn finish_document(original: &str, next: &str) -> String {
    let joined = format!("{}\n", next.trim_end());
    if original.contains("\r\n") {
        joined.replace("\r\n", "\n").replace('\n', "\r\n")
    } else {
        joined
    }
}

/// Find the same section in a refreshed document; `None` when it is gone or now ambiguous.
fn relocate<'a>(
    sections: &'a [MobileProductSpecSection],
    previous: &MobileProductSpecSection,
) -> Option<&'a MobileProductSpecSection> {
    let matches: Vec<_> = sections
        .iter()
        .filter(|s| s.heading == previous.heading)
        .collect();
    match matches.as_slice() {
        [] => None,
        [only] => Some(only),
        many => many.iter().copied().find(|s| s.body == previous.body),
    }
}

fn section_missing(section: &MobileProductSpecSection) -> ComposedDocument {
    ComposedDocument::Drift {
        message: format!(
            "“{}” was renamed or removed since you opened it.",
            section.title
        ),
        can_overwrite: false,
    }
}

pub(crate) fn compose_document(
    edit: &MobileProductSpecEdit,
    latest: &MobileProductSpec,
    overwrite: bool,
) -> Result<ComposedDocument, MobileClientError> {
    validate_edit(edit)?;
    let current = if latest.exists {
        latest.content.as_str()
    } else {
        ""
    };
    Ok(match edit {
        MobileProductSpecEdit::Document { baseline, text } => {
            if !overwrite && current != baseline {
                ComposedDocument::Drift {
                    message: "The spec changed since you started editing.".to_string(),
                    can_overwrite: true,
                }
            } else {
                ComposedDocument::Ready(text.clone())
            }
        }
        MobileProductSpecEdit::ReplaceSection { section, text } => {
            match relocate(&latest.sections, section) {
                None => section_missing(section),
                Some(target) if !overwrite && target.body != section.body => {
                    ComposedDocument::Drift {
                        message: format!("“{}” changed since you opened it.", section.title),
                        can_overwrite: true,
                    }
                }
                Some(target) => ComposedDocument::Ready(splice_section_body(current, target, text)),
            }
        }
        MobileProductSpecEdit::AppendToSection { section, text } => {
            match relocate(&latest.sections, section) {
                None => section_missing(section),
                Some(target) => {
                    let body = if target.body.trim().is_empty() {
                        text.trim().to_string()
                    } else {
                        format!("{}\n{}", target.body.trim_end(), text.trim())
                    };
                    ComposedDocument::Ready(splice_section_body(current, target, &body))
                }
            }
        }
        MobileProductSpecEdit::NewSection { heading, text } => {
            ComposedDocument::Ready(finish_document(
                current,
                &format!(
                    "{}\n\n## {}\n{}",
                    current.trim_end(),
                    heading_title(heading),
                    text.trim()
                ),
            ))
        }
    })
}

fn validate_edit(edit: &MobileProductSpecEdit) -> Result<(), MobileClientError> {
    let text = match edit {
        MobileProductSpecEdit::Document { text, .. }
        | MobileProductSpecEdit::ReplaceSection { text, .. }
        | MobileProductSpecEdit::AppendToSection { text, .. }
        | MobileProductSpecEdit::NewSection { text, .. } => text,
    };
    if text.trim().is_empty() {
        return Err(MobileClientError::InvalidInput {
            message: "Write some text first.".to_string(),
        });
    }
    if let MobileProductSpecEdit::NewSection { heading, .. } = edit
        && heading_title(heading).is_empty()
    {
        return Err(MobileClientError::InvalidInput {
            message: "Give the new section a title.".to_string(),
        });
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Staging: turn an edit into one focused review card
// ---------------------------------------------------------------------------

fn slug_prefix(raw: &str, max: usize) -> String {
    let mut out = String::new();
    for ch in raw.to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_end_matches('-').chars().take(max).collect()
}

/// Keep the leading words distinct from open siblings: the daemon folds a question into an open
/// one when their truncated title and text match, which would overwrite that sibling's proposal.
fn distinct_title(title: &str, pending: &[MobileProductSpecChange]) -> String {
    let taken = |t: &str| {
        let prefix = slug_prefix(t, 24);
        pending.iter().any(|c| slug_prefix(&c.title, 24) == prefix)
    };
    if !taken(title) {
        return title.to_string();
    }
    (2..100)
        .map(|n| format!("v{n} {title}"))
        .find(|t| !taken(t))
        .unwrap_or_else(|| title.to_string())
}

pub(crate) fn build_stage_request(
    edit: &MobileProductSpecEdit,
    rationale: Option<String>,
    latest: &MobileProductSpec,
) -> Result<StageProductSpecChangeRequestDto, MobileClientError> {
    validate_edit(edit)?;
    let mut change_kind = ProductSpecChangeKind::Amendment;
    let (title, mode, section_heading, proposed_markdown) = match edit {
        MobileProductSpecEdit::Document { text, .. } => {
            let title = if latest.exists {
                "Rewrite the full spec"
            } else {
                change_kind = ProductSpecChangeKind::InitialSpec;
                "Create the Product Spec"
            };
            (
                title.to_string(),
                ProductSpecApplyMode::ReplaceFull,
                None,
                text.trim().to_string(),
            )
        }
        MobileProductSpecEdit::ReplaceSection { section, text }
        | MobileProductSpecEdit::AppendToSection { section, text } => {
            let Some(target) = relocate(&latest.sections, section) else {
                return Err(MobileClientError::InvalidInput {
                    message: format!(
                        "“{}” was renamed or removed since you opened it.",
                        section.title
                    ),
                });
            };
            if !target.can_stage {
                return Err(MobileClientError::InvalidInput {
                    message: "Another heading shares this title, so it can only be saved directly."
                        .to_string(),
                });
            }
            if matches!(edit, MobileProductSpecEdit::ReplaceSection { .. }) {
                (
                    format!("Update {}", section.title),
                    ProductSpecApplyMode::ReplaceSection,
                    Some(section.heading.clone()),
                    // Carry the heading so nested headings in the body are never mistaken for it.
                    format!("{}\n{}", section.heading, text.trim()),
                )
            } else {
                (
                    format!("Extend {}", section.title),
                    ProductSpecApplyMode::AppendSection,
                    Some(section.heading.clone()),
                    text.trim().to_string(),
                )
            }
        }
        MobileProductSpecEdit::NewSection { heading, text } => {
            let name = heading_title(heading);
            let needle = name.to_lowercase();
            if let Some(hit) = latest
                .sections
                .iter()
                .find(|s| s.level >= 2 && heading_title(&s.heading).to_lowercase().contains(&needle))
            {
                return Err(MobileClientError::InvalidInput {
                    message: format!(
                        "Too close to “{}” to send for review. Use a more specific title.",
                        hit.title
                    ),
                });
            }
            (
                format!("Add {name}"),
                ProductSpecApplyMode::AppendSection,
                Some(format!("## {name}")),
                text.trim().to_string(),
            )
        }
    };
    let title = distinct_title(&title, &latest.pending_changes);
    // Unique topic so re-proposing a recently resolved section is never suppressed as a re-ask.
    let topic_key = format!(
        "operator-{}-{}",
        slug_prefix(&title, 40),
        &Uuid::new_v4().simple().to_string()[..10]
    );
    Ok(StageProductSpecChangeRequestDto {
        change_kind,
        title,
        rationale: rationale.unwrap_or_default().trim().to_string(),
        mode: Some(mode),
        section_heading,
        baseline_excerpt: None,
        conflicting_instruction: None,
        proposed_markdown,
        topic_key: Some(topic_key),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const DOC: &str = "# Spec\n\nIntro\n\n## 1. Auth\n- local\n\n### Auth tokens\n- short\n\n## 2. Goals\n- ship\n";

    fn spec(content: &str, exists: bool) -> MobileProductSpec {
        let sections = anvil_projects_like_sections(content);
        decode_product_spec(json!({
            "ok": true,
            "spec": {
                "project_id": "atlas", "exists": exists, "source_kind": "repo_file",
                "relative_path": "docs/PRODUCT_SPEC.md", "content": content,
                "total_chars": content.len(), "truncated_for_prompt": false
            },
            "sections": sections,
            "pending_changes": [],
            "starter_template": "# Product Spec"
        }))
        .unwrap()
    }

    /// Minimal mirror of the daemon's section parser (no fences needed in fixtures).
    fn anvil_projects_like_sections(content: &str) -> Vec<ProductSpecSectionDto> {
        let lines: Vec<&str> = content.lines().collect();
        let heads: Vec<(usize, u8)> = lines
            .iter()
            .enumerate()
            .filter(|(_, l)| l.starts_with('#'))
            .map(|(i, l)| (i, l.bytes().take_while(|b| *b == b'#').count() as u8))
            .collect();
        heads
            .iter()
            .enumerate()
            .map(|(pos, (idx, level))| {
                let end = heads[pos + 1..]
                    .iter()
                    .find(|(_, l)| l <= level)
                    .map_or(lines.len(), |(i, _)| *i);
                ProductSpecSectionDto {
                    heading: lines[*idx].to_string(),
                    title: heading_title(lines[*idx]).to_string(),
                    level: *level,
                    body: lines[idx + 1..end].join("\n").trim().to_string(),
                    start_line: idx + 1,
                    end_line: end,
                }
            })
            .collect()
    }

    fn section(spec: &MobileProductSpec, title: &str) -> MobileProductSpecSection {
        spec.sections
            .iter()
            .find(|s| s.title == title)
            .unwrap()
            .clone()
    }

    fn ready(result: Result<ComposedDocument, MobileClientError>) -> String {
        match result.unwrap() {
            ComposedDocument::Ready(doc) => doc,
            other => panic!("expected a composed document, got {other:?}"),
        }
    }

    #[test]
    fn section_edits_touch_only_their_own_lines() {
        let s = spec(DOC, true);
        let edit = MobileProductSpecEdit::ReplaceSection {
            section: section(&s, "1. Auth"),
            text: "- remote".into(),
        };
        assert_eq!(
            ready(compose_document(&edit, &s, false)),
            "# Spec\n\nIntro\n\n## 1. Auth\n- remote\n\n## 2. Goals\n- ship\n"
        );
        let edit = MobileProductSpecEdit::AppendToSection {
            section: section(&s, "2. Goals"),
            text: "- learn\n".into(),
        };
        assert!(ready(compose_document(&edit, &s, false)).ends_with("## 2. Goals\n- ship\n- learn\n"));
        let edit = MobileProductSpecEdit::NewSection {
            heading: "## Non-goals".into(),
            text: "- none".into(),
        };
        assert!(ready(compose_document(&edit, &s, false)).ends_with("- ship\n\n## Non-goals\n- none\n"));
    }

    #[test]
    fn crlf_documents_keep_their_line_endings() {
        let doc = DOC.replace('\n', "\r\n");
        let s = spec(&doc, true);
        let edit = MobileProductSpecEdit::ReplaceSection {
            section: section(&s, "2. Goals"),
            text: "- a\n- b".into(),
        };
        let out = ready(compose_document(&edit, &s, false));
        assert!(out.ends_with("## 2. Goals\r\n- a\r\n- b\r\n"));
        assert_eq!(out.matches('\n').count(), out.matches("\r\n").count());
    }

    #[test]
    fn drift_blocks_silent_overwrites_but_ignores_unrelated_sections() {
        let opened = spec(DOC, true);
        let latest = spec(&DOC.replace("- ship", "- ship weekly"), true);

        let goals = MobileProductSpecEdit::ReplaceSection {
            section: section(&opened, "2. Goals"),
            text: "- mine".into(),
        };
        assert!(matches!(
            compose_document(&goals, &latest, false).unwrap(),
            ComposedDocument::Drift { can_overwrite: true, .. }
        ));
        assert!(ready(compose_document(&goals, &latest, true)).contains("- mine"));

        let auth = MobileProductSpecEdit::ReplaceSection {
            section: section(&opened, "1. Auth"),
            text: "- remote".into(),
        };
        let out = ready(compose_document(&auth, &latest, false));
        assert!(out.contains("- ship weekly") && out.contains("- remote"));

        let doc = MobileProductSpecEdit::Document {
            baseline: DOC.into(),
            text: "# New".into(),
        };
        assert!(matches!(
            compose_document(&doc, &latest, false).unwrap(),
            ComposedDocument::Drift { .. }
        ));

        let gone = spec("# Spec\n\n## Other\n- x\n", true);
        assert!(matches!(
            compose_document(&auth, &gone, true).unwrap(),
            ComposedDocument::Drift { can_overwrite: false, .. }
        ));
    }

    #[test]
    fn staging_guards_ambiguous_headings_and_sibling_titles() {
        let s = spec("# Spec\n\n## Auth tokens\n- a\n\n## Auth\n- b\n", true);
        assert!(section(&s, "Auth tokens").can_stage);
        assert!(!section(&s, "Auth").can_stage, "daemon would hit `Auth tokens` first");
        assert!(!section(&s, "Spec").can_stage, "level-1 title is not targetable");
        let ambiguous = MobileProductSpecEdit::ReplaceSection {
            section: section(&s, "Auth"),
            text: "- c".into(),
        };
        assert!(build_stage_request(&ambiguous, None, &s).is_err());

        let mut s = spec(DOC, true);
        let edit = MobileProductSpecEdit::ReplaceSection {
            section: section(&s, "1. Auth"),
            text: "### Auth tokens\n- long".into(),
        };
        let first = build_stage_request(&edit, Some(" why ".into()), &s).unwrap();
        assert_eq!(first.title, "Update 1. Auth");
        assert_eq!(first.rationale, "why");
        assert!(first.proposed_markdown.starts_with("## 1. Auth\n### Auth tokens"));

        s.pending_changes = vec![MobileProductSpecChange {
            title: first.title.clone(),
            prompt_id: "qp-1".into(),
            project_id: "atlas".into(),
            change_kind: "amendment".into(),
            mode: "replace_section".into(),
            section_heading: None,
            baseline_excerpt: None,
            conflicting_instruction: None,
            proposed_markdown: "x".into(),
            rationale: String::new(),
            target_path: "docs/PRODUCT_SPEC.md".into(),
            effect_summary: String::new(),
        }];
        let second = build_stage_request(&edit, None, &s).unwrap();
        assert_eq!(second.title, "v2 Update 1. Auth");
        assert_ne!(first.topic_key, second.topic_key);
    }

    #[test]
    fn missing_spec_stages_as_initial_spec() {
        let s = spec("", false);
        let edit = MobileProductSpecEdit::Document {
            baseline: String::new(),
            text: "# Product Spec".into(),
        };
        assert_eq!(ready(compose_document(&edit, &s, false)), "# Product Spec");
        let req = build_stage_request(&edit, None, &s).unwrap();
        assert_eq!(req.change_kind, ProductSpecChangeKind::InitialSpec);
        assert_eq!(req.mode, Some(ProductSpecApplyMode::ReplaceFull));
    }
}
