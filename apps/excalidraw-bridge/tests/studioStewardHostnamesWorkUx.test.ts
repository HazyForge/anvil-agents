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

const WSL_UUID = "node-11111111-2222-3333-4444-555555555555";
const ARCH_UUID = "node-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

function baseSnapshot(events: Record<string, unknown>[], projects: unknown[]) {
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

test(
  "wi-19 (Obs #5): Inbox Steward banner unwraps JSON envelope and reconciles Awaiting Inspection & Approve All with bundled items",
  { skip: !playwright || !CHROMIUM_EXECUTABLE_PATH || !fs.existsSync(DIST_DIR) },
  async () => {
    const { server, baseUrl } = await startStaticDistServer();
    let browser: import("playwright").Browser | null = null;
    try {
      browser = await playwright!.chromium.launch({
        headless: true,
        executablePath: CHROMIUM_EXECUTABLE_PATH,
      });
      const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const page = await context.newPage();

      const approvedWorkCalls: string[] = [];
      let mockInbox = {
        generated_at: "2026-12-16T18:00:00Z",
        total_count: 4,
        critical_count: 1,
        counts_by_category: {
          completed_awaiting_inspection: 3,
          question_awaiting_answer: 1,
        },
        steward_status: {
          enabled: true,
          running: false,
          active_model: "agy/gemini-4-hydrogen-medium",
          total_passes: 5,
          total_zero_llm_skips: 2,
          active_curations_count: 2,
          last_summary:
            '{"type":"final","content":"Bundled 2 completed reviews and hid 1 redundant alert."}',
          last_error: null,
        },
        curated_entries: [],
        entries: [
          {
            id: "review_work:anvil-agents:wi-17",
            category: "completed_awaiting_inspection",
            severity: "normal",
            title: "Completed: Virtualize Builders (wi-17)",
            summary: "Bounded DOM to 459 nodes.",
            detail: null,
            project_id: "anvil-agents",
            work_item_id: "wi-17",
            iso_node_id: "project:anvil-agents",
            created_at: "2026-12-16T17:50:00Z",
            metadata: {},
            curation_note: '{"type":"final","content":"Ready for quick approval."}',
            actions: [
              {
                kind: "approve_work",
                label: "Approve",
                style: "primary",
                payload: { project_id: "anvil-agents", work_item_id: "wi-17" },
              },
            ],
          },
          {
            id: "review_work:anvil-agents:wi-18",
            category: "completed_awaiting_inspection",
            severity: "normal",
            title: "Completed: Agent Hall Contrast (wi-18)",
            summary: "WCAG AA verified.",
            detail: null,
            project_id: "anvil-agents",
            work_item_id: "wi-18",
            iso_node_id: "project:anvil-agents",
            created_at: "2026-12-16T17:51:00Z",
            metadata: {},
            actions: [
              {
                kind: "approve_work",
                label: "Approve",
                style: "primary",
                payload: { project_id: "anvil-agents", work_item_id: "wi-18" },
              },
            ],
          },
          {
            id: "bundle:review_batch:world-economy",
            category: "completed_awaiting_inspection",
            severity: "normal",
            title: "2 completed reviews in world-economy",
            summary: "wi-21 · wi-22",
            detail: "2 items bundled by Inbox Steward",
            project_id: "world-economy",
            work_item_id: null,
            iso_node_id: "project:world-economy",
            created_at: "2026-12-16T17:52:00Z",
            bundled_entry_ids: [
              "review_work:world-economy:wi-21",
              "review_work:world-economy:wi-22",
            ],
            metadata: {
              bundle_members: [
                { id: "review_work:world-economy:wi-21", project_id: "world-economy", work_item_id: "wi-21", title: "wi-21" },
                { id: "review_work:world-economy:wi-22", project_id: "world-economy", work_item_id: "wi-22", title: "wi-22" },
              ],
            },
            actions: [
              {
                kind: "approve_bundle",
                label: "Approve All (2)",
                style: "primary",
                payload: {
                  group_key: "review_batch:world-economy",
                  items: [
                    { project_id: "world-economy", work_item_id: "wi-21" },
                    { project_id: "world-economy", work_item_id: "wi-22" },
                  ],
                },
              },
            ],
          },
          {
            id: "question:q-1",
            category: "question_awaiting_answer",
            severity: "critical",
            title: "Confirm deployment window",
            summary: "Pick rollout slot.",
            detail: null,
            project_id: "anvil-agents",
            work_item_id: null,
            iso_node_id: null,
            created_at: "2026-12-16T17:55:00Z",
            metadata: {},
            actions: [],
          },
        ],
      };

      await page.route("**/api/**", async (route) => {
        const url = route.request().url();
        if (url.includes("/api/inbox")) {
          await route.fulfill({
            status: 200,
            contentType: "application/json",
            body: JSON.stringify({ ok: true, inbox: mockInbox }),
          });
          return;
        }
        const reviewMatch = url.match(/\/api\/work-items\/([^/]+)\/([^/]+)\/review/);
        if (reviewMatch) {
          const key = `${decodeURIComponent(reviewMatch[1])}:${decodeURIComponent(reviewMatch[2])}`;
          approvedWorkCalls.push(key);
          mockInbox = {
            ...mockInbox,
            entries: mockInbox.entries.filter((e) => {
              if (e.project_id && e.work_item_id && `${e.project_id}:${e.work_item_id}` === key) {
                return false;
              }
              if (e.id === "bundle:review_batch:world-economy") {
                const doneBundle =
                  approvedWorkCalls.includes("world-economy:wi-21") &&
                  approvedWorkCalls.includes("world-economy:wi-22");
                return !doneBundle;
              }
              return true;
            }),
          };
          await route.fulfill({
            status: 200,
            contentType: "application/json",
            body: JSON.stringify({ ok: true, detail: {} }),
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
        ws.send(JSON.stringify(baseSnapshot([], [])));
      });

      await page.goto(`${baseUrl}/?view=inbox`, { waitUntil: "domcontentloaded" });
      await page.waitForSelector(".wb-steward-summary");

      // 1. Steward banner and card curation note unwrapped cleanly (zero raw JSON leak)
      const stewardSummaryText = await page.locator(".wb-steward-summary").textContent();
      assert.ok(
        stewardSummaryText?.includes("Bundled 2 completed reviews and hid 1 redundant alert."),
        `expected unwrapped Steward banner summary, got: ${stewardSummaryText}`
      );
      assert.equal(
        stewardSummaryText?.includes('{"type":"final"'),
        false,
        `raw JSON leaked into Steward banner: ${stewardSummaryText}`
      );

      await page.locator('button[role="tab"]:has-text("All Cards")').click();
      const curationNoteText = await page.locator(".wb-steward-note").first().textContent();
      assert.ok(
        curationNoteText?.includes("Ready for quick approval.") &&
          !curationNoteText?.includes('{"type":"final"'),
        `curation note leaked JSON: ${curationNoteText}`
      );

      // 2. Awaiting Inspection pill = 3 cards and Approve All = 4 work items (includes bundled pair)
      const awaitingPillText = await page
        .locator('.wb-filter-pill:has-text("Awaiting Inspection")')
        .textContent();
      assert.ok(awaitingPillText?.includes("3"), `expected Awaiting Inspection count 3, got: ${awaitingPillText}`);

      const approveAllBtn = page.locator('button:has-text("Acknowledge 4 updates in 3 cards")');
      assert.equal(
        await approveAllBtn.count(),
        1,
        "Acknowledge All must include both individual and bundled review targets (4 total, not 2)"
      );

      // Clicking Approve All approves all 4 work items (including the 2 bundled items)
      await approveAllBtn.click();
      await page.waitForFunction(
        () =>
          document
            .querySelector('.wb-filter-pill:nth-child(6) .wb-pill-count')
            ?.textContent?.trim() === "0"
      );
      assert.deepEqual(approvedWorkCalls.sort(), [
        "anvil-agents:wi-17",
        "anvil-agents:wi-18",
        "world-economy:wi-21",
        "world-economy:wi-22",
      ]);

      await context.close();
    } finally {
      await browser?.close();
      server.close();
    }
  }
);

test(
  "wi-19 (Obs #7): Goal Log separates model name and proof: badge cleanly and clamps >100% prompt-cache ratios",
  { skip: !playwright || !CHROMIUM_EXECUTABLE_PATH || !fs.existsSync(DIST_DIR) },
  async () => {
    const { server, baseUrl } = await startStaticDistServer();
    let browser: import("playwright").Browser | null = null;
    try {
      browser = await playwright!.chromium.launch({
        headless: true,
        executablePath: CHROMIUM_EXECUTABLE_PATH,
      });
      const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const page = await context.newPage();

      const mockGoalsOverview = {
        ok: true,
        overview: {
          goals: [],
          config: {
            enabled: true,
            pacing_mode: "reset_ratio_ramp",
            reserve_floor_percent: 25,
            final_reserve_floor_percent: 5,
            cram_window_hours: 36,
            target_landing_buffer_hours: 2,
            entropy_ceiling: "balanced",
            max_concurrent_goal_runs: 2,
            veto_window_secs: 180,
            allow_busy_projects: false,
            evaluation_interval_secs: 600,
            idle_grace_secs: 180,
            last_decision_summary:
              "Promoted `agy/gemini-4-neon-xhigh` after 814.6% prompt cache historical proof check.",
          },
          dispatches: [],
          pace_insights: [],
          project_allocations: [],
          today_usage: [],
          cluster_idle: true,
          idle_secs: 120,
          active_builders_count: 0,
          model_expertise_kb: {
            updated_at: "2026-12-16T18:00:00Z",
            operator_philosophy: "Prove before promote.",
            slot_policies: [],
            models: [],
            proofs: [
              {
                id: "prf-prod-9f2a1c3b",
                model_id: "agy/gemini-4-neon-xhigh",
                target_role: "project_builder",
                proof_kind: "production_telemetry",
                passed: true,
                score_percent: 100,
                checks_passed: 12,
                checks_total: 12,
                latency_ms: 4200,
                input_tokens: 18000,
                output_tokens: 520,
                cached_input_tokens: 18000,
                evidence_summary:
                  "Observed 12/12 completed real prod spans (100% success, avg 4200ms, 814.6% prompt cache) over last 168h.",
                verified_at: "2026-12-16T17:00:00Z",
              },
            ],
            recent_changes: [
              {
                id: "chg-1",
                target_kind: "project_builder",
                target_id: "anvil-agents",
                previous_model: "pi/gemini-4-neon",
                new_model: "gemini-4-neon-xhigh",
                proof_id: "prf-prod-9f2a1c3b",
                rationale: "Lateral frontier rotation (observed 814.6% prompt cache).",
                proof_summary:
                  "Observed 12/12 completed real prod spans (100% success, avg 4200ms, 814.6% prompt cache) over last 168h.",
                changed_at: "2026-12-16T17:10:00Z",
              },
            ],
          },
        },
      };

      await page.route("**/api/**", async (route) => {
        if (route.request().url().includes("/api/goals")) {
          await route.fulfill({
            status: 200,
            contentType: "application/json",
            body: JSON.stringify(mockGoalsOverview),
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
        ws.send(JSON.stringify(baseSnapshot([], [])));
      });

      await page.goto(`${baseUrl}/?view=automation&tab=goals`, { waitUntil: "domcontentloaded" });
      await page.waitForSelector(".goal-change-head");

      const goalAudit = await page.evaluate(() => {
        const head = document.querySelector(".goal-change-head")!;
        const modelCodes = Array.from(head.querySelectorAll("code"));
        const newModelCode = modelCodes[modelCodes.length - 1]!;
        const proofBadge = head.querySelector(".goal-proof-badge")!;
        const modelRect = newModelCode.getBoundingClientRect();
        const proofRect = proofBadge.getBoundingClientRect();
        const proofEvidence = document.querySelector(".goal-proof-evidence")?.textContent ?? "";
        const changeEvidence = document.querySelector(".goal-change-evidence")?.textContent ?? "";
        const allText = document.querySelector(".wb-view-scroll")?.textContent ?? "";
        return {
          headText: head.textContent ?? "",
          gapPx: proofRect.left - modelRect.right,
          proofEvidence,
          changeEvidence,
          hasRaw814: allText.includes("814.6%"),
        };
      });

      assert.equal(
        goalAudit.headText.includes("gemini-4-neon-xhighproof:"),
        false,
        `model name and proof badge concatenated without space: ${goalAudit.headText}`
      );
      assert.ok(
        /gemini-4-neon-xhigh\s+proof:prf-prod-9f2a1c3b/.test(goalAudit.headText),
        `expected whitespace between model name and proof badge, got: ${goalAudit.headText}`
      );
      assert.ok(
        goalAudit.gapPx >= 3,
        `expected visual gap >= 3px between model name and proof badge, got ${goalAudit.gapPx}px`
      );
      assert.equal(goalAudit.hasRaw814, false, "nonsensical 814.6% prompt-cache ratio leaked into Goal Log");
      assert.ok(
        goalAudit.proofEvidence.includes("100.0% prompt cache"),
        `expected clamped 100.0% prompt cache in proof evidence, got: ${goalAudit.proofEvidence}`
      );
      assert.ok(
        goalAudit.changeEvidence.includes("100.0% prompt cache"),
        `expected clamped 100.0% prompt cache in change evidence, got: ${goalAudit.changeEvidence}`
      );

      await context.close();
    } finally {
      await browser?.close();
      server.close();
    }
  }
);

test(
  "wi-19 (Obs #8 & #9): Friendly hostnames across Work/Dock/TimeTravel, Work Markdown & empty search pane, inline editor focus/Escape, and Automation URL sync",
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
        {
          project: {
            id: "anvil-agents",
            name: "Anvil Agents",
            summary: "Local-first Rust harness",
            default_agent: "agy",
            stack_revision: 19,
            properties: {
              preferred_harness: "agy",
              preferred_model: "gemini-4-neon-xhigh",
              git_repo: {
                state: "acquired",
                value: {
                  worker_id: WSL_UUID,
                  path: "/home/dev/anvil-agents",
                  verified_git: true,
                },
              },
              workspace_replicas: [
                { worker_id: WSL_UUID, worker_label: "ubuntu-wsl", path: "/home/dev/anvil-agents", branch: "master" },
                { worker_id: ARCH_UUID, worker_label: "archlinux", path: "/srv/anvil-agents", branch: "master" },
              ],
              builder_paused: false,
            },
          },
          stack: { active: null, queued: [], recent_terminal: [] },
          kb_files: [],
        },
      ];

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
          worker_id: WSL_UUID,
          workspace_path: "/home/dev/anvil-agents",
          verified_git: true,
          preferred_harness: "agy",
          preferred_model: "gemini-4-neon-xhigh",
          builder_paused: false,
        },
      ];

      const mockWorkItems = [
        {
          project_id: "anvil-agents",
          project_name: "Anvil Agents",
          work_item_id: "wi-19",
          permanent_uri: "anvil://anvil-agents/work/wi-19",
          title: "Fix Studio Steward JSON leak and UX",
          status: "active",
          review_status: "pending_review",
          priority: 6,
          agent_name: "agy",
          assigned_machine: WSL_UUID,
          evidence_count: 1,
          files_modified_count: 2,
          created_at: "2026-12-16T18:00:00Z",
          updated_at: "2026-12-16T18:05:00Z",
        },
      ];

      const mockWorkDetail = {
        project_id: "anvil-agents",
        project_name: "Anvil Agents",
        work_item_id: "wi-19",
        permanent_uri: "anvil://anvil-agents/work/wi-19",
        title: "Fix Studio Steward JSON leak and UX",
        status: "active",
        review_status: "pending_review",
        priority: 6,
        origin: "human_trier",
        assigned_agent: "agy",
        assigned_machine: WSL_UUID,
        assigned_thread_id: "agy-thread-1234567890",
        original_request:
          "### Studio Polish\n- Render **Markdown** in `ORIGINAL USER REQUEST`\n- Show empty pane on 0 matches",
        prompt: "Fix wi-19 items",
        creation_reason: "Reported by **Human Trier** in `trier-pkt-e93751b7ca`.",
        progress_note: "Implementing `wi-19` fixes.",
        completion_summary: null,
        reopen_count: 0,
        source_messages: [],
        dependencies: [],
        files_modified: [],
        verification_evidence: [],
        checkpoints: [
          {
            checkpoint_id: "cp-1",
            project_id: "anvil-agents",
            work_item_id: "wi-19",
            harness_kind: "agy",
            model: "gemini-4-neon-xhigh",
            worker_id: ARCH_UUID,
            trigger_reason: "manual",
            status: "captured",
            created_at: "2026-12-16T18:02:00Z",
            dirty_files: [],
            objective: "Verify hostname rendering",
            completed_actions: [],
            outstanding_actions: [],
          },
        ],
      };

      const mockAgents = [
        {
          id: "human-trier",
          project_id: "*",
          bound_projects: [],
          origin: "builtin",
          created_by_project: null,
          agent_kind: "human_trier",
          name: "Human Trier",
          description: "Runs the live app as a real human user.",
          pm_context: "Invoke after major UI milestones.",
          job_instructions: "Explore the live app.",
          harness: null,
          model: null,
          enabled: true,
        },
      ];

      const setupRoutes = async (page: import("playwright").Page) => {
        await page.route("**/api/**", async (route) => {
          const url = route.request().url();
          if (url.includes("/api/daemon/status")) {
            await route.fulfill({
              status: 200,
              contentType: "application/json",
              body: JSON.stringify({
                attached: true,
                daemon: {
                  node: { node_id: WSL_UUID, label: "ubuntu-wsl" },
                  role: { role: "leader", term: 4 },
                  mesh_provider: "local",
                },
              }),
            });
            return;
          }
          if (url.includes("/api/daemon/cluster")) {
            await route.fulfill({
              status: 200,
              contentType: "application/json",
              body: JSON.stringify({
                attached: true,
                cluster: {
                  self_node: { node_id: WSL_UUID, label: "ubuntu-wsl" },
                  role: { role: "leader", term: 4 },
                  mesh: { provider: "local" },
                  peers: [{ node_id: ARCH_UUID, label: "archlinux", online: true, role: "follower" }],
                },
              }),
            });
            return;
          }
          if (url.includes("/api/capacity")) {
            await route.fulfill({
              status: 200,
              contentType: "application/json",
              body: JSON.stringify({
                ok: true,
                report: {
                  machines: [
                    {
                      node_id: WSL_UUID,
                      node_label: "ubuntu-wsl",
                      online: true,
                      estimated_availability: "ready",
                      active_agents: [],
                      provider_quotas: [],
                    },
                    {
                      node_id: ARCH_UUID,
                      node_label: "archlinux",
                      online: true,
                      estimated_availability: "ready",
                      active_agents: [],
                      provider_quotas: [],
                    },
                  ],
                },
              }),
            });
            return;
          }
          if (url.includes("/api/work-items/anvil-agents/wi-19")) {
            await route.fulfill({
              status: 200,
              contentType: "application/json",
              body: JSON.stringify({ ok: true, detail: mockWorkDetail }),
            });
            return;
          }
          if (url.includes("/api/work-items")) {
            await route.fulfill({
              status: 200,
              contentType: "application/json",
              body: JSON.stringify({ ok: true, items: mockWorkItems }),
            });
            return;
          }
          if (url.includes("/api/checkpoints")) {
            await route.fulfill({
              status: 200,
              contentType: "application/json",
              body: JSON.stringify({ ok: true, checkpoints: mockWorkDetail.checkpoints }),
            });
            return;
          }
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
          ws.send(JSON.stringify(baseSnapshot(events, projects)));
        });
      };

      const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const page = await context.newPage();
      await page.addInitScript(
        (wslUuid) => {
          const prefs = JSON.stringify({ dockOpen: true, dockWidth: 420, dockTab: "stacks" });
          window.localStorage.setItem("anvil_studio_layout_v2:default", prefs);
          window.localStorage.setItem(`anvil_studio_layout_v2:${wslUuid}`, prefs);
        },
        WSL_UUID
      );
      await setupRoutes(page);

      // 1. Factory Execution Dock -> Stacks & Builders friendly hostnames + UUID tooltips
      await page.goto(`${baseUrl}/?view=factory`, { waitUntil: "domcontentloaded" });
      await page.waitForSelector(".studio-tabs");
      await page.locator('.studio-tabs button:has-text("Stacks")').click();
      await page.waitForSelector(".studio-drawer .stack-project-card");
      await page.waitForFunction(() =>
        (document.querySelector(".studio-drawer")?.textContent ?? "").includes("ubuntu-wsl")
      );

      const stacksText = (await page.locator(".studio-drawer").textContent()) ?? "";
      assert.equal(stacksText.includes(WSL_UUID), false, `raw node UUID leaked in Dock Stacks: ${stacksText}`);
      assert.equal(stacksText.includes(ARCH_UUID), false, `raw peer UUID leaked in Dock Stacks: ${stacksText}`);
      const stacksTitle = await page
        .locator(`.studio-drawer [title*="${WSL_UUID}"]`)
        .first()
        .getAttribute("title");
      assert.ok(stacksTitle?.includes(WSL_UUID), "Stacks card must retain full node UUID in title tooltip");

      await page.locator('.studio-tabs button:has-text("Builders")').click();
      await page.waitForSelector(".studio-drawer .stack-project-id");
      const buildersText = (await page.locator(".studio-drawer").textContent()) ?? "";
      assert.ok(buildersText.includes("ubuntu-wsl"), `expected friendly hostname in Builders card: ${buildersText}`);
      assert.equal(buildersText.includes(WSL_UUID), false, `raw node UUID leaked in Dock Builders: ${buildersText}`);
      const buildersTooltipCount = await page.locator(`.studio-drawer [title*="${WSL_UUID}"]`).count();
      assert.ok(buildersTooltipCount >= 1, "Builders card must retain full node UUID in title tooltip");

      // 2. Time Travel -> Projects friendly hostnames + UUID tooltips
      await page.locator('.studio-view-nav button:has-text("Time Travel")').click();
      await page.waitForSelector('[data-testid="tt-project-anvil-agents"]');
      const ttText = (await page.locator('[data-testid="tt-project-anvil-agents"]').textContent()) ?? "";
      assert.ok(ttText.includes("host ubuntu-wsl"), `expected friendly host in Time Travel card, got: ${ttText}`);
      assert.equal(ttText.includes(WSL_UUID), false, `raw UUID leaked in Time Travel card: ${ttText}`);
      const ttTitle = await page
        .locator(`[data-testid="tt-project-anvil-agents"] [title*="${WSL_UUID}"]`)
        .getAttribute("title");
      assert.ok(ttTitle?.includes(WSL_UUID), "Time Travel card must keep full UUID in tooltip");

      // 3. Work view -> friendly hostnames, Markdown Original User Request, Scope Editor focus/Escape, empty filter pane
      await page.locator('.studio-view-nav button:has-text("Work")').click();
      await page.waitForSelector('[data-testid="work-original-request"]');

      const workSidebarText = (await page.locator(".wb-master-list").textContent()) ?? "";
      assert.ok(workSidebarText.includes("@ ubuntu-wsl"), `expected friendly hostname in Work sidebar: ${workSidebarText}`);
      assert.equal(workSidebarText.includes(WSL_UUID), false, `raw UUID leaked in Work sidebar: ${workSidebarText}`);

      const workDetailMachine = page.locator('[data-testid="work-detail-machine"]');
      assert.equal((await workDetailMachine.textContent())?.trim(), "Machine: ubuntu-wsl");
      assert.ok((await workDetailMachine.getAttribute("title"))?.includes(WSL_UUID));

      const workCheckpointText = (await page.locator(".wb-checkpoint-card").textContent()) ?? "";
      assert.ok(workCheckpointText.includes("archlinux"), `expected friendly archlinux in checkpoint: ${workCheckpointText}`);
      assert.equal(workCheckpointText.includes(ARCH_UUID), false, `raw arch UUID leaked in checkpoint: ${workCheckpointText}`);

      // Markdown rendering in ORIGINAL USER REQUEST
      const mdCheck = await page.evaluate(() => {
        const box = document.querySelector('[data-testid="work-original-request"]')!;
        return {
          hasHeading: Boolean(box.querySelector("h3")),
          hasStrong: Boolean(box.querySelector("strong")),
          hasCode: Boolean(box.querySelector("code")),
          hasListItems: box.querySelectorAll("li").length >= 2,
          rawHashLeak: (box.textContent ?? "").includes("###"),
        };
      });
      assert.equal(mdCheck.hasHeading, true, "ORIGINAL USER REQUEST must render Markdown headings");
      assert.equal(mdCheck.hasStrong, true, "ORIGINAL USER REQUEST must render Markdown bold");
      assert.equal(mdCheck.hasCode, true, "ORIGINAL USER REQUEST must render Markdown inline code");
      assert.equal(mdCheck.hasListItems, true, "ORIGINAL USER REQUEST must render Markdown lists");
      assert.equal(mdCheck.rawHashLeak, false, "raw Markdown ### leaked unrendered");

      // Inline Edit Scope & Deps focus management & Escape dismissal
      const editScopeBtn = page.locator('button:has-text("Edit Scope & Deps")');
      await editScopeBtn.click();
      await page.waitForSelector("#wb-scope-editor-form");
      const focusedInsideScope = await page.evaluate(() =>
        Boolean(document.querySelector("#wb-scope-editor-form")?.contains(document.activeElement))
      );
      assert.equal(focusedInsideScope, true, "opening Edit Scope & Deps must move focus into the editor");
      await page.keyboard.press("Escape");
      assert.equal(await page.locator("#wb-scope-editor-form").count(), 0, "Escape must close Edit Scope & Deps");
      const restoredToScopeBtn = await page.evaluate(
        () => document.activeElement?.getAttribute("aria-controls") === "wb-scope-editor-form"
      );
      assert.equal(restoredToScopeBtn, true, "Escape must restore focus to Edit Scope & Deps toggle button");

      // Empty detail pane when search matches 0 items (no stale previous detail visible)
      await page.locator('.wb-filter-stack input.wb-input').fill("zzz-no-match-anywhere");
      await page.waitForSelector('[data-testid="work-detail-empty-filter"]');
      assert.equal(
        await page.locator('[data-testid="work-original-request"]').count(),
        0,
        "stale previous work item must NOT remain visible when search matches 0 items"
      );
      await page.locator('[data-testid="work-detail-empty-filter"] button:has-text("Clear filters")').click();
      await page.waitForSelector('[data-testid="work-original-request"]');

      // 4. Automation sub-tab URL sync & Agent Hall Edit focus/Escape
      await page.locator('.studio-view-nav button:has-text("Automation")').click();
      await page.locator('.wb-subtabs button:has-text("Schedules")').click();
      await page.waitForFunction(() => new URL(window.location.href).searchParams.get("tab") === "schedules");

      await page.locator('.wb-subtabs button:has-text("Agent Hall")').click();
      await page.waitForFunction(() => new URL(window.location.href).searchParams.get("tab") === "agents");
      await page.waitForSelector('.agent-hall-card[data-agent-id="human-trier"]');

      // Agent Hall Edit focus & Escape dismissal
      const agentEditBtn = page.locator('.agent-hall-card[data-agent-id="human-trier"] button:has-text("Edit")');
      await agentEditBtn.click();
      await page.waitForSelector("#agent-hall-editor-form");
      const focusedInsideAgentEditor = await page.evaluate(() =>
        Boolean(document.querySelector("#agent-hall-editor-form")?.contains(document.activeElement))
      );
      assert.equal(focusedInsideAgentEditor, true, "opening Agent Hall Edit must move focus into editor");
      await page.keyboard.press("Escape");
      assert.equal(await page.locator("#agent-hall-editor-form").count(), 0, "Escape must close Agent Hall editor");
      const restoredToAgentEdit = await page.evaluate(() => {
        const el = document.activeElement as HTMLElement | null;
        return Boolean(
          el?.textContent?.trim() === "Edit" &&
            el.closest('.agent-hall-card[data-agent-id="human-trier"]')
        );
      });
      assert.equal(restoredToAgentEdit, true, "Escape must restore focus back to the card's Edit button");

      // Shareable URL reload: opening /?view=automation&tab=agents directly opens Agent Hall
      const deepLinkPage = await context.newPage();
      await deepLinkPage.addInitScript(
        (wslUuid) => {
          // Even if saved prefs had automationSubTab = "goals", URL ?tab=agents must win!
          const prefs = JSON.stringify({ activeView: "factory", automationSubTab: "goals" });
          window.localStorage.setItem("anvil_studio_layout_v2:default", prefs);
          window.localStorage.setItem(`anvil_studio_layout_v2:${wslUuid}`, prefs);
        },
        WSL_UUID
      );
      await setupRoutes(deepLinkPage);
      await deepLinkPage.goto(`${baseUrl}/?view=automation&tab=agents`, { waitUntil: "domcontentloaded" });
      await deepLinkPage.waitForSelector('.agent-hall-card[data-agent-id="human-trier"]');
      assert.equal(
        new URL(deepLinkPage.url()).searchParams.get("tab"),
        "agents",
        "shareable ?view=automation&tab=agents URL must open Agent Hall directly and preserve tab param"
      );

      await context.close();
    } finally {
      await browser?.close();
      server.close();
    }
  }
);
