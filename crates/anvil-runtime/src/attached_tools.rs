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
    NodeBuildInfo, QuestionAnswerDto, QuestionOptionDto, QuestionPromptDto, QuestionPromptSource,
    QuestionPromptStatus, SettingActor, StructuredQuestionDto, UpsertEntityAttachedToolRequestDto,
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

use crate::event_log::DaemonStore;
use crate::runtime::AnvilRuntime;

pub const HANDLER_SELF_UPDATE_FROM_SOURCE: &str = "self_update_from_source";
pub const HANDLER_MANAGE_PRODUCT_SPEC: &str = "manage_product_spec";

const META_ENTITY_ATTACHED_TOOLS_JSON: &str = "entities:attached_tools_json";
const META_ENTITY_ATTACHED_TOOL_TOMBSTONES_JSON: &str = "entities:attached_tool_tombstones_json";
const META_SELF_UPDATE_PENDING_RECEIPT_JSON: &str = "self_update:pending_receipt_json";
const META_SELF_UPDATE_LAST_OUTCOME_JSON: &str = "self_update:last_outcome_json";
const META_PENDING_SPEC_AMENDMENTS_JSON: &str = "product_spec:pending_amendments_json";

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
4. **Propose new or refined core Spec sections (`action=\"propose_amendment\"`):** NEVER silently overwrite the core `docs/PRODUCT_SPEC.md`. When a project has no `docs/PRODUCT_SPEC.md` yet (or needs a core section added/updated), call `manage_product_spec(action=\"propose_amendment\", title=..., rationale=..., mode=..., section_heading=..., proposed_markdown=...)`. Anvil posts a 1-click Inbox approval card — when the operator clicks **Approve & write to docs/PRODUCT_SPEC.md**, Anvil automatically applies it to the repo file and updates active builder contracts.";

/// JSON Schema for the built-in `manage_product_spec` tool.
pub fn manage_product_spec_parameters_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "action": {
                "type": "string",
                "enum": ["read", "record_settled_decision", "propose_amendment"],
                "description": "'read' loads live docs/PRODUCT_SPEC.md (or starter template if missing); 'record_settled_decision' appends a verified answered Question Card decision to ## 6. Settled Product Decisions; 'propose_amendment' stages a core spec addition/edit in the Execution Inbox for 1-click operator approval."
            },
            "prompt_id": {
                "type": ["string", "null"],
                "description": "Required for action='record_settled_decision': the answered Question Card prompt_id (verified against DaemonStore)."
            },
            "title": {
                "type": ["string", "null"],
                "description": "Short decision or amendment title (e.g. 'Agent Key Lifetime' or 'Initial Product Spec')."
            },
            "decision": {
                "type": ["string", "null"],
                "description": "Required for action='record_settled_decision': concise summary of the operator's settled product decision."
            },
            "rationale": {
                "type": ["string", "null"],
                "description": "For action='propose_amendment': why this spec addition or update helps anchor future autonomous work."
            },
            "mode": {
                "type": ["string", "null"],
                "enum": ["append_section", "replace_full", null],
                "description": "For action='propose_amendment': 'append_section' (default, appends under section_heading) or 'replace_full' (initial spec draft or full replacement)."
            },
            "section_heading": {
                "type": ["string", "null"],
                "description": "Target Markdown heading for mode='append_section' (e.g. '## 3. Product Invariants & Non-Negotiables')."
            },
            "proposed_markdown": {
                "type": ["string", "null"],
                "description": "Required for action='propose_amendment': exact Markdown content to write upon operator approval."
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

/// Durable pending Product Spec amendment awaiting 1-click operator approval on a Question Card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingProductSpecAmendment {
    pub prompt_id: String,
    pub project_id: String,
    pub entity_id: String,
    pub title: String,
    pub rationale: String,
    /// `"append_section"` | `"replace_full"`
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section_heading: Option<String>,
    pub proposed_markdown: String,
    pub created_at: DateTime<Utc>,
}

/// Durable pending receipt persisted immediately before triggering a detached self-update restart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingSelfUpdateReceipt {
    pub update_id: String,
    pub entity_id: String,
    pub project_id: String,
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
}

impl EntityAttachedToolManager {
    pub fn new(store: Arc<DaemonStore>) -> Self {
        Self { store }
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

        let _g = store_lock().lock().unwrap_or_else(|e| e.into_inner());
        let mut map = self.load_tools_locked();
        let entry = map.entry(entity_id.clone()).or_default();
        entry.retain(|t| !t.tool_name.eq_ignore_ascii_case(&tool_name));
        entry.push(saved.clone());
        entry.sort_by(|a, b| a.tool_name.cmp(&b.tool_name));
        self.save_tools_locked(&map);

        // Clear any tombstone if the operator is re-attaching a previously deleted default tool.
        let mut tombs = self.load_tombstones_locked();
        if let Some(list) = tombs.get_mut(&entity_id) {
            list.retain(|n| !n.eq_ignore_ascii_case(&tool_name));
            if list.is_empty() {
                tombs.remove(&entity_id);
            }
            self.save_tombstones_locked(&tombs);
        }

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

        let _g = store_lock().lock().unwrap_or_else(|e| e.into_inner());
        let mut map = self.load_tools_locked();
        let mut removed = false;
        if let Some(list) = map.get_mut(&key) {
            let before = list.len();
            list.retain(|t| !t.tool_name.eq_ignore_ascii_case(&tname));
            removed = list.len() != before;
            if list.is_empty() {
                map.remove(&key);
            }
            if removed {
                self.save_tools_locked(&map);
            }
        }

        let is_default = default_attached_tools_for_entity(&key)
            .iter()
            .any(|d| d.tool_name.eq_ignore_ascii_case(&tname));
        if is_default {
            let mut tombs = self.load_tombstones_locked();
            let list = tombs.entry(key).or_default();
            if !list.iter().any(|n| n.eq_ignore_ascii_case(&tname)) {
                list.push(tname);
                self.save_tombstones_locked(&tombs);
                removed = true;
            }
        }

        Ok(removed)
    }

    pub fn save_pending_self_update(&self, receipt: &PendingSelfUpdateReceipt) {
        let _g = store_lock().lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(raw) = serde_json::to_string(receipt) {
            let _ = self
                .store
                .set_meta(META_SELF_UPDATE_PENDING_RECEIPT_JSON, &raw);
        }
    }

    pub fn take_pending_self_update(&self) -> Option<PendingSelfUpdateReceipt> {
        let _g = store_lock().lock().unwrap_or_else(|e| e.into_inner());
        let raw = self
            .store
            .get_meta(META_SELF_UPDATE_PENDING_RECEIPT_JSON)
            .ok()
            .flatten()?;
        if raw.trim().is_empty() {
            return None;
        }
        let _ = self
            .store
            .set_meta(META_SELF_UPDATE_PENDING_RECEIPT_JSON, "");
        serde_json::from_str::<PendingSelfUpdateReceipt>(&raw).ok()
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

    pub fn save_pending_spec_amendment(&self, proposal: PendingProductSpecAmendment) {
        let _g = store_lock().lock().unwrap_or_else(|e| e.into_inner());
        let mut map = self.load_pending_spec_amendments_locked();
        map.insert(proposal.prompt_id.clone(), proposal);
        self.save_pending_spec_amendments_locked(&map);
    }

    pub fn take_pending_spec_amendment(
        &self,
        prompt_id: &str,
    ) -> Option<PendingProductSpecAmendment> {
        let _g = store_lock().lock().unwrap_or_else(|e| e.into_inner());
        let mut map = self.load_pending_spec_amendments_locked();
        let found = map.remove(prompt_id.trim());
        if found.is_some() {
            self.save_pending_spec_amendments_locked(&map);
        }
        found
    }

    fn load_pending_spec_amendments_locked(
        &self,
    ) -> BTreeMap<String, PendingProductSpecAmendment> {
        self.store
            .get_meta(META_PENDING_SPEC_AMENDMENTS_JSON)
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    fn save_pending_spec_amendments_locked(
        &self,
        map: &BTreeMap<String, PendingProductSpecAmendment>,
    ) {
        if let Ok(raw) = serde_json::to_string(map) {
            let _ = self.store.set_meta(META_PENDING_SPEC_AMENDMENTS_JSON, &raw);
        }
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

    fn save_tools_locked(&self, map: &BTreeMap<String, Vec<EntityAttachedToolDto>>) {
        if let Ok(raw) = serde_json::to_string(map) {
            let _ = self.store.set_meta(META_ENTITY_ATTACHED_TOOLS_JSON, &raw);
        }
    }

    fn load_tombstones_locked(&self) -> BTreeMap<String, Vec<String>> {
        self.store
            .get_meta(META_ENTITY_ATTACHED_TOOL_TOMBSTONES_JSON)
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    fn save_tombstones_locked(&self, map: &BTreeMap<String, Vec<String>>) {
        if let Ok(raw) = serde_json::to_string(map) {
            let _ = self
                .store
                .set_meta(META_ENTITY_ATTACHED_TOOL_TOMBSTONES_JSON, &raw);
        }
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
    let Some(receipt) = runtime.attached_tools().take_pending_self_update() else {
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
            let spec = anvil_projects::resolve_project_product_spec(
                &project,
                runtime.registry().kb().as_ref(),
            )
            .await;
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
            if let Some(ref pid_str) = prompt.project_id
                && !pid_str.trim().is_empty()
                && !pid_str.trim().eq_ignore_ascii_case(project_id.as_str())
            {
                return Err(format!(
                    "SECURITY GUARD: prompt `{prompt_id}` belongs to project `{pid_str}`, not `{project_id}`"
                ));
            }

            let title = args["title"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(prompt.title.as_str());
            let decided_date = prompt
                .resolved_at
                .unwrap_or_else(Utc::now)
                .format("%Y-%m-%d")
                .to_string();

            let current = anvil_projects::resolve_project_product_spec(
                &project,
                runtime.registry().kb().as_ref(),
            )
            .await;
            let (updated_md, added) = anvil_projects::append_settled_decision_markdown(
                &current.content,
                &project.name,
                &project.summary,
                prompt_id,
                title,
                decision,
                &decided_date,
            );
            let saved = if added {
                let s = anvil_projects::write_project_product_spec(
                    &project,
                    runtime.registry().kb().as_ref(),
                    &updated_md,
                )
                .await?;
                anvil_project_manager::sync_all_projects_stack_contracts(
                    &runtime.registry(),
                    &runtime.workers(),
                )
                .await;
                s
            } else {
                current
            };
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
        "propose_amendment" => {
            let title = args["title"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "propose_amendment requires a non-empty `title`".to_string())?;
            let proposed_markdown = args["proposed_markdown"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    "propose_amendment requires non-empty `proposed_markdown`".to_string()
                })?;
            let mode = args["mode"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("append_section")
                .to_ascii_lowercase();
            if mode != "append_section" && mode != "replace_full" {
                return Err("mode must be 'append_section' or 'replace_full'".to_string());
            }
            let section_heading = args["section_heading"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let rationale = args["rationale"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Proposed spec anchor update for operator approval.")
                .to_string();

            let preview: String = proposed_markdown.chars().take(1_200).collect();
            let target_hint = section_heading
                .as_deref()
                .map(|h| format!(" under `{h}`"))
                .unwrap_or_default();
            let q = StructuredQuestionDto {
                id: "spec_amendment_decision".to_string(),
                header: Some("Product Spec Proposal".to_string()),
                question: format!(
                    "Approve writing this Product Spec update (`{mode}`{target_hint}) to `{}` for `{}`?\n\nRationale: {rationale}\n\n```markdown\n{preview}\n```",
                    anvil_projects::CANONICAL_PRODUCT_SPEC_REL_PATH,
                    project.name
                ),
                options: vec![
                    QuestionOptionDto {
                        label: "Approve & write to docs/PRODUCT_SPEC.md".to_string(),
                        description: Some(
                            "Apply this update directly to the repo's docs/PRODUCT_SPEC.md (and refresh active agents)."
                                .to_string(),
                        ),
                        recommended: true,
                    },
                    QuestionOptionDto {
                        label: "Reject (keep current spec)".to_string(),
                        description: Some("Leave docs/PRODUCT_SPEC.md unchanged.".to_string()),
                        recommended: false,
                    },
                ],
                multi_select: false,
                allow_other: true,
                is_secret: false,
            };

            let qp = runtime
                .create_operator_question_prompt(
                    QuestionPromptSource::AnvilAgent,
                    format!("Product Spec Proposal ({}): {title}", project.name),
                    Some(format!(
                        "Proposed `{mode}` update to `{}`{target_hint}: {rationale}",
                        anvil_projects::CANONICAL_PRODUCT_SPEC_REL_PATH
                    )),
                    Some(project_id.to_string()),
                    vec![q],
                )
                .map_err(|e| format!("failed to publish Product Spec proposal prompt: {e}"))?;

            runtime
                .attached_tools()
                .save_pending_spec_amendment(PendingProductSpecAmendment {
                    prompt_id: qp.prompt_id.clone(),
                    project_id: project_id.to_string(),
                    entity_id: entity_id.to_string(),
                    title: title.to_string(),
                    rationale,
                    mode,
                    section_heading,
                    proposed_markdown: proposed_markdown.to_string(),
                    created_at: Utc::now(),
                });

            let payload = json!({
                "ok": true,
                "action": "propose_amendment",
                "status": "awaiting_operator_approval",
                "prompt_id": qp.prompt_id,
                "target_path": anvil_projects::CANONICAL_PRODUCT_SPEC_REL_PATH,
                "message": "Published Product Spec amendment proposal to the Execution Inbox. Once the operator approves it, Anvil will automatically write it to docs/PRODUCT_SPEC.md and refresh active builder contracts."
            });
            Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()))
        }
        other => Err(format!(
            "unknown manage_product_spec action '{other}' (expected read|record_settled_decision|propose_amendment)"
        )),
    }
}

/// Hook called by `AnvilRuntime::answer_question_prompt` after the operator answers a Question Card.
///
/// If the answered prompt corresponds to a pending [`PendingProductSpecAmendment`] and the operator
/// approved it, applies the amendment directly to `<repo>/docs/PRODUCT_SPEC.md` (mirroring KB
/// `product-spec`) and refreshes active builder `stack-contract.md` files automatically.
pub async fn maybe_apply_approved_spec_amendment(
    runtime: &AnvilRuntime,
    prompt: &QuestionPromptDto,
    answers: &[QuestionAnswerDto],
) -> Option<String> {
    let proposal = runtime
        .attached_tools()
        .take_pending_spec_amendment(&prompt.prompt_id)?;

    let flat: Vec<String> = answers
        .iter()
        .flat_map(QuestionAnswerDto::flattened_values)
        .collect();
    let approved = flat.iter().any(|v| {
        let lower = v.trim().to_ascii_lowercase();
        lower.starts_with("approve") || lower.contains("write to docs/product_spec.md")
    });
    if !approved {
        info!(
            prompt_id = %prompt.prompt_id,
            project_id = %proposal.project_id,
            "operator rejected Product Spec amendment proposal"
        );
        return None;
    }

    let pid = ProjectId::new(&proposal.project_id);
    let Ok(Some(project)) = runtime.registry().get_project(&pid).await else {
        warn!(project_id = %proposal.project_id, "cannot apply approved Product Spec amendment: project missing");
        return None;
    };
    let current = anvil_projects::resolve_project_product_spec(
        &project,
        runtime.registry().kb().as_ref(),
    )
    .await;
    let next_md = anvil_projects::apply_approved_spec_amendment(
        &current.content,
        &project.name,
        &project.summary,
        &proposal.mode,
        proposal.section_heading.as_deref(),
        &proposal.proposed_markdown,
    );

    match anvil_projects::write_project_product_spec(
        &project,
        runtime.registry().kb().as_ref(),
        &next_md,
    )
    .await
    {
        Ok(saved) => {
            anvil_project_manager::sync_all_projects_stack_contracts(
                &runtime.registry(),
                &runtime.workers(),
            )
            .await;
            let dest = saved
                .relative_path
                .as_deref()
                .unwrap_or(anvil_projects::CANONICAL_PRODUCT_SPEC_REL_PATH);
            info!(
                prompt_id = %prompt.prompt_id,
                project_id = %proposal.project_id,
                path = %dest,
                "applied operator-approved Product Spec amendment"
            );
            Some(format!(
                "Applied approved Product Spec amendment `{}` to `{dest}`.",
                proposal.title
            ))
        }
        Err(err) => {
            warn!(
                prompt_id = %prompt.prompt_id,
                project_id = %proposal.project_id,
                error = %err,
                "failed to write approved Product Spec amendment"
            );
            None
        }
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
    notified: bool,
    do_not_interrupt_reason: Option<String>,
}

struct DrainGuard {
    runtime: AnvilRuntime,
    disarmed: bool,
}

impl DrainGuard {
    fn arm(runtime: AnvilRuntime) -> Self {
        runtime.workers().set_draining_for_update(true);
        Self {
            runtime,
            disarmed: false,
        }
    }

    fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for DrainGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            self.runtime.workers().set_draining_for_update(false);
        }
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
    let refresh_script = resolve_refresh_script(&repo_root, config)?;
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
            let delay_secs = args["delay_secs"]
                .as_u64()
                .unwrap_or(DEFAULT_DETACH_DELAY_SECS)
                .clamp(2, 30);
            let notify_active = args["notify_active_builders"].as_bool().unwrap_or(true);
            let drain_timeout = args["drain_timeout_secs"]
                .as_u64()
                .unwrap_or(DEFAULT_DRAIN_TIMEOUT_SECS)
                .min(MAX_DRAIN_TIMEOUT_SECS);
            let interrupt_if_safe = args["interrupt_if_safe"].as_bool().unwrap_or(false);

            let mut drain_guard = DrainGuard::arm(runtime.clone());
            let drain_res = coordinate_cooperative_drain(
                runtime,
                ".prev rollback",
                &reason,
                notify_active,
                drain_timeout,
                interrupt_if_safe,
            )
            .await;
            let interrupted_checkpoints = match drain_res {
                CooperativeDrainOutcome::Ready {
                    interrupted_checkpoints,
                } => interrupted_checkpoints,
                CooperativeDrainOutcome::DeferredBusy {
                    remaining,
                    settled,
                } => {
                    let payload = json!({
                        "ok": false,
                        "action": "rollback",
                        "status": "deferred_busy",
                        "settled_projects": settled,
                        "busy_builders": remaining.iter().map(busy_builder_json).collect::<Vec<_>>(),
                        "message": "Rollback deferred because active builder(s) have not reached a safe stopping point yet (or signaled DO NOT INTERRUPT)."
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
                let _ = runtime.attached_tools().take_pending_self_update();
                return Err(format!(
                    "detached rollback trigger failed (exit={:?}): {}",
                    out.exit_code, out.combined_output
                ));
            }
            // Keep drain gate armed until the detached unit stops this process in `delay_secs`.
            drain_guard.disarm();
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
                                "Studio WASM build failed (prod untouched, exit={:?}):\n{}",
                                wasm_out.exit_code, wasm_out.combined_output
                            ));
                        }
                        let ui_out =
                            run_command_with_timeout("npm", &["run", "build"], &ui_dir, 600)
                                .await?;
                        if !ui_out.success {
                            return Err(format!(
                                "Studio UI build failed (prod untouched, exit={:?}):\n{}",
                                ui_out.exit_code, ui_out.combined_output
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
                        "Release cargo build failed (prod untouched, exit={:?}):\n{}",
                        cargo_out.exit_code, cargo_out.combined_output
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
                        "Built anvil-agentd --version pre-flight failed (prod untouched): {}",
                        ver_out.combined_output
                    ));
                }
                build_log.push_str(&format!(
                    "Release binaries built & pre-flight verified: {}\n",
                    ver_out.combined_output.trim()
                ));
            }

            // Phase 2: Enter transient drain gate + cooperative stopping-point protocol.
            let mut drain_guard = DrainGuard::arm(runtime.clone());
            let drain_res = coordinate_cooperative_drain(
                runtime,
                &git_info.head_short,
                &reason,
                notify_active,
                drain_timeout,
                interrupt_if_safe,
            )
            .await;
            let interrupted_checkpoints = match drain_res {
                CooperativeDrainOutcome::Ready {
                    interrupted_checkpoints,
                } => interrupted_checkpoints,
                CooperativeDrainOutcome::DeferredBusy {
                    remaining,
                    settled,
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
                        "do_not_interrupt_count": dni_count,
                        "busy_builders": remaining.iter().map(busy_builder_json).collect::<Vec<_>>(),
                        "next_step": if dni_count > 0 {
                            "One or more active builders explicitly signaled DO NOT INTERRUPT (critical operation in progress). Wait for them to finish, then re-run `self_update_from_source(action=\"update\")` (the release build is already cached)."
                        } else {
                            "Active sibling builder(s) have not settled yet. Either wait and retry `self_update_from_source(action=\"update\")` via `schedule_task`, or pass `interrupt_if_safe=true` if their current work is safe to pause at the captured ExecutionCheckpoint and resume post-boot."
                        }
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
                let _ = runtime.attached_tools().take_pending_self_update();
                return Err(format!(
                    "detached prod refresh scheduling failed (exit={:?}):\n{}",
                    apply_out.exit_code, apply_out.combined_output
                ));
            }

            // Keep transient worker drain active during the short grace window until systemd stops us.
            drain_guard.disarm();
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

enum CooperativeDrainOutcome {
    Ready {
        interrupted_checkpoints: Vec<SelfUpdateInterruptedCheckpoint>,
    },
    DeferredBusy {
        remaining: Vec<BusyBuilderState>,
        settled: Vec<String>,
    },
}

async fn coordinate_cooperative_drain(
    runtime: &AnvilRuntime,
    target_label: &str,
    reason: &str,
    notify_active: bool,
    drain_timeout_secs: u64,
    interrupt_if_safe: bool,
) -> CooperativeDrainOutcome {
    let mut busy = inspect_busy_builders(runtime).await;
    if busy.is_empty() {
        return CooperativeDrainOutcome::Ready {
            interrupted_checkpoints: Vec::new(),
        };
    }

    if notify_active {
        let notice = build_stopping_point_steer_notice(target_label, reason);
        notify_and_checkpoint_builders(runtime, &mut busy, &notice).await;
    } else {
        capture_checkpoints_for_builders(runtime, &mut busy).await;
    }

    let (settled, mut remaining) =
        poll_builders_until_settled(runtime, &mut busy, drain_timeout_secs).await;

    if remaining.is_empty() {
        let cps = busy
            .into_iter()
            .filter(|b| b.checkpoint_id.is_some())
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

    // Never interrupt any builder that explicitly requested DO NOT INTERRUPT!
    let any_dni = remaining
        .iter()
        .any(|b| b.do_not_interrupt_reason.is_some());
    if !interrupt_if_safe || any_dni {
        return CooperativeDrainOutcome::DeferredBusy { remaining, settled };
    }

    // `interrupt_if_safe == true` and ZERO builders signaled DO NOT INTERRUPT:
    // ensure durable checkpoint exists, cleanly abort active turns, and wait briefly for idle.
    let mut interrupted_checkpoints = Vec::new();
    for b in &mut remaining {
        if b.checkpoint_id.is_none()
            && let Ok(cp) = runtime
                .capture_execution_checkpoint(
                    b.project_id.as_str(),
                    Some(b.thread_id.as_str()),
                    "pre_self_update_interrupt",
                )
                .await
        {
            b.checkpoint_id = Some(cp.checkpoint_id);
        }
        let _ = runtime
            .workers()
            .abort(&b.project_id, &b.worker_id, b.harness)
            .await;
        interrupted_checkpoints.push(SelfUpdateInterruptedCheckpoint {
            project_id: b.project_id.to_string(),
            thread_id: b.thread_id.clone(),
            harness: b.harness.as_str().to_string(),
            checkpoint_id: b.checkpoint_id.clone(),
            interrupted: true,
        });
    }

    // Give aborted processes up to 8s to finish teardown cleanly before swapping.
    let settle_deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < settle_deadline {
        let still_busy = runtime
            .workers()
            .list_local_active_snapshots()
            .await
            .into_iter()
            .any(|s| s.is_busy);
        if !still_busy {
            break;
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }

    CooperativeDrainOutcome::Ready {
        interrupted_checkpoints,
    }
}

async fn inspect_busy_builders(runtime: &AnvilRuntime) -> Vec<BusyBuilderState> {
    runtime
        .workers()
        .list_local_active_snapshots()
        .await
        .into_iter()
        .filter(|s| s.is_busy)
        .map(|s| BusyBuilderState {
            project_id: s.project_id,
            worker_id: s.worker_id,
            harness: s.harness_kind,
            thread_id: s.thread_id,
            model: s.model,
            active_tool: s.active_tool,
            baseline_assistant_text: s.last_assistant_text,
            checkpoint_id: None,
            notified: false,
            do_not_interrupt_reason: None,
        })
        .collect()
}

fn build_stopping_point_steer_notice(target_label: &str, reason: &str) -> String {
    format!(
        "[ANVIL SYSTEM NOTICE — COOPERATIVE DAEMON SELF-UPDATE ({target_label})]\n\
         Anvil Agents is preparing to apply a local self-update ({reason}).\n\
         - If you can safely pause and continue after a brief ~5-second restart, please wrap up at the nearest clean stopping point (leaving files in a clean state), summarize where you are stopping, and end your turn cleanly.\n\
         - If you are in the middle of a critical or uninterruptible operation (such as a live deploy, database migration, external state mutation, or atomic update that MUST NOT be interrupted), reply clearly starting with `DO NOT INTERRUPT: <brief reason>` and finish that critical step before ending your turn."
    )
}

async fn capture_checkpoints_for_builders(runtime: &AnvilRuntime, busy: &mut [BusyBuilderState]) {
    for b in busy.iter_mut() {
        if b.checkpoint_id.is_none()
            && let Ok(cp) = runtime
                .capture_execution_checkpoint(
                    b.project_id.as_str(),
                    Some(b.thread_id.as_str()),
                    "pre_self_update_stopping_point",
                )
                .await
        {
            b.checkpoint_id = Some(cp.checkpoint_id);
        }
    }
}

async fn notify_and_checkpoint_builders(
    runtime: &AnvilRuntime,
    busy: &mut [BusyBuilderState],
    notice: &str,
) {
    capture_checkpoints_for_builders(runtime, busy).await;
    for b in busy.iter_mut() {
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
    busy: &mut [BusyBuilderState],
    timeout_secs: u64,
) -> (Vec<String>, Vec<BusyBuilderState>) {
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let mut settled_set: HashSet<String> = HashSet::new();

    loop {
        let live = runtime.workers().list_local_active_snapshots().await;
        let live_by_key: HashMap<(String, String), anvil_workers::ThreadSnapshot> = live
            .into_iter()
            .map(|s| ((s.project_id.to_string(), s.thread_id.clone()), s))
            .collect();

        let mut still_busy_count = 0usize;
        let mut any_dni_detected = false;

        for b in busy.iter_mut() {
            let key = (b.project_id.to_string(), b.thread_id.clone());
            match live_by_key.get(&key) {
                Some(snap) if snap.is_busy => {
                    b.active_tool = snap.active_tool.clone();
                    if let Some(reason) = extract_do_not_interrupt_reason(
                        b.baseline_assistant_text.as_deref(),
                        snap.last_assistant_text.as_deref(),
                    ) {
                        b.do_not_interrupt_reason = Some(reason);
                        any_dni_detected = true;
                    }
                    still_busy_count += 1;
                }
                _ => {
                    settled_set.insert(b.project_id.to_string());
                }
            }
        }

        if still_busy_count == 0 || any_dni_detected || Instant::now() >= deadline {
            let remaining: Vec<BusyBuilderState> = busy
                .iter()
                .filter(|b| !settled_set.contains(b.project_id.as_str()))
                .cloned()
                .collect();
            let mut settled: Vec<String> = settled_set.into_iter().collect();
            settled.sort();
            return (settled, remaining);
        }

        tokio::time::sleep(Duration::from_millis(1500)).await;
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
        None => runtime
            .data_dir()
            .cloned()
            .unwrap_or_else(std::env::temp_dir),
    };
    let work_dir = resolve_command_cwd(&repo_root, cwd_override)?;

    let mut cmd = Command::new(command);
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
        cmd.stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let child = cmd
            .spawn()
            .map_err(|e| format!("spawn detached command `{command}` failed: {e}"))?;
        let pid = child.id();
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
    let output = tokio::time::timeout(timeout, cmd.output())
        .await
        .map_err(|_| {
            format!(
                "attached command tool `{tool_name}` timed out after {}s",
                timeout.as_secs()
            )
        })?
        .map_err(|e| format!("execute attached command `{command}` failed: {e}"))?;

    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let combined = format_command_output(&stdout, &stderr);
    let payload = json!({
        "ok": output.status.success(),
        "tool": tool_name,
        "exit_code": output.status.code(),
        "cwd": work_dir.display().to_string(),
        "output": combined,
    });
    let text = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string());
    if output.status.success() {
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

fn resolve_refresh_script(repo_root: &Path, config: &Value) -> Result<PathBuf, String> {
    let rel = config
        .get("refresh_script")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("scripts/refresh-prod.sh");
    let candidate = if Path::new(rel).is_absolute() {
        PathBuf::from(rel)
    } else {
        repo_root.join(rel)
    };
    if !candidate.is_file() {
        return Err(format!(
            "refresh script not found at `{}`",
            candidate.display()
        ));
    }
    Ok(candidate)
}

fn resolve_command_cwd(repo_root: &Path, cwd_override: Option<&str>) -> Result<PathBuf, String> {
    let Some(raw) = cwd_override.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(repo_root.to_path_buf());
    };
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
        repo_root.join(p)
    };
    if !target.is_dir() {
        return Err(format!(
            "configured working directory `{}` does not exist",
            target.display()
        ));
    }
    Ok(target)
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
            "git {} failed: {}",
            args.join(" "),
            out.combined_output
        ));
    }
    Ok(out.stdout.trim().to_string())
}

struct CmdRunOutput {
    success: bool,
    exit_code: Option<i32>,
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

async fn run_script_with_timeout(
    program: &Path,
    args: &[String],
    cwd: &Path,
    timeout_secs: u64,
) -> Result<CmdRunOutput, String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null());
    let output = tokio::time::timeout(Duration::from_secs(timeout_secs), cmd.output())
        .await
        .map_err(|_| {
            format!(
                "command `{}` timed out after {timeout_secs}s",
                program.display()
            )
        })?
        .map_err(|e| format!("failed to run `{}`: {e}", program.display()))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let combined_output = format_command_output(&stdout, &stderr);
    Ok(CmdRunOutput {
        success: output.status.success(),
        exit_code: output.status.code(),
        stdout,
        combined_output,
    })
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
    if combined.chars().count() > MAX_COMMAND_OUTPUT_CHARS {
        let tail: String = combined
            .chars()
            .rev()
            .take(MAX_COMMAND_OUTPUT_CHARS)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        format!("…[truncated to last {MAX_COMMAND_OUTPUT_CHARS} chars]…\n{tail}")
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
        assert_eq!(steward_tools.len(), 1);
        assert_eq!(steward_tools[0].tool_name, "notify_operator_brief");
        assert!(
            runtime
                .list_enabled_attached_tools_for_entity("system_ops")
                .is_empty()
        );
        assert!(
            runtime
                .list_enabled_attached_tools_for_entity("project_manager:other")
                .iter()
                .all(|t| t.tool_name != "notify_operator_brief")
        );

        let invoked = runtime
            .invoke_attached_tool_for_entity("inbox_steward", None, "notify_operator_brief", json!({}))
            .await
            .unwrap();
        assert!(invoked.contains("brief_sent"));

        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
