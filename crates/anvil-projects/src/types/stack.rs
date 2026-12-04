use serde::{Deserialize, Serialize};

use super::work_item::WorkItem;

/// Per-project job stack: top active work item, prioritized queue, and recent terminal history.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectStack {
    /// Currently executing work item (at most 1 active mutating item per project).
    pub active: Option<WorkItem>,
    /// Waiting items ordered by `priority DESC, created_at ASC`.
    pub queued: Vec<WorkItem>,
    /// Most recently finished (`Completed` / `Cancelled` / `Failed`) items for immediate context.
    pub recent_terminal: Vec<WorkItem>,
}

impl ProjectStack {
    pub fn is_idle(&self) -> bool {
        self.active.is_none() && self.queued.is_empty()
    }

    /// Count of open work items (`active` + `queued`).
    pub fn open_count(&self) -> usize {
        usize::from(self.active.is_some()) + self.queued.len()
    }

    /// Top of the open stack (`active` if running, otherwise next `queued` item).
    pub fn top(&self) -> Option<&WorkItem> {
        self.active.as_ref().or_else(|| self.queued.first())
    }
}
