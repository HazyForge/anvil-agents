use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;

use crate::error::Result;
use crate::memory::SessionStore;
use crate::types::Message;

/// Thread-safe in-memory [`SessionStore`] adapter (feature `memory`).
#[derive(Debug, Default, Clone)]
pub struct InMemoryStore {
    sessions: Arc<RwLock<HashMap<String, Vec<Message>>>>,
}

impl InMemoryStore {
    /// Create a new empty in-memory session store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Return the number of stored sessions.
    pub fn session_count(&self) -> usize {
        self.sessions.read().expect("store lock poisoned").len()
    }
}

#[async_trait]
impl SessionStore for InMemoryStore {
    async fn load(&self, session_id: &str) -> Result<Vec<Message>> {
        let map = self.sessions.read().expect("store lock poisoned");
        Ok(map.get(session_id).cloned().unwrap_or_default())
    }

    async fn save(&self, session_id: &str, messages: &[Message]) -> Result<()> {
        let mut map = self.sessions.write().expect("store lock poisoned");
        map.insert(session_id.to_string(), messages.to_vec());
        Ok(())
    }

    async fn clear(&self, session_id: &str) -> Result<()> {
        let mut map = self.sessions.write().expect("store lock poisoned");
        map.remove(session_id);
        Ok(())
    }
}
