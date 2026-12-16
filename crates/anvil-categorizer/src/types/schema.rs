use anvil_messages::BurstId;
use schemars::{JsonSchema, schema_for};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::types::clause::{ClauseConfidence, ClauseIntent, ClauseSubject, CutBurst, CutClause};

/// Flat wire enum for OpenAI `strict: true` JSON Schema (avoids `oneOf` tagged unions).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StrictSubjectKind {
    Project,
    NewProject,
    DiscoverProject,
    SystemOps,
    GoalDirector,
    QuotaStrategist,
    HumanTrier,
    General,
    Unsure,
}

/// OpenAI `strict: true` structured output schema for a single cut clause.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StrictCutClause {
    /// Routing target kind: "project", "new_project", "discover_project", "system_ops", "goal_director", "quota_strategist", "human_trier", "general", or "unsure".
    pub subject_kind: StrictSubjectKind,
    /// Canonical project ID/alias when subject_kind is "project" or "human_trier" (target project to test), suggested new project name when "new_project", project search query when "discover_project", short ops topic when "system_ops", short goals topic when "goal_director", or short quota-strategy topic (e.g. "quota_pace", "pacing_mode", "absorption", "shares", "sweep", "veto", "run_now", "policy") when "quota_strategist"; otherwise null.
    pub project_ref: Option<String>,
    /// Short 1-sentence summary when subject_kind is "new_project"; otherwise null.
    pub new_project_summary: Option<String>,
    /// Local filesystem folder/git repository path when adopting an existing local repo (e.g. "/home/user/repo" or "~/projects/foo"); otherwise null.
    pub repo_path: Option<String>,
    /// Action intent: "new_work", "steer", "amend", "cancel", "question", "status_check", or "fluff".
    pub intent: ClauseIntent,
    /// Classification certainty: "clear" or "ambiguous".
    pub confidence: ClauseConfidence,
    /// Concise imperative title (3-8 words) suitable for a project todo/task item or clause label.
    pub title: String,
    /// Self-contained directive, question, steering instruction, or cancellation reason.
    pub directive: String,
    /// Task priority for queued work (0 = normal, 10 = urgent/blocking).
    pub priority: i32,
    /// Target work item ID (e.g. "wi-1") when steering, amending, or cancelling a specific task; otherwise null.
    pub target_work_id: Option<String>,
    /// Originating message IDs from the burst (e.g. ["msg-..."]).
    pub source_message_ids: Vec<String>,
    /// One-sentence explanation of why this subject and intent were chosen.
    pub reasoning: String,
    /// Direct clarifying question to ask the user in chat when required info is missing or target is ambiguous; otherwise null.
    pub clarification_question: Option<String>,
}

/// Top-level OpenAI `strict: true` structured output envelope returned by the Cutter & Categorizer LLM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StrictCutBurst {
    /// Extracted clauses in logical order. Preserve cohesive run-ons as 1 clause; split distinct intents/projects cleanly.
    pub clauses: Vec<StrictCutClause>,
}

impl StrictCutBurst {
    pub fn into_cut_burst(
        self,
        burst_id: BurstId,
        fallback_message_ids: &[String],
        model: String,
        input_tokens: u64,
        output_tokens: u64,
    ) -> CutBurst {
        let clauses = self
            .clauses
            .into_iter()
            .enumerate()
            .map(|(index, c)| {
                let subject = match c.subject_kind {
                    StrictSubjectKind::Project => match c.project_ref.as_deref().map(str::trim) {
                        Some(label) if !label.is_empty() => ClauseSubject::Project {
                            label: label.to_string(),
                        },
                        _ => ClauseSubject::Unsure {
                            reason: "model selected project lane without specifying project_ref"
                                .to_string(),
                        },
                    },
                    StrictSubjectKind::NewProject => {
                        let repo_path = c
                            .repo_path
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        let mut raw_name = c.project_ref.as_deref().map(str::trim).unwrap_or("");
                        let derived_from_path = if is_placeholder_project_name(raw_name) {
                            repo_path.as_deref().and_then(derive_project_name_from_path)
                        } else {
                            None
                        };
                        if let Some(ref derived) = derived_from_path {
                            raw_name = derived.as_str();
                        }
                        if is_placeholder_project_name(raw_name) {
                            ClauseSubject::Unsure {
                                reason: if c.reasoning.trim().is_empty() {
                                    "User wants to create a new project but did not specify a name yet."
                                        .to_string()
                                } else {
                                    c.reasoning.clone()
                                },
                            }
                        } else {
                            let summary = c
                                .new_project_summary
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .unwrap_or(&c.directive)
                                .to_string();
                            ClauseSubject::NewProject {
                                suggested_name: raw_name.to_string(),
                                summary,
                                repo_path,
                            }
                        }
                    }
                    StrictSubjectKind::DiscoverProject => {
                        let query = c
                            .project_ref
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty() && !is_placeholder_project_name(s))
                            .map(str::to_string);
                        match query {
                            Some(q) => ClauseSubject::DiscoverProject { query: q },
                            None => ClauseSubject::Unsure {
                                reason: "model selected discover_project lane without specifying a concrete project query"
                                    .to_string(),
                            },
                        }
                    }
                    StrictSubjectKind::SystemOps => {
                        let topic = c
                            .project_ref
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("system_ops")
                            .to_string();
                        ClauseSubject::SystemOps { topic }
                    }
                    StrictSubjectKind::GoalDirector => {
                        let topic = c
                            .project_ref
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("goals")
                            .to_string();
                        ClauseSubject::GoalDirector { topic }
                    }
                    StrictSubjectKind::QuotaStrategist => {
                        let topic = c
                            .project_ref
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("quota_pace")
                            .to_string();
                        ClauseSubject::QuotaStrategist { topic }
                    }
                    StrictSubjectKind::HumanTrier => {
                        let project_ref = c
                            .project_ref
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty() && !is_placeholder_project_name(s))
                            .map(str::to_string);
                        let topic = if c.title.trim().is_empty() {
                            "exploratory_qa".to_string()
                        } else {
                            c.title.trim().to_string()
                        };
                        ClauseSubject::HumanTrier { project_ref, topic }
                    }
                    StrictSubjectKind::General => ClauseSubject::General,
                    StrictSubjectKind::Unsure => ClauseSubject::Unsure {
                        reason: if c.reasoning.trim().is_empty() {
                            "ambiguous target".to_string()
                        } else {
                            c.reasoning.clone()
                        },
                    },
                };

                let source_message_ids = if c.source_message_ids.is_empty() {
                    fallback_message_ids.to_vec()
                } else {
                    c.source_message_ids
                };

                let target_work_id = c
                    .target_work_id
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());

                let clarification_question = c
                    .clarification_question
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        if matches!(c.subject_kind, StrictSubjectKind::NewProject)
                            && matches!(subject, ClauseSubject::Unsure { .. })
                        {
                            Some(
                                "Sure — what would you like to name the new project, and what will it be about?"
                                    .to_string(),
                            )
                        } else {
                            None
                        }
                    });

                let confidence = if matches!(subject, ClauseSubject::Unsure { .. }) {
                    ClauseConfidence::Ambiguous
                } else {
                    c.confidence
                };

                CutClause {
                    index,
                    subject,
                    intent: c.intent,
                    confidence,
                    title: if c.title.trim().is_empty() {
                        c.directive.chars().take(48).collect()
                    } else {
                        c.title.trim().to_string()
                    },
                    directive: c.directive.trim().to_string(),
                    priority: c.priority.clamp(0, 100),
                    target_work_id,
                    source_message_ids,
                    reasoning: c.reasoning.trim().to_string(),
                    clarification_question,
                }
            })
            .collect();

        CutBurst {
            burst_id,
            model,
            clauses,
            input_tokens,
            output_tokens,
            cached_input_tokens: 0,
        }
    }
}

/// Returns `true` when `raw` is empty or a generic placeholder name that should never
/// be silently registered as a real project without asking the user first.
pub fn is_placeholder_project_name(raw: &str) -> bool {
    let norm: String = raw
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let trimmed = norm.trim_matches('-');
    trimmed.is_empty()
        || matches!(
            trimmed,
            "new-project"
                | "newproject"
                | "project"
                | "my-project"
                | "myproject"
                | "untitled"
                | "untitled-project"
                | "unnamed"
                | "unnamed-project"
                | "tbd"
                | "none"
                | "unknown"
        )
}

/// Generate a JSON Schema via `schemars` and transform it to satisfy OpenAI Responses API
/// `strict: true` structured output constraints:
/// - Every `type: "object"` schema has `"additionalProperties": false`
/// - Every property key is listed in `"required"`
/// - `$ref` nodes have no illegal sibling keywords (like `description`)
/// - Strips unsupported keywords (`$schema`, `title`, `default`, `format`, `minimum`, `maximum`)
pub fn strict_openai_schema<T: JsonSchema>() -> Value {
    let root = schema_for!(T);
    let mut value = serde_json::to_value(&root).unwrap_or_else(|_| json!({}));
    transform_strict(&mut value);
    value
}

fn transform_strict(node: &mut Value) {
    let Some(obj) = node.as_object_mut() else {
        return;
    };

    // Strip metadata/constraint keywords rejected by OpenAI strict JSON Schema mode.
    for key in ["$schema", "title", "default", "format", "minimum", "maximum"] {
        obj.remove(key);
    }

    // OpenAI `strict: true` forbids `oneOf`:
    // - If every `oneOf` branch is a string `const` or single-element `enum`, collapse to
    //   `{ "type": "string", "enum": [...] }` (preserving `description` if present).
    // - Otherwise rewrite `oneOf` -> `anyOf`.
    if let Some(Value::Array(variants)) = obj.remove("oneOf") {
        let mut string_values: Vec<Value> = Vec::new();
        let mut all_string_consts = !variants.is_empty();
        for v in &variants {
            if let Some(c) = v.get("const").and_then(Value::as_str) {
                string_values.push(Value::String(c.to_string()));
            } else if let Some(arr) = v.get("enum").and_then(Value::as_array)
                && arr.len() == 1
                && arr[0].is_string()
            {
                string_values.push(arr[0].clone());
            } else {
                all_string_consts = false;
                break;
            }
        }
        if all_string_consts {
            obj.insert("type".to_string(), Value::String("string".to_string()));
            obj.insert("enum".to_string(), Value::Array(string_values));
        } else {
            obj.insert("anyOf".to_string(), Value::Array(variants));
        }
    }

    // If this node is a `$ref`, OpenAI strict mode forbids sibling keys like `description`.
    if obj.contains_key("$ref") {
        let ref_val = obj.get("$ref").cloned().unwrap_or(Value::Null);
        obj.clear();
        obj.insert("$ref".to_string(), ref_val);
        return;
    }

    // Recurse into `$defs` / `definitions`
    for defs_key in ["$defs", "definitions"] {
        if let Some(Value::Object(defs)) = obj.get_mut(defs_key) {
            for def in defs.values_mut() {
                transform_strict(def);
            }
        }
    }

    // Recurse into combinators (`anyOf`, `oneOf`, `allOf`)
    for comb in ["anyOf", "oneOf", "allOf"] {
        if let Some(Value::Array(items)) = obj.get_mut(comb) {
            for item in items.iter_mut() {
                transform_strict(item);
            }
        }
    }

    // Recurse into array `items`
    if let Some(items) = obj.get_mut("items") {
        transform_strict(items);
    }

    // If this node is an object with `properties`, enforce `additionalProperties: false`
    // and list ALL property keys in `required` (in deterministic sorted order).
    let is_object = obj.get("type").and_then(Value::as_str) == Some("object")
        || obj.contains_key("properties");
    if is_object {
        if let Some(Value::Object(props)) = obj.get_mut("properties") {
            let mut req_keys: Vec<String> = props.keys().cloned().collect();
            req_keys.sort();
            for prop_val in props.values_mut() {
                transform_strict(prop_val);
            }
            obj.insert(
                "required".to_string(),
                Value::Array(req_keys.into_iter().map(Value::String).collect()),
            );
        } else {
            obj.insert("properties".to_string(), Value::Object(Map::new()));
            obj.insert("required".to_string(), Value::Array(Vec::new()));
        }
        obj.insert("additionalProperties".to_string(), Value::Bool(false));
    }
}

/// Derive a clean project name/slug from the final folder segment of a local repo path
/// (e.g. `"/home/user/CodingFiles/my-app/"` -> `Some("my-app")`).
pub fn derive_project_name_from_path(raw_path: &str) -> Option<String> {
    let trimmed = raw_path
        .trim()
        .trim_matches(|c| matches!(c, '"' | '\'' | '`'))
        .replace('\\', "/");
    let seg = trimmed
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "." && *s != ".." && *s != "~")?;
    if is_placeholder_project_name(seg) {
        return None;
    }
    Some(seg.to_string())
}
