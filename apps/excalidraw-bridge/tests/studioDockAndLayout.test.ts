import test from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const DIST_DIR = path.resolve(__dirname, "..", "dist");

const require = createRequire(import.meta.url);
let playwright: typeof import("playwright") | null = null;
for (const candidate of [
  process.env.PLAYWRIGHT_PATH,
  "playwright",
  path.join(os.homedir(), "node_modules", "playwright"),
]) {
  if (!candidate) continue;
  try {
    playwright = require(candidate);
    break;
  } catch {
    // try next candidate
  }
}

function resolveChromiumExecutablePath(
  pw: typeof import("playwright") | null
): string | undefined {
  for (const envPath of [
    process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH,
    process.env.CHROME_PATH,
  ]) {
    if (envPath && fs.existsSync(envPath)) return envPath;
  }
  if (pw) {
    try {
      const defaultPath = pw.chromium.executablePath();
      if (defaultPath && fs.existsSync(defaultPath)) return defaultPath;
    } catch {
      // ignore
    }
  }
  const cacheDir = path.join(os.homedir(), ".cache", "ms-playwright");
  if (!fs.existsSync(cacheDir)) return undefined;
  const builds = fs
    .readdirSync(cacheDir)
    .filter((d) => /^chromium-\d+$/.test(d))
    .sort((a, b) => Number(b.split("-")[1]) - Number(a.split("-")[1]));
  for (const b of builds) {
    for (const rel of ["chrome-linux64/chrome", "chrome-linux/chrome"]) {
      const candidate = path.join(cacheDir, b, rel);
      if (fs.existsSync(candidate)) return candidate;
    }
  }
  return undefined;
}

const CHROMIUM_EXECUTABLE_PATH = resolveChromiumExecutablePath(playwright);

const MIME_TYPES: Record<string, string> = {
  ".html": "text/html; charset=utf-8",
  ".js": "application/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".wasm": "application/wasm",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".json": "application/json; charset=utf-8",
};

function startStaticDistServer(): Promise<{ server: http.Server; baseUrl: string }> {
  return new Promise((resolve, reject) => {
    const server = http.createServer((req, res) => {
      const urlPath = (req.url ?? "/").split("?")[0];
      if (urlPath.startsWith("/api/")) {
        res.writeHead(200, { "Content-Type": "application/json" });
        res.end(JSON.stringify({}));
        return;
      }
      const rel = urlPath === "/" ? "index.html" : urlPath.replace(/^\/+/, "");
      const filePath = path.resolve(DIST_DIR, rel);
      if (
        !filePath.startsWith(DIST_DIR) ||
        !fs.existsSync(filePath) ||
        fs.statSync(filePath).isDirectory()
      ) {
        res.writeHead(404);
        res.end("Not found");
        return;
      }
      const ext = path.extname(filePath).toLowerCase();
      res.writeHead(200, { "Content-Type": MIME_TYPES[ext] ?? "application/octet-stream" });
      fs.createReadStream(filePath).pipe(res);
    });
    server.on("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const addr = server.address();
      if (!addr || typeof addr === "string") {
        reject(new Error("Failed to bind ephemeral port"));
        return;
      }
      resolve({ server, baseUrl: `http://127.0.0.1:${addr.port}` });
    });
  });
}

function makeProjectSnapshot(id: string, name: string) {
  return {
    project: {
      id,
      name,
      summary: `${name} project summary`,
      default_agent: "pi",
      stack_revision: 12,
      properties: {
        preferred_harness: "agy",
        preferred_model: "gemini-4-neon-high",
        git_repo: { state: "acquired", path: `/tmp/${id}` },
        builder_paused: false,
      },
    },
    stack: { active: null, queued: [], completed: [] },
    kb_files: [],
  };
}

function baseSnapshot(events: Record<string, unknown>[], projects: ReturnType<typeof makeProjectSnapshot>[]) {
  return {
    kind: "snapshot",
    events,
    burst_config: {
      quiet_window_ms: 1500,
      max_window_ms: 8000,
      max_messages: 6,
      checkpoint_interval_secs: 90,
    },
    global_context_prompt: "",
    global_context: { projects },
    llm_status: { configured: true, provider: "mock", model: "mock" },
    runtime_mode: { kind: "live" },
    workspace_sync_conflicts: [],
    chat_processing_failures: [],
    baseline_event_count: 0,
    archive_state: null,
    ops_runs: [],
    browser_handoffs: [],
  };
}

type Rect = { left: number; top: number; right: number; bottom: number; width: number; height: number };

function rectsOverlap(a: Rect, b: Rect): boolean {
  return a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top;
}

test(
  "wi-17: Builders (50k events) and Chat (600 rich messages) stay DOM-bounded, responsive, paginated, and SIG truncates with ellipsis",
  { skip: !playwright || !CHROMIUM_EXECUTABLE_PATH || !fs.existsSync(DIST_DIR) },
  async () => {
    const { server, baseUrl } = await startStaticDistServer();
    let browser: import("playwright").Browser | null = null;
    try {
      browser = await playwright!.chromium.launch({
        headless: true,
        executablePath: CHROMIUM_EXECUTABLE_PATH,
      });

      const projects = [makeProjectSnapshot("anvil-agents", "Anvil Agents")];
      const events: Record<string, unknown>[] = [
        {
          type: "project_upserted",
          project_id: "anvil-agents",
          name: "Anvil Agents",
          summary: "Local-first Rust harness",
          default_agent: "agy",
        },
        {
          type: "project_properties_updated",
          project_id: "anvil-agents",
          git_repo_state: "acquired",
          worker_id: "local",
          verified_git: true,
          preferred_harness: "agy",
          preferred_model: "gemini-4-neon-high",
          builder_paused: false,
        },
      ];

      // Seed 600 rich markdown chat messages (alternating user/assistant with markdown blocks)
      for (let i = 1; i <= 600; i++) {
        if (i % 2 === 1) {
          events.push({
            type: "message_stored",
            seq: i,
            id: `u-${i}`,
            sender: "user",
            destination: "local_chat",
            content: `User request #${i}: check builder throughput and chat virtualization.`,
          });
        } else {
          events.push({
            type: "assistant_replied",
            burst_id: `burst-${i}`,
            seq: i,
            message_id: `a-${i}`,
            lane: "project",
            project_id: "anvil-agents",
            content: [
              `### Update #${i}`,
              `- Verified bounded window slice \`${i}\``,
              `- Checked **DOM node count** and \`scrollTop\` tail`,
              "",
              "```ts",
              `const step = ${i};`,
              "```",
            ].join("\n"),
          });
        }
      }

      // Seed 50,000 builder tool events (previously mounted ~200,000 DOM nodes and froze 12-25s)
      for (let i = 1; i <= 50_000; i++) {
        events.push({
          type: "builder_tool_activity",
          project_id: "anvil-agents",
          thread_id: "agy-main",
          tool_call_id: `tc-${i}`,
          phase: i % 2 === 0 ? "completed" : "started",
          tool_name: "edit_file",
          is_error: false,
          summary: `Applied edit #${i} in apps/excalidraw-bridge/src/App.tsx`,
        });
      }

      // Add a long INTERNAL SIGNALS (SIG) event > 110 chars to test clean ellipsis truncation
      const longSignalSummary =
        "Automated triage detected excessive DOM mounting in Studio Execution Dock builders and chat panels requiring immediate pagination windowing and ellipsis cleanup";
      events.push({
        type: "project_signal_emitted",
        signal_id: "sig-trier-1",
        project_id: "anvil-agents",
        source_kind: "agent",
        source_id: "human-trier",
        source_label: "Human Trier",
        trigger_reason: "manual_run",
        summary: longSignalSummary,
        proposed_work_titles: [],
      });

      const context = await browser.newContext({ viewport: { width: 1680, height: 983 } });
      const page = await context.newPage();

      await page.addInitScript(() => {
        try {
          window.localStorage.setItem(
            "anvil_studio_layout_v2:default",
            JSON.stringify({ dockOpen: true, dockWidth: 420, dockTab: "events" })
          );
        } catch {
          // ignore
        }
      });

      await page.route("**/api/**", async (route) => {
        const url = route.request().url();
        if (url.includes("/api/projects/harness-events")) {
          const verbatim = Array.from({ length: 1500 }, (_, idx) => ({
            seq: idx + 1,
            ts_ms: 1700000000000 + idx,
            project_id: "anvil-agents",
            harness_kind: "agy",
            lease_id: "lease-anvil-agents-agy-b048eb",
            stack_revision: 12,
            event_type: idx % 2 === 0 ? "tool_execution_start" : "tool_execution_end",
            summary: `Verbatim tool record #${idx + 1}`,
            raw_json: JSON.stringify({ seq: idx + 1, tool: "edit_file" }),
          }));
          await route.fulfill({
            status: 200,
            contentType: "application/json",
            body: JSON.stringify({ events: verbatim }),
          });
          return;
        }
        await route.fulfill({
          status: 200,
          contentType: "application/json",
          body: JSON.stringify({}),
        });
      });

      let serverWs: import("playwright").WebSocketRoute | null = null;
      await page.routeWebSocket("**/ws", (ws) => {
        serverWs = ws;
        ws.send(JSON.stringify(baseSnapshot(events, projects)));
      });

      await page.goto(baseUrl, { waitUntil: "domcontentloaded" });
      await page.waitForSelector(".studio-drawer");
      await page.waitForSelector(".studio-tabs");

      // 1. Switch to Builders tab with 50,000+ builder events
      const buildersTabBtn = page.locator('.studio-tabs button:has-text("Builders")');
      const buildersSwitchStart = Date.now();
      await buildersTabBtn.click();
      await page.waitForSelector('[data-testid="builders-older-bar"]');
      const buildersSwitchMs = Date.now() - buildersSwitchStart;

      const buildersAudit = await page.evaluate(() => {
        const drawer = document.querySelector(".studio-drawer")!;
        const totalDomNodes = document.querySelectorAll("*").length;
        const drawerDomNodes = drawer.querySelectorAll("*").length;
        const renderedMilestones = drawer.querySelectorAll(".event-item").length;
        const signalEl = drawer.querySelector(".builder-signal-preview");
        const signalText = signalEl?.textContent?.trim() ?? "";
        const olderBarText =
          drawer.querySelector('[data-testid="builders-older-bar"]')?.textContent?.trim() ?? "";
        return {
          totalDomNodes,
          drawerDomNodes,
          renderedMilestones,
          signalText,
          olderBarText,
        };
      });

      assert.equal(
        buildersAudit.renderedMilestones,
        100,
        `expected default bounded 100 milestones, got ${buildersAudit.renderedMilestones}`
      );
      assert.ok(
        buildersAudit.drawerDomNodes < 1500,
        `Builders drawer DOM must stay tightly bounded (<1500 nodes vs 201k before), got ${buildersAudit.drawerDomNodes}`
      );
      assert.ok(
        buildersSwitchMs < 1500,
        `Builders tab switch should be fast (not 12-25s freeze), took ${buildersSwitchMs}ms`
      );
      assert.ok(
        buildersAudit.olderBarText.includes("Showing latest 100 of"),
        `expected pagination summary in Builders, got: ${buildersAudit.olderBarText}`
      );

      // Verify INTERNAL SIGNALS (SIG) ends cleanly with ellipsis and does NOT cut mid-word
      assert.ok(
        buildersAudit.signalText.endsWith("…"),
        `expected INTERNAL SIGNALS preview to end with ellipsis (…), got: ${JSON.stringify(buildersAudit.signalText)}`
      );
      const signalBody = buildersAudit.signalText.split("— ").slice(1).join("— ").slice(0, -1);
      assert.ok(
        longSignalSummary.startsWith(signalBody) &&
          (longSignalSummary.length === signalBody.length ||
            /[\s,;:\-–—]/.test(longSignalSummary[signalBody.length])),
        `expected SIG preview to break cleanly at word boundary, got: ${JSON.stringify(buildersAudit.signalText)}`
      );

      // Clicking "Show 100 older" progressively expands by +100 without mounting all 50k
      await page.locator('[data-testid="builders-older-bar"] button:has-text("Show 100 older")').click();
      const afterBuildersExpand = await page.locator(".studio-drawer .event-item").count();
      assert.equal(afterBuildersExpand, 200);

      // Verbatim Log with 1,500 records stays bounded to 80 and paginates smoothly
      await page.locator('.studio-drawer button:has-text("Verbatim Log")').click();
      await page.waitForSelector('[data-testid="builders-verbatim-older-bar"]');
      const verbatimInitialCount = await page.locator(".studio-drawer .event-item").count();
      assert.equal(verbatimInitialCount, 80, `expected bounded 80 verbatim rows, got ${verbatimInitialCount}`);
      await page.locator('[data-testid="builders-verbatim-older-bar"] button:has-text("Show 80 older")').click();
      assert.equal(await page.locator(".studio-drawer .event-item").count(), 160);

      // Switching OFF Builders back to Events stays fast and resets Builders window on return
      const switchOffStart = Date.now();
      await page.locator('.studio-tabs button:has-text("Events")').click();
      await page.waitForSelector('.studio-drawer .card-title:has-text("Live Rust Event Stream")');
      const switchOffMs = Date.now() - switchOffStart;
      assert.ok(
        switchOffMs < 500,
        `Switching off Builders to Events should stay snappy, took ${switchOffMs}ms`
      );

      // 2. Switch to Chat tab with 600 rich markdown messages
      const chatTabBtn = page.locator('.studio-tabs button:has-text("Chat")');
      const chatSwitchStart = Date.now();
      await chatTabBtn.click();
      await page.waitForSelector('[data-testid="chat-older-bar"]');
      const chatSwitchMs = Date.now() - chatSwitchStart;

      const chatAudit = await page.evaluate(() => {
        const drawer = document.querySelector(".studio-drawer")!;
        const scroller = drawer.querySelector(".chat-messages") as HTMLElement;
        const rows = Array.from(drawer.querySelectorAll(".chat-row"));
        const lastRowText = rows[rows.length - 1]?.textContent ?? "";
        const drawerDomNodes = drawer.querySelectorAll("*").length;
        const distFromBottom = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight;
        return {
          rowCount: rows.length,
          lastRowText,
          drawerDomNodes,
          distFromBottom,
          scrollHeight: scroller.scrollHeight,
        };
      });

      assert.equal(chatAudit.rowCount, 60, `expected bounded 60 chat rows, got ${chatAudit.rowCount}`);
      assert.ok(
        chatAudit.drawerDomNodes < 2500,
        `Chat drawer DOM must stay bounded (<2500 nodes vs 17.7k before), got ${chatAudit.drawerDomNodes}`
      );
      assert.ok(
        chatSwitchMs < 1500,
        `Chat tab switch should be snappy (not 6s stall), took ${chatSwitchMs}ms`
      );
      assert.ok(
        chatAudit.lastRowText.includes("Update #600"),
        `Chat must render latest message at tail, got: ${chatAudit.lastRowText}`
      );
      assert.ok(
        chatAudit.distFromBottom <= 80,
        `Chat must open pinned to bottom, distFromBottom=${chatAudit.distFromBottom}`
      );

      // Scroll up to top and click "Load 60 older" -> expands to 120 and preserves scroll anchor
      await page.evaluate(() => {
        const scroller = document.querySelector(".studio-drawer .chat-messages") as HTMLElement;
        scroller.scrollTop = 20;
      });
      await page.locator('[data-testid="chat-older-bar"] button:has-text("Load 60 older")').click();
      const afterChatOlder = await page.evaluate(() => {
        const scroller = document.querySelector(".studio-drawer .chat-messages") as HTMLElement;
        const rows = document.querySelectorAll(".studio-drawer .chat-row").length;
        return { rows, scrollTop: scroller.scrollTop, scrollHeight: scroller.scrollHeight };
      });
      assert.equal(afterChatOlder.rows, 120, "expected 120 chat messages after loading 60 older");
      assert.ok(
        afterChatOlder.scrollTop > 200,
        `expected scroll anchor preservation when prepending older messages, got scrollTop=${afterChatOlder.scrollTop}`
      );

      // Jump back to Latest 60 and verify live incoming message streams to bottom
      await page.locator('[data-testid="chat-older-bar"] button:has-text("Latest 60")').click();
      assert.equal(await page.locator(".studio-drawer .chat-row").count(), 60);

      // Push live incoming chat event over WebSocket
      serverWs?.send(
        JSON.stringify({
          kind: "event",
          event: {
            type: "assistant_replied",
            burst_id: "burst-601",
            seq: 601,
            message_id: "a-601",
            lane: "project",
            project_id: "anvil-agents",
            content: "Live tail message #601 arrived!",
          },
        })
      );
      await page.waitForFunction(() =>
        (document.querySelector(".studio-drawer .chat-messages")?.textContent ?? "").includes(
          "Live tail message #601 arrived!"
        )
      );
      const afterLiveCount = await page.locator(".studio-drawer .chat-row").count();
      assert.equal(afterLiveCount, 60, "live updates must keep rendered Chat window capped at 60");

      await context.close();
    } finally {
      await browser?.close();
      server.close();
    }
  }
);

test(
  "wi-18 (Obs #3): Agent Hall meets WCAG AA contrast on light surfaces, consistent action alignment, left padding, and compact run controls",
  { skip: !playwright || !CHROMIUM_EXECUTABLE_PATH || !fs.existsSync(DIST_DIR) },
  async () => {
    const { server, baseUrl } = await startStaticDistServer();
    let browser: import("playwright").Browser | null = null;
    try {
      browser = await playwright!.chromium.launch({
        headless: true,
        executablePath: CHROMIUM_EXECUTABLE_PATH,
      });

      const projects = [
        makeProjectSnapshot("anvil-agents", "Anvil Agents"),
        makeProjectSnapshot("hazy-media-suite", "Hazy Media Suite"),
        makeProjectSnapshot("world-economy", "World Economy"),
      ];

      const mockAgents = [
        {
          id: "human-trier",
          project_id: "*",
          bound_projects: [],
          origin: "builtin",
          created_by_project: null,
          agent_kind: "human_trier",
          name: "Human Trier",
          description:
            "Runs the live application in a real browser as an actual user to surface visual, contrast, performance, and UX defects.",
          pm_context:
            "Invoke via invoke_agent(profile_id=\"human-trier\") after major UI milestones to inspect live rendered screens and report reproducible defects.",
          job_instructions: "Explore the live app thoroughly as a real user.",
          harness: null,
          model: null,
          enabled: true,
        },
        {
          id: "videographer",
          project_id: "*",
          bound_projects: [],
          origin: "operator",
          created_by_project: null,
          agent_kind: "artifact_producer",
          name: "Videographer",
          description:
            "Produces polished app walkthroughs, product demos, and motion videos for any project using a backing media studio project and accumulated taste feedback.",
          pm_context:
            "Use whenever the user asks for a demo video, product walkthrough, or crafted media artifact. Never delegate creative recording to System Ops.",
          job_instructions: "Produce polished H.264 MP4 deliverables.",
          backing_project_id: "hazy-media-suite",
          auto_debrief_backing_project: true,
          harness: "agy",
          model: "gemini-4-neon-high",
          enabled: true,
        },
        {
          id: "license-scout",
          project_id: "*",
          bound_projects: ["world-economy"],
          origin: "project_manager",
          created_by_project: "world-economy",
          agent_kind: "specialist",
          name: "License & Dataset Scout",
          description: "Audits public economic datasets and license terms read-only.",
          pm_context: "Run before integrating external datasets.",
          job_instructions: "Verify public dataset licenses.",
          harness: "pi",
          model: "gemini-3.5-flash-lite",
          allowed_tools: ["read_file", "web_search"],
          enabled: true,
        },
      ];

      const context = await browser.newContext({ viewport: { width: 1680, height: 983 } });
      const page = await context.newPage();

      await page.addInitScript(() => {
        try {
          window.localStorage.setItem(
            "anvil_studio_layout_v2:default",
            JSON.stringify({ dockOpen: false, dockWidth: 380, dockTab: "chat" })
          );
        } catch {
          // ignore
        }
      });

      await page.route("**/api/**", async (route) => {
        const url = route.request().url();
        if (url.includes("/api/projects/agents")) {
          await route.fulfill({
            status: 200,
            contentType: "application/json",
            body: JSON.stringify({ ok: true, profiles: mockAgents }),
          });
          return;
        }
        await route.fulfill({
          status: 200,
          contentType: "application/json",
          body: JSON.stringify({}),
        });
      });

      await page.routeWebSocket("**/ws", (ws) => {
        ws.send(JSON.stringify(baseSnapshot([], projects)));
      });

      await page.goto(baseUrl, { waitUntil: "domcontentloaded" });
      await page.waitForSelector(".studio-nav-bar");

      // Navigate to Automation -> Agent Hall
      await page.locator('.studio-view-nav button:has-text("Automation")').click();
      await page.locator('.wb-subtabs button:has-text("Agent Hall")').click();
      await page.waitForSelector('.agent-hall-card[data-agent-id="human-trier"]');
      await page.waitForSelector('.agent-hall-card[data-agent-id="videographer"]');
      await page.waitForSelector('.agent-hall-card[data-agent-id="license-scout"]');

      const audit = await page.evaluate(() => {
        function parseRgb(str: string): [number, number, number, number] {
          const m = str.match(/rgba?\(\s*([\d.]+)\s*,\s*([\d.]+)\s*,\s*([\d.]+)(?:\s*,\s*([\d.]+))?\s*\)/i);
          if (!m) return [255, 255, 255, 1];
          return [Number(m[1]), Number(m[2]), Number(m[3]), m[4] === undefined ? 1 : Number(m[4])];
        }

        function compositeOver(fg: [number, number, number, number], bg: [number, number, number]): [number, number, number] {
          const a = fg[3];
          return [
            fg[0] * a + bg[0] * (1 - a),
            fg[1] * a + bg[1] * (1 - a),
            fg[2] * a + bg[2] * (1 - a),
          ];
        }

        function effectiveBg(el: Element): [number, number, number] {
          const chain: [number, number, number, number][] = [];
          let cur: Element | null = el;
          while (cur) {
            const bg = parseRgb(window.getComputedStyle(cur).backgroundColor);
            if (bg[3] > 0) chain.push(bg);
            if (bg[3] >= 0.999) break;
            cur = cur.parentElement;
          }
          let color: [number, number, number] = [255, 255, 255];
          for (let i = chain.length - 1; i >= 0; i--) {
            color = compositeOver(chain[i], color);
          }
          return color;
        }

        function relLum([r, g, b]: [number, number, number]): number {
          const toLin = (c: number) => {
            const s = c / 255;
            return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
          };
          return 0.2126 * toLin(r) + 0.7152 * toLin(g) + 0.0722 * toLin(b);
        }

        function contrastRatio(el: Element): { ratio: number; fg: string; bg: string; text: string } {
          const st = window.getComputedStyle(el);
          const bg = effectiveBg(el);
          const fgRgba = parseRgb(st.color);
          const fg = compositeOver(fgRgba, bg);
          const l1 = relLum(fg);
          const l2 = relLum(bg);
          const ratio = (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
          return {
            ratio,
            fg: st.color,
            bg: `rgb(${bg.map((x) => Math.round(x)).join(", ")})`,
            text: (el.textContent ?? "").trim().slice(0, 60),
          };
        }

        const contrastTargets = Array.from(
          document.querySelectorAll(
            ".agent-hall-section-title, .agent-hall-pill, .agent-hall-pm-context, .agent-hall-pm-context strong, .agent-hall-delete-btn"
          )
        );
        const contrastResults = contrastTargets.map((el) => ({
          selector: el.className || el.tagName,
          ...contrastRatio(el),
        }));

        const cards = Array.from(document.querySelectorAll<HTMLElement>(".agent-hall-card")).map(
          (card) => {
            const cardRect = card.getBoundingClientRect();
            const mainRect = card.querySelector(".agent-hall-card-main")!.getBoundingClientRect();
            const actionButtons = Array.from(
              card.querySelectorAll<HTMLButtonElement>(".agent-hall-card-actions button")
            ).map((b) => {
              const r = b.getBoundingClientRect();
              return { label: b.textContent?.trim(), top: r.top, bottom: r.bottom, left: r.left, right: r.right };
            });
            const projSelect = card.querySelector<HTMLSelectElement>('select[aria-label="Target project"]')!;
            const modelSelect = card.querySelector<HTMLSelectElement>('select[aria-label="Run model override"]')!;
            const runBtn = card.querySelector<HTMLButtonElement>(".agent-hall-run-bar .btn.primary")!;
            return {
              id: card.dataset.agentId,
              cardWidth: cardRect.width,
              leftInsetPx: mainRect.left - cardRect.left,
              actionButtons,
              projSelectRect: projSelect.getBoundingClientRect(),
              modelSelectRect: modelSelect.getBoundingClientRect(),
              runBtnRect: runBtn.getBoundingClientRect(),
            };
          }
        );

        return { contrastResults, cards };
      });

      // 1. Every section header, pill, PM Context callout, and Delete button meets WCAG AA (>= 4.5:1)
      assert.ok(audit.contrastResults.length >= 16, `expected >= 16 audited Agent Hall elements, got ${audit.contrastResults.length}`);
      for (const item of audit.contrastResults) {
        assert.ok(
          item.ratio >= 4.5,
          `WCAG AA contrast failure (<4.5:1) on "${item.text}" (${item.selector}): ratio=${item.ratio.toFixed(2)} fg=${item.fg} bg=${item.bg}`
        );
      }

      // 2. Card left padding, consistent single-row action buttons, and compact inline run controls
      assert.equal(audit.cards.length, 3);
      for (const card of audit.cards) {
        assert.ok(
          card.leftInsetPx >= 14,
          `card ${card.id} text touches left border: leftInsetPx=${card.leftInsetPx}`
        );
        // All action buttons on a desktop card stay on the same single horizontal row
        const firstTop = card.actionButtons[0].top;
        for (const btn of card.actionButtons) {
          assert.ok(
            Math.abs(btn.top - firstTop) <= 2,
            `card ${card.id} action button "${btn.label}" wrapped inconsistently: top=${btn.top} vs firstTop=${firstTop}`
          );
        }
        // Target project & Run model override do NOT stretch full-width (~1600px)
        assert.ok(
          card.projSelectRect.width <= 260,
          `card ${card.id} Target project select too wide: ${card.projSelectRect.width}px`
        );
        assert.ok(
          card.modelSelectRect.width <= 360,
          `card ${card.id} Run model override select too wide: ${card.modelSelectRect.width}px`
        );
        // Inline run controls sit on the same horizontal row on 1680px desktop
        assert.ok(
          Math.abs(card.projSelectRect.top - card.modelSelectRect.top) <= 4 &&
            Math.abs(card.projSelectRect.top - card.runBtnRect.top) <= 4,
          `card ${card.id} run controls did not stay compact on one inline row at 1680px`
        );
      }

      await context.close();
    } finally {
      await browser?.close();
      server.close();
    }
  }
);

test(
  "wi-18 (Obs #4): Factory timeline never overlaps Mats 8/8 or project chips (Dock open & hidden, 1680x983 & narrow) and keeps caption readable with Live (+N)",
  { skip: !playwright || !CHROMIUM_EXECUTABLE_PATH || !fs.existsSync(DIST_DIR) },
  async () => {
    const { server, baseUrl } = await startStaticDistServer();
    let browser: import("playwright").Browser | null = null;
    try {
      browser = await playwright!.chromium.launch({
        headless: true,
        executablePath: CHROMIUM_EXECUTABLE_PATH,
      });

      const projectNames = [
        ["anvil-agents", "Anvil Agents"],
        ["hazy-media-suite", "Hazy Media Suite"],
        ["world-economy", "World Economy"],
        ["festival-sim", "Festival Sim"],
        ["studio-docs", "Studio Docs"],
        ["quota-engine", "Quota Engine"],
        ["desktop-shell", "Desktop Shell"],
        ["shader-lab", "Shader Lab"],
      ] as const;

      const projects = projectNames.map(([id, name]) => makeProjectSnapshot(id, name));
      const events: Record<string, unknown>[] = [];
      for (const [id, name] of projectNames) {
        events.push({
          type: "project_upserted",
          project_id: id,
          name,
          summary: `${name} summary`,
          default_agent: "pi",
        });
      }
      // Add parallel builder activity across multiple projects so Tracks (8), Parallel badge,
      // Stacked badge, Archive badge, and Live (+N) all render simultaneously!
      for (let i = 1; i <= 1200; i++) {
        const [pid] = projectNames[i % projectNames.length];
        events.push({
          type: "builder_tool_activity",
          project_id: pid,
          thread_id: `agy-${pid}`,
          tool_call_id: `tc-tl-${i}`,
          phase: i % 2 === 0 ? "completed" : "started",
          tool_name: "run_command",
          is_error: false,
          summary: `Step ${i} verification pass on ${pid}`,
        });
      }
      // Add trailing non-stacked events so stepping back keeps all 8 projects active while showing Live (+N)
      for (let m = 1; m <= 5; m++) {
        events.push({
          type: "message_stored",
          seq: m,
          id: `tl-msg-${m}`,
          sender: "user",
          destination: "local_chat",
          content: `Timeline marker message #${m}`,
        });
      }

      const verifyViewport = async (
        viewport: { width: number; height: number },
        dockOpen: boolean,
        dockWidth: number,
        label: string
      ) => {
        const context = await browser!.newContext({ viewport });
        const page = await context.newPage();

        await page.addInitScript(
          ({ open, width }) => {
            try {
              window.localStorage.setItem(
                "anvil_studio_layout_v2:default",
                JSON.stringify({ dockOpen: open, dockWidth: width, dockTab: "events" })
              );
            } catch {
              // ignore
            }
          },
          { open: dockOpen, width: dockWidth }
        );

        await page.route("**/api/**", async (route) => {
          await route.fulfill({
            status: 200,
            contentType: "application/json",
            body: JSON.stringify({}),
          });
        });

        await page.routeWebSocket("**/ws", (ws) => {
          ws.send(JSON.stringify(baseSnapshot(events, projects)));
        });

        await page.goto(baseUrl, { waitUntil: "domcontentloaded" });
        await page.waitForSelector(".project-mats-bar");
        await page.waitForSelector(".timeline-dock");
        await page.waitForSelector(".timeline-step-caption");
        // Phones start with the Mats list folded.
        if (viewport.width <= 480) await page.locator(".project-mats-toggle").click();

        // Scrub back so "Live (+N)" button appears and exercises maximum timeline top-row pressure
        await page.locator('.timeline-transport button[aria-label="Step back 1 event"]').click();
        await page.locator('.timeline-transport button[aria-label="Step back 1 event"]').click();
        await page.waitForSelector(".timeline-live-btn.behind");

        const geom = await page.evaluate(() => {
          const toRect = (el: Element): Rect => {
            const r = el.getBoundingClientRect();
            return {
              left: r.left,
              top: r.top,
              right: r.right,
              bottom: r.bottom,
              width: r.width,
              height: r.height,
            };
          };
          const zoom = toRect(document.querySelector(".zoom-pill")!);
          const matsBar = toRect(document.querySelector(".project-mats-bar")!);
          const matsToggleEl = document.querySelector(".project-mats-toggle")!;
          const matsToggle = toRect(matsToggleEl);
          const timeline = toRect(document.querySelector(".timeline-dock")!);
          const caption = toRect(document.querySelector(".timeline-step-caption")!);
          const countEl = document.querySelector(".timeline-step-count")!;
          const countRect = toRect(countEl);
          const liveBtnText = document.querySelector(".timeline-live-btn")?.textContent?.trim() ?? "";

          const chipChecks = Array.from(document.querySelectorAll(".project-mat-chip-main")).map(
            (btn) => {
              const r = toRect(btn);
              const cx = r.left + r.width / 2;
              const cy = r.top + r.height / 2;
              const hit = document.elementFromPoint(cx, cy);
              const hitInsideBtn = Boolean(hit && (hit === btn || btn.contains(hit)));
              return {
                name: btn.textContent?.trim() ?? "",
                rect: r,
                hitInsideBtn,
              };
            }
          );

          const toggleHit = document.elementFromPoint(
            matsToggle.left + matsToggle.width / 2,
            matsToggle.top + matsToggle.height / 2
          );
          const toggleClickable = Boolean(
            toggleHit && (toggleHit === matsToggleEl || matsToggleEl.contains(toggleHit))
          );

          return {
            vw: window.innerWidth,
            vh: window.innerHeight,
            zoom,
            matsBar,
            matsToggleText: matsToggleEl.textContent?.trim() ?? "",
            toggleClickable,
            timeline,
            caption,
            countRect,
            countText: countEl.textContent?.trim() ?? "",
            liveBtnText,
            chipChecks,
          };
        });

        assert.ok(
          geom.matsToggleText.includes("8/8"),
          `[${label}] expected Mats 8/8, got: ${geom.matsToggleText}`
        );
        assert.equal(geom.chipChecks.length, 8, `[${label}] expected 8 project quick-jump chips`);
        assert.equal(
          rectsOverlap(geom.timeline, geom.zoom),
          false,
          `[${label}] timeline-dock overlaps zoom-pill`
        );
        assert.equal(
          rectsOverlap(geom.timeline, geom.matsBar),
          false,
          `[${label}] timeline-dock overlaps project-mats-bar: timeline=${JSON.stringify(geom.timeline)} matsBar=${JSON.stringify(geom.matsBar)}`
        );
        assert.equal(
          geom.toggleClickable,
          true,
          `[${label}] Mats 8/8 toggle is occluded at its center point`
        );
        for (const chip of geom.chipChecks) {
          assert.equal(
            rectsOverlap(geom.timeline, chip.rect),
            false,
            `[${label}] timeline-dock overlaps chip "${chip.name}"`
          );
          assert.equal(
            chip.hitInsideBtn,
            true,
            `[${label}] project chip "${chip.name}" is occluded and not directly clickable`
          );
        }

        // Caption readability with Live (+N) active
        assert.ok(
          geom.liveBtnText.startsWith("Live (+"),
          `[${label}] expected Live (+N) indicator, got: ${geom.liveBtnText}`
        );
        assert.ok(
          geom.caption.width >= 180,
          `[${label}] .timeline-step-caption clipped too narrow (${geom.caption.width}px; must be >= 180px)`
        );
        assert.ok(
          geom.countText.length >= 3 && geom.countRect.width >= 20,
          `[${label}] .timeline-step-count unreadable: text="${geom.countText}" width=${geom.countRect.width}`
        );
        assert.ok(
          geom.countRect.right <= geom.caption.right + 1,
          `[${label}] .timeline-step-count clipped outside .timeline-step-caption: count.right=${geom.countRect.right} caption.right=${geom.caption.right}`
        );

        // Verify the Mats eye button actually toggles mat visibility without obstruction
        await page.locator(".project-mat-eye-btn").first().click();
        await page.waitForFunction(() =>
          (document.querySelector(".project-mats-count")?.textContent ?? "").includes("7/8")
        );

        await context.close();
      };

      await verifyViewport({ width: 1680, height: 983 }, true, 420, "1680x983 dock-open-420");
      await verifyViewport({ width: 1680, height: 983 }, true, 620, "1680x983 dock-open-620");
      await verifyViewport({ width: 1680, height: 983 }, false, 420, "1680x983 dock-hidden");
      await verifyViewport({ width: 1280, height: 800 }, true, 420, "1280x800 dock-open-420");
      await verifyViewport({ width: 390, height: 844 }, false, 380, "390x844 narrow");
    } finally {
      await browser?.close();
      server.close();
    }
  }
);
