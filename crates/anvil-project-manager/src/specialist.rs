//! Lightweight, low-pollution `harness-core` runner for Floor / Specialist [`AgentProfile`]s.
//!
//! Each specialist agent has ONE specific job, strictly scoped skills and tools, zero host
//! `AGENTS.md` / global-skill pollution, and hub-and-spoke reporting: it returns a structured
//! [`SpecialistAgentReport`] back to the Project Manager so the PM decides whether to steer,
//! follow up with Codex/Claude, update KB, or settle a lease.

use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anvil_categorizer::{
    CategorizerEvent, ExhaustionSeverity, format_archive_search_hits,
    get_provider_quota_exhausted, pool_for_harness_and_model, search_past_chats_tool_spec,
};
use anvil_messages::HistoryStore;
use anvil_projects::{
    AgentProfile, HarnessKind, LeaseAccess, ProjectId, ProjectRegistry, ProposedWorkItem,
    ScheduleKind, ScheduleTarget, SpecialistAgentReport, SpecialistCommandOutcome, WorkerId,
    WorkspaceBinding, default_specialist_model_for_harness,
};
use anvil_workers::{
    EphemeralHarnessRunSpec, WorkerRegistry, render_composed_skills_markdown, resolve_skill_sources,
};
use async_trait::async_trait;
use harness::openai::response_model;
use harness::prelude::*;
use serde_json::{Value, json};
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::process_context::{
    resolve_and_render_process_contexts_with_history, run_readonly_pm_consult,
};

/// Canonical Floor Specialist Agent system prompt template (used identically at runtime in
/// [`run_specialist_agent`] and exposed verbatim in the UI context transparency inspector).
pub const SPECIALIST_BASE_SYSTEM_PROMPT_TEMPLATE: &str = "\
You are a focused Floor Specialist Agent inside Anvil Agents.
- Profile ID: `{profile_id}`
- Name: {name}
- Job: {description}
- Workspace Access: `{access}` (do NOT attempt to edit files directly; report structured findings or propose follow-up work packets to the Project Manager)
- Context Policy: `{context_policy}` (isolated context — rely strictly on your instructions, composed skills, and tool evidence)

## Your Job Instructions
{job_instructions}

## Output Protocol (Hub-and-Spoke to Project Manager)
1. Inspect only what your job requires using your narrow tools (do not waste turns).
2. If your job calls for spinning up a builder harness (e.g. `agy` with `skills=[\"grill-me\"]` and `access=\"read_only\"`) or queueing concrete follow-up work for the Project Manager, call `propose_work_item(...)` — this sends a structured work packet into the Project Manager's internal input port so the PM can enqueue & dispatch it.
3. **Self-Improving Schedule Awareness (`tune_schedule`):** If you were woken by a Global Scheduler interval and `tune_schedule` is available in your tools, pay attention to your own calling cadence (`interval_secs`, `fire_count`, `consecutive_noops`). If you notice you are being pinged too aggressively while a builder is still actively working or nothing meaningful has changed yet, proactively call `tune_schedule(action=\"update_interval\", interval_secs=<sensible calmer interval>, reason=...)` to improve your own cadence before finishing!
4. When done, ALWAYS call `submit_report` with:
   - `outcome`: `\"noop\"` (nothing actionable for the Project Manager right now — e.g. a prerequisite `read_write` builder is still actively running or nothing changed; stays silent on the Shared Agent Hall WITHOUT sending a Courier or spamming the PM — do NOT call `propose_work_item` when returning `noop`), `\"pass\"` (all job criteria verified clean), `\"findings\"` (concrete missed items, rule violations, failed checks, or ready follow-up work proposed for the PM), or `\"escalate\"` (genuine ambiguity requiring user input).
   - `summary`: crisp 1-3 sentence summary.
   - `findings`: concrete bullet strings (exact file paths, rule names, or command errors; empty if `pass`).
   - `suggested_next_step`: concise recommendation for the Project Manager (which builder to launch/steer, or confirm safe to settle).";

/// Canonical web & browser research evidence rules appended whenever a specialist has web or
/// browser tools enabled.
pub const SPECIALIST_WEB_RESEARCH_RULES: &str = "\
## Web & Browser Research Evidence Rules
- **Top-Down Prioritization:** Work top-down by impact & scale — prioritize authoritative bulk registries, official open-data catalogs, and highest-impact top-tier entities before drilling down into regional/mid-tier and city-level long-tail sources.
- **Avoid Redundant Research:** Check existing project KB/stack context or workspace docs first (when repo tools are available) so each pass discovers net-new verified sources, advances the next tier, or resolves concrete open gaps instead of repeating already-documented findings.
- Always cite exact primary URLs, fetch dates, and verified licensing/access terms directly from fetched/viewed pages.
- Explicitly separate verified facts from unverified claims or gaps — never fabricate endpoints, coverage counts, or license URLs.";

/// Canonical BrowserOS neo etiquette & safety rules appended whenever live `neo_*` MCP tools are
/// attached to a specialist run.
pub const SPECIALIST_BROWSEROS_RULES: &str = "\
- You have live **BrowserOS neo** real-browser MCP tools (`neo_*`) available whenever plain `web_fetch` is blocked by browser checks, requires JS rendering, or needs interactive exploration of public registries/portals.
- Browser etiquette: call `neo_name_session` early with a short task label, open your own tab (`neo_tabs` action `\"new\"`), prefer `neo_run` or `neo_navigate` + `neo_read`/`neo_snapshot`/`neo_grep`, and leave other users' tabs untouched.
- Safety: NEVER attempt to solve or bypass a CAPTCHA/anti-bot verification gate, and NEVER attempt to access passwords, credentials, or payment methods. If a portal is gated behind a CAPTCHA or login wall, record that blocker honestly in `submit_report` and move on to open sources.";

/// Render the exact base system prompt injected for a specific [`AgentProfile`] directly from
/// [`SPECIALIST_BASE_SYSTEM_PROMPT_TEMPLATE`] (single source of truth; zero drift).
pub fn format_specialist_base_system_prompt(profile: &AgentProfile) -> String {
    let mut rendered = SPECIALIST_BASE_SYSTEM_PROMPT_TEMPLATE
        .replace("{profile_id}", &profile.id)
        .replace("{name}", &profile.name)
        .replace("{description}", &profile.description)
        .replace("{access}", profile.access.as_str())
        .replace("{context_policy}", profile.context_policy.as_str())
        .replace("{job_instructions}", &profile.job_instructions);
    rendered.push('\n');
    rendered
}

/// Live read-only/research BrowserOS neo MCP session attached for the duration of a single
/// Specialist Agent run (dropping `_keepalive` tears down the MCP connection cleanly on return).
pub struct SpecialistBrowserMcpSession {
    pub backend_label: String,
    pub tools: Vec<Arc<dyn Tool>>,
    pub hooks: Vec<Arc<dyn Hook>>,
    pub _keepalive: Arc<dyn std::any::Any + Send + Sync>,
}

/// Pluggable bridge connecting Agent Hall research specialists to local signed-in BrowserOS neo
/// MCP (implemented canonically in `anvil-runtime` reusing `connect_local_browseros_neo()` +
/// `BrowserOsSessionHook`, strictly filtering out sensitive credential/payment/upload tools).
#[async_trait]
pub trait SpecialistBrowserMcpPort: Send + Sync {
    async fn attach_research_browser(
        &self,
        profile_id: &str,
        project_id: &str,
    ) -> std::result::Result<SpecialistBrowserMcpSession, String>;
}

struct ArcHookAdapter(Arc<dyn Hook>);

#[async_trait]
impl Hook for ArcHookAdapter {
    fn name(&self) -> &str {
        self.0.name()
    }

    async fn before_tool(
        &self,
        call: &mut ToolCall,
        ctx: &RunContext,
    ) -> harness::Result<ToolHookAction> {
        self.0.before_tool(call, ctx).await
    }

    async fn after_tool(
        &self,
        call: &ToolCall,
        output: &mut ToolOutput,
        ctx: &RunContext,
    ) -> harness::Result<HookAction> {
        self.0.after_tool(call, output, ctx).await
    }
}

/// Explicit per-call harness override for Specialist execution, capable of overriding an
/// external-harness profile or project tuning back to in-process native execution (`Native`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecialistHarnessOverride {
    Native,
    External(HarnessKind),
}

impl SpecialistHarnessOverride {
    pub fn parse_loose(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if trimmed.eq_ignore_ascii_case("native") || trimmed.eq_ignore_ascii_case("default") {
            return Some(Self::Native);
        }
        HarnessKind::parse_loose(trimmed).map(Self::External)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::External(h) => h.as_str(),
        }
    }
}

/// Runtime dependencies passed to [`run_specialist_agent`] so attached reusable Process Contexts
/// (`"project-stacks"`, `"pm-confer"`, `"schedule-self-tune"`, `"chat-archive"`, ...) can inject
/// live project state / archived chat index and auto-register tools (`ask_project_manager`,
/// `tune_schedule`, `search_past_chats`, ...), and research specialists can drive BrowserOS neo MCP.
#[derive(Clone)]
pub struct SpecialistRuntimeDeps {
    pub(crate) operator_claude_request: bool,
    pub registry: ProjectRegistry,
    pub workers: Option<WorkerRegistry>,
    pub calling_schedule_id: Option<String>,
    pub history: Option<Arc<dyn HistoryStore>>,
    pub active_destination: Option<String>,
    pub browser_mcp: Option<Arc<dyn SpecialistBrowserMcpPort>>,
    /// Optional per-call / per-wake worker harness override (e.g. from PM `invoke_agent`,
    /// `InvokeAgentProfile`, or Quota Strategist pinning an expiring pool — including explicit
    /// `SpecialistHarnessOverride::Native`). Takes highest precedence over per-project tuning
    /// and global profile defaults.
    pub harness_override: Option<SpecialistHarnessOverride>,
    /// Optional per-call / per-wake model slug override paired with `harness_override`.
    pub model_override: Option<String>,
}

impl SpecialistRuntimeDeps {
    pub fn new(registry: ProjectRegistry) -> Self {
        Self {
            registry,
            operator_claude_request: false,
            workers: None,
            calling_schedule_id: None,
            history: None,
            active_destination: None,
            browser_mcp: None,
            harness_override: None,
            model_override: None,
        }
    }

    pub fn with_workers(mut self, workers: Option<WorkerRegistry>) -> Self {
        self.workers = workers;
        self
    }

    pub fn with_calling_schedule_id(mut self, schedule_id: Option<String>) -> Self {
        self.calling_schedule_id = schedule_id;
        self
    }

    pub fn with_history(mut self, history: Option<Arc<dyn HistoryStore>>) -> Self {
        self.history = history;
        self
    }

    pub fn with_active_destination(mut self, destination: Option<String>) -> Self {
        self.active_destination = destination;
        self
    }

    pub fn with_browser_mcp(
        mut self,
        browser_mcp: Option<Arc<dyn SpecialistBrowserMcpPort>>,
    ) -> Self {
        self.browser_mcp = browser_mcp;
        self
    }

    pub fn with_harness_override(
        mut self,
        harness_override: Option<SpecialistHarnessOverride>,
    ) -> Self {
        self.harness_override = harness_override;
        self
    }

    pub fn with_model_override(mut self, model_override: Option<String>) -> Self {
        self.model_override = model_override
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty());
        self
    }
}

const MAX_SPECIALIST_TURNS: usize = 8;
const MAX_SPECIALIST_WEB_TURNS: usize = 12;
const MAX_READ_BYTES: usize = 16_000;
const MAX_CMD_OUTPUT_CHARS: usize = 3_000;
const CMD_TIMEOUT_SECS: u64 = 60;
const WEB_TIMEOUT_SECS: u64 = 20;
const MAX_WEB_BODY_BYTES: usize = 192 * 1024;
const MAX_WEB_RETURN_CHARS: usize = 12_000;
const WEB_USER_AGENT: &str =
    "Mozilla/5.0 (compatible; AnvilAgents-ResearchSpecialist/1.0; +https://github.com/HazyForge/anvil-agents)";

#[derive(Debug, Clone, PartialEq, Eq)]
struct WebSearchHit {
    title: String,
    url: String,
    snippet: String,
}

fn is_forbidden_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_unspecified()
                || v4.is_multicast()
                // Carrier-grade NAT 100.64.0.0/10
                || (v4.octets()[0] == 100 && (v4.octets()[1] & 0b1100_0000) == 64)
        }
        std::net::IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                // Unique local fc00::/7
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                // Link-local fe80::/10
                || (v6.segments()[0] & 0xffc0) == 0xfe80
                || v6.to_ipv4_mapped().is_some_and(|v4| is_forbidden_ip(std::net::IpAddr::V4(v4)))
        }
    }
}

fn validate_public_http_url(raw: &str) -> std::result::Result<reqwest::Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("URL must not be empty".to_string());
    }
    let parsed = reqwest::Url::parse(trimmed).map_err(|e| format!("invalid URL `{trimmed}`: {e}"))?;
    match parsed.scheme() {
        "http" | "https" => {}
        other => {
            return Err(format!(
                "scheme `{other}` is not allowed (only http/https public URLs are permitted)"
            ));
        }
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "URL must include a host".to_string())?;
    let host_lower = host.trim_end_matches('.').to_ascii_lowercase();
    if host_lower.is_empty()
        || host_lower == "localhost"
        || host_lower.ends_with(".localhost")
        || host_lower.ends_with(".local")
        || host_lower.ends_with(".internal")
        || host_lower == "metadata.google.internal"
    {
        return Err(format!(
            "host `{host}` is local/internal and blocked for web_fetch"
        ));
    }
    let bare_host = host_lower
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&host_lower);
    if let Ok(ip) = bare_host.parse::<std::net::IpAddr>()
        && is_forbidden_ip(ip)
    {
        return Err(format!(
            "IP address `{ip}` is private/loopback/link-local and blocked for web_fetch"
        ));
    }
    Ok(parsed)
}

fn build_safe_web_client() -> std::result::Result<reqwest::Client, String> {
    let redirect_policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 5 {
            return attempt.error("too many HTTP redirects (max 5)");
        }
        if let Err(reason) = validate_public_http_url(attempt.url().as_str()) {
            return attempt.error(reason);
        }
        attempt.follow()
    });
    reqwest::Client::builder()
        .timeout(Duration::from_secs(WEB_TIMEOUT_SECS))
        .redirect(redirect_policy)
        .user_agent(WEB_USER_AGENT)
        .build()
        .map_err(|e| format!("failed to build HTTP client: {e}"))
}

fn percent_encode_query(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

fn decode_html_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';')
            && semi <= 12
        {
            let entity = &after[..semi];
            let decoded = match entity {
                "amp" => Some("&".to_string()),
                "lt" => Some("<".to_string()),
                "gt" => Some(">".to_string()),
                "quot" => Some("\"".to_string()),
                "apos" | "#39" | "#x27" | "#X27" => Some("'".to_string()),
                "nbsp" => Some(" ".to_string()),
                "ndash" => Some("–".to_string()),
                "mdash" => Some("—".to_string()),
                "hellip" => Some("…".to_string()),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                        .map(|c| c.to_string())
                }
                _ if entity.starts_with('#') => entity[1..]
                    .parse::<u32>()
                    .ok()
                    .and_then(char::from_u32)
                    .map(|c| c.to_string()),
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push_str(&ch);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn strip_html_tag_blocks(input: &str, tag: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let open_pat = format!("<{tag}");
    let close_pat = format!("</{tag}>");
    let mut out = String::with_capacity(input.len());
    let mut pos = 0;
    while pos < input.len() {
        let Some(rel_start) = lower[pos..].find(&open_pat) else {
            out.push_str(&input[pos..]);
            break;
        };
        let start = pos + rel_start;
        out.push_str(&input[pos..start]);
        if let Some(rel_end) = lower[start..].find(&close_pat) {
            pos = start + rel_end + close_pat.len();
        } else {
            break;
        }
    }
    out
}

fn html_to_readable_text(html: &str) -> String {
    // Strip comments and non-content script/style/svg/noscript blocks first.
    let mut cleaned = html.to_string();
    while let Some(cstart) = cleaned.find("<!--") {
        if let Some(cend) = cleaned[cstart + 4..].find("-->") {
            cleaned.replace_range(cstart..cstart + 4 + cend + 3, " ");
        } else {
            cleaned.truncate(cstart);
            break;
        }
    }
    for tag in ["script", "style", "noscript", "svg"] {
        cleaned = strip_html_tag_blocks(&cleaned, tag);
    }

    let mut raw_text = String::with_capacity(cleaned.len() / 2);
    let mut in_tag = false;
    let mut tag_buf = String::new();
    for ch in cleaned.chars() {
        if ch == '<' {
            in_tag = true;
            tag_buf.clear();
        } else if ch == '>' && in_tag {
            in_tag = false;
            let t = tag_buf
                .trim()
                .trim_start_matches('/')
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            if matches!(
                t.as_str(),
                "p" | "div"
                    | "br"
                    | "li"
                    | "tr"
                    | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "section"
                    | "article"
                    | "header"
                    | "footer"
                    | "blockquote"
                    | "pre"
                    | "hr"
                    | "title"
            ) {
                raw_text.push('\n');
            } else {
                raw_text.push(' ');
            }
        } else if in_tag {
            if tag_buf.len() < 32 {
                tag_buf.push(ch);
            }
        } else {
            raw_text.push(ch);
        }
    }

    let decoded = decode_html_entities(&raw_text);
    let mut lines = Vec::new();
    for line in decoded.lines() {
        let collapsed: String = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if !collapsed.is_empty() {
            lines.push(collapsed);
        }
    }
    lines.join("\n")
}

async fn read_bounded_response_text(mut resp: reqwest::Response) -> std::result::Result<String, String> {
    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("failed reading HTTP body: {e}"))?
    {
        let remaining = MAX_WEB_BODY_BYTES.saturating_sub(buf.len());
        if remaining == 0 {
            break;
        }
        if chunk.len() <= remaining {
            buf.extend_from_slice(&chunk);
        } else {
            buf.extend_from_slice(&chunk[..remaining]);
            break;
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

async fn run_web_search(query: &str, limit: usize) -> std::result::Result<(String, Vec<WebSearchHit>), String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Err("web_search query must not be empty".to_string());
    }
    let limit = limit.clamp(1, 10);
    let client = build_safe_web_client()?;

    // 1. Primary: sanctioned OpenAI / Codex Responses API native `web_search` tool using the
    //    operator's already-configured Codex OAuth (`~/.codex/auth.json`) or `OPENAI_API_KEY`.
    if let Some((provider, hits)) = run_openai_responses_web_search(&client, trimmed, limit).await
        && !hits.is_empty()
    {
        return Ok((provider, hits));
    }

    // 2. Optional Brave Search API when explicitly configured via `BRAVE_SEARCH_API_KEY`.
    if let Ok(brave_key) = std::env::var("BRAVE_SEARCH_API_KEY")
        && !brave_key.trim().is_empty()
    {
        let encoded = percent_encode_query(trimmed);
        let url = format!("https://api.search.brave.com/res/v1/web/search?q={encoded}&count={limit}");
        if let Ok(resp) = client
            .get(&url)
            .header("Accept", "application/json")
            .header("X-Subscription-Token", brave_key.trim())
            .send()
            .await
            && resp.status().is_success()
            && let Ok(body) = read_bounded_response_text(resp).await
            && let Ok(val) = serde_json::from_str::<Value>(&body)
            && let Some(items) = val["web"]["results"].as_array()
        {
            let mut hits = Vec::new();
            for item in items.iter().take(limit) {
                let raw_url = item["url"].as_str().unwrap_or("").trim();
                let title = item["title"].as_str().unwrap_or("").trim();
                let snippet = item["description"].as_str().unwrap_or("").trim();
                if !raw_url.is_empty()
                    && !title.is_empty()
                    && validate_public_http_url(raw_url).is_ok()
                {
                    hits.push(WebSearchHit {
                        title: truncate_chars(title, 180),
                        url: raw_url.to_string(),
                        snippet: truncate_chars(snippet, 320),
                    });
                }
            }
            if !hits.is_empty() {
                return Ok(("brave-search-api".to_string(), hits));
            }
        }
    }

    // 3. Fallback: Wikipedia public API search so encyclopedia/registry references still resolve cleanly.
    let encoded = percent_encode_query(trimmed);
    let wiki_url = format!(
        "https://en.wikipedia.org/w/api.php?action=query&list=search&srsearch={encoded}&format=json&srlimit={limit}"
    );
    if let Ok(resp) = client.get(&wiki_url).send().await
        && resp.status().is_success()
        && let Ok(body) = read_bounded_response_text(resp).await
        && let Ok(val) = serde_json::from_str::<Value>(&body)
        && let Some(items) = val["query"]["search"].as_array()
    {
        let mut hits = Vec::new();
        for item in items.iter().take(limit) {
            let title = item["title"].as_str().unwrap_or("").trim();
            if title.is_empty() {
                continue;
            }
            let slug = percent_encode_query(&title.replace(' ', "_"));
            let snippet = html_to_readable_text(item["snippet"].as_str().unwrap_or(""));
            hits.push(WebSearchHit {
                title: title.to_string(),
                url: format!("https://en.wikipedia.org/wiki/{slug}"),
                snippet: truncate_chars(&snippet, 320),
            });
        }
        if !hits.is_empty() {
            return Ok(("wikipedia-api".to_string(), hits));
        }
    }

    Ok(("no-search-backend".to_string(), Vec::new()))
}

fn load_codex_oauth_credentials() -> Option<(String, Option<String>)> {
    anvil_cli_runtime::load_codex_bearer_token(false)
}

async fn run_openai_responses_web_search(
    client: &reqwest::Client,
    query: &str,
    limit: usize,
) -> Option<(String, Vec<WebSearchHit>)> {
    let instructions = format!(
        "You are a factual web search index helper. Run web_search for the user's query and return ONLY a raw JSON array (no markdown fences, no commentary) of up to {limit} verified results, each with keys \"title\", \"url\" (full https:// URL from search results), and \"snippet\" (1-2 concise sentences including any licensing/date details seen)."
    );

    let (provider, endpoint, token, account_id, model, use_stream) =
        if let Some((tok, acct)) = load_codex_oauth_credentials() {
            let m = std::env::var("ANVIL_WEB_SEARCH_MODEL")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "gpt-6-luna".to_string());
            (
                "codex-responses-web-search".to_string(),
                "https://chatgpt.com/backend-api/codex/responses".to_string(),
                tok,
                acct,
                m,
                true,
            )
        } else if let Ok(api_key) = std::env::var("OPENAI_API_KEY")
            && !api_key.trim().is_empty()
        {
            let m = std::env::var("ANVIL_WEB_SEARCH_MODEL")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "gpt-5.4-mini".to_string());
            (
                "openai-responses-web-search".to_string(),
                "https://api.openai.com/v1/responses".to_string(),
                api_key.trim().to_string(),
                None,
                m,
                false,
            )
        } else {
            return None;
        };

    let body = json!({
        "model": model,
        "instructions": instructions,
        "input": [{
            "role": "user",
            "content": [{ "type": "input_text", "text": query }]
        }],
        "tools": [{ "type": "web_search" }],
        "stream": use_stream,
        "store": false
    });

    let mut req = client
        .post(&endpoint)
        .timeout(Duration::from_secs(25))
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json");
    if let Some(acct) = account_id {
        req = req.header("ChatGPT-Account-Id", acct);
    }
    if use_stream {
        req = req.header("Accept", "text/event-stream");
    }

    let resp = req.json(&body).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let raw = read_bounded_response_text(resp).await.ok()?;
    let hits = parse_openai_responses_web_search_output(&raw, limit);
    if hits.is_empty() {
        None
    } else {
        Some((provider, hits))
    }
}

fn parse_openai_responses_web_search_output(raw: &str, limit: usize) -> Vec<WebSearchHit> {
    let mut final_text = String::new();
    let mut citation_hits: Vec<WebSearchHit> = Vec::new();

    // Parse either an SSE stream (`data: {...}`) or a single JSON Responses payload.
    let trimmed = raw.trim();
    if trimmed.starts_with('{') {
        if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
            extract_responses_text_and_citations(&val, &mut final_text, &mut citation_hits);
        }
    } else {
        for line in raw.lines() {
            let line = line.trim();
            let Some(json_str) = line.strip_prefix("data:").map(str::trim) else {
                continue;
            };
            if json_str.is_empty() || json_str == "[DONE]" {
                continue;
            }
            let Ok(ev) = serde_json::from_str::<Value>(json_str) else {
                continue;
            };
            let ev_type = ev.get("type").and_then(|v| v.as_str()).unwrap_or("");
            if ev_type == "response.output_text.done"
                && let Some(text) = ev.get("text").and_then(|v| v.as_str())
                && !text.trim().is_empty()
            {
                final_text = text.trim().to_string();
            } else if ev_type == "response.completed"
                && let Some(resp) = ev.get("response")
            {
                extract_responses_text_and_citations(resp, &mut final_text, &mut citation_hits);
            }
        }
    }

    let mut out = Vec::new();
    let mut seen_urls = std::collections::BTreeSet::new();

    // Try extracting structured JSON array from `final_text`.
    let candidate_json = final_text
        .trim()
        .strip_prefix("```json")
        .or_else(|| final_text.trim().strip_prefix("```"))
        .map(|s| s.trim().strip_suffix("```").unwrap_or(s).trim())
        .unwrap_or_else(|| final_text.trim());
    let array_slice = candidate_json
        .find('[')
        .and_then(|start| candidate_json.rfind(']').map(|end| &candidate_json[start..=end]))
        .unwrap_or(candidate_json);

    if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(array_slice) {
        for item in items {
            let url = item["url"].as_str().unwrap_or("").trim();
            let title = item["title"].as_str().unwrap_or("").trim();
            let snippet = item["snippet"]
                .as_str()
                .or_else(|| item["description"].as_str())
                .unwrap_or("")
                .trim();
            if url.is_empty()
                || validate_public_http_url(url).is_err()
                || !seen_urls.insert(url.to_string())
            {
                continue;
            }
            out.push(WebSearchHit {
                title: truncate_chars(if title.is_empty() { url } else { title }, 180),
                url: url.to_string(),
                snippet: truncate_chars(snippet, 320),
            });
            if out.len() >= limit {
                return out;
            }
        }
    }

    for hit in citation_hits {
        if validate_public_http_url(&hit.url).is_ok() && seen_urls.insert(hit.url.clone()) {
            out.push(hit);
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

fn extract_responses_text_and_citations(
    resp: &Value,
    final_text: &mut String,
    citations: &mut Vec<WebSearchHit>,
) {
    let Some(outputs) = resp.get("output").and_then(|v| v.as_array()) else {
        return;
    };
    for item in outputs {
        let Some(contents) = item.get("content").and_then(|v| v.as_array()) else {
            continue;
        };
        for part in contents {
            if final_text.is_empty()
                && let Some(text) = part.get("text").and_then(|v| v.as_str())
                && !text.trim().is_empty()
            {
                *final_text = text.trim().to_string();
            }
            if let Some(anns) = part.get("annotations").and_then(|v| v.as_array()) {
                for ann in anns {
                    if let Some(url) = ann.get("url").and_then(|v| v.as_str()).map(str::trim)
                        && !url.is_empty()
                    {
                        let title = ann
                            .get("title")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(url);
                        citations.push(WebSearchHit {
                            title: truncate_chars(title, 180),
                            url: url.to_string(),
                            snippet: String::new(),
                        });
                    }
                }
            }
        }
    }
}

async fn run_web_fetch(url_str: &str, max_chars: usize) -> std::result::Result<String, String> {
    let parsed = validate_public_http_url(url_str)?;
    let client = build_safe_web_client()?;
    let resp = client
        .get(parsed)
        .header(
            "Accept",
            "text/html,application/xhtml+xml,application/json,text/plain;q=0.9,*/*;q=0.5",
        )
        .send()
        .await
        .map_err(|e| format!("HTTP GET failed: {e}"))?;
    let status = resp.status();
    let final_url = resp.url().to_string();
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("unknown")
        .to_string();
    let raw_body = read_bounded_response_text(resp).await?;
    let rendered = if content_type.to_ascii_lowercase().contains("html") {
        html_to_readable_text(&raw_body)
    } else {
        raw_body.trim().to_string()
    };
    let bounded = truncate_chars(&rendered, max_chars.clamp(500, MAX_WEB_RETURN_CHARS));
    Ok(format!(
        "URL: {final_url}\nStatus: {status}\nContent-Type: {content_type}\nFetched-At: {}\n\n{bounded}",
        chrono::Utc::now().to_rfc3339()
    ))
}

/// Live `harness::Hook` attached to every Floor Specialist Agent mini LLM factory so its real
/// `llm_turn` invocations and narrow tool executions (`git_diff`, `read_file`, `grep`,
/// `propose_work_item`, `submit_report`, etc.) light up live on the Hook & Timer Agents Floor.
struct SpecialistToolVizHook {
    factory_id: String,
    call_id: String,
    events_tx: broadcast::Sender<CategorizerEvent>,
    turn_seq: AtomicU64,
    model_inflight: AtomicBool,
    accumulated_input_tokens: Arc<AtomicU64>,
    accumulated_output_tokens: Arc<AtomicU64>,
    last_model: Arc<Mutex<Option<String>>>,
}

impl SpecialistToolVizHook {
    fn new(
        factory_id: String,
        call_id: String,
        events_tx: broadcast::Sender<CategorizerEvent>,
        accumulated_input_tokens: Arc<AtomicU64>,
        accumulated_output_tokens: Arc<AtomicU64>,
        last_model: Arc<Mutex<Option<String>>>,
    ) -> Self {
        Self {
            factory_id,
            call_id,
            events_tx,
            turn_seq: AtomicU64::new(0),
            model_inflight: AtomicBool::new(false),
            accumulated_input_tokens,
            accumulated_output_tokens,
            last_model,
        }
    }

    fn current_model_invocation_id(&self) -> String {
        let turn = self.turn_seq.load(Ordering::Relaxed).max(1);
        format!("{}:llm_turn:t{turn}", self.call_id)
    }
}

#[async_trait]
impl Hook for SpecialistToolVizHook {
    fn name(&self) -> &str {
        "anvil-specialist-factory-viz-hook"
    }

    async fn before_model(
        &self,
        request: &mut ModelRequest,
        _ctx: &RunContext,
    ) -> harness::Result<HookAction> {
        let turn = self.turn_seq.fetch_add(1, Ordering::Relaxed) + 1;
        self.model_inflight.store(true, Ordering::Relaxed);
        let inv_id = format!("{}:llm_turn:t{turn}", self.call_id);
        let summary = format!(
            "turn {turn} · {} msg · {} tool(s)",
            request.messages.len(),
            request.tools.len()
        );
        let _ = self.events_tx.send(CategorizerEvent::FactoryCapabilityStarted {
            factory_id: self.factory_id.clone(),
            call_id: self.call_id.clone(),
            invocation_id: inv_id,
            capability_name: "llm_turn".to_string(),
            capability_kind: "hook".to_string(),
            arguments_summary: summary,
        });
        Ok(HookAction::Continue)
    }

    async fn after_model(
        &self,
        response: &mut ModelResponse,
        _ctx: &RunContext,
    ) -> harness::Result<HookAction> {
        self.model_inflight.store(false, Ordering::Relaxed);
        let inv_id = self.current_model_invocation_id();
        let model_name = response_model(&response.message).unwrap_or("model");
        if model_name != "model" && !model_name.trim().is_empty()
            && let Ok(mut guard) = self.last_model.lock()
        {
            *guard = Some(model_name.trim().to_string());
        }
        if let Some(u) = response.usage.as_ref() {
            self.accumulated_input_tokens
                .fetch_add(u.input_tokens, Ordering::Relaxed);
            self.accumulated_output_tokens
                .fetch_add(u.output_tokens, Ordering::Relaxed);
        }
        let usage = response
            .usage
            .as_ref()
            .map(|u| format!(" ({} in / {} out)", u.input_tokens, u.output_tokens))
            .unwrap_or_default();
        let _ = self.events_tx.send(CategorizerEvent::FactoryCapabilityCompleted {
            factory_id: self.factory_id.clone(),
            call_id: self.call_id.clone(),
            invocation_id: inv_id,
            capability_name: "llm_turn".to_string(),
            capability_kind: "hook".to_string(),
            success: true,
            result_summary: format!("{model_name} · {:?}{usage}", response.stop_reason),
        });
        Ok(HookAction::Continue)
    }

    async fn before_tool(
        &self,
        call: &mut ToolCall,
        _ctx: &RunContext,
    ) -> harness::Result<ToolHookAction> {
        let _ = self.events_tx.send(CategorizerEvent::FactoryCapabilityStarted {
            factory_id: self.factory_id.clone(),
            call_id: self.call_id.clone(),
            invocation_id: call.id.clone(),
            capability_name: call.name.clone(),
            capability_kind: "tool".to_string(),
            arguments_summary: truncate_chars(&call.arguments.to_string(), 140),
        });
        Ok(ToolHookAction::Continue)
    }

    async fn after_tool(
        &self,
        call: &ToolCall,
        output: &mut ToolOutput,
        _ctx: &RunContext,
    ) -> harness::Result<HookAction> {
        let _ = self.events_tx.send(CategorizerEvent::FactoryCapabilityCompleted {
            factory_id: self.factory_id.clone(),
            call_id: self.call_id.clone(),
            invocation_id: call.id.clone(),
            capability_name: call.name.clone(),
            capability_kind: "tool".to_string(),
            success: !output.is_error,
            result_summary: truncate_chars(&output.content, 160),
        });
        Ok(HookAction::Continue)
    }

    async fn on_error(&self, error: &HarnessError, _ctx: &RunContext) {
        if self.model_inflight.swap(false, Ordering::Relaxed) {
            let inv_id = self.current_model_invocation_id();
            let _ = self.events_tx.send(CategorizerEvent::FactoryCapabilityCompleted {
                factory_id: self.factory_id.clone(),
                call_id: self.call_id.clone(),
                invocation_id: inv_id,
                capability_name: "llm_turn".to_string(),
                capability_kind: "hook".to_string(),
                success: false,
                result_summary: truncate_chars(&error.to_string(), 160),
            });
        }
    }
}

#[derive(Debug, Clone)]
struct SubmittedVerdict {
    outcome: String,
    summary: String,
    findings: Vec<String>,
    suggested_next_step: Option<String>,
}

fn resolve_safe_workspace_path(root: &Path, rel: &str) -> std::result::Result<PathBuf, String> {
    let trimmed = rel.trim().replace('\\', "/");
    if trimmed.is_empty() {
        return Ok(root.to_path_buf());
    }
    let rel_path = Path::new(&trimmed);
    if rel_path.is_absolute() {
        return Err("path must be relative to the project workspace".to_string());
    }
    for comp in rel_path.components() {
        if matches!(comp, Component::ParentDir | Component::RootDir | Component::Prefix(_)) {
            return Err("path traversal outside the project workspace is not allowed".to_string());
        }
    }
    Ok(root.join(rel_path))
}

fn validate_allowed_command(command: &str, allowed_prefixes: &[String]) -> std::result::Result<Vec<String>, String> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return Err("command must not be empty".to_string());
    }
    for bad in [";", "&&", "||", "|", "`", "$(", ">", "<", "\n", "\r"] {
        if trimmed.contains(bad) {
            return Err(format!(
                "shell metacharacter `{bad}` is forbidden in run_check_command; pass one plain command matching allowed_commands"
            ));
        }
    }
    let allowed = allowed_prefixes.iter().any(|prefix| {
        let p = prefix.trim();
        !p.is_empty()
            && (trimmed == p || trimmed.starts_with(&format!("{p} ")))
    });
    if !allowed {
        return Err(format!(
            "command `{trimmed}` is not in this agent profile's allowed_commands [{}]",
            allowed_prefixes.join(", ")
        ));
    }
    let parts = split_simple_argv(trimmed)?;
    if parts.is_empty() {
        return Err("command produced empty argv".to_string());
    }
    Ok(parts)
}

fn split_simple_argv(input: &str) -> std::result::Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in input.chars() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => cur.push(ch),
            None if ch == '\'' || ch == '"' => quote = Some(ch),
            None if ch.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            None => cur.push(ch),
        }
    }
    if quote.is_some() {
        return Err("unclosed quote in command".to_string());
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    Ok(out)
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let head: String = s.chars().take(max).collect();
    format!("{head}…")
}

fn profile_allows_tool(profile: &AgentProfile, name: &str) -> bool {
    if profile.allowed_tools.is_empty() {
        return matches!(name, "git_diff" | "read_file" | "list_files" | "grep")
            || (name == "run_check_command" && !profile.allowed_commands.is_empty());
    }
    profile
        .allowed_tools
        .iter()
        .any(|t| t.trim().eq_ignore_ascii_case(name))
}

#[derive(Debug, Clone, Default)]
struct ParsedEphemeralVerdict {
    outcome: String,
    summary: String,
    findings: Vec<String>,
    suggested_next_step: Option<String>,
    proposed_work_items: Vec<ProposedWorkItem>,
    tune_schedule_interval_secs: Option<u64>,
    tune_schedule_reason: Option<String>,
}

fn extract_last_json_object_str(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    // 1. Prefer the last fenced ```json ... ``` (or generic ``` ... ```) block containing a JSON object.
    let mut best_fenced: Option<String> = None;
    let mut rest = trimmed;
    while let Some(start) = rest.find("```") {
        let after_ticks = &rest[start + 3..];
        let body_start = after_ticks.find('\n').map(|i| i + 1).unwrap_or(0);
        let body_slice = &after_ticks[body_start..];
        if let Some(end) = body_slice.find("```") {
            let candidate = body_slice[..end].trim();
            if candidate.starts_with('{') && candidate.ends_with('}') {
                best_fenced = Some(candidate.to_string());
            }
            rest = &body_slice[end + 3..];
        } else {
            break;
        }
    }
    if best_fenced.is_some() {
        return best_fenced;
    }
    // 2. Fall back to a raw JSON object when the whole reply or trailing block is JSON.
    if trimmed.starts_with('{') && trimmed.ends_with('}') {
        return Some(trimmed.to_string());
    }
    if let (Some(open), Some(close)) = (trimmed.rfind("\n{"), trimmed.rfind('}'))
        && close > open
    {
        let candidate = trimmed[open + 1..=close].trim();
        if candidate.starts_with('{') && candidate.ends_with('}') {
            return Some(candidate.to_string());
        }
    }
    None
}

fn parse_ephemeral_specialist_verdict(raw: &str) -> ParsedEphemeralVerdict {
    if let Some(json_str) = extract_last_json_object_str(raw)
        && let Ok(val) = serde_json::from_str::<Value>(&json_str)
        && let Some(obj) = val.as_object()
    {
        let raw_outcome = obj
            .get("outcome")
            .and_then(|v| v.as_str())
            .unwrap_or("findings")
            .trim()
            .to_ascii_lowercase();
        let outcome = match raw_outcome.as_str() {
            "noop" | "pass" | "findings" | "escalate" | "error" => raw_outcome,
            _ => "findings".to_string(),
        };
        let summary = obj
            .get("summary")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| truncate_chars(raw.trim(), 600));
        let findings: Vec<String> = obj
            .get("findings")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::trim))
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let suggested_next_step = obj
            .get("suggested_next_step")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let mut proposed_work_items = Vec::new();
        if let Some(arr) = obj.get("proposed_work_items").and_then(|v| v.as_array()) {
            for item in arr {
                let title = item
                    .get("title")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("");
                let prompt = item
                    .get("prompt")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("");
                if title.is_empty() || prompt.is_empty() {
                    continue;
                }
                let priority = item
                    .get("priority")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(5)
                    .clamp(0, 10) as i32;
                let target_harness = item
                    .get("harness")
                    .or_else(|| item.get("target_harness"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let required_model = item
                    .get("model")
                    .or_else(|| item.get("required_model"))
                    .or_else(|| item.get("target_model"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let access = item
                    .get("access")
                    .and_then(|v| v.as_str())
                    .and_then(LeaseAccess::parse_loose);
                let skills: Vec<String> = item
                    .get("skills")
                    .and_then(|v| v.as_array())
                    .map(|sarr| {
                        sarr.iter()
                            .filter_map(|v| v.as_str().map(str::trim))
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let owned_paths: Vec<String> = item
                    .get("owned_paths")
                    .and_then(|v| v.as_array())
                    .map(|parr| {
                        parr.iter()
                            .filter_map(|v| v.as_str().map(str::trim))
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let role = item
                    .get("role")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                proposed_work_items.push(ProposedWorkItem {
                    title: title.to_string(),
                    prompt: prompt.to_string(),
                    priority,
                    target_harness,
                    required_model,
                    access,
                    skills,
                    owned_paths,
                    role,
                });
            }
        }
        let tune_schedule_interval_secs = obj
            .get("tune_schedule_interval_secs")
            .and_then(|v| v.as_u64())
            .filter(|&s| s >= 30);
        let tune_schedule_reason = obj
            .get("tune_schedule_reason")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let final_outcome = if outcome == "noop" && !proposed_work_items.is_empty() {
            "findings".to_string()
        } else {
            outcome
        };
        return ParsedEphemeralVerdict {
            outcome: final_outcome,
            summary,
            findings,
            suggested_next_step,
            proposed_work_items,
            tune_schedule_interval_secs,
            tune_schedule_reason,
        };
    }

    // Graceful plain-prose fallback: preserve non-empty findings, and never stamp empty output as "pass".
    let cleaned = raw.trim();
    if cleaned.is_empty() {
        return ParsedEphemeralVerdict {
            outcome: "error".to_string(),
            summary: "Specialist produced empty output without a structured verdict.".to_string(),
            findings: vec!["empty specialist output (missing structured JSON verdict)".to_string()],
            suggested_next_step: Some(
                "Inspect harness logs or re-run this specialist.".to_string(),
            ),
            proposed_work_items: Vec::new(),
            tune_schedule_interval_secs: None,
            tune_schedule_reason: None,
        };
    }
    ParsedEphemeralVerdict {
        outcome: "findings".to_string(),
        summary: truncate_chars(cleaned, 600),
        findings: vec![truncate_chars(cleaned, 2400)],
        suggested_next_step: None,
        proposed_work_items: Vec::new(),
        tune_schedule_interval_secs: None,
        tune_schedule_reason: None,
    }
}

/// Dynamically pick a healthy online harness for a specialist when the preferred harness's
/// quota pool carries an active `AuthError` or `HardQuota` latch. Never hardcodes a single
/// replacement provider: inspects only the harnesses actually online on the executing host(s)
/// and respects the active [`anvil_projects::model_routing::ModelRoutingPolicy`].
fn resolve_healthy_specialist_harness(
    preferred: HarnessKind,
    requested_model: &str,
    available_harnesses: &[HarnessKind],
    policy: Option<&anvil_projects::model_routing::ModelRoutingPolicy>,
    pool_blocked: impl Fn(&str) -> Option<String>,
) -> (HarnessKind, String, Option<String>) {
    let pref_pool = pool_for_harness_and_model(preferred.as_str(), Some(requested_model));
    let Some(pref_reason) = pref_pool.and_then(&pool_blocked) else {
        return (preferred, requested_model.to_string(), None);
    };
    for &alt in available_harnesses {
        if alt == preferred || alt == HarnessKind::Master {
            continue;
        }
        let alt_model = default_specialist_model_for_harness(alt);
        if policy.is_some_and(|p| p.blocks(alt.as_str(), alt_model)) {
            continue;
        }
        let alt_pool = pool_for_harness_and_model(alt.as_str(), Some(alt_model));
        if alt_pool.is_some_and(|p| pool_blocked(p).is_some()) {
            continue;
        }
        let note = format!(
            "Preferred harness `{preferred}` pool `{}` is unavailable ({pref_reason}); dynamically failed over to online healthy harness `{alt}` (`{alt_model}`)",
            pref_pool.unwrap_or("unknown")
        );
        return (alt, alt_model.to_string(), Some(note));
    }
    (preferred, requested_model.to_string(), None)
}

/// Execute a Specialist [`AgentProfile`] backed by an external worker harness (`claude`, `codex`,
/// `agy`, `pi`, `master`) in ephemeral, isolated read-only mode so PMs can create agents on ANY
/// harness and ANY model across all subscription quota pools without colliding with active coding leases.
#[allow(clippy::too_many_arguments)]
async fn run_specialist_via_worker_harness(
    mut exec_harness: HarnessKind,
    target_project_id: &ProjectId,
    profile: &AgentProfile,
    workspace_path: Option<&Path>,
    trigger: &str,
    task_context: &str,
    target_harness: Option<String>,
    runtime_deps: Option<&SpecialistRuntimeDeps>,
    calling_schedule: Option<&anvil_projects::ScheduledTask>,
    rendered_process_contexts: &crate::process_context::RenderedProcessContexts,
    loaded_skill_names: &[String],
    skills_md: &str,
    events_tx: &broadcast::Sender<CategorizerEvent>,
) -> SpecialistAgentReport {
    let span_call_id = uuid::Uuid::new_v4().to_string();
    let effective_access = LeaseAccess::ReadOnly;
    let mut requested_model = profile.effective_model_for_harness(exec_harness);
    let mut failover_note: Option<String> = None;
    if let Some(workers) = runtime_deps.and_then(|d| d.workers.as_ref()) {
        let mut online_harnesses: Vec<HarnessKind> = Vec::new();
        for host in workers.list_worker_hosts().await {
            if !host.online {
                continue;
            }
            for h in host.harnesses {
                if !online_harnesses.contains(&h) {
                    online_harnesses.push(h);
                }
            }
        }
        let routing_policy = runtime_deps
            .filter(|d| !d.operator_claude_request)
            .map(|d| d.registry.model_routing());
        let (next_h, next_m, note) = resolve_healthy_specialist_harness(
            exec_harness,
            &requested_model,
            &online_harnesses,
            routing_policy,
            |pool| {
                get_provider_quota_exhausted(pool).and_then(|rec| {
                    matches!(
                        rec.severity,
                        ExhaustionSeverity::AuthError | ExhaustionSeverity::HardQuota
                    )
                    .then(|| rec.reason)
                })
            },
        );
        exec_harness = next_h;
        requested_model = next_m;
        failover_note = note;
    }
    let model_badge = format!("{exec_harness}:{requested_model}");
    let start_summary = match &failover_note {
        Some(note) => format!(
            "Running {} on {} via `{exec_harness}` ({requested_model}) ({trigger}) — {note}",
            profile.name, target_project_id
        ),
        None => format!(
            "Running {} on {} via `{exec_harness}` ({requested_model}) ({trigger})…",
            profile.name, target_project_id
        ),
    };
    let _ = events_tx.send(CategorizerEvent::SpecialistAgentUpdated {
        call_id: Some(span_call_id.clone()),
        requested_model: Some(requested_model.clone()),
        project_id: target_project_id.to_string(),
        profile_id: profile.id.clone(),
        profile_name: profile.name.clone(),
        trigger: trigger.to_string(),
        access: effective_access.as_str().to_string(),
        status: "running".to_string(),
        target_harness: Some(exec_harness.as_str().to_string()),
        skills: loaded_skill_names.to_vec(),
        summary: start_summary,
        findings: Vec::new(),
        model: Some(model_badge.clone()),
        input_tokens: 0,
        output_tokens: 0,
    });

    let Some(workers) = runtime_deps.and_then(|d| d.workers.as_ref()) else {
        let report = SpecialistAgentReport {
            profile_id: profile.id.clone(),
            profile_name: profile.name.clone(),
            project_id: target_project_id.clone(),
            trigger: trigger.to_string(),
            access: effective_access,
            target_harness,
            outcome: "error".to_string(),
            summary: format!(
                "Specialist `{}` requires harness `{exec_harness}` (`{requested_model}`), but no WorkerRegistry is attached.",
                profile.id
            ),
            findings: vec![format!("missing WorkerRegistry for harness `{exec_harness}`")],
            suggested_next_step: Some(
                "Ensure the daemon runtime attaches WorkerRegistry to specialist execution."
                    .to_string(),
            ),
            commands_run: Vec::new(),
            skills_loaded: loaded_skill_names.to_vec(),
            proposed_work_items: Vec::new(),
            model: Some(model_badge),
            input_tokens: 0,
            output_tokens: 0,
            cached_input_tokens: 0,
        };
        let _ = events_tx.send(CategorizerEvent::SpecialistAgentUpdated {
            call_id: Some(span_call_id.clone()),
            requested_model: Some(requested_model.clone()),
            project_id: target_project_id.to_string(),
            profile_id: report.profile_id.clone(),
            profile_name: report.profile_name.clone(),
            trigger: report.trigger.clone(),
            access: effective_access.as_str().to_string(),
            status: report.outcome.clone(),
            target_harness: Some(exec_harness.as_str().to_string()),
            skills: report.skills_loaded.clone(),
            summary: report.summary.clone(),
            findings: report.findings.clone(),
            model: report.model.clone(),
            input_tokens: 0,
            output_tokens: 0,
        });
        return report;
    };

    let emit_err_report = |summary: String, finding: String, suggested_next_step: String| {
        let report = SpecialistAgentReport {
            profile_id: profile.id.clone(),
            profile_name: profile.name.clone(),
            project_id: target_project_id.clone(),
            trigger: trigger.to_string(),
            access: effective_access,
            target_harness: target_harness.clone(),
            outcome: "error".to_string(),
            summary,
            findings: vec![finding],
            suggested_next_step: Some(suggested_next_step),
            commands_run: Vec::new(),
            skills_loaded: loaded_skill_names.to_vec(),
            proposed_work_items: Vec::new(),
            model: Some(model_badge.clone()),
            input_tokens: 0,
            output_tokens: 0,
            cached_input_tokens: 0,
        };
        let _ = events_tx.send(CategorizerEvent::SpecialistAgentUpdated {
            call_id: Some(span_call_id.clone()),
            requested_model: Some(requested_model.clone()),
            project_id: target_project_id.to_string(),
            profile_id: report.profile_id.clone(),
            profile_name: report.profile_name.clone(),
            trigger: report.trigger.clone(),
            access: effective_access.as_str().to_string(),
            status: report.outcome.clone(),
            target_harness: Some(exec_harness.as_str().to_string()),
            skills: report.skills_loaded.clone(),
            summary: report.summary.clone(),
            findings: report.findings.clone(),
            model: report.model.clone(),
            input_tokens: 0,
            output_tokens: 0,
        });
        report
    };

    if runtime_deps.is_some_and(|d| {
        !d.operator_claude_request
            && d.registry
                .model_routing()
                .blocks(exec_harness.as_str(), &requested_model)
    }) {
        return emit_err_report(
            "Automatic specialist dispatch blocked by claude-ui-only-qa-model-policy".into(),
            "Claude cannot be selected by a quota pin, profile or project tuning".into(),
            "Select a non-Claude specialist model.".into(),
        );
    }
    // Resolve and verify target workspace binding on an online worker host that actually hosts
    // `exec_harness`. Never silently swallow `get_project` errors or fall back to `/tmp` /
    // `std::env::temp_dir()`.
    let project_record = if let Some(deps) = runtime_deps {
        match deps.registry.get_project(target_project_id).await {
            Ok(Some(proj)) => Some(proj),
            Ok(None) => {
                return emit_err_report(
                    format!(
                        "Specialist `{}` cannot resolve workspace for project `{target_project_id}`: project is not registered in Anvil",
                        profile.id
                    ),
                    format!("project `{target_project_id}` not found in registry"),
                    "Register the project and bind a valid git_repo workspace before running this specialist.".to_string(),
                );
            }
            Err(err) => {
                return emit_err_report(
                    format!(
                        "Specialist `{}` failed loading project `{target_project_id}` from registry: {err}",
                        profile.id
                    ),
                    format!("registry get_project(`{target_project_id}`) failed: {err}"),
                    "Inspect registry storage health before re-running this specialist.".to_string(),
                );
            }
        }
    } else {
        None
    };

    let primary_binding = project_record
        .as_ref()
        .and_then(|p| p.properties.git_repo.as_acquired().cloned());

    let mut candidates: Vec<(WorkerId, String)> = Vec::new();
    if let Some(ws) = workspace_path
        .map(|p| p.to_string_lossy().trim().to_string())
        .filter(|s| !s.is_empty())
    {
        let wid = primary_binding
            .as_ref()
            .map(|b| b.worker_id.clone())
            .unwrap_or_else(WorkerId::local);
        candidates.push((wid, ws));
    }
    if let Some(ref b) = primary_binding {
        let trimmed = b.path.trim().to_string();
        let already = candidates
            .iter()
            .any(|(w, p)| w == &b.worker_id && p == &trimmed);
        if !already {
            candidates.push((b.worker_id.clone(), trimmed));
        }
    }
    if let Some(ref proj) = project_record {
        for rep in &proj.properties.workspace_replicas {
            let trimmed = rep.path.trim().to_string();
            let already = candidates
                .iter()
                .any(|(w, p)| w == &rep.worker_id && p == &trimmed);
            if !already {
                candidates.push((rep.worker_id.clone(), trimmed));
            }
        }
    }

    if candidates.is_empty() {
        return emit_err_report(
            format!(
                "Specialist `{}` cannot resolve workspace for project `{target_project_id}` on harness `{exec_harness}`: no acquired git_repo workspace binding or replica is configured",
                profile.id
            ),
            format!("no bound workspace path for project `{target_project_id}`"),
            "Bind a valid project git_repo workspace before invoking an external-harness specialist.".to_string(),
        );
    }

    let hosts = workers.list_worker_hosts().await;
    let mut chosen_binding: Option<WorkspaceBinding> = None;
    let mut saw_online_adapter = false;
    let mut failure_reasons: Vec<String> = Vec::new();

    for (cand_wid, cand_path) in candidates {
        let is_local = workers.is_local_worker(&cand_wid).await;
        let worker_label = workers.worker_label_for(&cand_wid).await;
        if cand_path.is_empty() {
            failure_reasons.push(format!(
                "bound workspace path for project `{target_project_id}` on worker `{worker_label}` (`{cand_wid}`) is empty"
            ));
            continue;
        }
        let host_entry = hosts.iter().find(|h| {
            h.worker_id == cand_wid
                || h.worker_id.as_str().eq_ignore_ascii_case(cand_wid.as_str())
                || (!h.label.is_empty() && h.label.eq_ignore_ascii_case(cand_wid.as_str()))
                || (is_local && h.is_local)
        });
        if !is_local && let Some(host) = host_entry && !host.online {
            failure_reasons.push(format!(
                "worker `{worker_label}` (`{cand_wid}`) is offline for project `{target_project_id}` (expected path `{cand_path}`)"
            ));
            continue;
        }

        let resolved_wid = workers.resolve_worker_id(cand_wid.as_str()).await;
        let exec_wid = if workers.has_adapter(&cand_wid, exec_harness).await {
            Some(cand_wid.clone())
        } else if workers.has_adapter(&resolved_wid, exec_harness).await {
            Some(resolved_wid)
        } else if is_local && workers.has_adapter(&WorkerId::local(), exec_harness).await {
            Some(WorkerId::local())
        } else {
            None
        };

        let Some(exec_wid) = exec_wid else {
            failure_reasons.push(format!(
                "worker `{worker_label}` (`{cand_wid}`) does not have online harness `{exec_harness}` for project `{target_project_id}` (expected path `{cand_path}`)"
            ));
            continue;
        };
        saw_online_adapter = true;

        if is_local && !Path::new(&cand_path).is_dir() {
            failure_reasons.push(format!(
                "workspace path `{cand_path}` for project `{target_project_id}` does not exist on executing worker `{worker_label}` (`{exec_wid}`)"
            ));
            continue;
        }

        match workers.verify_workspace(&exec_wid, exec_harness, &cand_path).await {
            Ok(check) if check.exists => {
                chosen_binding = Some(WorkspaceBinding::on_worker(exec_wid, cand_path));
                break;
            }
            Ok(_) => {
                failure_reasons.push(format!(
                    "workspace path `{cand_path}` for project `{target_project_id}` does not exist on executing worker `{worker_label}` (`{exec_wid}`)"
                ));
            }
            Err(err) => {
                failure_reasons.push(format!(
                    "failed verifying workspace path `{cand_path}` for project `{target_project_id}` on executing worker `{worker_label}` (`{exec_wid}`): {err}"
                ));
            }
        }
    }

    let Some(binding) = chosen_binding else {
        if !saw_online_adapter {
            return emit_err_report(
                format!(
                    "Specialist `{}` requested harness `{exec_harness}` (`{requested_model}`), which is not available on any online worker hosting project `{target_project_id}` (refusing silent substitution): {}",
                    profile.id,
                    failure_reasons.join("; ")
                ),
                format!("no online worker adapter found for harness `{exec_harness}` on project `{target_project_id}`"),
                format!(
                    "Check `{exec_harness}` CLI/auth readiness on the workspace host or switch this agent profile to an online harness."
                ),
            );
        }
        let detail = failure_reasons.join("; ");
        return emit_err_report(
            format!(
                "Specialist `{}` cannot run on project `{target_project_id}` (`{exec_harness}`): {detail}",
                profile.id
            ),
            detail,
            format!(
                "Verify or rebind the workspace path for project `{target_project_id}` on its executing worker node."
            ),
        );
    };

    let has_web_tools =
        profile_allows_tool(profile, "web_search") || profile_allows_tool(profile, "web_fetch");
    let wants_browser_mcp = profile_allows_tool(profile, "browseros")
        || profile_allows_tool(profile, "browseros_neo")
        || profile_allows_tool(profile, "browser");

    let mut full_prompt = format!(
        "You are a focused, strictly READ-ONLY Floor Specialist Agent inside Anvil Agents running on harness `{exec_harness}` (`{requested_model}`).\n\
         - Profile ID: `{}`\n\
         - Name: {}\n\
         - Job: {}\n\
         - Workspace Access: `read_only` (NEVER edit, create, or modify files; return structured findings & optional follow-up work proposals for the Project Manager)\n\n\
         ## Your Job Instructions\n{}\n",
        profile.id, profile.name, profile.description, profile.job_instructions,
    );
    if has_web_tools || wants_browser_mcp {
        full_prompt.push_str(
            "\n## Web & Browser Research Evidence Rules\n\
             - **Top-Down Prioritization:** Work top-down by impact & scale — prioritize authoritative bulk registries, official open-data catalogs, and highest-impact top-tier entities before drilling down into regional/mid-tier and city-level long-tail sources.\n\
             - **Avoid Redundant Research:** Check existing project KB/stack context or workspace docs first so each pass discovers net-new verified sources, advances the next tier, or resolves concrete open gaps instead of repeating already-documented findings.\n\
             - Always cite exact primary URLs, fetch dates, and verified licensing/access terms directly from fetched/viewed pages.\n\
             - Explicitly separate verified facts from unverified claims or gaps — never fabricate endpoints, coverage counts, or license URLs.\n",
        );
    }
    if wants_browser_mcp {
        full_prompt.push_str(
            "- If BrowserOS neo MCP tools (`browseros-neo` / `mcp__browseros*`) are available in this session, use them whenever plain web fetches hit browser checks or JS-heavy portals. Open your own tab, leave user tabs untouched, NEVER attempt to solve/bypass CAPTCHAs or access credentials/payment methods.\n",
        );
    }
    if !skills_md.is_empty() {
        full_prompt.push('\n');
        full_prompt.push_str(skills_md);
    }
    if !rendered_process_contexts.directives_markdown.is_empty() {
        full_prompt.push('\n');
        full_prompt.push_str(&rendered_process_contexts.directives_markdown);
    }
    full_prompt.push_str(&format!(
        "\n## Trigger: {trigger}\n\
         Project: `{target_project_id}`\n\
         Target builder harness: {}\n\n\
         ## Context / Request From Project Manager\n{}\n",
        target_harness.as_deref().unwrap_or("(unspecified)"),
        task_context.trim()
    ));
    if !rendered_process_contexts.live_context_markdown.is_empty() {
        full_prompt.push('\n');
        full_prompt.push_str(&rendered_process_contexts.live_context_markdown);
    }
    full_prompt.push_str(
        "\n## Required Final Output Contract (JSON Block)\n\
         Conclude your response with ONE fenced ```json block strictly matching this schema so the Project Manager can parse your verdict automatically:\n\
         ```json\n\
         {\n\
           \"outcome\": \"noop\" | \"pass\" | \"findings\" | \"escalate\",\n\
           \"summary\": \"crisp 1-3 sentence summary\",\n\
           \"findings\": [\"concrete evidence bullets with exact URLs, file paths, or gaps\"],\n\
           \"suggested_next_step\": \"concise recommendation for the Project Manager (or null)\",\n\
           \"proposed_work_items\": [\n\
             {\n\
               \"title\": \"concise actionable work title\",\n\
               \"prompt\": \"concrete directive for the PM/builder\",\n\
               \"priority\": 5,\n\
               \"harness\": \"codex\" | \"claude\" | \"agy\" | \"pi\" | \"master\" | null,\n\
               \"model\": \"optional model slug or null\",\n\
               \"access\": \"read_only\" | \"read_write\",\n\
               \"skills\": []\n\
             }\n\
           ],\n\
           \"tune_schedule_interval_secs\": null,\n\
           \"tune_schedule_reason\": null\n\
         }\n\
         ```\n\
         Execute autonomously without asking the user to approve a plan or confirm actions — perform your read-only research/inspection directly and return the final JSON block.\n\
         Use `outcome=\"noop\"` (with empty `proposed_work_items`) ONLY if nothing actionable changed and the PM should stay quiet.\n",
    );

    let call_id = span_call_id.clone();
    let factory_id = format!("agent_hall:{}", profile.id);
    let run_inv_id = format!("{call_id}:ephemeral_{exec_harness}");
    let _ = events_tx.send(CategorizerEvent::FactoryCapabilityStarted {
        factory_id: factory_id.clone(),
        call_id: call_id.clone(),
        invocation_id: run_inv_id.clone(),
        capability_name: format!("harness:{exec_harness}"),
        capability_kind: "tool".to_string(),
        arguments_summary: format!(
            "project={target_project_id} · model={requested_model} · web={has_web_tools} · browseros={wants_browser_mcp}"
        ),
    });

    let run_spec = EphemeralHarnessRunSpec {
        model: requested_model.clone(),
        prompt: full_prompt,
        allow_web_research: has_web_tools,
        allow_browseros: wants_browser_mcp,
        allow_shell: false,
        timeout_secs: if has_web_tools || wants_browser_mcp {
            600
        } else {
            360
        },
    };

    let report = match workers
        .run_ephemeral_specialist(&binding, exec_harness, &run_spec)
        .await
    {
        Ok(out) => {
            let parsed = parse_ephemeral_specialist_verdict(&out.final_text);
            // Honor optional schedule self-tuning through the single canonical self-tune guard
            // (enforces ScheduleSelfTune capability, !is_global(), matching project/profile,
            // non-empty reason, bounded 30..=86_400s range, and 4x max per-step change).
            if let (Some(deps), Some(sched), Some(new_secs)) =
                (runtime_deps, calling_schedule, parsed.tune_schedule_interval_secs)
                && rendered_process_contexts.has_auto_tool("tune_schedule")
            {
                let reason = parsed
                    .tune_schedule_reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("External specialist cadence self-tune");
                let _ = apply_schedule_self_tune(
                    &deps.registry,
                    &sched.id,
                    target_project_id,
                    &profile.id,
                    "update_interval",
                    Some(new_secs),
                    reason,
                )
                .await;
            }
            let final_model_str = format!(
                "{exec_harness}:{}",
                out.resolved_model
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&requested_model)
            );
            let _ = events_tx.send(CategorizerEvent::FactoryCapabilityCompleted {
                factory_id,
                call_id,
                invocation_id: run_inv_id,
                capability_name: format!("harness:{exec_harness}"),
                capability_kind: "tool".to_string(),
                success: true,
                result_summary: format!(
                    "outcome={} · {} finding(s) · {} proposal(s)",
                    parsed.outcome,
                    parsed.findings.len(),
                    parsed.proposed_work_items.len()
                ),
            });
            let mut report_findings = parsed.findings;
            if let Some(note) = failover_note.clone() {
                report_findings.push(note);
            }
            SpecialistAgentReport {
                profile_id: profile.id.clone(),
                profile_name: profile.name.clone(),
                project_id: target_project_id.clone(),
                trigger: trigger.to_string(),
                access: effective_access,
                target_harness,
                outcome: parsed.outcome,
                summary: parsed.summary,
                findings: report_findings,
                suggested_next_step: parsed.suggested_next_step,
                commands_run: Vec::new(),
                skills_loaded: loaded_skill_names.to_vec(),
                proposed_work_items: parsed.proposed_work_items,
                model: Some(final_model_str),
                input_tokens: out.input_tokens,
                output_tokens: out.output_tokens,
                cached_input_tokens: out.cached_input_tokens.min(out.input_tokens),
            }
        }
        Err(err) => {
            let _ = events_tx.send(CategorizerEvent::FactoryCapabilityCompleted {
                factory_id,
                call_id,
                invocation_id: run_inv_id,
                capability_name: format!("harness:{exec_harness}"),
                capability_kind: "tool".to_string(),
                success: false,
                result_summary: truncate_chars(&err.to_string(), 180),
            });
            SpecialistAgentReport {
                profile_id: profile.id.clone(),
                profile_name: profile.name.clone(),
                project_id: target_project_id.clone(),
                trigger: trigger.to_string(),
                access: effective_access,
                target_harness,
                outcome: "error".to_string(),
                summary: format!(
                    "Specialist `{}` failed on harness `{exec_harness}` (`{requested_model}`): {err}",
                    profile.id
                ),
                findings: vec![err.to_string()],
                suggested_next_step: Some(
                    "Inspect harness error/auth or retry specialist run.".to_string(),
                ),
                commands_run: Vec::new(),
                skills_loaded: loaded_skill_names.to_vec(),
                proposed_work_items: Vec::new(),
                model: Some(model_badge),
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
            }
        }
    };

    let _ = events_tx.send(CategorizerEvent::SpecialistAgentUpdated {
        call_id: Some(span_call_id.clone()),
        requested_model: Some(requested_model.clone()),
        project_id: target_project_id.to_string(),
        profile_id: report.profile_id.clone(),
        profile_name: report.profile_name.clone(),
        trigger: report.trigger.clone(),
        access: effective_access.as_str().to_string(),
        status: report.outcome.clone(),
        target_harness: Some(exec_harness.as_str().to_string()),
        skills: report.skills_loaded.clone(),
        summary: report.summary.clone(),
        findings: report.findings.clone(),
        model: report.model.clone(),
        input_tokens: report.input_tokens,
        output_tokens: report.output_tokens,
    });
    report
}

/// Execute a shared read-only Specialist [`AgentProfile`] inside an isolated `harness-core` loop
/// (or on any configured worker harness: `claude`, `codex`, `agy`, `pi`, `master`) strictly scoped
/// to `target_project_id` and return its structured [`SpecialistAgentReport`] back to that
/// project's Project Manager (never editing code directly).
#[allow(clippy::too_many_arguments)]
pub async fn run_specialist_agent<M>(
    model: M,
    target_project_id: &ProjectId,
    profile: &AgentProfile,
    workspace_path: Option<&Path>,
    trigger: &str,
    task_context: &str,
    target_harness: Option<String>,
    runtime_deps: Option<SpecialistRuntimeDeps>,
    events_tx: &broadcast::Sender<CategorizerEvent>,
) -> SpecialistAgentReport
where
    M: Model + Clone + 'static,
{
    let calling_schedule = if let Some(ref deps) = runtime_deps
        && let Some(ref sched_id) = deps.calling_schedule_id
    {
        deps.registry
            .get_scheduled_task(sched_id)
            .await
            .ok()
            .flatten()
    } else {
        None
    };
    let rendered_process_contexts = resolve_and_render_process_contexts_with_history(
        &profile.process_contexts,
        runtime_deps.as_ref().map(|d| &d.registry),
        target_project_id,
        calling_schedule.as_ref(),
        runtime_deps.as_ref().and_then(|d| d.history.as_ref()),
        runtime_deps
            .as_ref()
            .and_then(|d| d.active_destination.as_deref()),
        Some(&profile.id),
    )
    .await;

    // Unique per-invocation span call_id so concurrent native specialist runs for the same
    // `(project_id, profile_id)` never collide on Studio/workbench execution spans (L1).
    let span_call_id = format!(
        "spec-{}-{}",
        profile.id,
        &Uuid::new_v4().simple().to_string()[..8]
    );

    // Apply strictly project-scoped model/harness tuning overrides (if configured for this
    // `(target_project_id, profile.id)` pair) on an ephemeral clone without mutating the global profile.
    let mut effective_profile = profile.clone();
    let project_record = if let Some(ref deps) = runtime_deps {
        match deps.registry.get_project(target_project_id).await {
            Ok(Some(proj)) => Some(proj),
            Ok(None) => {
                let summary = format!(
                    "Specialist `{}` cannot run on project `{target_project_id}`: project is not registered in Anvil",
                    profile.id
                );
                let _ = events_tx.send(CategorizerEvent::SpecialistAgentUpdated {
                    call_id: Some(span_call_id.clone()),
                    requested_model: None,
                    project_id: target_project_id.to_string(),
                    profile_id: profile.id.clone(),
                    profile_name: profile.name.clone(),
                    trigger: trigger.to_string(),
                    access: LeaseAccess::ReadOnly.as_str().to_string(),
                    status: "error".to_string(),
                    target_harness: target_harness.clone(),
                    skills: Vec::new(),
                    summary: summary.clone(),
                    findings: vec![summary.clone()],
                    model: profile.model.clone(),
                    input_tokens: 0,
                    output_tokens: 0,
                });
                return SpecialistAgentReport {
                    profile_id: profile.id.clone(),
                    profile_name: profile.name.clone(),
                    project_id: target_project_id.clone(),
                    trigger: trigger.to_string(),
                    access: LeaseAccess::ReadOnly,
                    target_harness,
                    outcome: "error".to_string(),
                    summary,
                    findings: vec![format!("project `{target_project_id}` not found in registry")],
                    suggested_next_step: Some(
                        "Register the project and bind its workspace before invoking this specialist.".to_string(),
                    ),
                    commands_run: Vec::new(),
                    skills_loaded: Vec::new(),
                    proposed_work_items: Vec::new(),
                    model: profile.model.clone(),
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_input_tokens: 0,
                };
            }
            Err(err) => {
                let summary = format!(
                    "Specialist `{}` failed loading project `{target_project_id}` from registry: {err}",
                    profile.id
                );
                let _ = events_tx.send(CategorizerEvent::SpecialistAgentUpdated {
                    call_id: Some(span_call_id.clone()),
                    requested_model: None,
                    project_id: target_project_id.to_string(),
                    profile_id: profile.id.clone(),
                    profile_name: profile.name.clone(),
                    trigger: trigger.to_string(),
                    access: LeaseAccess::ReadOnly.as_str().to_string(),
                    status: "error".to_string(),
                    target_harness: target_harness.clone(),
                    skills: Vec::new(),
                    summary: summary.clone(),
                    findings: vec![summary.clone()],
                    model: profile.model.clone(),
                    input_tokens: 0,
                    output_tokens: 0,
                });
                return SpecialistAgentReport {
                    profile_id: profile.id.clone(),
                    profile_name: profile.name.clone(),
                    project_id: target_project_id.clone(),
                    trigger: trigger.to_string(),
                    access: LeaseAccess::ReadOnly,
                    target_harness,
                    outcome: "error".to_string(),
                    summary,
                    findings: vec![format!("registry get_project(`{target_project_id}`) failed: {err}")],
                    suggested_next_step: Some(
                        "Inspect registry storage health before re-running this specialist.".to_string(),
                    ),
                    commands_run: Vec::new(),
                    skills_loaded: Vec::new(),
                    proposed_work_items: Vec::new(),
                    model: profile.model.clone(),
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_input_tokens: 0,
                };
            }
        }
    } else {
        None
    };

    let mut forced_native = false;
    if let Some(ref proj) = project_record
        && let Some(tuning) = proj.properties.tuning_for_agent(&profile.id)
    {
        let tuning_model = tuning
            .model_override
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let tuning_harness = tuning
            .harness_override
            .as_deref()
            .and_then(SpecialistHarnessOverride::parse_loose);
        if let Some(ho) = tuning_harness {
            let prev_harness = effective_profile.effective_harness();
            match ho {
                SpecialistHarnessOverride::Native => {
                    effective_profile.harness = None;
                    forced_native = true;
                    if tuning_model.is_none() && prev_harness.is_some() {
                        effective_profile.model = None;
                    }
                }
                SpecialistHarnessOverride::External(h) => {
                    effective_profile.harness = Some(h);
                    forced_native = false;
                    if tuning_model.is_none() && prev_harness != Some(h) {
                        effective_profile.model = None;
                    }
                }
            }
        }
        if let Some(mo) = tuning_model {
            if tuning_harness.is_none()
                && let Some(inferred) =
                    anvil_projects::infer_specialist_harness_from_model(Some(mo.as_str()))
            {
                effective_profile.harness = Some(inferred);
                forced_native = false;
            }
            effective_profile.model = Some(mo);
        }
    }
    // Per-call / per-wake overrides (PM `invoke_agent`, `InvokeAgentProfile`, Quota Strategist)
    // take highest precedence over BOTH per-project tuning and global profile defaults, including
    // explicit `SpecialistHarnessOverride::Native`.
    if let Some(ref deps) = runtime_deps {
        let call_model = deps
            .model_override
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        if let Some(ho) = deps.harness_override {
            let prev_harness = if forced_native {
                None
            } else {
                effective_profile.effective_harness()
            };
            match ho {
                SpecialistHarnessOverride::Native => {
                    effective_profile.harness = None;
                    forced_native = true;
                    if call_model.is_none() && prev_harness.is_some() {
                        effective_profile.model = None;
                    }
                }
                SpecialistHarnessOverride::External(h) => {
                    effective_profile.harness = Some(h);
                    forced_native = false;
                    if call_model.is_none() && prev_harness != Some(h) {
                        effective_profile.model = None;
                    }
                }
            }
        }
        if let Some(m) = call_model {
            if deps.harness_override.is_none()
                && let Some(inferred) =
                    anvil_projects::infer_specialist_harness_from_model(Some(m.as_str()))
            {
                effective_profile.harness = Some(inferred);
                forced_native = false;
            }
            effective_profile.model = Some(m);
        }
    }
    let profile = &effective_profile;

    // Merge profile skills with any skills bundled onto matched Composable Contexts.
    let mut merged_skills = profile.skills.clone();
    for sk in rendered_process_contexts.composed_bundle.skill_names() {
        if !merged_skills.iter().any(|e| e.eq_ignore_ascii_case(&sk)) {
            merged_skills.push(sk);
        }
    }
    let resolved_skills = resolve_skill_sources(workspace_path, &merged_skills);
    let loaded_skill_names: Vec<String> = resolved_skills.iter().map(|s| s.name.clone()).collect();
    let skills_md = render_composed_skills_markdown(&resolved_skills);

    // If this Specialist Agent targets a native worker harness (`claude`, `codex`, `agy`, `pi`,
    // `master`) — either explicitly via `profile.harness` or inferred from a non-OpenAI model slug,
    // unless explicitly forced back to `native` — execute an isolated ephemeral read-only run on
    // that harness.
    let exec_harness = if forced_native {
        None
    } else {
        profile.effective_harness()
    };
    if let Some(exec_harness) = exec_harness {
        return run_specialist_via_worker_harness(
            exec_harness,
            target_project_id,
            profile,
            workspace_path,
            trigger,
            task_context,
            target_harness,
            runtime_deps.as_ref(),
            calling_schedule.as_ref(),
            &rendered_process_contexts,
            &loaded_skill_names,
            &skills_md,
            events_tx,
        )
        .await;
    }

    // Enforce strict read-only execution for reusable Specialist Agents: they inspect one target
    // project and send a message/proposal back to its Project Manager (never editing code directly).
    let effective_access = LeaseAccess::ReadOnly;

    // Verify that any supplied/bound local workspace path actually exists on disk before running
    // native workspace tools against it (never run against a stale/nonexistent bound directory).
    let resolved_native_ws: Option<PathBuf> = if let Some(ws) = workspace_path {
        if ws.is_dir() {
            Some(ws.to_path_buf())
        } else {
            let primary = project_record
                .as_ref()
                .and_then(|p| p.properties.git_repo.as_acquired());
            let worker_desc = primary
                .map(|b| b.worker_id.to_string())
                .unwrap_or_else(|| "local".to_string());
            let binding_is_remote = if let (Some(deps), Some(b)) = (runtime_deps.as_ref(), primary)
                && let Some(ref w) = deps.workers
            {
                !w.is_local_worker(&b.worker_id).await
            } else {
                false
            };
            let local_replica = if binding_is_remote {
                project_record.as_ref().and_then(|proj| {
                    proj.properties.workspace_replicas.iter().find_map(|rep| {
                        let p = PathBuf::from(rep.path.trim());
                        p.is_dir().then_some(p)
                    })
                })
            } else {
                None
            };
            if let Some(rep_dir) = local_replica {
                Some(rep_dir)
            } else {
                let summary = format!(
                    "Specialist `{}` cannot inspect project `{target_project_id}`: expected workspace path `{}` (worker `{worker_desc}`) does not exist on the executing node",
                    profile.id,
                    ws.display()
                );
                let _ = events_tx.send(CategorizerEvent::SpecialistAgentUpdated {
                    call_id: Some(span_call_id.clone()),
                    requested_model: profile.model.clone(),
                    project_id: target_project_id.to_string(),
                    profile_id: profile.id.clone(),
                    profile_name: profile.name.clone(),
                    trigger: trigger.to_string(),
                    access: effective_access.as_str().to_string(),
                    status: "error".to_string(),
                    target_harness: target_harness.clone(),
                    skills: loaded_skill_names.clone(),
                    summary: summary.clone(),
                    findings: vec![summary.clone()],
                    model: profile.model.clone(),
                    input_tokens: 0,
                    output_tokens: 0,
                });
                return SpecialistAgentReport {
                    profile_id: profile.id.clone(),
                    profile_name: profile.name.clone(),
                    project_id: target_project_id.clone(),
                    trigger: trigger.to_string(),
                    access: effective_access,
                    target_harness,
                    outcome: "error".to_string(),
                    summary,
                    findings: vec![format!(
                        "missing workspace `{}` for project `{target_project_id}` on worker `{worker_desc}`",
                        ws.display()
                    )],
                    suggested_next_step: Some(format!(
                        "Verify or rebind the workspace path for project `{target_project_id}` on worker `{worker_desc}`."
                    )),
                    commands_run: Vec::new(),
                    skills_loaded: loaded_skill_names,
                    proposed_work_items: Vec::new(),
                    model: profile.model.clone(),
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_input_tokens: 0,
                };
            }
        }
    } else {
        None
    };

    let _ = events_tx.send(CategorizerEvent::SpecialistAgentUpdated {
        call_id: Some(span_call_id.clone()),
        requested_model: profile.model.clone(),
        project_id: target_project_id.to_string(),
        profile_id: profile.id.clone(),
        profile_name: profile.name.clone(),
        trigger: trigger.to_string(),
        access: effective_access.as_str().to_string(),
        status: "running".to_string(),
        target_harness: target_harness.clone(),
        skills: loaded_skill_names.clone(),
        summary: format!("Running {} on {} ({trigger})…", profile.name, target_project_id),
        findings: Vec::new(),
        model: profile.model.clone(),
        input_tokens: 0,
        output_tokens: 0,
    });

    let commands_run: Arc<Mutex<Vec<SpecialistCommandOutcome>>> =
        Arc::new(Mutex::new(Vec::new()));
    let proposed_items: Arc<Mutex<Vec<ProposedWorkItem>>> = Arc::new(Mutex::new(Vec::new()));
    let submitted: Arc<Mutex<Option<SubmittedVerdict>>> = Arc::new(Mutex::new(None));

    let mut system_prompt = format_specialist_base_system_prompt(profile);
    let has_web_tools =
        profile_allows_tool(profile, "web_search") || profile_allows_tool(profile, "web_fetch");
    let wants_browser_mcp = profile_allows_tool(profile, "browseros")
        || profile_allows_tool(profile, "browseros_neo")
        || profile_allows_tool(profile, "browser");

    let mut attached_browser_session: Option<SpecialistBrowserMcpSession> = None;
    if wants_browser_mcp
        && let Some(port) = runtime_deps
            .as_ref()
            .and_then(|d| d.browser_mcp.as_ref())
            .cloned()
    {
        match port
            .attach_research_browser(&profile.id, target_project_id.as_str())
            .await
        {
            Ok(session) if !session.tools.is_empty() => {
                attached_browser_session = Some(session);
            }
            Ok(_) | Err(_) => {
                // Gracefully fall back to standard web_search/web_fetch when BrowserOS neo
                // is offline or not installed on this node.
            }
        }
    }
    let has_browser_mcp = attached_browser_session.is_some();

    if has_web_tools || has_browser_mcp {
        system_prompt.push('\n');
        system_prompt.push_str(SPECIALIST_WEB_RESEARCH_RULES);
    }
    if has_browser_mcp {
        system_prompt.push('\n');
        system_prompt.push_str(SPECIALIST_BROWSEROS_RULES);
    }
    if !skills_md.is_empty() {
        system_prompt.push('\n');
        system_prompt.push_str(&skills_md);
    }
    if !rendered_process_contexts.directives_markdown.is_empty() {
        system_prompt.push('\n');
        system_prompt.push_str(&rendered_process_contexts.directives_markdown);
    }

    let call_id = span_call_id.clone();
    let factory_id = format!("agent_hall:{}", profile.id);
    let ctx_inv_id = format!("{call_id}:context_read");
    let pc_ids: Vec<&str> = rendered_process_contexts
        .attached_specs
        .iter()
        .map(|s| s.id)
        .collect();
    let _ = events_tx.send(CategorizerEvent::FactoryCapabilityStarted {
        factory_id: factory_id.clone(),
        call_id: call_id.clone(),
        invocation_id: ctx_inv_id.clone(),
        capability_name: "context_read".to_string(),
        capability_kind: "contract".to_string(),
        arguments_summary: format!(
            "project={target_project_id} · trigger={trigger} · {} skill(s) · {} process_ctx · {} chars",
            loaded_skill_names.len(),
            pc_ids.len(),
            task_context.len()
        ),
    });
    let _ = events_tx.send(CategorizerEvent::FactoryCapabilityCompleted {
        factory_id: factory_id.clone(),
        call_id: call_id.clone(),
        invocation_id: ctx_inv_id,
        capability_name: "context_read".to_string(),
        capability_kind: "contract".to_string(),
        success: true,
        result_summary: {
            let mut parts = vec![format!("project `{target_project_id}`")];
            if !loaded_skill_names.is_empty() {
                parts.push(format!("skills [{}]", loaded_skill_names.join(", ")));
            }
            if !pc_ids.is_empty() {
                parts.push(format!("process_ctx [{}]", pc_ids.join(", ")));
            }
            if !rendered_process_contexts.auto_tools.is_empty() {
                parts.push(format!(
                    "auto_tools [{}]",
                    rendered_process_contexts.auto_tools.join(", ")
                ));
            }
            format!("loaded {}", parts.join(" · "))
        },
    });

    let acc_in_tokens = Arc::new(AtomicU64::new(0));
    let acc_out_tokens = Arc::new(AtomicU64::new(0));
    let last_model_seen: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let cached_hook =
        anvil_categorizer::CachedTokensHook::new(format!("anvil:specialist:{}", profile.id));
    let cached_counter = cached_hook.counter();

    let mut builder = Harness::builder(model.clone())
        .system_prompt(system_prompt)
        .hook(cached_hook)
        .hook(SpecialistToolVizHook::new(
            factory_id,
            call_id,
            events_tx.clone(),
            Arc::clone(&acc_in_tokens),
            Arc::clone(&acc_out_tokens),
            Arc::clone(&last_model_seen),
        ))
        .max_turns(if has_web_tools || has_browser_mcp {
            MAX_SPECIALIST_WEB_TURNS + if has_browser_mcp { 2 } else { 0 }
        } else {
            MAX_SPECIALIST_TURNS
        })
        .tool_timeout(Some(Duration::from_secs(90)));

    let _browser_mcp_keepalive = if let Some(session) = attached_browser_session {
        for hook in session.hooks {
            builder = builder.hook(ArcHookAdapter(hook));
        }
        for tool in session.tools {
            builder = builder.tool_arc(tool);
        }
        Some(session._keepalive)
    } else {
        None
    };

    let ws_opt: Option<PathBuf> = resolved_native_ws;

    if profile_allows_tool(profile, "git_diff")
        && let Some(ws) = ws_opt.clone()
    {
        builder = builder.tool_fn(
            ToolSpec::new(
                "git_diff",
                "Read-only git status, diff --stat, and bounded unified diff inside the project workspace.",
                json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": ["string", "null"], "description": "Optional relative file or directory path to scope git diff" }
                    },
                    "additionalProperties": false
                }),
            ),
            move |args: Value, _ctx: RunContext| {
                let ws = ws.clone();
                async move {
                    let path_filter = args["path"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let mut status_cmd = tokio::process::Command::new("git");
                    status_cmd
                        .args(["status", "--short", "--branch"])
                        .current_dir(&ws);
                    let status_out =
                        run_cmd_with_pgid_timeout(&mut status_cmd, Duration::from_secs(30)).await;
                    let mut diff_args = vec!["diff".to_string(), "--stat".to_string()];
                    if let Some(ref p) = path_filter {
                        diff_args.push("--".to_string());
                        diff_args.push(p.clone());
                    }
                    let mut stat_cmd = tokio::process::Command::new("git");
                    stat_cmd.args(&diff_args).current_dir(&ws);
                    let stat_out =
                        run_cmd_with_pgid_timeout(&mut stat_cmd, Duration::from_secs(30)).await;
                    let mut patch_args = vec!["diff".to_string(), "--no-color".to_string()];
                    if let Some(ref p) = path_filter {
                        patch_args.push("--".to_string());
                        patch_args.push(p.clone());
                    }
                    let mut patch_cmd = tokio::process::Command::new("git");
                    patch_cmd.args(&patch_args).current_dir(&ws);
                    let patch_out =
                        run_cmd_with_pgid_timeout(&mut patch_cmd, Duration::from_secs(30)).await;

                    let st_txt = status_out
                        .ok()
                        .and_then(|r| r.ok())
                        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                        .unwrap_or_default();
                    let stat_txt = stat_out
                        .ok()
                        .and_then(|r| r.ok())
                        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                        .unwrap_or_default();
                    let patch_txt = patch_out
                        .ok()
                        .and_then(|r| r.ok())
                        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                        .unwrap_or_default();
                    Ok(ToolOutput::text(format!(
                        "=== git status ===\n{}\n=== git diff --stat ===\n{}\n=== git diff ===\n{}",
                        st_txt.trim(),
                        stat_txt.trim(),
                        truncate_chars(patch_txt.trim(), 10_000)
                    )))
                }
            },
        );
    }

    if profile_allows_tool(profile, "read_file")
        && let Some(ws) = ws_opt.clone()
    {
        builder = builder.tool_fn(
            ToolSpec::new(
                "read_file",
                "Read a file strictly inside the project workspace (bounded to 16KB).",
                json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Relative file path inside workspace" }
                    },
                    "required": ["path"],
                    "additionalProperties": false
                }),
            ),
            move |args: Value, _ctx: RunContext| {
                let ws = ws.clone();
                async move {
                    let rel = args["path"].as_str().unwrap_or("");
                    let target = match resolve_safe_workspace_path(&ws, rel) {
                        Ok(p) => p,
                        Err(err) => return Ok(ToolOutput::error(err)),
                    };
                    match tokio::fs::read_to_string(&target).await {
                        Ok(content) => Ok(ToolOutput::text(truncate_chars(&content, MAX_READ_BYTES))),
                        Err(err) => Ok(ToolOutput::error(format!("failed to read `{rel}`: {err}"))),
                    }
                }
            },
        );
    }

    if profile_allows_tool(profile, "list_files")
        && let Some(ws) = ws_opt.clone()
    {
        builder = builder.tool_fn(
            ToolSpec::new(
                "list_files",
                "List tracked and untracked non-ignored files in the workspace (up to 200 paths).",
                json!({
                    "type": "object",
                    "properties": {
                        "prefix": { "type": ["string", "null"], "description": "Optional directory prefix filter (e.g. backend/)" }
                    },
                    "additionalProperties": false
                }),
            ),
            move |args: Value, _ctx: RunContext| {
                let ws = ws.clone();
                async move {
                    let prefix = args["prefix"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let mut cmd = tokio::process::Command::new("git");
                    cmd.args(["ls-files", "--cached", "--others", "--exclude-standard"])
                        .current_dir(&ws);
                    if let Some(ref p) = prefix {
                        cmd.arg("--").arg(p);
                    }
                    match run_cmd_with_pgid_timeout(&mut cmd, Duration::from_secs(30)).await {
                        Ok(Ok(out)) if out.status.success() => {
                            let lines: Vec<&str> = std::str::from_utf8(&out.stdout)
                                .unwrap_or("")
                                .lines()
                                .take(200)
                                .collect();
                            Ok(ToolOutput::text(if lines.is_empty() {
                                "(no matching files)".to_string()
                            } else {
                                lines.join("\n")
                            }))
                        }
                        Ok(Ok(out)) => Ok(ToolOutput::error(
                            String::from_utf8_lossy(&out.stderr).into_owned(),
                        )),
                        Ok(Err(err)) => Ok(ToolOutput::error(format!("list_files failed: {err}"))),
                        Err(()) => Ok(ToolOutput::error("list_files timed out after 30s")),
                    }
                }
            },
        );
    }

    if profile_allows_tool(profile, "grep")
        && let Some(ws) = ws_opt.clone()
    {
        builder = builder.tool_fn(
            ToolSpec::new(
                "grep",
                "Search for a pattern across files in the project workspace using git grep.",
                json!({
                    "type": "object",
                    "properties": {
                        "pattern": { "type": "string", "description": "Text or regex pattern to search for" },
                        "path": { "type": ["string", "null"], "description": "Optional relative file/directory scope" }
                    },
                    "required": ["pattern"],
                    "additionalProperties": false
                }),
            ),
            move |args: Value, _ctx: RunContext| {
                let ws = ws.clone();
                async move {
                    let pattern = args["pattern"].as_str().unwrap_or("").trim().to_string();
                    if pattern.is_empty() {
                        return Ok(ToolOutput::error("grep pattern must not be empty"));
                    }
                    let path_filter = args["path"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let mut cmd = tokio::process::Command::new("git");
                    cmd.args(["grep", "-n", "--no-color", "-E", &pattern])
                        .current_dir(&ws);
                    if let Some(ref p) = path_filter {
                        cmd.arg("--").arg(p);
                    }
                    match run_cmd_with_pgid_timeout(&mut cmd, Duration::from_secs(30)).await {
                        Ok(Ok(out)) => {
                            let stdout = String::from_utf8_lossy(&out.stdout);
                            let lines: Vec<&str> = stdout.lines().take(80).collect();
                            if lines.is_empty() {
                                Ok(ToolOutput::text("(no matches)".to_string()))
                            } else {
                                Ok(ToolOutput::text(truncate_chars(&lines.join("\n"), 8000)))
                            }
                        }
                        Ok(Err(err)) => Ok(ToolOutput::error(format!("grep failed: {err}"))),
                        Err(()) => Ok(ToolOutput::error("grep timed out after 30s")),
                    }
                }
            },
        );
    }

    if profile_allows_tool(profile, "run_check_command")
        && !profile.allowed_commands.is_empty()
        && let Some(ws) = ws_opt
    {
        let allowed_cmds = profile.allowed_commands.clone();
        let recorded_cmds = Arc::clone(&commands_run);
        builder = builder.tool_fn(
            ToolSpec::new(
                "run_check_command",
                format!(
                    "Run one allowlisted deterministic verification command inside the workspace (allowed prefixes: {}).",
                    allowed_cmds.join(", ")
                ),
                json!({
                    "type": "object",
                    "properties": {
                        "command": { "type": "string", "description": "Exact allowlisted verification command (no shell pipes or redirects)" }
                    },
                    "required": ["command"],
                    "additionalProperties": false
                }),
            ),
            move |args: Value, _ctx: RunContext| {
                let ws = ws.clone();
                let allowed_cmds = allowed_cmds.clone();
                let recorded_cmds = Arc::clone(&recorded_cmds);
                async move {
                    let raw_cmd = args["command"].as_str().unwrap_or("").trim().to_string();
                    let argv = match validate_allowed_command(&raw_cmd, &allowed_cmds) {
                        Ok(v) => v,
                        Err(err) => return Ok(ToolOutput::error(err)),
                    };
                    let mut cmd = tokio::process::Command::new(&argv[0]);
                    cmd.args(&argv[1..]).current_dir(&ws);
                    let output = match run_cmd_with_pgid_timeout(
                        &mut cmd,
                        Duration::from_secs(CMD_TIMEOUT_SECS),
                    )
                    .await
                    {
                        Ok(Ok(out)) => out,
                        Ok(Err(err)) => {
                            let rec = SpecialistCommandOutcome {
                                command: raw_cmd.clone(),
                                exit_code: -1,
                                passed: false,
                                output_excerpt: format!("spawn error: {err}"),
                            };
                            recorded_cmds.lock().unwrap().push(rec);
                            return Ok(ToolOutput::error(format!("failed to execute `{raw_cmd}`: {err}")));
                        }
                        Err(()) => {
                            let rec = SpecialistCommandOutcome {
                                command: raw_cmd.clone(),
                                exit_code: -1,
                                passed: false,
                                output_excerpt: format!("timed out after {CMD_TIMEOUT_SECS}s"),
                            };
                            recorded_cmds.lock().unwrap().push(rec);
                            return Ok(ToolOutput::error(format!(
                                "command `{raw_cmd}` timed out after {CMD_TIMEOUT_SECS}s"
                            )));
                        }
                    };
                    let exit_code = output.status.code().unwrap_or(-1);
                    let passed = output.status.success();
                    let combined = format!(
                        "{}{}",
                        String::from_utf8_lossy(&output.stdout),
                        String::from_utf8_lossy(&output.stderr)
                    );
                    let excerpt = truncate_chars(combined.trim(), MAX_CMD_OUTPUT_CHARS);
                    recorded_cmds.lock().unwrap().push(SpecialistCommandOutcome {
                        command: raw_cmd.clone(),
                        exit_code,
                        passed,
                        output_excerpt: excerpt.clone(),
                    });
                    Ok(ToolOutput::text(format!(
                        "exit_code={exit_code} passed={passed}\n{excerpt}"
                    )))
                }
            },
        );
    }

    if profile_allows_tool(profile, "web_search") {
        builder = builder.tool_fn(
            ToolSpec::new(
                "web_search",
                "Read-only public internet search returning titles, direct URLs, and snippets (use web_fetch to inspect primary pages and verify terms/APIs).",
                json!({
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "Search query for public web sources, registries, documentation, or datasets" },
                        "limit": { "type": ["integer", "null"], "description": "Maximum results to return (1-10, default 6)" }
                    },
                    "required": ["query"],
                    "additionalProperties": false
                }),
            ),
            move |args: Value, _ctx: RunContext| async move {
                let query = args["query"].as_str().unwrap_or("").trim().to_string();
                let limit = args["limit"].as_u64().unwrap_or(6) as usize;
                match run_web_search(&query, limit).await {
                    Ok((provider, hits)) => {
                        if hits.is_empty() {
                            return Ok(ToolOutput::text(format!(
                                "No public search results found via {provider} for query: {query}"
                            )));
                        }
                        let mut out = format!(
                            "Web search via {provider} ({} result(s)) at {}:\n",
                            hits.len(),
                            chrono::Utc::now().to_rfc3339()
                        );
                        for (idx, h) in hits.iter().enumerate() {
                            out.push_str(&format!("{}. {} — {}\n", idx + 1, h.title, h.url));
                            if !h.snippet.is_empty() {
                                out.push_str(&format!("   {}\n", h.snippet));
                            }
                        }
                        Ok(ToolOutput::text(out))
                    }
                    Err(e) => Ok(ToolOutput::error(format!("web_search failed: {e}"))),
                }
            },
        );
    }

    if profile_allows_tool(profile, "web_fetch") {
        builder = builder.tool_fn(
            ToolSpec::new(
                "web_fetch",
                "Read-only HTTP GET of a public http/https URL (blocks local/private IPs; strips HTML boilerplate into readable text or returns bounded JSON/text).",
                json!({
                    "type": "object",
                    "properties": {
                        "url": { "type": "string", "description": "Public http:// or https:// URL to fetch and read" },
                        "max_chars": { "type": ["integer", "null"], "description": "Optional character cap (500-12000, default 8000)" }
                    },
                    "required": ["url"],
                    "additionalProperties": false
                }),
            ),
            move |args: Value, _ctx: RunContext| async move {
                let url = args["url"].as_str().unwrap_or("").trim().to_string();
                let max_chars = args["max_chars"].as_u64().unwrap_or(8_000) as usize;
                match run_web_fetch(&url, max_chars).await {
                    Ok(text) => Ok(ToolOutput::text(text)),
                    Err(e) => Ok(ToolOutput::error(format!("web_fetch failed: {e}"))),
                }
            },
        );
    }

    {
        let proposed_ref = Arc::clone(&proposed_items);
        builder = builder.tool_fn(
            ToolSpec::new(
                "propose_work_item",
                "Propose a structured work item packet for the Project Manager's Internal Input Port (the PM decides whether to enqueue and dispatch the target builder harness with the requested skills/access).",
                json!({
                    "type": "object",
                    "properties": {
                        "title": { "type": "string", "description": "Concise title for the proposed work item" },
                        "prompt": { "type": "string", "description": "Complete self-contained directive for the target builder harness (referencing completed work history/files)" },
                        "priority": { "type": ["integer", "null"], "description": "Optional integer priority (default 0)" },
                        "target_harness": { "type": ["string", "null"], "enum": ["pi", "codex", "claude", "agy", "master", null], "description": "Required or recommended coding builder harness (e.g. 'master', 'agy', 'codex', 'claude')" },
                        "required_model": { "type": ["string", "null"], "description": "Optional specific model that the Project Manager MUST oblige when dispatching (e.g. 'gemini-4-neon-high', 'claude-opus-5-6', 'gpt-6.2-sol')" },
                        "access": { "type": ["string", "null"], "enum": ["read_write", "read_only", null], "description": "Recommended lease access ('read_only' for reviews/grilling, 'read_write' for code changes)" },
                        "skills": { "type": ["array", "null"], "items": { "type": "string" }, "description": "Explicit skill names to compose onto the target builder (e.g. ['grill-me'])" },
                        "owned_paths": { "type": ["array", "null"], "items": { "type": "string" }, "description": "Optional owned_paths when access is read_write" },
                        "role": { "type": ["string", "null"], "description": "Optional builder role label (e.g. 'griller', 'reviewer')" }
                    },
                    "required": ["title", "prompt"],
                    "additionalProperties": false
                }),
            ),
            move |args: Value, _ctx: RunContext| {
                let proposed_ref = Arc::clone(&proposed_ref);
                async move {
                    let title = args["title"].as_str().unwrap_or("").trim().to_string();
                    let prompt = args["prompt"].as_str().unwrap_or("").trim().to_string();
                    if title.is_empty() || prompt.is_empty() {
                        return Ok(ToolOutput::error(
                            "propose_work_item requires non-empty `title` and `prompt`",
                        ));
                    }
                    let priority = args["priority"].as_i64().unwrap_or(0) as i32;
                    let target_harness = args["target_harness"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let required_model = args["required_model"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let access = args["access"].as_str().and_then(LeaseAccess::parse_loose);
                    let skills: Vec<String> = args["skills"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| v.as_str().map(str::trim))
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    let owned_paths: Vec<String> = args["owned_paths"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| v.as_str().map(str::trim))
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    let role = args["role"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let item = ProposedWorkItem {
                        title: title.clone(),
                        prompt,
                        priority,
                        target_harness: target_harness.clone(),
                        required_model: required_model.clone(),
                        access,
                        skills: skills.clone(),
                        owned_paths,
                        role,
                    };
                    proposed_ref.lock().unwrap().push(item);
                    Ok(ToolOutput::text(format!(
                        "Queued proposed work packet for Project Manager: \"{title}\" (harness={}, model={}, skills=[{}]). Remember to call `submit_report` when done.",
                        target_harness.as_deref().unwrap_or("default"),
                        required_model.as_deref().unwrap_or("default"),
                        skills.join(", ")
                    )))
                }
            },
        );
    }

    // --- Auto-Registered Process Context Tools (`pm-confer` -> `ask_project_manager`,
    //     `schedule-self-tune` -> `tune_schedule`) ---
    if rendered_process_contexts.has_auto_tool("ask_project_manager")
        && let Some(ref deps) = runtime_deps
    {
        let pm_model = model.clone();
        let pid_ro = target_project_id.clone();
        let prof_id_ro = profile.id.clone();
        let reg_ro = deps.registry.clone();
        let workers_ro = deps.workers.clone();
        let ev_tx_ro = events_tx.clone();
        builder = builder.tool_fn(
            ToolSpec::new(
                "ask_project_manager",
                "Confer directly with a simultaneous, NON-BLOCKING Read-Only Project Manager side-thread carrying the PM's live project context, KB, active leases, and stack state. Never blocks the working Project Manager or builders.",
                json!({
                    "type": "object",
                    "properties": {
                        "question": {
                            "type": "string",
                            "description": "Focused question for the read-only Project Manager side-thread (e.g. checking a KB design decision, stack priority, or whether a deviation is intentional)."
                        }
                    },
                    "required": ["question"],
                    "additionalProperties": false
                }),
            ),
            move |args: Value, _ctx: RunContext| {
                let pm_model = pm_model.clone();
                let pid_ro = pid_ro.clone();
                let prof_id_ro = prof_id_ro.clone();
                let reg_ro = reg_ro.clone();
                let workers_ro = workers_ro.clone();
                let ev_tx_ro = ev_tx_ro.clone();
                async move {
                    let question = args["question"].as_str().unwrap_or("").trim();
                    if question.is_empty() {
                        return Ok(ToolOutput::error(
                            "ask_project_manager requires a non-empty `question`",
                        ));
                    }
                    match run_readonly_pm_consult(
                        pm_model,
                        &pid_ro,
                        &prof_id_ro,
                        question,
                        &reg_ro,
                        workers_ro.as_ref(),
                        &ev_tx_ro,
                    )
                    .await
                    {
                        Ok(out) => Ok(ToolOutput::text(format!(
                            "[Read-Only PM Side-Thread `{}`]\n{}",
                            out.consult_id, out.answer
                        ))),
                        Err(e) => Ok(ToolOutput::error(e)),
                    }
                }
            },
        );
    }

    if rendered_process_contexts.has_auto_tool("tune_schedule")
        && let Some(ref deps) = runtime_deps
        && let Some(calling_task_id) = deps.calling_schedule_id.clone()
    {
        let reg = deps.registry.clone();
        let pid_check = target_project_id.clone();
        let prof_id_check = profile.id.clone();
        builder = builder.tool_fn(
            ToolSpec::new(
                "tune_schedule",
                "Self-improve your own calling Global Scheduler interval when you notice you are being pinged too aggressively (e.g. backing off a 15s interval to 45s or 60s) or pause it if no longer needed. Strictly scoped to the calling schedule that woke you.",
                json!({
                    "type": "object",
                    "properties": {
                        "action": {
                            "type": "string",
                            "enum": ["update_interval", "pause"],
                            "description": "Whether to adjust the recurring interval cadence or pause this schedule."
                        },
                        "interval_secs": {
                            "type": ["integer", "null"],
                            "description": "New recurring interval in seconds (30..=86400, max 4x per step; required when action='update_interval')."
                        },
                        "reason": {
                            "type": "string",
                            "description": "Concise self-improvement rationale explaining why the cadence is being adjusted."
                        }
                    },
                    "required": ["action", "reason"],
                    "additionalProperties": false
                }),
            ),
            move |args: Value, _ctx: RunContext| {
                let reg = reg.clone();
                let calling_task_id = calling_task_id.clone();
                let pid_check = pid_check.clone();
                let prof_id_check = prof_id_check.clone();
                async move {
                    let action = args["action"].as_str().unwrap_or("").trim();
                    let reason = args["reason"].as_str().unwrap_or("").trim();
                    let raw_secs = args["interval_secs"].as_u64();
                    match apply_schedule_self_tune(
                        &reg,
                        &calling_task_id,
                        &pid_check,
                        &prof_id_check,
                        action,
                        raw_secs,
                        reason,
                    )
                    .await
                    {
                        Ok(msg) => Ok(ToolOutput::text(msg)),
                        Err(err) => Ok(ToolOutput::error(err)),
                    }
                }
            },
        );
    }

    if rendered_process_contexts.has_auto_tool("search_past_chats")
        && let Some(ref deps) = runtime_deps
        && let Some(hist) = deps.history.clone()
    {
        let exclude_dest = deps.active_destination.clone();
        builder = builder.tool_fn(
            search_past_chats_tool_spec(),
            move |args: Value, _ctx: RunContext| {
                let hist = Arc::clone(&hist);
                let exclude_dest = exclude_dest.clone();
                async move {
                    let query = args["query"].as_str().unwrap_or("").trim().to_string();
                    if query.is_empty() {
                        return Ok(ToolOutput::error("query must not be empty"));
                    }
                    let chat_id = args["chat_id"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let limit = args["limit"].as_u64().unwrap_or(8).clamp(1, 20) as usize;
                    let exclude = if chat_id.is_some() {
                        None
                    } else {
                        exclude_dest.as_deref()
                    };
                    match hist
                        .search_archive(&query, chat_id.as_deref(), exclude, limit)
                        .await
                    {
                        Ok(hits) => Ok(ToolOutput::text(format_archive_search_hits(&query, &hits))),
                        Err(e) => Ok(ToolOutput::error(format!("search_past_chats failed: {e}"))),
                    }
                }
            },
        );
    }

    {
        let submitted_ref = Arc::clone(&submitted);
        builder = builder.tool_fn(
            ToolSpec::new(
                "submit_report",
                "Submit your final structured findings back to the Project Manager (hub-and-spoke).",
                json!({
                    "type": "object",
                    "properties": {
                        "outcome": { "type": "string", "enum": ["noop", "pass", "findings", "escalate"] },
                        "summary": { "type": "string", "description": "Concise 1-3 sentence conclusion" },
                        "findings": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Concrete issues, missed checklist items, or proof/spec gaps (empty when pass)"
                        },
                        "suggested_next_step": {
                            "type": ["string", "null"],
                            "description": "Recommended action for the Project Manager (e.g. steer codex / safe to settle)"
                        }
                    },
                    "required": ["outcome", "summary", "findings"],
                    "additionalProperties": false
                }),
            ),
            move |args: Value, _ctx: RunContext| {
                let submitted_ref = Arc::clone(&submitted_ref);
                async move {
                    let outcome = args["outcome"]
                        .as_str()
                        .unwrap_or("findings")
                        .trim()
                        .to_ascii_lowercase();
                    let summary = args["summary"].as_str().unwrap_or("").trim().to_string();
                    let findings: Vec<String> = args["findings"]
                        .as_array()
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str().map(str::trim))
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    let suggested_next_step = args["suggested_next_step"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    *submitted_ref.lock().unwrap() = Some(SubmittedVerdict {
                        outcome: outcome.clone(),
                        summary,
                        findings,
                        suggested_next_step,
                    });
                    Ok(ToolOutput::text(format!(
                        "Report submitted to Project Manager (outcome={outcome})."
                    )))
                }
            },
        );
    }

    let mut user_prompt = format!(
        "## Trigger: {trigger}\n\
         Project: `{target_project_id}`\n\
         Target builder harness: {}\n\n\
         ## Context / Request From Project Manager\n{}\n",
        target_harness.as_deref().unwrap_or("(unspecified)"),
        task_context.trim()
    );
    if !rendered_process_contexts.live_context_markdown.is_empty() {
        user_prompt.push('\n');
        user_prompt.push_str(&rendered_process_contexts.live_context_markdown);
    }

    let configured_model = {
        let name = model.name().trim();
        if name.is_empty() {
            profile.model.clone()
        } else {
            Some(name.to_string())
        }
    };
    let report = match builder.build() {
        Ok(harness) => match harness.run(user_prompt).await {
            Ok(run_out) => {
                let cmds = commands_run.lock().unwrap().clone();
                let proposed = proposed_items.lock().unwrap().clone();
                let any_cmd_failed = cmds.iter().any(|c| !c.passed);
                let verdict = submitted.lock().unwrap().clone();
                let used_in = run_out
                    .usage
                    .input_tokens
                    .max(acc_in_tokens.load(Ordering::Relaxed));
                let used_out = run_out
                    .usage
                    .output_tokens
                    .max(acc_out_tokens.load(Ordering::Relaxed));
                let used_cached = cached_counter.load(Ordering::SeqCst).min(used_in);
                let resolved_model = response_model(&run_out.final_message)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| last_model_seen.lock().ok().and_then(|g| g.clone()))
                    .or_else(|| configured_model.clone());
                match verdict {
                    Some(v) => {
                        let outcome = if any_cmd_failed && v.outcome == "pass" {
                            "findings".to_string()
                        } else {
                            v.outcome
                        };
                        SpecialistAgentReport {
                            profile_id: profile.id.clone(),
                            profile_name: profile.name.clone(),
                            project_id: target_project_id.clone(),
                            trigger: trigger.to_string(),
                            access: effective_access,
                            target_harness: target_harness.clone(),
                            outcome,
                            summary: if v.summary.is_empty() {
                                run_out.final_message.content.trim().to_string()
                            } else {
                                v.summary
                            },
                            findings: v.findings,
                            suggested_next_step: v.suggested_next_step,
                            commands_run: cmds,
                            skills_loaded: loaded_skill_names.clone(),
                            proposed_work_items: proposed,
                            model: resolved_model,
                            input_tokens: used_in,
                            output_tokens: used_out,
                            cached_input_tokens: used_cached,
                        }
                    }
                    None => {
                        let trimmed_content = run_out.final_message.content.trim();
                        if trimmed_content.is_empty() && cmds.is_empty() && proposed.is_empty() {
                            SpecialistAgentReport {
                                profile_id: profile.id.clone(),
                                profile_name: profile.name.clone(),
                                project_id: target_project_id.clone(),
                                trigger: trigger.to_string(),
                                access: effective_access,
                                target_harness: target_harness.clone(),
                                outcome: "error".to_string(),
                                summary: "Specialist produced empty output without a structured verdict."
                                    .to_string(),
                                findings: vec![
                                    "empty specialist output (missing structured verdict)"
                                        .to_string(),
                                ],
                                suggested_next_step: Some(
                                    "Inspect specialist logs or re-run this specialist."
                                        .to_string(),
                                ),
                                commands_run: cmds,
                                skills_loaded: loaded_skill_names.clone(),
                                proposed_work_items: proposed,
                                model: resolved_model,
                                input_tokens: used_in,
                                output_tokens: used_out,
                                cached_input_tokens: used_cached,
                            }
                        } else {
                            SpecialistAgentReport {
                                profile_id: profile.id.clone(),
                                profile_name: profile.name.clone(),
                                project_id: target_project_id.clone(),
                                trigger: trigger.to_string(),
                                access: effective_access,
                                target_harness: target_harness.clone(),
                                outcome: if any_cmd_failed || !proposed.is_empty() {
                                    "findings".to_string()
                                } else {
                                    "pass".to_string()
                                },
                                summary: truncate_chars(trimmed_content, 600),
                                findings: cmds
                                    .iter()
                                    .filter(|c| !c.passed)
                                    .map(|c| {
                                        format!(
                                            "Command `{}` failed (exit {})",
                                            c.command, c.exit_code
                                        )
                                    })
                                    .collect(),
                                suggested_next_step: None,
                                commands_run: cmds,
                                skills_loaded: loaded_skill_names.clone(),
                                proposed_work_items: proposed,
                                model: resolved_model,
                                input_tokens: used_in,
                                output_tokens: used_out,
                                cached_input_tokens: used_cached,
                            }
                        }
                    }
                }
            }
            Err(err) => {
                let err_in = acc_in_tokens.load(Ordering::Relaxed);
                SpecialistAgentReport {
                    profile_id: profile.id.clone(),
                    profile_name: profile.name.clone(),
                    project_id: target_project_id.clone(),
                    trigger: trigger.to_string(),
                    access: effective_access,
                    target_harness: target_harness.clone(),
                    outcome: "error".to_string(),
                    summary: format!("Specialist agent run failed: {err}"),
                    findings: vec![err.to_string()],
                    suggested_next_step: Some(
                        "Inspect specialist error or re-invoke manually".into(),
                    ),
                    commands_run: commands_run.lock().unwrap().clone(),
                    skills_loaded: loaded_skill_names.clone(),
                    proposed_work_items: proposed_items.lock().unwrap().clone(),
                    model: last_model_seen
                        .lock()
                        .ok()
                        .and_then(|g| g.clone())
                        .or_else(|| configured_model.clone()),
                    input_tokens: err_in,
                    output_tokens: acc_out_tokens.load(Ordering::Relaxed),
                    cached_input_tokens: cached_counter.load(Ordering::SeqCst).min(err_in),
                }
            }
        },
        Err(err) => SpecialistAgentReport {
            profile_id: profile.id.clone(),
            profile_name: profile.name.clone(),
            project_id: target_project_id.clone(),
            trigger: trigger.to_string(),
            access: effective_access,
            target_harness: target_harness.clone(),
            outcome: "error".to_string(),
            summary: format!("Failed to build specialist harness: {err}"),
            findings: vec![err.to_string()],
            suggested_next_step: None,
            commands_run: Vec::new(),
            skills_loaded: loaded_skill_names.clone(),
            proposed_work_items: Vec::new(),
            model: configured_model,
            input_tokens: 0,
            output_tokens: 0,
            cached_input_tokens: 0,
        },
    };

    let _ = events_tx.send(CategorizerEvent::SpecialistAgentUpdated {
        call_id: Some(span_call_id),
        requested_model: profile.model.clone(),
        project_id: target_project_id.to_string(),
        profile_id: profile.id.clone(),
        profile_name: profile.name.clone(),
        trigger: trigger.to_string(),
        access: effective_access.as_str().to_string(),
        status: report.outcome.clone(),
        target_harness: report.target_harness.clone(),
        skills: report.skills_loaded.clone(),
        summary: report.summary.clone(),
        findings: report.findings.clone(),
        model: report.model.clone(),
        input_tokens: report.input_tokens,
        output_tokens: report.output_tokens,
    });

    report
}

/// Canonical self-tuning guard shared by BOTH the in-process `tune_schedule` tool AND
/// external-harness `tune_schedule_interval_secs` verdicts so neither path can bypass scope,
/// reason, global-schedule protection, range clamps (`30..=86_400s`), or anti-oscillation step caps (`4x`).
async fn apply_schedule_self_tune(
    reg: &ProjectRegistry,
    calling_task_id: &str,
    expected_project_id: &ProjectId,
    expected_profile_id: &str,
    action: &str,
    raw_interval_secs: Option<u64>,
    raw_reason: &str,
) -> std::result::Result<String, String> {
    let reason = raw_reason.trim();
    if reason.is_empty() {
        return Err("tune_schedule requires a non-empty `reason`".to_string());
    }
    let mut task = reg
        .get_scheduled_task(calling_task_id)
        .await
        .map_err(|e| format!("failed to read calling schedule `{calling_task_id}`: {e}"))?
        .ok_or_else(|| {
            format!(
                "calling schedule `{calling_task_id}` no longer exists (already cancelled or removed)"
            )
        })?;
    if task.is_global() {
        return Err(
            "scope violation: global (*) fleet-wide schedules are managed globally and cannot be paused or retuned from a single project wake"
                .to_string(),
        );
    }
    if &task.project_id != expected_project_id {
        return Err(
            "scope violation: cannot tune a schedule belonging to another project".to_string(),
        );
    }
    if let ScheduleTarget::RunAgent { ref profile_id, .. } = task.target
        && profile_id != expected_profile_id
    {
        return Err(
            "scope violation: cannot tune a schedule targeting a different agent".to_string(),
        );
    }
    let now = chrono::Utc::now();
    match action {
        "update_interval" => {
            let Some(raw_secs) = raw_interval_secs else {
                return Err(
                    "tune_schedule(action='update_interval') requires integer `interval_secs`"
                        .to_string(),
                );
            };
            let prev_secs = match task.schedule {
                ScheduleKind::Interval { interval_secs, .. } => interval_secs,
                ScheduleKind::OneShot { .. } => 0,
            };
            let bounded = clamp_self_tune_interval_secs(prev_secs, raw_secs);
            let next_run_at = now + chrono::Duration::seconds(bounded as i64);
            task.schedule = ScheduleKind::Interval {
                interval_secs: bounded,
                next_run_at,
            };
            task.skip_if_unchanged = true;
            task.consecutive_noops = 0;
            task.last_tuned_reason = Some(reason.to_string());
            task.updated_at = now;
            let saved = reg
                .upsert_scheduled_task_with_action(task, "self_tuned")
                .await
                .map_err(|e| format!("failed to save tuned schedule: {e}"))?;
            Ok(format!(
                "Self-tuned schedule `{}` interval from {}s -> {}s (next run: {}). Reason: {}",
                saved.id,
                prev_secs,
                bounded,
                next_run_at.to_rfc3339(),
                reason
            ))
        }
        "pause" => {
            task.enabled = false;
            task.last_tuned_reason = Some(reason.to_string());
            task.updated_at = now;
            let saved = reg
                .upsert_scheduled_task_with_action(task, "self_tuned")
                .await
                .map_err(|e| format!("failed to pause schedule: {e}"))?;
            Ok(format!(
                "Paused calling schedule `{}`. Reason: {}",
                saved.id, reason
            ))
        }
        other => Err(format!(
            "unsupported tune_schedule action '{other}' (expected update_interval|pause)"
        )),
    }
}

/// Clamp autonomous cadence self-tuning into `30..=86_400s` with at most a 4x step change per wake
/// (prevents a single flaky run from jumping a 60s monitor straight to 24h or vice versa).
fn clamp_self_tune_interval_secs(prev_secs: u64, requested_secs: u64) -> u64 {
    let hard = requested_secs.clamp(30, 86_400);
    if prev_secs == 0 {
        return hard;
    }
    let min_step = (prev_secs / 4).max(30);
    let max_step = prev_secs.saturating_mul(4).min(86_400);
    hard.clamp(min_step, max_step)
}

/// Run a subprocess inside its own Unix process group with a strict timeout, ensuring that
/// timeout or future cancellation terminates the entire child process group (no orphaned grandchildren).
async fn run_cmd_with_pgid_timeout(
    cmd: &mut tokio::process::Command,
    timeout: Duration,
) -> std::result::Result<std::io::Result<std::process::Output>, ()> {
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    anvil_cli_runtime::configure_process_group(cmd);
    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return Ok(Err(e)),
    };
    let mut pg_guard = anvil_cli_runtime::ProcessGroupKillGuard::new(child.id());
    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(res) => {
            pg_guard.disarm();
            Ok(res)
        }
        Err(_) => {
            drop(pg_guard);
            Err(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_allowlisted_commands_and_blocks_shell_injection() {
        let allowed = vec!["lake build".to_string(), "cargo clippy".to_string()];
        assert_eq!(
            validate_allowed_command("lake build Specs.Flags", &allowed).unwrap(),
            vec!["lake", "build", "Specs.Flags"]
        );
        assert!(validate_allowed_command("cargo clippy --all-targets", &allowed).is_ok());
        assert!(validate_allowed_command("rm -rf /", &allowed).is_err());
        assert!(validate_allowed_command("lake build && rm -rf /", &allowed).is_err());
        assert!(validate_allowed_command("lake build; cat /etc/passwd", &allowed).is_err());
    }

    #[test]
    fn validates_public_http_urls_and_blocks_ssrf_targets() {
        assert!(validate_public_http_url("https://api.gleif.org/api/v1/lei-records").is_ok());
        assert!(validate_public_http_url("http://data.brreg.no/enhetsregisteret/api").is_ok());
        assert!(validate_public_http_url("file:///etc/passwd").is_err());
        assert!(validate_public_http_url("http://127.0.0.1:4180/v1/health").is_err());
        assert!(validate_public_http_url("http://localhost:4177/api/state").is_err());
        assert!(validate_public_http_url("http://169.254.169.254/latest/meta-data/").is_err());
        assert!(validate_public_http_url("http://10.0.0.1/admin").is_err());
        assert!(validate_public_http_url("http://192.168.1.5/").is_err());
        assert!(validate_public_http_url("http://[::1]:4180/").is_err());
    }

    #[test]
    fn strips_html_boilerplate_cleanly() {
        let sample = r#"
            <html><head><title>GLEIF API</title><style>body{color:red}</style></head>
            <body>
              <script>window.__secret = 1;</script>
              <h1>GLEIF Open Data</h1>
              <p>Free &amp; open CC0 business registry data.</p>
            </body></html>
        "#;
        let text = html_to_readable_text(sample);
        assert!(text.contains("GLEIF Open Data"));
        assert!(text.contains("Free & open CC0 business registry data."));
        assert!(!text.contains("__secret"));
        assert!(!text.contains("color:red"));
    }

    #[test]
    fn web_tools_are_strictly_opt_in_via_allowed_tools() {
        let default_profile = AgentProfile::new_global("auditor", "Auditor", "Local audit", "Audit");
        assert!(profile_allows_tool(&default_profile, "read_file"));
        assert!(!profile_allows_tool(&default_profile, "web_search"));
        assert!(!profile_allows_tool(&default_profile, "web_fetch"));
        assert!(!profile_allows_tool(&default_profile, "browseros"));

        let web_profile = AgentProfile::new_global("researcher", "Researcher", "Web research", "Research")
            .with_allowed_tools(["web_search", "web_fetch", "browseros", "read_file"]);
        assert!(profile_allows_tool(&web_profile, "web_search"));
        assert!(profile_allows_tool(&web_profile, "web_fetch"));
        assert!(profile_allows_tool(&web_profile, "browseros"));
        assert!(profile_allows_tool(&web_profile, "read_file"));
        assert!(!profile_allows_tool(&web_profile, "git_diff"));
    }

    #[test]
    fn parses_openai_responses_sse_web_search_results_and_filters_unsafe_urls() {
        let sse = concat!(
            "event: response.web_search_call.completed\n",
            "data: {\"type\":\"response.web_search_call.completed\"}\n",
            "data: {\"type\":\"response.output_text.done\",\"text\":\"[{\\\"title\\\":\\\"Brreg Enhetsregisteret API\\\",\\\"url\\\":\\\"https://data.brreg.no/enhetsregisteret/api/docs/index.html\\\",\\\"snippet\\\":\\\"Official NLOD 2.0 open business registry API.\\\"},{\\\"title\\\":\\\"Blocked Local\\\",\\\"url\\\":\\\"http://127.0.0.1:4180/v1/health\\\",\\\"snippet\\\":\\\"must be rejected\\\"}]\"}\n",
            "event: response.completed\n"
        );
        let hits = parse_openai_responses_web_search_output(sse, 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "Brreg Enhetsregisteret API");
        assert_eq!(
            hits[0].url,
            "https://data.brreg.no/enhetsregisteret/api/docs/index.html"
        );
        assert!(hits[0].snippet.contains("NLOD 2.0"));
    }

    #[test]
    fn agent_profile_resolves_any_harness_and_model_cleanly() {
        let p_claude = AgentProfile::new_global("scout-eu", "EU Scout", "EU registries", "Check EU")
            .with_harness(Some(HarnessKind::Claude));
        assert_eq!(p_claude.effective_harness(), Some(HarnessKind::Claude));
        assert_eq!(
            p_claude.effective_model_for_harness(HarnessKind::Claude),
            "claude-haiku-5-5"
        );

        let p_agy_3p = AgentProfile::new_global("scout-3p", "3P Scout", "3P research", "Research")
            .with_model("claude-sonnet-5-5-low");
        assert_eq!(p_agy_3p.effective_harness(), Some(HarnessKind::Agy));
        assert_eq!(
            p_agy_3p.effective_model_for_harness(HarnessKind::Agy),
            "claude-sonnet-5-5-low"
        );

        let p_pi = AgentProfile::new_global("scout-ext", "Ultra Ext", "APAC research", "Research")
            .with_model("google-ai-ultra/gemini-3.5-flash-lite");
        assert_eq!(p_pi.effective_harness(), Some(HarnessKind::Pi));
        assert_eq!(
            p_pi.effective_model_for_harness(HarnessKind::Pi),
            "google-ai-ultra/gemini-3.5-flash-lite"
        );

        let p_prefixed =
            AgentProfile::new_global("scout-pref", "Prefixed", "Claude research", "Research")
                .with_model("claude:claude-opus-5-5:high");
        assert_eq!(p_prefixed.effective_harness(), Some(HarnessKind::Claude));
        assert_eq!(
            p_prefixed.effective_model_for_harness(HarnessKind::Claude),
            "claude-opus-5-5:high"
        );

        let p_native =
            AgentProfile::new_global("scout-native", "Native", "OpenAI research", "Research")
                .with_model("gpt-6-luna");
        assert_eq!(p_native.effective_harness(), None);
    }

    #[test]
    fn parses_ephemeral_specialist_json_verdict_and_prose_fallback() {
        let raw = r#"Checked primary sources via BrowserOS neo.

```json
{
  "outcome": "findings",
  "summary": "Verified UK Companies House bulk CSV under OGL v3.0.",
  "findings": ["https://download.companieshouse.gov.uk/en_output.html (OGL v3.0)"],
  "suggested_next_step": "Ingest UK Tier 1-2 corporate groups.",
  "proposed_work_items": [
    {
      "title": "Ingest UK Companies House bulk snapshot",
      "prompt": "Wire OGL v3.0 UK Companies House CSV into world-economy-ingest.",
      "priority": 7,
      "harness": "master",
      "access": "read_write"
    }
  ],
  "tune_schedule_interval_secs": 1800,
  "tune_schedule_reason": "Calm cadence after bulk source discovery"
}
```
"#;
        let parsed = parse_ephemeral_specialist_verdict(raw);
        assert_eq!(parsed.outcome, "findings");
        assert!(parsed.summary.contains("UK Companies House"));
        assert_eq!(parsed.findings.len(), 1);
        assert_eq!(parsed.proposed_work_items.len(), 1);
        assert_eq!(
            parsed.proposed_work_items[0].target_harness.as_deref(),
            Some("master")
        );
        assert_eq!(parsed.tune_schedule_interval_secs, Some(1800));

        let prose = parse_ephemeral_specialist_verdict("Found 2 new public registries in Japan.");
        assert_eq!(prose.outcome, "findings");
        assert!(prose.summary.contains("Japan"));
        assert_eq!(prose.findings.len(), 1);

        let empty = parse_ephemeral_specialist_verdict("   ");
        assert_eq!(empty.outcome, "error");
    }

    #[test]
    fn schedule_self_tune_clamps_range_and_enforces_4x_step_cap() {
        assert_eq!(clamp_self_tune_interval_secs(60, 10), 30);
        assert_eq!(clamp_self_tune_interval_secs(60, 86_400), 240);
        assert_eq!(clamp_self_tune_interval_secs(3600, 60), 900);
        assert_eq!(clamp_self_tune_interval_secs(300, 600), 600);
        assert_eq!(clamp_self_tune_interval_secs(0, 5), 30);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_cmd_with_pgid_timeout_kills_grandchild_process_group() {
        let pid_file = std::env::temp_dir().join(format!(
            "anvil-spec-pgid-{}.pid",
            uuid::Uuid::new_v4()
        ));
        let script = format!(
            "sleep 30 &\necho $! > {}\nwait\n",
            pid_file.display()
        );
        let mut cmd = tokio::process::Command::new("sh");
        cmd.arg("-c").arg(script);
        let res = run_cmd_with_pgid_timeout(&mut cmd, Duration::from_millis(250)).await;
        assert!(res.is_err(), "expected timeout error");

        // Give the kernel a short moment to reap the killed grandchild.
        tokio::time::sleep(Duration::from_millis(100)).await;
        if let Ok(raw) = std::fs::read_to_string(&pid_file)
            && let Ok(grandchild_pid) = raw.trim().parse::<u32>()
        {
            let alive = std::process::Command::new("kill")
                .args(["-0", &grandchild_pid.to_string()])
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            assert!(
                !alive,
                "grandchild pid {grandchild_pid} should have been killed with the process group"
            );
        }
        let _ = std::fs::remove_file(&pid_file);
    }

    #[test]
    fn resolve_healthy_specialist_harness_fails_over_dynamically_without_hardcoding() {
        // Healthy preferred stays untouched.
        let (h, m, note) = resolve_healthy_specialist_harness(
            HarnessKind::Pi,
            "google-ai-ultra/gemini-4-neon",
            &[HarnessKind::Pi, HarnessKind::Codex, HarnessKind::Agy],
            None,
            |_| None,
        );
        assert_eq!(h, HarnessKind::Pi);
        assert_eq!(m, "google-ai-ultra/gemini-4-neon");
        assert!(note.is_none());

        // Blocked Pi picks whichever healthy online harness is available (Codex here, skipping Master).
        let (h2, m2, note2) = resolve_healthy_specialist_harness(
            HarnessKind::Pi,
            "google-ai-ultra/gemini-4-neon",
            &[HarnessKind::Master, HarnessKind::Pi, HarnessKind::Codex],
            None,
            |pool| (pool == "google-ai-ultra-external").then(|| "OAuth expired".to_string()),
        );
        assert_eq!(h2, HarnessKind::Codex);
        assert_eq!(m2, default_specialist_model_for_harness(HarnessKind::Codex));
        assert!(note2.as_deref().is_some_and(|n| n.contains("dynamically failed over")));

        // Blocked Pi with only Claude healthy picks Claude when policy is inactive.
        let (h3, m3, _) = resolve_healthy_specialist_harness(
            HarnessKind::Pi,
            "google-ai-ultra/gemini-4-neon",
            &[HarnessKind::Pi, HarnessKind::Codex, HarnessKind::Claude],
            None,
            |pool| {
                matches!(pool, "google-ai-ultra-external" | "openai-codex")
                    .then(|| "unavailable".to_string())
            },
        );
        assert_eq!(h3, HarnessKind::Claude);
        assert_eq!(m3, default_specialist_model_for_harness(HarnessKind::Claude));

        // H-3: With active `claude-ui-only-qa-model-policy`, failover MUST skip Claude and pick
        // policy-compliant Agy (`gemini-4-hydrogen-low`) instead!
        let active_policy = anvil_projects::model_routing::ModelRoutingPolicy::default();
        let policy_ctx = anvil_tools::ComposableContext::new(
            anvil_projects::model_routing::POLICY_ID,
            "Claude UI Only",
            anvil_tools::ContextKind::Guardrail,
            "Restrict Claude to frontend UI only",
        );
        active_policy.observe(Some(&policy_ctx));
        assert!(active_policy.active());

        let (h_pol, m_pol, note_pol) = resolve_healthy_specialist_harness(
            HarnessKind::Pi,
            "google-ai-ultra/gemini-4-neon",
            &[HarnessKind::Pi, HarnessKind::Claude, HarnessKind::Agy],
            Some(&active_policy),
            |pool| (pool == "google-ai-ultra-external").then(|| "quota exhausted".to_string()),
        );
        assert_eq!(h_pol, HarnessKind::Agy);
        assert_eq!(m_pol, "gemini-4-hydrogen-low");
        assert!(!anvil_projects::model_routing::is_claude(&m_pol));
        assert!(note_pol.is_some());

        // When only Claude is online under active policy, failover refuses to select Claude.
        let (h_only_claude, _, note_only_claude) = resolve_healthy_specialist_harness(
            HarnessKind::Pi,
            "google-ai-ultra/gemini-4-neon",
            &[HarnessKind::Pi, HarnessKind::Claude],
            Some(&active_policy),
            |pool| (pool == "google-ai-ultra-external").then(|| "quota exhausted".to_string()),
        );
        assert_eq!(h_only_claude, HarnessKind::Pi);
        assert!(note_only_claude.is_none());

        // All alternates blocked -> keeps preferred cleanly.
        let (h4, m4, note4) = resolve_healthy_specialist_harness(
            HarnessKind::Pi,
            "google-ai-ultra/gemini-4-neon",
            &[HarnessKind::Pi, HarnessKind::Codex],
            None,
            |_| Some("auth error".to_string()),
        );
        assert_eq!(h4, HarnessKind::Pi);
        assert_eq!(m4, "google-ai-ultra/gemini-4-neon");
        assert!(note4.is_none());
    }

    #[tokio::test]
    async fn wi101_m4_native_specialist_empty_output_without_verdict_returns_error() {
        let profile = AgentProfile::new_global("empty-spec", "Empty Spec", "Audit", "Audit code.");
        let empty_model = harness::adapters::MockModel::new().with_text("   \n\t  ");
        let (ev_tx, _) = broadcast::channel(32);
        let report = run_specialist_agent(
            empty_model,
            &ProjectId::new("empty-proj"),
            &profile,
            None,
            "pm_invoke",
            "Check codebase",
            None,
            None,
            &ev_tx,
        )
        .await;
        assert_eq!(
            report.outcome, "error",
            "empty native specialist output with no verdict/commands/proposals must return outcome=error"
        );
        assert!(report.summary.contains("empty output"));
        assert!(!report.findings.is_empty());
    }
}
