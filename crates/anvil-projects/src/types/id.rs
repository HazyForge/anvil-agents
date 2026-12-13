use std::fmt;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Normalized lowercase slug uniquely identifying a tracked project (e.g. `hazy-trade`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProjectId(String);

impl ProjectId {
    /// Normalize an arbitrary human label into a canonical slug, returning `None` if it contains no alphanumerics.
    /// Preserves the canonical global scope `"*"` and System Ops scope `"__system_ops__"` verbatim.
    pub fn try_normalize(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed == "*" {
            return Some(Self("*".to_string()));
        }
        if trimmed == crate::types::SYSTEM_OPS_SCHEDULE_SCOPE {
            return Some(Self(crate::types::SYSTEM_OPS_SCHEDULE_SCOPE.to_string()));
        }
        let mut out = String::with_capacity(trimmed.len());
        let mut prev_dash = false;
        for ch in trimmed.chars() {
            let lower = ch.to_ascii_lowercase();
            if lower.is_ascii_alphanumeric() {
                out.push(lower);
                prev_dash = false;
            } else if !prev_dash && !out.is_empty() {
                out.push('-');
                prev_dash = true;
            }
        }
        while out.ends_with('-') {
            out.pop();
        }
        if out.is_empty() {
            None
        } else {
            Some(Self(out))
        }
    }

    /// Normalize an arbitrary human label into a canonical slug identifier.
    pub fn normalize(raw: &str) -> Self {
        Self::try_normalize(raw)
            .unwrap_or_else(|| Self(format!("proj-{}", &Uuid::new_v4().simple().to_string()[..6])))
    }

    pub fn new(raw: impl AsRef<str>) -> Self {
        Self::normalize(raw.as_ref())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ProjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for ProjectId {
    fn from(value: &str) -> Self {
        Self::normalize(value)
    }
}

impl From<String> for ProjectId {
    fn from(value: String) -> Self {
        Self::normalize(&value)
    }
}

impl From<&ProjectId> for ProjectId {
    fn from(value: &ProjectId) -> Self {
        value.clone()
    }
}

/// Per-project monotonic work item identifier (`wi-1`, `wi-2`, ...).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WorkItemId(String);

impl WorkItemId {
    pub fn from_seq(seq: u64) -> Self {
        Self(format!("wi-{seq}"))
    }

    pub fn new(raw: impl Into<String>) -> Self {
        Self(raw.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Parse the numeric sequence suffix from canonical `wi-N` IDs for numeric ordering.
    pub fn seq(&self) -> Option<u64> {
        self.0.strip_prefix("wi-")?.parse().ok()
    }
}

impl fmt::Display for WorkItemId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for WorkItemId {
    fn from(value: &str) -> Self {
        Self(value.to_string())
    }
}

impl From<String> for WorkItemId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&WorkItemId> for WorkItemId {
    fn from(value: &WorkItemId) -> Self {
        value.clone()
    }
}
