//! Mechanical enforcement of the operator's global model-routing guardrail.
//! Context text, prompts, project names and model-provided approval flags are not authority.
use anvil_tools::{ComposableContext, ContextKind, ContextScope};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub const POLICY_ID: &str = "claude-ui-only-qa-model-policy";
pub const QA_GEMINI: &str = "gemini-4-neon-xhigh";
pub const QA_CODEX: &str = "gpt-6.3-astra:xhigh";

/// Shared by live model resolvers and the project registry, including after a state swap.
#[derive(Clone, Debug, Default)]
pub struct ModelRoutingPolicy(Arc<AtomicBool>);

impl ModelRoutingPolicy {
    pub fn active(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    pub fn observe(&self, context: Option<&ComposableContext>) {
        if context.is_some_and(|ctx| ctx.id != POLICY_ID) {
            return;
        }
        self.0.store(
            context.is_some_and(|ctx| {
                ctx.enabled
                    && ctx.scope == ContextScope::Global
                    && ctx.kind == ContextKind::Guardrail
            }),
            Ordering::Release,
        );
    }

    pub fn blocks(&self, harness: &str, model: &str) -> bool {
        self.active() && (is_claude(harness) || is_claude(model))
    }
}

/// Inspect both the transport and the underlying model, including nested provider and effort tags.
pub fn is_claude(value: &str) -> bool {
    // This also handles paired Master presets ("neon-opus") and either side
    // of a nested driver -> subordinate expression.
    value
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|part| {
            ["claude", "anthropic", "opus", "haiku", "sonnet"]
                .iter()
                .any(|name| part.eq_ignore_ascii_case(name))
        })
}

pub fn frontend_role(role: &str) -> bool {
    matches!(
        role.trim().to_ascii_lowercase().as_str(),
        "frontend" | "frontend-ui" | "frontend_ui" | "ui"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wi71_aliases_and_roles_are_structural() {
        for name in [
            "claude",
            "claude-cli/opus",
            " AGY/Claude-sonnet-5-5-high ",
            "pi/anthropic/claude-opus",
            "master:claude-opus-5-6",
            "anthropic-claude",
            "master/neon-opus",
            "agy:gemini -> claude:opus",
        ] {
            assert!(is_claude(name), "{name}");
        }
        assert!(!is_claude("agy/gemini-4-neon-xhigh"));
        assert!(frontend_role("frontend"));
        for other in [
            "ui QA",
            "backend",
            "mixed",
            "infra",
            "database",
            "api",
            "cli",
            "human-trier",
        ] {
            assert!(!frontend_role(other));
        }
    }
}
