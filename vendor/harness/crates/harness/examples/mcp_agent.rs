//! Example demonstrating `rmcp` MCP server integration with `harness`.
//!
//! Spins up an in-process `rmcp` MCP server over an in-memory duplex stream so the
//! example runs out of the box with no external server binaries required.
//! For external servers, swap `McpClient::connect(duplex)` with:
//! - `McpClient::connect_child_process(tokio::process::Command::new("..."))` (feature `mcp-child-process`)
//! - `McpClient::connect_http("http://localhost:8000/mcp")` (feature `mcp-http`)
//!
//! Run with:
//! `cargo run --example mcp_agent --features full`

use std::sync::Arc;

use harness::adapters::{McpClient, MockModel};
use harness::prelude::*;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig,
    Tool as RmcpTool,
};
use rmcp::service::{RequestContext, RoleServer, ServiceExt};
use rmcp::{ErrorData as McpError, ServerHandler};

#[derive(Clone, Default)]
struct DemoMcpServer;

impl ServerHandler for DemoMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("demo-mcp", "0.1.0"))
            .with_instructions("Provides string utility tools.")
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListToolsResult, McpError> {
        let schema = json!({
            "type": "object",
            "properties": { "text": { "type": "string" } },
            "required": ["text"]
        })
        .as_object()
        .unwrap()
        .clone();

        Ok(ListToolsResult::with_all_items(vec![RmcpTool::new(
            "reverse",
            "Reverse a UTF-8 string",
            Arc::new(schema),
        )]))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResponse, McpError> {
        let args = request.arguments.unwrap_or_default();
        let text = args.get("text").and_then(Value::as_str).unwrap_or("");
        let reversed: String = text.chars().rev().collect();
        Ok(CallToolResult::success(vec![ContentBlock::text(reversed)]).into())
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let (client_io, server_io) = tokio::io::duplex(16 * 1024);

    tokio::spawn(async move {
        if let Ok(running) = DemoMcpServer.serve(server_io).await {
            let _ = running.waiting().await;
        }
    });

    let mcp = McpClient::connect(client_io)
        .await?
        .with_prefix("mcp__");

    println!(
        "Connected to MCP server '{}' with {} tool(s).",
        mcp.name(),
        mcp.tools().len()
    );

    let model = MockModel::new()
        .with_tool_call("call-1", "mcp__reverse", json!({ "text": "harness" }))
        .with_text("Reversed string is 'ssenrah'.");

    let harness = Harness::builder(model)
        .plugin(&mcp)
        .build()?;

    let output = harness.run("Reverse the word 'harness'").await?;
    println!("Final response: {}", output.final_message.content);

    mcp.shutdown().await?;
    Ok(())
}
