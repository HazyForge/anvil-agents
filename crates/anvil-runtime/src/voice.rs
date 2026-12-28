//! Adapter-based conversational voice capability (`voice_call`).
//!
//! Pre-attached by default to `inbox_steward` (and generically attachable to any agent entity
//! via `EntityAttachedToolManager`), enabling:
//! 1. **Pluggable `VoiceProvider` adapters** — ElevenLabs Conversational AI (default),
//!    OpenAI Realtime (`gpt-realtime-2.1`), and Gemini Live.
//! 2. **Routine-FYI call suppression** — routine `informational` completions remain visible in
//!    the Execution Inbox, while auto-call triggers and spoken agendas focus strictly on
//!    prior-call clarifications, blocked/paused work, and real product decisions.
//! 3. **Dedicated per-call history** — call transcripts and routed action receipts live in
//!    `voice:call_records_json` (separate from `local_chat`).
//! 4. **Snappy multi-subject routing** — `route_voice_utterance` passes spoken multi-subject
//!    answers through Anvil's `BurstPipeline` (`anvil-categorizer`) so clear clauses fan out
//!    immediately to Project Managers while returning a fast spoken receipt.
//! 5. **Closed clarification loop** — any unresolved/unclear utterance is admitted as a
//!    `QuestionPromptDto` with `origin_voice_call_id` + `origin_voice_excerpt` when the call ends,
//!    so `inbox_steward` opens the next call asking to clarify it.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use anvil_categorizer::RouteAction;
use anvil_messages::{BurstId, FlushReason, MessageBurst, Sender, StoredMessage};
use anvil_protocol::{
    DaemonEvent, InboxAttentionLevel, InboxCategory, InboxSeverity, QuestionAnswerDto,
    QuestionPromptDto, QuestionPromptSource, StructuredQuestionDto, VoiceAgendaItemDto,
    VoiceAutoCallPolicyDto, VoiceBriefingAgendaDto, VoiceCallChannel, VoiceCallRecordDto,
    VoiceCallStatus, VoiceConfigDto, VoiceConfigUpdateDto, VoiceProviderKind,
    VoiceRoutedActionDto, VoiceSessionBootstrapDto, VoiceSuppressedFyiGroupDto,
    VoiceToolExecResponseDto, VoiceTranscriptTurnDto, atomic_write_secret_file,
    constant_time_eq_str, default_gemini_live_model, default_gemini_voice,
    default_openai_realtime_model, default_openai_voice,
};
use async_trait::async_trait;
use chrono::{DateTime, Timelike, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::error::{Result, RuntimeError};
use crate::inbox_ingress::admit_question_prompt;
use crate::runtime::AnvilRuntime;

const VOICE_CONFIG_FILE_NAME: &str = "voice_config.json";
const META_VOICE_CALL_RECORDS_JSON: &str = "voice:call_records_json";
const MAX_STORED_VOICE_CALLS: usize = 50;
const VOICE_HTTP_TIMEOUT_SECS: u64 = 15;

static VOICE_RECORDS_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn records_lock() -> &'static Mutex<()> {
    VOICE_RECORDS_LOCK.get_or_init(|| Mutex::new(()))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredVoiceConfig {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    provider: VoiceProviderKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    elevenlabs_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    elevenlabs_voice_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    elevenlabs_phone_number_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    elevenlabs_api_key: Option<String>,
    #[serde(default = "default_openai_realtime_model")]
    openai_realtime_model: String,
    #[serde(default = "default_openai_voice")]
    openai_voice: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    openai_api_key: Option<String>,
    #[serde(default = "default_gemini_live_model")]
    gemini_live_model: String,
    #[serde(default = "default_gemini_voice")]
    gemini_voice: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gemini_api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    operator_phone_number: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    webhook_public_base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    webhook_secret: Option<String>,
    #[serde(default)]
    auto_call_policy: VoiceAutoCallPolicyDto,
}

impl Default for StoredVoiceConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: VoiceProviderKind::default(),
            elevenlabs_agent_id: None,
            elevenlabs_voice_id: None,
            elevenlabs_phone_number_id: None,
            elevenlabs_api_key: None,
            openai_realtime_model: default_openai_realtime_model(),
            openai_voice: default_openai_voice(),
            openai_api_key: None,
            gemini_live_model: default_gemini_live_model(),
            gemini_voice: default_gemini_voice(),
            gemini_api_key: None,
            operator_phone_number: None,
            webhook_public_base_url: None,
            webhook_secret: None,
            auto_call_policy: VoiceAutoCallPolicyDto::default(),
        }
    }
}

#[derive(Debug, Clone)]
struct EffectiveVoiceConfig {
    stored: StoredVoiceConfig,
    elevenlabs_api_key: Option<String>,
    elevenlabs_agent_id: Option<String>,
    openai_api_key: Option<String>,
    gemini_api_key: Option<String>,
    twilio_account_sid: Option<String>,
    twilio_auth_token: Option<String>,
    webhook_secret: Option<String>,
    operator_phone_number: Option<String>,
}

fn non_empty(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn voice_config_path(runtime: &AnvilRuntime) -> Option<PathBuf> {
    runtime.data_dir().map(|d| d.join(VOICE_CONFIG_FILE_NAME))
}

fn load_stored_voice_config(runtime: &AnvilRuntime) -> StoredVoiceConfig {
    let Some(path) = voice_config_path(runtime) else {
        return StoredVoiceConfig::default();
    };
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<StoredVoiceConfig>(&raw).ok())
        .map(|mut c| {
            c.auto_call_policy = c.auto_call_policy.clamped();
            if c.openai_realtime_model.trim().is_empty() {
                c.openai_realtime_model = default_openai_realtime_model();
            }
            if c.openai_voice.trim().is_empty() {
                c.openai_voice = default_openai_voice();
            }
            if c.gemini_live_model.trim().is_empty() {
                c.gemini_live_model = default_gemini_live_model();
            }
            if c.gemini_voice.trim().is_empty() {
                c.gemini_voice = default_gemini_voice();
            }
            c
        })
        .unwrap_or_default()
}

fn save_stored_voice_config(runtime: &AnvilRuntime, cfg: &StoredVoiceConfig) -> Result<()> {
    let Some(path) = voice_config_path(runtime) else {
        return Err(RuntimeError::InvalidArgument(
            "cannot persist voice_config.json without a data_dir".to_string(),
        ));
    };
    let raw = serde_json::to_string_pretty(cfg)
        .map_err(|e| RuntimeError::Internal(format!("serialize voice config: {e}")))?;
    atomic_write_secret_file(&path, raw.as_bytes())
        .map_err(|e| RuntimeError::Storage(format!("write voice_config.json: {e}")))
}

fn resolve_effective_voice_config(runtime: &AnvilRuntime) -> EffectiveVoiceConfig {
    let stored = load_stored_voice_config(runtime);
    // Unit tests use an isolated voice_config.json. Ambient credentials would turn a
    // simulator test into an outbound provider request on a configured developer host.
    #[cfg(test)]
    let read_env = |_: &str| None::<String>;
    #[cfg(not(test))]
    let read_env = |k: &str| anvil_cli_runtime::read_secret_or_env(k).and_then(|v| non_empty(Some(v)));
    let elevenlabs_api_key = read_env("ELEVENLABS_API_KEY").or_else(|| non_empty(stored.elevenlabs_api_key.clone()));
    let elevenlabs_agent_id = read_env("ELEVENLABS_AGENT_ID").or_else(|| non_empty(stored.elevenlabs_agent_id.clone()));
    let openai_api_key = read_env("OPENAI_API_KEY").or_else(|| non_empty(stored.openai_api_key.clone()));
    let gemini_api_key = read_env("GEMINI_API_KEY")
        .or_else(|| read_env("GOOGLE_API_KEY"))
        .or_else(|| non_empty(stored.gemini_api_key.clone()));
    let twilio_account_sid = read_env("TWILIO_ACCOUNT_SID");
    let twilio_auth_token = read_env("TWILIO_AUTH_TOKEN");
    let webhook_secret = read_env("ELEVENLABS_WEBHOOK_SECRET")
        .or_else(|| read_env("ANVIL_VOICE_WEBHOOK_SECRET"))
        .or_else(|| non_empty(stored.webhook_secret.clone()));
    let operator_phone_number = read_env("ANVIL_OPERATOR_PHONE_NUMBER")
        .or_else(|| non_empty(stored.operator_phone_number.clone()));
    EffectiveVoiceConfig {
        stored,
        elevenlabs_api_key,
        elevenlabs_agent_id,
        openai_api_key,
        gemini_api_key,
        twilio_account_sid,
        twilio_auth_token,
        webhook_secret,
        operator_phone_number,
    }
}

impl EffectiveVoiceConfig {
    fn to_redacted_dto(&self) -> VoiceConfigDto {
        VoiceConfigDto {
            enabled: self.stored.enabled,
            provider: self.stored.provider,
            elevenlabs_agent_id: self.elevenlabs_agent_id.clone(),
            elevenlabs_voice_id: non_empty(self.stored.elevenlabs_voice_id.clone()),
            elevenlabs_phone_number_id: non_empty(self.stored.elevenlabs_phone_number_id.clone()),
            openai_realtime_model: self.stored.openai_realtime_model.clone(),
            openai_voice: self.stored.openai_voice.clone(),
            gemini_live_model: self.stored.gemini_live_model.clone(),
            gemini_voice: self.stored.gemini_voice.clone(),
            operator_phone_number: self.operator_phone_number.clone(),
            webhook_public_base_url: non_empty(self.stored.webhook_public_base_url.clone()),
            auto_call_policy: self.stored.auto_call_policy.clone().clamped(),
            elevenlabs_api_key_configured: self.elevenlabs_api_key.is_some(),
            openai_api_key_configured: self.openai_api_key.is_some(),
            gemini_api_key_configured: self.gemini_api_key.is_some(),
            twilio_configured: self.twilio_account_sid.is_some() && self.twilio_auth_token.is_some(),
            webhook_secret_configured: self.webhook_secret.is_some(),
        }
    }
}

/// Canonical JSON schemas for all tools exposed inside a conversational voice session.
pub fn voice_session_tool_schemas() -> Vec<Value> {
    vec![
        json!({
            "type": "function",
            "name": "get_briefing_agenda",
            "description": "Fetch the fresh Decisions/Blocked/Clarification briefing agenda and suppressed routine FYI counts.",
            "parameters": { "type": "object", "properties": {}, "additionalProperties": false }
        }),
        json!({
            "type": "function",
            "name": "route_voice_utterance",
            "description": "Submit a spoken operator reply (even covering multiple projects/decisions at once). Splits via Anvil's Categorizer, fans out clear clauses asynchronously to Project Managers, returns a fast spoken receipt, and flags any unclear clauses for clarification.",
            "parameters": {
                "type": "object",
                "properties": {
                    "transcript": { "type": "string", "description": "Verbatim spoken operator utterance." },
                    "referenced_agenda_ids": { "type": "array", "items": { "type": "string" }, "description": "Optional agenda entry_ids currently being discussed." }
                },
                "required": ["transcript"],
                "additionalProperties": false
            }
        }),
        json!({
            "type": "function",
            "name": "clear_inbox_items",
            "description": "Acknowledge completed review items or dismiss non-review inbox entries. Set clear_all_fyi=true to batch-clear suppressed routine informational items when the operator asks.",
            "parameters": {
                "type": "object",
                "properties": {
                    "entry_ids": { "type": "array", "items": { "type": "string" } },
                    "clear_all_fyi": { "type": "boolean" },
                    "note": { "type": ["string", "null"] }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "type": "function",
            "name": "answer_question_card",
            "description": "Resolve an open blocking Question Card directly with the operator's spoken answer.",
            "parameters": {
                "type": "object",
                "properties": {
                    "prompt_id": { "type": "string" },
                    "answer_text": { "type": "string" }
                },
                "required": ["prompt_id", "answer_text"],
                "additionalProperties": false
            }
        }),
        json!({
            "type": "function",
            "name": "inspect_agenda_detail",
            "description": "Read detailed technical/commit/evidence context for one inbox item if the operator asks for more detail.",
            "parameters": {
                "type": "object",
                "properties": {
                    "entry_id": { "type": "string" }
                },
                "required": ["entry_id"],
                "additionalProperties": false
            }
        }),
        json!({
            "type": "function",
            "name": "end_voice_call",
            "description": "End the current voice briefing and queue any unresolved clarifications back into the Execution Inbox for the next call.",
            "parameters": {
                "type": "object",
                "properties": {
                    "summary": { "type": ["string", "null"] }
                },
                "additionalProperties": false
            }
        }),
    ]
}

// =============================================================================
// Pluggable VoiceProvider Adapters
// =============================================================================

#[derive(Debug, Clone)]
struct ProviderSessionResult {
    transport: String,
    session_url: Option<String>,
    ephemeral_token: Option<String>,
    model: Option<String>,
    agent_id: Option<String>,
    provider_warning: Option<String>,
}

#[async_trait]
trait VoiceProvider: Send + Sync {
    #[allow(dead_code)]
    fn kind(&self) -> VoiceProviderKind;

    async fn create_in_app_session(
        &self,
        cfg: &EffectiveVoiceConfig,
        call_id: &str,
        agenda: &VoiceBriefingAgendaDto,
        tools: &[Value],
    ) -> ProviderSessionResult;

    async fn start_outbound_pstn_call(
        &self,
        cfg: &EffectiveVoiceConfig,
        call_id: &str,
        to_number: &str,
        agenda: &VoiceBriefingAgendaDto,
    ) -> std::result::Result<String, String>;
}

struct ElevenLabsVoiceProvider;

#[async_trait]
impl VoiceProvider for ElevenLabsVoiceProvider {
    fn kind(&self) -> VoiceProviderKind {
        VoiceProviderKind::ElevenLabs
    }

    async fn create_in_app_session(
        &self,
        cfg: &EffectiveVoiceConfig,
        _call_id: &str,
        _agenda: &VoiceBriefingAgendaDto,
        _tools: &[Value],
    ) -> ProviderSessionResult {
        let (Some(api_key), Some(agent_id)) = (
            cfg.elevenlabs_api_key.as_deref(),
            cfg.elevenlabs_agent_id.as_deref(),
        ) else {
            return ProviderSessionResult {
                transport: "simulator".to_string(),
                session_url: None,
                ephemeral_token: None,
                model: None,
                agent_id: cfg.elevenlabs_agent_id.clone(),
                provider_warning: Some(
                    "ElevenLabs credentials incomplete (set ELEVENLABS_API_KEY and ELEVENLABS_AGENT_ID in secrets.env or Voice Settings). Running interactive simulator mode.".to_string(),
                ),
            };
        };

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(VOICE_HTTP_TIMEOUT_SECS))
            .build()
            .unwrap_or_default();
        let url = format!(
            "https://api.elevenlabs.io/v1/convai/conversation/get_signed_url?agent_id={}",
            urlencoding_simple(agent_id)
        );
        match client.get(&url).header("xi-api-key", api_key).send().await {
            Ok(resp) if resp.status().is_success() => {
                match resp.json::<Value>().await {
                    Ok(body) => {
                        if let Some(signed) = body.get("signed_url").and_then(Value::as_str) {
                            ProviderSessionResult {
                                transport: "websocket".to_string(),
                                session_url: Some(signed.to_string()),
                                ephemeral_token: None,
                                model: None,
                                agent_id: Some(agent_id.to_string()),
                                provider_warning: None,
                            }
                        } else {
                            ProviderSessionResult {
                                transport: "simulator".to_string(),
                                session_url: None,
                                ephemeral_token: None,
                                model: None,
                                agent_id: Some(agent_id.to_string()),
                                provider_warning: Some(
                                    "ElevenLabs response did not include signed_url; falling back to simulator mode.".to_string(),
                                ),
                            }
                        }
                    }
                    Err(e) => ProviderSessionResult {
                        transport: "simulator".to_string(),
                        session_url: None,
                        ephemeral_token: None,
                        model: None,
                        agent_id: Some(agent_id.to_string()),
                        provider_warning: Some(format!(
                            "Failed to parse ElevenLabs signed URL response: {e}. Running simulator mode."
                        )),
                    },
                }
            }
            Ok(resp) => {
                let code = resp.status();
                let txt = resp.text().await.unwrap_or_default();
                ProviderSessionResult {
                    transport: "simulator".to_string(),
                    session_url: None,
                    ephemeral_token: None,
                    model: None,
                    agent_id: Some(agent_id.to_string()),
                    provider_warning: Some(format!(
                        "ElevenLabs signed URL returned HTTP {code}: {}. Running simulator mode.",
                        clip(&txt, 160)
                    )),
                }
            }
            Err(e) => ProviderSessionResult {
                transport: "simulator".to_string(),
                session_url: None,
                ephemeral_token: None,
                model: None,
                agent_id: Some(agent_id.to_string()),
                provider_warning: Some(format!(
                    "ElevenLabs signed URL request failed: {e}. Running simulator mode."
                )),
            },
        }
    }

    async fn start_outbound_pstn_call(
        &self,
        cfg: &EffectiveVoiceConfig,
        call_id: &str,
        to_number: &str,
        agenda: &VoiceBriefingAgendaDto,
    ) -> std::result::Result<String, String> {
        let api_key = cfg
            .elevenlabs_api_key
            .as_deref()
            .ok_or_else(|| "ELEVENLABS_API_KEY is not configured".to_string())?;
        let agent_id = cfg
            .elevenlabs_agent_id
            .as_deref()
            .ok_or_else(|| "ELEVENLABS_AGENT_ID is not configured".to_string())?;
        let phone_number_id = cfg
            .stored
            .elevenlabs_phone_number_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| "elevenlabs_phone_number_id is not configured in Voice Settings".to_string())?;
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(VOICE_HTTP_TIMEOUT_SECS))
            .build()
            .unwrap_or_default();
        let body = json!({
            "agent_id": agent_id,
            "agent_phone_number_id": phone_number_id,
            "to_number": to_number,
            "conversation_initiation_client_data": {
                "dynamic_variables": {
                    "anvil_call_id": call_id,
                    "anvil_decision_count": agenda.spoken_items.len(),
                },
                "conversation_config_override": {
                    "agent": {
                        "prompt": {
                            "prompt": agenda.system_instructions,
                        }
                    }
                }
            }
        });
        let resp = client
            .post("https://api.elevenlabs.io/v1/convai/twilio/outbound-call")
            .header("xi-api-key", api_key)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("ElevenLabs outbound call request failed: {e}"))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format!(
                "ElevenLabs outbound call failed with HTTP {status}: {}",
                clip(&text, 240)
            ));
        }
        Ok(format!(
            "Outbound ElevenLabs PSTN call placed to {to_number} ({})",
            clip(&text, 160)
        ))
    }
}

struct OpenAiRealtimeVoiceProvider;

#[async_trait]
impl VoiceProvider for OpenAiRealtimeVoiceProvider {
    fn kind(&self) -> VoiceProviderKind {
        VoiceProviderKind::OpenaiRealtime
    }

    async fn create_in_app_session(
        &self,
        cfg: &EffectiveVoiceConfig,
        _call_id: &str,
        agenda: &VoiceBriefingAgendaDto,
        tools: &[Value],
    ) -> ProviderSessionResult {
        let model = cfg.stored.openai_realtime_model.clone();
        let Some(api_key) = cfg.openai_api_key.as_deref() else {
            return ProviderSessionResult {
                transport: "simulator".to_string(),
                session_url: None,
                ephemeral_token: None,
                model: Some(model),
                agent_id: None,
                provider_warning: Some(
                    "OPENAI_API_KEY is not configured in secrets.env or Voice Settings. Running interactive simulator mode.".to_string(),
                ),
            };
        };

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(VOICE_HTTP_TIMEOUT_SECS))
            .build()
            .unwrap_or_default();
        let body = json!({
            "session": {
                "type": "realtime",
                "model": model,
                "instructions": agenda.system_instructions,
                "audio": { "output": { "voice": cfg.stored.openai_voice } },
                "tools": tools,
            }
        });
        match client
            .post("https://api.openai.com/v1/realtime/client_secrets")
            .bearer_auth(api_key)
            .json(&body)
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => match resp.json::<Value>().await {
                Ok(parsed) => {
                    let token = parsed
                        .get("value")
                        .and_then(Value::as_str)
                        .or_else(|| {
                            parsed
                                .get("client_secret")
                                .and_then(|cs| cs.get("value"))
                                .and_then(Value::as_str)
                        })
                        .map(str::to_string);
                    if let Some(ephemeral_token) = token {
                        ProviderSessionResult {
                            transport: "webrtc".to_string(),
                            session_url: Some("https://api.openai.com/v1/realtime/calls".to_string()),
                            ephemeral_token: Some(ephemeral_token),
                            model: Some(model),
                            agent_id: None,
                            provider_warning: None,
                        }
                    } else {
                        ProviderSessionResult {
                            transport: "simulator".to_string(),
                            session_url: None,
                            ephemeral_token: None,
                            model: Some(model),
                            agent_id: None,
                            provider_warning: Some(
                                "OpenAI Realtime response lacked ephemeral token; running simulator mode.".to_string(),
                            ),
                        }
                    }
                }
                Err(e) => ProviderSessionResult {
                    transport: "simulator".to_string(),
                    session_url: None,
                    ephemeral_token: None,
                    model: Some(model),
                    agent_id: None,
                    provider_warning: Some(format!(
                        "Failed to parse OpenAI Realtime client_secret response: {e}. Running simulator mode."
                    )),
                },
            },
            Ok(resp) => {
                let code = resp.status();
                let txt = resp.text().await.unwrap_or_default();
                ProviderSessionResult {
                    transport: "simulator".to_string(),
                    session_url: None,
                    ephemeral_token: None,
                    model: Some(model),
                    agent_id: None,
                    provider_warning: Some(format!(
                        "OpenAI Realtime client_secrets returned HTTP {code}: {}. Running simulator mode.",
                        clip(&txt, 160)
                    )),
                }
            }
            Err(e) => ProviderSessionResult {
                transport: "simulator".to_string(),
                session_url: None,
                ephemeral_token: None,
                model: Some(model),
                agent_id: None,
                provider_warning: Some(format!(
                    "OpenAI Realtime client_secrets request failed: {e}. Running simulator mode."
                )),
            },
        }
    }

    async fn start_outbound_pstn_call(
        &self,
        _cfg: &EffectiveVoiceConfig,
        _call_id: &str,
        _to_number: &str,
        _agenda: &VoiceBriefingAgendaDto,
    ) -> std::result::Result<String, String> {
        Err(
            "OpenAI Realtime outbound SIP trunk dialing is scheduled for Phase 3; switch provider to eleven_labs for PSTN calls right now.".to_string(),
        )
    }
}

struct GeminiLiveVoiceProvider;

#[async_trait]
impl VoiceProvider for GeminiLiveVoiceProvider {
    fn kind(&self) -> VoiceProviderKind {
        VoiceProviderKind::GeminiLive
    }

    async fn create_in_app_session(
        &self,
        cfg: &EffectiveVoiceConfig,
        _call_id: &str,
        _agenda: &VoiceBriefingAgendaDto,
        _tools: &[Value],
    ) -> ProviderSessionResult {
        let model = cfg.stored.gemini_live_model.clone();
        let Some(api_key) = cfg.gemini_api_key.as_deref() else {
            return ProviderSessionResult {
                transport: "simulator".to_string(),
                session_url: None,
                ephemeral_token: None,
                model: Some(model),
                agent_id: None,
                provider_warning: Some(
                    "GEMINI_API_KEY is not configured in secrets.env or Voice Settings. Running interactive simulator mode.".to_string(),
                ),
            };
        };

        // Never expose the raw long-lived GEMINI_API_KEY to clients — mint a short-lived
        // constrained ephemeral token via Gemini Live auth_tokens when supported.
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(VOICE_HTTP_TIMEOUT_SECS))
            .build()
            .unwrap_or_default();
        let body = json!({
            "uses": 1,
            "expireTime": (Utc::now() + chrono::Duration::minutes(15)).to_rfc3339(),
        });
        match client
            .post("https://generativelanguage.googleapis.com/v1alpha/auth_tokens")
            .header("x-goog-api-key", api_key)
            .json(&body)
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => match resp.json::<Value>().await {
                Ok(parsed) => {
                    if let Some(tok) = parsed.get("name").and_then(Value::as_str) {
                        ProviderSessionResult {
                            transport: "websocket".to_string(),
                            session_url: Some(
                                "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1alpha.GenerativeService.BidiGenerateContentConstrained".to_string(),
                            ),
                            ephemeral_token: Some(tok.to_string()),
                            model: Some(model),
                            agent_id: None,
                            provider_warning: None,
                        }
                    } else {
                        ProviderSessionResult {
                            transport: "simulator".to_string(),
                            session_url: None,
                            ephemeral_token: None,
                            model: Some(model),
                            agent_id: None,
                            provider_warning: Some(
                                "Gemini Live auth_tokens response omitted token name; running simulator mode.".to_string(),
                            ),
                        }
                    }
                }
                Err(e) => ProviderSessionResult {
                    transport: "simulator".to_string(),
                    session_url: None,
                    ephemeral_token: None,
                    model: Some(model),
                    agent_id: None,
                    provider_warning: Some(format!(
                        "Failed to parse Gemini Live auth_tokens response: {e}. Running simulator mode."
                    )),
                },
            },
            Ok(resp) => {
                let code = resp.status();
                let txt = resp.text().await.unwrap_or_default();
                ProviderSessionResult {
                    transport: "simulator".to_string(),
                    session_url: None,
                    ephemeral_token: None,
                    model: Some(model),
                    agent_id: None,
                    provider_warning: Some(format!(
                        "Gemini Live ephemeral token endpoint returned HTTP {code}: {}. Running simulator mode.",
                        clip(&txt, 160)
                    )),
                }
            }
            Err(e) => ProviderSessionResult {
                transport: "simulator".to_string(),
                session_url: None,
                ephemeral_token: None,
                model: Some(model),
                agent_id: None,
                provider_warning: Some(format!(
                    "Gemini Live token request failed: {e}. Running simulator mode."
                )),
            },
        }
    }

    async fn start_outbound_pstn_call(
        &self,
        _cfg: &EffectiveVoiceConfig,
        _call_id: &str,
        _to_number: &str,
        _agenda: &VoiceBriefingAgendaDto,
    ) -> std::result::Result<String, String> {
        Err(
            "Gemini Live supports in-app WebSocket sessions only; switch provider to eleven_labs for PSTN calls.".to_string(),
        )
    }
}

fn resolve_voice_provider(kind: VoiceProviderKind) -> Box<dyn VoiceProvider> {
    match kind {
        VoiceProviderKind::ElevenLabs => Box::new(ElevenLabsVoiceProvider),
        VoiceProviderKind::OpenaiRealtime => Box::new(OpenAiRealtimeVoiceProvider),
        VoiceProviderKind::GeminiLive => Box::new(GeminiLiveVoiceProvider),
    }
}

// =============================================================================
// Dedicated Call History Store (separate from `local_chat`)
// =============================================================================

fn load_call_records(runtime: &AnvilRuntime) -> Vec<VoiceCallRecordDto> {
    runtime
        .store()
        .get_meta(META_VOICE_CALL_RECORDS_JSON)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<Vec<VoiceCallRecordDto>>(&raw).ok())
        .unwrap_or_default()
}

fn save_call_records(runtime: &AnvilRuntime, mut records: Vec<VoiceCallRecordDto>) -> Result<()> {
    records.sort_by(|a, b| b.started_at.cmp(&a.started_at));
    records.truncate(MAX_STORED_VOICE_CALLS);
    let raw = serde_json::to_string(&records)
        .map_err(|e| RuntimeError::Internal(format!("serialize voice call records: {e}")))?;
    runtime
        .store()
        .set_meta(META_VOICE_CALL_RECORDS_JSON, &raw)
        .map_err(|e| RuntimeError::Storage(format!("persist voice call records: {e}")))
}

fn insert_call_record(runtime: &AnvilRuntime, record: VoiceCallRecordDto) -> Result<()> {
    let _guard = records_lock().lock().unwrap_or_else(|e| e.into_inner());
    let mut records = load_call_records(runtime);
    records.retain(|r| r.call_id != record.call_id);
    records.push(record);
    save_call_records(runtime, records)
}

fn update_call_record<F>(
    runtime: &AnvilRuntime,
    call_id: &str,
    mutate: F,
) -> Result<VoiceCallRecordDto>
where
    F: FnOnce(&mut VoiceCallRecordDto),
{
    let _guard = records_lock().lock().unwrap_or_else(|e| e.into_inner());
    let mut records = load_call_records(runtime);
    let Some(pos) = records.iter().position(|r| r.call_id == call_id) else {
        return Err(RuntimeError::NotFound(format!(
            "voice call '{call_id}' not found"
        )));
    };
    mutate(&mut records[pos]);
    let updated = records[pos].clone();
    save_call_records(runtime, records)?;
    Ok(updated)
}

// =============================================================================
// Agenda Compiler & Routine-FYI Call Suppression
// =============================================================================

fn evaluate_auto_call_trigger(
    policy: &VoiceAutoCallPolicyDto,
    spoken_items: &[VoiceAgendaItemDto],
    last_call_started_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> (bool, Option<String>) {
    if !policy.enabled {
        return (false, None);
    }
    if spoken_items.is_empty() {
        return (false, None);
    }
    if policy.is_in_quiet_hours(now.hour() as u8) {
        return (false, Some("suppressed_quiet_hours".to_string()));
    }
    if let Some(last) = last_call_started_at {
        let elapsed_secs = (now - last).num_seconds().max(0) as u64;
        if elapsed_secs < policy.min_call_cooldown_mins.saturating_mul(60) {
            return (false, Some("suppressed_cooldown".to_string()));
        }
    }
    if policy.call_on_voice_clarification && spoken_items.iter().any(|i| i.is_voice_clarification) {
        return (true, Some("pending_voice_clarification".to_string()));
    }
    if policy.call_on_blocked_work
        && spoken_items.iter().any(|i| {
            matches!(
                i.category,
                InboxCategory::BlockedAgent | InboxCategory::ConflictingChange
            ) || i.severity == InboxSeverity::Critical
        })
    {
        return (true, Some("blocked_or_critical_work".to_string()));
    }
    if spoken_items.len() >= policy.call_on_decision_backlog {
        return (
            true,
            Some(format!(
                "decision_backlog_reached:{}",
                spoken_items.len()
            )),
        );
    }
    (false, None)
}

fn build_voice_system_instructions(
    spoken_items: &[VoiceAgendaItemDto],
    suppressed_fyi_total: usize,
) -> String {
    let mut out = String::from(
        "You are Anvil Agents' Inbox Steward on a live voice call with the operator. \
Be concise, natural, and executive-ready.\n\
RULES:\n\
1. Lead immediately with any prior-call clarification (\"Hey, quick follow-up from our last call...\"), then blocked/paused work, then real product decisions.\n\
2. Do NOT proactively announce routine informational completions (FYI updates stay silent in the inbox unless the operator explicitly asks what shipped or asks to clear them).\n\
3. Whenever the operator answers one or more topics — especially multi-subject replies — call `route_voice_utterance` immediately so Anvil's Categorizer splits and routes clear instructions to the right Project Managers while keeping this call snappy.\n\
4. Use `answer_question_card` for direct Question Card answers, `clear_inbox_items` to clear resolved/approved cards (or `clear_all_fyi=true` only when requested), and `inspect_agenda_detail` if asked for deeper details.\n\
5. Before ending, call `end_voice_call` so any unclear items loop back into the Execution Inbox for follow-up.\n",
    );
    if spoken_items.is_empty() {
        out.push_str("\nCURRENT AGENDA: Zero actionable decisions or blockers.");
    } else {
        out.push_str(&format!(
            "\nCURRENT ACTIONABLE AGENDA ({} item(s)):\n",
            spoken_items.len()
        ));
        for item in spoken_items {
            let tag = if item.is_voice_clarification {
                " [FOLLOW-UP CLARIFICATION]"
            } else if matches!(item.category, InboxCategory::BlockedAgent | InboxCategory::ConflictingChange) {
                " [BLOCKED]"
            } else {
                ""
            };
            let proj = item.project_id.as_deref().unwrap_or("system");
            out.push_str(&format!(
                "{}.{} ({}) [{}] {} — {}\n",
                item.agenda_num,
                tag,
                proj,
                item.entry_id,
                item.title,
                clip(&item.question_summary, 180)
            ));
            if let Some(ref ex) = item.origin_voice_excerpt {
                out.push_str(&format!("   Previous excerpt: \"{}\"\n", clip(ex, 120)));
            }
            if !item.options.is_empty() {
                out.push_str(&format!("   Options: {}\n", item.options.join(" | ")));
            }
        }
    }
    if suppressed_fyi_total > 0 {
        out.push_str(&format!(
            "\n(Silently held in inbox, DO NOT read out unless asked: {suppressed_fyi_total} routine informational completion(s).)"
        ));
    }
    out
}

// =============================================================================
// Public Runtime Voice API
// =============================================================================

impl AnvilRuntime {
    pub fn get_voice_config(&self) -> VoiceConfigDto {
        resolve_effective_voice_config(self).to_redacted_dto()
    }

    pub fn update_voice_config(&self, update: VoiceConfigUpdateDto) -> Result<VoiceConfigDto> {
        let mut cfg = load_stored_voice_config(self);
        if let Some(v) = update.enabled {
            cfg.enabled = v;
        }
        if let Some(v) = update.provider {
            cfg.provider = v;
        }
        if let Some(v) = update.elevenlabs_agent_id {
            cfg.elevenlabs_agent_id = non_empty(Some(v));
        }
        if let Some(v) = update.elevenlabs_voice_id {
            cfg.elevenlabs_voice_id = non_empty(Some(v));
        }
        if let Some(v) = update.elevenlabs_phone_number_id {
            cfg.elevenlabs_phone_number_id = non_empty(Some(v));
        }
        if let Some(v) = update.elevenlabs_api_key {
            cfg.elevenlabs_api_key = non_empty(Some(v));
        }
        if let Some(v) = update.openai_realtime_model
            && !v.trim().is_empty()
        {
            cfg.openai_realtime_model = v.trim().to_string();
        }
        if let Some(v) = update.openai_voice
            && !v.trim().is_empty()
        {
            cfg.openai_voice = v.trim().to_string();
        }
        if let Some(v) = update.openai_api_key {
            cfg.openai_api_key = non_empty(Some(v));
        }
        if let Some(v) = update.gemini_live_model
            && !v.trim().is_empty()
        {
            cfg.gemini_live_model = v.trim().to_string();
        }
        if let Some(v) = update.gemini_voice
            && !v.trim().is_empty()
        {
            cfg.gemini_voice = v.trim().to_string();
        }
        if let Some(v) = update.gemini_api_key {
            cfg.gemini_api_key = non_empty(Some(v));
        }
        if let Some(v) = update.operator_phone_number {
            cfg.operator_phone_number = non_empty(Some(v));
        }
        if let Some(v) = update.webhook_public_base_url {
            cfg.webhook_public_base_url = non_empty(Some(v));
        }
        if let Some(v) = update.webhook_secret {
            cfg.webhook_secret = non_empty(Some(v));
        }
        if let Some(policy) = update.auto_call_policy {
            cfg.auto_call_policy = policy.clamped();
        }
        save_stored_voice_config(self, &cfg)?;
        Ok(self.get_voice_config())
    }

    pub fn list_voice_calls(&self, limit: usize) -> Vec<VoiceCallRecordDto> {
        let mut records = load_call_records(self);
        records.sort_by(|a, b| b.started_at.cmp(&a.started_at));
        records.truncate(limit.clamp(1, MAX_STORED_VOICE_CALLS));
        records
    }

    pub async fn compile_voice_briefing_agenda(&self) -> Result<VoiceBriefingAgendaDto> {
        let now = Utc::now();
        let cfg = resolve_effective_voice_config(self);
        let inbox = self.get_execution_inbox().await?;
        let policy = cfg.stored.auto_call_policy.clone().clamped();

        let mut spoken_raw: Vec<(u8, VoiceAgendaItemDto)> = Vec::new();
        let mut fyi_by_project: BTreeMap<String, Vec<String>> = BTreeMap::new();

        for entry in inbox.entries {
            let attention = entry
                .operator_brief
                .as_ref()
                .map(|b| b.attention_level)
                .unwrap_or(match entry.category {
                    InboxCategory::BlockedAgent
                    | InboxCategory::ConflictingChange
                    | InboxCategory::QuestionAwaitingAnswer
                    | InboxCategory::DecisionAwaitingApproval => {
                        InboxAttentionLevel::DecisionRequired
                    }
                    InboxCategory::CompletedAwaitingInspection => {
                        InboxAttentionLevel::Informational
                    }
                    _ => InboxAttentionLevel::ReviewRecommended,
                });

            let is_routine_fyi = entry.category == InboxCategory::CompletedAwaitingInspection
                && attention != InboxAttentionLevel::DecisionRequired;
            if is_routine_fyi && policy.suppress_routine_fyi {
                let proj = entry
                    .project_id
                    .clone()
                    .unwrap_or_else(|| "general".to_string());
                fyi_by_project.entry(proj).or_default().push(entry.id);
                continue;
            }

            let mut prompt_id = None;
            let mut is_voice_clarification = false;
            let mut origin_voice_excerpt = None;
            let mut options = Vec::new();
            let mut question_summary = entry.summary.clone();

            if let Some(pid) = entry.id.strip_prefix("question:") {
                prompt_id = Some(pid.to_string());
                if let Ok(Some(qp)) = self.store().get_question_prompt(pid) {
                    is_voice_clarification = qp.origin_voice_call_id.is_some();
                    origin_voice_excerpt = qp.origin_voice_excerpt.clone();
                    if let Some(first_q) = qp.questions.first() {
                        question_summary = first_q.question.clone();
                        options = first_q.options.iter().map(|o| o.label.clone()).collect();
                    }
                }
            }

            let rank = if is_voice_clarification {
                0
            } else if matches!(
                entry.category,
                InboxCategory::BlockedAgent | InboxCategory::ConflictingChange
            ) {
                1
            } else if matches!(
                entry.category,
                InboxCategory::QuestionAwaitingAnswer | InboxCategory::DecisionAwaitingApproval
            ) {
                2
            } else if matches!(
                entry.category,
                InboxCategory::FailedTask | InboxCategory::AgentWaitingResources
            ) {
                3
            } else {
                4
            };

            spoken_raw.push((
                rank,
                VoiceAgendaItemDto {
                    agenda_num: 0,
                    entry_id: entry.id,
                    project_id: entry.project_id,
                    work_item_id: entry.work_item_id,
                    prompt_id,
                    category: entry.category,
                    severity: entry.severity,
                    attention_level: attention,
                    is_voice_clarification,
                    title: entry.title,
                    question_summary,
                    options,
                    origin_voice_excerpt,
                },
            ));
        }

        spoken_raw.sort_by_key(|(r, _)| *r);
        let spoken_items: Vec<VoiceAgendaItemDto> = spoken_raw
            .into_iter()
            .enumerate()
            .map(|(idx, (_, mut item))| {
                item.agenda_num = idx + 1;
                item
            })
            .collect();

        let mut suppressed_fyi_total = 0usize;
        let suppressed_fyi_groups: Vec<VoiceSuppressedFyiGroupDto> = fyi_by_project
            .into_iter()
            .map(|(project_id, entry_ids)| {
                let count = entry_ids.len();
                suppressed_fyi_total += count;
                let summary = format!(
                    "{count} routine completion{} held in inbox for {project_id}",
                    if count == 1 { "" } else { "s" }
                );
                VoiceSuppressedFyiGroupDto {
                    project_id,
                    count,
                    entry_ids,
                    summary,
                }
            })
            .collect();

        let last_call_started_at = load_call_records(self)
            .into_iter()
            .map(|r| r.started_at)
            .max();
        let (should_auto_call, auto_call_reason) =
            evaluate_auto_call_trigger(&policy, &spoken_items, last_call_started_at, now);
        let system_instructions =
            build_voice_system_instructions(&spoken_items, suppressed_fyi_total);

        Ok(VoiceBriefingAgendaDto {
            generated_at: now,
            spoken_items,
            suppressed_fyi_groups,
            suppressed_fyi_total,
            should_auto_call,
            auto_call_reason,
            system_instructions,
        })
    }

    pub async fn start_voice_session(
        &self,
        entity_id: Option<String>,
        provider_override: Option<VoiceProviderKind>,
        channel_override: Option<VoiceCallChannel>,
        trigger_reason: Option<String>,
    ) -> Result<VoiceSessionBootstrapDto> {
        let cfg = resolve_effective_voice_config(self);
        let provider_kind = provider_override.unwrap_or(cfg.stored.provider);
        let channel = channel_override.unwrap_or(VoiceCallChannel::Web);
        let entity = non_empty(entity_id).unwrap_or_else(|| "inbox_steward".to_string());
        let reason = non_empty(trigger_reason).unwrap_or_else(|| "operator_initiated".to_string());
        let call_id = format!("vcall-{}", &Uuid::new_v4().simple().to_string()[..10]);
        let agenda = self.compile_voice_briefing_agenda().await?;
        let tools = voice_session_tool_schemas();

        let adapter = resolve_voice_provider(provider_kind);
        let bootstrap = adapter
            .create_in_app_session(&cfg, &call_id, &agenda, &tools)
            .await;

        let record = VoiceCallRecordDto {
            call_id: call_id.clone(),
            entity_id: entity,
            provider: provider_kind,
            channel,
            status: VoiceCallStatus::Active,
            trigger_reason: reason,
            chat_destination: format!("voice:{call_id}"),
            started_at: Utc::now(),
            ended_at: None,
            agenda_item_count: agenda.spoken_items.len(),
            suppressed_fyi_count: agenda.suppressed_fyi_total,
            transcript: Vec::new(),
            actions: Vec::new(),
            pending_clarifications: Vec::new(),
            summary: None,
            error: None,
        };
        insert_call_record(self, record)?;

        Ok(VoiceSessionBootstrapDto {
            call_id,
            provider: provider_kind,
            channel,
            transport: bootstrap.transport,
            session_url: bootstrap.session_url,
            ephemeral_token: bootstrap.ephemeral_token,
            model: bootstrap.model,
            agent_id: bootstrap.agent_id,
            agenda,
            tool_schemas: tools,
            provider_warning: bootstrap.provider_warning,
        })
    }

    pub async fn place_outbound_voice_call(
        &self,
        entity_id: Option<String>,
        provider_override: Option<VoiceProviderKind>,
        phone_override: Option<String>,
        trigger_reason: Option<String>,
    ) -> Result<VoiceCallRecordDto> {
        let cfg = resolve_effective_voice_config(self);
        let provider_kind = provider_override.unwrap_or(cfg.stored.provider);
        let entity = non_empty(entity_id).unwrap_or_else(|| "inbox_steward".to_string());
        let reason = non_empty(trigger_reason).unwrap_or_else(|| "proactive_outbound".to_string());
        let to_number = non_empty(phone_override)
            .or_else(|| cfg.operator_phone_number.clone())
            .ok_or_else(|| {
                RuntimeError::InvalidArgument(
                    "operator_phone_number is required for outbound PSTN voice calls".to_string(),
                )
            })?;

        let call_id = format!("vcall-{}", &Uuid::new_v4().simple().to_string()[..10]);
        let agenda = self.compile_voice_briefing_agenda().await?;
        let adapter = resolve_voice_provider(provider_kind);

        let mut record = VoiceCallRecordDto {
            call_id: call_id.clone(),
            entity_id: entity,
            provider: provider_kind,
            channel: VoiceCallChannel::Pstn,
            status: VoiceCallStatus::Ringing,
            trigger_reason: reason,
            chat_destination: format!("voice:{call_id}"),
            started_at: Utc::now(),
            ended_at: None,
            agenda_item_count: agenda.spoken_items.len(),
            suppressed_fyi_count: agenda.suppressed_fyi_total,
            transcript: Vec::new(),
            actions: Vec::new(),
            pending_clarifications: Vec::new(),
            summary: None,
            error: None,
        };
        match adapter
            .start_outbound_pstn_call(&cfg, &call_id, &to_number, &agenda)
            .await
        {
            Ok(msg) => {
                record.summary = Some(msg);
            }
            Err(err) => {
                record.status = VoiceCallStatus::Failed;
                record.ended_at = Some(Utc::now());
                record.error = Some(err);
            }
        }
        insert_call_record(self, record.clone())?;
        Ok(record)
    }

    pub async fn execute_voice_tool(
        &self,
        call_id: &str,
        tool_name: &str,
        arguments: Value,
    ) -> Result<VoiceToolExecResponseDto> {
        let trimmed_tool = tool_name.trim();
        match trimmed_tool {
            "get_briefing_agenda" => {
                let agenda = self.compile_voice_briefing_agenda().await?;
                let spoken_hint = if agenda.spoken_items.is_empty() {
                    "No blockers or decisions need you right now.".to_string()
                } else {
                    format!(
                        "{} actionable item(s) ready to discuss.",
                        agenda.spoken_items.len()
                    )
                };
                Ok(VoiceToolExecResponseDto {
                    ok: true,
                    call_id: call_id.to_string(),
                    tool_name: trimmed_tool.to_string(),
                    result: serde_json::to_value(&agenda).unwrap_or_else(|_| json!({})),
                    spoken_hint: Some(spoken_hint),
                    actions_recorded: Vec::new(),
                    needs_clarification: Vec::new(),
                })
            }
            "clear_inbox_items" => {
                let mut ids: Vec<String> = arguments
                    .get("entry_ids")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let clear_all_fyi = arguments
                    .get("clear_all_fyi")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let note = arguments
                    .get("note")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("Cleared during voice call {call_id}"));
                if clear_all_fyi {
                    let agenda = self.compile_voice_briefing_agenda().await?;
                    for g in agenda.suppressed_fyi_groups {
                        ids.extend(g.entry_ids);
                    }
                }
                let mut seen = HashSet::new();
                ids.retain(|id| seen.insert(id.clone()));

                let mut actions = Vec::new();
                let mut cleared = Vec::new();
                let mut failed = Vec::new();
                for eid in ids {
                    let ok = if let Some(rest) = eid.strip_prefix("review_work:")
                        && let Some((proj, wid)) = rest.split_once(':')
                    {
                        self.acknowledge_work_review(proj, wid, true, Some(note.clone()))
                            .await
                            .is_ok()
                    } else {
                        self.store()
                            .dismiss_inbox_entry(&eid, None, None, Utc::now())
                            .is_ok()
                    };
                    if ok {
                        cleared.push(eid.clone());
                        actions.push(VoiceRoutedActionDto {
                            kind: "clear_inbox".to_string(),
                            target: eid,
                            summary: note.clone(),
                            timestamp: Utc::now(),
                        });
                    } else {
                        failed.push(eid);
                    }
                }
                if !actions.is_empty() {
                    let acts = actions.clone();
                    let _ = update_call_record(self, call_id, |r| r.actions.extend(acts));
                }
                Ok(VoiceToolExecResponseDto {
                    ok: failed.is_empty(),
                    call_id: call_id.to_string(),
                    tool_name: trimmed_tool.to_string(),
                    result: json!({ "cleared": cleared, "failed": failed }),
                    spoken_hint: Some(format!("Cleared {} inbox item(s).", cleared.len())),
                    actions_recorded: actions,
                    needs_clarification: Vec::new(),
                })
            }
            "answer_question_card" => {
                let prompt_id = arguments
                    .get("prompt_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| RuntimeError::InvalidArgument("prompt_id is required".into()))?
                    .to_string();
                let answer_text = arguments
                    .get("answer_text")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| RuntimeError::InvalidArgument("answer_text is required".into()))?
                    .to_string();
                let qp = self
                    .store()
                    .get_question_prompt(&prompt_id)
                    .map_err(|e| RuntimeError::Storage(e.to_string()))?
                    .ok_or_else(|| {
                        RuntimeError::NotFound(format!("question prompt '{prompt_id}' not found"))
                    })?;
                let answers: Vec<QuestionAnswerDto> = qp
                    .questions
                    .iter()
                    .map(|q| QuestionAnswerDto {
                        question_id: q.id.clone(),
                        selected: Vec::new(),
                        other_text: Some(answer_text.clone()),
                    })
                    .collect();
                self.answer_question_prompt(&prompt_id, answers, Some(&format!("voice:{call_id}")))
                    .await?;
                let act = VoiceRoutedActionDto {
                    kind: "answer_question".to_string(),
                    target: prompt_id.clone(),
                    summary: clip(&answer_text, 160),
                    timestamp: Utc::now(),
                };
                let act_clone = act.clone();
                let _ = update_call_record(self, call_id, |r| r.actions.push(act_clone));
                Ok(VoiceToolExecResponseDto {
                    ok: true,
                    call_id: call_id.to_string(),
                    tool_name: trimmed_tool.to_string(),
                    result: json!({ "answered": prompt_id }),
                    spoken_hint: Some("Recorded your answer and cleared the question card.".into()),
                    actions_recorded: vec![act],
                    needs_clarification: Vec::new(),
                })
            }
            "inspect_agenda_detail" => {
                let entry_id = arguments
                    .get("entry_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if let Some(rest) = entry_id.strip_prefix("review_work:")
                    && let Some((proj, wid)) = rest.split_once(':')
                {
                    let detail = self.get_work_item_detail(proj, wid).await?;
                    return Ok(VoiceToolExecResponseDto {
                        ok: true,
                        call_id: call_id.to_string(),
                        tool_name: trimmed_tool.to_string(),
                        result: serde_json::to_value(&detail).unwrap_or_else(|_| json!({})),
                        spoken_hint: Some(format!(
                            "Loaded technical details for {proj}:{wid}."
                        )),
                        actions_recorded: Vec::new(),
                        needs_clarification: Vec::new(),
                    });
                }
                let inbox = self.get_execution_inbox().await?;
                let found = inbox.entries.into_iter().find(|e| e.id == entry_id);
                Ok(VoiceToolExecResponseDto {
                    ok: found.is_some(),
                    call_id: call_id.to_string(),
                    tool_name: trimmed_tool.to_string(),
                    result: serde_json::to_value(&found).unwrap_or_else(|_| json!(null)),
                    spoken_hint: found.map(|e| format!("{}: {}", e.title, clip(&e.summary, 180))),
                    actions_recorded: Vec::new(),
                    needs_clarification: Vec::new(),
                })
            }
            "route_voice_utterance" => {
                let transcript = arguments
                    .get("transcript")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| RuntimeError::InvalidArgument("transcript is required".into()))?
                    .to_string();
                let referenced_ids: Vec<String> = arguments
                    .get("referenced_agenda_ids")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                self.route_voice_utterance(call_id, &transcript, &referenced_ids)
                    .await
            }
            "end_voice_call" => {
                let summary = arguments
                    .get("summary")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let rec = self.end_voice_session(call_id, summary).await?;
                Ok(VoiceToolExecResponseDto {
                    ok: true,
                    call_id: call_id.to_string(),
                    tool_name: trimmed_tool.to_string(),
                    result: serde_json::to_value(&rec).unwrap_or_else(|_| json!({})),
                    spoken_hint: Some("Call wrapped up and any open clarifications are queued.".into()),
                    actions_recorded: Vec::new(),
                    needs_clarification: Vec::new(),
                })
            }
            other => Err(RuntimeError::InvalidArgument(format!(
                "unknown voice tool '{other}'"
            ))),
        }
    }

    async fn route_voice_utterance(
        &self,
        call_id: &str,
        transcript: &str,
        referenced_agenda_ids: &[String],
    ) -> Result<VoiceToolExecResponseDto> {
        let agenda = self.compile_voice_briefing_agenda().await.ok();
        let mut context_prefix = String::new();
        if let Some(ref ag) = agenda {
            let matched: Vec<&VoiceAgendaItemDto> = if referenced_agenda_ids.is_empty() {
                ag.spoken_items.iter().take(5).collect()
            } else {
                ag.spoken_items
                    .iter()
                    .filter(|i| referenced_agenda_ids.contains(&i.entry_id))
                    .collect()
            };
            if !matched.is_empty() {
                context_prefix.push_str("Active voice agenda context:\n");
                for item in matched {
                    context_prefix.push_str(&format!(
                        "- reply_to(project={} topic=\"{}\" question=\"{}\")\n",
                        item.project_id.as_deref().unwrap_or("system"),
                        clip(&item.title, 80),
                        clip(&item.question_summary, 120)
                    ));
                }
            }
        }
        let enriched_text = if context_prefix.is_empty() {
            transcript.to_string()
        } else {
            format!("{context_prefix}\nOperator said: {transcript}")
        };

        let mut actions_recorded = Vec::new();
        let mut needs_clarification = Vec::new();
        let mut pending_to_store: Vec<String> = Vec::new();

        if let Some(pipe) = self.burst_pipeline() {
            let mut meta = BTreeMap::new();
            meta.insert("destination".to_string(), json!(format!("voice:{call_id}")));
            meta.insert("source_surface".to_string(), json!("voice"));
            meta.insert("voice_call_id".to_string(), json!(call_id));
            let stored_msg = StoredMessage {
                id: anvil_messages::MessageId::generate(),
                seq: 0,
                sender: Sender::User,
                content: enriched_text,
                metadata: meta,
                created_at: Utc::now(),
            };
            let burst = MessageBurst {
                id: BurstId::generate(),
                messages: vec![stored_msg],
                flush_reason: FlushReason::ManualFlush,
                started_at: Utc::now(),
                flushed_at: Utc::now(),
            };
            let processed = pipe
                .process_burst(&burst)
                .await
                .map_err(|e| RuntimeError::Internal(format!("voice categorizer failed: {e}")))?;

            for act in processed.actions {
                match act {
                    RouteAction::QueuedWork { project_id, work_item } => {
                        actions_recorded.push(VoiceRoutedActionDto {
                            kind: "enqueue_work".to_string(),
                            target: project_id.to_string(),
                            summary: format!("Queued {}: {}", work_item.id, work_item.title),
                            timestamp: Utc::now(),
                        });
                    }
                    RouteAction::DelegatedToProjectAgent { project_id, title, .. } => {
                        actions_recorded.push(VoiceRoutedActionDto {
                            kind: "dispatch_pm".to_string(),
                            target: project_id.to_string(),
                            summary: format!("Sent to {project_id} PM: {title}"),
                            timestamp: Utc::now(),
                        });
                    }
                    RouteAction::SteeredWork { project_id, work_item, directive } => {
                        actions_recorded.push(VoiceRoutedActionDto {
                            kind: "steer_work".to_string(),
                            target: project_id.to_string(),
                            summary: format!("Steered {}: {}", work_item.id, clip(&directive, 100)),
                            timestamp: Utc::now(),
                        });
                    }
                    RouteAction::HandledSystemOps { topic, directive } => {
                        actions_recorded.push(VoiceRoutedActionDto {
                            kind: "system_ops".to_string(),
                            target: "system_ops".to_string(),
                            summary: format!("{topic}: {}", clip(&directive, 100)),
                            timestamp: Utc::now(),
                        });
                    }
                    RouteAction::HandledGoalDirector { topic, directive } => {
                        actions_recorded.push(VoiceRoutedActionDto {
                            kind: "goal_director".to_string(),
                            target: "goal_director".to_string(),
                            summary: format!("{topic}: {}", clip(&directive, 100)),
                            timestamp: Utc::now(),
                        });
                    }
                    RouteAction::HandledQuotaStrategist { topic, directive } => {
                        actions_recorded.push(VoiceRoutedActionDto {
                            kind: "quota_strategist".to_string(),
                            target: "quota_strategist".to_string(),
                            summary: format!("{topic}: {}", clip(&directive, 100)),
                            timestamp: Utc::now(),
                        });
                    }
                    RouteAction::RoutedUnsure {
                        reason,
                        directive,
                        clarification_question,
                    } => {
                        let q = clarification_question
                            .unwrap_or_else(|| format!("Clarify what you meant about: {reason}"));
                        pending_to_store.push(format!("{q} ||| {}", clip(transcript, 200)));
                        needs_clarification.push(json!({
                            "reason": reason,
                            "directive": directive,
                            "clarification_question": q,
                            "unclear_excerpt": clip(transcript, 200),
                        }));
                    }
                    RouteAction::DroppedFluff { .. } => {}
                    other => {
                        actions_recorded.push(VoiceRoutedActionDto {
                            kind: "routed".to_string(),
                            target: "anvil".to_string(),
                            summary: clip(&format!("{other:?}"), 120),
                            timestamp: Utc::now(),
                        });
                    }
                }
            }
        } else {
            // Deterministic offline/test fallback matching explicit project IDs/names so the
            // closed clarification loop can be verified cleanly without live LLM keys.
            let projects = self.registry().list_projects().await.unwrap_or_default();
            let lower = transcript.to_ascii_lowercase();
            let mut matched_projects = Vec::new();
            for p in projects {
                let pid_low = p.id.as_str().to_ascii_lowercase();
                let name_low = p.name.to_ascii_lowercase();
                if lower.contains(&pid_low) || (!name_low.is_empty() && lower.contains(&name_low)) {
                    matched_projects.push(p);
                }
            }
            if matched_projects.is_empty() {
                let q = format!(
                    "Which project should handle your spoken note: \"{}\"?",
                    clip(transcript, 140)
                );
                pending_to_store.push(format!("{q} ||| {}", clip(transcript, 200)));
                needs_clarification.push(json!({
                    "reason": "no_matching_project",
                    "clarification_question": q,
                    "unclear_excerpt": clip(transcript, 200),
                }));
            } else {
                for p in matched_projects {
                    let mut input = anvil_projects::NewWorkItem::new(
                        "Voice directive",
                        transcript.to_string(),
                    );
                    input.priority = 5;
                    input.origin = Some("voice_call".to_string());
                    let item = self
                        .registry()
                        .enqueue(&p.id, input)
                        .await
                        .map_err(|e| RuntimeError::Storage(e.to_string()))?;
                    actions_recorded.push(VoiceRoutedActionDto {
                        kind: "enqueue_work".to_string(),
                        target: p.id.to_string(),
                        summary: format!("Queued {}: {}", item.id, clip(transcript, 100)),
                        timestamp: Utc::now(),
                    });
                }
            }
        }

        let routed_summary = if actions_recorded.is_empty() && needs_clarification.is_empty() {
            Some("Acknowledged (no actionable changes).".to_string())
        } else {
            let mut parts = Vec::new();
            if !actions_recorded.is_empty() {
                parts.push(format!("Routed {} action(s)", actions_recorded.len()));
            }
            if !needs_clarification.is_empty() {
                parts.push(format!(
                    "{} clarification(s) flagged",
                    needs_clarification.len()
                ));
            }
            Some(parts.join(" · "))
        };

        let acts_copy = actions_recorded.clone();
        let pending_copy = pending_to_store.clone();
        let rsum_copy = routed_summary.clone();
        let transcript_copy = transcript.to_string();
        let _ = update_call_record(self, call_id, |r| {
            r.transcript.push(VoiceTranscriptTurnDto {
                role: "user".to_string(),
                text: transcript_copy,
                timestamp: Utc::now(),
                routed_summary: rsum_copy,
            });
            r.actions.extend(acts_copy);
            r.pending_clarifications.extend(pending_copy);
        });

        let spoken_hint = if !needs_clarification.is_empty() && actions_recorded.is_empty() {
            needs_clarification[0]
                .get("clarification_question")
                .and_then(Value::as_str)
                .map(str::to_string)
        } else if !actions_recorded.is_empty() {
            let summary_list: Vec<String> = actions_recorded
                .iter()
                .map(|a| format!("{} ({})", a.summary, a.target))
                .collect();
            Some(format!("Got it — {}", summary_list.join("; ")))
        } else {
            Some("Got it.".to_string())
        };

        Ok(VoiceToolExecResponseDto {
            ok: true,
            call_id: call_id.to_string(),
            tool_name: "route_voice_utterance".to_string(),
            result: json!({
                "routed": actions_recorded,
                "needs_clarification": needs_clarification,
            }),
            spoken_hint,
            actions_recorded,
            needs_clarification,
        })
    }

    pub async fn end_voice_session(
        &self,
        call_id: &str,
        summary: Option<String>,
    ) -> Result<VoiceCallRecordDto> {
        let now = Utc::now();
        let rec = update_call_record(self, call_id, |r| {
            r.status = VoiceCallStatus::Completed;
            r.ended_at = Some(now);
            if summary.is_some() {
                r.summary = summary.clone();
            }
        })?;

        // Closed Clarification Loop: admit every unresolved clarification as a QuestionPromptDto
        // linked back to `origin_voice_call_id` so Inbox Steward leads the next call with it.
        if !rec.pending_clarifications.is_empty() {
            let mut queued_any = false;
            for (idx, raw_item) in rec.pending_clarifications.iter().enumerate() {
                let (question, excerpt) = match raw_item.split_once(" ||| ") {
                    Some((q, ex)) => (q.trim().to_string(), Some(ex.trim().to_string())),
                    None => (raw_item.trim().to_string(), None),
                };
                if question.is_empty() {
                    continue;
                }
                let prompt_id = format!(
                    "qprompt-voice-{}",
                    &Uuid::new_v4().simple().to_string()[..10]
                );
                let qp = QuestionPromptDto {
                    prompt_id,
                    source: QuestionPromptSource::AnvilAgent,
                    title: "Follow-up clarification from voice call".to_string(),
                    summary: Some(question.clone()),
                    project_id: None,
                    harness: None,
                    worker_id: None,
                    thread_id: None,
                    destination: Some(rec.chat_destination.clone()),
                    topic_key: Some(format!("voice_clarify:{call_id}:{idx}")),
                    fingerprint: None,
                    superseded_by: None,
                    questions: vec![StructuredQuestionDto {
                        id: "voice_clarification".to_string(),
                        header: Some("Voice Follow-Up".to_string()),
                        question,
                        options: Vec::new(),
                        multi_select: false,
                        allow_other: true,
                        is_secret: false,
                    }],
                    status: anvil_protocol::QuestionPromptStatus::Pending,
                    answers: Vec::new(),
                    resolved_by: None,
                    created_at: now,
                    resolved_at: None,
                    origin_voice_call_id: Some(call_id.to_string()),
                    origin_voice_excerpt: excerpt,
                    product_spec_change: None,
                };
                match admit_question_prompt(self.store(), qp.clone(), 0, now) {
                    Ok(_) => {
                        queued_any = true;
                        let _ = self.emit_event(DaemonEvent::QuestionPromptUpdated {
                            destination: rec.chat_destination.clone(),
                            prompt: qp,
                        });
                    }
                    Err(_) => {
                        if self.store().upsert_question_prompt(&qp, None).is_ok() {
                            queued_any = true;
                            let _ = self.emit_event(DaemonEvent::QuestionPromptUpdated {
                                destination: rec.chat_destination.clone(),
                                prompt: qp,
                            });
                        }
                    }
                }
            }
            if queued_any {
                self.inbox_steward()
                    .notify_event("voice_clarification_queued", true);
            }
        }

        Ok(rec)
    }

    pub fn verify_voice_webhook_signature(&self, header_value: Option<&str>, body: &[u8]) -> bool {
        let cfg = resolve_effective_voice_config(self);
        let Some(secret) = cfg.webhook_secret.as_deref() else {
            return false;
        };
        let Some(sig_hdr) = header_value.map(str::trim).filter(|s| !s.is_empty()) else {
            return false;
        };
        verify_elevenlabs_webhook_signature(secret, sig_hdr, body)
    }
}

/// Verify an ElevenLabs `ElevenLabs-Signature` (`t=<ts>,v0=<hex>`) or plain HMAC-SHA256 hex header.
pub fn verify_elevenlabs_webhook_signature(secret: &str, header: &str, body: &[u8]) -> bool {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes());
    let mut timestamp: Option<&str> = None;
    let mut v0_sig: Option<&str> = None;
    for part in header.split(',') {
        let trimmed = part.trim();
        if let Some(t) = trimmed.strip_prefix("t=") {
            timestamp = Some(t.trim());
        } else if let Some(v) = trimmed.strip_prefix("v0=") {
            v0_sig = Some(v.trim());
        }
    }
    let (candidate_hex, signed_bytes) = if let (Some(ts), Some(sig)) = (timestamp, v0_sig) {
        let mut buf = Vec::with_capacity(ts.len() + 1 + body.len());
        buf.extend_from_slice(ts.as_bytes());
        buf.push(b'.');
        buf.extend_from_slice(body);
        (sig, buf)
    } else if let Some(sig) = v0_sig {
        (sig, body.to_vec())
    } else {
        (header.trim(), body.to_vec())
    };
    let tag = ring::hmac::sign(&key, &signed_bytes);
    let expected = bytes_to_hex(tag.as_ref());
    constant_time_eq_str(&expected, &candidate_hex.to_ascii_lowercase())
}

/// Handler invoked when an agent entity (e.g. `inbox_steward`) calls its attached `voice_call` tool.
pub async fn execute_attached_voice_call_tool(
    runtime: &AnvilRuntime,
    entity_id: &str,
    _config: &Value,
    args: Value,
) -> std::result::Result<String, String> {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("status")
        .trim()
        .to_ascii_lowercase();
    let provider_override = args
        .get("provider")
        .and_then(Value::as_str)
        .and_then(VoiceProviderKind::parse_loose);
    let reason = args
        .get("reason")
        .and_then(Value::as_str)
        .map(str::to_string);
    let phone = args
        .get("phone_number")
        .and_then(Value::as_str)
        .map(str::to_string);

    let out = match action.as_str() {
        "status" => {
            let cfg = runtime.get_voice_config();
            let agenda = runtime
                .compile_voice_briefing_agenda()
                .await
                .map_err(|e| e.to_string())?;
            json!({
                "ok": true,
                "config": cfg,
                "should_auto_call": agenda.should_auto_call,
                "auto_call_reason": agenda.auto_call_reason,
                "actionable_count": agenda.spoken_items.len(),
                "suppressed_fyi_total": agenda.suppressed_fyi_total,
            })
        }
        "get_agenda" => {
            let agenda = runtime
                .compile_voice_briefing_agenda()
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(agenda).unwrap_or_else(|_| json!({}))
        }
        "start_session" => {
            let session = runtime
                .start_voice_session(
                    Some(entity_id.to_string()),
                    provider_override,
                    Some(VoiceCallChannel::Web),
                    reason,
                )
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(session).unwrap_or_else(|_| json!({}))
        }
        "place_call" => {
            let cfg = runtime.get_voice_config();
            let agenda = runtime
                .compile_voice_briefing_agenda()
                .await
                .map_err(|e| e.to_string())?;
            if cfg.auto_call_policy.suppress_routine_fyi && agenda.spoken_items.is_empty() {
                return Ok(serde_json::to_string_pretty(&json!({
                    "ok": false,
                    "suppressed": true,
                    "reason": "No actionable decisions, blockers, or voice clarifications; routine FYI items remain quietly in the inbox."
                }))
                .unwrap_or_default());
            }
            let rec = runtime
                .place_outbound_voice_call(
                    Some(entity_id.to_string()),
                    provider_override,
                    phone,
                    reason,
                )
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(rec).unwrap_or_else(|_| json!({}))
        }
        other => {
            return Err(format!(
                "unknown voice_call action '{other}' (expected status|get_agenda|start_session|place_call)"
            ));
        }
    };
    Ok(serde_json::to_string_pretty(&out).unwrap_or_else(|_| out.to_string()))
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn clip(s: &str, max_chars: usize) -> String {
    let mut iter = s.chars();
    let head: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn urlencoding_simple(raw: &str) -> String {
    raw.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::AnvilRuntimeConfig;
    use anvil_projects::{Project, WorkspaceBinding};

    #[test]
    fn missing_voice_file_matches_empty_config() {
        let defaults = StoredVoiceConfig::default();
        assert_eq!(
            defaults.openai_realtime_model,
            default_openai_realtime_model()
        );
        assert_eq!(defaults.openai_voice, default_openai_voice());
        assert_eq!(defaults.gemini_live_model, default_gemini_live_model());
        assert_eq!(defaults.gemini_voice, default_gemini_voice());
        let empty: StoredVoiceConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(
            serde_json::to_value(defaults).unwrap(),
            serde_json::to_value(empty).unwrap()
        );
    }

    fn mk_agenda_item(
        category: InboxCategory,
        severity: InboxSeverity,
        is_clarify: bool,
    ) -> VoiceAgendaItemDto {
        VoiceAgendaItemDto {
            agenda_num: 1,
            entry_id: "e1".into(),
            project_id: Some("p1".into()),
            work_item_id: None,
            prompt_id: None,
            category,
            severity,
            attention_level: InboxAttentionLevel::DecisionRequired,
            is_voice_clarification: is_clarify,
            title: "Test".into(),
            question_summary: "Choose".into(),
            options: vec![],
            origin_voice_excerpt: None,
        }
    }

    #[test]
    fn auto_call_policy_suppresses_fyi_and_honors_quiet_hours_and_cooldown() {
        let now = Utc::now();
        let mut policy = VoiceAutoCallPolicyDto::default();
        policy.enabled = true;
        policy.call_on_decision_backlog = 3;
        policy.min_call_cooldown_mins = 30;

        // 0 actionable spoken items (even when 10 FYI completions are suppressed) => never calls.
        let (call, _) = evaluate_auto_call_trigger(&policy, &[], None, now);
        assert!(!call);

        // 1 blocked item => calls immediately.
        let blocked = vec![mk_agenda_item(
            InboxCategory::BlockedAgent,
            InboxSeverity::High,
            false,
        )];
        let (call, reason) = evaluate_auto_call_trigger(&policy, &blocked, None, now);
        assert!(call);
        assert_eq!(reason.as_deref(), Some("blocked_or_critical_work"));

        // 1 voice clarification => calls immediately.
        let clarify = vec![mk_agenda_item(
            InboxCategory::QuestionAwaitingAnswer,
            InboxSeverity::Normal,
            true,
        )];
        let (call, reason) = evaluate_auto_call_trigger(&policy, &clarify, None, now);
        assert!(call);
        assert_eq!(reason.as_deref(), Some("pending_voice_clarification"));

        // Cooldown suppresses repeated ring within 30m.
        let (call, reason) = evaluate_auto_call_trigger(
            &policy,
            &blocked,
            Some(now - chrono::Duration::minutes(10)),
            now,
        );
        assert!(!call);
        assert_eq!(reason.as_deref(), Some("suppressed_cooldown"));

        // Quiet hours suppress ring.
        policy.quiet_hours_start_utc = Some(now.hour() as u8);
        policy.quiet_hours_end_utc = Some(((now.hour() + 2) % 24) as u8);
        let (call, reason) = evaluate_auto_call_trigger(&policy, &blocked, None, now);
        assert!(!call);
        assert_eq!(reason.as_deref(), Some("suppressed_quiet_hours"));
    }

    #[test]
    fn hmac_webhook_verification_accepts_valid_and_rejects_tampered() {
        let secret = "test_secret_123";
        let body = br#"{"tool_name":"get_briefing_agenda"}"#;
        let ts = "1700000000";
        let mut msg = Vec::new();
        msg.extend_from_slice(ts.as_bytes());
        msg.push(b'.');
        msg.extend_from_slice(body);
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes());
        let sig_hex = bytes_to_hex(ring::hmac::sign(&key, &msg).as_ref());
        let hdr = format!("t={ts},v0={sig_hex}");
        assert!(verify_elevenlabs_webhook_signature(secret, &hdr, body));
        assert!(!verify_elevenlabs_webhook_signature(
            secret,
            &hdr,
            br#"{"tool_name":"tampered"}"#
        ));
        assert!(!verify_elevenlabs_webhook_signature(
            "wrong_secret",
            &hdr,
            body
        ));
    }

    #[tokio::test]
    async fn closed_clarification_loop_and_provider_adapters_work_end_to_end() {
        let tmp = std::env::temp_dir().join(format!("anvil-voice-e2e-{}", Uuid::new_v4()));
        let rt = AnvilRuntime::start(AnvilRuntimeConfig {
            data_dir: Some(tmp.clone()),
            enable_live_llm: false,
            ..Default::default()
        })
        .await
        .unwrap();

        // Register a project for routing verification.
        let proj = Project::new("wishlist", "Wishlist Site")
            .with_summary("Private wishlists")
            .with_workspace(WorkspaceBinding::local(tmp.display().to_string()));
        rt.registry().register_project(proj).await.unwrap();

        // All 3 provider adapters cleanly fall back to simulator mode without leaking keys.
        for kind in [
            VoiceProviderKind::ElevenLabs,
            VoiceProviderKind::OpenaiRealtime,
            VoiceProviderKind::GeminiLive,
        ] {
            let boot = rt
                .start_voice_session(Some("inbox_steward".into()), Some(kind), None, None)
                .await
                .unwrap();
            assert_eq!(boot.provider, kind);
            assert_eq!(boot.transport, "simulator");
            assert!(boot.provider_warning.is_some());
        }

        // Start a session, give an unclear utterance, then end the call -> queues clarification.
        let boot = rt
            .start_voice_session(
                Some("inbox_steward".into()),
                Some(VoiceProviderKind::ElevenLabs),
                None,
                Some("test_loop".into()),
            )
            .await
            .unwrap();
        let unclear = rt
            .execute_voice_tool(
                &boot.call_id,
                "route_voice_utterance",
                json!({ "transcript": "go ahead and change that button color to green" }),
            )
            .await
            .unwrap();
        assert_eq!(unclear.needs_clarification.len(), 1);

        let ended = rt
            .end_voice_session(&boot.call_id, Some("Ended test call".into()))
            .await
            .unwrap();
        assert_eq!(ended.status, VoiceCallStatus::Completed);
        assert_eq!(ended.transcript.len(), 1);

        // Next briefing agenda MUST surface the clarification at #1 with origin_voice_excerpt!
        let next_agenda = rt.compile_voice_briefing_agenda().await.unwrap();
        assert!(!next_agenda.spoken_items.is_empty());
        assert!(next_agenda.spoken_items[0].is_voice_clarification);
        assert_eq!(next_agenda.spoken_items[0].agenda_num, 1);
        assert!(next_agenda.spoken_items[0].origin_voice_excerpt.is_some());

        // Redacted config never contains secrets.
        let cfg = rt
            .update_voice_config(VoiceConfigUpdateDto {
                enabled: Some(true),
                provider: Some(VoiceProviderKind::OpenaiRealtime),
                elevenlabs_api_key: Some("el_secret_test".into()),
                ..Default::default()
            })
            .unwrap();
        assert!(cfg.enabled);
        assert_eq!(cfg.provider, VoiceProviderKind::OpenaiRealtime);
        assert!(cfg.elevenlabs_api_key_configured);
        assert!(!serde_json::to_string(&cfg).unwrap().contains("el_secret_test"));

        rt.shutdown().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
