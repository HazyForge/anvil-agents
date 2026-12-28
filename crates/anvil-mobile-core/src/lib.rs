//! Canonical Rust mobile client core (`anvil-mobile-core`) with UniFFI Swift/Kotlin bindings
//! (`native` feature, default).
//!
//! Keeps 100% of mobile chat business logic inside Rust — pairing, bearer auth, HTTP/WS
//! transport, self-healing reconnects, `(term, seq)` cursor catch-up, optimistic sends with
//! `idempotency_key`, queue-receipt/pending-reply state reduction, and Follower -> Leader
//! topology resolution — so SwiftUI (iOS) and Compose (Android) remain strictly visual shells
//! over the exact same Rust state model.

#[cfg(feature = "native")]
uniffi::setup_scaffolding!();

#[cfg(feature = "native")]
pub mod client;
pub mod guidelines;
pub mod product_spec;
pub mod state;
#[cfg(feature = "native")]
pub mod transport;
pub mod types;

#[cfg(feature = "native")]
pub use client::AnvilMobileClient;
pub use guidelines::{
    MobileAvailableSkill, MobileBurstPolicySummary, MobileClusterUpdatePolicySummary,
    MobileComposableContext, MobileComposedContextsPreview, MobileComposedSkillRef,
    MobileContextCompositionReport, MobileContextExclusionItem, MobileContextSelectionItem,
    MobileContextTokenBreakdown, MobileContextsCatalog, MobileGoalDirectorPolicySummary,
    MobileInboxStewardPolicySummary, MobileOpsPolicySummary, MobileProcessContextSpec,
    MobileProjectPolicySummary, MobileResolvedComposedContext, MobileRuntimePolicies,
    MobileSkillContent, MobileSkippedComposedContext, MobileSystemPromptCatalog,
    MobileSystemPromptEntry, MobileTelemetryWatchPolicySummary,
};
pub use product_spec::{
    MobileProductSpec, MobileProductSpecChange, MobileProductSpecDecision, MobileProductSpecEdit,
    MobileProductSpecResolution, MobileProductSpecSaveOutcome, MobileProductSpecSection,
    MobileProductSpecStageResult,
};
pub use state::{DEFAULT_DESTINATION, MobileChatStore};
#[cfg(feature = "native")]
pub use types::MobileChatObserver;
pub use types::{
    MobileArtifactGallery, MobileArtifactItem, MobileChatActivity, MobileChatAsideAnchor,
    MobileChatAsideThread, MobileChatAsideTurn, MobileChatMessage, MobileChatSnapshot,
    MobileClientError, MobileClusterSummary,
    MobileConnectionPhase, MobileCredentials, MobileDeliveryState, MobileDiscussReply,
    MobileExecutionInbox, MobileInboxAction, MobileInboxBundleMember, MobileInboxCuratedEntry,
    MobileInboxEntry, MobileInboxOperatorBrief, MobileInboxStewardStatus, MobilePendingReply,
    MobilePushPreferences,
    MobilePushStatus, MobileQuestionAnswer, MobileQuestionOption, MobileQuestionPrompt,
    MobileQueueReceipt, MobileReceiptItem, MobileSenderKind, MobileStructuredQuestion,
    MobileWorkerHost,
};
