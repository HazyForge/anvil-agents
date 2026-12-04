use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use anvil_tools::{CapabilityKind, HarnessFactoryId, ToolDescriptor};
use async_trait::async_trait;
use harness::openai::response_model;
use harness::prelude::*;
use tokio::sync::broadcast;

use crate::outbound::OutboundBusEvent;
use crate::types::CategorizerEvent;

/// Target event bus for real mini-factory capability & hook telemetry.
#[derive(Clone)]
pub enum CapabilitySink {
    Categorizer(broadcast::Sender<CategorizerEvent>),
    Outbound(broadcast::Sender<OutboundBusEvent>),
}

impl CapabilitySink {
    pub fn started(
        &self,
        factory: HarnessFactoryId,
        call_id: &str,
        invocation_id: &str,
        capability_name: &str,
        capability_kind: CapabilityKind,
        arguments_summary: String,
    ) {
        let kind_str = capability_kind_str(capability_kind).to_string();
        match self {
            Self::Categorizer(tx) => {
                let _ = tx.send(CategorizerEvent::FactoryCapabilityStarted {
                    factory_id: factory.as_str().to_string(),
                    call_id: call_id.to_string(),
                    invocation_id: invocation_id.to_string(),
                    capability_name: capability_name.to_string(),
                    capability_kind: kind_str,
                    arguments_summary,
                });
            }
            Self::Outbound(tx) => {
                let _ = tx.send(OutboundBusEvent::FactoryCapabilityStarted {
                    factory_id: factory.as_str().to_string(),
                    call_id: call_id.to_string(),
                    invocation_id: invocation_id.to_string(),
                    capability_name: capability_name.to_string(),
                    capability_kind: kind_str,
                    arguments_summary,
                });
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn completed(
        &self,
        factory: HarnessFactoryId,
        call_id: &str,
        invocation_id: &str,
        capability_name: &str,
        capability_kind: CapabilityKind,
        success: bool,
        result_summary: String,
    ) {
        let kind_str = capability_kind_str(capability_kind).to_string();
        match self {
            Self::Categorizer(tx) => {
                let _ = tx.send(CategorizerEvent::FactoryCapabilityCompleted {
                    factory_id: factory.as_str().to_string(),
                    call_id: call_id.to_string(),
                    invocation_id: invocation_id.to_string(),
                    capability_name: capability_name.to_string(),
                    capability_kind: kind_str,
                    success,
                    result_summary,
                });
            }
            Self::Outbound(tx) => {
                let _ = tx.send(OutboundBusEvent::FactoryCapabilityCompleted {
                    factory_id: factory.as_str().to_string(),
                    call_id: call_id.to_string(),
                    invocation_id: invocation_id.to_string(),
                    capability_name: capability_name.to_string(),
                    capability_kind: kind_str,
                    success,
                    result_summary,
                });
            }
        }
    }
}

pub fn capability_kind_str(kind: CapabilityKind) -> &'static str {
    match kind {
        CapabilityKind::Tool => "tool",
        CapabilityKind::Hook => "hook",
        CapabilityKind::Contract => "contract",
    }
}

/// Emit a deterministic non-LLM capability step (prompt contract injection or strict post-parse)
/// referencing its exact [`ToolDescriptor`] from `#[derive(AnvilToolCatalog)]`.
pub fn emit_capability_step(
    sink: Option<&CapabilitySink>,
    factory: HarnessFactoryId,
    call_id: &str,
    descriptor: ToolDescriptor,
    arguments_summary: String,
    success: bool,
    result_summary: String,
) {
    let Some(sink) = sink else { return };
    let inv_id = format!("{call_id}:{}", descriptor.name);
    sink.started(
        factory,
        call_id,
        &inv_id,
        descriptor.name,
        descriptor.kind,
        arguments_summary,
    );
    sink.completed(
        factory,
        call_id,
        &inv_id,
        descriptor.name,
        descriptor.kind,
        success,
        result_summary,
    );
}

/// Real [`harness::Hook`] attached to every mini Rust `Harness` factory
/// (`Categorizer`, `General Q`, `? Lookback`, `Outbound Composer`).
///
/// - Observes `before_model` / `after_model` / `on_error` for the factory's model-turn hook tile
///   (e.g., `CategorizerCapability::JsonSchemaGuard`, `GeneralQCapability::GeneralQTurnHook`, etc.).
/// - Automatically observes `before_tool` / `after_tool` for ANY `harness::Tool` added to that
///   mini factory now or in the future—zero extra wiring required!
pub struct MiniFactoryCapabilityHook {
    factory: HarnessFactoryId,
    call_id: String,
    model_hook_capability: ToolDescriptor,
    sink: CapabilitySink,
    turn_seq: AtomicU64,
    model_inflight: AtomicBool,
}

impl MiniFactoryCapabilityHook {
    pub fn new(
        factory: HarnessFactoryId,
        call_id: impl Into<String>,
        model_hook_capability: ToolDescriptor,
        sink: CapabilitySink,
    ) -> Self {
        Self {
            factory,
            call_id: call_id.into(),
            model_hook_capability,
            sink,
            turn_seq: AtomicU64::new(0),
            model_inflight: AtomicBool::new(false),
        }
    }

    fn current_model_invocation_id(&self) -> String {
        let turn = self.turn_seq.load(Ordering::Relaxed).max(1);
        format!("{}:{}:t{turn}", self.call_id, self.model_hook_capability.name)
    }
}

#[async_trait]
impl Hook for MiniFactoryCapabilityHook {
    fn name(&self) -> &str {
        self.model_hook_capability.name
    }

    async fn before_model(
        &self,
        request: &mut ModelRequest,
        _ctx: &RunContext,
    ) -> harness::Result<HookAction> {
        let turn = self.turn_seq.fetch_add(1, Ordering::Relaxed) + 1;
        self.model_inflight.store(true, Ordering::Relaxed);
        let inv_id = format!("{}:{}:t{turn}", self.call_id, self.model_hook_capability.name);
        let has_schema = request.metadata.contains_key("response_format");
        let summary = format!(
            "turn {turn} · {} msg · {} tool(s){}",
            request.messages.len(),
            request.tools.len(),
            if has_schema { " · strict JSON schema" } else { "" }
        );
        self.sink.started(
            self.factory,
            &self.call_id,
            &inv_id,
            self.model_hook_capability.name,
            self.model_hook_capability.kind,
            summary,
        );
        Ok(HookAction::Continue)
    }

    async fn after_model(
        &self,
        response: &mut ModelResponse,
        _ctx: &RunContext,
    ) -> harness::Result<HookAction> {
        self.model_inflight.store(false, Ordering::Relaxed);
        let inv_id = self.current_model_invocation_id();
        let model_name = response_model(&response.message).unwrap_or("model");
        let usage = response
            .usage
            .as_ref()
            .map(|u| format!(" ({} in / {} out)", u.input_tokens, u.output_tokens))
            .unwrap_or_default();
        let summary = format!("{model_name} · {:?}{usage}", response.stop_reason);
        self.sink.completed(
            self.factory,
            &self.call_id,
            &inv_id,
            self.model_hook_capability.name,
            self.model_hook_capability.kind,
            true,
            summary,
        );
        Ok(HookAction::Continue)
    }

    async fn before_tool(
        &self,
        call: &mut ToolCall,
        _ctx: &RunContext,
    ) -> harness::Result<ToolHookAction> {
        let args = call.arguments.to_string();
        let clipped: String = args.chars().take(120).collect();
        self.sink.started(
            self.factory,
            &self.call_id,
            &call.id,
            &call.name,
            CapabilityKind::Tool,
            clipped,
        );
        Ok(ToolHookAction::Continue)
    }

    async fn after_tool(
        &self,
        call: &ToolCall,
        output: &mut ToolOutput,
        _ctx: &RunContext,
    ) -> harness::Result<HookAction> {
        let clipped: String = output.content.chars().take(140).collect();
        self.sink.completed(
            self.factory,
            &self.call_id,
            &call.id,
            &call.name,
            CapabilityKind::Tool,
            !output.is_error,
            clipped,
        );
        Ok(HookAction::Continue)
    }

    async fn on_error(&self, error: &HarnessError, _ctx: &RunContext) {
        if self.model_inflight.swap(false, Ordering::Relaxed) {
            let inv_id = self.current_model_invocation_id();
            let clipped: String = error.to_string().chars().take(140).collect();
            self.sink.completed(
                self.factory,
                &self.call_id,
                &inv_id,
                self.model_hook_capability.name,
                self.model_hook_capability.kind,
                false,
                clipped,
            );
        }
    }
}
