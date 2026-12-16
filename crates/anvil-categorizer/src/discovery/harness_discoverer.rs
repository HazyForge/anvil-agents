use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use harness::adapters::JsonSchemaHook;
use harness::openai::response_model;
use harness::prelude::*;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::discovery::ports::{
    ProjectDiscoverer, ProjectDiscoveryCandidate, ProjectDiscoveryRequest, ProjectDiscoveryResult,
    ProjectDiscoverySource,
};
use crate::error::{CategorizerError, Result};
use crate::model_factory::{BuildingModelRegistry, SLOT_CATEGORIZER, SlotModelResolver};
use crate::prompt_registry::LivePromptRegistry;
use crate::providers::CachedTokensHook;
use crate::strip_markdown_json_fence;
use crate::types::{CategorizerEvent, strict_openai_schema};

/// Exact read-only tool allowlist registered on [`HarnessProjectDiscoverer`].
///
/// Intentionally excludes any shell/exec, file-write, file-content reader, or project-adoption tools.
pub const DISCOVERY_TOOL_NAMES: &[&str] = &["ls", "find", "grep", "inspect_candidate"];

const MAX_RETURNED_CANDIDATES: usize = 8;
const DEFAULT_DISCOVERY_MAX_TURNS: usize = 6;

pub const DISCOVERY_SYSTEM_PROMPT: &str = r#"You are Anvil Agents' dedicated read-only Project Discovery harness.

Your ONLY job is to locate existing project folder candidates matching the user's request within the configured discovery source (defaulting to the target machine's Home directory) and return their relative paths for user confirmation.

STRICT RULES:
1. READ-ONLY & NO AUTO-ADOPTION:
   - You have ONLY four read-only tools: `ls`, `find`, `grep`, and `inspect_candidate`.
   - You NEVER modify files, NEVER execute shell commands, and NEVER auto-adopt or register projects.
2. EFFICIENT SEARCH STRATEGY:
   - Start with `find` using a concise keyword from the query (and optionally `ls` at `""` to see top-level workspaces if `find` misses).
   - Use `grep` only if directory names didn't match (it searches safe project manifests/READMEs and returns match locations only).
   - Call `inspect_candidate` on plausible matching directories to confirm whether they are git repositories and identify their stack hint.
   - Stop promptly once you have clear single or ambiguous multi-match candidates (do not exhaustively crawl unrelated folders).
3. MINIMAL & TRUTHFUL OUTPUT:
   - Return ONLY relative paths observed through your tools in `candidate_paths` (NEVER invent paths).
   - If multiple plausible candidates match (e.g. monorepo + mobile companion), return ALL plausible candidates so the user can disambiguate.
   - If nothing matches, return an empty `candidate_paths` list and explain concisely in `summary`.
   - Keep `summary` to 1-2 short plain-text sentences without leaking raw file contents.
   - Return ONLY valid JSON matching the strict schema."#;

/// OpenAI `strict: true` structured output returned by the discovery harness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StrictDiscoveryOutput {
    /// Relative paths (within the discovery source root) of matching candidate project directories.
    pub candidate_paths: Vec<String>,
    /// Concise 1-2 sentence plain-text summary of what was found (or why no match was found).
    pub summary: String,
}

/// Dedicated read-only LLM discovery harness backed by bare [`harness::Harness`] and any
/// source-independent [`ProjectDiscoverySource`].
pub struct HarnessProjectDiscoverer<M: Model + Clone + 'static> {
    models: SlotModelResolver<M>,
    prompt_registry: Option<LivePromptRegistry>,
    source: Arc<dyn ProjectDiscoverySource>,
    schema: Value,
    max_turns: usize,
}

impl<M: Model + Clone + 'static> HarnessProjectDiscoverer<M> {
    pub fn new(model: M, source: Arc<dyn ProjectDiscoverySource>) -> Self {
        Self {
            models: SlotModelResolver::new(model),
            prompt_registry: None,
            source,
            schema: strict_openai_schema::<StrictDiscoveryOutput>(),
            max_turns: DEFAULT_DISCOVERY_MAX_TURNS,
        }
    }

    pub fn with_building_models(mut self, registry: BuildingModelRegistry) -> Self {
        self.models.set_registry(registry);
        self
    }

    pub fn with_prompt_registry(mut self, registry: LivePromptRegistry) -> Self {
        self.prompt_registry = Some(registry);
        self
    }

    pub fn with_max_turns(mut self, max_turns: usize) -> Self {
        self.max_turns = max_turns.clamp(2, 12);
        self
    }

    pub fn source_id(&self) -> &str {
        self.source.source_id()
    }

    pub fn json_schema(&self) -> &Value {
        &self.schema
    }

    /// Returns the exact `ToolSpec` definitions registered on every discovery `Harness` run.
    /// Exposed for security/tool-surface auditing in tests.
    pub fn build_tool_specs() -> Vec<ToolSpec> {
        vec![
            ToolSpec::new(
                "ls",
                "Read-only listing of non-excluded directories and safe files inside a relative path under the discovery root (\"\" = root).",
                json!({
                    "type": "object",
                    "properties": {
                        "rel_path": {
                            "type": "string",
                            "description": "Relative directory path under the search root (use \"\" for the root)"
                        },
                        "max_entries": {
                            "type": ["integer", "null"],
                            "description": "Maximum number of entries to return (default 25, max 40)"
                        }
                    },
                    "required": ["rel_path", "max_entries"],
                    "additionalProperties": false
                }),
            ),
            ToolSpec::new(
                "find",
                "Read-only recursive path/name search under a relative directory matching a case-insensitive query (excludes hidden/credential/generated trees and never traverses symlinks).",
                json!({
                    "type": "object",
                    "properties": {
                        "rel_path": {
                            "type": "string",
                            "description": "Relative starting directory under the search root (use \"\" for the root)"
                        },
                        "query": {
                            "type": "string",
                            "description": "Case-insensitive project name or path substring to match"
                        },
                        "max_depth": {
                            "type": ["integer", "null"],
                            "description": "Optional max traversal depth (default 5, max 8)"
                        },
                        "max_results": {
                            "type": ["integer", "null"],
                            "description": "Optional max entries to return (default 20, max 40)"
                        }
                    },
                    "required": ["rel_path", "query", "max_depth", "max_results"],
                    "additionalProperties": false
                }),
            ),
            ToolSpec::new(
                "grep",
                "Read-only search over safe project manifest/README filenames (Cargo.toml, package.json, pyproject.toml, go.mod, pubspec.yaml, README*) returning match locations ONLY (never raw line text).",
                json!({
                    "type": "object",
                    "properties": {
                        "rel_path": {
                            "type": "string",
                            "description": "Relative starting directory under the search root (use \"\" for the root)"
                        },
                        "query": {
                            "type": "string",
                            "description": "Case-insensitive keyword to search for inside project manifests/READMEs"
                        },
                        "max_results": {
                            "type": ["integer", "null"],
                            "description": "Optional max hits to return (default 15, max 40)"
                        }
                    },
                    "required": ["rel_path", "query", "max_results"],
                    "additionalProperties": false
                }),
            ),
            ToolSpec::new(
                "inspect_candidate",
                "Inspect a single candidate directory and return ONLY minimal metadata (path, name, source, is_git_repo, branch, stack_hint). Rejects excluded folders and symlinks outside root.",
                json!({
                    "type": "object",
                    "properties": {
                        "rel_path": {
                            "type": "string",
                            "description": "Relative directory path under the search root to inspect"
                        }
                    },
                    "required": ["rel_path"],
                    "additionalProperties": false
                }),
            ),
        ]
    }

    fn build_user_prompt(&self, request: &ProjectDiscoveryRequest) -> String {
        let mut prompt = format!(
            "## Discovery Source\n- source_id: {}\n\n## Search Target\n- query: {}\n- user_request: {}\n",
            self.source.source_id(),
            request.query.trim(),
            request.directive.trim(),
        );
        if !request.tracked_project_ids.is_empty() {
            prompt.push_str(&format!(
                "\n## Already Tracked Projects\n- ids: {}\n",
                request.tracked_project_ids.join(", ")
            ));
        }
        if !request.tracked_repo_paths.is_empty() {
            prompt.push_str(&format!(
                "- bound_paths: {}\n",
                request.tracked_repo_paths.join(", ")
            ));
        }
        prompt.push_str(
            "\nUse the read-only tools to locate plausible existing project folders matching `query`, inspect the best candidates, and return ONLY verified relative paths in the JSON schema.",
        );
        prompt
    }
}

#[async_trait]
impl<M: Model + Clone + 'static> ProjectDiscoverer for HarnessProjectDiscoverer<M> {
    fn model_name(&self) -> Option<&str> {
        self.models.fallback_model_name()
    }

    async fn discover(
        &self,
        request: &ProjectDiscoveryRequest,
        _events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> Result<ProjectDiscoveryResult> {
        let specs = Self::build_tool_specs();
        let mut specs_iter = specs.into_iter();
        let ls_spec = specs_iter.next().expect("ls spec");
        let find_spec = specs_iter.next().expect("find spec");
        let grep_spec = specs_iter.next().expect("grep spec");
        let inspect_spec = specs_iter.next().expect("inspect_candidate spec");

        let active_model = self.models.resolve_slot(SLOT_CATEGORIZER);
        let active_model_name = active_model.name().trim().to_string();
        let cached_hook = CachedTokensHook::new("anvil:building:discovery");
        let cached_counter = cached_hook.counter();
        let disc_sys = match &self.prompt_registry {
            Some(reg) => reg.resolve("discovery", DISCOVERY_SYSTEM_PROMPT),
            None => DISCOVERY_SYSTEM_PROMPT.to_string(),
        };
        let mut builder = Harness::builder(active_model)
            .system_prompt(disc_sys)
            .hook(cached_hook)
            .hook(JsonSchemaHook::new(
                "project_discovery_result",
                self.schema.clone(),
            ))
            .tool_error_as_result(true)
            .max_turns(self.max_turns);

        {
            let source = Arc::clone(&self.source);
            builder = builder.tool_fn(ls_spec, move |args: Value, _ctx: RunContext| {
                let source = Arc::clone(&source);
                async move {
                    let rel_path = args["rel_path"].as_str().unwrap_or("");
                    let max_entries = args["max_entries"].as_u64().unwrap_or(25) as usize;
                    match source.ls(rel_path, max_entries).await {
                        Ok(entries) => Ok(ToolOutput::text(
                            serde_json::to_string(&entries).unwrap_or_else(|_| "[]".to_string()),
                        )),
                        Err(e) => Ok(ToolOutput::error(format!("ls rejected: {e}"))),
                    }
                }
            });
        }

        {
            let source = Arc::clone(&self.source);
            builder = builder.tool_fn(find_spec, move |args: Value, _ctx: RunContext| {
                let source = Arc::clone(&source);
                async move {
                    let rel_path = args["rel_path"].as_str().unwrap_or("");
                    let query = args["query"].as_str().unwrap_or("");
                    let max_depth = args["max_depth"].as_u64().unwrap_or(5) as usize;
                    let max_results = args["max_results"].as_u64().unwrap_or(20) as usize;
                    match source.find(rel_path, query, max_depth, max_results).await {
                        Ok(entries) => Ok(ToolOutput::text(
                            serde_json::to_string(&entries).unwrap_or_else(|_| "[]".to_string()),
                        )),
                        Err(e) => Ok(ToolOutput::error(format!("find rejected: {e}"))),
                    }
                }
            });
        }

        {
            let source = Arc::clone(&self.source);
            builder = builder.tool_fn(grep_spec, move |args: Value, _ctx: RunContext| {
                let source = Arc::clone(&source);
                async move {
                    let rel_path = args["rel_path"].as_str().unwrap_or("");
                    let query = args["query"].as_str().unwrap_or("");
                    let max_results = args["max_results"].as_u64().unwrap_or(15) as usize;
                    match source.grep(rel_path, query, max_results).await {
                        Ok(hits) => Ok(ToolOutput::text(
                            serde_json::to_string(&hits).unwrap_or_else(|_| "[]".to_string()),
                        )),
                        Err(e) => Ok(ToolOutput::error(format!("grep rejected: {e}"))),
                    }
                }
            });
        }

        {
            let source = Arc::clone(&self.source);
            builder = builder.tool_fn(inspect_spec, move |args: Value, _ctx: RunContext| {
                let source = Arc::clone(&source);
                async move {
                    let rel_path = args["rel_path"].as_str().unwrap_or("");
                    match source.inspect_candidate(rel_path).await {
                        Ok(candidate) => Ok(ToolOutput::text(
                            serde_json::to_string(&candidate).unwrap_or_else(|_| "{}".to_string()),
                        )),
                        Err(e) => Ok(ToolOutput::error(format!("inspect_candidate rejected: {e}"))),
                    }
                }
            });
        }

        let harness = builder.build()?;
        let output = harness.run(self.build_user_prompt(request)).await?;

        let raw_content = output.final_message.content.trim();
        let json_str = strip_markdown_json_fence(raw_content);
        let strict: StrictDiscoveryOutput = serde_json::from_str(json_str).map_err(|e| {
            CategorizerError::Parse(format!(
                "discovery output JSON error: {e}; snippet: {}",
                raw_content.chars().take(240).collect::<String>()
            ))
        })?;

        // Deterministically verify every returned candidate through `self.source.inspect_candidate`
        // so hallucinated, excluded, or root-escaping paths can NEVER leave the discovery harness,
        // and returned records strictly contain only minimal `ProjectDiscoveryCandidate` metadata.
        let mut verified: Vec<ProjectDiscoveryCandidate> = Vec::new();
        let mut seen_paths: HashSet<String> = HashSet::new();
        for raw_path in strict.candidate_paths {
            if verified.len() >= MAX_RETURNED_CANDIDATES {
                break;
            }
            let trimmed = raw_path.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(candidate) = self.source.inspect_candidate(trimmed).await
                && seen_paths.insert(candidate.path.clone())
            {
                verified.push(candidate);
            }
        }

        let model_id = response_model(&output.final_message)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                if active_model_name.is_empty() {
                    None
                } else {
                    Some(active_model_name)
                }
            });
        let cached_input_tokens = cached_counter
            .load(std::sync::atomic::Ordering::SeqCst)
            .min(output.usage.input_tokens);

        Ok(ProjectDiscoveryResult {
            source: self.source.source_id().to_string(),
            query: request.query.clone(),
            candidates: verified,
            summary: strict.summary.trim().to_string(),
            model: model_id,
            input_tokens: output.usage.input_tokens,
            output_tokens: output.usage.output_tokens,
            cached_input_tokens,
        })
    }
}
