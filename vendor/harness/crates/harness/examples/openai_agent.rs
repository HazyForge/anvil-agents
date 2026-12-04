//! Example demonstrating `harness-openai` (`OpenAiResponsesModel` + `JsonSchemaHook`)
//! with custom tools, session memory, and live `HarnessEvent` streaming.
//!
//! Required environment variables:
//! - `OPENAI_API_KEY`: Your OpenAI API key.
//!
//! Optional environment variables:
//! - `OPENAI_MODEL`: Model name (defaults to `gpt-5.4-mini`).
//! - `OPENAI_RESPONSES_URL`: Custom OpenAI Responses API endpoint (e.g. a gateway).
//!
//! Run with:
//! ```bash
//! OPENAI_API_KEY=sk-... cargo run -p harness --example openai_agent --features full
//! ```

use std::io::Write;

use harness::adapters::{InMemoryStore, JsonSchemaHook, OpenAiResponsesModel};
use harness::openai::response_model;
use harness::prelude::*;

#[tokio::main]
async fn main() -> Result<()> {
    let api_key = match std::env::var("OPENAI_API_KEY") {
        Ok(key) if !key.trim().is_empty() => key,
        _ => {
            eprintln!("OPENAI_API_KEY is not set.");
            eprintln!("Usage:");
            eprintln!(
                "  OPENAI_API_KEY=sk-... cargo run -p harness --example openai_agent --features full"
            );
            eprintln!("Optional env vars: OPENAI_MODEL (default: gpt-5.4-mini), OPENAI_RESPONSES_URL");
            std::process::exit(1);
        }
    };

    let model_name = std::env::var("OPENAI_MODEL").unwrap_or_else(|_| "gpt-5.4-mini".to_string());
    let mut model_builder = OpenAiResponsesModel::builder(api_key, model_name);
    if let Ok(endpoint) = std::env::var("OPENAI_RESPONSES_URL")
        && !endpoint.trim().is_empty()
    {
        model_builder = model_builder.endpoint(endpoint);
    }
    let model = model_builder.build()?;

    // -------------------------------------------------------------------------
    // 1. Multi-turn tool-calling agent with live event streaming & memory
    // -------------------------------------------------------------------------
    let tool_harness = Harness::builder(model.clone())
        .system_prompt("You are a concise assistant. Use the calculator tool for arithmetic.")
        .session_store(InMemoryStore::new())
        .tool_fn(
            ToolSpec::new(
                "multiply",
                "Multiply two numbers `a` and `b`",
                json!({
                    "type": "object",
                    "properties": {
                        "a": { "type": "number" },
                        "b": { "type": "number" }
                    },
                    "required": ["a", "b"],
                    "additionalProperties": false
                }),
            ),
            |args, ctx| async move {
                ctx.emit_tool_progress("computing product...").await;
                let a = args["a"].as_f64().unwrap_or(0.0);
                let b = args["b"].as_f64().unwrap_or(0.0);
                ToolOutput::json(&json!({ "product": a * b }))
            },
        )
        .build()?;

    println!("=== 1. Tool-calling run ===");
    let mut stream = tool_harness.run_session_stream(
        "openai-demo",
        "What is 42 * 1337? Show the result in one short sentence.",
    );

    while let Some(event) = stream.next().await {
        match event {
            HarnessEvent::ModelStarted { turn, model, .. } => {
                println!("[turn {turn}] calling {model}...");
            }
            HarnessEvent::ToolStarted { call, .. } => {
                println!("[tool:start] {} {}", call.name, call.arguments);
            }
            HarnessEvent::ToolProgress {
                tool_name, content, ..
            } => {
                println!("[tool:progress] {tool_name}: {content}");
            }
            HarnessEvent::ToolCompleted { call, output, .. } => {
                println!("[tool:done] {} -> {}", call.name, output.content);
            }
            HarnessEvent::TextDelta { delta, .. } => {
                print!("{delta}");
                let _ = std::io::stdout().flush();
            }
            _ => {}
        }
    }

    let output = stream.into_result().await?;
    println!(
        "\n(model={}, turns={}, tokens={} in / {} out)\n",
        response_model(&output.final_message).unwrap_or("unknown"),
        output.turns,
        output.usage.input_tokens,
        output.usage.output_tokens,
    );

    // -------------------------------------------------------------------------
    // 2. Strict structured JSON output via `JsonSchemaHook`
    // -------------------------------------------------------------------------
    let schema = json!({
        "type": "object",
        "properties": {
            "language": { "type": "string" },
            "strengths": {
                "type": "array",
                "items": { "type": "string" }
            }
        },
        "required": ["language", "strengths"],
        "additionalProperties": false
    });

    let structured_harness = Harness::builder(model)
        .system_prompt("Return structured JSON matching the provided schema.")
        .hook(JsonSchemaHook::new("language_profile", schema))
        .build()?;

    println!("=== 2. Structured JSON output (JsonSchemaHook) ===");
    // Note: For multimodal inputs, attach images with:
    //   let msg = harness::openai::attach_jpeg(Message::user("Describe this"), &jpeg_bytes);
    //   structured_harness.run_messages("vision-demo", vec![msg]).await?;
    let structured = structured_harness
        .run("List 3 strengths of Rust for building AI agent harnesses.")
        .await?;
    println!("{}", structured.final_message.content);

    Ok(())
}
