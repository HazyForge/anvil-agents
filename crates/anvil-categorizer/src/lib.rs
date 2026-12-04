//! Abstraction #3 for Anvil Agents:
//! - Context-aware Cutter & Categorizer backed by bare [`harness`] + `schemars` OpenAI `strict: true` schemas
//! - Deterministic Router & ProjectStack Todo/Task Builder connecting `anvil-messages` to `anvil-projects`

pub mod capability_hook;
pub mod discovery;
pub mod error;
pub mod harness_categorizer;
pub mod model_factory;
pub mod outbound;
pub mod pipeline;
pub mod ports;
pub mod project_organizer;
pub mod prompt;
pub mod responder;
pub mod types;

pub use discovery::{
    DISCOVERY_TOOL_NAMES, DiscoveryEntry, DiscoveryGrepHit, HarnessProjectDiscoverer,
    LocalHomeDiscoverySource, ProjectDiscoverer, ProjectDiscoveryCandidate,
    ProjectDiscoveryRequest, ProjectDiscoveryResult, ProjectDiscoverySource,
    StrictDiscoveryOutput, is_excluded_dir_name, is_excluded_file_name,
};
pub use error::{CategorizerError, Result};
pub use harness_categorizer::HarnessCategorizer;
pub use model_factory::{
    DEFAULT_MODEL, LlmProviderStatus, build_live_openai_model, build_outbound_instant_model,
};
pub use outbound::{
    ChatWidget, ComposedOutboundOutput, HarnessOutboundComposer, OUTBOUND_GUIDANCE_VERSION,
    OUTBOUND_SHARED_GUIDANCE, OutboundBatchConfig, OutboundBusEvent, OutboundChatBus,
    OutboundComposeContext, OutboundComposer, OutboundDelivery, OutboundDeliveryMode,
    OutboundDeliveryTelemetry, OutboundDestination, OutboundGuidanceStamp, OutboundItem,
    OutboundKind, OutboundPublisher, ProjectQueueReceiptWidget, QueueReceiptStatus,
    ReceiptActionKind, ReceiptLedgerEntry, StackReceiptHint, StackReceiptVerifier,
    StrictOutboundCompose, StrictReceiptDraft, VerifiedProjectStackInfo, VerifiedReceiptAnchor,
    contains_internal_leak, sanitize_plain_text, validate_fast_path_item,
};
pub use pipeline::BurstPipeline;
pub use ports::{
    AdoptedRepoReport, BurstCategorizer, ResponseSpeaker, SpeakerOutput, WorkspaceAdopter,
};
pub use project_organizer::{
    ProjectFloorTrigger, ProjectOrganizeRequest, ProjectOrganizerOutput, ProjectStackOrganizer,
};
pub use prompt::{CATEGORIZER_SYSTEM_PROMPT, build_categorizer_user_prompt};
pub use responder::HarnessResponder;
pub use types::{
    AssistantReply, CategorizerEvent, ClauseConfidence, ClauseIntent, ClauseSubject, CutBurst,
    CutClause, ProcessedBurst, RouteAction, StrictCutBurst, StrictCutClause, StrictSubjectKind,
    is_placeholder_project_name, strict_openai_schema,
};
