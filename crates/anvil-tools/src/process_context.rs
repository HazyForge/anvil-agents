use serde::{Deserialize, Serialize};

/// Canonical identifier for a built-in reusable Process Context that can be attached
/// to any Floor / Specialist Agent (or future Harness agent).
///
/// A Process Context is a composable capability bundle:
/// - It injects a reusable directive explaining a process or coordination option to the LLM.
/// - It may inject live runtime context (e.g., full project Outside Stack & leases).
/// - It may optionally declare `auto_tools` (`0..N`) that automatically register onto the
///   LLM's `harness::Harness` whenever the Process Context is attached — zero manual tool wiring!
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProcessContextId {
    /// Injects the target project's complete live Outside Stack (active items, prompts,
    /// steering notes, queued priorities, active builder leases, completed history, and KB index).
    /// Brings **0 tools** — pure context & reading guidance.
    ProjectStacks,
    /// Informs the agent that it may confer directly with a non-blocking read-only Project Manager
    /// side-thread (holding the PM's live context & KB) whenever extra clarification helps.
    /// Automatically registers `ask_project_manager`.
    PmConfer,
    /// Informs a scheduled agent about its calling interval/noop cadence and automatically
    /// registers `tune_schedule` (strictly scoped to the calling schedule) so it can self-improve.
    ScheduleSelfTune,
    /// Exposes older persisted chat stacks as searchable global context without polluting the
    /// active chat tail, and automatically registers `search_past_chats`.
    ChatArchive,
}

impl ProcessContextId {
    pub const ALL: &'static [Self] = &[
        Self::ProjectStacks,
        Self::PmConfer,
        Self::ScheduleSelfTune,
        Self::ChatArchive,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ProjectStacks => "project-stacks",
            Self::PmConfer => "pm-confer",
            Self::ScheduleSelfTune => "schedule-self-tune",
            Self::ChatArchive => "chat-archive",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "project-stacks" | "project_stacks" | "stacks" => Some(Self::ProjectStacks),
            "pm-confer" | "pm_confer" | "ask-pm" | "ask_pm" => Some(Self::PmConfer),
            "schedule-self-tune" | "schedule_self_tune" | "self-tune" => {
                Some(Self::ScheduleSelfTune)
            }
            "chat-archive" | "chat_archive" | "past-chats" | "past_chats" => {
                Some(Self::ChatArchive)
            }
            _ => None,
        }
    }

    pub const fn spec(self) -> &'static ProcessContextSpec {
        match self {
            Self::ProjectStacks => &PROJECT_STACKS_SPEC,
            Self::PmConfer => &PM_CONFER_SPEC,
            Self::ScheduleSelfTune => &SCHEDULE_SELF_TUNE_SPEC,
            Self::ChatArchive => &CHAT_ARCHIVE_SPEC,
        }
    }
}

/// Static canonical specification of one reusable Process Context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ProcessContextSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub short_label: &'static str,
    pub description: &'static str,
    pub directive: &'static str,
    /// Tools automatically registered onto the LLM `Harness` whenever this Process Context
    /// is attached (may be empty for pure-context directives).
    pub auto_tools: &'static [&'static str],
    /// Whether this Process Context also injects live project runtime state when invoked.
    pub injects_live_context: bool,
}

pub const PROJECT_STACKS_SPEC: ProcessContextSpec = ProcessContextSpec {
    id: "project-stacks",
    name: "Project Stacks Context",
    short_label: "STACKS",
    description: "Provides the target project's complete live Outside Stack (active work items, prompts, steering notes, queued priorities, active builder leases, completed work history, and KB index) without registering extra tools.",
    directive: "You have live read-only visibility into the target project's full Outside Stack, active builder leases, steering notes, completed work history, and KB index injected below. Use these stacks to understand what is currently running, queued, steered, or already completed before making recommendations.",
    auto_tools: &[],
    injects_live_context: true,
};

pub const PM_CONFER_SPEC: ProcessContextSpec = ProcessContextSpec {
    id: "pm-confer",
    name: "Project Manager Side-Thread Confer",
    short_label: "PM·CONFER",
    description: "Informs the agent it has the option to confer directly with a simultaneous, non-blocking read-only Project Manager side-thread (holding the PM's live context & KB) whenever additional clarification is helpful. Auto-registers `ask_project_manager`.",
    directive: "You have the **option** to confer directly with the target project's Project Manager whenever additional product context, KB design decisions, stack priorities, or builder history would meaningfully sharpen your judgment. Calling `ask_project_manager(question=...)` spins up an independent **read-only Project Manager side-thread** carrying the PM's live context and read-only KB/thread inspection tools, so it **never blocks** the working Project Manager or any active builders. Only confer when extra information is actually helpful; after conferring, still finish via your normal reporting tools (`propose_work_item` / `submit_report`).",
    auto_tools: &["ask_project_manager"],
    injects_live_context: false,
};

pub const SCHEDULE_SELF_TUNE_SPEC: ProcessContextSpec = ProcessContextSpec {
    id: "schedule-self-tune",
    name: "Self-Improving Schedule Cadence",
    short_label: "SELF·TUNE",
    description: "Gives a scheduled agent visibility into its calling Global Scheduler interval & consecutive no-op count and auto-registers the scoped `tune_schedule` tool so it can calm down impatient polling.",
    directive: "When woken by a recurring Global Scheduler interval, inspect your calling cadence (`interval_secs`, `fire_count`, `consecutive_noops`). If you are being pinged too aggressively while a builder is still actively running or nothing meaningful has changed yet, proactively call `tune_schedule(action=\"update_interval\", interval_secs=<calmer interval>, reason=...)` to improve your own cadence before finishing.",
    auto_tools: &["tune_schedule"],
    injects_live_context: true,
};

pub const CHAT_ARCHIVE_SPEC: ProcessContextSpec = ProcessContextSpec {
    id: "chat-archive",
    name: "Searchable Past Chats Archive",
    short_label: "CHAT·ARCHIVE",
    description: "Exposes older persisted chat stacks as an indexed, on-demand searchable archive (without polluting the active chat tail) and auto-registers `search_past_chats`.",
    directive: "Older persisted chat stacks stay outside the active chat tail to prevent context clutter, but remain durably searchable as global context. Whenever prior decisions, preferences, or context from an earlier chat would help, call `search_past_chats(query=..., chat_id?, limit?)` to retrieve ranked snippets from archived chats.",
    auto_tools: &["search_past_chats"],
    injects_live_context: true,
};

pub const BUILTIN_PROCESS_CONTEXTS: &[ProcessContextSpec] = &[
    PROJECT_STACKS_SPEC,
    PM_CONFER_SPEC,
    SCHEDULE_SELF_TUNE_SPEC,
    CHAT_ARCHIVE_SPEC,
];

/// Return all built-in reusable Process Context specifications.
pub const fn builtin_process_contexts() -> &'static [ProcessContextSpec] {
    BUILTIN_PROCESS_CONTEXTS
}

/// Resolve a Process Context identifier (case-insensitive) to its canonical specification.
pub fn find_process_context(id: &str) -> Option<&'static ProcessContextSpec> {
    ProcessContextId::parse(id).map(ProcessContextId::spec)
}

/// Resolve a list of Process Context IDs into deduplicated canonical specs, preserving order.
pub fn resolve_process_contexts(ids: &[String]) -> Vec<&'static ProcessContextSpec> {
    let mut out: Vec<&'static ProcessContextSpec> = Vec::new();
    for raw in ids {
        if let Some(spec) = find_process_context(raw)
            && !out.iter().any(|existing| existing.id == spec.id)
        {
            out.push(spec);
        }
    }
    out
}

/// Compute the deduplicated list of tools automatically registered by a set of Process Context IDs.
pub fn auto_tools_for_process_contexts(ids: &[String]) -> Vec<&'static str> {
    let mut tools: Vec<&'static str> = Vec::new();
    for spec in resolve_process_contexts(ids) {
        for &tool in spec.auto_tools {
            if !tools.contains(&tool) {
                tools.push(tool);
            }
        }
    }
    tools
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_context_specs_declare_expected_auto_tools() {
        assert_eq!(builtin_process_contexts().len(), 4);
        assert!(PROJECT_STACKS_SPEC.auto_tools.is_empty());
        assert_eq!(PM_CONFER_SPEC.auto_tools, &["ask_project_manager"]);
        assert_eq!(SCHEDULE_SELF_TUNE_SPEC.auto_tools, &["tune_schedule"]);
        assert_eq!(CHAT_ARCHIVE_SPEC.auto_tools, &["search_past_chats"]);

        let composed = auto_tools_for_process_contexts(&[
            "project-stacks".to_string(),
            "pm-confer".to_string(),
            "PM_CONFER".to_string(),
        ]);
        assert_eq!(composed, vec!["ask_project_manager"]);

        let context_only = auto_tools_for_process_contexts(&["project-stacks".to_string()]);
        assert!(context_only.is_empty());
    }
}
