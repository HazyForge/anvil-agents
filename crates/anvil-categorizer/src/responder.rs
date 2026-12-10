use std::sync::Arc;

use anvil_messages::{ChatArchiveSearchHit, HistoryStore, StoredMessage};
use anvil_projects::GlobalProjectContext;
use anvil_tools::{GeneralQCapability, HarnessFactoryId, LookbackCapability, ToolDescriptor};
use async_trait::async_trait;
use harness::openai::response_model;
use harness::prelude::*;
use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::capability_hook::{CapabilitySink, MiniFactoryCapabilityHook, emit_capability_step};
use crate::error::Result;
use crate::model_factory::{
    BuildingModelRegistry, DynamicModel, SLOT_LANE_Q, SLOT_LANE_UNSURE, project_manager_slot,
};
use crate::ports::{ResponseSpeaker, SpeakerOutput};
use crate::types::CategorizerEvent;

const GENERAL_ANSWER_PROMPT: &str = r#"You are Anvil Agents' General AI (`Q` lane) answering both general conceptual questions and cross-project workspace questions.
You ALWAYS receive the live `GlobalProjectContext` below (every tracked project, its rolling summary, active work item, prioritized queued todo stack, and recent finished tasks).
- When the user asks about their tracked projects, todo stacks, or what is currently queued/active (e.g. "what are the projects?", "what's on the stack?"), answer directly and accurately from `GlobalProjectContext`.
- If `Archived Past Chats` and `search_past_chats` are available and the user asks about or references something discussed in an earlier chat stack, call `search_past_chats` to retrieve exact archived messages before answering.
- When the user asks a general conceptual or technical question unrelated to the workspace, answer concisely and accurately (2-5 crisp sentences).
- Never fabricate projects, tasks, or workspace mutations not present in `GlobalProjectContext`."#;

const PROJECT_QUESTION_PROMPT: &str = r#"You are Anvil Agents answering a non-mutating question about a specific tracked project.
Answer STRICTLY from the provided project context (summary, active/queued stack, and local KB). If the exact UI step or implementation detail is not recorded in the project's KB yet, say so honestly in 1-2 crisp sentences and offer to queue a quick investigation task or check the codebase—never hallucinate UI buttons or code you haven't seen."#;

const CLARIFY_PROMPT: &str = r#"You are Anvil Agents identifying the single clarifying question needed before mutating any project state.
State briefly what you understood, note that nothing is queued yet, and ask ONLY what is needed (1-2 crisp sentences) so the user can reply immediately."#;

/// Canonical `ToolSpec` for the reusable `search_past_chats` tool (paired with the `"chat-archive"` Process Context).
pub fn search_past_chats_tool_spec() -> ToolSpec {
    ToolSpec::new(
        "search_past_chats",
        "Search older persisted chat stacks across Anvil's global chat archive (FTS5 indexed) to recall earlier discussions, decisions, or preferences without polluting the active chat tail.",
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Keywords, project name, decision topic, or phrase to search in past chats"
                },
                "chat_id": {
                    "type": ["string", "null"],
                    "description": "Optional specific archived chat destination (e.g. 'local_chat' or 'chat:abc123') to narrow search"
                },
                "limit": {
                    "type": ["integer", "null"],
                    "description": "Maximum ranked hits to return (default 8, max 20)"
                }
            },
            "required": ["query"],
            "additionalProperties": false
        }),
    )
}

/// Render a compact, strictly bounded Markdown index of archived chat stacks (excluding the current
/// active chat stack) so agents know past chats exist and can search them on demand with `search_past_chats`.
pub async fn render_archived_chats_index(
    history: &dyn HistoryStore,
    exclude_destination: Option<&str>,
    max_chats: usize,
) -> String {
    let Ok(stacks) = history.list_chat_stacks(max_chats.saturating_add(2)).await else {
        return String::new();
    };
    let archived: Vec<_> = stacks
        .into_iter()
        .filter(|s| {
            s.message_count > 0
                && exclude_destination
                    .map(|ex| ex != s.destination)
                    .unwrap_or(true)
        })
        .take(max_chats)
        .collect();
    if archived.is_empty() {
        return String::new();
    }
    let mut out = format!(
        "## Archived Past Chats ({} chat stack(s) — query on demand via `search_past_chats`)\n",
        archived.len()
    );
    for s in archived {
        let preview = if s.last_preview.trim().is_empty() {
            String::new()
        } else {
            format!(" — last: \"{}\"", s.last_preview.trim())
        };
        out.push_str(&format!(
            "- `{}` (\"{}\", {} msgs, updated {}){preview}\n",
            s.destination,
            s.title,
            s.message_count,
            s.updated_at.format("%Y-%m-%d %H:%M UTC")
        ));
    }
    out.push('\n');
    out
}

/// Format ranked [`ChatArchiveSearchHit`] results cleanly for LLM tool output.
pub fn format_archive_search_hits(query: &str, hits: &[ChatArchiveSearchHit]) -> String {
    if hits.is_empty() {
        return format!("No archived chat messages matched query \"{query}\".");
    }
    let mut out = format!(
        "Found {} archived chat match(es) for \"{query}\":\n",
        hits.len()
    );
    for hit in hits {
        out.push_str(&format!(
            "- [chat=`{}` seq=#{} sender={} at {}] {}\n",
            hit.destination,
            hit.seq,
            hit.sender,
            hit.created_at.format("%Y-%m-%d %H:%M UTC"),
            hit.snippet
        ));
    }
    out
}

/// Real LLM-backed outbound chat responder built on bare [`harness::Harness`].
pub struct HarnessResponder<M: Model + Clone + 'static> {
    model: M,
    building_models: Option<BuildingModelRegistry>,
    history: Option<Arc<dyn HistoryStore>>,
}

impl<M: Model + Clone + 'static> HarnessResponder<M> {
    pub fn new(model: M) -> Self {
        Self {
            model,
            building_models: None,
            history: None,
        }
    }

    pub fn with_building_models(mut self, registry: BuildingModelRegistry) -> Self {
        self.building_models = Some(registry);
        self
    }

    fn active_model_for_slot(&self, slot: &str) -> DynamicModel {
        match &self.building_models {
            Some(reg) => DynamicModel::from_model(reg.resolve_model_for_slot(slot)),
            None => DynamicModel::from_model(self.model.clone()),
        }
    }

    /// Attach the durable [`HistoryStore`] so `General Q` and `Lookback ?` gain the `"chat-archive"`
    /// Process Context (`Archived Past Chats` index + on-demand `search_past_chats` tool).
    pub fn with_history(mut self, history: Arc<dyn HistoryStore>) -> Self {
        self.history = Some(history);
        self
    }

    async fn run_prompt(
        &self,
        slot: &str,
        system: &str,
        user_prompt: String,
        hook_meta: Option<(HarnessFactoryId, &str, ToolDescriptor, CapabilitySink)>,
        active_destination: Option<String>,
        enable_chat_archive_tool: bool,
    ) -> Result<SpeakerOutput> {
        let attach_archive_tool = enable_chat_archive_tool && self.history.is_some();
        let active_model = self.active_model_for_slot(slot);
        let fallback_name = active_model.name().trim().to_string();
        let mut builder = Harness::builder(active_model)
            .system_prompt(system)
            .max_turns(if attach_archive_tool { 4 } else { 2 });
        if let Some((factory, call_id, desc, sink)) = hook_meta {
            builder = builder.hook(MiniFactoryCapabilityHook::new(factory, call_id, desc, sink));
        }
        if attach_archive_tool && let Some(hist) = self.history.clone() {
            let exclude_dest = active_destination;
            builder = builder.tool_fn(
                search_past_chats_tool_spec(),
                move |args: Value, _ctx: RunContext| {
                    let hist = Arc::clone(&hist);
                    let exclude_dest = exclude_dest.clone();
                    async move {
                        let query = args["query"].as_str().unwrap_or("").trim().to_string();
                        if query.is_empty() {
                            return Ok(ToolOutput::error("query must not be empty"));
                        }
                        let chat_id = args["chat_id"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        let limit = args["limit"].as_u64().unwrap_or(8).clamp(1, 20) as usize;
                        let exclude = if chat_id.is_some() {
                            None
                        } else {
                            exclude_dest.as_deref()
                        };
                        match hist
                            .search_archive(&query, chat_id.as_deref(), exclude, limit)
                            .await
                        {
                            Ok(hits) => Ok(ToolOutput::text(format_archive_search_hits(&query, &hits))),
                            Err(e) => Ok(ToolOutput::error(format!("search_past_chats failed: {e}"))),
                        }
                    }
                },
            );
        }
        let h = builder.build()?;
        let out = h.run(user_prompt).await?;
        let model = response_model(&out.final_message)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| (!fallback_name.is_empty()).then_some(fallback_name));
        Ok(SpeakerOutput {
            content: out.final_message.content.trim().to_string(),
            model,
            input_tokens: out.usage.input_tokens,
            output_tokens: out.usage.output_tokens,
        })
    }
}

#[async_trait]
impl<M: Model + Clone + 'static> ResponseSpeaker for HarnessResponder<M> {
    fn model_name(&self) -> Option<&str> {
        let name = self.model.name().trim();
        if name.is_empty() { None } else { Some(name) }
    }

    fn resolved_model_name(&self, slot: &str) -> Option<String> {
        if let Some(ref reg) = self.building_models {
            let name = reg.effective_model_name(slot);
            if !name.trim().is_empty() {
                return Some(name);
            }
        }
        self.model_name().map(str::to_string)
    }

    async fn answer_general(
        &self,
        question: &str,
        global_context: &GlobalProjectContext,
        history_tail: &[StoredMessage],
    ) -> Result<SpeakerOutput> {
        self.answer_general_with_events(question, global_context, history_tail, "general-q", None)
            .await
    }

    async fn answer_general_with_events(
        &self,
        question: &str,
        global_context: &GlobalProjectContext,
        history_tail: &[StoredMessage],
        call_id: &str,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> Result<SpeakerOutput> {
        let sink = events.cloned().map(CapabilitySink::Categorizer);
        let active_dest = history_tail
            .last()
            .map(|m| m.destination().to_string());
        let mut prompt = String::new();
        prompt.push_str("## GlobalProjectContext (live tracked projects & todo stacks)\n");
        prompt.push_str(&global_context.render_for_prompt());
        prompt.push('\n');
        if let Some(ref hist) = self.history {
            let archived_md =
                render_archived_chats_index(hist.as_ref(), active_dest.as_deref(), 8).await;
            if !archived_md.is_empty() {
                prompt.push_str(&archived_md);
            }
        }
        append_history(&mut prompt, history_tail);
        prompt.push_str("## User Question\n");
        prompt.push_str(question);

        emit_capability_step(
            sink.as_ref(),
            HarnessFactoryId::GeneralQ,
            call_id,
            GeneralQCapability::GlobalContextPrompt.descriptor(),
            format!(
                "{} project(s) · {} history msg(s)",
                global_context.projects.len(),
                history_tail.len()
            ),
            true,
            format!("prompt built ({} chars)", prompt.len()),
        );

        let hook_meta = sink.map(|s| {
            (
                HarnessFactoryId::GeneralQ,
                call_id,
                GeneralQCapability::GeneralQTurnHook.descriptor(),
                s,
            )
        });
        self.run_prompt(
            SLOT_LANE_Q,
            GENERAL_ANSWER_PROMPT,
            prompt,
            hook_meta,
            active_dest,
            true,
        )
        .await
    }

    async fn answer_project_question(
        &self,
        project_id: &str,
        project_context: &str,
        question: &str,
        history_tail: &[StoredMessage],
    ) -> Result<SpeakerOutput> {
        let mut prompt = format!("## Tracked Project `{project_id}` Context\n{project_context}\n\n");
        append_history(&mut prompt, history_tail);
        prompt.push_str("## User Question\n");
        prompt.push_str(question);
        let pm_slot = project_manager_slot(project_id);
        self.run_prompt(&pm_slot, PROJECT_QUESTION_PROMPT, prompt, None, None, false)
            .await
    }

    async fn draft_clarification(
        &self,
        reason: &str,
        directive: &str,
        global_context: &GlobalProjectContext,
        history_tail: &[StoredMessage],
    ) -> Result<SpeakerOutput> {
        self.draft_clarification_with_events(
            reason,
            directive,
            global_context,
            history_tail,
            "lookback",
            None,
        )
        .await
    }

    async fn draft_clarification_with_events(
        &self,
        reason: &str,
        directive: &str,
        global_context: &GlobalProjectContext,
        history_tail: &[StoredMessage],
        call_id: &str,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> Result<SpeakerOutput> {
        let sink = events.cloned().map(CapabilitySink::Categorizer);
        let active_dest = history_tail
            .last()
            .map(|m| m.destination().to_string());
        let mut prompt = String::new();
        prompt.push_str("## GlobalProjectContext\n");
        prompt.push_str(&global_context.render_for_prompt());
        prompt.push('\n');
        if let Some(ref hist) = self.history {
            let archived_md =
                render_archived_chats_index(hist.as_ref(), active_dest.as_deref(), 8).await;
            if !archived_md.is_empty() {
                prompt.push_str(&archived_md);
            }
        }
        append_history(&mut prompt, history_tail);
        prompt.push_str(&format!(
            "## Why Clarification Is Needed\nReason: {reason}\nUser intent summary: {directive}\n\nWrite one clear, friendly clarifying question:"
        ));

        emit_capability_step(
            sink.as_ref(),
            HarnessFactoryId::Lookback,
            call_id,
            LookbackCapability::AmbiguityContextPrompt.descriptor(),
            format!(
                "reason: {} · {} project(s)",
                reason.chars().take(60).collect::<String>(),
                global_context.projects.len()
            ),
            true,
            format!("prompt built ({} chars)", prompt.len()),
        );

        let hook_meta = sink.map(|s| {
            (
                HarnessFactoryId::Lookback,
                call_id,
                LookbackCapability::ClarifyTurnHook.descriptor(),
                s,
            )
        });
        self.run_prompt(
            SLOT_LANE_UNSURE,
            CLARIFY_PROMPT,
            prompt,
            hook_meta,
            active_dest,
            true,
        )
        .await
    }
}

fn append_history(out: &mut String, history_tail: &[StoredMessage]) {
    if history_tail.is_empty() {
        return;
    }
    out.push_str("## Recent Conversation\n");
    for m in history_tail.iter().rev().take(6).rev() {
        out.push_str(&format!("- [{}] {}\n", m.sender, m.content));
    }
    out.push('\n');
}
