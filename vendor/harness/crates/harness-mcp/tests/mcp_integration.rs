use std::sync::Arc;

use harness_core::adapters::MockModel;
use harness_core::prelude::*;
use harness_mcp::McpClient;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig,
    Tool as RmcpTool,
};
use rmcp::service::{RequestContext, RoleServer, ServiceExt};
use rmcp::{ErrorData as McpError, ServerHandler};

#[derive(Clone, Default)]
struct TestMathServer;

impl ServerHandler for TestMathServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("math-mcp", "0.1.0"))
            .with_instructions("Use the math tools for exact arithmetic.")
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListToolsResult, McpError> {
        let mul_schema = json!({
            "type": "object",
            "properties": {
                "a": { "type": "integer" },
                "b": { "type": "integer" }
            },
            "required": ["a", "b"]
        })
        .as_object()
        .unwrap()
        .clone();

        let div_schema = json!({
            "type": "object",
            "properties": {
                "a": { "type": "integer" },
                "b": { "type": "integer" }
            },
            "required": ["a", "b"]
        })
        .as_object()
        .unwrap()
        .clone();

        let structured_schema = json!({
            "type": "object",
            "properties": { "x": { "type": "integer" } },
            "required": ["x"]
        })
        .as_object()
        .unwrap()
        .clone();

        Ok(ListToolsResult::with_all_items(vec![
            RmcpTool::new("multiply", "Multiply two integers", Arc::new(mul_schema)),
            RmcpTool::new("divide", "Divide two integers", Arc::new(div_schema)),
            RmcpTool::new(
                "square_json",
                "Return structured JSON square",
                Arc::new(structured_schema),
            ),
        ]))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResponse, McpError> {
        let args = request.arguments.unwrap_or_default();
        let result = match request.name.as_ref() {
            "multiply" => {
                let a = args.get("a").and_then(Value::as_i64).unwrap_or(0);
                let b = args.get("b").and_then(Value::as_i64).unwrap_or(0);
                CallToolResult::success(vec![ContentBlock::text((a * b).to_string())])
            }
            "divide" => {
                let a = args.get("a").and_then(Value::as_i64).unwrap_or(0);
                let b = args.get("b").and_then(Value::as_i64).unwrap_or(0);
                if b == 0 {
                    CallToolResult::error(vec![ContentBlock::text("division by zero")])
                } else {
                    CallToolResult::success(vec![ContentBlock::text((a / b).to_string())])
                }
            }
            "square_json" => {
                let x = args.get("x").and_then(Value::as_i64).unwrap_or(0);
                CallToolResult::structured(json!({ "input": x, "square": x * x }))
            }
            other => {
                return Err(McpError::invalid_params(
                    format!("unknown tool: {other}"),
                    None,
                ));
            }
        };
        Ok(result.into())
    }
}

async fn spawn_in_memory_mcp_client() -> McpClient {
    let (client_io, server_io) = tokio::io::duplex(16 * 1024);

    tokio::spawn(async move {
        let running = TestMathServer
            .serve(server_io)
            .await
            .expect("in-process MCP server failed to initialize");
        let _ = running.waiting().await;
    });

    McpClient::connect(client_io)
        .await
        .expect("McpClient failed to connect over duplex stream")
}

#[tokio::test]
async fn mcp_and_custom_tools_work_together_with_streaming_events() {
    let mcp = spawn_in_memory_mcp_client().await;
    assert_eq!(mcp.name(), "math-mcp");
    assert_eq!(
        mcp.server_instructions().as_deref(),
        Some("Use the math tools for exact arithmetic.")
    );
    assert_eq!(mcp.tools().len(), 3);

    let model = MockModel::new()
        .with_response(ModelResponse::tool_calls(
            "",
            vec![
                ToolCall::new("c1", "multiply", json!({ "a": 6, "b": 7 })),
                ToolCall::new("c2", "local_format", json!({ "label": "answer" })),
            ],
        ))
        .with_text_chunks(["6 * 7 = ", "42!"]);

    let harness = Harness::builder(model.clone())
        .plugin(&mcp)
        .tool_fn(
            ToolSpec::new("local_format", "User-defined custom tool", json!({"type": "object"})),
            |args, ctx| async move {
                ctx.emit_tool_progress("formatting locally").await;
                Ok(ToolOutput::text(format!(
                    "fmt:{}",
                    args["label"].as_str().unwrap_or("")
                )))
            },
        )
        .build()
        .unwrap();

    let mut stream = harness.run_stream("Compute 6*7 and format locally");
    let mut text_chunks = Vec::new();
    let mut progress_msgs = Vec::new();
    let mut completed_tools = Vec::new();

    while let Some(ev) = stream.next().await {
        match ev {
            HarnessEvent::TextDelta { delta, .. } => text_chunks.push(delta),
            HarnessEvent::ToolProgress {
                tool_name, content, ..
            } => progress_msgs.push((tool_name, content)),
            HarnessEvent::ToolCompleted { call, output, .. } => {
                completed_tools.push((call.name, output.content));
            }
            _ => {}
        }
    }

    let output = stream.into_result().await.unwrap();
    assert_eq!(output.final_message.content, "6 * 7 = 42!");
    assert_eq!(text_chunks, vec!["6 * 7 = ", "42!"]);
    assert_eq!(
        progress_msgs,
        vec![("local_format".to_string(), "formatting locally".to_string())]
    );
    assert_eq!(
        completed_tools,
        vec![
            ("multiply".to_string(), "42".to_string()),
            ("local_format".to_string(), "fmt:answer".to_string()),
        ]
    );

    // Model saw both the 3 MCP tools and the 1 user-defined local tool seamlessly.
    assert_eq!(model.recorded_requests()[0].tools.len(), 4);

    mcp.shutdown().await.unwrap();
}

#[tokio::test]
async fn mcp_client_prefix_and_filter_work_end_to_end() {
    let mcp = spawn_in_memory_mcp_client()
        .await
        .with_name("calculator")
        .with_prefix("calc__")
        .with_filter(|tool| tool.name.as_ref() != "divide");

    assert_eq!(mcp.name(), "calculator");
    assert_eq!(mcp.tools().len(), 2);

    let model = MockModel::new()
        .with_tool_call("c1", "calc__multiply", json!({ "a": 3, "b": 4 }))
        .with_text("12");

    // Move `mcp` directly into `.plugin(mcp)` to verify connection stays alive inside Harness.
    let harness = Harness::builder(model.clone())
        .plugin(mcp)
        .build()
        .unwrap();

    assert!(harness.tools().contains("calc__multiply"));
    assert!(harness.tools().contains("calc__square_json"));
    assert!(!harness.tools().contains("calc__divide"));

    let out = harness.run("3 * 4?").await.unwrap();
    assert_eq!(out.final_message.content, "12");
    assert_eq!(model.recorded_requests()[1].messages[2].content, "12");
}

#[tokio::test]
async fn mcp_tool_error_result_propagates_to_model() {
    let mcp = spawn_in_memory_mcp_client().await;
    let model = MockModel::new()
        .with_tool_call("c1", "divide", json!({ "a": 10, "b": 0 }))
        .with_text("Cannot divide by zero.");

    let harness = Harness::builder(model.clone())
        .plugin(&mcp)
        .build()
        .unwrap();

    let out = harness.run("Divide 10 by 0").await.unwrap();
    assert_eq!(out.final_message.content, "Cannot divide by zero.");

    let tool_msg = &model.recorded_requests()[1].messages[2];
    assert_eq!(tool_msg.role, Role::Tool);
    assert!(tool_msg.is_error);
    assert_eq!(tool_msg.content, "division by zero");

    mcp.shutdown().await.unwrap();
}
