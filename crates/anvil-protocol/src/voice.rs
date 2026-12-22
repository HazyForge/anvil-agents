use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::workbench::{InboxAttentionLevel, InboxCategory, InboxSeverity};

/// Pluggable conversational voice provider adapter kind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceProviderKind {
    #[default]
    ElevenLabs,
    OpenaiRealtime,
    GeminiLive,
}

impl VoiceProviderKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ElevenLabs => "eleven_labs",
            Self::OpenaiRealtime => "openai_realtime",
            Self::GeminiLive => "gemini_live",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "elevenlabs" | "eleven_labs" | "eleven" => Some(Self::ElevenLabs),
            "openai" | "openai_realtime" | "realtime" => Some(Self::OpenaiRealtime),
            "gemini" | "gemini_live" | "google" => Some(Self::GeminiLive),
            _ => None,
        }
    }
}

/// Transport channel used for a conversational voice briefing call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceCallChannel {
    #[default]
    Web,
    IosVoip,
    Pstn,
}

impl VoiceCallChannel {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::IosVoip => "ios_voip",
            Self::Pstn => "pstn",
        }
    }
}

/// Lifecycle state of a voice briefing session/call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceCallStatus {
    #[default]
    Pending,
    Ringing,
    Active,
    Completed,
    Failed,
    Cancelled,
}

/// Policy controlling when an entity with `voice_call` attached (default `inbox_steward`)
/// proactively places a briefing call to the operator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceAutoCallPolicyDto {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub call_on_blocked_work: bool,
    #[serde(default = "default_backlog_threshold")]
    pub call_on_decision_backlog: usize,
    #[serde(default = "default_true")]
    pub call_on_voice_clarification: bool,
    /// When true (default), routine `informational` completions remain in the inbox and NEVER
    /// trigger calls or proactive spoken chatter.
    #[serde(default = "default_true")]
    pub suppress_routine_fyi: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_hours_start_utc: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_hours_end_utc: Option<u8>,
    #[serde(default = "default_cooldown_mins")]
    pub min_call_cooldown_mins: u64,
    #[serde(default = "default_channel_pref")]
    pub channel_preference: String,
}

fn default_true() -> bool {
    true
}

fn default_backlog_threshold() -> usize {
    3
}

fn default_cooldown_mins() -> u64 {
    30
}

fn default_channel_pref() -> String {
    "web_then_ios_then_pstn".to_string()
}

impl Default for VoiceAutoCallPolicyDto {
    fn default() -> Self {
        Self {
            enabled: false,
            call_on_blocked_work: true,
            call_on_decision_backlog: default_backlog_threshold(),
            call_on_voice_clarification: true,
            suppress_routine_fyi: true,
            quiet_hours_start_utc: None,
            quiet_hours_end_utc: None,
            min_call_cooldown_mins: default_cooldown_mins(),
            channel_preference: default_channel_pref(),
        }
    }
}

impl VoiceAutoCallPolicyDto {
    pub fn clamped(mut self) -> Self {
        self.call_on_decision_backlog = self.call_on_decision_backlog.clamp(1, 50);
        self.min_call_cooldown_mins = self.min_call_cooldown_mins.clamp(1, 1440);
        self.quiet_hours_start_utc = self.quiet_hours_start_utc.map(|h| h % 24);
        self.quiet_hours_end_utc = self.quiet_hours_end_utc.map(|h| h % 24);
        if self.channel_preference.trim().is_empty() {
            self.channel_preference = default_channel_pref();
        }
        self
    }

    pub fn is_in_quiet_hours(&self, hour_utc: u8) -> bool {
        let (Some(start), Some(end)) = (self.quiet_hours_start_utc, self.quiet_hours_end_utc)
        else {
            return false;
        };
        let h = hour_utc % 24;
        let s = start % 24;
        let e = end % 24;
        if s == e {
            return false;
        }
        if s < e {
            h >= s && h < e
        } else {
            h >= s || h < e
        }
    }
}

pub fn default_openai_realtime_model() -> String {
    "gpt-realtime-2.1".to_string()
}

pub fn default_openai_voice() -> String {
    "alloy".to_string()
}

pub fn default_gemini_live_model() -> String {
    "models/gemini-2.5-flash-native-audio-preview".to_string()
}

pub fn default_gemini_voice() -> String {
    "Puck".to_string()
}

/// Redacted voice provider configuration & secret availability flags (never returns raw API keys).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceConfigDto {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub provider: VoiceProviderKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elevenlabs_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elevenlabs_voice_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elevenlabs_phone_number_id: Option<String>,
    #[serde(default = "default_openai_realtime_model")]
    pub openai_realtime_model: String,
    #[serde(default = "default_openai_voice")]
    pub openai_voice: String,
    #[serde(default = "default_gemini_live_model")]
    pub gemini_live_model: String,
    #[serde(default = "default_gemini_voice")]
    pub gemini_voice: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_phone_number: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_public_base_url: Option<String>,
    #[serde(default)]
    pub auto_call_policy: VoiceAutoCallPolicyDto,
    #[serde(default)]
    pub elevenlabs_api_key_configured: bool,
    #[serde(default)]
    pub openai_api_key_configured: bool,
    #[serde(default)]
    pub gemini_api_key_configured: bool,
    #[serde(default)]
    pub twilio_configured: bool,
    #[serde(default)]
    pub webhook_secret_configured: bool,
}

impl Default for VoiceConfigDto {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: VoiceProviderKind::ElevenLabs,
            elevenlabs_agent_id: None,
            elevenlabs_voice_id: None,
            elevenlabs_phone_number_id: None,
            openai_realtime_model: default_openai_realtime_model(),
            openai_voice: default_openai_voice(),
            gemini_live_model: default_gemini_live_model(),
            gemini_voice: default_gemini_voice(),
            operator_phone_number: None,
            webhook_public_base_url: None,
            auto_call_policy: VoiceAutoCallPolicyDto::default(),
            elevenlabs_api_key_configured: false,
            openai_api_key_configured: false,
            gemini_api_key_configured: false,
            twilio_configured: false,
            webhook_secret_configured: false,
        }
    }
}

/// Partial admin update payload for voice provider configuration and secrets.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceConfigUpdateDto {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<VoiceProviderKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elevenlabs_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elevenlabs_voice_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elevenlabs_phone_number_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elevenlabs_api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openai_realtime_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openai_voice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openai_api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gemini_live_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gemini_voice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gemini_api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_phone_number: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_public_base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_call_policy: Option<VoiceAutoCallPolicyDto>,
}

/// One actionable item surfaced on a conversational voice briefing agenda.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceAgendaItemDto {
    pub agenda_num: usize,
    pub entry_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<String>,
    pub category: InboxCategory,
    pub severity: InboxSeverity,
    pub attention_level: InboxAttentionLevel,
    #[serde(default)]
    pub is_voice_clarification: bool,
    pub title: String,
    pub question_summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_voice_excerpt: Option<String>,
}

/// Grouped routine informational completions intentionally suppressed from proactive voice chatter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceSuppressedFyiGroupDto {
    pub project_id: String,
    pub count: usize,
    #[serde(default)]
    pub entry_ids: Vec<String>,
    pub summary: String,
}

/// Live compiled voice briefing agenda (Decisions vs. Suppressed Routine FYI).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceBriefingAgendaDto {
    pub generated_at: DateTime<Utc>,
    #[serde(default)]
    pub spoken_items: Vec<VoiceAgendaItemDto>,
    #[serde(default)]
    pub suppressed_fyi_groups: Vec<VoiceSuppressedFyiGroupDto>,
    #[serde(default)]
    pub suppressed_fyi_total: usize,
    #[serde(default)]
    pub should_auto_call: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_call_reason: Option<String>,
    #[serde(default)]
    pub system_instructions: String,
}

/// Single turn in a dedicated voice call transcript (stored separately from `local_chat`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceTranscriptTurnDto {
    pub role: String,
    pub text: String,
    pub timestamp: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routed_summary: Option<String>,
}

/// Structured action receipt executed during a voice call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceRoutedActionDto {
    pub kind: String,
    pub target: String,
    pub summary: String,
    pub timestamp: DateTime<Utc>,
}

/// Durable persisted voice call record with dedicated transcript and routed action audit trail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceCallRecordDto {
    pub call_id: String,
    pub entity_id: String,
    pub provider: VoiceProviderKind,
    pub channel: VoiceCallChannel,
    pub status: VoiceCallStatus,
    pub trigger_reason: String,
    pub chat_destination: String,
    pub started_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub agenda_item_count: usize,
    #[serde(default)]
    pub suppressed_fyi_count: usize,
    #[serde(default)]
    pub transcript: Vec<VoiceTranscriptTurnDto>,
    #[serde(default)]
    pub actions: Vec<VoiceRoutedActionDto>,
    #[serde(default)]
    pub pending_clarifications: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Ephemeral bootstrap payload returned when initiating an in-app conversational voice session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VoiceSessionBootstrapDto {
    pub call_id: String,
    pub provider: VoiceProviderKind,
    pub channel: VoiceCallChannel,
    /// `"webrtc"` | `"websocket"` | `"simulator"`
    pub transport: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ephemeral_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    pub agenda: VoiceBriefingAgendaDto,
    #[serde(default)]
    pub tool_schemas: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_warning: Option<String>,
}

/// Result of executing a live voice session tool call against Anvil runtime.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VoiceToolExecResponseDto {
    pub ok: bool,
    pub call_id: String,
    pub tool_name: String,
    pub result: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spoken_hint: Option<String>,
    #[serde(default)]
    pub actions_recorded: Vec<VoiceRoutedActionDto>,
    #[serde(default)]
    pub needs_clarification: Vec<Value>,
}
