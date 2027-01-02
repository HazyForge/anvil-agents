//! Abstraction #3 for Anvil Agents:
//! - Context-aware Cutter & Categorizer backed by bare [`harness`] + `schemars` OpenAI `strict: true` schemas
//! - Deterministic Router & ProjectStack Todo/Task Builder connecting `anvil-messages` to `anvil-projects`

pub mod capability_hook;
pub mod decisions_router;
pub mod discovery;
pub mod error;
pub mod goal_director;
pub mod harness_categorizer;
pub mod human_trier;
pub mod model_factory;
pub mod outbound;
pub mod pipeline;
pub mod ports;
pub mod project_organizer;
pub mod prompt;
pub mod prompt_registry;
pub mod providers;
pub mod quota_strategist;
pub mod responder;
pub mod system_ops;
pub mod types;

pub use capability_hook::{
    CapabilitySink, FactoryToolCapabilityHook, MiniFactoryCapabilityHook,
    ToolExecutionObservation, emit_capability_step,
};
pub use decisions_router::{
    DECISIONS_ROUTER_PROMPT_SPEC, DecisionsBackend, DecisionsRouteOutcome, InboxPreTriageInput,
    InboxPreTriageJudgment, InboxPreTriageOutcome, build_decisions_request_body,
    build_inbox_pre_triage_request_body, interpret_decisions_response,
    interpret_inbox_pre_triage_response, parse_decisions_backend,
    resolve_auto_inbox_pre_triage_backend, triage_inbox_entry_with_decisions,
    try_route_burst_with_decisions, try_route_burst_with_decisions_direct,
};
pub use providers::{
    AgyCliModel, AnthropicHttpModel, AvailableProviderInfo, CachedTokensHook,
    CachingOpenAiResponsesModel, ClaudeCliModel, ExhaustionSeverity, GeminiHttpModel,
    META_CACHED_INPUT_TOKENS, META_PROMPT_CACHE_KEY, PiCliModel, ProviderExhaustionRecord,
    classify_provider_auth_error, classify_quota_exhaustion_error, clear_provider_quota_exhausted,
    detect_available_building_providers, format_and_record_provider_error,
    get_provider_quota_exhausted, list_exhausted_provider_pools, normalize_provider_failover_error,
    pool_for_harness_and_model, pool_for_model_spec, record_provider_quota_exhausted,
    response_cached_input_tokens, split_model_reasoning_effort,
};

pub use discovery::{
    DISCOVERY_SYSTEM_PROMPT, DISCOVERY_TOOL_NAMES, DiscoveryEntry, DiscoveryGrepHit,
    HarnessProjectDiscoverer, LocalHomeDiscoverySource, ProjectDiscoverer,
    ProjectDiscoveryCandidate, ProjectDiscoveryRequest, ProjectDiscoveryResult,
    ProjectDiscoverySource, StrictDiscoveryOutput, is_excluded_dir_name, is_excluded_file_name,
};
pub use error::{CategorizerError, Result};
pub use goal_director::{GoalDirectorAgent, GoalDirectorOutput, GoalDirectorRequest};
pub use quota_strategist::{
    QuotaStrategistAgent, QuotaStrategistOutput, QuotaStrategistRequest,
};
pub use harness_categorizer::HarnessCategorizer;
pub use human_trier::{
    HumanTrierAgent, HumanTrierObservation, HumanTrierOutput, HumanTrierRequest,
    HumanTrierStepRecord,
};
pub use model_factory::{
    BuildingModelRegistry, DEFAULT_MODEL, DynamicModel, LlmProviderStatus, SLOT_ASIDE_ADVISOR,
    SLOT_CATEGORIZER, SLOT_EFFICIENCY_ARCHITECT, SLOT_GOAL_DIRECTOR, SLOT_HUMAN_TRIER,
    SLOT_INBOX_STEWARD,
    SLOT_LANE_Q, SLOT_LANE_UNSURE, SLOT_OUTBOUND_COMPOSER, SLOT_PROJECT_MANAGER,
    SLOT_QUOTA_STRATEGIST, SLOT_SYSTEM_OPS, SlotModelResolver, build_direct_single_provider_model,
    build_live_openai_model, build_live_openai_model_with_override, build_outbound_instant_model,
    normalize_building_model_slot, project_manager_slot,
};
pub use outbound::{
    ArtifactGalleryItemWidget, ArtifactGalleryWidget, ChatWidget, ComposedOutboundOutput,
    GoalDispatchNoticeWidget, HarnessOutboundComposer, OUTBOUND_COMPOSER_PROMPT,
    OutboundBatchConfig, OutboundBusEvent, OutboundChatBus, OutboundComposeContext,
    OutboundComposer, OutboundDelivery, OutboundDeliveryMode, OutboundDeliveryTelemetry,
    OutboundDestination, OutboundFacts, OutboundItem, OutboundKind, OutboundPublisher,
    PmQuestionProvenance, ProjectQueueReceiptWidget, QuestionAnswerWidget, QuestionOptionWidget,
    QuestionPromptWidget, QueueReceiptItem, QueueReceiptStatus, ReceiptActionKind,
    ReceiptLedgerEntry, StackReceiptHint, StackReceiptVerifier, StrictOutboundCompose,
    StrictReceiptDraft, StructuredQuestionWidget, VerifiedProjectStackInfo, VerifiedReceiptAnchor,
    sanitize_plain_text, take_outbound_batch_cached_tokens,
};
pub use pipeline::{BurstPipeline, OpenPmQuestion, RoutedBurst, detect_open_pm_question};
pub use ports::{
    AdoptedRepoReport, BurstCategorizer, ClusterContextProvider, InitializedScratchReport,
    ResponseSpeaker, SpeakerOutput, WorkspaceAdopter,
};
pub use project_organizer::{
    AgentWakeRequest, ProjectFloorTrigger, ProjectOrganizeRequest, ProjectOrganizerOutput,
    ProjectStackOrganizer, WakeOutcome,
};
pub use prompt::{CATEGORIZER_SYSTEM_PROMPT, build_categorizer_user_prompt};
pub use prompt_registry::LivePromptRegistry;
pub use responder::{
    CLARIFY_PROMPT, GENERAL_ANSWER_PROMPT, HarnessResponder, PROJECT_QUESTION_PROMPT,
    format_archive_search_hits, parse_clarification_response,
    parse_structured_questions_from_json, render_archived_chats_index,
    search_past_chats_tool_spec,
};
pub use system_ops::{SystemOpsAgent, SystemOpsOutput, SystemOpsRequest};
pub use types::{
    AssistantReply, CategorizerEvent, ClauseConfidence, ClauseIntent, ClauseSubject, CutBurst,
    CutClause, PmInboxItemSummary, ProcessedBurst, RouteAction, StrictCutBurst, StrictCutClause,
    StrictSubjectKind, is_placeholder_project_name, strict_openai_schema,
};

/// Strip optional leading/trailing ```json or ``` markdown fences around a JSON payload.
pub fn strip_markdown_json_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```json")
        && let Some(inner) = rest.strip_suffix("```")
    {
        return inner.trim();
    }
    if let Some(rest) = trimmed.strip_prefix("```")
        && let Some(inner) = rest.strip_suffix("```")
    {
        return inner.trim();
    }
    trimmed
}
