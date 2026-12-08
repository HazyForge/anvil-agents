//! Model Context Protocol (MCP) client plugin and tool proxy for [`harness_core`],
//! backed by [`rmcp`].
//!
//! Connects to any MCP server over any `rmcp` transport (child process stdio,
//! Streamable HTTP, async read/write duplex streams, or custom transports),
//! discovers remote tools via `tools/list`, and mounts them into a
//! [`harness_core::Harness`] as native [`harness_core::Tool`]s alongside any
//! user-defined tools.

use std::sync::Arc;

use async_trait::async_trait;
use harness_core::error::{HarnessError, Result};
use harness_core::plugin::{Plugin, PluginRegistrar};
use harness_core::state::RunContext;
use harness_core::tool::Tool;
use harness_core::types::{ToolOutput, ToolSpec};
use rmcp::model::{
    CallToolRequestParams, CallToolResult, ContentBlock, ResourceContents, Tool as RmcpTool,
};
use rmcp::service::{Peer, RoleClient, RunningService, Service, ServiceExt};
use rmcp::transport::IntoTransport;
use serde_json::{Map, Value};
use tokio::sync::Mutex;

pub use rmcp;

#[async_trait]
trait RunningServiceGuard: Send + Sync {
    async fn close(&mut self) -> Result<()>;
}

#[async_trait]
impl<S> RunningServiceGuard for RunningService<RoleClient, S>
where
    S: Service<RoleClient> + 'static,
{
    async fn close(&mut self) -> Result<()> {
        RunningService::close(self)
            .await
            .map(|_| ())
            .map_err(|err| HarnessError::Mcp(format!("failed to close MCP service: {err}")))
    }
}

struct McpConnection {
    peer: Peer<RoleClient>,
    guard: Option<Mutex<Box<dyn RunningServiceGuard>>>,
}

impl std::fmt::Debug for McpConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpConnection")
            .field("has_guard", &self.guard.is_some())
            .finish()
    }
}

impl McpConnection {
    fn from_peer(peer: Peer<RoleClient>) -> Self {
        Self { peer, guard: None }
    }

    fn from_running<S>(running: RunningService<RoleClient, S>) -> Self
    where
        S: Service<RoleClient> + 'static,
    {
        let peer = running.peer().clone();
        Self {
            peer,
            guard: Some(Mutex::new(Box::new(running))),
        }
    }

    async fn shutdown(&self) -> Result<()> {
        if let Some(guard) = &self.guard {
            guard.lock().await.close().await?;
        }
        Ok(())
    }
}

/// Internal state wrapper keeping active MCP connections alive for the lifetime of a `Harness`
/// even when an MCP server exposes zero tools.
#[derive(Default)]
struct McpConnectionKeepAlive {
    connections: Vec<Arc<McpConnection>>,
}

/// A single MCP remote tool proxied as a [`harness_core::Tool`].
#[derive(Clone)]
pub struct McpTool {
    conn: Arc<McpConnection>,
    remote_name: String,
    exposed_name: String,
    tool: RmcpTool,
}

impl std::fmt::Debug for McpTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpTool")
            .field("remote_name", &self.remote_name)
            .field("exposed_name", &self.exposed_name)
            .finish()
    }
}

impl McpTool {
    fn new(conn: Arc<McpConnection>, tool: RmcpTool, prefix: Option<&str>) -> Self {
        let remote_name = tool.name.to_string();
        let exposed_name = match prefix {
            Some(prefix) => format!("{prefix}{remote_name}"),
            None => remote_name.clone(),
        };
        Self {
            conn,
            remote_name,
            exposed_name,
            tool,
        }
    }

    /// Original tool name advertised by the MCP server.
    pub fn remote_name(&self) -> &str {
        &self.remote_name
    }

    /// Tool name exposed to the model (including any configured prefix).
    pub fn exposed_name(&self) -> &str {
        &self.exposed_name
    }

    /// Raw [`rmcp::model::Tool`] metadata advertised by the MCP server.
    pub fn raw(&self) -> &RmcpTool {
        &self.tool
    }
}

#[async_trait]
impl Tool for McpTool {
    fn spec(&self) -> ToolSpec {
        let description = self
            .tool
            .description
            .as_deref()
            .unwrap_or_default()
            .to_string();
        let parameters = Value::Object((*self.tool.input_schema).clone());
        ToolSpec::new(self.exposed_name.clone(), description, parameters)
    }

    async fn execute(&self, args: Value, _ctx: &RunContext) -> Result<ToolOutput> {
        let arguments = match args {
            Value::Object(map) => Some(map),
            Value::Null => None,
            other => {
                return Err(HarnessError::ToolExecution {
                    name: self.exposed_name.clone(),
                    message: format!(
                        "MCP tools require a JSON object for arguments, got {other}"
                    ),
                });
            }
        };

        let mut params = CallToolRequestParams::new(self.remote_name.clone());
        if let Some(arguments) = arguments {
            params = params.with_arguments(arguments);
        }

        let result = self
            .conn
            .peer
            .call_tool(params)
            .await
            .map_err(|err| HarnessError::ToolExecution {
                name: self.exposed_name.clone(),
                message: err.to_string(),
            })?;

        Ok(convert_call_tool_result(&self.remote_name, result))
    }
}

/// Connected MCP client that discovers remote tools and mounts them into a
/// [`harness_core::Harness`] as a [`Plugin`].
///
/// Cloning `McpClient` shares the underlying connection. Installing it via
/// [`harness_core::HarnessBuilder::plugin`] keeps the connection alive for the
/// lifetime of the [`harness_core::Harness`]; call [`Self::shutdown`] to close
/// the session gracefully.
#[derive(Clone, Debug)]
pub struct McpClient {
    conn: Arc<McpConnection>,
    name: String,
    prefix: Option<String>,
    tools: Vec<McpTool>,
}

impl McpClient {
    /// Connect to an MCP server over any `rmcp` transport using the default client handler,
    /// then discover all advertised tools via `tools/list`.
    pub async fn connect<T, E, A>(transport: T) -> Result<Self>
    where
        T: IntoTransport<RoleClient, E, A>,
        E: std::error::Error + Send + Sync + 'static,
    {
        Self::connect_with_service((), transport).await
    }

    /// Connect to an MCP server with a custom `rmcp` client [`Service`] / [`rmcp::ClientHandler`].
    pub async fn connect_with_service<S, T, E, A>(service: S, transport: T) -> Result<Self>
    where
        S: Service<RoleClient> + 'static,
        T: IntoTransport<RoleClient, E, A>,
        E: std::error::Error + Send + Sync + 'static,
    {
        let running = service
            .serve(transport)
            .await
            .map_err(|err| HarnessError::Mcp(format!("failed to initialize MCP client: {err}")))?;
        Self::from_running_service(running).await
    }

    /// Wrap an already-initialized [`RunningService`] and discover its advertised tools.
    pub async fn from_running_service<S>(running: RunningService<RoleClient, S>) -> Result<Self>
    where
        S: Service<RoleClient> + 'static,
    {
        let conn = Arc::new(McpConnection::from_running(running));
        Self::from_connection(conn).await
    }

    /// Wrap an existing [`Peer<RoleClient>`] without taking ownership of its service lifecycle.
    pub async fn from_peer(peer: Peer<RoleClient>) -> Result<Self> {
        let conn = Arc::new(McpConnection::from_peer(peer));
        Self::from_connection(conn).await
    }

    /// Spawn a local stdio MCP server process and connect to it
    /// (requires feature `child-process`).
    #[cfg(feature = "child-process")]
    pub async fn connect_child_process(command: tokio::process::Command) -> Result<Self> {
        Self::connect_child_process_with_service((), command).await
    }

    /// Spawn a local stdio MCP server process and connect with a custom `rmcp`
    /// client [`Service`] / [`rmcp::ClientHandler`] (for example a [`rmcp::model::ClientConfig`]
    /// specifying `clientInfo`) (requires feature `child-process`).
    #[cfg(feature = "child-process")]
    pub async fn connect_child_process_with_service<S>(
        service: S,
        command: tokio::process::Command,
    ) -> Result<Self>
    where
        S: Service<RoleClient> + 'static,
    {
        let transport = rmcp::transport::TokioChildProcess::new(command).map_err(|err| {
            HarnessError::Mcp(format!("failed to spawn MCP child process: {err}"))
        })?;
        Self::connect_with_service(service, transport).await
    }

    /// Connect to a remote Streamable HTTP MCP server at `uri`
    /// (requires feature `http`).
    #[cfg(feature = "http")]
    pub async fn connect_http(uri: impl Into<Arc<str>>) -> Result<Self> {
        Self::connect_http_with_service((), uri).await
    }

    /// Connect to a remote Streamable HTTP MCP server at `uri` with a custom `rmcp`
    /// client [`Service`] / [`rmcp::ClientHandler`] (requires feature `http`).
    #[cfg(feature = "http")]
    pub async fn connect_http_with_service<S>(service: S, uri: impl Into<Arc<str>>) -> Result<Self>
    where
        S: Service<RoleClient> + 'static,
    {
        let transport =
            rmcp::transport::streamable_http_client::StreamableHttpClientTransport::from_uri(uri);
        Self::connect_with_service(service, transport).await
    }

    /// Connect to a remote Streamable HTTP MCP server with custom transport configuration
    /// (requires feature `http`).
    #[cfg(feature = "http")]
    pub async fn connect_http_with_config(
        config: rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig,
    ) -> Result<Self> {
        let transport =
            rmcp::transport::streamable_http_client::StreamableHttpClientTransport::from_config(
                config,
            );
        Self::connect(transport).await
    }

    async fn from_connection(conn: Arc<McpConnection>) -> Result<Self> {
        let default_name = conn
            .peer
            .peer_info()
            .and_then(|info| info.server_info.as_ref().map(|s| s.name.clone()))
            .unwrap_or_else(|| "mcp".to_string());

        let mut client = Self {
            conn,
            name: default_name,
            prefix: None,
            tools: Vec::new(),
        };
        client.refresh_tools().await?;
        Ok(client)
    }

    /// Override the plugin name reported for this MCP client.
    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    /// Prefix every exposed tool name (for example `"github__"`) to avoid collisions
    /// when mounting multiple MCP servers in the same [`harness_core::Harness`].
    pub fn with_prefix(mut self, prefix: impl Into<String>) -> Self {
        let prefix = prefix.into();
        for tool in &mut self.tools {
            tool.exposed_name = format!("{prefix}{}", tool.remote_name);
        }
        self.prefix = Some(prefix);
        self
    }

    /// Retain only tools matching `predicate`.
    pub fn with_filter(mut self, mut predicate: impl FnMut(&RmcpTool) -> bool) -> Self {
        self.tools.retain(|tool| predicate(&tool.tool));
        self
    }

    /// Re-query `tools/list` on the connected server and refresh discovered tools.
    pub async fn refresh_tools(&mut self) -> Result<()> {
        let remote_tools = self
            .conn
            .peer
            .list_all_tools()
            .await
            .map_err(|err| HarnessError::Mcp(format!("failed to list MCP tools: {err}")))?;

        let prefix = self.prefix.as_deref();
        self.tools = remote_tools
            .into_iter()
            .map(|tool| McpTool::new(Arc::clone(&self.conn), tool, prefix))
            .collect();
        Ok(())
    }

    /// Discovered tools ready to be registered with a [`harness_core::Harness`].
    pub fn tools(&self) -> &[McpTool] {
        &self.tools
    }

    /// Access the underlying `rmcp` [`Peer<RoleClient>`] directly for resources,
    /// prompts, subscriptions, or custom protocol calls.
    pub fn peer(&self) -> &Peer<RoleClient> {
        &self.conn.peer
    }

    /// Call a remote MCP tool directly and receive the typed [`CallToolResult`]
    /// (including `content`, `structured_content`, `meta`, and `is_error`).
    pub async fn call_tool(
        &self,
        name: impl Into<String>,
        arguments: Option<Map<String, Value>>,
    ) -> Result<CallToolResult> {
        let tool_name = name.into();
        let mut params = CallToolRequestParams::new(tool_name.clone());
        if let Some(arguments) = arguments {
            params = params.with_arguments(arguments);
        }
        self.conn
            .peer
            .call_tool(params)
            .await
            .map_err(|err| HarnessError::ToolExecution {
                name: tool_name,
                message: err.to_string(),
            })
    }

    /// Optional server-supplied instructions advertised during MCP initialization.
    pub fn server_instructions(&self) -> Option<String> {
        self.conn
            .peer
            .peer_info()
            .and_then(|info| info.instructions.clone())
    }

    /// Gracefully close the underlying MCP connection if owned by this client.
    pub async fn shutdown(&self) -> Result<()> {
        self.conn.shutdown().await
    }

    fn register_into(&self, registrar: &mut PluginRegistrar<'_>) {
        // Keep the connection alive in harness state even if the server exposes 0 tools.
        if registrar
            .state()
            .write::<McpConnectionKeepAlive, _>(|keep| {
                keep.connections.push(Arc::clone(&self.conn));
            })
            .is_none()
        {
            registrar.state().insert(McpConnectionKeepAlive {
                connections: vec![Arc::clone(&self.conn)],
            });
        }

        for tool in &self.tools {
            registrar.tool(tool.clone());
        }
    }
}

impl Plugin for McpClient {
    fn name(&self) -> &str {
        &self.name
    }

    fn register(&self, registrar: &mut PluginRegistrar<'_>) -> Result<()> {
        self.register_into(registrar);
        Ok(())
    }
}

impl Plugin for &McpClient {
    fn name(&self) -> &str {
        &self.name
    }

    fn register(&self, registrar: &mut PluginRegistrar<'_>) -> Result<()> {
        self.register_into(registrar);
        Ok(())
    }
}

const MAX_MCP_IMAGE_BASE64_BYTES: usize = 6 * 1024 * 1024;

fn convert_call_tool_result(remote_name: &str, result: CallToolResult) -> ToolOutput {
    let mut parts = Vec::with_capacity(result.content.len());
    let mut image_data_url: Option<String> = None;
    for block in &result.content {
        if image_data_url.is_none()
            && let ContentBlock::Image(image) = block
            && !image.data.is_empty()
            && image.data.len() <= MAX_MCP_IMAGE_BASE64_BYTES
        {
            let mime = if image.mime_type.trim().is_empty() {
                "image/png"
            } else {
                image.mime_type.trim()
            };
            image_data_url = Some(format!("data:{mime};base64,{}", image.data));
        }
        parts.push(render_content_block(block));
    }

    let mut content = parts.join("\n");
    if content.is_empty()
        && let Some(structured) = &result.structured_content
    {
        content = serde_json::to_string(structured).unwrap_or_default();
    }

    let mut metadata = Map::new();
    metadata.insert(
        "mcp_tool".to_string(),
        Value::String(remote_name.to_string()),
    );
    if let Some(url) = image_data_url {
        metadata.insert("image_data_url".to_string(), Value::String(url));
    }
    if let Some(structured) = result.structured_content {
        metadata.insert("structured_content".to_string(), structured);
    }
    if let Some(meta) = result.meta
        && let Ok(meta_val) = serde_json::to_value(meta)
    {
        metadata.insert("mcp_meta".to_string(), meta_val);
    }

    ToolOutput {
        content,
        is_error: result.is_error.unwrap_or(false),
        metadata,
    }
}

fn render_content_block(block: &ContentBlock) -> String {
    match block {
        ContentBlock::Text(text) => text.text.clone(),
        ContentBlock::Resource(embedded) => match &embedded.resource {
            ResourceContents::TextResourceContents { text, .. } => text.clone(),
            ResourceContents::BlobResourceContents {
                uri,
                mime_type,
                blob,
                ..
            } => format!(
                "[binary resource: {uri} ({}, {} bytes base64)]",
                mime_type.as_deref().unwrap_or("application/octet-stream"),
                blob.len()
            ),
            other => serde_json::to_string(other).unwrap_or_default(),
        },
        ContentBlock::ResourceLink(link) => {
            format!("[resource link: {} ({})]", link.name, link.uri)
        }
        ContentBlock::Image(image) => format!(
            "[image: {} ({} bytes base64)]",
            image.mime_type,
            image.data.len()
        ),
        ContentBlock::Audio(audio) => format!(
            "[audio: {} ({} bytes base64)]",
            audio.mime_type,
            audio.data.len()
        ),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}
