use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anvil_cli_runtime::{read_secret_or_env_with_path, resolve_codex_auth_path};
pub use anvil_cli_runtime::{default_secrets_env_path, parse_env_file_value, read_secret_or_env};
use anvil_protocol::{
    DEFAULT_CODEX_MODEL, is_lightweight_model_spec, normalize_building_slot,
    quota_pool_for_model_spec,
};
use async_trait::async_trait;
use harness::adapters::{DEFAULT_LOCAL_CHAT_COMPLETIONS_URL, OpenAiChatCompletionsModel};
use harness::prelude::{
    FallbackModel, FallbackTier, HarnessError, Model, ModelRequest, ModelResponse, ModelStream,
    ReloadableModel, RunContext,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::decisions_router::parse_decisions_backend;
use crate::error::{CategorizerError, Result};
use crate::providers::{
    AgyCliModel, AnthropicHttpModel, CachingOpenAiResponsesModel, ClaudeCliModel, GeminiHttpModel,
    PiCliModel,
};

pub const DEFAULT_MODEL: &str = "gpt-5.4-mini";
pub const DEFAULT_CODEX_OAUTH_MODEL: &str = DEFAULT_CODEX_MODEL;
pub const DEFAULT_SECRETS_REL_PATH: &str = ".config/anvil-agents/secrets.env";

/// Canonical building slot keys for control-plane LLM buildings on the Anvil Studio map.
pub const SLOT_CATEGORIZER: &str = "categorizer";
pub const SLOT_OUTBOUND_COMPOSER: &str = "outbound_composer";
pub const SLOT_LANE_Q: &str = "lane_q";
pub const SLOT_LANE_UNSURE: &str = "lane_unsure";
pub const SLOT_SYSTEM_OPS: &str = "system_ops";
pub const SLOT_GOAL_DIRECTOR: &str = "goal_director";
pub const SLOT_QUOTA_STRATEGIST: &str = "quota_strategist";
pub const SLOT_EFFICIENCY_ARCHITECT: &str = "efficiency_architect";
pub const SLOT_ASIDE_ADVISOR: &str = "aside_advisor";
pub const SLOT_HUMAN_TRIER: &str = "human_trier";
pub const SLOT_INBOX_STEWARD: &str = "inbox_steward";
pub const SLOT_PROJECT_MANAGER: &str = "project_manager";

/// Canonical per-project slot key for a Project AI Building (`"project_manager:<project_id>"`).
pub fn project_manager_slot(project_id: &str) -> String {
    format!("{SLOT_PROJECT_MANAGER}:{}", project_id.trim())
}

/// Normalize a canonical building model slot key.
pub fn normalize_building_model_slot(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    normalize_building_slot(trimmed).or_else(|| Some(trimmed.to_ascii_lowercase()))
}

/// Shared, hot-updatable per-building LLM model registry used by control-plane AI buildings
/// (`Categorizer`, `Outbound Composer`, `Q&A`, `Unsure`, `System Ops`, per-project `Project Manager`,
/// and `AgentProfile` specialists).
///
/// Updates take effect immediately on the very next LLM call with zero daemon restart while
/// preserving the full `FallbackModel` chain (`codex-oauth` -> `openai-api-key` -> `local-llm`).
#[derive(Clone)]
pub struct BuildingModelRegistry {
    default_model: FallbackModel,
    default_model_name: String,
    overrides: Arc<RwLock<BTreeMap<String, String>>>,
    cache: Arc<RwLock<HashMap<(bool, String), FallbackModel>>>,
    routing: anvil_projects::model_routing::ModelRoutingPolicy,
}

impl BuildingModelRegistry {
    pub fn new(default_model: FallbackModel, default_model_name: impl Into<String>) -> Self {
        let fallback_name = default_model_name.into();
        let resolved_default = if fallback_name.trim().is_empty() {
            default_model.name().to_string()
        } else {
            fallback_name
        };
        Self {
            default_model,
            default_model_name: resolved_default,
            overrides: Arc::new(RwLock::new(BTreeMap::new())),
            cache: Arc::new(RwLock::new(HashMap::new())),
            routing: Default::default(),
        }
    }

    pub fn with_model_routing(
        mut self,
        policy: anvil_projects::model_routing::ModelRoutingPolicy,
    ) -> Self {
        self.routing = policy;
        self
    }

    pub fn default_model(&self) -> FallbackModel {
        self.resolve_named_model(&self.default_model_name)
    }

    pub fn default_model_name(&self) -> &str {
        &self.default_model_name
    }

    pub fn snapshot(&self) -> BTreeMap<String, String> {
        self.overrides
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn replace_all(&self, entries: BTreeMap<String, String>) {
        if let Ok(mut guard) = self.overrides.write() {
            guard.clear();
            for (k, v) in entries {
                if let Some(slot) = normalize_building_model_slot(&k) {
                    let model = v.trim();
                    if !model.is_empty() {
                        guard.insert(slot, model.to_string());
                    }
                }
            }
        }
    }

    /// Set or clear (`None` / empty) a building slot's model override and return the updated map.
    pub fn set_override(&self, slot: &str, model: Option<&str>) -> BTreeMap<String, String> {
        let Some(key) = normalize_building_model_slot(slot) else {
            return self.snapshot();
        };
        if let Ok(mut guard) = self.overrides.write() {
            match model.map(str::trim).filter(|m| !m.is_empty()) {
                Some(m) => {
                    guard.insert(key, m.to_string());
                }
                None => {
                    guard.remove(&key);
                }
            }
            return guard.clone();
        }
        self.snapshot()
    }

    /// Look up an explicit override for `slot` (falling back from `project_manager:<id>` to
    /// `project_manager` when no per-project override is configured).
    pub fn override_for_slot(&self, slot: &str) -> Option<String> {
        let key = normalize_building_model_slot(slot)?;
        let guard = self.overrides.read().ok()?;
        if let Some(m) = guard.get(&key) {
            return Some(m.clone());
        }
        if key.starts_with("project_manager:") {
            return guard.get(SLOT_PROJECT_MANAGER).cloned();
        }
        None
    }

    /// Effective model name currently active for `slot`.
    pub fn effective_model_name(&self, slot: &str) -> String {
        let requested = self
            .override_for_slot(slot)
            .unwrap_or_else(|| self.default_model_name.clone());
        control_plane_target(&requested, self.routing.active()).to_owned()
    }

    /// Resolve a live [`FallbackModel`] for `slot` (reusing a cached instance per model ID).
    pub fn resolve_model_for_slot(&self, slot: &str) -> FallbackModel {
        let Some(override_name) = self.override_for_slot(slot) else {
            return self.default_model();
        };
        self.resolve_named_model(&override_name)
    }

    /// Resolve a live [`FallbackModel`] preferring an explicit `model_override` (e.g. from
    /// `AgentProfile.model`), then `fallback_slot`, then the registry default.
    pub fn resolve_model_for_override(
        &self,
        explicit_override: Option<&str>,
        fallback_slot: &str,
    ) -> FallbackModel {
        if let Some(m) = explicit_override.map(str::trim).filter(|s| !s.is_empty()) {
            return self.resolve_named_model(m);
        }
        self.resolve_model_for_slot(fallback_slot)
    }

    pub fn resolve_named_model(&self, model_name: &str) -> FallbackModel {
        let guarded = self.routing.active();
        let trimmed = control_plane_target(model_name, guarded);
        if !guarded && (trimmed.is_empty() || trimmed == self.default_model_name) {
            return self.default_model.clone();
        }
        // Never reuse a model whose cross-provider fallback tiers predate the guardrail.
        let key = (guarded, trimmed.to_owned());
        if let Ok(guard) = self.cache.read()
            && let Some(cached) = guard.get(&key)
        {
            return cached.clone();
        }
        match build_control_plane_model(Some(trimmed), guarded) {
            Ok((built, _)) => {
                if let Ok(mut guard) = self.cache.write() {
                    guard.insert(key, built.clone());
                }
                built
            }
            Err(_) if guarded => {
                // Construction is lazy. Even a missing CLI fails closed at execution.
                FallbackModel::new(vec![build_agy_cli_tier(SAFE_CONTROL_MODEL).0])
                    .expect("one explicit Gemini fallback tier")
            }
            Err(_) => self.default_model.clone(),
        }
    }
}

const SAFE_CONTROL_MODEL: &str = "agy/gemini-4-neon-xhigh";

fn control_plane_target(requested: &str, guarded: bool) -> &str {
    if guarded && anvil_projects::model_routing::is_claude(requested) {
        SAFE_CONTROL_MODEL
    } else {
        requested.trim()
    }
}

/// Type-erased cloneable [`Model`] wrapper preserving the underlying model's exact `.name()`.
#[derive(Clone)]
pub struct DynamicModel(Arc<dyn Model>);

impl DynamicModel {
    pub fn from_model<M: Model + 'static>(model: M) -> Self {
        Self(Arc::new(model))
    }

    pub fn from_arc(model: Arc<dyn Model>) -> Self {
        Self(model)
    }
}

/// Reusable model-resolution helper shared by every control-plane LLM building.
///
/// Wraps a fallback [`Model`] plus an optional live [`BuildingModelRegistry`] so buildings share
/// one canonical override/fallback resolution path instead of duplicating `(model, building_models,
/// active_model)` boilerplate.
#[derive(Clone)]
pub struct SlotModelResolver<M: Model + Clone + 'static> {
    fallback: M,
    registry: Option<BuildingModelRegistry>,
}

impl<M: Model + Clone + 'static> SlotModelResolver<M> {
    pub fn new(fallback: M) -> Self {
        Self {
            fallback,
            registry: None,
        }
    }

    pub fn set_registry(&mut self, registry: BuildingModelRegistry) {
        self.registry = Some(registry);
    }

    pub fn registry(&self) -> Option<&BuildingModelRegistry> {
        self.registry.as_ref()
    }

    pub fn fallback(&self) -> &M {
        &self.fallback
    }

    pub fn fallback_model_name(&self) -> Option<&str> {
        let name = self.fallback.name().trim();
        if name.is_empty() { None } else { Some(name) }
    }

    pub fn effective_model_name(&self, slot: &str) -> Option<String> {
        if let Some(ref reg) = self.registry {
            let name = reg.effective_model_name(slot);
            if !name.trim().is_empty() {
                return Some(name);
            }
        }
        self.fallback_model_name().map(str::to_string)
    }

    pub fn effective_override_or_fallback_model_name(&self, slot: &str) -> Option<String> {
        if let Some(ref reg) = self.registry
            && (reg.routing.active() || reg.override_for_slot(slot).is_some())
        {
            return Some(reg.effective_model_name(slot));
        }
        self.fallback_model_name().map(str::to_string)
    }

    pub fn resolve_slot(&self, slot: &str) -> DynamicModel {
        match &self.registry {
            Some(reg) => DynamicModel::from_model(reg.resolve_model_for_slot(slot)),
            None => DynamicModel::from_model(self.fallback.clone()),
        }
    }

    pub fn resolve_slot_override_or_fallback(&self, slot: &str) -> DynamicModel {
        match &self.registry {
            Some(reg) if reg.routing.active() || reg.override_for_slot(slot).is_some() => {
                DynamicModel::from_model(reg.resolve_model_for_slot(slot))
            }
            _ => DynamicModel::from_model(self.fallback.clone()),
        }
    }

    pub fn resolve_with_override(
        &self,
        explicit_override: Option<&str>,
        fallback_slot: &str,
    ) -> DynamicModel {
        match &self.registry {
            Some(reg) => DynamicModel::from_model(
                reg.resolve_model_for_override(explicit_override, fallback_slot),
            ),
            None => DynamicModel::from_model(self.fallback.clone()),
        }
    }
}

#[async_trait]
impl Model for DynamicModel {
    fn name(&self) -> &str {
        self.0.name()
    }

    async fn complete(
        &self,
        request: ModelRequest,
        ctx: &RunContext,
    ) -> harness::prelude::Result<ModelResponse> {
        self.0.complete(request, ctx).await
    }

    async fn stream(
        &self,
        request: ModelRequest,
        ctx: &RunContext,
    ) -> harness::prelude::Result<ModelStream> {
        self.0.stream(request, ctx).await
    }
}

/// Observable runtime status of the configured real LLM provider (never hides missing credentials).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmProviderStatus {
    pub configured: bool,
    pub provider: String,
    pub model: String,
    pub auth_source: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fallback_tiers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Resolve the local secrets `.env` file path (`ANVIL_SECRETS_FILE` or `~/.config/anvil-agents/secrets.env`).
/// Read a setting preferring a live non-empty value in `secrets.env` (for zero-restart hot reload),
/// falling back to process environment variables.
fn read_setting(key: &str, secrets_path: Option<&Path>) -> Option<String> {
    read_secret_or_env_with_path(key, secrets_path)
}

/// Auto-discover and construct a resilient multi-tier [`FallbackModel`] backed by:
/// 1. **Tier 1 (Primary):** Codex OAuth (`~/.codex/auth.json` or `CODEX_AUTH_FILE`) — hot-reloads on sign-in
/// 2. **Tier 2 (API Key Fallback):** `OPENAI_API_KEY` (from `~/.config/anvil-agents/secrets.env` or env) — hot-reloads when saved
/// 3. **Tier 3 (Local Last Resort):** Local Ollama / OpenAI-compatible `/v1/chat/completions` (`ANVIL_LOCAL_LLM_URL` + `ANVIL_LOCAL_LLM_MODEL`, or auto-discovered localhost Ollama)
///
/// Set `ANVIL_PRIMARY_AUTH=api_key` to put `OPENAI_API_KEY` ahead of Codex OAuth.
/// Never falls back to fake heuristics — returns `Err(CategorizerError::NotConfigured(_))` if no
/// credential source or local model exists.
pub fn build_live_openai_model() -> Result<(FallbackModel, LlmProviderStatus)> {
    build_live_openai_model_with_override(None)
}

/// Construct the dedicated low-latency instant model socket for the Output Bus AI factory
/// (`HarnessOutboundComposer`), preserving the full fallback chain.
pub fn build_outbound_instant_model() -> Result<(FallbackModel, LlmProviderStatus)> {
    let override_model = read_setting(
        "OUTBOUND_COMPOSER_MODEL",
        default_secrets_env_path().as_deref(),
    );
    build_live_openai_model_with_override(override_model.as_deref())
}

/// Explicit provider route selected by a building model override prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ProviderModelRoute {
    DefaultChain(Option<String>),
    Codex(String),
    OpenAiApiKey(String),
    Local(String),
    Pi(String),
    Agy(String),
    ClaudeCli(String),
    GeminiHttp(String),
    AnthropicHttp(String),
    /// System One / Decisions API routing primitive (`decisions/...` or `jev/...`):
    /// evaluated directly by `HarnessCategorizer`; when resolved as a generative fallback model,
    /// routes cleanly to a fast non-Codex generative tier (Pi Hydrogen if available, else default).
    SystemOneFallback,
    /// Explicit provider prefix with missing/empty model name (e.g. `"codex/"`, `"agy/"`, `"claude/"`).
    Invalid(String),
}

fn classify_model_override(model_override: Option<&str>) -> ProviderModelRoute {
    let Some(raw) = model_override.map(str::trim).filter(|s| !s.is_empty()) else {
        return ProviderModelRoute::DefaultChain(None);
    };
    if parse_decisions_backend(raw).is_some() {
        return ProviderModelRoute::SystemOneFallback;
    }
    let lower = raw.to_ascii_lowercase();
    if let Some(rest) = lower
        .strip_prefix("local/")
        .or_else(|| lower.strip_prefix("ollama/"))
    {
        let tail = raw[raw.len() - rest.len()..].trim();
        if tail.is_empty() {
            return ProviderModelRoute::Invalid(format!(
                "invalid model spec '{raw}': missing local model name after prefix"
            ));
        }
        return ProviderModelRoute::Local(tail.to_string());
    }
    if let Some(rest) = lower
        .strip_prefix("pi/")
        .or_else(|| lower.strip_prefix("google-ai-ultra/"))
    {
        if raw[raw.len() - rest.len()..].trim().is_empty() {
            return ProviderModelRoute::Invalid(format!(
                "invalid model spec '{raw}': missing model name after Pi prefix"
            ));
        }
        return ProviderModelRoute::Pi(raw.to_string());
    }
    if let Some(rest) = lower.strip_prefix("agy/") {
        if raw[raw.len() - rest.len()..].trim().is_empty() {
            return ProviderModelRoute::Invalid(format!(
                "invalid model spec '{raw}': missing model name after 'agy/' prefix"
            ));
        }
        return ProviderModelRoute::Agy(raw.to_string());
    }
    if let Some(rest) = lower
        .strip_prefix("claude-cli/")
        .or_else(|| lower.strip_prefix("claude/"))
    {
        if raw[raw.len() - rest.len()..].trim().is_empty() {
            return ProviderModelRoute::Invalid(format!(
                "invalid model spec '{raw}': missing model name after Claude CLI prefix"
            ));
        }
        return ProviderModelRoute::ClaudeCli(raw.to_string());
    }
    if let Some(rest) = lower.strip_prefix("gemini/") {
        if raw[raw.len() - rest.len()..].trim().is_empty() {
            return ProviderModelRoute::Invalid(format!(
                "invalid model spec '{raw}': missing model name after 'gemini/' prefix"
            ));
        }
        return ProviderModelRoute::GeminiHttp(raw.to_string());
    }
    if let Some(rest) = lower.strip_prefix("anthropic/") {
        if raw[raw.len() - rest.len()..].trim().is_empty() {
            return ProviderModelRoute::Invalid(format!(
                "invalid model spec '{raw}': missing model name after 'anthropic/' prefix"
            ));
        }
        return ProviderModelRoute::AnthropicHttp(raw.to_string());
    }
    if let Some(rest) = lower.strip_prefix("codex/") {
        let tail = raw[raw.len() - rest.len()..].trim();
        if tail.is_empty() {
            return ProviderModelRoute::Invalid(format!(
                "invalid model spec '{raw}': missing model name after 'codex/' prefix"
            ));
        }
        return ProviderModelRoute::Codex(tail.to_string());
    }
    if let Some(rest) = lower.strip_prefix("openai/") {
        let tail = raw[raw.len() - rest.len()..].trim();
        if tail.is_empty() {
            return ProviderModelRoute::Invalid(format!(
                "invalid model spec '{raw}': missing model name after 'openai/' prefix"
            ));
        }
        return ProviderModelRoute::OpenAiApiKey(tail.to_string());
    }
    ProviderModelRoute::DefaultChain(Some(raw.to_string()))
}

/// Construct a **strict single-provider** [`DynamicModel`] with **ZERO silent fallback tiers**
/// for empirical model verification (`prove_model_for_role`).
///
/// Unlike [`build_live_openai_model_with_override`] (which wraps a resilient fallback chain so
/// production traffic never stalls), this builder fails immediately if the requested provider
/// binary, OAuth file, or API key is missing or returns an error — preventing false proofs from
/// silently succeeding on a fallback model!
pub fn build_direct_single_provider_model(model_spec: &str) -> Result<(DynamicModel, String)> {
    let secrets_path = default_secrets_env_path();
    let route = classify_model_override(Some(model_spec));
    match route {
        ProviderModelRoute::Pi(spec) => {
            let pool = quota_pool_for_model_spec(&spec).unwrap_or("google-ai-ultra-external");
            let m = PiCliModel::new(&spec)?.with_bypass_exhaustion_latch();
            Ok((DynamicModel::from_model(m), pool.into()))
        }
        ProviderModelRoute::Agy(spec) => {
            let qualified = if spec.starts_with("agy/") {
                spec.clone()
            } else {
                format!("agy/{spec}")
            };
            let pool = quota_pool_for_model_spec(&qualified).unwrap_or("google-ai-ultra");
            let m = AgyCliModel::new(&spec)?.with_bypass_exhaustion_latch();
            Ok((DynamicModel::from_model(m), pool.into()))
        }
        ProviderModelRoute::ClaudeCli(spec) => {
            let m = ClaudeCliModel::new(&spec)?.with_bypass_exhaustion_latch();
            Ok((DynamicModel::from_model(m), "anthropic-claude".into()))
        }
        ProviderModelRoute::GeminiHttp(spec) => {
            let api_key = read_setting("GEMINI_API_KEY", secrets_path.as_deref())
                .or_else(|| read_setting("GOOGLE_API_KEY", secrets_path.as_deref()))
                .ok_or_else(|| {
                    CategorizerError::NotConfigured(
                        "GEMINI_API_KEY not configured in ~/.config/anvil-agents/secrets.env or env".into(),
                    )
                })?;
            let m = GeminiHttpModel::new(api_key, &spec)?.with_bypass_exhaustion_latch();
            Ok((DynamicModel::from_model(m), "google-gemini-api".into()))
        }
        ProviderModelRoute::AnthropicHttp(spec) => {
            let api_key = read_setting("ANTHROPIC_API_KEY", secrets_path.as_deref()).ok_or_else(
                || {
                    CategorizerError::NotConfigured(
                        "ANTHROPIC_API_KEY not configured in ~/.config/anvil-agents/secrets.env or env".into(),
                    )
                },
            )?;
            let m = AnthropicHttpModel::new(api_key, &spec)?.with_bypass_exhaustion_latch();
            Ok((DynamicModel::from_model(m), "anthropic-api".into()))
        }
        ProviderModelRoute::Codex(model_name) => {
            let codex_override = read_setting("CODEX_AUTH_FILE", secrets_path.as_deref());
            let codex_auth_path = resolve_codex_auth_path(codex_override.as_deref())
                .filter(|p| p.is_file())
                .ok_or_else(|| {
                    CategorizerError::NotConfigured(
                        "Codex OAuth file (~/.codex/auth.json) missing".into(),
                    )
                })?;
            let ep = read_setting("CODEX_RESPONSES_URL", secrets_path.as_deref());
            let m = CachingOpenAiResponsesModel::from_oauth_file(
                codex_auth_path,
                model_name,
                ep,
                Some("anvil:probe:codex".into()),
            )?
            .with_bypass_exhaustion_latch();
            Ok((DynamicModel::from_model(m), "openai-codex".into()))
        }
        ProviderModelRoute::OpenAiApiKey(model_name) => {
            let api_key = read_setting("OPENAI_API_KEY", secrets_path.as_deref()).ok_or_else(|| {
                CategorizerError::NotConfigured("OPENAI_API_KEY not configured".into())
            })?;
            let ep = read_setting("OPENAI_RESPONSES_URL", secrets_path.as_deref());
            let m = CachingOpenAiResponsesModel::from_api_key(
                api_key,
                model_name,
                ep,
                Some("anvil:probe:openai".into()),
            )?
            .with_bypass_exhaustion_latch();
            Ok((DynamicModel::from_model(m), "openai-api".into()))
        }
        ProviderModelRoute::Local(model_name) => {
            let endpoint = read_setting("ANVIL_LOCAL_LLM_URL", secrets_path.as_deref())
                .unwrap_or_else(|| DEFAULT_LOCAL_CHAT_COMPLETIONS_URL.to_string());
            let resolved_model = if model_name.eq_ignore_ascii_case("ollama-auto") {
                discover_local_ollama_model(&endpoint).ok_or_else(|| {
                    CategorizerError::NotConfigured(
                        "Local Ollama not reachable at 127.0.0.1:11434".into(),
                    )
                })?
            } else {
                model_name
            };
            let mut builder = OpenAiChatCompletionsModel::builder(endpoint, resolved_model)
                .timeout(Duration::from_secs(60));
            if let Some(key) = read_setting("ANVIL_LOCAL_LLM_API_KEY", secrets_path.as_deref()) {
                builder = builder.api_key(key);
            }
            let m = builder.build()?;
            Ok((DynamicModel::from_model(m), "local-llm".into()))
        }
        ProviderModelRoute::DefaultChain(Some(model_name)) => {
            // Bare model name (e.g. `gpt-6.3-astra`) -> test Codex OAuth first if present, else OPENAI_API_KEY.
            let codex_override = read_setting("CODEX_AUTH_FILE", secrets_path.as_deref());
            let codex_auth_path =
                resolve_codex_auth_path(codex_override.as_deref()).filter(|p| p.is_file());
            if let Some(auth_path) = codex_auth_path {
                let ep = read_setting("CODEX_RESPONSES_URL", secrets_path.as_deref());
                let m = CachingOpenAiResponsesModel::from_oauth_file(
                    auth_path,
                    model_name,
                    ep,
                    Some("anvil:probe:codex".into()),
                )?
                .with_bypass_exhaustion_latch();
                Ok((DynamicModel::from_model(m), "openai-codex".into()))
            } else if let Some(api_key) = read_setting("OPENAI_API_KEY", secrets_path.as_deref()) {
                let ep = read_setting("OPENAI_RESPONSES_URL", secrets_path.as_deref());
                let m = CachingOpenAiResponsesModel::from_api_key(
                    api_key,
                    model_name,
                    ep,
                    Some("anvil:probe:openai".into()),
                )?
                .with_bypass_exhaustion_latch();
                Ok((DynamicModel::from_model(m), "openai-api".into()))
            } else {
                Err(CategorizerError::NotConfigured(
                    "No Codex OAuth or OPENAI_API_KEY configured for bare OpenAI model".into(),
                ))
            }
        }
        ProviderModelRoute::DefaultChain(None) => Err(CategorizerError::NotConfigured(
            "model_spec must be non-empty".into(),
        )),
        ProviderModelRoute::SystemOneFallback => Err(CategorizerError::NotConfigured(
            "System One models (decisions/* or jev/*) must be probed via try_route_burst_with_decisions on role 'categorizer'".into(),
        )),
        ProviderModelRoute::Invalid(msg) => Err(CategorizerError::NotConfigured(msg)),
    }
}

/// Build a resilient multi-provider [`FallbackModel`] with an optional explicit `model_override`.
///
/// Supports ALL control-plane providers cleanly:
/// - `pi/<provider>/<model>[:thinking]` / `google-ai-ultra/<model>` -> signed-in Pi CLI (`google-ai-ultra-external`)
/// - `agy/<model>` -> signed-in Antigravity CLI (`google-ai-ultra` Gemini or `antigravity-3p` Claude 5.5)
/// - `claude-cli/<model>` -> signed-in Claude Code CLI (`anthropic-claude`)
/// - `gemini/<model>` -> direct Gemini Developer HTTP API (`GEMINI_API_KEY` / `GOOGLE_API_KEY`)
/// - `anthropic/<model>` -> direct Anthropic Messages HTTP API (`ANTHROPIC_API_KEY`)
/// - `codex/<model>[:effort]` or bare `gpt-*` -> Codex OAuth Responses with sticky `prompt_cache_key`
/// - `openai/<model>[:effort]` -> OpenAI API Key Responses with sticky `prompt_cache_key`
/// - `local/<model>` / `ollama/<model>` -> local Ollama Chat Completions
/// - `decisions/<model>` / `jev/<model>` -> System One router (resolves generative fallback chain)
pub fn build_live_openai_model_with_override(
    model_override: Option<&str>,
) -> Result<(FallbackModel, LlmProviderStatus)> {
    build_control_plane_model(model_override, false)
}

fn build_control_plane_model(
    model_override: Option<&str>,
    guarded: bool,
) -> Result<(FallbackModel, LlmProviderStatus)> {
    let secrets_path = default_secrets_env_path();
    let secrets_exists = secrets_path.as_deref().is_some_and(Path::is_file);
    let route = classify_model_override(model_override);
    if let ProviderModelRoute::Invalid(msg) = route {
        return Err(CategorizerError::NotConfigured(msg));
    }

    let (prefer_local_override, force_api_key, force_codex, openai_override) = match &route {
        ProviderModelRoute::Local(m) => (true, false, false, Some(m.as_str())),
        ProviderModelRoute::OpenAiApiKey(m) => (false, true, false, Some(m.as_str())),
        ProviderModelRoute::Codex(m) => (false, false, true, Some(m.as_str())),
        ProviderModelRoute::DefaultChain(m) => (false, false, false, m.as_deref()),
        _ => (false, false, false, None),
    };

    let primary_external_tier: Option<(FallbackTier, String, String, String)> = match &route {
        ProviderModelRoute::Pi(spec) => Some(build_pi_cli_tier(spec)),
        ProviderModelRoute::Agy(spec) => Some(build_agy_cli_tier(spec)),
        ProviderModelRoute::ClaudeCli(spec) => Some(build_claude_cli_tier(spec)),
        ProviderModelRoute::GeminiHttp(spec) => {
            Some(build_gemini_http_tier(secrets_path.clone(), spec))
        }
        ProviderModelRoute::AnthropicHttp(spec) => {
            Some(build_anthropic_http_tier(secrets_path.clone(), spec))
        }
        ProviderModelRoute::SystemOneFallback => {
            // When Decisions API / Jev escalates a multi-intent or ambiguous message, prefer the
            // healthiest fast non-Codex generative tier (`pi` Hydrogen -> `agy` Hydrogen ->
            // `claude-cli/sonnet`) before falling back to Codex.
            let pi_exhausted =
                crate::providers::get_provider_quota_exhausted("google-ai-ultra-external").is_some();
            let agy_exhausted =
                crate::providers::get_provider_quota_exhausted("google-ai-ultra").is_some();
            let claude_exhausted =
                crate::providers::get_provider_quota_exhausted("anthropic-claude").is_some();
            if !pi_exhausted && PiCliModel::new("pi/google-ai-ultra/gemini-4-hydrogen").is_ok() {
                Some(build_pi_cli_tier("pi/google-ai-ultra/gemini-4-hydrogen"))
            } else if !agy_exhausted && AgyCliModel::new("agy/gemini-4-hydrogen-medium").is_ok() {
                Some(build_agy_cli_tier("agy/gemini-4-hydrogen-medium"))
            } else if !guarded
                && !claude_exhausted
                && ClaudeCliModel::new("claude-cli/sonnet").is_ok()
            {
                Some(build_claude_cli_tier("claude-cli/sonnet"))
            } else if AgyCliModel::new("agy/gemini-4-hydrogen-medium").is_ok() {
                Some(build_agy_cli_tier("agy/gemini-4-hydrogen-medium"))
            } else if !guarded && ClaudeCliModel::new("claude-cli/sonnet").is_ok() {
                Some(build_claude_cli_tier("claude-cli/sonnet"))
            } else {
                None
            }
        }
        _ => None,
    };

    let primary_is_lightweight = match &route {
        ProviderModelRoute::SystemOneFallback => true,
        ProviderModelRoute::Pi(s)
        | ProviderModelRoute::Agy(s)
        | ProviderModelRoute::ClaudeCli(s)
        | ProviderModelRoute::GeminiHttp(s)
        | ProviderModelRoute::AnthropicHttp(s)
        | ProviderModelRoute::Codex(s)
        | ProviderModelRoute::OpenAiApiKey(s) => is_lightweight_model_spec(s),
        ProviderModelRoute::DefaultChain(Some(s)) => is_lightweight_model_spec(s),
        _ => false,
    };
    let primary_pool_label: Option<&'static str> = match &route {
        ProviderModelRoute::Pi(s)
        | ProviderModelRoute::Agy(s)
        | ProviderModelRoute::ClaudeCli(s)
        | ProviderModelRoute::GeminiHttp(s)
        | ProviderModelRoute::AnthropicHttp(s) => crate::providers::pool_for_model_spec(s),
        ProviderModelRoute::SystemOneFallback => primary_external_tier
            .as_ref()
            .and_then(|(_, _, m, _)| crate::providers::pool_for_model_spec(m)),
        ProviderModelRoute::Codex(_) => Some("openai-codex"),
        ProviderModelRoute::OpenAiApiKey(_) => Some("openai-api"),
        _ => None,
    };
    let cross_provider_fallbacks = if primary_external_tier.is_some() {
        build_cross_provider_fallback_tiers(primary_pool_label, primary_is_lightweight)
    } else {
        Vec::new()
    };

    let codex_override = read_setting("CODEX_AUTH_FILE", secrets_path.as_deref());
    let codex_auth_path = resolve_codex_auth_path(codex_override.as_deref());
    let has_codex_auth = codex_auth_path.as_deref().is_some_and(Path::is_file);
    let has_api_key = read_setting("OPENAI_API_KEY", secrets_path.as_deref()).is_some();
    let has_explicit_local = prefer_local_override
        || read_setting("ANVIL_LOCAL_LLM_MODEL", secrets_path.as_deref()).is_some()
        || read_setting("ANVIL_LOCAL_LLM_URL", secrets_path.as_deref()).is_some();

    if primary_external_tier.is_none() && !has_codex_auth && !has_api_key && !has_explicit_local {
        return Err(CategorizerError::NotConfigured(
            "Set OPENAI_API_KEY / GEMINI_API_KEY / ANTHROPIC_API_KEY (in ~/.config/anvil-agents/secrets.env or env), sign in with Codex / Pi / Antigravity / Claude CLI, or configure ANVIL_LOCAL_LLM_MODEL to enable real LLM inference".to_string(),
        ));
    }

    let primary_pref = read_setting("ANVIL_PRIMARY_AUTH", secrets_path.as_deref())
        .map(|s| s.to_ascii_lowercase());
    let prefer_api_key_primary = if force_api_key {
        true
    } else if force_codex {
        false
    } else {
        match primary_pref.as_deref() {
            Some("api_key" | "apikey" | "openai") => true,
            Some("oauth" | "codex") => false,
            _ => !has_codex_auth && has_api_key,
        }
    };

    let oauth_tier = codex_auth_path
        .clone()
        .filter(|p| p.is_file())
        .map(|path| build_codex_oauth_tier(path, secrets_path.clone(), openai_override));

    let api_key_tier = if has_api_key || secrets_exists {
        Some(build_openai_api_key_tier(
            secrets_path.clone(),
            openai_override,
        ))
    } else {
        None
    };

    let local_tier = if has_explicit_local || secrets_exists {
        Some(build_local_llm_tier(
            secrets_path.clone(),
            if prefer_local_override {
                openai_override
            } else {
                None
            },
        ))
    } else {
        None
    };

    let mut tiers: Vec<(FallbackTier, String, String, String)> = Vec::new();
    if let Some(ext) = primary_external_tier {
        tiers.push(ext);
    }
    // Insert healthy cross-provider subscription fallback tiers (`agy` Gemini, `claude-cli`,
    // `agy` 3P Claude) BEFORE Codex OAuth so an exhausted `pi` or `agy` pool seamlessly fails over
    // onto abundant non-Codex subscription pools without burning Codex!
    tiers.extend(cross_provider_fallbacks);
    if prefer_local_override {
        if let Some(t) = local_tier {
            tiers.push(t);
        }
        if let Some(t) = oauth_tier {
            tiers.push(t);
        }
        if let Some(t) = api_key_tier {
            tiers.push(t);
        }
    } else if prefer_api_key_primary {
        if let Some(t) = api_key_tier {
            tiers.push(t);
        }
        if let Some(t) = oauth_tier {
            tiers.push(t);
        }
        if let Some(t) = local_tier {
            tiers.push(t);
        }
    } else {
        if let Some(t) = oauth_tier {
            tiers.push(t);
        }
        if let Some(t) = api_key_tier {
            tiers.push(t);
        }
        if let Some(t) = local_tier {
            tiers.push(t);
        }
    }

    if guarded {
        // Inspect the fully expanded chain, including AGY third-party and PI aliases.
        tiers.retain(allowed_control_tier);
    }
    if tiers.is_empty() {
        return Err(CategorizerError::NotConfigured(
            "No usable LLM provider tiers configured".to_string(),
        ));
    }

    let primary_provider = tiers[0].1.clone();
    let primary_model = tiers[0].2.clone();
    let primary_auth = tiers[0].3.clone();
    let fallback_tiers: Vec<String> = tiers
        .iter()
        .skip(1)
        .map(|(tier, _, model_label, _)| format!("{}:{model_label}", tier.label))
        .collect();

    let raw_tiers: Vec<FallbackTier> = tiers.into_iter().map(|(t, _, _, _)| t).collect();
    let model = FallbackModel::new(raw_tiers)?;
    let status = LlmProviderStatus {
        configured: true,
        provider: primary_provider,
        model: primary_model,
        auth_source: primary_auth,
        fallback_tiers,
        error: None,
    };
    Ok((model, status))
}

fn allowed_control_tier((tier, pool, model, _): &(FallbackTier, String, String, String)) -> bool {
    use anvil_projects::model_routing::is_claude;
    !is_claude(&tier.label) && !is_claude(pool) && !is_claude(model)
}

fn build_pi_cli_tier(spec: &str) -> (FallbackTier, String, String, String) {
    let spec_owned = spec.trim().to_string();
    let display = if spec_owned.starts_with("pi/") {
        spec_owned.clone()
    } else {
        format!("pi/{spec_owned}")
    };
    let spec_c = spec_owned.clone();
    let reloadable = Arc::new(ReloadableModel::new(display.clone(), None, move || {
        let inner = PiCliModel::new(&spec_c)?;
        Ok(Arc::new(inner) as Arc<dyn Model>)
    }));
    let mut tier = FallbackTier::new("pi-cli", reloadable);
    if let Some(watch_path) = crate::providers::credential_watch_path_for_pool("google-ai-ultra-external") {
        tier = tier.with_watch_path(watch_path);
    }
    (
        tier,
        "google-ai-ultra-external".to_string(),
        display,
        "~/.pi/agent/auth.json".to_string(),
    )
}

fn build_agy_cli_tier(spec: &str) -> (FallbackTier, String, String, String) {
    let spec_owned = spec.trim().to_string();
    let display = if spec_owned.starts_with("agy/") {
        spec_owned.clone()
    } else {
        format!("agy/{spec_owned}")
    };
    let provider_label = quota_pool_for_model_spec(&display).unwrap_or("google-ai-ultra");
    let spec_c = spec_owned.clone();
    let reloadable = Arc::new(ReloadableModel::new(display.clone(), None, move || {
        let inner = AgyCliModel::new(&spec_c)?;
        Ok(Arc::new(inner) as Arc<dyn Model>)
    }));
    let tier = FallbackTier::new("agy-cli", reloadable);
    (
        tier,
        provider_label.to_string(),
        display,
        "agy CLI".to_string(),
    )
}

fn build_claude_cli_tier(spec: &str) -> (FallbackTier, String, String, String) {
    let spec_owned = spec.trim().to_string();
    let display = if spec_owned.starts_with("claude-cli/") {
        spec_owned.clone()
    } else if let Some(rest) = spec_owned.strip_prefix("claude/") {
        format!("claude-cli/{}", rest.trim())
    } else {
        format!("claude-cli/{spec_owned}")
    };
    let spec_c = spec_owned.clone();
    let reloadable = Arc::new(ReloadableModel::new(display.clone(), None, move || {
        let inner = ClaudeCliModel::new(&spec_c)?;
        Ok(Arc::new(inner) as Arc<dyn Model>)
    }));
    let mut tier = FallbackTier::new("claude-cli", reloadable);
    if let Some(watch_path) = crate::providers::credential_watch_path_for_pool("anthropic-claude") {
        tier = tier.with_watch_path(watch_path);
    }
    (
        tier,
        "anthropic-claude".to_string(),
        display,
        "~/.claude/.credentials.json".to_string(),
    )
}

/// Build ordered cross-provider subscription fallback tiers so any exhausted control-plane
/// provider (`pi`, `agy`, `claude-cli`) fails over smoothly onto healthy signed-in subscription
/// pools BEFORE falling back to Codex OAuth / API keys.
fn build_cross_provider_fallback_tiers(
    exclude_pool: Option<&str>,
    lightweight: bool,
) -> Vec<(FallbackTier, String, String, String)> {
    let home = std::env::var("HOME").ok().map(PathBuf::from);
    let has_agy = crate::providers::resolve_cli_binary("ANVIL_AGY_BIN", "agy").is_some();
    let has_claude = crate::providers::resolve_cli_binary("ANVIL_CLAUDE_BIN", "claude").is_some()
        && home
            .as_ref()
            .is_some_and(|h| h.join(".claude/.credentials.json").is_file());
    let has_pi = crate::providers::resolve_cli_binary("ANVIL_PI_BIN", "pi").is_some()
        && home
            .as_ref()
            .is_some_and(|h| h.join(".pi/agent/auth.json").is_file());

    let mut candidates: Vec<(&'static str, bool, (FallbackTier, String, String, String))> =
        Vec::new();

    if has_agy && exclude_pool != Some("google-ai-ultra") {
        let model = if lightweight {
            "agy/gemini-4-hydrogen-medium"
        } else {
            "agy/gemini-4-neon-xhigh"
        };
        let exhausted = crate::providers::get_provider_quota_exhausted("google-ai-ultra").is_some();
        candidates.push(("google-ai-ultra", exhausted, build_agy_cli_tier(model)));
    }
    if has_claude && exclude_pool != Some("anthropic-claude") {
        let model = if lightweight {
            "claude-cli/sonnet"
        } else {
            "claude-cli/opus"
        };
        let exhausted = crate::providers::get_provider_quota_exhausted("anthropic-claude").is_some();
        candidates.push(("anthropic-claude", exhausted, build_claude_cli_tier(model)));
    }
    if has_agy && exclude_pool != Some("antigravity-3p") {
        let model = if lightweight {
            "agy/claude-sonnet-5-5-low"
        } else {
            "agy/claude-opus-5-5-high"
        };
        let exhausted = crate::providers::get_provider_quota_exhausted("antigravity-3p").is_some();
        candidates.push(("antigravity-3p", exhausted, build_agy_cli_tier(model)));
    }
    if has_pi && exclude_pool != Some("google-ai-ultra-external") {
        let model = if lightweight {
            "pi/google-ai-ultra/gemini-4-hydrogen"
        } else {
            "pi/google-ai-ultra/gemini-4-neon"
        };
        let exhausted =
            crate::providers::get_provider_quota_exhausted("google-ai-ultra-external").is_some();
        candidates.push(("google-ai-ultra-external", exhausted, build_pi_cli_tier(model)));
    }

    // Prefer non-exhausted pools first while preserving intelligence/provider order within each group.
    candidates.sort_by_key(|(_, exhausted, _)| *exhausted);
    candidates.into_iter().map(|(_, _, tier)| tier).collect()
}

fn build_gemini_http_tier(
    secrets_path: Option<PathBuf>,
    spec: &str,
) -> (FallbackTier, String, String, String) {
    let spec_owned = spec.trim().to_string();
    let display = if spec_owned.starts_with("gemini/") {
        spec_owned.clone()
    } else {
        format!("gemini/{spec_owned}")
    };
    let spec_c = spec_owned.clone();
    let secrets_c = secrets_path.clone();
    let reloadable = Arc::new(ReloadableModel::new(
        display.clone(),
        secrets_path.clone(),
        move || {
            let api_key = read_setting("GEMINI_API_KEY", secrets_c.as_deref())
                .or_else(|| read_setting("GOOGLE_API_KEY", secrets_c.as_deref()))
                .ok_or_else(|| {
                    HarnessError::Model(
                        "GEMINI_API_KEY not configured (add to ~/.config/anvil-agents/secrets.env)"
                            .into(),
                    )
                })?;
            let inner = GeminiHttpModel::new(api_key, &spec_c)?;
            Ok(Arc::new(inner) as Arc<dyn Model>)
        },
    ));
    let mut tier = FallbackTier::new("gemini-api", reloadable);
    if let Some(ref sp) = secrets_path {
        tier = tier.with_watch_path(sp);
    }
    (
        tier,
        "google-gemini-api".to_string(),
        display,
        "GEMINI_API_KEY".to_string(),
    )
}

fn build_anthropic_http_tier(
    secrets_path: Option<PathBuf>,
    spec: &str,
) -> (FallbackTier, String, String, String) {
    let spec_owned = spec.trim().to_string();
    let display = if spec_owned.starts_with("anthropic/") {
        spec_owned.clone()
    } else {
        format!("anthropic/{spec_owned}")
    };
    let spec_c = spec_owned.clone();
    let secrets_c = secrets_path.clone();
    let reloadable = Arc::new(ReloadableModel::new(
        display.clone(),
        secrets_path.clone(),
        move || {
            let api_key = read_setting("ANTHROPIC_API_KEY", secrets_c.as_deref()).ok_or_else(
                || {
                    HarnessError::Model(
                        "ANTHROPIC_API_KEY not configured (add to ~/.config/anvil-agents/secrets.env)"
                            .into(),
                    )
                },
            )?;
            let inner = AnthropicHttpModel::new(api_key, &spec_c)?;
            Ok(Arc::new(inner) as Arc<dyn Model>)
        },
    ));
    let mut tier = FallbackTier::new("anthropic-api", reloadable);
    if let Some(ref sp) = secrets_path {
        tier = tier.with_watch_path(sp);
    }
    (
        tier,
        "anthropic-api".to_string(),
        display,
        "ANTHROPIC_API_KEY".to_string(),
    )
}

fn build_codex_oauth_tier(
    auth_path: PathBuf,
    secrets_path: Option<PathBuf>,
    model_override: Option<&str>,
) -> (FallbackTier, String, String, String) {
    let model_name = model_override
        .map(str::to_string)
        .or_else(|| read_setting("HARNESS_OAUTH_MODEL", secrets_path.as_deref()))
        .or_else(|| read_setting("OPENAI_MODEL", secrets_path.as_deref()))
        .or_else(|| auth_path.parent().and_then(read_codex_config_model))
        .unwrap_or_else(|| DEFAULT_CODEX_OAUTH_MODEL.to_string());

    let auth_path_c = auth_path.clone();
    let secrets_c = secrets_path;
    let model_c = model_name.clone();
    let reloadable = Arc::new(ReloadableModel::new(
        model_name.clone(),
        Some(auth_path.clone()),
        move || {
            if !auth_path_c.is_file() {
                return Err(HarnessError::Model(format!(
                    "Codex OAuth file '{}' not configured",
                    auth_path_c.display()
                )));
            }
            let ep = read_setting("CODEX_RESPONSES_URL", secrets_c.as_deref());
            let inner = CachingOpenAiResponsesModel::from_oauth_file(
                &auth_path_c,
                &model_c,
                ep,
                Some(format!("anvil:codex:{model_c}")),
            )?;
            Ok(Arc::new(inner) as Arc<dyn Model>)
        },
    ));

    let tier = FallbackTier::new("codex-oauth", reloadable).with_watch_path(&auth_path);
    (
        tier,
        "codex-oauth-responses".to_string(),
        model_name,
        auth_path.display().to_string(),
    )
}

fn build_openai_api_key_tier(
    secrets_path: Option<PathBuf>,
    model_override: Option<&str>,
) -> (FallbackTier, String, String, String) {
    let initial_model = model_override
        .map(str::to_string)
        .or_else(|| read_setting("OPENAI_FALLBACK_MODEL", secrets_path.as_deref()))
        .or_else(|| read_setting("OPENAI_MODEL", secrets_path.as_deref()))
        .unwrap_or_else(|| DEFAULT_MODEL.to_string());

    let override_owned = model_override.map(str::to_string);
    let secrets_c = secrets_path.clone();
    let reloadable = Arc::new(ReloadableModel::new(
        initial_model.clone(),
        secrets_path.clone(),
        move || {
            let Some(api_key) = read_setting("OPENAI_API_KEY", secrets_c.as_deref()) else {
                return Err(HarnessError::Model(
                    "OPENAI_API_KEY not configured (paste into ~/.config/anvil-agents/secrets.env)"
                        .into(),
                ));
            };
            let model_name = override_owned
                .clone()
                .or_else(|| read_setting("OPENAI_FALLBACK_MODEL", secrets_c.as_deref()))
                .or_else(|| read_setting("OPENAI_MODEL", secrets_c.as_deref()))
                .unwrap_or_else(|| DEFAULT_MODEL.to_string());
            let ep = read_setting("OPENAI_RESPONSES_URL", secrets_c.as_deref());
            let inner = CachingOpenAiResponsesModel::from_api_key(
                api_key,
                &model_name,
                ep,
                Some(format!("anvil:openai:{model_name}")),
            )?;
            Ok(Arc::new(inner) as Arc<dyn Model>)
        },
    ));

    let mut tier = FallbackTier::new("openai-api-key", reloadable);
    if let Some(ref sp) = secrets_path {
        tier = tier.with_watch_path(sp);
    }
    let auth_src = if secrets_path
        .as_deref()
        .and_then(|p| parse_env_file_value(p, "OPENAI_API_KEY"))
        .is_some()
    {
        secrets_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "OPENAI_API_KEY".to_string())
    } else {
        "OPENAI_API_KEY".to_string()
    };
    (tier, "openai-responses".to_string(), initial_model, auth_src)
}

fn build_local_llm_tier(
    secrets_path: Option<PathBuf>,
    model_override: Option<&str>,
) -> (FallbackTier, String, String, String) {
    let configured_model = model_override
        .map(str::to_string)
        .or_else(|| read_setting("ANVIL_LOCAL_LLM_MODEL", secrets_path.as_deref()))
        .unwrap_or_else(|| "ollama-auto".to_string());
    let override_owned = model_override.map(str::to_string);
    let secrets_c = secrets_path.clone();
    let reloadable = Arc::new(ReloadableModel::new(
        configured_model.clone(),
        secrets_path.clone(),
        move || {
            let endpoint = read_setting("ANVIL_LOCAL_LLM_URL", secrets_c.as_deref())
                .unwrap_or_else(|| DEFAULT_LOCAL_CHAT_COMPLETIONS_URL.to_string());
            let model_name = match override_owned
                .clone()
                .or_else(|| read_setting("ANVIL_LOCAL_LLM_MODEL", secrets_c.as_deref()))
            {
                Some(m) => m,
                None => discover_local_ollama_model(&endpoint).ok_or_else(|| {
                    HarnessError::Model(
                        "local LLM fallback not configured (start Ollama or set ANVIL_LOCAL_LLM_MODEL in ~/.config/anvil-agents/secrets.env)".into(),
                    )
                })?,
            };
            let mut builder = OpenAiChatCompletionsModel::builder(endpoint, model_name)
                .timeout(Duration::from_secs(90));
            if let Some(key) = read_setting("ANVIL_LOCAL_LLM_API_KEY", secrets_c.as_deref()) {
                builder = builder.api_key(key);
            }
            let inner = builder.build()?;
            Ok(Arc::new(inner) as Arc<dyn Model>)
        },
    ));

    let mut tier = FallbackTier::new("local-llm", reloadable);
    if let Some(ref sp) = secrets_path {
        tier = tier.with_watch_path(sp);
    }
    (
        tier,
        "local-openai-compat".to_string(),
        configured_model,
        "local-llm".to_string(),
    )
}

/// Best-effort fast probe for a running local Ollama instance (`/api/tags`) when
/// `ANVIL_LOCAL_LLM_MODEL` wasn't set explicitly. Uses a strict 300ms connect timeout so
/// unreachable localhost never stalls failover.
fn discover_local_ollama_model(chat_endpoint: &str) -> Option<String> {
    let base = chat_endpoint
        .strip_suffix("/v1/chat/completions")
        .or_else(|| chat_endpoint.strip_suffix("/v1/responses"))
        .unwrap_or("http://127.0.0.1:11434");
    let host_port = base
        .strip_prefix("http://")
        .unwrap_or(base)
        .split('/')
        .next()?;
    use std::net::ToSocketAddrs;
    let mut stream = host_port
        .to_socket_addrs()
        .ok()?
        .find_map(|addr| std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(250)).ok())?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(300)));
    use std::io::{Read, Write};
    let req = format!(
        "GET /api/tags HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).ok()?;
    let mut buf = Vec::new();
    let _ = stream.take(64 * 1024).read_to_end(&mut buf);
    let raw = String::from_utf8_lossy(&buf);
    let (_, body) = raw.split_once("\r\n\r\n")?;
    let parsed: Value = serde_json::from_str(body.trim()).ok()?;
    parsed
        .get("models")
        .and_then(Value::as_array)?
        .first()?
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn read_codex_config_model(codex_dir: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(codex_dir.join("config.toml")).ok()?;
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("model") {
            let rest = rest.trim_start();
            if let Some(rhs) = rest.strip_prefix('=') {
                let val = rhs.trim().trim_matches('"').trim_matches('\'').trim();
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wi71_system_ops_pm_and_fallback_tiers_respect_live_policy() {
        let routing = anvil_projects::model_routing::ModelRoutingPolicy::default();
        let fallback =
            FallbackModel::new(vec![build_claude_cli_tier("claude-cli/opus").0]).unwrap();
        let reg = BuildingModelRegistry::new(fallback, "claude-cli/opus")
            .with_model_routing(routing.clone());
        reg.set_override(SLOT_SYSTEM_OPS, Some("agy/claude-sonnet-5-5-high"));
        assert_eq!(
            reg.resolve_model_for_slot(SLOT_SYSTEM_OPS).tier_statuses()[0].model_name,
            "agy/claude-sonnet-5-5-high"
        );
        routing.observe(Some(&anvil_tools::ComposableContext::new(
            anvil_projects::model_routing::POLICY_ID,
            "UI",
            anvil_tools::ContextKind::Guardrail,
            "UI only",
        )));
        for slot in [
            SLOT_SYSTEM_OPS,
            SLOT_PROJECT_MANAGER,
            "project_manager:docs",
        ] {
            for name in [
                "claude-cli/opus",
                "agy/claude-sonnet-5-5-high",
                "pi/anthropic/claude-opus",
            ] {
                reg.set_override(slot, Some(name));
                let chain = reg.resolve_model_for_slot(slot);
                assert_eq!(reg.effective_model_name(slot), SAFE_CONTROL_MODEL);
                let tiers = chain.tier_statuses();
                assert_eq!(tiers[0].label, "agy-cli");
                assert_eq!(tiers[0].model_name, "agy/gemini-4-neon-xhigh");
                assert!(
                    tiers
                        .iter()
                        .all(|t| !anvil_projects::model_routing::is_claude(&t.model_name))
                );
            }
        }
        // Ensure fallback coverage even on offline hosts with no Claude/AGY CLI.
        let mut tiers = vec![
            build_agy_cli_tier(SAFE_CONTROL_MODEL),
            build_claude_cli_tier("opus"),
            build_agy_cli_tier("agy/claude-sonnet-5-5-high"),
            build_pi_cli_tier("pi/anthropic/claude-opus"),
        ];
        tiers.retain(allowed_control_tier);
        assert_eq!(tiers.len(), 1);
        assert_eq!(tiers[0].2, SAFE_CONTROL_MODEL);
        routing.observe(None);
        assert_eq!(
            reg.effective_model_name(SLOT_SYSTEM_OPS),
            "pi/anthropic/claude-opus"
        );
    }

    #[test]
    fn parse_env_file_value_handles_comments_quotes_exports_and_blank_keys() {
        let dir = std::env::temp_dir().join(format!(
            "anvil-secrets-parse-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("secrets.env");
        std::fs::write(
            &f,
            "# comment\n\
             OPENAI_API_KEY=\n\
             export OPENAI_FALLBACK_MODEL=\"gpt-5.4-mini\"\n\
             ANVIL_LOCAL_LLM_MODEL='qwen2.5-coder:7b'\n\
             ANVIL_PRIMARY_AUTH=oauth # inline comment\n",
        )
        .unwrap();

        assert_eq!(parse_env_file_value(&f, "OPENAI_API_KEY"), None);
        assert_eq!(
            parse_env_file_value(&f, "OPENAI_FALLBACK_MODEL").as_deref(),
            Some("gpt-5.4-mini")
        );
        assert_eq!(
            parse_env_file_value(&f, "ANVIL_LOCAL_LLM_MODEL").as_deref(),
            Some("qwen2.5-coder:7b")
        );
        assert_eq!(
            parse_env_file_value(&f, "ANVIL_PRIMARY_AUTH").as_deref(),
            Some("oauth")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn building_model_registry_normalizes_slots_and_resolves_project_manager_fallback() {
        assert_eq!(
            normalize_building_model_slot("machine_categorizer").as_deref(),
            Some(SLOT_CATEGORIZER)
        );
        assert_eq!(
            normalize_building_model_slot("outbound_bus").as_deref(),
            Some(SLOT_OUTBOUND_COMPOSER)
        );
        assert_eq!(
            normalize_building_model_slot("lane_ops_ai").as_deref(),
            Some(SLOT_SYSTEM_OPS)
        );
        assert_eq!(
            normalize_building_model_slot("pm:hazy-trade").as_deref(),
            Some("project_manager:hazy-trade")
        );

        struct DummyModel;
        #[async_trait]
        impl Model for DummyModel {
            fn name(&self) -> &str {
                "gpt-6.2-sol"
            }
            async fn complete(
                &self,
                _request: ModelRequest,
                _ctx: &RunContext,
            ) -> harness::prelude::Result<ModelResponse> {
                Ok(ModelResponse::text("ok"))
            }
        }
        let dummy_tier = FallbackTier::new("mock", Arc::new(DummyModel));
        let fallback = FallbackModel::new(vec![dummy_tier]).unwrap();
        let reg = BuildingModelRegistry::new(fallback, "gpt-6.2-sol");

        assert_eq!(reg.effective_model_name(SLOT_CATEGORIZER), "gpt-6.2-sol");
        reg.set_override(SLOT_CATEGORIZER, Some("gpt-5.4-mini"));
        assert_eq!(reg.effective_model_name(SLOT_CATEGORIZER), "gpt-5.4-mini");

        reg.set_override(SLOT_PROJECT_MANAGER, Some("gpt-5.4"));
        assert_eq!(
            reg.effective_model_name(&project_manager_slot("hazy-trade")),
            "gpt-5.4"
        );
        reg.set_override(&project_manager_slot("hazy-trade"), Some("o3"));
        assert_eq!(
            reg.effective_model_name(&project_manager_slot("hazy-trade")),
            "o3"
        );
        assert_eq!(
            reg.effective_model_name(&project_manager_slot("scout")),
            "gpt-5.4"
        );

        reg.set_override(&project_manager_slot("hazy-trade"), None);
        assert_eq!(
            reg.effective_model_name(&project_manager_slot("hazy-trade")),
            "gpt-5.4"
        );
        reg.set_override(SLOT_CATEGORIZER, Some(""));
        assert_eq!(reg.effective_model_name(SLOT_CATEGORIZER), "gpt-6.2-sol");
    }

    #[test]
    fn lightweight_model_classifier_distinguishes_router_from_frontier_models() {
        assert!(is_lightweight_model_spec("pi/google-ai-ultra/gemini-4-hydrogen"));
        assert!(is_lightweight_model_spec("agy/gemini-4-hydrogen-medium"));
        assert!(is_lightweight_model_spec("agy/claude-sonnet-5-5-low"));
        assert!(is_lightweight_model_spec("claude-cli/haiku"));
        assert!(is_lightweight_model_spec("decisions/gemini-decision-2"));
        assert!(is_lightweight_model_spec("jev/jev-latest"));
        // FrontierHigh/Xhigh models must NEVER classify as lightweight.
        assert!(!is_lightweight_model_spec("claude-cli/sonnet"));
        assert!(!is_lightweight_model_spec("pi/google-ai-ultra/gemini-4-neon"));
        assert!(!is_lightweight_model_spec("pi/google-ai-ultra/gemini-4-neon:xhigh"));
        assert!(!is_lightweight_model_spec("agy/gemini-4-neon-xhigh"));
        assert!(!is_lightweight_model_spec("agy/claude-opus-5-6-high"));
        assert!(!is_lightweight_model_spec("agy/claude-opus-5-5-high"));
        assert!(!is_lightweight_model_spec("claude-cli/opus"));
    }

    #[test]
    fn wi59_classify_model_override_handles_claude_alias_and_rejects_empty_prefix_tails() {
        // `claude/<model>` must route to ClaudeCli just like `claude-cli/<model>` (never Codex).
        assert_eq!(
            classify_model_override(Some("claude/opus")),
            ProviderModelRoute::ClaudeCli("claude/opus".into())
        );
        assert_eq!(
            classify_model_override(Some("claude-cli/sonnet")),
            ProviderModelRoute::ClaudeCli("claude-cli/sonnet".into())
        );

        // Empty-tail explicit provider prefixes must return `Invalid` and fail fast instead of
        // falling through to `DefaultChain` and sending literal `"codex/"` as a model ID.
        for bad in [
            "codex/",
            "codex/   ",
            "openai/",
            "local/",
            "ollama/",
            "agy/",
            "pi/",
            "google-ai-ultra/",
            "claude/",
            "claude-cli/",
            "gemini/",
            "anthropic/",
        ] {
            assert!(
                matches!(classify_model_override(Some(bad)), ProviderModelRoute::Invalid(_)),
                "expected Invalid route for malformed spec `{bad}`"
            );
            assert!(
                build_direct_single_provider_model(bad).is_err(),
                "build_direct_single_provider_model must reject `{bad}`"
            );
            assert!(
                build_live_openai_model_with_override(Some(bad)).is_err(),
                "build_live_openai_model_with_override must reject `{bad}`"
            );
        }
    }

    #[test]
    fn wi59_discover_local_ollama_model_resolves_localhost_hostname() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 512];
                let _ = stream.read(&mut buf);
                let body = r#"{"models":[{"name":"qwen2.5-coder:7b"}]}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let endpoint = format!("http://localhost:{port}/v1/chat/completions");
        let found = discover_local_ollama_model(&endpoint);
        let _ = handle.join();
        assert_eq!(found.as_deref(), Some("qwen2.5-coder:7b"));
    }
}
