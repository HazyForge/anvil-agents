use std::pin::Pin;
use std::task::{Context, Poll};

use futures_core::Stream;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use crate::error::{HarnessError, Result};
use crate::types::{ModelResponse, RunOutput, ToolCall, ToolOutput};

/// Incremental events emitted by a streaming [`crate::Model::stream`] invocation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ModelStreamEvent {
    /// Incremental assistant text chunk.
    TextDelta { delta: String },
    /// Incremental reasoning / thinking text chunk.
    ThinkingDelta { delta: String },
    /// Incremental tool call chunk (as streamed by providers).
    ToolCallDelta {
        index: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        arguments_delta: Option<String>,
    },
    /// Completed assistant response for this model turn (final event in the stream).
    Completed(ModelResponse),
}

/// Real-time lifecycle and streaming events emitted during a [`crate::Harness`] run.
///
/// Every variant is `Serialize + Deserialize`, making it straightforward to forward
/// events over Server-Sent Events (SSE), WebSockets, JSON-RPC, or JSONL logs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HarnessEvent {
    /// Fired once when a run starts.
    RunStarted { session_id: String },
    /// Fired at the start of each model turn (1-indexed).
    TurnStarted { session_id: String, turn: usize },
    /// Fired immediately before invoking the model for a turn.
    ModelStarted {
        session_id: String,
        turn: usize,
        model: String,
    },
    /// Streaming assistant text chunk from the active model turn.
    TextDelta {
        session_id: String,
        turn: usize,
        delta: String,
    },
    /// Streaming reasoning / thinking chunk from the active model turn.
    ThinkingDelta {
        session_id: String,
        turn: usize,
        delta: String,
    },
    /// Streaming tool call fragment from the active model turn.
    ToolCallDelta {
        session_id: String,
        turn: usize,
        index: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        arguments_delta: Option<String>,
    },
    /// Fired when the model completes a turn.
    ModelCompleted {
        session_id: String,
        turn: usize,
        response: ModelResponse,
    },
    /// Fired right before a tool call executes.
    ToolStarted {
        session_id: String,
        turn: usize,
        call: ToolCall,
    },
    /// Incremental progress emitted by an executing tool via [`crate::RunContext::emit_tool_progress`].
    ToolProgress {
        session_id: String,
        turn: usize,
        call_id: String,
        tool_name: String,
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<Value>,
    },
    /// Fired after a tool call finishes (including short-circuited or error-as-result outputs).
    ToolCompleted {
        session_id: String,
        turn: usize,
        call: ToolCall,
        output: ToolOutput,
    },
    /// Fired at the end of a turn (after model completion and any tool calls).
    TurnCompleted { session_id: String, turn: usize },
    /// Fired once when the run completes successfully.
    RunCompleted {
        session_id: String,
        output: RunOutput,
    },
    /// Fired once when the run terminates with an error.
    RunFailed {
        session_id: String,
        turn: usize,
        error: String,
    },
}

/// Sender half of a [`HarnessEvent`] channel, used with [`crate::Harness::run_with_events`].
pub type EventSender = mpsc::Sender<HarnessEvent>;

/// Receiver half of a [`HarnessEvent`] channel.
pub type EventReceiver = mpsc::Receiver<HarnessEvent>;

/// Create a bounded `(EventSender, EventReceiver)` channel for observing a run's live events.
pub fn event_channel(buffer: usize) -> (EventSender, EventReceiver) {
    mpsc::channel(buffer.max(1))
}

/// Handle returned by [`crate::Harness::run_stream`] and [`crate::Harness::run_session_stream`].
///
/// Implements [`futures_core::Stream`] and provides an ergonomic [`Self::next`] method
/// for consuming [`HarnessEvent`]s in real time, plus [`Self::into_result`] to obtain
/// the final typed [`Result<RunOutput>`].
pub struct EventStream {
    rx: mpsc::Receiver<HarnessEvent>,
    result_rx: oneshot::Receiver<Result<RunOutput>>,
}

impl std::fmt::Debug for EventStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventStream").finish_non_exhaustive()
    }
}

impl EventStream {
    pub(crate) fn new(
        rx: mpsc::Receiver<HarnessEvent>,
        result_rx: oneshot::Receiver<Result<RunOutput>>,
    ) -> Self {
        Self { rx, result_rx }
    }

    /// Receive the next [`HarnessEvent`], or `None` once the run has finished and all
    /// queued events have been drained.
    pub async fn next(&mut self) -> Option<HarnessEvent> {
        self.rx.recv().await
    }

    /// Drain any remaining events and return the final typed [`Result<RunOutput>`].
    pub async fn into_result(mut self) -> Result<RunOutput> {
        while self.rx.recv().await.is_some() {}
        self.result_rx
            .await
            .unwrap_or_else(|_| Err(HarnessError::Model("streaming run task exited unexpectedly".into())))
    }
}

impl Stream for EventStream {
    type Item = HarnessEvent;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.rx.poll_recv(cx)
    }
}

/// Helper stream wrapping a bounded `tokio::sync::mpsc::Receiver`.
pub struct ChannelStream<T> {
    rx: mpsc::Receiver<T>,
}

impl<T> ChannelStream<T> {
    /// Wrap an `mpsc::Receiver<T>` as a [`futures_core::Stream`].
    pub fn new(rx: mpsc::Receiver<T>) -> Self {
        Self { rx }
    }
}

impl<T> Stream for ChannelStream<T> {
    type Item = T;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.rx.poll_recv(cx)
    }
}

/// Poll the next item from any pinned [`Stream`] without requiring `futures-util`.
pub(crate) async fn next_stream_item<S: Stream + Unpin>(stream: &mut S) -> Option<S::Item> {
    std::future::poll_fn(|cx| Pin::new(&mut *stream).poll_next(cx)).await
}
