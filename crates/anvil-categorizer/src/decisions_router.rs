//! Specialized System One / Decisions API routing adapter for the Anvil Categorizer (`SLOT_CATEGORIZER`)
//! and Execution Inbox Steward pre-triage gate.
//!
//! Supports:
//! - **OpenAI Decisions API** (`openai-decisions/gpt-6-luna` via
//!   `POST https://api.openai.com/v1/decisions`, authenticated by
//!   `Authorization: Bearer <OPENAI_API_KEY>`) — evaluates parallel `choice`/`predicate` questions
//!   over shared input in a single pass with **zero generated output tokens**.
//! - **Google Gemini Decisions API** (`decisions/gemini-decision-2` & `decisions/gemini-decision-1`
//!   via `POST https://generativelanguage.googleapis.com/v1beta/decisions`, authenticated by
//!   `x-goog-api-key: <GEMINI_API_KEY | GOOGLE_API_KEY>`) — evaluates parallel `choice`/`noul`/`score`
//!   questions over shared input in a single pass with **zero generated output tokens**.
//! - **TypeSafe Jev System One API** (`jev/jev-latest` & `jev/jev-preview` via
//!   `POST https://api.typesafe.ai/v1/systemone`, authenticated by
//!   `Authorization: Bearer <TYPESAFE_API_KEY>`) — evaluates parallel `choice`/`noul`/`score`
//!   judgments with calibrated probabilities and confidence scores.
//!
//! Follows the System One **Route + Verify & Escalate** pattern:
//! - Clean single-intent messages with high calibrated confidence route immediately in 1 pass.
//! - Multi-intent bursts, new-project creation/adoption paths, concrete filesystem paths, specific
//!   work-ID steering (`wi-*`), or low-confidence ambiguous messages escalate seamlessly to the full
//!   generative LLM fallback so accuracy is never degraded.

use std::collections::BTreeMap;
use std::time::Duration;

use anvil_cli_runtime::read_secret_or_env;
use anvil_messages::{MessageBurst, StoredMessage};
use anvil_projects::GlobalProjectContext;
use anvil_protocol::{InboxAttentionLevel, InboxSeverity, quota_pool_for_model_spec};
use reqwest::{Client, redirect};
use serde_json::{Map, Value, json};

use crate::providers::{
    ExhaustionSeverity, classify_quota_exhaustion_error, clear_provider_quota_exhausted,
    get_provider_quota_exhausted, record_provider_quota_exhausted,
};
use crate::types::{ClauseConfidence, ClauseIntent, ClauseSubject, CutBurst, CutClause};

const DEFAULT_OPENAI_DECISIONS_URL: &str = "https://api.openai.com/v1/decisions";
const DEFAULT_GEMINI_DECISIONS_URL: &str =
    "https://generativelanguage.googleapis.com/v1beta/decisions";
const DEFAULT_TYPESAFE_SYSTEMONE_URL: &str = "https://api.typesafe.ai/v1/systemone";
const DEFAULT_OPENAI_DECISIONS_MODEL: &str = "gpt-6-luna";
const MAX_CHOICE_PROJECTS: usize = 254; // 255 total options including `"none"`.

/// Verbatim specification of the System One questions sent to OpenAI Decisions API (`gpt-6-luna`),
/// Gemini Decisions API (`gemini-decision-2` / `gemini-decision-1`), and TypeSafe Jev
/// (`jev-latest`) when configured on the Categorizer / Router building. Exposed in Anvil's System
/// Prompts & Context Inspector so ZERO routing logic is hidden.
pub const DECISIONS_ROUTER_PROMPT_SPEC: &str = r#"System One / Decisions API Router Specification (`openai-decisions/gpt-6-luna` | `decisions/gemini-decision-2` | `decisions/gemini-decision-1` | `jev/jev-latest`):

Evaluates up to 5 parallel typed judgments over `{ incoming_messages, recent_chat_tail, registered_projects }` in one forward pass (0 generated output tokens on OpenAI & Gemini Decisions APIs):

1. `lane` (`choice`):
   - Checks specialized lanes first (`goal_director`, `quota_strategist`, `human_trier`, `system_ops`), then checks `registered_projects` so project names like `world-economy` or `wishlist` route to `project` (never `general`).
   - Options: `project` | `general` | `system_ops` | `goal_director` | `quota_strategist` | `human_trier` | `new_project` | `discover_project` | `unsure`

2. `project_id` (`choice` over up to 254 registered project IDs + `none`; omitted when 0 projects are registered to honor the 2..=255 option limit):
   - Picks the exact registered project from `registered_projects` referenced by `incoming_messages` (or `none`).

3. `intent` (`choice`):
   - `new_work` | `steer` | `amend` | `cancel` | `question` | `status_check` | `fluff`

4. `multi_intent` (`noul` with calibrated true/false criteria):
   - Does `incoming_messages` ask for two or more distinct unrelated actions across different domains or target two or more different projects that must be split into separate tasks?

5. `needs_deep_parsing` (`noul` with calibrated true/false criteria):
   - Does `incoming_messages` contain a concrete local filesystem path (e.g. `/home/...`, `C:\...`, `~/...`) or a specific work item ID (e.g. `wi-12`, `ANV-42`) that requires exact structured extraction?

Escalation Policy (never degrades accuracy):
- Routes immediately in 1 pass ONLY when `multi_intent < 0.45`, `needs_deep_parsing < 0.45`, `lane.confidence >= 0.70`, `lane` is not `new_project`/`discover_project`/`unsure`, and (for `project`) `project_id != "none"` with `confidence >= 0.65`.
- Otherwise escalates automatically to the fallback generative LLM Categorizer."#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecisionsBackend {
    OpenAiDecisions { model: String },
    GeminiDecisions { model: String },
    TypeSafeJev { model: String },
}

impl DecisionsBackend {
    pub fn display_name(&self) -> String {
        match self {
            Self::OpenAiDecisions { model } => format!("openai-decisions/{model}"),
            Self::GeminiDecisions { model } => format!("decisions/{model}"),
            Self::TypeSafeJev { model } => format!("jev/{model}"),
        }
    }

    pub fn kind_label(&self) -> &'static str {
        match self {
            Self::OpenAiDecisions { .. } => "openai-decisions-api",
            Self::GeminiDecisions { .. } => "gemini-decisions-api",
            Self::TypeSafeJev { .. } => "typesafe-jev-systemone",
        }
    }

    pub fn quota_pool(&self) -> &'static str {
        quota_pool_for_model_spec(&self.display_name()).unwrap_or("google-gemini-api")
    }
}

/// Detect whether `model_spec` selects a System One / Decisions API routing primitive.
pub fn parse_decisions_backend(model_spec: &str) -> Option<DecisionsBackend> {
    let trimmed = model_spec.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower == "openai-decisions" {
        return Some(DecisionsBackend::OpenAiDecisions {
            model: DEFAULT_OPENAI_DECISIONS_MODEL.to_string(),
        });
    }
    if let Some(rest) = lower.strip_prefix("openai-decisions/") {
        let model = if rest.trim().is_empty() {
            DEFAULT_OPENAI_DECISIONS_MODEL.to_string()
        } else {
            trimmed[trimmed.len() - rest.len()..].trim().to_string()
        };
        return Some(DecisionsBackend::OpenAiDecisions { model });
    }
    if let Some(rest) = lower.strip_prefix("decisions/") {
        let rest_trimmed = rest.trim();
        if rest_trimmed.starts_with("gpt-") {
            let model = trimmed[trimmed.len() - rest.len()..].trim().to_string();
            return Some(DecisionsBackend::OpenAiDecisions { model });
        }
        let model = if rest_trimmed.is_empty() {
            "gemini-decision-2".to_string()
        } else {
            trimmed[trimmed.len() - rest.len()..].trim().to_string()
        };
        return Some(DecisionsBackend::GeminiDecisions { model });
    }
    if lower == "gemini-decision-1"
        || lower == "gemini-decision-2"
        || lower.starts_with("gemini-decision-")
    {
        return Some(DecisionsBackend::GeminiDecisions {
            model: trimmed.to_string(),
        });
    }
    if let Some(rest) = lower
        .strip_prefix("jev/")
        .or_else(|| lower.strip_prefix("typesafe/"))
    {
        let model = if rest.trim().is_empty() {
            "jev-latest".to_string()
        } else {
            trimmed[trimmed.len() - rest.len()..].trim().to_string()
        };
        return Some(DecisionsBackend::TypeSafeJev { model });
    }
    if lower == "jev-latest" || lower == "jev-preview" || lower.starts_with("jev-") {
        return Some(DecisionsBackend::TypeSafeJev {
            model: trimmed.to_string(),
        });
    }
    None
}

#[derive(Debug)]
pub enum DecisionsRouteOutcome {
    Routed {
        cut_burst: CutBurst,
        telemetry_summary: String,
    },
    Escalate {
        reason: String,
        input_tokens: u64,
    },
    NotConfigured(String),
    Failed(String),
}

fn read_secret(key: &str) -> Option<String> {
    read_secret_or_env(key)
}

/// Sanitize a project ID into a valid Decisions API / TypeSafe option key:
/// 1..=128 chars, <= 512 UTF-8 bytes, no control chars, no non-ASCII whitespace, no leading/trailing spaces.
fn sanitize_option_key(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().chars() {
        if ch.is_control() {
            continue;
        }
        if ch.is_whitespace() {
            if ch == ' ' {
                out.push(' ');
            } else {
                out.push('-');
            }
            continue;
        }
        if out.chars().count() >= 120 || out.len() + ch.len_utf8() > 480 {
            break;
        }
        out.push(ch);
    }
    let trimmed = out.trim().to_string();
    if trimmed.is_empty() || trimmed == "none" {
        "project".to_string()
    } else {
        trimmed
    }
}

fn noul_criteria(backend: &DecisionsBackend, true_desc: &str, false_desc: &str) -> Value {
    match backend {
        // Google Gemini Decisions API (`POST /v1beta/decisions`) uses `true_description` / `false_description`.
        DecisionsBackend::GeminiDecisions { .. } | DecisionsBackend::OpenAiDecisions { .. } => {
            json!({
                "true_description": true_desc,
                "false_description": false_desc,
            })
        }
        // TypeSafe Jev System One API (`POST /v1/systemone`) uses `true` / `false`.
        DecisionsBackend::TypeSafeJev { .. } => json!({
            "true": true_desc,
            "false": false_desc,
        }),
    }
}

fn format_choice_question(
    backend: &DecisionsBackend,
    name: &str,
    instructions: &str,
    options: &[(String, String)],
) -> Value {
    match backend {
        // OpenAI Decisions API (`POST /v1/decisions`) uses array-based questions with
        // `choices: [{ "value": ..., "description": ... }]`.
        DecisionsBackend::OpenAiDecisions { .. } => {
            let choices: Vec<Value> = options
                .iter()
                .map(|(val, desc)| json!({ "value": val, "description": desc }))
                .collect();
            json!({
                "type": "choice",
                "name": name,
                "instructions": instructions,
                "choices": choices,
            })
        }
        DecisionsBackend::GeminiDecisions { .. } | DecisionsBackend::TypeSafeJev { .. } => {
            let mut criteria = Map::new();
            for (val, desc) in options {
                criteria.insert(val.clone(), Value::String(desc.clone()));
            }
            json!({
                "type": "choice",
                "instructions": instructions,
                "criteria": Value::Object(criteria),
            })
        }
    }
}

fn format_boolean_question(
    backend: &DecisionsBackend,
    name: &str,
    instructions: &str,
    true_desc: &str,
    false_desc: &str,
) -> Value {
    match backend {
        // OpenAI Decisions API uses `type: "predicate"` with `name` + `instructions`.
        DecisionsBackend::OpenAiDecisions { .. } => json!({
            "type": "predicate",
            "name": name,
            "instructions": format!("{instructions} True when: {true_desc} False when: {false_desc}"),
        }),
        DecisionsBackend::GeminiDecisions { .. } | DecisionsBackend::TypeSafeJev { .. } => json!({
            "type": "noul",
            "instructions": instructions,
            "criteria": noul_criteria(backend, true_desc, false_desc),
        }),
    }
}

fn assemble_questions(backend: &DecisionsBackend, named: Vec<(&str, Value)>) -> Value {
    match backend {
        DecisionsBackend::OpenAiDecisions { .. } => {
            Value::Array(named.into_iter().map(|(_, q)| q).collect())
        }
        DecisionsBackend::GeminiDecisions { .. } | DecisionsBackend::TypeSafeJev { .. } => {
            let mut map = Map::new();
            for (name, q) in named {
                map.insert(name.to_string(), q);
            }
            Value::Object(map)
        }
    }
}

/// Normalize both object-map (`answers: { name: {...} }`, Gemini/Jev) and array-shaped
/// (`answers: [{ name: "...", ... }]`, OpenAI Decisions API) answer payloads.
fn extract_answers_by_name<'a>(parsed: &'a Value) -> Option<BTreeMap<&'a str, &'a Value>> {
    let raw = parsed.get("answers")?;
    if let Some(obj) = raw.as_object() {
        return Some(obj.iter().map(|(k, v)| (k.as_str(), v)).collect());
    }
    if let Some(arr) = raw.as_array() {
        let mut map = BTreeMap::new();
        for item in arr {
            if let Some(name) = item
                .get("name")
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
            {
                map.insert(name, item);
            }
        }
        if !map.is_empty() {
            return Some(map);
        }
    }
    None
}

fn build_questions_spec(
    backend: &DecisionsBackend,
    global_context: &GlobalProjectContext,
) -> (Value, BTreeMap<String, String>) {
    let mut named: Vec<(&str, Value)> = Vec::new();

    let lane_options: Vec<(String, String)> = [
        ("project", "Coding work, bug fix, feature request, status check, or question targeting one project listed in `registered_projects` (not global goals, quota/model swaps, or live QA)."),
        ("general", "General knowledge question or casual chat that does NOT reference any project in `registered_projects`, host ops, global goals, or quota/model strategy."),
        ("system_ops", "Host/cluster health, node CPU/RAM/disk, subscription quota readout, daemon logs, services, or host operations."),
        ("goal_director", "Creating, editing, listing, or reprioritizing studio-wide Global Goals (even when naming a project to prioritize)."),
        ("quota_strategist", "Subscription quota pacing, incoming reset quota drains / burning expiring usage (even when naming target projects), cram mode, model selection or swapping across buildings/builders, model expertise KB, or vetoing/running quota dispatches."),
        ("human_trier", "Requesting live black-box exploratory QA testing of a running app or UI."),
        ("new_project", "Asking to create a brand-new project or adopt/register an existing local repo path into Anvil."),
        ("discover_project", "Asking to search the machine/filesystem to find an untracked project."),
        ("unsure", "Ambiguous intent or unclear target."),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();

    named.push((
        "lane",
        format_choice_question(
            backend,
            "lane",
            "Select the single best Anvil Agents routing lane for `incoming_messages`. Check specialized lanes first: requests about studio-wide Global Goals go to `goal_director` (even if a project is mentioned as a priority); requests about subscription quota pacing, incoming quota resets or draining/burning usage before reset, cram mode, or changing/swapping models go to `quota_strategist` (even when naming a project to direct the burn toward); requests for live exploratory QA go to `human_trier`; host/cluster ops go to `system_ops`. Otherwise, check `registered_projects`: if the message names or asks about any project in `registered_projects` (even if its name looks like a common phrase such as 'world-economy' or 'wishlist'), choose `project`, NEVER `general`.",
            &lane_options,
        ),
    ));

    let mut project_key_map = BTreeMap::new();
    // Decisions APIs strictly require 2..=255 options on `choice` questions.
    // Omit `project_id` entirely when 0 projects are registered (code trivially treats project as `"none"`).
    if !global_context.projects.is_empty() {
        let mut seen_keys = std::collections::BTreeSet::new();
        let mut project_options: Vec<(String, String)> = vec![(
            "none".to_string(),
            "No specific project listed in `registered_projects` is referenced.".to_string(),
        )];
        seen_keys.insert("none".to_string());
        for (idx, p) in global_context
            .projects
            .iter()
            .take(MAX_CHOICE_PROJECTS)
            .enumerate()
        {
            let raw_id = p.project.id.as_str();
            let base_key = sanitize_option_key(raw_id);
            let opt_key = if seen_keys.contains(&base_key) {
                format!("{base_key}_{idx}")
            } else {
                base_key
            };
            seen_keys.insert(opt_key.clone());
            let desc = if p.project.summary.trim().is_empty() {
                format!("Project '{}' ({})", p.project.name, raw_id)
            } else {
                format!(
                    "Project '{}' ({}): {}",
                    p.project.name,
                    raw_id,
                    p.project.summary.chars().take(90).collect::<String>()
                )
            };
            project_key_map.insert(opt_key.clone(), raw_id.to_string());
            project_options.push((opt_key, desc));
        }

        named.push((
            "project_id",
            format_choice_question(
                backend,
                "project_id",
                "Which project from `registered_projects` (if any) does `incoming_messages` refer to?",
                &project_options,
            ),
        ));
    }

    let intent_options: Vec<(String, String)> = [
        ("new_work", "Requesting new implementation, fix, audit, model change, QA run, or concrete action."),
        ("steer", "Guiding, redirecting, or adjusting work that is already running."),
        ("amend", "Updating or modifying an existing queued task."),
        ("cancel", "Stopping, pausing, or cancelling work or a pending dispatch."),
        ("question", "Asking a conceptual or informational question expecting an explanation."),
        ("status_check", "Checking progress, current health, or recent results of a project or task."),
        ("fluff", "Pure acknowledgement, thanks, or greeting with no work requested."),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();

    named.push((
        "intent",
        format_choice_question(
            backend,
            "intent",
            "What primary action intent best describes `incoming_messages`?",
            &intent_options,
        ),
    ));

    named.push((
        "multi_intent",
        format_boolean_question(
            backend,
            "multi_intent",
            "Does `incoming_messages` ask for two or more distinct unrelated actions across different domains or target two or more different projects that must be split into separate tasks?",
            "Contains multiple separate unrelated requests or targets multiple different projects.",
            "Single focused request, status check, or question (even if phrased with two closely related verbs for one lane).",
        ),
    ));

    named.push((
        "needs_deep_parsing",
        format_boolean_question(
            backend,
            "needs_deep_parsing",
            "Does `incoming_messages` contain a concrete local filesystem path (e.g. /home/..., C:\\..., ~/...) or a specific work item ID (e.g. wi-12, ANV-42) that requires exact structured extraction?",
            "Explicitly includes a filesystem path or specific work item ID.",
            "No filesystem path and no specific work item ID.",
        ),
    ));

    (assemble_questions(backend, named), project_key_map)
}

fn build_state_payload(
    burst: &MessageBurst,
    history_tail: &[StoredMessage],
    global_context: &GlobalProjectContext,
) -> Value {
    let incoming: Vec<Value> = burst
        .messages
        .iter()
        .map(|m| json!({ "id": m.id.to_string(), "sender": m.sender, "text": m.content }))
        .collect();
    let recent: Vec<Value> = history_tail
        .iter()
        .rev()
        .take(6)
        .rev()
        .map(|m| {
            json!({
                "sender": m.sender,
                "text": m.content.chars().take(240).collect::<String>()
            })
        })
        .collect();
    let projects: Vec<Value> = global_context
        .projects
        .iter()
        .take(MAX_CHOICE_PROJECTS)
        .map(|p| {
            json!({
                "id": p.project.id.as_str(),
                "name": p.project.name,
                "aliases": p.project.aliases,
                "summary": p.project.summary.chars().take(90).collect::<String>()
            })
        })
        .collect();
    json!({
        "incoming_messages": incoming,
        "recent_chat_tail": recent,
        "registered_projects": projects
    })
}

/// Build the exact wire JSON request payload for `backend`, along with the option-key -> project-ID map.
pub fn build_decisions_request_body(
    backend: &DecisionsBackend,
    burst: &MessageBurst,
    history_tail: &[StoredMessage],
    global_context: &GlobalProjectContext,
) -> (Value, BTreeMap<String, String>) {
    let (questions, project_key_map) = build_questions_spec(backend, global_context);
    let state_val = build_state_payload(burst, history_tail, global_context);
    let body = match backend {
        DecisionsBackend::OpenAiDecisions { model }
        | DecisionsBackend::GeminiDecisions { model } => {
            let input_str = serde_json::to_string(&state_val).unwrap_or_else(|_| "{}".to_string());
            json!({
                "model": model,
                "input": input_str,
                "questions": questions,
            })
        }
        DecisionsBackend::TypeSafeJev { model } => {
            json!({
                "model": model,
                "state": state_val,
                "questions": questions,
            })
        }
    };
    (body, project_key_map)
}

fn extract_http_error_summary(bytes: &[u8]) -> String {
    if let Ok(val) = serde_json::from_slice::<Value>(bytes) {
        // Google Gemini Decisions API error format:
        // {"error": {"code": "safety" | 400, "message": "...", "status": "..."}}
        if let Some(err) = val.get("error").and_then(Value::as_object) {
            let code = err
                .get("code")
                .filter(|v| !v.is_null())
                .or_else(|| err.get("type").filter(|v| !v.is_null()))
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .unwrap_or_default();
            let msg = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !msg.is_empty() {
                let combined = if code.is_empty() {
                    msg.to_string()
                } else {
                    format!("[{code}] {msg}")
                };
                return combined.chars().take(240).collect();
            }
        }
        // TypeSafe Jev error format:
        // {"detail": {"error_type": "...", "message": "..."}} or {"detail": [ValidationError...]}
        if let Some(detail) = val.get("detail") {
            if let Some(obj) = detail.as_object() {
                let kind = obj
                    .get("error_type")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let msg = obj
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !msg.is_empty() {
                    let combined = if kind.is_empty() {
                        msg.to_string()
                    } else {
                        format!("[{kind}] {msg}")
                    };
                    return combined.chars().take(240).collect();
                }
            } else if let Some(arr) = detail.as_array()
                && let Some(first) = arr.first()
            {
                let msg = first
                    .get("msg")
                    .and_then(Value::as_str)
                    .unwrap_or("validation error");
                let loc = first
                    .get("loc")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .map(|x| x.as_str().map(str::to_string).unwrap_or_else(|| x.to_string()))
                            .collect::<Vec<_>>()
                            .join(".")
                    })
                    .unwrap_or_default();
                let combined = if loc.is_empty() {
                    msg.to_string()
                } else {
                    format!("{loc}: {msg}")
                };
                return combined.chars().take(240).collect();
            } else if let Some(s) = detail.as_str() {
                return s.chars().take(240).collect();
            }
        }
    }
    String::from_utf8_lossy(bytes)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(240)
        .collect()
}

/// Evaluate a [`MessageBurst`] using Gemini Decisions API or TypeSafe Jev System One API
/// (respecting any active 429 quota exhaustion latch for instant failover).
pub async fn try_route_burst_with_decisions(
    backend: &DecisionsBackend,
    burst: &MessageBurst,
    history_tail: &[StoredMessage],
    global_context: &GlobalProjectContext,
) -> DecisionsRouteOutcome {
    if let Some(rec) = get_provider_quota_exhausted(backend.quota_pool()) {
        return DecisionsRouteOutcome::Failed(format!(
            "{} pool `{}` in cooldown ({:?}): {}",
            backend.kind_label(),
            rec.pool,
            rec.severity,
            rec.reason
        ));
    }
    try_route_burst_with_decisions_inner(backend, burst, history_tail, global_context, true).await
}

/// Direct live evaluation bypassing any active 429 exhaustion latch — used by empirical
/// verification probes (`prove_model_for_role`).
pub async fn try_route_burst_with_decisions_direct(
    backend: &DecisionsBackend,
    burst: &MessageBurst,
    history_tail: &[StoredMessage],
    global_context: &GlobalProjectContext,
) -> DecisionsRouteOutcome {
    try_route_burst_with_decisions_inner(backend, burst, history_tail, global_context, true).await
}

async fn try_route_burst_with_decisions_inner(
    backend: &DecisionsBackend,
    burst: &MessageBurst,
    history_tail: &[StoredMessage],
    global_context: &GlobalProjectContext,
    manage_latch: bool,
) -> DecisionsRouteOutcome {
    let (url, api_key) = match backend {
        DecisionsBackend::OpenAiDecisions { .. } => {
            let Some(api_key) = read_secret("OPENAI_API_KEY") else {
                return DecisionsRouteOutcome::NotConfigured(
                    "OPENAI_API_KEY not set in ~/.config/anvil-agents/secrets.env or env".into(),
                );
            };
            let url = read_secret("OPENAI_DECISIONS_URL")
                .unwrap_or_else(|| DEFAULT_OPENAI_DECISIONS_URL.to_string());
            (url, api_key)
        }
        DecisionsBackend::GeminiDecisions { .. } => {
            let Some(api_key) = read_secret("GEMINI_API_KEY")
                .or_else(|| read_secret("GOOGLE_API_KEY"))
            else {
                return DecisionsRouteOutcome::NotConfigured(
                    "GEMINI_API_KEY not set in ~/.config/anvil-agents/secrets.env or env".into(),
                );
            };
            let url = read_secret("GEMINI_DECISIONS_URL")
                .unwrap_or_else(|| DEFAULT_GEMINI_DECISIONS_URL.to_string());
            (url, api_key)
        }
        DecisionsBackend::TypeSafeJev { .. } => {
            let Some(api_key) = read_secret("TYPESAFE_API_KEY") else {
                return DecisionsRouteOutcome::NotConfigured(
                    "TYPESAFE_API_KEY not set in ~/.config/anvil-agents/secrets.env or env".into(),
                );
            };
            let url = read_secret("TYPESAFE_SYSTEMONE_URL")
                .unwrap_or_else(|| DEFAULT_TYPESAFE_SYSTEMONE_URL.to_string());
            (url, api_key)
        }
    };

    try_route_burst_with_decisions_at_endpoint(
        backend,
        burst,
        history_tail,
        global_context,
        &url,
        &api_key,
        manage_latch,
    )
    .await
}

async fn try_route_burst_with_decisions_at_endpoint(
    backend: &DecisionsBackend,
    burst: &MessageBurst,
    history_tail: &[StoredMessage],
    global_context: &GlobalProjectContext,
    url: &str,
    api_key: &str,
    manage_latch: bool,
) -> DecisionsRouteOutcome {
    let (body, project_key_map) =
        build_decisions_request_body(backend, burst, history_tail, global_context);

    let client = match Client::builder()
        .redirect(redirect::Policy::none())
        .timeout(Duration::from_secs(20))
        .build()
    {
        Ok(c) => c,
        Err(e) => return DecisionsRouteOutcome::Failed(format!("HTTP client init failed: {e}")),
    };

    let req = match backend {
        DecisionsBackend::GeminiDecisions { .. } => client
            .post(url)
            .header("x-goog-api-key", api_key)
            .json(&body),
        DecisionsBackend::OpenAiDecisions { .. } | DecisionsBackend::TypeSafeJev { .. } => {
            client.post(url).bearer_auth(api_key).json(&body)
        }
    };

    let (status, bytes) = match req.send().await {
        Ok(resp) => {
            let st = resp.status();
            match resp.bytes().await {
                Ok(b) => (st, b.to_vec()),
                Err(e) => {
                    return DecisionsRouteOutcome::Failed(format!(
                        "{} response read failed: {e}",
                        backend.kind_label()
                    ));
                }
            }
        }
        Err(e) => {
            return DecisionsRouteOutcome::Failed(format!(
                "{} request failed: {e}",
                backend.kind_label()
            ));
        }
    };

    if !status.is_success() {
        let snippet = extract_http_error_summary(&bytes);
        let msg = format!(
            "{} returned HTTP {}: {}",
            backend.kind_label(),
            status.as_u16(),
            snippet
        );
        if manage_latch {
            let severity = classify_quota_exhaustion_error(&msg).or_else(|| match status.as_u16() {
                429 => Some(ExhaustionSeverity::TransientRateLimit),
                401 | 403 => Some(ExhaustionSeverity::AuthError),
                _ => None,
            });
            if let Some(sev) = severity {
                record_provider_quota_exhausted(backend.quota_pool(), &msg, sev);
            }
        }
        return DecisionsRouteOutcome::Failed(msg);
    }

    let parsed: Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => {
            return DecisionsRouteOutcome::Failed(format!(
                "{} returned invalid JSON: {e}",
                backend.kind_label()
            ));
        }
    };

    if manage_latch {
        clear_provider_quota_exhausted(backend.quota_pool());
    }

    interpret_decisions_response_with_map(backend, burst, &parsed, &project_key_map)
}

/// Pure interpreter turning a Gemini Decisions API / TypeSafe Jev JSON response into either a
/// direct 1-pass [`CutBurst`] or an explicit escalation to the generative fallback.
pub fn interpret_decisions_response(
    backend: &DecisionsBackend,
    burst: &MessageBurst,
    parsed: &Value,
) -> DecisionsRouteOutcome {
    interpret_decisions_response_with_map(backend, burst, parsed, &BTreeMap::new())
}

fn interpret_decisions_response_with_map(
    backend: &DecisionsBackend,
    burst: &MessageBurst,
    parsed: &Value,
    project_key_map: &BTreeMap<String, String>,
) -> DecisionsRouteOutcome {
    // Gemini Decisions API returns `usage.total_input_tokens` / `usage.total_output_tokens` (0);
    // TypeSafe Jev returns `usage.input_tokens` / `usage.output_tokens`;
    // also support camelCase `usageMetadata` fallbacks.
    let input_tokens = parsed
        .pointer("/usage/total_input_tokens")
        .or_else(|| parsed.pointer("/usage/input_tokens"))
        .or_else(|| parsed.pointer("/usageMetadata/totalInputTokens"))
        .or_else(|| parsed.pointer("/usageMetadata/promptTokenCount"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output_tokens = parsed
        .pointer("/usage/total_output_tokens")
        .or_else(|| parsed.pointer("/usage/output_tokens"))
        .or_else(|| parsed.pointer("/usageMetadata/totalOutputTokens"))
        .or_else(|| parsed.pointer("/usageMetadata/candidatesTokenCount"))
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let Some(answers) = extract_answers_by_name(parsed) else {
        return DecisionsRouteOutcome::Escalate {
            reason: "System One response missing `answers`".into(),
            input_tokens,
        };
    };

    let multi_prob = answers
        .get("multi_intent")
        .and_then(|v| v.get("noul").or_else(|| v.get("probability")))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    if multi_prob >= 0.45 {
        return DecisionsRouteOutcome::Escalate {
            reason: format!("multi_intent={multi_prob:.2} -> escalating to generative clause cutter"),
            input_tokens,
        };
    }

    let deep_prob = answers
        .get("needs_deep_parsing")
        .and_then(|v| v.get("noul").or_else(|| v.get("probability")))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    if deep_prob >= 0.45 {
        return DecisionsRouteOutcome::Escalate {
            reason: format!(
                "needs_deep_parsing={deep_prob:.2} -> escalating to generative clause cutter"
            ),
            input_tokens,
        };
    }

    let lane_obj = answers.get("lane");
    let lane = lane_obj
        .and_then(|v| v.get("choice").or_else(|| v.get("selectedOption")))
        .and_then(Value::as_str)
        .unwrap_or("unsure");
    let lane_conf = lane_obj
        .and_then(|v| v.get("confidence"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);

    if lane_conf < 0.70 || matches!(lane, "new_project" | "discover_project" | "unsure") {
        return DecisionsRouteOutcome::Escalate {
            reason: format!("lane={lane} (conf={lane_conf:.2}) -> escalating to generative LLM"),
            input_tokens,
        };
    }

    let (proj_choice_raw, proj_conf) = match answers.get("project_id") {
        Some(proj_obj) => (
            proj_obj
                .get("choice")
                .or_else(|| proj_obj.get("selectedOption"))
                .and_then(Value::as_str)
                .unwrap_or("none"),
            proj_obj
                .get("confidence")
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
        ),
        // `project_id` question is intentionally omitted when 0 projects are registered.
        None => ("none", 1.0),
    };
    let proj_choice = project_key_map
        .get(proj_choice_raw)
        .map(String::as_str)
        .unwrap_or(proj_choice_raw);

    let intent_str = answers
        .get("intent")
        .and_then(|v| v.get("choice").or_else(|| v.get("selectedOption")))
        .and_then(Value::as_str)
        .unwrap_or("question");
    let intent = match intent_str {
        "new_work" => ClauseIntent::NewWork,
        "steer" => ClauseIntent::Steer,
        "amend" => ClauseIntent::Amend,
        "cancel" => ClauseIntent::Cancel,
        "status_check" => ClauseIntent::StatusCheck,
        "fluff" => ClauseIntent::Fluff,
        _ => ClauseIntent::Question,
    };

    let subject = match lane {
        "project" => {
            if proj_choice == "none" || proj_conf < 0.65 {
                return DecisionsRouteOutcome::Escalate {
                    reason: format!(
                        "project lane selected but project_id={proj_choice} (conf={proj_conf:.2}) -> escalating"
                    ),
                    input_tokens,
                };
            }
            ClauseSubject::Project {
                label: proj_choice.to_string(),
            }
        }
        "general" => ClauseSubject::General,
        "system_ops" => ClauseSubject::SystemOps {
            topic: "system_ops".to_string(),
        },
        "goal_director" => ClauseSubject::GoalDirector {
            topic: "goals".to_string(),
        },
        "quota_strategist" => ClauseSubject::QuotaStrategist {
            topic: "quota_pace".to_string(),
        },
        "human_trier" => {
            let pref =
                (proj_choice != "none" && proj_conf >= 0.60).then(|| proj_choice.to_string());
            ClauseSubject::HumanTrier {
                project_ref: pref,
                topic: "exploratory_qa".to_string(),
            }
        }
        _ => {
            return DecisionsRouteOutcome::Escalate {
                reason: format!("unhandled System One lane `{lane}` -> escalating"),
                input_tokens,
            };
        }
    };

    let combined_text = burst
        .messages
        .iter()
        .map(|m| m.content.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    let title: String = combined_text
        .lines()
        .next()
        .unwrap_or("User request")
        .chars()
        .take(56)
        .collect();
    let source_message_ids: Vec<String> =
        burst.messages.iter().map(|m| m.id.to_string()).collect();

    let model_used = parsed
        .get("model")
        .and_then(Value::as_str)
        .map(|m| {
            format!(
                "{}/{}",
                match backend {
                    DecisionsBackend::OpenAiDecisions { .. } => "openai-decisions",
                    DecisionsBackend::GeminiDecisions { .. } => "decisions",
                    DecisionsBackend::TypeSafeJev { .. } => "jev",
                },
                m
            )
        })
        .unwrap_or_else(|| backend.display_name());

    let reasoning = format!(
        "System One ({}) routed lane={lane} (conf={lane_conf:.2}), project={proj_choice} (conf={proj_conf:.2}), intent={intent_str}, multi_intent={multi_prob:.2}, deep={deep_prob:.2} ({input_tokens}in/{output_tokens}out).",
        backend.kind_label()
    );

    let clause = CutClause {
        index: 0,
        subject,
        intent,
        confidence: ClauseConfidence::Clear,
        title,
        directive: combined_text,
        priority: 0,
        target_work_id: None,
        source_message_ids,
        reasoning: reasoning.clone(),
        clarification_question: None,
    };

    DecisionsRouteOutcome::Routed {
        cut_burst: CutBurst {
            burst_id: burst.id.clone(),
            model: model_used,
            clauses: vec![clause],
            input_tokens,
            output_tokens,
            cached_input_tokens: 0,
        },
        telemetry_summary: reasoning,
    }
}

// ============================================================================
// System One / Decisions API — Execution Inbox Pre-Triage Gate
// (OpenAI Decisions API, TypeSafe Jev & Google Gemini Decisions API)
// ============================================================================

/// Compact input sent to a System One model (`openai-decisions/gpt-6-luna`, `jev/jev-latest`, or
/// `decisions/gemini-decision-2`) to fast-score an open Execution Inbox entry before the
/// generative Inbox Steward runs.
#[derive(Debug, Clone, PartialEq)]
pub struct InboxPreTriageInput {
    pub entry_id: String,
    pub category: String,
    pub current_severity: String,
    pub project_id: Option<String>,
    pub title: String,
    pub summary: String,
    pub age_hours: f64,
    pub project_active_work: Vec<String>,
    pub project_recent_completed: Vec<String>,
    pub recent_operator_answers: Vec<String>,
}

/// Calibrated typed System One judgment for a single open Execution Inbox item.
#[derive(Debug, Clone, PartialEq)]
pub struct InboxPreTriageJudgment {
    pub entry_id: String,
    pub attention_level: InboxAttentionLevel,
    pub attention_confidence: f64,
    pub recommended_severity: InboxSeverity,
    pub severity_confidence: f64,
    pub likely_stale_prob: f64,
    pub routine_completed_prob: f64,
    pub model: String,
    pub input_tokens: u64,
}

#[derive(Debug)]
pub enum InboxPreTriageOutcome {
    Judged(InboxPreTriageJudgment),
    NotConfigured(String),
    Failed(String),
}

/// Resolve the System One backend to use for Inbox Steward pre-triage.
///
/// Honors an explicit `configured` model spec (`openai-decisions/...`, `jev/...`, or
/// `decisions/...`); when `None`, auto-selects TypeSafe Jev (`jev/jev-latest`) if
/// `TYPESAFE_API_KEY` is configured, Google Gemini Decisions API (`decisions/gemini-decision-2`)
/// if `GEMINI_API_KEY`/`GOOGLE_API_KEY` is configured, or OpenAI Decisions API
/// (`openai-decisions/gpt-6-luna`) if `OPENAI_API_KEY` is configured. Returns `None` cleanly
/// when no System One credentials are present.
pub fn resolve_auto_inbox_pre_triage_backend(configured: Option<&str>) -> Option<DecisionsBackend> {
    if let Some(spec) = configured.map(str::trim).filter(|s| !s.is_empty()) {
        return parse_decisions_backend(spec);
    }
    if read_secret("TYPESAFE_API_KEY").is_some() {
        return Some(DecisionsBackend::TypeSafeJev {
            model: "jev-latest".to_string(),
        });
    }
    if read_secret("GEMINI_API_KEY").is_some() || read_secret("GOOGLE_API_KEY").is_some() {
        return Some(DecisionsBackend::GeminiDecisions {
            model: "gemini-decision-2".to_string(),
        });
    }
    if read_secret("OPENAI_API_KEY").is_some() {
        return Some(DecisionsBackend::OpenAiDecisions {
            model: DEFAULT_OPENAI_DECISIONS_MODEL.to_string(),
        });
    }
    None
}

/// Build the System One request payload for pre-triaging a single Execution Inbox entry.
pub fn build_inbox_pre_triage_request_body(
    backend: &DecisionsBackend,
    input: &InboxPreTriageInput,
) -> Value {
    let attention_options: Vec<(String, String)> = [
        ("informational", "Routine completed engineering work, tests, or low-risk hygiene update with no unresolved defects or product choices."),
        ("review_recommended", "Completed work with caveats/warnings, non-critical failure worth glancing at, or paused resource queue."),
        ("decision_required", "Needs the human operator's product direction, taste/flavor choice, external authorization, credential/host intervention, or active blocker resolution."),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();

    let severity_options: Vec<(String, String)> = [
        ("critical", "Live urgent blocker, active unanswered product decision blocking work, or critical host outage (e.g. disk full)."),
        ("high", "Important active failure, conflict, or external blocker that needs operator input soon."),
        ("normal", "Standard non-urgent review, paused queue, or informational update."),
        ("low", "Minor routine completion or historical/low-impact noise."),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();

    let questions = assemble_questions(
        backend,
        vec![
            (
                "attention_level",
                format_choice_question(
                    backend,
                    "attention_level",
                    "Classify how much human operator attention `entry` genuinely requires right now, considering `project_state`.",
                    &attention_options,
                ),
            ),
            (
                "recommended_severity",
                format_choice_question(
                    backend,
                    "recommended_severity",
                    "Select the appropriate operator-facing severity for `entry` based on real current urgency.",
                    &severity_options,
                ),
            ),
            (
                "likely_stale",
                format_boolean_question(
                    backend,
                    "likely_stale",
                    "Does `project_state` indicate that `entry` (e.g. an older failure, crash, or question) is likely already obsolete, superseded by newer completed work, or settled by recent operator answers?",
                    "Entry is likely outdated, already superseded by newer completed work items, or settled by a recent operator answer.",
                    "Entry still represents a current live issue, active decision, or unaddressed completion.",
                ),
            ),
            (
                "routine_completed_work",
                format_boolean_question(
                    backend,
                    "routine_completed_work",
                    "Is `entry` a routine completed engineering task with verified results and no unresolved product/direction choice for the operator?",
                    "Routine completed work item with no open product decision or live defect.",
                    "Not a routine completed work item, OR contains unresolved caveats/decisions requiring operator judgment.",
                ),
            ),
        ],
    );

    let state_val = json!({
        "entry": {
            "id": input.entry_id,
            "category": input.category,
            "current_severity": input.current_severity,
            "project_id": input.project_id,
            "title": input.title,
            "summary": input.summary.chars().take(480).collect::<String>(),
            "age_hours": (input.age_hours * 10.0).round() / 10.0,
        },
        "project_state": {
            "active_work": input.project_active_work,
            "recent_completed": input.project_recent_completed,
            "recent_operator_answers": input.recent_operator_answers,
        }
    });

    match backend {
        DecisionsBackend::OpenAiDecisions { model }
        | DecisionsBackend::GeminiDecisions { model } => {
            let input_str = serde_json::to_string(&state_val).unwrap_or_else(|_| "{}".to_string());
            json!({
                "model": model,
                "input": input_str,
                "questions": questions,
            })
        }
        DecisionsBackend::TypeSafeJev { model } => {
            json!({
                "model": model,
                "state": state_val,
                "questions": questions,
            })
        }
    }
}

/// Pure interpreter turning a System One inbox pre-triage JSON response into [`InboxPreTriageJudgment`].
pub fn interpret_inbox_pre_triage_response(
    backend: &DecisionsBackend,
    entry_id: &str,
    parsed: &Value,
) -> InboxPreTriageOutcome {
    let input_tokens = parsed
        .pointer("/usage/total_input_tokens")
        .or_else(|| parsed.pointer("/usage/input_tokens"))
        .or_else(|| parsed.pointer("/usageMetadata/totalInputTokens"))
        .or_else(|| parsed.pointer("/usageMetadata/promptTokenCount"))
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let Some(answers) = extract_answers_by_name(parsed) else {
        return InboxPreTriageOutcome::Failed("System One inbox response missing `answers`".into());
    };

    let att_obj = answers.get("attention_level");
    let att_str = att_obj
        .and_then(|v| v.get("choice").or_else(|| v.get("selectedOption")))
        .and_then(Value::as_str)
        .unwrap_or("review_recommended");
    let attention_level =
        InboxAttentionLevel::parse(att_str).unwrap_or(InboxAttentionLevel::ReviewRecommended);
    let attention_confidence = att_obj
        .and_then(|v| v.get("confidence"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);

    let sev_obj = answers.get("recommended_severity");
    let sev_str = sev_obj
        .and_then(|v| v.get("choice").or_else(|| v.get("selectedOption")))
        .and_then(Value::as_str)
        .unwrap_or("normal");
    let recommended_severity =
        InboxSeverity::parse_loose(sev_str).unwrap_or(InboxSeverity::Normal);
    let severity_confidence = sev_obj
        .and_then(|v| v.get("confidence"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);

    let likely_stale_prob = answers
        .get("likely_stale")
        .and_then(|v| v.get("noul").or_else(|| v.get("probability")))
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        .clamp(0.0, 1.0);

    let routine_completed_prob = answers
        .get("routine_completed_work")
        .and_then(|v| v.get("noul").or_else(|| v.get("probability")))
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        .clamp(0.0, 1.0);

    let model_used = parsed
        .get("model")
        .and_then(Value::as_str)
        .map(|m| {
            format!(
                "{}/{}",
                match backend {
                    DecisionsBackend::OpenAiDecisions { .. } => "openai-decisions",
                    DecisionsBackend::GeminiDecisions { .. } => "decisions",
                    DecisionsBackend::TypeSafeJev { .. } => "jev",
                },
                m
            )
        })
        .unwrap_or_else(|| backend.display_name());

    InboxPreTriageOutcome::Judged(InboxPreTriageJudgment {
        entry_id: entry_id.to_string(),
        attention_level,
        attention_confidence,
        recommended_severity,
        severity_confidence,
        likely_stale_prob,
        routine_completed_prob,
        model: model_used,
        input_tokens,
    })
}

/// Execute a single System One pre-triage call (respecting provider cooldown latches).
pub async fn triage_inbox_entry_with_decisions(
    backend: &DecisionsBackend,
    input: &InboxPreTriageInput,
) -> InboxPreTriageOutcome {
    if let Some(rec) = get_provider_quota_exhausted(backend.quota_pool()) {
        return InboxPreTriageOutcome::Failed(format!(
            "{} pool `{}` in cooldown ({:?}): {}",
            backend.kind_label(),
            rec.pool,
            rec.severity,
            rec.reason
        ));
    }

    let (url, api_key) = match backend {
        DecisionsBackend::OpenAiDecisions { .. } => {
            let Some(api_key) = read_secret("OPENAI_API_KEY") else {
                return InboxPreTriageOutcome::NotConfigured(
                    "OPENAI_API_KEY not set in ~/.config/anvil-agents/secrets.env or env".into(),
                );
            };
            let url = read_secret("OPENAI_DECISIONS_URL")
                .unwrap_or_else(|| DEFAULT_OPENAI_DECISIONS_URL.to_string());
            (url, api_key)
        }
        DecisionsBackend::GeminiDecisions { .. } => {
            let Some(api_key) =
                read_secret("GEMINI_API_KEY").or_else(|| read_secret("GOOGLE_API_KEY"))
            else {
                return InboxPreTriageOutcome::NotConfigured(
                    "GEMINI_API_KEY not set in ~/.config/anvil-agents/secrets.env or env".into(),
                );
            };
            let url = read_secret("GEMINI_DECISIONS_URL")
                .unwrap_or_else(|| DEFAULT_GEMINI_DECISIONS_URL.to_string());
            (url, api_key)
        }
        DecisionsBackend::TypeSafeJev { .. } => {
            let Some(api_key) = read_secret("TYPESAFE_API_KEY") else {
                return InboxPreTriageOutcome::NotConfigured(
                    "TYPESAFE_API_KEY not set in ~/.config/anvil-agents/secrets.env or env".into(),
                );
            };
            let url = read_secret("TYPESAFE_SYSTEMONE_URL")
                .unwrap_or_else(|| DEFAULT_TYPESAFE_SYSTEMONE_URL.to_string());
            (url, api_key)
        }
    };

    triage_inbox_entry_with_decisions_at_endpoint(backend, input, &url, &api_key, true).await
}

async fn triage_inbox_entry_with_decisions_at_endpoint(
    backend: &DecisionsBackend,
    input: &InboxPreTriageInput,
    url: &str,
    api_key: &str,
    manage_latch: bool,
) -> InboxPreTriageOutcome {
    let body = build_inbox_pre_triage_request_body(backend, input);
    let client = match Client::builder()
        .redirect(redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
    {
        Ok(c) => c,
        Err(e) => return InboxPreTriageOutcome::Failed(format!("HTTP client init failed: {e}")),
    };

    let req = match backend {
        DecisionsBackend::GeminiDecisions { .. } => client
            .post(url)
            .header("x-goog-api-key", api_key)
            .json(&body),
        DecisionsBackend::OpenAiDecisions { .. } | DecisionsBackend::TypeSafeJev { .. } => {
            client.post(url).bearer_auth(api_key).json(&body)
        }
    };

    let (status, bytes) = match req.send().await {
        Ok(resp) => {
            let st = resp.status();
            match resp.bytes().await {
                Ok(b) => (st, b.to_vec()),
                Err(e) => {
                    return InboxPreTriageOutcome::Failed(format!(
                        "{} response read failed: {e}",
                        backend.kind_label()
                    ));
                }
            }
        }
        Err(e) => {
            return InboxPreTriageOutcome::Failed(format!(
                "{} request failed: {e}",
                backend.kind_label()
            ));
        }
    };

    if !status.is_success() {
        let snippet = extract_http_error_summary(&bytes);
        let msg = format!(
            "{} returned HTTP {}: {}",
            backend.kind_label(),
            status.as_u16(),
            snippet
        );
        if manage_latch {
            let severity = classify_quota_exhaustion_error(&msg).or_else(|| match status.as_u16() {
                429 => Some(ExhaustionSeverity::TransientRateLimit),
                401 | 403 => Some(ExhaustionSeverity::AuthError),
                _ => None,
            });
            if let Some(sev) = severity {
                record_provider_quota_exhausted(backend.quota_pool(), &msg, sev);
            }
        }
        return InboxPreTriageOutcome::Failed(msg);
    }

    let parsed: Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => {
            return InboxPreTriageOutcome::Failed(format!(
                "{} returned invalid JSON: {e}",
                backend.kind_label()
            ));
        }
    };

    if manage_latch {
        clear_provider_quota_exhausted(backend.quota_pool());
    }

    interpret_inbox_pre_triage_response(backend, &input.entry_id, &parsed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use anvil_messages::{BurstId, FlushReason, MessageId, Sender};
    use anvil_projects::{Project, ProjectId, ProjectSnapshot, ProjectStack};
    use chrono::Utc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn sample_burst(text: &str) -> MessageBurst {
        let now = Utc::now();
        MessageBurst {
            id: BurstId::generate(),
            messages: vec![StoredMessage {
                id: MessageId::new("m1"),
                seq: 1,
                sender: Sender::User,
                content: text.into(),
                created_at: now,
                metadata: std::collections::BTreeMap::new(),
            }],
            flush_reason: FlushReason::ManualFlush,
            started_at: now,
            flushed_at: now,
        }
    }

    fn sample_global_context() -> GlobalProjectContext {
        let p1 = Project::new(ProjectId::new("world-economy"), "World Economy")
            .with_aliases(["world economy"])
            .with_summary("Macro economics research and interactive dashboard.");
        let p2 = Project::new(ProjectId::new("client-dashboard"), "Client Dashboard")
            .with_aliases(["client dashboard"])
            .with_summary("Bot user and admin management console.");
        GlobalProjectContext {
            projects: vec![
                ProjectSnapshot {
                    stack: ProjectStack::default(),
                    project: p1,
                },
                ProjectSnapshot {
                    stack: ProjectStack::default(),
                    project: p2,
                },
            ],
            ..Default::default()
        }
    }

    async fn spawn_mock_http_server(
        status_line: &'static str,
        response_body: String,
    ) -> (String, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let mut expected_total: Option<usize> = None;
            loop {
                let n = socket.read(&mut chunk).await.unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if expected_total.is_none()
                    && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    let headers_str = String::from_utf8_lossy(&buf[..pos]);
                    let content_len = headers_str
                        .lines()
                        .find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    expected_total = Some(pos + 4 + content_len);
                }
                if let Some(total) = expected_total
                    && buf.len() >= total
                {
                    break;
                }
            }
            let reply = format!(
                "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                response_body.len(),
                response_body
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
            String::from_utf8_lossy(&buf).to_string()
        });
        (format!("http://{addr}/test-endpoint"), handle)
    }

    #[test]
    fn parse_decisions_backend_detects_gemini_decisions_v1_v2_and_typesafe_jev() {
        assert_eq!(
            parse_decisions_backend("decisions/"),
            Some(DecisionsBackend::GeminiDecisions {
                model: "gemini-decision-2".into()
            })
        );
        assert_eq!(
            parse_decisions_backend("decisions/gemini-decision-2"),
            Some(DecisionsBackend::GeminiDecisions {
                model: "gemini-decision-2".into()
            })
        );
        assert_eq!(
            parse_decisions_backend("decisions/gemini-decision-1"),
            Some(DecisionsBackend::GeminiDecisions {
                model: "gemini-decision-1".into()
            })
        );
        assert_eq!(
            parse_decisions_backend("gemini-decision-2"),
            Some(DecisionsBackend::GeminiDecisions {
                model: "gemini-decision-2".into()
            })
        );
        assert_eq!(
            parse_decisions_backend("jev/jev-latest"),
            Some(DecisionsBackend::TypeSafeJev {
                model: "jev-latest".into()
            })
        );
        assert_eq!(
            parse_decisions_backend("typesafe/jev-preview"),
            Some(DecisionsBackend::TypeSafeJev {
                model: "jev-preview".into()
            })
        );
        assert_eq!(
            parse_decisions_backend("openai-decisions"),
            Some(DecisionsBackend::OpenAiDecisions {
                model: "gpt-6-luna".into()
            })
        );
        assert_eq!(
            parse_decisions_backend("openai-decisions/"),
            Some(DecisionsBackend::OpenAiDecisions {
                model: "gpt-6-luna".into()
            })
        );
        assert_eq!(
            parse_decisions_backend("openai-decisions/gpt-6-luna"),
            Some(DecisionsBackend::OpenAiDecisions {
                model: "gpt-6-luna".into()
            })
        );
        assert_eq!(
            parse_decisions_backend("decisions/gpt-6-luna"),
            Some(DecisionsBackend::OpenAiDecisions {
                model: "gpt-6-luna".into()
            })
        );
        assert_eq!(
            parse_decisions_backend("pi/google-ai-ultra/gemini-4-neon"),
            None
        );
    }

    #[test]
    fn request_schema_matches_official_gemini_and_typesafe_specs_and_omits_project_id_when_empty() {
        let burst = sample_burst("Check cluster node RAM usage");
        let empty_ctx = GlobalProjectContext::default();
        let populated_ctx = sample_global_context();

        // 1. Gemini Decisions API: `input` string, `true_description`/`false_description` on `noul`,
        //    and `project_id` omitted when 0 projects exist (Gemini requires 2..=255 options on `choice`).
        let gemini = DecisionsBackend::GeminiDecisions {
            model: "gemini-decision-2".into(),
        };
        let (empty_body, _) = build_decisions_request_body(&gemini, &burst, &[], &empty_ctx);
        assert_eq!(empty_body["model"], "gemini-decision-2");
        assert!(empty_body["input"].is_string());
        assert!(empty_body.get("state").is_none());
        assert!(empty_body["questions"].get("project_id").is_none());
        assert!(empty_body["questions"]["multi_intent"]["criteria"]["true_description"].is_string());
        assert!(empty_body["questions"]["multi_intent"]["criteria"].get("true").is_none());

        let (pop_body, key_map) = build_decisions_request_body(&gemini, &burst, &[], &populated_ctx);
        let proj_opts = pop_body["questions"]["project_id"]["criteria"]
            .as_object()
            .unwrap();
        assert!(proj_opts.len() >= 2);
        assert_eq!(
            key_map.get("world-economy").map(String::as_str),
            Some("world-economy")
        );

        // 2. TypeSafe Jev API: `state` JSON object, `true`/`false` on `noul`.
        let jev = DecisionsBackend::TypeSafeJev {
            model: "jev-latest".into(),
        };
        let (jev_body, _) = build_decisions_request_body(&jev, &burst, &[], &populated_ctx);
        assert_eq!(jev_body["model"], "jev-latest");
        assert!(jev_body["state"].is_object());
        assert!(jev_body.get("input").is_none());
        assert!(jev_body["questions"]["multi_intent"]["criteria"]["true"].is_string());
        assert!(
            jev_body["questions"]["multi_intent"]["criteria"]
                .get("true_description")
                .is_none()
        );

        // 3. OpenAI Decisions API: `input` string, array `questions` with `choices` + `predicate`.
        let openai = DecisionsBackend::OpenAiDecisions {
            model: "gpt-6-luna".into(),
        };
        let (oai_empty, _) = build_decisions_request_body(&openai, &burst, &[], &empty_ctx);
        assert_eq!(oai_empty["model"], "gpt-6-luna");
        assert!(oai_empty["input"].is_string());
        let oai_empty_qs = oai_empty["questions"].as_array().unwrap();
        assert!(!oai_empty_qs.iter().any(|q| q["name"] == "project_id"));
        assert!(
            oai_empty_qs
                .iter()
                .any(|q| q["name"] == "multi_intent" && q["type"] == "predicate")
        );
        let (oai_pop, _) = build_decisions_request_body(&openai, &burst, &[], &populated_ctx);
        let oai_pop_qs = oai_pop["questions"].as_array().unwrap();
        let proj_q = oai_pop_qs
            .iter()
            .find(|q| q["name"] == "project_id")
            .unwrap();
        assert_eq!(proj_q["type"], "choice");
        assert!(proj_q["choices"].as_array().unwrap().len() >= 2);
    }

    #[test]
    fn interpret_decisions_response_parses_official_gemini_usage_total_input_tokens() {
        let burst = sample_burst("How is world-economy doing right now?");
        let backend = DecisionsBackend::GeminiDecisions {
            model: "gemini-decision-2".into(),
        };
        // Exact official Gemini Decisions API wire response format from ai.google.dev/gemini-api/docs/decisions
        let resp = json!({
            "answers": {
                "lane": {
                    "type": "choice",
                    "choice": "project",
                    "probabilities": { "project": 0.992, "general": 0.005 },
                    "confidence": 0.992
                },
                "project_id": {
                    "type": "choice",
                    "choice": "world-economy",
                    "probabilities": { "world-economy": 0.995, "none": 0.005 },
                    "confidence": 0.995
                },
                "intent": {
                    "type": "choice",
                    "choice": "status_check",
                    "probabilities": { "status_check": 0.94, "question": 0.06 },
                    "confidence": 0.94
                },
                "multi_intent": { "type": "noul", "noul": 0.004, "confidence": 0.996 },
                "needs_deep_parsing": { "type": "noul", "noul": 0.003, "confidence": 0.997 }
            },
            "usage": {
                "total_input_tokens": 420,
                "input_tokens_by_modality": [{ "modality": "text", "tokens": 420 }],
                "total_output_tokens": 0,
                "total_tokens": 420
            }
        });
        match interpret_decisions_response(&backend, &burst, &resp) {
            DecisionsRouteOutcome::Routed { cut_burst, .. } => {
                assert_eq!(cut_burst.model, "decisions/gemini-decision-2");
                assert_eq!(cut_burst.clauses.len(), 1);
                assert_eq!(
                    cut_burst.clauses[0].subject,
                    ClauseSubject::Project {
                        label: "world-economy".into()
                    }
                );
                assert_eq!(cut_burst.clauses[0].intent, ClauseIntent::StatusCheck);
                assert_eq!(cut_burst.output_tokens, 0);
                assert_eq!(cut_burst.input_tokens, 420);
            }
            other => panic!("expected direct route, got {other:?}"),
        }
    }

    #[test]
    fn interpret_decisions_response_escalates_multi_intent_messages() {
        let burst = sample_burst("Check world-economy AND also swap quota strategist to Claude");
        let backend = DecisionsBackend::TypeSafeJev {
            model: "jev-latest".into(),
        };
        let resp = json!({
            "model": "jev-1.14.0",
            "answers": {
                "lane": { "type": "choice", "choice": "project", "confidence": 0.62 },
                "project_id": { "type": "choice", "choice": "world-economy", "confidence": 0.80 },
                "intent": { "type": "choice", "choice": "status_check", "confidence": 0.70 },
                "multi_intent": { "type": "noul", "noul": 0.88 },
                "needs_deep_parsing": { "type": "noul", "noul": 0.12 }
            },
            "usage": { "input_tokens": 310, "output_tokens": 240 }
        });
        match interpret_decisions_response(&backend, &burst, &resp) {
            DecisionsRouteOutcome::Escalate { input_tokens, .. } => {
                assert_eq!(input_tokens, 310);
            }
            other => panic!("expected escalation, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn wire_http_exchange_matches_gemini_decisions_and_typesafe_jev_specs() {
        let ctx = sample_global_context();

        // 1. Gemini Decisions API mock HTTP wire test
        let gemini_resp = json!({
            "answers": {
                "lane": { "type": "choice", "choice": "project", "probabilities": { "project": 0.98 }, "confidence": 0.98 },
                "project_id": { "type": "choice", "choice": "world-economy", "probabilities": { "world-economy": 0.99 }, "confidence": 0.99 },
                "intent": { "type": "choice", "choice": "status_check", "probabilities": { "status_check": 0.95 }, "confidence": 0.95 },
                "multi_intent": { "type": "noul", "noul": 0.004, "confidence": 0.996 },
                "needs_deep_parsing": { "type": "noul", "noul": 0.002, "confidence": 0.998 }
            },
            "usage": {
                "total_input_tokens": 512,
                "input_tokens_by_modality": [{ "modality": "text", "tokens": 512 }],
                "total_output_tokens": 0,
                "total_tokens": 512
            }
        })
        .to_string();
        let (url, handle) = spawn_mock_http_server("200 OK", gemini_resp).await;
        let gemini = DecisionsBackend::GeminiDecisions {
            model: "gemini-decision-2".into(),
        };
        let burst = sample_burst("How is world-economy doing right now?");
        let out = try_route_burst_with_decisions_at_endpoint(
            &gemini,
            &burst,
            &[],
            &ctx,
            &url,
            "fake-gemini-key",
            false,
        )
        .await;
        let raw_req = handle.await.unwrap();
        assert!(raw_req.to_ascii_lowercase().contains("x-goog-api-key: fake-gemini-key"));
        assert!(raw_req.contains("\"model\":\"gemini-decision-2\""));
        assert!(raw_req.contains("\"true_description\""));
        match out {
            DecisionsRouteOutcome::Routed { cut_burst, .. } => {
                assert_eq!(cut_burst.input_tokens, 512);
                assert_eq!(cut_burst.output_tokens, 0);
                assert_eq!(
                    cut_burst.clauses[0].subject,
                    ClauseSubject::Project {
                        label: "world-economy".into()
                    }
                );
            }
            other => panic!("expected Gemini Routed, got {other:?}"),
        }

        // 2. TypeSafe Jev mock HTTP wire test
        let jev_resp = json!({
            "model": "jev-1.14.0",
            "answers": {
                "lane": { "type": "choice", "choice": "quota_strategist", "probabilities": { "quota_strategist": 0.99 }, "confidence": 0.99 },
                "project_id": { "type": "choice", "choice": "none", "probabilities": { "none": 0.95 }, "confidence": 0.95 },
                "intent": { "type": "choice", "choice": "new_work", "probabilities": { "new_work": 0.94 }, "confidence": 0.94 },
                "multi_intent": { "type": "noul", "noul": 0.04 },
                "needs_deep_parsing": { "type": "noul", "noul": 0.05 }
            },
            "usage": { "input_tokens": 1730, "output_tokens": 280 }
        })
        .to_string();
        let (url, handle) = spawn_mock_http_server("200 OK", jev_resp).await;
        let jev = DecisionsBackend::TypeSafeJev {
            model: "jev-latest".into(),
        };
        let burst = sample_burst("Rotate our building models to save Codex quota");
        let out = try_route_burst_with_decisions_at_endpoint(
            &jev,
            &burst,
            &[],
            &ctx,
            &url,
            "fake-jev-key",
            false,
        )
        .await;
        let raw_req = handle.await.unwrap();
        assert!(raw_req.to_ascii_lowercase().contains("authorization: bearer fake-jev-key"));
        assert!(raw_req.contains("\"model\":\"jev-latest\""));
        assert!(raw_req.contains("\"state\":{"));
        match out {
            DecisionsRouteOutcome::Routed { cut_burst, .. } => {
                assert_eq!(cut_burst.model, "jev/jev-1.14.0");
                assert_eq!(cut_burst.input_tokens, 1730);
                assert_eq!(cut_burst.output_tokens, 280);
                assert!(matches!(
                    cut_burst.clauses[0].subject,
                    ClauseSubject::QuotaStrategist { .. }
                ));
            }
            other => panic!("expected Jev Routed, got {other:?}"),
        }

        // 3. OpenAI Decisions API mock HTTP wire test (exact live array `answers` format)
        let oai_resp = json!({
            "model": "gpt-6-luna",
            "answers": [
                {
                    "type": "choice",
                    "name": "lane",
                    "choice": "project",
                    "probabilities": [{ "value": "project", "probability": 0.91 }],
                    "confidence": 0.89
                },
                {
                    "type": "choice",
                    "name": "project_id",
                    "choice": "world-economy",
                    "probabilities": [{ "value": "world-economy", "probability": 1.0 }],
                    "confidence": 1.0
                },
                {
                    "type": "choice",
                    "name": "intent",
                    "choice": "status_check",
                    "probabilities": [{ "value": "status_check", "probability": 0.86 }],
                    "confidence": 0.84
                },
                { "type": "predicate", "name": "multi_intent", "probability": 0.0 },
                { "type": "predicate", "name": "needs_deep_parsing", "probability": 0.0 }
            ],
            "usage": {
                "input_tokens": 893,
                "output_tokens": 0,
                "total_tokens": 893
            }
        })
        .to_string();
        let (url, handle) = spawn_mock_http_server("200 OK", oai_resp).await;
        let oai = DecisionsBackend::OpenAiDecisions {
            model: "gpt-6-luna".into(),
        };
        let burst = sample_burst("How is world-economy doing right now?");
        let out = try_route_burst_with_decisions_at_endpoint(
            &oai,
            &burst,
            &[],
            &ctx,
            &url,
            "fake-openai-key",
            false,
        )
        .await;
        let raw_req = handle.await.unwrap();
        assert!(
            raw_req
                .to_ascii_lowercase()
                .contains("authorization: bearer fake-openai-key")
        );
        assert!(raw_req.contains("\"model\":\"gpt-6-luna\""));
        assert!(raw_req.contains("\"type\":\"predicate\""));
        assert!(raw_req.contains("\"choices\":["));
        match out {
            DecisionsRouteOutcome::Routed { cut_burst, .. } => {
                assert_eq!(cut_burst.model, "openai-decisions/gpt-6-luna");
                assert_eq!(cut_burst.input_tokens, 893);
                assert_eq!(cut_burst.output_tokens, 0);
                assert_eq!(
                    cut_burst.clauses[0].subject,
                    ClauseSubject::Project {
                        label: "world-economy".into()
                    }
                );
                assert_eq!(cut_burst.clauses[0].intent, ClauseIntent::StatusCheck);
            }
            other => panic!("expected OpenAI Decisions Routed, got {other:?}"),
        }

        // 4. Gemini safety block HTTP 400 error parsing
        let safety_err = json!({
            "error": {
                "code": "safety",
                "message": "Request blocked due to safety violations."
            }
        })
        .to_string();
        let (url, _handle) = spawn_mock_http_server("400 Bad Request", safety_err).await;
        let out = try_route_burst_with_decisions_at_endpoint(
            &gemini,
            &burst,
            &[],
            &ctx,
            &url,
            "fake-gemini-key",
            false,
        )
        .await;
        match out {
            DecisionsRouteOutcome::Failed(msg) => {
                assert!(msg.contains("HTTP 400"));
                assert!(msg.contains("[safety]"));
            }
            other => panic!("expected Failed on HTTP 400 safety block, got {other:?}"),
        }
    }

    #[tokio::test]
    #[ignore = "Hits live TypeSafe Jev / Gemini Decisions APIs when credentials are supplied via env"]
    async fn live_decisions_api_smoke_test() {
        let ctx = sample_global_context();
        if std::env::var("TYPESAFE_API_KEY").is_ok() {
            let jev = DecisionsBackend::TypeSafeJev {
                model: "jev-latest".into(),
            };
            let clear = try_route_burst_with_decisions_direct(
                &jev,
                &sample_burst("How is world-economy doing right now?"),
                &[],
                &ctx,
            )
            .await;
            match clear {
                DecisionsRouteOutcome::Routed { cut_burst, .. } => {
                    assert_eq!(
                        cut_burst.clauses[0].subject,
                        ClauseSubject::Project {
                            label: "world-economy".into()
                        }
                    );
                    assert!(cut_burst.input_tokens > 0);
                }
                other => panic!("live Jev clear project route failed: {other:?}"),
            }
            let quota = try_route_burst_with_decisions_direct(
                &jev,
                &sample_burst("Please rotate our building models to save Codex quota"),
                &[],
                &ctx,
            )
            .await;
            assert!(matches!(
                quota,
                DecisionsRouteOutcome::Routed { ref cut_burst, .. }
                if matches!(cut_burst.clauses[0].subject, ClauseSubject::QuotaStrategist { .. })
            ));
            let multi = try_route_burst_with_decisions_direct(
                &jev,
                &sample_burst("Check world-economy status AND ALSO adopt /tmp/demo-app AND pause quota pacing"),
                &[],
                &ctx,
            )
            .await;
            assert!(matches!(multi, DecisionsRouteOutcome::Escalate { .. }));
        }
        if std::env::var("GEMINI_API_KEY").is_ok() || std::env::var("GOOGLE_API_KEY").is_ok() {
            let gemini = DecisionsBackend::GeminiDecisions {
                model: "gemini-decision-2".into(),
            };
            let clear = try_route_burst_with_decisions_direct(
                &gemini,
                &sample_burst("How is world-economy doing right now?"),
                &[],
                &ctx,
            )
            .await;
            match clear {
                DecisionsRouteOutcome::Routed { cut_burst, .. } => {
                    assert_eq!(
                        cut_burst.clauses[0].subject,
                        ClauseSubject::Project {
                            label: "world-economy".into()
                        }
                    );
                    assert!(cut_burst.input_tokens > 0);
                    assert_eq!(cut_burst.output_tokens, 0);
                }
                other => panic!("live Gemini Decisions clear project route failed: {other:?}"),
            }
            let multi = try_route_burst_with_decisions_direct(
                &gemini,
                &sample_burst("Check world-economy status AND ALSO adopt /tmp/demo-app AND pause quota pacing"),
                &[],
                &ctx,
            )
            .await;
            assert!(matches!(multi, DecisionsRouteOutcome::Escalate { .. }));
        }
    }

    #[tokio::test]
    async fn inbox_pre_triage_supports_jev_and_gemini_decisions_wire_formats() {
        let input = InboxPreTriageInput {
            entry_id: "failed_work:hazy-trade:wi-49".into(),
            category: "failed_task".into(),
            current_severity: "high".into(),
            project_id: Some("hazy-trade".into()),
            title: "Failed: Audit hazy-trade execution (wi-49)".into(),
            summary: "Interrupted on ubuntu-wsl while compiling tests.".into(),
            age_hours: 42.0,
            project_active_work: vec![],
            project_recent_completed: vec![
                "wi-66: Fix remaining integration tests".into(),
                "wi-65: Fix active integration test targets".into(),
            ],
            recent_operator_answers: vec![],
        };

        let jev = DecisionsBackend::TypeSafeJev {
            model: "jev-latest".into(),
        };
        let jev_body = build_inbox_pre_triage_request_body(&jev, &input);
        assert!(jev_body.get("state").is_some());
        assert!(jev_body.pointer("/questions/likely_stale/criteria/true").is_some());

        let gemini = DecisionsBackend::GeminiDecisions {
            model: "gemini-decision-2".into(),
        };
        let gem_body = build_inbox_pre_triage_request_body(&gemini, &input);
        assert!(gem_body.get("input").and_then(Value::as_str).is_some());
        assert!(
            gem_body
                .pointer("/questions/likely_stale/criteria/true_description")
                .is_some()
        );

        let mock_resp = json!({
            "model": "jev-latest",
            "usage": { "input_tokens": 185, "output_tokens": 0 },
            "answers": {
                "attention_level": { "choice": "informational", "confidence": 0.91 },
                "recommended_severity": { "choice": "low", "confidence": 0.88 },
                "likely_stale": { "noul": 0.94 },
                "routine_completed_work": { "noul": 0.08 }
            }
        });
        let (url, server) = spawn_mock_http_server("200 OK", mock_resp.to_string()).await;
        let outcome =
            triage_inbox_entry_with_decisions_at_endpoint(&jev, &input, &url, "ts-test-key", false)
                .await;
        let _raw_req = server.await.unwrap();
        match outcome {
            InboxPreTriageOutcome::Judged(j) => {
                assert_eq!(j.entry_id, "failed_work:hazy-trade:wi-49");
                assert_eq!(j.attention_level, InboxAttentionLevel::Informational);
                assert_eq!(j.recommended_severity, InboxSeverity::Low);
                assert!(j.likely_stale_prob > 0.9);
                assert!(j.routine_completed_prob < 0.2);
                assert_eq!(j.input_tokens, 185);
            }
            other => panic!("expected Judged outcome, got {other:?}"),
        }

        // 3. OpenAI Decisions API inbox pre-triage wire test (exact array format)
        let oai = DecisionsBackend::OpenAiDecisions {
            model: "gpt-6-luna".into(),
        };
        let oai_body = build_inbox_pre_triage_request_body(&oai, &input);
        assert!(oai_body.get("input").and_then(Value::as_str).is_some());
        let oai_qs = oai_body["questions"].as_array().unwrap();
        assert_eq!(oai_qs.len(), 4);
        assert!(
            oai_qs
                .iter()
                .any(|q| q["name"] == "attention_level" && q["choices"].is_array())
        );
        assert!(
            oai_qs
                .iter()
                .any(|q| q["name"] == "likely_stale" && q["type"] == "predicate")
        );

        let oai_mock_resp = json!({
            "model": "gpt-6-luna",
            "answers": [
                {
                    "type": "choice",
                    "name": "attention_level",
                    "choice": "informational",
                    "probabilities": [
                        { "value": "informational", "probability": 0.92 },
                        { "value": "review_recommended", "probability": 0.06 },
                        { "value": "decision_required", "probability": 0.02 }
                    ],
                    "confidence": 0.89
                },
                {
                    "type": "choice",
                    "name": "recommended_severity",
                    "choice": "low",
                    "probabilities": [
                        { "value": "low", "probability": 0.90 },
                        { "value": "normal", "probability": 0.10 }
                    ],
                    "confidence": 0.85
                },
                { "type": "predicate", "name": "likely_stale", "probability": 0.93 },
                { "type": "predicate", "name": "routine_completed_work", "probability": 0.05 }
            ],
            "usage": {
                "input_tokens": 360,
                "output_tokens": 0,
                "total_tokens": 360
            }
        });
        let (oai_url, oai_server) =
            spawn_mock_http_server("200 OK", oai_mock_resp.to_string()).await;
        let oai_outcome = triage_inbox_entry_with_decisions_at_endpoint(
            &oai,
            &input,
            &oai_url,
            "oai-test-key",
            false,
        )
        .await;
        let raw_oai_req = oai_server.await.unwrap();
        assert!(
            raw_oai_req
                .to_ascii_lowercase()
                .contains("authorization: bearer oai-test-key")
        );
        match oai_outcome {
            InboxPreTriageOutcome::Judged(j) => {
                assert_eq!(j.model, "openai-decisions/gpt-6-luna");
                assert_eq!(j.attention_level, InboxAttentionLevel::Informational);
                assert_eq!(j.recommended_severity, InboxSeverity::Low);
                assert!(j.likely_stale_prob > 0.9);
                assert!(j.routine_completed_prob < 0.2);
                assert_eq!(j.input_tokens, 360);
            }
            other => panic!("expected OpenAI Decisions Judged outcome, got {other:?}"),
        }
    }
}
