use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Map, Value};
use tokio::sync::oneshot;
use tokio::task::JoinSet;

use crate::config::HarnessConfig;
use crate::error::{HarnessError, Result};
use crate::event::{
    EventSender, EventStream, HarnessEvent, ModelStreamEvent, event_channel, next_stream_item,
};
use crate::hook::{Hook, HookRegistry};
use crate::memory::SessionStore;
use crate::model::Model;
use crate::plugin::{Plugin, PluginRegistrar};
use crate::state::{RunContext, State};
use crate::tool::{Tool, ToolRegistry};
use crate::types::{
    Message, ModelRequest, ModelResponse, RunOutput, ToolCall, ToolOutput, ToolSpec, Usage,
};

static EPHEMERAL_SESSION_SEQ: AtomicU64 = AtomicU64::new(1);

/// The core extendable async AI agent harness.
///
/// Orchestrates the prompt -> model -> tool execution -> hook lifecycle loop,
/// supporting both single-shot runs (`run`, `run_session`) and real-time event
/// streaming (`run_stream`, `run_session_stream`, `run_with_events`).
///
/// `Harness` is cheaply [`Clone`]able (backed by `Arc`s).
#[derive(Clone)]
pub struct Harness {
    model: Arc<dyn Model>,
    tools: Arc<ToolRegistry>,
    hooks: Arc<HookRegistry>,
    session_store: Option<Arc<dyn SessionStore>>,
    state: State,
    config: HarnessConfig,
}

impl std::fmt::Debug for Harness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Harness")
            .field("model", &self.model.name())
            .field("tools", &self.tools)
            .field("hooks", &self.hooks)
            .field("has_session_store", &self.session_store.is_some())
            .field("state", &self.state)
            .field("config", &self.config)
            .finish()
    }
}

impl Harness {
    /// Start building a [`Harness`] backed by the given [`Model`].
    pub fn builder(model: impl Model + 'static) -> HarnessBuilder {
        HarnessBuilder::new(Arc::new(model))
    }

    /// Start building a [`Harness`] backed by a shared [`Model`] trait object.
    pub fn builder_arc(model: Arc<dyn Model>) -> HarnessBuilder {
        HarnessBuilder::new(model)
    }

    /// Access the configured [`HarnessConfig`].
    pub fn config(&self) -> &HarnessConfig {
        &self.config
    }

    /// Access the underlying [`Model`].
    pub fn model(&self) -> &Arc<dyn Model> {
        &self.model
    }

    /// Access the registered [`ToolRegistry`].
    pub fn tools(&self) -> &ToolRegistry {
        &self.tools
    }

    /// Access the registered [`HookRegistry`].
    pub fn hooks(&self) -> &HookRegistry {
        &self.hooks
    }

    /// Access the shared [`State`] container.
    pub fn state(&self) -> &State {
        &self.state
    }

    /// Run a single user prompt in an ephemeral session.
    pub async fn run(&self, input: impl Into<String>) -> Result<RunOutput> {
        let id = next_ephemeral_session_id();
        self.run_messages_internal(id, vec![Message::user(input)], false, None)
            .await
    }

    /// Run a user prompt within a named session.
    ///
    /// If a [`SessionStore`] is configured, prior conversation history is loaded
    /// before the run and updated history is persisted upon completion.
    pub async fn run_session(
        &self,
        session_id: impl Into<String>,
        input: impl Into<String>,
    ) -> Result<RunOutput> {
        self.run_messages_internal(session_id.into(), vec![Message::user(input)], true, None)
            .await
    }

    /// Run starting from an explicit list of messages for a session.
    ///
    /// If a [`SessionStore`] is configured, prior history is prepended before
    /// `new_messages` and the combined history is persisted upon completion.
    pub async fn run_messages(
        &self,
        session_id: impl Into<String>,
        new_messages: Vec<Message>,
    ) -> Result<RunOutput> {
        self.run_messages_internal(session_id.into(), new_messages, true, None)
            .await
    }

    /// Run an ephemeral prompt while streaming live [`HarnessEvent`]s to `events`.
    pub async fn run_with_events(
        &self,
        input: impl Into<String>,
        events: EventSender,
    ) -> Result<RunOutput> {
        let id = next_ephemeral_session_id();
        self.run_messages_internal(id, vec![Message::user(input)], false, Some(events))
            .await
    }

    /// Run a named session prompt while streaming live [`HarnessEvent`]s to `events`.
    pub async fn run_session_with_events(
        &self,
        session_id: impl Into<String>,
        input: impl Into<String>,
        events: EventSender,
    ) -> Result<RunOutput> {
        self.run_messages_internal(
            session_id.into(),
            vec![Message::user(input)],
            true,
            Some(events),
        )
        .await
    }

    /// Run explicit session messages while streaming live [`HarnessEvent`]s to `events`.
    pub async fn run_messages_with_events(
        &self,
        session_id: impl Into<String>,
        new_messages: Vec<Message>,
        events: EventSender,
    ) -> Result<RunOutput> {
        self.run_messages_internal(session_id.into(), new_messages, true, Some(events))
            .await
    }

    /// Spawn an ephemeral streaming run and return an [`EventStream`] of live [`HarnessEvent`]s.
    pub fn run_stream(&self, input: impl Into<String>) -> EventStream {
        let id = next_ephemeral_session_id();
        self.spawn_stream_run(id, vec![Message::user(input)], false)
    }

    /// Spawn a named-session streaming run and return an [`EventStream`] of live [`HarnessEvent`]s.
    pub fn run_session_stream(
        &self,
        session_id: impl Into<String>,
        input: impl Into<String>,
    ) -> EventStream {
        self.spawn_stream_run(session_id.into(), vec![Message::user(input)], true)
    }

    /// Spawn a streaming run from explicit messages and return an [`EventStream`].
    pub fn run_messages_stream(
        &self,
        session_id: impl Into<String>,
        new_messages: Vec<Message>,
    ) -> EventStream {
        self.spawn_stream_run(session_id.into(), new_messages, true)
    }

    fn spawn_stream_run(
        &self,
        session_id: String,
        new_messages: Vec<Message>,
        use_store: bool,
    ) -> EventStream {
        let (tx, rx) = event_channel(self.config.event_buffer_size);
        let (result_tx, result_rx) = oneshot::channel();
        let harness = self.clone();

        tokio::spawn(async move {
            let result = harness
                .run_messages_internal(session_id, new_messages, use_store, Some(tx))
                .await;
            let _ = result_tx.send(result);
        });

        EventStream::new(rx, result_rx)
    }

    async fn run_messages_internal(
        &self,
        session_id: String,
        new_messages: Vec<Message>,
        use_store: bool,
        events: Option<EventSender>,
    ) -> Result<RunOutput> {
        let base_ctx = RunContext::new(session_id.clone(), self.state.clone())
            .with_events(events.clone());
        let mut last_turn = 0usize;

        emit_event(
            &events,
            HarnessEvent::RunStarted {
                session_id: session_id.clone(),
            },
        )
        .await;

        match self
            .execute_loop(
                session_id.clone(),
                new_messages,
                use_store,
                &base_ctx,
                &events,
                &mut last_turn,
            )
            .await
        {
            Ok(output) => {
                emit_event(
                    &events,
                    HarnessEvent::RunCompleted {
                        session_id,
                        output: output.clone(),
                    },
                )
                .await;
                Ok(output)
            }
            Err(err) => {
                let err_ctx = base_ctx.with_turn(last_turn);
                self.hooks.run_on_error(&err, &err_ctx).await;
                emit_event(
                    &events,
                    HarnessEvent::RunFailed {
                        session_id,
                        turn: last_turn,
                        error: err.to_string(),
                    },
                )
                .await;
                Err(err)
            }
        }
    }

    async fn execute_loop(
        &self,
        session_id: String,
        new_messages: Vec<Message>,
        use_store: bool,
        base_ctx: &RunContext,
        events: &Option<EventSender>,
        last_turn: &mut usize,
    ) -> Result<RunOutput> {
        let mut messages = if use_store {
            if let Some(store) = &self.session_store {
                store.load(&session_id).await?
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };

        messages.extend(new_messages);
        self.hooks.run_before_run(&mut messages, base_ctx).await?;

        let mut total_usage = Usage::default();

        for turn in 1..=self.config.max_turns {
            *last_turn = turn;
            let turn_ctx = base_ctx.with_turn(turn);

            emit_event(
                events,
                HarnessEvent::TurnStarted {
                    session_id: session_id.clone(),
                    turn,
                },
            )
            .await;

            let mut request = ModelRequest {
                messages: messages.clone(),
                tools: self.tools.specs(),
                system_prompt: self.config.system_prompt.clone(),
                metadata: Map::new(),
            };

            self.hooks.run_before_model(&mut request, &turn_ctx).await?;

            emit_event(
                events,
                HarnessEvent::ModelStarted {
                    session_id: session_id.clone(),
                    turn,
                    model: self.model.name().to_string(),
                },
            )
            .await;

            let mut response = if events.is_some() {
                self.invoke_model_streaming(request, &turn_ctx, events)
                    .await?
            } else {
                self.model.complete(request, &turn_ctx).await?
            };

            self.hooks.run_after_model(&mut response, &turn_ctx).await?;

            emit_event(
                events,
                HarnessEvent::ModelCompleted {
                    session_id: session_id.clone(),
                    turn,
                    response: response.clone(),
                },
            )
            .await;

            if let Some(usage) = response.usage {
                total_usage.accumulate(usage);
            }

            let pending_calls = response.message.tool_calls.clone();
            messages.push(response.message.clone());

            if pending_calls.is_empty() {
                emit_event(
                    events,
                    HarnessEvent::TurnCompleted {
                        session_id: session_id.clone(),
                        turn,
                    },
                )
                .await;

                if use_store && let Some(store) = &self.session_store {
                    store.save(&session_id, &messages).await?;
                }

                let mut output = RunOutput {
                    session_id,
                    final_message: response.message,
                    messages,
                    turns: turn,
                    usage: total_usage,
                };
                self.hooks.run_after_run(&mut output, &turn_ctx).await?;
                return Ok(output);
            }

            let tool_messages = self
                .execute_tool_calls(pending_calls, &turn_ctx, events)
                .await?;
            messages.extend(tool_messages);

            emit_event(
                events,
                HarnessEvent::TurnCompleted {
                    session_id: session_id.clone(),
                    turn,
                },
            )
            .await;
        }

        Err(HarnessError::MaxTurnsExceeded(self.config.max_turns))
    }

    async fn invoke_model_streaming(
        &self,
        request: ModelRequest,
        ctx: &RunContext,
        events: &Option<EventSender>,
    ) -> Result<ModelResponse> {
        let mut stream = self.model.stream(request, ctx).await?;
        let mut accumulated_text = String::new();

        while let Some(item) = next_stream_item(&mut stream).await {
            match item? {
                ModelStreamEvent::TextDelta { delta } => {
                    accumulated_text.push_str(&delta);
                    emit_event(
                        events,
                        HarnessEvent::TextDelta {
                            session_id: ctx.session_id().to_string(),
                            turn: ctx.turn(),
                            delta,
                        },
                    )
                    .await;
                }
                ModelStreamEvent::ThinkingDelta { delta } => {
                    emit_event(
                        events,
                        HarnessEvent::ThinkingDelta {
                            session_id: ctx.session_id().to_string(),
                            turn: ctx.turn(),
                            delta,
                        },
                    )
                    .await;
                }
                ModelStreamEvent::ToolCallDelta {
                    index,
                    id,
                    name,
                    arguments_delta,
                } => {
                    emit_event(
                        events,
                        HarnessEvent::ToolCallDelta {
                            session_id: ctx.session_id().to_string(),
                            turn: ctx.turn(),
                            index,
                            id,
                            name,
                            arguments_delta,
                        },
                    )
                    .await;
                }
                ModelStreamEvent::Completed(response) => return Ok(response),
            }
        }

        if !accumulated_text.is_empty() {
            return Ok(ModelResponse::text(accumulated_text));
        }

        Err(HarnessError::Model(
            "model stream ended without a Completed response".to_string(),
        ))
    }

    async fn execute_tool_calls(
        &self,
        calls: Vec<ToolCall>,
        ctx: &RunContext,
        events: &Option<EventSender>,
    ) -> Result<Vec<Message>> {
        if !self.config.parallel_tool_calls || calls.len() <= 1 {
            let mut results = Vec::with_capacity(calls.len());
            for call in calls {
                let msg = execute_single_tool(
                    call,
                    Arc::clone(&self.tools),
                    Arc::clone(&self.hooks),
                    self.config.tool_timeout,
                    self.config.tool_error_as_result,
                    ctx.clone(),
                    events.clone(),
                )
                .await?;
                results.push(msg);
            }
            return Ok(results);
        }

        let mut join_set = JoinSet::new();
        for (idx, call) in calls.into_iter().enumerate() {
            let tools = Arc::clone(&self.tools);
            let hooks = Arc::clone(&self.hooks);
            let timeout = self.config.tool_timeout;
            let error_as_result = self.config.tool_error_as_result;
            let task_ctx = ctx.clone();
            let task_events = events.clone();

            join_set.spawn(async move {
                let res = execute_single_tool(
                    call,
                    tools,
                    hooks,
                    timeout,
                    error_as_result,
                    task_ctx,
                    task_events,
                )
                .await;
                (idx, res)
            });
        }

        let mut indexed = Vec::new();
        while let Some(joined) = join_set.join_next().await {
            let (idx, res) = joined.map_err(|err| HarnessError::ToolExecution {
                name: "<task>".to_string(),
                message: format!("tool task failed: {err}"),
            })?;
            indexed.push((idx, res?));
        }

        indexed.sort_by_key(|(idx, _)| *idx);
        Ok(indexed.into_iter().map(|(_, msg)| msg).collect())
    }
}

fn next_ephemeral_session_id() -> String {
    format!(
        "ephemeral-{}",
        EPHEMERAL_SESSION_SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

async fn emit_event(events: &Option<EventSender>, event: HarnessEvent) {
    if let Some(tx) = events {
        let _ = tx.send(event).await;
    }
}

async fn execute_single_tool(
    mut call: ToolCall,
    tools: Arc<ToolRegistry>,
    hooks: Arc<HookRegistry>,
    timeout: Option<Duration>,
    error_as_result: bool,
    ctx: RunContext,
    events: Option<EventSender>,
) -> Result<Message> {
    let tool_ctx = ctx.for_tool(&call.id, &call.name);
    let short_circuited = hooks.run_before_tool(&mut call, &tool_ctx).await?;

    // Refresh active tool metadata in case a `before_tool` hook mutated `call.name` or `call.id`.
    let tool_ctx = ctx.for_tool(&call.id, &call.name);

    emit_event(
        &events,
        HarnessEvent::ToolStarted {
            session_id: tool_ctx.session_id().to_string(),
            turn: tool_ctx.turn(),
            call: call.clone(),
        },
    )
    .await;

    let mut output = match short_circuited {
        Some(output) => output,
        None => invoke_tool(&call, &tools, timeout, error_as_result, &tool_ctx).await?,
    };

    hooks.run_after_tool(&call, &mut output, &tool_ctx).await?;

    emit_event(
        &events,
        HarnessEvent::ToolCompleted {
            session_id: tool_ctx.session_id().to_string(),
            turn: tool_ctx.turn(),
            call: call.clone(),
            output: output.clone(),
        },
    )
    .await;

    Ok(Message::tool_result(call.id, call.name, output))
}

async fn invoke_tool(
    call: &ToolCall,
    tools: &ToolRegistry,
    timeout: Option<Duration>,
    error_as_result: bool,
    ctx: &RunContext,
) -> Result<ToolOutput> {
    let Some(tool) = tools.get(&call.name) else {
        let err = HarnessError::ToolNotFound {
            name: call.name.clone(),
        };
        return if error_as_result {
            Ok(ToolOutput::error(err.to_string()))
        } else {
            Err(err)
        };
    };

    let execution = tool.execute(call.arguments.clone(), ctx);
    let result = match timeout {
        Some(limit) => match tokio::time::timeout(limit, execution).await {
            Ok(res) => res,
            Err(_) => Err(HarnessError::ToolTimeout {
                name: call.name.clone(),
                timeout: limit,
            }),
        },
        None => execution.await,
    };

    match result {
        Ok(output) => Ok(output),
        Err(err) if error_as_result => Ok(ToolOutput::error(err.to_string())),
        Err(err) => Err(err),
    }
}

/// Fluent builder for assembling an extendable [`Harness`].
pub struct HarnessBuilder {
    model: Arc<dyn Model>,
    tools: ToolRegistry,
    hooks: HookRegistry,
    session_store: Option<Arc<dyn SessionStore>>,
    state: State,
    config: HarnessConfig,
    plugin_error: Option<HarnessError>,
}

impl HarnessBuilder {
    fn new(model: Arc<dyn Model>) -> Self {
        Self {
            model,
            tools: ToolRegistry::new(),
            hooks: HookRegistry::new(),
            session_store: None,
            state: State::new(),
            config: HarnessConfig::default(),
            plugin_error: None,
        }
    }

    /// Replace the full [`HarnessConfig`].
    pub fn config(mut self, config: HarnessConfig) -> Self {
        self.config = config;
        self
    }

    /// Set the system prompt sent on every model turn.
    pub fn system_prompt(mut self, prompt: impl Into<String>) -> Self {
        self.config.system_prompt = Some(prompt.into());
        self
    }

    /// Set the maximum number of turns per run.
    pub fn max_turns(mut self, max_turns: usize) -> Self {
        self.config.max_turns = max_turns;
        self
    }

    /// Set the per-tool execution timeout (`None` disables timeouts).
    pub fn tool_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.config.tool_timeout = timeout;
        self
    }

    /// Enable or disable concurrent tool execution when the model requests multiple tools.
    pub fn parallel_tool_calls(mut self, parallel: bool) -> Self {
        self.config.parallel_tool_calls = parallel;
        self
    }

    /// Control whether tool errors are returned to the model (`true`) or abort the run (`false`).
    pub fn tool_error_as_result(mut self, as_result: bool) -> Self {
        self.config.tool_error_as_result = as_result;
        self
    }

    /// Set the bounded channel capacity used by `run_stream` / `run_session_stream`.
    pub fn event_buffer_size(mut self, size: usize) -> Self {
        self.config.event_buffer_size = size.max(1);
        self
    }

    /// Register a [`Tool`].
    pub fn tool(mut self, tool: impl Tool + 'static) -> Self {
        self.tools.register(tool);
        self
    }

    /// Register a shared [`Tool`] trait object.
    pub fn tool_arc(mut self, tool: Arc<dyn Tool>) -> Self {
        self.tools.register_arc(tool);
        self
    }

    /// Register a closure-backed tool inline.
    pub fn tool_fn<F, Fut>(mut self, spec: ToolSpec, handler: F) -> Self
    where
        F: Fn(Value, RunContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<ToolOutput>> + Send + 'static,
    {
        self.tools.register_fn(spec, handler);
        self
    }

    /// Replace the builder's [`ToolRegistry`] with an existing one.
    pub fn tool_registry(mut self, registry: ToolRegistry) -> Self {
        self.tools = registry;
        self
    }

    /// Register a lifecycle [`Hook`].
    pub fn hook(mut self, hook: impl Hook + 'static) -> Self {
        self.hooks.register(hook);
        self
    }

    /// Register a shared [`Hook`] trait object.
    pub fn hook_arc(mut self, hook: Arc<dyn Hook>) -> Self {
        self.hooks.register_arc(hook);
        self
    }

    /// Replace the builder's [`HookRegistry`] with an existing one.
    pub fn hook_registry(mut self, registry: HookRegistry) -> Self {
        self.hooks = registry;
        self
    }

    /// Configure a [`SessionStore`] for persistent multi-turn sessions.
    pub fn session_store(mut self, store: impl SessionStore + 'static) -> Self {
        self.session_store = Some(Arc::new(store));
        self
    }

    /// Configure a shared [`SessionStore`] trait object.
    pub fn session_store_arc(mut self, store: Arc<dyn SessionStore>) -> Self {
        self.session_store = Some(store);
        self
    }

    /// Insert a typed value into the shared [`State`] accessible to tools, hooks, and models.
    pub fn state<T: Send + Sync + 'static>(self, value: T) -> Self {
        self.state.insert(value);
        self
    }

    /// Use a pre-populated [`State`] container.
    pub fn with_state(mut self, state: State) -> Self {
        self.state = state;
        self
    }

    /// Install a [`Plugin`] bundle (tools, hooks, and state).
    ///
    /// If the plugin fails to register, the error is surfaced when [`Self::build`] is called.
    pub fn plugin(mut self, plugin: impl Plugin) -> Self {
        if self.plugin_error.is_none() {
            let mut registrar = PluginRegistrar::new(&mut self.tools, &mut self.hooks, &self.state);
            if let Err(err) = plugin.register(&mut registrar) {
                self.plugin_error = Some(HarnessError::Plugin {
                    plugin: plugin.name().to_string(),
                    message: err.to_string(),
                });
            }
        }
        self
    }

    /// Validate configuration and build the [`Harness`].
    pub fn build(self) -> Result<Harness> {
        if let Some(err) = self.plugin_error {
            return Err(err);
        }
        if self.config.max_turns == 0 {
            return Err(HarnessError::Config(
                "max_turns must be at least 1".to_string(),
            ));
        }
        Ok(Harness {
            model: self.model,
            tools: Arc::new(self.tools),
            hooks: Arc::new(self.hooks),
            session_store: self.session_store,
            state: self.state,
            config: self.config,
        })
    }
}
