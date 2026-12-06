use serde::{Deserialize, Serialize};

use super::work_item::WorkItem;

/// Per-project job stack: active leased work item(s), prioritized queue, and recent terminal history.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectStack {
    /// Primary (top) active work item for concise single-slot views.
    pub active: Option<WorkItem>,
    /// All concurrently `Active` work items across multi-builder scoped leases on this project.
    #[serde(default)]
    pub active_items: Vec<WorkItem>,
    /// Waiting items ordered by `priority DESC, created_at ASC`.
    pub queued: Vec<WorkItem>,
    /// Most recently finished (`Completed` / `Cancelled` / `Failed`) items for immediate context.
    pub recent_terminal: Vec<WorkItem>,
}

impl ProjectStack {
    /// All active work items (falling back to `active` if deserialized from a legacy snapshot).
    pub fn all_active(&self) -> Vec<&WorkItem> {
        if !self.active_items.is_empty() {
            self.active_items.iter().collect()
        } else {
            self.active.iter().collect()
        }
    }

    pub fn is_idle(&self) -> bool {
        self.active.is_none() && self.active_items.is_empty() && self.queued.is_empty()
    }

    /// Count of open work items (`active` + `queued`).
    pub fn open_count(&self) -> usize {
        let active_n = if !self.active_items.is_empty() {
            self.active_items.len()
        } else {
            usize::from(self.active.is_some())
        };
        active_n + self.queued.len()
    }

    /// Top of the open stack (`active` if running, otherwise next `queued` item).
    pub fn top(&self) -> Option<&WorkItem> {
        self.active
            .as_ref()
            .or_else(|| self.active_items.first())
            .or_else(|| self.queued.first())
    }
}
