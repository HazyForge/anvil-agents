use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::Value;

use crate::error::{HarnessError, Result};
use crate::event::ModelStreamEvent;
use crate::model::{
    Model, ModelStream, collect_model_stream, model_stream_from_events, model_stream_from_response,
};
use crate::state::RunContext;
use crate::types::{ModelRequest, ModelResponse, ToolCall};

#[derive(Debug)]
enum ScriptedTurn {
    Response(Result<ModelResponse>),
    Stream(Vec<Result<ModelStreamEvent>>),
}

/// Scripted [`Model`] implementation for deterministic tests (feature `mock`).
///
/// Supports both single responses and incremental streaming sequences
/// (`TextDelta`, `ThinkingDelta`, `ToolCallDelta`). All incoming [`ModelRequest`]
/// payloads are recorded and can be inspected via [`MockModel::recorded_requests`].
#[derive(Debug, Clone)]
pub struct MockModel {
    name: String,
    turns: Arc<Mutex<VecDeque<ScriptedTurn>>>,
    recorded: Arc<Mutex<Vec<ModelRequest>>>,
}

impl Default for MockModel {
    fn default() -> Self {
        Self::new()
    }
}

impl MockModel {
    /// Create a new empty mock model named `"mock"`.
    pub fn new() -> Self {
        Self {
            name: "mock".to_string(),
            turns: Arc::new(Mutex::new(VecDeque::new())),
            recorded: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Set a custom model name.
    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    /// Enqueue a raw [`ModelResponse`].
    pub fn push_response(&self, response: ModelResponse) -> &Self {
        self.turns
            .lock()
            .expect("mock lock poisoned")
            .push_back(ScriptedTurn::Response(Ok(response)));
        self
    }

    /// Builder-style variant of [`Self::push_response`].
    pub fn with_response(self, response: ModelResponse) -> Self {
        self.push_response(response);
        self
    }

    /// Builder-style helper to enqueue a plain assistant text response.
    pub fn with_text(self, content: impl Into<String>) -> Self {
        self.with_response(ModelResponse::text(content))
    }

    /// Builder-style helper to enqueue a streamed text turn emitted chunk-by-chunk.
    pub fn with_text_chunks<I, S>(self, chunks: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut full = String::new();
        let mut events = Vec::new();
        for chunk in chunks {
            let chunk = chunk.into();
            full.push_str(&chunk);
            events.push(Ok(ModelStreamEvent::TextDelta { delta: chunk }));
        }
        events.push(Ok(ModelStreamEvent::Completed(ModelResponse::text(full))));
        self.with_stream_results(events)
    }

    /// Builder-style helper to enqueue a custom sequence of [`ModelStreamEvent`]s.
    pub fn with_stream(self, events: Vec<ModelStreamEvent>) -> Self {
        self.with_stream_results(events.into_iter().map(Ok).collect())
    }

    /// Builder-style helper to enqueue a custom sequence of fallible [`ModelStreamEvent`]s.
    pub fn with_stream_results(self, events: Vec<Result<ModelStreamEvent>>) -> Self {
        self.turns
            .lock()
            .expect("mock lock poisoned")
            .push_back(ScriptedTurn::Stream(events));
        self
    }

    /// Builder-style helper to enqueue a single tool call turn.
    pub fn with_tool_call(
        self,
        id: impl Into<String>,
        name: impl Into<String>,
        arguments: Value,
    ) -> Self {
        self.with_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(id, name, arguments)],
        ))
    }

    /// Builder-style helper to enqueue a model error.
    pub fn with_error(self, message: impl Into<String>) -> Self {
        self.turns
            .lock()
            .expect("mock lock poisoned")
            .push_back(ScriptedTurn::Response(Err(HarnessError::Model(
                message.into(),
            ))));
        self
    }

    /// Return a snapshot of every [`ModelRequest`] received so far.
    pub fn recorded_requests(&self) -> Vec<ModelRequest> {
        self.recorded.lock().expect("mock lock poisoned").clone()
    }

    fn pop_turn(&self, request: ModelRequest) -> Result<ScriptedTurn> {
        self.recorded
            .lock()
            .expect("mock lock poisoned")
            .push(request);

        self.turns
            .lock()
            .expect("mock lock poisoned")
            .pop_front()
            .ok_or_else(|| {
                HarnessError::Model("MockModel has no remaining scripted responses".to_string())
            })
    }
}

#[async_trait]
impl Model for MockModel {
    fn name(&self) -> &str {
        &self.name
    }

    async fn complete(&self, request: ModelRequest, _ctx: &RunContext) -> Result<ModelResponse> {
        match self.pop_turn(request)? {
            ScriptedTurn::Response(res) => res,
            ScriptedTurn::Stream(events) => {
                collect_model_stream(model_stream_from_events(events)).await
            }
        }
    }

    async fn stream(&self, request: ModelRequest, _ctx: &RunContext) -> Result<ModelStream> {
        match self.pop_turn(request)? {
            ScriptedTurn::Response(res) => Ok(model_stream_from_response(res?)),
            ScriptedTurn::Stream(events) => Ok(model_stream_from_events(events)),
        }
    }
}
