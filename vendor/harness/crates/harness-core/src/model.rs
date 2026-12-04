use std::pin::Pin;

use async_trait::async_trait;
use futures_core::Stream;
use tokio::sync::mpsc;

use crate::error::{HarnessError, Result};
use crate::event::{ChannelStream, ModelStreamEvent, next_stream_item};
use crate::state::RunContext;
use crate::types::{ModelRequest, ModelResponse};

/// Boxed async stream of [`ModelStreamEvent`]s returned by [`Model::stream`].
pub type ModelStream = Pin<Box<dyn Stream<Item = Result<ModelStreamEvent>> + Send>>;

/// Provider-agnostic LLM backend trait.
///
/// Implement this trait to plug any model provider or wire protocol (OpenAI Chat
/// Completions, OpenAI Responses, Anthropic Messages, Gemini, Ollama, custom
/// routers, etc.) into the harness.
///
/// Non-streaming providers only need to implement [`Self::complete`]; [`Self::stream`]
/// has a default implementation that wraps [`Self::complete`]. Streaming-first
/// providers can override [`Self::stream`] and implement [`Self::complete`] in one
/// line via [`collect_model_stream`].
#[async_trait]
pub trait Model: Send + Sync {
    /// Human-readable identifier for this model or provider.
    fn name(&self) -> &str;

    /// Produce a single completion turn (non-streaming).
    async fn complete(&self, request: ModelRequest, ctx: &RunContext) -> Result<ModelResponse>;

    /// Stream incremental model deltas (`TextDelta`, `ThinkingDelta`, `ToolCallDelta`)
    /// ending with [`ModelStreamEvent::Completed`].
    ///
    /// Defaults to calling [`Self::complete`] and emitting a single `TextDelta` (if
    /// `response.message.content` is non-empty) followed by `Completed(response)`.
    async fn stream(&self, request: ModelRequest, ctx: &RunContext) -> Result<ModelStream> {
        let response = self.complete(request, ctx).await?;
        Ok(model_stream_from_response(response))
    }
}

/// Build a [`ModelStream`] from a completed [`ModelResponse`].
pub fn model_stream_from_response(response: ModelResponse) -> ModelStream {
    let (tx, rx) = mpsc::channel(2);
    tokio::spawn(async move {
        if !response.message.content.is_empty() {
            let _ = tx
                .send(Ok(ModelStreamEvent::TextDelta {
                    delta: response.message.content.clone(),
                }))
                .await;
        }
        let _ = tx.send(Ok(ModelStreamEvent::Completed(response))).await;
    });
    Box::pin(ChannelStream::new(rx))
}

/// Build a [`ModelStream`] from a pre-populated vector of [`ModelStreamEvent`]s.
pub fn model_stream_from_events(events: Vec<Result<ModelStreamEvent>>) -> ModelStream {
    let (tx, rx) = mpsc::channel(events.len().max(1));
    tokio::spawn(async move {
        for event in events {
            if tx.send(event).await.is_err() {
                break;
            }
        }
    });
    Box::pin(ChannelStream::new(rx))
}

/// Drain a [`ModelStream`] and return the final [`ModelResponse`].
///
/// Streaming-first [`Model`] implementations can use this to implement [`Model::complete`]
/// without duplicating provider logic.
pub async fn collect_model_stream(mut stream: ModelStream) -> Result<ModelResponse> {
    let mut accumulated_text = String::new();
    while let Some(item) = next_stream_item(&mut stream).await {
        match item? {
            ModelStreamEvent::TextDelta { delta } => accumulated_text.push_str(&delta),
            ModelStreamEvent::ThinkingDelta { .. } | ModelStreamEvent::ToolCallDelta { .. } => {}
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
