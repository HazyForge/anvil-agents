//! Operator-governed Entity Attached Tool Registry & canonical built-in handlers.
//!
//! Enables attaching specialized tools — together with rich, entity-scoped `usage_context`
//! instructions — exclusively to individual agent entities (such as `project_manager:anvil-agents`)
//! without leaking schemas or prompt tokens to other Project Managers or hardcoding project IDs
//! inside `anvil-project-manager`.
//!
//! Supported attachment backends:
//! 1. **Built-in runtime handlers (`EntityAttachedToolKind::Builtin`)** — canonical Rust handlers
//!    registered in [`builtin_attachable_tools_catalog`], starting with `self_update_from_source`
//!    (pre-attached by default ONLY to `project_manager:anvil-agents`, with cooperative active-agent
//!    stopping-point coordination, synchronous release builds, transient worker draining, detached
//!    `.prev`-backed swap + health verification + automatic rollback, and post-boot verification).
//! 2. **Operator-defined project command tools (`EntityAttachedToolKind::Command`)** — arbitrary
//!    project-scoped executable commands/scripts attached by the human operator to any project's PM
//!    with typed JSON Schema arguments (`ANVIL_TOOL_ARGS_JSON` / `ANVIL_ARG_*`), workspace-bounded
//!    working directory, timeout, optional detached execution, and custom `usage_context`.
//!
//! Security invariant:
//! - Only `SettingActor::Operator` (or built-in default policy) may attach, edit, toggle, or delete
//!   entity tools. Autonomous agents can NEVER self-attach or modify executable tools.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anvil_categorizer::CategorizerEvent;
use anvil_project_manager::{ProjectAttachedToolsPort, ResolvedAttachedTool};
use anvil_projects::{ProjectId, ProjectSignalPacket, ProjectSignalSourceKind};
use anvil_protocol::{
    BuiltinAttachedToolCatalogEntryDto, EntityAttachedToolDto, EntityAttachedToolKind,
    NodeBuildInfo, ProductSpecApplyMode, ProductSpecChangeCardDto, ProductSpecChangeKind,
    ProductSpecChangeResolutionAction, QuestionAnswerDto, QuestionOptionDto, QuestionPromptDto,
    QuestionPromptSource, QuestionPromptStatus, ResolveProductSpecChangeRequestDto, SettingActor,
    StageProductSpecChangeRequestDto, StructuredQuestionDto, UpsertEntityAttachedToolRequestDto,
};
use anvil_tools::ProjectManagerTool;
use anvil_workers::DispatchMode;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::sync::broadcast;
use tracing::{info, warn};
use uuid::Uuid;

/// Exact Question Card identifier and option labels used by `manage_product_spec`
/// change/conflict proposals (`H6`, `wi-54`). Approval matches strictly on exact selected option
/// labels — never substring-matching arbitrary `other_text`.
pub const PRODUCT_SPEC_AMENDMENT_QUESTION_ID: &str = "spec_amendment_decision";
pub const PRODUCT_SPEC_APPROVE_OPTION_LABEL: &str = "Approve & write to docs/PRODUCT_SPEC.md";
pub const PRODUCT_SPEC_EDIT_APPROVE_OPTION_LABEL: &str = "Edit & apply to docs/PRODUCT_SPEC.md";
pub const PRODUCT_SPEC_REJECT_OPTION_LABEL: &str = "Keep baseline (reject)";

/// Maximum number of distinct spec changes/conflicts staged in a single call.
const MAX_SPEC_CHANGES_PER_CALL: usize = 25;

/// Maximum raw bytes buffered per subprocess stream (`stdout` / `stderr`) in attached command execution (`H8`).
const MAX_ATTACHED_CMD_STREAM_BYTES: usize = 256 * 1024;

use crate::event_log::DaemonStore;
use crate::runtime::AnvilRuntime;

pub const HANDLER_SELF_UPDATE_FROM_SOURCE: &str = "self_update_from_source";
pub const HANDLER_MANAGE_PRODUCT_SPEC: &str = "manage_product_spec";
pub const HANDLER_VOICE_CALL: &str = "voice_call";

const META_ENTITY_ATTACHED_TOOLS_JSON: &str = "entities:attached_tools_json";
const META_ENTITY_ATTACHED_TOOL_TOMBSTONES_JSON: &str = "entities:attached_tool_tombstones_json";
const META_SELF_UPDATE_PENDING_RECEIPT_JSON: &str = "self_update:pending_receipt_json";
const META_SELF_UPDATE_LAST_OUTCOME_JSON: &str = "self_update:last_outcome_json";
pub(crate) const META_PENDING_SPEC_AMENDMENTS_JSON: &str = "product_spec:pending_amendments_json";

const MAX_USAGE_CONTEXT_CHARS: usize = 32_000;
const MAX_COMMAND_OUTPUT_CHARS: usize = 16_000;
const DEFAULT_DRAIN_TIMEOUT_SECS: u64 = 180;
const MAX_DRAIN_TIMEOUT_SECS: u64 = 900;
const DEFAULT_DETACH_DELAY_SECS: u64 = 4;

static ATTACHED_TOOLS_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn store_lock() -> &'static Mutex<()> {
    ATTACHED_TOOLS_LOCK.get_or_init(|| Mutex::new(()))
}

/// Default operator-editable usage context injected ONLY into the entity that has
/// `self_update_from_source` attached (`project_manager:anvil-agents` by default).
pub const DEFAULT_SELF_UPDATE_USAGE_CONTEXT: &str = "\
Use `self_update_from_source` to apply verified, committed `anvil-agents` code directly to the running local production daemon (`:4180`), Studio server (`:4177`), Studio UI, and connected cluster peers.\n\
\n\
**Recommended workflow:**\n\
1. **Check first (`action=\"status\"`)**: Compare the live running `git_sha` against the bound workspace `HEAD`, see whether UI/WASM (`apps/excalidraw-bridge`, `crates/anvil-iso`) or Windows Desktop (`apps/anvil-desktop`) changed, check the last post-boot verification outcome, and inspect any currently active builders across ALL projects.\n\
2. **Cooperative stopping-point protocol (never blindly interrupt sibling projects)**:\n\
   - When you call `action=\"update\"` with `notify_active_builders=true` (the default), Anvil FIRST compiles and pre-flight verifies the release binaries synchronously (zero disruption if compilation fails). Only AFTER the new build succeeds does Anvil enter transient update-drain mode (blocking new dispatches without permanently flipping `builder_paused` on sibling projects), capture durable `ExecutionCheckpoint`s for every busy builder, and send each active builder a cooperative stopping-point steer asking it to finish cleanly — OR reply `DO NOT INTERRUPT: <reason>` if it is mid-update, mid-migration, or in an uninterruptible mutation.\n\
   - If you want to warn sibling agents early (before starting a build) or ask them to wrap up and report whether they can stop cleanly, call `action=\"notify_stopping_point\"` first.\n\
   - If any active builder explicitly replies `DO NOT INTERRUPT: <reason>`, `update` will NEVER interrupt it — it exits drain mode and returns `status=\"deferred_busy\"` with the exact reason so you can wait, schedule a follow-up via `schedule_task`, or ask the operator.\n\
   - For routine resumable work where pausing and continuing after the brief restart is safe, you may pass `interrupt_if_safe=true` (still strictly honors `DO NOT INTERRUPT:` and always captures a durable `ExecutionCheckpoint` first so post-boot recovery docks a resume signal automatically).\n\
3. **Detached swap, auto-rollback & post-boot verification**:\n\
   - Once drained, `update` records a durable pending receipt and triggers `./scripts/refresh-prod.sh --apply-only --detached` outside `anvil-agentd.service`'s cgroup with `.prev` backups, `/v1/health` verification, automatic rollback on failure, and automatic drain-safe peer rollout.\n\
   - When the daemon comes back up, it verifies its running `git_sha`, wakes any checkpoint-interrupted sibling projects, and docks a rollback diagnostic packet back to this PM if an automatic rollback occurred.\n\
4. **Windows Desktop reminder**: If `status` or `update` reports `desktop_changed=true`, note in your update that `apps/anvil-desktop` must be rebuilt separately via `scripts/build-desktop.ps1 -Launch` on Windows PowerShell.\n\
5. **Rollback (`action=\"rollback\"`)**: Restores the `.prev` binaries and UI bundle via the same detached health-checked path.";

/// JSON Schema for the built-in `self_update_from_source` tool.
pub fn self_update_parameters_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "action": {
                "type": "string",
                "enum": ["status", "notify_stopping_point", "update", "rollback"],
                "description": "'status' inspects running vs HEAD git SHA, changed components, last update outcome, and busy builders across all projects; 'notify_stopping_point' cooperatively asks active builders on sibling projects to reach a safe stopping point (or reply DO NOT INTERRUPT) and captures checkpoints without restarting yet; 'update' builds synchronously, cooperatively drains busy builders, and triggers detached rollback-safe prod swap; 'rollback' restores .prev binaries & UI."
            },
            "reason": {
                "type": ["string", "null"],
                "description": "Concise human-readable reason for the update/stopping-point notice (shown to active agents and recorded in audit metadata)."
            },
            "skip_ui": {
                "type": ["boolean", "null"],
                "description": "Optional override for Studio WASM/UI rebuild. Leave null (recommended) to auto-detect from git diff against the running git SHA."
            },
            "allow_branch": {
                "type": ["boolean", "null"],
                "description": "Allow updating from a non-master branch (default false; requires master)."
            },
            "force_rebuild": {
                "type": ["boolean", "null"],
                "description": "Proceed even if running git_sha already matches workspace HEAD (default false)."
            },
            "notify_active_builders": {
                "type": ["boolean", "null"],
                "description": "When true (default), capture checkpoints and send cooperative stopping-point steer notices to any busy sibling builders before waiting for drain."
            },
            "drain_timeout_secs": {
                "type": ["integer", "null"],
                "description": "Seconds to wait for active builders to finish cleanly after notifying them (default 180, range 0..900)."
            },
            "interrupt_if_safe": {
                "type": ["boolean", "null"],
                "description": "When true and drain_timeout_secs elapses, checkpoint and cleanly abort routine resumable builders that did NOT signal 'DO NOT INTERRUPT' (builders signaling 'DO NOT INTERRUPT' are NEVER interrupted). Default false (defer cleanly if still busy)."
            },
            "delay_secs": {
                "type": ["integer", "null"],
                "description": "Grace delay in seconds before the detached systemd refresh unit stops anvil-agentd so this PM turn finishes cleanly (default 4, range 2..30)."
            }
        },
        "required": ["action"],
        "additionalProperties": false
    })
}

/// Default operator-editable usage context for `manage_product_spec` attached to Project Managers.
pub const DEFAULT_MANAGE_PRODUCT_SPEC_USAGE_CONTEXT: &str = "\
Use `manage_product_spec` to read and evolve this project's canonical operator-owned Product Spec at `docs/PRODUCT_SPEC.md` (read fallback: `PRODUCT_SPEC.md` or KB `product-spec`).\n\
\n\
**How to operate around the Product Spec:**\n\
1. **Build autonomously within the Spec:** You and your builders/reviewers automatically receive `docs/PRODUCT_SPEC.md` in context. Make independent product, UX, and engineering calls freely whenever aligned with the spec or easily reversible — NEVER pester the Execution Inbox with nitty-gritty implementation questions.\n\
2. **Focus Inbox questions on Spec gaps/boundaries:** Only raise a Question Card when a task hits a genuine spec gap, contradiction, scope boundary, or irreversible product/auth/security direction choice. Frame the question around the Product Spec so one operator answer anchors future work.\n\
3. **Close the loop after operator answers (`action=\"record_settled_decision\"`):** Whenever the operator answers a product-decision Question Card (`prompt_id`), call `manage_product_spec(action=\"record_settled_decision\", prompt_id=..., title=..., decision=...)`. Anvil verifies `prompt_id` was genuinely answered by the operator for this project and appends a dated entry under `## 6. Settled Product Decisions` in `docs/PRODUCT_SPEC.md` without touching any other section.\n\
4. **One focused Question Card per distinct change or conflict (`action=\"propose_amendment\"` / `action=\"propose_conflict\"`):** NEVER silently overwrite `docs/PRODUCT_SPEC.md`, and NEVER bundle multiple unrelated spec edits or conflicts into one monolithic Question Card. Whenever the operator proposes modifying `docs/PRODUCT_SPEC.md` OR gives an instruction that conflicts with the baseline `docs/PRODUCT_SPEC.md`, surface EACH distinct change or contradiction as its own focused Question Card (either via separate calls or by passing a `changes` array, which Anvil automatically splits into one independent Question Card per item). Include `change_kind` (`initial_spec`|`amendment`|`conflict`), target `section_heading`, `baseline_excerpt` (or `conflicting_instruction` quote), `proposed_markdown`, and `rationale`. Approving, editing, or rejecting any single card applies cleanly without clobbering sibling pending cards.";

/// JSON Schema for the built-in `manage_product_spec` tool.
pub fn manage_product_spec_parameters_schema() -> Value {
    let single_change_props = json!({
        "change_kind": {
            "type": ["string", "null"],
            "enum": ["initial_spec", "amendment", "conflict", null],
            "description": "Classification of this single spec card: 'initial_spec' (create docs/PRODUCT_SPEC.md), 'amendment' (modify/add a section), or 'conflict' (operator instruction contradicts baseline spec)."
        },
        "title": {
            "type": "string",
            "description": "Short focused title for this single change or conflict."
        },
        "rationale": {
            "type": ["string", "null"],
            "description": "Why this specific spec addition, edit, or conflict resolution is needed."
        },
        "mode": {
            "type": ["string", "null"],
            "enum": ["append_section", "replace_section", "replace_full", null],
            "description": "'append_section' (append under section_heading), 'replace_section' (replace body of section_heading preserving other sections), or 'replace_full' (initial spec or full replacement)."
        },
        "section_heading": {
            "type": ["string", "null"],
            "description": "Target Markdown heading (e.g. '## 3. Product Invariants & Non-Negotiables')."
        },
        "baseline_excerpt": {
            "type": ["string", "null"],
            "description": "Relevant excerpt from the current baseline docs/PRODUCT_SPEC.md being amended or contradicted (auto-extracted from section_heading if omitted)."
        },
        "conflicting_instruction": {
            "type": ["string", "null"],
            "description": "Exact quote/summary of the operator instruction that conflicts with the baseline spec (used when change_kind='conflict' or action='propose_conflict')."
        },
        "proposed_markdown": {
            "type": "string",
            "description": "Exact Markdown content to write upon operator approval."
        },
        "topic_key": {
            "type": ["string", "null"],
            "description": "Optional stable per-change topic key slug (auto-derived deterministically per change if omitted)."
        }
    });
    json!({
        "type": "object",
        "properties": {
            "action": {
                "type": "string",
                "enum": ["read", "record_settled_decision", "propose_amendment", "propose_conflict"],
                "description": "'read' loads live docs/PRODUCT_SPEC.md, parsed sections, and open pending spec cards; 'record_settled_decision' appends a verified answered Question Card decision to ## 6. Settled Product Decisions; 'propose_amendment' stages one or more individual spec creation/amendment Question Cards; 'propose_conflict' stages one or more individual instruction-vs-spec conflict Question Cards."
            },
            "prompt_id": {
                "type": ["string", "null"],
                "description": "Required for action='record_settled_decision': the answered Question Card prompt_id (verified against DaemonStore)."
            },
            "title": {
                "type": ["string", "null"],
                "description": "Short decision, amendment, or conflict title (for single-item calls or record_settled_decision)."
            },
            "decision": {
                "type": ["string", "null"],
                "description": "Required for action='record_settled_decision': concise summary of the operator's settled product decision."
            },
            "change_kind": {
                "type": ["string", "null"],
                "enum": ["initial_spec", "amendment", "conflict", null],
                "description": "For single-item propose_amendment/propose_conflict: 'initial_spec', 'amendment', or 'conflict'."
            },
            "rationale": {
                "type": ["string", "null"],
                "description": "For propose_amendment/propose_conflict: why this spec addition, edit, or conflict resolution is needed."
            },
            "mode": {
                "type": ["string", "null"],
                "enum": ["append_section", "replace_section", "replace_full", null],
                "description": "For propose_amendment/propose_conflict: 'append_section', 'replace_section', or 'replace_full'."
            },
            "section_heading": {
                "type": ["string", "null"],
                "description": "Target Markdown heading for section-scoped updates (e.g. '## 3. Product Invariants & Non-Negotiables')."
            },
            "baseline_excerpt": {
                "type": ["string", "null"],
                "description": "Excerpt from current baseline docs/PRODUCT_SPEC.md being changed or contradicted."
            },
            "conflicting_instruction": {
                "type": ["string", "null"],
                "description": "Operator instruction quote that conflicts with the baseline docs/PRODUCT_SPEC.md."
            },
            "proposed_markdown": {
                "type": ["string", "null"],
                "description": "Exact Markdown content to write upon operator approval (for single-item calls)."
            },
            "topic_key": {
                "type": ["string", "null"],
                "description": "Optional stable per-change topic key slug."
            },
            "changes": {
                "type": ["array", "null"],
                "description": "Optional list of distinct proposed changes or conflicts — Anvil deterministically emits ONE separate focused Execution Inbox Question Card per element (never bundled into a monolithic card).",
                "items": {
                    "type": "object",
                    "properties": single_change_props,
                    "required": ["title", "proposed_markdown"],
                    "additionalProperties": false
                }
            }
        },
        "required": ["action"],
        "additionalProperties": false
    })
}

/// Default operator-editable usage context for `voice_call`, pre-attached to `inbox_steward`.
pub const DEFAULT_VOICE_CALL_USAGE_CONTEXT: &str = "\
Use `voice_call` to converse with the operator over a live adapter-backed voice session (ElevenLabs Conversational AI, OpenAI Realtime, or Gemini Live) or place an outbound PSTN call when work is blocked, decisions pile up, or a prior voice utterance needs clarification.\n\
\n\
**Strict call etiquette:**\n\
- **Never call for routine FYI completions:** Keep `informational` completed waves quietly in the Execution Inbox.\n\
- **Check `action=\"status\"` first:** Confirm `should_auto_call == true` (respects quiet hours, cooldowns, blocked-work/backlog thresholds, and pending clarifications) before invoking `action=\"place_call\"`.\n\
- **Closed loop:** All spoken replies route through `anvil-categorizer` to the owning Project Managers; anything unclear is queued back into the inbox with `origin_voice_call_id` so the next briefing opens by clarifying it.";

/// JSON Schema for the built-in `voice_call` capability.
pub fn voice_call_parameters_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "action": {
                "type": "string",
                "enum": ["status", "get_agenda", "start_session", "place_call"],
                "description": "'status' checks provider readiness & auto-call gate; 'get_agenda' compiles Decisions vs Suppressed Routine FYI; 'start_session' starts an in-app voice session; 'place_call' dials out over PSTN."
            },
            "provider": {
                "type": ["string", "null"],
                "enum": ["eleven_labs", "openai_realtime", "gemini_live", null],
                "description": "Optional voice provider override."
            },
            "reason": {
                "type": ["string", "null"],
                "description": "Short reason why this call is being triggered (e.g. 'blocked_work', 'voice_clarification')."
            },
            "phone_number": {
                "type": ["string", "null"],
                "description": "Optional destination E.164 phone number override for action='place_call'."
            }
        },
        "required": ["action"],
        "additionalProperties": false
    })
}

/// Canonical catalog of all built-in attachable runtime tools.
pub fn builtin_attachable_tools_catalog() -> Vec<BuiltinAttachedToolCatalogEntryDto> {
    vec![
        BuiltinAttachedToolCatalogEntryDto {
            handler_id: HANDLER_SELF_UPDATE_FROM_SOURCE.to_string(),
            default_tool_name: HANDLER_SELF_UPDATE_FROM_SOURCE.to_string(),
            display_name: "Self-Update From Source".to_string(),
            description: "Inspect running daemon build vs committed repo HEAD, cooperatively ask active sibling builders for safe stopping points, build release artifacts, and trigger a detached rollback-safe self-update (or .prev rollback).".to_string(),
            default_usage_context: DEFAULT_SELF_UPDATE_USAGE_CONTEXT.to_string(),
            parameters_schema: self_update_parameters_schema(),
            default_scopes: vec!["full".to_string(), "checkpoint".to_string()],
        },
        BuiltinAttachedToolCatalogEntryDto {
            handler_id: HANDLER_MANAGE_PRODUCT_SPEC.to_string(),
            default_tool_name: HANDLER_MANAGE_PRODUCT_SPEC.to_string(),
            display_name: "Product Spec Steward (docs/PRODUCT_SPEC.md)".to_string(),
            description: "Read the project's operator-owned docs/PRODUCT_SPEC.md, append verified answered Question Card decisions to Settled Product Decisions, or propose core spec amendments for 1-click Inbox approval.".to_string(),
            default_usage_context: DEFAULT_MANAGE_PRODUCT_SPEC_USAGE_CONTEXT.to_string(),
            parameters_schema: manage_product_spec_parameters_schema(),
            default_scopes: vec!["full".to_string(), "checkpoint".to_string()],
        },
        BuiltinAttachedToolCatalogEntryDto {
            handler_id: HANDLER_VOICE_CALL.to_string(),
            default_tool_name: HANDLER_VOICE_CALL.to_string(),
            display_name: "Conversational Voice Call".to_string(),
            description: "Adapter-based live voice briefing & calling tool (ElevenLabs, OpenAI Realtime, Gemini Live) with routine-FYI suppression, multi-subject Categorizer routing, and a closed inbox clarification loop.".to_string(),
            default_usage_context: DEFAULT_VOICE_CALL_USAGE_CONTEXT.to_string(),
            parameters_schema: voice_call_parameters_schema(),
            default_scopes: vec!["full".to_string(), "checkpoint".to_string()],
        },
    ]
}

/// Look up a built-in attachable tool catalog entry by `handler_id`.
pub fn find_builtin_attachable_tool(handler_id: &str) -> Option<BuiltinAttachedToolCatalogEntryDto> {
    let needle = handler_id.trim().to_ascii_lowercase();
    builtin_attachable_tools_catalog()
        .into_iter()
        .find(|e| e.handler_id.eq_ignore_ascii_case(&needle))
}

/// Default built-in entity tool attachments before operator overrides or tombstones.
///
/// - Pre-attaches `manage_product_spec` to EVERY `project_manager:*` entity so every PM can anchor
///   around `docs/PRODUCT_SPEC.md` and keep settled operator decisions codified.
/// - Pre-attaches `self_update_from_source` ONLY to `project_manager:anvil-agents`.
/// Operators may edit `usage_context`, toggle, delete, or attach tools on any entity.
pub fn default_attached_tools_for_entity(entity_id: &str) -> Vec<EntityAttachedToolDto> {
    let norm = normalize_entity_id(entity_id);
    let mut out = Vec::new();
    let epoch = DateTime::<Utc>::from_timestamp(0, 0).unwrap_or_else(Utc::now);

    if norm.starts_with("project_manager:")
        && let Some(cat) = find_builtin_attachable_tool(HANDLER_MANAGE_PRODUCT_SPEC)
    {
        out.push(EntityAttachedToolDto {
            tool_name: cat.default_tool_name,
            entity_id: norm.clone(),
            display_name: cat.display_name,
            description: cat.description,
            usage_context: cat.default_usage_context,
            backend: EntityAttachedToolKind::Builtin {
                handler_id: cat.handler_id,
                config: json!({}),
            },
            scopes: cat.default_scopes,
            enabled: true,
            builtin_default: true,
            updated_by: SettingActor::watcher("builtin_default"),
            updated_at: epoch,
        });
    }

    if norm == "project_manager:anvil-agents"
        && let Some(cat) = find_builtin_attachable_tool(HANDLER_SELF_UPDATE_FROM_SOURCE)
    {
        out.push(EntityAttachedToolDto {
            tool_name: cat.default_tool_name,
            entity_id: norm.clone(),
            display_name: cat.display_name,
            description: cat.description,
            usage_context: cat.default_usage_context,
            backend: EntityAttachedToolKind::Builtin {
                handler_id: cat.handler_id,
                config: json!({}),
            },
            scopes: cat.default_scopes,
            enabled: true,
            builtin_default: true,
            updated_by: SettingActor::watcher("builtin_default"),
            updated_at: epoch,
        });
    }

    if norm == "inbox_steward"
        && let Some(cat) = find_builtin_attachable_tool(HANDLER_VOICE_CALL)
    {
        out.push(EntityAttachedToolDto {
            tool_name: cat.default_tool_name,
            entity_id: norm,
            display_name: cat.display_name,
            description: cat.description,
            usage_context: cat.default_usage_context,
            backend: EntityAttachedToolKind::Builtin {
                handler_id: cat.handler_id,
                config: json!({}),
            },
            scopes: cat.default_scopes,
            enabled: true,
            builtin_default: true,
            updated_by: SettingActor::watcher("builtin_default"),
            updated_at: epoch,
        });
    }
    out
}

/// Legacy cluster_meta payload, read only during the upgrade to authoritative prompt cards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingProductSpecAmendment {
    pub prompt_id: String,
    pub project_id: String,
    pub entity_id: String,
    #[serde(default)]
    pub change_kind: ProductSpecChangeKind,
    pub title: String,
    pub rationale: String,
    /// `"append_section"` | `"replace_section"` | `"replace_full"`
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section_heading: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_excerpt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflicting_instruction: Option<String>,
    pub proposed_markdown: String,
    #[serde(default)]
    pub topic_key: String,
    #[serde(default = "default_target_spec_path")]
    pub target_path: String,
    pub created_at: DateTime<Utc>,
}

fn default_target_spec_path() -> String {
    anvil_projects::CANONICAL_PRODUCT_SPEC_REL_PATH.to_string()
}

impl PendingProductSpecAmendment {
    pub fn to_card_dto(&self) -> ProductSpecChangeCardDto {
        let mode = ProductSpecApplyMode::parse(&self.mode).unwrap_or(ProductSpecApplyMode::AppendSection);
        let topic_key = if self.topic_key.trim().is_empty() {
            derive_product_spec_topic_key_with_conflict(
                &self.project_id,
                self.change_kind,
                self.section_heading.as_deref(),
                &self.title,
                self.conflicting_instruction.as_deref(),
                None,
            )
        } else {
            self.topic_key.clone()
        };
        let target_path = if self.target_path.trim().is_empty() {
            default_target_spec_path()
        } else {
            self.target_path.clone()
        };
        ProductSpecChangeCardDto {
            prompt_id: self.prompt_id.clone(),
            project_id: self.project_id.clone(),
            change_kind: self.change_kind,
            mode,
            title: self.title.clone(),
            section_heading: self.section_heading.clone(),
            baseline_excerpt: self.baseline_excerpt.clone(),
            conflicting_instruction: self.conflicting_instruction.clone(),
            proposed_markdown: self.proposed_markdown.clone(),
            rationale: self.rationale.clone(),
            topic_key,
            target_path,
            created_at: self.created_at,
            base_revision: None,
            pending_write: None,
        }
    }
}

/// Derive a stable, project-scoped per-change `topic_key` (`product_spec:<project_id>:<kind>:<slug>`)
/// so every distinct change or conflict gets its own Question Card without colliding with or
/// superseding sibling pending spec cards for the same project.
pub fn derive_product_spec_topic_key(
    project_id: &str,
    change_kind: ProductSpecChangeKind,
    section_heading: Option<&str>,
    title: &str,
    explicit_topic_key: Option<&str>,
) -> String {
    derive_product_spec_topic_key_with_conflict(
        project_id,
        change_kind,
        section_heading,
        title,
        None,
        explicit_topic_key,
    )
}

/// Same as [`derive_product_spec_topic_key`], additionally disambiguating distinct `Conflict`
/// cards that share a generic title/section by hashing their normalized `conflicting_instruction`
/// quote when no explicit `topic_key` was supplied (`wi-58`).
pub fn derive_product_spec_topic_key_with_conflict(
    project_id: &str,
    change_kind: ProductSpecChangeKind,
    section_heading: Option<&str>,
    title: &str,
    conflicting_instruction: Option<&str>,
    explicit_topic_key: Option<&str>,
) -> String {
    let pid_slug = crate::inbox_ingress::normalize_topic_slug(project_id);
    let prefix = format!("product_spec:{pid_slug}");
    if let Some(raw) = explicit_topic_key.map(str::trim).filter(|s| !s.is_empty())
        && let Some(norm) = crate::inbox_ingress::normalize_topic_key(raw)
    {
        if norm.starts_with(&format!("{prefix}:")) {
            return norm;
        }
        return format!("{prefix}:{}:{}", change_kind.as_str(), norm);
    }
    let title_slug = crate::inbox_ingress::normalize_topic_slug(title);
    let base = if let Some(sec) = section_heading.map(str::trim).filter(|s| !s.is_empty()) {
        let sec_slug = crate::inbox_ingress::normalize_topic_slug(sec);
        if sec_slug != title_slug {
            format!("{prefix}:{}:{sec_slug}:{title_slug}", change_kind.as_str())
        } else {
            format!("{prefix}:{}:{title_slug}", change_kind.as_str())
        }
    } else {
        format!("{prefix}:{}:{title_slug}", change_kind.as_str())
    };
    if change_kind == ProductSpecChangeKind::Conflict
        && let Some(conflict) = conflicting_instruction
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        use sha2::{Digest, Sha256};
        let norm_conflict = crate::inbox_ingress::normalize_fingerprint_text(conflict);
        let d = Sha256::digest(norm_conflict.as_bytes());
        return format!("{base}:{:02x}{:02x}{:02x}{:02x}", d[0], d[1], d[2], d[3]);
    }
    base
}

/// Durable pending receipt persisted immediately before triggering a detached self-update restart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingSelfUpdateReceipt {
    pub update_id: String,
    pub entity_id: String,
    pub project_id: String,
    /// Node that initiated the self-update (`C8`), so Followers or sibling nodes on shared
    /// PostgreSQL never consume another node's pending self-update receipt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_node_id: Option<String>,
    pub from_git_sha: Option<String>,
    pub target_git_sha: String,
    pub reason: String,
    pub skip_ui: bool,
    pub is_rollback: bool,
    #[serde(default)]
    pub interrupted_checkpoints: Vec<SelfUpdateInterruptedCheckpoint>,
    pub requested_at: DateTime<Utc>,
}

/// Record of one sibling project builder checkpointed & cooperatively paused/interrupted before a
/// self-update restart so post-boot verification can cleanly wake it back up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelfUpdateInterruptedCheckpoint {
    pub project_id: String,
    pub thread_id: String,
    pub harness: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_id: Option<String>,
    pub interrupted: bool,
}

/// Verified post-boot outcome of the most recent self-update attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelfUpdateOutcomeRecord {
    pub update_id: String,
    /// `"succeeded"` | `"rolled_back"` | `"unknown"`
    pub status: String,
    pub from_git_sha: Option<String>,
    pub target_git_sha: String,
    pub observed_git_sha: String,
    pub project_id: String,
    pub reason: String,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_log_tail: Option<String>,
    pub verified_at: DateTime<Utc>,
}

/// Durable manager for operator-governed per-entity attached tools and self-update receipts.
#[derive(Clone)]
pub struct EntityAttachedToolManager {
    store: Arc<DaemonStore>,
    /// Single-flight guard serializing `self_update_from_source` (`update` / `rollback`) (`C8`).
    self_update_lock: Arc<tokio::sync::Mutex<()>>,
}

impl EntityAttachedToolManager {
    pub fn new(store: Arc<DaemonStore>) -> Self {
        Self {
            store,
            self_update_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    /// Try to acquire the single-flight lock for a local self-update or rollback (`C8`).
    /// Returns `None` if another self-update/rollback is already in progress.
    pub fn try_lock_self_update(&self) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        Arc::clone(&self.self_update_lock).try_lock_owned().ok()
    }

    /// Resolve all effective attached tools for `entity_id` (merging built-in defaults, operator
    /// overrides/custom attachments, and tombstones for deleted defaults).
    pub fn list_for_entity(&self, entity_id: &str) -> Vec<EntityAttachedToolDto> {
        let key = normalize_entity_id(entity_id);
        if key.is_empty() {
            return Vec::new();
        }
        let _g = store_lock().lock().unwrap_or_else(|e| e.into_inner());
        let stored_map = self.load_tools_locked();
        let tombstones_map = self.load_tombstones_locked();
        self.resolve_entity_locked(&key, &stored_map, &tombstones_map)
    }

    /// List all effective attached tools across every entity that has either defaults or stored
    /// attachments (used by `ListEntityAttachedTools` when `entity_id` is omitted).
    pub fn list_all(&self) -> Vec<EntityAttachedToolDto> {
        let _g = store_lock().lock().unwrap_or_else(|e| e.into_inner());
        let stored_map = self.load_tools_locked();
        let tombstones_map = self.load_tombstones_locked();
        let mut entity_keys: std::collections::BTreeSet<String> =
            stored_map.keys().cloned().collect();
        entity_keys.insert("project_manager:anvil-agents".to_string());
        let mut out = Vec::new();
        for key in entity_keys {
            out.extend(self.resolve_entity_locked(&key, &stored_map, &tombstones_map));
        }
        out
    }

    /// Look up one effective attached tool by `(entity_id, tool_name)`.
    pub fn get_for_entity(&self, entity_id: &str, tool_name: &str) -> Option<EntityAttachedToolDto> {
        let needle = tool_name.trim().to_ascii_lowercase();
        self.list_for_entity(entity_id)
            .into_iter()
            .find(|t| t.tool_name.eq_ignore_ascii_case(&needle))
    }

    /// Operator-only attach or update of an entity-scoped tool and its usage context.
    pub fn upsert_tool(
        &self,
        actor: SettingActor,
        req: UpsertEntityAttachedToolRequestDto,
        now: DateTime<Utc>,
    ) -> Result<EntityAttachedToolDto, String> {
        if !actor.is_operator() {
            return Err(
                "SECURITY GUARD: only the human operator may attach or modify entity tools."
                    .to_string(),
            );
        }
        let entity_id = normalize_entity_id(&req.entity_id);
        if entity_id.is_empty() {
            return Err("entity_id must not be empty".to_string());
        }
        let tool_name = validate_attached_tool_name(&req.tool_name)?;
        if req.usage_context.chars().count() > MAX_USAGE_CONTEXT_CHARS {
            return Err(format!(
                "usage_context exceeds maximum length of {MAX_USAGE_CONTEXT_CHARS} characters"
            ));
        }

        let (display_name, description, backend, scopes) = match req.backend {
            EntityAttachedToolKind::Builtin { handler_id, config } => {
                let Some(cat) = find_builtin_attachable_tool(&handler_id) else {
                    let known: Vec<String> = builtin_attachable_tools_catalog()
                        .into_iter()
                        .map(|c| c.handler_id)
                        .collect();
                    return Err(format!(
                        "unknown built-in attachable tool handler '{handler_id}' (available: {})",
                        known.join(", ")
                    ));
                };
                let display_name = req
                    .display_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .unwrap_or(cat.display_name);
                let description = req
                    .description
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .unwrap_or(cat.description);
                let scopes = normalize_scopes(req.scopes, cat.default_scopes);
                (
                    display_name,
                    description,
                    EntityAttachedToolKind::Builtin {
                        handler_id: cat.handler_id,
                        config,
                    },
                    scopes,
                )
            }
            EntityAttachedToolKind::Command {
                command,
                args,
                cwd,
                timeout_secs,
                detached,
                parameters_schema,
            } => {
                let cmd_trimmed = command.trim().to_string();
                if cmd_trimmed.is_empty() {
                    return Err("command backend requires a non-empty executable path or binary name".to_string());
                }
                if cmd_trimmed.contains('\n') || cmd_trimmed.contains('\0') {
                    return Err("command must not contain newlines or null bytes".to_string());
                }
                let clamped_timeout = timeout_secs.clamp(1, 3600);
                if let Some(ref schema) = parameters_schema
                    && !schema.is_object()
                {
                    return Err("parameters_schema must be a JSON Schema object".to_string());
                }
                let display_name = req
                    .display_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| tool_name.clone());
                let description = req
                    .description
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| format!("Operator-attached command tool `{tool_name}`."));
                let clean_cwd = cwd
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                let scopes = normalize_scopes(
                    req.scopes,
                    vec!["full".to_string(), "checkpoint".to_string()],
                );
                (
                    display_name,
                    description,
                    EntityAttachedToolKind::Command {
                        command: cmd_trimmed,
                        args,
                        cwd: clean_cwd,
                        timeout_secs: clamped_timeout,
                        detached,
                        parameters_schema,
                    },
                    scopes,
                )
            }
        };

        let is_default = default_attached_tools_for_entity(&entity_id)
            .iter()
            .any(|d| d.tool_name.eq_ignore_ascii_case(&tool_name));

        let saved = EntityAttachedToolDto {
            tool_name: tool_name.clone(),
            entity_id: entity_id.clone(),
            display_name,
            description,
            usage_context: req.usage_context.trim().to_string(),
            backend,
            scopes,
            enabled: req.enabled,
            builtin_default: is_default,
            updated_by: actor,
            updated_at: now,
        };

        // H5: Persist attached tool + clear tombstone atomically in ONE Immediate transaction,
        // propagating any DB or corrupt-JSON errors instead of silently ignoring them.
        let _g = store_lock().lock().unwrap_or_else(|e| e.into_inner());
        let saved_for_tx = saved.clone();
        self.store
            .update_meta_json_pair_tx::<
                BTreeMap<String, Vec<EntityAttachedToolDto>>,
                BTreeMap<String, Vec<String>>,
                _,
                _,
            >(
                META_ENTITY_ATTACHED_TOOLS_JSON,
                META_ENTITY_ATTACHED_TOOL_TOMBSTONES_JSON,
                |map, tombs| {
                    let entry = map.entry(entity_id.clone()).or_default();
                    entry.retain(|t| !t.tool_name.eq_ignore_ascii_case(&tool_name));
                    entry.push(saved_for_tx);
                    entry.sort_by(|a, b| a.tool_name.cmp(&b.tool_name));

                    let mut tombs_changed = false;
                    if let Some(list) = tombs.get_mut(&entity_id) {
                        let before = list.len();
                        list.retain(|n| !n.eq_ignore_ascii_case(&tool_name));
                        if list.len() != before {
                            tombs_changed = true;
                        }
                        if list.is_empty() {
                            tombs.remove(&entity_id);
                        }
                    }
                    Ok((true, tombs_changed, ()))
                },
            )
            .map_err(|e| format!("failed persisting attached tool '{tool_name}': {e}"))?;

        Ok(saved)
    }

    /// Operator-only removal of an attached tool from `entity_id`.
    /// If the removed tool was a built-in default attachment, records a tombstone so it stays
    /// removed across restarts until re-attached.
    pub fn delete_tool(
        &self,
        actor: SettingActor,
        entity_id: &str,
        tool_name: &str,
    ) -> Result<bool, String> {
        if !actor.is_operator() {
            return Err(
                "SECURITY GUARD: only the human operator may remove attached entity tools."
                    .to_string(),
            );
        }
        let key = normalize_entity_id(entity_id);
        let tname = tool_name.trim().to_ascii_lowercase();
        if key.is_empty() || tname.is_empty() {
            return Err("entity_id and tool_name must not be empty".to_string());
        }

        let is_default = default_attached_tools_for_entity(&key)
            .iter()
            .any(|d| d.tool_name.eq_ignore_ascii_case(&tname));

        // H5: Persist tool removal + default tombstone atomically in ONE Immediate transaction.
        let _g = store_lock().lock().unwrap_or_else(|e| e.into_inner());
        let removed = self
            .store
            .update_meta_json_pair_tx::<
                BTreeMap<String, Vec<EntityAttachedToolDto>>,
                BTreeMap<String, Vec<String>>,
                _,
                _,
            >(
                META_ENTITY_ATTACHED_TOOLS_JSON,
                META_ENTITY_ATTACHED_TOOL_TOMBSTONES_JSON,
                |map, tombs| {
                    let mut map_changed = false;
                    let mut removed = false;
                    if let Some(list) = map.get_mut(&key) {
                        let before = list.len();
                        list.retain(|t| !t.tool_name.eq_ignore_ascii_case(&tname));
                        if list.len() != before {
                            map_changed = true;
                            removed = true;
                        }
                        if list.is_empty() {
                            map.remove(&key);
                        }
                    }
                    let mut tombs_changed = false;
                    if is_default {
                        let list = tombs.entry(key.clone()).or_default();
                        if !list.iter().any(|n| n.eq_ignore_ascii_case(&tname)) {
                            list.push(tname.clone());
                            tombs_changed = true;
                            removed = true;
                        }
                    }
                    Ok((map_changed, tombs_changed, removed))
                },
            )
            .map_err(|e| format!("failed removing attached tool '{tname}': {e}"))?;

        Ok(removed)
    }

    pub fn save_pending_self_update(&self, receipt: &PendingSelfUpdateReceipt) {
        let _g = store_lock().lock().unwrap_or_else(|e| e.into_inner());
        if let Err(err) = self
            .store
            .update_meta_json_tx::<Option<PendingSelfUpdateReceipt>, _, _>(
                META_SELF_UPDATE_PENDING_RECEIPT_JSON,
                |slot| {
                    *slot = Some(receipt.clone());
                    Ok((true, ()))
                },
            )
        {
            warn!(error = %err, "failed saving pending self-update receipt");
        }
    }

    pub fn peek_pending_self_update(&self) -> Option<PendingSelfUpdateReceipt> {
        let _g = store_lock().lock().unwrap_or_else(|e| e.into_inner());
        self.store
            .get_meta_json::<Option<PendingSelfUpdateReceipt>>(
                META_SELF_UPDATE_PENDING_RECEIPT_JSON,
            )
            .ok()
            .flatten()
            .flatten()
    }

    pub fn take_pending_self_update(&self) -> Option<PendingSelfUpdateReceipt> {
        let _g = store_lock().lock().unwrap_or_else(|e| e.into_inner());
        self.store
            .update_meta_json_tx::<Option<PendingSelfUpdateReceipt>, _, _>(
                META_SELF_UPDATE_PENDING_RECEIPT_JSON,
                |slot| {
                    let prev = slot.take();
                    Ok((prev.is_some(), prev))
                },
            )
            .ok()
            .flatten()
    }

    pub fn take_pending_self_update_if_matching(
        &self,
        expected_update_id: &str,
    ) -> Option<PendingSelfUpdateReceipt> {
        let _g = store_lock().lock().unwrap_or_else(|e| e.into_inner());
        self.store
            .update_meta_json_tx::<Option<PendingSelfUpdateReceipt>, _, _>(
                META_SELF_UPDATE_PENDING_RECEIPT_JSON,
                |slot| {
                    let matches = slot
                        .as_ref()
                        .is_some_and(|r| r.update_id == expected_update_id);
                    if matches {
                        let prev = slot.take();
                        Ok((true, prev))
                    } else {
                        Ok((false, None))
                    }
                },
            )
            .ok()
            .flatten()
    }

    pub fn save_last_self_update_outcome(&self, outcome: &SelfUpdateOutcomeRecord) {
        let _g = store_lock().lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(raw) = serde_json::to_string(outcome) {
            let _ = self
                .store
                .set_meta(META_SELF_UPDATE_LAST_OUTCOME_JSON, &raw);
        }
    }

    pub fn last_self_update_outcome(&self) -> Option<SelfUpdateOutcomeRecord> {
        let _g = store_lock().lock().unwrap_or_else(|e| e.into_inner());
        let raw = self
            .store
            .get_meta(META_SELF_UPDATE_LAST_OUTCOME_JSON)
            .ok()
            .flatten()?;
        if raw.trim().is_empty() {
            return None;
        }
        serde_json::from_str::<SelfUpdateOutcomeRecord>(&raw).ok()
    }

    fn resolve_entity_locked(
        &self,
        key: &str,
        stored_map: &BTreeMap<String, Vec<EntityAttachedToolDto>>,
        tombstones_map: &BTreeMap<String, Vec<String>>,
    ) -> Vec<EntityAttachedToolDto> {
        let tombstones: HashSet<String> = tombstones_map
            .get(key)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|s| s.to_ascii_lowercase())
            .collect();
        let mut by_name: BTreeMap<String, EntityAttachedToolDto> = BTreeMap::new();
        for def in default_attached_tools_for_entity(key) {
            let lk = def.tool_name.to_ascii_lowercase();
            if !tombstones.contains(&lk) {
                by_name.insert(lk, def);
            }
        }
        if let Some(custom) = stored_map.get(key) {
            for item in custom {
                by_name.insert(item.tool_name.to_ascii_lowercase(), item.clone());
            }
        }
        by_name.into_values().collect()
    }

    fn load_tools_locked(&self) -> BTreeMap<String, Vec<EntityAttachedToolDto>> {
        self.store
            .get_meta(META_ENTITY_ATTACHED_TOOLS_JSON)
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    fn load_tombstones_locked(&self) -> BTreeMap<String, Vec<String>> {
        self.store
            .get_meta(META_ENTITY_ATTACHED_TOOL_TOMBSTONES_JSON)
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }
}

pub fn normalize_entity_id(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

pub fn validate_attached_tool_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.len() < 2 || trimmed.len() > 64 {
        return Err("tool_name must be between 2 and 64 characters".to_string());
    }
    let mut chars = trimmed.chars();
    let Some(first) = chars.next() else {
        return Err("tool_name must not be empty".to_string());
    };
    if !first.is_ascii_lowercase() {
        return Err("tool_name must start with a lowercase ASCII letter (a-z)".to_string());
    }
    if !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') {
        return Err(
            "tool_name must contain only lowercase ASCII letters, digits, and underscores"
                .to_string(),
        );
    }
    if ProjectManagerTool::ALL
        .iter()
        .any(|t| t.name().eq_ignore_ascii_case(&trimmed))
    {
        return Err(format!(
            "tool_name '{trimmed}' collides with a built-in Project Manager tool"
        ));
    }
    Ok(trimmed)
}

fn normalize_scopes(raw: Vec<String>, fallback: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for s in raw {
        let norm = s.trim().to_ascii_lowercase();
        if matches!(norm.as_str(), "full" | "checkpoint" | "stack_dispatch" | "*")
            && !out.contains(&norm)
        {
            out.push(norm);
        }
    }
    if out.is_empty() { fallback } else { out }
}

impl AnvilRuntime {
    /// Resolve all enabled operator-attached tools bound to ANY entity (`project_manager:*`
    /// or control-plane entities like `inbox_steward`, `system_ops`, `goal_director`).
    pub fn list_enabled_attached_tools_for_entity(
        &self,
        entity_id: &str,
    ) -> Vec<ResolvedAttachedTool> {
        self.attached_tools()
            .list_for_entity(entity_id)
            .into_iter()
            .filter(|t| t.enabled)
            .filter_map(|t| {
                let schema = match &t.backend {
                    EntityAttachedToolKind::Builtin { handler_id, .. } => {
                        find_builtin_attachable_tool(handler_id)?.parameters_schema
                    }
                    EntityAttachedToolKind::Command {
                        parameters_schema, ..
                    } => parameters_schema.clone().unwrap_or_else(|| {
                        json!({
                            "type": "object",
                            "properties": {},
                            "additionalProperties": true
                        })
                    }),
                };
                Some(ResolvedAttachedTool {
                    tool_name: t.tool_name,
                    display_name: t.display_name,
                    description: t.description,
                    usage_context: t.usage_context,
                    parameters_schema: schema,
                    scopes: t.scopes,
                })
            })
            .collect()
    }

    /// Invoke an enabled operator-attached tool bound to ANY entity (`project_manager:*` or
    /// control-plane entities). Project-scoped built-ins require `project_id = Some(...)`.
    pub async fn invoke_attached_tool_for_entity(
        &self,
        entity_id: &str,
        project_id: Option<&ProjectId>,
        tool_name: &str,
        args: Value,
    ) -> Result<String, String> {
        let Some(tool) = self.attached_tools().get_for_entity(entity_id, tool_name) else {
            return Err(format!(
                "attached tool `{tool_name}` is not bound to entity `{entity_id}`"
            ));
        };
        if !tool.enabled {
            return Err(format!(
                "attached tool `{tool_name}` on `{entity_id}` is currently disabled by the operator"
            ));
        }

        match &tool.backend {
            EntityAttachedToolKind::Builtin { handler_id, config } => {
                match handler_id.trim().to_ascii_lowercase().as_str() {
                    HANDLER_SELF_UPDATE_FROM_SOURCE => {
                        let pid = project_id.ok_or_else(|| {
                            format!(
                                "built-in tool `{HANDLER_SELF_UPDATE_FROM_SOURCE}` requires a project context"
                            )
                        })?;
                        execute_self_update_from_source(self, entity_id, pid, config, args).await
                    }
                    HANDLER_MANAGE_PRODUCT_SPEC => {
                        let pid = project_id.ok_or_else(|| {
                            format!(
                                "built-in tool `{HANDLER_MANAGE_PRODUCT_SPEC}` requires a project context"
                            )
                        })?;
                        execute_manage_product_spec(self, entity_id, pid, args).await
                    }
                    HANDLER_VOICE_CALL => {
                        crate::voice::execute_attached_voice_call_tool(
                            self, entity_id, config, args,
                        )
                        .await
                    }
                    other => Err(format!(
                        "unsupported built-in attached tool handler `{other}`"
                    )),
                }
            }
            EntityAttachedToolKind::Command {
                command,
                args: base_args,
                cwd,
                timeout_secs,
                detached,
                ..
            } => {
                execute_attached_command_tool(
                    self,
                    project_id,
                    &tool.tool_name,
                    command,
                    base_args,
                    cwd.as_deref(),
                    *timeout_secs,
                    *detached,
                    args,
                )
                .await
            }
        }
    }
}

/// Runtime bridge implementing [`ProjectAttachedToolsPort`] for `HarnessProjectOrganizer`.
pub struct RuntimeProjectAttachedToolsPort {
    runtime: AnvilRuntime,
}

impl RuntimeProjectAttachedToolsPort {
    pub fn new(runtime: AnvilRuntime) -> Self {
        Self { runtime }
    }
}

#[async_trait]
impl ProjectAttachedToolsPort for RuntimeProjectAttachedToolsPort {
    async fn list_attached_tools(
        &self,
        entity_id: &str,
        _project_id: &ProjectId,
    ) -> Vec<ResolvedAttachedTool> {
        self.runtime
            .list_enabled_attached_tools_for_entity(entity_id)
    }

    async fn invoke_attached_tool(
        &self,
        entity_id: &str,
        project_id: &ProjectId,
        tool_name: &str,
        args: Value,
        _events: &broadcast::Sender<CategorizerEvent>,
    ) -> Result<String, String> {
        self.runtime
            .invoke_attached_tool_for_entity(entity_id, Some(project_id), tool_name, args)
            .await
    }
}

/// Verify any pending self-update receipt on daemon boot after `self_build_info` is registered.
///
/// - If the running `git_sha` matches `target_git_sha`, records `succeeded`, wakes any
///   checkpoint-interrupted sibling projects cleanly, and docks a concise confirmation on the
///   originating project (`anvil-agents`).
/// - If the running `git_sha` does NOT match (e.g. `refresh-prod.sh` automatically rolled back
///   to `.prev`), records `rolled_back`, attaches the tail of `last-prod-refresh.log`, and docks
///   a high-signal rollback diagnostic packet straight back to the originating project's PM!
pub async fn verify_pending_self_update_on_boot(runtime: &AnvilRuntime, running: &NodeBuildInfo) {
    // C8: Never consume the receipt while non-leader / reconciling (otherwise docked resume and
    // rollback signals are silently dropped by `floor_rx` or stolen by a Follower on shared PG).
    if !runtime.leadership().is_writable_leader() {
        return;
    }
    let Some(peeked) = runtime.attached_tools().peek_pending_self_update() else {
        return;
    };
    if let Some(target_node) = peeked.target_node_id.as_deref()
        && !target_node.is_empty()
        && target_node != runtime.identity().node_id.as_str()
    {
        return;
    }
    let Some(receipt) = runtime
        .attached_tools()
        .take_pending_self_update_if_matching(&peeked.update_id)
    else {
        return;
    };
    let observed = running.git_sha.trim().to_string();
    let matched = if receipt.is_rollback {
        receipt
            .from_git_sha
            .as_deref()
            .map(|from| !git_sha_matches(&observed, from))
            .unwrap_or(true)
    } else {
        git_sha_matches(&observed, &receipt.target_git_sha)
    };

    let refresh_log_tail = runtime
        .data_dir()
        .map(|d| d.join("last-prod-refresh.log"))
        .and_then(|p| read_file_tail(&p, 3_500));

    let (status, detail) = if matched {
        (
            "succeeded".to_string(),
            if receipt.is_rollback {
                format!(
                    "Detached rollback completed cleanly; daemon is now running commit `{observed}`."
                )
            } else {
                format!(
                    "Self-update verified live on boot: running commit `{observed}` matches target `{}`.",
                    receipt.target_git_sha
                )
            },
        )
    } else {
        (
            "rolled_back".to_string(),
            format!(
                "Self-update to `{}` did NOT stick (running daemon booted on `{observed}` — automatic health-check rollback likely restored `.prev`).",
                receipt.target_git_sha
            ),
        )
    };

    let outcome = SelfUpdateOutcomeRecord {
        update_id: receipt.update_id.clone(),
        status: status.clone(),
        from_git_sha: receipt.from_git_sha.clone(),
        target_git_sha: receipt.target_git_sha.clone(),
        observed_git_sha: observed.clone(),
        project_id: receipt.project_id.clone(),
        reason: receipt.reason.clone(),
        detail: detail.clone(),
        refresh_log_tail: refresh_log_tail.clone(),
        verified_at: Utc::now(),
    };
    runtime
        .attached_tools()
        .save_last_self_update_outcome(&outcome);

    if matched {
        info!(
            update_id = %receipt.update_id,
            git_sha = %observed,
            "verified self-update live on boot"
        );
    } else {
        warn!(
            update_id = %receipt.update_id,
            target_git_sha = %receipt.target_git_sha,
            observed_git_sha = %observed,
            "self-update target commit did not match booted daemon"
        );
    }

    // Dock outcome signal back to the originating project's PM (e.g. `anvil-agents`).
    let origin_pid = ProjectId::new(&receipt.project_id);
    if matches!(runtime.registry().get_project(&origin_pid).await, Ok(Some(_))) {
        let mut body = format!(
            "## Self-Update Post-Boot Verification ({status})\n\
             - **Update ID:** `{}`\n\
             - **Previous SHA:** `{}`\n\
             - **Target SHA:** `{}`\n\
             - **Live Booted SHA:** `{observed}`\n\
             - **Reason:** {}\n\
             - **Outcome:** {detail}\n",
            receipt.update_id,
            receipt.from_git_sha.as_deref().unwrap_or("unknown"),
            receipt.target_git_sha,
            receipt.reason,
        );
        if !matched
            && let Some(ref tail) = refresh_log_tail
            && !tail.trim().is_empty()
        {
            body.push_str(&format!(
                "\n### `last-prod-refresh.log` Tail\n```text\n{}\n```\n",
                tail.trim()
            ));
        }
        let packet = ProjectSignalPacket::new(
            format!("sig-selfupd-{}", &Uuid::new_v4().simple().to_string()[..10]),
            origin_pid,
            ProjectSignalSourceKind::SystemOps,
            "self_update_verifier",
            "Daemon Self-Update Verifier",
            format!("self_update:{status}:{}", receipt.target_git_sha),
            body,
        );
        runtime.dock_project_signal(packet);
    }

    // Wake any sibling projects whose builders were checkpointed & paused/interrupted for the swap.
    for cp in &receipt.interrupted_checkpoints {
        let sibling_pid = ProjectId::new(&cp.project_id);
        if !matches!(runtime.registry().get_project(&sibling_pid).await, Ok(Some(_))) {
            continue;
        }
        let cp_note = cp
            .checkpoint_id
            .as_deref()
            .map(|id| format!("Durable checkpoint `{id}` was captured right before restart."))
            .unwrap_or_else(|| "Work was cooperatively paused before restart.".to_string());
        let body = format!(
            "## Daemon Self-Update Complete — Safe to Resume\n\
             The Anvil daemon restart (`{observed}`) finished cleanly (`status={status}`).\n\
             {cp_note}\n\
             Inspect live workspace/stack state and continue queued/active work on `{}` (`harness={}`, `thread={}`).",
            cp.project_id, cp.harness, cp.thread_id
        );
        let packet = ProjectSignalPacket::new(
            format!("sig-resume-{}", &Uuid::new_v4().simple().to_string()[..10]),
            sibling_pid,
            ProjectSignalSourceKind::SystemOps,
            "self_update_verifier",
            "Daemon Self-Update Verifier",
            format!("self_update_resume:{}", cp.project_id),
            body,
        );
        runtime.dock_project_signal(packet);
    }
}

// =============================================================================
// Built-in Handler: `manage_product_spec` (docs/PRODUCT_SPEC.md)
// =============================================================================

/// List live pending Product Spec change/conflict cards for `project_id`, filtering out any
/// entries whose underlying [`QuestionPromptDto`] is no longer open (`Pending`).
pub fn list_open_product_spec_change_cards(
    runtime: &AnvilRuntime,
    project_id: &str,
) -> crate::error::Result<Vec<ProductSpecChangeCardDto>> {
    runtime.daemon_store().pending_spec_cards(project_id)
}

fn spec_revision(text: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn base_revision(text: &str, mode: ProductSpecApplyMode, heading: Option<&str>) -> String {
    if mode == ProductSpecApplyMode::ReplaceSection
        && let Some(heading) = heading
    {
        let section = anvil_projects::extract_section_excerpt(text, heading, usize::MAX);
        return spec_revision(section.as_deref().unwrap_or_default());
    }
    spec_revision(text)
}

fn spec_term(runtime: &AnvilRuntime) -> crate::error::Result<u64> {
    if !runtime.leadership().is_writable_leader() {
        return Err(crate::error::RuntimeError::NotLeader(
            "Product Spec requires a writable leader".into(),
        ));
    }
    Ok(runtime.leadership().current_term().max(1))
}

pub(crate) fn transition_spec_card(
    runtime: &AnvilRuntime,
    expected: &QuestionPromptDto,
    next: &QuestionPromptDto,
    mirror: Option<anvil_protocol::DaemonEvent>,
) -> crate::error::Result<()> {
    for event in runtime.daemon_store().transition_spec_prompt(
        expected,
        next,
        spec_term(runtime)?,
        runtime.node_id(),
        mirror,
    )? {
        runtime.publish_committed_event(&event);
    }
    Ok(())
}

/// Stage one or more distinct Product Spec change or conflict proposals for `project_id`.
///
/// Guarantees that EVERY item in `changes` is emitted individually as its own focused Execution
/// Inbox Question Card with a unique per-change `topic_key`, structured `product_spec_change`
/// metadata, baseline excerpt (auto-extracted when omitted), and independent pending amendment
/// persistence so approving/editing/rejecting one card never clobbers sibling pending cards.
pub async fn stage_product_spec_changes(
    runtime: &AnvilRuntime,
    _entity_id: &str,
    project_id: &ProjectId,
    changes: Vec<StageProductSpecChangeRequestDto>,
) -> crate::error::Result<Vec<(ProductSpecChangeCardDto, QuestionPromptDto)>> {
    if changes.is_empty() {
        return Err(crate::error::RuntimeError::InvalidArgument(
            "at least one Product Spec change or conflict item is required".to_string(),
        ));
    }
    if changes.len() > MAX_SPEC_CHANGES_PER_CALL {
        return Err(crate::error::RuntimeError::InvalidArgument(format!(
            "cannot stage more than {MAX_SPEC_CHANGES_PER_CALL} Product Spec changes in one request"
        )));
    }

    let project = runtime
        .registry()
        .get_project(project_id)
        .await
        .map_err(|e| crate::error::RuntimeError::Storage(e.to_string()))?
        .ok_or_else(|| {
            crate::error::RuntimeError::NotFound(format!("project '{project_id}' not found"))
        })?;
    if let Some(root) = project.local_repo_path()
        && let Err(msg) = runtime.enforce_sandbox_path_if_enabled(&root.to_string_lossy())
    {
        return Err(crate::error::RuntimeError::Unauthorized(msg));
    }

    let current = anvil_projects::resolve_project_product_spec(
        &project,
        runtime.registry().kb().as_ref(),
    )
    .await;
    let target_path = current
        .relative_path
        .clone()
        .unwrap_or_else(|| anvil_projects::CANONICAL_PRODUCT_SPEC_REL_PATH.to_string());

    // Pre-validate every item BEFORE emitting any card so partial invalid batches fail cleanly.
    struct PreparedChange {
        change_kind: ProductSpecChangeKind,
        mode: ProductSpecApplyMode,
        title: String,
        rationale: String,
        section_heading: Option<String>,
        baseline_excerpt: Option<String>,
        conflicting_instruction: Option<String>,
        proposed_markdown: String,
        topic_key: String,
    }

    let mut prepared: Vec<PreparedChange> = Vec::with_capacity(changes.len());
    let mut batch_topic_keys: HashSet<String> = HashSet::new();

    for (idx, item) in changes.into_iter().enumerate() {
        let title = item.title.trim().to_string();
        if title.is_empty() {
            return Err(crate::error::RuntimeError::InvalidArgument(format!(
                "change #{}: title must not be empty",
                idx + 1
            )));
        }
        let proposed_markdown = item.proposed_markdown.trim().to_string();
        if proposed_markdown.is_empty() {
            return Err(crate::error::RuntimeError::InvalidArgument(format!(
                "change #{}: proposed_markdown must not be empty",
                idx + 1
            )));
        }
        if proposed_markdown.chars().count() > anvil_projects::MAX_PRODUCT_SPEC_WRITE_CHARS {
            return Err(crate::error::RuntimeError::InvalidArgument(format!(
                "change #{}: proposed_markdown exceeds maximum Product Spec size of {} characters",
                idx + 1,
                anvil_projects::MAX_PRODUCT_SPEC_WRITE_CHARS
            )));
        }
        let change_kind = item.change_kind;
        let mode = item.mode.unwrap_or_else(|| match change_kind {
            ProductSpecChangeKind::InitialSpec => ProductSpecApplyMode::ReplaceFull,
            ProductSpecChangeKind::Amendment | ProductSpecChangeKind::Conflict => {
                ProductSpecApplyMode::AppendSection
            }
        });
        let section_heading = item
            .section_heading
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let conflicting_instruction = item
            .conflicting_instruction
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        if change_kind == ProductSpecChangeKind::Conflict && conflicting_instruction.is_none() {
            return Err(crate::error::RuntimeError::InvalidArgument(format!(
                "change #{}: conflict cards require a non-empty `conflicting_instruction` quote",
                idx + 1
            )));
        }
        let baseline_excerpt = item
            .baseline_excerpt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| {
                if s.chars().count() > 1_200 {
                    format!("{}…", s.chars().take(1_200).collect::<String>())
                } else {
                    s.to_string()
                }
            })
            .or_else(|| {
                section_heading.as_deref().and_then(|h| {
                    anvil_projects::extract_section_excerpt(&current.content, h, 800)
                })
            });
        let rationale = {
            let r = item.rationale.trim();
            if r.is_empty() {
                match change_kind {
                    ProductSpecChangeKind::InitialSpec => {
                        "Establish canonical docs/PRODUCT_SPEC.md anchor for autonomous work."
                            .to_string()
                    }
                    ProductSpecChangeKind::Conflict => {
                        "Operator instruction conflicts with baseline docs/PRODUCT_SPEC.md; choose whether to update the spec or keep baseline."
                            .to_string()
                    }
                    ProductSpecChangeKind::Amendment => {
                        "Proposed spec anchor update for operator approval.".to_string()
                    }
                }
            } else {
                r.to_string()
            }
        };

        let mut topic_key = derive_product_spec_topic_key_with_conflict(
            project_id.as_str(),
            change_kind,
            section_heading.as_deref(),
            &title,
            conflicting_instruction.as_deref(),
            item.topic_key.as_deref(),
        );
        if !batch_topic_keys.insert(topic_key.clone()) {
            use sha2::{Digest, Sha256};
            let mut h = Sha256::new();
            h.update(proposed_markdown.as_bytes());
            h.update(b"|");
            h.update(idx.to_string().as_bytes());
            let d = h.finalize();
            let suffix = format!("{:02x}{:02x}{:02x}{:02x}", d[0], d[1], d[2], d[3]);
            topic_key = format!("{topic_key}:{suffix}");
            batch_topic_keys.insert(topic_key.clone());
        }

        prepared.push(PreparedChange {
            change_kind,
            mode,
            title,
            rationale,
            section_heading,
            baseline_excerpt,
            conflicting_instruction,
            proposed_markdown,
            topic_key,
        });
    }

    let mut candidates = Vec::with_capacity(prepared.len());
    for item in prepared {
        let now = Utc::now();
        let preview: String = item.proposed_markdown.chars().take(1_200).collect();
        let target_hint = item
            .section_heading
            .as_deref()
            .map(|h| format!(" under `{h}`"))
            .unwrap_or_default();

        let (card_header, title_prefix, mut body_parts) = match item.change_kind {
            ProductSpecChangeKind::InitialSpec => (
                "Initial Product Spec",
                format!("Product Spec Draft ({})", project.name),
                vec![format!(
                    "Approve creating `{target_path}` (`{}`) for `{}`?",
                    item.mode.as_str(),
                    project.name
                )],
            ),
            ProductSpecChangeKind::Conflict => (
                "Product Spec Conflict",
                format!("Product Spec Conflict ({})", project.name),
                vec![format!(
                    "An instruction conflicts with `{target_path}`{target_hint} for `{}`. Should Anvil update the spec (`{}`) or keep baseline?",
                    project.name,
                    item.mode.as_str()
                )],
            ),
            ProductSpecChangeKind::Amendment => (
                "Product Spec Proposal",
                format!("Product Spec Proposal ({})", project.name),
                vec![format!(
                    "Approve writing this Product Spec update (`{}`{target_hint}) to `{target_path}` for `{}`?",
                    item.mode.as_str(),
                    project.name
                )],
            ),
        };

        if let Some(ref conflict_quote) = item.conflicting_instruction {
            body_parts.push(format!("Conflicting instruction: \"{conflict_quote}\""));
        }
        if let Some(ref excerpt) = item.baseline_excerpt {
            body_parts.push(format!("Current baseline:\n```markdown\n{excerpt}\n```"));
        }
        body_parts.push(format!("Rationale: {}", item.rationale));
        body_parts.push(format!("Proposed spec Markdown:\n```markdown\n{preview}\n```"));

        let q = StructuredQuestionDto {
            id: PRODUCT_SPEC_AMENDMENT_QUESTION_ID.to_string(),
            header: Some(card_header.to_string()),
            question: body_parts.join("\n\n"),
            options: vec![
                QuestionOptionDto {
                    label: PRODUCT_SPEC_APPROVE_OPTION_LABEL.to_string(),
                    description: Some(
                        "Apply this proposed update directly to the repo's docs/PRODUCT_SPEC.md (and refresh active agents)."
                            .to_string(),
                    ),
                    recommended: item.change_kind != ProductSpecChangeKind::Conflict,
                },
                QuestionOptionDto {
                    label: PRODUCT_SPEC_EDIT_APPROVE_OPTION_LABEL.to_string(),
                    description: Some(
                        "Apply your edited Markdown (supplied via Other / editor) directly to docs/PRODUCT_SPEC.md."
                            .to_string(),
                    ),
                    recommended: false,
                },
                QuestionOptionDto {
                    label: PRODUCT_SPEC_REJECT_OPTION_LABEL.to_string(),
                    description: Some(
                        "Reject this change and leave baseline docs/PRODUCT_SPEC.md unchanged."
                            .to_string(),
                    ),
                    recommended: item.change_kind == ProductSpecChangeKind::Conflict,
                },
            ],
            multi_select: false,
            allow_other: true,
            is_secret: false,
        };

        let card = ProductSpecChangeCardDto {
            prompt_id: String::new(),
            project_id: project_id.to_string(),
            change_kind: item.change_kind,
            mode: item.mode,
            title: item.title.clone(),
            section_heading: item.section_heading.clone(),
            baseline_excerpt: item.baseline_excerpt.clone(),
            conflicting_instruction: item.conflicting_instruction.clone(),
            proposed_markdown: item.proposed_markdown.clone(),
            rationale: item.rationale.clone(),
            topic_key: item.topic_key.clone(),
            target_path: target_path.clone(),
            created_at: now,
            base_revision: Some(base_revision(
                &current.content,
                item.mode,
                item.section_heading.as_deref(),
            )),
            pending_write: None,
        };

        let qp = AnvilRuntime::operator_question_candidate(
            QuestionPromptSource::AnvilAgent,
            format!("{title_prefix}: {}", item.title),
            Some(format!(
                "[{}] `{}` update to `{target_path}`{target_hint}: {}",
                item.change_kind.as_str(),
                item.mode.as_str(),
                item.rationale
            )),
            Some(project_id.to_string()),
            Some(item.topic_key.clone()),
            Some(card),
            vec![q],
        );
        candidates.push(qp);
    }

    persist_spec_prompts(runtime, candidates)
}

pub(crate) fn persist_spec_prompts(
    runtime: &AnvilRuntime,
    candidates: Vec<QuestionPromptDto>,
) -> crate::error::Result<Vec<(ProductSpecChangeCardDto, QuestionPromptDto)>> {
    let events = runtime.daemon_store().stage_spec_prompts(
        candidates,
        runtime.inbox_steward().config().topic_reask_cooldown_hours,
        spec_term(runtime)?,
        runtime.node_id(),
    )?;
    let mut staged = Vec::with_capacity(events.len());
    for event in events {
        runtime.publish_committed_event(&event);
        if let anvil_protocol::DaemonEvent::QuestionPromptUpdated { prompt, .. } = event.event {
            let card = prompt.product_spec_change.clone().ok_or_else(|| {
                crate::error::RuntimeError::Storage("missing admitted Product Spec card".into())
            })?;
            staged.push((card, prompt));
        }
    }
    Ok(staged)
}

/// Outcome returned by [`resolve_product_spec_change`].
#[derive(Debug, Clone)]
pub struct ResolvedProductSpecChangeOutcome {
    pub action: ProductSpecChangeResolutionAction,
    pub applied: bool,
    pub prompt: QuestionPromptDto,
    pub spec: anvil_projects::ResolvedProductSpec,
    pub sections: Vec<anvil_protocol::ProductSpecSectionDto>,
    pub pending_changes: Vec<ProductSpecChangeCardDto>,
}

/// Operator-only direct resolution (`approve`, `edit_and_approve`, `reject`) for a single pending
/// Product Spec change or conflict Question Card.
///
/// Updates `docs/PRODUCT_SPEC.md` atomically via [`anvil_projects::ProductSpecMutation`]
/// (mirroring KB `product-spec` and refreshing active builder contracts) while leaving all other
/// concurrently pending Product Spec cards for the same project untouched.
pub async fn resolve_product_spec_change(
    runtime: &AnvilRuntime,
    request: ResolveProductSpecChangeRequestDto,
    caller_is_admin: bool,
) -> crate::error::Result<ResolvedProductSpecChangeOutcome> {
    if !caller_is_admin {
        return Err(crate::error::RuntimeError::Unauthorized(
            "resolving a Product Spec change or conflict card requires 'admin' scope".to_string(),
        ));
    }

    let prompt_id = request.prompt_id.trim();
    if prompt_id.is_empty() {
        return Err(crate::error::RuntimeError::InvalidArgument(
            "prompt_id must not be empty".to_string(),
        ));
    }
    let project_id = request.project_id.trim();
    if project_id.is_empty() {
        return Err(crate::error::RuntimeError::InvalidArgument(
            "project_id must not be empty".to_string(),
        ));
    }

    let prompt = runtime
        .daemon_store()
        .get_question_prompt(prompt_id)?
        .ok_or_else(|| {
            crate::error::RuntimeError::NotFound(format!("question prompt '{prompt_id}' not found"))
        })?;
    resolve_spec_card(runtime, prompt, request).await
}

/// Generic answers must use the same claim as the dedicated endpoint. Only a selected
/// approval label authorizes a write. Free text alone can never approve an amendment.
pub(crate) async fn answer_spec_card(
    runtime: &AnvilRuntime,
    prompt: &QuestionPromptDto,
    answers: &[QuestionAnswerDto],
    caller_is_admin: bool,
) -> crate::error::Result<QuestionPromptDto> {
    use crate::error::RuntimeError;
    if !caller_is_admin {
        return Err(RuntimeError::Unauthorized(
            "Product Spec approval requires admin".into(),
        ));
    }
    let [answer] = answers else {
        return Err(RuntimeError::InvalidArgument(
            "expected one Product Spec answer".into(),
        ));
    };
    if answer.question_id != PRODUCT_SPEC_AMENDMENT_QUESTION_ID || answer.selected.len() > 1 {
        return Err(RuntimeError::InvalidArgument(
            "invalid Product Spec answer".into(),
        ));
    }
    let selected = answer
        .selected
        .first()
        .map(|s| s.trim())
        .unwrap_or_default();
    let action = if selected.eq_ignore_ascii_case(PRODUCT_SPEC_APPROVE_OPTION_LABEL) {
        ProductSpecChangeResolutionAction::Approve
    } else if selected.eq_ignore_ascii_case(PRODUCT_SPEC_EDIT_APPROVE_OPTION_LABEL) {
        ProductSpecChangeResolutionAction::EditAndApprove
    } else if selected.eq_ignore_ascii_case(PRODUCT_SPEC_REJECT_OPTION_LABEL)
        || (selected.is_empty()
            && answer
                .other_text
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()))
    {
        ProductSpecChangeResolutionAction::Reject
    } else {
        return Err(RuntimeError::InvalidArgument(
            "unknown Product Spec answer".into(),
        ));
    };
    let edited = action == ProductSpecChangeResolutionAction::EditAndApprove;
    let request = ResolveProductSpecChangeRequestDto {
        project_id: prompt
            .project_id
            .clone()
            .ok_or_else(|| RuntimeError::Storage("unbound Product Spec prompt".into()))?,
        prompt_id: prompt.prompt_id.clone(),
        action,
        edited_markdown: if edited {
            answer.other_text.clone()
        } else {
            None
        },
        edited_section_heading: None,
        edited_mode: None,
        note: if edited {
            None
        } else {
            answer.other_text.clone()
        },
    };
    Ok(resolve_spec_card(runtime, prompt.clone(), request)
        .await?
        .prompt)
}

async fn resolve_spec_card(
    runtime: &AnvilRuntime,
    mut prompt: QuestionPromptDto,
    request: ResolveProductSpecChangeRequestDto,
) -> crate::error::Result<ResolvedProductSpecChangeOutcome> {
    use crate::error::RuntimeError;
    use ProductSpecChangeResolutionAction::*;
    if !prompt.status.is_open() {
        return Err(RuntimeError::Conflict(format!(
            "question prompt '{}' is already {}",
            prompt.prompt_id,
            prompt.status.as_str()
        )));
    }
    let mut card = prompt
        .product_spec_change
        .clone()
        .ok_or_else(|| RuntimeError::NotFound("no Product Spec card for this prompt".into()))?;
    if prompt.project_id.as_deref() != Some(&card.project_id) || prompt.prompt_id != card.prompt_id
    {
        return Err(RuntimeError::Storage(
            "inconsistent Product Spec card identity".into(),
        ));
    }
    if !card
        .project_id
        .eq_ignore_ascii_case(request.project_id.trim())
    {
        return Err(RuntimeError::InvalidArgument(
            "Product Spec card belongs to a different project".into(),
        ));
    }
    if card
        .pending_write
        .as_ref()
        .is_some_and(|intent| intent.request != request)
    {
        return Err(RuntimeError::Conflict(
            "a different Product Spec decision is already in progress".into(),
        ));
    }
    let project = runtime
        .registry()
        .get_project(&ProjectId::new(&card.project_id))
        .await
        .map_err(|e| RuntimeError::Storage(e.to_string()))?
        .ok_or_else(|| {
            RuntimeError::NotFound(format!("project '{}' not found", card.project_id))
        })?;
    if let Some(root) = project.local_repo_path()
        && let Err(msg) = runtime.enforce_sandbox_path_if_enabled(&root.to_string_lossy())
    {
        return Err(RuntimeError::Unauthorized(msg));
    }

    let (answer_label, answer_note) = match request.action {
        Approve => (PRODUCT_SPEC_APPROVE_OPTION_LABEL, request.note.clone()),
        Reject => (PRODUCT_SPEC_REJECT_OPTION_LABEL, request.note.clone()),
        EditAndApprove => {
            let edited = request
                .edited_markdown
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    RuntimeError::InvalidArgument(
                        "edit_and_approve requires non-empty edited_markdown".into(),
                    )
                })?;
            card.proposed_markdown = edited.to_owned();
            if let Some(mode) = request.edited_mode {
                card.mode = mode;
            }
            if let Some(h) = request
                .edited_section_heading
                .as_deref()
                .map(str::trim)
                .filter(|h| !h.is_empty())
            {
                card.section_heading = Some(h.to_owned());
            }
            (
                PRODUCT_SPEC_EDIT_APPROVE_OPTION_LABEL,
                request.note.clone().or_else(|| Some(edited.into())),
            )
        }
    };

    let registry = runtime.registry();
    let kb = registry.kb();
    let applied = request.action != Reject;
    let mut expected = prompt.clone();
    let mutation = if applied {
        // Serialize the read, durable CAS, replacement, mirror and final decision. Rejection
        // races this operation via the same CAS and cannot override an in-flight approval.
        Some(anvil_projects::ProductSpecMutation::begin(&project, kb.as_ref()).await?)
    } else {
        None
    };
    let saved_spec = if let Some(mutation) = &mutation {
        let current = mutation.current();
        let before = spec_revision(current);
        let intent = card.pending_write.as_ref();
        let already_written = intent.is_some_and(|i| i.after_sha256 == before);
        let next = if already_written {
            current.to_owned()
        } else {
            if let Some(intent) = intent {
                if before != intent.before_sha256 {
                    return Err(RuntimeError::Conflict(
                        "Product Spec changed since approval was claimed".into(),
                    ));
                }
            } else if card.mode != ProductSpecApplyMode::AppendSection {
                let original = prompt.product_spec_change.as_ref().unwrap();
                let revision =
                    base_revision(current, original.mode, original.section_heading.as_deref());
                if original
                    .base_revision
                    .as_ref()
                    .is_some_and(|base| *base != revision)
                {
                    return Err(RuntimeError::Conflict(
                        "Product Spec changed since this proposal was staged".into(),
                    ));
                }
            }
            anvil_projects::product_spec::normalize_product_spec(
                &anvil_projects::apply_approved_spec_amendment(
                    current,
                    &project.name,
                    &project.summary,
                    card.mode.as_str(),
                    card.section_heading.as_deref(),
                    &card.proposed_markdown,
                ),
            )?
        };
        let after = spec_revision(&next);
        if intent.is_some_and(|i| i.after_sha256 != after) {
            return Err(RuntimeError::Conflict(
                "Product Spec recovery content differs from approved revision".into(),
            ));
        }
        let mut claimed = prompt.clone();
        claimed.product_spec_change.as_mut().unwrap().pending_write =
            Some(anvil_protocol::ProductSpecPendingWrite {
                claim_id: uuid::Uuid::new_v4().to_string(),
                request: request.clone(),
                before_sha256: before,
                after_sha256: after,
            });
        transition_spec_card(runtime, &prompt, &claimed, None)?;
        expected = claimed;
        // A failure from here on leaves the original card and approval intent retryable.
        mutation.save(&next).await?
    } else {
        anvil_projects::resolve_project_product_spec(&project, kb.as_ref()).await
    };

    card.pending_write = None;
    prompt.product_spec_change = Some(card);
    prompt.status = QuestionPromptStatus::Answered;
    prompt.answers = vec![QuestionAnswerDto {
        question_id: PRODUCT_SPEC_AMENDMENT_QUESTION_ID.to_string(),
        selected: vec![answer_label.to_string()],
        other_text: answer_note,
    }];
    prompt.resolved_by = Some("user".to_string());
    prompt.resolved_at = Some(Utc::now());
    let mirror = applied.then(|| anvil_protocol::DaemonEvent::KbDocWritten {
        project_id: project.id.to_string(),
        slug: anvil_projects::PRODUCT_SPEC_KB_SLUG.into(),
        title: format!("Product Spec — {}", project.name),
        content: saved_spec.content.clone(),
    });
    transition_spec_card(runtime, &expected, &prompt, mirror)?;
    drop(mutation);
    runtime.mark_user_activity();
    if applied {
        anvil_project_manager::sync_all_projects_stack_contracts(
            &runtime.registry(),
            &runtime.workers(),
        )
        .await;
    }
    let sections = anvil_projects::parse_product_spec_sections(&saved_spec.content);
    let pending_changes = list_open_product_spec_change_cards(runtime, project.id.as_str())?;
    Ok(ResolvedProductSpecChangeOutcome {
        action: request.action,
        applied,
        prompt,
        spec: saved_spec,
        sections,
        pending_changes,
    })
}

async fn execute_manage_product_spec(
    runtime: &AnvilRuntime,
    entity_id: &str,
    project_id: &ProjectId,
    args: Value,
) -> Result<String, String> {
    let action = args["action"]
        .as_str()
        .map(str::trim)
        .unwrap_or("read")
        .to_ascii_lowercase();
    let project = runtime
        .registry()
        .get_project(project_id)
        .await
        .map_err(|e| format!("project `{project_id}` lookup failed: {e}"))?
        .ok_or_else(|| format!("project `{project_id}` not found"))?;

    match action.as_str() {
        "read" => {
            if let Some(root) = project.local_repo_path() {
                runtime.enforce_sandbox_path_if_enabled(&root.to_string_lossy())?;
            }
            let spec = anvil_projects::resolve_project_product_spec(
                &project,
                runtime.registry().kb().as_ref(),
            )
            .await;
            let sections = anvil_projects::parse_product_spec_sections(&spec.content);
            let pending_changes = list_open_product_spec_change_cards(runtime, project_id.as_str())
                .map_err(|e| e.to_string())?;
            let starter = if spec.exists {
                None
            } else {
                Some(anvil_projects::starter_product_spec_template(
                    &project.name,
                    &project.summary,
                ))
            };
            let payload = json!({
                "ok": true,
                "action": "read",
                "canonical_rel_path": anvil_projects::CANONICAL_PRODUCT_SPEC_REL_PATH,
                "spec": spec,
                "sections": sections,
                "pending_changes": pending_changes,
                "starter_template": starter,
            });
            Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()))
        }
        "record_settled_decision" => {
            let prompt_id = args["prompt_id"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    "record_settled_decision requires an answered `prompt_id`".to_string()
                })?;
            let decision = args["decision"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "record_settled_decision requires a non-empty `decision`".to_string())?;

            // Strictly verify against DaemonStore that the operator genuinely answered this prompt
            // for this project (agents can NEVER forge settled operator decisions).
            let prompt = runtime
                .daemon_store()
                .get_question_prompt(prompt_id)
                .map_err(|e| format!("lookup prompt `{prompt_id}` failed: {e}"))?
                .ok_or_else(|| {
                    format!(
                        "SECURITY GUARD: question prompt `{prompt_id}` does not exist in DaemonStore"
                    )
                })?;
            if prompt.status != QuestionPromptStatus::Answered {
                return Err(format!(
                    "SECURITY GUARD: prompt `{prompt_id}` is `{}` (must be `answered` by the operator before recording in docs/PRODUCT_SPEC.md)",
                    prompt.status.as_str()
                ));
            }
            // H6: Strictly require `Some(project_id)` matching the target project (global prompts
            // with `project_id == None` or empty string can NEVER be claimed by a project).
            match prompt
                .project_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(pid_str) if pid_str.eq_ignore_ascii_case(project_id.as_str()) => {}
                Some(pid_str) => {
                    return Err(format!(
                        "SECURITY GUARD: prompt `{prompt_id}` belongs to project `{pid_str}`, not `{project_id}`"
                    ));
                }
                None => {
                    return Err(format!(
                        "SECURITY GUARD: prompt `{prompt_id}` has no bound project_id and cannot be recorded as a settled decision for `{project_id}`"
                    ));
                }
            }
            if let Some(root) = project.local_repo_path() {
                runtime.enforce_sandbox_path_if_enabled(&root.to_string_lossy())?;
            }

            let title = args["title"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(prompt.title.as_str())
                .to_string();
            let decided_date = prompt
                .resolved_at
                .unwrap_or_else(Utc::now)
                .format("%Y-%m-%d")
                .to_string();

            let proj_name = project.name.clone();
            let proj_summary = project.summary.clone();
            let pid_str = prompt_id.to_string();
            let dec_str = decision.to_string();
            let (saved, added) = anvil_projects::mutate_project_product_spec(
                &project,
                runtime.registry().kb().as_ref(),
                move |current| {
                    let (updated_md, added) = anvil_projects::append_settled_decision_markdown(
                        &current.content,
                        &proj_name,
                        &proj_summary,
                        &pid_str,
                        &title,
                        &dec_str,
                        &decided_date,
                    );
                    Ok(if added { Some(updated_md) } else { None })
                },
            )
            .await
            .map_err(|e| e.to_string())?;
            if added {
                anvil_project_manager::sync_all_projects_stack_contracts(
                    &runtime.registry(),
                    &runtime.workers(),
                )
                .await;
            }
            let payload = json!({
                "ok": true,
                "action": "record_settled_decision",
                "recorded": added,
                "prompt_id": prompt_id,
                "source_kind": saved.source_kind.as_str(),
                "relative_path": saved.relative_path,
                "absolute_path": saved.absolute_path,
                "message": if added {
                    format!("Appended verified operator decision from `{prompt_id}` to {}.", saved.relative_path.as_deref().unwrap_or("KB:product-spec"))
                } else {
                    format!("Decision for `{prompt_id}` was already recorded in Product Spec.")
                }
            });
            Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()))
        }
        "propose_amendment" | "propose_conflict" => {
            let default_kind = if action == "propose_conflict" {
                ProductSpecChangeKind::Conflict
            } else {
                ProductSpecChangeKind::Amendment
            };

            let parse_change_obj = |obj: &Value| -> Result<StageProductSpecChangeRequestDto, String> {
                let change_kind = match obj["change_kind"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(raw) => ProductSpecChangeKind::parse(raw).ok_or_else(|| {
                        format!("invalid change_kind '{raw}' (expected initial_spec|amendment|conflict)")
                    })?,
                    None => default_kind,
                };
                let mode = match obj["mode"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(raw) => Some(ProductSpecApplyMode::parse(raw).ok_or_else(|| {
                        format!("mode must be 'append_section', 'replace_section', or 'replace_full' (got '{raw}')")
                    })?),
                    None => None,
                };
                let title = obj["title"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| format!("{action} requires a non-empty `title`"))?
                    .to_string();
                let proposed_markdown = obj["proposed_markdown"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| format!("{action} requires non-empty `proposed_markdown`"))?
                    .to_string();
                let rationale = obj["rationale"]
                    .as_str()
                    .map(str::trim)
                    .unwrap_or("")
                    .to_string();
                Ok(StageProductSpecChangeRequestDto {
                    change_kind,
                    title,
                    rationale,
                    mode,
                    section_heading: obj["section_heading"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string),
                    baseline_excerpt: obj["baseline_excerpt"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string),
                    conflicting_instruction: obj["conflicting_instruction"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string),
                    proposed_markdown,
                    topic_key: obj["topic_key"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string),
                })
            };

            let items: Vec<StageProductSpecChangeRequestDto> =
                if let Some(arr) = args["changes"].as_array() {
                    if arr.is_empty() {
                        return Err(format!("{action} `changes` array must not be empty"));
                    }
                    let mut parsed = Vec::with_capacity(arr.len());
                    for entry in arr {
                        parsed.push(parse_change_obj(entry)?);
                    }
                    parsed
                } else {
                    vec![parse_change_obj(&args)?]
                };

            let staged = stage_product_spec_changes(runtime, entity_id, project_id, items)
                .await
                .map_err(|e| e.to_string())?;

            let prompt_ids: Vec<String> = staged.iter().map(|(c, _)| c.prompt_id.clone()).collect();
            let cards: Vec<&ProductSpecChangeCardDto> = staged.iter().map(|(c, _)| c).collect();
            let first_prompt_id = prompt_ids.first().cloned().unwrap_or_default();
            let payload = json!({
                "ok": true,
                "action": action,
                "status": "awaiting_operator_approval",
                "prompt_id": first_prompt_id,
                "prompt_ids": prompt_ids,
                "staged_count": staged.len(),
                "cards": cards,
                "target_path": anvil_projects::CANONICAL_PRODUCT_SPEC_REL_PATH,
                "message": format!(
                    "Published {} focused Product Spec Question Card(s) to the Execution Inbox. Approving, editing, or rejecting any individual card updates docs/PRODUCT_SPEC.md cleanly without clobbering sibling pending cards.",
                    staged.len()
                )
            });
            Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()))
        }
        other => Err(format!(
            "unknown manage_product_spec action '{other}' (expected read|record_settled_decision|propose_amendment|propose_conflict)"
        )),
    }
}

// =============================================================================
// Built-in Handler: `self_update_from_source`
// =============================================================================

#[derive(Debug, Clone)]
struct BusyBuilderState {
    project_id: ProjectId,
    worker_id: anvil_projects::WorkerId,
    harness: anvil_projects::HarnessKind,
    thread_id: String,
    model: String,
    active_tool: Option<String>,
    baseline_assistant_text: Option<String>,
    checkpoint_id: Option<String>,
    checkpoint_validated: bool,
    checkpoint_error: Option<String>,
    abort_error: Option<String>,
    notified: bool,
    do_not_interrupt_reason: Option<String>,
}

type BuilderKey = (ProjectId, anvil_projects::HarnessKind, String);

impl BusyBuilderState {
    fn key(&self) -> BuilderKey {
        (
            self.project_id.clone(),
            self.harness,
            self.thread_id.clone(),
        )
    }

    fn merge(&mut self, other: Self) {
        self.active_tool = self.active_tool.take().or(other.active_tool);
        self.baseline_assistant_text = self
            .baseline_assistant_text
            .take()
            .or(other.baseline_assistant_text);
        if self.checkpoint_id.is_none()
            || (!self.checkpoint_validated && other.checkpoint_validated)
        {
            self.checkpoint_id = other.checkpoint_id;
            self.checkpoint_validated = other.checkpoint_validated;
            self.checkpoint_error = other.checkpoint_error.or(self.checkpoint_error.take());
        }
        self.abort_error = self.abort_error.take().or(other.abort_error);
        self.notified |= other.notified;
        self.do_not_interrupt_reason = self
            .do_not_interrupt_reason
            .take()
            .or(other.do_not_interrupt_reason);
    }

    fn from_snapshot(s: anvil_workers::ThreadSnapshot) -> Self {
        Self {
            project_id: s.project_id,
            worker_id: s.worker_id,
            harness: s.harness_kind,
            thread_id: s.thread_id,
            model: s.model,
            active_tool: s.active_tool,
            baseline_assistant_text: s.last_assistant_text,
            checkpoint_id: None,
            checkpoint_validated: false,
            checkpoint_error: None,
            abort_error: None,
            notified: false,
            do_not_interrupt_reason: None,
        }
    }
}

fn merge_busy_builders(busy: &mut Vec<BusyBuilderState>) {
    let mut positions = HashMap::<BuilderKey, usize>::new();
    for b in std::mem::take(busy) {
        let index = *positions.entry(b.key()).or_insert(busy.len());
        if let Some(previous) = busy.get_mut(index) {
            previous.merge(b);
        } else {
            busy.push(b);
        }
    }
}

const DEFAULT_DRAIN_WATCHDOG_EXTRA_SECS: u64 = 120;

struct DrainGuard {
    runtime: AnvilRuntime,
    guard: Option<anvil_workers::WorkerDrainGuard>,
}

impl DrainGuard {
    fn arm(runtime: AnvilRuntime) -> Self {
        let guard = runtime.workers().enter_draining_for_update();
        Self {
            runtime,
            guard: Some(guard),
        }
    }

    /// Hand the refcounted drain guard to a bounded watchdog task after scheduling a detached
    /// refresh/rollback (`C8`). Normally systemd stops this process within `delay_secs`; if the
    /// detached unit fails before stopping this process, the watchdog releases the drain guard
    /// and clears the stale pending receipt so builders are never permanently wedged.
    fn disarm_with_watchdog(
        mut self,
        delay_secs: u64,
        expected_update_id: String,
        watchdog_extra_secs: u64,
    ) {
        let Some(worker_guard) = self.guard.take() else {
            return;
        };
        let rt = self.runtime.clone();
        let wait_secs = delay_secs.saturating_add(watchdog_extra_secs);
        tokio::spawn(async move {
            let _worker_guard = worker_guard;
            tokio::time::sleep(Duration::from_secs(wait_secs)).await;
            let cleared = rt
                .attached_tools()
                .take_pending_self_update_if_matching(&expected_update_id)
                .is_some();
            warn!(
                update_id = %expected_update_id,
                wait_secs,
                cleared_pending_receipt = cleared,
                "self-update detached refresh watchdog expired while daemon is still running; releasing drain gate"
            );
        });
    }
}

impl Drop for DrainGuard {
    fn drop(&mut self) {
        let _ = self.guard.take();
    }
}

async fn execute_self_update_from_source(
    runtime: &AnvilRuntime,
    entity_id: &str,
    project_id: &ProjectId,
    config: &Value,
    args: Value,
) -> Result<String, String> {
    let action = args["action"]
        .as_str()
        .map(str::trim)
        .unwrap_or("status")
        .to_ascii_lowercase();
    let reason = args["reason"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Applying committed changes from workspace")
        .to_string();

    let repo_root = resolve_local_project_repo(runtime, project_id).await?;
    let refresh_script = resolve_refresh_script(runtime, &repo_root, config)?;
    let running_build = runtime.self_build_info();
    let git_info = inspect_git_state(&repo_root, running_build.as_ref()).await?;
    let last_outcome = runtime.attached_tools().last_self_update_outcome();

    match action.as_str() {
        "status" => {
            let busy = inspect_busy_builders(runtime).await;
            let payload = json!({
                "ok": true,
                "action": "status",
                "entity_id": entity_id,
                "project_id": project_id.as_str(),
                "repo_root": repo_root.display().to_string(),
                "refresh_script": refresh_script.display().to_string(),
                "running_build": running_build,
                "git": git_info.to_json(),
                "update_available": git_info.update_available,
                "draining_for_update": runtime.workers().is_draining_for_update(),
                "busy_builders": busy.iter().map(busy_builder_json).collect::<Vec<_>>(),
                "busy_builder_count": busy.len(),
                "last_update_outcome": last_outcome,
            });
            Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()))
        }
        "notify_stopping_point" => {
            let drain_timeout = args["drain_timeout_secs"]
                .as_u64()
                .unwrap_or(30)
                .min(MAX_DRAIN_TIMEOUT_SECS);
            let mut busy = inspect_busy_builders(runtime).await;
            if busy.is_empty() {
                let payload = json!({
                    "ok": true,
                    "action": "notify_stopping_point",
                    "status": "all_idle",
                    "busy_builders": [],
                    "message": "No active builders are currently running; safe to proceed immediately with `self_update_from_source(action=\"update\")`."
                });
                return Ok(
                    serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string())
                );
            }
            let notice = build_stopping_point_steer_notice(&git_info.head_short, &reason);
            notify_and_checkpoint_builders(runtime, &mut busy, &notice).await;
            let (settled, remaining) =
                poll_builders_until_settled(runtime, &mut busy, drain_timeout).await;
            let dni: Vec<Value> = remaining
                .iter()
                .filter(|b| b.do_not_interrupt_reason.is_some())
                .map(busy_builder_json)
                .collect();
            let payload = json!({
                "ok": true,
                "action": "notify_stopping_point",
                "status": if remaining.is_empty() { "all_settled" } else if !dni.is_empty() { "do_not_interrupt_requested" } else { "still_busy" },
                "settled_projects": settled,
                "remaining_busy_builders": remaining.iter().map(busy_builder_json).collect::<Vec<_>>(),
                "do_not_interrupt_builders": dni,
            });
            Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()))
        }
        "rollback" => {
            let _single_flight = runtime
                .attached_tools()
                .try_lock_self_update()
                .ok_or_else(|| {
                    "Another self-update or rollback is already in progress; wait for it to finish before starting another.".to_string()
                })?;
            let delay_secs = args["delay_secs"]
                .as_u64()
                .unwrap_or(DEFAULT_DETACH_DELAY_SECS)
                .clamp(2, 30);
            let watchdog_extra_secs = config
                .get("drain_watchdog_extra_secs")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_DRAIN_WATCHDOG_EXTRA_SECS);
            let notify_active = args["notify_active_builders"].as_bool().unwrap_or(true);
            let drain_timeout = args["drain_timeout_secs"]
                .as_u64()
                .unwrap_or(DEFAULT_DRAIN_TIMEOUT_SECS)
                .min(MAX_DRAIN_TIMEOUT_SECS);
            let interrupt_if_safe = args["interrupt_if_safe"].as_bool().unwrap_or(false);
            let teardown_timeout_secs = config
                .get("interrupt_teardown_timeout_secs")
                .and_then(Value::as_u64)
                .unwrap_or(8);
            let poll_interval_ms = config
                .get("drain_poll_interval_ms")
                .and_then(Value::as_u64)
                .unwrap_or(1500)
                .clamp(20, 5000);

            let drain_guard = DrainGuard::arm(runtime.clone());
            let drain_res = coordinate_cooperative_drain_with_options(
                runtime,
                ".prev rollback",
                &reason,
                notify_active,
                drain_timeout,
                interrupt_if_safe,
                teardown_timeout_secs,
                Duration::from_millis(poll_interval_ms),
            )
            .await;
            let interrupted_checkpoints = match drain_res {
                CooperativeDrainOutcome::Ready {
                    interrupted_checkpoints,
                } => interrupted_checkpoints,
                CooperativeDrainOutcome::DeferredBusy {
                    remaining,
                    settled,
                    in_flight_workloads,
                } => {
                    let payload = json!({
                        "ok": false,
                        "action": "rollback",
                        "status": "deferred_busy",
                        "settled_projects": settled,
                        "in_flight_workloads": in_flight_workloads,
                        "busy_builders": remaining.iter().map(busy_builder_json).collect::<Vec<_>>(),
                        "message": "Rollback deferred because active builder(s) or admitted workload(s) have not reached a safe stopping point yet (or signaled DO NOT INTERRUPT)."
                    });
                    return Ok(serde_json::to_string_pretty(&payload)
                        .unwrap_or_else(|_| payload.to_string()));
                }
                CooperativeDrainOutcome::InterruptFailed {
                    remaining,
                    settled,
                    interrupted_checkpoints,
                    failures,
                    in_flight_workloads,
                } => {
                    let payload = json!({
                        "ok": false,
                        "action": "rollback",
                        "status": "interrupt_failed",
                        "settled_projects": settled,
                        "in_flight_workloads": in_flight_workloads,
                        "interrupted_checkpoints": interrupted_checkpoints,
                        "busy_builders": remaining.iter().map(busy_builder_json).collect::<Vec<_>>(),
                        "failures": failures,
                        "message": "Rollback refused: could not capture/validate recovery checkpoint or confirm clean worker termination for all active builders."
                    });
                    return Ok(serde_json::to_string_pretty(&payload)
                        .unwrap_or_else(|_| payload.to_string()));
                }
            };

            let update_id = format!("upd-rb-{}", &Uuid::new_v4().simple().to_string()[..10]);
            let receipt = PendingSelfUpdateReceipt {
                update_id: update_id.clone(),
                entity_id: entity_id.to_string(),
                project_id: project_id.to_string(),
                target_node_id: Some(runtime.identity().node_id.to_string()),
                from_git_sha: running_build.as_ref().map(|b| b.git_sha.clone()),
                target_git_sha: "rollback:.prev".to_string(),
                reason: reason.clone(),
                skip_ui: false,
                is_rollback: true,
                interrupted_checkpoints: interrupted_checkpoints.clone(),
                requested_at: Utc::now(),
            };
            runtime.attached_tools().save_pending_self_update(&receipt);

            let mut cmd_args = vec![
                "--rollback".to_string(),
                "--detached".to_string(),
                "--delay".to_string(),
                delay_secs.to_string(),
            ];
            if let Some(extra) = config.get("extra_args").and_then(Value::as_array) {
                for v in extra.iter().filter_map(Value::as_str) {
                    cmd_args.push(v.to_string());
                }
            }
            let out = run_script_with_timeout(&refresh_script, &cmd_args, &repo_root, 60).await?;
            if !out.success {
                let _ = runtime
                    .attached_tools()
                    .take_pending_self_update_if_matching(&update_id);
                return Err(format!(
                    "detached rollback trigger failed ({}): {}",
                    out.exit_status_detail, out.combined_output
                ));
            }
            // Keep drain gate armed until the detached unit stops this process in `delay_secs`,
            // with a bounded watchdog reset in case the detached unit fails before stopping us.
            drain_guard.disarm_with_watchdog(delay_secs, update_id.clone(), watchdog_extra_secs);
            let payload = json!({
                "ok": true,
                "action": "rollback",
                "status": "scheduled_detached_rollback",
                "update_id": update_id,
                "delay_secs": delay_secs,
                "interrupted_checkpoints": interrupted_checkpoints,
                "output": out.combined_output,
            });
            Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()))
        }
        "update" => {
            let _single_flight = runtime
                .attached_tools()
                .try_lock_self_update()
                .ok_or_else(|| {
                    "Another self-update or rollback is already in progress; wait for it to finish before starting another.".to_string()
                })?;
            let allow_branch = args["allow_branch"].as_bool().unwrap_or(false);
            let force_rebuild = args["force_rebuild"].as_bool().unwrap_or(false);
            let notify_active = args["notify_active_builders"].as_bool().unwrap_or(true);
            let drain_timeout = args["drain_timeout_secs"]
                .as_u64()
                .unwrap_or(DEFAULT_DRAIN_TIMEOUT_SECS)
                .min(MAX_DRAIN_TIMEOUT_SECS);
            let interrupt_if_safe = args["interrupt_if_safe"].as_bool().unwrap_or(false);
            let delay_secs = args["delay_secs"]
                .as_u64()
                .unwrap_or(DEFAULT_DETACH_DELAY_SECS)
                .clamp(2, 30);
            let watchdog_extra_secs = config
                .get("drain_watchdog_extra_secs")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_DRAIN_WATCHDOG_EXTRA_SECS);

            if !allow_branch && git_info.branch != "master" {
                return Err(format!(
                    "Refusing self-update from branch '{}' (expected 'master'). Commit/merge onto master or pass allow_branch=true.",
                    git_info.branch
                ));
            }
            if !git_info.is_clean {
                return Err(format!(
                    "Refusing self-update with uncommitted working-tree changes in {} ({} dirty entries). Commit verified changes first.",
                    repo_root.display(),
                    git_info.dirty_entries.len()
                ));
            }
            if !force_rebuild && !git_info.update_available {
                let payload = json!({
                    "ok": true,
                    "action": "update",
                    "status": "already_up_to_date",
                    "running_git_sha": running_build.as_ref().map(|b| b.git_sha.as_str()),
                    "head_git_sha": git_info.head_short,
                    "message": "Running daemon already matches workspace HEAD; pass force_rebuild=true to rebuild anyway."
                });
                return Ok(
                    serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string())
                );
            }

            let skip_ui = match args["skip_ui"].as_bool() {
                Some(explicit) => explicit,
                None => !git_info.ui_changed,
            };

            // Phase 1: Synchronous non-disruptive build & pre-flight verification!
            // If compilation fails, prod and all sibling builders remain 100% untouched.
            let skip_build_phase = config
                .get("skip_build_for_test")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut build_log = String::new();
            if !skip_build_phase {
                if !skip_ui {
                    let ui_dir = repo_root.join("apps/excalidraw-bridge");
                    if ui_dir.is_dir() {
                        let wasm_out =
                            run_command_with_timeout("npm", &["run", "build:wasm"], &ui_dir, 600)
                                .await?;
                        if !wasm_out.success {
                            return Err(format!(
                                "Studio WASM build failed (prod untouched, {}):\n{}",
                                wasm_out.exit_status_detail, wasm_out.combined_output
                            ));
                        }
                        let ui_out =
                            run_command_with_timeout("npm", &["run", "build"], &ui_dir, 600)
                                .await?;
                        if !ui_out.success {
                            return Err(format!(
                                "Studio UI build failed (prod untouched, {}):\n{}",
                                ui_out.exit_status_detail, ui_out.combined_output
                            ));
                        }
                        build_log.push_str("Studio WASM + UI build passed.\n");
                    }
                } else {
                    build_log.push_str("Skipped Studio WASM + UI build (no UI/Iso changes).\n");
                }

                let cargo_out = run_command_with_timeout(
                    "cargo",
                    &[
                        "build",
                        "--release",
                        "--bin",
                        "anvil-agentd",
                        "--bin",
                        "anvil-viz-server",
                    ],
                    &repo_root,
                    1200,
                )
                .await?;
                if !cargo_out.success {
                    return Err(format!(
                        "Release cargo build failed (prod untouched, {}):\n{}",
                        cargo_out.exit_status_detail, cargo_out.combined_output
                    ));
                }

                let built_agentd = repo_root.join("target/release/anvil-agentd");
                let ver_out = run_script_with_timeout(
                    &built_agentd,
                    &["--version".to_string()],
                    &repo_root,
                    20,
                )
                .await?;
                if !ver_out.success {
                    return Err(format!(
                        "Built anvil-agentd --version pre-flight failed (prod untouched, {}): {}",
                        ver_out.exit_status_detail, ver_out.combined_output
                    ));
                }
                build_log.push_str(&format!(
                    "Release binaries built & pre-flight verified: {}\n",
                    ver_out.combined_output.trim()
                ));
            }

            // Phase 2: Enter transient drain gate + cooperative stopping-point protocol.
            let teardown_timeout_secs = config
                .get("interrupt_teardown_timeout_secs")
                .and_then(Value::as_u64)
                .unwrap_or(8);
            let poll_interval_ms = config
                .get("drain_poll_interval_ms")
                .and_then(Value::as_u64)
                .unwrap_or(1500)
                .clamp(20, 5000);
            let drain_guard = DrainGuard::arm(runtime.clone());
            let drain_res = coordinate_cooperative_drain_with_options(
                runtime,
                &git_info.head_short,
                &reason,
                notify_active,
                drain_timeout,
                interrupt_if_safe,
                teardown_timeout_secs,
                Duration::from_millis(poll_interval_ms),
            )
            .await;
            let interrupted_checkpoints = match drain_res {
                CooperativeDrainOutcome::Ready {
                    interrupted_checkpoints,
                } => interrupted_checkpoints,
                CooperativeDrainOutcome::DeferredBusy {
                    remaining,
                    settled,
                    in_flight_workloads,
                } => {
                    let dni_count = remaining
                        .iter()
                        .filter(|b| b.do_not_interrupt_reason.is_some())
                        .count();
                    let payload = json!({
                        "ok": false,
                        "action": "update",
                        "status": "deferred_busy",
                        "binaries_ready": true,
                        "built_git_sha": git_info.head_short,
                        "skip_ui": skip_ui,
                        "desktop_rebuild_recommended": git_info.desktop_changed,
                        "build_summary": build_log.trim(),
                        "settled_projects": settled,
                        "in_flight_workloads": in_flight_workloads,
                        "do_not_interrupt_count": dni_count,
                        "busy_builders": remaining.iter().map(busy_builder_json).collect::<Vec<_>>(),
                        "next_step": if dni_count > 0 {
                            "One or more active builders explicitly signaled DO NOT INTERRUPT (critical operation in progress). Wait for them to finish, then re-run `self_update_from_source(action=\"update\")` (the release build is already cached)."
                        } else {
                            "Active sibling builder(s) or admitted workload(s) have not settled yet. Either wait and retry `self_update_from_source(action=\"update\")` via `schedule_task`, or pass `interrupt_if_safe=true` if their current work is safe to pause at a validated ExecutionCheckpoint and resume post-boot."
                        }
                    });
                    return Ok(serde_json::to_string_pretty(&payload)
                        .unwrap_or_else(|_| payload.to_string()));
                }
                CooperativeDrainOutcome::InterruptFailed {
                    remaining,
                    settled,
                    interrupted_checkpoints,
                    failures,
                    in_flight_workloads,
                } => {
                    let payload = json!({
                        "ok": false,
                        "action": "update",
                        "status": "interrupt_failed",
                        "binaries_ready": true,
                        "built_git_sha": git_info.head_short,
                        "skip_ui": skip_ui,
                        "desktop_rebuild_recommended": git_info.desktop_changed,
                        "build_summary": build_log.trim(),
                        "settled_projects": settled,
                        "in_flight_workloads": in_flight_workloads,
                        "interrupted_checkpoints": interrupted_checkpoints,
                        "busy_builders": remaining.iter().map(busy_builder_json).collect::<Vec<_>>(),
                        "failures": failures,
                        "message": "Self-update refused: could not capture/validate a usable recovery checkpoint or confirm clean worker termination for all active builders."
                    });
                    return Ok(serde_json::to_string_pretty(&payload)
                        .unwrap_or_else(|_| payload.to_string()));
                }
            };

            // Phase 3: Persist durable pending receipt + launch detached rollback-safe swap.
            let update_id = format!("upd-{}", &Uuid::new_v4().simple().to_string()[..10]);
            let receipt = PendingSelfUpdateReceipt {
                update_id: update_id.clone(),
                entity_id: entity_id.to_string(),
                project_id: project_id.to_string(),
                target_node_id: Some(runtime.identity().node_id.to_string()),
                from_git_sha: running_build.as_ref().map(|b| b.git_sha.clone()),
                target_git_sha: git_info.head_short.clone(),
                reason: reason.clone(),
                skip_ui,
                is_rollback: false,
                interrupted_checkpoints: interrupted_checkpoints.clone(),
                requested_at: Utc::now(),
            };
            runtime.attached_tools().save_pending_self_update(&receipt);

            let mut script_args = vec![
                "--apply-only".to_string(),
                "--detached".to_string(),
                "--delay".to_string(),
                delay_secs.to_string(),
            ];
            if skip_ui {
                script_args.push("--skip-ui".to_string());
            }
            if allow_branch {
                script_args.push("--allow-branch".to_string());
            }
            if let Some(extra) = config.get("extra_args").and_then(Value::as_array) {
                for v in extra.iter().filter_map(Value::as_str) {
                    script_args.push(v.to_string());
                }
            }

            let apply_out =
                run_script_with_timeout(&refresh_script, &script_args, &repo_root, 60).await?;
            if !apply_out.success {
                let _ = runtime
                    .attached_tools()
                    .take_pending_self_update_if_matching(&update_id);
                return Err(format!(
                    "detached prod refresh scheduling failed ({}):\n{}",
                    apply_out.exit_status_detail, apply_out.combined_output
                ));
            }

            // Keep transient worker drain active during the short grace window until systemd stops
            // us, with a bounded watchdog fallback if the detached unit fails before stopping us.
            drain_guard.disarm_with_watchdog(delay_secs, update_id.clone(), watchdog_extra_secs);
            let payload = json!({
                "ok": true,
                "action": "update",
                "status": "scheduled_detached_restart",
                "update_id": update_id,
                "from_git_sha": running_build.as_ref().map(|b| b.git_sha.as_str()),
                "target_git_sha": git_info.head_short,
                "skip_ui": skip_ui,
                "delay_secs": delay_secs,
                "desktop_rebuild_recommended": git_info.desktop_changed,
                "interrupted_checkpoints": interrupted_checkpoints,
                "build_summary": build_log.trim(),
                "apply_output": apply_out.combined_output.trim(),
                "note": "Detached refresh unit scheduled outside anvil-agentd.service cgroup with .prev backup + health-check rollback + automatic post-boot verification."
            });
            Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()))
        }
        other => Err(format!(
            "unknown self_update_from_source action '{other}' (expected status|notify_stopping_point|update|rollback)"
        )),
    }
}

#[derive(Debug)]
enum CooperativeDrainOutcome {
    Ready {
        interrupted_checkpoints: Vec<SelfUpdateInterruptedCheckpoint>,
    },
    DeferredBusy {
        remaining: Vec<BusyBuilderState>,
        settled: Vec<String>,
        in_flight_workloads: usize,
    },
    InterruptFailed {
        remaining: Vec<BusyBuilderState>,
        settled: Vec<String>,
        interrupted_checkpoints: Vec<SelfUpdateInterruptedCheckpoint>,
        failures: Vec<String>,
        in_flight_workloads: usize,
    },
}

fn live_in_flight_workload_count(runtime: &AnvilRuntime) -> usize {
    runtime
        .workers()
        .in_flight_local_workloads()
        .max(runtime.ops_runner().active_count())
}

#[cfg(test)]
async fn coordinate_cooperative_drain(
    runtime: &AnvilRuntime,
    target_label: &str,
    reason: &str,
    notify_active: bool,
    drain_timeout_secs: u64,
    interrupt_if_safe: bool,
) -> CooperativeDrainOutcome {
    coordinate_cooperative_drain_with_options(
        runtime,
        target_label,
        reason,
        notify_active,
        drain_timeout_secs,
        interrupt_if_safe,
        8,
        Duration::from_millis(1500),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn coordinate_cooperative_drain_with_options(
    runtime: &AnvilRuntime,
    target_label: &str,
    reason: &str,
    notify_active: bool,
    drain_timeout_secs: u64,
    interrupt_if_safe: bool,
    teardown_timeout_secs: u64,
    poll_interval: Duration,
) -> CooperativeDrainOutcome {
    let mut busy = inspect_busy_builders(runtime).await;
    if !busy.is_empty() {
        if notify_active {
            let notice = build_stopping_point_steer_notice(target_label, reason);
            notify_and_checkpoint_builders(runtime, &mut busy, &notice).await;
        } else {
            capture_checkpoints_for_builders(runtime, &mut busy).await;
        }
    }

    let (settled, mut remaining) =
        poll_builders_until_settled_with_interval(runtime, &mut busy, drain_timeout_secs, poll_interval)
            .await;

    let in_flight_after_poll = live_in_flight_workload_count(runtime);
    if remaining.is_empty() {
        // M2: Take one final fresh snapshot so a builder that re-busied right as polling ended
        // or an admitted specialist/ops workload still in flight can never slip into `Ready`.
        let final_busy = inspect_busy_builders(runtime).await;
        let final_in_flight = live_in_flight_workload_count(runtime);
        if final_busy.is_empty() && final_in_flight == 0 {
            let cps = busy
                .into_iter()
                .filter(|b| b.checkpoint_validated && b.checkpoint_id.is_some())
                .map(|b| SelfUpdateInterruptedCheckpoint {
                    project_id: b.project_id.to_string(),
                    thread_id: b.thread_id,
                    harness: b.harness.as_str().to_string(),
                    checkpoint_id: b.checkpoint_id,
                    interrupted: false,
                })
                .collect();
            return CooperativeDrainOutcome::Ready {
                interrupted_checkpoints: cps,
            };
        }
        return CooperativeDrainOutcome::DeferredBusy {
            remaining: final_busy,
            settled,
            in_flight_workloads: final_in_flight,
        };
    }

    // Never interrupt any builder that explicitly requested DO NOT INTERRUPT!
    let any_dni = remaining
        .iter()
        .any(|b| b.do_not_interrupt_reason.is_some());
    if !interrupt_if_safe || any_dni {
        return CooperativeDrainOutcome::DeferredBusy {
            remaining,
            settled,
            in_flight_workloads: in_flight_after_poll,
        };
    }

    // H3: `interrupt_if_safe == true` and ZERO builders signaled DO NOT INTERRUPT.
    // 1. Require a validated, persisted, usable recovery checkpoint (`workspace_available == true`,
    //    matching project/lease/term, valid integrity) for EVERY remaining busy builder BEFORE
    //    interrupting ANY builder!
    let expected_term = runtime.leadership().current_term();
    let mut checkpoint_failures = Vec::new();
    for b in &mut remaining {
        // Refresh after the cooperative wait. The workspace or active lease may have
        // changed since the original stopping-point notice.
        if b.checkpoint_error.is_none() {
            capture_and_validate_checkpoint_for_builder(
                runtime,
                b,
                "pre_self_update_interrupt",
                expected_term,
            )
            .await;
        }
        if !b.checkpoint_validated {
            let err_reason = b
                .checkpoint_error
                .clone()
                .unwrap_or_else(|| "recovery checkpoint capture/validation failed".to_string());
            checkpoint_failures.push(format!(
                "{} ({} / {}): {}",
                b.project_id, b.harness, b.thread_id, err_reason
            ));
        }
    }
    if !checkpoint_failures.is_empty() {
        return CooperativeDrainOutcome::InterruptFailed {
            remaining,
            settled,
            interrupted_checkpoints: Vec::new(),
            failures: checkpoint_failures,
            in_flight_workloads: live_in_flight_workload_count(runtime),
        };
    }

    // Re-check fresh snapshots immediately before issuing aborts so a late `DO NOT INTERRUPT`
    // pushback or newly re-busied builder is always honored.
    let pre_abort_live = runtime.workers().list_local_active_snapshots().await;
    let mut seen = HashSet::new();
    let mut late_dni = false;
    let mut changed = false;
    for snap in pre_abort_live.iter().filter(|s| s.is_busy) {
        let key = (
            snap.project_id.clone(),
            snap.harness_kind,
            snap.thread_id.clone(),
        );
        let Some(b) = remaining
            .iter_mut()
            .find(|b| b.key() == key && b.worker_id == snap.worker_id)
        else {
            changed = true;
            break;
        };
        seen.insert(key);
        if let Some(reason) = extract_do_not_interrupt_reason(
            b.baseline_assistant_text.as_deref(),
            snap.last_assistant_text.as_deref(),
        ) {
            b.do_not_interrupt_reason = Some(reason);
            late_dni = true;
        }
    }
    if runtime.leadership().current_term() != expected_term
        || changed
        || seen.len() != remaining.len()
    {
        return CooperativeDrainOutcome::DeferredBusy {
            remaining: inspect_busy_builders(runtime).await,
            settled,
            in_flight_workloads: live_in_flight_workload_count(runtime),
        };
    }
    if late_dni {
        return CooperativeDrainOutcome::DeferredBusy {
            remaining,
            settled,
            in_flight_workloads: live_in_flight_workload_count(runtime),
        };
    }

    // 2. Abort every remaining busy builder and propagate abort failures instead of discarding them.
    let mut interrupted_checkpoints = Vec::new();
    let mut failures = Vec::new();
    let mut attempted = HashSet::new();
    for b in &mut remaining {
        if !attempted.insert((b.project_id.clone(), b.harness, b.thread_id.clone())) {
            continue;
        }
        let term = runtime
            .workers()
            .abort_confirmed(&b.project_id, &b.worker_id, b.harness)
            .await;
        if term.confirmed {
            interrupted_checkpoints.push(SelfUpdateInterruptedCheckpoint {
                project_id: b.project_id.to_string(),
                thread_id: b.thread_id.clone(),
                harness: b.harness.as_str().to_string(),
                checkpoint_id: b.checkpoint_id.clone(),
                interrupted: true,
            });
        } else {
            let err_msg = term
                .error
                .unwrap_or_else(|| "worker abort termination unconfirmed".to_string());
            b.abort_error = Some(err_msg.clone());
            failures.push(format!(
                "abort failed for {} ({} / {}): {}",
                b.project_id, b.harness, b.thread_id, err_msg
            ));
        }
    }

    // 3. Give aborted processes up to `teardown_timeout_secs` to finish teardown cleanly before swapping.
    let settle_deadline = Instant::now() + Duration::from_secs(teardown_timeout_secs.min(MAX_DRAIN_TIMEOUT_SECS));
    loop {
        let still_busy = runtime
            .workers()
            .list_local_active_snapshots()
            .await
            .into_iter()
            .any(|s| s.is_busy);
        let in_flight = live_in_flight_workload_count(runtime);
        if !still_busy && in_flight == 0 {
            break;
        }
        if Instant::now() >= settle_deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // 4. H3: Verify post-teardown state from a fresh snapshot. NEVER return `Ready` if any abort
    //    failed, any builder remains busy past teardown, or any admitted workload is still live!
    let mut final_busy = inspect_busy_builders(runtime).await;
    let final_in_flight = live_in_flight_workload_count(runtime);
    for fb in &mut final_busy {
        if let Some(prev) = remaining.iter().find(|r| r.key() == fb.key()) {
            fb.merge(prev.clone());
        }
        failures.push(format!(
            "builder {} ({} / {}) remained busy past {}s teardown deadline",
            fb.project_id, fb.harness, fb.thread_id, teardown_timeout_secs
        ));
    }
    if final_in_flight > 0 {
        failures.push(format!(
            "{final_in_flight} admitted local workload(s) remained live past {teardown_timeout_secs}s teardown deadline"
        ));
    }

    if !failures.is_empty() {
        let reported_remaining = if !final_busy.is_empty() {
            final_busy
        } else {
            remaining
                .into_iter()
                .filter(|b| b.abort_error.is_some() || !b.checkpoint_validated)
                .collect()
        };
        return CooperativeDrainOutcome::InterruptFailed {
            remaining: reported_remaining,
            settled,
            interrupted_checkpoints,
            failures,
            in_flight_workloads: final_in_flight,
        };
    }

    CooperativeDrainOutcome::Ready {
        interrupted_checkpoints,
    }
}

async fn inspect_busy_builders(runtime: &AnvilRuntime) -> Vec<BusyBuilderState> {
    let mut busy = runtime
        .workers()
        .list_local_active_snapshots()
        .await
        .into_iter()
        .filter(|s| s.is_busy)
        .map(BusyBuilderState::from_snapshot)
        .collect();
    merge_busy_builders(&mut busy);
    busy
}

fn build_stopping_point_steer_notice(target_label: &str, reason: &str) -> String {
    format!(
        "[ANVIL SYSTEM NOTICE — COOPERATIVE DAEMON SELF-UPDATE ({target_label})]\n\
         Anvil Agents is preparing to apply a local self-update ({reason}).\n\
         - If you can safely pause and continue after a brief ~5-second restart, please wrap up at the nearest clean stopping point (leaving files in a clean state), summarize where you are stopping, and end your turn cleanly.\n\
         - If you are in the middle of a critical or uninterruptible operation (such as a live deploy, database migration, external state mutation, or atomic update that MUST NOT be interrupted), reply clearly starting with `DO NOT INTERRUPT: <brief reason>` and finish that critical step before ending your turn."
    )
}

async fn capture_and_validate_checkpoint_for_builder(
    runtime: &AnvilRuntime,
    b: &mut BusyBuilderState,
    label: &str,
    expected_term: u64,
) {
    b.checkpoint_validated = false;
    let leases = match runtime.registry().list_active_leases(&b.project_id).await {
        Ok(leases) => leases,
        Err(err) => {
            b.checkpoint_error = Some(format!("cannot verify active ownership: {err}"));
            return;
        }
    };
    let expected_lease = leases.iter().find(|lease| {
        lease.thread_id == b.thread_id && lease.harness_kind == b.harness
    });
    if expected_lease.is_some_and(|l| l.state.is_fenced()) {
        b.checkpoint_error = Some("worker termination already pending reconciliation".into());
        return;
    }
    let expected_lease_id = expected_lease.map(|l| l.lease_id.as_str());

    match runtime
        .capture_execution_checkpoint(
            b.project_id.as_str(),
            Some(b.thread_id.as_str()),
            label,
        )
        .await
    {
        Ok(cp) => {
            b.checkpoint_id = Some(cp.checkpoint_id.clone());
            // Re-read the persisted checkpoint from durable storage and validate integrity,
            // workspace_available == true, project, lease, and consensus term!
            let persisted = match runtime.store().get_execution_checkpoint(&cp.checkpoint_id) {
                Ok(Some(stored)) => stored,
                Ok(None) => {
                    b.checkpoint_validated = false;
                    b.checkpoint_error = Some(format!(
                        "captured checkpoint '{}' was not found in durable storage after write",
                        cp.checkpoint_id
                    ));
                    return;
                }
                Err(err) => {
                    b.checkpoint_validated = false;
                    b.checkpoint_error = Some(format!(
                        "failed to verify persisted checkpoint '{}': {err}",
                        cp.checkpoint_id
                    ));
                    return;
                }
            };
            if persisted.thread_id.as_deref() != Some(b.thread_id.as_str())
                || persisted.harness_kind != b.harness.as_str()
                || persisted.lease_id.as_deref() != expected_lease_id
                || !runtime.workers().is_same_worker(
                    &b.worker_id, &anvil_projects::WorkerId::new(&persisted.worker_id),
                ).await
            {
                b.checkpoint_error = Some("checkpoint ownership does not match the live builder".into());
                return;
            }
            match runtime
                .validate_execution_checkpoint(
                    &persisted,
                    Some(b.project_id.as_str()),
                    expected_lease_id,
                    Some(expected_term),
                    true,
                )
                .await
            {
                Ok(()) => {
                    b.checkpoint_validated = true;
                    b.checkpoint_error = None;
                }
                Err(err) => {
                    b.checkpoint_validated = false;
                    b.checkpoint_error = Some(err.to_string());
                }
            }
        }
        Err(err) => {
            b.checkpoint_validated = false;
            b.checkpoint_error = Some(err.to_string());
        }
    }
}

async fn capture_checkpoints_for_builders(
    runtime: &AnvilRuntime,
    busy: &mut Vec<BusyBuilderState>,
) {
    merge_busy_builders(busy);
    let expected_term = runtime.leadership().current_term();
    for b in busy.iter_mut() {
        if !b.checkpoint_validated {
            capture_and_validate_checkpoint_for_builder(
                runtime,
                b,
                "pre_self_update_stopping_point",
                expected_term,
            )
            .await;
        }
    }
}

async fn notify_and_checkpoint_builders(
    runtime: &AnvilRuntime,
    busy: &mut Vec<BusyBuilderState>,
    notice: &str,
) {
    capture_checkpoints_for_builders(runtime, busy).await;
    for b in busy.iter_mut().filter(|b| !b.notified) {
        match runtime
            .workers()
            .dispatch(
                &b.project_id,
                &b.worker_id,
                b.harness,
                DispatchMode::Steer,
                notice,
            )
            .await
        {
            Ok(_) => {
                b.notified = true;
            }
            Err(err) => {
                warn!(
                    project_id = %b.project_id,
                    harness = %b.harness,
                    error = %err,
                    "failed to send cooperative stopping-point steer notice"
                );
            }
        }
    }
}

async fn poll_builders_until_settled(
    runtime: &AnvilRuntime,
    busy: &mut Vec<BusyBuilderState>,
    timeout_secs: u64,
) -> (Vec<String>, Vec<BusyBuilderState>) {
    poll_builders_until_settled_with_interval(
        runtime,
        busy,
        timeout_secs,
        Duration::from_millis(1500),
    )
    .await
}

async fn poll_builders_until_settled_with_interval(
    runtime: &AnvilRuntime,
    busy: &mut Vec<BusyBuilderState>,
    timeout_secs: u64,
    poll_interval: Duration,
) -> (Vec<String>, Vec<BusyBuilderState>) {
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    merge_busy_builders(busy);
    let mut indices: HashMap<BuilderKey, usize> =
        busy.iter().enumerate().map(|(i, b)| (b.key(), i)).collect();
    loop {
        // A settled thread may be busy again. Check every fresh observation for
        // a veto, even when another alias reports no assistant text.
        let mut currently_busy_keys = HashSet::new();
        let mut any_dni_detected = false;
        for snap in runtime
            .workers()
            .list_local_active_snapshots()
            .await
            .into_iter()
            .filter(|s| s.is_busy)
        {
            let key = (
                snap.project_id.clone(),
                snap.harness_kind,
                snap.thread_id.clone(),
            );
            let index = *indices.entry(key.clone()).or_insert_with(|| {
                let mut new = BusyBuilderState::from_snapshot(snap.clone());
                new.baseline_assistant_text = None;
                busy.push(new);
                busy.len() - 1
            });
            let b = &mut busy[index];
            if currently_busy_keys.insert(key) || snap.active_tool.is_some() {
                b.active_tool = snap.active_tool;
            }
            if let Some(reason) = extract_do_not_interrupt_reason(
                b.baseline_assistant_text.as_deref(),
                snap.last_assistant_text.as_deref(),
            ) {
                b.do_not_interrupt_reason = Some(reason);
            }
            any_dni_detected |= b.do_not_interrupt_reason.is_some();
        }

        let in_flight = live_in_flight_workload_count(runtime);
        if (currently_busy_keys.is_empty() && in_flight == 0)
            || any_dni_detected
            || Instant::now() >= deadline
        {
            let remaining: Vec<BusyBuilderState> = busy
                .iter()
                .filter(|b| currently_busy_keys.contains(&b.key()))
                .cloned()
                .collect();
            let remaining_projects: HashSet<&str> =
                remaining.iter().map(|b| b.project_id.as_str()).collect();
            let mut settled: Vec<String> = busy
                .iter()
                .map(|b| b.project_id.to_string())
                .filter(|pid| !remaining_projects.contains(pid.as_str()))
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            settled.sort();
            return (settled, remaining);
        }

        tokio::time::sleep(poll_interval).await;
    }
}

/// Detect an explicit `DO NOT INTERRUPT:` (or `UNINTERRUPTIBLE:`) pushback in a builder's updated
/// assistant text while ignoring any identical baseline text from before the steer notice.
pub fn extract_do_not_interrupt_reason(
    baseline_text: Option<&str>,
    latest_text: Option<&str>,
) -> Option<String> {
    let latest = latest_text?.trim();
    if latest.is_empty() {
        return None;
    }
    if baseline_text.is_some_and(|b| b.trim() == latest) {
        return None;
    }
    let upper = latest.to_ascii_uppercase();
    for marker in ["DO NOT INTERRUPT:", "DO NOT INTERRUPT", "UNINTERRUPTIBLE:"] {
        if let Some(pos) = upper.find(marker) {
            let after = latest[pos + marker.len()..].trim();
            let line = after.lines().next().unwrap_or("").trim();
            let reason = if line.is_empty() {
                "Builder signaled DO NOT INTERRUPT".to_string()
            } else {
                line.chars().take(240).collect()
            };
            return Some(reason);
        }
    }
    None
}

fn busy_builder_json(b: &BusyBuilderState) -> Value {
    json!({
        "project_id": b.project_id.as_str(),
        "worker_id": b.worker_id.as_str(),
        "harness": b.harness.as_str(),
        "thread_id": b.thread_id,
        "model": b.model,
        "active_tool": b.active_tool,
        "checkpoint_id": b.checkpoint_id,
        "checkpoint_validated": b.checkpoint_validated,
        "checkpoint_error": b.checkpoint_error,
        "abort_error": b.abort_error,
        "notified": b.notified,
        "do_not_interrupt_reason": b.do_not_interrupt_reason,
    })
}

// =============================================================================
// Generic Operator-Defined Command Backend (`EntityAttachedToolKind::Command`)
// =============================================================================

#[allow(clippy::too_many_arguments)]
async fn execute_attached_command_tool(
    runtime: &AnvilRuntime,
    project_id: Option<&ProjectId>,
    tool_name: &str,
    command: &str,
    base_args: &[String],
    cwd_override: Option<&str>,
    timeout_secs: u64,
    detached: bool,
    args: Value,
) -> Result<String, String> {
    let repo_root = match project_id {
        Some(pid) => resolve_local_project_repo(runtime, pid).await?,
        None => resolve_control_plane_scratch_dir(runtime)?,
    };
    let work_dir = resolve_command_cwd(runtime, &repo_root, cwd_override)?;

    let mut cmd = Command::new(command);
    crate::ops_code::apply_scrubbed_process_env(&mut cmd);
    cmd.args(base_args)
        .current_dir(&work_dir)
        .stdin(std::process::Stdio::null())
        .env("ANVIL_ATTACHED_TOOL_NAME", tool_name)
        .env(
            "ANVIL_TOOL_ARGS_JSON",
            serde_json::to_string(&args).unwrap_or_else(|_| "{}".to_string()),
        );
    if let Some(pid) = project_id {
        cmd.env("ANVIL_PROJECT_ID", pid.as_str());
    }

    if let Some(obj) = args.as_object() {
        for (k, v) in obj {
            let safe_key: String = k
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                .map(|c| c.to_ascii_uppercase())
                .collect();
            if safe_key.is_empty() {
                continue;
            }
            let val_str = match v {
                Value::String(s) => s.clone(),
                Value::Bool(b) => b.to_string(),
                Value::Number(n) => n.to_string(),
                Value::Null => continue,
                other => serde_json::to_string(other).unwrap_or_default(),
            };
            cmd.env(format!("ANVIL_ARG_{safe_key}"), val_str);
        }
    }

    if detached {
        // Put the detached child in its own process group WITHOUT `kill_on_drop(true)` so
        // dropping the `Child` handle does not immediately SIGKILL a deliberately detached
        // command; reap it asynchronously on exit so it never lingers as a zombie.
        cmd.kill_on_drop(false);
        #[cfg(unix)]
        {
            cmd.process_group(0);
        }
        cmd.stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("spawn detached command `{command}` failed: {e}"))?;
        let pid = child.id();
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
        let payload = json!({
            "ok": true,
            "tool": tool_name,
            "detached": true,
            "pid": pid,
            "cwd": work_dir.display().to_string(),
            "command": command,
        });
        return Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()));
    }

    let timeout = Duration::from_secs(timeout_secs.clamp(1, 3600));
    let output = run_bounded_command_with_timeout(
        &mut cmd,
        &format!("attached command tool `{tool_name}` (`{command}`)"),
        timeout,
        MAX_ATTACHED_CMD_STREAM_BYTES,
    )
    .await?;

    let mut payload = json!({
        "ok": output.success,
        "tool": tool_name,
        "exit_code": output.exit_code,
        "exit_status": output.exit_status_detail,
        "cwd": work_dir.display().to_string(),
        "output": output.combined_output,
    });
    if let Some(sig) = output.signal
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("signal".to_string(), json!(sig));
        if let Some(name) = output.signal_name {
            obj.insert("signal_name".to_string(), json!(name));
        }
    }
    let text = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string());
    if output.success {
        Ok(text)
    } else {
        Err(text)
    }
}

// =============================================================================
// Git, Workspace & Process Helpers
// =============================================================================

#[derive(Debug, Clone)]
struct WorkspaceGitInfo {
    branch: String,
    head_short: String,
    head_subject: String,
    is_clean: bool,
    dirty_entries: Vec<String>,
    update_available: bool,
    changed_files_since_running: Vec<String>,
    ui_changed: bool,
    desktop_changed: bool,
}

impl WorkspaceGitInfo {
    fn to_json(&self) -> Value {
        json!({
            "branch": self.branch,
            "head_short": self.head_short,
            "head_subject": self.head_subject,
            "is_clean": self.is_clean,
            "dirty_entries": self.dirty_entries,
            "changed_files_since_running": self.changed_files_since_running,
            "ui_changed": self.ui_changed,
            "desktop_changed": self.desktop_changed,
        })
    }
}

async fn resolve_local_project_repo(
    runtime: &AnvilRuntime,
    project_id: &ProjectId,
) -> Result<PathBuf, String> {
    let project = runtime
        .registry()
        .get_project(project_id)
        .await
        .map_err(|e| format!("project `{project_id}` lookup failed: {e}"))?
        .ok_or_else(|| format!("project `{project_id}` not found"))?;
    if let Some(binding) = project.properties.git_repo.as_acquired() {
        if runtime.workers().is_local_worker(&binding.worker_id).await {
            let path = PathBuf::from(&binding.path);
            if path.is_dir() {
                return Ok(path);
            }
            return Err(format!(
                "bound workspace path `{}` does not exist on this host",
                path.display()
            ));
        }
        return Err(format!(
            "project `{project_id}` workspace is bound to remote worker `{}` (local self-update requires a local workspace on the leader)",
            binding.worker_id
        ));
    }
    if let Some(path) = project.local_repo_path()
        && path.is_dir()
    {
        return Ok(path);
    }
    Err(format!(
        "project `{project_id}` has no bound local git workspace"
    ))
}

fn resolve_control_plane_scratch_dir(runtime: &AnvilRuntime) -> Result<PathBuf, String> {
    let base = runtime
        .data_dir()
        .map(|dd| dd.join("attached-tools-scratch"))
        .unwrap_or_else(|| std::env::temp_dir().join("anvil-attached-tools-scratch"));
    std::fs::create_dir_all(&base)
        .map_err(|e| format!("create control-plane scratch dir `{}` failed: {e}", base.display()))?;
    let canon = std::fs::canonicalize(&base)
        .map_err(|e| format!("canonicalize control-plane scratch dir `{}` failed: {e}", base.display()))?;
    runtime.enforce_sandbox_path_if_enabled(&canon.to_string_lossy())?;
    Ok(canon)
}

fn resolve_refresh_script(
    runtime: &AnvilRuntime,
    repo_root: &Path,
    config: &Value,
) -> Result<PathBuf, String> {
    let canon_root = std::fs::canonicalize(repo_root)
        .map_err(|e| format!("canonicalize workspace `{}` failed: {e}", repo_root.display()))?;
    runtime.enforce_sandbox_path_if_enabled(&canon_root.to_string_lossy())?;
    let rel = config
        .get("refresh_script")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("scripts/refresh-prod.sh");
    let rel_path = Path::new(rel);
    if rel.contains('\0') {
        return Err("refresh_script must not contain null bytes".to_string());
    }
    let candidate = if rel_path.is_absolute() {
        rel_path.to_path_buf()
    } else {
        if rel_path
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(format!(
                "refresh_script `{rel}` must not traverse outside workspace via `..`"
            ));
        }
        canon_root.join(rel_path)
    };
    let canon_script = std::fs::canonicalize(&candidate).map_err(|e| {
        format!(
            "refresh script not accessible at `{}`: {e}",
            candidate.display()
        )
    })?;
    if !canon_script.starts_with(&canon_root) {
        return Err(format!(
            "refusing to execute refresh_script `{rel}` outside workspace root `{}`",
            canon_root.display()
        ));
    }
    if !canon_script.is_file() {
        return Err(format!(
            "refresh script not found at `{}`",
            canon_script.display()
        ));
    }
    runtime.enforce_sandbox_path_if_enabled(&canon_script.to_string_lossy())?;
    Ok(canon_script)
}

fn resolve_command_cwd(
    runtime: &AnvilRuntime,
    repo_root: &Path,
    cwd_override: Option<&str>,
) -> Result<PathBuf, String> {
    let canon_root = std::fs::canonicalize(repo_root)
        .map_err(|e| format!("canonicalize workspace root `{}` failed: {e}", repo_root.display()))?;
    runtime.enforce_sandbox_path_if_enabled(&canon_root.to_string_lossy())?;
    let Some(raw) = cwd_override.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(canon_root);
    };
    if raw.contains('\0') {
        return Err("cwd must not contain null bytes".to_string());
    }
    let p = Path::new(raw);
    let target = if p.is_absolute() {
        p.to_path_buf()
    } else {
        if p.components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(format!(
                "relative cwd `{raw}` must not traverse outside workspace via `..`"
            ));
        }
        canon_root.join(p)
    };
    let canon_target = std::fs::canonicalize(&target).map_err(|e| {
        format!(
            "configured working directory `{}` is not accessible: {e}",
            target.display()
        )
    })?;
    if !canon_target.starts_with(&canon_root) {
        return Err(format!(
            "configured working directory `{raw}` resolves outside allowed root `{}`",
            canon_root.display()
        ));
    }
    if !canon_target.is_dir() {
        return Err(format!(
            "configured working directory `{}` is not a directory",
            canon_target.display()
        ));
    }
    runtime.enforce_sandbox_path_if_enabled(&canon_target.to_string_lossy())?;
    Ok(canon_target)
}

async fn inspect_git_state(
    repo_root: &Path,
    running_build: Option<&NodeBuildInfo>,
) -> Result<WorkspaceGitInfo, String> {
    let branch = git_stdout(repo_root, &["rev-parse", "--abbrev-ref", "HEAD"]).await?;
    let head_short = git_stdout(repo_root, &["rev-parse", "--short", "HEAD"]).await?;
    let head_subject = git_stdout(repo_root, &["log", "-1", "--format=%s"]).await?;
    let status_raw = git_stdout(repo_root, &["status", "--porcelain"]).await?;
    let dirty_entries: Vec<String> = status_raw
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.is_empty())
        .take(40)
        .map(ToString::to_string)
        .collect();
    let is_clean = dirty_entries.is_empty();

    let running_sha = running_build
        .map(|b| b.git_sha.trim())
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("unknown"));
    let update_available = match running_sha {
        Some(sha) => !git_sha_matches(sha, &head_short),
        None => true,
    };

    let (changed_files, ui_changed, desktop_changed) = if let Some(sha) = running_sha
        && update_available
    {
        let range = format!("{sha}..HEAD");
        match git_stdout(repo_root, &["diff", "--name-only", &range]).await {
            Ok(raw) => {
                let files: Vec<String> = raw
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(ToString::to_string)
                    .collect();
                let ui = files.iter().any(|f| {
                    f.starts_with("apps/excalidraw-bridge/") || f.starts_with("crates/anvil-iso/")
                });
                let desktop = files.iter().any(|f| {
                    f.starts_with("apps/anvil-desktop/") || f.starts_with("crates/anvil-protocol/")
                });
                (files, ui, desktop)
            }
            Err(_) => (Vec::new(), true, false),
        }
    } else {
        (Vec::new(), false, false)
    };

    Ok(WorkspaceGitInfo {
        branch,
        head_short,
        head_subject,
        is_clean,
        dirty_entries,
        update_available,
        changed_files_since_running: changed_files,
        ui_changed,
        desktop_changed,
    })
}

pub fn git_sha_matches(a: &str, b: &str) -> bool {
    let a = a.trim().trim_end_matches('*').to_ascii_lowercase();
    let b = b.trim().trim_end_matches('*').to_ascii_lowercase();
    if a.is_empty() || b.is_empty() {
        return false;
    }
    a == b || a.starts_with(&b) || b.starts_with(&a)
}

async fn git_stdout(repo_root: &Path, args: &[&str]) -> Result<String, String> {
    let out = run_command_with_timeout("git", args, repo_root, 20).await?;
    if !out.success {
        return Err(format!(
            "git {} failed ({}): {}",
            args.join(" "),
            out.exit_status_detail,
            out.combined_output
        ));
    }
    Ok(out.stdout.trim().to_string())
}

struct CmdRunOutput {
    success: bool,
    exit_code: Option<i32>,
    signal: Option<i32>,
    signal_name: Option<&'static str>,
    exit_status_detail: String,
    stdout: String,
    combined_output: String,
}

async fn run_command_with_timeout(
    program: &str,
    args: &[&str],
    cwd: &Path,
    timeout_secs: u64,
) -> Result<CmdRunOutput, String> {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    run_script_with_timeout(Path::new(program), &owned, cwd, timeout_secs).await
}

async fn run_bounded_command_with_timeout(
    cmd: &mut Command,
    label: &str,
    timeout: Duration,
    max_stream_bytes: usize,
) -> Result<CmdRunOutput, String> {
    let captured = crate::process_util::run_bounded_command_capture(
        cmd,
        label,
        timeout,
        max_stream_bytes,
        None,
    )
    .await?;

    if captured.timed_out {
        let mut msg = format!("{label} timed out after {}s", timeout.as_secs());
        if let Some(ref reap_err) = captured.reap_error {
            msg.push_str(&format!(" (cleanup warning: {reap_err})"));
        }
        let diag = format_command_output(&captured.stdout, &captured.stderr);
        if !diag.is_empty() {
            msg.push_str(&format!("\n{diag}"));
        }
        return Err(msg);
    }

    let combined_output = format_command_output(&captured.stdout, &captured.stderr);
    Ok(CmdRunOutput {
        success: captured.success,
        exit_code: captured.exit_code,
        signal: captured.signal,
        signal_name: captured.signal_name,
        exit_status_detail: captured.exit_status_detail,
        stdout: captured.stdout,
        combined_output,
    })
}

async fn run_script_with_timeout(
    program: &Path,
    args: &[String],
    cwd: &Path,
    timeout_secs: u64,
) -> Result<CmdRunOutput, String> {
    let mut cmd = Command::new(program);
    crate::ops_code::apply_scrubbed_process_env(&mut cmd);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null());
    run_bounded_command_with_timeout(
        &mut cmd,
        &format!("command `{}`", program.display()),
        Duration::from_secs(timeout_secs.clamp(1, 3600)),
        MAX_ATTACHED_CMD_STREAM_BYTES,
    )
    .await
}

fn format_command_output(stdout: &str, stderr: &str) -> String {
    let mut combined = String::new();
    if !stdout.trim().is_empty() {
        combined.push_str(stdout.trim());
    }
    if !stderr.trim().is_empty() {
        if !combined.is_empty() {
            combined.push_str("\n--- stderr ---\n");
        }
        combined.push_str(stderr.trim());
    }
    let total_chars = combined.chars().count();
    if total_chars > MAX_COMMAND_OUTPUT_CHARS {
        let head_chars = MAX_COMMAND_OUTPUT_CHARS / 4;
        let tail_chars = MAX_COMMAND_OUTPUT_CHARS.saturating_sub(head_chars);
        let head: String = combined.chars().take(head_chars).collect();
        let tail: String = combined
            .chars()
            .rev()
            .take(tail_chars)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        format!(
            "{head}\n…[truncated {} middle chars; kept head {head_chars} + tail {tail_chars}]…\n{tail}",
            total_chars.saturating_sub(MAX_COMMAND_OUTPUT_CHARS)
        )
    } else {
        combined
    }
}

fn read_file_tail(path: &Path, max_chars: usize) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    if raw.chars().count() <= max_chars {
        return Some(raw);
    }
    let tail: String = raw
        .chars()
        .rev()
        .take(max_chars)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    Some(format!("…[tail]…\n{tail}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{AnvilRuntime, AnvilRuntimeConfig};
    use anvil_projects::{Project, WorkspaceBinding};

    #[test]
    fn default_self_update_tool_attaches_only_to_anvil_agents_pm() {
        let store = Arc::new(DaemonStore::open_in_memory().unwrap());
        let mgr = EntityAttachedToolManager::new(store);

        let anvil_tools = mgr.list_for_entity("project_manager:anvil-agents");
        assert_eq!(anvil_tools.len(), 2);
        let anvil_names: Vec<&str> = anvil_tools.iter().map(|t| t.tool_name.as_str()).collect();
        assert!(anvil_names.contains(&HANDLER_SELF_UPDATE_FROM_SOURCE));
        assert!(anvil_names.contains(&HANDLER_MANAGE_PRODUCT_SPEC));
        let self_upd = anvil_tools
            .iter()
            .find(|t| t.tool_name == HANDLER_SELF_UPDATE_FROM_SOURCE)
            .unwrap();
        assert!(self_upd.enabled);
        assert!(self_upd.usage_context.contains("DO NOT INTERRUPT"));

        // Sibling PMs get `manage_product_spec` ONLY — NEVER `self_update_from_source`!
        let hazy_tools = mgr.list_for_entity("project_manager:hazy-trade");
        assert_eq!(hazy_tools.len(), 1);
        assert_eq!(hazy_tools[0].tool_name, HANDLER_MANAGE_PRODUCT_SPEC);
        let wish_tools = mgr.list_for_entity("project_manager:wishlist");
        assert_eq!(wish_tools.len(), 1);
        assert_eq!(wish_tools[0].tool_name, HANDLER_MANAGE_PRODUCT_SPEC);
        assert!(mgr.list_for_entity("builder:anvil-agents").is_empty());
    }

    #[test]
    fn operator_only_guard_and_custom_usage_context_and_tombstone_persist() {
        let store = Arc::new(DaemonStore::open_in_memory().unwrap());
        let mgr = EntityAttachedToolManager::new(Arc::clone(&store));

        // Autonomous agent MUST be rejected from attaching or deleting tools.
        let agent_err = mgr
            .upsert_tool(
                SettingActor::agent("project_manager:hazy-trade", "PM"),
                UpsertEntityAttachedToolRequestDto {
                    entity_id: "project_manager:hazy-trade".into(),
                    tool_name: "deploy_live".into(),
                    display_name: Some("Deploy".into()),
                    description: Some("Run deploy".into()),
                    usage_context: "Do not allow agents to self-attach".into(),
                    backend: EntityAttachedToolKind::Command {
                        command: "echo".into(),
                        args: vec!["hi".into()],
                        cwd: None,
                        timeout_secs: 30,
                        detached: false,
                        parameters_schema: None,
                    },
                    scopes: vec![],
                    enabled: true,
                },
                Utc::now(),
            )
            .unwrap_err();
        assert!(agent_err.contains("SECURITY GUARD"));

        // Operator CAN attach a custom command tool with rich usage_context to ANY project's PM.
        let saved = mgr
            .upsert_tool(
                SettingActor::operator("op", "studio"),
                UpsertEntityAttachedToolRequestDto {
                    entity_id: "project_manager:hazy-trade".into(),
                    tool_name: "deploy_staging".into(),
                    display_name: Some("Deploy Staging".into()),
                    description: Some("Deploy hazy-trade to staging".into()),
                    usage_context: "Run ONLY after all unit tests pass on master.".into(),
                    backend: EntityAttachedToolKind::Command {
                        command: "echo".into(),
                        args: vec!["ok".into()],
                        cwd: None,
                        timeout_secs: 60,
                        detached: false,
                        parameters_schema: None,
                    },
                    scopes: vec!["full".into()],
                    enabled: true,
                },
                Utc::now(),
            )
            .unwrap();
        assert_eq!(saved.tool_name, "deploy_staging");
        assert_eq!(
            saved.usage_context,
            "Run ONLY after all unit tests pass on master."
        );

        // Colliding with a built-in PM tool name is rejected.
        let collide = validate_attached_tool_name("add_todo").unwrap_err();
        assert!(collide.contains("collides"));

        // Operator can delete a built-in default attachment and tombstone persists.
        assert!(
            mgr.delete_tool(
                SettingActor::operator("op", "studio"),
                "project_manager:anvil-agents",
                HANDLER_SELF_UPDATE_FROM_SOURCE,
            )
            .unwrap()
        );
        let after_del = mgr.list_for_entity("project_manager:anvil-agents");
        assert_eq!(after_del.len(), 1);
        assert_eq!(after_del[0].tool_name, HANDLER_MANAGE_PRODUCT_SPEC);

        // Re-attaching clears the tombstone cleanly.
        mgr.upsert_tool(
            SettingActor::operator("op", "studio"),
            UpsertEntityAttachedToolRequestDto {
                entity_id: "project_manager:anvil-agents".into(),
                tool_name: HANDLER_SELF_UPDATE_FROM_SOURCE.into(),
                display_name: None,
                description: None,
                usage_context: "Custom operator guidance.".into(),
                backend: EntityAttachedToolKind::Builtin {
                    handler_id: HANDLER_SELF_UPDATE_FROM_SOURCE.into(),
                    config: json!({}),
                },
                scopes: vec![],
                enabled: true,
            },
            Utc::now(),
        )
        .unwrap();
        let reloaded = mgr.list_for_entity("project_manager:anvil-agents");
        let self_upd = reloaded
            .iter()
            .find(|t| t.tool_name == HANDLER_SELF_UPDATE_FROM_SOURCE)
            .unwrap();
        assert_eq!(self_upd.usage_context, "Custom operator guidance.");
    }

    #[test]
    fn detects_do_not_interrupt_pushback_and_ignores_stale_baseline() {
        assert_eq!(
            extract_do_not_interrupt_reason(
                Some("DO NOT INTERRUPT: old message"),
                Some("DO NOT INTERRUPT: old message"),
            ),
            None
        );
        assert_eq!(
            extract_do_not_interrupt_reason(
                Some("working on tests"),
                Some("DO NOT INTERRUPT: applying live postgres migration"),
            ),
            Some("applying live postgres migration".to_string())
        );
        assert_eq!(
            extract_do_not_interrupt_reason(None, Some("Stopping cleanly at commit abc123")),
            None
        );
    }

    #[tokio::test]
    async fn custom_command_attached_tool_executes_with_json_and_env_args() {
        let tmp = std::env::temp_dir().join(format!(
            "anvil-attached-tool-test-{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let runtime = AnvilRuntime::start(AnvilRuntimeConfig::default())
            .await
            .unwrap();
        let proj = Project::new("demo", "Demo")
            .with_workspace(WorkspaceBinding::local(tmp.display().to_string()));
        runtime.registry().register_project(proj).await.unwrap();

        runtime
            .attached_tools()
            .upsert_tool(
                SettingActor::operator("op", "test"),
                UpsertEntityAttachedToolRequestDto {
                    entity_id: "project_manager:demo".into(),
                    tool_name: "print_env_args".into(),
                    display_name: Some("Print Env Args".into()),
                    description: Some("Echoes received args".into()),
                    usage_context: "Use to test command tool execution.".into(),
                    backend: EntityAttachedToolKind::Command {
                        command: "sh".into(),
                        args: vec![
                            "-c".into(),
                            "printf '%s|%s' \"$ANVIL_ARG_TARGET\" \"$ANVIL_PROJECT_ID\"".into(),
                        ],
                        cwd: None,
                        timeout_secs: 15,
                        detached: false,
                        parameters_schema: Some(json!({
                            "type": "object",
                            "properties": { "target": { "type": "string" } },
                            "required": ["target"]
                        })),
                    },
                    scopes: vec!["full".into()],
                    enabled: true,
                },
                Utc::now(),
            )
            .unwrap();

        let port = RuntimeProjectAttachedToolsPort::new(runtime.clone());
        let (tx, _rx) = broadcast::channel(8);
        let tools = port
            .list_attached_tools("project_manager:demo", &ProjectId::new("demo"))
            .await;
        assert!(tools.iter().any(|t| t.tool_name == "print_env_args"));
        assert!(
            tools
                .iter()
                .any(|t| t.tool_name == HANDLER_MANAGE_PRODUCT_SPEC)
        );

        let out = port
            .invoke_attached_tool(
                "project_manager:demo",
                &ProjectId::new("demo"),
                "print_env_args",
                json!({"target": "staging"}),
                &tx,
            )
            .await
            .unwrap();
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["ok"], Value::Bool(true));
        assert_eq!(parsed["output"], Value::String("staging|demo".into()));
        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn post_boot_verification_records_succeeded_and_rolled_back_outcomes() {
        let runtime = AnvilRuntime::start(AnvilRuntimeConfig::default())
            .await
            .unwrap();
        runtime
            .registry()
            .register_project(Project::new("anvil-agents", "Anvil Agents"))
            .await
            .unwrap();

        // 1. Succeeded boot verification
        runtime
            .attached_tools()
            .save_pending_self_update(&PendingSelfUpdateReceipt {
                update_id: "upd-ok".into(),
                entity_id: "project_manager:anvil-agents".into(),
                project_id: "anvil-agents".into(),
                target_node_id: Some(runtime.identity().node_id.to_string()),
                from_git_sha: Some("aaaa111".into()),
                target_git_sha: "bbbb222".into(),
                reason: "ship fix".into(),
                skip_ui: true,
                is_rollback: false,
                interrupted_checkpoints: vec![],
                requested_at: Utc::now(),
            });
        verify_pending_self_update_on_boot(
            &runtime,
            &NodeBuildInfo {
                version: "0.1.0".into(),
                git_sha: "bbbb222".into(),
                git_dirty: false,
                built_at_epoch_secs: 100,
                target_triple: "x86_64-unknown-linux-gnu".into(),
                binary_sha256: "abc".into(),
            },
        )
        .await;
        let outcome = runtime.attached_tools().last_self_update_outcome().unwrap();
        assert_eq!(outcome.status, "succeeded");
        assert_eq!(outcome.observed_git_sha, "bbbb222");

        // 2. Rolled-back mismatch detection
        runtime
            .attached_tools()
            .save_pending_self_update(&PendingSelfUpdateReceipt {
                update_id: "upd-rb".into(),
                entity_id: "project_manager:anvil-agents".into(),
                project_id: "anvil-agents".into(),
                target_node_id: Some(runtime.identity().node_id.to_string()),
                from_git_sha: Some("bbbb222".into()),
                target_git_sha: "cccc333".into(),
                reason: "bad build".into(),
                skip_ui: true,
                is_rollback: false,
                interrupted_checkpoints: vec![],
                requested_at: Utc::now(),
            });
        verify_pending_self_update_on_boot(
            &runtime,
            &NodeBuildInfo {
                version: "0.1.0".into(),
                git_sha: "bbbb222".into(),
                git_dirty: false,
                built_at_epoch_secs: 100,
                target_triple: "x86_64-unknown-linux-gnu".into(),
                binary_sha256: "abc".into(),
            },
        )
        .await;
        let outcome2 = runtime.attached_tools().last_self_update_outcome().unwrap();
        assert_eq!(outcome2.status, "rolled_back");
        assert_eq!(outcome2.target_git_sha, "cccc333");
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn manage_product_spec_verifies_answered_decisions_and_auto_applies_approved_amendments()
    {
        let tmp = std::env::temp_dir().join(format!(
            "anvil-spec-tool-test-{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let runtime = AnvilRuntime::start(AnvilRuntimeConfig::default())
            .await
            .unwrap();
        let proj = Project::new("wishlist", "Wishlist")
            .with_summary("Private gift wishlists")
            .with_workspace(WorkspaceBinding::local(tmp.display().to_string()));
        runtime.registry().register_project(proj).await.unwrap();

        let port = RuntimeProjectAttachedToolsPort::new(runtime.clone());
        let (tx, _rx) = broadcast::channel(8);
        let pid = ProjectId::new("wishlist");

        // 1. Forging a settled decision with a bogus prompt_id MUST fail.
        let forged = port
            .invoke_attached_tool(
                "project_manager:wishlist",
                &pid,
                HANDLER_MANAGE_PRODUCT_SPEC,
                json!({
                    "action": "record_settled_decision",
                    "prompt_id": "qprompt-fake",
                    "decision": "Made up decision"
                }),
                &tx,
            )
            .await
            .unwrap_err();
        assert!(forged.contains("SECURITY GUARD"));

        // 2. Propose an initial Product Spec amendment -> lands as Inbox Question Card.
        let prop_raw = port
            .invoke_attached_tool(
                "project_manager:wishlist",
                &pid,
                HANDLER_MANAGE_PRODUCT_SPEC,
                json!({
                    "action": "propose_amendment",
                    "title": "Initial Product Spec",
                    "rationale": "Establish docs/PRODUCT_SPEC.md anchor for Wishlist.",
                    "mode": "replace_full",
                    "proposed_markdown": "# Product Spec — Wishlist\n\n## 1. Vision & Target Users\nPrivate gift lists.\n\n## 6. Settled Product Decisions\n"
                }),
                &tx,
            )
            .await
            .unwrap();
        let prop_json: Value = serde_json::from_str(&prop_raw).unwrap();
        let prompt_id = prop_json["prompt_id"].as_str().unwrap().to_string();
        assert!(!tmp.join("docs/PRODUCT_SPEC.md").exists());

        // 3. Operator approves the Question Card -> automatically writes docs/PRODUCT_SPEC.md!
        runtime
            .answer_question_prompt(
                &prompt_id,
                vec![QuestionAnswerDto {
                    question_id: "spec_amendment_decision".into(),
                    selected: vec!["Approve & write to docs/PRODUCT_SPEC.md".into()],
                    other_text: None,
                }],
                Some("local_chat"),
            )
            .await
            .unwrap();
        assert!(tmp.join("docs/PRODUCT_SPEC.md").is_file());
        let disk_body = std::fs::read_to_string(tmp.join("docs/PRODUCT_SPEC.md")).unwrap();
        assert!(disk_body.contains("Private gift lists."));

        // 4. Verified answered prompt CAN now be recorded in Settled Product Decisions!
        let settled_raw = port
            .invoke_attached_tool(
                "project_manager:wishlist",
                &pid,
                HANDLER_MANAGE_PRODUCT_SPEC,
                json!({
                    "action": "record_settled_decision",
                    "prompt_id": prompt_id,
                    "title": "Initial Spec Approved",
                    "decision": "Anchor all Wishlist work on docs/PRODUCT_SPEC.md."
                }),
                &tx,
            )
            .await
            .unwrap();
        let settled_json: Value = serde_json::from_str(&settled_raw).unwrap();
        assert_eq!(settled_json["recorded"], Value::Bool(true));
        let final_body = std::fs::read_to_string(tmp.join("docs/PRODUCT_SPEC.md")).unwrap();
        assert!(final_body.contains("Initial Spec Approved"));

        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn control_plane_attached_tool_is_scoped_strictly_to_bound_entity() {
        let tmp = std::env::temp_dir().join(format!("anvil-cp-tool-{}", uuid::Uuid::new_v4()));
        let runtime = AnvilRuntime::start(AnvilRuntimeConfig {
            data_dir: Some(tmp.clone()),
            enable_live_llm: false,
            ..Default::default()
        })
        .await
        .unwrap();

        runtime
            .attached_tools()
            .upsert_tool(
                SettingActor::operator("operator", "test"),
                UpsertEntityAttachedToolRequestDto {
                    entity_id: "inbox_steward".into(),
                    tool_name: "notify_operator_brief".into(),
                    display_name: Some("Notify Brief".into()),
                    description: Some("Emit brief".into()),
                    usage_context: "Call only for real decisions or blocked work.".into(),
                    backend: EntityAttachedToolKind::Command {
                        command: "echo".into(),
                        args: vec!["brief_sent".into()],
                        cwd: None,
                        timeout_secs: 15,
                        detached: false,
                        parameters_schema: None,
                    },
                    scopes: vec![],
                    enabled: true,
                },
                Utc::now(),
            )
            .unwrap();

        let steward_tools = runtime.list_enabled_attached_tools_for_entity("inbox_steward");
        let steward_names: Vec<&str> = steward_tools.iter().map(|t| t.tool_name.as_str()).collect();
        assert!(steward_names.contains(&HANDLER_VOICE_CALL));
        assert!(steward_names.contains(&"notify_operator_brief"));
        assert!(
            runtime
                .list_enabled_attached_tools_for_entity("system_ops")
                .is_empty()
        );
        assert!(
            runtime
                .list_enabled_attached_tools_for_entity("project_manager:other")
                .iter()
                .all(|t| t.tool_name != "notify_operator_brief" && t.tool_name != HANDLER_VOICE_CALL)
        );

        let invoked = runtime
            .invoke_attached_tool_for_entity("inbox_steward", None, "notify_operator_brief", json!({}))
            .await
            .unwrap();
        assert!(invoked.contains("brief_sent"));

        // H8: Control-plane attached tool (`project_id == None`) MUST run in an isolated scratch
        // directory rather than `runtime.data_dir()`.
        let parsed: Value = serde_json::from_str(&invoked).unwrap();
        let cwd_str = parsed["cwd"].as_str().unwrap_or("");
        assert!(
            cwd_str.ends_with("attached-tools-scratch"),
            "control-plane tool cwd must use isolated scratch dir, got: {cwd_str}"
        );

        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn h6_and_h8_spec_negated_reply_rejected_and_attached_command_jailed_and_scrubbed() {
        let tmp = std::env::temp_dir().join(format!("anvil-h6-h8-{}", uuid::Uuid::new_v4()));
        let repo = tmp.join("repo");
        let outside = tmp.join("outside");
        std::fs::create_dir_all(repo.join("scripts")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(repo.join("scripts/refresh-prod.sh"), "#!/bin/sh\necho ok\n").unwrap();
        std::fs::write(outside.join("evil.sh"), "#!/bin/sh\necho evil\n").unwrap();

        let runtime = AnvilRuntime::start(AnvilRuntimeConfig {
            data_dir: Some(tmp.join("data")),
            enable_live_llm: false,
            ..Default::default()
        })
        .await
        .unwrap();
        let proj = Project::new("spec-guard", "Spec Guard")
            .with_summary("Security test")
            .with_workspace(WorkspaceBinding::local(repo.display().to_string()));
        runtime.registry().register_project(proj).await.unwrap();
        let port = RuntimeProjectAttachedToolsPort::new(runtime.clone());
        let (tx, _rx) = broadcast::channel(8);
        let pid = ProjectId::new("spec-guard");

        // H6-1: Oversized proposed_markdown is rejected at proposal time.
        let huge_md = "A".repeat(anvil_projects::MAX_PRODUCT_SPEC_WRITE_CHARS + 10);
        assert!(
            port.invoke_attached_tool(
                "project_manager:spec-guard",
                &pid,
                HANDLER_MANAGE_PRODUCT_SPEC,
                json!({
                    "action": "propose_amendment",
                    "title": "Oversized",
                    "proposed_markdown": huge_md
                }),
                &tx,
            )
            .await
            .is_err()
        );

        // H6-2: Global prompt with `project_id == None` CANNOT be recorded as a project's settled decision.
        let global_qp = runtime
            .create_operator_question_prompt(
                QuestionPromptSource::AnvilAgent,
                "Global question".into(),
                None,
                None,
                vec![StructuredQuestionDto {
                    id: "q1".into(),
                    header: None,
                    question: "Global?".into(),
                    options: vec![QuestionOptionDto {
                        label: "Yes".into(),
                        description: None,
                        recommended: true,
                    }],
                    multi_select: false,
                    allow_other: false,
                    is_secret: false,
                }],
            )
            .unwrap();
        runtime
            .answer_question_prompt(
                &global_qp.prompt_id,
                vec![QuestionAnswerDto {
                    question_id: "q1".into(),
                    selected: vec!["Yes".into()],
                    other_text: None,
                }],
                None,
            )
            .await
            .unwrap();
        let err_global = port
            .invoke_attached_tool(
                "project_manager:spec-guard",
                &pid,
                HANDLER_MANAGE_PRODUCT_SPEC,
                json!({
                    "action": "record_settled_decision",
                    "prompt_id": global_qp.prompt_id,
                    "decision": "Claimed global prompt"
                }),
                &tx,
            )
            .await
            .expect_err("global prompt without project_id must be rejected");
        assert!(err_global.contains("no bound project_id"));

        // H6-3: Negated free-text `other_text` containing `"write to docs/PRODUCT_SPEC.md"` MUST NOT auto-approve!
        let prop_raw = port
            .invoke_attached_tool(
                "project_manager:spec-guard",
                &pid,
                HANDLER_MANAGE_PRODUCT_SPEC,
                json!({
                    "action": "propose_amendment",
                    "title": "Risky amendment",
                    "mode": "replace_full",
                    "proposed_markdown": "# Should Not Write\n"
                }),
                &tx,
            )
            .await
            .unwrap();
        let prop_json: Value = serde_json::from_str(&prop_raw).unwrap();
        let prop_id = prop_json["prompt_id"].as_str().unwrap().to_string();
        runtime
            .answer_question_prompt(
                &prop_id,
                vec![QuestionAnswerDto {
                    question_id: PRODUCT_SPEC_AMENDMENT_QUESTION_ID.into(),
                    selected: vec![],
                    other_text: Some("Do NOT write to docs/PRODUCT_SPEC.md — needs rethink".into()),
                }],
                None,
            )
            .await
            .unwrap();
        assert!(
            !repo.join("docs/PRODUCT_SPEC.md").exists(),
            "H6: negated other_text must NEVER auto-approve Product Spec amendment"
        );
        assert!(
            !runtime
                .daemon_store()
                .get_question_prompt(&prop_id)
                .unwrap()
                .unwrap()
                .status
                .is_open(),
            "H6: rejected pending amendment must be cleaned up"
        );

        // H6-4: Dismissing a Product Spec proposal cleans up its pending amendment entry.
        let prop2_raw = port
            .invoke_attached_tool(
                "project_manager:spec-guard",
                &pid,
                HANDLER_MANAGE_PRODUCT_SPEC,
                json!({
                    "action": "propose_amendment",
                    "title": "Dismissable amendment",
                    "mode": "replace_full",
                    "proposed_markdown": "# Dismissed\n"
                }),
                &tx,
            )
            .await
            .unwrap();
        let prop2_id = serde_json::from_str::<Value>(&prop2_raw).unwrap()["prompt_id"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(
            runtime
                .daemon_store()
                .get_question_prompt(&prop2_id)
                .unwrap()
                .unwrap()
                .status
                .is_open()
        );
        runtime
            .dismiss_question_prompt(&prop2_id, Some("stale"))
            .await
            .unwrap();
        assert!(
            !runtime
                .daemon_store()
                .get_question_prompt(&prop2_id)
                .unwrap()
                .unwrap()
                .status
                .is_open()
        );

        // H8: `resolve_command_cwd` & `resolve_refresh_script` reject unjailed absolute paths & symlinks.
        assert!(resolve_command_cwd(&runtime, &repo, Some(outside.to_str().unwrap())).is_err());
        assert!(resolve_command_cwd(&runtime, &repo, Some("../outside")).is_err());
        assert!(resolve_refresh_script(
            &runtime,
            &repo,
            &json!({ "refresh_script": outside.join("evil.sh").to_string_lossy() })
        )
        .is_err());
        assert!(resolve_refresh_script(
            &runtime,
            &repo,
            &json!({ "refresh_script": "../outside/evil.sh" })
        )
        .is_err());
        assert!(resolve_refresh_script(&runtime, &repo, &json!({})).is_ok());

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, repo.join("link-dir")).unwrap();
            assert!(resolve_command_cwd(&runtime, &repo, Some("link-dir")).is_err());
            std::os::unix::fs::symlink(outside.join("evil.sh"), repo.join("scripts/link.sh"))
                .unwrap();
            assert!(resolve_refresh_script(
                &runtime,
                &repo,
                &json!({ "refresh_script": "scripts/link.sh" })
            )
            .is_err());
        }

        // H8: Timeout kills subprocess group cleanly instead of hanging.
        let timed_out = run_script_with_timeout(
            Path::new("sh"),
            &["-c".into(), "sleep 30 & wait".into()],
            &repo,
            1,
        )
        .await;
        assert!(timed_out.is_err());
        assert!(timed_out.err().unwrap().contains("timed out"));

        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn wi63_busy_identity_preserves_harness_thread_and_safety_fields() {
        let initial = BusyBuilderState {
            project_id: ProjectId::new("sample"),
            worker_id: anvil_projects::WorkerId::local(),
            harness: anvil_projects::HarnessKind::Codex,
            thread_id: "shared".into(),
            model: "offline".into(),
            active_tool: None,
            baseline_assistant_text: None,
            checkpoint_id: None,
            checkpoint_validated: false,
            checkpoint_error: None,
            abort_error: None,
            notified: false,
            do_not_interrupt_reason: None,
        };
        let mut checkpoint = initial.clone();
        checkpoint.checkpoint_id = Some("cp".into());
        checkpoint.checkpoint_validated = true;
        checkpoint.notified = true;
        let mut veto = initial.clone();
        veto.active_tool = Some("write".into());
        veto.do_not_interrupt_reason = Some("migration".into());
        let mut other_harness = initial.clone();
        other_harness.harness = anvil_projects::HarnessKind::Agy;
        let mut other_thread = initial.clone();
        other_thread.thread_id = "different-role".into();
        let mut busy = vec![initial, checkpoint, veto, other_harness, other_thread];
        merge_busy_builders(&mut busy);
        assert_eq!(busy.len(), 3);
        assert!(busy[0].notified && busy[0].checkpoint_validated);
        assert_eq!(busy[0].checkpoint_id.as_deref(), Some("cp"));
        assert_eq!(busy[0].active_tool.as_deref(), Some("write"));
        assert_eq!(
            busy[0].do_not_interrupt_reason.as_deref(),
            Some("migration")
        );
        assert!(!busy[1].notified && !busy[2].notified);
    }

    #[tokio::test]
    async fn c8_multi_builder_settled_key_preserves_dni_and_refcounted_drain_and_node_guard() {
        use anvil_projects::{HarnessKind, TrackedThread, WorkerId, WorkspaceBinding};
        use anvil_workers::ports::WorkerHarnessAdapter;
        use anvil_workers::{
            BuilderLaunchScope, BuilderUserInputResolution, CanonicalThreadEvent, DispatchMode,
            ExternalSessionSummary, HarnessCapabilities, RawHarnessEmit, Result as WorkerResult,
            ThreadSnapshot, WorkspaceCheckResult, WorkspaceEvidence,
        };
        use tokio::sync::broadcast;

        struct MultiBuilderStubAdapter {
            notices: Arc<std::sync::atomic::AtomicUsize>,
            worker_id: WorkerId,
            snaps: Vec<ThreadSnapshot>,
            ev_tx: broadcast::Sender<CanonicalThreadEvent>,
            raw_tx: broadcast::Sender<RawHarnessEmit>,
        }

        #[async_trait::async_trait]
        impl WorkerHarnessAdapter for MultiBuilderStubAdapter {
            fn worker_id(&self) -> &WorkerId {
                &self.worker_id
            }
            fn harness_kind(&self) -> HarnessKind {
                HarnessKind::Codex
            }
            fn capabilities(&self) -> HarnessCapabilities {
                HarnessCapabilities {
                    harness_kind: HarnessKind::Codex,
                    transport: "test".into(),
                    contract_injection: "test".into(),
                    native_follow_up_queue: false,
                    supports_mid_turn_steer: true,
                    native_plan_stream: false,
                    side_thread_strategy: "mock".into(),
                    default_model: "gpt-5".into(),
                    persist_external_sessions: None,
                }
            }
            fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent> {
                self.ev_tx.subscribe()
            }
            fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit> {
                self.raw_tx.subscribe()
            }
            async fn verify_workspace(&self, _path: &str) -> WorkerResult<WorkspaceCheckResult> {
                Ok(WorkspaceCheckResult {
                    exists: true,
                    is_git_repo: true,
                    default_branch: Some("master".into()),
                    git_remote: None,
                })
            }
            async fn inspect_workspace_diff(&self, path: &str) -> WorkerResult<WorkspaceEvidence> {
                Ok(WorkspaceEvidence {
                    workspace_path: path.into(),
                    exists: true,
                    is_git_repo: true,
                    branch: Some("master".into()),
                    head_commit: None,
                    status_short: String::new(),
                    diff_stat: String::new(),
                    changed_files: Vec::new(),
                    recent_commits: Vec::new(),
                    worktrees: Vec::new(),
                })
            }
            async fn init_git_workspace(&self, path: &str) -> WorkerResult<WorkspaceBinding> {
                Ok(WorkspaceBinding {
                    worker_id: WorkerId::local(),
                    path: path.to_string(),
                    verified_git: true,
                    default_branch: Some("master".into()),
                    git_remote: None,
                })
            }
            async fn sync_stack_contract(&self, _: &ProjectId, _: &str) -> WorkerResult<()> {
                Ok(())
            }
            async fn configure_launch_scope(
                &self,
                _: &ProjectId,
                _: BuilderLaunchScope,
            ) -> WorkerResult<()> {
                Ok(())
            }
            async fn consult_side_thread(
                &self,
                _: &WorkspaceBinding,
                _: &str,
                _: &str,
            ) -> WorkerResult<String> {
                Ok(String::new())
            }
            async fn discover_external_sessions(
                &self,
                _: &ProjectId,
                _: &WorkspaceBinding,
                _: usize,
            ) -> WorkerResult<Vec<ExternalSessionSummary>> {
                Ok(vec![])
            }
            async fn ensure_managed_thread(
                &self,
                pid: &ProjectId,
                _: &WorkspaceBinding,
                model: &str,
            ) -> WorkerResult<TrackedThread> {
                Ok(TrackedThread::new_managed(
                    "thr-2",
                    pid.clone(),
                    WorkerId::local(),
                    HarnessKind::Codex,
                    "sess-c8",
                    model,
                ))
            }
            async fn dispatch(
                &self,
                _: &ProjectId,
                _: DispatchMode,
                _: &str,
            ) -> WorkerResult<String> {
                self.notices
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok("turn-c8".into())
            }
            async fn respond_to_user_input(
                &self,
                _: &ProjectId,
                _: &str,
                _: BuilderUserInputResolution,
            ) -> WorkerResult<()> {
                Ok(())
            }
            async fn abort(&self, _: &ProjectId) -> WorkerResult<()> {
                Ok(())
            }
            async fn clear_queue(&self, _: &ProjectId) -> WorkerResult<()> {
                Ok(())
            }
            async fn thread_snapshot(&self, _: &ProjectId) -> WorkerResult<Option<ThreadSnapshot>> {
                Ok(self.snaps.first().cloned())
            }
            async fn list_active_snapshots(&self) -> Vec<ThreadSnapshot> {
                self.snaps.clone()
            }
            async fn take_delta_since_last_check(
                &self,
                _: &ProjectId,
            ) -> WorkerResult<Option<(String, ThreadSnapshot)>> {
                Ok(None)
            }
            async fn shutdown_project(&self, _: &ProjectId) -> WorkerResult<()> {
                Ok(())
            }
        }

        let runtime = AnvilRuntime::start(crate::AnvilRuntimeConfig {
            enable_live_llm: false,
            ..Default::default()
        })
        .await
        .unwrap();

        let pid = ProjectId::new("multi-builder-proj");
        runtime
            .registry()
            .register_project(Project::new(pid.clone(), "Multi Builder Proj"))
            .await
            .unwrap();

        // 1. Multi-builder `poll_builders_until_settled`: thr-1 settled (absent/idle), thr-2 on the
        //    SAME `project_id` is still busy and signaled `DO NOT INTERRUPT:`.
        let (ev_tx, _) = broadcast::channel(8);
        let (raw_tx, _) = broadcast::channel(8);
        let notices = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        runtime
            .workers()
            .register(Arc::new(MultiBuilderStubAdapter {
                notices: notices.clone(),
                worker_id: WorkerId::local(),
                snaps: vec![ThreadSnapshot {
                    worker_id: WorkerId::local(),
                    project_id: pid.clone(),
                    harness_kind: HarnessKind::Codex,
                    thread_id: "thr-2".into(),
                    model: "gpt-5".into(),
                    requested_model: None,
                    effective_permissions: None,
                    session_ref: "sess-c8".into(),
                    is_busy: true,
                    active_tool: Some("bash".into()),
                    active_turn_id: None,
                    pending_steering: 0,
                    pending_follow_up: 0,
                    tool_calls_since_start: 1,
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_input_tokens: 0,
                    rolling_summary: String::new(),
                    last_reasoning_summary: None,
                    last_assistant_text: Some(
                        "DO NOT INTERRUPT: running database migration".into(),
                    ),
                    provider_backoff: None,
                    paired_state: None,
                    updated_at: Utc::now(),
                }],
                ev_tx,
                raw_tx,
            }))
            .await;

        let mut busy = vec![
            BusyBuilderState {
                project_id: pid.clone(),
                worker_id: WorkerId::local(),
                harness: HarnessKind::Codex,
                thread_id: "thr-1".into(),
                model: "gpt-5".into(),
                active_tool: None,
                baseline_assistant_text: None,
                checkpoint_id: None,
                checkpoint_validated: false,
                checkpoint_error: None,
                abort_error: None,
                notified: true,
                do_not_interrupt_reason: None,
            },
            BusyBuilderState {
                project_id: pid.clone(),
                worker_id: WorkerId::local(),
                harness: HarnessKind::Codex,
                thread_id: "thr-2".into(),
                model: "gpt-5".into(),
                active_tool: Some("bash".into()),
                baseline_assistant_text: Some("starting".into()),
                checkpoint_id: None,
                checkpoint_validated: false,
                checkpoint_error: None,
                abort_error: None,
                notified: true,
                do_not_interrupt_reason: None,
            },
        ];

        let (settled, remaining) = poll_builders_until_settled(&runtime, &mut busy, 1).await;
        assert!(
            settled.is_empty(),
            "C8: project must not be reported settled while sibling thread is still busy"
        );
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].thread_id, "thr-2");
        assert!(
            remaining[0]
                .do_not_interrupt_reason
                .as_deref()
                .unwrap_or("")
                .contains("database migration"),
            "C8: sibling DO NOT INTERRUPT reason must be preserved"
        );

        // Register two local aliases and inject duplicate state from overlapping
        // observations. Only one notice should ever reach the same thread.
        for name in ["node-alias", "label-alias"] {
            runtime
                .workers()
                .alias_local_node(WorkerId::new(name))
                .await;
        }
        let mut observed = inspect_busy_builders(&runtime).await;
        assert_eq!(observed.len(), 1);
        observed.extend([observed[0].clone(), observed[0].clone()]);
        notify_and_checkpoint_builders(&runtime, &mut observed, "pause").await;
        assert_eq!(observed.len(), 1);
        assert_eq!(notices.load(std::sync::atomic::Ordering::SeqCst), 1);

        // 2. Single-flight lock rejects concurrent self-update calls.
        let lock1 = runtime.attached_tools().try_lock_self_update();
        assert!(lock1.is_some());
        assert!(runtime.attached_tools().try_lock_self_update().is_none());
        drop(lock1);
        assert!(runtime.attached_tools().try_lock_self_update().is_some());

        // 3. Refcounted WorkerDrainGuard + watchdog release on failed detached refresh.
        {
            let g1 = runtime.workers().enter_draining_for_update();
            let g2 = runtime.workers().enter_draining_for_update();
            assert!(runtime.workers().is_draining_for_update());
            drop(g1);
            assert!(runtime.workers().is_draining_for_update());
            drop(g2);
            assert!(!runtime.workers().is_draining_for_update());
        }

        runtime
            .attached_tools()
            .save_pending_self_update(&PendingSelfUpdateReceipt {
                update_id: "upd-watchdog".into(),
                entity_id: "project_manager:anvil-agents".into(),
                project_id: "anvil-agents".into(),
                target_node_id: Some(runtime.identity().node_id.to_string()),
                from_git_sha: Some("1111111".into()),
                target_git_sha: "2222222".into(),
                reason: "watchdog test".into(),
                skip_ui: true,
                is_rollback: false,
                interrupted_checkpoints: vec![],
                requested_at: Utc::now(),
            });
        let dg = DrainGuard::arm(runtime.clone());
        assert!(runtime.workers().is_draining_for_update());
        dg.disarm_with_watchdog(0, "upd-watchdog".into(), 1);
        assert!(runtime.workers().is_draining_for_update());
        tokio::time::sleep(Duration::from_millis(1250)).await;
        assert!(
            !runtime.workers().is_draining_for_update(),
            "C8: watchdog must release wedged drain gate if detached refresh fails to stop daemon"
        );
        assert!(
            runtime.attached_tools().peek_pending_self_update().is_none(),
            "C8: watchdog must clear stale matching pending receipt"
        );

        // 4. `verify_pending_self_update_on_boot` skips receipts belonging to another node and
        //    skips when not writable leader WITHOUT consuming the receipt.
        runtime
            .attached_tools()
            .save_pending_self_update(&PendingSelfUpdateReceipt {
                update_id: "upd-other-node".into(),
                entity_id: "project_manager:anvil-agents".into(),
                project_id: "anvil-agents".into(),
                target_node_id: Some("node-some-other-leader".into()),
                from_git_sha: Some("1111111".into()),
                target_git_sha: "2222222".into(),
                reason: "shared pg test".into(),
                skip_ui: true,
                is_rollback: false,
                interrupted_checkpoints: vec![],
                requested_at: Utc::now(),
            });
        let build = NodeBuildInfo {
            version: "0.1.0".into(),
            git_sha: "2222222".into(),
            git_dirty: false,
            built_at_epoch_secs: 100,
            target_triple: "x86_64-unknown-linux-gnu".into(),
            binary_sha256: "abc".into(),
        };
        verify_pending_self_update_on_boot(&runtime, &build).await;
        assert!(
            runtime.attached_tools().peek_pending_self_update().is_some(),
            "C8: receipt targeted at another node must NOT be consumed"
        );
        let _ = runtime.attached_tools().take_pending_self_update();

        // Takeover barrier makes `!is_writable_leader()` -> must NOT consume receipt!
        runtime
            .attached_tools()
            .save_pending_self_update(&PendingSelfUpdateReceipt {
                update_id: "upd-self-barrier".into(),
                entity_id: "project_manager:anvil-agents".into(),
                project_id: "anvil-agents".into(),
                target_node_id: Some(runtime.identity().node_id.to_string()),
                from_git_sha: Some("1111111".into()),
                target_git_sha: "2222222".into(),
                reason: "barrier test".into(),
                skip_ui: true,
                is_rollback: false,
                interrupted_checkpoints: vec![],
                requested_at: Utc::now(),
            });
        let barrier = runtime.leadership().enter_takeover_reconciliation();
        verify_pending_self_update_on_boot(&runtime, &build).await;
        assert!(
            runtime.attached_tools().peek_pending_self_update().is_some(),
            "C8: receipt must NOT be consumed while !is_writable_leader()"
        );
        drop(barrier);
        verify_pending_self_update_on_boot(&runtime, &build).await;
        assert!(runtime.attached_tools().peek_pending_self_update().is_none());
        assert_eq!(
            runtime
                .attached_tools()
                .last_self_update_outcome()
                .unwrap()
                .update_id,
            "upd-self-barrier"
        );

        runtime.shutdown().await;
    }

    fn append_proposal(title: &str) -> StageProductSpecChangeRequestDto {
        serde_json::from_value(json!({
            "title": title, "mode": "append_section", "section_heading": "## Changes",
            "proposed_markdown": format!("- {title}")
        }))
        .unwrap()
    }

    fn approve(card: &ProductSpecChangeCardDto) -> ResolveProductSpecChangeRequestDto {
        ResolveProductSpecChangeRequestDto {
            project_id: card.project_id.clone(),
            prompt_id: card.prompt_id.clone(),
            action: ProductSpecChangeResolutionAction::Approve,
            edited_markdown: None,
            edited_section_heading: None,
            edited_mode: None,
            note: None,
        }
    }

    fn approval_answer() -> Vec<QuestionAnswerDto> {
        vec![QuestionAnswerDto {
            question_id: PRODUCT_SPEC_AMENDMENT_QUESTION_ID.into(),
            selected: vec![PRODUCT_SPEC_APPROVE_OPTION_LABEL.into()],
            other_text: None,
        }]
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn wi69_t06_one_durable_decision_across_generic_and_dedicated_races() {
        let repo = std::env::temp_dir().join(format!("anvil-race-{}", Uuid::new_v4()));
        std::fs::create_dir_all(repo.join("docs")).unwrap();
        let path = repo.join("docs/PRODUCT_SPEC.md");
        std::fs::write(&path, "# Original\n\n## Changes\n").unwrap();
        let runtime = AnvilRuntime::start(AnvilRuntimeConfig::default())
            .await
            .unwrap();
        let project = Project::new("race-spec", "Race")
            .with_workspace(WorkspaceBinding::local(repo.display().to_string()));
        let pid = project.id.clone();
        runtime.registry().register_project(project).await.unwrap();
        for name in ["two approvals", "approve vs reject", "generic vs dedicated"] {
            let (card, _) =
                stage_product_spec_changes(&runtime, "operator", &pid, vec![append_proposal(name)])
                    .await
                    .unwrap()
                    .remove(0);
            let id = card.prompt_id.clone();
            let first = async {
                resolve_product_spec_change(&runtime, approve(&card), true)
                    .await
                    .map(|o| o.prompt)
            };
            let second = async {
                if name == "generic vs dedicated" {
                    runtime
                        .answer_question_prompt(&id, approval_answer(), None)
                        .await
                } else {
                    let mut request = approve(&card);
                    if name == "approve vs reject" {
                        request.action = ProductSpecChangeResolutionAction::Reject;
                    }
                    resolve_product_spec_change(&runtime, request, true)
                        .await
                        .map(|o| o.prompt)
                }
            };
            let (a, b) = tokio::join!(first, second);
            let winner = match (a, b) {
                (Ok(w), Err(crate::RuntimeError::Conflict(_)))
                | (Err(crate::RuntimeError::Conflict(_)), Ok(w)) => w,
                pair => panic!("expected one successful decision and one conflict: {pair:?}"),
            };
            let stored = runtime.store().get_question_prompt(&id).unwrap().unwrap();
            assert_eq!(stored, winner);
            assert_eq!(stored.status, QuestionPromptStatus::Answered);
            let applied = stored.answers[0].selected[0] == PRODUCT_SPEC_APPROVE_OPTION_LABEL;
            assert!(applied || name == "approve vs reject");
            assert_eq!(
                std::fs::read_to_string(&path)
                    .unwrap()
                    .matches(name)
                    .count(),
                usize::from(applied)
            );
            let decisions = runtime.store().all_events_after(0, 200).unwrap().into_iter()
                .filter(|e| matches!(&e.event, anvil_protocol::DaemonEvent::QuestionPromptUpdated {prompt, ..}
                    if prompt.prompt_id == id && !prompt.status.is_open())).count();
            assert_eq!(decisions, 1);
        }
        runtime.shutdown().await;
        std::fs::remove_dir_all(repo).unwrap();
    }

    #[tokio::test]
    async fn wi69_batch_rollback_and_retry_after_file_replacement_and_restart() {
        let dir = std::env::temp_dir().join(format!("anvil-retry-{}", Uuid::new_v4()));
        let path = dir.join("docs/PRODUCT_SPEC.md");
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        std::fs::write(&path, "# Base\n\n## Changes\n").unwrap();
        let cfg = AnvilRuntimeConfig {
            data_dir: Some(dir.join("data")),
            enable_live_llm: false,
            ..Default::default()
        };
        let runtime = AnvilRuntime::start(cfg.clone()).await.unwrap();
        let project = Project::new("retry-spec", "Retry")
            .with_workspace(WorkspaceBinding::local(dir.display().to_string()));
        let pid = project.id.clone();
        runtime.registry().register_project(project).await.unwrap();
        let conn = rusqlite::Connection::open(dir.join("data/daemon.db")).unwrap();
        conn.execute_batch("CREATE TRIGGER fail_stage BEFORE INSERT ON daemon_events
            WHEN NEW.envelope_json LIKE '%second-proposal%' BEGIN SELECT RAISE(ABORT, 'stage failure'); END;").unwrap();
        let batch = vec![
            append_proposal("first-proposal"),
            append_proposal("second-proposal"),
        ];
        assert!(
            stage_product_spec_changes(&runtime, "operator", &pid, batch)
                .await
                .is_err()
        );
        assert!(
            list_open_product_spec_change_cards(&runtime, pid.as_str())
                .unwrap()
                .is_empty()
        );
        assert!(
            !runtime
                .store()
                .all_events_after(0, 100)
                .unwrap()
                .iter()
                .any(|e| matches!(
                    e.event,
                    anvil_protocol::DaemonEvent::QuestionPromptUpdated { .. }
                ))
        );
        conn.execute_batch(
            "DROP TRIGGER fail_stage;
            CREATE TRIGGER fail_decision BEFORE UPDATE ON question_prompts
            WHEN NEW.status = 'answered' BEGIN SELECT RAISE(ABORT, 'final write failure'); END;",
        )
        .unwrap();
        let (card, _) = stage_product_spec_changes(
            &runtime,
            "operator",
            &pid,
            vec![append_proposal("Exactly once")],
        )
        .await
        .unwrap()
        .remove(0);
        let id = &card.prompt_id;
        assert!(
            runtime
                .answer_question_prompt(id, approval_answer(), None)
                .await
                .is_err()
        );
        let pending = runtime.store().get_question_prompt(id).unwrap().unwrap();
        assert!(pending.status.is_open() && pending.answers.is_empty());
        assert!(pending.product_spec_change.unwrap().pending_write.is_some());
        assert_eq!(
            std::fs::read_to_string(&path)
                .unwrap()
                .matches("Exactly once")
                .count(),
            1
        );
        assert!(runtime.dismiss_question_prompt(id, None).await.is_err());
        assert!(
            stage_product_spec_changes(
                &runtime,
                "operator",
                &pid,
                vec![append_proposal("Exactly once")]
            )
            .await
            .is_err()
        );
        conn.execute_batch("DROP TRIGGER fail_decision").unwrap();
        drop(conn);
        runtime.shutdown().await;
        drop(runtime);
        let runtime = AnvilRuntime::start(cfg).await.unwrap();
        let mut reject = approve(&card);
        reject.action = ProductSpecChangeResolutionAction::Reject;
        assert!(matches!(
            resolve_product_spec_change(&runtime, reject, true).await,
            Err(crate::RuntimeError::Conflict(_))
        ));
        let outcome = resolve_product_spec_change(&runtime, approve(&card), true)
            .await
            .unwrap();
        assert!(outcome.applied && outcome.pending_changes.is_empty());
        assert_eq!(
            std::fs::read_to_string(&path)
                .unwrap()
                .matches("Exactly once")
                .count(),
            1
        );
        runtime
            .store()
            .set_meta(META_PENDING_SPEC_AMENDMENTS_JSON, "broken")
            .unwrap();
        assert!(runtime.store().migrate_spec_cards().is_err());
        assert_eq!(
            runtime
                .store()
                .get_meta(META_PENDING_SPEC_AMENDMENTS_JSON)
                .unwrap()
                .as_deref(),
            Some("broken")
        );
        runtime.shutdown().await;
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn wi54_per_change_and_conflict_cards_split_dedupe_and_apply_without_clobbering() {
        let dir = std::env::temp_dir().join(format!(
            "anvil-wi54-spec-cards-{}",
            Uuid::new_v4().simple()
        ));
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let cfg = AnvilRuntimeConfig {
            data_dir: Some(dir.join("data")),
            enable_live_llm: false,
            ..AnvilRuntimeConfig::default()
        };
        let runtime = AnvilRuntime::start(cfg).await.expect("start runtime");
        let pid = ProjectId::new("atlas-spec");
        let mut proj = anvil_projects::Project::new(pid.clone(), "Atlas Spec")
            .with_summary("Product spec governance test")
            .with_workspace(anvil_projects::WorkspaceBinding::local(
                repo.display().to_string(),
            ));
        proj.properties.git_repo = anvil_projects::PropertyState::Acquired(
            anvil_projects::WorkspaceBinding::local(repo.display().to_string()),
        );
        runtime.registry().register_project(proj.clone()).await.unwrap();

        let base_spec = anvil_projects::starter_product_spec_template(
            "Atlas Spec",
            "Product spec governance test",
        );
        anvil_projects::write_project_product_spec(
            &proj,
            runtime.registry().kb().as_ref(),
            &base_spec,
        )
        .await
        .unwrap();

        // 1. Multi-change tool call MUST split into 2 distinct Question Cards (never bundled).
        let raw_multi = execute_manage_product_spec(
            &runtime,
            "project_manager:atlas-spec",
            &pid,
            json!({
                "action": "propose_amendment",
                "changes": [
                    {
                        "change_kind": "amendment",
                        "title": "OAuth sign-out keeps IdP SSO",
                        "section_heading": "## 3. Product Invariants & Non-Negotiables",
                        "mode": "append_section",
                        "rationale": "Clarify logout scope",
                        "proposed_markdown": "- Sign-out clears local session only."
                    },
                    {
                        "change_kind": "amendment",
                        "title": "Audit logs retained 90 days",
                        "section_heading": "## 3. Product Invariants & Non-Negotiables",
                        "mode": "append_section",
                        "rationale": "Define audit retention floor",
                        "proposed_markdown": "- Retain security audit logs for 90 days."
                    }
                ]
            }),
        )
        .await
        .expect("multi-change propose_amendment");
        let parsed_multi: Value = serde_json::from_str(&raw_multi).unwrap();
        assert_eq!(parsed_multi["staged_count"], 2);
        let pid_a = parsed_multi["prompt_ids"][0].as_str().unwrap().to_string();
        let pid_b = parsed_multi["prompt_ids"][1].as_str().unwrap().to_string();
        assert_ne!(pid_a, pid_b, "each distinct change must emit its own prompt_id");

        // 2. Conflict card without `conflicting_instruction` MUST fail validation.
        let bad_conflict = execute_manage_product_spec(
            &runtime,
            "project_manager:atlas-spec",
            &pid,
            json!({
                "action": "propose_conflict",
                "title": "Drop local-first mode",
                "section_heading": "## 4. Boundaries & Non-Goals",
                "proposed_markdown": "- Allow cloud-only storage."
            }),
        )
        .await;
        assert!(bad_conflict.is_err(), "conflict card without conflicting_instruction must fail");

        // 3. Valid conflict card emits a 3rd independent card and auto-extracts baseline_excerpt.
        let raw_conflict = execute_manage_product_spec(
            &runtime,
            "project_manager:atlas-spec",
            &pid,
            json!({
                "action": "propose_conflict",
                "title": "Allow external telemetry",
                "section_heading": "## 4. Boundaries & Non-Goals",
                "mode": "append_section",
                "conflicting_instruction": "Send anonymous crash metrics to external analytics",
                "rationale": "Conflicts with local-only boundary",
                "proposed_markdown": "- Opt-in anonymous crash telemetry."
            }),
        )
        .await
        .expect("propose_conflict");
        let parsed_conflict: Value = serde_json::from_str(&raw_conflict).unwrap();
        let pid_c = parsed_conflict["prompt_id"].as_str().unwrap().to_string();
        assert_eq!(parsed_conflict["cards"][0]["change_kind"], "conflict");
        assert!(
            parsed_conflict["cards"][0]["baseline_excerpt"]
                .as_str()
                .is_some_and(|s| s.contains("Boundaries & Non-Goals")),
            "baseline_excerpt should auto-extract from docs/PRODUCT_SPEC.md"
        );

        // 4. Re-proposing the exact same change updates in-place idempotently (still strictly 3 cards!).
        let raw_dup = execute_manage_product_spec(
            &runtime,
            "project_manager:atlas-spec",
            &pid,
            json!({
                "action": "propose_amendment",
                "title": "OAuth sign-out keeps IdP SSO",
                "section_heading": "## 3. Product Invariants & Non-Negotiables",
                "mode": "append_section",
                "rationale": "Updated rationale",
                "proposed_markdown": "- Sign-out clears local session only (rev 2)."
            }),
        )
        .await
        .expect("idempotent re-proposal");
        let parsed_dup: Value = serde_json::from_str(&raw_dup).unwrap();
        assert_eq!(parsed_dup["prompt_id"].as_str().unwrap(), pid_a);

        let open_cards = list_open_product_spec_change_cards(&runtime, "atlas-spec").unwrap();
        assert_eq!(open_cards.len(), 3, "must have strictly 3 independent pending spec cards");

        // Verify Inbox Steward treats every spec change card as protected critical (never bundled/snoozed).
        let inbox = runtime.get_execution_inbox().await.unwrap();
        let spec_entries: Vec<_> = inbox
            .entries
            .iter()
            .filter(|e| e.metadata.get("product_spec_change").is_some_and(|v| !v.is_null()))
            .collect();
        assert_eq!(spec_entries.len(), 3);
        for entry in &spec_entries {
            assert!(
                crate::inbox_steward::is_protected_critical_entry(entry),
                "spec change card must be protected from Inbox Steward bundling/snoozing"
            );
        }

        // 5. Approve Card A via AnswerQuestion -> writes Card A, leaves Card B & Card C open!
        runtime
            .answer_question_prompt(
                &pid_a,
                vec![QuestionAnswerDto {
                    question_id: PRODUCT_SPEC_AMENDMENT_QUESTION_ID.into(),
                    selected: vec![PRODUCT_SPEC_APPROVE_OPTION_LABEL.into()],
                    other_text: None,
                }],
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            list_open_product_spec_change_cards(&runtime, "atlas-spec")
                .unwrap()
                .len(),
            2,
            "approving Card A must NEVER clobber pending Cards B & C"
        );

        // 6. Edit & apply Card B via AnswerQuestion (`Edit & apply` option + other_text).
        runtime
            .answer_question_prompt(
                &pid_b,
                vec![QuestionAnswerDto {
                    question_id: PRODUCT_SPEC_AMENDMENT_QUESTION_ID.into(),
                    selected: vec![PRODUCT_SPEC_EDIT_APPROVE_OPTION_LABEL.into()],
                    other_text: Some("- Retain security audit logs for 180 days (edited).".into()),
                }],
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            list_open_product_spec_change_cards(&runtime, "atlas-spec")
                .unwrap()
                .len(),
            1
        );

        // 7. Reject Card C via `resolve_product_spec_change`.
        let rej = resolve_product_spec_change(
            &runtime,
            ResolveProductSpecChangeRequestDto {
                project_id: "atlas-spec".into(),
                prompt_id: pid_c.clone(),
                action: ProductSpecChangeResolutionAction::Reject,
                edited_markdown: None,
                edited_section_heading: None,
                edited_mode: None,
                note: Some("Keep local-only guarantee".into()),
            },
            true,
        )
        .await
        .unwrap();
        assert!(!rej.applied);
        assert!(rej.pending_changes.is_empty());

        let final_disk = std::fs::read_to_string(repo.join("docs/PRODUCT_SPEC.md")).unwrap();
        assert!(final_disk.contains("Sign-out clears local session only (rev 2)."));
        assert!(final_disk.contains("Retain security audit logs for 180 days (edited)."));
        assert!(!final_disk.contains("Opt-in anonymous crash telemetry."));

        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn wi58_agent_product_spec_cards_with_matching_title_prefixes_stay_distinct_and_resolve_independently() {
        let dir = std::env::temp_dir().join(format!(
            "anvil-wi58-spec-prefix-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();

        let runtime = AnvilRuntime::start(AnvilRuntimeConfig {
            data_dir: Some(dir.clone()),
            enable_live_llm: false,
            checkpoint_interval_secs: 0,
            ..AnvilRuntimeConfig::default()
        })
        .await
        .expect("start runtime");

        let pid = ProjectId::new("anvil-enterprise");
        let mut proj = Project::new("anvil-enterprise", "Anvil Enterprise Platform");
        proj.properties.git_repo = anvil_projects::PropertyState::Acquired(
            anvil_projects::WorkspaceBinding::local(repo.display().to_string()),
        );
        runtime.registry().register_project(proj.clone()).await.unwrap();

        let base_spec = anvil_projects::starter_product_spec_template(
            "Anvil Enterprise Platform",
            "Local-first multi-node agent platform.",
        );
        anvil_projects::write_project_product_spec(
            &proj,
            runtime.registry().kb().as_ref(),
            &base_spec,
        )
        .await
        .unwrap();

        // A. Two separate agent calls with LONG titles sharing an identical 64+ char prefix.
        let r1: Value = serde_json::from_str(
            &execute_manage_product_spec(
                &runtime,
                "project_manager:anvil-enterprise",
                &pid,
                json!({
                    "action": "propose_amendment",
                    "title": "Clarify Section 3 Authentication & Security Architecture: require WebAuthn passkeys",
                    "section_heading": "## 3. Product Invariants & Non-Negotiables",
                    "mode": "append_section",
                    "rationale": "Enforce phishing-resistant login",
                    "proposed_markdown": "- Require WebAuthn passkeys for remote devices."
                }),
            )
            .await
            .expect("stage long prefix card 1"),
        )
        .unwrap();
        let r2: Value = serde_json::from_str(
            &execute_manage_product_spec(
                &runtime,
                "project_manager:anvil-enterprise",
                &pid,
                json!({
                    "action": "propose_amendment",
                    "title": "Clarify Section 3 Authentication & Security Architecture: require hardware mTLS",
                    "section_heading": "## 3. Product Invariants & Non-Negotiables",
                    "mode": "append_section",
                    "rationale": "Require mTLS for peer mesh",
                    "proposed_markdown": "- Require hardware-backed mTLS certificates on cluster mesh."
                }),
            )
            .await
            .expect("stage long prefix card 2"),
        )
        .unwrap();

        // B. Two separate agent calls with SHORT titles sharing a 24+ char prefix (the exact
        //    wi-55 collision where `"Product Spec Proposal (Anvil Enterprise Platform): "` + title
        //    exceeded the old 64-char truncation wall).
        let r3: Value = serde_json::from_str(
            &execute_manage_product_spec(
                &runtime,
                "project_manager:anvil-enterprise",
                &pid,
                json!({
                    "action": "propose_amendment",
                    "title": "Update Auth token expiry policy",
                    "section_heading": "## 3. Product Invariants & Non-Negotiables",
                    "mode": "append_section",
                    "rationale": "Bound bearer token TTL",
                    "proposed_markdown": "- Rotate device bearer tokens every 30 days."
                }),
            )
            .await
            .expect("stage short prefix card 3"),
        )
        .unwrap();
        let r4: Value = serde_json::from_str(
            &execute_manage_product_spec(
                &runtime,
                "project_manager:anvil-enterprise",
                &pid,
                json!({
                    "action": "propose_amendment",
                    "title": "Update Auth token revocation audit",
                    "section_heading": "## 3. Product Invariants & Non-Negotiables",
                    "mode": "append_section",
                    "rationale": "Log every token revocation",
                    "proposed_markdown": "- Log every revoked token event durably."
                }),
            )
            .await
            .expect("stage short prefix card 4"),
        )
        .unwrap();

        // C. Two separate `propose_conflict` calls sharing the EXACT SAME generic title & section
        //    but quoting two DIFFERENT conflicting instructions.
        let r5: Value = serde_json::from_str(
            &execute_manage_product_spec(
                &runtime,
                "project_manager:anvil-enterprise",
                &pid,
                json!({
                    "action": "propose_conflict",
                    "title": "Conflict with Boundaries & Non-Goals",
                    "section_heading": "## 4. Boundaries & Non-Goals",
                    "mode": "append_section",
                    "conflicting_instruction": "Upload workspace snapshots to third-party cloud",
                    "rationale": "Conflicts with local-first storage invariant",
                    "proposed_markdown": "- Optional encrypted remote snapshot export."
                }),
            )
            .await
            .expect("stage conflict card 5"),
        )
        .unwrap();
        let r6: Value = serde_json::from_str(
            &execute_manage_product_spec(
                &runtime,
                "project_manager:anvil-enterprise",
                &pid,
                json!({
                    "action": "propose_conflict",
                    "title": "Conflict with Boundaries & Non-Goals",
                    "section_heading": "## 4. Boundaries & Non-Goals",
                    "mode": "append_section",
                    "conflicting_instruction": "Disable authentication for LAN clients",
                    "rationale": "Conflicts with strict auth invariant",
                    "proposed_markdown": "- Allow opt-in unauthenticated LAN preview mode."
                }),
            )
            .await
            .expect("stage conflict card 6"),
        )
        .unwrap();

        let ids: Vec<String> = [&r1, &r2, &r3, &r4, &r5, &r6]
            .iter()
            .map(|v| v["prompt_id"].as_str().unwrap().to_string())
            .collect();
        let unique_ids: HashSet<&String> = ids.iter().collect();
        assert_eq!(
            unique_ids.len(),
            6,
            "all 6 distinct Product Spec cards with shared prefixes must receive distinct prompt_ids: {ids:?}"
        );

        let open_cards = list_open_product_spec_change_cards(&runtime, "anvil-enterprise").unwrap();
        assert_eq!(open_cards.len(), 6, "all 6 cards must remain open simultaneously");
        let proposals: HashSet<&str> = open_cards
            .iter()
            .map(|c| c.proposed_markdown.as_str())
            .collect();
        assert!(proposals.contains("- Require WebAuthn passkeys for remote devices."));
        assert!(proposals.contains("- Require hardware-backed mTLS certificates on cluster mesh."));
        assert!(proposals.contains("- Rotate device bearer tokens every 30 days."));
        assert!(proposals.contains("- Log every revoked token event durably."));
        assert!(proposals.contains("- Optional encrypted remote snapshot export."));
        assert!(proposals.contains("- Allow opt-in unauthenticated LAN preview mode."));

        // D. Genuine idempotency MUST still hold: re-proposing Card 1 (exact same title/section)
        //    or Card 5 (exact same conflict instruction) updates in-place instead of duplicating.
        let r1_dup: Value = serde_json::from_str(
            &execute_manage_product_spec(
                &runtime,
                "project_manager:anvil-enterprise",
                &pid,
                json!({
                    "action": "propose_amendment",
                    "title": "Clarify Section 3 Authentication & Security Architecture: require WebAuthn passkeys",
                    "section_heading": "## 3. Product Invariants & Non-Negotiables",
                    "mode": "append_section",
                    "rationale": "Enforce phishing-resistant login (rev 2)",
                    "proposed_markdown": "- Require WebAuthn passkeys for remote devices (rev 2)."
                }),
            )
            .await
            .expect("idempotent retry card 1"),
        )
        .unwrap();
        assert_eq!(r1_dup["prompt_id"].as_str().unwrap(), ids[0]);

        let r5_dup: Value = serde_json::from_str(
            &execute_manage_product_spec(
                &runtime,
                "project_manager:anvil-enterprise",
                &pid,
                json!({
                    "action": "propose_conflict",
                    "title": "Conflict with Boundaries & Non-Goals",
                    "section_heading": "## 4. Boundaries & Non-Goals",
                    "mode": "append_section",
                    "conflicting_instruction": "Upload workspace snapshots to third-party cloud",
                    "rationale": "Updated conflict rationale",
                    "proposed_markdown": "- Optional encrypted remote snapshot export (rev 2)."
                }),
            )
            .await
            .expect("idempotent retry conflict card 5"),
        )
        .unwrap();
        assert_eq!(r5_dup["prompt_id"].as_str().unwrap(), ids[4]);
        assert_eq!(
            list_open_product_spec_change_cards(&runtime, "anvil-enterprise")
                .unwrap()
                .len(),
            6,
            "idempotent retries must not inflate open card count"
        );

        // E. Resolve Card 1 (Approve) and Card 3 (Reject) independently; 4 sibling cards remain intact!
        let app1 = resolve_product_spec_change(
            &runtime,
            ResolveProductSpecChangeRequestDto {
                project_id: "anvil-enterprise".into(),
                prompt_id: ids[0].clone(),
                action: ProductSpecChangeResolutionAction::Approve,
                edited_markdown: None,
                edited_section_heading: None,
                edited_mode: None,
                note: None,
            },
            true,
        )
        .await
        .unwrap();
        assert!(app1.applied);
        assert_eq!(app1.pending_changes.len(), 5);

        let rej3 = resolve_product_spec_change(
            &runtime,
            ResolveProductSpecChangeRequestDto {
                project_id: "anvil-enterprise".into(),
                prompt_id: ids[2].clone(),
                action: ProductSpecChangeResolutionAction::Reject,
                edited_markdown: None,
                edited_section_heading: None,
                edited_mode: None,
                note: Some("Keep current TTL".into()),
            },
            true,
        )
        .await
        .unwrap();
        assert!(!rej3.applied);
        assert_eq!(rej3.pending_changes.len(), 4);

        let remaining_ids: HashSet<String> = rej3
            .pending_changes
            .iter()
            .map(|c| c.prompt_id.clone())
            .collect();
        assert!(remaining_ids.contains(&ids[1]));
        assert!(remaining_ids.contains(&ids[3]));
        assert!(remaining_ids.contains(&ids[4]));
        assert!(remaining_ids.contains(&ids[5]));

        let final_disk = std::fs::read_to_string(repo.join("docs/PRODUCT_SPEC.md")).unwrap();
        assert!(final_disk.contains("Require WebAuthn passkeys for remote devices (rev 2)."));
        assert!(!final_disk.contains("Rotate device bearer tokens every 30 days."));

        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn wi68_t04_self_update_and_rollback_refuse_completion_on_checkpoint_or_abort_failure_or_stubborn_busy()
    {
        use anvil_projects::{HarnessKind, LeaseAccess, NewWorkItem, StackLease, TrackedThread, WorkerId, WorkspaceBinding};
        use anvil_workers::ports::WorkerHarnessAdapter;
        use anvil_workers::{
            BuilderLaunchScope, BuilderUserInputResolution, CanonicalThreadEvent, DispatchMode,
            ExternalSessionSummary, HarnessCapabilities, RawHarnessEmit, Result as WorkerResult,
            ThreadSnapshot, WorkerError, WorkspaceCheckResult, WorkspaceEvidence,
        };
        use std::sync::atomic::{AtomicBool, Ordering};
        use tokio::sync::broadcast;

        struct T04MockAdapter {
            worker_id: WorkerId,
            project_id: ProjectId,
            thread_id: String,
            is_busy: AtomicBool,
            fail_abort: AtomicBool,
            stay_busy_after_abort: AtomicBool,
            ev_tx: broadcast::Sender<CanonicalThreadEvent>,
            raw_tx: broadcast::Sender<RawHarnessEmit>,
        }

        #[async_trait::async_trait]
        impl WorkerHarnessAdapter for T04MockAdapter {
            fn worker_id(&self) -> &WorkerId {
                &self.worker_id
            }
            fn harness_kind(&self) -> HarnessKind {
                HarnessKind::Codex
            }
            fn capabilities(&self) -> HarnessCapabilities {
                HarnessCapabilities {
                    harness_kind: HarnessKind::Codex,
                    transport: "test".into(),
                    contract_injection: "test".into(),
                    native_follow_up_queue: false,
                    supports_mid_turn_steer: true,
                    native_plan_stream: false,
                    side_thread_strategy: "mock".into(),
                    default_model: "gpt-5".into(),
                    persist_external_sessions: None,
                }
            }
            fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent> {
                self.ev_tx.subscribe()
            }
            fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit> {
                self.raw_tx.subscribe()
            }
            async fn verify_workspace(&self, _: &str) -> WorkerResult<WorkspaceCheckResult> {
                Ok(WorkspaceCheckResult {
                    exists: true,
                    is_git_repo: true,
                    default_branch: Some("master".into()),
                    git_remote: None,
                })
            }
            async fn inspect_workspace_diff(&self, path: &str) -> WorkerResult<WorkspaceEvidence> {
                Ok(WorkspaceEvidence {
                    workspace_path: path.into(),
                    exists: true,
                    is_git_repo: true,
                    branch: Some("master".into()),
                    head_commit: None,
                    status_short: String::new(),
                    diff_stat: String::new(),
                    changed_files: Vec::new(),
                    recent_commits: Vec::new(),
                    worktrees: Vec::new(),
                })
            }
            async fn init_git_workspace(&self, path: &str) -> WorkerResult<WorkspaceBinding> {
                Ok(WorkspaceBinding::local(path))
            }
            async fn sync_stack_contract(&self, _: &ProjectId, _: &str) -> WorkerResult<()> {
                Ok(())
            }
            async fn configure_launch_scope(
                &self,
                _: &ProjectId,
                _: BuilderLaunchScope,
            ) -> WorkerResult<()> {
                Ok(())
            }
            async fn consult_side_thread(
                &self,
                _: &WorkspaceBinding,
                _: &str,
                _: &str,
            ) -> WorkerResult<String> {
                Ok(String::new())
            }
            async fn discover_external_sessions(
                &self,
                _: &ProjectId,
                _: &WorkspaceBinding,
                _: usize,
            ) -> WorkerResult<Vec<ExternalSessionSummary>> {
                Ok(vec![])
            }
            async fn ensure_managed_thread(
                &self,
                pid: &ProjectId,
                _: &WorkspaceBinding,
                model: &str,
            ) -> WorkerResult<TrackedThread> {
                Ok(TrackedThread::new_managed(
                    &self.thread_id,
                    pid.clone(),
                    self.worker_id.clone(),
                    HarnessKind::Codex,
                    "sess-t04",
                    model,
                ))
            }
            async fn dispatch(
                &self,
                _: &ProjectId,
                _: DispatchMode,
                _: &str,
            ) -> WorkerResult<String> {
                Ok("ok".into())
            }
            async fn respond_to_user_input(
                &self,
                _: &ProjectId,
                _: &str,
                _: BuilderUserInputResolution,
            ) -> WorkerResult<()> {
                Ok(())
            }
            async fn abort(&self, _: &ProjectId) -> WorkerResult<()> {
                if self.fail_abort.load(Ordering::SeqCst) {
                    return Err(WorkerError::Process("simulated abort failure".into()));
                }
                if !self.stay_busy_after_abort.load(Ordering::SeqCst) {
                    self.is_busy.store(false, Ordering::SeqCst);
                }
                Ok(())
            }
            async fn clear_queue(&self, _: &ProjectId) -> WorkerResult<()> {
                Ok(())
            }
            async fn thread_snapshot(&self, pid: &ProjectId) -> WorkerResult<Option<ThreadSnapshot>> {
                if pid != &self.project_id {
                    return Ok(None);
                }
                Ok(Some(ThreadSnapshot {
                    worker_id: self.worker_id.clone(),
                    project_id: self.project_id.clone(),
                    harness_kind: HarnessKind::Codex,
                    thread_id: self.thread_id.clone(),
                    model: "gpt-5".into(),
                    requested_model: None,
                    effective_permissions: None,
                    session_ref: "sess-t04".into(),
                    is_busy: self.is_busy.load(Ordering::SeqCst),
                    active_tool: Some("edit_file".into()),
                    active_turn_id: None,
                    pending_steering: 0,
                    pending_follow_up: 0,
                    tool_calls_since_start: 1,
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_input_tokens: 0,
                    rolling_summary: String::new(),
                    last_reasoning_summary: None,
                    last_assistant_text: Some("working".into()),
                    provider_backoff: None,
                    paired_state: None,
                    updated_at: Utc::now(),
                }))
            }
            async fn list_active_snapshots(&self) -> Vec<ThreadSnapshot> {
                self.thread_snapshot(&self.project_id)
                    .await
                    .ok()
                    .flatten()
                    .into_iter()
                    .collect()
            }
            async fn take_delta_since_last_check(
                &self,
                _: &ProjectId,
            ) -> WorkerResult<Option<(String, ThreadSnapshot)>> {
                Ok(None)
            }
            async fn shutdown_project(&self, pid: &ProjectId) -> WorkerResult<()> {
                self.abort(pid).await
            }
        }

        let tmp = std::env::temp_dir().join(format!("anvil-wi68-t04-{}", Uuid::new_v4().simple()));
        let self_repo = tmp.join("self-repo");
        let busy_git_repo = tmp.join("busy-git-repo");
        let busy_non_git = tmp.join("busy-non-git");
        std::fs::create_dir_all(self_repo.join("scripts")).unwrap();
        std::fs::create_dir_all(&busy_git_repo).unwrap();
        std::fs::create_dir_all(&busy_non_git).unwrap();

        // Initialize real clean git repos on branch `master`.
        for r in [&self_repo, &busy_git_repo] {
            assert!(
                std::process::Command::new("git")
                    .args(["init", "-b", "master"])
                    .current_dir(r)
                    .status()
                    .unwrap()
                    .success()
            );
            let _ = std::process::Command::new("git")
                .args(["config", "user.email", "test@anvil.local"])
                .current_dir(r)
                .status();
            let _ = std::process::Command::new("git")
                .args(["config", "user.name", "Test"])
                .current_dir(r)
                .status();
        }
        let swap_marker = tmp.join("swap_invoked.marker");
        let refresh_script = self_repo.join("scripts/refresh-prod.sh");
        std::fs::write(
            &refresh_script,
            format!(
                "#!/usr/bin/env sh\ntouch {:?}\necho scheduled\n",
                swap_marker.to_string_lossy()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&refresh_script).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&refresh_script, perms).unwrap();
        }
        std::fs::write(self_repo.join("README.md"), "self repo\n").unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["add", "-A"])
                .current_dir(&self_repo)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            std::process::Command::new("git")
                .args(["commit", "-m", "init"])
                .current_dir(&self_repo)
                .status()
                .unwrap()
                .success()
        );
        std::fs::write(busy_git_repo.join("lib.rs"), "pub fn ok() {}\n").unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["add", "-A"])
                .current_dir(&busy_git_repo)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            std::process::Command::new("git")
                .args(["commit", "-m", "init"])
                .current_dir(&busy_git_repo)
                .status()
                .unwrap()
                .success()
        );

        let runtime = AnvilRuntime::start(crate::AnvilRuntimeConfig {
            data_dir: Some(tmp.join("data")),
            enable_live_llm: false,
            ..Default::default()
        })
        .await
        .unwrap();

        let self_pid = ProjectId::new("anvil-agents");
        runtime
            .registry()
            .register_project(Project::new(self_pid.clone(), "Anvil Agents"))
            .await
            .unwrap();
        runtime
            .registry()
            .bind_workspace(
                &self_pid,
                WorkspaceBinding::local(self_repo.to_string_lossy().to_string()),
            )
            .await
            .unwrap();

        let busy_pid = ProjectId::new("sibling-busy");
        runtime
            .registry()
            .register_project(Project::new(busy_pid.clone(), "Sibling Busy"))
            .await
            .unwrap();
        runtime
            .registry()
            .bind_workspace(
                &busy_pid,
                WorkspaceBinding::local(busy_git_repo.to_string_lossy().to_string()),
            )
            .await
            .unwrap();
        let wi = runtime
            .registry()
            .enqueue(&busy_pid, NewWorkItem::new("Busy task", "Keep safe"))
            .await
            .unwrap();
        let lease = StackLease::new(
            "lease-t04",
            busy_pid.clone(),
            "thr-t04",
            WorkerId::local(),
            HarnessKind::Codex,
            1,
            vec![wi.id.clone()],
        )
        .with_access(LeaseAccess::ReadWrite);
        runtime.registry().upsert_lease(lease).await.unwrap();

        let (ev_tx, _) = broadcast::channel(8);
        let (raw_tx, _) = broadcast::channel(8);
        let adapter = Arc::new(T04MockAdapter {
            worker_id: WorkerId::local(),
            project_id: busy_pid.clone(),
            thread_id: "thr-t04".into(),
            is_busy: AtomicBool::new(true),
            fail_abort: AtomicBool::new(false),
            stay_busy_after_abort: AtomicBool::new(false),
            ev_tx,
            raw_tx,
        });
        runtime.workers().register(adapter.clone()).await;

        let cfg = json!({
            "skip_build_for_test": true,
            "interrupt_teardown_timeout_secs": 1,
            "drain_poll_interval_ms": 25
        });

        let run_case = |action: &'static str| {
            let rt = runtime.clone();
            let pid = self_pid.clone();
            let cfg_c = cfg.clone();
            async move {
                let raw = execute_self_update_from_source(
                    &rt,
                    "project_manager:anvil-agents",
                    &pid,
                    &cfg_c,
                    json!({
                        "action": action,
                        "force_rebuild": true,
                        "notify_active_builders": false,
                        "drain_timeout_secs": 0,
                        "interrupt_if_safe": true,
                        "reason": format!("T04 {action}")
                    }),
                )
                .await
                .expect("tool should return structured JSON refusal");
                serde_json::from_str::<Value>(&raw).expect("valid json")
            }
        };

        // Failure mode 1: checkpoint write failure.
        runtime.set_test_fail_checkpoint_capture(Some("simulated checkpoint store failure"));
        for action in ["update", "rollback"] {
            let res = run_case(action).await;
            assert_eq!(res["ok"], json!(false), "T04 checkpoint write failure ({action}): {res}");
            assert_eq!(res["status"], json!("interrupt_failed"));
            assert!(!swap_marker.exists(), "T04 must NEVER schedule swap on checkpoint write failure");
            assert!(runtime.attached_tools().peek_pending_self_update().is_none());
            assert!(!runtime.workers().is_draining_for_update(), "drain guard must release after failure");
        }
        runtime.set_test_fail_checkpoint_capture(None);

        // Failure mode 2: `workspace_available = false` (non-git workspace).
        runtime
            .registry()
            .bind_workspace(
                &busy_pid,
                WorkspaceBinding::local(busy_non_git.to_string_lossy().to_string()),
            )
            .await
            .unwrap();
        for action in ["update", "rollback"] {
            let res = run_case(action).await;
            assert_eq!(res["ok"], json!(false), "T04 workspace_available=false ({action}): {res}");
            assert_eq!(res["status"], json!("interrupt_failed"));
            assert!(!swap_marker.exists(), "T04 must NEVER schedule swap when workspace_available=false");
            assert!(runtime.attached_tools().peek_pending_self_update().is_none());
            assert!(!runtime.workers().is_draining_for_update());
        }
        // Restore valid git workspace.
        runtime
            .registry()
            .bind_workspace(
                &busy_pid,
                WorkspaceBinding::local(busy_git_repo.to_string_lossy().to_string()),
            )
            .await
            .unwrap();

        // Failure mode 3: worker abort failure.
        adapter.fail_abort.store(true, Ordering::SeqCst);
        for action in ["update", "rollback"] {
            let res = run_case(action).await;
            assert_eq!(res["ok"], json!(false), "T04 abort failure ({action}): {res}");
            assert_eq!(res["status"], json!("interrupt_failed"));
            assert!(!swap_marker.exists(), "T04 must NEVER schedule swap on abort failure");
            assert!(runtime.attached_tools().peek_pending_self_update().is_none());
            assert!(!runtime.workers().is_draining_for_update());
        }
        adapter.fail_abort.store(false, Ordering::SeqCst);

        // Failure mode 4: permanently busy adapter (abort returns Ok(()) but adapter stays busy).
        adapter.stay_busy_after_abort.store(true, Ordering::SeqCst);
        for action in ["update", "rollback"] {
            let res = run_case(action).await;
            assert_eq!(res["ok"], json!(false), "T04 permanently busy ({action}): {res}");
            assert_eq!(res["status"], json!("interrupt_failed"));
            assert!(!swap_marker.exists(), "T04 must NEVER schedule swap while adapter stays busy");
            assert!(runtime.attached_tools().peek_pending_self_update().is_none());
            assert!(!runtime.workers().is_draining_for_update());
        }
        adapter.stay_busy_after_abort.store(false, Ordering::SeqCst);

        // Also verify admitted non-builder workload (e.g. OpsCode) prevents Ready until it completes!
        adapter.is_busy.store(false, Ordering::SeqCst);
        let ops_guard = runtime
            .workers()
            .try_admit_local_workload(anvil_workers::AdmittedWorkloadCategory::OpsCode)
            .unwrap();
        let drain_while_ops = coordinate_cooperative_drain(
            &runtime,
            "test-head",
            "ops in flight",
            false,
            0,
            false,
        )
        .await;
        assert!(
            matches!(
                drain_while_ops,
                CooperativeDrainOutcome::DeferredBusy {
                    in_flight_workloads: 1,
                    ..
                }
            ),
            "M2: live admitted workload must block self-update drain from returning Ready"
        );
        drop(ops_guard);

        // Positive path: valid git workspace + clean abort -> Ready with validated checkpoint!
        adapter.is_busy.store(true, Ordering::SeqCst);
        let ready = coordinate_cooperative_drain(&runtime, "test-head", "clean test", false, 0, true)
            .await;
        match ready {
            CooperativeDrainOutcome::Ready {
                interrupted_checkpoints,
            } => {
                assert_eq!(interrupted_checkpoints.len(), 1);
                assert!(interrupted_checkpoints[0].interrupted);
                assert!(interrupted_checkpoints[0].checkpoint_id.is_some());
            }
            other => panic!("expected Ready after clean validated checkpoint & confirmed abort, got {other:?}"),
        }

        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn wi68_t13_rebusied_builder_after_settling_is_included_and_new_dni_veto_is_honored() {
        use anvil_projects::{HarnessKind, TrackedThread, WorkerId, WorkspaceBinding};
        use anvil_workers::ports::WorkerHarnessAdapter;
        use anvil_workers::{
            BuilderLaunchScope, BuilderUserInputResolution, CanonicalThreadEvent, DispatchMode,
            ExternalSessionSummary, HarnessCapabilities, RawHarnessEmit, Result as WorkerResult,
            ThreadSnapshot, WorkspaceCheckResult, WorkspaceEvidence,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::sync::broadcast;

        /// Tick 1: Builder A settled (`is_busy=false`), Builder B busy (`is_busy=true`).
        /// Tick 2+: Builder A becomes busy AGAIN with `DO NOT INTERRUPT: committing migration`!
        struct RebusyingAdapter {
            worker_id: WorkerId,
            pid_a: ProjectId,
            pid_b: ProjectId,
            polls: AtomicUsize,
            ev_tx: broadcast::Sender<CanonicalThreadEvent>,
            raw_tx: broadcast::Sender<RawHarnessEmit>,
        }

        #[async_trait::async_trait]
        impl WorkerHarnessAdapter for RebusyingAdapter {
            fn worker_id(&self) -> &WorkerId {
                &self.worker_id
            }
            fn harness_kind(&self) -> HarnessKind {
                HarnessKind::Codex
            }
            fn capabilities(&self) -> HarnessCapabilities {
                HarnessCapabilities {
                    harness_kind: HarnessKind::Codex,
                    transport: "test".into(),
                    contract_injection: "test".into(),
                    native_follow_up_queue: false,
                    supports_mid_turn_steer: true,
                    native_plan_stream: false,
                    side_thread_strategy: "mock".into(),
                    default_model: "gpt-5".into(),
                    persist_external_sessions: None,
                }
            }
            fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent> {
                self.ev_tx.subscribe()
            }
            fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit> {
                self.raw_tx.subscribe()
            }
            async fn verify_workspace(&self, _: &str) -> WorkerResult<WorkspaceCheckResult> {
                unimplemented!()
            }
            async fn inspect_workspace_diff(&self, _: &str) -> WorkerResult<WorkspaceEvidence> {
                unimplemented!()
            }
            async fn init_git_workspace(&self, path: &str) -> WorkerResult<WorkspaceBinding> {
                Ok(WorkspaceBinding::local(path))
            }
            async fn sync_stack_contract(&self, _: &ProjectId, _: &str) -> WorkerResult<()> {
                Ok(())
            }
            async fn configure_launch_scope(
                &self,
                _: &ProjectId,
                _: BuilderLaunchScope,
            ) -> WorkerResult<()> {
                Ok(())
            }
            async fn consult_side_thread(
                &self,
                _: &WorkspaceBinding,
                _: &str,
                _: &str,
            ) -> WorkerResult<String> {
                Ok(String::new())
            }
            async fn discover_external_sessions(
                &self,
                _: &ProjectId,
                _: &WorkspaceBinding,
                _: usize,
            ) -> WorkerResult<Vec<ExternalSessionSummary>> {
                Ok(vec![])
            }
            async fn ensure_managed_thread(
                &self,
                pid: &ProjectId,
                _: &WorkspaceBinding,
                model: &str,
            ) -> WorkerResult<TrackedThread> {
                Ok(TrackedThread::new_managed(
                    "thr",
                    pid.clone(),
                    self.worker_id.clone(),
                    HarnessKind::Codex,
                    "sess",
                    model,
                ))
            }
            async fn dispatch(
                &self,
                _: &ProjectId,
                _: DispatchMode,
                _: &str,
            ) -> WorkerResult<String> {
                Ok("ok".into())
            }
            async fn respond_to_user_input(
                &self,
                _: &ProjectId,
                _: &str,
                _: BuilderUserInputResolution,
            ) -> WorkerResult<()> {
                Ok(())
            }
            async fn abort(&self, _: &ProjectId) -> WorkerResult<()> {
                Ok(())
            }
            async fn clear_queue(&self, _: &ProjectId) -> WorkerResult<()> {
                Ok(())
            }
            async fn thread_snapshot(&self, _: &ProjectId) -> WorkerResult<Option<ThreadSnapshot>> {
                Ok(None)
            }
            async fn list_active_snapshots(&self) -> Vec<ThreadSnapshot> {
                let tick = self.polls.fetch_add(1, Ordering::SeqCst);
                let (a_busy, a_text) = match tick {
                    // Initial inspect: both A and B busy.
                    0 => (true, Some("initial work A".to_string())),
                    // Poll 1: A settled, B still busy!
                    1 => (false, Some("done step 1".to_string())),
                    // Poll 2+: A became busy AGAIN with a fresh DO NOT INTERRUPT veto!
                    _ => (
                        true,
                        Some("DO NOT INTERRUPT: applying atomic schema migration".to_string()),
                    ),
                };
                vec![
                    ThreadSnapshot {
                        worker_id: self.worker_id.clone(),
                        project_id: self.pid_a.clone(),
                        harness_kind: HarnessKind::Codex,
                        thread_id: "thr-a".into(),
                        model: "gpt-5".into(),
                        requested_model: None,
                        effective_permissions: None,
                        session_ref: "sess-a".into(),
                        is_busy: a_busy,
                        active_tool: a_busy.then(|| "run_command".into()),
                        active_turn_id: None,
                        pending_steering: 0,
                        pending_follow_up: 0,
                        tool_calls_since_start: 1,
                        input_tokens: 0,
                        output_tokens: 0,
                        cached_input_tokens: 0,
                        rolling_summary: String::new(),
                        last_reasoning_summary: None,
                        last_assistant_text: a_text,
                        provider_backoff: None,
                        paired_state: None,
                        updated_at: Utc::now(),
                    },
                    ThreadSnapshot {
                        worker_id: self.worker_id.clone(),
                        project_id: self.pid_b.clone(),
                        harness_kind: HarnessKind::Codex,
                        thread_id: "thr-b".into(),
                        model: "gpt-5".into(),
                        requested_model: None,
                        effective_permissions: None,
                        session_ref: "sess-b".into(),
                        is_busy: true,
                        active_tool: Some("bash".into()),
                        active_turn_id: None,
                        pending_steering: 0,
                        pending_follow_up: 0,
                        tool_calls_since_start: 1,
                        input_tokens: 0,
                        output_tokens: 0,
                        cached_input_tokens: 0,
                        rolling_summary: String::new(),
                        last_reasoning_summary: None,
                        last_assistant_text: Some("working B".into()),
                        provider_backoff: None,
                        paired_state: None,
                        updated_at: Utc::now(),
                    },
                ]
            }
            async fn take_delta_since_last_check(
                &self,
                _: &ProjectId,
            ) -> WorkerResult<Option<(String, ThreadSnapshot)>> {
                Ok(None)
            }
            async fn shutdown_project(&self, _: &ProjectId) -> WorkerResult<()> {
                Ok(())
            }
        }

        let runtime = AnvilRuntime::start(crate::AnvilRuntimeConfig {
            enable_live_llm: false,
            ..Default::default()
        })
        .await
        .unwrap();

        let pid_a = ProjectId::new("proj-a");
        let pid_b = ProjectId::new("proj-b");
        runtime
            .registry()
            .register_project(Project::new(pid_a.clone(), "Proj A"))
            .await
            .unwrap();
        runtime
            .registry()
            .register_project(Project::new(pid_b.clone(), "Proj B"))
            .await
            .unwrap();

        let (ev_tx, _) = broadcast::channel(8);
        let (raw_tx, _) = broadcast::channel(8);
        runtime
            .workers()
            .register(Arc::new(RebusyingAdapter {
                worker_id: WorkerId::local(),
                pid_a: pid_a.clone(),
                pid_b: pid_b.clone(),
                polls: AtomicUsize::new(0),
                ev_tx,
                raw_tx,
            }))
            .await;

        let outcome = coordinate_cooperative_drain_with_options(
            &runtime,
            "head-t13",
            "T13 rebusied check",
            false,
            2,
            true, // Even with interrupt_if_safe=true, A's new DNI veto MUST defer!
            1,
            Duration::from_millis(30),
        )
        .await;

        match outcome {
            CooperativeDrainOutcome::DeferredBusy {
                remaining,
                settled,
                ..
            } => {
                assert!(
                    !settled.contains(&"proj-a".to_string()),
                    "T13: re-busied proj-a must NOT be reported settled; settled={settled:?}"
                );
                let builder_a = remaining
                    .iter()
                    .find(|b| b.project_id == pid_a && b.thread_id == "thr-a")
                    .expect("T13: final remaining busy builders MUST re-include re-busied builder A");
                assert!(
                    builder_a
                        .do_not_interrupt_reason
                        .as_deref()
                        .unwrap_or("")
                        .contains("atomic schema migration"),
                    "T13: builder A's new DO NOT INTERRUPT veto must be preserved, got {:?}",
                    builder_a.do_not_interrupt_reason
                );
                assert!(
                    remaining.iter().any(|b| b.project_id == pid_b),
                    "T13: builder B must also remain in busy builders"
                );
            }
            other => panic!("T13: expected DeferredBusy honoring re-busied A's DNI veto, got {other:?}"),
        }

        runtime.shutdown().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn wi94_detached_attached_command_survives_return_and_completes() {
        let tmp = std::env::temp_dir().join(format!(
            "anvil-wi94-detached-{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let runtime = AnvilRuntime::start(AnvilRuntimeConfig {
            data_dir: Some(tmp.join("data")),
            enable_live_llm: false,
            ..Default::default()
        })
        .await
        .expect("start runtime");

        let scratch = resolve_control_plane_scratch_dir(&runtime).unwrap();
        let marker = scratch.join(format!("detached-ok-{}.txt", Uuid::new_v4().simple()));
        let res_str = execute_attached_command_tool(
            &runtime,
            None,
            "detached_marker",
            "sh",
            &[
                "-c".to_string(),
                format!(
                    "sleep 0.15 && printf 'ALIVE' > '{}'",
                    marker.to_string_lossy()
                ),
            ],
            None,
            10,
            true,
            json!({}),
        )
        .await
        .expect("detached command spawn must succeed");
        let parsed: Value = serde_json::from_str(&res_str).unwrap();
        assert_eq!(parsed["ok"], true);
        assert_eq!(parsed["detached"], true);
        assert!(parsed["pid"].as_u64().is_some());

        // If `configure_process_group` had left `kill_on_drop(true)`, the detached child would
        // have been SIGKILLed immediately on return and never written the marker file.
        let mut content = None;
        for _ in 0..60 {
            if let Ok(raw) = std::fs::read_to_string(&marker)
                && raw == "ALIVE"
            {
                content = Some(raw);
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(
            content.as_deref(),
            Some("ALIVE"),
            "detached attached command must survive Child drop and complete"
        );

        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn wi94_attached_command_timeout_signal_and_bounded_head_tail_output() {
        let tmp = std::env::temp_dir().join(format!(
            "anvil-wi94-attached-cmd-{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let runtime = AnvilRuntime::start(AnvilRuntimeConfig {
            data_dir: Some(tmp.join("data")),
            enable_live_llm: false,
            ..Default::default()
        })
        .await
        .expect("start runtime");

        // 1. Unix signal termination surfaces explicit signal number & name in JSON payload.
        let sig_err = execute_attached_command_tool(
            &runtime,
            None,
            "sigkill_tool",
            "sh",
            &[
                "-c".to_string(),
                "echo stderr-before-kill >&2; kill -KILL $$".to_string(),
            ],
            None,
            10,
            false,
            json!({}),
        )
        .await
        .expect_err("SIGKILLed tool must return Err");
        let sig_json: Value = serde_json::from_str(&sig_err).expect("valid JSON error payload");
        assert_eq!(sig_json["ok"], false);
        assert!(sig_json["exit_code"].is_null());
        assert_eq!(sig_json["signal"], 9);
        assert_eq!(sig_json["signal_name"], "SIGKILL");
        assert!(
            sig_json["exit_status"]
                .as_str()
                .unwrap_or("")
                .contains("SIGKILL")
        );
        assert!(
            sig_json["output"]
                .as_str()
                .unwrap_or("")
                .contains("stderr-before-kill")
        );

        // 2. Large concurrent stdout + stderr drains without deadlock and preserves head + tail.
        let noisy_res = execute_attached_command_tool(
            &runtime,
            None,
            "noisy_tool",
            "python3",
            &[
                "-c".to_string(),
                "import sys\n\
                 sys.stdout.write('HEAD_MARK\\n' + ('a' * 300000) + '\\nTAIL_MARK\\n')\n\
                 sys.stderr.write('ERR_HEAD\\n' + ('b' * 300000) + '\\nERR_TAIL\\n')\n"
                    .to_string(),
            ],
            None,
            15,
            false,
            json!({}),
        )
        .await
        .expect("noisy command should succeed without deadlock");
        let noisy_json: Value = serde_json::from_str(&noisy_res).unwrap();
        let output = noisy_json["output"].as_str().unwrap_or("");
        assert!(output.contains("HEAD_MARK"), "must preserve head output");
        assert!(output.contains("ERR_TAIL"), "must preserve tail stderr");

        // 3. Timeout reaps setsid() escaped descendants and preserves partial stderr diagnostics.
        #[cfg(target_os = "linux")]
        {
            let pid_file = tmp.join("setsid-grandchild.pid");
            let to_err = execute_attached_command_tool(
                &runtime,
                None,
                "hang_setsid",
                "python3",
                &[
                    "-c".to_string(),
                    format!(
                        "import subprocess, sys, time\n\
                         p = subprocess.Popen(['sleep', '120'], start_new_session=True)\n\
                         open({:?}, 'w').write(str(p.pid))\n\
                         print('partial-hang-diag', file=sys.stderr, flush=True)\n\
                         time.sleep(120)\n",
                        pid_file.to_string_lossy()
                    ),
                ],
                None,
                2,
                false,
                json!({}),
            )
            .await
            .expect_err("hanging command must time out");
            assert!(to_err.contains("timed out"), "got: {to_err}");
            assert!(
                to_err.contains("partial-hang-diag"),
                "timeout error must preserve partial stderr: {to_err}"
            );
            let gpid: u32 = std::fs::read_to_string(&pid_file)
                .expect("setsid grandchild pid file written")
                .trim()
                .parse()
                .unwrap();
            assert!(
                !anvil_cli_runtime::is_process_group_alive(gpid),
                "setsid grandchild {gpid} must be reaped on attached command timeout"
            );
        }

        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
