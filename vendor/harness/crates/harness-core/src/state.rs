use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use serde_json::Value;

use crate::event::{EventSender, HarnessEvent};

/// Thread-safe, type-indexed shared state container.
///
/// Downstream projects can store arbitrary shared dependencies or per-run
/// values (clients, permissions, counters, caches) and retrieve them from
/// tools, hooks, and model implementations via [`RunContext::state`].
#[derive(Clone, Default)]
pub struct State {
    inner: Arc<RwLock<HashMap<TypeId, Box<dyn Any + Send + Sync>>>>,
}

impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let len = self.inner.read().map(|map| map.len()).unwrap_or(0);
        f.debug_struct("State").field("entries", &len).finish()
    }
}

impl State {
    /// Create an empty state container.
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert a value of type `T`, returning any previously stored value of that type.
    pub fn insert<T: Send + Sync + 'static>(&self, value: T) -> Option<T> {
        let mut map = self.inner.write().expect("state lock poisoned");
        map.insert(TypeId::of::<T>(), Box::new(value))
            .and_then(|boxed| boxed.downcast::<T>().ok().map(|b| *b))
    }

    /// Returns `true` if a value of type `T` is currently stored.
    pub fn contains<T: Send + Sync + 'static>(&self) -> bool {
        let map = self.inner.read().expect("state lock poisoned");
        map.contains_key(&TypeId::of::<T>())
    }

    /// Clone and return the stored value of type `T`, if present.
    pub fn get_cloned<T: Clone + Send + Sync + 'static>(&self) -> Option<T> {
        let map = self.inner.read().expect("state lock poisoned");
        map.get(&TypeId::of::<T>())
            .and_then(|boxed| boxed.downcast_ref::<T>())
            .cloned()
    }

    /// Read a stored value of type `T` inside a closure without cloning it.
    pub fn read<T: Send + Sync + 'static, R>(&self, f: impl FnOnce(&T) -> R) -> Option<R> {
        let map = self.inner.read().expect("state lock poisoned");
        map.get(&TypeId::of::<T>())
            .and_then(|boxed| boxed.downcast_ref::<T>())
            .map(f)
    }

    /// Mutate a stored value of type `T` inside a closure.
    pub fn write<T: Send + Sync + 'static, R>(&self, f: impl FnOnce(&mut T) -> R) -> Option<R> {
        let mut map = self.inner.write().expect("state lock poisoned");
        map.get_mut(&TypeId::of::<T>())
            .and_then(|boxed| boxed.downcast_mut::<T>())
            .map(f)
    }

    /// Remove and return the stored value of type `T`, if present.
    pub fn remove<T: Send + Sync + 'static>(&self) -> Option<T> {
        let mut map = self.inner.write().expect("state lock poisoned");
        map.remove(&TypeId::of::<T>())
            .and_then(|boxed| boxed.downcast::<T>().ok().map(|b| *b))
    }
}

#[derive(Debug, Clone)]
struct ActiveToolMeta {
    call_id: String,
    tool_name: String,
}

/// Execution context passed to models, tools, and hooks during a run.
#[derive(Debug, Clone)]
pub struct RunContext {
    session_id: String,
    turn: usize,
    state: State,
    events: Option<EventSender>,
    active_tool: Option<ActiveToolMeta>,
}

impl RunContext {
    /// Create a new run context for a session and shared state.
    pub fn new(session_id: impl Into<String>, state: State) -> Self {
        Self {
            session_id: session_id.into(),
            turn: 0,
            state,
            events: None,
            active_tool: None,
        }
    }

    /// Identifier for the current conversation session.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Current 1-indexed turn number (`0` before the first model turn starts).
    pub fn turn(&self) -> usize {
        self.turn
    }

    /// Shared type-indexed state accessible to tools, hooks, and models.
    pub fn state(&self) -> &State {
        &self.state
    }

    /// Returns `true` if a live event consumer is attached to this run.
    pub fn is_streaming(&self) -> bool {
        self.events.is_some()
    }

    /// Emit a live text progress update from inside an executing [`crate::Tool`].
    ///
    /// When the run has an active event stream (`run_stream`, `run_session_stream`,
    /// `run_with_events`), this delivers a [`HarnessEvent::ToolProgress`] event.
    /// Otherwise it is a no-op.
    pub async fn emit_tool_progress(&self, content: impl Into<String>) {
        self.emit_tool_progress_inner(content.into(), None).await;
    }

    /// Emit a live progress update with structured JSON data from inside an executing [`crate::Tool`].
    pub async fn emit_tool_progress_data(&self, content: impl Into<String>, data: Value) {
        self.emit_tool_progress_inner(content.into(), Some(data))
            .await;
    }

    async fn emit_tool_progress_inner(&self, content: String, data: Option<Value>) {
        let Some(tx) = &self.events else {
            return;
        };
        let (call_id, tool_name) = match &self.active_tool {
            Some(meta) => (meta.call_id.clone(), meta.tool_name.clone()),
            None => (String::new(), String::new()),
        };
        let _ = tx
            .send(HarnessEvent::ToolProgress {
                session_id: self.session_id.clone(),
                turn: self.turn,
                call_id,
                tool_name,
                content,
                data,
            })
            .await;
    }

    pub(crate) fn with_events(mut self, events: Option<EventSender>) -> Self {
        self.events = events;
        self
    }

    /// Return a cloned context updated with the given turn number.
    pub(crate) fn with_turn(&self, turn: usize) -> Self {
        Self {
            session_id: self.session_id.clone(),
            turn,
            state: self.state.clone(),
            events: self.events.clone(),
            active_tool: None,
        }
    }

    /// Return a cloned context scoped to a specific active tool invocation.
    pub(crate) fn for_tool(&self, call_id: &str, tool_name: &str) -> Self {
        Self {
            session_id: self.session_id.clone(),
            turn: self.turn,
            state: self.state.clone(),
            events: self.events.clone(),
            active_tool: Some(ActiveToolMeta {
                call_id: call_id.to_string(),
                tool_name: tool_name.to_string(),
            }),
        }
    }
}
