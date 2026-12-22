use std::fmt;

use serde::{Deserialize, Serialize};

/// Monotonic cluster event cursor: `(term, seq)`.
///
/// Clients and follower peers store their last processed `EventCursor` and pass it back on
/// reconnect so they never miss messages or state changes while offline or across failovers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct EventCursor {
    pub term: u64,
    pub seq: u64,
}

impl EventCursor {
    pub const ZERO: Self = Self { term: 0, seq: 0 };

    pub const fn new(term: u64, seq: u64) -> Self {
        Self { term, seq }
    }
}

impl fmt::Display for EventCursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "t{}:s{}", self.term, self.seq)
    }
}

/// Topic slice for filtered subscriptions so mobile apps, TUIs, and Iso Studio each pay only
/// for the event stream they actually render.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionTopic {
    /// User messages, composed outbound deliveries, inline queue receipts, blockers/questions, chat activity.
    Chat,
    /// Project registry updates, work items, leases, KB writes, workspace host online/offline status.
    Projects,
    /// Concise managed builder thread & tool activity suitable for TUI/desktop steering.
    Builder,
    /// Cluster leadership transitions and peer online/offline changes.
    Cluster,
    /// High-detail factory telemetry (categorizer internals, burst ticks, raw harness telemetry) for Iso Studio.
    Viz,
}

impl SubscriptionTopic {
    pub const ALL: &'static [Self] = &[
        Self::Chat,
        Self::Projects,
        Self::Builder,
        Self::Cluster,
        Self::Viz,
    ];

    pub fn all() -> Vec<Self> {
        Self::ALL.to_vec()
    }

    pub fn chat_only() -> Vec<Self> {
        vec![Self::Chat]
    }

    pub fn tui_default() -> Vec<Self> {
        vec![Self::Chat, Self::Projects, Self::Builder, Self::Cluster]
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Projects => "projects",
            Self::Builder => "builder",
            Self::Cluster => "cluster",
            Self::Viz => "viz",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "chat" | "messages" => Some(Self::Chat),
            "projects" | "project" | "stacks" => Some(Self::Projects),
            "builder" | "builders" | "workers" => Some(Self::Builder),
            "cluster" | "peers" | "mesh" => Some(Self::Cluster),
            "viz" | "telemetry" | "studio" => Some(Self::Viz),
            _ => None,
        }
    }
}

impl fmt::Display for SubscriptionTopic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Surface type of a client connected to `anvil-agentd`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientSurface {
    #[default]
    Cli,
    Tui,
    Mobile,
    Desktop,
    Studio,
    Voice,
    Bridge(String),
}

impl ClientSurface {
    pub fn parse_loose(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "cli" => Self::Cli,
            "tui" => Self::Tui,
            "mobile" | "ios" | "android" => Self::Mobile,
            "desktop" => Self::Desktop,
            "studio" | "viz" => Self::Studio,
            "voice" | "call" | "phone" => Self::Voice,
            other if !other.is_empty() => Self::Bridge(other.to_string()),
            _ => Self::Cli,
        }
    }

    pub fn as_label(&self) -> &str {
        match self {
            Self::Cli => "cli",
            Self::Tui => "tui",
            Self::Mobile => "mobile",
            Self::Desktop => "desktop",
            Self::Studio => "studio",
            Self::Voice => "voice",
            Self::Bridge(name) => name.as_str(),
        }
    }
}

/// Client metadata declared during `Hello`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientIdentity {
    pub client_id: String,
    #[serde(default)]
    pub surface: ClientSurface,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}
