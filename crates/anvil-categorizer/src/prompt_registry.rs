//! Hot-reloadable, per-runtime live system prompt override registry (`LivePromptRegistry`).
//!
//! Shared across `anvil-categorizer`, `anvil-project-manager`, and `anvil-runtime` so prompt edits
//! (from the Forge Deck Game Menu or privileged `mutate_agent_prompts` agents) take effect on the
//! very next LLM turn with zero daemon restart and 100% test isolation.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

/// Cloneable handle to the live in-memory map of `prompt_id -> override_text`.
#[derive(Clone, Default)]
pub struct LivePromptRegistry {
    overrides: Arc<RwLock<HashMap<String, String>>>,
}

impl LivePromptRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Resolve the active system prompt for `prompt_id`, returning any non-empty live override or
    /// falling back verbatim to `canonical_default`.
    pub fn resolve(&self, prompt_id: &str, canonical_default: &str) -> String {
        let key = prompt_id.trim();
        if !key.is_empty()
            && let Ok(guard) = self.overrides.read()
            && let Some(ov) = guard.get(key)
        {
            let trimmed = ov.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        canonical_default.to_string()
    }

    /// Look up an active override for `prompt_id`, if any.
    pub fn get_override(&self, prompt_id: &str) -> Option<String> {
        let key = prompt_id.trim();
        self.overrides
            .read()
            .ok()
            .and_then(|g| g.get(key).cloned())
            .filter(|v| !v.trim().is_empty())
    }

    /// Install or update a live override for `prompt_id` (takes effect on the next LLM turn).
    pub fn set_override(&self, prompt_id: &str, text: impl Into<String>) {
        let key = prompt_id.trim();
        let val = text.into();
        if key.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.overrides.write() {
            if val.trim().is_empty() {
                guard.remove(key);
            } else {
                guard.insert(key.to_string(), val);
            }
        }
    }

    /// Remove a live override so `prompt_id` immediately reverts to its canonical Rust constant.
    pub fn clear_override(&self, prompt_id: &str) {
        let key = prompt_id.trim();
        if let Ok(mut guard) = self.overrides.write() {
            guard.remove(key);
        }
    }

    /// Atomically replace all live overrides (used on daemon boot, profile switch, or snapshot restore).
    pub fn replace_all(&self, entries: HashMap<String, String>) {
        if let Ok(mut guard) = self.overrides.write() {
            guard.clear();
            for (k, v) in entries {
                let kt = k.trim();
                if !kt.is_empty() && !v.trim().is_empty() {
                    guard.insert(kt.to_string(), v);
                }
            }
        }
    }

    /// Snapshot all currently active overrides.
    pub fn snapshot(&self) -> HashMap<String, String> {
        self.overrides
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_live_override_and_reverts_cleanly_to_canonical_default() {
        let reg = LivePromptRegistry::new();
        assert_eq!(reg.resolve("categorizer", "DEFAULT"), "DEFAULT");
        reg.set_override("categorizer", "HOT OVERRIDE PROMPT");
        assert_eq!(reg.resolve("categorizer", "DEFAULT"), "HOT OVERRIDE PROMPT");
        reg.clear_override("categorizer");
        assert_eq!(reg.resolve("categorizer", "DEFAULT"), "DEFAULT");
    }
}
