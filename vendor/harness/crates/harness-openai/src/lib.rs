//! OpenAI Responses API [`Model`] adapter and structured JSON Schema [`Hook`] for [`harness_core`].
//!
//! Supports both authentication modes:
//! - Standard API keys (`https://api.openai.com/v1/responses`) via [`OpenAiResponsesModel::builder`]
//! - OpenAI / ChatGPT OAuth accounts (`https://chatgpt.com/backend-api/codex/responses`, reading
//!   and auto-refreshing OAuth token files such as `~/.codex/auth.json`) via
//!   [`OpenAiResponsesModel::builder_oauth_file`]
//!
//! Supports text and multimodal image inputs (via [`attach_jpeg`] / [`attach_image_data_url`]),
//! strict JSON Schema structured outputs (via [`JsonSchemaHook`]), function tool calls,
//! SSE (`text/event-stream`) and JSON responses, token usage reporting, and bounded error snippets
//! without leaking response bodies or credentials.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use base64::Engine;
use harness_core::error::{HarnessError, Result};
use harness_core::hook::{Hook, HookAction};
use harness_core::model::Model;
use harness_core::state::RunContext;
use harness_core::types::{
    Message, ModelRequest, ModelResponse, Role, StopReason, ToolCall, Usage,
};
use reqwest::{Client, StatusCode, redirect};
use serde_json::{Value, json};
use tokio::sync::Mutex;

mod chat_completions;
pub use chat_completions::{
    DEFAULT_LOCAL_CHAT_COMPLETIONS_URL, OpenAiChatCompletionsBuilder, OpenAiChatCompletionsModel,
};

/// Default OpenAI developer Responses API endpoint (API key auth).
pub const DEFAULT_RESPONSES_URL: &str = "https://api.openai.com/v1/responses";

/// Default ChatGPT / Codex OAuth Responses endpoint.
pub const DEFAULT_CODEX_OAUTH_RESPONSES_URL: &str =
    "https://chatgpt.com/backend-api/codex/responses";

/// Default OpenAI OAuth token refresh endpoint.
pub const DEFAULT_OAUTH_TOKEN_URL: &str = "https://auth.openai.com/oauth/token";

/// OpenAI public OAuth client ID for ChatGPT / Codex CLI accounts.
pub const DEFAULT_OAUTH_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";

/// Default maximum HTTP response size accepted from the provider (2 MiB, generous for SSE streams).
pub const DEFAULT_MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

/// Default per-request HTTP timeout (120 seconds).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);

/// `Message.metadata` key holding an image data URL or HTTPS image URL attached to a user message.
pub const META_IMAGE_DATA_URL: &str = "image_data_url";

/// `ModelRequest.metadata` key holding `{"name": ..., "schema": ...}` for strict structured output.
pub const META_JSON_SCHEMA: &str = "json_schema";

/// `Message.metadata` key populated on assistant responses with the model identifier returned by the API.
pub const META_RESPONSE_MODEL: &str = "response_model";

/// Attach an image URL or `data:` URL to a [`Message`] for multimodal OpenAI Responses input.
pub fn attach_image_data_url(message: Message, data_url: impl Into<String>) -> Message {
    message.with_metadata(META_IMAGE_DATA_URL, Value::String(data_url.into()))
}

/// Base64-encode a JPEG byte slice and attach it to a [`Message`] as a `data:image/jpeg;base64,...` URL.
pub fn attach_jpeg(message: Message, jpeg_bytes: &[u8]) -> Message {
    let encoded = base64::engine::general_purpose::STANDARD.encode(jpeg_bytes);
    attach_image_data_url(message, format!("data:image/jpeg;base64,{encoded}"))
}

/// Read the concrete model identifier returned on an assistant [`Message`], if present.
pub fn response_model(message: &Message) -> Option<&str> {
    message
        .metadata
        .get(META_RESPONSE_MODEL)
        .and_then(Value::as_str)
}

/// Lifecycle [`Hook`] that attaches a strict JSON Schema response format to every [`ModelRequest`].
#[derive(Debug, Clone)]
pub struct JsonSchemaHook {
    name: String,
    schema: Value,
}

impl JsonSchemaHook {
    /// Create a hook requesting strict JSON Schema output under `name`.
    pub fn new(name: impl Into<String>, schema: Value) -> Self {
        Self {
            name: name.into(),
            schema,
        }
    }
}

#[async_trait]
impl Hook for JsonSchemaHook {
    fn name(&self) -> &str {
        "openai_json_schema"
    }

    async fn before_model(
        &self,
        request: &mut ModelRequest,
        _ctx: &RunContext,
    ) -> Result<HookAction> {
        request.metadata.insert(
            META_JSON_SCHEMA.to_owned(),
            json!({
                "name": self.name,
                "schema": self.schema,
            }),
        );
        Ok(HookAction::Continue)
    }
}

/// Parsed OpenAI OAuth token bundle (compatible with `~/.codex/auth.json` and flat token JSON files).
#[derive(Clone)]
struct OAuthTokenBundle {
    access_token: String,
    refresh_token: Option<String>,
    account_id: Option<String>,
    id_token: Option<String>,
    nested_tokens_object: bool,
}

impl OAuthTokenBundle {
    fn parse(raw: &Value) -> Result<Self> {
        if let Some(tokens) = raw.get("tokens").and_then(Value::as_object) {
            let access_token = tokens
                .get("access_token")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    HarnessError::Config(
                        "OpenAI OAuth auth file is missing non-empty `tokens.access_token`".into(),
                    )
                })?
                .to_owned();
            let refresh_token = tokens
                .get("refresh_token")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let account_id = tokens
                .get("account_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let id_token = tokens
                .get("id_token")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            return Ok(Self {
                access_token,
                refresh_token,
                account_id,
                id_token,
                nested_tokens_object: true,
            });
        }

        let access_token = raw
            .get("access_token")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                HarnessError::Config(
                    "OpenAI OAuth auth file is missing `tokens.access_token` or `access_token`"
                        .into(),
                )
            })?
            .to_owned();
        let refresh_token = raw
            .get("refresh_token")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let account_id = raw
            .get("account_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let id_token = raw
            .get("id_token")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        Ok(Self {
            access_token,
            refresh_token,
            account_id,
            id_token,
            nested_tokens_object: false,
        })
    }

    fn is_expiring_soon(&self, skew_secs: u64) -> bool {
        let Some(exp) = jwt_exp_epoch_secs(&self.access_token) else {
            return false;
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        now.saturating_add(skew_secs) >= exp
    }
}

/// File-backed OpenAI OAuth credential manager with automatic refresh and atomic `0o600` persistence.
#[derive(Clone)]
pub struct OAuthFileAuth {
    path: PathBuf,
    token_url: String,
    client_id: String,
    cached: Arc<Mutex<OAuthTokenBundle>>,
}

impl std::fmt::Debug for OAuthFileAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthFileAuth")
            .field("path", &self.path)
            .field("token_url", &self.token_url)
            .field("client_id", &self.client_id)
            .finish_non_exhaustive()
    }
}

impl OAuthFileAuth {
    /// Load an OpenAI OAuth JSON file (such as `~/.codex/auth.json`).
    pub fn from_file(path: impl Into<PathBuf>) -> Result<Self> {
        Self::from_file_with_oauth(path, DEFAULT_OAUTH_TOKEN_URL, DEFAULT_OAUTH_CLIENT_ID)
    }

    /// Load an OpenAI OAuth JSON file with a custom token refresh endpoint and OAuth client ID.
    pub fn from_file_with_oauth(
        path: impl Into<PathBuf>,
        token_url: impl Into<String>,
        client_id: impl Into<String>,
    ) -> Result<Self> {
        let path = path.into();
        let raw_text = std::fs::read_to_string(&path).map_err(|e| {
            HarnessError::Config(format!(
                "failed to read OpenAI OAuth file '{}': {e}",
                path.display()
            ))
        })?;
        let parsed: Value = serde_json::from_str(&raw_text).map_err(|e| {
            HarnessError::Config(format!(
                "invalid JSON in OpenAI OAuth file '{}': {e}",
                path.display()
            ))
        })?;
        let bundle = OAuthTokenBundle::parse(&parsed)?;
        Ok(Self {
            path,
            token_url: token_url.into(),
            client_id: client_id.into(),
            cached: Arc::new(Mutex::new(bundle)),
        })
    }

    /// Path to the OAuth credential file on disk.
    pub fn path(&self) -> &Path {
        &self.path
    }

    async fn resolve_token(
        &self,
        client: &Client,
        force_refresh: bool,
    ) -> Result<(String, Option<String>)> {
        let mut guard = self.cached.lock().await;
        if force_refresh || guard.is_expiring_soon(60) {
            self.refresh_locked(client, &mut guard).await?;
        }
        Ok((guard.access_token.clone(), guard.account_id.clone()))
    }

    async fn refresh_locked(&self, client: &Client, bundle: &mut OAuthTokenBundle) -> Result<()> {
        // Re-read from disk first in case another local process (e.g. Codex CLI) already refreshed.
        if let Ok(raw_text) = std::fs::read_to_string(&self.path)
            && let Ok(parsed) = serde_json::from_str::<Value>(&raw_text)
            && let Ok(disk_bundle) = OAuthTokenBundle::parse(&parsed)
            && disk_bundle.access_token != bundle.access_token
            && !disk_bundle.is_expiring_soon(60)
        {
            *bundle = disk_bundle;
            return Ok(());
        }

        let Some(refresh_token) = bundle.refresh_token.clone() else {
            return Err(HarnessError::Model(
                "OpenAI OAuth access token expired and no refresh_token is available; re-authenticate with `codex login`".into(),
            ));
        };

        let resp = client
            .post(&self.token_url)
            .json(&json!({
                "grant_type": "refresh_token",
                "refresh_token": refresh_token,
                "client_id": self.client_id,
            }))
            .send()
            .await
            .map_err(|e| HarnessError::Model(format!("OpenAI OAuth token refresh failed: {e}")))?;

        let status = resp.status();
        let bytes = resp.bytes().await.map_err(|e| {
            HarnessError::Model(format!("failed reading OpenAI OAuth refresh response: {e}"))
        })?;
        if !status.is_success() {
            let snippet = sanitize_error_snippet(&bytes);
            return Err(HarnessError::Model(format!(
                "OpenAI OAuth token refresh returned HTTP {}: {snippet}",
                status.as_u16()
            )));
        }

        let refreshed: Value = serde_json::from_slice(&bytes).map_err(|e| {
            HarnessError::Model(format!("OpenAI OAuth refresh response was not JSON: {e}"))
        })?;
        let new_access = refreshed
            .get("access_token")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                HarnessError::Model("OpenAI OAuth refresh response missing access_token".into())
            })?
            .to_owned();

        bundle.access_token = new_access;
        if let Some(new_refresh) = refreshed
            .get("refresh_token")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            bundle.refresh_token = Some(new_refresh.to_owned());
        }
        if let Some(new_id) = refreshed
            .get("id_token")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            bundle.id_token = Some(new_id.to_owned());
        }

        let _ = self.persist_bundle(bundle);
        Ok(())
    }

    fn persist_bundle(&self, bundle: &OAuthTokenBundle) -> std::io::Result<()> {
        let mut root = std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .unwrap_or_else(|| json!({}));

        if bundle.nested_tokens_object {
            let obj = root.as_object_mut();
            if let Some(map) = obj {
                let tokens = map
                    .entry("tokens".to_owned())
                    .or_insert_with(|| json!({}));
                if let Some(tmap) = tokens.as_object_mut() {
                    tmap.insert(
                        "access_token".to_owned(),
                        Value::String(bundle.access_token.clone()),
                    );
                    if let Some(rt) = &bundle.refresh_token {
                        tmap.insert("refresh_token".to_owned(), Value::String(rt.clone()));
                    }
                    if let Some(it) = &bundle.id_token {
                        tmap.insert("id_token".to_owned(), Value::String(it.clone()));
                    }
                    if let Some(aid) = &bundle.account_id {
                        tmap.insert("account_id".to_owned(), Value::String(aid.clone()));
                    }
                }
            }
        } else if let Some(map) = root.as_object_mut() {
            map.insert(
                "access_token".to_owned(),
                Value::String(bundle.access_token.clone()),
            );
            if let Some(rt) = &bundle.refresh_token {
                map.insert("refresh_token".to_owned(), Value::String(rt.clone()));
            }
            if let Some(it) = &bundle.id_token {
                map.insert("id_token".to_owned(), Value::String(it.clone()));
            }
            if let Some(aid) = &bundle.account_id {
                map.insert("account_id".to_owned(), Value::String(aid.clone()));
            }
        }

        let serialized = serde_json::to_string_pretty(&root).unwrap_or_default();
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, serialized)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

/// Authentication mechanism used by [`OpenAiResponsesModel`].
#[derive(Clone)]
pub enum OpenAiAuth {
    /// Static OpenAI API key (`sk-...`).
    ApiKey(String),
    /// OpenAI / ChatGPT OAuth credential file (e.g. `~/.codex/auth.json`) with automatic refresh.
    OAuthFile(OAuthFileAuth),
}

impl std::fmt::Debug for OpenAiAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ApiKey(_) => f.write_str("OpenAiAuth::ApiKey(<redacted>)"),
            Self::OAuthFile(oauth) => f.debug_tuple("OpenAiAuth::OAuthFile").field(oauth).finish(),
        }
    }
}

/// Fluent builder for [`OpenAiResponsesModel`].
#[derive(Debug, Clone)]
pub struct OpenAiResponsesBuilder {
    auth: BuilderAuth,
    model: String,
    endpoint: String,
    timeout: Duration,
    max_response_bytes: usize,
    store: bool,
    stream: bool,
    oauth_token_url: String,
    oauth_client_id: String,
}

#[derive(Clone)]
enum BuilderAuth {
    ApiKey(String),
    OAuthFilePath(PathBuf),
    OAuthFile(OAuthFileAuth),
}

impl std::fmt::Debug for BuilderAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ApiKey(_) => f.write_str("ApiKey(<redacted>)"),
            Self::OAuthFilePath(p) => f.debug_tuple("OAuthFilePath").field(p).finish(),
            Self::OAuthFile(o) => f.debug_tuple("OAuthFile").field(o).finish(),
        }
    }
}

impl OpenAiResponsesBuilder {
    /// Override the Responses API endpoint (e.g. a gateway or loopback test server).
    pub fn endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = endpoint.into();
        self
    }

    /// Override the HTTP request timeout (defaults to 120s).
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Override the maximum accepted response body size in bytes (defaults to 2 MiB).
    pub fn max_response_bytes(mut self, max_bytes: usize) -> Self {
        self.max_response_bytes = max_bytes.max(1024);
        self
    }

    /// Control the OpenAI `store` flag (defaults to `false`).
    pub fn store(mut self, store: bool) -> Self {
        self.store = store;
        self
    }

    /// Control whether requests ask for SSE streaming (`stream: true`).
    /// Defaults to `false` for API keys and `true` for OAuth (`chatgpt.com/backend-api/codex/responses`).
    pub fn stream(mut self, stream: bool) -> Self {
        self.stream = stream;
        self
    }

    /// Override the OAuth refresh token endpoint (defaults to `https://auth.openai.com/oauth/token`).
    pub fn oauth_token_url(mut self, url: impl Into<String>) -> Self {
        self.oauth_token_url = url.into();
        self
    }

    /// Override the OAuth client ID used when refreshing tokens.
    pub fn oauth_client_id(mut self, client_id: impl Into<String>) -> Self {
        self.oauth_client_id = client_id.into();
        self
    }

    /// Validate settings and construct the [`OpenAiResponsesModel`].
    pub fn build(self) -> Result<OpenAiResponsesModel> {
        if self.model.trim().is_empty() {
            return Err(HarnessError::Config(
                "OpenAI model name must be non-empty".into(),
            ));
        }
        let auth = match self.auth {
            BuilderAuth::ApiKey(key) => {
                if key.trim().is_empty() {
                    return Err(HarnessError::Config(
                        "OpenAI API key must be non-empty".into(),
                    ));
                }
                OpenAiAuth::ApiKey(key)
            }
            BuilderAuth::OAuthFilePath(path) => OpenAiAuth::OAuthFile(
                OAuthFileAuth::from_file_with_oauth(path, self.oauth_token_url, self.oauth_client_id)?,
            ),
            BuilderAuth::OAuthFile(oauth) => OpenAiAuth::OAuthFile(oauth),
        };
        let client = Client::builder()
            .redirect(redirect::Policy::none())
            .timeout(self.timeout)
            .build()
            .map_err(|e| HarnessError::Model(format!("failed to build HTTP client: {e}")))?;

        Ok(OpenAiResponsesModel {
            client,
            endpoint: self.endpoint,
            auth,
            model: self.model,
            max_response_bytes: self.max_response_bytes,
            store: self.store,
            stream: self.stream,
        })
    }
}

/// OpenAI Responses API adapter implementing [`harness_core::Model`].
#[derive(Clone)]
pub struct OpenAiResponsesModel {
    client: Client,
    endpoint: String,
    auth: OpenAiAuth,
    model: String,
    max_response_bytes: usize,
    store: bool,
    stream: bool,
}

impl std::fmt::Debug for OpenAiResponsesModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAiResponsesModel")
            .field("endpoint", &self.endpoint)
            .field("auth", &self.auth)
            .field("model", &self.model)
            .field("max_response_bytes", &self.max_response_bytes)
            .field("store", &self.store)
            .field("stream", &self.stream)
            .finish_non_exhaustive()
    }
}

impl OpenAiResponsesModel {
    /// Start configuring an [`OpenAiResponsesModel`] with an API key and model name.
    pub fn builder(
        api_key: impl Into<String>,
        model: impl Into<String>,
    ) -> OpenAiResponsesBuilder {
        OpenAiResponsesBuilder {
            auth: BuilderAuth::ApiKey(api_key.into()),
            model: model.into(),
            endpoint: DEFAULT_RESPONSES_URL.to_owned(),
            timeout: DEFAULT_TIMEOUT,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
            store: false,
            stream: false,
            oauth_token_url: DEFAULT_OAUTH_TOKEN_URL.to_owned(),
            oauth_client_id: DEFAULT_OAUTH_CLIENT_ID.to_owned(),
        }
    }

    /// Start configuring an [`OpenAiResponsesModel`] backed by an OpenAI / ChatGPT OAuth
    /// JSON file (such as `~/.codex/auth.json`). Defaults endpoint to
    /// [`DEFAULT_CODEX_OAUTH_RESPONSES_URL`] (`https://chatgpt.com/backend-api/codex/responses`),
    /// `store: false`, and `stream: true`.
    pub fn builder_oauth_file(
        auth_file: impl Into<PathBuf>,
        model: impl Into<String>,
    ) -> OpenAiResponsesBuilder {
        OpenAiResponsesBuilder {
            auth: BuilderAuth::OAuthFilePath(auth_file.into()),
            model: model.into(),
            endpoint: DEFAULT_CODEX_OAUTH_RESPONSES_URL.to_owned(),
            timeout: DEFAULT_TIMEOUT,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
            store: false,
            stream: true,
            oauth_token_url: DEFAULT_OAUTH_TOKEN_URL.to_owned(),
            oauth_client_id: DEFAULT_OAUTH_CLIENT_ID.to_owned(),
        }
    }

    /// Start configuring an [`OpenAiResponsesModel`] from a preloaded [`OAuthFileAuth`].
    pub fn builder_with_oauth(
        oauth: OAuthFileAuth,
        model: impl Into<String>,
    ) -> OpenAiResponsesBuilder {
        OpenAiResponsesBuilder {
            auth: BuilderAuth::OAuthFile(oauth),
            model: model.into(),
            endpoint: DEFAULT_CODEX_OAUTH_RESPONSES_URL.to_owned(),
            timeout: DEFAULT_TIMEOUT,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
            store: false,
            stream: true,
            oauth_token_url: DEFAULT_OAUTH_TOKEN_URL.to_owned(),
            oauth_client_id: DEFAULT_OAUTH_CLIENT_ID.to_owned(),
        }
    }

    /// Construct with default API-key endpoint (`https://api.openai.com/v1/responses`), 120s timeout, and `store: false`.
    pub fn new(api_key: impl Into<String>, model: impl Into<String>) -> Result<Self> {
        Self::builder(api_key, model).build()
    }

    /// Build the OpenAI Responses API JSON payload from a [`ModelRequest`].
    pub fn build_request_body(&self, request: &ModelRequest) -> Value {
        let mut input_items: Vec<Value> = Vec::new();
        for msg in &request.messages {
            match msg.role {
                Role::System => {
                    input_items.push(json!({"role": "developer", "content": msg.content}));
                }
                Role::User => {
                    let mut parts = vec![json!({"type": "input_text", "text": msg.content})];
                    if let Some(image_url) = msg
                        .metadata
                        .get(META_IMAGE_DATA_URL)
                        .and_then(Value::as_str)
                    {
                        parts.push(json!({
                            "type": "input_image",
                            "image_url": image_url
                        }));
                    }
                    input_items.push(json!({"role": "user", "content": parts}));
                }
                Role::Assistant => {
                    if !msg.content.is_empty() {
                        input_items.push(json!({"role": "assistant", "content": msg.content}));
                    }
                    for call in &msg.tool_calls {
                        input_items.push(json!({
                            "type": "function_call",
                            "call_id": call.id,
                            "name": call.name,
                            "arguments": serde_json::to_string(&call.arguments)
                                .unwrap_or_else(|_| "{}".to_owned()),
                        }));
                    }
                }
                Role::Tool => {
                    if let Some(call_id) = &msg.tool_call_id {
                        let output_val = if let Some(image_url) = msg
                            .metadata
                            .get(META_IMAGE_DATA_URL)
                            .and_then(Value::as_str)
                        {
                            let mut parts = Vec::new();
                            if !msg.content.is_empty() {
                                parts.push(json!({"type": "input_text", "text": msg.content}));
                            }
                            parts.push(json!({
                                "type": "input_image",
                                "image_url": image_url,
                            }));
                            Value::Array(parts)
                        } else {
                            Value::String(msg.content.clone())
                        };
                        input_items.push(json!({
                            "type": "function_call_output",
                            "call_id": call_id,
                            "output": output_val,
                        }));
                    }
                }
            }
        }

        let mut body = json!({
            "model": self.model,
            "store": self.store,
            "input": input_items,
        });
        if let Some(obj) = body.as_object_mut() {
            if self.stream {
                obj.insert("stream".into(), Value::Bool(true));
            }
            if let Some(sys) = &request.system_prompt {
                obj.insert("instructions".into(), Value::String(sys.clone()));
            } else if matches!(self.auth, OpenAiAuth::OAuthFile(_)) {
                // ChatGPT Codex Responses endpoint requires `instructions` to be present.
                obj.insert("instructions".into(), Value::String(String::new()));
            }
            if !request.tools.is_empty() {
                let tools: Vec<Value> = request
                    .tools
                    .iter()
                    .map(|t| {
                        json!({
                            "type": "function",
                            "name": t.name,
                            "description": t.description,
                            "parameters": t.parameters,
                        })
                    })
                    .collect();
                obj.insert("tools".into(), Value::Array(tools));
            }
            if let Some(schema_cfg) = request.metadata.get(META_JSON_SCHEMA)
                && let (Some(name), Some(schema)) = (
                    schema_cfg.get("name").and_then(Value::as_str),
                    schema_cfg.get("schema"),
                )
            {
                obj.insert(
                    "text".into(),
                    json!({
                        "format": {
                            "type": "json_schema",
                            "name": name,
                            "strict": true,
                            "schema": schema
                        }
                    }),
                );
            }
        }
        body
    }

    async fn send_once(&self, body: &Value, force_refresh: bool) -> Result<(StatusCode, String, Vec<u8>)> {
        let (bearer, account_id) = match &self.auth {
            OpenAiAuth::ApiKey(key) => (key.clone(), None),
            OpenAiAuth::OAuthFile(oauth) => oauth.resolve_token(&self.client, force_refresh).await?,
        };

        let mut req = self.client.post(&self.endpoint).bearer_auth(&bearer).json(body);
        if let Some(aid) = account_id {
            req = req.header("ChatGPT-Account-ID", aid);
        }
        if self.stream {
            req = req.header("Accept", "text/event-stream");
        }

        let resp = req
            .send()
            .await
            .map_err(|e| HarnessError::Model(format!("OpenAI request failed: {e}")))?;
        let status = resp.status();
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| HarnessError::Model(format!("failed reading OpenAI response: {e}")))?;
        if bytes.len() > self.max_response_bytes {
            return Err(HarnessError::Model(
                "OpenAI response exceeded configured size limit".into(),
            ));
        }
        Ok((status, content_type, bytes.to_vec()))
    }
}

#[async_trait]
impl Model for OpenAiResponsesModel {
    fn name(&self) -> &str {
        &self.model
    }

    async fn complete(&self, request: ModelRequest, _ctx: &RunContext) -> Result<ModelResponse> {
        let body = self.build_request_body(&request);
        let (mut status, mut content_type, mut bytes) = self.send_once(&body, false).await?;

        if status == StatusCode::UNAUTHORIZED && matches!(self.auth, OpenAiAuth::OAuthFile(_)) {
            let (retry_status, retry_ct, retry_bytes) = self.send_once(&body, true).await?;
            status = retry_status;
            content_type = retry_ct;
            bytes = retry_bytes;
        }

        if !status.is_success() {
            let snippet = sanitize_error_snippet(&bytes);
            return Err(HarnessError::Model(format!(
                "OpenAI returned HTTP {}: {snippet}",
                status.as_u16()
            )));
        }

        let parsed: Value = if content_type.contains("text/event-stream")
            || bytes.starts_with(b"event:")
            || bytes.starts_with(b"data:")
        {
            parse_sse_completed_response(&bytes)?
        } else {
            serde_json::from_slice(&bytes).map_err(|e| {
                HarnessError::Model(format!("OpenAI response was not valid JSON: {e}"))
            })?
        };

        let returned_model = parsed
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or(&self.model)
            .to_owned();
        let usage = parsed.get("usage").map(|u| Usage {
            input_tokens: u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0),
            output_tokens: u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0),
        });

        let calls = extract_tool_calls(&parsed);
        let text = extract_output_text(&parsed).unwrap_or_default();
        let mut message = if calls.is_empty() {
            Message::assistant(text)
        } else {
            Message::assistant_with_tool_calls(text, calls)
        };
        message = message.with_metadata(META_RESPONSE_MODEL, Value::String(returned_model));

        let stop_reason = if message.tool_calls.is_empty() {
            StopReason::EndTurn
        } else {
            StopReason::ToolUse
        };
        let mut response = ModelResponse {
            message,
            stop_reason,
            usage,
        };
        if let Some(u) = usage {
            response = response.with_usage(u);
        }
        Ok(response)
    }
}

fn jwt_exp_epoch_secs(token: &str) -> Option<u64> {
    let payload_b64 = token.split('.').nth(1)?;
    let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload_b64)
        .ok()?;
    let val: Value = serde_json::from_slice(&decoded).ok()?;
    val.get("exp").and_then(Value::as_u64)
}

fn parse_sse_completed_response(bytes: &[u8]) -> Result<Value> {
    let raw = String::from_utf8_lossy(bytes);
    let mut completed: Option<Value> = None;
    let mut text_deltas = String::new();
    let mut last_error: Option<String> = None;

    for line in raw.lines() {
        let trimmed = line.trim();
        let Some(data) = trimmed.strip_prefix("data:") else {
            continue;
        };
        let payload = data.trim();
        if payload.is_empty() || payload == "[DONE]" {
            continue;
        }
        let Ok(event) = serde_json::from_str::<Value>(payload) else {
            continue;
        };
        match event.get("type").and_then(Value::as_str) {
            Some("response.completed") | Some("response.done") => {
                if let Some(resp) = event.get("response") {
                    completed = Some(resp.clone());
                }
            }
            Some("response.output_text.delta") => {
                if let Some(delta) = event.get("delta").and_then(Value::as_str) {
                    text_deltas.push_str(delta);
                }
            }
            Some("response.failed") | Some("error") => {
                let msg = event
                    .pointer("/response/error/message")
                    .or_else(|| event.pointer("/error/message"))
                    .or_else(|| event.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("OpenAI stream returned an error");
                last_error = Some(msg.chars().take(240).collect());
            }
            _ => {}
        }
    }

    if let Some(resp) = completed {
        return Ok(resp);
    }
    if let Some(err) = last_error {
        return Err(HarnessError::Model(format!("OpenAI stream failed: {err}")));
    }
    if !text_deltas.is_empty() {
        return Ok(json!({ "output_text": text_deltas }));
    }
    Err(HarnessError::Model(
        "OpenAI SSE stream ended without a response.completed event".into(),
    ))
}

pub(crate) fn sanitize_error_snippet(bytes: &[u8]) -> String {
    let raw = String::from_utf8_lossy(bytes);
    if let Ok(v) = serde_json::from_str::<Value>(&raw)
        && let Some(msg) = v
            .pointer("/error/message")
            .or_else(|| v.get("detail"))
            .and_then(Value::as_str)
    {
        return msg.chars().take(240).collect();
    }
    raw.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(240)
        .collect()
}

fn extract_output_text(response: &Value) -> Option<String> {
    if let Some(text) = response.get("output_text").and_then(Value::as_str)
        && !text.trim().is_empty()
    {
        return Some(text.to_owned());
    }
    let output = response.get("output")?.as_array()?;
    for item in output {
        if item.get("type").and_then(Value::as_str) != Some("message") {
            continue;
        }
        if let Some(content) = item.get("content").and_then(Value::as_array) {
            for part in content {
                if part.get("type").and_then(Value::as_str) == Some("output_text")
                    && let Some(text) = part.get("text").and_then(Value::as_str)
                {
                    return Some(text.to_owned());
                }
            }
        }
    }
    None
}

fn extract_tool_calls(response: &Value) -> Vec<ToolCall> {
    let Some(output) = response.get("output").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut calls = Vec::new();
    for item in output {
        if item.get("type").and_then(Value::as_str) != Some("function_call") {
            continue;
        }
        let Some(call_id) = item.get("call_id").and_then(Value::as_str) else {
            continue;
        };
        let Some(name) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        let arguments = item
            .get("arguments")
            .and_then(Value::as_str)
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
            .unwrap_or_else(|| json!({}));
        calls.push(ToolCall::new(call_id, name, arguments));
    }
    calls
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_core::types::ToolSpec;
    use serde_json::Map;

    #[test]
    fn request_body_encodes_multimodal_tools_and_schema() {
        let model = OpenAiResponsesModel::new("sk-test", "gpt-5.4-mini").unwrap();
        let user_msg = attach_jpeg(Message::user("hello"), &[0xFF, 0xD8, 0xFF, 0xD9]);
        let mut metadata = Map::new();
        metadata.insert(
            META_JSON_SCHEMA.to_owned(),
            json!({"name": "out", "schema": {"type": "object"}}),
        );
        let req = ModelRequest {
            messages: vec![user_msg],
            tools: vec![ToolSpec::new("ping", "Ping", json!({"type": "object"}))],
            system_prompt: Some("Be concise.".into()),
            metadata,
        };
        let body = model.build_request_body(&req);
        assert_eq!(body["model"], "gpt-5.4-mini");
        assert_eq!(body["store"], false);
        assert_eq!(body["instructions"], "Be concise.");
        assert_eq!(body["tools"][0]["name"], "ping");
        assert_eq!(body["text"]["format"]["type"], "json_schema");
        assert!(
            body["input"][0]["content"][1]["image_url"]
                .as_str()
                .unwrap()
                .starts_with("data:image/jpeg;base64,")
        );
    }

    #[test]
    fn request_body_encodes_multimodal_tool_output_image() {
        let model = OpenAiResponsesModel::new("sk-test", "gpt-5.4-mini").unwrap();
        let tool_out = harness_core::types::ToolOutput::text("Captured screenshot")
            .with_metadata(
                META_IMAGE_DATA_URL,
                Value::String("data:image/png;base64,AAAA".to_string()),
            );
        let req = ModelRequest {
            messages: vec![Message::tool_result("call_1", "screenshot", tool_out)],
            tools: vec![],
            system_prompt: None,
            metadata: Map::new(),
        };
        let body = model.build_request_body(&req);
        assert_eq!(body["input"][0]["type"], "function_call_output");
        assert_eq!(body["input"][0]["call_id"], "call_1");
        assert_eq!(body["input"][0]["output"][0]["type"], "input_text");
        assert_eq!(body["input"][0]["output"][0]["text"], "Captured screenshot");
        assert_eq!(body["input"][0]["output"][1]["type"], "input_image");
        assert_eq!(
            body["input"][0]["output"][1]["image_url"],
            "data:image/png;base64,AAAA"
        );
    }

    #[test]
    fn debug_redacts_api_key_and_oauth_tokens() {
        let model = OpenAiResponsesModel::new("sk-secret-do-not-log", "gpt-5.4-mini").unwrap();
        let rendered = format!("{model:?}");
        assert!(!rendered.contains("sk-secret-do-not-log"));
    }

    #[test]
    fn parses_codex_auth_json_and_sse_completed_stream() {
        let auth_json = json!({
            "auth_mode": "chatgpt",
            "tokens": {
                "access_token": "eyJhbGciOiJub25lIn0.eyJleHAiOjQxMDI0NDQ4MDB9.sig",
                "refresh_token": "rt_test",
                "account_id": "acct_123"
            }
        });
        let bundle = OAuthTokenBundle::parse(&auth_json).unwrap();
        assert_eq!(bundle.account_id.as_deref(), Some("acct_123"));
        assert!(!bundle.is_expiring_soon(60));

        let sse = concat!(
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n",
            "event: response.completed\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"model\":\"gpt-5.4-mini\",\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"hello oauth\"}]}],\"usage\":{\"input_tokens\":10,\"output_tokens\":2}}}\n\n"
        );
        let parsed = parse_sse_completed_response(sse.as_bytes()).unwrap();
        assert_eq!(extract_output_text(&parsed).as_deref(), Some("hello oauth"));
        assert_eq!(parsed["usage"]["input_tokens"], 10);
    }

    #[tokio::test]
    #[ignore = "requires local ~/.codex/auth.json OpenAI OAuth session"]
    async fn live_codex_oauth_completion_and_json_schema() {
        let home = std::env::var("HOME").expect("HOME set");
        let auth_file = PathBuf::from(home).join(".codex/auth.json");
        let model_name = std::env::var("HARNESS_OAUTH_MODEL").unwrap_or_else(|_| "gpt-6.2-sol".into());
        let model = OpenAiResponsesModel::builder_oauth_file(&auth_file, &model_name)
            .build()
            .expect("build OAuth model");
        let harness = harness_core::Harness::builder(model)
            .system_prompt("Return strict JSON matching the schema.")
            .hook(JsonSchemaHook::new(
                "ping_check",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["ok", "word"],
                    "properties": {
                        "ok": { "type": "boolean" },
                        "word": { "type": "string" }
                    }
                }),
            ))
            .build()
            .expect("build harness");
        let out = harness
            .run("Reply with ok=true and word='pong'.")
            .await
            .expect("OAuth harness run should succeed");
        let parsed: Value = serde_json::from_str(out.final_message.content.trim())
            .expect("valid strict JSON output");
        assert_eq!(parsed["ok"], true);
        assert_eq!(parsed["word"], "pong");
        println!(
            "LIVE OAUTH OK: model={:?} output={} usage={:?}",
            response_model(&out.final_message),
            parsed,
            out.usage
        );
    }
}
