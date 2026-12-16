//! Specialized System One / Decisions API routing adapter for the Anvil Categorizer (`SLOT_CATEGORIZER`).
//!
//! Supports BOTH:
//! - **Google Gemini Decisions API** (`decisions/gemini-decision-1` via `POST /v1beta/decisions`,
//!   authenticated by `GEMINI_API_KEY` or `GOOGLE_API_KEY`) — evaluates parallel `choice`/`noul`/`score`
//!   questions over shared input in a single pass with **zero generated output tokens**.
//! - **TypeSafe Jev System One API** (`jev/jev-latest` via `POST https://api.typesafe.ai/v1/systemone`,
//!   authenticated by `TYPESAFE_API_KEY`) — evaluates parallel `choice`/`noul`/`score` judgments with
//!   calibrated probabilities and confidence scores.
//!
//! Follows the TypeSafe System One **Route + Verify & Escalate** pattern:
//! - Clean single-intent messages with high calibrated confidence route immediately (`0` output tokens).
//! - Multi-intent bursts, new-project creation/adoption paths, specific work-ID steering, or low-confidence
//!   ambiguous messages escalate seamlessly to the full generative LLM fallback so accuracy is never degraded.

use std::time::Duration;

use anvil_messages::{MessageBurst, StoredMessage};
use anvil_projects::GlobalProjectContext;
use reqwest::{Client, redirect};
use serde_json::{Map, Value, json};

use crate::model_factory::{default_secrets_env_path, parse_env_file_value};
use crate::types::{ClauseConfidence, ClauseIntent, ClauseSubject, CutBurst, CutClause};

const DEFAULT_GEMINI_DECISIONS_URL: &str =
    "https://generativelanguage.googleapis.com/v1beta/decisions";
const DEFAULT_TYPESAFE_SYSTEMONE_URL: &str = "https://api.typesafe.ai/v1/systemone";

/// Verbatim specification of the System One questions sent to Gemini Decisions API (`gemini-decision-1`)
/// and TypeSafe Jev (`jev-latest`) when configured on the Categorizer / Router building.
/// Exposed in Anvil's System Prompts & Context Inspector so ZERO routing logic is hidden.
pub const DECISIONS_ROUTER_PROMPT_SPEC: &str = r#"System One / Decisions API Router Specification (`decisions/gemini-decision-1` | `jev/jev-latest`):

Evaluates 5 parallel typed judgments over `{ incoming_messages, recent_chat_tail, registered_projects }` in one forward pass (0 generated output tokens on Gemini Decisions API):

1. `lane` (`choice`):
   - `project`: Work, coding, bug fix, feature, status check, or question specifically about one registered project.
   - `general`: General software/world question or conversational chat not targeting a specific tracked project or daemon ops.
   - `system_ops`: Host/cluster ops, quotas/credits check, node resources, logs, daemons, services, or system configuration.
   - `goal_director`: Defining, editing, listing, or reprioritizing studio-wide Global Goals.
   - `quota_strategist`: Managing subscription quota pacing, cram curves, model selection/swaps across buildings or builders, model expertise KB, or vetoing/running quota dispatches.
   - `human_trier`: Requesting live black-box exploratory QA testing of a running app/UI.
   - `new_project`: Creating a brand-new project or adopting an existing local filesystem repo.
   - `discover_project`: Searching the local filesystem to find an untracked repo/project.
   - `unsure`: Ambiguous intent or unclear project target.

2. `project_id` (`choice` over all registered project IDs + `none`):
   - Picks the exact registered project referenced by the incoming message (or `none` if no registered project applies).

3. `intent` (`choice`):
   - `new_work` | `steer` | `amend` | `cancel` | `question` | `status_check` | `fluff`

4. `multi_intent` (`noul`):
   - Does the incoming burst ask for two or more distinct unrelated actions, or target multiple different projects?

5. `needs_deep_parsing` (`noul`):
   - Does the message contain a local filesystem path, ask to create/adopt/discover a project, reference a specific work item ID (`wi-*`), require splitting/rewriting a complex directive, or remain ambiguous?

Escalation Policy (never degrades accuracy):
- Routes immediately in 0 output tokens ONLY when `multi_intent < 0.45`, `needs_deep_parsing < 0.45`, `lane.confidence >= 0.70`, `lane` is not `new_project`/`discover_project`/`unsure`, and (for `project`/`human_trier`) `project_id != "none"` with `confidence >= 0.65`.
- Otherwise escalates automatically to the fallback generative LLM Categorizer."#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecisionsBackend {
    GeminiDecisions { model: String },
    TypeSafeJev { model: String },
}

impl DecisionsBackend {
    pub fn display_name(&self) -> String {
        match self {
            Self::GeminiDecisions { model } => format!("decisions/{model}"),
            Self::TypeSafeJev { model } => format!("jev/{model}"),
        }
    }

    pub fn kind_label(&self) -> &'static str {
        match self {
            Self::GeminiDecisions { .. } => "gemini-decisions-api",
            Self::TypeSafeJev { .. } => "typesafe-jev-systemone",
        }
    }
}

/// Detect whether `model_spec` selects a System One / Decisions API routing primitive.
pub fn parse_decisions_backend(model_spec: &str) -> Option<DecisionsBackend> {
    let trimmed = model_spec.trim();
    let lower = trimmed.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("decisions/") {
        let model = if rest.trim().is_empty() {
            "gemini-decision-1".to_string()
        } else {
            trimmed[trimmed.len() - rest.len()..].trim().to_string()
        };
        return Some(DecisionsBackend::GeminiDecisions { model });
    }
    if lower == "gemini-decision-1" || lower.starts_with("gemini-decision-") {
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
    if lower == "jev-latest" || lower == "jev-preview" {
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
    if let Some(sp) = default_secrets_env_path()
        && let Some(val) = parse_env_file_value(&sp, key)
    {
        return Some(val);
    }
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn build_questions_spec(global_context: &GlobalProjectContext) -> Value {
    let mut project_criteria = Map::new();
    project_criteria.insert(
        "none".to_string(),
        Value::String("No specific registered project is referenced.".to_string()),
    );
    for p in &global_context.projects {
        let desc = if p.project.summary.trim().is_empty() {
            format!("Registered project '{}' ({})", p.project.name, p.project.id)
        } else {
            format!(
                "Registered project '{}' ({}): {}",
                p.project.name,
                p.project.id,
                p.project.summary.chars().take(120).collect::<String>()
            )
        };
        project_criteria.insert(p.project.id.as_str().to_string(), Value::String(desc));
    }

    json!({
        "lane": {
            "type": "choice",
            "instructions": "Select the single best Anvil Agents routing lane for the incoming user message(s).",
            "criteria": {
                "project": "Coding work, bug fix, feature request, status check, or question targeting one registered project.",
                "general": "General question or conversation not targeting a specific tracked project, ops, goals, or quota strategy.",
                "system_ops": "Daemon/cluster health, node CPU/RAM/disk, subscription quota readout, logs, services, or host operations.",
                "goal_director": "Creating, editing, listing, or prioritizing studio-wide Global Goals.",
                "quota_strategist": "Quota pacing, cram mode, model selection/swaps across buildings or builders, model expertise KB, or vetoing/executing quota dispatches.",
                "human_trier": "Asking for live black-box exploratory QA testing of a running app or UI.",
                "new_project": "Asking to create a brand-new project or adopt an existing local repository path.",
                "discover_project": "Asking to search the machine/filesystem to discover an untracked project.",
                "unsure": "Ambiguous intent or missing required project target."
            }
        },
        "project_id": {
            "type": "choice",
            "instructions": "Which registered project (if any) does the incoming user message refer to?",
            "criteria": Value::Object(project_criteria)
        },
        "intent": {
            "type": "choice",
            "instructions": "What action intent best describes the incoming user message?",
            "criteria": {
                "new_work": "Requesting new implementation, fix, audit, QA run, or action.",
                "steer": "Guiding or adjusting currently running work.",
                "amend": "Updating an existing queued task.",
                "cancel": "Stopping or cancelling work or a pending dispatch.",
                "question": "Asking a question expecting an explanation or answer.",
                "status_check": "Checking progress, status, or recent results.",
                "fluff": "Pure acknowledgement, thanks, or greeting with no work requested."
            }
        },
        "multi_intent": {
            "type": "noul",
            "instructions": "Does the incoming burst contain two or more distinct unrelated intents or target multiple different projects that must be split into separate clauses?"
        },
        "needs_deep_parsing": {
            "type": "noul",
            "instructions": "Does the message include a local filesystem path, request creating/adopting/discovering a project, target a specific work item ID (like wi-12), or remain ambiguous enough to need a full generative LLM parser?"
        }
    })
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
        .map(|p| {
            json!({
                "id": p.project.id.as_str(),
                "name": p.project.name,
                "summary": p.project.summary.chars().take(120).collect::<String>()
            })
        })
        .collect();
    json!({
        "incoming_messages": incoming,
        "recent_chat_tail": recent,
        "registered_projects": projects
    })
}

/// Evaluate a [`MessageBurst`] using Gemini Decisions API or TypeSafe Jev System One API.
pub async fn try_route_burst_with_decisions(
    backend: &DecisionsBackend,
    burst: &MessageBurst,
    history_tail: &[StoredMessage],
    global_context: &GlobalProjectContext,
) -> DecisionsRouteOutcome {
    let questions = build_questions_spec(global_context);
    let state_val = build_state_payload(burst, history_tail, global_context);

    let client = match Client::builder()
        .redirect(redirect::Policy::none())
        .timeout(Duration::from_secs(20))
        .build()
    {
        Ok(c) => c,
        Err(e) => return DecisionsRouteOutcome::Failed(format!("HTTP client init failed: {e}")),
    };

    let (status, bytes) = match backend {
        DecisionsBackend::GeminiDecisions { model } => {
            let Some(api_key) = read_secret("GEMINI_API_KEY")
                .or_else(|| read_secret("GOOGLE_API_KEY"))
            else {
                return DecisionsRouteOutcome::NotConfigured(
                    "GEMINI_API_KEY not set in ~/.config/anvil-agents/secrets.env or env".into(),
                );
            };
            let url = read_secret("GEMINI_DECISIONS_URL")
                .unwrap_or_else(|| DEFAULT_GEMINI_DECISIONS_URL.to_string());
            let input_str =
                serde_json::to_string(&state_val).unwrap_or_else(|_| "{}".to_string());
            let body = json!({
                "model": model,
                "input": input_str,
                "questions": questions,
            });
            match client
                .post(&url)
                .header("x-goog-api-key", api_key)
                .json(&body)
                .send()
                .await
            {
                Ok(resp) => {
                    let st = resp.status();
                    match resp.bytes().await {
                        Ok(b) => (st, b.to_vec()),
                        Err(e) => {
                            return DecisionsRouteOutcome::Failed(format!(
                                "Gemini Decisions read failed: {e}"
                            ));
                        }
                    }
                }
                Err(e) => {
                    return DecisionsRouteOutcome::Failed(format!(
                        "Gemini Decisions request failed: {e}"
                    ));
                }
            }
        }
        DecisionsBackend::TypeSafeJev { model } => {
            let Some(api_key) = read_secret("TYPESAFE_API_KEY") else {
                return DecisionsRouteOutcome::NotConfigured(
                    "TYPESAFE_API_KEY not set in ~/.config/anvil-agents/secrets.env or env".into(),
                );
            };
            let url = read_secret("TYPESAFE_SYSTEMONE_URL")
                .unwrap_or_else(|| DEFAULT_TYPESAFE_SYSTEMONE_URL.to_string());
            let body = json!({
                "model": model,
                "state": state_val,
                "questions": questions,
            });
            match client
                .post(&url)
                .bearer_auth(api_key)
                .json(&body)
                .send()
                .await
            {
                Ok(resp) => {
                    let st = resp.status();
                    match resp.bytes().await {
                        Ok(b) => (st, b.to_vec()),
                        Err(e) => {
                            return DecisionsRouteOutcome::Failed(format!(
                                "TypeSafe Jev read failed: {e}"
                            ));
                        }
                    }
                }
                Err(e) => {
                    return DecisionsRouteOutcome::Failed(format!(
                        "TypeSafe Jev request failed: {e}"
                    ));
                }
            }
        }
    };

    if !status.is_success() {
        let snippet: String = String::from_utf8_lossy(&bytes)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(220)
            .collect();
        return DecisionsRouteOutcome::Failed(format!(
            "{} returned HTTP {}: {}",
            backend.kind_label(),
            status.as_u16(),
            snippet
        ));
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

    interpret_decisions_response(backend, burst, &parsed)
}

/// Pure interpreter turning a Gemini Decisions API / TypeSafe Jev JSON response into either a
/// direct 0-output-token [`CutBurst`] or an explicit escalation to the generative fallback.
pub fn interpret_decisions_response(
    backend: &DecisionsBackend,
    burst: &MessageBurst,
    parsed: &Value,
) -> DecisionsRouteOutcome {
    let input_tokens = parsed
        .pointer("/usage/input_tokens")
        .or_else(|| parsed.pointer("/usageMetadata/promptTokenCount"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output_tokens = parsed
        .pointer("/usage/output_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let Some(answers) = parsed.get("answers").and_then(Value::as_object) else {
        return DecisionsRouteOutcome::Escalate {
            reason: "System One response missing `answers` map".into(),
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
        .and_then(|v| v.get("choice"))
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

    let proj_obj = answers.get("project_id");
    let proj_choice = proj_obj
        .and_then(|v| v.get("choice"))
        .and_then(Value::as_str)
        .unwrap_or("none");
    let proj_conf = proj_obj
        .and_then(|v| v.get("confidence"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);

    let intent_str = answers
        .get("intent")
        .and_then(|v| v.get("choice"))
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
            let pref = (proj_choice != "none" && proj_conf >= 0.60).then(|| proj_choice.to_string());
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
        .map(|m| format!("{}/{}", match backend {
            DecisionsBackend::GeminiDecisions { .. } => "decisions",
            DecisionsBackend::TypeSafeJev { .. } => "jev",
        }, m))
        .unwrap_or_else(|| backend.display_name());

    let reasoning = format!(
        "System One ({}) routed lane={lane} (conf={lane_conf:.2}), project={proj_choice} (conf={proj_conf:.2}), intent={intent_str}, multi_intent={multi_prob:.2} in 1 pass.",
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
        },
        telemetry_summary: reasoning,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anvil_messages::{BurstId, FlushReason, MessageId, Sender};
    use chrono::Utc;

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

    #[test]
    fn parse_decisions_backend_detects_gemini_decisions_and_typesafe_jev() {
        assert_eq!(
            parse_decisions_backend("decisions/gemini-decision-1"),
            Some(DecisionsBackend::GeminiDecisions {
                model: "gemini-decision-1".into()
            })
        );
        assert_eq!(
            parse_decisions_backend("jev/jev-latest"),
            Some(DecisionsBackend::TypeSafeJev {
                model: "jev-latest".into()
            })
        );
        assert_eq!(parse_decisions_backend("pi/google-ai-ultra/gemini-4-neon"), None);
    }

    #[test]
    fn interpret_decisions_response_routes_clear_project_intent_with_zero_output_tokens() {
        let burst = sample_burst("How is world-economy doing right now?");
        let backend = DecisionsBackend::GeminiDecisions {
            model: "gemini-decision-1".into(),
        };
        let resp = json!({
            "answers": {
                "lane": { "type": "choice", "choice": "project", "confidence": 0.94 },
                "project_id": { "type": "choice", "choice": "world-economy", "confidence": 0.96 },
                "intent": { "type": "choice", "choice": "status_check", "confidence": 0.91 },
                "multi_intent": { "type": "noul", "noul": 0.04 },
                "needs_deep_parsing": { "type": "noul", "noul": 0.05 }
            },
            "usageMetadata": { "promptTokenCount": 420 }
        });
        match interpret_decisions_response(&backend, &burst, &resp) {
            DecisionsRouteOutcome::Routed { cut_burst, .. } => {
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
            "model": "jev-latest",
            "answers": {
                "lane": { "type": "choice", "choice": "project", "confidence": 0.62 },
                "project_id": { "type": "choice", "choice": "world-economy", "confidence": 0.80 },
                "intent": { "type": "choice", "choice": "status_check", "confidence": 0.70 },
                "multi_intent": { "type": "noul", "noul": 0.88 },
                "needs_deep_parsing": { "type": "noul", "noul": 0.12 }
            },
            "usage": { "input_tokens": 310, "output_tokens": 0 }
        });
        assert!(matches!(
            interpret_decisions_response(&backend, &burst, &resp),
            DecisionsRouteOutcome::Escalate { .. }
        ));
    }
}
