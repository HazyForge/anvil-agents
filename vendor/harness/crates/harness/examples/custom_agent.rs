//! Example showing how a downstream project extends `harness` with a custom
//! `Model`, `Tool`, `Hook`, `Plugin`, and `SessionStore`.
//!
//! Run with:
//! `cargo run --example custom_agent --features full`

use harness::adapters::InMemoryStore;
use harness::prelude::*;

/// Minimal custom `Model` implementation (replace with your OpenAI/Anthropic/Gemini/Ollama client).
struct DemoModel;

#[async_trait]
impl Model for DemoModel {
    fn name(&self) -> &str {
        "demo/echo-planner"
    }

    async fn complete(&self, request: ModelRequest, _ctx: &RunContext) -> Result<ModelResponse> {
        let last = request.messages.last().expect("at least one message");
        if last.role == Role::User {
            // Ask the harness to invoke the `word_count` tool.
            Ok(ModelResponse::tool_calls(
                "",
                vec![ToolCall::new(
                    "call_1",
                    "word_count",
                    json!({ "text": last.content }),
                )],
            ))
        } else {
            // Summarize the tool output on the next turn.
            Ok(ModelResponse::text(format!(
                "Tool reported: {}",
                last.content
            )))
        }
    }
}

/// Custom lifecycle hook logging each turn and tool invocation.
struct AuditHook;

#[async_trait]
impl Hook for AuditHook {
    fn name(&self) -> &str {
        "audit"
    }

    async fn before_tool(&self, call: &mut ToolCall, ctx: &RunContext) -> Result<ToolHookAction> {
        println!(
            "[audit] session={} turn={} calling tool '{}'",
            ctx.session_id(),
            ctx.turn(),
            call.name
        );
        Ok(ToolHookAction::Continue)
    }
}

/// Reusable plugin bundling a tool and a hook together.
struct TextUtilsPlugin;

impl Plugin for TextUtilsPlugin {
    fn name(&self) -> &str {
        "text-utils"
    }

    fn register(&self, registrar: &mut PluginRegistrar<'_>) -> Result<()> {
        registrar.hook(AuditHook);
        registrar.tool_fn(
            ToolSpec::new(
                "word_count",
                "Count words in a string",
                json!({
                    "type": "object",
                    "properties": { "text": { "type": "string" } },
                    "required": ["text"]
                }),
            ),
            |args, _ctx| async move {
                let text = args["text"].as_str().unwrap_or("");
                let count = text.split_whitespace().count();
                ToolOutput::json(&json!({ "words": count }))
            },
        );
        Ok(())
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let harness = Harness::builder(DemoModel)
        .system_prompt("You are a helpful text-analysis assistant.")
        .session_store(InMemoryStore::new())
        .plugin(TextUtilsPlugin)
        .build()?;

    let output = harness
        .run_session("demo-session", "Rust makes extendable libraries fun")
        .await?;

    println!("Final response ({} turns): {}", output.turns, output.final_message.content);
    Ok(())
}
