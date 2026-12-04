//! Example demonstrating live streaming model deltas (thinking + text + tool calls)
//! and live incremental tool progress via `Harness::run_stream`.
//!
//! Run with:
//! `cargo run -p harness --example streaming_agent --features full`

use std::io::Write;
use std::time::Duration;

use harness::adapters::MockModel;
use harness::prelude::*;

#[tokio::main]
async fn main() -> Result<()> {
    let model = MockModel::new()
        .with_stream(vec![
            ModelStreamEvent::ThinkingDelta {
                delta: "I should check the workspace status before summarizing.\n".into(),
            },
            ModelStreamEvent::ToolCallDelta {
                index: 0,
                id: Some("call-scan".into()),
                name: Some("scan_project".into()),
                arguments_delta: Some(r#"{"path":"."}"#.into()),
            },
            ModelStreamEvent::Completed(ModelResponse::tool_calls(
                "",
                vec![ToolCall::new(
                    "call-scan",
                    "scan_project",
                    json!({ "path": "." }),
                )],
            )),
        ])
        .with_text_chunks(["All ", "checks ", "passed — ", "3 crates ready!"]);

    let harness = Harness::builder(model)
        .tool_fn(
            ToolSpec::new(
                "scan_project",
                "Scan workspace crates with live progress updates",
                json!({
                    "type": "object",
                    "properties": { "path": { "type": "string" } }
                }),
            ),
            |_args, ctx| async move {
                ctx.emit_tool_progress_data("Scanning harness-core...", json!({ "step": 1, "total": 3 })).await;
                tokio::time::sleep(Duration::from_millis(20)).await;
                ctx.emit_tool_progress_data("Scanning harness-mcp...", json!({ "step": 2, "total": 3 })).await;
                tokio::time::sleep(Duration::from_millis(20)).await;
                ctx.emit_tool_progress_data("Scanning harness...", json!({ "step": 3, "total": 3 })).await;
                ToolOutput::json(&json!({ "crates": 3, "status": "ok" }))
            },
        )
        .build()?;

    let mut stream = harness.run_stream("Inspect the workspace and report status.");
    while let Some(event) = stream.next().await {
        match event {
            HarnessEvent::ThinkingDelta { delta, .. } => {
                print!("[thinking] {delta}");
                let _ = std::io::stdout().flush();
            }
            HarnessEvent::ToolStarted { call, .. } => {
                println!("[tool:start] {} {}", call.name, call.arguments);
            }
            HarnessEvent::ToolProgress {
                tool_name,
                content,
                data,
                ..
            } => {
                println!("[tool:progress] {tool_name}: {content} ({data:?})");
            }
            HarnessEvent::ToolCompleted { call, output, .. } => {
                println!("[tool:done] {} -> {}", call.name, output.content);
            }
            HarnessEvent::TextDelta { delta, .. } => {
                print!("{delta}");
                let _ = std::io::stdout().flush();
            }
            HarnessEvent::RunCompleted { output, .. } => {
                println!("\n\nFinished in {} turn(s).", output.turns);
            }
            _ => {}
        }
    }

    let _final_output = stream.into_result().await?;
    Ok(())
}
