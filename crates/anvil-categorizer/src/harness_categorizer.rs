use anvil_messages::{MessageBurst, StoredMessage};
use anvil_projects::GlobalProjectContext;
use anvil_tools::{CategorizerCapability, HarnessFactoryId};
use async_trait::async_trait;
use harness::adapters::JsonSchemaHook;
use harness::openai::response_model;
use harness::prelude::*;
use tokio::sync::broadcast;

use crate::capability_hook::{CapabilitySink, MiniFactoryCapabilityHook, emit_capability_step};
use crate::decisions_router::{
    DecisionsRouteOutcome, parse_decisions_backend, try_route_burst_with_decisions,
};
use crate::error::{CategorizerError, Result};
use crate::model_factory::{BuildingModelRegistry, DynamicModel, SLOT_CATEGORIZER};
use crate::ports::BurstCategorizer;
use crate::prompt::{CATEGORIZER_SYSTEM_PROMPT, build_categorizer_user_prompt};
use crate::providers::CachedTokensHook;
use crate::types::{CategorizerEvent, CutBurst, StrictCutBurst, strict_openai_schema};

/// Real LLM-backed Cutter & Categorizer built directly on bare [`harness::Harness`]
/// with strict `schemars` JSON Schema enforcement via [`JsonSchemaHook`].
pub struct HarnessCategorizer<M: Model + Clone + 'static> {
    model: M,
    building_models: Option<BuildingModelRegistry>,
    schema: serde_json::Value,
    system_prompt: String,
}

impl<M: Model + Clone + 'static> HarnessCategorizer<M> {
    pub fn new(model: M) -> Self {
        Self {
            model,
            building_models: None,
            schema: strict_openai_schema::<StrictCutBurst>(),
            system_prompt: CATEGORIZER_SYSTEM_PROMPT.to_string(),
        }
    }

    pub fn with_building_models(mut self, registry: BuildingModelRegistry) -> Self {
        self.building_models = Some(registry);
        self
    }

    fn active_model(&self) -> DynamicModel {
        match &self.building_models {
            Some(reg) => DynamicModel::from_model(reg.resolve_model_for_slot(SLOT_CATEGORIZER)),
            None => DynamicModel::from_model(self.model.clone()),
        }
    }

    pub fn with_system_prompt(mut self, prompt: impl Into<String>) -> Self {
        self.system_prompt = prompt.into();
        self
    }

    /// Expose the generated OpenAI `strict: true` JSON Schema derived via `schemars`.
    pub fn json_schema(&self) -> &serde_json::Value {
        &self.schema
    }

    async fn run_categorize(
        &self,
        burst: &MessageBurst,
        history_tail: &[StoredMessage],
        global_context: &GlobalProjectContext,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> Result<CutBurst> {
        let call_id = format!("cat-{}", burst.id);
        let sink = events.cloned().map(CapabilitySink::Categorizer);

        let user_prompt = build_categorizer_user_prompt(burst, history_tail, global_context);
        emit_capability_step(
            sink.as_ref(),
            HarnessFactoryId::Categorizer,
            &call_id,
            CategorizerCapability::ContextInjector.descriptor(),
            format!(
                "{} msg(s) · {} history · {} project(s)",
                burst.len(),
                history_tail.len(),
                global_context.projects.len()
            ),
            true,
            format!("prompt built ({} chars)", user_prompt.len()),
        );

        // System One / Decisions API fast-path: when SLOT_CATEGORIZER is configured to
        // `decisions/gemini-decision-2`, `decisions/gemini-decision-1`, or `jev/jev-latest`,
        // evaluate structured choice/noul judgments in a single pass and escalate seamlessly on
        // multi-intent, path/work-ID, or low-confidence bursts.
        if let Some(ref reg) = self.building_models
            && let Some(backend) = parse_decisions_backend(&reg.effective_model_name(SLOT_CATEGORIZER))
        {
            match try_route_burst_with_decisions(&backend, burst, history_tail, global_context).await
            {
                DecisionsRouteOutcome::Routed {
                    cut_burst,
                    telemetry_summary,
                } => {
                    tracing::debug!(
                        backend = %backend.display_name(),
                        input_tokens = cut_burst.input_tokens,
                        output_tokens = cut_burst.output_tokens,
                        "{telemetry_summary}"
                    );
                    emit_capability_step(
                        sink.as_ref(),
                        HarnessFactoryId::Categorizer,
                        &call_id,
                        CategorizerCapability::StrictClauseParser.descriptor(),
                        backend.display_name(),
                        true,
                        telemetry_summary,
                    );
                    return Ok(cut_burst);
                }
                DecisionsRouteOutcome::Escalate {
                    reason,
                    input_tokens,
                } => {
                    tracing::debug!(
                        backend = %backend.display_name(),
                        input_tokens,
                        "System One escalated to LLM fallback: {reason}"
                    );
                    emit_capability_step(
                        sink.as_ref(),
                        HarnessFactoryId::Categorizer,
                        &call_id,
                        CategorizerCapability::StrictClauseParser.descriptor(),
                        backend.display_name(),
                        true,
                        format!("Escalated to LLM fallback ({input_tokens}in): {reason}"),
                    );
                }
                DecisionsRouteOutcome::NotConfigured(msg) | DecisionsRouteOutcome::Failed(msg) => {
                    tracing::warn!(
                        backend = %backend.display_name(),
                        "System One router unavailable, falling back to generative LLM: {msg}"
                    );
                    emit_capability_step(
                        sink.as_ref(),
                        HarnessFactoryId::Categorizer,
                        &call_id,
                        CategorizerCapability::StrictClauseParser.descriptor(),
                        backend.display_name(),
                        false,
                        format!("System One fallback ({msg})"),
                    );
                }
            }
        }

        let active_model = self.active_model();
        let active_model_name = active_model.name().to_string();
        let cached_hook = CachedTokensHook::new("anvil:building:categorizer");
        let cached_counter = cached_hook.counter();
        let mut builder = Harness::builder(active_model)
            .system_prompt(&self.system_prompt)
            .hook(cached_hook)
            .hook(JsonSchemaHook::new(
                CategorizerCapability::JsonSchemaGuard.name(),
                self.schema.clone(),
            ))
            .max_turns(2);
        if let Some(s) = sink.clone() {
            builder = builder.hook(MiniFactoryCapabilityHook::new(
                HarnessFactoryId::Categorizer,
                call_id.clone(),
                CategorizerCapability::JsonSchemaGuard.descriptor(),
                s,
            ));
        }
        let h = builder.build()?;
        let output = h.run(user_prompt).await?;

        let raw_content = output.final_message.content.trim();
        let json_str = strip_markdown_json_fence(raw_content);
        let strict_out = match serde_json::from_str::<StrictCutBurst>(json_str) {
            Ok(parsed) => {
                emit_capability_step(
                    sink.as_ref(),
                    HarnessFactoryId::Categorizer,
                    &call_id,
                    CategorizerCapability::StrictClauseParser.descriptor(),
                    format!("{} JSON chars", json_str.len()),
                    true,
                    format!("parsed {} clause(s)", parsed.clauses.len()),
                );
                parsed
            }
            Err(e) => {
                let err_msg = format!(
                    "{e}; raw model response snippet: {}",
                    raw_content.chars().take(240).collect::<String>()
                );
                emit_capability_step(
                    sink.as_ref(),
                    HarnessFactoryId::Categorizer,
                    &call_id,
                    CategorizerCapability::StrictClauseParser.descriptor(),
                    format!("{} JSON chars", json_str.len()),
                    false,
                    err_msg.chars().take(140).collect(),
                );
                return Err(CategorizerError::Parse(err_msg));
            }
        };

        let fallback_ids: Vec<String> = burst
            .messages
            .iter()
            .map(|m| m.id.to_string())
            .collect();
        let model_id = response_model(&output.final_message)
            .map(str::to_string)
            .unwrap_or(active_model_name);

        let mut cut = strict_out.into_cut_burst(
            burst.id.clone(),
            &fallback_ids,
            model_id,
            output.usage.input_tokens,
            output.usage.output_tokens,
        );
        cut.cached_input_tokens = cached_counter
            .load(std::sync::atomic::Ordering::SeqCst)
            .min(output.usage.input_tokens);
        Ok(cut)
    }
}

#[async_trait]
impl<M: Model + Clone + 'static> BurstCategorizer for HarnessCategorizer<M> {
    fn model_name(&self) -> Option<&str> {
        let name = self.model.name().trim();
        if name.is_empty() { None } else { Some(name) }
    }

    fn resolved_model_name(&self) -> Option<String> {
        if let Some(ref reg) = self.building_models {
            let name = reg.effective_model_name(SLOT_CATEGORIZER);
            if !name.trim().is_empty() {
                return Some(name);
            }
        }
        self.model_name().map(str::to_string)
    }

    async fn categorize(
        &self,
        burst: &MessageBurst,
        history_tail: &[StoredMessage],
        global_context: &GlobalProjectContext,
    ) -> Result<CutBurst> {
        self.run_categorize(burst, history_tail, global_context, None)
            .await
    }

    async fn categorize_with_events(
        &self,
        burst: &MessageBurst,
        history_tail: &[StoredMessage],
        global_context: &GlobalProjectContext,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> Result<CutBurst> {
        self.run_categorize(burst, history_tail, global_context, events)
            .await
    }
}

fn strip_markdown_json_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```json")
        && let Some(inner) = rest.strip_suffix("```")
    {
        return inner.trim();
    }
    if let Some(rest) = trimmed.strip_prefix("```")
        && let Some(inner) = rest.strip_suffix("```")
    {
        return inner.trim();
    }
    trimmed
}
