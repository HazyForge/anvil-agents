use anvil_messages::StoredMessage;
use anvil_projects::GlobalProjectContext;
use anvil_tools::{GeneralQCapability, HarnessFactoryId, LookbackCapability, ToolDescriptor};
use async_trait::async_trait;
use harness::openai::response_model;
use harness::prelude::*;
use tokio::sync::broadcast;

use crate::capability_hook::{CapabilitySink, MiniFactoryCapabilityHook, emit_capability_step};
use crate::error::Result;
use crate::outbound::OUTBOUND_SHARED_GUIDANCE;
use crate::ports::{ResponseSpeaker, SpeakerOutput};
use crate::types::CategorizerEvent;

const GENERAL_ANSWER_PROMPT: &str = r#"You are Anvil Agents' General AI (`Q` lane) answering both general conceptual questions and cross-project workspace questions.
You ALWAYS receive the live `GlobalProjectContext` below (every tracked project, its rolling summary, active work item, prioritized queued todo stack, and recent finished tasks).
- When the user asks about their tracked projects, todo stacks, or what is currently queued/active (e.g. "what are the projects?", "what's on the stack?"), answer directly and accurately from `GlobalProjectContext`—listing each tracked project, its summary, and its active/queued work cleanly using plain-text bullet points (avoid raw Markdown tables).
- When the user asks a general conceptual or technical question unrelated to the workspace, answer concisely and accurately (2-5 crisp sentences).
- Never fabricate projects, tasks, or workspace mutations not present in `GlobalProjectContext`."#;

const PROJECT_QUESTION_PROMPT: &str = r#"You are Anvil Agents answering a non-mutating question about a specific tracked project.
Answer STRICTLY from the provided project context (summary, active/queued stack, and local KB). If the exact UI step or implementation detail is not recorded in the project's KB yet, say so honestly in 1-2 crisp sentences and offer to queue a quick investigation task or check the codebase—never hallucinate UI buttons or code you haven't seen."#;

const CLARIFY_PROMPT: &str = r#"You are Anvil Agents asking a single short, natural clarifying question in the chat window before mutating any project state.
Acknowledge briefly what you understood, make clear nothing is queued yet, and ask ONLY what is needed (1-2 crisp sentences) so the user can reply immediately (e.g., project name and purpose, or which tracked project/task they mean)."#;

fn with_shared_outbound_guidance(base_system: &str) -> String {
    format!("{base_system}\n\n{OUTBOUND_SHARED_GUIDANCE}")
}

/// Real LLM-backed outbound chat responder built on bare [`harness::Harness`].
pub struct HarnessResponder<M: Model + Clone + 'static> {
    model: M,
}

impl<M: Model + Clone + 'static> HarnessResponder<M> {
    pub fn new(model: M) -> Self {
        Self { model }
    }

    async fn run_prompt(
        &self,
        system: &str,
        user_prompt: String,
        hook_meta: Option<(HarnessFactoryId, &str, ToolDescriptor, CapabilitySink)>,
    ) -> Result<SpeakerOutput> {
        // Inject shared Output Bus guidance into the static system prompt, cleanly separate from per-chat history.
        let guided_system = with_shared_outbound_guidance(system);
        let mut builder = Harness::builder(self.model.clone())
            .system_prompt(guided_system)
            .max_turns(2);
        if let Some((factory, call_id, desc, sink)) = hook_meta {
            builder = builder.hook(MiniFactoryCapabilityHook::new(factory, call_id, desc, sink));
        }
        let h = builder.build()?;
        let out = h.run(user_prompt).await?;
        let model = response_model(&out.final_message)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let configured = self.model.name().trim();
                if configured.is_empty() {
                    None
                } else {
                    Some(configured)
                }
            })
            .map(str::to_string);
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
        let mut prompt = String::new();
        prompt.push_str("## GlobalProjectContext (live tracked projects & todo stacks)\n");
        prompt.push_str(&global_context.render_for_prompt());
        prompt.push('\n');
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
        self.run_prompt(GENERAL_ANSWER_PROMPT, prompt, hook_meta)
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
        self.run_prompt(PROJECT_QUESTION_PROMPT, prompt, None).await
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
        let mut prompt = String::new();
        prompt.push_str("## GlobalProjectContext\n");
        prompt.push_str(&global_context.render_for_prompt());
        prompt.push('\n');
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
        self.run_prompt(CLARIFY_PROMPT, prompt, hook_meta).await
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
