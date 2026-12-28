use std::fmt;

use std::collections::BTreeMap;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::id::{ProjectId, WorkItemId};

pub const LOCAL_WORKER_ID: &str = "local";
pub const DEFAULT_BUILDER_MODEL: &str = "google-ai-ultra/gemini-4-neon";
pub const DEFAULT_CLAUDE_MODEL: &str = "claude-opus-5-6";
pub const DEFAULT_AGY_MODEL: &str = "gemini-4-neon-high";
pub const DEFAULT_MASTER_PAIR_SPEC: &str = "agy:gemini-4-neon-high -> codex:gpt-6.3-astra";
pub const DEFAULT_DESIRED_WORKTREE_LIMIT: u8 = 3;

/// Identifier for the host / worker machine where a workspace or builder thread lives.
///
/// Defaults to `"local"` on the coordinator host and cleanly addresses future remote/edge workers
/// (e.g., `"mac-studio-1"`, `"gpu-box-east"`) without coupling paths to the local filesystem.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WorkerId(String);

impl WorkerId {
    pub fn local() -> Self {
        Self(LOCAL_WORKER_ID.to_string())
    }

    pub fn new(raw: impl Into<String>) -> Self {
        let s = raw.into();
        let trimmed = s.trim();
        if trimmed.is_empty() {
            Self::local()
        } else {
            Self(trimmed.to_string())
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_local(&self) -> bool {
        self.0 == LOCAL_WORKER_ID
    }
}

impl Default for WorkerId {
    fn default() -> Self {
        Self::local()
    }
}

impl fmt::Display for WorkerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for WorkerId {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl From<String> for WorkerId {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

/// Supported coding builder harnesses behind the universal `WorkerHarnessAdapter` trait.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessKind {
    #[default]
    Pi,
    Codex,
    Claude,
    Agy,
    OpenCode,
    /// Native paired Master-over-Subordinate harness (one coding harness driving another managed coding harness).
    Master,
}

impl HarnessKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pi => "pi",
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Agy => "agy",
            Self::OpenCode => "opencode",
            Self::Master => "master",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pi" | "pi.dev" | "pi-dev" => Some(Self::Pi),
            "codex" | "codex-cli" => Some(Self::Codex),
            "claude" | "claude-cli" | "claude-code" | "claude-opus" | "opus" => Some(Self::Claude),
            "agy" | "antigravity" | "antigravity-cli" => Some(Self::Agy),
            "opencode" | "open-code" => Some(Self::OpenCode),
            "master" | "paired" | "driver" | "master-driver" | "master_driver" => {
                Some(Self::Master)
            }
            _ => None,
        }
    }

    pub fn is_master(&self) -> bool {
        matches!(self, Self::Master)
    }

    pub fn default_model(&self) -> &'static str {
        match self {
            Self::Pi => DEFAULT_BUILDER_MODEL,
            Self::Codex => "gpt-6.3-astra",
            Self::Claude => DEFAULT_CLAUDE_MODEL,
            Self::Agy => "gemini-4-neon-high",
            Self::OpenCode => "gpt-6.3-astra",
            Self::Master => DEFAULT_MASTER_PAIR_SPEC,
        }
    }
}

/// Workspace editing permissions granted to the Master harness while driving a Subordinate harness.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MasterAccessMode {
    /// Default: Master reads files, inspects diffs, runs verification checks & `anvil-drive`,
    /// answers subordinate questions, and steers; Subordinate makes all workspace code edits.
    #[default]
    HandsOffSupervisor,
    /// Master may edit workspace files directly while Subordinate is idle, and yields write access
    /// whenever a Subordinate turn is in flight.
    TurnLockedReadWrite,
    /// Strictly read-only Master (no direct edits or mutating commands).
    ReadOnly,
}

impl MasterAccessMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HandsOffSupervisor => "hands_off_supervisor",
            Self::TurnLockedReadWrite => "turn_locked_rw",
            Self::ReadOnly => "read_only",
        }
    }

    pub const fn short_tag(self) -> &'static str {
        match self {
            Self::HandsOffSupervisor => "supervisor",
            Self::TurnLockedReadWrite => "rw",
            Self::ReadOnly => "ro",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "hands_off_supervisor" | "hands-off" | "hands_off" | "supervisor" | "default" | "" => {
                Some(Self::HandsOffSupervisor)
            }
            "turn_locked_rw" | "turn-locked-rw" | "turn_locked" | "rw" | "read_write" => {
                Some(Self::TurnLockedReadWrite)
            }
            "read_only" | "read-only" | "readonly" | "ro" => Some(Self::ReadOnly),
            _ => None,
        }
    }
}

/// Named preset for configuring a native `HarnessKind::Master` pair in Studio UI / CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct MasterPairPreset {
    pub id: &'static str,
    pub label: &'static str,
    pub spec: &'static str,
    pub description: &'static str,
}

pub const BUILTIN_MASTER_PAIR_PRESETS: &[MasterPairPreset] = &[
    MasterPairPreset {
        id: "neon-astra",
        label: "Neon (Agy) → GPT-6.3 Astra",
        spec: "agy:gemini-4-neon-high -> codex:gpt-6.3-astra",
        description: "Gemini 4 Neon High in Antigravity driving GPT-6.3 Astra in Codex (Hands-Off Supervisor)",
    },
    MasterPairPreset {
        id: "neon-xhigh-astra",
        label: "Neon XHigh (Agy) → GPT-6.3 Astra XHigh",
        spec: "agy:gemini-4-neon-xhigh -> codex:gpt-6.3-astra:xhigh",
        description: "Gemini 4 Neon XHigh in Antigravity driving GPT-6.3 Astra at XHigh reasoning in Codex",
    },
    MasterPairPreset {
        id: "pi-neon-astra",
        label: "Neon (Pi) → GPT-6.3 Astra",
        spec: "pi:google-ai-ultra/gemini-4-neon -> codex:gpt-6.3-astra",
        description: "Gemini 4 Neon in Pi driving GPT-6.3 Astra in Codex with tool-enforced read/verify supervisor mode",
    },
    MasterPairPreset {
        id: "opus-astra",
        label: "Claude Opus 5.6 → GPT-6.3 Astra",
        spec: "claude:claude-opus-5-6 -> codex:gpt-6.3-astra",
        description: "Claude Opus 5.6 driving GPT-6.3 Astra in Codex (Edit/Write structurally blocked on Master)",
    },
    MasterPairPreset {
        id: "neon-opus",
        label: "Neon (Agy) → Claude Opus 5.6",
        spec: "agy:gemini-4-neon-high -> claude:claude-opus-5-6",
        description: "Gemini 4 Neon High driving Claude Opus 5.6 for UI/UX craft and holistic refactors",
    },
];

/// Canonical specification of a native `HarnessKind::Master` pairing (`master -> subordinate`).
///
/// Serializes cleanly into a single `model` string (e.g. `"agy:gemini-4-neon-high -> codex:gpt-6.3-astra"`
/// or `"agy:gemini-4-neon-high -> codex:gpt-6.3-astra | rw"`) so the entire Anvil stack (ProjectProperties,
/// WorkItem, ScheduledTask, StackLease, RemoteWorkerAdapter, CLI, Studio) treats it as one native harness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MasterHarnessSpec {
    pub master_harness: HarnessKind,
    pub master_model: String,
    pub subordinate_harness: HarnessKind,
    pub subordinate_model: String,
    #[serde(default)]
    pub master_access: MasterAccessMode,
}

impl Default for MasterHarnessSpec {
    fn default() -> Self {
        Self {
            master_harness: HarnessKind::Agy,
            master_model: "gemini-4-neon-high".to_string(),
            subordinate_harness: HarnessKind::Codex,
            subordinate_model: "gpt-6.3-astra".to_string(),
            master_access: MasterAccessMode::HandsOffSupervisor,
        }
    }
}

impl MasterHarnessSpec {
    /// Parse a Master pair expression or preset slug into a validated [`MasterHarnessSpec`].
    ///
    /// Accepted forms:
    /// - Empty / `"default"` / `"neon->astra"` / `"neon-astra"` / `"neon-drives-astra"`
    /// - Built-in preset slugs (`"neon-xhigh-astra"`, `"pi-neon-astra"`, `"opus-astra"`, `"neon-opus"`)
    /// - Explicit `"<master_harness>[:<master_model>] -> <sub_harness>[:<sub_model>][ | supervisor|rw|ro]"`
    ///   (also accepts `=>`, `→`, or `drives` as separator)
    pub fn parse(raw: &str) -> std::result::Result<Self, String> {
        let mut trimmed = raw.trim();
        if let Some((head, rest)) = trimmed.split_once('/')
            && HarnessKind::parse_loose(head) == Some(HarnessKind::Master)
            && !rest.trim().is_empty()
        {
            trimmed = rest.trim();
        } else if let Some((head, rest)) = trimmed.split_once(':')
            && HarnessKind::parse_loose(head) == Some(HarnessKind::Master)
            && !rest.trim().is_empty()
            && !is_valid_reasoning_effort(rest)
        {
            trimmed = rest.trim();
        }
        if trimmed.is_empty()
            || matches!(
                trimmed.to_ascii_lowercase().as_str(),
                "default" | "neon->astra" | "neon-astra" | "neon-drives-astra" | "neon drives astra"
            )
        {
            return Ok(Self::default());
        }

        // Optional trailing `| <mode>` suffix (e.g. `| rw`, `| turn_locked_rw`, `| ro`, `| supervisor`).
        let (pair_part, access_mode) = match trimmed.rsplit_once('|') {
            Some((lhs, rhs)) => {
                let parsed_mode = MasterAccessMode::parse_loose(rhs).ok_or_else(|| {
                    format!(
                        "invalid master access mode '{}' (expected supervisor, rw, or ro)",
                        rhs.trim()
                    )
                })?;
                (lhs.trim(), parsed_mode)
            }
            None => (trimmed, MasterAccessMode::HandsOffSupervisor),
        };

        let lower_pair = pair_part.to_ascii_lowercase();
        for preset in BUILTIN_MASTER_PAIR_PRESETS {
            if lower_pair == preset.id {
                let mut spec = Self::parse(preset.spec)?;
                spec.master_access = access_mode;
                return Ok(spec);
            }
        }
        match lower_pair.as_str() {
            "neon-xhigh->astra"
            | "neon-xhigh-drives-astra"
            | "neon-xhigh->astra-xhigh"
            | "neon-xhigh-astra-xhigh" => {
                return Ok(Self {
                    master_harness: HarnessKind::Agy,
                    master_model: "gemini-4-neon-xhigh".to_string(),
                    subordinate_harness: HarnessKind::Codex,
                    subordinate_model: "gpt-6.3-astra:xhigh".to_string(),
                    master_access: access_mode,
                });
            }
            "pi-neon->astra" | "pi->astra" => {
                return Ok(Self {
                    master_harness: HarnessKind::Pi,
                    master_model: DEFAULT_BUILDER_MODEL.to_string(),
                    subordinate_harness: HarnessKind::Codex,
                    subordinate_model: "gpt-6.3-astra".to_string(),
                    master_access: access_mode,
                });
            }
            "opus->astra" | "claude->astra" => {
                return Ok(Self {
                    master_harness: HarnessKind::Claude,
                    master_model: DEFAULT_CLAUDE_MODEL.to_string(),
                    subordinate_harness: HarnessKind::Codex,
                    subordinate_model: "gpt-6.3-astra".to_string(),
                    master_access: access_mode,
                });
            }
            "neon->opus" | "neon->claude" => {
                return Ok(Self {
                    master_harness: HarnessKind::Agy,
                    master_model: "gemini-4-neon-high".to_string(),
                    subordinate_harness: HarnessKind::Claude,
                    subordinate_model: DEFAULT_CLAUDE_MODEL.to_string(),
                    master_access: access_mode,
                });
            }
            _ => {}
        }

        let (lhs, rhs) = split_master_pair_sides(pair_part).ok_or_else(|| {
            format!(
                "invalid master harness spec '{raw}'; expected '<master_harness>:<master_model> -> <sub_harness>:<sub_model>' (e.g. '{DEFAULT_MASTER_PAIR_SPEC}')"
            )
        })?;

        let (master_harness, master_model) = parse_pair_endpoint(lhs, true)?;
        let (subordinate_harness, subordinate_model) = parse_pair_endpoint(rhs, false)?;

        if master_harness.is_master() || subordinate_harness.is_master() {
            return Err("recursive master -> master nesting is not permitted".to_string());
        }

        Ok(Self {
            master_harness,
            master_model,
            subordinate_harness,
            subordinate_model,
            master_access: access_mode,
        })
    }

    pub fn parse_or_default(raw: &str) -> Self {
        Self::parse(raw).unwrap_or_default()
    }

    /// Canonical single-string representation used in `model` / `preferred_model`.
    pub fn canonical_spec(&self) -> String {
        let base = format!(
            "{}:{} -> {}:{}",
            self.master_harness.as_str(),
            self.master_model.trim(),
            self.subordinate_harness.as_str(),
            self.subordinate_model.trim()
        );
        match self.master_access {
            MasterAccessMode::HandsOffSupervisor => base,
            mode => format!("{base} | {}", mode.short_tag()),
        }
    }

    /// Compact human-readable pair label (e.g. `"agy:neon-high → codex:gpt-6.3-astra"`).
    pub fn short_label(&self) -> String {
        let short_m = shorten_model_slug(&self.master_model);
        let short_s = shorten_model_slug(&self.subordinate_model);
        format!(
            "{}:{short_m} → {}:{short_s}",
            self.master_harness.as_str(),
            self.subordinate_harness.as_str()
        )
    }
}

fn split_master_pair_sides(input: &str) -> Option<(&str, &str)> {
    for sep in ["->", "=>", "→"] {
        if let Some((l, r)) = input.split_once(sep) {
            return Some((l.trim(), r.trim()));
        }
    }
    let lower = input.to_ascii_lowercase();
    if let Some(idx) = lower.find(" drives ") {
        let l = input[..idx].trim();
        let r = input[idx + " drives ".len()..].trim();
        return Some((l, r));
    }
    None
}

fn parse_pair_endpoint(raw: &str, is_master: bool) -> std::result::Result<(HarnessKind, String), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!(
            "{} endpoint must not be empty",
            if is_master { "master" } else { "subordinate" }
        ));
    }
    // Split `<harness>:<model>` only when the prefix before `:` is a known HarnessKind
    // and the suffix is not a bare reasoning-effort token (preserving `opus:high` and
    // `provider/model:effort` when someone omits harness prefix).
    if let Some((prefix, rest)) = trimmed.split_once(':')
        && let Some(harness) = HarnessKind::parse_loose(prefix)
        && !is_valid_reasoning_effort(rest)
    {
        let model = rest.trim();
        let resolved_model = if model.is_empty() {
            default_pair_model_for_harness(harness).to_string()
        } else {
            model.to_string()
        };
        return Ok((harness, resolved_model));
    }

    // Split canonical `<harness>/<model>` prefixes (`agy/...`, `claude/...`, `claude-cli/...`,
    // `codex/...`, `pi/...`) BEFORE the generic provider/model `Pi` fallback.
    if let Some((prefix, rest)) = trimmed.split_once('/')
        && let Some(harness) = HarnessKind::parse_loose(prefix)
    {
        let model = rest.trim();
        let resolved_model = if model.is_empty() {
            default_pair_model_for_harness(harness).to_string()
        } else {
            model.to_string()
        };
        return Ok((harness, resolved_model));
    }

    if let Some(harness) = HarnessKind::parse_loose(trimmed) {
        return Ok((harness, default_pair_model_for_harness(harness).to_string()));
    }

    // Friendly model-only shorthands (e.g. `neon -> gpt-6.3-astra`, `opus -> astra`).
    let lower = trimmed.to_ascii_lowercase();
    if lower == "neon" || lower.starts_with("gemini-4-neon") || lower == "neon-high" {
        let model = if lower == "neon" {
            "gemini-4-neon-high".to_string()
        } else {
            trimmed.to_string()
        };
        return Ok((HarnessKind::Agy, model));
    }
    if lower == "neon-xhigh" {
        return Ok((HarnessKind::Agy, "gemini-4-neon-xhigh".to_string()));
    }
    if lower == "astra-xhigh" || lower == "gpt-6.3-astra-xhigh" || lower == "gpt-astra-6.3-xhigh" {
        return Ok((HarnessKind::Codex, "gpt-6.3-astra:xhigh".to_string()));
    }
    if lower == "astra" || lower == "gpt-astra-6.3" || lower == "gpt-6.3-astra" || lower.starts_with("gpt-") {
        let model = if lower == "astra" || lower == "gpt-astra-6.3" {
            "gpt-6.3-astra".to_string()
        } else {
            trimmed.to_string()
        };
        return Ok((HarnessKind::Codex, model));
    }
    if lower == "opus" || lower.starts_with("claude-") {
        let model = if lower == "opus" {
            DEFAULT_CLAUDE_MODEL.to_string()
        } else {
            trimmed.to_string()
        };
        return Ok((HarnessKind::Claude, model));
    }
    if trimmed.contains('/') {
        return Ok((HarnessKind::Pi, trimmed.to_string()));
    }

    Err(format!(
        "unrecognized {} harness/model '{trimmed}'; specify '<harness>:<model>' using agy, pi, codex, or claude",
        if is_master { "master" } else { "subordinate" }
    ))
}

fn default_pair_model_for_harness(harness: HarnessKind) -> &'static str {
    match harness {
        HarnessKind::Codex => "gpt-6.3-astra",
        other => other.default_model(),
    }
}

fn shorten_model_slug(model: &str) -> String {
    let bare = model.rsplit('/').next().unwrap_or(model).trim();
    bare.strip_prefix("gemini-4-")
        .or_else(|| bare.strip_prefix("claude-"))
        .unwrap_or(bare)
        .to_string()
}

/// Canonical reasoning-effort levels recognized across Codex, Agy, Claude, and Pi harnesses.
pub fn is_valid_reasoning_effort(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra" | "persistent"
    )
}

/// Split an optional trailing `:<effort>` suffix from a model string
/// (e.g. `"gpt-6.3-astra:xhigh"` -> `("gpt-6.3-astra", Some("xhigh"))`),
/// while preserving provider prefixes (`"openai-codex/gpt-6.3-astra:xhigh"`).
pub fn split_model_and_effort(raw: &str) -> (String, Option<String>) {
    let trimmed = raw.trim();
    if let Some((lhs, rhs)) = trimmed.rsplit_once(':')
        && !lhs.trim().is_empty()
        && is_valid_reasoning_effort(rhs)
    {
        return (
            lhs.trim().to_string(),
            Some(rhs.trim().to_ascii_lowercase()),
        );
    }
    (trimmed.to_string(), None)
}

/// Split a Claude model string (e.g. `claude-cli/claude-opus-5-6:xhigh`, `haiku 5.5`) into
/// `(exact_claude_model_id, optional_cli_effort)`.
pub fn normalize_claude_model_and_effort(raw: &str) -> (String, Option<String>) {
    let (without_effort, explicit_effort) = split_model_and_effort(raw);
    let mut trimmed = without_effort.trim();
    if let Some((prefix, rest)) = trimmed.split_once(':')
        && HarnessKind::parse_loose(prefix) == Some(HarnessKind::Claude)
        && !rest.trim().is_empty()
    {
        trimmed = rest.trim();
    }
    if trimmed.is_empty() {
        return (DEFAULT_CLAUDE_MODEL.to_string(), explicit_effort);
    }
    let bare = trimmed
        .split_once('/')
        .map(|(_, right)| right.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(trimmed);
    let lower = bare.to_ascii_lowercase();
    let normalized = match lower.as_str() {
        "opus"
        | "claude-opus"
        | "opus-5-6"
        | "opus 5.6"
        | "claude opus 5.6"
        | "claude-opus-5.6"
        | "claude-opus-5-6" => DEFAULT_CLAUDE_MODEL.to_string(),
        "opus-5-5" | "opus 5.5" | "claude opus 5.5" | "claude-opus-5.5" | "claude-opus-5-5" => {
            "claude-opus-5-5".to_string()
        }
        "sonnet"
        | "claude-sonnet"
        | "sonnet-5-5"
        | "sonnet 5.5"
        | "claude sonnet 5.5"
        | "claude-sonnet-5.5" => "claude-sonnet-5-5".to_string(),
        "haiku"
        | "claude-haiku"
        | "haiku-5-5"
        | "haiku 5.5"
        | "claude haiku 5.5"
        | "claude-haiku-5.5" => "claude-haiku-5-5".to_string(),
        _ => bare.to_string(),
    };
    (normalized, explicit_effort)
}

/// Split an Antigravity CLI model string into `(exact_agy_model_slug, optional_cli_effort)`.
///
/// When an explicit `:<effort>` override is present (e.g. `gemini-4-neon-high:low` or
/// `claude-sonnet-5-5-high:low`), any conflicting trailing `-(low|medium|high|xhigh)` suffix
/// on the base slug is stripped before remapping to the target effort tier.
pub fn normalize_agy_model_and_effort(raw: &str) -> (String, Option<String>) {
    let (without_effort, explicit_effort) = split_model_and_effort(raw);
    let mut trimmed = without_effort.trim();
    if let Some((prefix, rest)) = trimmed.split_once(':')
        && HarnessKind::parse_loose(prefix) == Some(HarnessKind::Agy)
        && !rest.trim().is_empty()
    {
        trimmed = rest.trim();
    }
    if trimmed.is_empty() {
        return (
            DEFAULT_AGY_MODEL.to_string(),
            explicit_effort.or_else(|| Some("high".to_string())),
        );
    }
    let bare = trimmed
        .split_once('/')
        .map(|(_, right)| right.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(trimmed);
    let lower = bare.to_ascii_lowercase();
    let lower_for_match = if explicit_effort.is_some() {
        lower
            .strip_suffix("-xhigh")
            .or_else(|| lower.strip_suffix("-high"))
            .or_else(|| lower.strip_suffix("-medium"))
            .or_else(|| lower.strip_suffix("-low"))
            .filter(|s| !s.is_empty())
            .unwrap_or(lower.as_str())
    } else {
        lower.as_str()
    };
    let slug = match (lower_for_match, explicit_effort.as_deref()) {
        ("neon" | "gemini-4-neon" | "gemini 4 neon", Some("xhigh" | "max")) => {
            "gemini-4-neon-xhigh".to_string()
        }
        ("neon" | "gemini-4-neon" | "gemini 4 neon", Some("medium")) => {
            "gemini-4-neon-medium".to_string()
        }
        ("neon" | "gemini-4-neon" | "gemini 4 neon", Some("low")) => {
            "gemini-4-neon-low".to_string()
        }
        ("neon" | "neon-high" | "gemini-4-neon" | "gemini 4 neon", _) => {
            DEFAULT_AGY_MODEL.to_string()
        }
        ("neon-xhigh" | "gemini 4 neon xhigh", _) => "gemini-4-neon-xhigh".to_string(),
        ("neon-medium" | "gemini 4 neon medium", _) => "gemini-4-neon-medium".to_string(),
        ("neon-low" | "gemini 4 neon low", _) => "gemini-4-neon-low".to_string(),
        ("carbon" | "gemini-4-carbon" | "gemini 4 carbon", Some("medium")) => {
            "gemini-4-carbon-medium".to_string()
        }
        ("carbon" | "gemini-4-carbon" | "gemini 4 carbon", Some("low")) => {
            "gemini-4-carbon-low".to_string()
        }
        ("carbon" | "carbon-high" | "gemini-4-carbon" | "gemini 4 carbon", _) => {
            "gemini-4-carbon-high".to_string()
        }
        ("hydrogen" | "gemini-4-hydrogen" | "gemini 4 hydrogen", Some("xhigh" | "max")) => {
            "gemini-4-hydrogen-xhigh".to_string()
        }
        ("hydrogen" | "gemini-4-hydrogen" | "gemini 4 hydrogen", Some("medium")) => {
            "gemini-4-hydrogen-medium".to_string()
        }
        ("hydrogen" | "gemini-4-hydrogen" | "gemini 4 hydrogen", Some("low")) => {
            "gemini-4-hydrogen-low".to_string()
        }
        ("hydrogen" | "hydrogen-high" | "gemini-4-hydrogen" | "gemini 4 hydrogen", _) => {
            "gemini-4-hydrogen-high".to_string()
        }
        ("claude-sonnet-5-5" | "claude sonnet 5.5" | "sonnet", Some("low")) => {
            "claude-sonnet-5-5-low".to_string()
        }
        ("claude-sonnet-5-5" | "claude sonnet 5.5" | "sonnet", Some("medium")) => {
            "claude-sonnet-5-5-medium".to_string()
        }
        ("claude-sonnet-5-5" | "claude sonnet 5.5" | "sonnet", _) => {
            "claude-sonnet-5-5-high".to_string()
        }
        ("claude-opus-5-6-low", _)
        | ("claude-opus-5-6" | "claude opus 5.6" | "opus-5-6" | "opus 5.6" | "opus", Some("low")) => {
            "claude-opus-5-5-low".to_string()
        }
        ("claude-opus-5-6-medium", _)
        | (
            "claude-opus-5-6" | "claude opus 5.6" | "opus-5-6" | "opus 5.6" | "opus",
            Some("medium"),
        ) => "claude-opus-5-5-medium".to_string(),
        ("claude-opus-5-6-high", _)
        | ("claude-opus-5-6" | "claude opus 5.6" | "opus-5-6" | "opus 5.6" | "opus", _) => {
            "claude-opus-5-5-high".to_string()
        }
        ("claude-opus-5-5" | "claude opus 5.5" | "opus-5-5" | "opus 5.5", Some("low")) => {
            "claude-opus-5-5-low".to_string()
        }
        ("claude-opus-5-5" | "claude opus 5.5" | "opus-5-5" | "opus 5.5", Some("medium")) => {
            "claude-opus-5-5-medium".to_string()
        }
        ("claude-opus-5-5" | "claude opus 5.5" | "opus-5-5" | "opus 5.5", _) => {
            "claude-opus-5-5-high".to_string()
        }
        _ => bare.to_string(),
    };
    let sl = slug.to_ascii_lowercase();
    let slug_effort = ["xhigh", "high", "medium", "low"]
        .into_iter()
        .find(|lvl| sl.ends_with(&format!("-{lvl}")))
        .map(str::to_string);
    // `agy`'s live Claude catalog only accepts the reasoning tier encoded on the resolved slug
    // (`low` | `medium` | `high`), so clamp away unsupported explicit suffixes like `:xhigh`.
    let inferred_effort = if sl.starts_with("claude-") && slug_effort.is_some() {
        slug_effort
    } else {
        explicit_effort.or(slug_effort)
    };
    (slug, inferred_effort)
}

/// Live dual-harness telemetry attached to a `HarnessKind::Master` thread snapshot so Iso Studio
/// and debuggers visually display both Master and Subordinate harnesses working together as one
/// native abstraction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedHarnessState {
    pub master_harness: HarnessKind,
    pub master_model: String,
    #[serde(default)]
    pub master_status: ThreadStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub master_active_tool: Option<String>,
    #[serde(default)]
    pub master_access: MasterAccessMode,
    #[serde(default)]
    pub master_input_tokens: u64,
    #[serde(default)]
    pub master_output_tokens: u64,
    pub subordinate_harness: HarnessKind,
    pub subordinate_model: String,
    #[serde(default)]
    pub subordinate_status: ThreadStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subordinate_active_tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subordinate_backoff: Option<ProviderBackoffState>,
    #[serde(default)]
    pub subordinate_input_tokens: u64,
    #[serde(default)]
    pub subordinate_output_tokens: u64,
    #[serde(default)]
    pub handoff_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_handoff_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_playbooks: Vec<String>,
}

impl PairedHarnessState {
    pub fn from_spec(spec: &MasterHarnessSpec) -> Self {
        Self {
            master_harness: spec.master_harness,
            master_model: spec.master_model.clone(),
            master_status: ThreadStatus::Idle,
            master_active_tool: None,
            master_access: spec.master_access,
            master_input_tokens: 0,
            master_output_tokens: 0,
            subordinate_harness: spec.subordinate_harness,
            subordinate_model: spec.subordinate_model.clone(),
            subordinate_status: ThreadStatus::Idle,
            subordinate_active_tool: None,
            subordinate_backoff: None,
            subordinate_input_tokens: 0,
            subordinate_output_tokens: 0,
            handoff_count: 0,
            last_handoff_summary: None,
            active_playbooks: Vec::new(),
        }
    }
}

impl fmt::Display for HarnessKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Worker-addressed workspace location (supports both local paths and future remote worker paths).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceBinding {
    #[serde(default)]
    pub worker_id: WorkerId,
    /// Path string on `worker_id` (not assumed to exist locally unless `worker_id.is_local()`).
    pub path: String,
    #[serde(default)]
    pub verified_git: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_remote: Option<String>,
}

impl WorkspaceBinding {
    pub fn local(path: impl Into<String>) -> Self {
        Self {
            worker_id: WorkerId::local(),
            path: path.into(),
            verified_git: false,
            default_branch: None,
            git_remote: None,
        }
    }

    pub fn on_worker(worker_id: impl Into<WorkerId>, path: impl Into<String>) -> Self {
        Self {
            worker_id: worker_id.into(),
            path: path.into(),
            verified_git: false,
            default_branch: None,
            git_remote: None,
        }
    }

    pub fn with_git_verified(mut self, verified: bool) -> Self {
        self.verified_git = verified;
        self
    }

    pub fn with_branch(mut self, branch: impl Into<String>) -> Self {
        let b = branch.into();
        if !b.trim().is_empty() {
            self.default_branch = Some(b);
        }
        self
    }

    pub fn with_remote(mut self, remote: impl Into<String>) -> Self {
        let r = remote.into();
        if !r.trim().is_empty() {
            self.git_remote = Some(r);
        }
        self
    }

    pub fn compact_label(&self) -> String {
        let git_tag = if self.verified_git { " [git]" } else { "" };
        format!("{}:{}{git_tag}", self.worker_id, self.path)
    }
}

/// Recorded replica of a project's git workspace on a specific cluster node.
///
/// Tracks per-node filesystem paths, last-synced git commit/branch, and whether uncommitted
/// dirty working-tree edits were mirrored via Anvil's internal sync ref (`refs/anvil/sync/*`),
/// enabling zero-friction Just-In-Time (JIT) cross-node handoffs and safe offline failover.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceReplica {
    /// Persistent worker / node identifier (e.g. `"node-5375..."`, `"archlinux"`, or `"local"`).
    pub worker_id: WorkerId,
    /// Human-readable host label when last synced (e.g. `"ubuntu-wsl"`, `"archlinux"`, `"mac-studio"`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub worker_label: String,
    /// Filesystem path of the replicated git workspace on `worker_id`.
    pub path: String,
    /// Active git branch synced onto this node (e.g. `"main"`, `"master"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Full 40-char `HEAD` commit SHA when last synced (or `None` for an unborn empty repo).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_commit: Option<String>,
    /// Internal Anvil sync commit SHA (`refs/anvil/sync/*`) if uncommitted edits were captured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_commit: Option<String>,
    /// True when uncommitted tracked/untracked edits were synced into this replica's working tree.
    #[serde(default)]
    pub has_dirty_snapshot: bool,
    /// Monotonic replication generation on this project (higher = fresher).
    #[serde(default)]
    pub sync_generation: u64,
    /// Git tree OID of the working tree when last synced (used for exact divergence detection).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_tree_oid: Option<String>,
    pub last_synced_at: DateTime<Utc>,
}

impl WorkspaceReplica {
    pub fn from_binding(
        binding: &WorkspaceBinding,
        worker_label: impl Into<String>,
        sync_generation: u64,
    ) -> Self {
        Self {
            worker_id: binding.worker_id.clone(),
            worker_label: worker_label.into(),
            path: binding.path.clone(),
            branch: binding.default_branch.clone(),
            head_commit: None,
            sync_commit: None,
            has_dirty_snapshot: false,
            sync_generation,
            working_tree_oid: None,
            last_synced_at: Utc::now(),
        }
    }

    pub fn to_binding(&self) -> WorkspaceBinding {
        let mut b = WorkspaceBinding::on_worker(self.worker_id.clone(), self.path.clone())
            .with_git_verified(true);
        if let Some(ref br) = self.branch {
            b = b.with_branch(br.clone());
        }
        b
    }

    pub fn matches_worker(&self, candidate: &str) -> bool {
        let c = candidate.trim();
        if c.is_empty() {
            return false;
        }
        self.worker_id.as_str().eq_ignore_ascii_case(c)
            || (!self.worker_label.is_empty() && self.worker_label.eq_ignore_ascii_case(c))
    }
}

/// Lifecycle state for a dedicated acquirable project property managed by the Property Steward.
///
/// - `Missing`: property has not been acquired yet; Property Steward may check/ask when needed.
/// - `Acquired(T)`: property is populated; Property Steward permanently turns off (0 LLM calls).
/// - `Dismissed`: user explicitly told Anvil to stop asking; permanently turns off (0 LLM calls).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "value", rename_all = "snake_case")]
pub enum PropertyState<T> {
    #[default]
    Missing,
    Acquired(T),
    Dismissed,
}

impl<T> PropertyState<T> {
    pub fn is_missing(&self) -> bool {
        matches!(self, Self::Missing)
    }

    pub fn is_acquired(&self) -> bool {
        matches!(self, Self::Acquired(_))
    }

    pub fn is_dismissed(&self) -> bool {
        matches!(self, Self::Dismissed)
    }

    /// Returns `true` when the Property Steward should stay permanently silent for this property.
    pub fn is_resolved(&self) -> bool {
        !self.is_missing()
    }

    pub fn as_acquired(&self) -> Option<&T> {
        match self {
            Self::Acquired(v) => Some(v),
            _ => None,
        }
    }

    pub fn state_label(&self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Acquired(_) => "acquired",
            Self::Dismissed => "dismissed",
        }
    }
}

fn default_builder_model() -> String {
    DEFAULT_BUILDER_MODEL.to_string()
}

fn default_desired_worktree_limit() -> u8 {
    DEFAULT_DESIRED_WORKTREE_LIMIT
}

/// Per-project tuning overrides for one Shared Agent Hall profile (`human-trier`, `videographer`,
/// or any Hall specialist), stored strictly inside a single project's [`ProjectProperties`] so
/// project-specific instructions, URLs, launch hints, and model overrides NEVER bleed across projects.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectAgentTuning {
    /// Standing project-specific instructions injected ONLY when this Hall profile runs on this project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// Optional app/preview URL override for this Hall profile on this project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_url: Option<String>,
    /// Optional launch command/hint override for this Hall profile on this project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_hint: Option<String>,
    /// Optional preferred execution cluster node for this Hall profile on this project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_node: Option<String>,
    /// Optional harness override for this Hall profile on this project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_override: Option<String>,
    /// Optional model override for this Hall profile on this project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_override: Option<String>,
    /// Additional `AttachedOnly` Composable Context IDs attached ONLY for this profile on this project.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attached_contexts: Vec<String>,
    /// When `true`, this global Shared Agent Hall profile is disabled for this specific project.
    #[serde(default)]
    pub disabled: bool,
}

impl ProjectAgentTuning {
    pub fn normalized(&self) -> Self {
        let trim_opt = |opt: &Option<String>| -> Option<String> {
            opt.as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        };
        let mut attached_contexts = Vec::new();
        for c in &self.attached_contexts {
            let trimmed = c.trim();
            if !trimmed.is_empty()
                && !attached_contexts
                    .iter()
                    .any(|e: &String| e.eq_ignore_ascii_case(trimmed))
            {
                attached_contexts.push(trimmed.to_string());
            }
        }
        Self {
            instructions: trim_opt(&self.instructions),
            target_url: trim_opt(&self.target_url),
            launch_hint: trim_opt(&self.launch_hint),
            target_node: trim_opt(&self.target_node),
            harness_override: trim_opt(&self.harness_override),
            model_override: trim_opt(&self.model_override),
            attached_contexts,
            disabled: self.disabled,
        }
    }

    pub fn is_empty(&self) -> bool {
        !self.disabled
            && self.instructions.as_deref().map(str::trim).unwrap_or("").is_empty()
            && self.target_url.as_deref().map(str::trim).unwrap_or("").is_empty()
            && self.launch_hint.as_deref().map(str::trim).unwrap_or("").is_empty()
            && self.target_node.as_deref().map(str::trim).unwrap_or("").is_empty()
            && self.harness_override.as_deref().map(str::trim).unwrap_or("").is_empty()
            && self.model_override.as_deref().map(str::trim).unwrap_or("").is_empty()
            && self.attached_contexts.is_empty()
    }
}

/// Canonical 4-layer resolved runtime parameters for invoking an Agent Hall profile on a project:
/// `per-call override -> ProjectProperties.agent_tunings[profile_id] -> ProjectProperties defaults -> AgentProfile defaults`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedAgentInvocation {
    pub target_url: Option<String>,
    pub launch_hint: Option<String>,
    pub target_node: Option<String>,
    pub harness_override: Option<String>,
    pub model_override: Option<String>,
    pub standing_instructions: Option<String>,
    pub attached_contexts: Vec<String>,
    pub disabled: bool,
}

/// Resolve effective invocation parameters across the 4 tuning layers so Human Trier, Artifact
/// Producer, and Specialist runners never duplicate or drift on override precedence.
#[allow(clippy::too_many_arguments)]
pub fn resolve_project_agent_tuning(
    call_target_url: Option<&str>,
    call_launch_hint: Option<&str>,
    call_target_node: Option<&str>,
    project_props: Option<&ProjectProperties>,
    profile_id: &str,
    profile_target_url: Option<&str>,
    profile_launch_hint: Option<&str>,
    profile_target_node: Option<&str>,
    profile_harness: Option<HarnessKind>,
    profile_model: Option<&str>,
) -> ResolvedAgentInvocation {
    let clean = |opt: Option<&str>| -> Option<String> {
        opt.map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    };
    let tuning = project_props.and_then(|p| {
        p.agent_tunings
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(profile_id))
            .map(|(_, v)| v)
    });
    let target_url = clean(call_target_url)
        .or_else(|| clean(tuning.and_then(|t| t.target_url.as_deref())))
        .or_else(|| clean(project_props.and_then(|p| p.preview_url.as_deref())))
        .or_else(|| clean(profile_target_url));
    let launch_hint = clean(call_launch_hint)
        .or_else(|| clean(tuning.and_then(|t| t.launch_hint.as_deref())))
        .or_else(|| clean(project_props.and_then(|p| p.launch_hint.as_deref())))
        .or_else(|| clean(profile_launch_hint));
    let target_node = clean(call_target_node)
        .or_else(|| clean(tuning.and_then(|t| t.target_node.as_deref())))
        .or_else(|| clean(profile_target_node));
    let harness_override = clean(tuning.and_then(|t| t.harness_override.as_deref()))
        .or_else(|| profile_harness.map(|h| h.as_str().to_string()));
    let model_override = clean(tuning.and_then(|t| t.model_override.as_deref()))
        .or_else(|| clean(profile_model));
    let standing_instructions = clean(tuning.and_then(|t| t.instructions.as_deref()));
    let attached_contexts = tuning
        .map(|t| t.attached_contexts.clone())
        .unwrap_or_default();
    let disabled = tuning.is_some_and(|t| t.disabled);

    ResolvedAgentInvocation {
        target_url,
        launch_hint,
        target_node,
        harness_override,
        model_override,
        standing_instructions,
        attached_contexts,
        disabled,
    }
}

fn default_non_coding_flexible() -> bool {
    true
}

fn default_machine_locked() -> bool {
    true
}

/// Time-bounded or reset-bounded temporary coding builder override layered over a project's
/// permanent `preferred_harness` / `preferred_model` (preserving `strict_model_lock` & baseline).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemporaryModelOverride {
    pub harness: HarnessKind,
    pub model: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
    pub created_at: DateTime<Utc>,
    /// Mandatory expiry timestamp after which the project automatically reverts to its permanent baseline.
    pub expires_at: DateTime<Utc>,
    /// Optional provider quota pool (e.g. `"google-ai-ultra"`, `"openai-codex"`) that triggers
    /// early auto-revert once its weekly remaining headroom recovers >= 60%.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revert_on_pool_reset: Option<String>,
    /// Who authorized this temporary override (e.g. `"operator"`, `"quota_strategist"`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub approved_by: String,
}

impl TemporaryModelOverride {
    pub fn is_active_at(&self, now: DateTime<Utc>) -> bool {
        now < self.expires_at
    }
}

/// Dedicated structured properties tracked on each project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectProperties {
    #[serde(default)]
    pub git_repo: PropertyState<WorkspaceBinding>,
    #[serde(default)]
    pub preferred_harness: HarnessKind,
    #[serde(default = "default_builder_model")]
    pub preferred_model: String,
    /// When `true`, NO read-write coding lease or builder dispatch on this project may substitute
    /// a different harness or model (read-only research leases remain permitted on smaller models).
    #[serde(default)]
    pub strict_model_lock: bool,
    /// Optional minimum intelligence tier floor for ALL read-write coding dispatches on this
    /// project (e.g. `"frontier_xhigh"`, `"frontier_high"`, `"balanced"`).
    /// When `strict_model_lock` is `false` and `coding_min_tier` is `"frontier_xhigh"`, coding
    /// builders may rotate across harnesses/providers (e.g. `agy/gemini-4-neon-xhigh` <->
    /// `codex/gpt-6.3-astra:xhigh` <-> `claude/claude-opus-5-6:xhigh`) while fail-closed blocking
    /// any coding downgrade below `frontier_xhigh`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coding_min_tier: Option<String>,
    /// When `true` (default), non-coding work on this project (read-only research, reviews,
    /// QA triers, specialists, PM planning) may freely use whatever verified model/tier makes
    /// sense regardless of `strict_model_lock` or `coding_min_tier`.
    #[serde(default = "default_non_coding_flexible")]
    pub non_coding_flexible: bool,
    /// Optional timed/reset-bound temporary builder override layered on top of `preferred_harness`
    /// and `preferred_model`. Automatically expires at `expires_at` (or when `revert_on_pool_reset`
    /// recovers) without mutating the permanent baseline or `strict_model_lock`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temporary_model_override: Option<TemporaryModelOverride>,
    /// When `true`, the Project Floor Agent will not dispatch new prompts to the builder until resumed.
    #[serde(default)]
    pub builder_paused: bool,
    /// When `true` (default), this project stays strictly locked to its primary bound machine
    /// (`git_repo.worker_id`) — preventing silent cross-node replication or spillover unless
    /// unlocked for dual-machine work/testing, explicitly targeted by the operator, or moved
    /// automatically due to disk pressure on the locked host.
    #[serde(default = "default_machine_locked")]
    pub machine_locked: bool,
    /// Optional 1-based operator focus importance rank (`1` = highest priority project to focus on).
    /// Drives project ordering across UI surfaces, Quota Strategist / Goal Director prioritization,
    /// and default soft quota-share weighting when explicit shares are not overridden.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus_rank: Option<u32>,
    /// Soft desired maximum number of git worktrees (main + linked) the Project Manager aims to stay
    /// at or under. Coordinated by the Project Manager LLM rather than a hard binary error.
    #[serde(default = "default_desired_worktree_limit")]
    pub desired_worktree_limit: u8,
    /// Anti-habit streak: count of soft overrides taken above `desired_worktree_limit` since the repo
    /// last returned at or under budget (resets to `0` once consolidated back `<= desired_worktree_limit`).
    #[serde(default)]
    pub consecutive_worktree_overrides: u8,
    /// Internal rationale recorded if the Project Manager took a rare silent +1 soft override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_worktree_override_reason: Option<String>,
    /// Per-node workspace replicas created via Just-In-Time peer-to-peer git bundle sync.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workspace_replicas: Vec<WorkspaceReplica>,
    /// Default ambient prompt/skill isolation policy for builder harnesses on this project.
    /// Defaults to `Strict` (clean harness start; Anvil controls all system prompts & skills).
    #[serde(default)]
    pub default_context_policy: ContextPolicy,
    /// Additional `AttachedOnly` / `Projects` Composable Context IDs explicitly attached to this project.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attached_contexts: Vec<String>,
    /// Global Composable Context IDs explicitly disabled on this project (e.g. opting a PR-based repo out of `direct-to-master`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_contexts: Vec<String>,
    /// Application-controlled skills always composed onto this project's builders.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub default_skills: Vec<String>,
    /// Project-level default preview/app URL shared by Human Trier & Artifact Producer runs on this project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_url: Option<String>,
    /// Project-level default launch command/hint shared by Human Trier & Artifact Producer runs on this project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_hint: Option<String>,
    /// Strictly per-project Shared Agent Hall tuning overrides keyed by Hall `profile_id`
    /// (e.g. `"human-trier"`, `"videographer"`, `"security-auditor"`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agent_tunings: BTreeMap<String, ProjectAgentTuning>,
}

impl ProjectProperties {
    pub fn next_sync_generation(&self) -> u64 {
        self.workspace_replicas
            .iter()
            .map(|r| r.sync_generation)
            .max()
            .unwrap_or(0)
            + 1
    }

    pub fn upsert_replica(&mut self, mut replica: WorkspaceReplica) {
        let same_replica = |r: &WorkspaceReplica, incoming: &WorkspaceReplica| -> bool {
            r.worker_id == incoming.worker_id
                || (!incoming.worker_label.is_empty()
                    && !r.worker_label.is_empty()
                    && r.worker_label.eq_ignore_ascii_case(&incoming.worker_label))
                || ((r.worker_id.is_local() || incoming.worker_id.is_local())
                    && !r.path.is_empty()
                    && r.path == incoming.path)
        };

        // Preserve canonical non-"local" worker_id & non-empty worker_label across any matching aliases.
        let mut canonical_id = replica.worker_id.clone();
        let mut canonical_label = replica.worker_label.clone();
        for existing in &self.workspace_replicas {
            if same_replica(existing, &replica) {
                if canonical_id.is_local() && !existing.worker_id.is_local() {
                    canonical_id = existing.worker_id.clone();
                }
                if canonical_label.is_empty() && !existing.worker_label.is_empty() {
                    canonical_label = existing.worker_label.clone();
                }
            }
        }
        replica.worker_id = canonical_id;
        replica.worker_label = canonical_label;

        self.workspace_replicas.retain(|r| !same_replica(r, &replica));
        self.workspace_replicas.push(replica);
    }

    pub fn replica_for_worker(&self, worker: &str) -> Option<&WorkspaceReplica> {
        self.workspace_replicas
            .iter()
            .find(|r| r.matches_worker(worker))
    }

    pub fn freshest_replica(&self) -> Option<&WorkspaceReplica> {
        self.workspace_replicas
            .iter()
            .max_by(|a, b| {
                a.sync_generation
                    .cmp(&b.sync_generation)
                    .then_with(|| a.last_synced_at.cmp(&b.last_synced_at))
            })
    }

    /// Look up strictly project-scoped tuning for one Shared Agent Hall `profile_id` (case-insensitive).
    pub fn tuning_for_agent(&self, profile_id: &str) -> Option<&ProjectAgentTuning> {
        let needle = profile_id.trim();
        if needle.is_empty() {
            return None;
        }
        self.agent_tunings.get(needle).or_else(|| {
            self.agent_tunings
                .iter()
                .find(|(k, _)| k.trim().eq_ignore_ascii_case(needle))
                .map(|(_, v)| v)
        })
    }

    /// True if this project explicitly disabled the named Shared Agent Hall profile.
    pub fn is_agent_disabled(&self, profile_id: &str) -> bool {
        self.tuning_for_agent(profile_id)
            .is_some_and(|t| t.disabled)
    }

    /// Returns the currently active (non-expired) temporary builder override, if any.
    pub fn active_temporary_override(&self, now: DateTime<Utc>) -> Option<&TemporaryModelOverride> {
        self.temporary_model_override
            .as_ref()
            .filter(|ov| ov.is_active_at(now))
    }

    /// Returns the effective coding `(harness, model)` taking any active `temporary_model_override`
    /// into account, falling back cleanly to the permanent `preferred_harness` / `preferred_model`.
    pub fn effective_coding_builder(&self, now: DateTime<Utc>) -> (HarnessKind, &str) {
        if let Some(ov) = self.active_temporary_override(now) {
            (ov.harness, ov.model.as_str())
        } else {
            (self.preferred_harness, self.preferred_model.as_str())
        }
    }
}

impl Default for ProjectProperties {
    fn default() -> Self {
        Self {
            git_repo: PropertyState::Missing,
            preferred_harness: HarnessKind::Pi,
            preferred_model: default_builder_model(),
            strict_model_lock: false,
            coding_min_tier: None,
            non_coding_flexible: true,
            temporary_model_override: None,
            builder_paused: false,
            machine_locked: default_machine_locked(),
            focus_rank: None,
            desired_worktree_limit: default_desired_worktree_limit(),
            consecutive_worktree_overrides: 0,
            last_worktree_override_reason: None,
            workspace_replicas: Vec::new(),
            default_context_policy: ContextPolicy::Strict,
            attached_contexts: Vec::new(),
            disabled_contexts: Vec::new(),
            default_skills: Vec::new(),
            preview_url: None,
            launch_hint: None,
            agent_tunings: BTreeMap::new(),
        }
    }
}

/// Whether Anvil spawned and controls this thread or discovered it read-only on the worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadOwnership {
    Managed,
    External,
}

impl ThreadOwnership {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Managed => "managed",
            Self::External => "external",
        }
    }
}

/// Structured provider retry/backoff state when a builder turn is paused waiting for an
/// upstream model rate-limit (HTTP 429) or capacity retry (`ANV-33`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderBackoffState {
    /// Human-readable provider reason (e.g. `"HTTP 429 Too Many Requests"`, `"Selected model is at capacity"`).
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_attempts: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_delay_ms: Option<u64>,
    /// Next retry timestamp when known; `None` means retry time is explicitly unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_retry_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
}

/// Live execution state of a tracked builder harness thread.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadStatus {
    #[default]
    Unbound,
    Idle,
    Busy,
    /// Turn is active in-flight but paused waiting on a provider retry/backoff (`ANV-33`).
    Waiting,
    Error,
    External,
}

impl ThreadStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Unbound => "unbound",
            Self::Idle => "idle",
            Self::Busy => "busy",
            Self::Waiting => "waiting",
            Self::Error => "error",
            Self::External => "external",
        }
    }

    /// True when the builder currently owns an in-flight turn (either actively running or waiting on provider backoff).
    pub fn is_active_turn(&self) -> bool {
        matches!(self, Self::Busy | Self::Waiting)
    }
}

/// Explicit permission & restriction acknowledgment returned by a local or remote worker
/// when launching or reusing a builder thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveLaunchPermissions {
    pub requested_access: LeaseAccess,
    pub effective_access: LeaseAccess,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sandbox_mode: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub permission_mode: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub enforced_allowed_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub enforced_disallowed_tools: Vec<String>,
    #[serde(default)]
    pub enforced_context_policy: ContextPolicy,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub enforced_owned_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub enforced_by_worker_id: String,
    pub acknowledged_at: DateTime<Utc>,
}

impl EffectiveLaunchPermissions {
    /// Verify that the worker's acknowledged effective permissions satisfy the requested restrictions.
    pub fn verify_matches(
        &self,
        requested_access: LeaseAccess,
        requested_context_policy: ContextPolicy,
        requested_allowed_tools: &[String],
        requested_disallowed_tools: &[String],
    ) -> std::result::Result<(), String> {
        if requested_access.is_read_only() && !self.effective_access.is_read_only() {
            return Err(format!(
                "worker '{}' acknowledged access '{}' instead of requested 'read_only'",
                self.enforced_by_worker_id,
                self.effective_access.as_str()
            ));
        }
        if requested_context_policy != self.enforced_context_policy {
            return Err(format!(
                "worker '{}' acknowledged context_policy '{}' instead of requested '{}'",
                self.enforced_by_worker_id,
                self.enforced_context_policy.as_str(),
                requested_context_policy.as_str()
            ));
        }
        if !requested_allowed_tools.is_empty() && self.enforced_allowed_tools.is_empty() {
            return Err(format!(
                "worker '{}' did not acknowledge requested allowed_tools {:?}",
                self.enforced_by_worker_id, requested_allowed_tools
            ));
        }
        for tool in requested_disallowed_tools {
            if !self
                .enforced_disallowed_tools
                .iter()
                .any(|t| t.eq_ignore_ascii_case(tool))
            {
                return Err(format!(
                    "worker '{}' did not acknowledge disallowed tool '{}'",
                    self.enforced_by_worker_id, tool
                ));
            }
        }
        Ok(())
    }
}

/// Persistent summary & location record for a builder thread (Anvil-managed or external read-only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackedThread {
    pub thread_id: String,
    pub project_id: ProjectId,
    #[serde(default)]
    pub worker_id: WorkerId,
    #[serde(default)]
    pub harness_kind: HarnessKind,
    /// Harness-native session path or identifier on `worker_id`.
    pub session_ref: String,
    /// Actual effective model reported by the builder harness.
    pub model: String,
    /// Explicitly requested model at thread launch / dispatch time (for requested vs actual tracking).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_model: Option<String>,
    /// Effective permissions acknowledged by the local or remote worker running this thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_permissions: Option<EffectiveLaunchPermissions>,
    pub ownership: ThreadOwnership,
    #[serde(default)]
    pub status: ThreadStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_tool: Option<String>,
    /// Active turn ID reported by the executing worker while a turn is in-flight (`ANV-30`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_turn_id: Option<String>,
    /// Active provider retry/backoff metadata when `status == ThreadStatus::Waiting` (`ANV-33`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_backoff: Option<ProviderBackoffState>,
    /// Live dual-harness state when `harness_kind == HarnessKind::Master`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paired_state: Option<PairedHarnessState>,
    /// Incremental byte/entry cursor so giant session transcripts are never re-read from zero.
    #[serde(default)]
    pub cursor: u64,
    /// Compact rolling summary readable by the Project Floor Agent.
    #[serde(default)]
    pub rolling_summary: String,
    /// Outside Stack work item IDs currently being pursued by this thread.
    #[serde(default)]
    pub active_work_ids: Vec<WorkItemId>,
    pub updated_at: DateTime<Utc>,
}

impl TrackedThread {
    pub fn new_managed(
        thread_id: impl Into<String>,
        project_id: impl Into<ProjectId>,
        worker_id: impl Into<WorkerId>,
        harness_kind: HarnessKind,
        session_ref: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        let model_str = model.into();
        Self {
            thread_id: thread_id.into(),
            project_id: project_id.into(),
            worker_id: worker_id.into(),
            harness_kind,
            session_ref: session_ref.into(),
            requested_model: Some(model_str.clone()),
            model: model_str,
            effective_permissions: None,
            ownership: ThreadOwnership::Managed,
            status: ThreadStatus::Idle,
            active_tool: None,
            active_turn_id: None,
            provider_backoff: None,
            paired_state: None,
            cursor: 0,
            rolling_summary: String::new(),
            active_work_ids: Vec::new(),
            updated_at: Utc::now(),
        }
    }

    pub fn new_external(
        thread_id: impl Into<String>,
        project_id: impl Into<ProjectId>,
        worker_id: impl Into<WorkerId>,
        harness_kind: HarnessKind,
        session_ref: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            thread_id: thread_id.into(),
            project_id: project_id.into(),
            worker_id: worker_id.into(),
            harness_kind,
            session_ref: session_ref.into(),
            model: model.into(),
            requested_model: None,
            effective_permissions: None,
            ownership: ThreadOwnership::External,
            status: ThreadStatus::External,
            active_tool: None,
            active_turn_id: None,
            provider_backoff: None,
            paired_state: None,
            cursor: 0,
            rolling_summary: String::new(),
            active_work_ids: Vec::new(),
            updated_at: Utc::now(),
        }
    }
}

/// Lifecycle state of an explicit 3-party `StackLease` between Project Stack, Project Manager Agent, and Builder Harness.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseState {
    #[default]
    Active,
    Negotiating,
    WaitingForUser,
    /// Open ownership fence retained when worker cancellation/termination could not yet be
    /// confirmed (e.g., disconnected remote worker or reap failure). Prevents duplicate dispatch
    /// or work reassignment until termination is confirmed or ownership is reconciled (`wi-68` / H6).
    Fenced,
    Settled,
    Released,
}

impl LeaseState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Negotiating => "negotiating",
            Self::WaitingForUser => "waiting_for_user",
            Self::Fenced => "fenced",
            Self::Settled => "settled",
            Self::Released => "released",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "active" => Some(Self::Active),
            "negotiating" => Some(Self::Negotiating),
            "waiting_for_user" | "waiting" => Some(Self::WaitingForUser),
            "fenced" | "interrupted_fenced" | "termination_pending" => Some(Self::Fenced),
            "settled" => Some(Self::Settled),
            "released" => Some(Self::Released),
            _ => None,
        }
    }

    /// True while a lease is still open on the floor (`Active`, `Negotiating`, `WaitingForUser`, or `Fenced`).
    pub fn is_open(&self) -> bool {
        matches!(
            self,
            Self::Active | Self::Negotiating | Self::WaitingForUser | Self::Fenced
        )
    }

    /// True when this lease holds an unconfirmed-termination ownership fence (`wi-68` / H6).
    pub fn is_fenced(&self) -> bool {
        matches!(self, Self::Fenced)
    }

    /// True when automated background ticks/checkpoints must NOT auto-dispatch work.
    pub fn blocks_auto_dispatch(&self) -> bool {
        matches!(self, Self::WaitingForUser | Self::Fenced)
    }
}

/// Whether a brokered `StackLease` (or specialist agent) has read-write or read-only workspace access.
///
/// `ReadOnly` leases never collide with concurrent `ReadWrite` or `ReadOnly` leases on the same
/// worktree, and automatically map to native read-only harness restrictions (`codex` `read-only`
/// sandbox, `claude` read-only tool allowlist, `pi` read-only tools).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseAccess {
    #[default]
    ReadWrite,
    ReadOnly,
}

impl LeaseAccess {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::ReadWrite => "read_write",
            Self::ReadOnly => "read_only",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "read_write" | "rw" | "write" | "readwrite" => Some(Self::ReadWrite),
            "read_only" | "ro" | "readonly" | "read" => Some(Self::ReadOnly),
            _ => None,
        }
    }

    pub const fn is_read_only(&self) -> bool {
        matches!(self, Self::ReadOnly)
    }

    pub const fn is_read_write(&self) -> bool {
        matches!(self, Self::ReadWrite)
    }
}

/// Controls how much host/repo ambient context (`AGENTS.md`, `CLAUDE.md`, global skills, global MCPs)
/// a spawned builder harness or specialist agent is allowed to load.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextPolicy {
    /// Clean Anvil-managed isolation (default): starts every builder CLI without ambient user/ancestor/repo
    /// `AGENTS.md`/`CLAUDE.md`, global skills, plugins, hooks, or MCP servers; injects ONLY Anvil's
    /// `stack-contract.md` (with balanced Composed Contexts) + Anvil-composed skills.
    #[default]
    Strict,
    /// Starts every builder CLI completely clean (zero host/ancestor prompt or global skill leakage),
    /// while Anvil itself deterministically reads ONLY the bound project root's `AGENTS.md`/`CLAUDE.md`
    /// and injects it inside `stack-contract.md` at controlled precedence below Anvil Guardrails.
    ProjectOnly,
    /// Escape hatch: inherit the machine's default global skills, MCPs, and agent files unchanged.
    HostDefault,
}

impl ContextPolicy {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::ProjectOnly => "project_only",
            Self::Strict => "strict",
            Self::HostDefault => "host_default",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "project_only" | "project" => Some(Self::ProjectOnly),
            "strict" | "isolated" | "minimal" => Some(Self::Strict),
            "host_default" | "host" | "default" | "inherit" => Some(Self::HostDefault),
            _ => None,
        }
    }
}

/// Explicit brokered ownership contract over 1..N Outside Stack items for a single builder thread.
///
/// Multiple distinct harnesses (e.g. `codex` on backend + `claude` on UI) may hold concurrent open
/// `StackLease`s on the same project as long as:
/// - Any `ReadOnly` lease may always run concurrently without path conflicts, OR
/// - Concurrent `ReadWrite` leases claim distinct work items AND either disjoint `owned_paths`
///   on the same worktree OR isolated `worktree_path` checkouts.
/// Within the same `(worker_id, harness_kind)`, at most one open lease exists at a time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackLease {
    pub lease_id: String,
    pub project_id: ProjectId,
    pub thread_id: String,
    #[serde(default)]
    pub worker_id: WorkerId,
    #[serde(default)]
    pub harness_kind: HarnessKind,
    pub stack_revision: u64,
    #[serde(default)]
    pub claimed_work_ids: Vec<WorkItemId>,
    #[serde(default)]
    pub state: LeaseState,
    #[serde(default)]
    pub negotiation_round: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_git_head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Optional builder role label for multi-builder coordination (e.g. `"backend"`, `"ui"`, `"qa"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Disjoint path prefixes/globs owned exclusively by this leased builder (e.g. `["backend/**", "docs/API_CONTRACT.md"]`).
    /// Empty means whole-workspace exclusive ownership on this worktree (when `access == ReadWrite`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owned_paths: Vec<String>,
    /// Optional git worktree path pinned for this lease (`None` uses the project's default bound workspace).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    /// Read-write (`default`) vs read-only lease access.
    #[serde(default)]
    pub access: LeaseAccess,
    /// Explicitly composed skills attached to this builder lease (keeps context pollution minimal).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    /// Ambient host/repo context isolation policy for this leased builder session.
    #[serde(default)]
    pub context_policy: ContextPolicy,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Normalize a path prefix or glob pattern (e.g. `./backend/**` -> `backend`,
/// `src/./a/../b//c` -> `src/b/c`, `src/*.rs` -> `src`, `src/**/foo.rs` -> `src`) for overlap checks (`C4`).
///
/// Fails closed to whole-repo `""` when path traversal escapes above repo root (`../...`) or
/// begins with a glob wildcard (`*.rs`, `**`).
pub fn normalize_lease_scope_path(raw: &str) -> String {
    let replaced = raw.trim().replace('\\', "/");
    let mut segments: Vec<&str> = Vec::new();
    for seg in replaced.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if segments.pop().is_none() {
                // Traversal escapes repo root -> fail closed to whole-repo scope.
                return String::new();
            }
            continue;
        }
        // Stop at the first glob wildcard segment so patterns like `src/*.rs`, `src/**/foo.rs`,
        // `crates/*/src/lib.rs`, or `src/file?.rs` lock their enclosing static directory prefix.
        if seg.contains('*')
            || seg.contains('?')
            || seg.contains('[')
            || seg.contains(']')
            || seg.contains('{')
            || seg.contains('}')
        {
            break;
        }
        segments.push(seg);
    }
    segments.join("/")
}

/// Canonicalize/normalize a workspace or worktree filesystem path for equality comparison (`C4`).
///
/// Uses `std::fs::canonicalize` when the path exists locally (resolving symlinks, `.`, `..`,
/// and trailing slashes) and falls back to lexical normalization (`\\` -> `/`, collapse `//`,
/// resolve `.`/`..`, strip trailing `/`) for remote or synthetic paths.
pub fn normalize_worktree_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let resolved = std::fs::canonicalize(trimmed)
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| trimmed.to_string());
    let replaced = resolved.replace('\\', "/");
    let stripped_unc = replaced.strip_prefix("//?/").unwrap_or(&replaced);
    let is_abs_unix = stripped_unc.starts_with('/');
    let mut drive_prefix: Option<String> = None;
    let mut rest = stripped_unc;
    if !is_abs_unix {
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            drive_prefix = Some(rest[..2].to_ascii_uppercase());
            rest = &rest[2..];
        }
    }
    let mut segments: Vec<&str> = Vec::new();
    for seg in rest.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if !segments.is_empty() && *segments.last().unwrap() != ".." {
                segments.pop();
            } else if !is_abs_unix && drive_prefix.is_none() {
                segments.push("..");
            }
            continue;
        }
        segments.push(seg);
    }
    if let Some(drive) = drive_prefix {
        if segments.is_empty() {
            format!("{drive}/")
        } else {
            format!("{drive}/{}", segments.join("/"))
        }
    } else if is_abs_unix {
        if segments.is_empty() {
            "/".to_string()
        } else {
            format!("/{}", segments.join("/"))
        }
    } else {
        segments.join("/")
    }
}

/// Returns `true` if two normalized scope paths overlap (identical, nested prefix, or either is whole-repo `""`).
pub fn lease_scope_paths_overlap(a: &str, b: &str) -> bool {
    let na = normalize_lease_scope_path(a);
    let nb = normalize_lease_scope_path(b);
    if na.is_empty() || nb.is_empty() {
        return true;
    }
    na == nb
        || na.starts_with(&format!("{nb}/"))
        || nb.starts_with(&format!("{na}/"))
}

/// Structured conflict description when two concurrent leases would collide.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseConflict {
    pub other_lease_id: String,
    pub other_harness: HarnessKind,
    pub overlapping_work_ids: Vec<WorkItemId>,
    pub overlapping_paths: Vec<String>,
    pub whole_workspace_conflict: bool,
}

impl StackLease {
    pub fn new(
        lease_id: impl Into<String>,
        project_id: impl Into<ProjectId>,
        thread_id: impl Into<String>,
        worker_id: impl Into<WorkerId>,
        harness_kind: HarnessKind,
        stack_revision: u64,
        claimed_work_ids: Vec<WorkItemId>,
    ) -> Self {
        let now = Utc::now();
        Self {
            lease_id: lease_id.into(),
            project_id: project_id.into(),
            thread_id: thread_id.into(),
            worker_id: worker_id.into(),
            harness_kind,
            stack_revision,
            claimed_work_ids,
            state: LeaseState::Active,
            negotiation_round: 0,
            baseline_git_head: None,
            note: None,
            role: None,
            owned_paths: Vec::new(),
            worktree_path: None,
            access: LeaseAccess::ReadWrite,
            skills: Vec::new(),
            context_policy: ContextPolicy::Strict,
            created_at: now,
            updated_at: now,
        }
    }

    pub fn with_access(mut self, access: LeaseAccess) -> Self {
        self.access = access;
        self
    }

    pub fn with_skills<I, S>(mut self, skills: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.skills = skills
            .into_iter()
            .map(|s| s.into().trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        self
    }

    pub fn with_context_policy(mut self, policy: ContextPolicy) -> Self {
        self.context_policy = policy;
        self
    }

    pub fn with_role(mut self, role: impl Into<String>) -> Self {
        let r = role.into();
        let trimmed = r.trim();
        if !trimmed.is_empty() {
            self.role = Some(trimmed.to_string());
        }
        self
    }

    pub fn with_owned_paths<I, S>(mut self, paths: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.owned_paths = paths
            .into_iter()
            .map(|s| s.into().trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        self
    }

    pub fn with_worktree_path(mut self, path: impl Into<String>) -> Self {
        let p = path.into();
        let trimmed = p.trim();
        if !trimmed.is_empty() {
            self.worktree_path = Some(trimmed.to_string());
        }
        self
    }

    pub fn claims_item(&self, work_id: &WorkItemId) -> bool {
        self.claimed_work_ids.iter().any(|w| w == work_id)
    }

    /// Check whether this candidate open lease conflicts with another open lease on the same project.
    ///
    /// Rules:
    /// - If either lease is `ReadOnly`, they NEVER conflict (read-only observers/auditors coexist
    ///   freely with active read-write builders on the same worktree and work items).
    /// - Two open `ReadWrite` leases on different `(worker_id, harness_kind)` conflict if:
    ///   1. They claim any overlapping `WorkItemId`, OR
    ///   2. They share the same effective workspace/worktree path (resolved against `default_workspace_path`)
    ///      AND either lease holds a whole-repo lock (`owned_paths.is_empty()`) or any owned path overlaps.
    pub fn conflicts_with(
        &self,
        other: &StackLease,
        default_workspace_path: Option<&str>,
    ) -> Option<LeaseConflict> {
        if !self.state.is_open() || !other.state.is_open() {
            return None;
        }
        if self.access.is_read_only() || other.access.is_read_only() {
            return None;
        }
        if self.lease_id == other.lease_id
            || (self.worker_id == other.worker_id && self.harness_kind == other.harness_kind)
        {
            return None;
        }

        let overlapping_work_ids: Vec<WorkItemId> = self
            .claimed_work_ids
            .iter()
            .filter(|w| other.claims_item(w))
            .cloned()
            .collect();

        let my_ws = self
            .worktree_path
            .as_deref()
            .or(default_workspace_path)
            .map(normalize_worktree_path)
            .unwrap_or_default();
        let other_ws = other
            .worktree_path
            .as_deref()
            .or(default_workspace_path)
            .map(normalize_worktree_path)
            .unwrap_or_default();
        let same_worktree = my_ws == other_ws || my_ws.is_empty() || other_ws.is_empty();

        let mut overlapping_paths = Vec::new();
        let mut whole_workspace_conflict = false;

        if same_worktree {
            if self.owned_paths.is_empty() || other.owned_paths.is_empty() {
                whole_workspace_conflict = true;
            } else {
                for a in &self.owned_paths {
                    for b in &other.owned_paths {
                        if lease_scope_paths_overlap(a, b) {
                            let label = if a == b {
                                a.clone()
                            } else {
                                format!("{a} <-> {b}")
                            };
                            if !overlapping_paths.contains(&label) {
                                overlapping_paths.push(label);
                            }
                        }
                    }
                }
            }
        }

        if overlapping_work_ids.is_empty()
            && overlapping_paths.is_empty()
            && !whole_workspace_conflict
        {
            None
        } else {
            Some(LeaseConflict {
                other_lease_id: other.lease_id.clone(),
                other_harness: other.harness_kind,
                overlapping_work_ids,
                overlapping_paths,
                whole_workspace_conflict,
            })
        }
    }

    pub fn transition(&mut self, state: LeaseState, note: Option<String>) {
        self.state = state;
        self.note = note;
        self.updated_at = Utc::now();
    }
}

/// Input payload for durably appending one verbatim record emitted by a builder harness (`pi`, `codex`, `claude`, `agy`, `opencode`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewHarnessEvent {
    pub project_id: ProjectId,
    pub thread_id: String,
    #[serde(default)]
    pub worker_id: WorkerId,
    #[serde(default)]
    pub harness_kind: HarnessKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_id: Option<String>,
    #[serde(default)]
    pub stack_revision: u64,
    pub event_type: String,
    pub summary: String,
    /// Full verbatim JSON line emitted by the harness subprocess.
    pub raw_json: String,
}

/// Persisted append-only record of everything a builder harness emitted during execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessEventRecord {
    pub seq: u64,
    pub project_id: ProjectId,
    pub thread_id: String,
    #[serde(default)]
    pub worker_id: WorkerId,
    #[serde(default)]
    pub harness_kind: HarnessKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_id: Option<String>,
    #[serde(default)]
    pub stack_revision: u64,
    pub event_type: String,
    pub summary: String,
    pub raw_json: String,
    pub timestamp: DateTime<Utc>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn replica(worker_id: &str, label: &str, path: &str, sync_generation: u64) -> WorkspaceReplica {
        WorkspaceReplica {
            worker_id: WorkerId::new(worker_id),
            worker_label: label.to_string(),
            path: path.to_string(),
            branch: Some("main".to_string()),
            head_commit: None,
            sync_commit: None,
            working_tree_oid: None,
            has_dirty_snapshot: false,
            sync_generation,
            last_synced_at: Utc::now(),
        }
    }

    #[test]
    fn upsert_replica_deduplicates_local_alias_into_canonical_node_id() {
        let mut props = ProjectProperties::default();
        // Initial bind_workspace records a "local" alias before cluster sync resolves the node ID.
        props.upsert_replica(replica("local", "", "/ws/pulse-echo", 1));
        // JIT sync records the canonical node_id + host label for the same path.
        props.upsert_replica(replica("node-wsl", "ubuntu-wsl", "/ws/pulse-echo", 2));
        // A distinct peer node using the exact same filesystem path must remain separate.
        props.upsert_replica(replica("node-arch", "archlinux", "/ws/pulse-echo", 3));

        assert_eq!(props.workspace_replicas.len(), 2);
        let wsl = props
            .replica_for_worker("ubuntu-wsl")
            .expect("ubuntu-wsl replica present");
        assert_eq!(wsl.worker_id.as_str(), "node-wsl");
        assert_eq!(wsl.sync_generation, 2);

        // Subsequent "local" re-bind for the same path preserves canonical node_id and label.
        props.upsert_replica(replica("local", "", "/ws/pulse-echo", 4));
        assert_eq!(props.workspace_replicas.len(), 2);
        let wsl_after = props
            .replica_for_worker("ubuntu-wsl")
            .expect("ubuntu-wsl replica preserved");
        assert_eq!(wsl_after.worker_id.as_str(), "node-wsl");
        assert_eq!(wsl_after.worker_label, "ubuntu-wsl");
        assert_eq!(wsl_after.sync_generation, 4);
    }

    #[test]
    fn master_harness_spec_parses_presets_custom_pairs_and_rejects_recursion() {
        let def = MasterHarnessSpec::parse("").expect("default spec");
        assert_eq!(def.master_harness, HarnessKind::Agy);
        assert_eq!(def.master_model, "gemini-4-neon-high");
        assert_eq!(def.subordinate_harness, HarnessKind::Codex);
        assert_eq!(def.subordinate_model, "gpt-6.3-astra");
        assert_eq!(def.master_access, MasterAccessMode::HandsOffSupervisor);
        assert_eq!(def.canonical_spec(), DEFAULT_MASTER_PAIR_SPEC);

        let shorthand = MasterHarnessSpec::parse("neon -> gpt-astra-6.3 | rw").expect("shorthand");
        assert_eq!(shorthand.master_harness, HarnessKind::Agy);
        assert_eq!(shorthand.subordinate_harness, HarnessKind::Codex);
        assert_eq!(shorthand.subordinate_model, "gpt-6.3-astra");
        assert_eq!(shorthand.master_access, MasterAccessMode::TurnLockedReadWrite);
        assert_eq!(
            shorthand.canonical_spec(),
            "agy:gemini-4-neon-high -> codex:gpt-6.3-astra | rw"
        );

        let roundtrip = MasterHarnessSpec::parse(&shorthand.canonical_spec()).expect("roundtrip");
        assert_eq!(roundtrip, shorthand);

        let pi_preset = MasterHarnessSpec::parse("pi-neon-astra").expect("pi preset");
        assert_eq!(pi_preset.master_harness, HarnessKind::Pi);
        assert_eq!(pi_preset.subordinate_harness, HarnessKind::Codex);
        assert_eq!(pi_preset.subordinate_model, "gpt-6.3-astra");

        let recursive = MasterHarnessSpec::parse("master -> codex:gpt-6.3-astra");
        assert!(recursive.is_err(), "must reject recursive master nesting");
    }
}

