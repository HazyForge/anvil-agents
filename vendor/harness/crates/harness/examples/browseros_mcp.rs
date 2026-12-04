//! Live verification example connecting `harness` (`harness-mcp` / `rmcp`) to BrowserOS neo,
//! including BrowserOS's native "explore -> save_skill (ultrafast compile + verify) -> run_skill
//! (deterministic zero-LLM replay)" lifecycle.
//!
//! Connects either directly over Streamable HTTP (`BROWSEROS_MCP_URL` or `--http <url>`)
//! or via the local stdio bridge (defaulting to the WSL `windows-bridge.cjs` bridge).
//!
//! Run (deterministic verification, zero API spend):
//!   cargo run -p harness --example browseros_mcp --features full
//!
//! Run with a live OpenAI model autonomously exploring and compiling the skill:
//!   OPENAI_API_KEY=sk-... cargo run -p harness --example browseros_mcp --features full -- --live-llm
//!
//! Optional direct Streamable HTTP endpoint:
//!   cargo run -p harness --example browseros_mcp --features full -- --http http://127.0.0.1:9010/mcp

use std::sync::Arc;
use std::time::Instant;

use harness::adapters::{McpClient, MockModel, OpenAiResponsesModel};
use harness::mcp::rmcp::model::{ClientCapabilities, ClientConfig, ContentBlock, Implementation};
use harness::prelude::*;
use tokio::sync::Mutex;

const SKILL_SHORT_NAME: &str = "harness-verify-example";
const SKILL_FULL_NAME: &str = "neo-harness-verify-example";

/// Hook that tracks BrowserOS neo's logical `session` handle returned in
/// `structuredContent.session` / `_meta["com.browseros.neo/session"]` and injects
/// it into subsequent prefixed BrowserOS tool calls automatically.
struct BrowserOsSessionHook {
    prefix: String,
    session: Arc<Mutex<Option<String>>>,
}

impl BrowserOsSessionHook {
    fn new(prefix: impl Into<String>) -> Self {
        Self {
            prefix: prefix.into(),
            session: Arc::new(Mutex::new(None)),
        }
    }

    async fn session_id(&self) -> Option<String> {
        self.session.lock().await.clone()
    }
}

#[async_trait]
impl Hook for BrowserOsSessionHook {
    fn name(&self) -> &str {
        "browseros-session"
    }

    async fn before_tool(&self, call: &mut ToolCall, _ctx: &RunContext) -> Result<ToolHookAction> {
        if !call.name.starts_with(&self.prefix) {
            return Ok(ToolHookAction::Continue);
        }
        if let Some(session) = self.session.lock().await.clone()
            && let Some(map) = call.arguments.as_object_mut()
        {
            map.entry("session".to_string())
                .or_insert_with(|| Value::String(session));
        }
        Ok(ToolHookAction::Continue)
    }

    async fn after_tool(
        &self,
        call: &ToolCall,
        output: &mut ToolOutput,
        _ctx: &RunContext,
    ) -> Result<HookAction> {
        if !call.name.starts_with(&self.prefix) {
            return Ok(HookAction::Continue);
        }
        let detected = output
            .metadata
            .get("structured_content")
            .and_then(|v| v.get("session"))
            .and_then(Value::as_str)
            .or_else(|| {
                output
                    .metadata
                    .get("mcp_meta")
                    .and_then(|v| v.get("com.browseros.neo/session"))
                    .and_then(Value::as_str)
            })
            .map(str::to_owned);
        if let Some(session) = detected {
            *self.session.lock().await = Some(session);
        }
        Ok(HookAction::Continue)
    }
}

fn default_wsl_bridge_command() -> tokio::process::Command {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/home/user".into());
    let distro = std::env::var("WSL_DISTRO_NAME").unwrap_or_else(|_| "Ubuntu".into());
    let bridge = format!(
        r"\\wsl.localhost\{distro}{}\.local\share\browseros-neo-mcp\windows-bridge.cjs",
        home.replace('/', "\\")
    );
    let mut cmd = tokio::process::Command::new("/mnt/c/nvm4w/nodejs/node.exe");
    cmd.arg(bridge);
    cmd
}

fn extract_text(blocks: &[ContentBlock]) -> String {
    blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text(t) => Some(t.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let live_llm = args.iter().any(|a| a == "--live-llm");
    let http_url = args
        .windows(2)
        .find(|w| w[0] == "--http")
        .map(|w| w[1].clone())
        .or_else(|| std::env::var("BROWSEROS_MCP_URL").ok());

    let client_config = ClientConfig::new(
        ClientCapabilities::default(),
        Implementation::new("harness-browseros", env!("CARGO_PKG_VERSION")),
    );

    let browser = if let Some(url) = http_url {
        println!("Connecting to BrowserOS neo via Streamable HTTP: {url}");
        McpClient::connect_http_with_service(client_config, url).await?
    } else {
        println!("Connecting to BrowserOS neo via WSL stdio bridge...");
        McpClient::connect_child_process_with_service(client_config, default_wsl_bridge_command())
            .await?
    }
    .with_prefix("browser_");

    let tool_names: Vec<&str> = browser.tools().iter().map(|t| t.remote_name()).collect();
    println!(
        "Connected to MCP server '{}' — discovered {} tools",
        browser.name(),
        tool_names.len()
    );
    for expected in ["name_session", "tabs", "run", "save_skill", "run_skill"] {
        assert!(
            tool_names.contains(&expected),
            "expected BrowserOS tool '{expected}' in tools/list"
        );
    }

    let session_hook = Arc::new(BrowserOsSessionHook::new("browser_"));

    // -------------------------------------------------------------------------
    // Phase 1 & 2: Explore via Harness, then compile ultrafast BrowserOS skill
    // -------------------------------------------------------------------------
    let flow_step_fn = r#"async ({ browser, inputs, state, handBack }) => {
  const target = 'https://example.com/?topic=' + encodeURIComponent(String(inputs.topic));
  const page = await browser.open(target);
  state.page = page;
  const waited = await page.waitForText('Learn more', { timeout: 10000 });
  if (!waited.matched) return handBack('wait_timeout', { target });
  const snap = await page.snapshot();
  const text = await page.read();
  const linkMatch = snap.text.match(/link "([^"]+)" \[ref=e\d+\] \[url="([^"]+)"\]/);
  if (!linkMatch) return handBack('parse_failed', { url: snap.url });
  const linkText = linkMatch[1];
  const linkUrl = linkMatch[2];
  const url = snap.url;
  const chars = text.length;
  await page.close();
  return { url, linkText, linkUrl, chars };
}"#;

    let explore_code = r#"const page = await browser.open('https://example.com/?topic=alpha');
const waited = await page.waitForText('Learn more', { timeout: 10000 });
const snap = await page.snapshot();
const text = await page.read();
const linkMatch = snap.text.match(/link "([^"]+)" \[ref=e\d+\] \[url="([^"]+)"\]/);
const url = snap.url;
const chars = text.length;
await page.close();
return { matched: waited.matched, url, linkText: linkMatch ? linkMatch[1] : '', linkUrl: linkMatch ? linkMatch[2] : '', chars };"#;

    let model: Arc<dyn Model> = if live_llm {
        let api_key = std::env::var("OPENAI_API_KEY")
            .expect("--live-llm requires OPENAI_API_KEY in the environment");
        let model_name = std::env::var("OPENAI_MODEL").unwrap_or_else(|_| "gpt-5.4-mini".into());
        println!("Using live OpenAI model '{model_name}' to explore and compile skill...");
        Arc::new(OpenAiResponsesModel::builder(api_key, model_name).build()?)
    } else {
        println!("Running direct Harness explore -> save_skill (2-step ultrafast compile)...");
        Arc::new(
            MockModel::new()
                .with_tool_call(
                    "call-1",
                    "browser_name_session",
                    json!({
                        "name": "Harness Skill Verify",
                        "category": "research",
                        "summary": "Verify BrowserOS ultrafast save_skill and run_skill from harness"
                    }),
                )
                .with_tool_call("call-2", "browser_run", json!({ "code": explore_code }))
                .with_tool_call(
                    "call-3",
                    "browser_save_skill",
                    json!({
                        "name": SKILL_SHORT_NAME,
                        "description": "Open example.com with a topic query param and return url, linkText, linkUrl, and chars",
                        "site": "example.com",
                        "steps": [
                            "Open https://example.com/?topic=<topic> via browser.open(url), wait for 'Learn more', read url/linkText/linkUrl/chars, and close the tab."
                        ]
                    }),
                )
                .with_tool_call(
                    "call-4",
                    "browser_save_skill",
                    json!({
                        "name": SKILL_FULL_NAME,
                        "effects": "read",
                        "inputs": { "topic": "string" },
                        "output": { "url": "string", "linkText": "string", "linkUrl": "string", "chars": "number" },
                        "flow": [{ "step": 1, "fn": flow_step_fn }],
                        "examples": [
                            { "topic": "alpha" },
                            { "topic": "beta" },
                            { "topic": "gamma" }
                        ]
                    }),
                )
                .with_text("Explored task and compiled verified ultrafast BrowserOS skill."),
        )
    };

    let harness = Harness::builder_arc(model)
        .system_prompt(
            "You are verifying BrowserOS neo ultrafast skills. \
             1) Call browser_name_session. \
             2) Call browser_run to open https://example.com/?topic=alpha, waitForText('Learn more'), read url/linkText/linkUrl/chars, and close the page. \
             3) Call browser_save_skill (step 1) with name 'harness-verify-example', site 'example.com', description, and 1 numbered step. \
             4) Follow the returned brief and call browser_save_skill (step 2) with name 'neo-harness-verify-example', effects 'read', inputs {topic:'string'}, output {url:'string',linkText:'string',linkUrl:'string',chars:'number'}, a 1-step flow, and 3 example inputs (alpha, beta, gamma).",
        )
        .max_turns(10)
        .parallel_tool_calls(false)
        .plugin(&browser)
        .hook_arc(Arc::clone(&session_hook) as Arc<dyn Hook>)
        .build()?;

    let mut stream = harness.run_stream(
        "Explore example.com/?topic=alpha and save a verified ultrafast BrowserOS skill named harness-verify-example.",
    );
    while let Some(event) = stream.next().await {
        if let HarnessEvent::ToolCompleted { call, output, .. } = event {
            let preview: String = output.content.chars().take(400).collect();
            println!(
                "\n[Harness Tool {}] is_error={}\n{}\nstructured={:?}",
                call.name,
                output.is_error,
                preview,
                output.metadata.get("structured_content"),
            );
            assert!(
                !output.is_error,
                "BrowserOS tool {} failed: {}",
                call.name, output.content
            );
        }
    }
    let learn_output = stream.into_result().await?;
    println!("\n[Phase 1+2 Complete] {}", learn_output.final_message.content);

    // -------------------------------------------------------------------------
    // Phase 3: Deterministic Zero-LLM Replay via `run_skill` on an unseen input
    // -------------------------------------------------------------------------
    println!("\n[Phase 3] Replaying compiled skill '{SKILL_FULL_NAME}' deterministically (0 LLM tokens) with unseen input topic='delta'...");
    let replay_started = Instant::now();
    let mut replay_args = json!({
        "name": SKILL_FULL_NAME,
        "inputs": { "topic": "delta" }
    })
    .as_object()
    .cloned()
    .expect("json object");
    if let Some(session) = session_hook.session_id().await {
        replay_args.insert("session".into(), json!(session));
    }

    let replay_res = browser.call_tool("run_skill", Some(replay_args)).await?;
    let replay_ms = replay_started.elapsed().as_millis();
    let replay_text = extract_text(&replay_res.content);
    println!(
        "[run_skill completed in {replay_ms} ms] is_error={:?}\ntext:\n{}\nstructured:\n{:#?}",
        replay_res.is_error, replay_text, replay_res.structured_content
    );
    assert_ne!(
        replay_res.is_error,
        Some(true),
        "run_skill returned an error: {replay_text}"
    );

    if let Some(structured) = &replay_res.structured_content {
        let status = structured
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("");
        assert_eq!(
            status, "done",
            "expected deterministic run_skill status='done', got: {structured}"
        );
        let out = structured.get("output").unwrap_or(&Value::Null);
        assert_eq!(
            out.get("url").and_then(Value::as_str),
            Some("https://example.com/?topic=delta"),
            "unexpected replay output URL: {out}"
        );
        assert_eq!(
            out.get("linkText").and_then(Value::as_str),
            Some("Learn more"),
            "unexpected replay output linkText: {out}"
        );
        println!(
            "\nVERIFIED: Deterministic BrowserOS skill '{SKILL_FULL_NAME}' ran in {replay_ms} ms with 0 LLM tokens -> {out}"
        );
    }

    browser.shutdown().await?;
    Ok(())
}
