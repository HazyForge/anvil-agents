use serde::{Deserialize, Serialize};

use crate::events::VizEventKind;
use crate::iso_behaviors;
use crate::parts::IsoPart;

/// Named visual zone on the isometric factory floor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsoZone {
    HistoryStack,
    BurstCrate,
    BurstTimer,
    BurstBelt,
    Categorizer,
    ClauseTray,
    GlobalPlatform,
    ProjectFloor,
    ProjectStack,
    ProjectAgent,
    ProjectSummary,
    ProjectKb,
    FluffBin,
}

impl IsoZone {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HistoryStack => "history_stack",
            Self::BurstCrate => "burst_crate",
            Self::BurstTimer => "burst_timer",
            Self::BurstBelt => "burst_belt",
            Self::Categorizer => "categorizer",
            Self::ClauseTray => "clause_tray",
            Self::GlobalPlatform => "global_platform",
            Self::ProjectFloor => "project_floor",
            Self::ProjectStack => "project_stack",
            Self::ProjectAgent => "project_agent",
            Self::ProjectSummary => "project_summary",
            Self::ProjectKb => "project_kb",
            Self::FluffBin => "fluff_bin",
        }
    }
}

/// Visual mutation behavior executed when an event triggers a rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BehaviorOp {
    /// Stack a cloned isometric part upward along `+z` (`0, -12` per cell).
    StackZ,
    /// Drop a cloned isometric part inside the active burst crate.
    FillCrate,
    /// Update the live burst timer countdown indicator.
    PulseCountdown,
    /// Stamp a cutoff divider at the exact burst seam on the history stack.
    MarkCutoff,
    /// Seal the crate and place a burst bundle on the outgoing conveyor belt.
    SlideOnBelt,
    /// Pulse the LLM gem on the Cutter/Categorizer while a real model call is running.
    PulseLlm,
    /// Emit a routed clause tray off the Categorizer turntable (`project`, `Q`, `?`, `new`).
    EmitClauseTray,
    /// Spawn or highlight a project's purple execution floor.
    PlaceFloor,
    /// Re-render the blue Global Project Context platform ordered by recency.
    SyncGlobalPlatform,
    /// Highlight the coding agent socket with an active indicator cube.
    ActivateAgent,
    /// Render or refresh a live status/progress callout next to a zone.
    UpdateCallout,
    /// Attach a steer/amend badge (`correction` / `steer` arrow) onto a zone.
    AttachBadge,
    /// Refresh the project's green `summary` slab.
    UpdateSummary,
    /// Strike out and drop an item into the cancel/fluff `bin` (or `yeet` it!).
    DropToBin,
}

impl BehaviorOp {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::StackZ => "StackZ",
            Self::FillCrate => "FillCrate",
            Self::PulseCountdown => "PulseCountdown",
            Self::MarkCutoff => "MarkCutoff",
            Self::SlideOnBelt => "SlideOnBelt",
            Self::PulseLlm => "PulseLlm",
            Self::EmitClauseTray => "EmitClauseTray",
            Self::PlaceFloor => "PlaceFloor",
            Self::SyncGlobalPlatform => "SyncGlobalPlatform",
            Self::ActivateAgent => "ActivateAgent",
            Self::UpdateCallout => "UpdateCallout",
            Self::AttachBadge => "AttachBadge",
            Self::UpdateSummary => "UpdateSummary",
            Self::DropToBin => "DropToBin",
        }
    }
}

/// Single event -> isometric-part behavior binding (created by [`iso_behaviors!`] and editable live).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BehaviorRule {
    pub id: String,
    pub event: VizEventKind,
    pub zone: IsoZone,
    pub part: IsoPart,
    pub op: BehaviorOp,
    pub label_template: String,
    pub enabled: bool,
}

/// Live rule registry governing how every Rust event mutates the Excalidraw isometric scene.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BehaviorRuleSet {
    pub rules: Vec<BehaviorRule>,
}

impl Default for BehaviorRuleSet {
    fn default() -> Self {
        default_behavior_rules()
    }
}

impl BehaviorRuleSet {
    pub fn from_rules(rules: Vec<BehaviorRule>) -> Self {
        Self { rules }
    }

    /// Find the first enabled rule matching `(event, op)`, if any.
    pub fn find(&self, event: VizEventKind, op: BehaviorOp) -> Option<&BehaviorRule> {
        self.rules
            .iter()
            .find(|r| r.enabled && r.event == event && r.op == op)
    }

    /// Find the first enabled rule matching `(event, zone)`, if any.
    pub fn find_by_zone(&self, event: VizEventKind, zone: IsoZone) -> Option<&BehaviorRule> {
        self.rules
            .iter()
            .find(|r| r.enabled && r.event == event && r.zone == zone)
    }

    /// Update an existing rule by `id` (or append it if new).
    pub fn upsert_rule(&mut self, updated: BehaviorRule) {
        if let Some(slot) = self.rules.iter_mut().find(|r| r.id == updated.id) {
            *slot = updated;
        } else {
            self.rules.push(updated);
        }
    }

    /// Render the active rule table back as valid Rust `iso_behaviors! { ... }` macro source!
    pub fn render_macro_source(&self) -> String {
        let mut out = String::from("anvil_iso::iso_behaviors! {\n");
        let events = [
            VizEventKind::MessageStored,
            VizEventKind::BurstWindowTick,
            VizEventKind::BurstFlushed,
            VizEventKind::CategorizationStarted,
            VizEventKind::BurstCategorized,
            VizEventKind::ClauseRouted,
            VizEventKind::ResponderStarted,
            VizEventKind::ResponderCompleted,
            VizEventKind::ResponderFailed,
            VizEventKind::ProjectToolCallStarted,
            VizEventKind::ProjectToolCallCompleted,
            VizEventKind::AssistantReplied,
            VizEventKind::OutboundQueued,
            VizEventKind::OutboundComposeStarted,
            VizEventKind::OutboundComposeCompleted,
            VizEventKind::OutboundComposeFailed,
            VizEventKind::OutboundDelivered,
            VizEventKind::CategorizationFailed,
            VizEventKind::ProjectUpserted,
            VizEventKind::ProjectSummaryUpdated,
            VizEventKind::WorkQueued,
            VizEventKind::WorkActivated,
            VizEventKind::WorkProgressUpdated,
            VizEventKind::WorkSteered,
            VizEventKind::WorkAmended,
            VizEventKind::WorkCompleted,
            VizEventKind::WorkCancelled,
            VizEventKind::WorkFailed,
            VizEventKind::KbUpdated,
        ];
        for ev in events {
            let matching: Vec<&BehaviorRule> =
                self.rules.iter().filter(|r| r.event == ev).collect();
            if matching.is_empty() {
                continue;
            }
            out.push_str(&format!("    on {ev:?} => [\n"));
            for r in matching {
                let prefix = if r.enabled { "        " } else { "        // [off] " };
                out.push_str(&format!(
                    "{prefix}{:?}({:?}, {:?}, label = {:?}),\n",
                    r.op, r.zone, r.part, r.label_template
                ));
            }
            out.push_str("    ],\n");
        }
        out.push_str("}\n");
        out
    }
}

/// Default declarative Rust behavior bindings generated via [`iso_behaviors!`].
pub fn default_behavior_rules() -> BehaviorRuleSet {
    iso_behaviors! {
        on MessageStored => [
            StackZ(HistoryStack, Message, label = "m{seq}"),
            FillCrate(BurstCrate, Message, label = "m{seq}"),
        ],
        on BurstWindowTick => [
            PulseCountdown(BurstTimer, Timer, label = "{quiet_ms}ms · {count}/{max}"),
        ],
        on BurstFlushed => [
            MarkCutoff(HistoryStack, Correction, label = "cutoff: {reason}"),
            SlideOnBelt(BurstBelt, Bundle, label = "B{burst_seq} (m{first}..m{last})"),
        ],
        on CategorizationStarted => [
            PulseLlm(Categorizer, LlmGem, label = "LLM..."),
        ],
        on BurstCategorized => [
            PulseLlm(Categorizer, LlmGem, label = "{clauses}c"),
        ],
        on ClauseRouted => [
            EmitClauseTray(ClauseTray, TrayProject, label = "{lane}"),
        ],
        on ResponderStarted => [
            PulseLlm(Categorizer, LlmGem, label = "{model}"),
        ],
        on ResponderCompleted => [
            PulseLlm(Categorizer, LlmGem, label = "{model}"),
        ],
        on ResponderFailed => [
            PulseLlm(Categorizer, Correction, label = "ERR"),
        ],
        on AssistantReplied => [
            StackZ(HistoryStack, Message, label = "a{seq}"),
        ],
        on CategorizationFailed => [
            PulseLlm(Categorizer, Correction, label = "ERR"),
        ],
        on ProjectUpserted => [
            PlaceFloor(ProjectFloor, FloorPurple, label = "{name}"),
            SyncGlobalPlatform(GlobalPlatform, ProjectStack, label = "{id}"),
        ],
        on ProjectSummaryUpdated => [
            UpdateSummary(ProjectSummary, Summary, label = "{summary}"),
            SyncGlobalPlatform(GlobalPlatform, ProjectStack, label = "{id}"),
        ],
        on WorkQueued => [
            StackZ(ProjectStack, Request, label = "{work_id}: {title}"),
            SyncGlobalPlatform(GlobalPlatform, ProjectStack, label = "{project_id}"),
        ],
        on WorkActivated => [
            ActivateAgent(ProjectAgent, InProgress, label = "{work_id} active"),
            SyncGlobalPlatform(GlobalPlatform, ProjectStack, label = "{project_id}"),
        ],
        on WorkProgressUpdated => [
            UpdateCallout(ProjectAgent, StepBadge, label = "{progress}"),
        ],
        on WorkSteered => [
            AttachBadge(ProjectAgent, Correction, label = "steer: {directive}"),
        ],
        on WorkAmended => [
            AttachBadge(ProjectStack, Correction, label = "amend {work_id}"),
            SyncGlobalPlatform(GlobalPlatform, ProjectStack, label = "{project_id}"),
        ],
        on WorkCompleted => [
            UpdateSummary(ProjectSummary, Summary, label = "done {work_id}"),
            SyncGlobalPlatform(GlobalPlatform, ProjectStack, label = "{project_id}"),
        ],
        on WorkCancelled => [
            DropToBin(FluffBin, Struck, label = "cancel {work_id}"),
            SyncGlobalPlatform(GlobalPlatform, ProjectStack, label = "{project_id}"),
        ],
        on WorkFailed => [
            DropToBin(FluffBin, Struck, label = "fail {work_id}"),
            SyncGlobalPlatform(GlobalPlatform, ProjectStack, label = "{project_id}"),
        ],
        on KbUpdated => [
            StackZ(ProjectKb, Kb, label = "{slug}.md"),
        ],
    }
}
